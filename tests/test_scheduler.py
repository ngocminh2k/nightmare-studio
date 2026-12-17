"""Scheduler + worker: song song theo TÀI NGUYÊN, không theo TẬP (D-105 / P-6).

Bộ test này chứng minh đúng nghĩa của D-105:
  * 3 tập chạy cùng lúc — tập giữ `flow.render` KHÔNG chặn tập khác ở `tts.gpu`;
  * 2 tập cùng cần `flow.render` ⇒ chỉ 1 chạy, tập kia chờ;
  * `shared_lease_with` ⇒ `flow.image` và `flow.render` không chạy cùng nhau;
  * fairness: sau `batch_size` đơn vị, tài nguyên được nhả và tập khác được vào;
  * kill switch dừng trong ≤ 1 job;
  * lease hết hạn ⇒ job về `queued` ⇒ worker khác claim được;
  * `dedupe_key` ⇒ `plan()` 2 lần không tạo job trùng;
  * budget vượt trần ⇒ episode `blocked` + `blocked_reason`, KHÔNG tự nới.
"""

from __future__ import annotations

import threading
from dataclasses import replace

import pytest

import json

from app.platform.config_loader import load_config
from app.platform.scheduler import (
    DEFAULT_PRIORITY,
    ResourceGate,
    ResourcePool,
    Scheduler,
    enqueue_job,
    job_dedupe_key,
    ready_stages,
    stage_resource,
    video_concurrency,
)
from app.platform.worker import Worker
from app.repository import StudioRepository

# ── Fixtures ──────────────────────────────────────────────────────────────────


@pytest.fixture
def repo(tmp_path) -> StudioRepository:
    return StudioRepository(tmp_path / "studio.db")


@pytest.fixture
def config():
    return load_config()


def _config_with_batch(batch_size: int):
    """Config thật, chỉ đổi `batch_size` của `flow.render` (để test fairness nhanh)."""
    base = load_config()
    flow = base.resource("flow.render")
    return replace(base, resources={**base.resources, "flow.render": replace(flow, batch_size=batch_size)})


def _episode(repo: StudioRepository, title: str = "Episode") -> dict:
    project = repo.create_project(f"Project {title}", "", "Slow-burn horror.")
    episode = repo.create_episode(project["id"], title, f"https://example.test/{title}", "Something moved.")
    return episode


def _force_status(repo: StudioRepository, episode_id: str, status: str) -> None:
    """Đặt thẳng status (bỏ qua state machine) — scheduler test không cần lịch sử."""
    with repo._connection() as conn:
        conn.execute("UPDATE episodes SET status = ? WHERE id = ?", (status, episode_id))


def _pin_order(repo: StudioRepository, *job_ids: str) -> None:
    """Đặt `created_at` tăng dần theo thứ tự truyền vào ⇒ thứ tự FIFO tất định."""
    for index, job_id in enumerate(job_ids):
        with repo._connection() as conn:
            conn.execute(
                "UPDATE jobs SET created_at = ? WHERE id = ?",
                (f"2000-01-01T00:00:{index:02d}.000000", job_id),
            )


def _latest_job(repo: StudioRepository, episode_id: str) -> dict:
    """Job mới nhất của một tập (theo `created_at`)."""
    jobs = repo.list_jobs(episode_id)
    return max(jobs, key=lambda job: str(job["created_at"]))


class _FakeRunner:
    """Runner giả: đánh dấu job hoàn tất, không đụng service ngoài."""

    def __init__(self, repo: StudioRepository, *, units: int = 1) -> None:
        self.repo = repo
        self.units = units
        self.calls: list[str] = []

    def run(self, job_id: str, *, allow_running: bool = False) -> dict:
        job = self.repo.get_job(job_id)
        self.calls.append(job["kind"])
        self.repo.update_job(job_id, status="completed", progress=100, result={"units": self.units})
        return self.repo.get_job(job_id)


class _BlockingRunner(_FakeRunner):
    """Runner giả giữ job ở trạng thái running tới khi được mở khóa."""

    def __init__(self, repo: StudioRepository, *, started: threading.Event, release: threading.Event) -> None:
        super().__init__(repo)
        self.started = started
        self.release = release

    def run(self, job_id: str, *, allow_running: bool = False) -> dict:
        job = self.repo.get_job(job_id)
        self.calls.append(job["kind"])
        self.started.set()
        self.release.wait(timeout=10)
        self.repo.update_job(job_id, status="completed", progress=100, result={"units": self.units})
        return self.repo.get_job(job_id)


# ── Bản đồ stage → tài nguyên ─────────────────────────────────────────────────


def test_every_stage_maps_to_a_declared_resource(config):
    for kind in ("rewrite", "storyboard", "assets", "audio", "video", "assemble", "publish"):
        resource = stage_resource(kind)
        assert resource, f"stage {kind} phải khai báo tài nguyên"
        assert config.resource(resource).concurrency >= 1


def test_ready_stages_follow_the_episode_state_machine():
    assert ready_stages({"status": "selected"}) == ("rewrite",)
    assert ready_stages({"status": "script_approved"}) == ("storyboard",)
    assert ready_stages({"status": "audio_ready"}) == ("video",)
    assert ready_stages({"status": "published"}) == ()


# ── D-105: 3 tập chạy cùng lúc ────────────────────────────────────────────────


def test_three_episodes_progress_in_parallel_on_different_resources(repo, config):
    """Tập 1 giữ `flow.render` ⇒ tập 2 VẪN tiến được ở `tts.gpu` (đây là D-105)."""

    ep1 = _episode(repo, "Ep1")
    _force_status(repo, ep1["id"], "audio_ready")     # sẵn sàng render video
    ep2 = _episode(repo, "Ep2")
    _force_status(repo, ep2["id"], "assets_ready")    # sẵn sàng TTS
    ep3 = _episode(repo, "Ep3")
    _force_status(repo, ep3["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()

    video_jobs = [job for job in repo.list_jobs(ep1["id"]) if job["kind"] == "video"]
    audio_jobs = [job for job in repo.list_jobs(ep2["id"]) if job["kind"] == "audio"]
    assert video_jobs and audio_jobs
    assert video_jobs[0]["resource"] == "flow.render"
    assert audio_jobs[0]["resource"] == "tts.gpu"
    _pin_order(repo, video_jobs[0]["id"], audio_jobs[0]["id"])

    # Worker A giữ `flow.render` (tập 1) trong một thread riêng.
    started, release = threading.Event(), threading.Event()
    worker_a = Worker(
        "worker-a",
        repo,
        _BlockingRunner(repo, started=started, release=release),
        config=config,
        scheduler=scheduler,
    )
    held = scheduler.tick("worker-a", resource="flow.render")
    assert held is not None and held["resource"] == "flow.render"
    thread = threading.Thread(target=lambda: worker_a.run_job(held))
    thread.start()
    assert started.wait(timeout=10), "worker A phải claim được job flow.render"
    assert repo.get_job(held["id"])["status"] == "running"

    # … nhưng worker B vẫn chạy được stage TTS của tập 2 (tài nguyên khác).
    worker_b = Worker("worker-b", repo, _FakeRunner(repo), config=config, scheduler=scheduler)
    job_b = worker_b.run_once()

    assert job_b is not None, "tập 2 phải tiến được trong khi tập 1 giữ flow.render"
    assert job_b["episode_id"] == ep2["id"]
    assert job_b["resource"] == "tts.gpu"
    assert repo.get_job(job_b["id"])["status"] == "completed"

    release.set()
    thread.join(timeout=10)
    assert not thread.is_alive()


def test_two_episodes_needing_flow_render_run_one_at_a_time(repo, config):
    ep1 = _episode(repo, "Ep1")
    _force_status(repo, ep1["id"], "audio_ready")
    ep2 = _episode(repo, "Ep2")
    _force_status(repo, ep2["id"], "audio_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    jobs = [job for job in repo.list_jobs(ep1["id"]) + repo.list_jobs(ep2["id"])]
    _pin_order(repo, *(job["id"] for job in jobs))

    first = scheduler.tick("worker-1")
    second = scheduler.tick("worker-2")

    assert first is not None and first["resource"] == "flow.render"
    assert second is None, "flow.render có concurrency=1 ⇒ tập kia phải chờ"
    assert repo.get_job(first["id"])["status"] == "running"


def test_tts_gpu_runs_one_job_at_a_time(repo, config):
    ep1 = _episode(repo, "Ep1")
    _force_status(repo, ep1["id"], "assets_ready")
    ep2 = _episode(repo, "Ep2")
    _force_status(repo, ep2["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    jobs = [job for job in repo.list_jobs(ep1["id"]) + repo.list_jobs(ep2["id"])]
    _pin_order(repo, *(job["id"] for job in jobs))

    first = scheduler.tick("worker-1")
    second = scheduler.tick("worker-2")

    assert first is not None and first["resource"] == "tts.gpu"
    assert second is None


def test_shared_lease_keeps_flow_image_and_flow_render_apart(repo, config):
    """`flow.image` khai báo `shared_lease_with: flow.render` ⇒ cùng một slot."""

    assert config.resource("flow.image").shared_lease_with == ("flow.render",)

    ep_video = _episode(repo, "EpVideo")
    _force_status(repo, ep_video["id"], "audio_ready")
    ep_assets = _episode(repo, "EpAssets")
    _force_status(repo, ep_assets["id"], "assets_approved")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()

    video = scheduler.tick("worker-1", resource="flow.render")
    assert video is not None and video["resource"] == "flow.render"

    image_job = scheduler.tick("worker-2", resource="flow.image")
    assert image_job is None, "flow.image và flow.render dùng chung lease ⇒ không chạy cùng nhau"


# ── Fairness (§5.4) ───────────────────────────────────────────────────────────


def test_resource_is_released_after_batch_size_so_another_episode_gets_in(repo):
    """Sau `batch_size` đơn vị, tài nguyên được nhả và tập khác được vào."""

    scheduler = Scheduler(repo, _config_with_batch(batch_size=2))
    ep1 = _episode(repo, "Ep1")
    _force_status(repo, ep1["id"], "audio_ready")
    ep2 = _episode(repo, "Ep2")
    _force_status(repo, ep2["id"], "audio_ready")

    scheduler.plan_all()
    jobs = [job for job in repo.list_jobs(ep1["id"]) + repo.list_jobs(ep2["id"])]
    _pin_order(repo, *(job["id"] for job in jobs))

    runner = _FakeRunner(repo)
    worker = Worker("worker-1", repo, runner, config=scheduler.config, scheduler=scheduler)

    first = worker.run_once()
    second = worker.run_once()
    assert first["episode_id"] == ep1["id"]
    assert second["episode_id"] == ep1["id"], "tập 1 được giữ tới hết batch"

    # Tập 1 đã dùng hết batch ⇒ phải nhả `flow.render`, tập 2 được vào.
    third = worker.run_once()
    assert third is not None
    assert third["episode_id"] == ep2["id"], "tập 2 phải được vào sau khi tập 1 hết batch"

    # Tập 1 xếp lại cuối hàng (priority thấp hơn tập 2).
    assert _latest_job(repo, ep2["id"])["priority"] > _latest_job(repo, ep1["id"])["priority"]


def test_batch_size_is_read_from_the_resource_declaration(config):
    assert config.resource("flow.render").batch_size == 20
    assert config.resource("tts.gpu").concurrency == 1


# ── Kill switch ───────────────────────────────────────────────────────────────


def test_kill_switch_stops_the_scheduler_within_one_job(repo, config):
    ep1 = _episode(repo, "Ep1")
    _force_status(repo, ep1["id"], "assets_ready")
    ep2 = _episode(repo, "Ep2")
    _force_status(repo, ep2["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()

    runner = _FakeRunner(repo)
    worker = Worker("worker-1", repo, runner, config=config, scheduler=scheduler)
    assert worker.run_once() is not None

    scheduler.kill("PO bấm dừng")

    assert worker.run_once() is None, "kill switch phải chặn NGAY job kế tiếp (dừng trong ≤ 1 job)"
    assert scheduler.is_killed() is True


def test_kill_switch_is_read_from_project_strategy(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")
    repo.update_strategy(
        ep["project_id"],
        {"kill_switch": True, "kill_reason": "hết credit"},
        "PO dừng pipeline",
        {},
    )

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()

    assert scheduler.is_killed(ep["project_id"]) is True
    assert scheduler.tick("worker-1") is None


# ── Lease ─────────────────────────────────────────────────────────────────────


def test_expired_lease_returns_the_job_to_the_queue_for_another_worker(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()

    # Worker chết giữa chừng: job bị claim với lease hết hạn ngay.
    claimed = repo.claim_next_job("worker-dead", resource="tts.gpu", lease_seconds=-1)
    assert claimed is not None and claimed["status"] == "running"

    requeued = repo.reclaim_expired_job_leases(max_attempts=3)
    assert requeued == 1
    assert repo.get_job(claimed["id"])["status"] == "queued"

    # Worker khác claim lại được (không kẹt).
    again = scheduler.tick("worker-alive")
    assert again is not None
    assert again["id"] == claimed["id"]
    assert again["claimed_by"] == "worker-alive"


# ── Dedupe key ────────────────────────────────────────────────────────────────


def test_plan_is_idempotent_thanks_to_the_dedupe_key(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    first = scheduler.plan(repo.get_episode(ep["id"]))
    second = scheduler.plan(repo.get_episode(ep["id"]))

    assert len(first) == 1
    assert len(second) == 1
    assert first[0]["id"] == second[0]["id"]
    assert len(repo.list_jobs(ep["id"])) == 1, "plan() 2 lần không được tạo job trùng"


def test_enqueue_job_stamps_resource_priority_and_dedupe_key(repo):
    ep = _episode(repo, "Ep1")
    key = job_dedupe_key(ep["id"], "audio")

    job = enqueue_job(repo, ep["id"], "audio", resource="tts.gpu", priority=7, dedupe_key=key)

    assert job["resource"] == "tts.gpu"
    assert job["priority"] == 7
    assert job["dedupe_key"] == key
    assert job["status"] == "queued"


# ── Budget theo tập ──────────────────────────────────────────────────────────


def test_budget_cap_blocks_the_episode_without_widening_the_cap(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")
    repo.update_strategy(
        ep["project_id"],
        {"budget_caps": {"credit": 10}},
        "trần credit cho tập",
        {},
    )

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()

    # Job TTS tiêu 1 credit ⇒ vượt trần 10 sau 11 job.
    for _ in range(11):
        scheduler.account({"id": "job-x", "episode_id": ep["id"], "resource": "flow.render"}, duration_seconds=1.0)

    state = scheduler.episode_state(ep["id"])
    assert state["blocked"] is True
    assert "credit" in state["blocked_reason"]
    assert state["blocked_reason"], "phải nêu rõ lý do bị chặn"

    # KHÔNG tự nới trần.
    strategy = repo.get_strategy(ep["project_id"])
    assert strategy["strategy"]["budget_caps"]["credit"] == 10

    # Episode bị đánh dấu blocked và không plan thêm job.
    episode = repo.get_episode(ep["id"])
    assert episode["status"] == "blocked"
    assert scheduler.plan(episode) == []
    assert scheduler.tick("worker-1") is None


def test_budget_keeps_mode_a_credit_and_mode_b_quota_apart(repo, config):
    ep = _episode(repo, "Ep1")
    repo.update_strategy(ep["project_id"], {"budget_caps": {"credit": 5, "image_quota": 2}}, "hai trần", {})

    scheduler = Scheduler(repo, config)
    scheduler.account({"id": "j", "episode_id": ep["id"], "resource": "flow.render"}, duration_seconds=9.0)

    state = scheduler.episode_state(ep["id"])
    assert state["spend"]["credit"] == 9.0
    assert "image_quota" not in state["spend"], "quota ảnh (Mode B) không gộp vào credit (Mode A)"
    assert state["blocked"] is True
    assert "image_quota" not in state["blocked_reason"]


# ── ResourcePool / ResourceGate ───────────────────────────────────────────────


def test_resource_pool_groups_shared_leases(config):
    pool = ResourcePool(config.resources)

    assert pool.group_of("flow.image") == pool.group_of("flow.render")
    assert pool.group_of("tts.gpu") != pool.group_of("flow.render")
    assert pool.capacity("flow.image") == 1
    assert pool.capacity("code.render") == 2


def test_resource_gate_limits_concurrency_and_releases(config):
    pool = ResourcePool(config.resources)
    gate = ResourceGate(pool)

    assert gate.try_acquire("tts.gpu", "worker-1") is True
    assert gate.try_acquire("tts.gpu", "worker-2") is False
    gate.release("tts.gpu", "worker-1")
    assert gate.try_acquire("tts.gpu", "worker-2") is True


def test_resource_gate_applies_the_declared_cooldown(config):
    pool = ResourcePool(config.resources)
    now = {"value": 1000.0}
    gate = ResourceGate(pool, clock=lambda: now["value"])

    assert gate.try_acquire("tts.gpu", "worker-1") is True
    gate.release("tts.gpu", "worker-1")
    gate.apply_cooldown("tts.gpu")

    assert gate.try_acquire("tts.gpu", "worker-2") is False
    now["value"] += config.resource("tts.gpu").cooldown_s + 1
    assert gate.try_acquire("tts.gpu", "worker-2") is True


# ── Worker ────────────────────────────────────────────────────────────────────


def test_worker_executes_the_job_and_advances_the_episode(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    worker = Worker("worker-1", repo, _FakeRunner(repo), config=config, scheduler=scheduler)

    done = worker.run_once()

    assert done is not None
    assert done["status"] == "completed"
    assert repo.get_job(done["id"])["status"] == "completed"


def test_worker_releases_the_lease_after_the_job(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    worker = Worker("worker-1", repo, _FakeRunner(repo), config=config, scheduler=scheduler)

    done = worker.run_once()
    stored = repo.get_job(done["id"])

    assert stored["status"] == "completed"
    assert not stored["lease_until"], "phải giải lease sau khi job xong"


def test_worker_never_holds_two_jobs_of_the_same_resource(repo, config):
    ep1 = _episode(repo, "Ep1")
    _force_status(repo, ep1["id"], "assets_ready")
    ep2 = _episode(repo, "Ep2")
    _force_status(repo, ep2["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    jobs = [job for job in repo.list_jobs(ep1["id"]) + repo.list_jobs(ep2["id"])]
    _pin_order(repo, *(job["id"] for job in jobs))

    started, release = threading.Event(), threading.Event()
    worker = Worker(
        "worker-1",
        repo,
        _BlockingRunner(repo, started=started, release=release),
        config=config,
        scheduler=scheduler,
    )
    thread = threading.Thread(target=lambda: worker.run_once())
    thread.start()
    assert started.wait(timeout=10)

    assert scheduler.tick("worker-1") is None, "một worker không được chạy 2 job cùng tài nguyên"

    release.set()
    thread.join(timeout=10)
    assert not thread.is_alive()


def test_worker_stop_ends_the_loop_without_leaving_a_background_process(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    worker = Worker("worker-1", repo, _FakeRunner(repo), config=config, scheduler=scheduler)

    worker.stop()
    worker.run_forever(max_iterations=1, poll_interval=0.01)

    assert worker.stopped is True


# ── Worker: lỗi, kill switch, CLI ────────────────────────────────────────────


class _FailingRunner:
    """Runner giả ném lỗi — job phải được ghi `failed` + `blocked_reason`."""

    def __init__(self, repo: StudioRepository, *, blocked: bool = False) -> None:
        self.repo = repo
        self.blocked = blocked

    def run(self, job_id: str, *, allow_running: bool = False) -> dict:
        if self.blocked:
            error = RuntimeError("no starting frame")
            error.blocked_reason = "starting_frame_missing"  # type: ignore[attr-defined]
            error.unavailable_scenes = [1, 2]  # type: ignore[attr-defined]
            raise error
        raise RuntimeError("provider exploded")


class _LegacyRunner:
    """Runner cũ không nhận `allow_running` — worker phải vẫn chạy được."""

    def __init__(self, repo: StudioRepository) -> None:
        self.repo = repo
        self.calls = 0

    def run(self, job_id: str) -> dict:
        self.calls += 1
        self.repo.update_job(job_id, status="completed", progress=100, result={})
        return self.repo.get_job(job_id)


def test_worker_records_a_failing_job_as_failed(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    worker = Worker("worker-1", repo, _FailingRunner(repo), config=config, scheduler=scheduler)

    done = worker.run_once()

    assert done["status"] == "failed"
    assert "provider exploded" in done["error"]
    levels = [event["level"] for event in repo.list_job_events(done["id"])]
    assert "error" in levels


def test_worker_records_the_blocked_reason_of_a_missing_starting_frame(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    worker = Worker("worker-1", repo, _FailingRunner(repo, blocked=True), config=config, scheduler=scheduler)

    done = worker.run_once()

    assert done["status"] == "failed"
    assert done["result"]["blocked_reason"] == "starting_frame_missing"
    assert done["result"]["unavailable_scenes"] == [1, 2]
    levels = [event["level"] for event in repo.list_job_events(done["id"])]
    assert "blocked" in levels


def test_worker_supports_a_runner_without_the_allow_running_flag(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    runner = _LegacyRunner(repo)
    worker = Worker("worker-1", repo, runner, config=config, scheduler=scheduler)

    done = worker.run_once()

    assert done["status"] == "completed"
    assert runner.calls == 1


def test_worker_returns_none_when_the_queue_is_empty(repo, config):
    scheduler = Scheduler(repo, config)
    worker = Worker("worker-1", repo, _FakeRunner(repo), config=config, scheduler=scheduler)

    assert worker.run_once() is None
    assert worker.status()["queued"] == 0


def test_worker_run_once_stops_when_the_worker_is_stopped(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    worker = Worker("worker-1", repo, _FakeRunner(repo), config=config, scheduler=scheduler)
    worker.stop()

    assert worker.run_once() is None


def test_worker_status_reports_the_worker_id_and_held_jobs(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    worker = Worker("worker-1", repo, _FakeRunner(repo), config=config, scheduler=scheduler)
    worker.run_once()

    status = worker.status()

    assert status["worker_id"] == "worker-1"
    assert status["stopped"] is False
    assert status["held_jobs"] == []
    assert status["resources"]["flow.render"]["capacity"] == 1


def test_worker_cli_runs_one_round_and_exits(tmp_path, monkeypatch, capsys):
    monkeypatch.setenv("NIGHTMARE_STUDIO_DB", str(tmp_path / "studio.db"))

    from app.platform import worker as worker_module

    exit_code = worker_module.main(["--once", "--poll-interval", "0.01"])

    assert exit_code == 0
    payload = json.loads(capsys.readouterr().out.strip().splitlines()[-1])
    assert "worker_id" in payload


def test_worker_cli_status_prints_the_queue_snapshot(tmp_path, monkeypatch, capsys):
    monkeypatch.setenv("NIGHTMARE_STUDIO_DB", str(tmp_path / "studio.db"))

    from app.platform import worker as worker_module

    exit_code = worker_module.main(["--status"])

    assert exit_code == 0
    payload = json.loads(capsys.readouterr().out.strip().splitlines()[-1])
    assert "resources" in payload


# ── Scheduler: các nhánh còn lại ──────────────────────────────────────────────


def test_scheduler_reports_the_kill_switch_environment_flag(repo, config, monkeypatch):
    scheduler = Scheduler(repo, config)
    assert scheduler.is_killed() is False

    monkeypatch.setenv("NIGHTMARE_KILL_SWITCH", "1")
    assert scheduler.is_killed() is True

    scheduler.clear_kill()
    monkeypatch.setenv("NIGHTMARE_KILL_SWITCH", "0")
    assert scheduler.is_killed() is False


def test_scheduler_kill_reason_is_recorded(repo, config):
    scheduler = Scheduler(repo, config)
    scheduler.kill("het credit Google Flow")

    assert scheduler.kill_reason == "het credit Google Flow"
    assert scheduler.status()["killed"] is True
    assert scheduler.status()["kill_reason"] == "het credit Google Flow"


def test_scheduler_plan_ignores_terminal_and_unknown_episodes(repo, config):
    scheduler = Scheduler(repo, config)
    published = _episode(repo, "Published")
    _force_status(repo, published["id"], "published")

    assert scheduler.plan(repo.get_episode(published["id"])) == []
    assert scheduler.plan({"id": "", "status": "selected"}) == []
    assert scheduler.plan(None) == []


def test_scheduler_does_not_replan_a_stage_that_already_finished(repo, config):
    """`starting_frames` đã xong (job completed) ⇒ không xếp lại lô nữa."""
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "storyboarded")
    job = repo.create_job(ep["id"], "starting_frames")
    repo.update_job(job["id"], status="completed")

    scheduler = Scheduler(repo, config)
    planned = scheduler.plan(repo.get_episode(ep["id"]))

    assert planned == [], "stage đã xong (job completed) không được xếp lại"


def test_scheduler_plans_a_stage_whose_job_never_completed(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "storyboarded")
    repo.create_job(ep["id"], "starting_frames")  # status queued, chưa xong

    scheduler = Scheduler(repo, config)
    planned = scheduler.plan(repo.get_episode(ep["id"]))

    assert len(planned) == 1
    assert planned[0]["kind"] == "starting_frames"


def test_scheduler_plan_batch_creates_a_new_batch_with_the_same_resource(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "audio_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    batch = scheduler.plan_batch(repo.get_episode(ep["id"]), "video")

    assert batch is not None
    assert batch["resource"] == "flow.render"
    assert batch["priority"] == DEFAULT_PRIORITY
    assert batch["result"]["params"]["batch_size"] == 20


def test_scheduler_plan_batch_of_an_unknown_stage_is_none(repo, config):
    ep = _episode(repo, "Ep1")
    scheduler = Scheduler(repo, config)

    assert scheduler.plan_batch(repo.get_episode(ep["id"]), "khong-ton-tai") is None
    assert scheduler.plan_batch({"id": ""}, "video") is None


def test_scheduler_reports_the_resource_holder(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "audio_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()

    assert scheduler.holder_of("flow.render") == ""
    claimed = scheduler.tick("worker-1")
    assert claimed is not None
    assert scheduler.holder_of("flow.render") == ep["id"]


def test_scheduler_holder_is_released_when_the_episode_has_no_open_job(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "audio_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    claimed = scheduler.tick("worker-1")
    assert claimed is not None
    assert scheduler.holder_of("flow.render") == ep["id"]


def test_scheduler_holder_is_released_when_the_episode_has_no_open_job(repo, config):
    ep = _episode(repo, "Ep1")
    _force_status(repo, ep["id"], "audio_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()
    claimed = scheduler.tick("worker-1")
    assert claimed is not None

    with repo._connection() as conn:
        conn.execute("UPDATE jobs SET status = 'completed' WHERE id = ?", (claimed["id"],))

    assert scheduler.holder_of("flow.render") == ""


def test_scheduler_budget_reads_the_declared_cap_from_the_config(repo, config):
    ep = _episode(repo, "Ep1")
    scheduler = Scheduler(repo, config)

    caps = scheduler._caps(ep["id"])
    assert isinstance(caps, dict)


def test_scheduler_video_concurrency_comes_from_the_resource_declaration(config, monkeypatch):
    monkeypatch.delenv("NIGHTMARE_VIDEO_CONCURRENCY", raising=False)
    assert video_concurrency(config) == 1

    monkeypatch.setenv("NIGHTMARE_VIDEO_CONCURRENCY", "3")
    assert video_concurrency(config) == 3, "env chi con la override khi debug"

    monkeypatch.setenv("NIGHTMARE_VIDEO_CONCURRENCY", "not-a-number")
    assert video_concurrency(config) == 1


def test_scheduler_enqueue_job_rejects_an_unknown_episode(repo):
    with pytest.raises(ValueError):
        enqueue_job(repo, "khong-ton-tai", "audio")


def test_scheduler_enqueue_job_can_carry_params(repo):
    ep = _episode(repo, "Ep1")
    job = enqueue_job(repo, ep["id"], "video", resource="flow.render", params={"batch_size": 20})

    assert job["result"]["params"] == {"batch_size": 20}


def test_scheduler_resource_pool_reports_unknown_resources(config):
    pool = ResourcePool(config.resources)

    assert pool.knows("flow.render") is True
    assert pool.knows("khong-ton-tai") is False
    assert pool.capacity("khong-ton-tai") == 1
    assert pool.batch_size("khong-ton-tai") is None
    assert pool.cooldown_s("khong-ton-tai") == 0.0
    assert pool.reason("khong-ton-tai") == ""


def test_scheduler_gate_ignores_unknown_resources(config):
    pool = ResourcePool(config.resources)
    gate = ResourceGate(pool)

    assert gate.can_acquire("khong-ton-tai") is True
    assert gate.acquire("khong-ton-tai", "worker-1") is True
    gate.release("khong-ton-tai", "worker-1")
    assert gate.apply_cooldown("khong-ton-tai") == 0.0


def test_scheduler_snapshot_lists_every_declared_resource(config):
    scheduler_gate = ResourceGate(ResourcePool(config.resources))
    snapshot = scheduler_gate.snapshot()

    assert set(snapshot) == set(config.resources)
    assert snapshot["flow.render"]["group"] == snapshot["flow.image"]["group"]
    assert snapshot["flow.render"]["batch_size"] == 20


def test_scheduler_cost_is_persisted_on_the_job(repo, config):
    ep = _episode(repo, "Ep1")
    scheduler = Scheduler(repo, config)
    job = enqueue_job(repo, ep["id"], "video", resource="flow.render")

    scheduler.account(job, duration_seconds=12.0)

    stored = repo.get_job(job["id"])
    assert stored["result"]["cost"]["credit"] == 12.0
    assert scheduler.spend(ep["id"])["credit"] == 12.0


def test_scheduler_cost_uses_the_declared_unit_of_the_provider(repo, config):
    scheduler = Scheduler(repo, config)
    cost = scheduler._cost_of({"resource": "tts.gpu"}, 3.0, None)

    assert cost == {"gpu_second": 3.0}, "TTS tinh theo gpu_second, khong phai credit"


def test_scheduler_cost_of_an_unknown_resource_is_empty(repo, config):
    scheduler = Scheduler(repo, config)

    assert scheduler._cost_of({"resource": "code.render"}, 5.0, None) == {}
    assert scheduler.account({"episode_id": ""}, 1.0) == {}


# ── advance_ready_stages: chỉ chạy stage ĐỦ ĐIỀU KIỆN, không chặn nhau ────────


def test_advance_ready_stages_runs_only_the_stage_the_status_unlocks(repo, config):
    """`advance_ready_stages` nhìn trạng thái hiện tại, không đi tuần tự từ đầu."""
    from app.production import EpisodeProductionService

    episode = _episode(repo, "Ep-ready")
    _force_status(repo, episode["id"], "audio_ready")
    ran: list[str] = []

    class _Runner:
        def enqueue(self, episode_id, kind):
            ran.append(kind)
            return repo.create_job(episode_id, kind)

        def run(self, job_id, *, allow_running: bool = False):
            return repo.get_job(job_id)

    service = EpisodeProductionService(repo, _Runner())
    service.advance_ready_stages(episode["id"])

    assert ran == ["video"], f"chỉ stage của status hiện tại được chạy, thấy {ran}"


def test_advance_ready_stages_defers_a_stage_whose_resource_is_busy(repo, config):
    """Một tập chờ `flow.render` không được chặn tập khác ở `tts.gpu` (D-105)."""
    from app.platform.scheduler import Scheduler
    from app.platform.worker import Worker

    busy = _episode(repo, "Ep-busy")
    other = _episode(repo, "Ep-other")
    _force_status(repo, busy["id"], "audio_ready")
    _force_status(repo, other["id"], "assets_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan_all()

    # Tập "busy" giữ `flow.render`; tập "other" cần `tts.gpu` — nên vẫn chạy được.
    video_job = enqueue_job(repo, busy["id"], "video", resource="flow.render")
    claimed = scheduler.tick("worker-1")
    assert claimed is not None
    assert claimed["resource"] == "flow.render"

    worker = Worker("worker-2", repo, _FakeRunner(repo), config, scheduler=scheduler)
    assert worker.run_once() is not None, "tập khác vẫn phải tiến được ở tài nguyên khác"
    assert video_job["resource"] == "flow.render"


def test_kill_switch_is_visible_to_another_process(repo, config):
    """Kill switch nằm trong DB ⇒ worker ở process khác cũng thấy (D-105).

    Trước đây kill chỉ nằm trong bộ nhớ của một process: UI bấm "dừng" mà
    pipeline vẫn chạy.
    """
    scheduler = Scheduler(repo, config)
    scheduler.kill("dừng khẩn cấp")

    other_process_scheduler = Scheduler(repo, config)
    assert other_process_scheduler.is_killed() is True
    assert repo.get_kill_switch()["active"] is True
    assert repo.get_kill_switch()["reason"] == "dừng khẩn cấp"

    other_process_scheduler.clear_kill()
    assert Scheduler(repo, config).is_killed() is False
    assert repo.get_kill_switch()["active"] is False


# ── Mode C (D-138): tài nguyên `gemini.api` + nhánh thứ ba của stage_resource ──


def test_mode_c_text_stages_use_the_gemini_api_resource():
    """Mode C viết lời/kịch bản/ảnh bằng Gemini ⇒ chạm `gemini.api` (D-138)."""
    assert stage_resource("rewrite", production_mode="gemini") == "gemini.api"
    assert stage_resource("storyboard", production_mode="gemini") == "gemini.api"
    assert stage_resource("assets", production_mode="gemini") == "gemini.api"


def test_mode_c_starting_frames_never_touch_google_flow():
    """Mode C tự sinh frame ⇒ `gemini.api`, KHÔNG phải `flow.image` (nguyên tắc Mode B)."""
    assert stage_resource("starting_frames", production_mode="gemini") == "gemini.api"


def test_mode_c_video_renders_with_hyperframes_not_google_flow():
    """Mode C render video bằng HyperFrames giống Mode B ⇒ `code.render` (D-129)."""
    assert stage_resource("video", production_mode="gemini") == "code.render"


def test_mode_b_video_still_routes_to_code_render():
    """Mode B không đổi: video vẫn `code.render` (D-105, D-41)."""
    assert stage_resource("video", production_mode="code") == "code.render"


def test_mode_a_video_still_routes_to_flow_render():
    """Mode A không đổi: video vẫn `flow.render` (Google Flow)."""
    assert stage_resource("video", production_mode="flow") == "flow.render"


def test_mode_a_rewrite_still_routes_to_code_render():
    """Mode A không đổi: `rewrite` vẫn `code.render` (chỉ ghi DB, không gọi LLM)."""
    assert stage_resource("rewrite", production_mode="flow") == "code.render"


def test_mode_c_audio_and_assemble_use_the_shared_resources():
    """Mode C vẫn dùng chung TTS/FFmpeg — không có tài nguyên riêng cho 2 stage này."""
    assert stage_resource("audio", production_mode="gemini") == "tts.gpu"
    assert stage_resource("assemble", production_mode="gemini") == "ffmpeg.mix"


def test_mode_c_publish_uses_the_publish_resource():
    assert stage_resource("publish", production_mode="gemini") == "publish"


def test_gemini_api_resource_is_declared_with_its_bottleneck(config):
    """`gemini.api`: concurrency 1 + cooldown 2s — quota Gemini tính theo RPM (D-138)."""
    spec = config.resource("gemini.api")

    assert spec.concurrency == 1
    assert spec.cooldown_s == 2
    assert spec.reason, "mỗi tài nguyên phải nêu lý do bị giới hạn (P-2)"


def test_gemini_api_resource_is_known_by_the_pool(config):
    """Tài nguyên phải nằm trong pool để scheduler gate được (không thì gate bỏ qua)."""
    pool = ResourcePool(config.resources)

    assert pool.knows("gemini.api") is True
    assert pool.capacity("gemini.api") == 1
    assert pool.cooldown_s("gemini.api") == 2


def test_gemini_api_gate_limits_concurrency_and_applies_cooldown(config):
    """1 lời gọi Gemini tại 1 thời điểm + nghỉ 2s giữa hai lời gọi (D-138)."""
    pool = ResourcePool(config.resources)
    now = {"value": 1000.0}
    gate = ResourceGate(pool, clock=lambda: now["value"])

    assert gate.try_acquire("gemini.api", "worker-1") is True
    assert gate.try_acquire("gemini.api", "worker-2") is False, "Gemini API không được gọi song song"
    gate.release("gemini.api", "worker-1")
    gate.apply_cooldown("gemini.api")
    assert gate.try_acquire("gemini.api", "worker-2") is False

    now["value"] += config.resource("gemini.api").cooldown_s + 1
    assert gate.try_acquire("gemini.api", "worker-2") is True


def test_mode_c_episode_plans_its_stages_on_gemini_api(repo, config):
    """Tập Mode C xếp job `rewrite`/`storyboard` vào `gemini.api` (D-138)."""
    project = repo.create_project("Project Mode C", "", "Slow-burn horror.")
    episode = repo.create_episode(
        project["id"],
        "Ep Mode C",
        "https://example.test/mode-c",
        "Something moved.",
        production_mode="gemini",
    )
    _force_status(repo, episode["id"], "selected")

    scheduler = Scheduler(repo, config)
    planned = scheduler.plan(repo.get_episode(episode["id"]))

    assert planned, "tập Mode C phải có job để chạy"
    assert planned[0]["kind"] == "rewrite"
    assert planned[0]["resource"] == "gemini.api"


def test_mode_c_episode_never_plans_a_google_flow_job(repo, config):
    """Tập Mode C không được xếp job nào chạm `flow.*` (Mode C không dùng Google Flow)."""
    project = repo.create_project("Project Mode C 2", "", "Slow-burn horror.")
    episode = repo.create_episode(
        project["id"],
        "Ep Mode C 2",
        "https://example.test/mode-c-2",
        "Something moved.",
        production_mode="gemini",
    )

    scheduler = Scheduler(repo, config)
    for status in ("selected", "script_approved", "storyboarded", "assets_approved", "assets_ready", "audio_ready"):
        _force_status(repo, episode["id"], status)
        scheduler.plan(repo.get_episode(episode["id"]))

    resources = {job["resource"] for job in repo.list_jobs(episode["id"])}
    assert resources, "phải có job để kiểm tra"
    assert not any(name.startswith("flow.") for name in resources), f"Mode C không được chạm Flow: {resources}"


def test_mode_c_video_job_is_planned_on_code_render(repo, config):
    """Tập Mode C ở `audio_ready` ⇒ job video render bằng HyperFrames (D-129)."""
    project = repo.create_project("Project Mode C 3", "", "Slow-burn horror.")
    episode = repo.create_episode(
        project["id"],
        "Ep Mode C 3",
        "https://example.test/mode-c-3",
        "Something moved.",
        production_mode="gemini",
    )
    _force_status(repo, episode["id"], "audio_ready")

    scheduler = Scheduler(repo, config)
    scheduler.plan(repo.get_episode(episode["id"]))

    video_jobs = [job for job in repo.list_jobs(episode["id"]) if job["kind"] == "video"]
    assert video_jobs, "phải có job video"
    assert video_jobs[0]["resource"] == "code.render"
