from __future__ import annotations

import json
import sqlite3
import uuid
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Iterator

from .agent_roles import AgentTaskMixin
from .character_memory import CharacterMemoryMixin
from .domain import EpisodeStatus, approved_status, can_transition, rejected_status, review_gate_status
from .mode_b_store import ModeBStoreMixin
from .repository_common import PRODUCTION_MODES, utc_now
from .story_library import StoryLibraryMixin


class StudioRepository(AgentTaskMixin, CharacterMemoryMixin, ModeBStoreMixin, StoryLibraryMixin):
    """SQLite persistence with explicit workflow and review records."""

    def __init__(self, database_path: str | Path):
        self.database_path = Path(database_path)
        self.database_path.parent.mkdir(parents=True, exist_ok=True)
        self._migrate()

    @contextmanager
    def _connection(self) -> Iterator[sqlite3.Connection]:
        connection = sqlite3.connect(self.database_path)
        connection.row_factory = sqlite3.Row
        connection.execute("PRAGMA foreign_keys = ON")
        # D-105: nhiều worker/process cùng mở DB => WAL + chờ khoá thay vì "database is locked".
        connection.execute("PRAGMA journal_mode = WAL")
        connection.execute("PRAGMA busy_timeout = 5000")
        try:
            yield connection
            connection.commit()
        finally:
            connection.close()

    def _migrate(self) -> None:
        with self._connection() as conn:
            conn.executescript(
                """
                CREATE TABLE IF NOT EXISTS projects (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    brand_bible TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS episodes (
                    id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                    title TEXT NOT NULL,
                    source_url TEXT NOT NULL DEFAULT '',
                    source_text TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL,
                    script_draft TEXT NOT NULL DEFAULT '',
                    script_final TEXT NOT NULL DEFAULT '',
                    storyboard_json TEXT NOT NULL DEFAULT '[]',
                    cost_total REAL NOT NULL DEFAULT 0,
                    output_path TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    starting_frame_count INTEGER NOT NULL DEFAULT 0,
                    production_mode TEXT NOT NULL DEFAULT 'flow',
                    blocked_reason TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE IF NOT EXISTS reviews (
                    id TEXT PRIMARY KEY,
                    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                    gate TEXT NOT NULL,
                    decision TEXT NOT NULL,
                    note TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS jobs (
                    id TEXT PRIMARY KEY,
                    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                    kind TEXT NOT NULL,
                    status TEXT NOT NULL,
                    progress INTEGER NOT NULL DEFAULT 0,
                    error TEXT NOT NULL DEFAULT '',
                    result_json TEXT NOT NULL DEFAULT '{}',
                    created_at TEXT NOT NULL,
                    started_at TEXT,
                    finished_at TEXT
                );
                CREATE TABLE IF NOT EXISTS job_events (
                    id TEXT PRIMARY KEY,
                    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                    level TEXT NOT NULL,
                    message TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS episode_events (
                    id TEXT PRIMARY KEY,
                    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                    level TEXT NOT NULL,
                    message TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS assets (
                    id TEXT PRIMARY KEY,
                    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                    kind TEXT NOT NULL,
                    scene_number INTEGER,
                    label TEXT NOT NULL,
                    path TEXT NOT NULL DEFAULT '',
                    prompt TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT 'pending',
                    metadata_json TEXT NOT NULL DEFAULT '{}',
                    created_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS providers (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    enabled INTEGER NOT NULL DEFAULT 0,
                    config_json TEXT NOT NULL DEFAULT '{}',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS starting_frames (
                    id TEXT PRIMARY KEY,
                    episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                    scene_number INTEGER NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'starting_frame',
                    path TEXT NOT NULL DEFAULT '',
                    prompt TEXT NOT NULL DEFAULT '',
                    provider TEXT NOT NULL DEFAULT '',
                    model TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT 'pending',
                    regeneration_count INTEGER NOT NULL DEFAULT 0,
                    approved_at TEXT,
                    approval_notes TEXT,
                    metadata_json TEXT NOT NULL DEFAULT '{}',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                """
            )
            self.migrate_character_tables(conn)
            self.migrate_agent_tables(conn)
            self.migrate_platform_tables(conn)
            self.migrate_mode_b_tables(conn)
            self.migrate_story_library_tables(conn)

    @staticmethod
    def _row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        return dict(row) if row else None

    def create_project(self, name: str, description: str, brand_bible: str = "") -> dict[str, Any]:
        now, project_id = utc_now(), str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                "INSERT INTO projects(id, name, description, brand_bible, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
                (project_id, name.strip(), description.strip(), brand_bible.strip(), now, now),
            )
        return self.get_project(project_id)  # type: ignore[return-value]

    def list_projects(self) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                """SELECT p.*, COUNT(e.id) AS episode_count
                   FROM projects p LEFT JOIN episodes e ON e.project_id = p.id
                   GROUP BY p.id ORDER BY p.updated_at DESC"""
            ).fetchall()
        return [dict(row) for row in rows]

    def get_project(self, project_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            return self._row(conn.execute("SELECT * FROM projects WHERE id = ?", (project_id,)).fetchone())

    def find_project_by_name(self, name: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            return self._row(
                conn.execute(
                    "SELECT * FROM projects WHERE name = ? ORDER BY created_at LIMIT 1", (name.strip(),)
                ).fetchone()
            )

    def update_project(self, project_id: str, **changes: str) -> dict[str, Any] | None:
        allowed = {
            key: value.strip()
            for key, value in changes.items()
            if key in {"name", "description", "brand_bible"} and value is not None
        }
        if not allowed:
            return self.get_project(project_id)
        columns = ", ".join(f"{key} = ?" for key in allowed)
        with self._connection() as conn:
            conn.execute(
                f"UPDATE projects SET {columns}, updated_at = ? WHERE id = ?",
                (*allowed.values(), utc_now(), project_id),
            )
        return self.get_project(project_id)

    def create_episode(
        self,
        project_id: str,
        title: str,
        source_url: str,
        source_text: str,
        *,
        production_mode: str = "flow",
        source_type: str = "legacy",
    ) -> dict[str, Any]:
        if source_type not in {"legacy", "manual"}:
            raise ValueError("Invalid source_type")
        if not self.get_project(project_id):
            raise ValueError("Project does not exist")
        mode = str(production_mode or "flow").strip().lower()
        if mode not in PRODUCTION_MODES:
            raise ValueError(f"Invalid production_mode: {production_mode!r}. Expected one of {PRODUCTION_MODES}")
        now, episode_id = utc_now(), str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                """INSERT INTO episodes(
                       id, project_id, title, source_url, source_text, status,
                       created_at, updated_at, starting_frame_count, production_mode, blocked_reason, source_type
                   ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    episode_id,
                    project_id,
                    title.strip(),
                    source_url.strip(),
                    source_text.strip(),
                    EpisodeStatus.DISCOVERED.value,
                    now,
                    now,
                    0,
                    mode,
                    "",
                    source_type,
                ),
            )
        return self.get_episode(episode_id)  # type: ignore[return-value]

    def list_episodes(self, project_id: str | None = None) -> list[dict[str, Any]]:
        query, params = "SELECT * FROM episodes", []
        if project_id:
            query += " WHERE project_id = ?"
            params.append(project_id)
        query += " ORDER BY updated_at DESC"
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        return [self._episode_row(row) for row in rows]

    def source_urls(self) -> set[str]:
        with self._connection() as conn:
            rows = conn.execute("SELECT source_url FROM episodes WHERE source_url <> ''").fetchall()
        return {str(row["source_url"]) for row in rows}

    def _episode_row(self, row: sqlite3.Row | None) -> dict[str, Any] | None:
        item = self._row(row)
        if not item:
            return None
        item["storyboard"] = json.loads(item.pop("storyboard_json") or "[]")
        if not str(item.get("blocked_reason") or "").strip():
            item.pop("blocked_reason", None)
        return item

    def get_episode(self, episode_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            return self._episode_row(conn.execute("SELECT * FROM episodes WHERE id = ?", (episode_id,)).fetchone())

    def delete_episode(self, episode_id: str) -> bool:
        with self._connection() as conn:
            cursor = conn.execute("DELETE FROM episodes WHERE id = ?", (episode_id,))
            return cursor.rowcount > 0

    def get_project_episode(self, project_id: str, episode_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            return self._episode_row(
                conn.execute(
                    "SELECT * FROM episodes WHERE id = ? AND project_id = ?", (episode_id, project_id)
                ).fetchone()
            )

    def update_episode(self, episode_id: str, **changes: Any) -> dict[str, Any] | None:
        if "production_mode" in changes and changes["production_mode"] is not None:
            requested_mode = str(changes["production_mode"]).strip().lower()
            current = self.get_episode(episode_id)
            if current is not None and requested_mode != str(current.get("production_mode") or "flow"):
                raise ValueError("Episode production_mode is immutable once set (D-32)")
        allowed_keys = {
            "title",
            "source_url",
            "source_text",
            "script_draft",
            "script_final",
            "cost_total",
            "output_path",
            "blocked_reason",
        }
        allowed = {key: value for key, value in changes.items() if key in allowed_keys}
        if "storyboard" in changes:
            allowed["storyboard_json"] = json.dumps(changes["storyboard"], ensure_ascii=False)
        if not allowed:
            return self.get_episode(episode_id)
        columns = ", ".join(f"{key} = ?" for key in allowed)
        with self._connection() as conn:
            conn.execute(
                f"UPDATE episodes SET {columns}, updated_at = ? WHERE id = ?",
                (*allowed.values(), utc_now(), episode_id),
            )
        return self.get_episode(episode_id)

    def transition_episode(self, episode_id: str, target: EpisodeStatus | str, note: str = "") -> dict[str, Any]:
        episode = self.get_episode(episode_id)
        if not episode:
            raise ValueError("Episode does not exist")
        target_status = EpisodeStatus(target)
        if not can_transition(episode["status"], target_status):
            raise ValueError(f"Cannot transition from {episode['status']} to {target_status.value}")
        with self._connection() as conn:
            conn.execute(
                "UPDATE episodes SET status = ?, updated_at = ? WHERE id = ?",
                (target_status.value, utc_now(), episode_id),
            )
        if note:
            self.add_activity(episode_id, "workflow", note)
        return self.get_episode(episode_id)  # type: ignore[return-value]

    def add_review(self, episode_id: str, gate: str, decision: str, note: str = "") -> dict[str, Any]:
        if decision not in {"approved", "changes_requested"}:
            raise ValueError("Review decision must be approved or changes_requested")
        review_id = str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                "INSERT INTO reviews(id, episode_id, gate, decision, note, created_at) VALUES (?, ?, ?, ?, ?, ?)",
                (review_id, episode_id, gate, decision, note, utc_now()),
            )
        # A review decision must move the episode, or the operator is stranded at the gate:
        # approving advances, requesting changes sends the work back to be redone. Gates
        # outside the workflow (e.g. "source") are records only and move nothing.
        resolve, verb = {
            "approved": (approved_status, "approved"),
            "changes_requested": (rejected_status, "changes requested"),
        }[decision]
        expected = review_gate_status(gate)
        episode = self.get_episode(episode_id)
        if episode and expected and episode["status"] == expected.value:
            self.transition_episode(episode_id, resolve(gate), note=f"{gate.title()} review {verb}")
        with self._connection() as conn:
            return self._row(conn.execute("SELECT * FROM reviews WHERE id = ?", (review_id,)).fetchone())  # type: ignore[return-value]

    def list_reviews(self, episode_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT * FROM reviews WHERE episode_id = ? ORDER BY created_at DESC", (episode_id,)
            ).fetchall()
        return [dict(row) for row in rows]

    def create_job(self, episode_id: str, kind: str) -> dict[str, Any]:
        job_id = str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                "INSERT INTO jobs(id, episode_id, kind, status, created_at) VALUES (?, ?, ?, 'queued', ?)",
                (job_id, episode_id, kind, utc_now()),
            )
        self.add_job_event(job_id, "info", f"Queued {kind} job")
        return self.get_job(job_id)  # type: ignore[return-value]

    def get_job(self, job_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            job = self._row(conn.execute("SELECT * FROM jobs WHERE id = ?", (job_id,)).fetchone())
        if job:
            job["result"] = json.loads(job.pop("result_json") or "{}")
        return job

    def list_jobs(self, episode_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT * FROM jobs WHERE episode_id = ? ORDER BY created_at DESC", (episode_id,)
            ).fetchall()
        items = []
        for row in rows:
            item = dict(row)
            item["result"] = json.loads(item.pop("result_json") or "{}")
            items.append(item)
        return items

    def update_job(
        self,
        job_id: str,
        *,
        status: str | None = None,
        progress: int | None = None,
        error: str | None = None,
        result: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        fields: dict[str, Any] = {}
        if status is not None:
            fields["status"] = status
            if status == "running":
                fields["started_at"] = utc_now()
            if status in {"completed", "failed", "cancelled"}:
                fields["finished_at"] = utc_now()
        if progress is not None:
            fields["progress"] = max(0, min(100, progress))
        if error is not None:
            fields["error"] = error
        if result is not None:
            fields["result_json"] = json.dumps(result, ensure_ascii=False)
        if not fields:
            return self.get_job(job_id)  # type: ignore[return-value]
        columns = ", ".join(f"{key} = ?" for key in fields)
        with self._connection() as conn:
            conn.execute(f"UPDATE jobs SET {columns} WHERE id = ?", (*fields.values(), job_id))
        return self.get_job(job_id)  # type: ignore[return-value]

    def add_job_event(self, job_id: str, level: str, message: str) -> None:
        with self._connection() as conn:
            conn.execute(
                "INSERT INTO job_events(id, job_id, level, message, created_at) VALUES (?, ?, ?, ?, ?)",
                (str(uuid.uuid4()), job_id, level, message, utc_now()),
            )

    def list_job_events(self, job_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute("SELECT * FROM job_events WHERE job_id = ? ORDER BY created_at", (job_id,)).fetchall()
        return [dict(row) for row in rows]

    def add_activity(self, episode_id: str, level: str, message: str) -> None:
        with self._connection() as conn:
            conn.execute(
                "INSERT INTO episode_events(id, episode_id, level, message, created_at) VALUES (?, ?, ?, ?, ?)",
                (str(uuid.uuid4()), episode_id, level, message, utc_now()),
            )

    def list_activity(self, episode_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT * FROM episode_events WHERE episode_id = ? ORDER BY created_at DESC", (episode_id,)
            ).fetchall()
        return [dict(row) for row in rows]

    def get_starting_frame_status(self, episode_id: str) -> dict[str, Any]:
        """Return starting-frame approval status for an episode.

        Includes counts and the list of scene numbers that are NOT approved
        (i.e., missing, pending, generated, failed, or regenerated).
        """
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT scene_number, status FROM starting_frames WHERE episode_id = ? ORDER BY scene_number",
                (episode_id,),
            ).fetchall()

        total = len(rows)
        approved = sum(1 for r in rows if r["status"] == "approved")
        generated = sum(1 for r in rows if r["status"] == "generated")
        failed = sum(1 for r in rows if r["status"] in ("failed", "regenerated"))
        never = sum(1 for r in rows if r["status"] == "never_generated" or r["status"] == "pending")

        unapproved_scenes = [int(r["scene_number"]) for r in rows if r["status"] != "approved"]

        return {
            "approved": approved,
            "generated": generated,
            "failed": failed,
            "never": never,
            "total": total,
            "unapproved_scenes": unapproved_scenes,
            "all_approved": total > 0 and approved == total,
        }

    def are_all_starting_frames_approved(self, episode_id: str) -> bool:
        """Return True only if every scene has an approved starting frame."""
        status = self.get_starting_frame_status(episode_id)
        return status["all_approved"]

    # ── Platform tables (D-105) ──────────────────────────────────────────────
    # Lease cho hàng đợi job + findings của rules engine. Tách khỏi các bảng gốc
    # để migration chạy lại nhiều lần vẫn an toàn (ALTER chỉ khi cột chưa có).

    _JOB_LEASE_COLUMNS: tuple[tuple[str, str], ...] = (
        ("claimed_by", "TEXT"),
        ("lease_until", "TEXT"),
        ("attempts", "INTEGER NOT NULL DEFAULT 0"),
        ("priority", "INTEGER NOT NULL DEFAULT 0"),
        ("resource", "TEXT NOT NULL DEFAULT ''"),
        ("dedupe_key", "TEXT"),
    )

    _EPISODE_EXTRA_COLUMNS: tuple[tuple[str, str], ...] = (
        ("production_mode", "TEXT NOT NULL DEFAULT 'flow'"),
        ("blocked_reason", "TEXT NOT NULL DEFAULT ''"),
    )

    def migrate_platform_tables(self, conn: sqlite3.Connection) -> None:
        """Thêm cột lease cho `jobs`, cột Mode B cho `episodes`, `scene_specs` và bảng `rule_findings` (idempotent)."""
        existing = {row[1] for row in conn.execute("PRAGMA table_info(jobs)").fetchall()}
        for name, ddl in self._JOB_LEASE_COLUMNS:
            if name not in existing:
                conn.execute(f"ALTER TABLE jobs ADD COLUMN {name} {ddl}")
        ep_cols = {row[1] for row in conn.execute("PRAGMA table_info(episodes)").fetchall()}
        for name, ddl in self._EPISODE_EXTRA_COLUMNS:
            if name not in ep_cols:
                conn.execute(f"ALTER TABLE episodes ADD COLUMN {name} {ddl}")
        conn.executescript(
            """
            CREATE TABLE IF NOT EXISTS rule_findings (
                id TEXT PRIMARY KEY,
                rule_id TEXT NOT NULL,
                severity TEXT NOT NULL,
                stage TEXT NOT NULL DEFAULT '',
                scope TEXT NOT NULL DEFAULT '',
                episode_id TEXT NOT NULL DEFAULT '',
                job_id TEXT NOT NULL DEFAULT '',
                message TEXT NOT NULL DEFAULT '',
                evidence_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_jobs_queue ON jobs(status, lease_until, priority);
            CREATE INDEX IF NOT EXISTS idx_rule_findings_episode ON rule_findings(episode_id, created_at);
            CREATE TABLE IF NOT EXISTS control_flags (
                name TEXT PRIMARY KEY,
                value TEXT NOT NULL DEFAULT '',
                reason TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS scene_specs (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                scene_number INTEGER NOT NULL,
                spec_json TEXT NOT NULL,
                template TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(episode_id, scene_number)
            );
            CREATE INDEX IF NOT EXISTS idx_scene_specs_episode ON scene_specs(episode_id, scene_number);
            CREATE TABLE IF NOT EXISTS llm_call_traces (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                project_id TEXT NOT NULL DEFAULT '',
                step TEXT NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                modality TEXT NOT NULL,
                request_json TEXT NOT NULL,
                response_json TEXT NOT NULL,
                parsed_json TEXT NOT NULL DEFAULT '',
                error TEXT NOT NULL DEFAULT '',
                duration_ms INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_llm_call_traces_episode
                ON llm_call_traces(episode_id, created_at);
            """
        )

    # ── Kill switch dùng chung giữa các process (D-105) ───────────────────────
    #
    # Kill switch nằm trong bộ nhớ của một process thì worker ở process khác
    # không thấy — UI bấm "dừng" mà pipeline vẫn chạy. Vì vậy trạng thái kill
    # nằm trong DB: mọi process đọc cùng một nguồn.

    def set_kill_switch(self, active: bool, reason: str = "") -> dict[str, Any]:
        """Bật/tắt kill switch toàn cục (dùng chung cho mọi process)."""
        now = utc_now()
        with self._connection() as conn:
            if active:
                conn.execute(
                    """
                    INSERT INTO control_flags(name, value, reason, updated_at)
                    VALUES ('kill_switch', '1', ?, ?)
                    ON CONFLICT(name) DO UPDATE SET value='1', reason=excluded.reason, updated_at=excluded.updated_at
                    """,
                    (str(reason or ""), now),
                )
            else:
                conn.execute("DELETE FROM control_flags WHERE name = 'kill_switch'")
        return self.get_kill_switch()

    def get_kill_switch(self) -> dict[str, Any]:
        """Trạng thái kill switch toàn cục."""
        with self._connection() as conn:
            row = conn.execute("SELECT * FROM control_flags WHERE name = 'kill_switch'").fetchone()
        if row is None:
            return {"active": False, "reason": "", "updated_at": ""}
        return {
            "active": str(row["value"]) == "1",
            "reason": str(row["reason"] or ""),
            "updated_at": str(row["updated_at"] or ""),
        }

    # ── Starting frames (P0) ─────────────────────────────────────────────────

    def list_starting_frames(self, episode_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT * FROM starting_frames WHERE episode_id = ? ORDER BY scene_number",
                (episode_id,),
            ).fetchall()
        return [dict(row) for row in rows]

    def starting_frame_paths(self, episode_id: str) -> dict[int, str]:
        """Map `scene_number -> path` cho những scene đã có ảnh thật trên đĩa."""
        return {
            int(row["scene_number"]): str(row["path"])
            for row in self.list_starting_frames(episode_id)
            if str(row.get("path") or "").strip()
        }

    def get_starting_frame(self, frame_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            row = conn.execute("SELECT * FROM starting_frames WHERE id = ?", (frame_id,)).fetchone()
        return self._row(row)

    def upsert_starting_frame(
        self,
        episode_id: str,
        scene_number: int,
        path: str,
        *,
        prompt: str = "",
        provider: str = "",
        model: str = "",
        status: str = "generated",
        metadata: dict[str, Any] | None = None,
        submitted_by: str = "studio",
    ) -> dict[str, Any]:
        """Tạo/cập nhật starting frame của một scene.

        Đây là đường INSERT duy nhất vào `starting_frames` — trước vòng này bảng
        có 0 row vì `generate_starting_frame()` không có caller nào (P0).
        """
        now = utc_now()
        payload = dict(metadata or {})
        payload.setdefault("submitted_by", submitted_by)
        with self._connection() as conn:
            row = conn.execute(
                """
                SELECT id FROM starting_frames
                 WHERE episode_id = ? AND scene_number = ? AND kind = 'starting_frame'
                """,
                (episode_id, int(scene_number)),
            ).fetchone()
            if row is None:
                frame_id = str(uuid.uuid4())
                conn.execute(
                    """
                    INSERT INTO starting_frames
                        (id, episode_id, scene_number, kind, path, prompt, provider, model,
                         status, regeneration_count, metadata_json, created_at, updated_at)
                    VALUES (?, ?, ?, 'starting_frame', ?, ?, ?, ?, ?, 0, ?, ?, ?)
                    """,
                    (
                        frame_id,
                        episode_id,
                        int(scene_number),
                        path,
                        prompt,
                        provider,
                        model,
                        status,
                        json.dumps(payload),
                        now,
                        now,
                    ),
                )
            else:
                frame_id = str(row["id"])
                conn.execute(
                    """
                    UPDATE starting_frames
                       SET path = ?, prompt = ?, provider = ?, model = ?, status = ?,
                           metadata_json = ?, updated_at = ?
                     WHERE id = ?
                    """,
                    (path, prompt, provider, model, status, json.dumps(payload), now, frame_id),
                )
        return self.get_starting_frame(frame_id) or {}

    # ── Mode B scene specs (M2, D-73) ────────────────────────────────────────

    @staticmethod
    def _spec_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        raw = str(item.get("spec_json") or "{}")
        item["spec"] = json.loads(raw)
        return item

    def upsert_spec(
        self,
        episode_id: str,
        scene_number: int,
        spec_json: dict[str, Any] | str,
        *,
        template: str = "",
    ) -> dict[str, Any]:
        """Store or replace an agent-authored Mode B scene spec verbatim (D-73)."""
        if not self.get_episode(episode_id):
            raise ValueError(f"Episode does not exist: {episode_id}")
        scene_num = int(scene_number)
        if scene_num < 1:
            raise ValueError(f"scene_number must be >= 1, got {scene_number!r}")
        if isinstance(spec_json, str):
            try:
                parsed = json.loads(spec_json)
            except ValueError as exc:
                raise ValueError(f"spec_json is not valid JSON: {exc}") from exc
        elif isinstance(spec_json, dict):
            parsed = dict(spec_json)
        else:
            raise ValueError("spec_json must be a JSON object or dict")
        if not isinstance(parsed, dict):
            raise ValueError("spec_json must decode to a JSON object")

        serialized = json.dumps(parsed, ensure_ascii=False)
        template_str = str(template or "").strip()
        now = utc_now()
        with self._connection() as conn:
            existing = conn.execute(
                "SELECT id FROM scene_specs WHERE episode_id = ? AND scene_number = ?",
                (episode_id, scene_num),
            ).fetchone()
            if existing is None:
                spec_id = str(uuid.uuid4())
                conn.execute(
                    """INSERT INTO scene_specs(
                           id, episode_id, scene_number, spec_json, template, created_at, updated_at
                       ) VALUES (?, ?, ?, ?, ?, ?, ?)""",
                    (spec_id, episode_id, scene_num, serialized, template_str, now, now),
                )
            else:
                spec_id = str(existing["id"])
                conn.execute(
                    """UPDATE scene_specs
                          SET spec_json = ?, template = ?, updated_at = ?
                        WHERE id = ?""",
                    (serialized, template_str, now, spec_id),
                )
            row = conn.execute("SELECT * FROM scene_specs WHERE id = ?", (spec_id,)).fetchone()
        return self._spec_row(row) or {}

    def get_spec(self, episode_id: str, scene_number: int) -> dict[str, Any] | None:
        with self._connection() as conn:
            row = conn.execute(
                "SELECT * FROM scene_specs WHERE episode_id = ? AND scene_number = ?",
                (episode_id, int(scene_number)),
            ).fetchone()
        return self._spec_row(row)

    def list_specs(self, episode_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT * FROM scene_specs WHERE episode_id = ? ORDER BY scene_number ASC",
                (episode_id,),
            ).fetchall()
        return [self._spec_row(row) for row in rows if row is not None]

    # ── Assets (Mode C — bước ⑤) ───────────────────────────────────────────

    def upsert_asset(
        self,
        episode_id: str,
        *,
        kind: str,
        label: str,
        path: str = "",
        scene_number: int | None = None,
        prompt: str = "",
        status: str = "ready",
        metadata: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Tạo/cập nhật một asset của tập (bảng `assets` trước đây có 0 row).

        Mode C ghi bộ ảnh (nền + nhân vật + đạo cụ) vào đây; `quality_gate.py`
        cũng đọc chính bảng này để chấm điểm mù (blind).
        """
        now = utc_now()
        with self._connection() as conn:
            row = conn.execute(
                """
                SELECT id FROM assets
                 WHERE episode_id = ? AND kind = ? AND label = ?
                   AND ((scene_number IS NULL AND ? IS NULL) OR scene_number = ?)
                """,
                (episode_id, str(kind), str(label), scene_number, scene_number),
            ).fetchone()
            if row is None:
                asset_id = str(uuid.uuid4())
                conn.execute(
                    """
                    INSERT INTO assets
                        (id, episode_id, kind, scene_number, label, path, prompt,
                         status, metadata_json, created_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (
                        asset_id,
                        episode_id,
                        str(kind),
                        scene_number,
                        str(label),
                        str(path or ""),
                        str(prompt or ""),
                        str(status),
                        json.dumps(metadata or {}, ensure_ascii=False),
                        now,
                    ),
                )
            else:
                asset_id = str(row["id"])
                conn.execute(
                    """
                    UPDATE assets
                       SET path = ?, prompt = ?, status = ?, metadata_json = ?
                     WHERE id = ?
                    """,
                    (
                        str(path or ""),
                        str(prompt or ""),
                        str(status),
                        json.dumps(metadata or {}, ensure_ascii=False),
                        asset_id,
                    ),
                )
            saved = conn.execute("SELECT * FROM assets WHERE id = ?", (asset_id,)).fetchone()
        return dict(saved) if saved else {}

    def list_assets(self, episode_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT * FROM assets WHERE episode_id = ? ORDER BY kind, scene_number, label",
                (episode_id,),
            ).fetchall()
        return [dict(row) for row in rows]

    # ── LLM call traces (D-134 — yêu cầu minh bạch của PO) ──────────────────

    def record_llm_call(
        self,
        episode_id: str,
        *,
        step: str,
        provider: str,
        model: str,
        modality: str,
        request: Any,
        response: Any = None,
        parsed: Any = None,
        error: str = "",
        duration_ms: int = 0,
        project_id: str = "",
    ) -> dict[str, Any]:
        """Ghi 1 lời gọi LLM: payload gửi đi, payload nhận về, kết quả parse.

        Đây là bảng bắt buộc của Mode C — PO xem được chính xác Mode C gửi gì cho
        LLM và LLM trả về gì (yêu cầu #3). Payload **raw**, chưa parse, được giữ
        nguyên văn.
        """
        trace_id = str(uuid.uuid4())
        now = utc_now()
        with self._connection() as conn:
            conn.execute(
                """
                INSERT INTO llm_call_traces
                    (id, episode_id, project_id, step, provider, model, modality,
                     request_json, response_json, parsed_json, error, duration_ms, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    trace_id,
                    episode_id,
                    str(project_id or ""),
                    str(step),
                    str(provider),
                    str(model),
                    str(modality),
                    json.dumps(request, ensure_ascii=False, default=str),
                    json.dumps(response, ensure_ascii=False, default=str) if response is not None else "",
                    json.dumps(parsed, ensure_ascii=False, default=str) if parsed is not None else "",
                    str(error or ""),
                    int(duration_ms),
                    now,
                ),
            )
            row = conn.execute("SELECT * FROM llm_call_traces WHERE id = ?", (trace_id,)).fetchone()
        return dict(row) if row else {}

    def list_llm_calls(self, episode_id: str) -> list[dict[str, Any]]:
        """Các lời gọi LLM của một tập, mới nhất trước."""
        with self._connection() as conn:
            rows = conn.execute(
                """
                SELECT * FROM llm_call_traces
                 WHERE episode_id = ?
                 ORDER BY created_at DESC, rowid DESC
                """,
                (episode_id,),
            ).fetchall()
        return [dict(row) for row in rows]

    # ── Rules engine findings (D-96) ─────────────────────────────────────────

    def save_rule_finding(
        self,
        rule_id: str,
        severity: str,
        message: str,
        *,
        stage: str = "",
        scope: str = "",
        episode_id: str = "",
        job_id: str = "",
        evidence: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Ghi một vi phạm luật để trả lời được "vì sao bị chặn" bằng dữ liệu."""
        finding_id = str(uuid.uuid4())
        row = {
            "id": finding_id,
            "rule_id": rule_id,
            "severity": severity,
            "stage": stage,
            "scope": scope,
            "episode_id": episode_id,
            "job_id": job_id,
            "message": message,
            "evidence_json": json.dumps(evidence or {}),
            "created_at": utc_now(),
        }
        with self._connection() as conn:
            conn.execute(
                """
                INSERT INTO rule_findings
                    (id, rule_id, severity, stage, scope, episode_id, job_id,
                     message, evidence_json, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    row["id"],
                    row["rule_id"],
                    row["severity"],
                    row["stage"],
                    row["scope"],
                    row["episode_id"],
                    row["job_id"],
                    row["message"],
                    row["evidence_json"],
                    row["created_at"],
                ),
            )
        return row

    def list_rule_findings(
        self,
        episode_id: str | None = None,
        *,
        limit: int = 100,
    ) -> list[dict[str, Any]]:
        query = "SELECT * FROM rule_findings"
        params: list[Any] = []
        if episode_id:
            query += " WHERE episode_id = ?"
            params.append(episode_id)
        query += " ORDER BY created_at DESC LIMIT ?"
        params.append(int(limit))
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        return [dict(row) for row in rows]

    # ── Job queue với lease (D-105) ──────────────────────────────────────────

    def claim_next_job(
        self,
        worker_id: str,
        *,
        resource: str | None = None,
        lease_seconds: int = 600,
    ) -> dict[str, Any] | None:
        """Claim một job `queued` bằng lease. Trả `None` khi hàng đợi rỗng.

        Lease thay cho `_EPISODE_WRITE_LOCKS` trong process: đúng cả khi có nhiều
        process cùng ghi DB.
        """
        now = datetime.now(timezone.utc)
        now_iso = now.isoformat(timespec="seconds")
        lease_until = (now + timedelta(seconds=int(lease_seconds))).isoformat(timespec="seconds")
        query = """
            SELECT id FROM jobs
             WHERE status = 'queued'
               AND (lease_until IS NULL OR lease_until = '' OR lease_until < ?)
        """
        params: list[Any] = [now_iso]
        if resource:
            query += " AND resource = ?"
            params.append(resource)
        query += " ORDER BY priority DESC, created_at ASC LIMIT 1"

        with self._connection() as conn:
            row = conn.execute(query, params).fetchone()
            if row is None:
                return None
            job_id = str(row["id"])
            conn.execute(
                """
                UPDATE jobs
                   SET status = 'running', claimed_by = ?, lease_until = ?,
                       attempts = attempts + 1,
                       started_at = COALESCE(started_at, ?)
                 WHERE id = ? AND status = 'queued'
                """,
                (worker_id, lease_until, now_iso, job_id),
            )
        return self.get_job(job_id)

    def reclaim_expired_job_leases(self, *, max_attempts: int = 3) -> int:
        """Đưa job hết lease về `queued`; quá `max_attempts` thì `failed`.

        Trả về số job đã được xếp lại hàng đợi.
        """
        now_iso = utc_now()
        with self._connection() as conn:
            requeued = conn.execute(
                """
                UPDATE jobs
                   SET status = 'queued', claimed_by = NULL, lease_until = NULL
                 WHERE status = 'running'
                   AND lease_until IS NOT NULL AND lease_until != ''
                   AND lease_until < ? AND attempts < ?
                """,
                (now_iso, int(max_attempts)),
            ).rowcount
            conn.execute(
                """
                UPDATE jobs
                   SET status = 'failed', lease_until = NULL,
                       error = CASE WHEN error = '' THEN 'lease_expired' ELSE error END
                 WHERE status = 'running'
                   AND lease_until IS NOT NULL AND lease_until != ''
                   AND lease_until < ? AND attempts >= ?
                """,
                (now_iso, int(max_attempts)),
            )
        return int(requeued)

    def dashboard(self) -> dict[str, Any]:
        episodes = self.list_episodes()
        status_counts: dict[str, int] = {}
        for episode in episodes:
            status_counts[episode["status"]] = status_counts.get(episode["status"], 0) + 1
        return {
            "project_count": len(self.list_projects()),
            "episode_count": len(episodes),
            "cost_total": round(sum(float(episode["cost_total"]) for episode in episodes), 2),
            "status_counts": status_counts,
            "recent_episodes": episodes[:8],
        }

    def episode_manifest(self, episode_id: str) -> dict[str, Any] | None:
        """Build a portable, secret-free record of an episode and its provenance."""

        episode = self.get_episode(episode_id)
        if not episode:
            return None
        return {
            "generated_at": utc_now(),
            "project": self.get_project(episode["project_id"]),
            "episode": episode,
            "reviews": self.list_reviews(episode_id),
            "jobs": self.list_jobs(episode_id),
            "activity": self.list_activity(episode_id),
        }
