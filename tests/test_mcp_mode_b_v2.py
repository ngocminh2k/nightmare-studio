"""Tests for M1: MCP Streamable HTTP (/mcp), stdio shim, Mode B v2 tools, and 10-episode batch queue."""

from __future__ import annotations

import base64
import io
import json
import struct
import zlib
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

from app import asset_library, mcp_server, mcp_stdio
from app.repository import StudioRepository


def _png_b64(width: int = 32, height: int = 18, rgba: tuple[int, int, int, int] = (20, 30, 40, 255)) -> str:
    def _chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    sig = b"\x89PNG\r\n\x1a\n"
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    raw = (b"\x00" + bytes(rgba) * width) * height
    data = sig + _chunk(b"IHDR", ihdr) + _chunk(b"IDAT", zlib.compress(raw)) + _chunk(b"IEND", b"")
    return base64.b64encode(data).decode("ascii")


@pytest.fixture(autouse=True)
def isolated_env(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    db_path = tmp_path / "studio.db"
    monkeypatch.setattr(mcp_server, "_DB", db_path)
    monkeypatch.setattr(asset_library, "LIBRARY_ROOT", tmp_path / "library")
    StudioRepository(db_path)
    return db_path


@pytest.fixture
def repo(isolated_env: Path) -> StudioRepository:
    return StudioRepository(isolated_env)


@pytest.fixture
def client() -> TestClient:
    return TestClient(mcp_server.app)


@pytest.fixture
def project(repo: StudioRepository) -> dict[str, Any]:
    proj = repo.create_project("Night Shift", "Dark horror series", brand_bible="2.5D dark comic")
    repo.create_character(
        proj["id"],
        "Victor Kane",
        profile="Tall investigator in charcoal coat with fur collar and silver ring",
        is_protagonist=True,
    )
    return proj


@pytest.fixture
def episode(repo: StudioRepository, project: dict[str, Any]) -> dict[str, Any]:
    return repo.create_episode(project["id"], "The Attic Ledger", "", "Raw attic story", production_mode="code")


def _mcp_call(
    client: TestClient, method: str, params: dict[str, Any] | None = None, *, req_id: int = 1, sid: str | None = None
):
    headers = {"mcp-session-id": sid} if sid else {}
    body: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
    if req_id is not None:
        body["id"] = req_id
    if params is not None:
        body["params"] = params
    return client.post("/mcp", json=body, headers=headers)


def _tool_result(resp) -> dict[str, Any]:
    payload = resp.json()
    assert payload["result"]["isError"] is False, payload
    return json.loads(payload["result"]["content"][0]["text"])


# ── MCP Streamable HTTP & Stdio ──────────────────────────────────────────────


def test_mcp_streamable_http_lifecycle_and_no_json_schema_refs(client: TestClient) -> None:
    init_resp = _mcp_call(client, "initialize", {"protocolVersion": "2025-03-26"}, req_id=1)
    assert init_resp.status_code == 200
    sid = init_resp.headers.get("mcp-session-id")
    assert sid
    assert init_resp.json()["result"]["serverInfo"]["name"] == "nightmare-studio"

    notif = client.post(
        "/mcp",
        json={"jsonrpc": "2.0", "method": "notifications/initialized"},
        headers={"mcp-session-id": sid},
    )
    assert notif.status_code == 202

    ping = _mcp_call(client, "ping", req_id=2, sid=sid)
    assert ping.json()["result"] == {}

    listed = _mcp_call(client, "tools/list", req_id=3, sid=sid)
    tools = listed.json()["result"]["tools"]
    names = {t["name"] for t in tools}
    assert {
        "save_beats",
        "save_episode_cast",
        "get_art_set_plan",
        "upsert_project_asset",
        "build_scene_specs_auto",
        "create_episode_batch",
        "get_batch_progress",
    }.issubset(names)
    # Gemini compaction safeguard: zero $ref or $defs anywhere in MCP schemas.
    raw_tools = json.dumps(tools)
    assert '"$ref"' not in raw_tools
    assert '"$defs"' not in raw_tools

    closed = client.delete("/mcp", headers={"mcp-session-id": sid})
    assert closed.status_code == 204


def test_mcp_stdio_handles_initialize_and_tools_list() -> None:
    lines = (
        "\n".join(
            [
                json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
                json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            ]
        )
        + "\n"
    )
    out = io.StringIO()
    mcp_stdio.run_stdio(io.StringIO(lines), out)
    replies = [json.loads(line) for line in out.getvalue().splitlines() if line.strip()]
    assert len(replies) == 2
    assert replies[0]["id"] == 1
    assert replies[1]["id"] == 2
    assert any(t["name"] == "create_episode_batch" for t in replies[1]["result"]["tools"])


# ── Mode B v2 Standardized Workflow Tools ────────────────────────────────────


def test_mode_b_v2_full_hybrid_workflow_via_mcp(
    client: TestClient, repo: StudioRepository, project: dict[str, Any], episode: dict[str, Any]
) -> None:
    ep_id = episode["id"]

    # 1. Narrator saves beats + script
    beats_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "save_beats",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "narrator",
                    "beats": [
                        {"beat": "Victor opens the attic hatch", "tension": 6},
                        {"beat": "Shadow entity crawls across the rafters", "tension": 9},
                    ],
                },
            },
        )
    )
    assert beats_res["beat_count"] == 2

    # 2. Director saves storyboard (with mandatory subject + environment) + cast
    sb_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "save_storyboard",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "director",
                    "scenes": [
                        {
                            "number": 1,
                            "narration": "I raised my flashlight into the attic darkness.",
                            "visual_description": "Dusty wooden attic rafters",
                            "subject": "Victor Kane",
                            "environment": "dusty attic",
                            "shot_type": "over_shoulder",
                            "story_beat": "discovery",
                            "target_duration_seconds": 4.5,
                        },
                        {
                            "number": 2,
                            "narration": "Something twisted above the beams.",
                            "visual_description": "Long-limbed shadow entity on rafters",
                            "subject": "Attic Shadow",
                            "environment": "dusty attic",
                            "shot_type": "wide_establishing",
                            "story_beat": "climax",
                            "target_duration_seconds": 4.0,
                        },
                    ],
                },
            },
        )
    )
    assert sb_res["scene_count"] == 2

    cast_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "save_episode_cast",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "director",
                    "cast": [
                        {
                            "name": "Victor Kane",
                            "role": "protagonist",
                            "profile": "ignored drift",
                            "aliases": ["I", "narrator"],
                        },
                        {
                            "name": "Attic Shadow",
                            "role": "entity",
                            "profile": "Gaunt silhouette with elongated arms",
                            "aliases": ["shadow"],
                        },
                    ],
                },
            },
        )
    )
    # Canonical roster profile is preserved unchanged!
    victor = next(c for c in cast_res["cast"] if c["name"] == "Victor Kane")
    assert "charcoal coat" in victor["profile"]
    assert victor["reused_from_roster"] is True

    # 3. Acting Director saves acting direction
    _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "save_acting_direction",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "acting_director",
                    "scenes": [
                        {
                            "scene_number": 1,
                            "subject_type": "human",
                            "rig_mode": "purposeful_prop_action",
                            "motivation": "Shining flashlight into dark rafters",
                            "required_action_asset": "Victor holding steel flashlight",
                            "active_joints": ["arm_left", "wrist_prop"],
                        },
                        {
                            "scene_number": 2,
                            "subject_type": "entity",
                            "rig_mode": "uncanny_horror_rig",
                            "motivation": "Unnatural neck twist on rafters",
                            "active_joints": ["neck_twist", "arm_left"],
                        },
                    ],
                },
            },
        )
    )

    # 4. Artist requests deterministic Art Set plan
    plan = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {"name": "get_art_set_plan", "arguments": {"episode_id": ep_id, "role": "artist"}},
        )
    )
    assert plan["total_assets"] >= 3
    assert plan["reused_count"] == 0
    assert len(plan["backgrounds"]) == 1

    # 5. Artist uploads PNG RGBA assets → stored in assets + asset_library
    bg_label = plan["backgrounds"][0]["label"]
    bg_up = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "upsert_project_asset",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "artist",
                    "kind": "background",
                    "label": bg_label,
                    "image_bytes": _png_b64(),
                    "prompt": "Dusty attic rafters 16:9 dark comic",
                },
            },
        )
    )
    assert Path(bg_up["path"]).is_file()
    assert Path(bg_up["library_path"]).is_file()

    char_up = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "upsert_project_asset",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "artist",
                    "kind": "character",
                    "label": "Victor Kane",
                    "image_bytes": _png_b64(),
                    "prompt": "Victor Kane transparent RGBA",
                },
            },
        )
    )
    assert char_up["has_alpha"] is True

    # Re-check plan: uploaded assets are now marked reused!
    plan_after = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {"name": "get_art_set_plan", "arguments": {"episode_id": ep_id, "role": "artist"}},
        )
    )
    assert plan_after["reused_count"] >= 1

    # 6. Manual override on scene 2 + auto-build baseline specs
    _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "upsert_spec",
                "arguments": {
                    "episode_id": ep_id,
                    "scene_number": 2,
                    "role": "artist",
                    "template": "action_flashlight_confrontation.html",
                    "spec_json": {
                        "manual_override": True,
                        "template": "action_flashlight_confrontation.html",
                        "assets": {},
                    },
                },
            },
        )
    )
    specs_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {"name": "build_scene_specs_auto", "arguments": {"episode_id": ep_id, "role": "artist"}},
        )
    )
    assert specs_res["generated"] == 1
    assert specs_res["preserved_manual"] == 1

    # 7. Trigger mechanical pipeline stages
    trig = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {"name": "trigger_mode_b_pipeline", "arguments": {"episode_id": ep_id, "role": "orchestrator"}},
        )
    )
    assert [j["kind"] for j in trig["queued_jobs"]] == ["video", "audio", "assemble"]

    # 8. Publisher submits metadata & schedules after QC pass
    pkg = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "submit_package_metadata",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "publisher",
                    "title": "I Found Something Living Above My Attic Ceiling",
                    "tags": ["nosleep", "horror"],
                    "srt_text": "1\n00:00:00,000 --> 00:00:04,500\nI raised my flashlight.\n",
                },
            },
        )
    )
    assert pkg["publish_status"] == "draft"

    # Without QC pass, schedule_publish refuses cleanly
    denied = _mcp_call(
        client,
        "tools/call",
        {
            "name": "schedule_publish",
            "arguments": {"episode_id": ep_id, "role": "publisher", "planned_for": "2026-12-25T18:00:00Z"},
        },
    )
    assert denied.json()["result"]["isError"] is True

    # With force=true (or after QC pass), schedule succeeds
    sched = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "schedule_publish",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "publisher",
                    "planned_for": "2026-12-25T18:00:00Z",
                    "force": True,
                },
            },
        )
    )
    assert sched["publish_status"] == "scheduled"
    assert sched["scheduled_for"] == "2026-12-25T18:00:00Z"


# ── Multi-Episode Batch Queue ("Tạo 10 tập") ─────────────────────────────────


def test_create_10_episode_batch_and_track_progress_with_quota_block(
    client: TestClient, repo: StudioRepository, project: dict[str, Any]
) -> None:
    created = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "create_episode_batch",
                "arguments": {
                    "project_id": project["id"],
                    "name": "Season 2 Night Shift",
                    "count": 10,
                    "production_mode": "code",
                    "series_mode": "serialized",
                    "role": "orchestrator",
                },
            },
        )
    )
    assert created["count"] == 10
    batch_id = created["batch"]["id"]
    ep_ids = [e["episode_id"] for e in created["episodes"]]
    assert len(ep_ids) == 10

    # Simulate episode 1 done and episode 2 blocked on Antigravity image quota
    with repo._connection() as conn:
        conn.execute("UPDATE episodes SET status = ? WHERE id = ?", ("awaiting_final_review", ep_ids[0]))
        conn.execute(
            "UPDATE episodes SET status = ?, blocked_reason = ? WHERE id = ?",
            ("blocked", "image_quota_exceeded", ep_ids[1]),
        )

    progress = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {"name": "get_batch_progress", "arguments": {"batch_id": batch_id}},
        )
    )
    assert progress["summary"]["total"] == 10
    assert progress["summary"]["completed"] == 1
    assert progress["summary"]["blocked"] == 1
    assert progress["summary"]["remaining"] == 9
    # Resumes right at the blocked episode!
    assert progress["next_episode_id"] == ep_ids[1]


# ── Agent Runtime Full Mode C Parity Tools (SFX, Story TTS Markup, EDL, Chroma Cutout, SEO, Thumbnail A/B) ─


def _chroma_green_sprite_b64() -> str:
    """Build a small opaque PNG with a #00FF00 chroma-green backdrop and dark subject in the center."""
    import io

    from PIL import Image

    img = Image.new("RGBA", (32, 32), (0, 255, 0, 255))
    for y in range(10, 22):
        for x in range(10, 22):
            img.putpixel((x, y), (30, 35, 45, 255))
    buf = io.BytesIO()
    img.save(buf, format="PNG")
    return base64.b64encode(buf.getvalue()).decode("ascii")


def test_agent_runtime_mode_c_parity_tools_zero_external_llm(
    client: TestClient, repo: StudioRepository, project: dict[str, Any], episode: dict[str, Any]
) -> None:
    ep_id = episode["id"]
    out_dir = repo.database_path.parent / "outputs" / ep_id

    # 1. Chroma-green sprite uploaded by Artist auto-runs Mode C HSV cutout + 4px de-spill
    up = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "upsert_project_asset",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "artist",
                    "kind": "character",
                    "label": "Attic Shadow",
                    "image_bytes": _chroma_green_sprite_b64(),
                    "prompt": "Shadow entity on #00FF00 green screen",
                },
            },
        )
    )
    assert up["chroma_cutout_applied"] is True
    assert up["has_alpha"] is True
    from PIL import Image

    with Image.open(up["path"]) as cut_img:
        # Corner green screen must now be transparent (alpha == 0)
        assert cut_img.convert("RGBA").getpixel((0, 0))[3] == 0
        # Center dark subject remains opaque
        assert cut_img.convert("RGBA").getpixel((16, 16))[3] == 255

    # 2. SFX catalog + Agent Runtime SFX plan -> sfx_plan.json
    catalog = _tool_result(_mcp_call(client, "tools/call", {"name": "list_sfx_catalog", "arguments": {}}))
    assert "sfx" in catalog and "bgm" in catalog

    sfx_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "save_sfx_plan",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "acting_director",
                    "cues": [
                        {
                            "scene_number": 1,
                            "sfx_id": "creak_door",
                            "offset_s": 0.4,
                            "volume": 1.1,
                            "reason": "attic hatch",
                        }
                    ],
                },
            },
        )
    )
    assert sfx_res["cue_count"] == 1
    assert (out_dir / "sfx_plan.json").is_file()

    # 3. Story TTS markup authored by Narrator -> story_voice_markup.json (skips 9Router in regenerate-mrkane-story.py)
    markup_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "save_story_tts_markup",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "narrator",
                    "scenes": [
                        {
                            "scene_number": 1,
                            "emotion": "dread",
                            "narration": "I heard footsteps above the ceiling.",
                            "markup": "[emotion:dread] [slow] I heard footsteps... [pause 0.6s] above the ceiling.",
                        }
                    ],
                },
            },
        )
    )
    assert markup_res["scene_count"] == 1
    assert (out_dir / "story_voice_markup.json").is_file()

    # 4. Agent Runtime EDL -> edit_decision_list.json
    edl_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "save_edl",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "director",
                    "edl": [{"scene_number": 1, "start_seconds": 0.0, "end_seconds": 4.2, "playback_rate": 1.0}],
                },
            },
        )
    )
    assert edl_res["entry_count"] == 1
    assert (out_dir / "edit_decision_list.json").is_file()

    # 5. Empirical YouTube SEO + exact .srt & 00:00 chapters from story_alignment.json
    (out_dir / "story_alignment.json").write_text(
        json.dumps(
            {
                "scenes": [
                    {"scene_number": 1, "start_time": 0.0, "end_time": 4.5, "narration": "I raised my flashlight."}
                ]
            }
        ),
        encoding="utf-8",
    )
    seo_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "get_youtube_seo_evidence",
                "arguments": {"episode_id": ep_id, "role": "channel_manager", "refresh_network": False},
            },
        )
    )
    assert seo_res["srt_cue_count"] == 1
    assert Path(seo_res["srt_path"]).is_file()

    # 6. Compose text_left_subject_right 1280x720 Thumbnail A & B from Artist Nano Banana 3 raw PNGs
    thumb_res = _tool_result(
        _mcp_call(
            client,
            "tools/call",
            {
                "name": "compose_thumbnail_ab",
                "arguments": {
                    "episode_id": ep_id,
                    "role": "artist",
                    "thumb_a_bytes": _png_b64(64, 36),
                    "thumb_a_hook_lines": ["DON'T LOOK", "IN THE ATTIC"],
                    "thumb_b_bytes": _png_b64(64, 36),
                    "thumb_b_hook_lines": ["IT LIVES", "ABOVE ME"],
                },
            },
        )
    )
    assert thumb_res["layout"] == "text_left_subject_right"
    assert Path(thumb_res["thumbnail_a_path"]).is_file()
    assert Path(thumb_res["thumbnail_b_path"]).is_file()
    with Image.open(thumb_res["thumbnail_a_path"]) as th:
        assert th.size == (1280, 720)
