"""Mode C — code + LLM gọi Gemini API **trực tiếp** (D-129…D-142).

Mode C lấy nguyên luồng của Mode B nhưng **cụ thể hoá** thành 8 bước, và
thay phần việc của AI Agent bằng **code + LLM**: chính pipeline gọi Gemini
(`generativelanguage.googleapis.com`), **không** qua OpenRouter/9router.

8 bước:

============  ====================  ======================  ==========================
#             Bước                  Gọi Gemini?             Ghi vào
============  ====================  ======================  ==========================
①             extract_beats         ✅ text                 episodes.script_draft
②             write_script          ✅ text (JSON schema)    episodes.script_final
③             build_storyboard      ✅ text (JSON schema)    episodes.storyboard_json
④             direct_acting         ✅ text (JSON schema)    acting_directions
⑤             make_art_set          ✅ image (nhiều lần)     assets + characters
⑥             make_scene_specs      ✅ text (JSON schema)    scene_specs
⑦             render_clips          ❌ (HyperFrames)         clips/*.mp4
⑧             assemble              ✅ text (EDL)            final_no_voiceover.mp4
============  ====================  ======================  ==========================

Mỗi lời gọi đều **ghi trace** vào `llm_call_traces` (D-134): payload gửi đi,
payload nhận về (raw, chưa parse), kết quả parse, lỗi, thời gian. PO xem
được chính xác Mode C gửi gì cho LLM và LLM trả về gì.

Lỗi Gemini ⇒ `blocked_reason` + `resume()` được (D-135). **Không** fallback
im lặng, **không** sinh media giả (AGENTS §4.1).

Prompt là **dữ liệu** ở `config/prompt/mode_c.yaml` (D-96) — module này chỉ là
evaluator, không hardcode từ khoá nội dung.
"""

from __future__ import annotations

import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Mapping

import yaml

from .platform.adapters.gemini import GeminiAdapter
from .platform.contracts import ProviderError

#: Prompt config của Mode C (D-96 — luật là dữ liệu, không phải code).
DEFAULT_MODE_C_PROMPT_PATH = (
    Path(__file__).resolve().parents[1] / "config" / "prompt" / "mode_c.yaml"
)


class ModeCBlocked(RuntimeError):
    """Mode C bị chặn (quota/throttle) — episode được `resume()` được (D-135)."""

    blocked_reason = "gemini_quota"


class ModeCContractError(ValueError):
    """Gemini trả về không khớp schema mà code mong đợi (D-135)."""


# ---------------------------------------------------------------------------
# Schema JSON cho từng bước — Gemini `responseSchema` dùng type uppercase.
# ---------------------------------------------------------------------------

BEATS_SCHEMA: dict[str, Any] = {
    "type": "OBJECT",
    "properties": {
        "beats": {
            "type": "ARRAY",
            "items": {
                "type": "OBJECT",
                "properties": {
                    "beat": {"type": "STRING"},
                    "tension": {"type": "NUMBER"},
                },
                "required": ["beat"],
            },
        }
    },
    "required": ["beats"],
}

SCRIPT_SCHEMA: dict[str, Any] = {
    "type": "OBJECT",
    "properties": {
        "title": {"type": "STRING"},
        "script": {"type": "STRING"},
    },
    "required": ["script"],
}

STORYBOARD_SCHEMA: dict[str, Any] = {
    "type": "OBJECT",
    "properties": {
        "scenes": {
            "type": "ARRAY",
            "items": {
                "type": "OBJECT",
                "properties": {
                    "number": {"type": "INTEGER"},
                    "narration": {"type": "STRING"},
                    "story_beat": {"type": "STRING"},
                    "visual_description": {"type": "STRING"},
                    "shot_type": {"type": "STRING"},
                    "target_duration_seconds": {"type": "NUMBER"},
                    "subject": {"type": "STRING"},
                    "environment": {"type": "STRING"},
                },
                "required": ["number", "narration", "visual_description"],
            },
        }
    },
    "required": ["scenes"],
}

ACTING_SCHEMA: dict[str, Any] = {
    "type": "OBJECT",
    "properties": {
        "summary": {"type": "STRING"},
        "scenes": {
            "type": "ARRAY",
            "items": {
                "type": "OBJECT",
                "properties": {
                    "scene_number": {"type": "INTEGER"},
                    "subject_type": {"type": "STRING"},
                    "rig_mode": {"type": "STRING"},
                    "motivation": {"type": "STRING"},
                    "action": {"type": "STRING"},
                    "active_joints": {"type": "ARRAY", "items": {"type": "STRING"}},
                    "motions": {"type": "ARRAY", "items": {"type": "STRING"}},
                    "required_action_asset": {"type": "STRING"},
                    "template_hint": {"type": "STRING"},
                    "notes": {"type": "STRING"},
                },
                "required": ["scene_number", "subject_type", "rig_mode"],
            },
        },
    },
    "required": ["scenes"],
}

ART_SET_SCHEMA: dict[str, Any] = {
    "type": "OBJECT",
    "properties": {
        "assets": {
            "type": "ARRAY",
            "items": {
                "type": "OBJECT",
                "properties": {
                    "kind": {"type": "STRING"},
                    "label": {"type": "STRING"},
                    "prompt": {"type": "STRING"},
                },
                "required": ["kind", "label", "prompt"],
            },
        }
    },
    "required": ["assets"],
}

SCENE_SPEC_SCHEMA: dict[str, Any] = {
    "type": "OBJECT",
    "properties": {
        "specs": {
            "type": "ARRAY",
            "items": {
                "type": "OBJECT",
                "properties": {
                    "scene_number": {"type": "INTEGER"},
                    "template": {"type": "STRING"},
                    "duration_seconds": {"type": "NUMBER"},
                    "assets": {
                        "type": "OBJECT",
                        "properties": {
                            "background": {"type": "STRING"},
                            "character": {"type": "STRING"},
                            "prop": {"type": "STRING"},
                        },
                    },
                    "variables": {"type": "OBJECT"},
                },
                "required": ["scene_number", "template"],
            },
        }
    },
    "required": ["specs"],
}

EDL_SCHEMA: dict[str, Any] = {
    "type": "OBJECT",
    "properties": {
        "edl": {
            "type": "ARRAY",
            "items": {
                "type": "OBJECT",
                "properties": {
                    "scene_number": {"type": "INTEGER"},
                    "start_seconds": {"type": "NUMBER"},
                    "end_seconds": {"type": "NUMBER"},
                    "playback_rate": {"type": "NUMBER"},
                    "transition": {"type": "STRING"},
                },
                "required": ["scene_number", "start_seconds", "end_seconds"],
            },
        }
    },
    "required": ["edl"],
}


# ---------------------------------------------------------------------------
# Hợp đồng gọi Gemini — 1 hàm duy nhất cho 4 bước text (D-133).
# ---------------------------------------------------------------------------


class GeminiBridge:
    """Cầu nối LLM cho Mode C: gọi + ghi trace + chuyển lỗi thành block resume được.

    **Chia 2 đường (D-143):**

    * **Text** (bước ①②③④⑧) ⇒ `text_adapter` — 9Router (OpenAI-compatible). Rẻ,
      nhiều model để đổi, không tốn credit Gemini.
    * **Ảnh** (bước ⑤) ⇒ `image_adapter` — Gemini API **trực tiếp**.

    `text_adapter` mặc định là Gemini adapter (nếu không truyền router) — nhưng cấu
    hình chuẩn của Mode C dùng 9Router cho text. Cả hai đều ghi trace giống nhau,
    nên PO vẫn xem được "gửi gì / nhận về gì" của mọi lời gọi (D-134).
    """

    def __init__(
        self,
        adapter: GeminiAdapter,
        *,
        repository: Any,
        episode_id: str,
        project_id: str = "",
        tracer: Callable[..., Any] | None = None,
        text_adapter: Any | None = None,
    ) -> None:
        self.adapter = adapter
        self.text_adapter = text_adapter
        self.repository = repository
        self.episode_id = episode_id
        self.project_id = project_id
        self._trace = tracer or getattr(repository, "record_llm_call", None)
        #: Ghi lại mỗi lần phải lùi về Gemini vì 9Router hỏng (PO thấy trong trace).
        self.fallback_notices: list[str] = []

    @property
    def _text(self) -> Any:
        """Adapter phục vụ lời gọi **text** (9Router nếu có, không thì Gemini)."""
        return self.text_adapter or self.adapter

    def _text_call(self, method: str, *args: Any, **kwargs: Any) -> Any:
        """Gọi adapter text; nếu 9Router hỏng hẳn ⇒ lùi về Gemini.

        9Router là hạ tầng ngoài — nó có thể hết credential hoặc upstream chết.
        Lùi về Gemini (đã ép schema bằng `response_format.schema` ⇒ chắc hơn)
        giữ Mode C chạy được, đổi lại tốn credit Gemini — nên **luôn ghi lại
        việc lùi** trong trace để PO thấy.
        """
        adapter = self._text
        try:
            return getattr(adapter, method)(*args, **kwargs)
        except ProviderError as exc:
            if adapter is self.adapter:
                raise
            self.fallback_notices.append(f"{adapter.kind}: {exc}")
            return getattr(self.adapter, method)(*args, **kwargs)

    def _fallback_note(self, since: int) -> str:
        """Ghi chú lần lùi về Gemini (nếu có) để PO thấy trong trace."""
        notices = self.fallback_notices[since:]
        if not notices:
            return ""
        return "FALLBACK: " + " | ".join(notices)

    # -- text -------------------------------------------------------------

    def generate_json(
        self,
        step: str,
        prompt: str,
        *,
        system_instruction: str = "",
        schema: Mapping[str, Any] | None = None,
        model: str = "",
    ) -> dict[str, Any]:
        """Một lời gọi LLM JSON theo schema; trả về object đã parse.

        Ghi 1 dòng `llm_call_traces` bất kể thành công hay lỗi (D-134).
        """
        adapter = self._text
        request_payload = {
            "kind": getattr(adapter, "kind", "gemini"),
            "model": model or getattr(adapter, "text_model", ""),
            "prompt": prompt,
            "system_instruction": system_instruction,
            "schema": dict(schema or {}),
        }
        started = time.monotonic()
        fallback_before = len(self.fallback_notices)
        try:
            parsed, raw, used_model = self._text_call(
                "generate_json",
                prompt,
                system_instruction=system_instruction,
                schema=schema,
                model=model,
            )
        except ProviderError as exc:
            self._record(step, request_payload, None, None, str(exc), started)
            raise ModeCBlocked(f"{step}: {exc}") from exc
        except Exception as exc:
            self._record(step, request_payload, None, None, str(exc), started)
            raise ModeCContractError(f"{step}: {exc}") from exc
        notice = self._fallback_note(fallback_before)
        self._record(step, request_payload, raw, parsed, notice, started, used_model)
        return parsed

    def generate_text(
        self,
        step: str,
        prompt: str,
        *,
        system_instruction: str = "",
        model: str = "",
    ) -> str:
        """Một lời gọi LLM text thuần."""
        adapter = self._text
        request_payload = {
            "kind": getattr(adapter, "kind", "gemini"),
            "model": model or getattr(adapter, "text_model", ""),
            "prompt": prompt,
            "system_instruction": system_instruction,
        }
        started = time.monotonic()
        fallback_before = len(self.fallback_notices)
        try:
            text, raw, used_model = self._text_call(
                "generate_text",
                prompt,
                system_instruction=system_instruction,
                model=model,
            )
        except ProviderError as exc:
            self._record(step, request_payload, None, None, str(exc), started)
            raise ModeCBlocked(f"{step}: {exc}") from exc
        except Exception as exc:
            self._record(step, request_payload, None, None, str(exc), started)
            raise ModeCContractError(f"{step}: {exc}") from exc
        notice = self._fallback_note(fallback_before)
        self._record(step, request_payload, raw, {"text": text}, notice, started, used_model)
        return text

    # -- image ------------------------------------------------------------

    def generate_image(
        self,
        step: str,
        prompt: str,
        *,
        model: str = "",
        aspect_ratio: str = "1:1",
        image_size: str = "2K",
        background: str = "transparent",
    ) -> bytes:
        """Một lời gọi Gemini sinh ảnh; trả về bytes ảnh."""
        request_payload = {
            "model": model or self.adapter.image_model,
            "input": [{"type": "text", "text": prompt}],
            "response_format": {
                "type": "image",
                "background": background,
                "mime_type": "image/png",
                "aspect_ratio": aspect_ratio,
                "image_size": image_size,
            },
        }
        started = time.monotonic()
        try:
            data, raw, used_model = self.adapter.generate_image(
                prompt,
                model=model,
                aspect_ratio=aspect_ratio,
                image_size=image_size,
                background=background,
            )
        except ProviderError as exc:
            self._record(step, request_payload, None, None, str(exc), started, modality="image")
            raise ModeCBlocked(f"{step}: {exc}") from exc
        except Exception as exc:
            self._record(step, request_payload, None, None, str(exc), started, modality="image")
            raise ModeCContractError(f"{step}: {exc}") from exc
        self._record(
            step,
            request_payload,
            raw,
            {"bytes": len(data)},
            "",
            started,
            used_model,
            modality="image",
            provider=getattr(self.adapter, "kind", "gemini"),
        )
        return data

    # -- trace ------------------------------------------------------------

    def _record(
        self,
        step: str,
        request_payload: Any,
        response: Any,
        parsed: Any,
        error: str,
        started: float,
        model: str = "",
        modality: str = "text",
        provider: str = "",
    ) -> None:
        if self._trace is None:
            return
        self._trace(
            self.episode_id,
            step=step,
            provider=provider or getattr(self._text, "kind", "gemini"),
            model=str(model or getattr(self._text, "text_model", "")),
            modality=modality,
            request=request_payload,
            response=response,
            parsed=parsed,
            error=error,
            duration_ms=int((time.monotonic() - started) * 1000),
            project_id=self.project_id,
        )


# ---------------------------------------------------------------------------
# Prompt config — dữ liệu ở config, code chỉ là evaluator (D-96).
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class ModeCPrompts:
    """Prompt của Mode C, nạp từ `config/prompt/mode_c.yaml`."""

    common_system: str
    steps: Mapping[str, Mapping[str, str]]

    def system(self, step: str) -> str:
        block = self.steps.get(step) or {}
        text = str(block.get("system") or "").strip()
        return f"{self.common_system}\n{text}".strip() if text else self.common_system

    def render(self, step: str, **values: Any) -> str:
        """Render prompt của 1 bước; thiếu placeholder ⇒ lỗi rõ ràng."""
        block = self.steps.get(step)
        if block is None:
            raise KeyError(f"Mode C has no prompt for step {step!r}")
        template = str(block.get("template") or "")
        try:
            return template.format(**values)
        except KeyError as exc:
            raise KeyError(
                f"Mode C prompt {step!r} needs placeholder {exc.args[0]!r}"
            ) from exc


def load_mode_c_prompts(path: Path | None = None) -> ModeCPrompts:
    """Nạp prompt Mode C từ YAML."""
    prompt_path = path or DEFAULT_MODE_C_PROMPT_PATH
    raw = yaml.safe_load(prompt_path.read_text(encoding="utf-8"))
    if not isinstance(raw, Mapping):
        raise ValueError(f"Invalid Mode C prompt YAML at {prompt_path}")
    system_block = raw.get("system") or {}
    steps_block = raw.get("steps") or {}
    if not isinstance(steps_block, Mapping) or not steps_block:
        raise ValueError(f"Mode C prompt YAML has no 'steps' block: {prompt_path}")
    steps: dict[str, dict[str, str]] = {}
    for name, block in steps_block.items():
        if not isinstance(block, Mapping):
            continue
        steps[str(name)] = {
            "system": str(block.get("system") or ""),
            "template": str(block.get("template") or ""),
        }
    return ModeCPrompts(
        common_system=str(system_block.get("common") or "").strip(),
        steps=steps,
    )


# ---------------------------------------------------------------------------
# Bước ⑤ — bộ ảnh (ảnh PNG nền trong suốt / bốn cạnh kín).
# ---------------------------------------------------------------------------

ASSET_KIND_BACKGROUND = "background"
ASSET_KIND_CHARACTER = "character"
ASSET_KIND_PROP = "prop"


def write_png(path: Path, data: bytes) -> Path:
    """Ghi bytes ảnh xuống đĩa (tạo thư mục cha nếu cần)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def asset_filename(kind: str, label: str) -> str:
    """Tên file an toàn cho một asset (chữ thường, gạch dưới, KHÔNG dấu).

    Không dấu là bắt buộc: tên file là **khoá** mà AI đọc để tái dùng ảnh ở
    tập sau (D-148) — dấu tiếng Việt làm khoá khó so khớp và khó tra cứu.
    """
    return f"{kind}_{ascii_slug(label)}.png"


def ascii_slug(text: str) -> str:
    """Chuyển chuỗi thành slug ASCII gọn, không dấu, không trùng lặp."""
    from unicodedata import combining, normalize

    decomposed = normalize("NFKD", str(text))
    ascii_text = "".join(ch for ch in decomposed if not combining(ch))
    slug = "".join(char if char.isalnum() else "_" for char in ascii_text.lower())
    slug = "_".join(part for part in slug.split("_") if part)
    return slug[:48] or "asset"


def scene_asset_key(kind: str, label: str) -> str:
    """Khoá của 1 asset trong `assets` map của scene spec (không có extension)."""
    slug = "".join(char if char.isalnum() else "_" for char in str(label).lower())
    slug = "_".join(part for part in slug.split("_") if part)
    return f"{kind}_{slug}"


def normalize_asset_kind(raw: str) -> str:
    """Chuẩn hoá `kind` do LLM trả về về 1 trong 3 loại studio hiểu."""
    text = str(raw or "").strip().lower()
    if "background" in text or "backdrop" in text or "scene" in text or "environment" in text:
        return ASSET_KIND_BACKGROUND
    if "character" in text or "person" in text or "actor" in text:
        return ASSET_KIND_CHARACTER
    if "prop" in text or "object" in text or "item" in text:
        return ASSET_KIND_PROP
    return ASSET_KIND_PROP


def asset_background_is_transparent(kind: str) -> bool:
    """Ảnh nhân vật/đạo cụ cần nền trong suốt; nền thì bốn cạnh kín."""
    return kind != ASSET_KIND_BACKGROUND


__all__ = [
    "ACTING_SCHEMA",
    "ART_SET_SCHEMA",
    "ASSET_KIND_BACKGROUND",
    "ASSET_KIND_CHARACTER",
    "ASSET_KIND_PROP",
    "BEATS_SCHEMA",
    "EDL_SCHEMA",
    "GeminiBridge",
    "ModeCBlocked",
    "ModeCContractError",
    "ModeCPrompts",
    "SCRIPT_SCHEMA",
    "SCENE_SPEC_SCHEMA",
    "STORYBOARD_SCHEMA",
    "asset_background_is_transparent",
    "asset_filename",
    "load_mode_c_prompts",
    "normalize_asset_kind",
    "scene_asset_key",
    "write_png",
]
