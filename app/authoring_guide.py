"""Hướng dẫn viết của kênh — nguồn sự thật cho giọng kể của Victor Kane (D-145).

`config/prompt/victor_kane_authoring_guide.md` là **tài liệu gốc** của kênh (PO
cung cấp). `config/prompt/narrator_victor_kane.yaml` là bản **máy đọc được** của
guide đó: cùng nhân vật, cùng luật, ở dạng để code dùng.

Trước D-145, `narrator_victor_kane.yaml` mô tả Victor là **thám tử lý trí** — một
nhân vật khác hẳn. Nhân vật thật là **The Narcissistic Manipulator**: art dealer
thao túng, kể chuyện như màn biểu diễn để kéo khán giả đồng lòng với logic lạnh.

Phân tầng (PO chốt 2026-12-17):
- Guide = **cấp độ phần mềm** — ai đọc cũng viết được.
- `project.brand_bible` = cùng nhân vật, nhưng nói nhiều hơn về *quan hệ giữa các
  nhân vật* và *tác dụng của từng vật phẩm*.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping

import yaml

#: Thư mục config/prompt — nơi chứa guide gốc + bản máy đọc được.
PROMPT_DIR = Path(__file__).resolve().parents[1] / "config" / "prompt"

#: File guide gốc (nguyên văn 4 khối prompt).
GUIDE_FILENAME = "victor_kane_authoring_guide.md"

#: File YAML bản máy đọc được.
NARRATOR_FILENAME = "narrator_victor_kane.yaml"


@dataclass(frozen=True)
class AuthoringGuide:
    """Hướng dẫn viết của kênh: guide gốc (markdown) + bản máy đọc (yaml)."""

    guide_text: str
    config: Mapping[str, Any]

    # -- guide gốc -------------------------------------------------------

    @property
    def blocks(self) -> list[str]:
        """4 khối prompt nguyên văn, bọc trong ``` trong file markdown."""
        import re

        return [
            match.strip()
            for match in re.findall(r"```\n(.*?)\n```", self.guide_text, re.DOTALL)
            if match.strip()
        ]

    def block(self, index: int) -> str:
        """Khối prompt thứ `index` (0-based)."""
        blocks = self.blocks
        if not 0 <= index < len(blocks):
            raise IndexError(
                f"Authoring guide has {len(blocks)} block(s); index {index} out of range."
            )
        return blocks[index]

    # -- bản máy đọc -----------------------------------------------------

    @property
    def performance_of_superiority(self) -> str:
        """Meta-chỉ thị quan trọng nhất (PHẦN I) — động cơ kéo dài truyện."""
        block = self.config.get("performance_of_superiority") or {}
        return str(block.get("statement") or "").strip()

    @property
    def toolkit(self) -> dict[str, str]:
        """Bộ công cụ sáng tạo (PHẦN IV): kỹ thuật → mô tả."""
        raw = self.config.get("creative_toolkit") or {}
        return {str(k): str(v) for k, v in raw.items()} if isinstance(raw, Mapping) else {}

    @property
    def ai_proofing_rule(self) -> str:
        """Luật "chống đạn" (PHẦN III) — mọi subtext phải viết tường minh."""
        raw = self.config.get("ai_proofing") or {}
        return str(raw.get("rule") or "").strip() if isinstance(raw, Mapping) else ""

    @property
    def length_range(self) -> tuple[int, int]:
        """Độ dài bắt buộc cho một chương — theo **từ**.

        PO chốt 2026-12-17: guide gốc ghi 8.000–10.000 **ký tự**, nhưng đơn vị
        đúng của cả dự án là **từ** (D-71) và đó là mức sinh ra master ~15 phút
        (D-43). 8.000–10.000 ký tự ≈ 1.300–1.650 từ ⇒ master chỉ ~8–11 phút.
        Con số ký tự của guide gốc giữ lại ở `source_guide_length_characters_*`.
        """
        raw = self.config.get("technical") or {}
        low = int(raw.get("length_words_min", 2500))
        high = int(raw.get("length_words_max", 3500))
        return low, high

    @property
    def length_unit(self) -> str:
        """Đơn vị độ dài: `words` (PO đổi 2026-12-17) hoặc `characters`."""
        raw = self.config.get("technical") or {}
        if "length_words_min" in raw:
            return "words"
        return "characters"

    @property
    def character_signature(self) -> list[str]:
        """Các vật phẩm bắt buộc xuất hiện (PHẦN V)."""
        persona = self.config.get("persona") or {}
        motifs = persona.get("natural_signature_motifs") or []
        return [str(item) for item in motifs]


def load_authoring_guide(prompt_dir: Path | None = None) -> AuthoringGuide:
    """Nạp guide gốc + bản máy đọc được.

    Raises:
        FileNotFoundError: khi thiếu file guide gốc — thiếu thì không viết được
            đúng giọng, nên phải nổi lên chứ không lặng lẽ dùng bản rút gọn.
    """
    root = prompt_dir or PROMPT_DIR
    guide_path = root / GUIDE_FILENAME
    if not guide_path.is_file():
        raise FileNotFoundError(
            f"Thiếu hướng dẫn viết gốc: {guide_path}. "
            "Đây là nguồn sự thật về giọng của Victor Kane (D-145) — không có nó thì "
            "pipeline viết sai nhân vật."
        )
    config_path = root / NARRATOR_FILENAME
    config = yaml.safe_load(config_path.read_text(encoding="utf-8")) or {}
    return AuthoringGuide(
        guide_text=guide_path.read_text(encoding="utf-8"),
        config=config if isinstance(config, Mapping) else {},
    )


__all__ = [
    "AuthoringGuide",
    "GUIDE_FILENAME",
    "NARRATOR_FILENAME",
    "PROMPT_DIR",
    "load_authoring_guide",
]
