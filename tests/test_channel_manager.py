"""TDD tests for Agent #8 Channel Manager (D-125): adversarial packaging critic,
12h/24h/48h checkpoint diagnostics, DB persistence, and MCP tools.
"""

from __future__ import annotations

import pytest

from app.agent_roles import AgentRole, ROLE_ORDER, next_role
from app.channel_manager import (
    diagnose_checkpoint,
    load_channel_manager_policy,
    validate_packaging_submission,
)
from app.mcp_agent_tools import dispatch_agent_tool
from app.repository import StudioRepository


def _valid_package() -> dict:
    return {
        "title": "I Worked at a Lighthouse. Not Everything We Signal Is a Ship | Scary Story",
        "description": "A chilling first-person watch.\n\n00:00 The Refusal\n09:28 Midnight Watch",
        "tags": [
            "lighthouse horror story",
            "true scary stories",
            "scary stories",
            "horror stories",
            "creepypasta",
            "nosleep",
            "maritime horror",
            "horror narration",
        ],
        "thumbnail": {
            "layout": "text_left_subject_right",
            "aesthetic": "photorealistic_dread",
            "text": "Lighthouse Horror Story",
            "width": 1280,
            "height": 720,
            "file_size_bytes": 195_000,
        },
        "backup_thumbnail_path": "thumbnail_v2_backup_cctv.jpg",
        "benchmark_channels_audited": ["@mrnightmare", "@LetsReadPodcast"],
        "critique_notes": "Matches Mr. Nightmare left-text photoreal dread; backup CCTV variant ready for 12h A/B.",
    }


def test_channel_manager_policy_loads_benchmarks_and_thresholds() -> None:
    policy = load_channel_manager_policy()
    handles = [c["handle"] for c in policy["benchmark_channels"]]
    assert "@mrnightmare" in handles
    assert "@LetsReadPodcast" in handles
    assert policy["checkpoint_schedule_hours"] == [12, 24, 48]


def test_validate_packaging_approves_photoreal_left_text_package() -> None:
    res = validate_packaging_submission(_valid_package())
    assert res["verdict"] == "approve"
    assert res["violations"] == []
    assert res["score"] >= 8.5


def test_validate_packaging_rejects_cartoon_poster_and_wrong_layout() -> None:
    bad = _valid_package()
    bad["thumbnail"]["aesthetic"] = "cartoon_screamer"
    bad["thumbnail"]["layout"] = "text_right_subject_left"
    bad["thumbnail"]["text"] = "THIS IS WAY TOO MANY WORDS FOR MOBILE"
    bad["benchmark_channels_audited"] = []

    res = validate_packaging_submission(bad)
    assert res["verdict"] == "reject"
    codes = {v["code"] for v in res["violations"]}
    assert "forbidden_thumbnail_aesthetic" in codes
    assert "invalid_thumbnail_layout" in codes
    assert "thumbnail_too_many_words" in codes
    assert "missing_benchmark_audit" in codes


def test_diagnose_checkpoint_triggers_packaging_swap_on_low_ctr() -> None:
    diag = diagnose_checkpoint(
        12,
        {"views": 18, "impressions": 850, "ctr_pct": 2.1, "avg_view_pct": 48.0},
    )
    assert diag["health"] == "needs_packaging_swap"
    assert diag["recommended_action"] == "swap_thumbnail_and_title"
    assert diag["checkpoint_hours"] == 12


def test_diagnose_checkpoint_triggers_hook_audit_on_low_retention() -> None:
    diag = diagnose_checkpoint(
        24,
        {"views": 320, "impressions": 4500, "ctr_pct": 6.4, "avg_view_pct": 22.5},
    )
    assert diag["health"] == "needs_hook_fix"
    assert diag["recommended_action"] == "audit_opening_hook_30s"


def test_diagnose_checkpoint_marks_healthy_winner() -> None:
    diag = diagnose_checkpoint(
        48,
        {"views": 2400, "impressions": 28000, "ctr_pct": 7.8, "avg_view_pct": 54.0},
    )
    assert diag["health"] == "healthy"
    assert diag["recommended_action"] == "scale_winning_format"


def test_channel_manager_role_chain_and_mcp_persistence(tmp_path) -> None:
    assert AgentRole.CHANNEL_MANAGER.value == "channel_manager"
    assert "channel_manager" in ROLE_ORDER
    assert next_role("qc") == "channel_manager"
    assert next_role("channel_manager") == "publisher"

    repo = StudioRepository(tmp_path / "studio.db")
    proj = repo.create_project(name="Mr. Kane", description="Horror")
    ep = repo.create_episode(
        project_id=proj["id"],
        title="Lighthouse",
        source_url="https://reddit.com/r/nosleep/test",
        source_text="text",
    )

    # Non-channel_manager role blocked
    with pytest.raises(PermissionError):
        dispatch_agent_tool(
            repo,
            "save_packaging_review",
            {"episode_id": ep["id"], "package": _valid_package(), "role": "artist"},
        )

    saved = dispatch_agent_tool(
        repo,
        "save_packaging_review",
        {"episode_id": ep["id"], "package": _valid_package(), "role": "channel_manager"},
    )
    assert saved["verdict"] == "approve"

    fetched = dispatch_agent_tool(repo, "get_packaging_review", {"episode_id": ep["id"]})
    assert fetched["verdict"] == "approve"

    cp = dispatch_agent_tool(
        repo,
        "record_video_checkpoint",
        {
            "episode_id": ep["id"],
            "video_id": "uyp8xBZ59a0",
            "checkpoint_hours": 12,
            "metrics": {"views": 40, "impressions": 1200, "ctr_pct": 2.9, "avg_view_pct": 46.0},
            "role": "channel_manager",
        },
    )
    assert cp["diagnosis"]["recommended_action"] == "swap_thumbnail_and_title"

    learnings = dispatch_agent_tool(repo, "list_channel_learnings", {"project_id": proj["id"]})
    assert len(learnings["learnings"]) >= 1
