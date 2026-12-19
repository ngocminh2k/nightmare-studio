#!/usr/bin/env python
"""Chuẩn hoá khoá asset của Mode C về **1 hệ ASCII không dấu** (D-152).

Vì sao cần: trước D-152 có **hai** công thức khoá cùng tồn tại —
`scene_asset_key()` giữ dấu ("bg_01_hầm" ⇒ `background_bg_01_hầm`) còn
`asset_filename()` dùng `ascii_slug()` (⇒ `background_bg_01_ham.png`). Hệ quả:
**tên file trên đĩa ≠ khoá trong DB** ⇒ bước ⑥ join rỗng ⇒ lần chạy thật
2026-12-17 hỏng với "scene spec thiếu layer bắt buộc ['character']".

Script này:
  1. Sửa `assets.metadata_json["asset_key"]` → `ascii_slug()`.
  2. **Đổi tên file** trên đĩa cho khớp khoá mới.
  3. Cập nhật `assets.path` cho khớp tên file mới.
  4. Chuẩn hoá luôn metadata của **thư viện ảnh** (`data/assets/library/`).

**Idempotent** — chạy lại nhiều lần cho cùng kết quả. Có `--dry-run`.

Dùng: python scripts/migrate-mode-c-asset-keys.py [--dry-run] [--episode-id <uuid>]
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from app.mode_c import ascii_slug  # noqa: E402


def _sluggable_key(key: str) -> str:
    """Khoá mới từ khoá cũ — bỏ dấu, gạch dướa, chữ thường."""
    return "_".join(part for part in ascii_slug(key).split("_") if part)


def _migrate_assets(
    conn: Any,
    *,
    episode_id: str = "",
    dry_run: bool = False,
) -> tuple[int, int]:
    """Chuẩn hoá khoá + tên file của bảng `assets`."""
    query = "SELECT id, episode_id, kind, label, path, metadata_json FROM assets"
    params: tuple[Any, ...] = ()
    if episode_id:
        query += " WHERE episode_id = ?"
        params = (episode_id,)
    rows = conn.execute(query, params).fetchall()

    changed = 0
    renamed = 0
    for row in rows:
        metadata_raw = row["metadata_json"] or "{}"
        try:
            metadata = json.loads(metadata_raw)
        except ValueError:
            metadata = {}
        if not isinstance(metadata, dict):
            metadata = {}

        old_key = str(metadata.get("asset_key") or "")
        if not old_key:
            # Không có khoá ⇒ dựng lại từ kind + label.
            old_key = f"{row['kind']}_{ascii_slug(str(row['label'] or ''))}"
        new_key = _sluggable_key(old_key)
        if new_key == old_key and not _path_needs_rename(row["path"], new_key):
            continue

        old_path = Path(str(row["path"] or ""))
        new_path = old_path
        if old_path.is_file():
            target = old_path.with_name(f"{new_key}{old_path.suffix}")
            if target != old_path:
                if not dry_run:
                    old_path.rename(target)
                renamed += 1
                new_path = target

        metadata["asset_key"] = new_key
        changed += 1
        if dry_run:
            continue
        conn.execute(
            "UPDATE assets SET path = ?, metadata_json = ? WHERE id = ?",
            (str(new_path), json.dumps(metadata, ensure_ascii=False), row["id"]),
        )
    return changed, renamed


def _path_needs_rename(path: str, new_key: str) -> bool:
    """Tên file hiện tại có khớp khoá mới không."""
    if not path:
        return False
    return Path(path).stem != new_key


def _migrate_library(*, dry_run: bool = False) -> int:
    """Chuẩn hoá metadata + tên file trong thư viện ảnh của project."""
    library_root = ROOT / "data" / "assets" / "library"
    if not library_root.is_dir():
        return 0

    changed = 0
    for meta_path in sorted(library_root.rglob("*.json")):
        try:
            metadata = json.loads(meta_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if not isinstance(metadata, dict):
            continue
        label = str(metadata.get("label") or "")
        slug = str(metadata.get("slug") or "")
        kind = str(metadata.get("kind") or "")
        if not label or not kind:
            continue
        new_slug = ascii_slug(label)
        if new_slug == slug:
            continue
        metadata["slug"] = new_slug
        changed += 1
        if dry_run:
            continue

        meta_path.write_text(
            json.dumps(metadata, ensure_ascii=False, indent=2), encoding="utf-8"
        )
        old_image = meta_path.with_suffix(".png")
        new_image = meta_path.with_name(f"{new_slug}.png")
        if old_image.is_file() and not new_image.exists():
            old_image.rename(new_image)
    return changed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--episode-id", default="", help="chỉ migrate tập này")
    parser.add_argument("--dry-run", action="store_true", help="chỉ báo cáo, không ghi")
    parser.add_argument(
        "--database",
        default=str(ROOT / "data" / "studio.db"),
        help="đường dẫn SQLite",
    )
    args = parser.parse_args(argv)

    import sqlite3

    database = Path(args.database)
    if not database.is_file():
        print(f"Không thấy database: {database}")
        return 1

    conn = sqlite3.connect(database)
    conn.row_factory = sqlite3.Row
    try:
        changed, renamed = _migrate_assets(
            conn, episode_id=args.episode_id, dry_run=args.dry_run
        )
        library_changed = _migrate_library(dry_run=args.dry_run)
        if not args.dry_run:
            conn.commit()
    finally:
        conn.close()

    prefix = "[dry-run] " if args.dry_run else ""
    print(f"{prefix}cập nhật {changed} asset, đổi tên {renamed} file trên đĩa")
    print(f"{prefix}cập nhật {library_changed} metadata thư viện ảnh")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
