"""Test cho art direction / context pack / rubric theo project (D-149)."""

from __future__ import annotations

from pathlib import Path

import pytest

from app.art_direction import (
    OVERRIDABLE_KEYS,
    art_direction_from_strategy,
    merge_art_direction,
    resolve_art_direction,
)
from app.context_pack import build_context_pack
from app.nanobanana_prompt_rules import build_asset_image_prompt
from app.validation import validate_image_prompt
from app.qc_rubric import (
    AXIS_KEYS,
    overall_score,
    project_axis_keys,
    project_axes,
    validate_verdict,
)
from app.repository import StudioRepository


def _raise_on_invalid(prompt: str, *, label: str = "") -> None:
    """Validate prompt ảnh; sai luật thì ném lỗi (không đốt credit)."""
    errors = validate_image_prompt(prompt)
    if errors:
        raise ValueError(f"Prompt ảnh vi phạm luật ({label}): " + "; ".join(errors))


class _Defaults:
    image_rules = "IMAGE RULES mặc định"
    style_lock = "2.5D dark comic-book illustration, inked linework"
    character_spec = "slender sharp-featured man in late 30s"


@pytest.fixture
def repo(tmp_path: Path) -> StudioRepository:
    return StudioRepository(tmp_path / "studio.db")


# ---------------------------------------------------------------------------
# art direction theo project
# ---------------------------------------------------------------------------


def test_resolve_art_direction_falls_back_to_software_defaults() -> None:
    art = resolve_art_direction(None, _Defaults())
    assert art.style_lock == _Defaults.style_lock
    assert art.source == "software"
    assert art.is_project_override is False


def test_resolve_art_direction_uses_project_override() -> None:
    strategy = {
        "art_direction": {
            "style_lock": "photorealistic 35mm film grain",
            "character_spec": "a woman in a red coat",
        }
    }
    art = resolve_art_direction(strategy, _Defaults())
    assert art.style_lock == "photorealistic 35mm film grain"
    assert art.character_spec == "a woman in a red coat"
    # Khoá không ghi đè ⇒ vẫn lấy mặc định.
    assert art.source == "project"
    assert art.is_project_override is True


def test_art_direction_from_strategy_reads_only_overrides() -> None:
    strategy = {"art_direction": {"style_lock": "x", "noise": "y"}}
    read = art_direction_from_strategy(strategy)
    assert read == {"style_lock": "x"}
    assert set(OVERRIDABLE_KEYS) == {"style_lock", "character_spec", "image_rules"}


def test_merge_art_direction_keeps_other_strategy_keys() -> None:
    strategy = {
        "default_production_mode": "gemini",
        "art_direction": {"style_lock": "old"},
    }
    merged = merge_art_direction(strategy, {"style_lock": "new"})
    assert merged["default_production_mode"] == "gemini"
    assert merged["art_direction"]["style_lock"] == "new"


def test_merge_art_direction_ignores_empty_values() -> None:
    merged = merge_art_direction({"art_direction": {"style_lock": "keep"}}, {"style_lock": "  "})
    assert merged["art_direction"]["style_lock"] == "keep"


# ---------------------------------------------------------------------------
# Repository: đọc/ghi art direction mà không mất chiến lược khác
# ---------------------------------------------------------------------------


def test_update_art_direction_preserves_other_strategy(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    repo.update_strategy(
        project["id"],
        {"default_production_mode": "code", "art_direction": {"style_lock": "old"}},
        "seed",
        {},
    )
    repo.update_art_direction(project["id"], {"style_lock": "new"})

    strategy = repo.get_strategy(project["id"])
    payload = strategy["strategy"]
    assert payload["default_production_mode"] == "code"
    assert payload["art_direction"]["style_lock"] == "new"
    assert repo.get_art_direction(project["id"]) == {"style_lock": "new"}


def test_get_art_direction_is_empty_when_not_set(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d")
    assert repo.get_art_direction(project["id"]) == {}


# ---------------------------------------------------------------------------
# Prompt ảnh theo luật project
# ---------------------------------------------------------------------------


def test_build_image_prompt_includes_style_lock_and_negative() -> None:
    art = resolve_art_direction(None, _Defaults())
    prompt = build_asset_image_prompt("a wet concrete tunnel", art_direction=art)
    assert "16:9" in prompt
    assert "STYLE LOCK: 2.5D dark comic-book illustration" in prompt
    assert "a wet concrete tunnel" in prompt


def test_build_image_prompt_uses_project_style_lock() -> None:
    strategy = {"art_direction": {"style_lock": "ink wash painting, sumi-e"}}
    art = resolve_art_direction(strategy, _Defaults())
    prompt = build_asset_image_prompt("a forest", art_direction=art)
    assert "STYLE LOCK: ink wash painting, sumi-e" in prompt
    assert "dark comic-book" not in prompt


def test_build_image_prompt_uses_character_spec_for_characters() -> None:
    art = resolve_art_direction(None, _Defaults())
    prompt = build_asset_image_prompt("Victor Kane", kind="character", art_direction=art)
    assert "Subject: slender sharp-featured man in late 30s" in prompt


def test_validate_image_prompt_rejects_prompt_without_style_lock() -> None:
    with pytest.raises(ValueError):
        _raise_on_invalid("a hallway", label="bg_01")


def test_validate_image_prompt_accepts_prompt_with_style_lock() -> None:
    art = resolve_art_direction(None, _Defaults())
    prompt = build_asset_image_prompt("a hallway", art_direction=art)
    _raise_on_invalid(prompt, label="bg_01")


# ---------------------------------------------------------------------------
# ContextPack — một gói context cho mọi bước LLM
# ---------------------------------------------------------------------------


def test_context_pack_carries_guide_bible_and_art_direction(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d", "lore của project")
    repo.update_art_direction(project["id"], {"style_lock": "ink wash"})

    pack = build_context_pack(project_id=project["id"], repository=repo, title="T")

    assert pack.brand_bible == "lore của project"
    assert pack.art_direction.style_lock == "ink wash"
    assert pack.guide_full
    assert pack.guide_brief
    # Bản đầy đủ dài hơn bản tóm tắt.
    assert len(pack.guide_full) > len(pack.guide_brief)


def test_context_pack_system_includes_art_direction(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d", "lore")
    repo.update_art_direction(project["id"], {"style_lock": "ink wash"})

    pack = build_context_pack(project_id=project["id"], repository=repo, title="T")
    system = pack.system_for("make_art_set")

    assert "ink wash" in system
    assert "PHONG CÁCH HÌNH ẢNH CỦA PROJECT" in system
    assert "lore" in system


def test_context_pack_include_guide_only_for_writing_step(repo: StudioRepository) -> None:
    project = repo.create_project("P", "d", "lore")
    pack = build_context_pack(project_id=project["id"], repository=repo, title="T")

    writing = pack.system_for("write_script", include_guide=True)
    other = pack.system_for("build_storyboard")

    assert len(writing) > len(other)
    assert pack.guide_brief[:40] in other


# ---------------------------------------------------------------------------
# Rubric theo project
# ---------------------------------------------------------------------------


def test_project_axes_default_when_not_set() -> None:
    assert project_axes(None) == project_axes({})
    assert project_axis_keys(None) == AXIS_KEYS


def test_project_axes_override_question_and_anchors() -> None:
    strategy = {
        "qc_rubric": {
            "axes": {
                "hook": {
                    "question": "3 giây đầu có níu chân không?",
                    "anchors": {"10": "dừng ngay", "7": "có nhưng chung chung"},
                }
            }
        }
    }
    axes = project_axes(strategy)
    hook = next(axis for axis in axes if axis.key == "hook")
    assert hook.question == "3 giây đầu có níu chân không?"
    assert hook.anchors[10] == "dừng ngay"
    # Trục không ghi đè ⇒ giữ nguyên.
    assert next(axis for axis in axes if axis.key == "pacing").question != ""


def test_project_axes_reject_unknown_axis() -> None:
    with pytest.raises(ValueError):
        project_axes({"qc_rubric": {"axes": {"khong_ton_tai": {"question": "?"}}}})


def test_validate_verdict_uses_project_axis_keys() -> None:
    """Verdict theo rubric project vẫn hợp lệ khi dùng bộ trục đó."""
    payload = {
        "episode_id": "ep-1",
        "scores": {key: 8.0 for key in AXIS_KEYS},
        "overall": 8.0,
        "verdict": "pass",
        "failing_scenes": [],
        "evidence": [],
    }
    assert validate_verdict(payload) == []
    assert validate_verdict(payload, axis_keys=AXIS_KEYS) == []


def test_overall_score_accepts_custom_axis_keys() -> None:
    scores = {"hook": 9.0, "pacing": 7.0}
    assert overall_score(scores, axis_keys=("hook", "pacing")) == 8.0


def test_build_character_prompt_satisfies_identity_rule() -> None:
    """Luật CHAR-001: prompt nhân vật phải khoá identity + nêu trang phục."""
    art = resolve_art_direction(None, _Defaults())
    prompt = build_asset_image_prompt("Victor Kane", kind="character", art_direction=art)
    _raise_on_invalid(prompt, label="char_victor")
    assert "reference image" in prompt
    assert "coat" in prompt
