"""TDD tests for M3: Mode B pipeline integration (JobRunner, EpisodeProductionService, Scheduler)."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from app.domain import EpisodeStatus
from app.jobs import JobRunner
from app.mode_b import ModeBRenderResult, MotionCapabilityReport
from app.platform.scheduler import stage_resource
from app.production import EpisodeProductionService
from app.repository import StudioRepository


class _ForbiddenMediaProvider:
    """Fails immediately if Mode B ever touches an AI media provider (AC-D-01, AC-D-06)."""

    name = "forbidden_flow"

    def generate_image(self, *args: Any, **kwargs: Any) -> Path:
        raise AssertionError("Mode B must NEVER call media_provider.generate_image()")

    def generate_video(self, *args: Any, **kwargs: Any) -> Path:
        raise AssertionError("Mode B must NEVER call media_provider.generate_video()")


class _StubAudioProvider:
    name = "stub_tts"

    def generate_speech(self, text: str, output_path: Path, voice: str = "mrkane") -> Path:
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_bytes(b"ID3" + b"\x00" * 2048)
        return output_path


def _advance_to(repo: StudioRepository, episode_id: str, target: EpisodeStatus) -> None:
    chain = [
        EpisodeStatus.SELECTED,
        EpisodeStatus.REWRITTEN,
        EpisodeStatus.AWAITING_SCRIPT_REVIEW,
        EpisodeStatus.SCRIPT_APPROVED,
        EpisodeStatus.STORYBOARDED,
        EpisodeStatus.AWAITING_ASSET_REVIEW,
        EpisodeStatus.ASSETS_APPROVED,
        EpisodeStatus.ASSETS_READY,
        EpisodeStatus.AUDIO_READY,
    ]
    for st in chain:
        repo.transition_episode(episode_id, st)
        if st == target:
            return


@pytest.fixture
def repo(tmp_path: Path) -> StudioRepository:
    return StudioRepository(tmp_path / "studio.db")


@pytest.fixture
def mode_b_episode(repo: StudioRepository, tmp_path: Path) -> dict[str, Any]:
    project = repo.create_project("Night Shift", "Horror")
    ep = repo.create_episode(project["id"], "The Clocktower", "", "source", production_mode="code")
    scenes = [
        {"number": 1, "scene_number": 1, "narration": "The tower bell struck once.", "target_duration_seconds": 4.2},
        {"number": 2, "scene_number": 2, "narration": "A shadow leaned over the rail.", "target_duration_seconds": 3.8},
    ]
    repo.update_episode(ep["id"], script_draft="Script.", script_final="Script.", storyboard=scenes)
    # Agent-submitted starting frames
    assets_dir = tmp_path / "outputs" / ep["id"] / "assets"
    assets_dir.mkdir(parents=True, exist_ok=True)
    for num in (1, 2):
        img = assets_dir / f"scene-{num:03d}.png"
        img.write_bytes(b"\x89PNG\r\n\x1a\n" + b"\x00" * 32)
        repo.upsert_starting_frame(
            ep["id"],
            num,
            str(img),
            provider="antigravity",
            model="nano-banana-3",
            submitted_by="agent",
        )
    return repo.get_episode(ep["id"])  # type: ignore[return-value]


# ── scheduler resource routing ─────────────────────────────────────────────


def test_stage_resource_routes_mode_b_video_to_code_render() -> None:
    assert stage_resource("video") == "flow.render"
    assert stage_resource("video", production_mode="flow") == "flow.render"
    assert stage_resource("video", production_mode="code") == "code.render"


def test_job_runner_enqueue_assigns_code_render_for_mode_b_episode(
    repo: StudioRepository, mode_b_episode: dict[str, Any]
) -> None:
    runner = JobRunner(repo, media_provider=_ForbiddenMediaProvider(), audio_provider=_StubAudioProvider())
    job = runner.enqueue(mode_b_episode["id"], "video")
    assert job["resource"] == "code.render"


# ── Mode B video stage ─────────────────────────────────────────────────────


def test_mode_b_video_stage_renders_via_hyperframes_without_calling_flow(
    repo: StudioRepository, mode_b_episode: dict[str, Any]
) -> None:
    _advance_to(repo, mode_b_episode["id"], EpisodeStatus.AUDIO_READY)
    for num, dur in ((1, 4.2), (2, 3.8)):
        repo.upsert_spec(
            mode_b_episode["id"],
            num,
            {"scene_number": num, "duration_seconds": dur, "assets": {"background": f"scene-{num:03d}.png"}},
            template="example_template.html",
        )

    render_calls: list[dict[str, Any]] = []

    def fake_renderer(spec: Any, template_html: str, output_path: Path, **kwargs: Any) -> ModeBRenderResult:
        out = Path(output_path)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_bytes(b"ftypmp42" + b"\x00" * 128)
        comp = out.with_suffix(".composition.html")
        comp.write_text(template_html, encoding="utf-8")
        render_calls.append({"spec": spec, "output_path": out, "kwargs": kwargs})
        report = MotionCapabilityReport(
            independent_moving_layers=1,
            has_camera_move=False,
            meets_minimum=False,
            warnings=("Slideshow warning: only 1 moving layer",),
            moving_layer_names=("character",),
        )
        return ModeBRenderResult(
            output_path=out,
            composition_path=comp,
            duration_seconds=float(spec["duration_seconds"]),
            fps=24,
            warnings=report.warnings,
            layers=[],
            motion=report,
        )

    runner = JobRunner(
        repo,
        media_provider=_ForbiddenMediaProvider(),
        audio_provider=_StubAudioProvider(),
        mode_b_renderer=fake_renderer,
    )
    job = runner.enqueue(mode_b_episode["id"], "video")
    completed = runner.run(job["id"])

    assert completed["status"] == "completed"
    assert completed["result"]["provider"] == "hyperframes"
    assert completed["result"]["production_mode"] == "code"
    assert completed["result"]["clip_count"] == 2
    assert len(render_calls) == 2

    updated = repo.get_episode(mode_b_episode["id"])
    assert updated["status"] == EpisodeStatus.AWAITING_FINAL_REVIEW.value
    assert updated["production_mode"] == "code"
    assert all(Path(s["video_path"]).is_file() for s in updated["storyboard"])

    manifest = json.loads(Path(completed["result"]["video_manifest"]).read_text(encoding="utf-8"))
    assert manifest["provider"] == "hyperframes"
    assert manifest["production_mode"] == "code"

    activity_messages = [a["message"] for a in repo.list_activity(mode_b_episode["id"])]
    assert any("Slideshow warning" in msg for msg in activity_messages)


def test_mode_b_blocks_resumably_when_scene_spec_is_missing_and_never_switches_mode(
    repo: StudioRepository, mode_b_episode: dict[str, Any]
) -> None:
    _advance_to(repo, mode_b_episode["id"], EpisodeStatus.AUDIO_READY)
    # Only scene 1 has a spec; scene 2 is missing!
    repo.upsert_spec(
        mode_b_episode["id"],
        1,
        {"scene_number": 1, "duration_seconds": 4.2},
        template="example_template.html",
    )

    rendered_scenes: list[int] = []

    def fake_renderer(spec: Any, template_html: str, output_path: Path, **kwargs: Any) -> ModeBRenderResult:
        out = Path(output_path)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_bytes(b"ftypmp42" + b"\x00" * 128)
        rendered_scenes.append(int(spec["scene_number"]))
        report = MotionCapabilityReport(2, True, True, (), ("background", "character"))
        return ModeBRenderResult(out, out.with_suffix(".html"), 4.0, 24, (), [], report)

    runner = JobRunner(
        repo,
        media_provider=_ForbiddenMediaProvider(),
        audio_provider=_StubAudioProvider(),
        mode_b_renderer=fake_renderer,
    )
    service = EpisodeProductionService(repo, runner)

    # First resume blocks on missing spec for scene 2 (never switches to flow, never calls Flow)
    paused = service.resume(mode_b_episode["id"], approve_all=True)
    assert paused["blocked_reason"] == "missing_scene_spec"
    assert paused["status"] == EpisodeStatus.AUDIO_READY.value
    assert paused["production_mode"] == "code"
    assert rendered_scenes == []

    # Supply missing spec for scene 2, then resume -> advances to AWAITING_FINAL_REVIEW
    repo.upsert_spec(
        mode_b_episode["id"],
        2,
        {"scene_number": 2, "duration_seconds": 3.8},
        template="example_template.html",
    )
    resumed = service.resume(mode_b_episode["id"], approve_all=True)
    assert resumed["status"] == EpisodeStatus.AWAITING_FINAL_REVIEW.value
    assert resumed["production_mode"] == "code"
    assert rendered_scenes == [1, 2]


def test_mode_b_resume_from_assets_ready_runs_audio_then_code_video(
    repo: StudioRepository, mode_b_episode: dict[str, Any]
) -> None:
    _advance_to(repo, mode_b_episode["id"], EpisodeStatus.ASSETS_READY)
    for num in (1, 2):
        repo.upsert_spec(
            mode_b_episode["id"],
            num,
            {"scene_number": num, "duration_seconds": 4.0},
            template="example_template.html",
        )

    def fake_renderer(spec: Any, template_html: str, output_path: Path, **kwargs: Any) -> ModeBRenderResult:
        out = Path(output_path)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_bytes(b"ftypmp42" + b"\x00" * 128)
        report = MotionCapabilityReport(2, True, True, (), ("background", "character"))
        return ModeBRenderResult(out, out.with_suffix(".html"), 4.0, 24, (), [], report)

    runner = JobRunner(
        repo,
        media_provider=_ForbiddenMediaProvider(),
        audio_provider=_StubAudioProvider(),
        mode_b_renderer=fake_renderer,
    )
    service = EpisodeProductionService(repo, runner)
    finished = service.resume(mode_b_episode["id"], approve_all=True)

    assert finished["status"] == EpisodeStatus.AWAITING_FINAL_REVIEW.value
    assert finished["production_mode"] == "code"
    ep_out = repo.database_path.parent / "outputs" / mode_b_episode["id"]
    assert (ep_out / "episode_manifest.json").is_file()
    assert (ep_out / "video_manifest.json").is_file()


def test_mode_b_skips_already_rendered_clips_on_resume(repo: StudioRepository, mode_b_episode: dict[str, Any]) -> None:
    _advance_to(repo, mode_b_episode["id"], EpisodeStatus.AUDIO_READY)
    for num in (1, 2):
        repo.upsert_spec(
            mode_b_episode["id"],
            num,
            {"scene_number": num, "duration_seconds": 4.0},
            template="example_template.html",
        )
    # Pre-populate clip 1 on disk (simulating crash after scene 1 — AC-A-05)
    clip1 = repo.database_path.parent / "outputs" / mode_b_episode["id"] / "clips" / "scene-001.mp4"
    clip1.parent.mkdir(parents=True, exist_ok=True)
    clip1.write_bytes(b"ftypmp42" + b"\x00" * 64)

    rendered: list[int] = []

    def fake_renderer(spec: Any, template_html: str, output_path: Path, **kwargs: Any) -> ModeBRenderResult:
        out = Path(output_path)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_bytes(b"ftypmp42" + b"\x00" * 128)
        rendered.append(int(spec["scene_number"]))
        report = MotionCapabilityReport(2, True, True, (), ("background", "character"))
        return ModeBRenderResult(out, out.with_suffix(".html"), 4.0, 24, (), [], report)

    runner = JobRunner(
        repo,
        media_provider=_ForbiddenMediaProvider(),
        audio_provider=_StubAudioProvider(),
        mode_b_renderer=fake_renderer,
    )
    job = runner.enqueue(mode_b_episode["id"], "video")
    completed = runner.run(job["id"])

    assert completed["status"] == "completed"
    assert rendered == [2]


def test_end_to_end_mcp_to_mode_b_pipeline_with_real_composition_and_contract(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Full Agent <-> Studio Mode B flow: MCP submissions -> real build_composition -> Mode B video stage."""
    import base64
    import struct
    import zlib
    from fastapi.testclient import TestClient

    from app import mcp_server
    from app.mode_b import render_clip

    db_path = tmp_path / "studio.db"
    monkeypatch.setattr(mcp_server, "_DB", db_path)
    repo = StudioRepository(db_path)
    project = repo.create_project("Night Shift", "Horror")
    client = TestClient(mcp_server.app)

    def _call(name: str, args: dict[str, Any]) -> dict[str, Any]:
        resp = client.post("/tools/call", json={"name": name, "arguments": args})
        assert resp.status_code == 200, resp.text
        return json.loads(resp.json()["content"][0]["text"])

    def _png() -> str:
        def _chunk(tag: bytes, data: bytes) -> bytes:
            return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

        ihdr = struct.pack(">IIBBBBB", 16, 9, 8, 6, 0, 0, 0)
        idat = zlib.compress((b"\x00" + bytes((10, 12, 16, 255)) * 16) * 9)
        return base64.b64encode(
            b"\x89PNG\r\n\x1a\n" + _chunk(b"IHDR", ihdr) + _chunk(b"IDAT", idat) + _chunk(b"IEND", b"")
        ).decode("ascii")

    # 1. Agent opens Mode B episode, submits script, storyboard, PNG frame, and scene spec via MCP
    ep = _call("create_episode", {"project_id": project["id"], "title": "Mode B E2E", "production_mode": "code"})
    ep_id = ep["id"]
    _call("save_script", {"episode_id": ep_id, "script_md": "The hallway froze in silence.", "role": "narrator"})
    _call(
        "save_storyboard",
        {
            "episode_id": ep_id,
            "scenes": [{"scene_number": 1, "narration": "The hallway froze in silence.", "target_duration": 3.5}],
            "role": "director",
        },
    )
    frame = _call(
        "upsert_starting_frame",
        {"episode_id": ep_id, "scene_number": 1, "image_bytes": _png(), "prompt": "Dark hall", "role": "artist"},
    )
    assert frame["provider"] == "antigravity"
    _call(
        "upsert_spec",
        {
            "episode_id": ep_id,
            "scene_number": 1,
            "spec_json": {
                "scene_number": 1,
                "duration_seconds": 3.5,
                "assets": {"background": "scene-001.png", "character": "scene-001.png"},
            },
            "template": "comic_parallax_v1.html",
            "role": "artist",
        },
    )

    # 2. Advance episode to ASSETS_READY and run through EpisodeProductionService.resume with real build_composition + mocked CLI
    _advance_to(repo, ep_id, EpisodeStatus.ASSETS_READY)
    invoked_argvs: list[list[str]] = []

    class _Proc:
        returncode = 0
        stdout = "ok"
        stderr = ""

    def _fake_hf(argv: list[str], **kwargs: Any) -> _Proc:
        invoked_argvs.append(list(argv))
        out_idx = argv.index("-o") + 1
        out_file = Path(argv[out_idx])
        out_file.parent.mkdir(parents=True, exist_ok=True)
        out_file.write_bytes(b"ftypmp42" + b"\x00" * 256)
        return _Proc()

    def _real_mode_b_with_stub_cli(spec: Any, template_html: str, output_path: Path, **kwargs: Any):
        return render_clip(
            spec,
            template_html,
            output_path,
            assets_root=kwargs.get("assets_root"),
            runner=_fake_hf,
            probe=lambda p: 3.5,
            hyperframes_bin="hyperframes",
        )

    runner = JobRunner(
        repo,
        media_provider=_ForbiddenMediaProvider(),
        audio_provider=_StubAudioProvider(),
        mode_b_renderer=_real_mode_b_with_stub_cli,
    )
    service = EpisodeProductionService(repo, runner)
    finished = service.resume(ep_id, approve_all=True)

    assert finished["status"] == EpisodeStatus.AWAITING_FINAL_REVIEW.value
    assert finished["production_mode"] == "code"
    assert len(invoked_argvs) == 1
    assert invoked_argvs[0][:2] == ["hyperframes", "render"]
    assert "--format" in invoked_argvs[0] and "mp4" in invoked_argvs[0]
