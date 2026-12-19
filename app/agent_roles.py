"""Multi-agent task queue and role enforcement layer (D-87…D-92).

Six roles, one context each, hand-off only through the ``agent_tasks`` table:

    Orchestrator -> Narrator -> Director -> Artist -> (render) -> QC -> Publisher

Three immutable boundaries (D-88):

1. Only ``orchestrator`` may change the strategy.
2. Only ``qc`` may decide creative pass/fail.
3. No role hands work to another role directly (D-91) — the task table is the
   only dispatch channel.

The 30% re-render ratio is a baseline to compare against, never a gate
(D-66/D-67): nothing in this module blocks on it.
"""

from __future__ import annotations

import json
import sqlite3
import uuid
from contextlib import contextmanager
from datetime import datetime, timezone
from enum import Enum
from typing import Any, Iterator


def utc_now() -> str:
    """UTC ISO-8601 timestamp with second precision (same style as ``app.repository``).

    Deliberately local: ``app.repository`` will import this module for the
    mixin, so importing ``app.repository`` back here would be a circular import.
    """
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


class AgentRole(str, Enum):
    """The eight agent roles. Single source of truth for role names."""

    ORCHESTRATOR = "orchestrator"
    NARRATOR = "narrator"
    DIRECTOR = "director"
    ACTING_DIRECTOR = "acting_director"
    ARTIST = "artist"
    QC = "qc"
    CHANNEL_MANAGER = "channel_manager"
    PUBLISHER = "publisher"


ROLE_ORDER: tuple[str, ...] = (
    AgentRole.ORCHESTRATOR.value,
    AgentRole.NARRATOR.value,
    AgentRole.DIRECTOR.value,
    AgentRole.ACTING_DIRECTOR.value,
    AgentRole.ARTIST.value,
    AgentRole.QC.value,
    AgentRole.CHANNEL_MANAGER.value,
    AgentRole.PUBLISHER.value,
)

#: Roles a failed QC verdict may route back to (D-90, D-124, qc.md §4.5).
QC_ROUTE_ROLES: tuple[str, ...] = (
    AgentRole.NARRATOR.value,
    AgentRole.DIRECTOR.value,
    AgentRole.ACTING_DIRECTOR.value,
    AgentRole.ARTIST.value,
)

#: Status values accepted by ``submit_task``; a completed task is stored as
#: ``submitted`` in ``agent_tasks.status``.
_SUBMIT_STATUSES: tuple[str, ...] = ("completed", "failed")
_EVIDENCE_STRENGTHS: tuple[str, ...] = ("weak", "medium", "strong")
_VERDICTS: tuple[str, ...] = ("pass", "fail")


def _role_names() -> str:
    return ", ".join(ROLE_ORDER)


def validate_role(role: str) -> str:
    """Return the canonical role name or raise ``ValueError`` listing valid roles."""
    try:
        return AgentRole(role).value
    except ValueError as exc:
        raise ValueError(f"Unknown role: {role!r}. Valid roles: {_role_names()}") from exc


def require_role(actual: str, allowed: tuple[str, ...] | set[str]) -> None:
    """Raise ``PermissionError`` unless ``actual`` is one of ``allowed``.

    An unknown role name is a programming error and raises ``ValueError``;
    a known role that is not allowed raises ``PermissionError``.
    """
    allowed_roles = tuple(allowed)
    canonical = validate_role(actual)
    if canonical in allowed_roles:
        return
    raise PermissionError(
        f"Role {canonical!r} is not allowed to perform this action. "
        f"Allowed roles: {', '.join(allowed_roles)}"
    )


def next_role(role: str) -> str | None:
    """Next role in the fixed chain, or ``None`` after ``publisher``."""
    canonical = validate_role(role)
    index = ROLE_ORDER.index(canonical)
    if index + 1 >= len(ROLE_ORDER):
        return None
    return ROLE_ORDER[index + 1]


def _allowed_successor(parent_role: str, child_role: str) -> bool:
    """Whether ``child_role`` may directly follow ``parent_role`` in the chain."""
    successor = next_role(parent_role)
    if successor == child_role:
        return True
    # A failed QC verdict routes back to the role that owns the mistake, never
    # to the orchestrator (D-90).
    if parent_role == AgentRole.QC.value and child_role in QC_ROUTE_ROLES:
        return True
    # Channel Manager can bounce rejected thumbnails back to artist, and Publisher
    # hands off to Channel Manager for 12h/24h/48h post-publish checkpoints (D-125).
    if parent_role == AgentRole.CHANNEL_MANAGER.value and child_role == AgentRole.ARTIST.value:
        return True
    if parent_role == AgentRole.PUBLISHER.value and child_role == AgentRole.CHANNEL_MANAGER.value:
        return True
    return False


def _dumps(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False)


def _loads(value: str | None, fallback: Any) -> Any:
    if not value:
        return fallback
    try:
        return json.loads(value)
    except json.JSONDecodeError:
        return fallback


class AgentTaskMixin:
    """Task queue, decision log, QC verdicts, strategy and metrics persistence.

    Mix into :class:`app.repository.StudioRepository` and call
    :meth:`migrate_agent_tables` inside ``_migrate``:

        class StudioRepository(AgentTaskMixin):
            def _migrate(self) -> None:
                with self._connection() as conn:
                    conn.executescript("... existing schema ...")
                    self.migrate_agent_tables(conn)
    """

    @contextmanager
    def _connection(self) -> Iterator[sqlite3.Connection]:
        """Provide the database connection.

        Delegates to the host repository's ``_connection`` (e.g.
        :class:`app.repository.StudioRepository`) through the MRO, so the mixin
        can be listed before or after the repository base class. Fails loudly
        when the wiring is missing.
        """
        provider = getattr(super(), "_connection", None)
        if provider is None:
            raise NotImplementedError(
                "AgentTaskMixin requires a repository that provides _connection()"
            )
        with provider() as conn:
            yield conn

    # ------------------------------------------------------------------ schema

    def migrate_agent_tables(self, conn: sqlite3.Connection) -> None:
        """Create the agent tables if they do not exist yet."""
        conn.executescript(
            """
            CREATE TABLE IF NOT EXISTS agent_tasks (
                id TEXT PRIMARY KEY,
                role TEXT NOT NULL,
                kind TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                payload_json TEXT NOT NULL DEFAULT '{}',
                result_json TEXT NOT NULL DEFAULT '{}',
                episode_id TEXT REFERENCES episodes(id) ON DELETE CASCADE,
                project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
                parent_task_id TEXT REFERENCES agent_tasks(id) ON DELETE SET NULL,
                claimed_by TEXT,
                claimed_at TEXT,
                submitted_at TEXT,
                error TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS agent_decisions (
                id TEXT PRIMARY KEY,
                decision_type TEXT NOT NULL,
                rationale TEXT NOT NULL,
                evidence_json TEXT NOT NULL DEFAULT '{}',
                evidence_strength TEXT NOT NULL DEFAULT 'weak',
                episode_id TEXT REFERENCES episodes(id) ON DELETE CASCADE,
                project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS quality_reports (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                overall REAL NOT NULL,
                verdict TEXT NOT NULL,
                scores_json TEXT NOT NULL DEFAULT '{}',
                failing_scenes_json TEXT NOT NULL DEFAULT '[]',
                evidence_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS project_strategy (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                strategy_json TEXT NOT NULL DEFAULT '{}',
                rationale TEXT NOT NULL DEFAULT '',
                evidence_json TEXT NOT NULL DEFAULT '{}',
                updated_at TEXT NOT NULL,
                created_at TEXT NOT NULL,
                UNIQUE(project_id)
            );
            CREATE TABLE IF NOT EXISTS video_metrics (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                platform TEXT NOT NULL DEFAULT 'youtube',
                video_id TEXT NOT NULL DEFAULT '',
                metrics_json TEXT NOT NULL DEFAULT '{}',
                captured_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS acting_directions (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                summary TEXT NOT NULL DEFAULT '',
                scenes_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(episode_id)
            );
            CREATE TABLE IF NOT EXISTS channel_packaging_reviews (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                verdict TEXT NOT NULL,
                score REAL NOT NULL DEFAULT 0.0,
                package_json TEXT NOT NULL DEFAULT '{}',
                violations_json TEXT NOT NULL DEFAULT '[]',
                warnings_json TEXT NOT NULL DEFAULT '[]',
                critique_notes TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(episode_id)
            );
            CREATE TABLE IF NOT EXISTS video_checkpoints (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                video_id TEXT NOT NULL DEFAULT '',
                checkpoint_hours INTEGER NOT NULL,
                metrics_json TEXT NOT NULL DEFAULT '{}',
                diagnosis_json TEXT NOT NULL DEFAULT '{}',
                captured_at TEXT NOT NULL,
                UNIQUE(episode_id, video_id, checkpoint_hours)
            );
            CREATE TABLE IF NOT EXISTS channel_learnings (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                category TEXT NOT NULL DEFAULT 'packaging',
                lesson TEXT NOT NULL,
                evidence_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            );
            """
        )

    # ------------------------------------------------------------------- tasks

    @staticmethod
    def _task_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["payload"] = _loads(item.pop("payload_json", None), {})
        item["result"] = _loads(item.pop("result_json", None), {})
        return item

    def create_task(
        self,
        role: str,
        kind: str,
        payload: dict[str, Any],
        *,
        episode_id: str | None = None,
        project_id: str | None = None,
        parent_task_id: str | None = None,
    ) -> dict[str, Any]:
        """Queue a task for one role.

        When ``parent_task_id`` is given the new role must directly follow the
        parent role in the fixed chain (a failed QC verdict may route back to
        narrator/director/artist).
        """
        canonical_role = validate_role(role)
        if not str(kind).strip():
            raise ValueError("Task kind must not be empty")
        if not isinstance(payload, dict):
            raise ValueError("Task payload must be a dict")

        now = utc_now()
        task_id = str(uuid.uuid4())
        with self._connection() as conn:
            if parent_task_id:
                parent = conn.execute(
                    "SELECT role FROM agent_tasks WHERE id = ?", (parent_task_id,)
                ).fetchone()
                if parent is None:
                    raise ValueError(f"Parent task does not exist: {parent_task_id}")
                if not _allowed_successor(str(parent["role"]), canonical_role):
                    raise ValueError(
                        f"Role chain violation: a {canonical_role} task cannot directly follow "
                        f"a {parent['role']} task. The chain is "
                        f"{' -> '.join(ROLE_ORDER)}; a failed QC verdict may route back to "
                        f"{', '.join(QC_ROUTE_ROLES)}."
                    )
            conn.execute(
                """INSERT INTO agent_tasks(
                       id, role, kind, status, payload_json, result_json, episode_id,
                       project_id, parent_task_id, error, created_at, updated_at
                   ) VALUES (?, ?, ?, 'pending', ?, '{}', ?, ?, ?, '', ?, ?)""",
                (
                    task_id,
                    canonical_role,
                    str(kind).strip(),
                    _dumps(payload),
                    episode_id,
                    project_id,
                    parent_task_id,
                    now,
                    now,
                ),
            )
        return self.get_task(task_id)  # type: ignore[return-value]

    def list_pending_tasks(self, role: str | None = None, *, limit: int = 50) -> list[dict[str, Any]]:
        """List tasks waiting to be claimed, optionally filtered by role."""
        query = "SELECT * FROM agent_tasks WHERE status = 'pending'"
        params: list[Any] = []
        if role is not None:
            query += " AND role = ?"
            params.append(validate_role(role))
        query += " ORDER BY created_at ASC, rowid ASC LIMIT ?"
        params.append(int(limit))
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        return [self._task_row(row) for row in rows]  # type: ignore[misc]

    def get_task(self, task_id: str) -> dict[str, Any] | None:
        """Return one task, or ``None`` when it does not exist."""
        with self._connection() as conn:
            row = conn.execute("SELECT * FROM agent_tasks WHERE id = ?", (task_id,)).fetchone()
        return self._task_row(row)

    def claim_task(self, task_id: str, role: str) -> dict[str, Any]:
        """Claim a pending task. Only the role that owns the task may claim it."""
        canonical_role = validate_role(role)
        with self._connection() as conn:
            row = conn.execute("SELECT * FROM agent_tasks WHERE id = ?", (task_id,)).fetchone()
            if row is None:
                raise ValueError(f"Task does not exist: {task_id}")
            task = dict(row)
            if str(task["role"]) != canonical_role:
                raise ValueError(
                    f"Task {task_id} belongs to role {task['role']!r}: tasks are claimed by "
                    f"their own role, not by {canonical_role!r}"
                )
            if task["status"] != "pending":
                raise ValueError(
                    f"Task {task_id} is already {task['status']} and cannot be claimed again"
                )
            now = utc_now()
            conn.execute(
                """UPDATE agent_tasks
                   SET status = 'claimed', claimed_by = ?, claimed_at = ?, updated_at = ?
                   WHERE id = ?""",
                (canonical_role, now, now, task_id),
            )
        return self.get_task(task_id)  # type: ignore[return-value]

    def submit_task(
        self,
        task_id: str,
        role: str,
        result: dict[str, Any],
        *,
        status: str = "completed",
    ) -> dict[str, Any]:
        """Submit the result of a claimed task.

        Submitting never creates a task for another role (D-91) — the only
        dispatch channel is the task table itself.
        """
        canonical_role = validate_role(role)
        if status not in _SUBMIT_STATUSES:
            raise ValueError(
                f"Invalid submission status: {status!r}. Valid values: {', '.join(_SUBMIT_STATUSES)}"
            )
        if not isinstance(result, dict):
            raise ValueError("Task result must be a dict")
        with self._connection() as conn:
            row = conn.execute("SELECT * FROM agent_tasks WHERE id = ?", (task_id,)).fetchone()
            if row is None:
                raise ValueError(f"Task does not exist: {task_id}")
            task = dict(row)
            if task["status"] != "claimed" or str(task["claimed_by"] or "") != canonical_role:
                raise ValueError(
                    f"Task {task_id} was not claimed by role {canonical_role!r} "
                    f"(status={task['status']!r}, claimed_by={task['claimed_by']!r})"
                )
            now = utc_now()
            error = str(result.get("error", "") or "") if status == "failed" else ""
            conn.execute(
                """UPDATE agent_tasks
                   SET status = ?, result_json = ?, error = ?, submitted_at = ?, updated_at = ?
                   WHERE id = ?""",
                ("failed" if status == "failed" else "submitted", _dumps(result), error, now, now, task_id),
            )
        return self.get_task(task_id)  # type: ignore[return-value]

    # --------------------------------------------------------------- decisions

    @staticmethod
    def _decision_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["evidence"] = _loads(item.pop("evidence_json", None), {})
        return item

    def save_decision(
        self,
        decision_type: str,
        rationale: str,
        evidence_json: dict[str, Any],
        evidence_strength: str,
        *,
        episode_id: str | None = None,
        project_id: str | None = None,
    ) -> dict[str, Any]:
        """Append one decision to the audit log (D-24, R-AGT-04)."""
        if not str(decision_type).strip():
            raise ValueError("Decision type must not be empty")
        if evidence_strength not in _EVIDENCE_STRENGTHS:
            raise ValueError(
                f"Invalid evidence strength: {evidence_strength!r}. "
                f"Valid values: {', '.join(_EVIDENCE_STRENGTHS)}"
            )
        if not isinstance(evidence_json, dict):
            raise ValueError("Decision evidence must be a dict")
        decision_id = str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                """INSERT INTO agent_decisions(
                       id, decision_type, rationale, evidence_json, evidence_strength,
                       episode_id, project_id, created_at
                   ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    decision_id,
                    str(decision_type).strip(),
                    str(rationale),
                    _dumps(evidence_json),
                    evidence_strength,
                    episode_id,
                    project_id,
                    utc_now(),
                ),
            )
            row = conn.execute(
                "SELECT * FROM agent_decisions WHERE id = ?", (decision_id,)
            ).fetchone()
        return self._decision_row(row)  # type: ignore[return-value]

    def list_decisions(
        self,
        *,
        episode_id: str | None = None,
        project_id: str | None = None,
        limit: int = 50,
    ) -> list[dict[str, Any]]:
        """List decisions newest first, optionally filtered by episode/project."""
        query = "SELECT * FROM agent_decisions"
        clauses: list[str] = []
        params: list[Any] = []
        if episode_id is not None:
            clauses.append("episode_id = ?")
            params.append(episode_id)
        if project_id is not None:
            clauses.append("project_id = ?")
            params.append(project_id)
        if clauses:
            query += " WHERE " + " AND ".join(clauses)
        query += " ORDER BY created_at DESC, rowid DESC LIMIT ?"
        params.append(int(limit))
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        return [self._decision_row(row) for row in rows]  # type: ignore[misc]

    # -------------------------------------------------------------- QC verdicts

    @staticmethod
    def _quality_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["scores"] = _loads(item.pop("scores_json", None), {})
        item["failing_scenes"] = _loads(item.pop("failing_scenes_json", None), [])
        item["evidence"] = _loads(item.pop("evidence_json", None), [])
        return item

    def save_qc_verdict(
        self,
        episode_id: str,
        verdict: dict[str, Any],
        *,
        role: str = "qc",
    ) -> dict[str, Any]:
        """Persist the creative pass/fail verdict. Only ``qc`` may decide."""
        require_role(role, {AgentRole.QC.value})
        if not isinstance(verdict, dict):
            raise ValueError("QC verdict must be a dict")
        decision = str(verdict.get("verdict", ""))
        if decision not in _VERDICTS:
            raise ValueError(
                f"Invalid QC verdict: {decision!r}. Valid values: {', '.join(_VERDICTS)}"
            )
        scores = verdict.get("scores", {})
        if not isinstance(scores, dict):
            raise ValueError("QC verdict scores must be a dict")
        failing_scenes = verdict.get("failing_scenes", [])
        if not isinstance(failing_scenes, list):
            raise ValueError("QC verdict failing_scenes must be a list")
        for scene in failing_scenes:
            if not isinstance(scene, dict):
                raise ValueError("Each failing scene must be a dict")
            route_to = scene.get("route_to")
            if route_to not in QC_ROUTE_ROLES:
                raise ValueError(
                    f"Invalid route_to: {route_to!r}. A failing scene must route back to one of "
                    f"{', '.join(QC_ROUTE_ROLES)} (never to the orchestrator)"
                )
        evidence = verdict.get("evidence", [])
        if not isinstance(evidence, list):
            raise ValueError("QC verdict evidence must be a list")
        try:
            overall = float(verdict.get("overall", 0.0))
        except (TypeError, ValueError) as exc:
            raise ValueError("QC verdict overall must be a number") from exc

        with self._connection() as conn:
            if conn.execute("SELECT id FROM episodes WHERE id = ?", (episode_id,)).fetchone() is None:
                raise ValueError(f"Episode does not exist: {episode_id}")
            now = utc_now()
            existing = conn.execute(
                "SELECT id, created_at FROM quality_reports WHERE episode_id = ?", (episode_id,)
            ).fetchone()
            if existing is None:
                report_id = str(uuid.uuid4())
                conn.execute(
                    """INSERT INTO quality_reports(
                           id, episode_id, overall, verdict, scores_json,
                           failing_scenes_json, evidence_json, created_at, updated_at
                       ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                    (
                        report_id,
                        episode_id,
                        overall,
                        decision,
                        _dumps(scores),
                        _dumps(failing_scenes),
                        _dumps(evidence),
                        now,
                        now,
                    ),
                )
            else:
                report_id = str(existing["id"])
                conn.execute(
                    """UPDATE quality_reports
                       SET overall = ?, verdict = ?, scores_json = ?, failing_scenes_json = ?,
                           evidence_json = ?, updated_at = ?
                       WHERE id = ?""",
                    (
                        overall,
                        decision,
                        _dumps(scores),
                        _dumps(failing_scenes),
                        _dumps(evidence),
                        now,
                        report_id,
                    ),
                )
            row = conn.execute(
                "SELECT * FROM quality_reports WHERE id = ?", (report_id,)
            ).fetchone()
        return self._quality_row(row)  # type: ignore[return-value]

    def get_qc_verdict(self, episode_id: str) -> dict[str, Any] | None:
        """Return the current creative verdict for an episode, or ``None``."""
        with self._connection() as conn:
            row = conn.execute(
                "SELECT * FROM quality_reports WHERE episode_id = ? ORDER BY updated_at DESC LIMIT 1",
                (episode_id,),
            ).fetchone()
        return self._quality_row(row)

    # ---------------------------------------------------------------- strategy

    @staticmethod
    def _strategy_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["strategy"] = _loads(item.pop("strategy_json", None), {})
        item["evidence"] = _loads(item.pop("evidence_json", None), {})
        return item

    def get_strategy(self, project_id: str) -> dict[str, Any] | None:
        """Read the current strategy of a project. Available to every role."""
        with self._connection() as conn:
            row = conn.execute(
                "SELECT * FROM project_strategy WHERE project_id = ?", (project_id,)
            ).fetchone()
        return self._strategy_row(row)

    def get_art_direction(self, project_id: str) -> dict[str, str]:
        """Phần art direction (prompt copy) mà project ghi đè — D-149.

        Rỗng nghĩa là project chưa khai báo ⇒ dùng mặc định phần mềm.
        """
        from .art_direction import art_direction_from_strategy

        strategy = self.get_strategy(project_id)
        if not strategy:
            return {}
        return art_direction_from_strategy(strategy.get("strategy") or {})

    def update_art_direction(
        self,
        project_id: str,
        art_direction: dict[str, Any],
        *,
        rationale: str = "",
        evidence_json: dict[str, Any] | None = None,
        role: str = "orchestrator",
    ) -> dict[str, Any]:
        """Ghi đè **riêng** phần art direction, giữ nguyên chiến lược khác.

        `update_strategy` thay thế toàn bộ `strategy_json` ⇒ không dùng được để
        sửa một phần. Hàm này gộp đúng khoá `art_direction` và ghi lại lịch sử
        vào `agent_decisions` (như `update_strategy`).
        """
        from .art_direction import merge_art_direction

        require_role(role, {AgentRole.ORCHESTRATOR.value})
        if not isinstance(art_direction, dict):
            raise ValueError("Art direction must be a dict")
        if not self.get_project(project_id):
            raise ValueError(f"Project does not exist: {project_id}")

        current = self.get_strategy(project_id) or {}
        merged = merge_art_direction(current.get("strategy") or {}, art_direction)
        return self.update_strategy(
            project_id,
            merged,
            rationale or f"Updated project art direction: {sorted(art_direction)}",
            evidence_json or {},
            role=role,
        )

    def update_strategy(
        self,
        project_id: str,
        strategy: dict[str, Any],
        rationale: str,
        evidence_json: dict[str, Any],
        *,
        role: str = "orchestrator",
    ) -> dict[str, Any]:
        """Replace the current strategy of a project. Only ``orchestrator`` may do this.

        The rationale/evidence history is kept in ``agent_decisions``.
        """
        require_role(role, {AgentRole.ORCHESTRATOR.value})
        if not isinstance(strategy, dict):
            raise ValueError("Strategy must be a dict")
        if not isinstance(evidence_json, dict):
            raise ValueError("Strategy evidence must be a dict")
        now = utc_now()
        with self._connection() as conn:
            if conn.execute("SELECT id FROM projects WHERE id = ?", (project_id,)).fetchone() is None:
                raise ValueError(f"Project does not exist: {project_id}")
            existing = conn.execute(
                "SELECT id, created_at FROM project_strategy WHERE project_id = ?", (project_id,)
            ).fetchone()
            if existing is None:
                strategy_id = str(uuid.uuid4())
                conn.execute(
                    """INSERT INTO project_strategy(
                           id, project_id, strategy_json, rationale, evidence_json,
                           updated_at, created_at
                       ) VALUES (?, ?, ?, ?, ?, ?, ?)""",
                    (
                        strategy_id,
                        project_id,
                        _dumps(strategy),
                        str(rationale),
                        _dumps(evidence_json),
                        now,
                        now,
                    ),
                )
            else:
                strategy_id = str(existing["id"])
                conn.execute(
                    """UPDATE project_strategy
                       SET strategy_json = ?, rationale = ?, evidence_json = ?, updated_at = ?
                       WHERE id = ?""",
                    (_dumps(strategy), str(rationale), _dumps(evidence_json), now, strategy_id),
                )
            conn.execute(
                """INSERT INTO agent_decisions(
                       id, decision_type, rationale, evidence_json, evidence_strength,
                       episode_id, project_id, created_at
                   ) VALUES (?, ?, ?, ?, ?, NULL, ?, ?)""",
                (
                    str(uuid.uuid4()),
                    "strategy_update",
                    str(rationale),
                    _dumps(evidence_json),
                    "medium",
                    project_id,
                    now,
                ),
            )
            row = conn.execute(
                "SELECT * FROM project_strategy WHERE id = ?", (strategy_id,)
            ).fetchone()
        return self._strategy_row(row)  # type: ignore[return-value]

    # ----------------------------------------------------------------- metrics

    @staticmethod
    def _metrics_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["metrics"] = _loads(item.pop("metrics_json", None), {})
        return item

    def record_video_metrics(self, episode_id: str, metrics: dict[str, Any]) -> dict[str, Any]:
        """Store published video metrics. Purely informational — never a gate (D-66)."""
        if not isinstance(metrics, dict):
            raise ValueError("Metrics must be a dict")
        platform = str(metrics.get("platform", "youtube") or "youtube")
        video_id = str(metrics.get("video_id", "") or "")
        metric_id = str(uuid.uuid4())
        with self._connection() as conn:
            if conn.execute("SELECT id FROM episodes WHERE id = ?", (episode_id,)).fetchone() is None:
                raise ValueError(f"Episode does not exist: {episode_id}")
            conn.execute(
                """INSERT INTO video_metrics(
                       id, episode_id, platform, video_id, metrics_json, captured_at
                   ) VALUES (?, ?, ?, ?, ?, ?)""",
                (metric_id, episode_id, platform, video_id, _dumps(metrics), utc_now()),
            )
            row = conn.execute(
                "SELECT * FROM video_metrics WHERE id = ?", (metric_id,)
            ).fetchone()
        return self._metrics_row(row)  # type: ignore[return-value]

    def list_video_metrics(
        self, *, episode_id: str | None = None, limit: int = 50
    ) -> list[dict[str, Any]]:
        """List stored video metrics newest first."""
        query = "SELECT * FROM video_metrics"
        params: list[Any] = []
        if episode_id is not None:
            query += " WHERE episode_id = ?"
            params.append(episode_id)
        query += " ORDER BY captured_at DESC, rowid DESC LIMIT ?"
        params.append(int(limit))
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        return [self._metrics_row(row) for row in rows]  # type: ignore[misc]

    # -------------------------------------------------------- acting_direction

    @staticmethod
    def _acting_direction_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["scenes"] = _loads(item.pop("scenes_json", None), [])
        item["scene_count"] = len(item["scenes"])
        return item

    def save_acting_direction(
        self,
        episode_id: str,
        scenes: list[dict[str, Any]],
        *,
        summary: str = "",
        role: str = AgentRole.ACTING_DIRECTOR.value,
    ) -> dict[str, Any]:
        """Validate and upsert per-scene acting & rig direction for an episode (D-124)."""
        from .acting_direction import validate_acting_plan

        require_role(role, (AgentRole.ACTING_DIRECTOR.value, AgentRole.ORCHESTRATOR.value))
        validated = validate_acting_plan(scenes)
        now = utc_now()
        with self._connection() as conn:
            if conn.execute("SELECT id FROM episodes WHERE id = ?", (episode_id,)).fetchone() is None:
                raise ValueError(f"Episode does not exist: {episode_id}")
            existing = conn.execute(
                "SELECT id FROM acting_directions WHERE episode_id = ?", (episode_id,)
            ).fetchone()
            if existing is None:
                record_id = str(uuid.uuid4())
                conn.execute(
                    """INSERT INTO acting_directions(
                           id, episode_id, summary, scenes_json, created_at, updated_at
                       ) VALUES (?, ?, ?, ?, ?, ?)""",
                    (record_id, episode_id, str(summary or ""), _dumps(validated), now, now),
                )
            else:
                record_id = str(existing["id"])
                conn.execute(
                    """UPDATE acting_directions
                       SET summary = ?, scenes_json = ?, updated_at = ?
                       WHERE id = ?""",
                    (str(summary or ""), _dumps(validated), now, record_id),
                )
            row = conn.execute(
                "SELECT * FROM acting_directions WHERE id = ?", (record_id,)
            ).fetchone()
        return self._acting_direction_row(row)  # type: ignore[return-value]

    def get_acting_direction(self, episode_id: str) -> dict[str, Any] | None:
        """Read stored per-scene acting & rig direction for an episode."""
        with self._connection() as conn:
            row = conn.execute(
                "SELECT * FROM acting_directions WHERE episode_id = ?", (episode_id,)
            ).fetchone()
        return self._acting_direction_row(row)

    # --------------------------------------------------------- channel_manager

    @staticmethod
    def _packaging_review_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["package"] = _loads(item.pop("package_json", None), {})
        item["violations"] = _loads(item.pop("violations_json", None), [])
        item["warnings"] = _loads(item.pop("warnings_json", None), [])
        return item

    def save_packaging_review(
        self,
        episode_id: str,
        package: dict[str, Any],
        *,
        role: str = AgentRole.CHANNEL_MANAGER.value,
    ) -> dict[str, Any]:
        """Adversarially validate & store pre-publish YouTube packaging review (D-125)."""
        from .channel_manager import validate_packaging_submission

        require_role(role, (AgentRole.CHANNEL_MANAGER.value, AgentRole.ORCHESTRATOR.value))
        evaluation = validate_packaging_submission(package)
        now = utc_now()
        with self._connection() as conn:
            if conn.execute("SELECT id FROM episodes WHERE id = ?", (episode_id,)).fetchone() is None:
                raise ValueError(f"Episode does not exist: {episode_id}")
            existing = conn.execute(
                "SELECT id FROM channel_packaging_reviews WHERE episode_id = ?", (episode_id,)
            ).fetchone()
            if existing is None:
                record_id = str(uuid.uuid4())
                conn.execute(
                    """INSERT INTO channel_packaging_reviews(
                           id, episode_id, verdict, score, package_json,
                           violations_json, warnings_json, critique_notes, created_at, updated_at
                       ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                    (
                        record_id, episode_id, evaluation["verdict"], float(evaluation["score"]),
                        _dumps(package), _dumps(evaluation["violations"]), _dumps(evaluation["warnings"]),
                        evaluation["critique_notes"], now, now,
                    ),
                )
            else:
                record_id = str(existing["id"])
                conn.execute(
                    """UPDATE channel_packaging_reviews
                       SET verdict = ?, score = ?, package_json = ?,
                           violations_json = ?, warnings_json = ?, critique_notes = ?, updated_at = ?
                       WHERE id = ?""",
                    (
                        evaluation["verdict"], float(evaluation["score"]),
                        _dumps(package), _dumps(evaluation["violations"]), _dumps(evaluation["warnings"]),
                        evaluation["critique_notes"], now, record_id,
                    ),
                )
            row = conn.execute(
                "SELECT * FROM channel_packaging_reviews WHERE id = ?", (record_id,)
            ).fetchone()
        return self._packaging_review_row(row)  # type: ignore[return-value]

    def get_packaging_review(self, episode_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            row = conn.execute(
                "SELECT * FROM channel_packaging_reviews WHERE episode_id = ?", (episode_id,)
            ).fetchone()
        return self._packaging_review_row(row)

    @staticmethod
    def _checkpoint_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["metrics"] = _loads(item.pop("metrics_json", None), {})
        item["diagnosis"] = _loads(item.pop("diagnosis_json", None), {})
        return item

    def record_video_checkpoint(
        self,
        episode_id: str,
        video_id: str,
        checkpoint_hours: int,
        metrics: dict[str, Any],
        *,
        role: str = AgentRole.CHANNEL_MANAGER.value,
    ) -> dict[str, Any]:
        """Store 12h/24h/48h YouTube performance metrics, run diagnosis, and log learning (D-125)."""
        from .channel_manager import diagnose_checkpoint

        require_role(role, (AgentRole.CHANNEL_MANAGER.value, AgentRole.ORCHESTRATOR.value))
        diagnosis = diagnose_checkpoint(int(checkpoint_hours), metrics)
        now = utc_now()
        with self._connection() as conn:
            ep_row = conn.execute(
                "SELECT id, project_id FROM episodes WHERE id = ?", (episode_id,)
            ).fetchone()
            if ep_row is None:
                raise ValueError(f"Episode does not exist: {episode_id}")
            project_id = str(ep_row["project_id"])
            existing = conn.execute(
                """SELECT id FROM video_checkpoints
                   WHERE episode_id = ? AND video_id = ? AND checkpoint_hours = ?""",
                (episode_id, str(video_id), int(checkpoint_hours)),
            ).fetchone()
            if existing is None:
                record_id = str(uuid.uuid4())
                conn.execute(
                    """INSERT INTO video_checkpoints(
                           id, episode_id, video_id, checkpoint_hours, metrics_json, diagnosis_json, captured_at
                       ) VALUES (?, ?, ?, ?, ?, ?, ?)""",
                    (record_id, episode_id, str(video_id), int(checkpoint_hours), _dumps(metrics), _dumps(diagnosis), now),
                )
            else:
                record_id = str(existing["id"])
                conn.execute(
                    """UPDATE video_checkpoints
                       SET metrics_json = ?, diagnosis_json = ?, captured_at = ?
                       WHERE id = ?""",
                    (_dumps(metrics), _dumps(diagnosis), now, record_id),
                )
            conn.execute(
                """INSERT INTO channel_learnings(
                       id, project_id, episode_id, category, lesson, evidence_json, created_at
                   ) VALUES (?, ?, ?, ?, ?, ?, ?)""",
                (
                    str(uuid.uuid4()),
                    project_id,
                    episode_id,
                    diagnosis["health"],
                    diagnosis["learning_summary"],
                    _dumps({"video_id": str(video_id), "checkpoint_hours": int(checkpoint_hours), "metrics": metrics}),
                    now,
                ),
            )
            row = conn.execute("SELECT * FROM video_checkpoints WHERE id = ?", (record_id,)).fetchone()
        return self._checkpoint_row(row)  # type: ignore[return-value]

    def list_video_checkpoints(self, episode_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT * FROM video_checkpoints WHERE episode_id = ? ORDER BY checkpoint_hours ASC",
                (episode_id,),
            ).fetchall()
        return [self._checkpoint_row(row) for row in rows]  # type: ignore[misc]

    def add_channel_learning(
        self,
        *,
        project_id: str,
        category: str,
        lesson: str,
        episode_id: str | None = None,
        evidence: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Persist one channel learning entry into ``channel_learnings``."""
        clean_lesson = str(lesson).strip()
        if not clean_lesson:
            raise ValueError("lesson must not be empty")
        clean_cat = str(category or "general").strip() or "general"
        record_id = str(uuid.uuid4())
        now = utc_now()
        with self._connection() as conn:
            resolved_ep_id = str(episode_id or "").strip()
            if not resolved_ep_id:
                latest_ep = conn.execute(
                    "SELECT id FROM episodes WHERE project_id = ? ORDER BY updated_at DESC LIMIT 1",
                    (str(project_id),),
                ).fetchone()
                if latest_ep is None:
                    raise ValueError(f"Project {project_id} has no episode to attach channel learning to")
                resolved_ep_id = str(latest_ep["id"])
            conn.execute(
                """INSERT INTO channel_learnings(
                       id, project_id, episode_id, category, lesson, evidence_json, created_at
                   ) VALUES (?, ?, ?, ?, ?, ?, ?)""",
                (record_id, str(project_id), resolved_ep_id, clean_cat, clean_lesson, _dumps(evidence or {}), now),
            )
            row = conn.execute("SELECT * FROM channel_learnings WHERE id = ?", (record_id,)).fetchone()
        item = dict(row)  # type: ignore[arg-type]
        item["evidence"] = _loads(item.pop("evidence_json", None), {})
        return item

    def list_channel_learnings(
        self, *, project_id: str | None = None, limit: int = 20
    ) -> list[dict[str, Any]]:
        query = "SELECT * FROM channel_learnings"
        params: list[Any] = []
        if project_id:
            query += " WHERE project_id = ?"
            params.append(project_id)
        query += " ORDER BY created_at DESC, rowid DESC LIMIT ?"
        params.append(int(limit))
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        out = []
        for row in rows:
            item = dict(row)
            item["evidence"] = _loads(item.pop("evidence_json", None), {})
            out.append(item)
        return out
