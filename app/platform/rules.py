"""Rules engine: content rules are data, the engine only evaluates them (D-96).

    RuleSet.load(config)                  -> compiled, validated rule set
    RuleSet.evaluate(stage, context)      -> [Finding]           (rule violations)
    Policy.decide(findings)               -> Decision            (block > warn > log)

Semantics of a rule's ``when`` block — the one thing to get right when writing rules
(PLATFORM_ARCHITECTURE §3.2):

    ``when`` is the VIOLATION condition. If it HOLDS => emit a Finding. If it does not
    hold => nothing happens.

So ``MOTION-001`` reads "no camera token AND the prompt has content ⇒ warn", and
``QUALITY-001`` uses ``numeric_lt: 8.0`` = "score below the pass line ⇒ block".

Guarantees:

* **No blind blocking** (P-3): every block is backed by a :class:`Finding` carrying the
  rule id, the file it came from and the leaves that actually matched the violation.
* **Token matching is word-boundary based**, never substring: ``victorian`` must not
  match ``victor`` (the trap already fixed once in ``app/validation.py:56``).
* **Deterministic**: rules run in id order; the same config + context always produce the
  same findings, independent of dict/YAML ordering.
"""

from __future__ import annotations

import re
from dataclasses import dataclass, field, replace
from datetime import date, datetime, timezone
from functools import lru_cache
from pathlib import Path
from typing import Any, Iterable, Mapping

from app.platform.config_loader import (
    SEVERITIES,
    SCOPES,
    ConfigError,
    RuleSpec,
    StudioConfig,
    load_config,
)

#: Severity ordering used when reporting; `block` always dominates.
SEVERITY_RANK = {"block": 3, "warn": 2, "log": 1}

#: Fields a project/episode override may change on a rule (D-71).
OVERRIDABLE_FIELDS = frozenset({"enabled", "severity", "scope", "stage", "message", "rationale", "expires_at"})

_DATE_ONLY = re.compile(r"^\d{4}-\d{2}-\d{2}$")

_MAX_OBSERVED_CHARS = 80
_MISSING = object()


@dataclass(frozen=True)
class Finding:
    """One rule violation: which rule, how bad, what to say, and the evidence (P-3)."""

    rule_id: str
    severity: str
    message: str
    evidence: Mapping[str, Any] = field(default_factory=dict)

    def as_dict(self) -> dict[str, Any]:
        """JSON-ready form for the `rule_findings` table / SSE stream."""
        return {
            "rule_id": self.rule_id,
            "severity": self.severity,
            "message": self.message,
            "evidence": dict(self.evidence),
        }


@dataclass(frozen=True)
class Decision:
    """The verdict for a stage: allowed, what blocks it, and what is worth noting."""

    allow: bool
    blocking: tuple[Finding, ...] = ()
    warnings: tuple[Finding, ...] = ()

    @property
    def findings(self) -> tuple[Finding, ...]:
        """All findings, blocking first."""
        return self.blocking + self.warnings


@dataclass(frozen=True)
class _ConditionResult:
    """``matched`` = the `when` condition holds = the rule fires."""

    matched: bool
    evidence: tuple[dict[str, Any], ...] = ()


# ---------------------------------------------------------------------------
# Value helpers
# ---------------------------------------------------------------------------


@lru_cache(maxsize=512)
def _token_pattern(token: str) -> re.Pattern[str]:
    """Token matcher: the token must not be glued to letters/digits.

    This is ``\\b``-style whole-token matching that also works for hyphenated tokens
    such as ``close-up``. Substring matching is deliberately not used: it is what made
    ``victorian`` trip the ``victor`` check.
    """
    return re.compile(rf"(?<![0-9A-Za-z]){re.escape(token)}(?![0-9A-Za-z])", re.IGNORECASE)


def _contains_token(text: str, token: str) -> bool:
    return _token_pattern(token).search(text) is not None


def _resolve(context: Mapping[str, Any], path: str) -> Any:
    """Resolve a dotted field path (``scene.motion_prompt``) against the context."""
    value: Any = context
    for part in path.split("."):
        if isinstance(value, Mapping):
            if part not in value:
                return _MISSING
            value = value[part]
        elif isinstance(value, (list, tuple)) and part.lstrip("-").isdigit():
            index = int(part)
            if index < 0 or index >= len(value):
                return _MISSING
            value = value[index]
        else:
            return _MISSING
    return value


def _subject(node: Mapping[str, Any], context: Mapping[str, Any]) -> Any:
    if "field" in node:
        return _resolve(context, node["field"])
    return node.get("literal", _MISSING)


def _as_text(value: Any) -> str:
    if value is _MISSING or value is None:
        return ""
    return value if isinstance(value, str) else str(value)


def _as_number(value: Any) -> float | None:
    if value is _MISSING or value is None or isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return float(value)
    try:
        return float(str(value).strip())
    except (TypeError, ValueError):
        return None


def _observed(value: Any) -> Any:
    """Evidence-safe rendering of an observed value (JSON-serializable, truncated)."""
    if value is _MISSING or value is None:
        return None
    if isinstance(value, (bool, int, float)):
        return value
    text = value if isinstance(value, str) else str(value)
    if len(text) <= _MAX_OBSERVED_CHARS:
        return text
    return text[: _MAX_OBSERVED_CHARS - 3] + "..."


def _path_size(path: str) -> int:
    if not path:
        return 0
    try:
        target = Path(path)
        return target.stat().st_size if target.is_file() else 0
    except OSError:
        return 0


def _path_exists(path: str) -> bool:
    if not path:
        return False
    try:
        return Path(path).is_file()
    except OSError:
        return False


def _measure(node: Mapping[str, Any], context: Mapping[str, Any]) -> Any:
    """The number/string that best explains a leaf, used in Finding evidence."""
    op = node["op"]
    value = _subject(node, context)
    if op in {"min_chars", "max_chars", "min_chars_exceeded"}:
        return len(_as_text(value))
    if op in {"min_words", "max_words"}:
        return len(_as_text(value).split())
    if op in {"numeric_gte", "numeric_lte", "numeric_lt", "numeric_gt"}:
        number = _as_number(value)
        return value if number is None else number
    if op == "file_min_bytes":
        return _path_size(_as_text(value).strip())
    return _as_text(value)


# ---------------------------------------------------------------------------
# Condition evaluation
# ---------------------------------------------------------------------------


def _render_message(message: str, evidence: tuple[dict[str, Any], ...]) -> str:
    """Interpolate ``{placeholder}`` in a rule message from the matched evidence.

    A rule message may use ``{observed}`` (the measured value of the matched
    leaf) and ``{limit}`` (the threshold it was compared against), e.g.
    ``"Motion prompt length ({observed}) exceeds maximum {limit} characters."``.

    The rendering is best-effort: a placeholder that cannot be resolved is left
    as-is rather than raising, so a typo in a YAML message never breaks a stage.
    """
    if "{" not in message:
        return message
    values: dict[str, Any] = {}
    for entry in evidence:
        for key in ("observed", "limit", "op", "field"):
            if key in entry and key not in values:
                values[key] = entry[key]
    try:
        return message.format(**values)
    except (KeyError, IndexError, ValueError):
        return message


def _first_leaf(node: Mapping[str, Any]) -> Mapping[str, Any] | None:
    """First leaf of a condition tree (for `not_` evidence)."""
    if "all_of" in node:
        return next((found for child in node["all_of"] if (found := _first_leaf(child)) is not None), None)
    if "any_of" in node:
        return next((found for child in node["any_of"] if (found := _first_leaf(child)) is not None), None)
    if "not_" in node:
        return _first_leaf(node["not_"])
    return node


def iter_leaves(node: Mapping[str, Any]) -> tuple[Mapping[str, Any], ...]:
    """Every leaf of a condition tree, in declaration order.

    Used to read a threshold (e.g. the QC pass line) back out of a rule without
    hardcoding it in Python.
    """
    if "all_of" in node:
        return tuple(leaf for child in node["all_of"] for leaf in iter_leaves(child))
    if "any_of" in node:
        return tuple(leaf for child in node["any_of"] for leaf in iter_leaves(child))
    if "not_" in node:
        return iter_leaves(node["not_"])
    return (node,)


def _evaluate_condition(node: Mapping[str, Any], context: Mapping[str, Any]) -> _ConditionResult:
    """Evaluate one condition node. `matched=True` means "violation ⇒ fire"."""
    if "all_of" in node:
        results = [_evaluate_condition(child, context) for child in node["all_of"]]
        if not all(result.matched for result in results):
            return _ConditionResult(False, ())
        return _ConditionResult(True, tuple(entry for result in results for entry in result.evidence))
    if "any_of" in node:
        results = [_evaluate_condition(child, context) for child in node["any_of"]]
        matched = [result for result in results if result.matched]
        if not matched:
            return _ConditionResult(False, ())
        return _ConditionResult(True, tuple(entry for result in matched for entry in result.evidence))
    if "not_" in node:
        inner = node["not_"]
        result = _evaluate_condition(inner, context)
        if result.matched:
            return _ConditionResult(False, ())
        leaf = _first_leaf(inner) or {}
        return _ConditionResult(
            True,
            (
                {
                    "op": "not_",
                    "inner_op": leaf.get("op"),
                    "field": leaf.get("field"),
                    "observed": _observed(_measure(leaf, context) if leaf else _MISSING),
                },
            ),
        )
    return _evaluate_leaf(node, context)


def _evaluate_leaf(node: Mapping[str, Any], context: Mapping[str, Any]) -> _ConditionResult:
    op = node["op"]
    value = _subject(node, context)
    text = _as_text(value)
    extra: dict[str, Any] = {}

    if op in {"contains_any", "contains_none", "missing_any_token"}:
        tokens = tuple(node["tokens"])
        present = [token for token in tokens if _contains_token(text, token)]
        matched = bool(present) if op == "contains_any" else not present
        extra = {"tokens": list(tokens), "matched_tokens": present[:5]}
        observed: Any = text

    elif op in {"regex", "regex_not"}:
        flags = 0 if node.get("case_sensitive") is True else re.IGNORECASE
        found = re.search(node["pattern"], text, flags) is not None
        matched = found if op == "regex" else not found
        extra = {"pattern": node["pattern"], "matched": found}
        observed = text

    elif op in {"min_chars", "max_chars", "min_chars_exceeded"}:
        length = len(text)
        limit = node["value"]
        matched = (
            length >= limit if op == "min_chars" else length <= limit if op == "max_chars" else length > limit
        )
        extra = {"limit": limit}
        observed = length

    elif op in {"min_words", "max_words"}:
        words = len(text.split())
        limit = node["value"]
        matched = words >= limit if op == "min_words" else words <= limit
        extra = {"limit": limit}
        observed = words

    elif op in {"numeric_gte", "numeric_lte", "numeric_lt", "numeric_gt"}:
        number = _as_number(value)
        limit = node["value"]
        if number is None:
            # Cannot prove a violation from a missing/non-numeric value: no finding.
            matched = False
            extra = {"limit": limit, "reason": "not_numeric"}
            observed = value
        else:
            matched = {
                "numeric_gte": number >= limit,
                "numeric_lte": number <= limit,
                "numeric_lt": number < limit,
                "numeric_gt": number > limit,
            }[op]
            extra = {"limit": limit}
            observed = number

    elif op == "enum_allowed":
        allowed = list(node["allowed"])
        matched = value is _MISSING or value not in allowed
        extra = {"allowed": allowed}
        observed = value

    elif op == "file_exists":
        path = text.strip()
        matched = not _path_exists(path)
        observed = path

    elif op == "file_min_bytes":
        path = text.strip()
        size = _path_size(path)
        matched = size < node["value"]
        extra = {"limit": node["value"], "path": path}
        observed = size

    else:  # pragma: no cover — the loader rejects unknown ops before this point
        raise ConfigError(
            f"rules: op {op!r} không được engine hỗ trợ. Cách sửa: dùng một op có trong config_loader.RULE_OPS."
        )

    entry: dict[str, Any] = {"op": op, "field": node.get("field"), "observed": _observed(observed), **extra}
    return _ConditionResult(matched, (entry,) if matched else ())


# ---------------------------------------------------------------------------
# Expiry
# ---------------------------------------------------------------------------


def _parse_expiry(text: str) -> date | datetime:
    if _DATE_ONLY.match(text):
        return date.fromisoformat(text)
    parsed = datetime.fromisoformat(text.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed


def _is_expired(expires_at: str, now: datetime) -> bool:
    parsed = _parse_expiry(expires_at)
    if isinstance(parsed, datetime):
        return now > parsed
    # Date-only expiry stays valid for the whole day.
    return now.date() > parsed


# ---------------------------------------------------------------------------
# RuleSet
# ---------------------------------------------------------------------------


class RuleSet:
    """Compiled rules for one config tree (optionally with project overrides)."""

    def __init__(self, rules: Iterable[RuleSpec], warnings: Iterable[str] = ()) -> None:
        self._rules = tuple(sorted(rules, key=lambda rule: rule.id))
        self.warnings = tuple(warnings)

    @property
    def rules(self) -> tuple[RuleSpec, ...]:
        """Active rules (enabled, not expired), in id order."""
        return self._rules

    def rules_for(self, stage: str) -> tuple[RuleSpec, ...]:
        """Active rules that run at ``stage``."""
        return tuple(rule for rule in self._rules if rule.applies_to(stage))

    def rule(self, rule_id: str) -> RuleSpec | None:
        """The active rule with this id, or None when it is missing/disabled."""
        return next((rule for rule in self._rules if rule.id == rule_id), None)

    def threshold(self, rule_id: str, *, op: str | None = None, field: str | None = None) -> float | None:
        """The numeric threshold a rule compares against, read back from the YAML.

        Args:
            rule_id: the rule to read.
            op: only consider a leaf with this op (e.g. ``numeric_lt``).
            field: only consider a leaf with this field (e.g. ``avg``).

        Returns:
            The threshold value, or None when the rule (or a matching leaf) is
            absent — the caller decides whether that is an error.
        """
        rule = self.rule(rule_id)
        if rule is None:
            return None
        for leaf in iter_leaves(rule.when):
            if op is not None and leaf.get("op") != op:
                continue
            if field is not None and leaf.get("field") != field:
                continue
            value = leaf.get("value")
            if isinstance(value, bool) or not isinstance(value, (int, float)):
                continue
            return float(value)
        return None

    @classmethod
    def load(
        cls,
        config: StudioConfig,
        *,
        overrides: Mapping[str, Mapping[str, Any]] | None = None,
        now: datetime | None = None,
    ) -> "RuleSet":
        """Compile ``config.rules``, applying `project_strategy` overrides and expiry.

        Args:
            config: the loaded :class:`StudioConfig`.
            overrides: ``{rule_id: {enabled|severity|scope|stage|message|rationale|expires_at: value}}``
                (D-71). A `global` rule cannot be overridden; an override that disables a
                rule or escalates it to `block` is recorded in :attr:`warnings`.
            now: injectable clock for expiry checks (tests / replay).
        """
        moment = now or datetime.now(timezone.utc)
        warnings: list[str] = list(config.warnings)
        overrides = dict(overrides or {})

        known_ids = {rule.id for rule in config.rules}
        for rule_id in sorted(set(overrides) - known_ids):
            warnings.append(
                f"override cho luật {rule_id!r} không tồn tại trong config/rules — bị bỏ qua "
                f"(override chỉ đè luật đã khai báo; D-71)."
            )

        active: list[RuleSpec] = []
        for rule in config.rules:
            override = overrides.get(rule.id)
            if override is not None:
                rule = cls._apply_override(rule, override, warnings)
            if rule.expires_at and _is_expired(rule.expires_at, moment):
                warnings.append(
                    f"luật {rule.id} đã expired ({rule.expires_at}) nên bị bỏ qua — xoá khỏi "
                    f"{rule.source} hoặc gia hạn `expires_at` (PLATFORM_ARCHITECTURE §3.4)."
                )
                continue
            if not rule.enabled:
                continue
            active.append(rule)

        return cls(active, warnings)

    @staticmethod
    def _apply_override(rule: RuleSpec, override: Mapping[str, Any], warnings: list[str]) -> RuleSpec:
        if not isinstance(override, Mapping):
            raise ConfigError(
                f"override cho luật {rule.id!r} phải là mapping (ví dụ `{{severity: log}}`). "
                "Cách sửa: sửa project_strategy để mỗi override là một mapping."
            )
        unknown = set(override) - OVERRIDABLE_FIELDS
        if unknown:
            raise ConfigError(
                f"override cho luật {rule.id!r} có khoá không đè được: {sorted(unknown)}. "
                f"Cách sửa: chỉ dùng {sorted(OVERRIDABLE_FIELDS)} (điều kiện `when` phải sửa trong config/rules)."
            )
        if rule.scope == "global":
            warnings.append(
                f"luật {rule.id} có scope `global` — project override bị bỏ qua (chỉ sửa được bằng PR vào config/rules)."
            )
            return rule

        changes: dict[str, Any] = {}
        if "enabled" in override:
            if not isinstance(override["enabled"], bool):
                raise ConfigError(f"override {rule.id!r}: `enabled` phải là true/false.")
            changes["enabled"] = override["enabled"]
            if not override["enabled"]:
                warnings.append(f"project override tắt luật {rule.id} (enabled: false) — ghi lại để truy vết (D-71).")
        if "severity" in override:
            severity = override["severity"]
            if severity not in SEVERITIES:
                raise ConfigError(
                    f"override {rule.id!r}: severity {severity!r} không hợp lệ (hợp lệ: {sorted(SEVERITIES)})."
                )
            changes["severity"] = severity
            if severity == "block" and rule.severity != "block":
                warnings.append(f"project override nâng luật {rule.id} lên `block` — cần PO duyệt (D-100).")
        if "scope" in override:
            if override["scope"] not in SCOPES:
                raise ConfigError(
                    f"override {rule.id!r}: scope {override['scope']!r} không hợp lệ (hợp lệ: {sorted(SCOPES)})."
                )
            changes["scope"] = override["scope"]
        if "stage" in override:
            raw_stage = override["stage"]
            stages = (raw_stage,) if isinstance(raw_stage, str) else tuple(raw_stage)
            if not stages or any(not isinstance(stage, str) or not stage.strip() for stage in stages):
                raise ConfigError(f"override {rule.id!r}: `stage` phải là chuỗi hoặc danh sách chuỗi.")
            changes["stage"] = tuple(stage.strip() for stage in stages)
        for key in ("message", "rationale"):
            if key in override:
                if not isinstance(override[key], str) or not override[key].strip():
                    raise ConfigError(f"override {rule.id!r}: `{key}` phải là chuỗi khác rỗng.")
                changes[key] = override[key]
        if "expires_at" in override:
            expiry = override["expires_at"]
            if not isinstance(expiry, str) or not expiry.strip():
                raise ConfigError(f"override {rule.id!r}: `expires_at` phải là chuỗi ngày ISO.")
            _parse_expiry(expiry)  # raise early on a malformed date
            changes["expires_at"] = expiry
        return replace(rule, **changes)

    def evaluate(self, stage: str, context: Mapping[str, Any]) -> list[Finding]:
        """Return findings for ``stage``: one per rule whose `when` violation holds."""
        findings: list[Finding] = []
        for rule in self._rules:
            if not rule.applies_to(stage):
                continue
            result = _evaluate_condition(rule.when, context)
            if not result.matched:
                continue
            findings.append(
                Finding(
                    rule_id=rule.id,
                    severity=rule.severity,
                    message=_render_message(rule.message, result.evidence),
                    evidence={
                        "stage": stage,
                        "rule_file": rule.source,
                        "scope": rule.scope,
                        "matched": [dict(entry) for entry in result.evidence],
                    },
                )
            )
        return findings

    def __repr__(self) -> str:
        return f"RuleSet(rules={[rule.id for rule in self._rules]!r})"


# ---------------------------------------------------------------------------
# Policy
# ---------------------------------------------------------------------------


class Policy:
    """Turn findings into a decision: `block` stops the stage, `warn`/`log` do not."""

    def __init__(self, fail_on: Iterable[str] = ("block",)) -> None:
        fail_on = tuple(fail_on)
        unknown = set(fail_on) - set(SEVERITY_RANK)
        if unknown:
            raise ValueError(
                f"Policy(fail_on=...) nhận severity không hợp lệ: {sorted(unknown)}; hợp lệ: {sorted(SEVERITY_RANK)}"
            )
        self.fail_on = fail_on

    def decide(self, findings: Iterable[Finding]) -> Decision:
        """Split findings into blocking vs warnings; allow only if nothing blocks."""
        blocking: list[Finding] = []
        warnings: list[Finding] = []
        for finding in findings:
            if finding.severity in self.fail_on:
                blocking.append(finding)
            else:
                warnings.append(finding)
        return Decision(allow=not blocking, blocking=tuple(blocking), warnings=tuple(warnings))

    def __repr__(self) -> str:
        return f"Policy(fail_on={self.fail_on!r})"


# ---------------------------------------------------------------------------
# Shared rule set (load once, reuse until the config tree changes)
# ---------------------------------------------------------------------------


@dataclass
class _RuleSetCacheEntry:
    """One cached rule set plus the config fingerprint it was compiled from."""

    fingerprint: tuple[tuple[str, int, int], ...]
    rule_set: RuleSet


_RULESET_CACHE: dict[str, _RuleSetCacheEntry] = {}


def clear_ruleset_cache() -> None:
    """Drop the shared rule-set cache (tests, and `nightmare config reload`)."""
    _RULESET_CACHE.clear()


def load_rule_set(root: Path | str | None = None) -> RuleSet:
    """Compile the rule set of a config tree, cached per ``(root, YAML mtimes/sizes)``.

    The cache key is the same fingerprint the config loader uses, so editing a
    ``config/rules/*.yaml`` file is picked up on the next call without a restart
    (PLATFORM_ARCHITECTURE §3.4 — "hot reload").

    Raises:
        ConfigError: when ``config/`` is missing or malformed. Callers MUST NOT
            swallow this and fall back to a hard-coded keyword list: a broken
            config has to fail loudly, not silently drop the rules.
    """
    from app.platform.config_loader import config_fingerprint, default_config_root

    root_path = Path(root).expanduser() if root is not None else default_config_root()
    root_path = root_path.resolve()
    cache_key = str(root_path)
    fingerprint = config_fingerprint(root_path)
    cached = _RULESET_CACHE.get(cache_key)
    if cached is not None and cached.fingerprint == fingerprint:
        return cached.rule_set
    rule_set = RuleSet.load(load_config(root_path))
    _RULESET_CACHE[cache_key] = _RuleSetCacheEntry(fingerprint=fingerprint, rule_set=rule_set)
    return rule_set


def findings_to_messages(findings: Iterable[Finding]) -> list[str]:
    """Render findings as human-readable error lines.

    One line per finding: ``"<message> [<rule_id>]"``. The rule id is appended so
    a log line can be traced back to the YAML that produced it (P-3).
    """
    return [f"{finding.message} [{finding.rule_id}]" for finding in findings]
