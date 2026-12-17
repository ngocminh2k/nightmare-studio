"""Scheduler: hàng đợi + semaphore theo TÀI NGUYÊN, không theo TẬP (D-105 / P-6).

Kiến trúc đã chốt (`docs/product/PLATFORM_ARCHITECTURE.md` §5, `PRODUCT_DECISIONS.md` §2.15):

* Episode **không phải process** — episode là state machine trong DB.
* Mỗi stage là **một job** có lease (`claimed_by`/`lease_until`/`attempts`/`priority`/
  `resource`/`dedupe_key`); job bị chặn bởi **semaphore của tài nguyên nó cần**
  (`flow.render=1`, `tts.gpu=1`, `code.render=2`…), **không** bị chặn bởi tập khác.
* Số đồng thời đọc từ `config/resources.yaml` — không còn hằng số trong code
  (`NIGHTMARE_VIDEO_CONCURRENCY` chỉ còn là override khi debug).

Bốn cơ chế được hiện thực ở đây:

| Cơ chế | Vì sao |
|---|---|
| lease + claim nguyên tử | worker chết giữa chừng ⇒ job về `queued`, không kẹt |
| `ResourcePool` / `ResourceGate` | 1 Google account, 1 GPU 4GB, 1 writer SQLite |
| fairness theo `batch_size` | một tập không giữ `flow.render` 900 clip liên tục |
| kill switch + budget theo tập | dừng trong ≤1 job; vượt trần ⇒ `blocked`, **không** tự nới |

Mode A (credit/giây) và Mode B (quota ảnh) có **hai bộ trần riêng** (I-06): mỗi
đơn vị chi phí được đếm và so với trần **cùng tên**, không gộp chung một con số.
"""

from __future__ import annotations

import json
import os
import threading
import time
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from typing import TYPE_CHECKING, Any, Callable, Mapping, Sequence

from .config_loader import ResourceSpec, StudioConfig, load_config

if TYPE_CHECKING:  # pragma: no cover - chỉ để type checker, không tạo cycle import
    from ..repository import StudioRepository

# ── Stage ↔ tài nguyên ────────────────────────────────────────────────────────
# Mỗi stage cần đúng một tài nguyên vật lý. Stage nào không cần tài nguyên vật lý
# (chỉ ghi DB) thì đi vào `code.render` (CPU/IO của tiến trình).

STAGE_RESOURCES: Mapping[str, str] = {
    "rewrite": "code.render",
    "storyboard": "code.render",
    "assets": "code.render",
    "starting_frames": "flow.image",
    "audio": "tts.gpu",
    "video": "flow.render",
    "assemble": "ffmpeg.mix",
    "publish": "publish",
}

#: Stage kế tiếp của một episode, theo status hiện tại. Một status có thể mở
#: nhiều stage ở các tài nguyên khác nhau ⇒ chúng chạy song song.
READY_STAGES: Mapping[str, tuple[str, ...]] = {
    "selected": ("rewrite",),
    "script_approved": ("storyboard",),
    "storyboarded": ("starting_frames",),
    "awaiting_asset_review": ("starting_frames",),
    "assets_approved": ("assets", "starting_frames"),
    "assets_ready": ("audio",),
    "audio_ready": ("video",),
    "video_ready": ("assemble",),
    "final_approved": ("publish",),
}

#: Thứ tự các status trên pipeline — dùng để biết một stage đã "xong" chưa.
PIPELINE_ORDER: Mapping[str, int] = {
    "discovered": 0,
    "selected": 1,
    "rewritten": 2,
    "awaiting_script_review": 3,
    "script_approved": 4,
    "storyboarded": 5,
    "awaiting_asset_review": 6,
    "assets_approved": 7,
    "assets_ready": 8,
    "audio_ready": 9,
    "video_ready": 10,
    "awaiting_final_review": 11,
    "final_approved": 12,
    "published": 13,
    "failed": 99,
    "blocked": 99,
}

#: Status tối thiểu mà một stage coi là "đã xong" (job completed được tính).
STAGE_COMPLETION_STATUS: Mapping[str, str] = {
    "rewrite": "rewritten",
    "storyboard": "storyboarded",
    "starting_frames": "storyboarded",
    "assets": "assets_approved",
    "audio": "audio_ready",
    "video": "video_ready",
    "assemble": "awaiting_final_review",
    "publish": "published",
}

#: Tài nguyên nào phục vụ capability nào (dùng để suy ra đơn vị chi phí).
#:
#: `gemini.api` (Mode C) CỐ Ý KHÔNG có ở đây: `config/providers.yaml` chưa khai báo
#: route `llm` nào (chỉ có `video`/`image`/`tts`), và thêm route mới sẽ phá hợp đồng
#: capability-set của platform ⇒ không map. Map sang `video`/`image` cũng SAI về
#: ngữ nghĩa: nó lấy cost spec của flowkit (`credit`/giây) trong khi Gemini khai
#: báo `credit`/lần gọi ⇒ tính tiền sai. Hệ quả: lời gọi Gemini không tự suy ra
#: đơn vị chi phí từ resource — job Mode C phải khai báo `cost` trong result
#: (`_cost_of` ưu tiên cost đã khai báo).
_RESOURCE_CAPABILITY: Mapping[str, str] = {
    "flow.render": "video",
    "flow.image": "image",
    "tts.gpu": "tts",
}

#: Trạng thái episode không còn stage nào để chạy.
TERMINAL_STATUSES = frozenset({"published", "failed", "blocked", "discovered"})

#: Priority mặc định của một job. Tập vừa nhả tài nguyên bị hạ xuống
#: :data:`YIELD_PRIORITY` ⇒ xếp lại cuối hàng (fairness, §5.4).
DEFAULT_PRIORITY = 100
YIELD_PRIORITY = 50

#: Khoá kill switch toàn cục (env). `project_strategy.kill_switch` bị chặn
#: theo từng project.
KILL_SWITCH_ENV = "NIGHTMARE_KILL_SWITCH"
_TRUTHY = {"1", "true", "yes", "on"}

#: Số giây lease mặc định của một job.
DEFAULT_LEASE_SECONDS = 600


#: Stage ↔ tài nguyên của Mode C (D-138). Mode C gọi THẲNG Gemini API nên mọi
#: stage LLM/ảnh của nó đều tranh nhau 1 quota RPM ⇒ cùng một semaphore
#: `gemini.api`. `starting_frames` KHÔNG chạm Google Flow (nguyên tắc Mode B) và
#: `video` render bằng HyperFrames ⇒ `code.render`, không phải `flow.render`.
MODE_C_STAGE_RESOURCES: Mapping[str, str] = {
    "rewrite": "gemini.api",
    "storyboard": "gemini.api",
    "assets": "gemini.api",
    "starting_frames": "gemini.api",
    "video": "code.render",
    "audio": "tts.gpu",
    "assemble": "ffmpeg.mix",
    "publish": "publish",
}


def stage_resource(kind: str, *, production_mode: str = "flow") -> str:
    """Tài nguyên mà một stage cần, hoặc ``""`` nếu stage không cần tài nguyên.

    * Mode B (`production_mode="code"`) render video bằng HyperFrames (CPU-bound),
      dùng `code.render` thay vì `flow.render` (D-105, D-41).
    * Mode C (`production_mode="gemini"`) gọi THẲNG Gemini API ⇒ các stage
      LLM/ảnh dùng `gemini.api` (concurrency 1, cooldown 2s — quota theo RPM,
      D-138). Video của Mode C render bằng HyperFrames giống Mode B.
    """
    mode = str(production_mode or "flow").strip().lower()
    if mode == "gemini":
        return MODE_C_STAGE_RESOURCES.get(str(kind), "")
    if str(kind) == "video" and mode == "code":
        return "code.render"
    return STAGE_RESOURCES.get(str(kind), "")


def ready_stages(episode: Mapping[str, Any]) -> tuple[str, ...]:
    """Các stage đủ điều kiện chạy tiếp theo của một episode."""
    return READY_STAGES.get(str(episode.get("status") or ""), ())


def job_dedupe_key(episode_id: str, kind: str, *params: Any) -> str:
    """Khoá chống xếp trùng: cùng episode + cùng stage + cùng tham số ⇒ 1 job."""
    parts = [str(episode_id), str(kind), *(str(item) for item in params)]
    return ":".join(parts)


#: Env override khi debug (D-105): `config/resources.yaml` là nguồn sự thật.
VIDEO_CONCURRENCY_ENV = "NIGHTMARE_VIDEO_CONCURRENCY"


def video_concurrency(config: StudioConfig | None = None) -> int:
    """Số clip render đồng thời — đọc `config/resources.yaml` (D-105).

    `flow.render.concurrency = 1` là nguồn sự thật (1 Google account, 1 flowkit,
    1 Chrome — AGENTS §4.5). `NIGHTMARE_VIDEO_CONCURRENCY` chỉ còn là **override
    khi debug**; giá trị mặc định của nó **không** quyết định nữa.
    """
    resolved = config or load_config()
    limit = int(resolved.resource("flow.render").concurrency)
    raw = os.environ.get(VIDEO_CONCURRENCY_ENV, "").strip()
    if raw:
        try:
            limit = int(raw)
        except ValueError:
            pass
    return max(1, min(limit, 6))


def _now_iso() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="microseconds")


def _write(repository: "StudioRepository", sql: str, params: Sequence[Any] = ()) -> int:
    """Ghi thẳng một câu SQL; trả số dòng bị ảnh hưởng.

    `StudioRepository.create_job` không hỗ trợ cột lease (`resource`, `priority`,
    `dedupe_key`), mà `app/repository.py` nằm ngoài phạm vi sửa của bước này ⇒
    scheduler ghi thẳng các cột đó. Cùng pattern với `app/agent_roles.py`.
    """
    with repository._connection() as conn:  # noqa: SLF001 - xem docstring
        cursor = conn.execute(sql, tuple(params))
        return int(cursor.rowcount)


def _read(repository: "StudioRepository", sql: str, params: Sequence[Any] = ()) -> list[dict[str, Any]]:
    with repository._connection() as conn:  # noqa: SLF001 - xem docstring
        rows = conn.execute(sql, tuple(params)).fetchall()
    return [dict(row) for row in rows]


def enqueue_job(
    repository: "StudioRepository",
    episode_id: str,
    kind: str,
    *,
    resource: str = "",
    priority: int = DEFAULT_PRIORITY,
    dedupe_key: str = "",
    params: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    """Tạo một job `queued` ghi kèm `resource` + `priority` + `dedupe_key`.

    `created_at` dùng độ chính xác micro-giây để FIFO giữa các job cùng
    priority là tất định (hai job tạo trong cùng một giây vẫn xếp đúng thứ tự).
    """
    if not repository.get_episode(episode_id):
        raise ValueError("Episode does not exist")
    job = repository.create_job(episode_id, kind)
    _write(
        repository,
        """
        UPDATE jobs
           SET resource = ?, priority = ?, dedupe_key = ?, created_at = ?
         WHERE id = ?
        """,
        (str(resource), int(priority), str(dedupe_key), _now_iso(), job["id"]),
    )
    stored = repository.get_job(job["id"]) or job
    if params:
        result = dict(stored.get("result") or {})
        result["params"] = dict(params)
        _write(
            repository,
            "UPDATE jobs SET result_json = ? WHERE id = ?",
            (json.dumps(result, ensure_ascii=False), job["id"]),
        )
        stored["result"] = result
    return stored


# ── Resource pool / gate ─────────────────────────────────────────────────────


class ResourcePool:
    """Nhóm tài nguyên + sức chứa, đọc từ `config/resources.yaml`.

    `shared_lease_with` nối hai tài nguyên vào **cùng một slot**: `flow.image` và
    `flow.render` tranh nhau 1 phiên Flow, nên chúng không được chạy cùng lúc.
    """

    def __init__(self, resources: Mapping[str, ResourceSpec]) -> None:
        self._resources: dict[str, ResourceSpec] = dict(resources)
        self._parent: dict[str, str] = {name: name for name in self._resources}
        for name, spec in self._resources.items():
            for partner in spec.shared_lease_with:
                if partner in self._parent:
                    self._union(name, partner)
        self._groups: dict[str, str] = {name: self._find(name) for name in self._resources}

    # -- union-find ---------------------------------------------------------
    def _find(self, name: str) -> str:
        root = name
        while self._parent[root] != root:
            root = self._parent[root]
        while self._parent[name] != root:
            self._parent[name], name = root, self._parent[name]
        return root

    def _union(self, left: str, right: str) -> None:
        a, b = self._find(left), self._find(right)
        if a == b:
            return
        # Giữ gốc là tên nhỏ nhất ⇒ tên group ổn định giữa các lần load config.
        if b < a:
            a, b = b, a
        self._parent[b] = a

    # -- public API ---------------------------------------------------------
    @property
    def resources(self) -> Mapping[str, ResourceSpec]:
        return dict(self._resources)

    def knows(self, resource: str) -> bool:
        return resource in self._resources

    def group_of(self, resource: str) -> str:
        """Tên group của một tài nguyên (chính nó nếu không chia sẻ lease)."""
        return self._groups.get(resource, resource)

    def members(self, resource: str) -> tuple[str, ...]:
        group = self.group_of(resource)
        return tuple(sorted(name for name, gid in self._groups.items() if gid == group))

    def capacity(self, resource: str) -> int:
        """Sức chứa của group: số job đồng thời tối đa."""
        group = self.group_of(resource)
        values = [self._resources[name].concurrency for name in self.members(group) if name in self._resources]
        return min(values) if values else 1

    def batch_size(self, resource: str) -> int | None:
        """Số đơn vị (clip) một tập được giữ tài nguyên trước khi phải nhả."""
        spec = self._resources.get(resource)
        return spec.batch_size if spec else None

    def cooldown_s(self, resource: str) -> float:
        """Thời gian nghỉ bắt buộc sau mỗi job trên tài nguyên này."""
        group = self.group_of(resource)
        values = [self._resources[name].cooldown_s or 0.0 for name in self.members(group)]
        return max(values) if values else 0.0

    def reason(self, resource: str) -> str:
        spec = self._resources.get(resource)
        return spec.reason if spec else ""


class ResourceGate:
    """Semaphore theo tài nguyên: giới hạn job đồng thời + cooldown.

    Số chỗ đang dùng = số holder trong process này **+** số job `running` trong DB
    mà tiến trình khác đang giữ ⇒ nhiều process cùng chạy vẫn không vượt trần
    (WAL + claim nguyên tử, P-7).
    """

    def __init__(
        self,
        pool: ResourcePool,
        *,
        repository: "StudioRepository | None" = None,
        clock: Callable[[], float] | None = None,
    ) -> None:
        self.pool = pool
        self.repository = repository
        self.clock = clock or time.monotonic
        self._holders: dict[str, set[str]] = {}
        self._owner: dict[str, str] = {}
        self._cooldown_until: dict[str, float] = {}
        self._lock = threading.RLock()

    # -- trạng thái ---------------------------------------------------------
    def holders(self, resource: str) -> tuple[str, ...]:
        """Các job đang giữ slot của tài nguyên này."""
        return tuple(sorted(self._holders.get(self.pool.group_of(resource), ())))

    def owner_of(self, job_id: str) -> str:
        """Worker nào đang giữ job này."""
        return self._owner.get(str(job_id), "")

    def _running_ids(self, resource: str) -> set[str]:
        """Id các job `running` của group (kể cả job của tiến trình này)."""
        if self.repository is None:
            return set()
        members = self.pool.members(resource)
        if not members:
            return set()
        placeholders = ", ".join("?" for _ in members)
        rows = _read(
            self.repository,
            f"""
            SELECT id FROM jobs
             WHERE status = 'running' AND resource IN ({placeholders})
            """,
            members,
        )
        return {str(row["id"]) for row in rows}

    def _used(self, resource: str, exclude_job: str = "") -> int:
        """Số slot đang dùng cho group của `resource`.

        Slot bị chiếm bởi job `running` trong DB **+** slot đã đặt trước cục bộ
        (job đã claim nhưng row chưa kịp ghi) ⇒ nhiều tiến trình cùng chạy vẫn
        không vượt trần (WAL + claim nguyên tử, P-7).
        """
        group = self.pool.group_of(resource)
        local = self._holders.get(group, set())
        running = self._running_ids(resource)
        used = 0
        for job_id in running:
            if job_id == exclude_job:
                continue
            used += 1
        for job_id in local:
            if job_id == exclude_job or job_id in running:
                continue
            used += 1
        return used

    def can_acquire(self, resource: str, *, exclude_job: str = "") -> bool:
        """Còn slot trống cho tài nguyên này không (kể cả cooldown)?"""
        if not self.pool.knows(resource):
            return True
        group = self.pool.group_of(resource)
        with self._lock:
            if self.clock() < self._cooldown_until.get(group, 0.0):
                return False
            return self._used(resource, exclude_job) < self.pool.capacity(resource)

    def acquire(self, resource: str, holder: str, job_id: str = "") -> bool:
        """Giữ một slot cho `holder`; False nếu đã đầy.

        `job_id` là job mà slot này dành cho — nó được loại khỏi số job `running`
        để không tính hai lần khi vừa claim xong.
        """
        if not self.pool.knows(resource):
            return True
        with self._lock:
            if not self.can_acquire(resource, exclude_job=job_id):
                return False
            key = job_id or holder
            self._holders.setdefault(self.pool.group_of(resource), set()).add(key)
            self._owner[key] = holder
            return True

    def try_acquire(self, resource: str, holder: str) -> bool:
        """Tên gọi rõ nghĩa của :meth:`acquire` (thử giữ slot)."""
        return self.acquire(resource, holder)

    def release(self, resource: str, holder: str, job_id: str = "") -> None:
        """Trả slot về cho tài nguyên."""
        with self._lock:
            group = self.pool.group_of(resource)
            holders = self._holders.get(group)
            if holders:
                holders.discard(job_id or holder)
                if not holders:
                    self._holders.pop(group, None)
            if job_id:
                self._owner.pop(job_id, None)

    def apply_cooldown(self, resource: str) -> float:
        """Bắt đầu cooldown khai báo cho tài nguyên; trả về số giây nghỉ."""
        seconds = self.pool.cooldown_s(resource)
        if seconds <= 0:
            return 0.0
        with self._lock:
            group = self.pool.group_of(resource)
            self._cooldown_until[group] = max(self._cooldown_until.get(group, 0.0), self.clock() + seconds)
        return seconds

    def cooldown_remaining(self, resource: str) -> float:
        with self._lock:
            return max(0.0, self._cooldown_until.get(self.pool.group_of(resource), 0.0) - self.clock())

    def snapshot(self) -> dict[str, dict[str, Any]]:
        """Trạng thái từng tài nguyên (dùng cho CLI/Monitor)."""
        out: dict[str, dict[str, Any]] = {}
        for name in sorted(self.pool.resources):
            out[name] = {
                "group": self.pool.group_of(name),
                "capacity": self.pool.capacity(name),
                "holders": [
                    {"job_id": job_id, "worker_id": self.owner_of(job_id)}
                    for job_id in self.holders(name)
                ],
                "cooldown_remaining_s": round(self.cooldown_remaining(name), 3),
                "batch_size": self.pool.batch_size(name),
                "reason": self.pool.reason(name),
            }
        return out


# ── Scheduler ─────────────────────────────────────────────────────────────────


@dataclass
class SchedulerDecision:
    """Kết quả một lần :meth:`Scheduler.tick` — claim được hay không."""

    job: dict[str, Any] | None = None
    reason: str = ""

    def __bool__(self) -> bool:
        return self.job is not None


class Scheduler:
    """Bộ não hàng đợi: plan → claim theo lease → semaphore tài nguyên.

    * :meth:`plan` xác định stage kế tiếp đủ điều kiện của một episode và tạo
      job `queued` (không tạo trùng — `dedupe_key`).
    * :meth:`tick` claim job sẵn sàng **chỉ** khi tài nguyên của nó đang rảnh.
    * Kill switch được kiểm tra **trước mỗi job** ⇒ dừng trong ≤1 job.
    * Budget theo tập: vượt trần ⇒ episode `blocked` + lý do cụ thể, **không**
      tự nới trần.
    """

    def __init__(
        self,
        repository: "StudioRepository",
        config: StudioConfig | None = None,
        *,
        gate: ResourceGate | None = None,
        clock: Callable[[], float] | None = None,
    ) -> None:
        self.repository = repository
        self.config = config or load_config()
        self.pool = ResourcePool(self.config.resources)
        self.gate = gate or ResourceGate(self.pool, repository=repository, clock=clock)
        self._units: dict[tuple[str, str], int] = {}
        self._yielded: set[tuple[str, str]] = set()
        self._holder: dict[str, str] = {}
        self._spend: dict[str, dict[str, float]] = {}
        self._spend_loaded: set[str] = set()
        self._caps_cache: dict[str, dict[str, float]] = {}
        self._blocked: dict[str, str] = {}
        self._kill_reason: str = ""
        self._lock = threading.RLock()

    # ── Kill switch ────────────────────────────────────────────────────────
    def kill(self, reason: str = "dừng thủ công") -> None:
        """Bật kill switch: scheduler dừng trước job kế tiếp (≤1 job).

        Trạng thái được ghi vào DB (`control_flags`) để **mọi process** thấy —
        UI bấm "dừng" thì worker ở process khác cũng phải dừng, không chỉ
        scheduler của process này.
        """
        self._kill_reason = str(reason or "dừng thủ công")
        setter = getattr(self.repository, "set_kill_switch", None)
        if setter is not None:
            setter(True, self._kill_reason)

    def clear_kill(self) -> None:
        """Tắt kill switch (chỉ khi PO bấm chạy lại)."""
        self._kill_reason = ""
        setter = getattr(self.repository, "set_kill_switch", None)
        if setter is not None:
            setter(False)

    @property
    def kill_reason(self) -> str:
        return self._kill_reason

    def is_killed(self, project_id: str | None = None) -> bool:
        """Kill switch đang bật?

        * toàn cục trong DB (`control_flags`) — thấy được từ mọi process;
        * toàn cục trong bộ nhớ: :meth:`kill`;
        * biến môi trường ``NIGHTMARE_KILL_SWITCH``;
        * theo project: ``project_strategy.kill_switch`` của project đó.
        """
        if self._kill_reason:
            return True
        if os.environ.get(KILL_SWITCH_ENV, "").strip().lower() in _TRUTHY:
            return True
        getter = getattr(self.repository, "get_kill_switch", None)
        if getter is not None and getter().get("active"):
            return True
        if project_id is None:
            return False
        return self._project_killed(project_id)

    def _project_killed(self, project_id: str) -> bool:
        strategy = self.repository.get_strategy(project_id) or {}
        flags = strategy.get("strategy") or {}
        return any(flags.get(key) for key in ("kill_switch", "kill", "paused"))

    # ── Budget theo tập ───────────────────────────────────────────────────
    def _caps(self, episode_id: str) -> dict[str, float]:
        """Trần ngân sách của tập: `project_strategy` đè lên `config/strategic.yaml`."""
        key = str(episode_id)
        if key in self._caps_cache:
            return dict(self._caps_cache[key])
        caps: dict[str, float] = {}
        for cap_key, value in dict(self.config.strategic.raw.get("budget_caps") or {}).items():
            try:
                caps[str(cap_key)] = float(value)
            except (TypeError, ValueError):
                continue
        episode = self.repository.get_episode(key) or {}
        project_id = str(episode.get("project_id") or "")
        if project_id:
            strategy = self.repository.get_strategy(project_id) or {}
            for cap_key, value in (strategy.get("strategy") or {}).get("budget_caps", {}).items():
                try:
                    caps[str(cap_key)] = float(value)
                except (TypeError, ValueError):
                    continue
        self._caps_cache[key] = dict(caps)
        return dict(caps)

    def spend(self, episode_id: str) -> dict[str, float]:
        """Chi phí đã dùng của một tập, **tách theo đơn vị** (credit / image_quota)."""
        key = str(episode_id)
        if key not in self._spend_loaded:
            self._spend_loaded.add(key)
            seeded: dict[str, float] = {}
            for job in self.repository.list_jobs(key):
                cost = (job.get("result") or {}).get("cost") or {}
                for unit, amount in dict(cost).items():
                    try:
                        seeded[str(unit)] = seeded.get(str(unit), 0.0) + float(amount)
                    except (TypeError, ValueError):
                        continue
            self._spend[key] = seeded
        return dict(self._spend.get(key, {}))

    def account(
        self,
        job: Mapping[str, Any],
        duration_seconds: float = 0.0,
        *,
        result: Mapping[str, Any] | None = None,
    ) -> dict[str, float]:
        """Ghi nhận chi phí của một job vào sổ của tập; vượt trần ⇒ `blocked`.

        Đơn vị chi phí lấy từ `cost` trong `config/providers.yaml`
        (Mode A: `credit` theo giây · Mode B: `image_quota` theo ảnh) — mỗi đơn vị
        so với **trần cùng tên**, không gộp chung một con số (I-06).
        """
        episode_id = str(job.get("episode_id") or "")
        if not episode_id:
            return {}
        cost = self._cost_of(job, duration_seconds, result)
        if not cost:
            return dict(self.spend(episode_id))
        spend = self.spend(episode_id)
        for unit, amount in cost.items():
            spend[unit] = spend.get(unit, 0.0) + float(amount)
        self._spend[episode_id] = spend
        self._persist_cost(job, cost)
        reason = self._cap_violation(episode_id, spend)
        if reason:
            self._mark_blocked(episode_id, reason)
        return dict(spend)

    def _cost_of(
        self,
        job: Mapping[str, Any],
        duration_seconds: float,
        result: Mapping[str, Any] | None,
    ) -> dict[str, float]:
        if result:
            declared = result.get("cost") or {}
            if isinstance(declared, Mapping):
                out: dict[str, float] = {}
                for unit, amount in declared.items():
                    try:
                        out[str(unit)] = float(amount)
                    except (TypeError, ValueError):
                        continue
                if out:
                    return out
        resource = str(job.get("resource") or "")
        capability = _RESOURCE_CAPABILITY.get(resource)
        if not capability:
            return {}
        route = self.config.capabilities.get(capability)
        if route is None:
            return {}
        provider = self.config.provider(route.primary)
        cost_spec = dict(provider.cost or {})
        unit = str(cost_spec.get("unit") or "")
        if not unit:
            return {}
        per = str(cost_spec.get("per") or "second").lower()
        if per in {"second", "seconds", "s"}:
            return {unit: float(duration_seconds)}
        return {unit: 1.0}

    def _persist_cost(self, job: Mapping[str, Any], cost: Mapping[str, float]) -> None:
        """Ghi chi phí vào `jobs.result_json` ⇒ sổ của tập sống sót qua restart."""
        job_id = str(job.get("id") or "")
        if not job_id or not cost:
            return
        stored = self.repository.get_job(job_id)
        if not stored:
            return
        result = dict(stored.get("result") or {})
        merged = {**dict(result.get("cost") or {}), **{str(k): float(v) for k, v in cost.items()}}
        result["cost"] = merged
        _write(
            self.repository,
            "UPDATE jobs SET result_json = ? WHERE id = ?",
            (json.dumps(result, ensure_ascii=False), job_id),
        )

    def _cap_violation(self, episode_id: str, spend: Mapping[str, float]) -> str:
        caps = self._caps(episode_id)
        for unit, limit in caps.items():
            used = float(spend.get(unit, 0.0))
            if used > float(limit):
                return (
                    f"Budget cap exceeded: {unit} {used:.2f} > cap {float(limit):.2f}. "
                    f"Tập bị chặn; trần không được tự nới (D-45/D-66)."
                )
        return ""

    def _mark_blocked(self, episode_id: str, reason: str) -> None:
        """Đánh dấu episode `blocked` + ghi lý do (không tự nới trần)."""
        if not reason:
            return
        with self._lock:
            self._blocked[episode_id] = reason
        _write(
            self.repository,
            "UPDATE episodes SET status = 'blocked', updated_at = ? WHERE id = ?",
            (_now_iso(), episode_id),
        )
        self.repository.add_activity(episode_id, "blocked", reason)

    def _blocked_reason(self, episode_id: str) -> str:
        with self._lock:
            if episode_id in self._blocked:
                return self._blocked[episode_id]
        for event in self.repository.list_activity(episode_id):
            if str(event.get("level")) == "blocked":
                reason = str(event.get("message") or "")
                with self._lock:
                    self._blocked[episode_id] = reason
                return reason
        return ""

    def episode_state(self, episode_id: str) -> dict[str, Any]:
        """Trạng thái ngân sách + chặn của một tập."""
        episode = self.repository.get_episode(episode_id) or {}
        reason = self._blocked_reason(str(episode_id))
        return {
            "episode_id": str(episode_id),
            "status": str(episode.get("status") or ""),
            "blocked": bool(reason) or str(episode.get("status")) == "blocked",
            "blocked_reason": reason,
            "spend": self.spend(episode_id),
            "caps": self._caps(episode_id),
        }

    # ── Plan ───────────────────────────────────────────────────────────────
    def plan(self, episode: Mapping[str, Any] | None) -> list[dict[str, Any]]:
        """Tạo job `queued` cho stage kế tiếp của một episode (không tạo trùng).

        Một stage chỉ được xếp lại khi nó **chưa xong**: không có job đang mở
        (queued/running) và job gần nhất của nó không phải `completed` — hoặc
        episode đã quay lại trước status mà stage đó sinh ra (sửa lại kịch bản).
        """
        if not episode:
            return []
        episode_id = str(episode.get("id") or "")
        status = str(episode.get("status") or "")
        if not episode_id or status in TERMINAL_STATUSES:
            return []
        if self.episode_state(episode_id)["blocked"]:
            return []
        planned: list[dict[str, Any]] = []
        mode = str(episode.get("production_mode") or "flow")
        for kind in ready_stages(episode):
            resource = stage_resource(kind, production_mode=mode)
            if not resource:
                continue
            existing = self._find_open_job(episode_id, kind)
            if existing is not None:
                planned.append(existing)
                continue
            if self._stage_already_done(episode_id, kind, status):
                continue
            planned.append(self._enqueue(episode_id, kind, resource))
        return planned

    def _enqueue(self, episode_id: str, kind: str, resource: str) -> dict[str, Any]:
        """Xếp một job cho stage, kèm số thứ tự lô (batch) để giữ công bằng."""
        attempt = self._completed_count(episode_id, kind)
        params = self._batch_params(kind, resource, attempt)
        return enqueue_job(
            self.repository,
            episode_id,
            kind,
            resource=resource,
            priority=self._priority_for(episode_id, resource),
            dedupe_key=job_dedupe_key(episode_id, kind, attempt),
            params=params or None,
        )

    def _batch_params(self, kind: str, resource: str, attempt: int) -> dict[str, Any]:
        """Tham số lô của một stage.

        `flow.render` có `batch_size` ⇒ một job chỉ render tối đa N clip, xong
        thì **nhả** tài nguyên cho tập khác (fairness, §5.4).
        """
        batch = self.pool.batch_size(resource)
        if not batch or kind != "video":
            return {}
        return {"batch_offset": int(attempt) * int(batch), "batch_size": int(batch)}

    def _completed_count(self, episode_id: str, kind: str) -> int:
        rows = _read(
            self.repository,
            "SELECT COUNT(*) AS n FROM jobs WHERE episode_id = ? AND kind = ? AND status = 'completed'",
            (episode_id, kind),
        )
        return int(rows[0]["n"]) if rows else 0

    def plan_all(self) -> list[dict[str, Any]]:
        """Plan cho mọi episode đang chạy."""
        planned: list[dict[str, Any]] = []
        for episode in self.repository.list_episodes():
            planned.extend(self.plan(episode))
        return planned

    def plan_batch(self, episode: Mapping[str, Any], kind: str) -> dict[str, Any] | None:
        """Xếp lô kế tiếp của một stage đã chạy (xoay vòng fairness).

        Lô mới của tập đã nhả tài nguyên được xếp **cuối hàng** (priority thấp)
        để tập khác vào trước.
        """
        episode_id = str((episode or {}).get("id") or "")
        if not episode_id:
            return None
        mode = str((episode or {}).get("production_mode") or "flow")
        resource = stage_resource(kind, production_mode=mode)
        if not resource:
            return None
        return self._enqueue(episode_id, kind, resource)

    def _find_open_job(self, episode_id: str, kind: str) -> dict[str, Any] | None:
        rows = _read(
            self.repository,
            """
            SELECT * FROM jobs
             WHERE episode_id = ? AND kind = ? AND status IN ('queued', 'running')
             ORDER BY created_at DESC LIMIT 1
            """,
            (episode_id, kind),
        )
        return rows[0] if rows else None

    def _stage_already_done(self, episode_id: str, kind: str, status: str) -> bool:
        """Stage này đã xong chưa (job completed và episode đã đi qua nó)?"""
        rows = _read(
            self.repository,
            """
            SELECT status FROM jobs
             WHERE episode_id = ? AND kind = ?
             ORDER BY created_at DESC LIMIT 1
            """,
            (episode_id, kind),
        )
        if not rows:
            return False
        if str(rows[0].get("status")) != "completed":
            return False
        completion = STAGE_COMPLETION_STATUS.get(kind)
        if not completion:
            return True
        now_index = PIPELINE_ORDER.get(status, -1)
        done_index = PIPELINE_ORDER.get(completion, 99)
        return now_index >= done_index

    # ── Tick ───────────────────────────────────────────────────────────────
    def _candidates(self, resource: str = "") -> list[dict[str, Any]]:
        query = """
            SELECT j.*, e.project_id AS project_id, e.status AS episode_status
              FROM jobs j JOIN episodes e ON e.id = j.episode_id
             WHERE j.status = 'queued'
        """
        params: list[Any] = []
        if resource:
            query += " AND j.resource = ?"
            params.append(resource)
        query += " ORDER BY j.priority DESC, j.created_at ASC, j.id ASC"
        return _read(self.repository, query, params)

    def _can_run(self, candidate: Mapping[str, Any]) -> bool:
        if str(candidate.get("episode_status") or "") == "blocked":
            return False
        project_id = str(candidate.get("project_id") or "")
        if project_id and self._project_killed(project_id):
            return False
        episode_id = str(candidate.get("episode_id") or "")
        if episode_id and self.episode_state(episode_id)["blocked"]:
            return False
        resource = str(candidate.get("resource") or "")
        if resource:
            holder = self.holder_of(resource)
            if holder and holder != episode_id:
                # Tài nguyên đang bị một tập khác giữ ⇒ tập này chờ (fairness).
                return False
            if not self.gate.can_acquire(resource, exclude_job=str(candidate.get("id") or "")):
                return False
        return True

    def tick(self, worker_id: str, resource: str = "") -> dict[str, Any] | None:
        """Claim một job sẵn sàng (theo lease) **chỉ** khi tài nguyên rảnh.

        Trả `None` khi không có job nào chạy được lúc này. `resource` là bộ lọc
        tuỳ chọn: chỉ claim job cần đúng tài nguyên đó.
        """
        self.repository.reclaim_expired_job_leases(max_attempts=3)
        if self.is_killed():
            return None
        for candidate in self._candidates(resource):
            if not self._can_run(candidate):
                continue
            job_resource = str(candidate.get("resource") or "")
            claimed = self._claim_job(str(candidate["id"]), worker_id)
            if claimed is None:
                continue
            if not self.gate.acquire(job_resource, worker_id, str(claimed["id"])):
                self._release_claim(str(claimed["id"]))
                continue
            self._on_claim(claimed)
            return claimed
        return None

    #: `run_once` là tên gọi song song của `tick` (một vòng = một lần claim).
    def run_once(self, worker_id: str, resource: str = "") -> dict[str, Any] | None:
        return self.tick(worker_id, resource)

    def _claim_job(
        self,
        job_id: str,
        worker_id: str,
        lease_seconds: int = DEFAULT_LEASE_SECONDS,
    ) -> dict[str, Any] | None:
        """Claim nguyên tử một job cụ thể (UPDATE ... WHERE status='queued')."""
        now = datetime.now(timezone.utc)
        now_iso = now.isoformat(timespec="seconds")
        lease_until = (now + timedelta(seconds=int(lease_seconds))).isoformat(timespec="seconds")
        changed = _write(
            self.repository,
            """
            UPDATE jobs
               SET status = 'running', claimed_by = ?, lease_until = ?,
                   attempts = attempts + 1,
                   started_at = COALESCE(started_at, ?)
             WHERE id = ? AND status = 'queued'
            """,
            (worker_id, lease_until, now_iso, job_id),
        )
        if changed != 1:
            return None
        return self.repository.get_job(job_id)

    def _release_claim(self, job_id: str) -> None:
        _write(
            self.repository,
            """
            UPDATE jobs SET status = 'queued', claimed_by = NULL, lease_until = NULL
             WHERE id = ? AND status = 'running'
            """,
            (job_id,),
        )

    def release(self, worker_id: str, job: Mapping[str, Any]) -> float:
        """Giải lease + trả slot tài nguyên + bắt đầu cooldown khai báo."""
        job_id = str(job.get("id") or "")
        if job_id:
            _write(
                self.repository,
                """
                UPDATE jobs SET lease_until = NULL, claimed_by = NULL
                 WHERE id = ? AND status IN ('completed', 'failed', 'cancelled')
                """,
                (job_id,),
            )
        resource = str(job.get("resource") or "")
        self.gate.release(resource, worker_id, job_id)
        # Holder KHÔNG bị xoá ở đây: một tập giữ tài nguyên tới hết
        # `batch_size` đơn vị (fairness, §5.4). Holder tự được nhả khi hết batch
        # (`report_units`) hoặc khi tập không còn job nào trên tài nguyên đó.
        return self.gate.apply_cooldown(resource)

    def resource_available(self, resource: str) -> bool:
        """Tài nguyên này có đang rảnh không (stage khác không bị kẹt vì nó)?"""
        if not resource or not self.pool.knows(resource):
            return True
        return self.gate.can_acquire(resource)

    # ── Fairness (§5.4) ────────────────────────────────────────────────────
    def _priority_for(self, episode_id: str, resource: str) -> int:
        """Tập đã nhả tài nguyên ⇒ job mới xếp cuối hàng."""
        group = self.pool.group_of(resource)
        with self._lock:
            yielded = (group, str(episode_id)) in self._yielded
        return YIELD_PRIORITY if yielded else DEFAULT_PRIORITY

    def _on_claim(self, job: Mapping[str, Any]) -> None:
        """Job vừa được claim ⇒ tập đó lấy lại lượt của mình trên tài nguyên."""
        resource = str(job.get("resource") or "")
        if not resource:
            return
        group = self.pool.group_of(resource)
        episode_id = str(job.get("episode_id") or "")
        with self._lock:
            self._yielded.discard((group, episode_id))
            self._holder[group] = episode_id

    def report_units(self, job: Mapping[str, Any], units: int = 1) -> bool:
        """Ghi nhận số đơn vị (clip) một job đã dùng của tài nguyên.

        Khi tổng đơn vị của tập đạt `batch_size` ⇒ tập **nhả** tài nguyên và
        lô kế tiếp của nó được xếp cuối hàng (fairness, §5.4). Trả True nếu vừa
        nhả.
        """
        resource = str(job.get("resource") or "")
        episode_id = str(job.get("episode_id") or "")
        if not resource or not episode_id:
            return False
        group = self.pool.group_of(resource)
        key = (group, episode_id)
        batch = self.pool.batch_size(resource)
        with self._lock:
            total = self._units.get(key, 0) + max(1, int(units))
            self._units[key] = total
            if not batch or total < int(batch):
                return False
            self._units[key] = 0
            self._yielded.add(key)
            if self._holder.get(group) == episode_id:
                self._holder.pop(group, None)
        return True

    def holder_of(self, resource: str) -> str:
        """Tập đang giữ tài nguyên này ("" nếu không tập nào giữ).

        Tập giữ tài nguyên tới khi nó dùng hết `batch_size` đơn vị — đó là
        "một tập không giữ `flow.render` 900 clip liên tục" (§5.4).
        """
        group = self.pool.group_of(resource)
        with self._lock:
            holder = self._holder.get(group, "")
        if holder and not self._holder_has_open_job(holder, group):
            with self._lock:
                if self._holder.get(group) == holder:
                    self._holder.pop(group, None)
            return ""
        return holder

    def _holder_has_open_job(self, episode_id: str, group: str) -> bool:
        members = [name for name, gid in self.pool._groups.items() if gid == group]
        if not members:
            return False
        placeholders = ", ".join("?" for _ in members)
        rows = _read(
            self.repository,
            f"""
            SELECT COUNT(*) AS n FROM jobs
             WHERE episode_id = ? AND status IN ('queued', 'running')
               AND resource IN ({placeholders})
            """,
            (episode_id, *members),
        )
        return bool(rows and int(rows[0]["n"]))

    def yielded(self, episode_id: str, resource: str) -> bool:
        """Tập này có đang phải nhả tài nguyên không (đã đủ `batch_size`)?"""
        with self._lock:
            return (self.pool.group_of(resource), str(episode_id)) in self._yielded

    # ── Báo cáo ────────────────────────────────────────────────────────────
    def status(self) -> dict[str, Any]:
        """Ảnh chụp trạng thái hàng đợi + tài nguyên (cho CLI/Monitor)."""
        rows = _read(self.repository, "SELECT status, COUNT(*) AS n FROM jobs GROUP BY status")
        counts = {str(row["status"]): int(row["n"]) for row in rows}
        return {
            "queued": counts.get("queued", 0),
            "running": counts.get("running", 0),
            "completed": counts.get("completed", 0),
            "failed": counts.get("failed", 0),
            "blocked": counts.get("blocked", 0),
            "killed": self.is_killed(),
            "kill_reason": self.kill_reason,
            "resources": self.gate.snapshot(),
        }
