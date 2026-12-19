"""`gemini` adapter — gọi Gemini API **trực tiếp**, không qua OpenRouter/9router (D-130).

Ba hợp đồng HTTP, lấy từ tài liệu Gemini chính thức (đã đối chiếu 2026-12-17):

``interactions`` — **đường chính** (Google khuyến nghị)
    ``POST {base_url}/v1beta/interactions`` + header ``Api-Revision: 2026-05-20``
    Body text: ``{"model": ..., "input": "..."}`` hoặc ``input: [{"type":"text","text":...}]``
    Body ảnh: ``{"model": ..., "input": [{"type": "text", "text": ...}],
    "response_format": {"type": "image", "background": "transparent",
    "mime_type": "image/png", "aspect_ratio": "1:1", "image_size": "2K"}}``
    Body có schema: ``"response_format": {"type": "text", "mime_type": "application/json",
    "schema": {...}}``
    Kết quả: ``steps[] → type=="model_output" → content[] → type=="text"|"image" → text|data``.
    Ảnh là base64. ``background: "transparent"`` ⇒ PNG RGBA (trong suốt).

``generateContent`` — đường dự phòng
    ``POST {base_url}/v1beta/models/{model}:generateContent``
    Body: ``{"contents": [{"parts": [{"text": ...}]}],
    "systemInstruction": {"parts": [{"text": ...}]},
    "generationConfig": {"responseMimeType": "application/json", "responseSchema": {...}}}``
    Kết quả: ``candidates[0].content.parts[0].text`` — là **JSON string**, phải parse.

``http_json`` không diễn đạt được các envelope này (chỉ 1 pointer + 1 encoding), nên
Mode C có adapter kind riêng thay vì nâng ``http_json`` (đụng FlowKit/Veo).
"""

from __future__ import annotations

import base64
import binascii
import io
import json
import time
from typing import Any, Mapping

from ..contracts import ProviderBadOutput, ProviderError
from .base import http_post_json, join_url

#: Header bắt buộc của Interactions API (đã xác minh 2026-12-17).
INTERACTIONS_API_REVISION = "2026-05-20"


class _InteractionUnsupported(RuntimeError):
    """Interactions API không phục vụ request này ⇒ lùi về `generateContent`.

    Không phải lỗi nghiêm trọng: Google đang dần chuyển model sang Interactions
    API, nên một số model/path chỉ còn một trong hai đường.
    """


def _is_path_unsupported(exc: ProviderError) -> bool:
    """Lỗi này có nghĩa là **đường** không có, không phải request sai.

    Gemini báo 404 với thông điệp kiểu *"not found for API version"* hoặc
    *"Model 'x' not found"* ⇒ thử đường dự phòng. Còn lại (400 payload sai, 429
    throttle, 402 hết quota) thì **không** fallback — che lỗi thật sẽ tốn tiền
    vô ích và che mất nguyên nhân.
    """
    message = str(exc).lower()
    return "not found" in message or "no longer available" in message


class GeminiAdapter:
    """Gọi Gemini API trực tiếp: Interactions API, JSON theo schema, và ảnh base64."""

    kind = "gemini"

    def __init__(
        self,
        provider_id: str,
        *,
        base_url: str = "https://generativelanguage.googleapis.com",
        text_path: str = "/v1beta/interactions",
        image_path: str = "/v1beta/interactions",
        fallback_text_path: str = "/v1beta/models/{model}:generateContent",
        auth: Any = "none",
        timeout_s: float = 120.0,
        text_model: str = "",
        image_model: str = "",
        api_revision: str = INTERACTIONS_API_REVISION,
        response: Mapping[str, Any] | None = None,
        limits: Mapping[str, Any] | None = None,
    ) -> None:
        self.provider_id = provider_id
        self.base_url = base_url
        self.text_path = text_path
        self.image_path = image_path
        self.fallback_text_path = fallback_text_path
        self.auth = auth
        self.timeout_s = float(timeout_s)
        self.text_model = str(text_model)
        self.image_model = str(image_model)
        self.api_revision = str(api_revision)
        self.response = dict(response or {})
        self.limits = dict(limits or {})

    # -- introspection ----------------------------------------------------

    @property
    def endpoint(self) -> str:
        """URL của lời gọi text (không kèm credential)."""
        return join_url(self.base_url, self.text_path.replace("{model}", self.text_model))

    def build_headers(self) -> dict[str, str]:
        from .base import build_auth_headers

        return build_auth_headers(self.auth)

    def _interaction_headers(self) -> dict[str, str]:
        """Header của Interactions API — thêm `Api-Revision` (bắt buộc)."""
        headers = self.build_headers()
        if self.api_revision:
            headers["Api-Revision"] = self.api_revision
        return headers

    # -- text -------------------------------------------------------------

    def generate_json(
        self,
        prompt: str,
        *,
        system_instruction: str = "",
        schema: Mapping[str, Any] | None = None,
        model: str = "",
    ) -> tuple[dict[str, Any], dict[str, Any], str]:
        """Trả về ``(parsed, raw_response, model)`` cho một lời gọi JSON theo schema.

        ``parsed`` là object đã parse; ``raw_response`` là payload **chưa parse** — PO
        xem được nguyên xi cái Gemini trả về (D-134).

        Đường chính là Interactions API; nếu server báo model/path không hợp lệ thì
        lùi về ``generateContent`` (đường cũ vẫn còn sống) — **không** lỗi im lặng.
        """
        target_model = str(model or self.text_model)
        try:
            document = self._post_interaction(
                target_model,
                prompt,
                system_instruction=system_instruction,
                schema=schema,
            )
            text = self._interaction_text(document)
        except _InteractionUnsupported:
            return self._generate_content_json(
                target_model, prompt, system_instruction=system_instruction, schema=schema
            )
        except ProviderError as exc:
            if not _is_path_unsupported(exc):
                raise
            return self._generate_content_json(
                target_model, prompt, system_instruction=system_instruction, schema=schema
            )
        return self._parse_json_text(text), document, target_model

    def _post_interaction(
        self,
        target_model: str,
        prompt: str,
        *,
        system_instruction: str = "",
        schema: Mapping[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Một lời gọi Interactions API (text hoặc text+schema)."""
        payload: dict[str, Any] = {
            "model": target_model,
            "input": [{"type": "text", "text": str(prompt)}],
        }
        if str(system_instruction or "").strip():
            # Interactions API không có `systemInstruction` riêng ⇒ dán vào input.
            payload["input"] = [
                {"type": "text", "text": str(system_instruction)},
                {"type": "text", "text": str(prompt)},
            ]
        if schema:
            payload["response_format"] = {
                "type": "text",
                "mime_type": "application/json",
                "schema": dict(schema),
            }
        url = join_url(self.base_url, self.text_path.replace("{model}", target_model))
        raw = http_post_json(
            url,
            payload,
            headers=self._interaction_headers(),
            timeout_s=self.timeout_s,
            provider_id=self.provider_id,
        )
        return self._decode(raw)

    def _generate_content_json(
        self,
        target_model: str,
        prompt: str,
        *,
        system_instruction: str = "",
        schema: Mapping[str, Any] | None = None,
    ) -> tuple[dict[str, Any], dict[str, Any], str]:
        """Đường dự phòng `generateContent` — envelope `candidates[]`."""
        url = join_url(self.base_url, self.fallback_text_path.replace("{model}", target_model))
        payload: dict[str, Any] = {
            "contents": [{"parts": [{"text": str(prompt)}]}],
        }
        if str(system_instruction or "").strip():
            payload["systemInstruction"] = {"parts": [{"text": str(system_instruction)}]}
        generation: dict[str, Any] = {}
        if schema:
            generation["responseMimeType"] = "application/json"
            generation["responseSchema"] = dict(schema)
        if generation:
            payload["generationConfig"] = generation

        raw = http_post_json(
            url,
            payload,
            headers=self.build_headers(),
            timeout_s=self.timeout_s,
            provider_id=self.provider_id,
        )
        document = self._decode(raw)
        text = self._text_of(document)
        if not text.strip():
            raise ProviderBadOutput(
                f"{self.provider_id}: response không có candidates[0].content.parts[0].text.",
                provider_id=self.provider_id,
            )
        return self._parse_json_text(text), document, target_model

    @staticmethod
    def _parse_json_text(text: str) -> dict[str, Any]:
        """Parse text trả về thành object; text hỏng ⇒ `ProviderBadOutput`."""
        try:
            parsed = json.loads(text)
        except ValueError as exc:
            raise ProviderBadOutput(
                f"gemini: text trả về không phải JSON hợp lệ ({exc}).",
                provider_id="gemini",
            ) from exc
        if not isinstance(parsed, dict):
            raise ProviderBadOutput(
                "gemini: JSON trả về không phải object.",
                provider_id="gemini",
            )
        return parsed

    def generate_text(self, prompt: str, *, system_instruction: str = "", model: str = "") -> tuple[str, dict[str, Any], str]:
        """Trả về ``(text, raw_response, model)`` cho một lời gọi text thuần."""
        target_model = str(model or self.text_model)
        try:
            document = self._post_interaction(
                target_model, prompt, system_instruction=system_instruction
            )
            text = self._interaction_text(document)
        except _InteractionUnsupported:
            return self._generate_content_text(target_model, prompt, system_instruction=system_instruction)
        except ProviderError as exc:
            if not _is_path_unsupported(exc):
                raise
            return self._generate_content_text(target_model, prompt, system_instruction=system_instruction)
        return text, document, target_model

    def _generate_content_text(
        self, target_model: str, prompt: str, *, system_instruction: str = ""
    ) -> tuple[str, dict[str, Any], str]:
        """Đường dự phòng `generateContent` cho text thuần."""
        url = join_url(self.base_url, self.fallback_text_path.replace("{model}", target_model))
        payload: dict[str, Any] = {"contents": [{"parts": [{"text": str(prompt)}]}]}
        if str(system_instruction or "").strip():
            payload["systemInstruction"] = {"parts": [{"text": str(system_instruction)}]}
        raw = http_post_json(
            url,
            payload,
            headers=self.build_headers(),
            timeout_s=self.timeout_s,
            provider_id=self.provider_id,
        )
        document = self._decode(raw)
        return self._text_of(document), document, target_model

    # -- image ------------------------------------------------------------

    def generate_image(
        self,
        prompt: str,
        *,
        model: str = "",
        aspect_ratio: str = "1:1",
        image_size: str = "2K",
        background: str = "transparent",
        mime_type: str = "image/png",
    ) -> tuple[bytes, dict[str, Any], str]:
        """Trả về ``(png_bytes, raw_response, model)`` cho một lời gọi sinh ảnh."""
        target_model = str(model or self.image_model)
        if ":generateContent" in self.image_path:
            return self._generate_content_image(
                prompt,
                target_model=target_model,
                aspect_ratio=aspect_ratio,
                image_size=image_size,
                background=background,
                mime_type=mime_type,
            )
        url = join_url(self.base_url, self.image_path)
        payload = {
            "model": target_model,
            "input": [{"type": "text", "text": str(prompt)}],
            "response_format": {
                "type": "image",
                "background": str(background),
                "mime_type": str(mime_type),
                "aspect_ratio": str(aspect_ratio),
                "image_size": str(image_size),
            },
        }
        raw = http_post_json(
            url,
            payload,
            headers=self._interaction_headers(),
            timeout_s=self.timeout_s,
            provider_id=self.provider_id,
        )
        document = self._decode(raw)
        return self._image_bytes_of(document), document, target_model

    def _generate_content_image(
        self,
        prompt: str,
        *,
        target_model: str,
        aspect_ratio: str,
        image_size: str,
        background: str,
        mime_type: str,
    ) -> tuple[bytes, dict[str, Any], str]:
        """Vertex AI / Google Cloud Console `:generateContent` image generation."""
        effective_prompt = str(prompt).strip()
        want_transparent = str(background).strip().lower() == "transparent"
        if want_transparent:
            effective_prompt = (
                f"{effective_prompt}\n\n"
                "ISOLATION REQUIREMENT: Place the subject cleanly isolated on a flat, uniform, solid pure "
                "chroma-green (#00FF00) studio backdrop with crisp outer ink contours, zero background scenery, "
                "zero floor shadows, and zero green glow on the subject."
            )
        url = join_url(self.base_url, self.image_path.replace("{model}", target_model))
        payload = {
            "contents": [{"role": "user", "parts": [{"text": effective_prompt}]}],
            "generationConfig": {
                "responseModalities": ["IMAGE"],
                "imageConfig": {
                    "aspectRatio": str(aspect_ratio),
                    "imageSize": str(image_size),
                    "imageOutputOptions": {"mimeType": str(mime_type)},
                },
            },
        }
        backoff_schedule = (15.0, 30.0, 45.0, 60.0, 90.0)
        raw: bytes | None = None
        for attempt in range(len(backoff_schedule) + 1):
            try:
                raw = http_post_json(
                    url,
                    payload,
                    headers=self.build_headers(),
                    timeout_s=self.timeout_s,
                    provider_id=self.provider_id,
                )
                break
            except ProviderError as exc:
                msg = str(exc).lower()
                is_transient = (
                    "429" in msg
                    or "resource_exhausted" in msg
                    or "503" in msg
                    or "unavailable" in msg
                )
                if not is_transient or attempt >= len(backoff_schedule):
                    raise
                time.sleep(backoff_schedule[attempt])
        assert raw is not None
        document = self._decode(raw)
        img_bytes = self._candidate_image_bytes_of(document)
        if want_transparent:
            img_bytes = _extract_transparent_rgba(img_bytes)
        return img_bytes, document, target_model

    @staticmethod
    def _candidate_image_bytes_of(document: Mapping[str, Any]) -> bytes:
        candidates = document.get("candidates")
        if not isinstance(candidates, list) or not candidates:
            raise ProviderBadOutput(
                "gemini: generateContent image response không có candidates[].",
                provider_id="gemini",
            )
        for cand in candidates:
            content = cand.get("content") if isinstance(cand, Mapping) else None
            parts = content.get("parts") if isinstance(content, Mapping) else None
            if not isinstance(parts, list):
                continue
            for part in parts:
                if not isinstance(part, Mapping):
                    continue
                inline = part.get("inlineData") or part.get("inline_data")
                if isinstance(inline, Mapping) and isinstance(inline.get("data"), str) and inline["data"]:
                    try:
                        return base64.b64decode(inline["data"], validate=True)
                    except (binascii.Error, ValueError) as exc:
                        raise ProviderBadOutput(
                            f"gemini: inlineData ảnh base64 không giải mã được ({exc}).",
                            provider_id="gemini",
                        ) from exc
        raise ProviderBadOutput(
            "gemini: không tìm thấy inlineData ảnh trong candidates[].content.parts[].",
            provider_id="gemini",
        )

    # -- internals --------------------------------------------------------

    @staticmethod
    def _interaction_text(document: Mapping[str, Any]) -> str:
        """Text của Interactions API: ``steps[]→model_output→content[]→text``.

        `generateContent` trả text ở envelope khác, nên hàm này **chỉ** đọc
        envelope của Interactions API — nếu không thấy ⇒ coi như path không hỗ trợ
        để lùi về đường dự phòng, không đoán.
        """
        steps = document.get("steps")
        if not isinstance(steps, list):
            raise _InteractionUnsupported("response không có steps[]")
        chunks: list[str] = []
        for step in steps:
            if not isinstance(step, Mapping) or step.get("type") != "model_output":
                continue
            content = step.get("content")
            if not isinstance(content, list):
                continue
            for item in content:
                if isinstance(item, Mapping) and item.get("type") == "text":
                    text = item.get("text")
                    if isinstance(text, str):
                        chunks.append(text)
        if not chunks:
            raise _InteractionUnsupported("steps[] không có content[] loại text")
        return "".join(chunks)

    def _decode(self, raw: bytes) -> dict[str, Any]:
        """Parse body của Gemini; body hỏng ⇒ `ProviderBadOutput` (không phải crash)."""
        try:
            document = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as exc:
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

    @staticmethod
    def _text_of(document: Mapping[str, Any]) -> str:
        candidates = document.get("candidates")
        if not isinstance(candidates, list) or not candidates:
            return ""
        first = candidates[0]
        if not isinstance(first, Mapping):
            return ""
        content = first.get("content")
        if not isinstance(content, Mapping):
            return ""
        parts = content.get("parts")
        if not isinstance(parts, list):
            return ""
        chunks: list[str] = []
        for part in parts:
            if isinstance(part, Mapping) and isinstance(part.get("text"), str):
                chunks.append(str(part["text"]))
        return "".join(chunks)

    @staticmethod
    def _image_bytes_of(document: Mapping[str, Any]) -> bytes:
        steps = document.get("steps")
        if not isinstance(steps, list):
            raise ProviderBadOutput(
                "gemini: response không có steps[] (endpoint ảnh trả sai envelope?).",
                provider_id="gemini",
            )
        for step in steps:
            if not isinstance(step, Mapping) or step.get("type") != "model_output":
                continue
            content = step.get("content")
            if not isinstance(content, list):
                continue
            for item in content:
                if not isinstance(item, Mapping) or item.get("type") != "image":
                    continue
                data = item.get("data")
                if not isinstance(data, str) or not data:
                    continue
                try:
                    return base64.b64decode(data, validate=True)
                except (binascii.Error, ValueError) as exc:
                    raise ProviderBadOutput(
                        f"gemini: ảnh base64 không giải mã được ({exc}).",
                        provider_id="gemini",
                    ) from exc
        raise ProviderBadOutput(
            "gemini: không tìm thấy ảnh trong steps[] → model_output → content[] → image → data.",
            provider_id="gemini",
        )


def clean_chroma_green_rgba(raw_bytes: bytes) -> bytes:
    """Remove all chroma-green (#00FF00) background + enclosed pockets, de-spill edges, and zero transparent RGB."""
    import cv2
    import numpy as np
    from PIL import Image

    img = Image.open(io.BytesIO(raw_bytes)).convert("RGBA")
    arr = np.array(img, dtype=np.uint8)
    rgb_u8 = arr[:, :, :3]
    rgb = rgb_u8.astype(np.float32)
    alpha = arr[:, :, 3].copy()

    hsv = cv2.cvtColor(rgb_u8, cv2.COLOR_RGB2HSV)
    hue, sat, val = hsv[:, :, 0], hsv[:, :, 1], hsv[:, :, 2]
    max_rb = np.maximum(rgb[:, :, 0], rgb[:, :, 2])
    green_excess = rgb[:, :, 1] - max_rb

    # Global chroma-green key (removes BOTH outer backdrop AND enclosed green pockets between limbs/hair/smoke)
    # Tight Hue [42..85] + high Sat >= 100 + green_excess >= 42 preserves muted olive/forest clothing completely.
    strong_green = (hue >= 42) & (hue <= 85) & (sat >= 100) & (val >= 55) & (green_excess >= 42.0)
    # Soft chroma-green fringe (semi-green anti-aliased edge or dark smoke over green screen)
    fringe_green = (hue >= 40) & (hue <= 88) & (sat >= 85) & (val >= 35) & (green_excess >= 24.0)

    # Combine existing transparency with global chroma-green removal
    bg_mask = (alpha < 20) | strong_green

    # Also drop fringe pixels directly touching the keyed-out chroma background
    k3 = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (3, 3))
    bg_dilated = cv2.dilate(bg_mask.astype(np.uint8), k3, iterations=2) > 0
    bg_mask = bg_mask | (fringe_green & bg_dilated)

    new_alpha = np.where(bg_mask, 0, alpha).astype(np.uint8)

    # Strong green-spill suppression on a 4px halo around transparent regions
    halo_mask = (new_alpha > 0) & (cv2.dilate(bg_mask.astype(np.uint8), k3, iterations=3) > 0)
    if np.any(halo_mask):
        r_ch = arr[:, :, 0]
        g_ch = arr[:, :, 1]
        b_ch = arr[:, :, 2]
        cap = np.maximum(r_ch, b_ch)
        arr[:, :, 1] = np.where(halo_mask & (g_ch > cap), cap, g_ch)

    # Soft 1px anti-aliased edge feather without re-introducing alpha into keyed regions
    blurred = cv2.GaussianBlur(new_alpha, (3, 3), 0.55)
    new_alpha = np.where(bg_mask, 0, blurred).astype(np.uint8)

    # CRITICAL: zero RGB on all fully transparent pixels so file previews never show green!
    zero_mask = new_alpha == 0
    arr[zero_mask, 0] = 0
    arr[zero_mask, 1] = 0
    arr[zero_mask, 2] = 0
    arr[:, :, 3] = new_alpha

    buf = io.BytesIO()
    Image.fromarray(arr, mode="RGBA").save(buf, format="PNG")
    return buf.getvalue()


def _extract_transparent_rgba(raw_bytes: bytes) -> bytes:
    """Convert a solid/chroma-backdrop RGB image from Vertex AI into a crisp RGBA transparent PNG."""
    import cv2
    import numpy as np
    from PIL import Image

    img = Image.open(io.BytesIO(raw_bytes)).convert("RGBA")
    arr = np.array(img, dtype=np.uint8)
    already_transparent = float((arr[:, :, 3] < 20).mean()) > 0.05

    rgb = arr[:, :, :3].astype(np.float32)
    h, w = rgb.shape[:2]
    corners = np.concatenate(
        [
            rgb[:8, :8].reshape(-1, 3),
            rgb[:8, -8:].reshape(-1, 3),
            rgb[-8:, :8].reshape(-1, 3),
            rgb[-8:, -8:].reshape(-1, 3),
        ],
        axis=0,
    )
    bg_color = np.median(corners, axis=0)
    is_green_screen = bool(bg_color[1] > 140 and bg_color[1] - max(bg_color[0], bg_color[2]) > 50)

    if is_green_screen:
        return clean_chroma_green_rgba(raw_bytes)
    if already_transparent:
        return raw_bytes

    # Non-green uniform solid backdrop fallback (border flood-fill)
    dist = np.linalg.norm(rgb - bg_color, axis=2)
    bg_candidate = (dist < 42.0).astype(np.uint8)
    _, labels = cv2.connectedComponents(bg_candidate, connectivity=4)
    border_labels = set(np.unique(labels[0, :]).tolist())
    border_labels.update(np.unique(labels[h - 1, :]).tolist())
    border_labels.update(np.unique(labels[:, 0]).tolist())
    border_labels.update(np.unique(labels[:, w - 1]).tolist())
    border_labels.discard(0)

    bg_mask = np.isin(labels, list(border_labels))
    alpha = np.where(bg_mask, 0, 255).astype(np.uint8)
    alpha = cv2.GaussianBlur(alpha, (3, 3), 0.6)
    alpha = np.where(bg_mask, 0, alpha).astype(np.uint8)
    zero_mask = alpha == 0
    arr[zero_mask, :3] = 0
    arr[:, :, 3] = alpha

    buf = io.BytesIO()
    Image.fromarray(arr, mode="RGBA").save(buf, format="PNG")
    return buf.getvalue()


__all__ = ["GeminiAdapter", "clean_chroma_green_rgba"]
