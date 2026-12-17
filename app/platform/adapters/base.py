"""Shared plumbing for the three adapter kinds.

Everything here is *transport* level: URL building, auth headers, JSON pointer
resolution, placeholder substitution and HTTP error classification.  No adapter
in this package knows what a scene, an EDL or a DSP chain is.
"""

from __future__ import annotations

import json
import re
from typing import Any, Mapping, Sequence
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

from ..contracts import (
    ProviderBadOutput,
    ProviderError,
    ProviderInvalidInput,
    ProviderQuotaExceeded,
    ProviderThrottled,
    ProviderUnavailable,
)

#: Placeholders an adapter may interpolate into a path, a body template or an argv.
TEMPLATE_FIELDS = (
    "text",
    "voice",
    "speed",
    "model",
    "format",
    "out",
    "language",
    "seed",
    "job_id",
)

_TEMPLATE_PATTERN = re.compile(r"\{(" + "|".join(TEMPLATE_FIELDS) + r")\}")

#: JSON pointer subset used by the `http_json` adapter: ``$.a.b[0].c``.
_JSON_POINTER_PATTERN = re.compile(r"^\$((?:\.[A-Za-z0-9_-]+|\[\d+\])*)$")


class TemplateContext(dict):
    """Placeholder values available to templates."""

    def missing(self, key: str) -> str:  # pragma: no cover - defensive
        return ""


def render_template(value: Any, context: Mapping[str, Any]) -> Any:
    """Substitute ``{placeholder}`` markers inside strings, recursively."""
    if isinstance(value, str):
        return _TEMPLATE_PATTERN.sub(lambda match: str(context.get(match.group(1), "")), value)
    if isinstance(value, Mapping):
        return {key: render_template(item, context) for key, item in value.items()}
    if isinstance(value, list):
        return [render_template(item, context) for item in value]
    return value


def join_url(base_url: str, path: str) -> str:
    """Join a base URL and a path without doubling or dropping the slash."""
    base = (base_url or "").rstrip("/")
    suffix = path or ""
    if not suffix:
        return base
    if not suffix.startswith("/"):
        suffix = "/" + suffix
    return base + suffix


def resolve_json_pointer(document: Any, pointer: str) -> Any:
    """Read a value out of a JSON document using a ``$.a.b[0]`` pointer.

    Raises:
        ProviderBadOutput: when the pointer is malformed or the path is absent.
    """
    text = (pointer or "").strip()
    if not _JSON_POINTER_PATTERN.match(text):
        raise ProviderBadOutput(
            f"JSON pointer {pointer!r} không hợp lệ (cần dạng $.a.b[0]). "
            "Cách sửa: khai báo pointer theo RFC 6901, ví dụ `$.data.audio_base64`."
        )
    current = document
    for token in re.findall(r"\.([A-Za-z0-9_-]+)|\[(\d+)\]", text[1:]):
        key, index = token
        try:
            if key:
                if not isinstance(current, Mapping):
                    raise TypeError(f"{key!r} không phải key của một object")
                current = current[key]
            else:
                if not isinstance(current, Sequence) or isinstance(current, (str, bytes)):
                    raise TypeError(f"[{index}] không áp dụng cho {type(current).__name__}")
                current = current[int(index)]
        except (KeyError, IndexError, TypeError) as exc:
            raise ProviderBadOutput(
                f"JSON pointer {pointer!r} không tìm thấy trong response ({exc}). "
                "Cách sửa: kiểm tra lại cấu trúc response và sửa pointer trong config."
            ) from exc
    return current


def build_auth_headers(auth: Any) -> dict[str, str]:
    """Translate the declared ``auth`` block into request headers."""
    if not auth or auth == "none":
        return {}
    if isinstance(auth, str):
        raise ProviderError(
            f"auth {auth!r} không hợp lệ. Cách sửa: dùng `none`, "
            "`{type: bearer, token: ...}` hoặc `{type: header, name: ..., value: ...}`."
        )
    if not isinstance(auth, Mapping):
        raise ProviderError("auth phải là mapping hoặc chuỗi `none`.")
    auth_type = str(auth.get("type", "")).lower()
    if auth_type == "bearer":
        token = str(auth.get("token", ""))
        return {"Authorization": f"Bearer {token}"} if token else {}
    if auth_type == "header":
        name = str(auth.get("name", ""))
        value = str(auth.get("value", ""))
        return {name: value} if name else {}
    raise ProviderError(
        f"auth.type {auth_type!r} không hợp lệ. Cách sửa: dùng `bearer` hoặc `header`."
    )


def classify_http_error(exc: HTTPError, *, provider_id: str = "", endpoint: str = "") -> ProviderError:
    """Map an HTTP failure onto the error taxonomy of `TTS_PROVIDER_SPEC` §8."""
    code = int(exc.code)
    detail = ""
    try:
        detail = exc.read().decode("utf-8", errors="replace")[:500]
    except Exception:  # pragma: no cover - body already consumed / unreadable
        detail = ""
    message = f"HTTP {code} từ {endpoint or provider_id}"
    if detail:
        message = f"{message}: {detail}"
    if code == 429:
        return ProviderThrottled(message, provider_id=provider_id)
    if code in (402, 403):
        return ProviderQuotaExceeded(message, provider_id=provider_id)
    if code == 400:
        return ProviderInvalidInput(message, provider_id=provider_id)
    if 400 <= code < 500:
        return ProviderInvalidInput(message, provider_id=provider_id)
    return ProviderUnavailable(message, provider_id=provider_id)


def http_post_json(
    url: str,
    payload: Any,
    *,
    headers: Mapping[str, str] | None = None,
    timeout_s: float = 120.0,
    provider_id: str = "",
) -> bytes:
    """POST a JSON payload and return the raw response bytes."""
    data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    request_headers = {"Content-Type": "application/json", "User-Agent": "NightmareStudio/1.0"}
    request_headers.update(dict(headers or {}))
    request = Request(url, data=data, headers=request_headers, method="POST")
    try:
        with urlopen(request, timeout=timeout_s) as response:
            return response.read()
    except HTTPError as exc:
        raise classify_http_error(exc, provider_id=provider_id, endpoint=url) from exc
    except (URLError, TimeoutError, OSError) as exc:
        raise ProviderUnavailable(
            f"Không kết nối được {url}: {exc}", provider_id=provider_id
        ) from exc


def http_get(
    url: str,
    *,
    headers: Mapping[str, str] | None = None,
    timeout_s: float = 120.0,
    provider_id: str = "",
) -> bytes:
    """GET a URL and return the raw response bytes."""
    request = Request(url, headers=dict(headers or {}), method="GET")
    try:
        with urlopen(request, timeout=timeout_s) as response:
            return response.read()
    except HTTPError as exc:
        raise classify_http_error(exc, provider_id=provider_id, endpoint=url) from exc
    except (URLError, TimeoutError, OSError) as exc:
        raise ProviderUnavailable(
            f"Không kết nối được {url}: {exc}", provider_id=provider_id
        ) from exc


def adapter_kwargs(
    kind: str,
    provider_id: str,
    spec: Mapping[str, Any],
    limits: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    """Build the constructor kwargs for one adapter kind.

    Each kind only accepts what it actually uses — a ``command`` adapter has
    no base URL, and passing one would be a ``TypeError`` at construction time.
    """
    limits = dict(limits or spec.get("limits") or {})
    timeout_s = float(spec.get("timeout_s", limits.get("timeout_s", 120.0)) or 120.0)
    common: dict[str, Any] = {"provider_id": provider_id, "timeout_s": timeout_s}
    if kind == "openai_compatible":
        common.update(
            {
                "base_url": str(spec.get("base_url", "")),
                "path": str(spec.get("path", "")),
                "method": str(spec.get("method", "POST")),
                "auth": spec.get("auth", "none"),
                "extra_body": dict(spec.get("extra_body") or {}),
                "body_map": dict(spec.get("body_map") or {}),
                "response": dict(spec.get("response") or {}),
                "limits": limits,
            }
        )
    elif kind == "http_json":
        common.update(
            {
                "base_url": str(spec.get("base_url", "")),
                "path": str(spec.get("path", "")),
                "method": str(spec.get("method", "POST")),
                "auth": spec.get("auth", "none"),
                "body": dict(spec.get("body") or {}),
                "response": dict(spec.get("response") or {}),
                "async_block": dict(spec.get("async") or {}),
                "limits": limits,
            }
        )
    elif kind == "command":
        common.update(
            {
                "argv": tuple(spec.get("argv") or ()),
                "stdin": spec.get("stdin"),
                "response": dict(spec.get("response") or {}),
                "limits": limits,
            }
        )
    elif kind == "gemini":
        common.update(
            {
                "base_url": str(spec.get("base_url", "")),
                "text_path": str(spec.get("text_path", "/v1beta/interactions")),
                "image_path": str(spec.get("image_path", "/v1beta/interactions")),
                "fallback_text_path": str(
                    spec.get("fallback_text_path", "/v1beta/models/{model}:generateContent")
                ),
                "auth": spec.get("auth", "none"),
                "text_model": str(spec.get("text_model", "")),
                "image_model": str(spec.get("image_model", "")),
                "api_revision": str(spec.get("api_revision", "2026-05-20")),
                "response": dict(spec.get("response") or {}),
                "limits": limits,
            }
        )
    elif kind == "router_text":
        common.update(
            {
                "base_url": str(spec.get("base_url", "")),
                "path": str(spec.get("path", "/chat/completions")),
                "auth": spec.get("auth", "none"),
                "text_model": str(spec.get("text_model", "")),
                "fallback_model": str(spec.get("fallback_model", "")),
                "max_tokens": int(spec.get("max_tokens", 0) or 0),
                "max_retries": int(spec.get("max_retries", 3) or 3),
                "retry_delay_seconds": float(spec.get("retry_delay_seconds", 15.0) or 15.0),
                "response": dict(spec.get("response") or {}),
                "limits": limits,
            }
        )
    return common


__all__ = [
    "TEMPLATE_FIELDS",
    "TemplateContext",
    "adapter_kwargs",
    "build_auth_headers",
    "classify_http_error",
    "http_get",
    "http_post_json",
    "join_url",
    "render_template",
    "resolve_json_pointer",
]
