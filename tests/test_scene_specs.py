"""TDD tests for Mode B persistence: scene_specs table and immutable production_mode (D-32, D-73)."""

from __future__ import annotations

import sqlite3
from pathlib import Path

import pytest

from app.repository import StudioRepository


@pytest.fixture
def repo(tmp_path: Path) -> StudioRepository:
    return StudioRepository(tmp_path / "studio.db")


@pytest.fixture
def project(repo: StudioRepository) -> dict:
    return repo.create_project("Night Shift", "Horror anthology", brand_bible="2.5D dark comic")


# ── production_mode (D-32) ─────────────────────────────────────────────────


def test_episode_defaults_to_flow_production_mode(repo: StudioRepository, project: dict) -> None:
    ep = repo.create_episode(project["id"], "The Basement Door", "", "story")
    assert ep["production_mode"] == "flow"


def test_create_episode_accepts_code_production_mode(repo: StudioRepository, project: dict) -> None:
    ep = repo.create_episode(project["id"], "Comic Scene Test", "", "story", production_mode="code")
    assert ep["production_mode"] == "code"
    reloaded = repo.get_episode(ep["id"])
    assert reloaded is not None
    assert reloaded["production_mode"] == "code"


def test_create_episode_rejects_unknown_production_mode(repo: StudioRepository, project: dict) -> None:
    with pytest.raises(ValueError, match="production_mode"):
        repo.create_episode(project["id"], "Bad Mode", "", "story", production_mode="hybrid")


def test_production_mode_is_immutable_once_set(repo: StudioRepository, project: dict) -> None:
    ep = repo.create_episode(project["id"], "Locked Mode", "", "story", production_mode="flow")
    with pytest.raises(ValueError, match="immutable|production_mode"):
        repo.update_episode(ep["id"], production_mode="code")
    assert repo.get_episode(ep["id"])["production_mode"] == "flow"


def test_production_mode_update_with_same_value_is_noop(repo: StudioRepository, project: dict) -> None:
    ep = repo.create_episode(project["id"], "Same Mode", "", "story", production_mode="code")
    updated = repo.update_episode(ep["id"], production_mode="code", title="Renamed")
    assert updated["production_mode"] == "code"
    assert updated["title"] == "Renamed"


def test_episode_blocked_reason_persists(repo: StudioRepository, project: dict) -> None:
    ep = repo.create_episode(project["id"], "Quota Paused", "", "story", production_mode="code")
    assert "blocked_reason" not in ep
    updated = repo.update_episode(ep["id"], blocked_reason="image_quota_exceeded")
    assert updated["blocked_reason"] == "image_quota_exceeded"
    cleared = repo.update_episode(ep["id"], blocked_reason="")
    assert "blocked_reason" not in cleared


def test_migration_is_idempotent_on_legacy_db_without_production_mode(tmp_path: Path) -> None:
    db_path = tmp_path / "legacy.db"
    conn = sqlite3.connect(db_path)
    conn.executescript(
        """
        CREATE TABLE projects (
            id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '',
            brand_bible TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL, updated_at TEXT NOT NULL
        );
        CREATE TABLE episodes (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
            source_url TEXT NOT NULL DEFAULT '', source_text TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL, script_draft TEXT NOT NULL DEFAULT '',
            script_final TEXT NOT NULL DEFAULT '', storyboard_json TEXT NOT NULL DEFAULT '[]',
            cost_total REAL NOT NULL DEFAULT 0, output_path TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
            starting_frame_count INTEGER NOT NULL DEFAULT 0
        );
        INSERT INTO projects VALUES ('p1', 'Legacy', '', '', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');
        INSERT INTO episodes VALUES (
            'e1', 'p1', 'Old Ep', '', '', 'discovered', '', '', '[]', 0, '',
            '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 0
        );
        """
    )
    conn.commit()
    conn.close()

    repo = StudioRepository(db_path)
    ep = repo.get_episode("e1")
    assert ep is not None
    assert ep["production_mode"] == "flow"
    assert "blocked_reason" not in ep


# ── scene_specs (M2, D-73) ─────────────────────────────────────────────────


def test_upsert_get_and_list_scene_specs_preserves_arbitrary_agent_json(
    repo: StudioRepository, project: dict
) -> None:
    ep = repo.create_episode(project["id"], "Mode B Ep", "", "story", production_mode="code")
    agent_spec = {
        "scene_number": 2,
        "duration_seconds": 4.2,
        "camera": {"type": "push_in", "from": 1.0, "to": 1.12},
        "custom_agent_field": {"nested": [1, "two", True]},
        "layers": [
            {"kind": "background", "motion": {"parallax": 0.05}},
            {"kind": "character", "motion": {"parallax": 0.2}},
        ],
    }

    saved = repo.upsert_spec(ep["id"], 2, agent_spec, template="comic_parallax_v1.html")
    assert saved["episode_id"] == ep["id"]
    assert saved["scene_number"] == 2
    assert saved["template"] == "comic_parallax_v1.html"
    assert saved["spec"] == agent_spec

    # Add scene 1 after scene 2 to confirm list_specs sorts by scene_number ASC
    repo.upsert_spec(ep["id"], 1, {"scene_number": 1, "duration_seconds": 3.5}, template="example_template.html")

    fetched = repo.get_spec(ep["id"], 2)
    assert fetched is not None
    assert fetched["spec"] == agent_spec

    listed = repo.list_specs(ep["id"])
    assert [row["scene_number"] for row in listed] == [1, 2]
    assert listed[1]["spec"]["custom_agent_field"] == {"nested": [1, "two", True]}


def test_upsert_spec_overwrites_existing_scene_and_accepts_json_string(
    repo: StudioRepository, project: dict
) -> None:
    ep = repo.create_episode(project["id"], "Overwrite Ep", "", "story", production_mode="code")
    first = repo.upsert_spec(ep["id"], 1, {"duration_seconds": 3.0}, template="v1.html")
    second = repo.upsert_spec(ep["id"], 1, '{"duration_seconds": 5.5, "mood": "dread"}', template="v2.html")

    assert second["id"] == first["id"]
    assert second["template"] == "v2.html"
    assert second["spec"] == {"duration_seconds": 5.5, "mood": "dread"}
    assert len(repo.list_specs(ep["id"])) == 1


def test_upsert_spec_rejects_invalid_episode_scene_or_json(
    repo: StudioRepository, project: dict
) -> None:
    ep = repo.create_episode(project["id"], "Bad Spec Ep", "", "story", production_mode="code")
    with pytest.raises(ValueError, match="Episode"):
        repo.upsert_spec("missing-ep", 1, {"duration_seconds": 3.0})
    with pytest.raises(ValueError, match="scene_number"):
        repo.upsert_spec(ep["id"], 0, {"duration_seconds": 3.0})
    with pytest.raises(ValueError, match="JSON|dict"):
        repo.upsert_spec(ep["id"], 1, "{not valid json")
    with pytest.raises(ValueError, match="object|dict"):
        repo.upsert_spec(ep["id"], 1, "[1, 2, 3]")


def test_get_spec_returns_none_when_absent(repo: StudioRepository, project: dict) -> None:
    ep = repo.create_episode(project["id"], "Empty Specs", "", "story", production_mode="code")
    assert repo.get_spec(ep["id"], 1) is None
    assert repo.list_specs(ep["id"]) == []
