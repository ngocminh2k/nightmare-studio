"""Story library, ingestion, ranking and atomic selection (OpenSpec: reddit-story-library).

Một mixin cho :class:`app.repository.StudioRepository`:

- 7 bảng mới (additive migration): ``stories``, ``story_crawl_runs``,
  ``story_crawl_candidates``, ``story_classifications``,
  ``story_ranking_snapshots``, ``story_ranking_features``, ``story_selections``
  + 2 cột nullable trên ``episodes`` (``story_id``, ``source_type``).
- Mọi ghi chép đều idempotent theo ``canonical_url`` / ``content_hash``.
- Selection dùng transaction IMMEDIATE + conditional UPDATE để hai worker
  không bao giờ nhận cùng một story, kể cả khác production mode.

Module này KHÔNG gọi mạng, không chứa từ khoá nội dung và không tự bịa điểm
YouTube: thiếu evidence thì feature bị đánh dấu missing.
"""

from __future__ import annotations

import hashlib
import json
import re
import sqlite3
import uuid
from datetime import datetime, timedelta, timezone
from typing import Any, Callable
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

from .repository_common import PRODUCTION_MODES, utc_now

# ── Hằng số hợp đồng ─────────────────────────────────────────────────────────

STORY_STATUSES: tuple[str, ...] = (
    "discovered",
    "crawled",
    "classified",
    "eligible",
    "selected",
    "in_production",
    "used",
    "excluded",
    "failed",
)

# Thứ tự lifecycle hợp lệ; transition ngoài bảng bị từ chối.
STORY_TRANSITIONS: dict[str, frozenset[str]] = {
    "discovered": frozenset({"crawled", "excluded", "failed"}),
    "crawled": frozenset({"classified", "excluded", "failed"}),
    "classified": frozenset({"eligible", "excluded", "failed"}),
    "eligible": frozenset({"selected", "excluded", "failed", "classified"}),
    "selected": frozenset({"in_production", "eligible", "excluded", "failed"}),
    "in_production": frozenset({"used", "eligible", "failed", "excluded"}),
    "used": frozenset(),
    "excluded": frozenset({"discovered", "crawled"}),  # cho phép crawl lại sau rule change
    "failed": frozenset({"discovered", "crawled", "eligible", "excluded"}),
}

SOURCE_TYPES: tuple[str, ...] = ("library", "manual", "legacy")

# Tham số crawl mặc định; có thể override qua config của run.
DEFAULT_MAX_BODY_CHARS = 100_000
DEFAULT_MIN_BODY_CHARS = 200
DEFAULT_MAX_ATTEMPTS = 5
DEFAULT_BACKOFF_BASE_SECONDS = 30
DEFAULT_BACKOFF_CAP_SECONDS = 1800

TRACKING_PARAM_PREFIXES = ("utm_",)
TRACKING_PARAM_NAMES = frozenset({"fbclid", "gclid", "ref", "ref_source", "si", "feature"})


class StoryError(ValueError):
    """Lỗi nghiệp vụ story library; ``code`` ổn định cho API/MCP xử lý."""

    def __init__(self, message: str, *, code: str = "story_error", status_code: int = 400) -> None:
        super().__init__(message)
        self.code = code
        self.status_code = status_code


class NoEligibleStoryError(StoryError):
    def __init__(self, reason: str = "no_eligible_story") -> None:
        super().__init__(
            f"Không có story đủ điều kiện để chọn ({reason}).",
            code="no_eligible_story",
            status_code=409,
        )
        self.reason = reason


# ── Canonical URL / hash / thời gian ─────────────────────────────────────────


def canonicalize_url(raw_url: str) -> str:
    """Đưa Reddit URL về một identity duy nhất.

    Bỏ fragment, bỏ tracking params, chuẩn hoá host/scheme, sort query còn lại.
    URL không parse được trả về bản trim — không bịa identity mới.
    """
    url = str(raw_url or "").strip()
    if not url:
        return ""
    try:
        parts = urlsplit(url if "://" in url else f"https://{url}")
    except ValueError:
        return url
    host = (parts.hostname or "").lower()
    if host.startswith("www."):
        host = host[4:]
    if host == "old.reddit.com":
        host = "reddit.com"
    query_pairs = [
        (key, value)
        for key, value in parse_qsl(parts.query, keep_blank_values=True)
        if not key.lower().startswith(TRACKING_PARAM_PREFIXES) and key.lower() not in TRACKING_PARAM_NAMES
    ]
    query_pairs.sort()
    path = re.sub(r"/+$", "", parts.path)
    return urlunsplit(("https", host, path, urlencode(query_pairs), ""))


def content_hash(title: str, text: str) -> str:
    """Hash ổn định của nội dung đã chuẩn hoá (whitespace gọn lại)."""
    normalized = re.sub(r"\s+", " ", f"{title}\n{text}").strip().lower()
    return hashlib.sha256(normalized.encode("utf-8")).hexdigest()


def _parse_iso(value: str | None) -> datetime | None:
    if not value:
        return None
    try:
        return datetime.fromisoformat(value)
    except ValueError:
        return None


def _dumps(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True)


def _loads(value: str | None, fallback: Any) -> Any:
    if not value:
        return fallback
    try:
        return json.loads(value)
    except (TypeError, ValueError):
        return fallback


# ── Feature extraction & scoring (không hardcode từ khoá nội dung) ────────────

SCORING_VERSION = "story-ranking-v1"

# Trọng số mặc định; toàn bộ là cấu hình, không phải từ khoá nội dung.
DEFAULT_WEIGHTS: dict[str, float] = {
    "reddit_score": 0.25,
    "freshness": 0.15,
    "length_fit": 0.10,
    "unused": 0.15,
    "youtube_topic_match": 0.35,
}

# Ngưỡng chuẩn hoá tín hiệu Reddit.
REDDIT_SCORE_FULL = 500.0
FRESHNESS_HALF_LIFE_DAYS = 30.0
LENGTH_IDEAL_MIN = 2_000
LENGTH_IDEAL_MAX = 40_000


def _clamp01(value: float) -> float:
    return max(0.0, min(1.0, value))


def extract_features(
    story: dict[str, Any],
    *,
    learnings: list[dict[str, Any]] | None = None,
    now: datetime | None = None,
) -> tuple[dict[str, float], list[dict[str, Any]], list[str]]:
    """Tính feature từ metadata + channel_learnings.

    Trả về ``(features, evidence, missing)``. Feature thiếu dữ liệu nằm trong
    ``missing`` và KHÔNG được gán giá trị thành công giả.
    """
    now = now or datetime.now(timezone.utc)
    metadata = story.get("source_metadata") or {}
    if isinstance(metadata, str):
        metadata = _loads(metadata, {})
    learnings = learnings or []

    features: dict[str, float] = {}
    evidence: list[dict[str, Any]] = []
    missing: list[str] = []

    # Reddit engagement: upvotes/score hoặc upvote_ratio.
    reddit_score = metadata.get("reddit_score")
    if reddit_score is None:
        reddit_score = metadata.get("score")
    if reddit_score is not None:
        try:
            features["reddit_score"] = _clamp01(float(reddit_score) / REDDIT_SCORE_FULL)
            evidence.append({"feature": "reddit_score", "source": "reddit_metadata", "value": reddit_score})
        except (TypeError, ValueError):
            missing.append("reddit_score")
    else:
        missing.append("reddit_score")

    # Độ mới của bài.
    created_iso = metadata.get("reddit_created_utc") or story.get("discovered_at") or story.get("created_at")
    created_dt = _parse_iso(str(created_iso)) if created_iso else None
    if created_dt is not None:
        if created_dt.tzinfo is None:
            created_dt = created_dt.replace(tzinfo=timezone.utc)
        age_days = max(0.0, (now - created_dt).total_seconds() / 86_400.0)
        features["freshness"] = 0.5 ** (age_days / FRESHNESS_HALF_LIFE_DAYS)
        evidence.append({"feature": "freshness", "age_days": round(age_days, 2), "source": created_iso})
    else:
        missing.append("freshness")

    # Độ dài phù hợp với pipeline (~180–300 scene, không quá ngắn/quá dài).
    text_len = len(str(story.get("content_text") or ""))
    if text_len > 0:
        if LENGTH_IDEAL_MIN <= text_len <= LENGTH_IDEAL_MAX:
            length_fit = 1.0
        elif text_len < LENGTH_IDEAL_MIN:
            length_fit = text_len / LENGTH_IDEAL_MIN
        else:
            length_fit = max(0.2, LENGTH_IDEAL_MAX / text_len)
        features["length_fit"] = _clamp01(length_fit)
        evidence.append({"feature": "length_fit", "content_chars": text_len})
    else:
        missing.append("length_fit")

    # Story chưa từng được dùng cho episode nào.
    features["unused"] = 1.0 if story.get("used_episode_id") in (None, "") else 0.0
    evidence.append({"feature": "unused", "used_episode_id": story.get("used_episode_id") or ""})

    # YouTube learning match theo genre/topic — chỉ dùng evidence thật.
    story_topics = {str(t).lower() for t in (story.get("topics") or [])}
    story_genre = str(story.get("genre") or "").lower()
    match: dict[str, Any] | None = None
    for learning in learnings:
        metrics = learning.get("evidence") or {}
        # ponytail: only explicit numeric YouTube metrics count; extend for new evidence schemas.
        if not isinstance(metrics, dict) or not any(
            isinstance(metrics.get(key), (int, float)) and not isinstance(metrics.get(key), bool)
            for key in ("retention", "ctr", "watch_time")
        ):
            continue
        haystack = " ".join(
            [
                str(learning.get("category") or ""),
                str(learning.get("lesson") or ""),
                _dumps(learning.get("evidence") or {}),
            ]
        ).lower()
        topic_hit = next((topic for topic in story_topics if topic and topic in haystack), None)
        genre_hit = story_genre and story_genre in haystack
        if topic_hit or genre_hit:
            match = {
                "learning_id": learning.get("id"),
                "topic": topic_hit or story_genre,
                "category": learning.get("category"),
                "created_at": learning.get("created_at"),
            }
            break
    if match is not None:
        features["youtube_topic_match"] = 1.0
        evidence.append({"feature": "youtube_topic_match", **match})
    else:
        missing.append("youtube_signal_missing")

    return features, evidence, missing


def score_story(
    story: dict[str, Any],
    *,
    learnings: list[dict[str, Any]] | None = None,
    weights: dict[str, float] | None = None,
    now: datetime | None = None,
) -> dict[str, Any]:
    """Chấm điểm một story; trả về breakdown + missing + version (tái lập được)."""
    effective_weights = {**DEFAULT_WEIGHTS, **(weights or {})}
    features, evidence, missing = extract_features(story, learnings=learnings, now=now)

    breakdown: dict[str, float] = {}
    total_weight = 0.0
    weighted_sum = 0.0
    for name, weight in effective_weights.items():
        if name in features:
            contribution = round(weight * features[name], 6)
            breakdown[name] = contribution
            weighted_sum += contribution
            total_weight += weight
        # Feature missing: trọng số của nó được phân bổ lại cho feature có thật,
        # KHÔNG bị bịa thành 0 điểm tích cực.
    score = round(weighted_sum / total_weight, 6) if total_weight > 0 else 0.0
    return {
        "score": score,
        "features": features,
        "breakdown": breakdown,
        "evidence": evidence,
        "missing": missing,
        "scoring_version": SCORING_VERSION,
        "weights": effective_weights,
    }


# ── Mixin repository ─────────────────────────────────────────────────────────


class StoryLibraryMixin:
    """Story library + crawl runs + classification + ranking + selection."""

    # Được StudioRepository cung cấp qua MRO.
    _connection: Callable[..., Any]
    database_path: Any

    # ── Migration ──────────────────────────────────────────────────────────

    _EPISODE_STORY_COLUMNS: tuple[tuple[str, str], ...] = (
        ("story_id", "TEXT"),
        ("source_type", "TEXT NOT NULL DEFAULT 'legacy'"),
    )

    def migrate_story_library_tables(self, conn: sqlite3.Connection) -> None:
        """Additive migration; DB cũ mở được, episode cũ giữ nguyên dữ liệu."""
        ep_cols = {row[1] for row in conn.execute("PRAGMA table_info(episodes)").fetchall()}
        for name, ddl in self._EPISODE_STORY_COLUMNS:
            if name not in ep_cols:
                conn.execute(f"ALTER TABLE episodes ADD COLUMN {name} {ddl}")

        conn.executescript(
            """
            CREATE TABLE IF NOT EXISTS stories (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                canonical_url TEXT NOT NULL,
                source_url TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                content_text TEXT NOT NULL DEFAULT '',
                content_hash TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT 'reddit',
                subreddit TEXT NOT NULL DEFAULT '',
                author TEXT NOT NULL DEFAULT '',
                source_metadata_json TEXT NOT NULL DEFAULT '{}',
                status TEXT NOT NULL DEFAULT 'discovered',
                lifecycle_reason TEXT NOT NULL DEFAULT '',
                genre TEXT NOT NULL DEFAULT '',
                topics_json TEXT NOT NULL DEFAULT '[]',
                tags_json TEXT NOT NULL DEFAULT '[]',
                used_episode_id TEXT NOT NULL DEFAULT '',
                selected_at TEXT,
                used_at TEXT,
                discovered_at TEXT NOT NULL,
                crawled_at TEXT,
                classified_at TEXT,
                eligible_at TEXT,
                updated_at TEXT NOT NULL,
                UNIQUE(project_id, canonical_url)
            );
            CREATE INDEX IF NOT EXISTS idx_stories_project_status ON stories(project_id, status);
            CREATE INDEX IF NOT EXISTS idx_stories_hash ON stories(project_id, content_hash);
            CREATE INDEX IF NOT EXISTS idx_stories_genre_topic ON stories(genre);

            CREATE TABLE IF NOT EXISTS story_crawl_runs (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                trigger TEXT NOT NULL DEFAULT 'manual',
                status TEXT NOT NULL DEFAULT 'running',
                source_config_json TEXT NOT NULL DEFAULT '{}',
                checkpoint_json TEXT NOT NULL DEFAULT '{}',
                stats_json TEXT NOT NULL DEFAULT '{}',
                error TEXT NOT NULL DEFAULT '',
                started_at TEXT NOT NULL,
                finished_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_crawl_runs_project ON story_crawl_runs(project_id, started_at);

            CREATE TABLE IF NOT EXISTS story_crawl_candidates (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES story_crawl_runs(id) ON DELETE CASCADE,
                story_id TEXT REFERENCES stories(id) ON DELETE SET NULL,
                canonical_url TEXT NOT NULL DEFAULT '',
                source_url TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'pending',
                attempt_count INTEGER NOT NULL DEFAULT 0,
                error_code TEXT NOT NULL DEFAULT '',
                error_message TEXT NOT NULL DEFAULT '',
                next_retry_at TEXT,
                raw_metadata_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(run_id, canonical_url)
            );
            CREATE INDEX IF NOT EXISTS idx_crawl_candidates_run ON story_crawl_candidates(run_id, status);
            CREATE INDEX IF NOT EXISTS idx_crawl_candidates_retry
                ON story_crawl_candidates(status, next_retry_at);

            CREATE TABLE IF NOT EXISTS story_classifications (
                id TEXT PRIMARY KEY,
                story_id TEXT NOT NULL REFERENCES stories(id) ON DELETE CASCADE,
                genre TEXT NOT NULL DEFAULT '',
                topics_json TEXT NOT NULL DEFAULT '[]',
                tags_json TEXT NOT NULL DEFAULT '[]',
                classifier_source TEXT NOT NULL DEFAULT '',
                confidence REAL NOT NULL DEFAULT 0.0,
                taxonomy_version TEXT NOT NULL DEFAULT '',
                raw_result_json TEXT NOT NULL DEFAULT '{}',
                needs_review INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                UNIQUE(story_id, taxonomy_version, classifier_source)
            );
            CREATE INDEX IF NOT EXISTS idx_classifications_story ON story_classifications(story_id, created_at);

            CREATE TABLE IF NOT EXISTS story_ranking_snapshots (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                story_id TEXT NOT NULL REFERENCES stories(id) ON DELETE CASCADE,
                scoring_version TEXT NOT NULL,
                score REAL NOT NULL,
                rank_position INTEGER NOT NULL DEFAULT 0,
                breakdown_json TEXT NOT NULL DEFAULT '{}',
                evidence_json TEXT NOT NULL DEFAULT '[]',
                missing_json TEXT NOT NULL DEFAULT '[]',
                confidence REAL NOT NULL DEFAULT 0.0,
                exclusion_reason TEXT NOT NULL DEFAULT '',
                strategy_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                UNIQUE(id, story_id)
            );
            CREATE INDEX IF NOT EXISTS idx_ranking_story ON story_ranking_snapshots(story_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_ranking_project_score
                ON story_ranking_snapshots(project_id, scoring_version, score DESC);

            CREATE TABLE IF NOT EXISTS story_ranking_features (
                id TEXT PRIMARY KEY,
                snapshot_id TEXT NOT NULL REFERENCES story_ranking_snapshots(id) ON DELETE CASCADE,
                feature_name TEXT NOT NULL,
                feature_value REAL NOT NULL,
                evidence_ref_json TEXT NOT NULL DEFAULT '{}',
                missing INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                UNIQUE(snapshot_id, feature_name)
            );

            CREATE TABLE IF NOT EXISTS story_selections (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                story_id TEXT NOT NULL REFERENCES stories(id) ON DELETE CASCADE,
                production_mode TEXT NOT NULL,
                trigger TEXT NOT NULL DEFAULT 'manual',
                actor TEXT NOT NULL DEFAULT '',
                rationale TEXT NOT NULL DEFAULT '',
                ranking_snapshot_id TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'reserved',
                episode_id TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                released_at TEXT
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_selections_active_story
                ON story_selections(story_id) WHERE status IN ('reserved', 'linked');
            CREATE INDEX IF NOT EXISTS idx_selections_project_mode
                ON story_selections(project_id, production_mode, status);
            CREATE INDEX IF NOT EXISTS idx_selections_episode ON story_selections(episode_id);
            """
        )

    # ── Story CRUD / ingest idempotent ──────────────────────────────────────

    @staticmethod
    def _story_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["source_metadata"] = _loads(item.pop("source_metadata_json", None), {})
        item["topics"] = _loads(item.pop("topics_json", None), [])
        item["tags"] = _loads(item.pop("tags_json", None), [])
        return item

    def get_story(self, story_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            return self._story_row(conn.execute("SELECT * FROM stories WHERE id = ?", (story_id,)).fetchone())

    def get_story_by_url(self, project_id: str, url: str) -> dict[str, Any] | None:
        canonical = canonicalize_url(url)
        with self._connection() as conn:
            return self._story_row(
                conn.execute(
                    "SELECT * FROM stories WHERE project_id = ? AND canonical_url = ?",
                    (project_id, canonical),
                ).fetchone()
            )

    def _find_duplicate(
        self, conn: sqlite3.Connection, project_id: str, canonical: str, digest: str
    ) -> sqlite3.Row | None:
        row = conn.execute(
            "SELECT * FROM stories WHERE project_id = ? AND canonical_url = ?",
            (project_id, canonical),
        ).fetchone()
        if row is not None:
            return row
        if digest:
            return conn.execute(
                "SELECT * FROM stories WHERE project_id = ? AND content_hash = ? AND content_hash <> ''",
                (project_id, digest),
            ).fetchone()
        return None

    def upsert_story_candidate(
        self,
        project_id: str,
        *,
        url: str,
        title: str = "",
        text: str = "",
        source: str = "reddit",
        subreddit: str = "",
        author: str = "",
        metadata: dict[str, Any] | None = None,
        status: str = "discovered",
        min_body_chars: int = DEFAULT_MIN_BODY_CHARS,
        max_body_chars: int = DEFAULT_MAX_BODY_CHARS,
    ) -> tuple[dict[str, Any], bool]:
        """Upsert một candidate; trả về ``(story, created)``.

        Trùng canonical URL hoặc content hash → trả record cũ với
        ``created=False`` và gộp metadata mới (không tạo bản ghi thứ hai).
        Nội dung quá ngắn/dài bị đánh dấu ``excluded``/``failed`` nhưng vẫn lưu
        để có audit và không bị crawl lại mãi.
        """
        if not self.get_project(project_id):
            raise StoryError("Project không tồn tại", code="project_not_found", status_code=404)
        if status not in STORY_STATUSES:
            raise StoryError(f"Status không hợp lệ: {status!r}", code="invalid_status")
        canonical = canonicalize_url(url)
        if not canonical:
            raise StoryError("Candidate thiếu URL hợp lệ", code="invalid_url")

        body = str(text or "")[:max_body_chars]
        digest = content_hash(title, body) if (title or body) else ""
        now = utc_now()
        metadata_json = _dumps(metadata or {})

        rejection = ""
        if body and len(body.strip()) < min_body_chars:
            rejection = f"content_too_short:{len(body.strip())}<{min_body_chars}"
        if len(str(text or "")) > max_body_chars:
            rejection = f"content_truncated_to_{max_body_chars}_chars"

        with self._connection() as conn:
            existing = self._find_duplicate(conn, project_id, canonical, digest)
            if existing is not None:
                story_id = existing["id"]
                merged_meta = {**_loads(existing["source_metadata_json"], {}), **(metadata or {})}
                conn.execute(
                    """UPDATE stories SET
                           source_url = CASE WHEN source_url = '' THEN ? ELSE source_url END,
                           title = CASE WHEN title = '' THEN ? ELSE title END,
                           content_text = CASE WHEN content_text = '' THEN ? ELSE content_text END,
                           content_hash = CASE WHEN content_hash = '' THEN ? ELSE content_hash END,
                           subreddit = CASE WHEN subreddit = '' THEN ? ELSE subreddit END,
                           author = CASE WHEN author = '' THEN ? ELSE author END,
                           source_metadata_json = ?,
                           updated_at = ?
                       WHERE id = ?""",
                    (
                        str(url or ""), title, body, digest, subreddit, author,
                        _dumps(merged_meta), now, story_id,
                    ),
                )
                row = conn.execute("SELECT * FROM stories WHERE id = ?", (story_id,)).fetchone()
                return self._story_row(row), False  # type: ignore[return-value]

            story_id = str(uuid.uuid4())
            initial_status = status
            reason = ""
            if rejection and "too_short" in rejection:
                initial_status = "excluded"
                reason = rejection
            conn.execute(
                """INSERT INTO stories(
                       id, project_id, canonical_url, source_url, title, content_text,
                       content_hash, source, subreddit, author, source_metadata_json,
                       status, lifecycle_reason, discovered_at, crawled_at, updated_at
                   ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    story_id, project_id, canonical, str(url or ""), title, body,
                    digest, source, subreddit, author, metadata_json,
                    initial_status, reason, now,
                    now if initial_status in {"crawled", "classified", "eligible"} else None,
                    now,
                ),
            )
            if rejection and "truncated" in rejection and initial_status not in {"excluded", "failed"}:
                conn.execute(
                    "UPDATE stories SET lifecycle_reason = ?, updated_at = ? WHERE id = ?",
                    (rejection, now, story_id),
                )
            row = conn.execute("SELECT * FROM stories WHERE id = ?", (story_id,)).fetchone()
        return self._story_row(row), True  # type: ignore[return-value]

    def transition_story(
        self, story_id: str, target_status: str, *, reason: str = ""
    ) -> dict[str, Any]:
        """Chuyển lifecycle có kiểm tra bảng transition; giữ reason + timestamp."""
        if target_status not in STORY_STATUSES:
            raise StoryError(f"Status không hợp lệ: {target_status!r}", code="invalid_status")
        with self._connection() as conn:
            row = conn.execute("SELECT * FROM stories WHERE id = ?", (story_id,)).fetchone()
            if row is None:
                raise StoryError("Story không tồn tại", code="story_not_found", status_code=404)
            current = row["status"]
            if target_status != current and target_status not in STORY_TRANSITIONS.get(current, frozenset()):
                raise StoryError(
                    f"Không thể chuyển story từ {current} sang {target_status}",
                    code="invalid_transition",
                    status_code=409,
                )
            now = utc_now()
            timestamp_cols = {
                "crawled": "crawled_at",
                "classified": "classified_at",
                "eligible": "eligible_at",
                "selected": "selected_at",
                "used": "used_at",
            }
            sets = ["status = ?", "lifecycle_reason = ?", "updated_at = ?"]
            params: list[Any] = [target_status, reason, now]
            if target_status in timestamp_cols:
                sets.append(f"{timestamp_cols[target_status]} = ?")
                params.append(now)
            if target_status == "used":
                episode_id = row["used_episode_id"] or ""
                if not episode_id:
                    sel = conn.execute(
                        "SELECT episode_id FROM story_selections WHERE story_id = ? AND status = 'linked' ORDER BY created_at DESC LIMIT 1",
                        (story_id,),
                    ).fetchone()
                    episode_id = sel["episode_id"] if sel else ""
                sets.append("used_episode_id = ?")
                params.append(episode_id)
            params.append(story_id)
            conn.execute(f"UPDATE stories SET {', '.join(sets)} WHERE id = ?", params)
            updated = conn.execute("SELECT * FROM stories WHERE id = ?", (story_id,)).fetchone()
        return self._story_row(updated)  # type: ignore[return-value]

    def list_stories(
        self,
        project_id: str | None = None,
        *,
        status: str | None = None,
        source: str | None = None,
        discovered_after: str | None = None,
        discovered_before: str | None = None,
        genre: str | None = None,
        topic: str | None = None,
        tag: str | None = None,
        search: str | None = None,
        production_mode: str | None = None,
        eligible_only: bool = False,
        limit: int = 50,
        offset: int = 0,
    ) -> list[dict[str, Any]]:
        """Lọc/phân trang story; kèm ranking mới nhất và exclusion reason."""
        clauses: list[str] = []
        params: list[Any] = []
        if project_id:
            clauses.append("s.project_id = ?")
            params.append(project_id)
        if status:
            clauses.append("s.status = ?")
            params.append(status)
        if source:
            clauses.append("s.source = ?")
            params.append(source)
        if discovered_after:
            clauses.append("s.discovered_at >= ?")
            params.append(discovered_after)
        if discovered_before:
            clauses.append("s.discovered_at <= ?")
            params.append(discovered_before)
        if genre:
            clauses.append("LOWER(s.genre) = LOWER(?)")
            params.append(genre)
        if topic:
            clauses.append("EXISTS (SELECT 1 FROM json_each(s.topics_json) WHERE LOWER(value) = LOWER(?))")
            params.append(topic)
        if tag:
            clauses.append("EXISTS (SELECT 1 FROM json_each(s.tags_json) WHERE LOWER(value) = LOWER(?))")
            params.append(tag)
        if search:
            clauses.append("(s.title LIKE ? OR s.content_text LIKE ?)")
            like = f"%{search}%"
            params.extend([like, like])
        if eligible_only:
            clauses.append("s.status = 'eligible' AND TRIM(s.content_text) <> '' AND s.used_episode_id = ''")
            clauses.append(
                "NOT EXISTS (SELECT 1 FROM story_selections sel WHERE sel.story_id = s.id AND sel.status IN ('reserved','linked'))"
            )
        where = f"WHERE {' AND '.join(clauses)}" if clauses else ""
        limit = max(1, min(int(limit or 50), 200))
        offset = max(0, int(offset or 0))

        with self._connection() as conn:
            rows = conn.execute(
                f"""SELECT s.*,
                           rs.score AS ranking_score,
                           rs.rank_position AS ranking_position,
                           rs.scoring_version AS scoring_version,
                           rs.missing_json AS ranking_missing_json,
                           rs.exclusion_reason AS exclusion_reason,
                           sel.production_mode AS reserved_for_mode,
                           sel.status AS selection_status
                    FROM stories s
                    LEFT JOIN story_ranking_snapshots rs ON rs.id = (
                        SELECT r2.id FROM story_ranking_snapshots r2
                        WHERE r2.story_id = s.id ORDER BY r2.created_at DESC, r2.rowid DESC LIMIT 1
                    )
                    LEFT JOIN story_selections sel ON sel.story_id = s.id
                        AND sel.status IN ('reserved','linked')
                    {where}
                    ORDER BY COALESCE(rs.score, -1) DESC, s.updated_at DESC
                    LIMIT ? OFFSET ?""",
                (*params, limit, offset),
            ).fetchall()
        result: list[dict[str, Any]] = []
        for row in rows:
            item = self._story_row(row)
            if item is None:
                continue
            item["ranking_score"] = row["ranking_score"]
            item["ranking_position"] = row["ranking_position"]
            item["scoring_version"] = row["scoring_version"]
            item["ranking_missing"] = _loads(row["ranking_missing_json"], [])
            with self._connection() as conn:
                item["exclusion_reason"] = self._exclusion_reason(conn, item)
            item["reserved_for_mode"] = row["reserved_for_mode"] or ""
            item["selection_status"] = row["selection_status"] or ""
            result.append(item)
        return result

    # ── Crawl runs / candidates ─────────────────────────────────────────────

    def create_crawl_run(
        self,
        project_id: str,
        *,
        trigger: str = "manual",
        config: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        if not self.get_project(project_id):
            raise StoryError("Project không tồn tại", code="project_not_found", status_code=404)
        run_id = str(uuid.uuid4())
        now = utc_now()
        with self._connection() as conn:
            conn.execute(
                """INSERT INTO story_crawl_runs(
                       id, project_id, trigger, status, source_config_json,
                       checkpoint_json, stats_json, started_at
                   ) VALUES (?, ?, ?, 'running', ?, '{}', '{}', ?)""",
                (run_id, project_id, trigger, _dumps(config or {}), now),
            )
            row = conn.execute("SELECT * FROM story_crawl_runs WHERE id = ?", (run_id,)).fetchone()
        return self._crawl_run_row(row)  # type: ignore[return-value]

    @staticmethod
    def _crawl_run_row(row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        item = dict(row)
        item["source_config"] = _loads(item.pop("source_config_json", None), {})
        item["checkpoint"] = _loads(item.pop("checkpoint_json", None), {})
        item["stats"] = _loads(item.pop("stats_json", None), {})
        return item

    def get_crawl_run(self, run_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            return self._crawl_run_row(
                conn.execute("SELECT * FROM story_crawl_runs WHERE id = ?", (run_id,)).fetchone()
            )

    def list_crawl_runs(self, project_id: str | None = None, *, limit: int = 30) -> list[dict[str, Any]]:
        query = "SELECT * FROM story_crawl_runs"
        params: list[Any] = []
        if project_id:
            query += " WHERE project_id = ?"
            params.append(project_id)
        query += " ORDER BY started_at DESC LIMIT ?"
        params.append(max(1, min(int(limit), 100)))
        with self._connection() as conn:
            rows = conn.execute(query, params).fetchall()
        return [self._crawl_run_row(row) for row in rows if row is not None]  # type: ignore[misc]

    def update_crawl_run(
        self,
        run_id: str,
        *,
        status: str | None = None,
        checkpoint: dict[str, Any] | None = None,
        stats: dict[str, Any] | None = None,
        error: str | None = None,
        finish: bool = False,
    ) -> dict[str, Any] | None:
        sets: list[str] = []
        params: list[Any] = []
        if status is not None:
            sets.append("status = ?")
            params.append(status)
        if checkpoint is not None:
            sets.append("checkpoint_json = ?")
            params.append(_dumps(checkpoint))
        if stats is not None:
            sets.append("stats_json = ?")
            params.append(_dumps(stats))
        if error is not None:
            sets.append("error = ?")
            params.append(error)
        if finish:
            sets.append("finished_at = ?")
            params.append(utc_now())
        if not sets:
            return self.get_crawl_run(run_id)
        params.append(run_id)
        with self._connection() as conn:
            conn.execute(f"UPDATE story_crawl_runs SET {', '.join(sets)} WHERE id = ?", params)
            row = conn.execute("SELECT * FROM story_crawl_runs WHERE id = ?", (run_id,)).fetchone()
        return self._crawl_run_row(row)

    def upsert_crawl_candidate(
        self,
        run_id: str,
        *,
        url: str,
        title: str = "",
        metadata: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        canonical = canonicalize_url(url)
        if not canonical:
            raise StoryError("Candidate thiếu URL", code="invalid_url")
        now = utc_now()
        candidate_id = str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                """INSERT INTO story_crawl_candidates(
                       id, run_id, canonical_url, source_url, title, status,
                       raw_metadata_json, created_at, updated_at
                   ) VALUES (?, ?, ?, ?, ?, 'pending', ?, ?, ?)
                   ON CONFLICT(run_id, canonical_url) DO UPDATE SET
                       title = CASE WHEN title = '' THEN excluded.title ELSE title END,
                       updated_at = excluded.updated_at""",
                (candidate_id, run_id, canonical, str(url or ""), title, _dumps(metadata or {}), now, now),
            )
            row = conn.execute(
                "SELECT * FROM story_crawl_candidates WHERE run_id = ? AND canonical_url = ?",
                (run_id, canonical),
            ).fetchone()
        return dict(row)  # type: ignore[arg-type]

    def record_candidate_attempt(
        self,
        candidate_id: str,
        *,
        story_id: str | None = None,
        status: str,
        error_code: str = "",
        error_message: str = "",
        retryable: bool = False,
        max_attempts: int = DEFAULT_MAX_ATTEMPTS,
        backoff_base: int = DEFAULT_BACKOFF_BASE_SECONDS,
        backoff_cap: int = DEFAULT_BACKOFF_CAP_SECONDS,
    ) -> dict[str, Any]:
        """Ghi kết quả một lần thử; retryable → next_retry_at với exponential backoff."""
        now_dt = datetime.now(timezone.utc)
        now = utc_now()
        with self._connection() as conn:
            row = conn.execute(
                "SELECT * FROM story_crawl_candidates WHERE id = ?", (candidate_id,)
            ).fetchone()
            if row is None:
                raise StoryError("Candidate không tồn tại", code="candidate_not_found", status_code=404)
            attempts = int(row["attempt_count"]) + 1
            next_retry = None
            final_status = status
            if retryable and attempts < max_attempts:
                delay = min(backoff_cap, backoff_base * (2 ** (attempts - 1)))
                next_retry = (now_dt + timedelta(seconds=delay)).isoformat(timespec="seconds")
                final_status = "retry_wait"
            elif retryable or status in {"failed", "error"}:
                # Hết lần thử hoặc lỗi terminal → failed, không retry vô hạn.
                final_status = "failed"
            conn.execute(
                """UPDATE story_crawl_candidates SET
                       story_id = COALESCE(?, story_id),
                       status = ?, attempt_count = ?, error_code = ?, error_message = ?,
                       next_retry_at = ?, updated_at = ?
                   WHERE id = ?""",
                (
                    story_id, final_status, attempts, error_code, error_message[:2000],
                    next_retry, now, candidate_id,
                ),
            )
            updated = conn.execute(
                "SELECT * FROM story_crawl_candidates WHERE id = ?", (candidate_id,)
            ).fetchone()
        return dict(updated)  # type: ignore[arg-type]

    def list_due_candidates(self, run_id: str | None = None, *, limit: int = 50) -> list[dict[str, Any]]:
        """Candidate pending hoặc đến giờ retry; run_id=None lấy mọi run."""
        now = utc_now()
        clauses = ["status IN ('pending', 'retry_wait')", "(next_retry_at IS NULL OR next_retry_at <= ?)"]
        params: list[Any] = [now]
        if run_id:
            clauses.append("run_id = ?")
            params.append(run_id)
        params.append(max(1, min(int(limit), 500)))
        with self._connection() as conn:
            rows = conn.execute(
                f"""SELECT * FROM story_crawl_candidates
                    WHERE {' AND '.join(clauses)}
                    ORDER BY created_at LIMIT ?""",
                params,
            ).fetchall()
        return [dict(row) for row in rows]

    # ── Classification ──────────────────────────────────────────────────────

    def save_classification(
        self,
        story_id: str,
        *,
        genre: str = "",
        topics: list[str] | None = None,
        tags: list[str] | None = None,
        classifier_source: str = "manual",
        confidence: float = 0.0,
        taxonomy_version: str = "taxonomy-v1",
        raw_result: dict[str, Any] | None = None,
        needs_review: bool = False,
    ) -> dict[str, Any]:
        story = self.get_story(story_id)
        if story is None:
            raise StoryError("Story không tồn tại", code="story_not_found", status_code=404)
        confidence = max(0.0, min(1.0, float(confidence)))
        low_confidence = confidence < 0.5
        review = 1 if (needs_review or low_confidence or classifier_source == "error") else 0
        now = utc_now()
        record_id = str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute(
                """INSERT INTO story_classifications(
                       id, story_id, genre, topics_json, tags_json, classifier_source,
                       confidence, taxonomy_version, raw_result_json, needs_review, created_at
                   ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                   ON CONFLICT(story_id, taxonomy_version, classifier_source) DO UPDATE SET
                       genre = excluded.genre,
                       topics_json = excluded.topics_json,
                       tags_json = excluded.tags_json,
                       confidence = excluded.confidence,
                       raw_result_json = excluded.raw_result_json,
                       needs_review = excluded.needs_review,
                       created_at = excluded.created_at""",
                (
                    record_id, story_id, genre, _dumps(topics or []), _dumps(tags or []),
                    classifier_source, confidence, taxonomy_version,
                    _dumps(raw_result or {}), review, now,
                ),
            )
            conn.execute(
                """UPDATE stories SET
                       genre = ?, topics_json = ?, tags_json = ?,
                       status = CASE WHEN status IN ('crawled','discovered') THEN 'classified' ELSE status END,
                       lifecycle_reason = ?,
                       classified_at = ?, updated_at = ?
                   WHERE id = ?""",
                (
                    genre, _dumps(topics or []), _dumps(tags or []),
                    "low_confidence_or_error" if review else "",
                    now, now, story_id,
                ),
            )
            row = conn.execute("SELECT * FROM story_classifications WHERE story_id = ? ORDER BY created_at DESC LIMIT 1", (story_id,)).fetchone()
        item = dict(row)  # type: ignore[arg-type]
        item["topics"] = _loads(item.pop("topics_json", None), [])
        item["tags"] = _loads(item.pop("tags_json", None), [])
        item["raw_result"] = _loads(item.pop("raw_result_json", None), {})
        return item

    # ── Ranking ─────────────────────────────────────────────────────────────

    def rank_stories(
        self,
        project_id: str,
        *,
        story_ids: list[str] | None = None,
        weights: dict[str, float] | None = None,
        strategy: dict[str, Any] | None = None,
        learnings: list[dict[str, Any]] | None = None,
    ) -> list[dict[str, Any]]:
        """Tạo snapshot ranking versioned cho các story eligible/crawled.

        Snapshot cũ KHÔNG bị ghi đè: mỗi lần rank tạo bản ghi mới. Trả về danh
        sách snapshot đã lưu kèm rank_position.
        """
        if not self.get_project(project_id):
            raise StoryError("Project không tồn tại", code="project_not_found", status_code=404)
        if learnings is None:
            learnings = self.list_channel_learnings(project_id=project_id, limit=100)  # type: ignore[attr-defined]

        clauses = ["s.project_id = ?", "s.status NOT IN ('used','excluded','failed')"]
        params: list[Any] = [project_id]
        if story_ids:
            placeholders = ",".join("?" for _ in story_ids)
            clauses.append(f"s.id IN ({placeholders})")
            params.extend(story_ids)
        with self._connection() as conn:
            rows = conn.execute(
                f"SELECT * FROM stories s WHERE {' AND '.join(clauses)} ORDER BY s.updated_at",
                params,
            ).fetchall()

        now = utc_now()
        snapshots: list[dict[str, Any]] = []
        scored: list[tuple[float, str, dict[str, Any], dict[str, Any]]] = []
        with self._connection() as conn:
            for row in rows:
                story = self._story_row(row)
                if story is None:
                    continue
                result = score_story(story, learnings=learnings, weights=weights)
                exclusion = self._exclusion_reason(conn, story)
                scored.append((result["score"], story["id"], story, result | {"exclusion_reason": exclusion}))

        scored.sort(key=lambda item: item[0], reverse=True)
        with self._connection() as conn:
            for position, (score, story_id, story, result) in enumerate(scored, start=1):
                snapshot_id = str(uuid.uuid4())
                exclusion = result.get("exclusion_reason", "")
                conn.execute(
                    """INSERT INTO story_ranking_snapshots(
                           id, project_id, story_id, scoring_version, score, rank_position,
                           breakdown_json, evidence_json, missing_json, confidence,
                           exclusion_reason, strategy_json, created_at
                       ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                    (
                        snapshot_id, project_id, story_id, result["scoring_version"], score,
                        position if not exclusion else 0,
                        _dumps(result["breakdown"]), _dumps(result["evidence"]),
                        _dumps(result["missing"]),
                        self._confidence_from_missing(result["missing"]),
                        exclusion, _dumps(strategy or {}), now,
                    ),
                )
                for feature_name, feature_value in result["features"].items():
                    is_missing = feature_name in result["missing"] or (
                        feature_name == "youtube_topic_match" and "youtube_signal_missing" in result["missing"]
                    )
                    evidence_ref = next(
                        (ev for ev in result["evidence"] if ev.get("feature") == feature_name),
                        {},
                    )
                    conn.execute(
                        """INSERT INTO story_ranking_features(
                               id, snapshot_id, feature_name, feature_value,
                               evidence_ref_json, missing, created_at
                           ) VALUES (?, ?, ?, ?, ?, ?, ?)""",
                        (
                            str(uuid.uuid4()), snapshot_id, feature_name, float(feature_value),
                            _dumps(evidence_ref), 1 if is_missing else 0, now,
                        ),
                    )
                snapshots.append(
                    {
                        "id": snapshot_id,
                        "story_id": story_id,
                        "score": score,
                        "rank_position": position if not exclusion else 0,
                        "exclusion_reason": exclusion,
                        **{k: result[k] for k in ("breakdown", "evidence", "missing", "scoring_version", "weights")},
                    }
                )
        return snapshots

    @staticmethod
    def _confidence_from_missing(missing: list[str]) -> float:
        """Confidence giảm khi thiếu evidence; không bao giờ giả định đủ."""
        if not missing:
            return 1.0
        return max(0.2, 1.0 - 0.15 * len(missing))

    def _exclusion_reason(self, conn: sqlite3.Connection, story: dict[str, Any]) -> str:
        status = story.get("status")
        if status == "excluded":
            return str(story.get("lifecycle_reason") or "story_excluded")
        if status == "used" or story.get("used_episode_id"):
            return "already_used"
        if not str(story.get("content_text") or "").strip():
            return "missing_content"
        if status in {"discovered", "crawled", "classified", "failed"}:
            return f"not_eligible_status:{status}"
        reserved = conn.execute(
            "SELECT 1 FROM story_selections WHERE story_id = ? AND status IN ('reserved','linked') LIMIT 1",
            (story["id"],),
        ).fetchone()
        if reserved is not None:
            return "reserved_by_selection"
        return ""

    def latest_ranking(self, project_id: str, *, limit: int = 50) -> list[dict[str, Any]]:
        with self._connection() as conn:
            rows = conn.execute(
                """SELECT rs.*, s.title, s.canonical_url, s.status AS story_status, s.genre, s.topics_json
                   FROM story_ranking_snapshots rs
                   JOIN stories s ON s.id = rs.story_id
                   WHERE rs.project_id = ? AND rs.id IN (
                       SELECT r2.id FROM story_ranking_snapshots r2
                       WHERE r2.project_id = rs.project_id AND r2.story_id = rs.story_id
                       ORDER BY r2.created_at DESC, r2.rowid DESC LIMIT 1
                   )
                   ORDER BY rs.rank_position ASC, rs.score DESC LIMIT ?""",
                (project_id, max(1, min(int(limit), 200))),
            ).fetchall()
        out: list[dict[str, Any]] = []
        for row in rows:
            item = dict(row)
            item["breakdown"] = _loads(item.pop("breakdown_json", None), {})
            item["evidence"] = _loads(item.pop("evidence_json", None), [])
            item["missing"] = _loads(item.pop("missing_json", None), [])
            item["strategy"] = _loads(item.pop("strategy_json", None), {})
            item["topics"] = _loads(item.pop("topics_json", None), [])
            out.append(item)
        return out

    # ── Atomic selection ────────────────────────────────────────────────────

    def select_next_story(
        self,
        project_id: str,
        *,
        production_mode: str,
        trigger: str = "manual",
        actor: str = "",
        rationale: str = "",
        story_id: str | None = None,
        strategy: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Chọn story nguyên tử, idempotent cho mọi production mode.

        - ``story_id`` chỉ định: khóa đúng story đó (phải eligible, cùng project,
          chưa bị giữ). Không chỉ định: lấy story rank cao nhất.
        - Transaction IMMEDIATE + conditional UPDATE để hai worker không nhận
          cùng story; reservation gắn với ``production_mode`` nhưng unique theo
          ``story_id`` nên các mode không bao giờ dùng chung một story.
        - Ghi selection history với trigger/actor/rationale/snapshot.
        """
        mode = str(production_mode or "").strip().lower()
        if mode not in PRODUCTION_MODES:
            raise StoryError(
                f"production_mode phải là một trong {PRODUCTION_MODES}",
                code="invalid_mode",
                status_code=422,
            )
        if trigger not in {"manual", "scheduled", "api", "mcp"}:
            trigger = "manual"
        if not self.get_project(project_id):
            raise StoryError("Project không tồn tại", code="project_not_found", status_code=404)

        with self._connection() as conn:
            conn.execute("BEGIN IMMEDIATE")
            try:
                if story_id:
                    row = conn.execute(
                        "SELECT * FROM stories WHERE id = ? AND project_id = ?",
                        (story_id, project_id),
                    ).fetchone()
                    if row is None:
                        raise StoryError(
                            "Story không tồn tại hoặc khác project",
                            code="story_not_found",
                            status_code=404,
                        )
                    exclusion = self._exclusion_reason(conn, dict(row))
                    if exclusion:
                        raise StoryError(
                            f"Story không thể chọn: {exclusion}",
                            code="story_not_selectable",
                            status_code=409,
                        )
                    candidate = row
                else:
                    candidate = conn.execute(
                        """SELECT s.* FROM stories s
                           WHERE s.project_id = ? AND s.status = 'eligible'
                             AND TRIM(s.content_text) <> '' AND s.used_episode_id = ''
                             AND NOT EXISTS (
                                 SELECT 1 FROM story_selections sel
                                 WHERE sel.story_id = s.id AND sel.status IN ('reserved','linked')
                             )
                           ORDER BY (
                               SELECT rs.score FROM story_ranking_snapshots rs
                               WHERE rs.story_id = s.id
                               ORDER BY rs.created_at DESC, rs.rowid DESC LIMIT 1
                           ) DESC, s.updated_at ASC
                           LIMIT 1""",
                        (project_id,),
                    ).fetchone()
                    if candidate is None:
                        reason = self._diagnose_no_candidate(conn, project_id)
                        raise NoEligibleStoryError(reason)

                chosen_id = candidate["id"]
                # Conditional claim: chỉ thành công khi chưa có reservation active.
                now = utc_now()
                selection_id = str(uuid.uuid4())
                snapshot_row = conn.execute(
                    """SELECT id FROM story_ranking_snapshots
                       WHERE story_id = ? ORDER BY created_at DESC, rowid DESC LIMIT 1""",
                    (chosen_id,),
                ).fetchone()
                snapshot_id = snapshot_row["id"] if snapshot_row else ""

                conn.execute(
                    """INSERT INTO story_selections(
                           id, project_id, story_id, production_mode, trigger, actor,
                           rationale, ranking_snapshot_id, status, created_at
                       ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'reserved', ?)""",
                    (
                        selection_id, project_id, chosen_id, mode, trigger, actor,
                        rationale, snapshot_id, now,
                    ),
                )
                updated = conn.execute(
                    """UPDATE stories SET status = 'selected', selected_at = ?, updated_at = ?,
                           lifecycle_reason = ?
                       WHERE id = ? AND status IN ('eligible','selected')
                         AND NOT EXISTS (
                             SELECT 1 FROM story_selections sel
                             WHERE sel.story_id = stories.id AND sel.id <> ?
                               AND sel.status IN ('reserved','linked')
                         )""",
                    (now, now, f"reserved_for_{mode}", chosen_id, selection_id),
                )
                if updated.rowcount == 0:
                    # Worker khác vừa giành story này — rollback và báo no-eligible.
                    raise NoEligibleStoryError("story_claimed_by_another_worker")
                conn.execute("COMMIT")
            except StoryError:
                conn.execute("ROLLBACK")
                raise
            except sqlite3.Error:
                conn.execute("ROLLBACK")
                raise

        story = self.get_story(chosen_id)
        selection = self.get_selection(selection_id)
        return {"story": story, "selection": selection}

    def _diagnose_no_candidate(self, conn: sqlite3.Connection, project_id: str) -> str:
        row = conn.execute(
            """SELECT
                   SUM(CASE WHEN status = 'used' THEN 1 ELSE 0 END) AS used_count,
                   SUM(CASE WHEN status = 'excluded' THEN 1 ELSE 0 END) AS excluded_count,
                   SUM(CASE WHEN status IN ('discovered','crawled','classified','failed') THEN 1 ELSE 0 END) AS not_ready_count,
                   SUM(CASE WHEN status = 'eligible' THEN 1 ELSE 0 END) AS eligible_count,
                   COUNT(*) AS total
               FROM stories WHERE project_id = ?""",
            (project_id,),
        ).fetchone()
        if row is None or not row["total"]:
            return "library_empty"
        if row["eligible_count"] and row["eligible_count"] > 0:
            return "all_eligible_reserved"
        if row["not_ready_count"]:
            return "stories_not_classified_or_ranked"
        if row["excluded_count"]:
            return "all_excluded"
        if row["used_count"]:
            return "all_used"
        return "no_eligible_story"

    def create_episode_from_story(
        self, project_id: str, story_id: str, *, production_mode: str,
        trigger: str = "manual", actor: str = "", rationale: str = "",
    ) -> dict[str, Any]:
        """Atomically claim a story, snapshot it, and create its episode."""
        if production_mode not in PRODUCTION_MODES:
            raise StoryError("Invalid production mode", code="invalid_mode", status_code=422)
        now, episode_id, selection_id = utc_now(), str(uuid.uuid4()), str(uuid.uuid4())
        with self._connection() as conn:
            conn.execute("BEGIN IMMEDIATE")
            row = conn.execute(
                "SELECT * FROM stories WHERE id = ? AND project_id = ?", (story_id, project_id)
            ).fetchone()
            if row is None:
                raise StoryError("Story không tồn tại hoặc khác project", code="story_not_found", status_code=404)
            reason = self._exclusion_reason(conn, dict(row))
            active_selection = conn.execute(
                """SELECT * FROM story_selections
                   WHERE project_id = ? AND story_id = ? AND production_mode = ?
                     AND status = 'reserved'
                   ORDER BY created_at DESC LIMIT 1""",
                (project_id, story_id, production_mode),
            ).fetchone()
            if row["status"] != "eligible" and not (row["status"] == "selected" and active_selection):
                raise StoryError(f"Story không thể chọn: {reason or row['status']}", code="story_not_selectable", status_code=409)
            if reason and reason != "reserved_by_selection":
                raise StoryError(f"Story không thể chọn: {reason}", code="story_not_selectable", status_code=409)
            snapshot = conn.execute(
                "SELECT id FROM story_ranking_snapshots WHERE story_id = ? ORDER BY created_at DESC, rowid DESC LIMIT 1",
                (story_id,),
            ).fetchone()
            conn.execute(
                """INSERT INTO episodes(id, project_id, title, source_url, source_text, status,
                   created_at, updated_at, production_mode, story_id, source_type)
                   VALUES (?, ?, ?, ?, ?, 'selected', ?, ?, ?, ?, 'library')""",
                (episode_id, project_id, row["title"], row["source_url"], row["content_text"], now, now, production_mode, story_id),
            )
            if active_selection is not None:
                selection_id = active_selection["id"]
                conn.execute(
                    """UPDATE story_selections SET status = 'linked', episode_id = ?, trigger = ?,
                       actor = ?, rationale = ?, ranking_snapshot_id = ? WHERE id = ?""",
                    (episode_id, trigger, actor, rationale, snapshot["id"] if snapshot else "", selection_id),
                )
            else:
                conn.execute(
                    """INSERT INTO story_selections(id, project_id, story_id, production_mode, trigger,
                       actor, rationale, ranking_snapshot_id, status, episode_id, created_at)
                       VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'linked', ?, ?)""",
                    (selection_id, project_id, story_id, production_mode, trigger, actor, rationale,
                     snapshot["id"] if snapshot else "", episode_id, now),
                )
            conn.execute(
                "UPDATE stories SET status = 'in_production', selected_at = ?, updated_at = ?, lifecycle_reason = ? WHERE id = ?",
                (now, now, f"episode:{episode_id}", story_id),
            )
        return self.get_episode(episode_id)

    def get_selection(self, selection_id: str) -> dict[str, Any] | None:
        with self._connection() as conn:
            row = conn.execute(
                "SELECT * FROM story_selections WHERE id = ?", (selection_id,)
            ).fetchone()
        return dict(row) if row else None

    def list_selections(
        self, project_id: str | None = None, *, production_mode: str | None = None, limit: int = 50
    ) -> list[dict[str, Any]]:
        clauses: list[str] = []
        params: list[Any] = []
        if project_id:
            clauses.append("project_id = ?")
            params.append(project_id)
        if production_mode:
            clauses.append("production_mode = ?")
            params.append(production_mode)
        where = f"WHERE {' AND '.join(clauses)}" if clauses else ""
        params.append(max(1, min(int(limit), 200)))
        with self._connection() as conn:
            rows = conn.execute(
                f"SELECT * FROM story_selections {where} ORDER BY created_at DESC LIMIT ?",
                params,
            ).fetchall()
        return [dict(row) for row in rows]

    def link_selection_to_episode(self, story_id: str, episode_id: str) -> dict[str, Any] | None:
        """Gọi sau khi tạo episode thành công: reserved → linked, story → in_production."""
        now = utc_now()
        with self._connection() as conn:
            sel = conn.execute(
                """SELECT * FROM story_selections
                   WHERE story_id = ? AND status = 'reserved'
                   ORDER BY created_at DESC LIMIT 1""",
                (story_id,),
            ).fetchone()
            if sel is None:
                # Có thể đã link rồi (idempotent retry).
                existing = conn.execute(
                    "SELECT * FROM story_selections WHERE story_id = ? AND episode_id = ?",
                    (story_id, episode_id),
                ).fetchone()
                return dict(existing) if existing else None
            conn.execute(
                "UPDATE story_selections SET status = 'linked', episode_id = ? WHERE id = ?",
                (episode_id, sel["id"]),
            )
            conn.execute(
                """UPDATE stories SET status = 'in_production', updated_at = ?,
                       lifecycle_reason = ?, used_episode_id = ?
                   WHERE id = ?""",
                (now, f"episode:{episode_id}", episode_id, story_id),
            )
            row = conn.execute("SELECT * FROM story_selections WHERE id = ?", (sel["id"],)).fetchone()
        return dict(row)

    def release_story_reservation(
        self, story_id: str, *, reason: str = "episode_creation_failed"
    ) -> dict[str, Any] | None:
        """Giải phóng reservation khi tạo episode thất bại; story về eligible.

        Story không bị xóa, selection history giữ lại với status ``released``.
        """
        now = utc_now()
        with self._connection() as conn:
            sel = conn.execute(
                """SELECT * FROM story_selections
                   WHERE story_id = ? AND status IN ('reserved','linked')
                   ORDER BY created_at DESC LIMIT 1""",
                (story_id,),
            ).fetchone()
            if sel is None:
                return None
            conn.execute(
                "UPDATE story_selections SET status = 'released', released_at = ? WHERE id = ?",
                (now, sel["id"]),
            )
            conn.execute(
                """UPDATE stories SET status = 'eligible', updated_at = ?,
                       lifecycle_reason = ?, used_episode_id = ''
                   WHERE id = ? AND status IN ('selected','in_production')""",
                (now, reason, story_id),
            )
            row = conn.execute("SELECT * FROM story_selections WHERE id = ?", (sel["id"],)).fetchone()
        return dict(row)

    def mark_story_used(self, episode_id: str) -> dict[str, Any] | None:
        """Story của episode chuyển sang used khi production hoàn tất dùng nguồn."""
        with self._connection() as conn:
            ep = conn.execute("SELECT story_id FROM episodes WHERE id = ?", (episode_id,)).fetchone()
            if ep is None or not ep["story_id"]:
                return None
            story_id = ep["story_id"]
            now = utc_now()
            conn.execute(
                """UPDATE stories SET status = 'used', used_at = ?, updated_at = ?,
                       used_episode_id = ?, lifecycle_reason = 'episode_completed'
                   WHERE id = ?""",
                (now, now, episode_id, story_id),
            )
            conn.execute(
                """UPDATE story_selections SET status = 'used'
                   WHERE story_id = ? AND episode_id = ?""",
                (story_id, episode_id),
            )
            row = conn.execute("SELECT * FROM stories WHERE id = ?", (story_id,)).fetchone()
        return self._story_row(row)
