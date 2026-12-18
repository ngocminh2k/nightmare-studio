"""Thư viện ảnh dùng chung — nền & nhân vật tái dùng **qua nhiều tập** (D-148).

Vì sao: mỗi tập sinh lại bộ nền ⇒ tốn credit và mất tính nhất quán hình ảnh
(cùng một hầm mộ phải trông giống nhau ở tập 3 và tập 7). Thư viện giải quyết
cả hai: ảnh sinh **một lần**, đặt tên **rõ ràng** (không dấu, mô tả địa
điểm), và tập sau **tìm thấy** để dùng lại.

Bố cục:

```
data/assets/library/<project_id>/<kind>/<slug>.png
data/assets/library/<project_id>/<kind>/<slug>.json      ← metadata
```

`<kind>` = `background` | `character` | `prop`. Tên file là **khoá** mà AI đọc
để tái dùng — nên phải rõ (không dấu, không mã số vô nghĩa).

Metadata JSON lưu `label` (tên có dấu, đọc được), `prompt` (để sinh lại nếu cần),
`source_episode_id`, `created_at` — đủ để AI biết ảnh này là gì.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from .mode_c import ascii_slug

#: Thư mục gốc của thư viện (cùng cấp `data/assets/music`).
LIBRARY_ROOT = Path(__file__).resolve().parents[1] / "data" / "assets" / "library"

#: Các loại ảnh trong thư viện.
LIBRARY_KINDS: tuple[str, ...] = ("background", "character", "prop")

#: Đuôi file metadata đi kèm mỗi ảnh.
_META_SUFFIX = ".json"


@dataclass(frozen=True)
class LibraryEntry:
    """Một ảnh trong thư viện."""

    kind: str
    label: str
    slug: str
    path: Path
    prompt: str = ""
    source_episode_id: str = ""

    @property
    def key(self) -> str:
        """Khoá để AI tra cứu — `background_hầm_bê_tông`."""
        return f"{self.kind}_{self.slug}"


def project_library_dir(project_id: str, *, root: Path | None = None) -> Path:
    """Thư mục thư viện của 1 project."""
    base = root or LIBRARY_ROOT
    return base / str(project_id)


def slug_for(label: str) -> str:
    """Slug ASCII của nhãn — dùng làm tên file trong thư viện."""
    return ascii_slug(label)


def list_library(
    project_id: str,
    *,
    kind: str = "",
    root: Path | None = None,
) -> list[LibraryEntry]:
    """Liệt kê ảnh trong thư viện của project (đọc metadata nếu có)."""
    base = project_library_dir(project_id, root=root)
    if not base.is_dir():
        return []
    entries: list[LibraryEntry] = []
    for kind_dir in sorted(p for p in base.iterdir() if p.is_dir()):
        if kind and kind_dir.name != kind:
            continue
        for image in sorted(kind_dir.glob("*.png")):
            meta = _read_meta(image)
            entries.append(
                LibraryEntry(
                    kind=kind_dir.name,
                    label=str(meta.get("label") or image.stem),
                    slug=image.stem,
                    path=image,
                    prompt=str(meta.get("prompt") or ""),
                    source_episode_id=str(meta.get("source_episode_id") or ""),
                )
            )
    return entries


def find_by_label(
    project_id: str,
    label: str,
    *,
    kind: str = "",
    root: Path | None = None,
) -> LibraryEntry | None:
    """Tìm ảnh theo nhãn (không phân biệt hoa thường / dấu / slug)."""
    target = _match_key(label)
    for entry in list_library(project_id, kind=kind, root=root):
        if _match_key(entry.label) == target or entry.slug == target:
            return entry
    return None


def find_by_prompt_hint(
    project_id: str,
    hint: str,
    *,
    kind: str = "background",
    root: Path | None = None,
) -> LibraryEntry | None:
    """Tìm ảnh có `label` chứa từ khoá trong `hint` (dùng khi LLM không điền label).

    Ví dụ hint = "hầm bê tông ẩm" ⇒ tìm ảnh có label "hầm".

    So khớp theo **từ** (không phải chuỗi con): "hầm bê tông" phải khớp "hầm",
    không được khớp "hầmxyz". Ưu tiên nhãn **cụ thể hơn** (nhiều từ khớp hơn).
    """
    needle_words = set(_match_words(hint))
    if not needle_words:
        return None
    best: LibraryEntry | None = None
    best_score = 0
    for entry in list_library(project_id, kind=kind, root=root):
        label_words = set(_match_words(entry.label))
        if not label_words:
            continue
        score = len(needle_words & label_words)
        if not score:
            continue
        if score > best_score or (
            score == best_score
            and best is not None
            and len(label_words) < len(set(_match_words(best.label)))
        ):
            best = entry
            best_score = score
    return best


def save_to_library(
    project_id: str,
    *,
    kind: str,
    label: str,
    image_path: Path,
    prompt: str = "",
    source_episode_id: str = "",
    root: Path | None = None,
) -> LibraryEntry:
    """Đưa 1 ảnh vào thư viện (ghi đè nếu trùng slug) và trả về entry."""
    if kind not in LIBRARY_KINDS:
        raise ValueError(f"unknown library kind {kind!r}; expected one of {LIBRARY_KINDS}")
    base = project_library_dir(project_id, root=root)
    kind_dir = base / kind
    kind_dir.mkdir(parents=True, exist_ok=True)
    slug = slug_for(label)
    target = kind_dir / f"{slug}.png"
    if image_path.resolve() != target.resolve():
        shutil_copy(image_path, target)
    meta = {
        "label": label,
        "slug": slug,
        "kind": kind,
        "prompt": prompt,
        "source_episode_id": source_episode_id,
        "created_at": _now(),
    }
    target.with_suffix(_META_SUFFIX).write_text(
        json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    return LibraryEntry(
        kind=kind,
        label=label,
        slug=slug,
        path=target,
        prompt=prompt,
        source_episode_id=source_episode_id,
    )


def shutil_copy(source: Path, target: Path) -> None:
    """Copy file (tách riêng để test không cần import shutil ở nơi khác)."""
    import shutil

    shutil.copy2(source, target)


def _read_meta(image: Path) -> dict[str, Any]:
    meta_path = image.with_suffix(_META_SUFFIX)
    if not meta_path.is_file():
        return {}
    try:
        data = json.loads(meta_path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def _match_key(text: str) -> str:
    """Khoá so khớp: bỏ dấu, chữ thường, gạch dưới → dấu cách."""
    slug = ascii_slug(text)
    return slug.replace("_", " ")


def _match_words(text: str) -> list[str]:
    """Danh sách từ để so khớp (đã bỏ dấu, chữ thường)."""
    key = _match_key(text)
    return [word for word in key.split() if word]


def _now() -> str:
    from datetime import datetime, timezone

    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def library_catalog(
    project_id: str,
    *,
    root: Path | None = None,
) -> list[dict[str, Any]]:
    """Danh mục thư viện dạng dict (cho API/web hiển thị)."""
    return [
        {
            "key": entry.key,
            "kind": entry.kind,
            "label": entry.label,
            "slug": entry.slug,
            "path": str(entry.path),
            "prompt": entry.prompt,
            "source_episode_id": entry.source_episode_id,
        }
        for entry in list_library(project_id, root=root)
    ]


__all__ = [
    "LIBRARY_KINDS",
    "LIBRARY_ROOT",
    "LibraryEntry",
    "find_by_label",
    "find_by_prompt_hint",
    "library_catalog",
    "list_library",
    "project_library_dir",
    "save_to_library",
    "slug_for",
]
