"""TDD tests for YouTube Retention Curve -> Scene Drop-Off -> Strategy Feedback (D-127)."""

from __future__ import annotations

from app.channel_manager import (
    analyze_retention_dropoffs,
    build_strategy_patch_from_retention,
)
from app.mcp_agent_tools import dispatch_agent_tool
from app.repository import StudioRepository


def _sample_timeline() -> list[dict]:
    return [
        {
            "scene_number": 1,
            "start_time": 0.0,
            "end_time": 12.0,
            "clip_duration": 12.0,
            "beat": "dread",
            "template": "talking_character_v1.html",
            "background": "bg_01.png",
            "narration": "Before I tell you about the lighthouse, let me explain my background in detail.",
        },
        {
            "scene_number": 2,
            "start_time": 12.0,
            "end_time": 35.0,
            "clip_duration": 23.0,
            "beat": "composed",
            "template": "talking_character_v1.html",
            "background": "bg_01.png",
            "narration": "My uncle owned coastal real estate for thirty years across northern Maine.",
        },
        {
            "scene_number": 3,
            "start_time": 35.0,
            "end_time": 60.0,
            "clip_duration": 25.0,
            "beat": "tension",
            "template": "comic_parallax_v1.html",
            "background": "bg_04.png",
            "narration": "We walked slowly up the stairs without saying a word for five minutes.",
        },
        {
            "scene_number": 4,
            "start_time": 60.0,
            "end_time": 100.0,
            "clip_duration": 40.0,
            "beat": "horror",
            "template": "action_flashlight_confrontation.html",
            "background": "bg_17.png",
            "narration": "I clicked the steel flashlight and drove the white beam straight into her face.",
        },
    ]


def test_analyze_retention_dropoffs_maps_cliffs_to_exact_scenes_and_directives() -> None:
    # Total video = 100s; sharp drop at 15-20s (Scene 2 hook) and 45-50s (Scene 3 static stairs)
    curve = [
        (0.01, 1.00),
        (0.10, 0.92),
        (0.18, 0.71),  # -21% cliff inside Scene 2 (opening 30s hook!)
        (0.30, 0.68),
        (0.42, 0.65),
        (0.48, 0.52),  # -13% cliff inside Scene 3 (mid static scene!)
        (0.70, 0.50),
        (0.95, 0.46),
    ]
    res = analyze_retention_dropoffs(curve, _sample_timeline(), drop_threshold=0.08)

    assert res["hook_30s_retention"] == 0.68
    assert len(res["cliff_drops"]) == 2
    assert res["cliff_drops"][0]["scene_number"] == 2
    assert res["cliff_drops"][0]["drop_pct"] >= 20.0
    assert res["cliff_drops"][1]["scene_number"] == 3
    assert res["cliff_drops"][1]["template"] == "comic_parallax_v1.html"

    roles = {d["target_role"] for d in res["content_directives"]}
    assert "narrator" in roles
    assert "director" in roles
    assert "acting_director" in roles


def test_build_strategy_patch_is_immutable_and_updates_project_strategy(tmp_path) -> None:
    curve = [(0.01, 1.0), (0.15, 0.72), (0.30, 0.65)]
    analysis = analyze_retention_dropoffs(curve, _sample_timeline())

    original = {"pacing": "baseline", "visual_style": "noir"}
    patched = build_strategy_patch_from_retention("ep-1", "yt123", analysis, existing_strategy=original)
    # Immutability check
    assert "retention_feedback" not in original
    assert patched["pacing"] == "baseline"
    assert patched["retention_feedback"]["last_episode_id"] == "ep-1"
    assert len(patched["retention_feedback"]["content_directives"]) >= 1

    repo = StudioRepository(tmp_path / "studio.db")
    proj = repo.create_project(name="Mr. Kane", description="Horror")
    saved = dispatch_agent_tool(
        repo,
        "update_strategy",
        {
            "project_id": proj["id"],
            "strategy": patched,
            "rationale": "Retention drop-off analysis at 24h",
            "evidence_json": {"video_id": "yt123", "hook_30s_retention": 0.65},
            "role": "orchestrator",
        },
    )
    assert saved["strategy"]["retention_feedback"]["last_video_id"] == "yt123"
