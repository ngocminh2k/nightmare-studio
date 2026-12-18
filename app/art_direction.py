"""Art direction **theo project** — prompt copy cho ảnh (D-149).

`config/prompt/image_rules.yaml` là **mặc định cấp phần mềm**. Mỗi project có
thể có phong cách hình ảnh **khác nhau** ⇒ phong cách phải nằm ở **project**,
không phải ở config chung.

Nơi lưu: `project_strategy.strategy_json.art_direction` (bảng đã có,
`UNIQUE(project_id)`). Cấu trúc:

```json
{
  "art_direction": {
    "style_lock": "2.5D dark comic-book illustration, ...",
    "negative_prompt": "photorealistic, 3D render, ...",
    "character_spec": "slender sharp-featured man in late 30s, ...",
    "image_rules": "NANO BANANA ... (khối luật prompt cho LLM)"
  }
}
```

**Cơ chế phân cấp** (PO chốt 2026-12-17):
1. Project có `art_direction.style_lock` ⇒ dùng của project.
2. Không có ⇒ dùng `config/prompt/image_rules.yaml` (mặc định phần mềm).
3. `character_spec` / `image_rules` cũng vậy — mỗi khoá fallback riêng, để
   project chỉ ghi đè một phần.

**Không có `negative_prompt`** (D-150): Nano Banana không có field negative prompt,
và viết "no X" vào prompt khiến model vẫn đọc thấy "X".

Lưu ý: `style_lock` là **prompt copy**, khác với `config/rules/image_prompt.yaml`
(là **luật kiểm tra** và đã có `scope: project` trong rules engine). Hai tầng này
bổ sung cho nhau — luật kiểm tra, prompt copy viết.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Mapping

#: Khoá trong `project_strategy.strategy_json` chứa art direction.
STRATEGY_KEY = "art_direction"

#: Các khoá mà project được ghi đè. Thứ tự = thứ tự fallback.
OVERRIDABLE_KEYS: tuple[str, ...] = (
    "style_lock",
    "character_spec",
    "image_rules",
)


@dataclass(frozen=True)
class ArtDirection:
    """Art direction đã resolve cho 1 project (project override + mặc định)."""

    style_lock: str
    character_spec: str
    image_rules: str
    #: "project" nếu có khoá nào do project ghi đè, "software" nếu toàn mặc định.
    source: str = "software"

    @property
    def is_project_override(self) -> bool:
        return self.source == "project"


def resolve_art_direction(
    strategy: Mapping[str, Any] | None,
    defaults: Any,
) -> ArtDirection:
    """Ghép art direction của project với mặc định phần mềm.

    Args:
        strategy: `project_strategy.strategy_json` (có thể None).
        defaults: `ImageRulesConfig` từ `app.platform.config_loader`.

    Mỗi khoá fallback **riêng**: project chỉ ghi đè `style_lock` thì các khoá
    khác vẫn lấy từ config.
    """
    override: Mapping[str, Any] = {}
    if isinstance(strategy, Mapping):
        raw = strategy.get(STRATEGY_KEY)
        if isinstance(raw, Mapping):
            override = raw

    resolved: dict[str, str] = {}
    for key in OVERRIDABLE_KEYS:
        value = override.get(key)
        text = str(value).strip() if isinstance(value, str) else ""
        if not text:
            text = str(getattr(defaults, key, "") or "").strip()
        resolved[key] = text

    return ArtDirection(
        style_lock=resolved["style_lock"],
        character_spec=resolved["character_spec"],
        image_rules=resolved["image_rules"],
        source="project" if any(
            isinstance(override.get(key), str) and str(override[key]).strip()
            for key in OVERRIDABLE_KEYS
        ) else "software",
    )


def art_direction_from_strategy(strategy: Mapping[str, Any] | None) -> dict[str, str]:
    """Lấy riêng phần art direction trong strategy (dùng để sửa từng khoá)."""
    if not isinstance(strategy, Mapping):
        return {}
    raw = strategy.get(STRATEGY_KEY)
    if not isinstance(raw, Mapping):
        return {}
    return {
        key: str(raw[key])
        for key in OVERRIDABLE_KEYS
        if isinstance(raw.get(key), str) and str(raw[key]).strip()
    }


def merge_art_direction(
    strategy: Mapping[str, Any] | None,
    art_direction: Mapping[str, Any],
) -> dict[str, Any]:
    """Trả về `strategy_json` mới với phần `art_direction` đã gộp.

    `update_strategy` **thay thế toàn bộ** `strategy_json` ⇒ không dùng nó để
    sửa riêng art direction (sẽ mất các khoá chiến lược khác). Hàm này gộp
    đúng phần cần đổi.
    """
    merged: dict[str, Any] = dict(strategy or {})
    existing = art_direction_from_strategy(merged)
    for key, value in art_direction.items():
        text = str(value).strip()
        if text:
            existing[key] = text
    merged[STRATEGY_KEY] = existing
    return merged


__all__ = [
    "ArtDirection",
    "OVERRIDABLE_KEYS",
    "STRATEGY_KEY",
    "art_direction_from_strategy",
    "merge_art_direction",
    "resolve_art_direction",
]
