"""ContextPack — **một** gói context dùng chung cho mọi bước LLM (D-149).

Vì sao cần: Mode C trước đây **mỗi bước tự lắp prompt của riêng nó** ⇒
- bước ② thấy guide gốc, bước ③ ④ ⑤ ⑥ không thấy ⇒ mỗi bước có thể trôi
  khỏi nhân vật;
- bước ⑤ không thấy luật ảnh của project ⇒ Gemini mặc định photorealistic.

ContextPack gom những gì **mọi bước đều cần**:

=================  ======================================================
`guide`           Hướng dẫn viết gốc của kênh (rút gọn) — giọng nhân vật
`brand_bible`     Lore của project — quan hệ nhân vật, tác dụng vật phẩm
`art_direction`   Phong cách hình ảnh **của project** — STYLE LOCK + negative
`acting_rules`    Enum diễn xuất hợp lệ (chỉ bước ④ cần)
=================  ======================================================

`guide` dạng **đầy đủ** chỉ dành cho bước ② (viết lời) — 34.650 ký tự. Các
bước khác nhận **bản tóm tắt** (~600 ký tự): cùng nhân vật, nhưng gọn.

Không có gói này, "LLM nạp gì" là câu hỏi không có câu trả lời ổn định.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Mapping

from .art_direction import ArtDirection, resolve_art_direction

#: Nhãn file prompt trong `config/prompt/` (dùng để tham chiếu cho LLM).
GUIDE_FILENAME = "victor_kane_authoring_guide.md"
NARRATOR_FILENAME = "narrator_victor_kane.yaml"

#: Số ký tự tối đa của bản tóm tắt guide cho các bước không viết lời.
BRIEF_GUIDE_CHARS = 900


@dataclass(frozen=True)
class ContextPack:
    """Gói context chung cho một tập (đã resolve theo project)."""

    guide_full: str
    guide_brief: str
    brand_bible: str
    art_direction: ArtDirection
    acting_rules: str = ""
    extras: dict[str, str] = field(default_factory=dict)

    # -- dùng cho prompt --------------------------------------------------

    def system_for(self, step: str, *, include_guide: bool = False) -> str:
        """System instruction gộp cho 1 bước.

        Args:
            step: tên bước (dùng để ghi rõ trong text cho LLM).
            include_guide: bước viết lời (②) ⇒ nạp guide **đầy đủ**.
        """
        parts: list[str] = []
        if include_guide:
            parts.append(self.guide_full)
        elif self.guide_brief:
            parts.append(f"--- NHÂN VẬT & GIỌNG (tóm tắt) ---\n{self.guide_brief}")
        if self.brand_bible:
            parts.append(
                "--- CHANNEL CANON & LORE (cùng nhân vật; quan hệ + tác dụng vật phẩm) ---\n"
                f"{self.brand_bible}"
            )
        if self.art_direction.style_lock:
            parts.append(
                "--- PHONG CÁCH HÌNH ẢNH CỦA PROJECT (bắt buộc) ---\n"
                f"STYLE LOCK: {self.art_direction.style_lock}\n"
                f"Người mẫu: {self.art_direction.character_spec}"
            )
        if self.acting_rules:
            parts.append(f"--- LUẬT DIỄN XUẤT ---\n{self.acting_rules}")
        parts.append(
            "--- YÊU CẦU CHUNG ---\n"
            f"Bước hiện tại: {step}. "
            "Trả về đúng định dạng được yêu cầu, không thêm chú thích."
        )
        return "\n\n".join(part for part in parts if part)

    def image_rules_block(self) -> str:
        """Khối luật prompt ảnh đầy đủ của project (bước ⑤)."""
        parts = [self.art_direction.style_lock, self.art_direction.image_rules]
        return "\n".join(part for part in parts if part)


def build_context_pack(
    *,
    project_id: str,
    repository: Any,
    title: str = "",
    prompt_dir: Path | None = None,
    acting_rules: str = "",
) -> ContextPack:
    """Dựng ContextPack cho 1 project.

    - `brand_bible` từ `projects.brand_bible`
    - `art_direction` từ `project_strategy.strategy_json.art_direction`, fallback
      về `config/prompt/image_rules.yaml`
    - `guide` từ `config/prompt/victor_kane_authoring_guide.md`
    """
    from .authoring_guide import PROMPT_DIR, load_authoring_guide

    root = prompt_dir or PROMPT_DIR
    guide = load_authoring_guide(root)
    blocks = guide.blocks

    project = repository.get_project(project_id) or {}
    brand_bible = str(project.get("brand_bible") or "").strip()

    strategy = repository.get_strategy(project_id) or {}
    strategy_payload = strategy.get("strategy") or {}
    defaults = _software_image_rules(root)
    art = resolve_art_direction(strategy_payload, defaults)

    return ContextPack(
        guide_full=blocks[2] if len(blocks) > 2 else "",
        guide_brief=_brief(blocks[0] if blocks else ""),
        brand_bible=brand_bible,
        art_direction=art,
        acting_rules=acting_rules,
        extras={"title": title},
    )


def _software_image_rules(root: Path) -> Any:
    """Mặc định phần mềm từ `config/prompt/image_rules.yaml`."""
    import yaml

    path = root / "image_rules.yaml"
    if not path.is_file():
        return _EmptyRules()
    data = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
    return _SimpleRules(data)


class _SimpleRules:
    """Bọc dict thành object có thuộc tính (giống `ImageRulesConfig`)."""

    def __init__(self, data: Mapping[str, Any]) -> None:
        self.image_rules = str(data.get("image_rules") or "")
        self.style_lock = str(data.get("style_lock") or "")
        self.character_spec = str(data.get("character_spec") or "")


class _EmptyRules:
    image_rules = ""
    style_lock = ""
    character_spec = ""


def _brief(text: str) -> str:
    """Rút gọn khối luật của guide cho các bước không viết lời."""
    if not text:
        return ""
    lines = [line.rstrip() for line in text.splitlines() if line.strip()]
    kept: list[str] = []
    for line in lines:
        kept.append(line)
        if sum(len(item) for item in kept) >= BRIEF_GUIDE_CHARS:
            break
    return "\n".join(kept)


__all__ = [
    "BRIEF_GUIDE_CHARS",
    "ContextPack",
    "build_context_pack",
]
