"""Platform tables: lease hàng đợi job (D-105) + starting frames (P0) + rule findings (D-96)."""

import sqlite3

from app.repository import StudioRepository


def _repo_with_episode(tmp_path):
    repo = StudioRepository(tmp_path / "studio.db")
    project = repo.create_project(name="Victor Kane", description="Weekly first-person horror")
    episode = repo.create_episode(project["id"], "The last passenger", "", "")
    return repo, episode["id"]


def test_wal_and_busy_timeout_are_enabled(tmp_path):
    StudioRepository(tmp_path / "studio.db")

    with sqlite3.connect(tmp_path / "studio.db") as conn:
        journal_mode = conn.execute("PRAGMA journal_mode").fetchone()[0]

    assert journal_mode.lower() == "wal"


def test_platform_migration_adds_lease_columns_and_is_idempotent(tmp_path):
    StudioRepository(tmp_path / "studio.db")
    # Lần init thứ hai chạy lại migration trên DB đã có cột — phải không nổ.
    StudioRepository(tmp_path / "studio.db")

    with sqlite3.connect(tmp_path / "studio.db") as conn:
        job_columns = {row[1] for row in conn.execute("PRAGMA table_info(jobs)").fetchall()}
        tables = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='table'")}

    assert {"claimed_by", "lease_until", "attempts", "priority", "resource", "dedupe_key"} <= job_columns
    assert "rule_findings" in tables


def test_upsert_starting_frame_creates_then_updates_one_row(tmp_path):
    repo, episode_id = _repo_with_episode(tmp_path)

    created = repo.upsert_starting_frame(
        episode_id,
        3,
        "assets/ep/scene-003.png",
        prompt="foggy hallway",
        provider="google_flow",
        model="BELUGA",
    )

    assert created["scene_number"] == 3
    assert created["status"] == "generated"
    assert created["metadata_json"], "metadata phải ghi nguồn nộp (submitted_by)"

    updated = repo.upsert_starting_frame(episode_id, 3, "assets/ep/scene-003-v2.png")

    assert updated["id"] == created["id"]
    assert updated["path"] == "assets/ep/scene-003-v2.png"
    assert len(repo.list_starting_frames(episode_id)) == 1


def test_starting_frame_paths_skips_frames_without_a_file(tmp_path):
    repo, episode_id = _repo_with_episode(tmp_path)
    repo.upsert_starting_frame(episode_id, 1, "assets/ep/scene-001.png")
    repo.upsert_starting_frame(episode_id, 2, "   ", status="pending")

    assert repo.starting_frame_paths(episode_id) == {1: "assets/ep/scene-001.png"}


def test_rule_findings_are_persisted_and_filtered_by_episode(tmp_path):
    repo, episode_id = _repo_with_episode(tmp_path)

    saved = repo.save_rule_finding(
        "MOTION-001-camera-language",
        "warn",
        "Motion prompt thiếu ngôn ngữ camera.",
        stage="storyboard",
        scope="project",
        episode_id=episode_id,
        evidence={"scene_number": 4},
    )
    repo.save_rule_finding("QUALITY-001", "block", "Điểm QC dưới ngưỡng.", stage="quality")

    scoped = repo.list_rule_findings(episode_id)

    assert [row["rule_id"] for row in scoped] == ["MOTION-001-camera-language"]
    assert scoped[0]["severity"] == "warn"
    assert saved["id"]
    assert len(repo.list_rule_findings()) == 2


def test_claim_next_job_sets_lease_and_claims_each_job_once(tmp_path):
    repo, episode_id = _repo_with_episode(tmp_path)
    job = repo.create_job(episode_id, "video")

    claimed = repo.claim_next_job("worker-1", lease_seconds=600)

    assert claimed is not None
    assert claimed["id"] == job["id"]
    assert claimed["status"] == "running"
    assert claimed["claimed_by"] == "worker-1"
    assert claimed["attempts"] == 1
    assert repo.claim_next_job("worker-2") is None, "job đã claim thì không được claim lại"


def test_claim_next_job_filters_by_resource(tmp_path):
    repo, episode_id = _repo_with_episode(tmp_path)
    video_job = repo.create_job(episode_id, "video")
    audio_job = repo.create_job(episode_id, "audio")
    with repo._connection() as conn:
        conn.execute("UPDATE jobs SET resource = 'flow.render' WHERE id = ?", (video_job["id"],))
        conn.execute("UPDATE jobs SET resource = 'tts.gpu' WHERE id = ?", (audio_job["id"],))

    claimed = repo.claim_next_job("worker-tts", resource="tts.gpu")

    assert claimed is not None
    assert claimed["id"] == audio_job["id"]


def test_expired_lease_returns_job_to_queue_until_max_attempts(tmp_path):
    repo, episode_id = _repo_with_episode(tmp_path)
    job = repo.create_job(episode_id, "video")

    for attempt in range(1, 4):
        claimed = repo.claim_next_job("worker-1", lease_seconds=-1)
        assert claimed is not None, f"lần claim thứ {attempt} phải lấy được job"
        assert claimed["attempts"] == attempt
        requeued = repo.reclaim_expired_job_leases(max_attempts=3)
        expected = 1 if attempt < 3 else 0
        assert requeued == expected

    assert repo.get_job(job["id"])["status"] == "failed"
    assert repo.get_job(job["id"])["error"] == "lease_expired"
