"""`http_json` adapter — POST JSON → JSON, read the result by JSON pointer.

Two response shapes are supported:

``binary``
    The endpoint answers with raw bytes (the pointer is ignored).
``json_pointer``
    The endpoint answers with JSON.  The pointer selects either base64 audio or
    a URL to download.

Asynchronous services are declared, not coded: an ``async:`` block turns the
adapter into *submit → poll* without a line of Python per vendor.
"""

from __future__ import annotations

import base64
import binascii
import json
import re
import time
from pathlib import Path
from typing import Any, Callable, Mapping

from ..contracts import ProviderBadOutput, ProviderUnavailable
from .base import (
    build_auth_headers,
    http_get,
    http_post_json,
    join_url,
    render_template,
    resolve_json_pointer,
)


class HttpJsonAdapter:
    """Talks to any endpoint that answers with a JSON envelope."""

    kind = "http_json"

    def __init__(
        self,
        provider_id: str,
        *,
        base_url: str = "",
        path: str = "",
        method: str = "POST",
        auth: Any = "none",
        timeout_s: float = 120.0,
        body: Mapping[str, Any] | None = None,
        response: Mapping[str, Any] | None = None,
        async_block: Mapping[str, Any] | None = None,
        limits: Mapping[str, Any] | None = None,
        sleeper: Callable[[float], None] = time.sleep,
    ) -> None:
        self.provider_id = provider_id
        self.base_url = base_url
        self.path = path
        self.method = (method or "POST").upper()
        self.auth = auth
        self.timeout_s = float(timeout_s)
        self.body = dict(body or {})
        self.response = dict(response or {})
        self.async_block = dict(async_block or {})
        self.limits = dict(limits or {})
        self._sleep = sleeper

    # -- introspection ----------------------------------------------------

    @property
    def endpoint(self) -> str:
        """The full URL this adapter talks to (no credentials)."""
        return join_url(self.base_url, self.path)

    @property
    def response_mode(self) -> str:
        """How the response body is interpreted."""
        return str(self.response.get("mode", "binary"))

    # -- request building -------------------------------------------------

    def build_body(self, context: Mapping[str, Any]) -> dict[str, Any]:
        """Render the declared body template against the request context."""
        return render_template(self.body, context)

    def build_headers(self) -> dict[str, str]:
        """Headers for the request, including the declared auth scheme."""
        return build_auth_headers(self.auth)

    # -- the one operation an adapter has ---------------------------------

    def fetch(self, context: Mapping[str, Any]) -> bytes:
        """Return the audio bytes the endpoint produced."""
        if self.async_block:
            return self._fetch_async(context)
        url = self.endpoint
        raw = http_post_json(
            url,
            self.build_body(context),
            headers=self.build_headers(),
            timeout_s=self.timeout_s,
            provider_id=self.provider_id,
        )
        return self._extract(raw, context)

    def fetch_to_file(self, context: Mapping[str, Any], out_path: Path) -> Path:
        """Fetch the audio bytes and write them to ``out_path``."""
        payload = self.fetch(context)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_bytes(payload)
        return out_path

    # -- internals --------------------------------------------------------

    def _extract(self, raw: bytes, context: Mapping[str, Any]) -> bytes:
        """Turn a raw response into audio bytes according to ``response``."""
        if self.response_mode == "binary":
            if not raw:
                raise ProviderBadOutput(
                    f"{self.provider_id}: endpoint trả về body rỗng.",
                    provider_id=self.provider_id,
                )
            return raw
        try:
            document = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as exc:
            raise ProviderBadOutput(
                f"{self.provider_id}: response không phải JSON hợp lệ ({exc}).",
                provider_id=self.provider_id,
            ) from exc
        pointer = str(self.response.get("audio", ""))
        value = resolve_json_pointer(document, pointer)
        encoding = str(self.response.get("encoding", "base64")).lower()
        if encoding == "base64":
            try:
                return base64.b64decode(str(value), validate=True)
            except (binascii.Error, ValueError) as exc:
                raise ProviderBadOutput(
                    f"{self.provider_id}: audio base64 không giải mã được ({exc}).",
                    provider_id=self.provider_id,
                ) from exc
        if encoding == "url":
            url = str(value)
            headers = self.build_headers()
            if not url.startswith(self.base_url.rstrip("/")):
                # A different host must not receive our credentials.
                headers = {}
            return http_get(
                url,
                headers=headers,
                timeout_s=self.timeout_s,
                provider_id=self.provider_id,
            )
        raise ProviderBadOutput(
            f"{self.provider_id}: response.encoding {encoding!r} không hợp lệ. "
            "Cách sửa: dùng `base64` hoặc `url`."
        )

    def _fetch_async(self, context: Mapping[str, Any]) -> bytes:
        """Submit a job, then poll until the endpoint reports it is done."""
        submit = self.async_block.get("submit") or {}
        poll = self.async_block.get("poll") or {}
        submit_path = str(submit.get("path", self.path))
        submit_url = join_url(self.base_url, submit_path)
        raw = http_post_json(
            submit_url,
            self.build_body(context),
            headers=self.build_headers(),
            timeout_s=self.timeout_s,
            provider_id=self.provider_id,
        )
        try:
            document = __import__("json").loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as exc:
            raise ProviderBadOutput(
                f"{self.provider_id}: response submit không phải JSON hợp lệ ({exc}).",
                provider_id=self.provider_id,
            ) from exc
        id_pointer = str(submit.get("response_id", "$.job_id"))
        job_id = resolve_json_pointer(document, id_pointer)
        return self._poll(str(job_id), poll, context)

    def _poll(self, job_id: str, poll: Mapping[str, Any], context: Mapping[str, Any]) -> bytes:
        """Poll the declared poll endpoint until the job is done."""
        interval_s = float(poll.get("interval_s", 2))
        timeout_s = float(poll.get("timeout_s", self.timeout_s))
        path_template = str(poll.get("path", ""))
        url = join_url(self.base_url, render_template(path_template, {**context, "job_id": job_id}))
        done_when = str(poll.get("done_when", ""))
        audio_pointer = str(poll.get("audio", ""))
        deadline = time.monotonic() + timeout_s
        while True:
            raw = http_get(
                url,
                headers=self.build_headers(),
                timeout_s=min(self.timeout_s, max(1.0, timeout_s)),
                provider_id=self.provider_id,
            )
            try:
                document = json.loads(raw.decode("utf-8"))
            except (UnicodeDecodeError, ValueError) as exc:
                raise ProviderBadOutput(
                    f"{self.provider_id}: response poll không phải JSON hợp lệ ({exc}).",
                    provider_id=self.provider_id,
                ) from exc
            if _matches(document, done_when):
                value = resolve_json_pointer(document, audio_pointer)
                encoding = str(poll.get("encoding", "base64")).lower()
                if encoding == "url":
                    return http_get(
                        str(value),
                        timeout_s=self.timeout_s,
                        provider_id=self.provider_id,
                    )
                try:
                    return base64.b64decode(str(value), validate=True)
                except (binascii.Error, ValueError) as exc:
                    raise ProviderBadOutput(
                        f"{self.provider_id}: audio base64 không giải mã được ({exc}).",
                        provider_id=self.provider_id,
                    ) from exc
            if time.monotonic() >= deadline:
                raise ProviderUnavailable(
                    f"{self.provider_id}: job {job_id} chưa xong sau {timeout_s:.0f}s "
                    f"(poll tại {url}).",
                    provider_id=self.provider_id,
                )
            self._sleep(interval_s)


def _matches(document: Any, done_when: str) -> bool:
    """Evaluate a ``done_when`` expression of the form ``$.status == "done"``."""
    text = (done_when or "").strip()
    if not text:
        return True
    match = re_match_condition(text)
    if match is None:
        return False
    pointer, expected = match
    try:
        actual = resolve_json_pointer(document, pointer)
    except ProviderBadOutput:
        return False
    return str(actual) == expected


def re_match_condition(text: str) -> tuple[str, str] | None:
    """Split ``$.status == "done"`` into (pointer, expected value)."""
    if "==" not in text:
        return None
    pointer, _, expected = text.partition("==")
    pointer = pointer.strip()
    expected = expected.strip().strip('"').strip("'")
    return pointer, expected


__all__ = ["HttpJsonAdapter"]
