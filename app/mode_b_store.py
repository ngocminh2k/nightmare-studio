"""SQLite persistence mixin for Mode B v2 workflow & ACP Workspace sessions.

Tables managed here (migrated automatically by :class:`~app.repository.StudioRepository`):

* ``episode_casts`` — episode cast roster (reused roster + guest + ``role='entity'`` + ``aliases``).
* ``episode_packages`` — YouTube packaging metadata, ``.srt``, Thumbnail A/B, and schedule.
* ``episode_batches`` — multi-episode batch queues (e.g. "create 10 Mode B episodes") with
  ``series_mode`` (``serialized`` | ``anthology``) for resumable sequential orchestration.
* ``acp_sessions`` & ``acp_events`` — persistent Orchestrator ACP session metadata and ordered
  event log supporting SSE ``Last-Event-Id`` replay.
"""

from __future__ import annotations

import json
import sqlite3
import uuid
from datetime import datetime, timezone
from typing import Any, Sequence


def _utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def _dump(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False)


def _load_json(raw: str | None, default: Any) -> Any:
    if not raw:
        return default
    try:
        return json.loads(raw)
    except (TypeError, ValueError):
        return default


_SERIES_MODES: tuple[str, ...] = ("serialized", "anthology")
_APPROVAL_POLICIES: tuple[str, ...] = ("trusted_studio", "full_auto", "strict")


class ModeBStoreMixin:
    """Persistence helpers for Mode B v2 artifacts, episode batches, and ACP sessions."""

    def migrate_mode_b_tables(self, conn: sqlite3.Connection) -> None:
        conn.executescript(
            """
            CREATE TABLE IF NOT EXISTS episode_casts (
                episode_id TEXT PRIMARY KEY REFERENCES episodes(id) ON DELETE CASCADE,
                cast_json TEXT NOT NULL DEFAULT '[]',
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS episode_packages (
                episode_id TEXT PRIMARY KEY REFERENCES episodes(id) ON DELETE CASCADE,
                title TEXT NOT NULL DEFAULT '',
                description TEXT NOT NULL DEFAULT '',
                tags_json TEXT NOT NULL DEFAULT '[]',
                chapters_json TEXT NOT NULL DEFAULT '[]',
                srt_text TEXT NOT NULL DEFAULT '',
                thumbnail_a_path TEXT NOT NULL DEFAULT '',
                thumbnail_b_path TEXT NOT NULL DEFAULT '',
                scheduled_for TEXT NOT NULL DEFAULT '',
                publish_status TEXT NOT NULL DEFAULT 'draft',
                publication_json TEXT NOT NULL DEFAULT '{}',
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS episode_batches (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                name TEXT NOT NULL DEFAULT '',
                production_mode TEXT NOT NULL DEFAULT 'code',
                series_mode TEXT NOT NULL DEFAULT 'serialized',
                episode_ids_json TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT 'queued',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS acp_sessions (
                id TEXT PRIMARY KEY,
                acp_session_id TEXT NOT NULL DEFAULT '',
                project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
                episode_id TEXT REFERENCES episodes(id) ON DELETE SET NULL,
                role TEXT NOT NULL DEFAULT 'orchestrator',
                task_id TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                approval_policy TEXT NOT NULL DEFAULT 'trusted_studio',
                status TEXT NOT NULL DEFAULT 'starting',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS acp_events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES acp_sessions(id) ON DELETE CASCADE,
                turn_id TEXT NOT NULL DEFAULT '',
                event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_episode_batches_project
                ON episode_batches(project_id, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_acp_sessions_episode
                ON acp_sessions(episode_id, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_acp_events_session_seq
                ON acp_events(session_id, seq);
            """
        )
        cols = {row[1] for row in conn.execute("PRAGMA table_info(episode_packages)").fetchall()}
        if "publication_json" not in cols:
            conn.execute("ALTER TABLE episode_packages ADD COLUMN publication_json TEXT NOT NULL DEFAULT '{}'")

    # ── episode_casts ────────────────────────────────────────────────────────

    def save_episode_cast(self, episode_id: str, cast: Sequence[dict[str, Any]]) -> dict[str, Any]:
        normalized = [dict(entry) for entry in cast]
        now = _utc_now()
        with self._connection() as conn:  # type: ignore[attr-defined]
            conn.execute(
                """
                INSERT INTO episode_casts(episode_id, cast_json, updated_at)
                VALUES (?, ?, ?)
                ON CONFLICT(episode_id) DO UPDATE SET
                    cast_json = excluded.cast_json,
                    updated_at = excluded.updated_at
                """,
                (episode_id, _dump(normalized), now),
            )
        return {"episode_id": episode_id, "cast": normalized, "count": len(normalized), "updated_at": now}

    def get_episode_cast(self, episode_id: str) -> list[dict[str, Any]]:
        with self._connection() as conn:  # type: ignore[attr-defined]
            row = conn.execute(
                "SELECT cast_json FROM episode_casts WHERE episode_id = ?", (episode_id,)
            ).fetchone()
        if not row:
            return []
        loaded = _load_json(row["cast_json"], [])
        return [dict(item) for item in loaded] if isinstance(loaded, list) else []

    # ── episode_packages ─────────────────────────────────────────────────────

    def save_episode_package(
        self,
        episode_id: str,
        *,
        title: str = "",
        description: str = "",
        tags: Sequence[str] = (),
        chapters: Sequence[dict[str, Any]] = (),
        srt_text: str = "",
        thumbnail_a_path: str = "",
        thumbnail_b_path: str = "",
        scheduled_for: str | None = None,
        publish_status: str | None = None,
    ) -> dict[str, Any]:
        existing = self.get_episode_package(episode_id) or {}
        now = _utc_now()
        next_title = title if title else str(existing.get("title") or "")
        next_desc = description if description else str(existing.get("description") or "")
        next_tags = [str(t) for t in tags] if tags else list(existing.get("tags") or [])
        next_chapters = [dict(c) for c in chapters] if chapters else list(existing.get("chapters") or [])
        next_srt = srt_text if srt_text else str(existing.get("srt_text") or "")
        next_thumb_a = thumbnail_a_path if thumbnail_a_path else str(existing.get("thumbnail_a_path") or "")
        next_thumb_b = thumbnail_b_path if thumbnail_b_path else str(existing.get("thumbnail_b_path") or "")
        next_sched = (
            scheduled_for if scheduled_for is not None else str(existing.get("scheduled_for") or "")
        )
        next_status = (
            publish_status if publish_status is not None else str(existing.get("publish_status") or "draft")
        )
        with self._connection() as conn:  # type: ignore[attr-defined]
            conn.execute(
                """
                INSERT INTO episode_packages(
                    episode_id, title, description, tags_json, chapters_json,
                    srt_text, thumbnail_a_path, thumbnail_b_path,
                    scheduled_for, publish_status, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(episode_id) DO UPDATE SET
                    title = excluded.title,
                    description = excluded.description,
                    tags_json = excluded.tags_json,
                    chapters_json = excluded.chapters_json,
                    srt_text = excluded.srt_text,
                    thumbnail_a_path = excluded.thumbnail_a_path,
                    thumbnail_b_path = excluded.thumbnail_b_path,
                    scheduled_for = excluded.scheduled_for,
                    publish_status = excluded.publish_status,
                    updated_at = excluded.updated_at
                """,
                (
                    episode_id,
                    next_title,
                    next_desc,
                    _dump(next_tags),
                    _dump(next_chapters),
                    next_srt,
                    next_thumb_a,
                    next_thumb_b,
                    next_sched,
                    next_status,
                    now,
                ),
            )
        return self.get_episode_package(episode_id)  # type: ignore[return-value]

    def get_episode_package(self, episode_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:  # type: ignore[attr-defined]
            row = conn.execute(
                "SELECT * FROM episode_packages WHERE episode_id = ?", (episode_id,)
            ).fetchone()
        if not row:
            return None
        data = dict(row)
        publication = _load_json(data.get("publication_json"), {})
        return {
            "episode_id": data["episode_id"],
            "title": data["title"],
            "description": data["description"],
            "tags": _load_json(data["tags_json"], []),
            "chapters": _load_json(data["chapters_json"], []),
            "srt_text": data["srt_text"],
            "thumbnail_a_path": data["thumbnail_a_path"],
            "thumbnail_b_path": data["thumbnail_b_path"],
            "scheduled_for": data["scheduled_for"],
            "publish_status": data["publish_status"],
            "publication": publication if isinstance(publication, dict) else {},
            "updated_at": data["updated_at"],
        }

    def record_publication(
        self,
        *,
        episode_id: str,
        platform: str = "youtube",
        platform_video_id: str = "",
        url: str = "",
        status: str = "scheduled",
        publish_at: str | None = None,
        studio_url: str = "",
        metadata: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Persist YouTube/platform publication receipt inside ``episode_packages``."""
        now = _utc_now()
        pub_payload = dict(metadata or {})
        pub_payload.update(
            {
                "platform": platform,
                "youtube_video_id": platform_video_id,
                "watch_url": url,
                "studio_url": studio_url or (
                    f"https://studio.youtube.com/video/{platform_video_id}/edit" if platform_video_id else ""
                ),
                "status": status,
                "publish_at": publish_at,
                "recorded_at": now,
            }
        )
        existing = self.get_episode_package(episode_id) or {}
        next_sched = publish_at if publish_at is not None else str(existing.get("scheduled_for") or "")
        with self._connection() as conn:  # type: ignore[attr-defined]
            conn.execute(
                """
                INSERT INTO episode_packages(
                    episode_id, title, description, tags_json, chapters_json,
                    srt_text, thumbnail_a_path, thumbnail_b_path,
                    scheduled_for, publish_status, publication_json, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(episode_id) DO UPDATE SET
                    scheduled_for = excluded.scheduled_for,
                    publish_status = excluded.publish_status,
                    publication_json = excluded.publication_json,
                    updated_at = excluded.updated_at
                """,
                (
                    episode_id,
                    str(pub_payload.get("title") or existing.get("title") or ""),
                    str(existing.get("description") or ""),
                    _dump(existing.get("tags") or []),
                    _dump(existing.get("chapters") or []),
                    str(existing.get("srt_text") or ""),
                    str(existing.get("thumbnail_a_path") or ""),
                    str(existing.get("thumbnail_b_path") or ""),
                    next_sched,
                    status,
                    _dump(pub_payload),
                    now,
                ),
            )
        return self.get_episode_package(episode_id)  # type: ignore[return-value]

    # ── episode_batches (multi-episode production queue, e.g. 10 episodes) ───

    def create_episode_batch(
        self,
        project_id: str,
        episode_ids: Sequence[str],
        *,
        name: str = "",
        production_mode: str = "code",
        series_mode: str = "serialized",
    ) -> dict[str, Any]:
        mode = str(series_mode or "serialized").strip().lower()
        if mode not in _SERIES_MODES:
            raise ValueError(f"Invalid series_mode: {series_mode!r}. Expected one of {_SERIES_MODES}")
        batch_id = str(uuid.uuid4())
        now = _utc_now()
        ids_list = [str(eid) for eid in episode_ids]
        with self._connection() as conn:  # type: ignore[attr-defined]
            conn.execute(
                """
                INSERT INTO episode_batches(
                    id, project_id, name, production_mode, series_mode,
                    episode_ids_json, status, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    batch_id,
                    project_id,
                    name.strip() or f"Batch ({len(ids_list)} episodes)",
                    str(production_mode or "code").strip().lower(),
                    mode,
                    _dump(ids_list),
                    "queued",
                    now,
                    now,
                ),
            )
        return self.get_episode_batch(batch_id)  # type: ignore[return-value]

    def get_episode_batch(self, batch_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:  # type: ignore[attr-defined]
            row = conn.execute("SELECT * FROM episode_batches WHERE id = ?", (batch_id,)).fetchone()
        if not row:
            return None
        data = dict(row)
        return {
            "id": data["id"],
            "project_id": data["project_id"],
            "name": data["name"],
            "production_mode": data["production_mode"],
            "series_mode": data["series_mode"],
            "episode_ids": _load_json(data["episode_ids_json"], []),
            "status": data["status"],
            "created_at": data["created_at"],
            "updated_at": data["updated_at"],
        }

    def list_episode_batches(self, project_id: str | None = None, *, limit: int = 20) -> list[dict[str, Any]]:
        query = "SELECT * FROM episode_batches"
        params: list[Any] = []
        if project_id:
            query += " WHERE project_id = ?"
            params.append(project_id)
        query += " ORDER BY created_at DESC LIMIT ?"
        params.append(max(1, int(limit)))
        with self._connection() as conn:  # type: ignore[attr-defined]
            rows = conn.execute(query, params).fetchall()
        return [
            {
                "id": r["id"],
                "project_id": r["project_id"],
                "name": r["name"],
                "production_mode": r["production_mode"],
                "series_mode": r["series_mode"],
                "episode_ids": _load_json(r["episode_ids_json"], []),
                "status": r["status"],
                "created_at": r["created_at"],
                "updated_at": r["updated_at"],
            }
            for r in rows
        ]

    # ── acp_sessions & acp_events ────────────────────────────────────────────

    def create_acp_session(
        self,
        *,
        project_id: str | None = None,
        episode_id: str | None = None,
        role: str = "orchestrator",
        task_id: str = "",
        title: str = "",
        model: str = "",
        approval_policy: str = "trusted_studio",
        session_id: str | None = None,
    ) -> dict[str, Any]:
        policy = str(approval_policy or "trusted_studio").strip().lower()
        if policy not in _APPROVAL_POLICIES:
            raise ValueError(
                f"Invalid approval_policy: {approval_policy!r}. Expected one of {_APPROVAL_POLICIES}"
            )
        sid = session_id or f"acp_{uuid.uuid4().hex[:12]}"
        now = _utc_now()
        with self._connection() as conn:  # type: ignore[attr-defined]
            conn.execute(
                """
                INSERT INTO acp_sessions(
                    id, acp_session_id, project_id, episode_id, role, task_id,
                    title, model, approval_policy, status, created_at, updated_at
                ) VALUES (?, '', ?, ?, ?, ?, ?, ?, ?, 'starting', ?, ?)
                """,
                (
                    sid,
                    project_id or None,
                    episode_id or None,
                    str(role or "orchestrator").strip().lower(),
                    str(task_id or ""),
                    str(title or "Orchestrator Session").strip(),
                    str(model or "").strip(),
                    policy,
                    now,
                    now,
                ),
            )
        return self.get_acp_session(sid)  # type: ignore[return-value]

    def get_acp_session(self, session_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:  # type: ignore[attr-defined]
            row = conn.execute("SELECT * FROM acp_sessions WHERE id = ?", (session_id,)).fetchone()
        return dict(row) if row else None

    def list_acp_sessions(
        self,
        *,
        episode_id: str | None = None,
        status: str | None = None,
        limit: int = 50,
    ) -> list[dict[str, Any]]:
        clauses: list[str] = []
        params: list[Any] = []
        if episode_id:
            clauses.append("episode_id = ?")
            params.append(episode_id)
        if status:
            clauses.append("status = ?")
            params.append(status)
        where = f" WHERE {' AND '.join(clauses)}" if clauses else ""
        params.append(max(1, int(limit)))
        with self._connection() as conn:  # type: ignore[attr-defined]
            rows = conn.execute(
                f"SELECT * FROM acp_sessions{where} ORDER BY updated_at DESC LIMIT ?",
                params,
            ).fetchall()
        return [dict(r) for r in rows]

    def update_acp_session(self, session_id: str, **changes: Any) -> dict[str, Any] | None:
        allowed_keys = {"acp_session_id", "episode_id", "project_id", "title", "model", "approval_policy", "status"}
        filtered = {k: v for k, v in changes.items() if k in allowed_keys and v is not None}
        if not filtered:
            return self.get_acp_session(session_id)
        columns = ", ".join(f"{k} = ?" for k in filtered)
        with self._connection() as conn:  # type: ignore[attr-defined]
            conn.execute(
                f"UPDATE acp_sessions SET {columns}, updated_at = ? WHERE id = ?",
                (*filtered.values(), _utc_now(), session_id),
            )
        return self.get_acp_session(session_id)

    def append_acp_event(
        self,
        session_id: str,
        event_type: str,
        payload: dict[str, Any],
        *,
        turn_id: str = "",
    ) -> dict[str, Any]:
        now = _utc_now()
        with self._connection() as conn:  # type: ignore[attr-defined]
            cur = conn.execute(
                """
                INSERT INTO acp_events(session_id, turn_id, event_type, payload_json, created_at)
                VALUES (?, ?, ?, ?, ?)
                """,
                (session_id, str(turn_id or ""), str(event_type), _dump(payload), now),
            )
            seq = int(cur.lastrowid or 0)
        return {
            "seq": seq,
            "session_id": session_id,
            "turn_id": str(turn_id or ""),
            "ts": now,
            "type": str(event_type),
            "payload": dict(payload),
        }

    def list_acp_events(
        self,
        session_id: str,
        *,
        after_seq: int = 0,
        limit: int = 500,
    ) -> list[dict[str, Any]]:
        with self._connection() as conn:  # type: ignore[attr-defined]
            rows = conn.execute(
                """
                SELECT seq, session_id, turn_id, event_type, payload_json, created_at
                FROM acp_events
                WHERE session_id = ? AND seq > ?
                ORDER BY seq ASC
                LIMIT ?
                """,
                (session_id, max(0, int(after_seq)), max(1, int(limit))),
            ).fetchall()
        return [
            {
                "seq": int(r["seq"]),
                "session_id": r["session_id"],
                "turn_id": r["turn_id"],
                "ts": r["created_at"],
                "type": r["event_type"],
                "payload": _load_json(r["payload_json"], {}),
            }
            for r in rows
        ]
