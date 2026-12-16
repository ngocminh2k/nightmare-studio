"""Worker: chạy job của hàng đợi, theo lease và theo semaphore tài nguyên.

Worker là tiến trình **vô danh**: nó chỉ giữ một job trong một lúc, có lease, nên
chết giữa chừng không làm kẹt hàng đợi — job hết lease sẽ về `queued` và worker
khác claim lại (D-105 / §5.2).

Ba ràng buộc mà worker phải giữ:

1. **Một job `flow.render` mỗi lúc** — không phải vì tiến trình, mà vì `flow.render`
   có `concurrency: 1` trong `config/resources.yaml` (1 Google account, AGENTS §4.5).
2. **Giới hạn đồng thời của chính nó** — một worker không được chạy 2 job cùng
   tài nguyên, kể cả khi scheduler cho phép.
3. **Kill switch trước mỗi job** — dừng trong ≤1 job, không cần kill process.

CLI::

    python -m app.platform.worker --once      # chạy 1 vòng rồi thoát
    python -m app.platform.worker --forever   # chạy liên tục (Ctrl-C dừng sạch)
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import sys
import threading
import time
from pathlib import Path
from typing import TYPE_CHECKING, Any, Callable, Mapping

from .config_loader import StudioConfig, load_config
from .scheduler import Scheduler

if TYPE_CHECKING:  # pragma: no cover - chỉ để type checker, không tạo cycle import
    from ..jobs import JobRunner
    from ..repository import StudioRepository

#: Số giây giữa các vòng lặp khi hàng đợi rỗng.
DEFAULT_POLL_INTERVAL = 5.0

#: Số giây lease của một job do worker này giữ.
DEFAULT_LEASE_SECONDS = 600


class JobRunnerProtocol:
    """Ký hợp đồng tối thiểu của runner mà worker cần (duck typing)."""

    def run(self, job_id: str, *, allow_running: bool = False) -> dict[str, Any]:  # pragma: no cover
        raise NotImplementedError


class Worker:
    """Chạy job của hàng đợi theo lease, tôn trọng semaphore tài nguyên.

    Vòng lặp: **claim** (qua :class:`~app.platform.scheduler.Scheduler`) → **chạy**
    handler → **ghi kết quả** → **giải lease** → **episode advance**.
    """

    def __init__(
        self,
        worker_id: str,
        repository: "StudioRepository",
        runner: Any,
        config: StudioConfig | None = None,
        *,
        scheduler: Scheduler | None = None,
        lease_seconds: int = DEFAULT_LEASE_SECONDS,
        poll_interval: float = DEFAULT_POLL_INTERVAL,
        clock: Callable[[], float] | None = None,
    ) -> None:
        self.worker_id = str(worker_id)
        self.repository = repository
        self.runner = runner
        self.config = config or load_config()
        self.scheduler = scheduler or Scheduler(repository, self.config)
        self.lease_seconds = int(lease_seconds)
        self.poll_interval = float(poll_interval)
        self.clock = clock or time.monotonic
        self._stop = threading.Event()
        self._held: dict[str, dict[str, Any]] = {}

    # ── Vòng đời ───────────────────────────────────────────────────────────
    def stop(self) -> None:
        """Yêu cầu dừng worker (dừng trong ≤1 job)."""
        self._stop.set()

    @property
    def stopped(self) -> bool:
        return self._stop.is_set()

    # ── Một job ────────────────────────────────────────────────────────────
    def run_once(self) -> dict[str, Any] | None:
        """Chạy một vòng: claim job sẵn sàng rồi thực thi nó.

        Trả job vừa chạy xong, hoặc `None` khi hàng đợi rỗng / kill switch bật /
        tài nguyên của job đang bận.
        """
        if self.stopped:
            return None
        job = self.scheduler.tick(self.worker_id)
        if job is None:
            return None
        return self.run_job(job)

    def run_job(self, job: Mapping[str, Any]) -> dict[str, Any]:
        """Thực thi một job đã claim, ghi kết quả rồi giải lease."""
        job_id = str(job.get("id") or "")
        self._held[job_id] = dict(job)
        started = self.clock()
        result: dict[str, Any] | None = None
        try:
            result = self._execute(job_id)
        finally:
            duration = max(0.0, self.clock() - started)
            self._settle(job, result, duration)
        return result or {}

    def _execute(self, job_id: str) -> dict[str, Any]:
        """Gọi handler của job và ghi trạng thái (completed/failed)."""
        self.repository.add_job_event(job_id, "info", f"Worker {self.worker_id} started")
        try:
            outcome = self.runner.run(job_id, allow_running=True)
        except TypeError:
            # Runner cũ không nhận `allow_running` — vẫn chạy được.
            outcome = self.runner.run(job_id)
        except Exception as exc:  # lỗi là một phần của hồ sơ biên tập
            message = str(exc)
            self.repository.add_job_event(job_id, "error", message)
            blocked_reason = str(getattr(exc, "blocked_reason", "") or "")
            result = None
            if blocked_reason:
                result = {
                    "blocked_reason": blocked_reason,
                    "unavailable_scenes": list(getattr(exc, "unavailable_scenes", [])),
                }
                self.repository.add_job_event(job_id, "blocked", blocked_reason)
            outcome = self.repository.update_job(
                job_id, status="failed", progress=100, error=message, result=result
            )
        else:
            if isinstance(outcome, dict):
                status = str(outcome.get("status") or "completed")
                self.repository.add_job_event(
                    job_id, "success" if status == "completed" else "error", f"Worker {self.worker_id} finished"
                )
                return outcome
            return self.repository.get_job(job_id) or {}
        return outcome

    def _settle(self, job: Mapping[str, Any], result: Mapping[str, Any] | None, duration: float) -> None:
        """Giải lease + trả slot tài nguyên + ghi chi phí + advance episode."""
        job_id = str(job.get("id") or "")
        self._held.pop(job_id, None)
        if result:
            try:
                self.scheduler.account(job, duration, result=result)
            except Exception:  # chi phí không được làm hỏng job
                pass
        self._report_units(job, result)
        self.scheduler.release(self.worker_id, job)
        self._advance(job)

    def _report_units(self, job: Mapping[str, Any], result: Mapping[str, Any] | None) -> None:
        """Báo số đơn vị (clip) job này đã dùng ⇒ đủ `batch_size` thì nhả tài nguyên.

        Đây là bước công bằng của §5.4: một tập giữ `flow.render` tối đa N clip
        rồi **nhả**, tập khác được vào trước.
        """
        units = 0
        if result:
            for key in ("clip_count", "units", "scene_count"):
                value = result.get(key)
                if isinstance(value, int) and value > 0:
                    units = value
                    break
        if not units:
            units = 1
        try:
            self.scheduler.report_units(job, units)
        except Exception:  # công bằng không được làm hỏng job
            pass

    def _advance(self, job: Mapping[str, Any]) -> None:
        """Episode advance: xếp stage kế tiếp của tập vừa chạy xong."""
        episode_id = str(job.get("episode_id") or "")
        if not episode_id:
            return
        episode = self.repository.get_episode(episode_id)
        if not episode:
            return
        try:
            self.scheduler.plan(episode)
        except Exception:  # lỗi plan không được làm hỏng worker
            pass

    # ── Vòng lặp dài ───────────────────────────────────────────────────────
    def run_forever(
        self,
        *,
        max_iterations: int | None = None,
        poll_interval: float | None = None,
    ) -> int:
        """Chạy liên tục cho tới khi :meth:`stop` được gọi (hoặc hết số vòng).

        `max_iterations` giới hạn số vòng ⇒ test **không** để lại tiến trình nền.
        """
        interval = self.poll_interval if poll_interval is None else float(poll_interval)
        iterations = 0
        while not self.stopped:
            self.run_once()
            iterations += 1
            if max_iterations is not None and iterations >= int(max_iterations):
                break
            if self.stopped:
                break
            self._stop.wait(interval)
        return iterations

    # ── Báo cáo ────────────────────────────────────────────────────────────
    def status(self) -> dict[str, Any]:
        """Trạng thái worker + hàng đợi (dùng cho CLI/Monitor)."""
        snapshot = self.scheduler.status()
        snapshot["worker_id"] = self.worker_id
        snapshot["stopped"] = self.stopped
        snapshot["held_jobs"] = sorted(self._held)
        return snapshot


# ── CLI ───────────────────────────────────────────────────────────────────────


def _make_repository() -> "StudioRepository":
    from ..repository import StudioRepository

    default = Path(__file__).resolve().parents[2] / "data" / "studio.db"
    database_path = Path(os.environ.get("NIGHTMARE_STUDIO_DB", default))
    return StudioRepository(database_path)


def _make_runner(repository: "StudioRepository") -> "JobRunner":
    from ..jobs import JobRunner

    return JobRunner(repository)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Nightmare Studio worker (D-105)")
    parser.add_argument("--once", action="store_true", help="Chạy đúng một vòng rồi thoát")
    parser.add_argument("--forever", action="store_true", help="Chạy liên tục cho tới khi Ctrl-C")
    parser.add_argument("--worker-id", default="", help="Tên worker (mặc định: worker-<pid>)")
    parser.add_argument("--poll-interval", type=float, default=DEFAULT_POLL_INTERVAL, help="Giây giữa các vòng")
    parser.add_argument("--max-iterations", type=int, default=0, help="Giới hạn số vòng (0 = không giới hạn)")
    parser.add_argument("--status", action="store_true", help="In trạng thái hàng đợi rồi thoát")
    return parser


def main(argv: list[str] | None = None) -> int:
    """Điểm vào CLI: ``python -m app.platform.worker --once | --forever``."""
    args = build_parser().parse_args(argv)
    repository = _make_repository()
    config = load_config()
    worker_id = args.worker_id or f"worker-{os.getpid()}"
    worker = Worker(
        worker_id,
        repository,
        _make_runner(repository),
        config=config,
        poll_interval=args.poll_interval,
    )

    if args.status:
        print(json.dumps(worker.status(), ensure_ascii=False, default=str))
        return 0

    if args.forever:

        def _handle_signal(signum, frame):  # pragma: no cover - tín hiệu hệ điều hành
            worker.stop()

        for sig in (signal.SIGINT, signal.SIGTERM):
            try:
                signal.signal(sig, _handle_signal)
            except (ValueError, OSError):  # pragma: no cover - nền tảng không hỗ trợ
                pass
        max_iterations = args.max_iterations or None
        try:
            worker.run_forever(max_iterations=max_iterations)
        except KeyboardInterrupt:  # pragma: no cover - Ctrl-C
            worker.stop()
        print(json.dumps(worker.status(), ensure_ascii=False, default=str))
        return 0

    worker.run_forever(max_iterations=args.max_iterations or 1)
    print(json.dumps(worker.status(), ensure_ascii=False, default=str))
    return 0


if __name__ == "__main__":  # pragma: no cover - entry point
    sys.exit(main())
