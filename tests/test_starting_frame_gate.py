"""Integration tests for the starting-frame stage (no approval gate).

P0 contract (D-17/D-24): a starting frame is an invariant — every scene must have one
before the video stage renders — but *approval* is not a gate. Version 1 of this file
asserted the opposite (video blocked until every frame was approved), which is exactly
what froze the pipeline at `audio_ready` because nothing ever wrote a row into
`starting_frames`. The tests below pin the new behaviour:

* audio never depends on starting frames;
* an unapproved/pending frame with a real image auto-advances;
* a rejected or failed frame is regenerated before the video stage;
* approved frames are reused, never regenerated;
* publishing still needs real clips.
"""

import sqlite3
from pathlib import Path

import pytest

from app.cli import cmd_sf_approve, cmd_sf_reject, cmd_sf_status
from app.discovery import SourceStory
from app.domain import EpisodeStatus
from app.jobs import JobRunner
from app.media import DeterministicMediaProvider
from app.production import EpisodeProductionService
from app.repository import StudioRepository

from tests.test_production import _record_uploaded_scene_images


def _make_episode_with_storyboard(repository, project_id, num_scenes=3):
    """Create an episode with a storyboard of num_scenes scenes."""
    episode = repository.create_episode(
        project_id,
        f"Gate Test ({num_scenes} scenes)",
        "https://example.test/gate",
        "A horror story for gate testing. " * 50,
    )
    storyboard = [
        {
            "number": i + 1,
            "narration": f"Scene {i + 1} narration text.",
            "story_beat": f"beat {i + 1}",
            "shot_type": "character_portrait" if i % 2 == 0 else "wide_establishing",
            "motion_prompt": "slow push in",
            "motion_prompt_plan_version": 3,
            "target_duration_seconds": 8.0,
            "asset_path": "",
            "asset_status": "pending",
        }
        for i in range(num_scenes)
    ]
    repository.update_episode(episode["id"], storyboard=storyboard)
    return episode


def _frame_image(repository, scene_number):
    """Write a real frame image so the row passes the "file must exist" invariant."""
    path = Path(repository.database_path).parent / "frames" / f"frame-{scene_number:03d}.png"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"\x89PNG\r\n\x1a\nFRAME")
    return path


def _add_starting_frame(
    repository, episode_id, scene_number, status, path=None, regeneration_count=0, with_image=True
):
    """Insert a starting frame record with the given status."""
    frame_path = path
    if frame_path is None:
        frame_path = str(_frame_image(repository, scene_number)) if with_image else ""
    conn = sqlite3.connect(repository.database_path)
    cursor = conn.cursor()
    cursor.execute(
        """INSERT INTO starting_frames
           (id, episode_id, scene_number, kind, path, prompt, provider, model, status,
            regeneration_count, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now'))""",
        (
            f"sf-{episode_id[:8]}-{scene_number}",
            episode_id,
            scene_number,
            "starting_frame",
            frame_path,
            f"Prompt for scene {scene_number}",
            "google_flow",
            "Omni 1.1 Flash",
            status,
            regeneration_count,
        ),
    )
    conn.commit()
    conn.close()


def _audio_ready_episode(repository, tmp_path, num_scenes=3):
    """Episode whose images are uploaded and whose work has reached assets_ready."""
    project = repository.create_project("Night Shift", "", "Slow-burn horror.")
    episode = _make_episode_with_storyboard(repository, project["id"], num_scenes)
    for status in (
        EpisodeStatus.SELECTED,
        EpisodeStatus.REWRITTEN,
        EpisodeStatus.AWAITING_SCRIPT_REVIEW,
        EpisodeStatus.SCRIPT_APPROVED,
        EpisodeStatus.STORYBOARDED,
        EpisodeStatus.AWAITING_ASSET_REVIEW,
        EpisodeStatus.ASSETS_APPROVED,
        EpisodeStatus.ASSETS_READY,
    ):
        repository.transition_episode(episode["id"], status.value)
    _record_uploaded_scene_images(repository, episode["id"], tmp_path)
    return repository.get_episode(episode["id"])


# ---------------------------------------------------------------------------
# Test 1: audio never depends on starting frames
# ---------------------------------------------------------------------------

def test_audio_reaches_audio_ready_while_starting_frames_are_pending(tmp_path):
    """Audio generation is independent of starting frames: it runs while frames are pending."""
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _audio_ready_episode(repository, tmp_path, num_scenes=2)
    runner = JobRunner(repository)
    _add_starting_frame(repository, episode["id"], 1, "approved")
    _add_starting_frame(repository, episode["id"], 2, "pending")

    completed = runner.run(runner.enqueue(episode["id"], "audio")["id"])

    assert completed["status"] == "completed", completed["error"]
    assert repository.get_episode(episode["id"])["status"] == "audio_ready"
    # The audio stage neither approves nor regenerates frames.
    sf_status = repository.get_starting_frame_status(episode["id"])
    assert sf_status["approved"] == 1
    assert 2 in sf_status["unapproved_scenes"]


# ---------------------------------------------------------------------------
# Test 2: an unapproved frame no longer blocks the video stage
# ---------------------------------------------------------------------------

@pytest.mark.parametrize("status", ["pending", "generated"])
def test_video_advances_on_an_unapproved_frame(tmp_path, status):
    """An unapproved frame with a real image auto-advances instead of blocking video."""
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _audio_ready_episode(repository, tmp_path, num_scenes=2)
    repository.transition_episode(episode["id"], EpisodeStatus.AUDIO_READY.value)
    _add_starting_frame(repository, episode["id"], 1, "approved")
    _add_starting_frame(repository, episode["id"], 2, status)
    runner = JobRunner(repository, media_provider=DeterministicMediaProvider())

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "completed", completed["error"]
    assert repository.get_episode(episode["id"])["status"] == "awaiting_final_review"
    messages = [event["message"] for event in repository.list_activity(episode["id"])]
    assert any("AUTO_ADVANCE" in message for message in messages)
    assert not any("Approve all starting frames" in message for message in messages)


# ---------------------------------------------------------------------------
# Test 3: approved frames are used as they are
# ---------------------------------------------------------------------------

def test_video_renders_from_approved_frames(tmp_path):
    """Approved frames are the source images of the clips."""
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _audio_ready_episode(repository, tmp_path, num_scenes=2)
    repository.transition_episode(episode["id"], EpisodeStatus.AUDIO_READY.value)
    for scene in episode["storyboard"]:
        _add_starting_frame(repository, episode["id"], scene["number"], "approved")
    runner = JobRunner(repository, media_provider=DeterministicMediaProvider())

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "completed", completed["error"]
    updated = repository.get_episode(episode["id"])
    assert updated["status"] == "awaiting_final_review"
    frames = {int(frame["scene_number"]): frame["path"] for frame in repository.list_starting_frames(episode["id"])}
    for scene in updated["storyboard"]:
        clip = tmp_path / "outputs" / episode["id"] / "clips" / f"scene-{scene['number']:03d}.mp4"
        assert clip.is_file(), f"Video clip missing for scene {scene['number']}"
        assert clip.stat().st_size > 0, f"Video clip empty for scene {scene['number']}"
        # The clip was rendered from the approved frame, not from the uploaded asset image.
        assert scene["starting_frame_path"] == frames[int(scene["number"])]


# ---------------------------------------------------------------------------
# Test 4: rejected / failed frames are regenerated, not fatal
# ---------------------------------------------------------------------------

@pytest.mark.parametrize("status", ["regenerated", "failed"])
def test_a_rejected_or_failed_frame_is_regenerated_before_video(tmp_path, status):
    """A frame the operator rejected (or one that failed) is replaced, not used as-is."""
    repository = StudioRepository(tmp_path / "studio.db")
    episode = _audio_ready_episode(repository, tmp_path, num_scenes=1)
    repository.transition_episode(episode["id"], EpisodeStatus.AUDIO_READY.value)
    _add_starting_frame(repository, episode["id"], 1, status, regeneration_count=1)
    stale_path = repository.list_starting_frames(episode["id"])[0]["path"]
    runner = JobRunner(repository, media_provider=DeterministicMediaProvider())

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "completed", completed["error"]
    frame = repository.list_starting_frames(episode["id"])[0]
    assert frame["status"] == "generated"
    assert frame["path"] != stale_path
    assert Path(frame["path"]).is_file()


# ---------------------------------------------------------------------------
# Test 5: approved frames are never regenerated on resume
# ---------------------------------------------------------------------------

def test_resume_after_approval_no_duplicate_generation(tmp_path):
    """Approving all frames then resuming reuses them instead of regenerating."""
    repository = StudioRepository(tmp_path / "studio.db")
    project = repository.create_project("Night Shift", "", "Slow-burn horror.")
    runner = JobRunner(repository)
    service = EpisodeProductionService(repository, runner)
    source = SourceStory(
        "The gate test",
        "https://old.reddit.com/r/nosleep/comments/gate",
        "A passenger knocked after midnight. " * 40,
    )

    episode = service.produce(project["id"], source, approve_all=True)
    assert episode["status"] == "assets_approved"

    _record_uploaded_scene_images(repository, episode["id"], tmp_path)

    for scene in episode["storyboard"]:
        _add_starting_frame(repository, episode["id"], scene["number"], "approved")

    repository.transition_episode(episode["id"], EpisodeStatus.AUDIO_READY.value)
    resumed = service.resume(episode["id"], approve_all=True)

    assert resumed["status"] == "awaiting_final_review"

    conn = sqlite3.connect(repository.database_path)
    cursor = conn.cursor()
    for scene in episode["storyboard"]:
        count = cursor.execute(
            "SELECT regeneration_count FROM starting_frames WHERE episode_id = ? AND scene_number = ?",
            (episode["id"], scene["number"]),
        ).fetchone()[0]
        assert count == 0, f"Scene {scene['number']} was regenerated (count={count})"
    conn.close()


# ---------------------------------------------------------------------------
# Test 6: a scene without a usable frame blocks clearly, and stays resumable
# ---------------------------------------------------------------------------

def test_scene_without_a_frame_blocks_the_video_stage_resumably(tmp_path):
    """No usable image and no provider => blocked with a reason; nothing is faked."""

    class _UnavailableMedia(DeterministicMediaProvider):
        name = "unavailable_media"

        def generate_image(self, prompt, output_path):
            raise RuntimeError("provider unavailable: no media returned")

    repository = StudioRepository(tmp_path / "studio.db")
    episode = _audio_ready_episode(repository, tmp_path, num_scenes=2)
    repository.transition_episode(episode["id"], EpisodeStatus.AUDIO_READY.value)
    # Scene images exist, but one frame row points at a file that is not on disk and the
    # provider cannot produce a new one: the stage must stop, not silently skip the scene.
    _add_starting_frame(repository, episode["id"], 1, "approved")
    _add_starting_frame(repository, episode["id"], 2, "generated", path=str(tmp_path / "gone.png"))
    runner = JobRunner(repository, media_provider=_UnavailableMedia())
    # The uploaded scene images are the fallback source of a starting frame. Clearing
    # `asset_path` is what leaves the provider as the only possible source — which is
    # exactly the situation this test is about (no image anywhere, no provider => blocked).
    storyboard = repository.get_episode(episode["id"])["storyboard"]
    for scene in storyboard:
        scene["asset_path"] = ""
    repository.update_episode(episode["id"], storyboard=storyboard)

    completed = runner.run(runner.enqueue(episode["id"], "video")["id"])

    assert completed["status"] == "failed"
    assert completed["result"]["blocked_reason"] == "starting_frame_unavailable"
    assert completed["result"]["unavailable_scenes"] == [2]
    clips = tmp_path / "outputs" / episode["id"] / "clips"
    assert not clips.exists() or list(clips.glob("*.mp4")) == []
    assert repository.get_episode(episode["id"])["status"] == EpisodeStatus.AUDIO_READY.value
    messages = [event["message"] for event in repository.list_activity(episode["id"])]
    assert any("STARTING_FRAME_UNAVAILABLE" in message for message in messages)


# ---------------------------------------------------------------------------
# Test 7: Publishing cannot bypass the video stage
# ---------------------------------------------------------------------------

def test_publishing_blocked_when_videos_missing(tmp_path):
    """Publishing must be blocked when scene videos have not been generated."""
    repository = StudioRepository(tmp_path / "studio.db")
    project = repository.create_project("Night Shift", "", "Slow-burn horror.")
    runner = JobRunner(repository)
    service = EpisodeProductionService(repository, runner)

    # Create an episode with FINAL_APPROVED status but no video clips
    episode = repository.create_episode(
        project["id"],
        "Publish Gate Test",
        "https://example.test/publish",
        "Test story for publish gate. " * 30,
    )
    storyboard = [
        {
            "number": 1,
            "narration": "Scene 1 narration.",
            "story_beat": "beat 1",
            "shot_type": "character_portrait",
            "motion_prompt": "slow push in",
            "motion_prompt_plan_version": 3,
            "target_duration_seconds": 8.0,
            "asset_path": "",
            "asset_status": "uploaded",
            "video_path": "",
        },
        {
            "number": 2,
            "narration": "Scene 2 narration.",
            "story_beat": "beat 2",
            "shot_type": "wide_establishing",
            "motion_prompt": "slow push in",
            "motion_prompt_plan_version": 3,
            "target_duration_seconds": 8.0,
            "asset_path": "",
            "asset_status": "uploaded",
            "video_path": "",
        },
    ]
    repository.update_episode(episode["id"], storyboard=storyboard)
    # Directly set status to FINAL_APPROVED (bypass workflow transitions)
    conn = sqlite3.connect(repository.database_path)
    conn.execute(
        "UPDATE episodes SET status = ? WHERE id = ?",
        (EpisodeStatus.FINAL_APPROVED.value, episode["id"]),
    )
    conn.commit()
    conn.close()

    # Attempt to publish without video clips
    job = service.runner.enqueue(episode["id"], "publish")
    result = service.runner.run(job["id"])

    # Publishing should be blocked (returns failed job, not exception)
    assert result["status"] == "failed"
    assert "Publishing blocked" in result["error"]

    # Verify episode is still FINAL_APPROVED (not PUBLISHED)
    episode_after = repository.get_episode(episode["id"])
    assert episode_after["status"] == "final_approved"


def test_publishing_allowed_when_all_videos_exist(tmp_path):
    """Publishing proceeds when all scene videos exist and episode is FINAL_APPROVED."""
    repository = StudioRepository(tmp_path / "studio.db")
    project = repository.create_project("Night Shift", "", "Slow-burn horror.")
    runner = JobRunner(
        repository,
        media_provider=DeterministicMediaProvider(),
    )
    service = EpisodeProductionService(repository, runner)

    # Create an episode with FINAL_APPROVED status and existing video clips
    episode = repository.create_episode(
        project["id"],
        "Publish Gate Test",
        "https://example.test/publish",
        "Test story for publish gate. " * 30,
    )
    storyboard = [
        {
            "number": 1,
            "narration": "Scene 1 narration.",
            "story_beat": "beat 1",
            "shot_type": "character_portrait",
            "motion_prompt": "slow push in",
            "motion_prompt_plan_version": 3,
            "target_duration_seconds": 8.0,
            "asset_path": "",
            "asset_status": "uploaded",
            "video_path": "",
        },
    ]
    repository.update_episode(episode["id"], storyboard=storyboard)
    # Directly set status to FINAL_APPROVED (bypass workflow transitions)
    conn = sqlite3.connect(repository.database_path)
    conn.execute(
        "UPDATE episodes SET status = ? WHERE id = ?",
        (EpisodeStatus.FINAL_APPROVED.value, episode["id"]),
    )
    conn.commit()
    conn.close()

    # Create a dummy video clip
    output_dir = Path(repository.database_path.parent) / "outputs" / episode["id"] / "clips"
    output_dir.mkdir(parents=True, exist_ok=True)
    (output_dir / "scene-001.mp4").write_bytes(b"NIGHTMARE_STUDIO_MOCK_VIDEO\nslow push in")

    # Publishing should succeed
    job = service.runner.enqueue(episode["id"], "publish")
    result = service.runner.run(job["id"])

    assert result["status"] == "completed", f"Expected completed, got {result['status']}: {result.get('error')}"
    assert result["result"]["publication"] == "recorded"

    episode_after = repository.get_episode(episode["id"])
    assert episode_after["status"] == "published"


# ---------------------------------------------------------------------------
# Test: CLI sf-status reports frame state per scene
# ---------------------------------------------------------------------------

def test_cli_sf_status_reports_unapproved_scenes(tmp_path):
    """sf-status still reports which scenes are not approved (an operator view, not a gate)."""
    import argparse

    repository = StudioRepository(tmp_path / "studio.db")
    project = repository.create_project("Night Shift", "", "Slow-burn horror.")
    episode = repository.create_episode(
        project["id"],
        "CLI Status Test",
        "https://example.test/cli",
        "Test story. " * 20,
    )

    # Set storyboard with 3 scenes
    storyboard = [
        {"number": i + 1, "narration": f"Scene {i + 1}", "story_beat": f"beat {i + 1}"}
        for i in range(3)
    ]
    repository.update_episode(episode["id"], storyboard=storyboard)

    # Add starting frames: scene 1 approved, scene 2 rejected, scene 3 never generated
    _add_starting_frame(repository, episode["id"], 1, "approved")
    _add_starting_frame(repository, episode["id"], 2, "regenerated")
    # Scene 3 has no starting frame

    args = argparse.Namespace(episode_id=episode["id"])
    result = cmd_sf_status(args, repository)

    assert result["total_scenes"] == 3
    assert result["approved"] == 1
    assert result["generated"] == 0
    assert result["never_generated"] == 1

    # Verify unapproved scenes are listed
    frame_status = result["frame_status"]
    assert frame_status["2"]["status"] == "regenerated"
    assert frame_status["3"]["status"] == "never_generated"

    # Verify contact sheet was generated
    assert result["contact_sheet"].endswith("contact_sheet.html")


def test_cli_sf_approve_and_reject_persist(tmp_path):
    """Approve and reject operations persist correctly in the database."""
    import argparse

    repository = StudioRepository(tmp_path / "studio.db")
    project = repository.create_project("Night Shift", "", "Slow-burn horror.")
    episode = repository.create_episode(
        project["id"],
        "CLI Approve/Reject Test",
        "https://example.test/cli2",
        "Test story. " * 20,
    )

    storyboard = [{"number": 1, "narration": "Scene 1", "story_beat": "beat 1"}]
    repository.update_episode(episode["id"], storyboard=storyboard)

    _add_starting_frame(repository, episode["id"], 1, "pending")

    # Reject scene 1
    args = argparse.Namespace(episode_id=episode["id"], scene_number=1)
    result = cmd_sf_reject(args, repository)
    assert result["status"] == "regenerated"
    assert result["regeneration_count"] == 1

    # Verify in database
    conn = sqlite3.connect(repository.database_path)
    status = conn.execute(
        "SELECT status, regeneration_count FROM starting_frames WHERE episode_id = ? AND scene_number = 1",
        (episode["id"],),
    ).fetchone()
    conn.close()
    assert status[0] == "regenerated"
    assert status[1] == 1

    # Approve scene 1
    args = argparse.Namespace(episode_id=episode["id"], scene_number=1)
    result = cmd_sf_approve(args, repository)
    assert result["status"] == "approved"

    # Verify in database
    conn = sqlite3.connect(repository.database_path)
    status = conn.execute(
        "SELECT status, regeneration_count FROM starting_frames WHERE episode_id = ? AND scene_number = 1",
        (episode["id"],),
    ).fetchone()
    conn.close()
    assert status[0] == "approved"
    assert status[1] == 1  # regeneration count preserved
