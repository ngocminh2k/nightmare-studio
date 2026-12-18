"""Test cho thư viện ảnh dùng chung theo project (D-149)."""

from __future__ import annotations

from pathlib import Path

import pytest

from app.asset_library import (
    LIBRARY_KINDS,
    find_by_label,
    find_by_prompt_hint,
    library_catalog,
    list_library,
    project_library_dir,
    save_to_library,
    slug_for,
)


def _png(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"\x89PNG\r\n\x1a\nfake")
    return path


def test_slug_for_removes_diacritics() -> None:
    """Tên file là khoá AI tra cứu ⇒ không dấu, không rối."""
    assert slug_for("hầm bê tông") == "ham_be_tong"
    assert slug_for("Cedar Lane / front porch") == "cedar_lane_front_porch"
    assert slug_for("") == "asset"


def test_save_to_library_writes_image_and_metadata(tmp_path: Path) -> None:
    source = _png(tmp_path / "src" / "bg.png")
    entry = save_to_library(
        "proj-1",
        kind="background",
        label="hầm bê tông",
        image_path=source,
        prompt="a wet concrete tunnel",
        source_episode_id="ep-1",
        root=tmp_path / "library",
    )

    assert entry.kind == "background"
    assert entry.label == "hầm bê tông"
    assert entry.slug == "ham_be_tong"
    assert entry.path.is_file()
    assert entry.key == "background_ham_be_tong"

    meta = entry.path.with_suffix(".json")
    assert meta.is_file()
    assert '"label": "hầm bê tông"' in meta.read_text(encoding="utf-8")


def test_list_library_reads_metadata(tmp_path: Path) -> None:
    source = _png(tmp_path / "src" / "bg.png")
    save_to_library(
        "proj-1",
        kind="background",
        label="hầm",
        image_path=source,
        prompt="p",
        root=tmp_path / "library",
    )
    entries = list_library("proj-1", root=tmp_path / "library")
    assert len(entries) == 1
    assert entries[0].label == "hầm"
    assert entries[0].prompt == "p"


def test_list_library_is_empty_for_unknown_project(tmp_path: Path) -> None:
    assert list_library("khong-co", root=tmp_path / "library") == []


def test_list_library_filters_by_kind(tmp_path: Path) -> None:
    root = tmp_path / "library"
    save_to_library(
        "proj-1", kind="background", label="nền", image_path=_png(tmp_path / "a.png"), root=root
    )
    save_to_library(
        "proj-1", kind="character", label="nhân vật", image_path=_png(tmp_path / "b.png"), root=root
    )
    assert len(list_library("proj-1", root=root)) == 2
    assert len(list_library("proj-1", kind="background", root=root)) == 1


def test_save_to_library_rejects_unknown_kind(tmp_path: Path) -> None:
    with pytest.raises(ValueError):
        save_to_library(
            "proj-1",
            kind="khong_hop_le",
            label="x",
            image_path=_png(tmp_path / "a.png"),
            root=tmp_path / "library",
        )


def test_find_by_label_ignores_case_and_diacritics(tmp_path: Path) -> None:
    root = tmp_path / "library"
    save_to_library(
        "proj-1", kind="background", label="hầm bê tông", image_path=_png(tmp_path / "a.png"), root=root
    )
    assert find_by_label("proj-1", "Hầm Bê Tông", root=root) is not None
    assert find_by_label("proj-1", "ham be tong", root=root) is not None
    assert find_by_label("proj-1", "rung", root=root) is None


def test_find_by_prompt_hint_matches_place_word(tmp_path: Path) -> None:
    """Scene ghi 'hầm bê tông ẩm' ⇒ tìm nền 'hầm' trong thư viện."""
    root = tmp_path / "library"
    save_to_library(
        "proj-1", kind="background", label="hầm", image_path=_png(tmp_path / "a.png"), root=root
    )
    found = find_by_prompt_hint("proj-1", "hầm bê tông ẩm", kind="background", root=root)
    assert found is not None
    assert found.label == "hầm"


def test_find_by_prompt_hint_returns_none_when_no_match(tmp_path: Path) -> None:
    root = tmp_path / "library"
    save_to_library(
        "proj-1", kind="background", label="hầm", image_path=_png(tmp_path / "a.png"), root=root
    )
    assert find_by_prompt_hint("proj-1", "phòng khám", kind="background", root=root) is None


def test_library_catalog_exposes_key_and_path(tmp_path: Path) -> None:
    root = tmp_path / "library"
    save_to_library(
        "proj-1", kind="background", label="hầm", image_path=_png(tmp_path / "a.png"), root=root
    )
    catalog = library_catalog("proj-1", root=root)
    assert len(catalog) == 1
    assert catalog[0]["key"] == "background_ham"
    assert catalog[0]["kind"] == "background"


def test_project_library_dir_is_per_project(tmp_path: Path) -> None:
    a = project_library_dir("proj-1", root=tmp_path)
    b = project_library_dir("proj-2", root=tmp_path)
    assert a != b
    assert a.name == "proj-1"


def test_library_kinds_are_the_three_asset_types() -> None:
    assert LIBRARY_KINDS == ("background", "character", "prop")
