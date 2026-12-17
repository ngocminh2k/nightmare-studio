"""TDD tests for the M2 Agent<->Studio MCP tool surface (D-55, D-56, D-61, D-73, D-83, D-88)."""

from __future__ import annotations

import base64
import json
import struct
import zlib
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

from app import mcp_server
from app.domain import EpisodeStatus
from app.mcp_agent_tools import AGENT_TOOLS
from app.repository import StudioRepository


def _make_png_bytes(width: int = 16, height: int = 9, rgba: tuple[int, int, int, int] = (12, 14, 18, 255)) -> bytes:
    """Build a valid minimal RGBA PNG in stdlib (real magic bytes + IHDR + IDAT + IEND)."""

    def _chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    sig = b"\x89PNG\r\n\x1a\n"
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    row = b"\x00" + bytes(rgba) * width
    raw = row * height
    idat = zlib.compress(raw)
    return sig + _chunk(b"IHDR", ihdr) + _chunk(b"IDAT", idat) + _chunk(b"IEND", b"")


def call_tool(client: TestClient, name: str, args: dict[str, Any] | None = None):
    return client.post("/tools/call", json={"name": name, "arguments": args or {}})


def tool_payload(response) -> dict[str, Any]:
    return json.loads(response.json()["content"][0]["text"])


@pytest.fixture(autouse=True)
def scratch_db(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    db_path = tmp_path / "studio.db"
    monkeypatch.setattr(mcp_server, "_DB", db_path)
    StudioRepository(db_path)
    monkeypatch.setenv("NIGHTMARE_MEDIA_MODE", "not_configured")
    monkeypatch.setenv("NIGHTMARE_AUDIO_MODE", "deterministic")
    return db_path


@pytest.fixture
def repo(scratch_db: Path) -> StudioRepository:
    return StudioRepository(scratch_db)


@pytest.fixture
def client() -> TestClient:
    return TestClient(mcp_server.app)


@pytest.fixture
def project(repo: StudioRepository) -> dict[str, Any]:
    return repo.create_project("Night Shift", "Horror anthology", brand_bible="Dark 2.5D comic")


@pytest.fixture
def mode_b_episode(repo: StudioRepository, project: dict[str, Any]) -> dict[str, Any]:
    return repo.create_episode(project["id"], "The Hollow Clock", "", "raw source", production_mode="code")


# ── save_script ────────────────────────────────────────────────────────────


def test_save_script_persists_verbatim_without_role(
    client: TestClient, repo: StudioRepository, mode_b_episode: dict[str, Any]
) -> None:
    script = "# The Hollow Clock\n\nI heard the pendulum stop at 3:14 a.m. Exact text.\n"
    resp = call_tool(client, "save_script", {"episode_id": mode_b_episode["id"], "script_md": script})
    assert resp.status_code == 200
    payload = tool_payload(resp)
    assert payload["episode_id"] == mode_b_episode["id"]
    assert payload["chars"] == len(script)

    ep = repo.get_episode(mode_b_episode["id"])
    assert ep["script_draft"] == script
    assert ep["script_final"] == script


def test_save_script_enforces_role_when_provided(
    client: TestClient, mode_b_episode: dict[str, Any]
) -> None:
    bad = call_tool(
        client,
        "save_script",
        {"episode_id": mode_b_episode["id"], "script_md": "hello", "role": "artist"},
    )
    assert bad.status_code == 500
    assert "not allowed" in bad.json()["error"].lower()

    ok = call_tool(
        client,
        "save_script",
        {"episode_id": mode_b_episode["id"], "script_md": "hello narrator", "role": "narrator"},
    )
    assert ok.status_code == 200


# ── save_storyboard ────────────────────────────────────────────────────────


def test_save_storyboard_normalizes_scene_numbers_and_fields(
    client: TestClient, repo: StudioRepository, mode_b_episode: dict[str, Any]
) -> None:
    scenes = [
        {
            "scene_number": 1,
            "narration": "The hallway smelled of wet cedar.",
            "shot_type": "wide_establishing",
            "beat": "dread",
            "mood": "eerie",
            "target_duration": 4.2,
            "image_prompt": "Dark hallway, 2.5D comic",
            "motion_prompt": "Slow push in down dark hallway",
        },
        {
            "scene_number": 2,
            "narration": "A hand rested on the banister.",
            "shot_type": "close_up_detail",
            "beat": "tension",
            "mood": "cold",
            "target_duration": 3.8,
            "image_prompt": "Pale hand on wooden banister",
            "motion_prompt": "Subtle camera tilt up",
        },
    ]
    resp = call_tool(
        client,
        "save_storyboard",
        {"episode_id": mode_b_episode["id"], "scenes": scenes, "role": "director"},
    )
    assert resp.status_code == 200
    payload = tool_payload(resp)
    assert payload["scene_count"] == 2

    ep = repo.get_episode(mode_b_episode["id"])
    assert len(ep["storyboard"]) == 2
    assert ep["storyboard"][0]["number"] == 1
    assert ep["storyboard"][0]["scene_number"] == 1
    assert ep["storyboard"][0]["target_duration_seconds"] == 4.2
    assert ep["storyboard"][0]["prompt"] == "Dark hallway, 2.5D comic"


def test_save_storyboard_rejects_wrong_role_and_empty_scenes(
    client: TestClient, mode_b_episode: dict[str, Any]
) -> None:
    bad_role = call_tool(
        client,
        "save_storyboard",
        {"episode_id": mode_b_episode["id"], "scenes": [{"scene_number": 1, "narration": "x"}], "role": "qc"},
    )
    assert bad_role.status_code == 500
    assert "not allowed" in bad_role.json()["error"].lower()

    empty = call_tool(client, "save_storyboard", {"episode_id": mode_b_episode["id"], "scenes": []})
    assert empty.status_code == 500


# ── upsert_starting_frame ──────────────────────────────────────────────────


def test_upsert_starting_frame_accepts_base64_png_and_writes_assets_file(
    client: TestClient, repo: StudioRepository, mode_b_episode: dict[str, Any], scratch_db: Path
) -> None:
    repo.update_episode(mode_b_episode["id"], storyboard=[{"number": 1, "narration": "Scene 1"}])
    png_bytes = _make_png_bytes(32, 18)
    b64 = base64.b64encode(png_bytes).decode("ascii")

    resp = call_tool(
        client,
        "upsert_starting_frame",
        {
            "episode_id": mode_b_episode["id"],
            "scene_number": 1,
            "image_bytes": b64,
            "prompt": "Victor in hallway",
            "model": "nano-banana-3",
            "role": "artist",
        },
    )
    assert resp.status_code == 200
    payload = tool_payload(resp)
    assert payload["provider"] == "antigravity"
    assert payload["model"] == "nano-banana-3"
    assert payload["submitted_by"] == "agent"
    assert payload["width"] == 32
    assert payload["height"] == 18

    expected_file = scratch_db.parent / "outputs" / mode_b_episode["id"] / "assets" / "scene-001.png"
    assert expected_file.is_file()
    assert expected_file.read_bytes() == png_bytes

    frames = repo.list_starting_frames(mode_b_episode["id"])
    assert len(frames) == 1
    assert frames[0]["provider"] == "antigravity"
    assert frames[0]["model"] == "nano-banana-3"
    meta = json.loads(frames[0]["metadata_json"])
    assert meta["submitted_by"] == "agent"
    assert meta["sha256"]


def test_upsert_starting_frame_rejects_non_png_bytes(
    client: TestClient, mode_b_episode: dict[str, Any]
) -> None:
    fake_b64 = base64.b64encode(b"NOT A PNG FILE AT ALL").decode("ascii")
    resp = call_tool(
        client,
        "upsert_starting_frame",
        {"episode_id": mode_b_episode["id"], "scene_number": 1, "image_bytes": fake_b64},
    )
    assert resp.status_code == 500
    assert "png" in resp.json()["error"].lower()


def test_upsert_starting_frame_accepts_image_path(
    client: TestClient, repo: StudioRepository, mode_b_episode: dict[str, Any], tmp_path: Path
) -> None:
    src = tmp_path / "source_frame.png"
    src.write_bytes(_make_png_bytes(64, 36))
    resp = call_tool(
        client,
        "upsert_starting_frame",
        {"episode_id": mode_b_episode["id"], "scene_number": 1, "image_path": str(src)},
    )
    assert resp.status_code == 200
    payload = tool_payload(resp)
    assert payload["width"] == 64
    assert payload["height"] == 36
    assert Path(payload["path"]).is_file()


def test_upsert_starting_frame_rejects_unknown_scene_when_storyboard_exists(
    client: TestClient, repo: StudioRepository, mode_b_episode: dict[str, Any]
) -> None:
    repo.update_episode(mode_b_episode["id"], storyboard=[{"number": 1, "narration": "Only scene 1"}])
    b64 = base64.b64encode(_make_png_bytes()).decode("ascii")
    resp = call_tool(
        client,
        "upsert_starting_frame",
        {"episode_id": mode_b_episode["id"], "scene_number": 99, "image_bytes": b64},
    )
    assert resp.status_code == 500
    assert "99" in resp.json()["error"]


# ── upsert_spec ────────────────────────────────────────────────────────────


def test_upsert_spec_stores_agent_spec_verbatim(
    client: TestClient, repo: StudioRepository, mode_b_episode: dict[str, Any]
) -> None:
    spec = {
        "scene_number": 1,
        "duration_seconds": 4.2,
        "camera": {"type": "push_in"},
        "extra_flag": "kept",
    }
    resp = call_tool(
        client,
        "upsert_spec",
        {
            "episode_id": mode_b_episode["id"],
            "scene_number": 1,
            "spec_json": spec,
            "template": "comic_parallax_v1.html",
            "role": "artist",
        },
    )
    assert resp.status_code == 200
    payload = tool_payload(resp)
    assert payload["scene_number"] == 1
    assert payload["template"] == "comic_parallax_v1.html"
    assert payload["spec"] == spec
    assert repo.get_spec(mode_b_episode["id"], 1)["spec"] == spec


# ── read tools: get_episode_context & get_character_digest ─────────────────


def test_get_episode_context_returns_full_episode_bundle(
    client: TestClient, repo: StudioRepository, project: dict[str, Any], mode_b_episode: dict[str, Any]
) -> None:
    repo.create_character(project["id"], "Victor Kane", profile="Investigator", is_protagonist=True)
    repo.update_episode(mode_b_episode["id"], script_final="Final script", storyboard=[{"number": 1, "narration": "Hi"}])
    repo.upsert_spec(mode_b_episode["id"], 1, {"scene_number": 1, "duration_seconds": 4.0}, template="t.html")

    resp = call_tool(client, "get_episode_context", {"episode_id": mode_b_episode["id"]})
    assert resp.status_code == 200
    ctx = tool_payload(resp)
    assert ctx["episode"]["id"] == mode_b_episode["id"]
    assert ctx["episode"]["production_mode"] == "code"
    assert ctx["episode"]["script_final"] == "Final script"
    assert len(ctx["specs"]) == 1
    assert ctx["project"]["name"] == "Night Shift"
    assert len(ctx["characters"]) == 1


def test_get_character_digest_returns_current_by_default(
    client: TestClient, repo: StudioRepository, project: dict[str, Any]
) -> None:
    victor = repo.create_character(project["id"], "Victor Kane", is_protagonist=True)
    ep = repo.create_episode(project["id"], "Published Ep", "", "src")
    # Advance to published
    for st in (
        EpisodeStatus.SELECTED,
        EpisodeStatus.REWRITTEN,
        EpisodeStatus.AWAITING_SCRIPT_REVIEW,
        EpisodeStatus.SCRIPT_APPROVED,
        EpisodeStatus.STORYBOARDED,
        EpisodeStatus.AWAITING_ASSET_REVIEW,
        EpisodeStatus.ASSETS_APPROVED,
        EpisodeStatus.ASSETS_READY,
        EpisodeStatus.AUDIO_READY,
        EpisodeStatus.VIDEO_READY,
        EpisodeStatus.AWAITING_FINAL_REVIEW,
        EpisodeStatus.FINAL_APPROVED,
        EpisodeStatus.PUBLISHED,
    ):
        repo.transition_episode(ep["id"], st)

    repo.save_canon_entries(
        ep["id"],
        [{"character_id": victor["id"], "event": "Found silver key", "scene_numbers": [3]}],
    )
    repo.save_character_digest(
        ep["id"],
        [
            {
                "character_id": victor["id"],
                "event": "Found silver key",
                "cause": "Searched cellar",
                "outcome": "Carries key in coat",
                "where": f"episode {ep['id']} scene 3",
                "source_episode_ids": [ep["id"]],
                "source_scene_numbers": [3],
            }
        ],
    )

    resp = call_tool(client, "get_character_digest", {"project_id": project["id"], "character_id": victor["id"]})
    assert resp.status_code == 200
    payload = tool_payload(resp)
    assert len(payload["entries"]) == 1
    assert payload["entries"][0]["event"] == "Found silver key"
    assert payload["entries"][0]["status"] == "current"


# ── additional contract tools + role boundaries (D-88) ─────────────────────


def test_create_episode_and_task_queue_tools(
    client: TestClient, repo: StudioRepository, project: dict[str, Any]
) -> None:
    created = call_tool(
        client,
        "create_episode",
        {"project_id": project["id"], "title": "Cellar Echo", "production_mode": "code"},
    )
    assert created.status_code == 200
    ep = tool_payload(created)
    assert ep["production_mode"] == "code"

    task = repo.create_task("artist", "render_mode_b_assets", {"episode_id": ep["id"]}, episode_id=ep["id"])
    pending = tool_payload(call_tool(client, "list_pending_tasks", {"role": "artist"}))
    assert len(pending["tasks"]) == 1
    assert pending["tasks"][0]["id"] == task["id"]

    claimed = tool_payload(call_tool(client, "claim_task", {"task_id": task["id"], "role": "artist"}))
    assert claimed["status"] == "claimed"

    submitted = tool_payload(
        call_tool(client, "submit_task", {"task_id": task["id"], "role": "artist", "result": {"ok": True}})
    )
    assert submitted["status"] == "submitted"


def test_role_boundaries_for_strategy_metrics_and_qc_verdict(
    client: TestClient, repo: StudioRepository, project: dict[str, Any], mode_b_episode: dict[str, Any]
) -> None:
    # Only orchestrator may update strategy or read metrics when role is specified (D-88)
    denied_strat = call_tool(
        client,
        "update_strategy",
        {
            "project_id": project["id"],
            "strategy": {"target_duration_seconds": 900},
            "rationale": "Test",
            "role": "artist",
        },
    )
    assert denied_strat.status_code == 500
    assert "not allowed" in denied_strat.json()["error"].lower()

    ok_strat = call_tool(
        client,
        "update_strategy",
        {
            "project_id": project["id"],
            "strategy": {"target_duration_seconds": 900},
            "rationale": "Retention test",
            "evidence_json": {"episodes": 3},
            "role": "orchestrator",
        },
    )
    assert ok_strat.status_code == 200
    assert tool_payload(ok_strat)["strategy"]["target_duration_seconds"] == 900

    denied_metrics = call_tool(client, "get_metrics", {"role": "narrator"})
    assert denied_metrics.status_code == 500

    ok_metrics = call_tool(client, "get_metrics", {"role": "orchestrator"})
    assert ok_metrics.status_code == 200

    # Only QC may submit verdict (D-88)
    verdict = {"overall": 8.5, "verdict": "pass", "scores": {"hook": 9}, "failing_scenes": [], "evidence": []}
    denied_qc = call_tool(
        client,
        "submit_qc_verdict",
        {"episode_id": mode_b_episode["id"], "verdict": verdict, "role": "orchestrator"},
    )
    assert denied_qc.status_code == 500

    ok_qc = call_tool(
        client,
        "submit_qc_verdict",
        {"episode_id": mode_b_episode["id"], "verdict": verdict, "role": "qc"},
    )
    assert ok_qc.status_code == 200
    assert tool_payload(ok_qc)["verdict"] == "pass"


def test_log_decision_and_project_bible_tools(
    client: TestClient, repo: StudioRepository, project: dict[str, Any]
) -> None:
    repo.create_character(project["id"], "Victor Kane", is_protagonist=True)
    bible = tool_payload(call_tool(client, "get_project_bible", {"project_id": project["id"]}))
    assert bible["project"]["name"] == "Night Shift"
    assert bible["roster_summary"]["protagonists"] == 1

    decision = tool_payload(
        call_tool(
            client,
            "log_decision",
            {
                "decision_type": "mode_selection",
                "rationale": "Selected Mode B due to Flow throttle",
                "evidence_json": {"flow_throttled": True},
                "evidence_strength": "strong",
                "project_id": project["id"],
            },
        )
    )
    assert decision["decision_type"] == "mode_selection"


def test_canon_digest_history_and_strategy_read_tools(
    client: TestClient, repo: StudioRepository, project: dict[str, Any]
) -> None:
    victor = repo.create_character(project["id"], "Victor Kane", is_protagonist=True)
    ep = repo.create_episode(project["id"], "Published Canon Ep", "", "src")
    for st in (
        EpisodeStatus.SELECTED,
        EpisodeStatus.REWRITTEN,
        EpisodeStatus.AWAITING_SCRIPT_REVIEW,
        EpisodeStatus.SCRIPT_APPROVED,
        EpisodeStatus.STORYBOARDED,
        EpisodeStatus.AWAITING_ASSET_REVIEW,
        EpisodeStatus.ASSETS_APPROVED,
        EpisodeStatus.ASSETS_READY,
        EpisodeStatus.AUDIO_READY,
        EpisodeStatus.VIDEO_READY,
        EpisodeStatus.AWAITING_FINAL_REVIEW,
        EpisodeStatus.FINAL_APPROVED,
        EpisodeStatus.PUBLISHED,
    ):
        repo.transition_episode(ep["id"], st)

    canon_resp = tool_payload(
        call_tool(
            client,
            "save_canon_entries",
            {
                "episode_id": ep["id"],
                "entries": [{"character_id": victor["id"], "event": "Heard cellar bell", "scene_numbers": [5]}],
                "role": "narrator",
            },
        )
    )
    assert canon_resp["count"] == 1

    digest_resp = tool_payload(
        call_tool(
            client,
            "save_character_digest",
            {
                "episode_id": ep["id"],
                "entries": [
                    {
                        "character_id": victor["id"],
                        "event": "Heard cellar bell",
                        "cause": "Investigated noise",
                        "outcome": "Marked door",
                        "where": f"episode {ep['id']} scene 5",
                        "source_episode_ids": [ep["id"]],
                        "source_scene_numbers": [5],
                    }
                ],
                "role": "narrator",
            },
        )
    )
    assert digest_resp["count"] == 1

    history = tool_payload(
        call_tool(
            client,
            "get_digest_entry_history",
            {"character_id": victor["id"], "episode_id": ep["id"], "scene_numbers": [5]},
        )
    )
    assert len(history["entries"]) == 1

    strat = tool_payload(call_tool(client, "get_strategy", {"project_id": project["id"], "role": "orchestrator"}))
    assert strat["project_id"] == project["id"]


def test_upsert_starting_frame_validation_errors(
    client: TestClient, mode_b_episode: dict[str, Any]
) -> None:
    missing_both = call_tool(
        client, "upsert_starting_frame", {"episode_id": mode_b_episode["id"], "scene_number": 1}
    )
    assert missing_both.status_code == 500

    bad_b64 = call_tool(
        client,
        "upsert_starting_frame",
        {"episode_id": mode_b_episode["id"], "scene_number": 1, "image_bytes": "!!!not-base64!!!"},
    )
    assert bad_b64.status_code == 500

    missing_path = call_tool(
        client,
        "upsert_starting_frame",
        {"episode_id": mode_b_episode["id"], "scene_number": 1, "image_path": "/does/not/exist.png"},
    )
    assert missing_path.status_code == 500


# ── create_episode production_mode: Mode A/B/C (D-142) ─────────────────────


def _create_episode_tool() -> dict[str, Any]:
    for tool in AGENT_TOOLS:
        if tool["name"] == "create_episode":
            return tool
    raise AssertionError("create_episode tool is missing from AGENT_TOOLS")


def test_create_episode_schema_accepts_all_three_production_modes() -> None:
    tool = _create_episode_tool()
    enum = tool["inputSchema"]["properties"]["production_mode"]["enum"]
    assert set(enum) == {"flow", "code", "gemini"}


def test_create_episode_description_mentions_gemini_mode() -> None:
    description = _create_episode_tool()["description"]
    assert "gemini" in description.lower()


def test_create_episode_persists_gemini_production_mode(
    client: TestClient, repo: StudioRepository, project: dict[str, Any]
) -> None:
    resp = call_tool(
        client,
        "create_episode",
        {"project_id": project["id"], "title": "Mode C Episode", "production_mode": "gemini"},
    )
    assert resp.status_code == 200
    ep = tool_payload(resp)
    assert ep["production_mode"] == "gemini"
    assert repo.get_episode(ep["id"])["production_mode"] == "gemini"


def test_create_episode_rejects_unknown_production_mode(
    client: TestClient, repo: StudioRepository, project: dict[str, Any]
) -> None:
    resp = call_tool(
        client,
        "create_episode",
        {"project_id": project["id"], "title": "Bogus Episode", "production_mode": "bogus"},
    )
    assert resp.status_code == 500
    assert "production_mode" in resp.json()["error"]
    assert repo.list_episodes(project["id"]) == []


def test_create_episode_defaults_to_flow_when_mode_omitted(
    client: TestClient, repo: StudioRepository, project: dict[str, Any]
) -> None:
    resp = call_tool(client, "create_episode", {"project_id": project["id"], "title": "Default Mode Episode"})
    assert resp.status_code == 200
    ep = tool_payload(resp)
    assert ep["production_mode"] == "flow"
    assert repo.get_episode(ep["id"])["production_mode"] == "flow"
