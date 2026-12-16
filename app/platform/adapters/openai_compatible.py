"""`openai_compatible` adapter — POST JSON → bytes.

The most common provider shape: VoiceStudio/OmniVoice, OpenAI, LM Studio and
many gateways all accept ``POST {model, input, voice, response_format, speed}``
and answer with raw audio bytes.

The adapter performs **I/O only**: it knows nothing about scenes, DSP or
chunking.  It renders the declared templates, merges ``extra_body`` (where the
vendor-specific knobs such as ``num_step`` live) and writes the bytes out.
"""

from __future__ import annotations

from pathlib import Path
from typing import Any, Mapping

from ..contracts import ProviderBadOutput
from .base import build_auth_headers, http_post_json, join_url, render_template

#: The canonical OpenAI speech request body.  ``body_map`` renames any of them.
DEFAULT_BODY_MAP = {
    "model": "{model}",
    "input": "{text}",
    "voice": "{voice}",
    "response_format": "{format}",
    "speed": "{speed}",
}


class OpenAICompatibleAdapter:
    """Talks to any endpoint that speaks the OpenAI speech API."""

    kind = "openai_compatible"

    def __init__(
        self,
        provider_id: str,
        *,
        base_url: str = "",
        path: str = "",
        method: str = "POST",
        auth: Any = "none",
        timeout_s: float = 120.0,
        extra_body: Mapping[str, Any] | None = None,
        body_map: Mapping[str, str] | None = None,
        response: Mapping[str, Any] | None = None,
        limits: Mapping[str, Any] | None = None,
    ) -> None:
        self.provider_id = provider_id
        self.base_url = base_url
        self.path = path
        self.method = (method or "POST").upper()
        self.auth = auth
        self.timeout_s = float(timeout_s)
        self.extra_body = dict(extra_body or {})
        self.body_map = dict(body_map or DEFAULT_BODY_MAP)
        self.response = dict(response or {})
        self.limits = dict(limits or {})

    # -- introspection ----------------------------------------------------

    @property
    def endpoint(self) -> str:
        """The full URL this adapter talks to (no credentials)."""
        return join_url(self.base_url, self.path)

    # -- request building -------------------------------------------------

    def build_body(self, context: Mapping[str, Any]) -> dict[str, Any]:
        """Build the JSON body: declared ``body_map`` + provider ``extra_body``."""
        body: dict[str, Any] = {}
        for field, template in self.body_map.items():
            value = render_template(template, context)
            if value == "" and field in ("speed",):
                continue
            body[field] = _coerce(value)
        for key, value in self.extra_body.items():
            body[key] = _coerce(value)
        return body

    def build_headers(self) -> dict[str, str]:
        """Headers for the request, including the declared auth scheme."""
        return build_auth_headers(self.auth)

    # -- the one operation an adapter has ---------------------------------

    def fetch(self, context: Mapping[str, Any]) -> bytes:
        """POST the request and return the raw audio bytes.

        Raises:
            ProviderUnavailable / ProviderThrottled / ProviderInvalidInput /
                ProviderQuotaExceeded: classified transport failures.
            ProviderBadOutput: the endpoint answered with an empty body.
        """
        url = self.endpoint
        body = self.build_body(context)
        payload = http_post_json(
            url,
            body,
            headers=self.build_headers(),
            timeout_s=self.timeout_s,
            provider_id=self.provider_id,
        )
        if not payload:
            raise ProviderBadOutput(
                f"{self.provider_id}: endpoint {url} trả về body rỗng.",
                provider_id=self.provider_id,
            )
        return payload

    def fetch_to_file(self, context: Mapping[str, Any], out_path: Path) -> Path:
        """POST the request and write the bytes to ``out_path``."""
        payload = self.fetch(context)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_bytes(payload)
        return out_path


def _coerce(value: Any) -> Any:
    """Keep numbers/numbers-as-text typed as numbers in the JSON body."""
    if isinstance(value, str):
        text = value.strip()
        if text and (text.lstrip("-").replace(".", "", 1).isdigit()):
            try:
                return float(text) if "." in text else int(text)
            except ValueError:  # pragma: no cover - defensive
                return value
    return value


__all__ = ["DEFAULT_BODY_MAP", "OpenAICompatibleAdapter"]
