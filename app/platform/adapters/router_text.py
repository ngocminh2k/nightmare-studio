"""`router_text` adapter — LLM **text** qua 9Router (D-143).

Mode C chia 2 loại việc:

* **Text** (viết lời, chia scene, chỉ đạo diễn xuất, lập EDL) ⇒ đi qua **9Router**
  (OpenAI-compatible). Rẻ, có nhiều model để đổi, không tốn credit Gemini.
* **Ảnh** (bộ nhân vật + nền) ⇒ đi **thẳng** Gemini API (`gemini` adapter).

Lý do tách: 9Router là chat-completion — **không** có `responseSchema` như
Gemini. Nên JSON theo schema ở đây được ép bằng **prompt**, rồi parse + kiểm
tra shape. Còn Gemini thì ép bằng `response_format.schema` (chắc chắn hơn) —
vì vậy text của Gemini vẫn đáng dùng khi cần schema chặt.

Adapter này **không** thêm dependency: dùng lại `http_post_json` + `build_auth_headers`.
"""

from __future__ import annotations

import json
import time
from typing import Any, Mapping

from ..contracts import ProviderBadOutput, ProviderError, ProviderUnavailable
from .base import build_auth_headers, http_post_json


class RouterTextAdapter:
    """Gọi 9Router (OpenAI-compatible) để sinh text hoặc JSON theo schema."""

    kind = "router_text"

    def __init__(
        self,
        provider_id: str,
        *,
        base_url: str = "http://localhost:20128/v1",
        path: str = "/chat/completions",
        auth: Any = "none",
        timeout_s: float = 600.0,
        text_model: str = "",
        fallback_model: str = "",
        max_tokens: int = 0,
        max_retries: int = 3,
        retry_delay_seconds: float = 15.0,
        response: Mapping[str, Any] | None = None,
        limits: Mapping[str, Any] | None = None,
    ) -> None:
        self.provider_id = provider_id
        self.base_url = base_url
        self.path = path
        self.auth = auth
        self.timeout_s = float(timeout_s)
        self.text_model = str(text_model)
        self.fallback_model = str(fallback_model)
        self.max_tokens = int(max_tokens)
        self.max_retries = max(1, int(max_retries))
        self.retry_delay_seconds = float(retry_delay_seconds)
        self.response = dict(response or {})
        self.limits = dict(limits or {})

    # -- introspection ----------------------------------------------------

    @property
    def endpoint(self) -> str:
        """URL của lời gọi (không kèm credential)."""
        return f"{self.base_url.rstrip('/')}{self.path}"

    def build_headers(self) -> dict[str, str]:
        return build_auth_headers(self.auth)

    def _models_to_try(self) -> list[str]:
        """Model chính trước, model dự phòng sau — bỏ trùng."""
        candidates = [self.text_model, self.fallback_model]
        return [m for i, m in enumerate(candidates) if m and m not in candidates[:i]]

    # -- calls ------------------------------------------------------------

    def generate_text(
        self,
        prompt: str,
        *,
        system_instruction: str = "",
        model: str = "",
    ) -> tuple[str, dict[str, Any], str]:
        """Trả về ``(text, raw_response, model)`` cho một lời gọi text thuần.

        Thử model chính trước, model dự phòng sau; mỗi model thử tới
        `max_retries` lần. 9Router hay trả 503 khi upstream model chết — đó là
        lỗi **tạm thời**, nên retry + đổi model là đúng (không phải lỗi cấu
        hình ⇒ không ném lỗi ngay).
        """
        target_model = str(model or self.text_model)
        if model:
            models = [target_model]
        else:
            models = self._models_to_try()

        last_error: Exception | None = None
        for candidate in models:
            for attempt in range(self.max_retries):
                try:
                    return self._request(candidate, prompt, system_instruction)
                except ProviderBadOutput as exc:
                    # Model trả về thứ không đọc được (JSON hỏng, rỗng). Nếu có
                    # model dự phòng ⇒ thử model đó; **không** có ⇒ retry cùng
                    # model (PO 2026-12-18: `minh` là model DUY NHẤT).
                    last_error = exc
                    break
                except ProviderError as exc:
                    last_error = exc
                    if exc.kind == "invalid_input":
                        break  # Request sai ⇒ thử model khác cũng bị.
                except Exception as exc:  # URLError, timeout, lỗi mạng
                    last_error = exc
                if attempt + 1 < self.max_retries:
                    time.sleep(self.retry_delay_seconds * (2**attempt))
        raise ProviderUnavailable(
            f"{self.provider_id}: 9Router không trả lời sau khi thử "
            f"{len(models)} model × {self.max_retries} lần ({last_error}).",
            provider_id=self.provider_id,
        )

    def _request(self, target_model: str, prompt: str, system_instruction: str) -> tuple[str, dict[str, Any], str]:
        """Một lần gọi chat-completion; không retry (vòng lặp ở trên lo)."""
        messages: list[dict[str, str]] = []
        if str(system_instruction or "").strip():
            messages.append({"role": "system", "content": str(system_instruction)})
        messages.append({"role": "user", "content": str(prompt)})

        payload: dict[str, Any] = {
            "model": target_model,
            "messages": messages,
            # Bắt buộc `stream: True`: 9Router đặt `headersTimeout=60s` cho
            # upstream — gọi `stream: False` khiến upstream giữ header tới khi
            # sinh xong toàn bộ JSON (>60s) ⇒ 9Router cắt 502 liên tục.
            "stream": True,
        }
        if self.max_tokens > 0:
            payload["max_tokens"] = self.max_tokens

        raw = http_post_json(
            self.endpoint,
            payload,
            headers=self.build_headers(),
            timeout_s=self.timeout_s,
            provider_id=self.provider_id,
        )
        document = self._decode(raw)
        return self._content_of(document), document, target_model

    def generate_json(
        self,
        prompt: str,
        *,
        system_instruction: str = "",
        schema: Mapping[str, Any] | None = None,
        model: str = "",
    ) -> tuple[dict[str, Any], dict[str, Any], str]:
        """Trả về ``(parsed, raw_response, model)`` cho JSON theo schema.

        9Router không có `responseSchema` ⇒ schema được **ép bằng prompt**. Model
        có thể trả về JSON bọc markdown ⇒ ta cắt bọc rồi parse; parse lỗi ⇒
        **thử model khác** (lỗi JSON là lỗi của *model*, không phải của
        request — đo thật 2026-12-18: `laguna` trả JSON hỏng 2 lần liên tiếp
        với cùng 1 prompt, còn `oc/hy4-flash-free` trả JSON sạch).

        Hết model mà vẫn hỏng ⇒ `ProviderBadOutput` (không đoán, không trả
        object rỗng).
        """
        schema = dict(schema or {})
        json_prompt = (
            f"{prompt}\n\n"
            "Trả về DUY NHẤT một JSON object đúng theo schema sau. "
            "Không thêm chú thích, không bọc markdown, không thêm field ngoài schema.\n"
            f"Schema: {json.dumps(schema, ensure_ascii=False)}"
        )
        effective_system = (
            f"{system_instruction}\n\nBạn là bộ phận sáng tạo của Nightmare Studio. Chỉ trả về JSON hợp lệ."
        ).strip()

        text, raw, used_model = self.generate_text(
            json_prompt,
            system_instruction=effective_system,
            model=model,
        )
        try:
            return self._parse_json_text(text), raw, used_model
        except ProviderBadOutput as exc:
            # JSON hỏng ⇒ **retry** (PO 2026-12-18: `minh` là model DUY NHẤT —
            # không có model dự phòng, đổi model là không được).
            # Nếu cấu hình **có** model dự phòng thì thử model đó trước.
            others = [m for m in self._models_to_try() if m != used_model]
            last: Exception = exc
            for other in others:
                try:
                    alt_text, alt_raw, alt_model = self.generate_text(
                        json_prompt,
                        system_instruction=effective_system,
                        model=other,
                    )
                    return self._parse_json_text(alt_text), alt_raw, alt_model
                except ProviderBadOutput as alt_exc:
                    last = alt_exc
            # Không có model dự phòng ⇒ retry cùng model (giữ đúng giọng).
            for attempt in range(self.max_retries):
                try:
                    retry_text, retry_raw, retry_model = self.generate_text(
                        json_prompt,
                        system_instruction=effective_system,
                        model=model,
                    )
                    return self._parse_json_text(retry_text), retry_raw, retry_model
                except ProviderBadOutput as retry_exc:
                    last = retry_exc
                if attempt + 1 < self.max_retries:
                    time.sleep(self.retry_delay_seconds * (2**attempt))
            raise ProviderBadOutput(
                f"{self.provider_id}: model {used_model!r} không trả JSON hợp lệ "
                f"sau {self.max_retries} lần thử: {last}",
                provider_id=self.provider_id,
            ) from last

    # -- internals --------------------------------------------------------

    def _decode(self, raw: bytes) -> dict[str, Any]:
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise ProviderBadOutput(
                f"{self.provider_id}: response không phải UTF-8 hợp lệ ({exc}).",
                provider_id=self.provider_id,
            ) from exc
        stripped = text.lstrip()
        if stripped.startswith("data:") or "\ndata:" in text:
            return self._decode_sse(text)
        try:
            document = json.loads(text)
        except ValueError as exc:
            raise ProviderBadOutput(
                f"{self.provider_id}: response không phải JSON hợp lệ ({exc}).",
                provider_id=self.provider_id,
            ) from exc
        if not isinstance(document, dict):
            raise ProviderBadOutput(
                f"{self.provider_id}: response JSON không phải object.",
                provider_id=self.provider_id,
            )
        return document

    def _decode_sse(self, text: str) -> dict[str, Any]:
        """Ghép SSE chunks (`data: {...}`) thành object chat-completion chuẩn."""
        chunks: list[str] = []
        used_model = ""
        finish_reason = ""
        usage: dict[str, Any] = {}
        seen_event = False
        for raw_line in text.splitlines():
            line = raw_line.strip()
            if not line.startswith("data:"):
                continue
            payload = line[5:].strip()
            if not payload or payload == "[DONE]":
                continue
            try:
                event = json.loads(payload)
            except ValueError:
                continue
            if not isinstance(event, dict):
                continue
            seen_event = True
            if event.get("error"):
                raise ProviderUnavailable(
                    f"{self.provider_id}: upstream SSE error ({event['error']}).",
                    provider_id=self.provider_id,
                )
            if event.get("model") and not used_model:
                used_model = str(event["model"])
            if isinstance(event.get("usage"), Mapping):
                usage = dict(event["usage"])
            for choice in event.get("choices") or ():
                if not isinstance(choice, Mapping):
                    continue
                delta = choice.get("delta")
                if isinstance(delta, Mapping):
                    piece = delta.get("content")
                    if isinstance(piece, str) and piece:
                        chunks.append(piece)
                message = choice.get("message")
                if isinstance(message, Mapping):
                    piece = message.get("content")
                    if isinstance(piece, str) and piece:
                        chunks.append(piece)
                if choice.get("finish_reason"):
                    finish_reason = str(choice["finish_reason"])
        if not seen_event:
            raise ProviderBadOutput(
                f"{self.provider_id}: SSE stream không chứa event hợp lệ.",
                provider_id=self.provider_id,
            )
        result: dict[str, Any] = {
            "model": used_model,
            "choices": [
                {
                    "index": 0,
                    "message": {"role": "assistant", "content": "".join(chunks)},
                    "finish_reason": finish_reason or "stop",
                }
            ],
        }
        if usage:
            result["usage"] = usage
        return result

    @staticmethod
    def _content_of(document: Mapping[str, Any]) -> str:
        """Text trong `choices[0].message.content` (chat-completion)."""
        choices = document.get("choices")
        if not isinstance(choices, list) or not choices:
            return ""
        first = choices[0]
        if not isinstance(first, Mapping):
            return ""
        message = first.get("message")
        if not isinstance(message, Mapping):
            return ""
        content = message.get("content")
        return content if isinstance(content, str) else ""

    @staticmethod
    def _parse_json_text(text: str) -> dict[str, Any]:
        """Cắt bọc markdown rồi parse; lỗi ⇒ `ProviderBadOutput`."""
        cleaned = text.strip()
        for fence in ("```json", "```JSON", "```"):
            if cleaned.startswith(fence):
                cleaned = cleaned[len(fence) :]
                break
        if cleaned.endswith("```"):
            cleaned = cleaned[:-3]
        cleaned = cleaned.strip()
        if not cleaned:
            raise ProviderBadOutput(
                "router_text: model trả về nội dung rỗng.",
                provider_id="router_text",
            )
        try:
            # `minh` (9Router) đôi khi trả newline/tab thô bên trong string JSON.
            # strict=False vẫn kiểm tra cấu trúc JSON nhưng chấp nhận ký tự điều
            # khiển trong string — nội dung vẫn đọc được, không nên chặn cả tập.
            parsed = json.loads(cleaned, strict=False)
        except ValueError as exc:
            raise ProviderBadOutput(
                f"router_text: model không trả về JSON hợp lệ ({exc}).",
                provider_id="router_text",
            ) from exc
        if not isinstance(parsed, dict):
            raise ProviderBadOutput(
                "router_text: JSON trả về không phải object.",
                provider_id="router_text",
            )
        return parsed


__all__ = ["RouterTextAdapter"]
