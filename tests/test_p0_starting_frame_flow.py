"""P0 contract: starting frames are generated, persisted and consumed (no approval gate).

Before this work the pipeline stopped at `audio_ready` forever:

* `generate_starting_frame()` had no caller, so nothing ever wrote a row into
  `starting_frames` and `are_all_starting_frames_approved()` was always False;
* `_run_video` only read `scene["asset_path"]`, so the table was never the source
  of the image the video stage rendered from.

Contract under test (PLATFORM_ARCHITECTURE §2.1 “invariant vs policy”, D-17, D-24):

1. every scene reaches the video stage with a real starting frame in the table;
2. the image source order is `starting_frames.path` -> `scene["asset_path"]` -> a
   clear, resumable block — never a placeholder image and never a silently
   skipped scene;
3. approval is policy, not an invariant: an unapproved frame auto-advances;
4. one Google account => `NIGHTMARE_VIDEO_CONCURRENCY` defaults to 1;
5. a clip still never exceeds 10s.
"""

from __future__ import annotations

import threading
import time
from pathlib import Path

import pytest

from app.discovery import SourceStory
from app.jobs import JobRunner
from app.production import EpisodeProductionService
from app.repository import StudioRepository

_STATUS_CHAIN = (
    "selected",
    "rewritten",
    "awaiting_script_review",
    "script_approved",
    "storyboarded",
    "awaiting_asset_review",
    "assets_approved",
    "assets_ready",
    "audio_ready",
)


class _RecordingFrameProvider:
    """Fake FlowKit provider: writes real bytes and records every request."""

    name = "p0_fake_flow"

    def __init__(self, *, fail_image: bool = False, video_delay: float = 0.0) -> None:
        self.fail_image = fail_image
        self.video_delay = video_delay
        self.image_requests: list[tuple[str, Path]] = []
        self.video_requests: list[tuple[Path, str]] = []
        self.durations: list[int | None] = []
        self.max_concurrent_video = 0
        self._inflight = 0
        self._lock = threading.Lock()

    def generate_image(self, prompt: str, output_path: Path) -> Path:
        if self.fail_image:
            raise RuntimeError("flowkit generate-image: no media returned for the active account")
        self.image_requests.append((prompt, Path(output_path)))
        path = Path(output_path)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"\x89PNG\r\n\x1a\nFRAME")
        return path

    def generate_video(
        self,
        image_path: Path,
        motion_prompt: str,
        output_path: Path,
        duration_s: int | None = None,
    ) -> Path:
        with self._lock:
            self._inflight += 1
            self.max_concurrent_video = max(self.max_concurrent_video, self._inflight)
        try:
            if self.video_delay:
                time.sleep(self.video_delay)
            self.video_requests.append((Path(image_path), motion_prompt))
            self.durations.append(duration_s)
            path = Path(output_path)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"CLIP")
            return path
        finally:
            with self._lock:
                self._inflight -= 1


def _scene(number: int, *, target_duration: float = 8.0, asset_path: str = "") -> dict:
    return {
        "number": number,
        "narration": f"Scene {number} narration: the hall exhaled once.",
        "story_beat": f"beat {number} dread",
        "visual_description": "A narrow hallway, peeling wallpaper, one lamp.",
        "shot_type": "character_portrait" if number % 2 else "wide_establishing",
        "shot": "Cinematic horror medium shot",
        "prompt": f"Prompt for scene {number}",
        "motion_prompt": "0-3s: slow push in; 3-6s: lamp flickers; 6-8s: darkness.",
        "motion_prompt_plan_version": 3,
        "target_duration_seconds": target_duration,
        "asset_path": asset_path,
        "asset_status": "uploaded" if asset_path else "pending",
    }


def _episode(
    repository: StudioRepository,
    *,
    scenes: int = 3,
    status: str = "audio_ready",
    target_duration: float = 8.0,
    uploaded_images: Path | None = None,
) -> dict:
    project = repository.create_project("P0 Stream A", "", "Slow-burn horror.")
    episode = repository.create_episode(
        project["id"],
        "P0 starting frame flow",
        f"https://example.test/p0/{scenes}/{status}",
        "A hallway kept breathing after midnight.",
    )
    storyboard = []
    for number in range(1, scenes + 1):
        asset_path = ""
        if uploaded_images is not None:
            uploaded = uploaded_images / f"uploaded-scene-{number}.png"
            uploaded.parent.mkdir(parents=True, exist_ok=True)
            uploaded.write_bytes(b"\x89PNG\r\n\x1a\nUPLOAD")
            asset_path = str(uploaded)
        storyboard.append(_scene(number, target_duration=target_duration, asset_path=asset_path))
    repository.update_episode(episode["id"], storyboard=storyboard, script_final="A hallway kept breathing.")

    for target in _STATUS_CHAIN:
        repository.transition_episode(episode["id"], target)
        if target == status:
            break
    return repository.get_episode(episode["id"])


def _frame_file(root: Path, number: int) -> Path:
    path = root / "approved_frames" / f"frame-{number:03d}.png"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"\x89PNG\r\n\x1a\nFRAME")
    return path


def _clips(episode_id: str, tmp_path: Path) -> list[Path]:
    return sorted((tmp_path / "outputs" / episode_id / "clips").glob("*.mp4"))


def _messages(repository: StudioRepository, episode_id: str) -> list[str]:
    return [str(event.get("message") or "") for event in repository.list_activity(episode_id)]


# ---------------------------------------------------------------------------
# 1. The missing stage actually runs and persists rows
# ---------------------------------------------------------------------------


def test_video_job_generates_the_missing_starting_frames_and_persists_rows(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=3)
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "completed", completed["error"]
    frames = repository.list_starting_frames(episode["id"])
    assert sorted(int(frame["scene_number"]) for frame in frames) == [1, 2, 3]
    assert all(frame["status"] == "generated" for frame in frames)
    assert all(frame["provider"] == "p0_fake_flow" for frame in frames)
    assert all(Path(frame["path"]).is_file() for frame in frames)
    assert all(frame["prompt"] for frame in frames)
    assert len(provider.image_requests) == 3

    assert len(_clips(episode["id"], tmp_path)) == 3
    assert repository.get_episode(episode["id"])["status"] == "awaiting_final_review"


def test_starting_frames_stage_can_run_right_after_the_storyboard(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=2, status="assets_ready")
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)

    completed = runner.run(runner.enqueue(episode["id"], "starting_frames")["id"])

    assert completed["status"] == "completed", completed["error"]
    assert len(repository.list_starting_frames(episode["id"])) == 2
    # Frame generation is not a workflow transition: audio/video still own the state.
    assert repository.get_episode(episode["id"])["status"] == "assets_ready"


# ---------------------------------------------------------------------------
# 2. Image source order: starting_frames.path -> asset_path -> clear block
# ---------------------------------------------------------------------------


def test_video_job_renders_from_starting_frame_path_when_asset_path_is_empty(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=2)
    frames = []
    for number in (1, 2):
        frame = _frame_file(tmp_path, number)
        repository.upsert_starting_frame(
            episode["id"], number, str(frame), prompt="p", provider="studio", model="nano"
        )
        frames.append(frame)
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "completed", completed["error"]
    assert [image for image, _ in provider.video_requests] == frames
    # Existing frames are reused: no image credits are spent again.
    assert provider.image_requests == []


def test_starting_frame_wins_over_an_uploaded_scene_image(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=1, uploaded_images=tmp_path / "uploads")
    frame = _frame_file(tmp_path, 1)
    repository.upsert_starting_frame(episode["id"], 1, str(frame), prompt="p", provider="studio")
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)

    runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert [image for image, _ in provider.video_requests] == [frame]


def test_uploaded_scene_image_is_adopted_without_spending_a_frame_render(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=2, uploaded_images=tmp_path / "uploads")
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "completed", completed["error"]
    assert provider.image_requests == []
    frames = repository.list_starting_frames(episode["id"])
    assert sorted(int(frame["scene_number"]) for frame in frames) == [1, 2]
    for frame, scene in zip(frames, repository.get_episode(episode["id"])["storyboard"]):
        assert frame["path"] == scene["asset_path"]


def test_missing_frame_that_cannot_be_generated_blocks_instead_of_rendering(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=2)
    provider = _RecordingFrameProvider(fail_image=True)
    runner = JobRunner(repository, media_provider=provider)

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "failed"
    assert completed["result"]["blocked_reason"] == "starting_frame_unavailable"
    assert completed["result"]["unavailable_scenes"] == [1, 2]
    assert "starting_frame_unavailable" in completed["error"]
    # No clip was rendered from a placeholder image.
    assert provider.video_requests == []
    assert _clips(episode["id"], tmp_path) == []
    assert repository.get_episode(episode["id"])["status"] == "audio_ready"
    assert any("STARTING_FRAME_UNAVAILABLE" in message for message in _messages(repository, episode["id"]))


# ---------------------------------------------------------------------------
# 3. Approval is policy, not an invariant
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("status", ["pending", "generated"])
def test_unapproved_starting_frames_auto_advance(tmp_path, status):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=2)
    for number in (1, 2):
        repository.upsert_starting_frame(
            episode["id"], number, str(_frame_file(tmp_path, number)), prompt="p", provider="studio", status=status
        )
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "completed", completed["error"]
    assert any("AUTO_ADVANCE" in message for message in _messages(repository, episode["id"]))
    assert len(_clips(episode["id"], tmp_path)) == 2


def test_a_rejected_frame_is_regenerated_instead_of_blocking(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=1)
    stale = _frame_file(tmp_path, 1)
    repository.upsert_starting_frame(episode["id"], 1, str(stale), prompt="p", provider="studio", status="regenerated")
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "completed", completed["error"]
    assert len(provider.image_requests) == 1
    frame = repository.list_starting_frames(episode["id"])[0]
    assert frame["status"] == "generated"
    assert frame["path"] != str(stale)


def test_existing_frames_are_not_regenerated_on_a_second_pass(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=2)
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)
    runner.run(runner.enqueue(episode["id"], "video")["id"])
    renders = len(provider.image_requests)

    summary = runner.ensure_starting_frames(repository.get_episode(episode["id"]))

    assert summary["generated"] == []
    assert summary["auto_advanced"] == [1, 2]
    assert len(provider.image_requests) == renders


# ---------------------------------------------------------------------------
# 4. Blocked episodes stay resumable through the production service
# ---------------------------------------------------------------------------


def test_production_resume_reports_a_blocked_reason_and_resumes_after_recovery(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=2)
    provider = _RecordingFrameProvider(fail_image=True)
    runner = JobRunner(repository, media_provider=provider)
    service = EpisodeProductionService(repository, runner)

    blocked = service.resume(episode["id"], approve_all=True)

    assert blocked["status"] == "audio_ready"
    assert blocked["blocked_reason"] == "starting_frame_unavailable"
    assert _clips(episode["id"], tmp_path) == []
    assert any("BLOCKED" in message for message in _messages(repository, episode["id"]))

    runner.media_provider = _RecordingFrameProvider()
    resumed = service.resume(episode["id"], approve_all=True)

    assert resumed["status"] == "awaiting_final_review"
    assert "blocked_reason" not in resumed
    assert len(_clips(episode["id"], tmp_path)) == 2


def test_produce_runs_end_to_end_when_frames_can_be_generated(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    project = repository.create_project("P0 end to end", "", "Slow-burn horror.")
    runner = JobRunner(repository, media_provider=_RecordingFrameProvider())
    service = EpisodeProductionService(repository, runner)
    source = SourceStory(
        "The p0 story", "https://old.reddit.com/r/nosleep/comments/p0", "A hallway kept breathing. " * 40
    )

    episode = service.produce(project["id"], source, approve_all=True)
    uploads = tmp_path / "uploads"
    uploads.mkdir(parents=True, exist_ok=True)
    storyboard = repository.get_episode(episode["id"])["storyboard"]
    for scene in storyboard:
        uploaded = uploads / f"scene-{scene['number']}.png"
        uploaded.write_bytes(b"\x89PNG\r\n\x1a\nUPLOAD")
        scene["asset_path"] = str(uploaded)
        scene["asset_status"] = "uploaded"
    repository.update_episode(episode["id"], storyboard=storyboard)

    finished = service.resume(episode["id"], approve_all=True)

    assert finished["status"] == "awaiting_final_review"
    assert len(repository.list_starting_frames(episode["id"])) == len(repository.get_episode(episode["id"])["storyboard"])


# ---------------------------------------------------------------------------
# 5. One Google account, and clips stay at 10s
# ---------------------------------------------------------------------------


def test_video_concurrency_defaults_to_one_google_account(tmp_path, monkeypatch):
    monkeypatch.delenv("NIGHTMARE_VIDEO_CONCURRENCY", raising=False)
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=3)
    provider = _RecordingFrameProvider(video_delay=0.05)
    runner = JobRunner(repository, media_provider=provider)

    runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert provider.max_concurrent_video == 1


def test_video_concurrency_env_override_is_still_clamped(tmp_path, monkeypatch):
    monkeypatch.setenv("NIGHTMARE_VIDEO_CONCURRENCY", "99")
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=8)
    provider = _RecordingFrameProvider(video_delay=0.08)
    runner = JobRunner(repository, media_provider=provider)

    runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert 1 < provider.max_concurrent_video <= 6


def test_clip_duration_never_exceeds_ten_seconds(tmp_path):
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _episode(repository, scenes=2, target_duration=14.0)
    provider = _RecordingFrameProvider()
    runner = JobRunner(repository, media_provider=provider)

    runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert provider.durations == [10, 10]
    assert all(int(duration) <= 10 for duration in provider.durations)
    assert set(provider.durations) <= {4, 6, 8, 10}
