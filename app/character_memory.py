"""Character roster, append-only canon and the two-tier character digest.

Implements the "character memory" work stream:

* ``characters`` — the per-project roster (R-CHR-01, D-80, I-16).
* ``canon_entries`` — the append-only audit trail of what happened (D-34, I-4).
* ``character_digest_entries`` — the *current* state of a character, a
  projection of the canon (D-83…D-86, I-14…I-18).

The digest is deliberately a two-tier store: ``status='current'`` is what an
agent reads before writing the next episode, ``status='superseded'`` is kept so
a later callback can find the exact place a change happened.
"""

from __future__ import annotations

import json
import sqlite3
import uuid
from datetime import datetime, timezone
from typing import Any

TARGET_ROSTER_SIZE = 12


def utc_now() -> str:
    """UTC ISO-8601 timestamp, same style as ``app.repository.utc_now``.

    Defined locally so this module stays importable on its own (the
    repository imports this mixin, not the other way round).
    """
    return datetime.now(timezone.utc).isoformat(timespec="seconds")

_DIGEST_STATUSES = ("current", "superseded")
_DIGEST_FIELDS = ("event", "cause", "outcome", "where")

_CHARACTER_FIELDS = {
    "name",
    "profile",
    "relationships_json",
    "is_protagonist",
    "is_primary_antagonist",
    "image_asset_id",
}


def _dump(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False)


def _load_list(raw: str | None) -> list[Any]:
    try:
        parsed = json.loads(raw or "[]")
    except (TypeError, ValueError):
        return []
    return parsed if isinstance(parsed, list) else []


class CharacterMemoryMixin:
    """Character roster, canon journal and character digest storage."""

    # --- schema -----------------------------------------------------------

    def migrate_character_tables(self, conn: sqlite3.Connection) -> None:
        """Create the character tables. Safe to call on every startup."""
        conn.executescript(
            """
            CREATE TABLE IF NOT EXISTS characters (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                profile TEXT NOT NULL DEFAULT '',
                relationships_json TEXT NOT NULL DEFAULT '{}',
                is_protagonist INTEGER NOT NULL DEFAULT 0,
                is_primary_antagonist INTEGER NOT NULL DEFAULT 0,
                image_asset_id TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(project_id, name)
            );
            CREATE TABLE IF NOT EXISTS canon_entries (
                id TEXT PRIMARY KEY,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                character_id TEXT REFERENCES characters(id) ON DELETE SET NULL,
                kind TEXT NOT NULL DEFAULT 'event',
                event TEXT NOT NULL,
                cause TEXT NOT NULL DEFAULT '',
                outcome TEXT NOT NULL DEFAULT '',
                where_text TEXT NOT NULL DEFAULT '',
                scene_numbers_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS character_digest_entries (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                character_id TEXT NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
                episode_id TEXT NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                event TEXT NOT NULL,
                cause TEXT NOT NULL,
                outcome TEXT NOT NULL,
                where_text TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'current',
                source_episode_ids_json TEXT NOT NULL DEFAULT '[]',
                source_scene_numbers_json TEXT NOT NULL DEFAULT '[]',
                updated_at TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_characters_project
                ON characters(project_id);
            CREATE INDEX IF NOT EXISTS idx_canon_entries_episode
                ON canon_entries(episode_id);
            CREATE INDEX IF NOT EXISTS idx_canon_entries_character
                ON canon_entries(character_id);
            CREATE INDEX IF NOT EXISTS idx_digest_entries_character
                ON character_digest_entries(character_id, status);
            """
        )

    # --- characters -------------------------------------------------------

    def create_character(
        self,
        project_id: str,
        name: str,
        *,
        profile: str = "",
        relationships_json: str = "{}",
        is_protagonist: bool = False,
        is_primary_antagonist: bool = False,
        image_asset_id: str | None = None,
    ) -> dict[str, Any]:
        """Add a character to a project roster.

        Raises ``ValueError`` when the project is unknown, the name is blank or
        duplicated, or when a second protagonist / primary antagonist would be
        created (I-16).
        """
        clean_name = (name or "").strip()
        if not clean_name:
            raise ValueError("Character name must not be empty")
        if not self.get_project(project_id):
            raise ValueError("Project does not exist")
        relationships = self._parse_relationships(relationships_json)
        self._assert_unique_roles(project_id, is_protagonist, is_primary_antagonist)
        self._assert_name_available(project_id, clean_name)

        now, character_id = utc_now(), str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                """INSERT INTO characters(
                       id, project_id, name, profile, relationships_json,
                       is_protagonist, is_primary_antagonist, image_asset_id,
                       created_at, updated_at)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    character_id,
                    project_id,
                    clean_name,
                    (profile or "").strip(),
                    _dump(relationships),
                    int(bool(is_protagonist)),
                    int(bool(is_primary_antagonist)),
                    image_asset_id,
                    now,
                    now,
                ),
            )
        return self.get_character(character_id)  # type: ignore[return-value]

    def list_characters(self, project_id: str) -> list[dict[str, Any]]:
        """Return the roster of a project, protagonist first."""
        with self._connection() as conn:
            rows = conn.execute(
                """SELECT * FROM characters WHERE project_id = ?
                   ORDER BY is_protagonist DESC, is_primary_antagonist DESC, name""",
                (project_id,),
            ).fetchall()
        return [self._character_row(row) for row in rows]

    def get_character(self, character_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            row = conn.execute("SELECT * FROM characters WHERE id = ?", (character_id,)).fetchone()
        return self._character_row(row) if row else None

    def update_character(self, character_id: str, **changes: Any) -> dict[str, Any] | None:
        """Patch the mutable character fields. Unknown keys are ignored."""
        character = self.get_character(character_id)
        if not character:
            return None

        allowed = {key: value for key, value in changes.items() if key in _CHARACTER_FIELDS}
        if "name" in allowed:
            clean_name = str(allowed["name"] or "").strip()
            if not clean_name:
                raise ValueError("Character name must not be empty")
            allowed["name"] = clean_name
        if "relationships_json" in allowed:
            allowed["relationships_json"] = _dump(self._parse_relationships(allowed["relationships_json"]))
        if "profile" in allowed:
            allowed["profile"] = str(allowed["profile"] or "").strip()
        if "image_asset_id" in allowed:
            value = allowed["image_asset_id"]
            allowed["image_asset_id"] = None if value is None else str(value)
        for flag in ("is_protagonist", "is_primary_antagonist"):
            if flag in allowed:
                allowed[flag] = int(bool(allowed[flag]))

        if not allowed:
            return character

        if "name" in allowed:
            self._assert_name_available(
                character["project_id"], allowed["name"], exclude_character_id=character_id
            )
        if "is_protagonist" in allowed or "is_primary_antagonist" in allowed:
            self._assert_unique_roles(
                character["project_id"],
                bool(allowed.get("is_protagonist", character["is_protagonist"])),
                bool(allowed.get("is_primary_antagonist", character["is_primary_antagonist"])),
                exclude_character_id=character_id,
            )

        with self._connection() as conn:
            columns = ", ".join(f"{key} = ?" for key in allowed)
            conn.execute(
                f"UPDATE characters SET {columns}, updated_at = ? WHERE id = ?",
                (*allowed.values(), utc_now(), character_id),
            )
        return self.get_character(character_id)

    def character_roster_summary(self, project_id: str) -> dict[str, Any]:
        """Report the roster against the 12-character design target (D-80).

        The target is *reported*, not enforced: a project may ship fewer
        characters while it is still being built.
        """
        roster = self.list_characters(project_id)
        protagonists = sum(1 for item in roster if item["is_protagonist"])
        antagonists = sum(1 for item in roster if item["is_primary_antagonist"])
        total = len(roster)
        return {
            "project_id": project_id,
            "total": total,
            "protagonists": protagonists,
            "antagonists": antagonists,
            "supporting": total - protagonists - antagonists,
            "target_total": TARGET_ROSTER_SIZE,
            "meets_target": total >= TARGET_ROSTER_SIZE,
        }

    # --- canon ------------------------------------------------------------

    def save_canon_entries(
        self, episode_id: str, entries: list[dict[str, Any]]
    ) -> list[dict[str, Any]]:
        """Append canon entries for an episode. Append-only: nothing is updated."""
        episode = self.get_episode(episode_id)
        if not episode:
            raise ValueError("Episode does not exist")
        project_id = episode["project_id"]

        saved: list[dict[str, Any]] = []
        for entry in entries or []:
            event = str(entry.get("event") or "").strip()
            if not event:
                raise ValueError("Canon entry requires a non-empty event")
            character_id = entry.get("character_id")
            if character_id:
                self._assert_character_in_project(character_id, project_id)
            saved.append(self._insert_canon_entry(episode_id, project_id, entry, event))
        return saved

    def list_canon_entries(
        self, *, episode_id: str | None = None, character_id: str | None = None
    ) -> list[dict[str, Any]]:
        """List canon entries, optionally filtered by episode and character."""
        query = "SELECT * FROM canon_entries"
        clauses: list[str] = []
        params: list[Any] = []
        if episode_id:
            clauses.append("episode_id = ?")
            params.append(episode_id)
        if character_id:
            clauses.append("character_id = ?")
            params.append(character_id)
        if clauses:
            query += " WHERE " + " AND ".join(clauses)
        query += " ORDER BY created_at, id"
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        return [self._canon_row(row) for row in rows]

    # --- digest -----------------------------------------------------------

    def save_character_digest(
        self, episode_id: str, entries: list[dict[str, Any]]
    ) -> list[dict[str, Any]]:
        """Write the current-state digest of characters for a published episode.

        Enforces D-84/I-17 (four fields), I-15 (published episode only) and
        I-14/D-86 (every entry traces back to at least one canon entry).
        """
        episode = self.get_episode(episode_id)
        if not episode:
            raise ValueError("Episode does not exist")
        if episode["status"] != "published":
            raise ValueError(
                f"Character digest can only be written after the episode is published "
                f"(episode {episode_id} is '{episode['status']}')"
            )
        project_id = episode["project_id"]

        saved: list[dict[str, Any]] = []
        for entry in entries or []:
            saved.append(self._insert_digest_entry(episode_id, project_id, entry))
        return saved

    def get_character_digest(
        self, project_id: str, *, character_id: str | None = None, status: str = "current"
    ) -> list[dict[str, Any]]:
        """Read the digest. Defaults to ``status='current'`` (D-85, I-18)."""
        if status not in _DIGEST_STATUSES:
            raise ValueError(f"Unknown digest status: {status}. Expected one of {list(_DIGEST_STATUSES)}")
        query = "SELECT * FROM character_digest_entries WHERE project_id = ? AND status = ?"
        params: list[Any] = [project_id, status]
        if character_id:
            query += " AND character_id = ?"
            params.append(character_id)
        query += " ORDER BY created_at, id"
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        return [self._digest_row(row) for row in rows]

    def get_digest_entry_history(
        self,
        character_id: str,
        *,
        episode_id: str | None = None,
        scene_numbers: list[int] | None = None,
    ) -> list[dict[str, Any]]:
        """Look up the (mostly superseded) entries of one character.

        An entry matches when it shares *any* of the requested scene numbers;
        when ``episode_id`` is given the entry must belong to that episode.
        """
        query = "SELECT * FROM character_digest_entries WHERE character_id = ?"
        params: list[Any] = [character_id]
        if episode_id:
            query += " AND episode_id = ?"
            params.append(episode_id)
        query += " ORDER BY created_at, id"
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()

        entries = [self._digest_row(row) for row in rows]
        if not scene_numbers:
            return entries
        wanted = {int(number) for number in scene_numbers}
        return [entry for entry in entries if wanted & set(entry["source_scene_numbers"])]

    # --- internals --------------------------------------------------------

    @staticmethod
    def _parse_relationships(raw: Any) -> dict[str, Any]:
        if isinstance(raw, dict):
            return raw
        try:
            parsed = json.loads(raw or "{}")
        except (TypeError, ValueError) as exc:
            raise ValueError("relationships_json must be a JSON object") from exc
        if not isinstance(parsed, dict):
            raise ValueError("relationships_json must be a JSON object")
        return parsed

    def _assert_unique_roles(
        self,
        project_id: str,
        is_protagonist: bool,
        is_primary_antagonist: bool,
        *,
        exclude_character_id: str | None = None,
    ) -> None:
        if is_protagonist:
            self._assert_single_role(project_id, "is_protagonist", "protagonist", exclude_character_id)
        if is_primary_antagonist:
            self._assert_single_role(
                project_id, "is_primary_antagonist", "primary antagonist", exclude_character_id
            )

    def _assert_single_role(
        self, project_id: str, column: str, label: str, exclude_character_id: str | None
    ) -> None:
        with self._connection() as conn:
            rows = conn.execute(
                f"SELECT id FROM characters WHERE project_id = ? AND {column} = 1", (project_id,)
            ).fetchall()
        existing = [row["id"] for row in rows if row["id"] != exclude_character_id]
        if existing:
            raise ValueError(
                f"This project already has a {label}; a project has at most one {label} (I-16)"
            )

    def _assert_name_available(
        self, project_id: str, name: str, *, exclude_character_id: str | None = None
    ) -> None:
        with self._connection() as conn:
            rows = conn.execute(
                "SELECT id FROM characters WHERE project_id = ? AND name = ?", (project_id, name)
            ).fetchall()
        existing = [row["id"] for row in rows if row["id"] != exclude_character_id]
        if existing:
            raise ValueError(f"Character '{name}' already exists in this project")

    def _assert_character_in_project(self, character_id: str, project_id: str) -> None:
        character = self.get_character(character_id)
        if not character:
            raise ValueError(f"Character {character_id} does not exist")
        if character["project_id"] != project_id:
            raise ValueError(
                f"Character {character_id} does not belong to project {project_id}"
            )

    def _insert_canon_entry(
        self, episode_id: str, project_id: str, entry: dict[str, Any], event: str
    ) -> dict[str, Any]:
        now, canon_id = utc_now(), str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                """INSERT INTO canon_entries(
                       id, episode_id, project_id, character_id, kind, event, cause,
                       outcome, where_text, scene_numbers_json, created_at)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    canon_id,
                    episode_id,
                    project_id,
                    entry.get("character_id"),
                    str(entry.get("kind") or "event").strip() or "event",
                    event,
                    str(entry.get("cause") or "").strip(),
                    str(entry.get("outcome") or "").strip(),
                    str(entry.get("where") or "").strip(),
                    _dump(list(entry.get("scene_numbers") or [])),
                    now,
                ),
            )
        return self.get_canon_entry(canon_id)  # type: ignore[return-value]

    def get_canon_entry(self, canon_id: str) -> dict[str, Any] | None:
        """Read a single canon entry (used to trace a digest entry back to it)."""
        with self._connection() as conn:
            row = conn.execute("SELECT * FROM canon_entries WHERE id = ?", (canon_id,)).fetchone()
        return self._canon_row(row) if row else None

    def _insert_digest_entry(
        self, episode_id: str, project_id: str, entry: dict[str, Any]
    ) -> dict[str, Any]:
        values = {field: str(entry.get(field) or "").strip() for field in _DIGEST_FIELDS}
        for field, text in values.items():
            if not text:
                raise ValueError(f"Digest entry requires a non-empty '{field}' field (I-17)")

        character_id = str(entry.get("character_id") or "").strip()
        if not character_id:
            raise ValueError("Digest entry requires a character_id")
        self._assert_character_in_project(character_id, project_id)

        source_episode_ids = [str(item) for item in (entry.get("source_episode_ids") or [])]
        source_scene_numbers = [int(number) for number in (entry.get("source_scene_numbers") or [])]
        if not source_scene_numbers:
            raise ValueError(
                "Digest entry requires non-empty source_scene_numbers to trace back to canon (I-14)"
            )
        if not source_episode_ids:
            raise ValueError(
                "Digest entry requires non-empty source_episode_ids to trace back to canon (I-14)"
            )
        self._assert_canon_backed(character_id, episode_id, source_episode_ids, source_scene_numbers)

        now, digest_id = utc_now(), str(uuid.uuid4())
        with self._connection() as conn:
            self._supersede_previous(conn, project_id, character_id, values["event"], now)
            conn.execute(
                """INSERT INTO character_digest_entries(
                       id, project_id, character_id, episode_id, event, cause, outcome,
                       where_text, status, source_episode_ids_json,
                       source_scene_numbers_json, updated_at, created_at)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'current', ?, ?, ?, ?)""",
                (
                    digest_id,
                    project_id,
                    character_id,
                    episode_id,
                    values["event"],
                    values["cause"],
                    values["outcome"],
                    values["where"],
                    _dump(source_episode_ids),
                    _dump(source_scene_numbers),
                    now,
                    now,
                ),
            )
        return self.get_digest_entry(digest_id)  # type: ignore[return-value]

    @staticmethod
    def _supersede_previous(
        conn: sqlite3.Connection,
        project_id: str,
        character_id: str,
        event: str,
        now: str,
    ) -> None:
        """Replace-per-event: the previous 'current' entry for the same event
        becomes 'superseded' instead of being duplicated (D-85)."""
        conn.execute(
            """UPDATE character_digest_entries
               SET status = 'superseded', updated_at = ?
               WHERE project_id = ? AND character_id = ? AND status = 'current' AND event = ?""",
            (now, project_id, character_id, event),
        )

    def _assert_canon_backed(
        self,
        character_id: str,
        episode_id: str,
        source_episode_ids: list[str],
        source_scene_numbers: list[int],
    ) -> None:
        """I-14/D-86: the digest entry must be backed by a real canon entry."""
        known_episodes = set(source_episode_ids)
        if episode_id not in known_episodes:
            raise ValueError(
                "source_episode_ids must include the episode the digest entry belongs to"
            )
        for source_episode_id in known_episodes:
            backed = self.list_canon_entries(
                episode_id=source_episode_id, character_id=character_id
            )
            if not backed:
                raise ValueError(
                    f"Digest entry has no canon entry for character {character_id} "
                    f"in episode {source_episode_id}; write canon first (I-14)"
                )
            if source_episode_id == episode_id:
                scenes = {number for entry in backed for number in entry["scene_numbers"]}
                if not scenes & set(source_scene_numbers):
                    raise ValueError(
                        f"Digest entry scene numbers {sorted(source_scene_numbers)} do not match "
                        f"any canon entry of character {character_id} in episode {source_episode_id}"
                    )

    # --- row mapping ------------------------------------------------------

    @staticmethod
    def _character_row(row: sqlite3.Row) -> dict[str, Any]:
        item = dict(row)
        item["relationships"] = CharacterMemoryMixin._parse_relationships(item.get("relationships_json"))
        item["is_protagonist"] = int(item.get("is_protagonist") or 0)
        item["is_primary_antagonist"] = int(item.get("is_primary_antagonist") or 0)
        return item

    @staticmethod
    def _canon_row(row: sqlite3.Row) -> dict[str, Any]:
        item = dict(row)
        item["where"] = item.get("where_text", "")
        item["scene_numbers"] = _load_list(item.pop("scene_numbers_json", "[]"))
        return item

    @staticmethod
    def _digest_row(row: sqlite3.Row) -> dict[str, Any]:
        item = dict(row)
        item["where"] = item.get("where_text", "")
        item["source_episode_ids"] = _load_list(item.pop("source_episode_ids_json", "[]"))
        item["source_scene_numbers"] = _load_list(item.pop("source_scene_numbers_json", "[]"))
        return item

    def get_digest_entry(self, digest_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            row = conn.execute(
                "SELECT * FROM character_digest_entries WHERE id = ?", (digest_id,)
            ).fetchone()
        return self._digest_row(row) if row else None
