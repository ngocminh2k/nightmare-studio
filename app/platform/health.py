"""Provider health: probe, circuit breaker and cooldown (PLATFORM_ARCHITECTURE §4).

The hard-coded `1800` that used to live in `app/media.py` (the Google Flow
account-block duration) is declared in `config/providers.yaml` instead:

```yaml
providers:
  <provider>:
    cooldown:
      on: [unusual_activity, quota]
      seconds: 1800
```

This module turns those declarations into behaviour:

* :func:`probe` — one cheap reachability check against the declared health path.
* :class:`CircuitBreaker` — remembers per-provider failures and refuses to
  hammer a provider that is known to be down until its cooldown expires.
* :func:`cooldown_seconds_for` — how long a provider must rest after a given
  error, read from the registry instead of from a constant.
"""

from __future__ import annotations

import time
from dataclasses import dataclass, field
from typing import Any, Callable, Mapping

#: Error text fragments that mean "this provider is throttling us".
THROTTLE_MARKERS = (
    "unusual_activity",
    "unusual activity",
    "too_much_traffic",
    "too much traffic",
    "429",
    "rate limit",
    "rate_limit",
)

#: Error text fragments that mean "the account is out of quota".
QUOTA_MARKERS = (
    "quota_reached",
    "quota_exceeded",
    "daily_quota",
    "user_quota",
    "per_model_daily_quota",
    "out of credits",
    "insufficient_credits",
    "resource_exhausted",
)


@dataclass
class HealthState:
    """Mutable per-provider health snapshot."""

    provider_id: str
    consecutive_failures: int = 0
    #: Epoch seconds until which the provider must not be called.
    blocked_until: float = 0.0
    last_error: str = ""
    last_checked: float = 0.0

    def blocked_at(self, now: float) -> bool:
        """True when the provider is inside its cooldown window at ``now``."""
        return now < self.blocked_until

    def remaining_at(self, now: float) -> float:
        """Seconds left before the provider may be called again at ``now``."""
        return max(0.0, self.blocked_until - now)

    @property
    def blocked(self) -> bool:
        """True while the provider is inside its cooldown window."""
        return self.blocked_at(time.time())

    def remaining_cooldown(self) -> float:
        """Seconds left before the provider may be called again."""
        return self.remaining_at(time.time())


@dataclass
class CircuitBreaker:
    """Per-provider breaker: count failures, open the gate, close it after time.

    A provider whose breaker is open is not called at all — the caller gets a
    :class:`~app.platform.contracts.ProviderUnavailable` instead, so the episode
    can be marked ``blocked`` and resumed later (D-60).
    """

    cooldown_seconds: float = 1800.0
    threshold: int = 3
    clock: Callable[[], float] = time.time
    states: dict[str, HealthState] = field(default_factory=dict)

    def state(self, provider_id: str) -> HealthState:
        """Return (and create) the health state of one provider."""
        return self.states.setdefault(provider_id, HealthState(provider_id=provider_id))

    def is_blocked(self, provider_id: str) -> bool:
        """True when the provider is inside its cooldown window."""
        return self.state(provider_id).blocked_at(self.clock())

    def remaining(self, provider_id: str) -> float:
        """Seconds left in the cooldown window (0 when open)."""
        return self.state(provider_id).remaining_at(self.clock())

    def record_success(self, provider_id: str) -> None:
        """A successful call resets the failure counter and closes the gate."""
        state = self.state(provider_id)
        state.consecutive_failures = 0
        state.blocked_until = 0.0
        state.last_error = ""
        state.last_checked = self.clock()

    def record_failure(self, provider_id: str, error: str = "", cooldown_seconds: float | None = None) -> None:
        """Count a failure and open the gate once the threshold is reached."""
        state = self.state(provider_id)
        state.consecutive_failures += 1
        state.last_error = error
        state.last_checked = self.clock()
        seconds = self.cooldown_seconds if cooldown_seconds is None else cooldown_seconds
        if state.consecutive_failures >= max(1, self.threshold):
            state.blocked_until = self.clock() + seconds

    def open_gate(self, provider_id: str, seconds: float) -> None:
        """Force the gate open for ``seconds`` (used for quota blocks)."""
        state = self.state(provider_id)
        state.blocked_until = self.clock() + seconds

    def reset(self, provider_id: str | None = None) -> None:
        """Forget the recorded failures of one provider, or of all providers."""
        if provider_id is None:
            self.states.clear()
        else:
            self.states.pop(provider_id, None)


def is_throttle_error(message: str) -> bool:
    """True when the error text looks like a rate limit / anti-abuse block."""
    low = str(message).lower()
    return any(marker in low for marker in THROTTLE_MARKERS)


def is_quota_error(message: str) -> bool:
    """True when the error text looks like an exhausted quota."""
    low = str(message).lower()
    return any(marker in low for marker in QUOTA_MARKERS)


def cooldown_seconds_for(
    provider: Any,
    message: str = "",
    *,
    default_seconds: float = 1800.0,
) -> float:
    """How long a provider must rest after this error.

    The duration comes from the registry (``providers.<id>.cooldown``), never
    from a constant in the code.  A credit/quota error parks the account longer
    than a traffic block when the declaration says so.

    Args:
        provider: a :class:`~app.platform.config_loader.ProviderSpec` (or anything
            exposing a ``cooldown`` mapping).
        message: the error text, used to pick between declared cooldown triggers.
        default_seconds: used when the provider declares no cooldown at all.
    """
    declared = getattr(provider, "cooldown", None) or {}
    if not isinstance(declared, Mapping):
        return default_seconds
    seconds = declared.get("seconds")
    if not isinstance(seconds, (int, float)):
        return default_seconds
    triggers = declared.get("on")
    if not triggers:
        return float(seconds)
    names = [str(item).lower() for item in triggers]
    if is_quota_error(message) and ("quota" in names or "unusual_activity" in names):
        return float(seconds)
    if is_throttle_error(message) and ("unusual_activity" in names or "throttle" in names or "rate_limit" in names):
        return float(seconds)
    if "quota" in names and is_quota_error(message):
        return float(seconds)
    return float(seconds)


def probe(
    base_url: str,
    path: str = "/health",
    *,
    expect_status: int = 200,
    timeout_s: float = 5.0,
    opener: Callable[..., Any] | None = None,
) -> dict[str, Any]:
    """Check that a provider endpoint answers.

    Returns a mapping with ``ok``, ``status``, ``elapsed_ms`` and ``error``.
    A failed probe never raises: the caller decides what a failure means.
    """
    from urllib.request import Request, urlopen

    url = f"{(base_url or '').rstrip('/')}{path if path.startswith('/') else '/' + path}"
    open_fn = opener or urlopen
    started = time.monotonic()
    try:
        with open_fn(Request(url, method="GET"), timeout=timeout_s) as response:
            status = int(getattr(response, "status", 0) or response.getcode())
            response.read()
    except Exception as exc:  # noqa: BLE001 - a probe must never crash the caller
        return {
            "ok": False,
            "status": 0,
            "elapsed_ms": round((time.monotonic() - started) * 1000, 1),
            "url": url,
            "error": str(exc),
        }
    elapsed_ms = round((time.monotonic() - started) * 1000, 1)
    return {
        "ok": status == expect_status,
        "status": status,
        "elapsed_ms": elapsed_ms,
        "url": url,
        "error": "" if status == expect_status else f"HTTP {status} (mong đợi {expect_status})",
    }


def provider_health(provider: Any, *, opener: Callable[..., Any] | None = None) -> dict[str, Any]:
    """Probe one declared provider using its ``health`` block."""
    declared = getattr(provider, "health", None) or {}
    base_url = getattr(provider, "base_url", "") or ""
    path = str(declared.get("path", "/health"))
    expect_status = int(declared.get("expect_status", 200))
    timeout_s = float(declared.get("timeout_s", 5.0))
    result = probe(base_url, path, expect_status=expect_status, timeout_s=timeout_s, opener=opener)
    result["provider_id"] = getattr(provider, "id", "")
    return result


__all__ = [
    "QUOTA_MARKERS",
    "THROTTLE_MARKERS",
    "CircuitBreaker",
    "HealthState",
    "cooldown_seconds_for",
    "is_quota_error",
    "is_throttle_error",
    "probe",
    "provider_health",
]
