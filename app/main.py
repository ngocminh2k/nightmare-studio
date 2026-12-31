from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import threading
import time
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterator

from fastapi import BackgroundTasks, FastAPI, File, HTTPException, Query, Request, UploadFile
from fastapi.responses import FileResponse, StreamingResponse
from pydantic import BaseModel, Field, field_validator

from .agent_roles import ROLE_ORDER
from .audio import AudioSettings, configured_audio_provider
from .domain import EpisodeStatus, transitions
from .discovery import FallbackSourceProvider, RedditSourceProvider, SourceStory
from .ego_browser_discovery import EgoBrowserSourceProvider
from .jobs import JobRunner, apply_director_pacing
from .media import CanvasCDPSettings, configured_media_provider, public_media_status
from .platform.config_loader import mask_secrets
from .production import EpisodeProductionService
from .providers import ProviderSettings, configured_llm_provider, public_provider_status
from .repository import PRODUCTION_MODES, StudioRepository, utc_now
from .story_ingestion import IngestCandidate, StoryIngestionCoordinator
from .story_library import NoEligibleStoryError, StoryError


_VIDEO_CONTAINERS = (b"\x1aE\xdf\xa3", b"ftyp", b"qt  ")  # EBML (WebM/MKV), MP4, QuickTime
_EPISODE_WRITE_LOCKS: dict[str, threading.Lock] = {}

#: Key do chính row `project_strategy` sinh ra — không phải setting của operator.
_STRATEGY_ROW_KEYS = frozenset({"id", "project_id", "rationale", "evidence", "updated_at", "created_at"})

#: Setting mà bảng `project_strategy` lưu. Dùng để biết payload setting nằm ở
#: cột `strategy_json` (dạng lồng) hay đã bị ghi thẳng vào cùng cột (dạng phẳng).
_STRATEGY_SETTING_KEYS = frozenset(
    {
        "default_production_mode",
        "mode_b_gpu",
        "mode_a_video_model",
        "mode_a_image_model",
        "mode_a_video_duration",
        "bgm_volume",
    }
)

#: Mode sản xuất hợp lệ (D-142): `gemini` là Mode C, tên khớp model.
_PRODUCTION_MODE_LABELS = {
    "flow": "Mode A (Google Flow)",
    "code": "Mode B (HyperFrames)",
    "gemini": "Mode C (Gemini API)",
}

#: Khoá nằm trong URL/tham số của thông báo lỗi — `mask_secrets` không bắt được
#: vì nó chỉ soi **key** của object, không soi text.
_URL_CREDENTIAL_PATTERN = re.compile(
    r"([?&](?:key|api[_-]?key|apikey|access[_-]?token|token)=)[^&\s\"']+",
    re.IGNORECASE,
)

#: How often the SSE stream re-reads `job_events` and the `jobs` table. Two seconds is
#: well under the 5s polling the UI spec (§4) accepts, and cheap: the tables are tiny.
_SSE_POLL_SECONDS = max(0.25, float(os.environ.get("NIGHTMARE_SSE_POLL_SECONDS", "2")))
#: A comment frame every N seconds keeps proxies from closing an idle stream.
_SSE_HEARTBEAT_SECONDS = max(2.0, float(os.environ.get("NIGHTMARE_SSE_HEARTBEAT_SECONDS", "15")))
#: `job_events.id` is a random UUID, so it cannot order events. SQLite still gives the
#: table an implicit rowid, which increases monotonically per insert — that is the cursor.
_JOB_EVENT_SELECT = (
    "SELECT e.rowid AS seq, e.id, e.job_id, e.level, e.message, e.created_at, "
    "j.episode_id AS episode_id FROM job_events e LEFT JOIN jobs j ON j.id = e.job_id"
)
#: Fields the stream/queue views need; the raw rows also carry `result_json` payloads.
_JOB_STREAM_FIELDS = (
    "id",
    "episode_id",
    "kind",
    "status",
    "progress",
    "error",
    "created_at",
    "started_at",
    "finished_at",
    "claimed_by",
    "resource",
    "attempts",
)


def sse_frame(event: str, data: Any, *, event_id: str | None = None) -> str:
    """Serialise one server-sent event frame (`id:`, `event:`, one `data:` line each)."""
    lines: list[str] = []
    if event_id is not None:
        lines.append(f"id: {event_id}")
    lines.append(f"event: {event}")
    payload = json.dumps(data, ensure_ascii=False, default=str)
    lines.extend(f"data: {line}" for line in (payload.splitlines() or [""]))
    return "\n".join(lines) + "\n\n"


def read_job_events(
    repository: StudioRepository,
    *,
    after_seq: int = 0,
    episode_id: str | None = None,
    limit: int = 200,
) -> list[dict[str, Any]]:
    """Return `job_events` newer than `after_seq`, oldest first.

    `app/repository.py` only exposes `list_job_events(job_id)`, which would need one query
    per job per poll. Reusing the repository's own connection context (row factory,
    per-connection pragmas) keeps a single query without duplicating the schema.
    """
    query = f"{_JOB_EVENT_SELECT} WHERE e.rowid > ?"
    params: list[Any] = [int(after_seq)]
    if episode_id:
        query += " AND j.episode_id = ?"
        params.append(episode_id)
    query += " ORDER BY e.rowid LIMIT ?"
    params.append(max(1, int(limit)))
    with repository._connection() as conn:  # noqa: SLF001 - repository owns the connection recipe
        rows = conn.execute(query, params).fetchall()
    return [dict(row) for row in rows]


def recent_job_events(
    repository: StudioRepository, *, episode_id: str | None = None, limit: int = 25
) -> list[dict[str, Any]]:
    """Return the newest `limit` events, oldest first, so a fresh client sees context."""
    query = _JOB_EVENT_SELECT
    params: list[Any] = []
    if episode_id:
        query += " WHERE j.episode_id = ?"
        params.append(episode_id)
    query += " ORDER BY e.rowid DESC LIMIT ?"
    params.append(max(1, int(limit)))
    with repository._connection() as conn:  # noqa: SLF001
        rows = conn.execute(query, params).fetchall()
    return [dict(row) for row in reversed(rows)]


def current_job_event_seq(repository: StudioRepository, *, episode_id: str | None = None) -> int:
    """Highest `job_events` rowid already in the table (the stream start cursor)."""
    query = "SELECT COALESCE(MAX(e.rowid), 0) FROM job_events e LEFT JOIN jobs j ON j.id = e.job_id"
    params: list[Any] = []
    if episode_id:
        query += " WHERE j.episode_id = ?"
        params.append(episode_id)
    with repository._connection() as conn:  # noqa: SLF001
        row = conn.execute(query, params).fetchone()
    return int(row[0] or 0) if row is not None else 0


def collect_jobs(
    repository: StudioRepository,
    *,
    episode_id: str | None = None,
    status: str | None = None,
    limit: int = 200,
) -> list[dict[str, Any]]:
    """All jobs newest first, across every episode, with the episode title attached.

    `StudioRepository.list_jobs(episode_id)` is per-episode; the queue views need one
    cross-episode list, so they are merged here instead of adding a repository method.
    """
    episodes = [repository.get_episode(episode_id)] if episode_id else repository.list_episodes()
    wanted = {part.strip() for part in (status or "").split(",") if part.strip()}
    rows: list[dict[str, Any]] = []
    for episode in episodes:
        if not episode:
            continue
        for job in repository.list_jobs(str(episode["id"])):
            if wanted and str(job.get("status")) not in wanted:
                continue
            rows.append({**job, "episode_title": episode["title"], "episode_status": episode["status"]})
    rows.sort(key=lambda row: str(row.get("created_at") or ""), reverse=True)
    return rows[: max(0, int(limit))]


def job_stream_snapshot(
    repository: StudioRepository, *, episode_id: str | None = None, limit: int = 200
) -> list[dict[str, Any]]:
    """Lean job rows for the SSE `jobs` event (no `result` payloads)."""
    return [
        {field: job.get(field) for field in _JOB_STREAM_FIELDS}
        for job in collect_jobs(repository, episode_id=episode_id, limit=limit)
    ]


def _snapshot_digest(jobs: list[dict[str, Any]]) -> str:
    return json.dumps(jobs, sort_keys=True, default=str)


def event_stream(
    repository: StudioRepository,
    *,
    episode_id: str | None = None,
    replay: int = 25,
    since: int = 0,
    poll_seconds: float | None = None,
    heartbeat_seconds: float | None = None,
    max_events: int | None = None,
) -> Iterator[str]:
    """Yield SSE frames: `hello`, then `jobs` (on any change) and `log` (new `job_events`).

    `max_events` caps how many frames the stream emits (keep-alive comments count), so a
    bounded run such as `curl '.../api/events?limit=5'` finishes instead of streaming
    forever. Without it the stream runs until the client disconnects.
    """
    poll = _SSE_POLL_SECONDS if poll_seconds is None else max(0.05, poll_seconds)
    heartbeat = _SSE_HEARTBEAT_SECONDS if heartbeat_seconds is None else max(0.05, heartbeat_seconds)
    emitted = 0

    def budget_left() -> bool:
        return max_events is None or emitted < int(max_events)

    cursor = max(0, int(since))
    history: list[dict[str, Any]] = []
    if not cursor and replay:
        history = recent_job_events(repository, episode_id=episode_id, limit=int(replay))
        cursor = max((int(row["seq"]) for row in history), default=0)
    if not cursor:
        cursor = current_job_event_seq(repository, episode_id=episode_id)

    yield sse_frame(
        "hello",
        {
            "generated_at": utc_now(),
            "poll_seconds": poll,
            "heartbeat_seconds": heartbeat,
            "episode_id": episode_id,
            "sources": ["job_events", "jobs"],
        },
    )
    emitted += 1
    for row in history:
        yield sse_frame("log", row, event_id=str(row["seq"]))
        emitted += 1
        if not budget_left():
            return

    digest: str | None = None
    next_heartbeat = time.monotonic() + heartbeat
    while budget_left():
        snapshot = job_stream_snapshot(repository, episode_id=episode_id)
        snapshot_digest = _snapshot_digest(snapshot)
        if snapshot_digest != digest:
            digest = snapshot_digest
            yield sse_frame("jobs", {"generated_at": utc_now(), "jobs": snapshot}, event_id=str(cursor))
            emitted += 1
            if not budget_left():
                return
        for row in read_job_events(repository, after_seq=cursor, episode_id=episode_id):
            cursor = int(row["seq"])
            yield sse_frame("log", row, event_id=str(cursor))
            emitted += 1
            if not budget_left():
                return
        if time.monotonic() >= next_heartbeat:
            next_heartbeat = time.monotonic() + heartbeat
            yield ": keep-alive\n\n"
            emitted += 1
        time.sleep(poll)


@contextmanager
def _episode_write_lock(episode_id: str) -> Iterator[None]:
    """Serialize read-modify-write on storyboard_json.

    Concurrent uploads for the same episode otherwise interleave: both handlers read the
    same storyboard snapshot and the second write silently drops the first upload.
    """
    with _EPISODE_WRITE_LOCKS.setdefault(episode_id, threading.Lock()):
        yield


def _probe_video_file(path: Path) -> None:
    """Reject renamed or corrupt clips at the upload boundary instead of failing the assemble job later."""
    with path.open("rb") as handle:
        header = handle.read(12)
        if not any(signature in header for signature in _VIDEO_CONTAINERS):
            raise HTTPException(status_code=422, detail="Uploaded file is not a playable MP4/MOV/WebM video")
    ffprobe = shutil.which("ffprobe")
    if not ffprobe:
        return
    result = subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "stream=codec_type", "-of", "csv=p=0", str(path)],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    if result.returncode != 0 or "video" not in result.stdout:
        raise HTTPException(status_code=422, detail="Uploaded file is not a playable MP4/MOV/WebM video")


def _masked_trace_payload(raw: Any) -> str:
    """Mask bí mật trong 1 cột payload của `llm_call_traces` rồi trả về chuỗi JSON.

    Cột payload lưu **chuỗi JSON** trong SQLite. PO đọc qua API nên phải thấy
    JSON hợp lệ (web parse bằng `JSON.parse`), đồng thời không được thấy khoá
    API. Chuỗi rỗng/hỏng trả về chuỗi rỗng — UI đã xử lý được.
    """
    text = raw if isinstance(raw, str) else ("" if raw is None else json.dumps(raw, ensure_ascii=False, default=str))
    if not text.strip():
        return ""
    try:
        parsed = json.loads(text)
    except (TypeError, ValueError):
        # Không parse được ⇒ không có cấu trúc để mask, nên không trả nguyên văn.
        return ""
    if isinstance(parsed, (dict, list)):
        return json.dumps(mask_secrets(parsed), ensure_ascii=False, default=str)
    return text


def _masked_trace_error(error: Any) -> str:
    """Bỏ khoá nằm trong URL của thông báo lỗi trước khi trả ra ngoài.

    Provider hay đính cả endpoint vào message (`?key=...`, `x-goog-api-key=...`).
    `mask_secrets` chỉ mask theo **key** của object nên không bắt được dạng này.
    """
    text = str(error or "")
    if not text:
        return ""
    return _URL_CREDENTIAL_PATTERN.sub(r"\1***", text)


def _strategy_settings(strategy: Any) -> dict[str, Any]:
    """Lấy payload setting của 1 project từ row `project_strategy`.

    `update_strategy` ghi payload vào cột `strategy_json`, còn `get_strategy` trả
    về 1 row có key `strategy` chứa payload đó. Vài đường ghi cũ lưu thẳng key
    phẳng vào cùng cột ⇒ đọc cả 2 nguồn, ưu tiên bản lồng cho key biết.
    """
    if not isinstance(strategy, dict):
        return {}
    nested = strategy.get("strategy")
    nested = nested if isinstance(nested, dict) else {}
    merged: dict[str, Any] = {}
    for key, value in strategy.items():
        if key in _STRATEGY_ROW_KEYS or key == "strategy":
            continue
        merged[key] = value
    for key, value in nested.items():
        merged[key] = value
    # Bản phẳng có thể là bản cũ đã lỗi thời — chỉ dùng khi bản lồng thiếu key.
    for key in _STRATEGY_SETTING_KEYS:
        if key not in nested and key in strategy:
            merged[key] = strategy[key]
    return merged


async def _store_scene_video(video: UploadFile, destination: Path, scene_number: int) -> None:
    """Stream an uploaded clip into place without destroying the valid file it replaces.

    Writing straight to `destination` means a corrupt re-upload unlinks the previously good
    clip that the storyboard still points at. Stage next to it, probe, then swap atomically.
    """
    destination.parent.mkdir(parents=True, exist_ok=True)
    staging = destination.parent / f"{destination.stem}.part"
    size = 0
    try:
        with staging.open("wb") as output:
            while chunk := await video.read(1024 * 1024):
                size += len(chunk)
                if size > 2 * 1024 * 1024 * 1024:
                    raise HTTPException(status_code=422, detail=f"Scene {scene_number} video exceeds the 2 GB limit")
                output.write(chunk)
        if not size:
            raise HTTPException(status_code=422, detail=f"Scene {scene_number} video is empty")
        _probe_video_file(staging)
        staging.replace(destination)
    except BaseException:
        staging.unlink(missing_ok=True)
        raise


class ProjectInput(BaseModel):
    name: str = Field(min_length=1, max_length=120)
    description: str = Field(default="", max_length=2000)
    brand_bible: str = Field(default="", max_length=20000)


class ProjectUpdate(BaseModel):
    name: str | None = Field(default=None, min_length=1, max_length=120)
    description: str | None = Field(default=None, max_length=2000)
    brand_bible: str | None = Field(default=None, max_length=20000)


class EpisodeInput(BaseModel):
    project_id: str
    story_id: str | None = None
    title: str = Field(default="", max_length=200)
    source_url: str = Field(default="", max_length=2000)
    source_text: str = Field(default="", max_length=100000)
    production_mode: str = Field(default="flow")

    @field_validator("production_mode")
    @classmethod
    def _known_production_mode(cls, value: str) -> str:
        """Chặn mode lạ ngay tại HTTP, không đợi tới repository (D-142).

        Thông điệp phải nêu đủ 3 mode để PO biết chọn cái nào.
        """
        mode = str(value or "flow").strip().lower()
        if mode not in PRODUCTION_MODES:
            raise ValueError(
                f"production_mode must be one of {', '.join(PRODUCTION_MODES)} "
                "(flow = Mode A Google Flow, code = Mode B HyperFrames, gemini = Mode C Gemini API)"
            )
        return mode


class ModeCStartInput(BaseModel):
    """Bắt đầu 1 tập Mode C (code + LLM) từ nút web "Tạo video Mode C"."""

    project_id: str | None = Field(default=None, max_length=64)
    title: str = Field(min_length=1, max_length=200)
    source_url: str = Field(default="", max_length=2000)
    source_text: str = Field(min_length=1, max_length=100000)
    approve_all: bool = True


class ReviewInput(BaseModel):
    gate: str
    decision: str
    note: str = Field(default="", max_length=4000)


class OperatorFeedbackInput(BaseModel):
    note: str = Field(min_length=1, max_length=4000)


class EpisodeUpdate(BaseModel):
    title: str | None = Field(default=None, min_length=1, max_length=200)
    source_url: str | None = Field(default=None, max_length=2000)
    source_text: str | None = Field(default=None, max_length=100000)
    script_final: str | None = Field(default=None, max_length=100000)


def create_app(database_path: str | Path | None = None, source_provider: Any | None = None) -> FastAPI:
    db_path = Path(
        database_path or os.environ.get("NIGHTMARE_STUDIO_DB", Path(__file__).parents[1] / "data" / "studio.db")
    )
    repository = StudioRepository(db_path)
    provider_settings = ProviderSettings.from_environment()
    media_settings = CanvasCDPSettings.from_environment()
    audio_settings = AudioSettings.from_environment()
    runner = JobRunner(
        repository,
        llm_provider=configured_llm_provider(provider_settings),
        media_provider=configured_media_provider(media_settings),
        audio_provider=configured_audio_provider(audio_settings),
    )
    production = EpisodeProductionService(repository, runner)
    source_provider = source_provider or FallbackSourceProvider([EgoBrowserSourceProvider(), RedditSourceProvider()])
    app = FastAPI(title="Nightmare Studio", version="1.0.0")
    app.state.repository = repository
    app.state.runner = runner
    app.state.production = production

    def episode_or_404(episode_id: str) -> dict[str, Any]:
        episode = repository.get_episode(episode_id)
        if not episode:
            raise HTTPException(status_code=404, detail="Episode not found")
        return episode

    def start_job_if_idle(episode_id: str, kind: str, background_tasks: BackgroundTasks) -> None:
        """Enqueue and run a job unless one of the same kind is already queued or running (re-upload guard)."""
        if any(
            job["kind"] == kind and job["status"] in {"queued", "running"} for job in repository.list_jobs(episode_id)
        ):
            return
        job = runner.enqueue(episode_id, kind)
        background_tasks.add_task(runner.run, job["id"])

    def _default_project_id() -> str:
        """Project dùng cho tập Mode C khi UI không chỉ định project."""
        projects = repository.list_projects()
        if not projects:
            created = repository.create_project("Night Shift", "Automated horror production")
            return str(created["id"])
        return _preferred_project_id(projects, None) or str(projects[0]["id"])

    def _unique_source_url(raw_url: str) -> str:
        """URL nguồn phải **duy nhất** — `create_episode` chặn trùng.

        Dán lại cùng một URL ⇒ tự gắn hậu tố `#mc2`, `#mc3`… (như
        `scripts/run-mode-c-episode.py`).
        """
        url = str(raw_url or "").strip()
        if not url:
            return ""
        existing = repository.source_urls()
        candidate = url
        suffix = 2
        while candidate in existing:
            candidate = f"{url}#mc{suffix}"
            suffix += 1
        return candidate

    def _run_mode_c_pipeline(episode_id: str, approve_all: bool) -> None:
        """Chạy pipeline Mode C ở nền; lỗi phải nằm lại trong DB, không làm sập server."""
        try:
            production.resume(episode_id, approve_all=approve_all)
        except Exception as exc:  # noqa: BLE001 — background task must never crash the server
            repository.add_activity(episode_id, "error", f"Mode C dừng ở bước nền: {exc}")

    @app.get("/api/health")
    def health() -> dict[str, str]:
        return {"status": "ok", "app": "Nightmare Studio"}

    @app.get("/api/dashboard")
    def dashboard() -> dict[str, Any]:
        return repository.dashboard()

    @app.get("/api/providers")
    def providers() -> dict[str, dict[str, bool | str]]:
        return {**public_provider_status(provider_settings), "media": public_media_status(media_settings)}

    @app.get("/api/projects")
    def projects() -> list[dict[str, Any]]:
        return repository.list_projects()

    @app.post("/api/projects", status_code=201)
    def create_project(payload: ProjectInput) -> dict[str, Any]:
        return repository.create_project(**payload.model_dump())

    @app.get("/api/projects/{project_id}")
    def get_project(project_id: str) -> dict[str, Any]:
        project = repository.get_project(project_id)
        if not project:
            raise HTTPException(status_code=404, detail="Project not found")
        return project

    @app.patch("/api/projects/{project_id}")
    def update_project(project_id: str, payload: ProjectUpdate) -> dict[str, Any]:
        project = repository.update_project(project_id, **payload.model_dump(exclude_none=True))
        if not project:
            raise HTTPException(status_code=404, detail="Project not found")
        return project

    @app.get("/api/projects/{project_id}/episodes")
    def project_episodes(project_id: str) -> list[dict[str, Any]]:
        if not repository.get_project(project_id):
            raise HTTPException(status_code=404, detail="Project not found")
        return repository.list_episodes(project_id)

    @app.get("/api/stories")
    def stories(
        project_id: str | None = Query(default=None),
        status: str | None = Query(default=None),
        source: str | None = Query(default=None),
        genre: str | None = Query(default=None),
        topic: str | None = Query(default=None),
        tag: str | None = Query(default=None),
        search: str | None = Query(default=None),
        production_mode: str | None = Query(default=None),
        eligible_only: bool = Query(default=False),
        limit: int = Query(default=50, ge=1, le=200),
        offset: int = Query(default=0, ge=0),
    ) -> list[dict[str, Any]]:
        return repository.list_stories(
            project_id,
            status=status,
            source=source,
            genre=genre,
            topic=topic,
            tag=tag,
            search=search,
            production_mode=production_mode,
            eligible_only=eligible_only,
            limit=limit,
            offset=offset,
        )

    @app.get("/api/stories/{story_id}")
    def story_detail(story_id: str) -> dict[str, Any]:
        story = repository.get_story(story_id)
        if not story:
            raise HTTPException(status_code=404, detail="Story not found")
        return story

    @app.post("/api/projects/{project_id}/story-crawl-runs", status_code=201)
    def create_story_crawl_run(project_id: str, payload: dict[str, Any] | None = None) -> dict[str, Any]:
        if not repository.get_project(project_id):
            raise HTTPException(status_code=404, detail="Project not found")
        body = payload or {}
        run = repository.create_crawl_run(
            project_id,
            trigger=str(body.get("trigger") or "manual"),
            config=body.get("config") if isinstance(body.get("config"), dict) else {},
        )
        raw_candidates = body.get("candidates") if isinstance(body.get("candidates"), list) else []
        if raw_candidates:
            candidates = [
                IngestCandidate(
                    title=str(item.get("title") or ""), url=str(item.get("url") or ""),
                    text=str(item.get("text") or item.get("source_text") or ""),
                    source=str(item.get("source") or "reddit"),
                    subreddit=str(item.get("subreddit") or ""), author=str(item.get("author") or ""),
                    metadata=item.get("metadata") if isinstance(item.get("metadata"), dict) else {},
                )
                for item in raw_candidates if isinstance(item, dict)
            ]
            return StoryIngestionCoordinator(repository).ingest_candidates(
                project_id, candidates, run_id=run["id"], trigger=str(body.get("trigger") or "manual"),
                config=run.get("source_config") or {},
            )
        return run

    @app.get("/api/projects/{project_id}/story-crawl-runs")
    def list_story_crawl_runs(project_id: str, limit: int = Query(default=30, ge=1, le=100)) -> list[dict[str, Any]]:
        if not repository.get_project(project_id):
            raise HTTPException(status_code=404, detail="Project not found")
        return repository.list_crawl_runs(project_id, limit=limit)

    @app.post("/api/stories/{story_id}/classification", status_code=201)
    def classify_story(story_id: str, payload: dict[str, Any]) -> dict[str, Any]:
        if not repository.get_story(story_id):
            raise HTTPException(status_code=404, detail="Story not found")
        try:
            return repository.save_classification(
                story_id,
                genre=str(payload.get("genre") or ""),
                topics=[str(item) for item in (payload.get("topics") or [])],
                tags=[str(item) for item in (payload.get("tags") or [])],
                classifier_source=str(payload.get("classifier_source") or "manual"),
                confidence=float(payload.get("confidence", 0.0)),
                taxonomy_version=str(payload.get("taxonomy_version") or "taxonomy-v1"),
                raw_result=payload.get("raw_result") if isinstance(payload.get("raw_result"), dict) else {},
                needs_review=bool(payload.get("needs_review", False)),
            )
        except StoryError as exc:
            raise HTTPException(status_code=exc.status_code, detail=str(exc)) from exc

    @app.get("/api/stories/{story_id}/ranking-explanation")
    def story_ranking_explanation(story_id: str) -> dict[str, Any]:
        story = repository.get_story(story_id)
        if not story:
            raise HTTPException(status_code=404, detail="Story not found")
        ranking = [item for item in repository.latest_ranking(story["project_id"], limit=200) if item["story_id"] == story_id]
        if not ranking:
            return {"story_id": story_id, "ranking": None, "exclusion_reason": "not_ranked"}
        return {"story_id": story_id, "ranking": ranking[0], "exclusion_reason": ranking[0].get("exclusion_reason", "")}

    @app.post("/api/projects/{project_id}/story-ranking", status_code=201)
    def rank_project_stories(project_id: str, payload: dict[str, Any] | None = None) -> list[dict[str, Any]]:
        if not repository.get_project(project_id):
            raise HTTPException(status_code=404, detail="Project not found")
        body = payload or {}
        return repository.rank_stories(
            project_id,
            story_ids=body.get("story_ids") if isinstance(body.get("story_ids"), list) else None,
            weights=body.get("weights") if isinstance(body.get("weights"), dict) else None,
            strategy=body.get("strategy") if isinstance(body.get("strategy"), dict) else None,
        )

    @app.get("/api/projects/{project_id}/story-ranking")
    def project_story_ranking(project_id: str, limit: int = Query(default=50, ge=1, le=200)) -> list[dict[str, Any]]:
        if not repository.get_project(project_id):
            raise HTTPException(status_code=404, detail="Project not found")
        return repository.latest_ranking(project_id, limit=limit)

    @app.post("/api/projects/{project_id}/stories/select", status_code=201)
    def select_project_story(project_id: str, payload: dict[str, Any]) -> dict[str, Any]:
        try:
            return repository.select_next_story(
                project_id,
                story_id=payload.get("story_id"),
                production_mode=str(payload.get("production_mode") or "flow"),
                trigger=str(payload.get("trigger") or "api"),
                actor=str(payload.get("actor") or ""),
                rationale=str(payload.get("rationale") or ""),
                strategy=payload.get("strategy") if isinstance(payload.get("strategy"), dict) else None,
            )
        except StoryError as exc:
            raise HTTPException(status_code=exc.status_code, detail=str(exc)) from exc

    @app.get("/api/episodes")
    def episodes(project_id: str | None = None) -> list[dict[str, Any]]:
        return repository.list_episodes(project_id)

    @app.post("/api/episodes", status_code=201)
    def create_episode(payload: EpisodeInput) -> dict[str, Any]:
        try:
            if payload.story_id:
                return repository.create_episode_from_story(
                    payload.project_id, payload.story_id, production_mode=payload.production_mode, trigger="api"
                )
            if not payload.title.strip():
                raise HTTPException(status_code=422, detail="Title is required for manual episodes")
            return repository.create_episode(**payload.model_dump(exclude={"story_id"}), source_type="manual")
        except StoryError as exc:
            raise HTTPException(status_code=exc.status_code, detail=str(exc)) from exc
        except ValueError as exc:
            raise HTTPException(status_code=404, detail=str(exc)) from exc

    @app.post("/api/episodes/auto-produce", status_code=201)
    def auto_produce_episode() -> dict[str, Any]:
        try:
            projects = repository.list_projects()
            project = (
                projects[0] if projects else repository.create_project("Night Shift", "Automated horror production")
            )
            source = source_provider.discover(repository.source_urls())
            return production.auto_prepare(project["id"], source)
        except (RuntimeError, ValueError) as exc:
            raise HTTPException(status_code=422, detail=str(exc)) from exc

    @app.post("/api/episodes/mode-c", status_code=201)
    def start_mode_c_episode(
        background_tasks: BackgroundTasks,
        payload: ModeCStartInput | None = None,
    ) -> dict[str, Any]:
        """Bắt đầu sản xuất 1 tập Mode C (code + LLM) — nút web ở Control.

        - **Không body (1-click)**: server tự tìm truyện mới qua `source_provider.discover`
          rồi chạy nền với `approve_all=True`. Discovery lỗi ⇒ 422, không tạo tập nào.
        - **Có body (modal "Dán truyện thủ công")**: dùng tiêu đề / URL / nội dung truyện
          người vận hành dán vào; `approve_all=false` ⇒ dừng ở cổng duyệt kịch bản đầu tiên.

        Pipeline chạy **nền**: rewrite → storyboard → assets → audio → video →
        assemble → quality gate. Mode C dừng ở `awaiting_final_review`, không tự
        publish (D-140).
        """
        if payload is None:
            project_id = _default_project_id()
            try:
                source = source_provider.discover(repository.source_urls())
            except (RuntimeError, ValueError, OSError) as exc:
                raise HTTPException(status_code=422, detail=str(exc)) from exc
            episode = production.start(project_id, source, production_mode="gemini")
            background_tasks.add_task(_run_mode_c_pipeline, episode["id"], True)
            return episode
        project_id = payload.project_id or _default_project_id()
        source = SourceStory(
            title=payload.title.strip(),
            url=_unique_source_url(payload.source_url),
            text=payload.source_text,
        )
        try:
            episode = production.start(project_id, source, production_mode="gemini")
        except ValueError as exc:
            status_code = 404 if not repository.get_project(project_id) else 409
            raise HTTPException(status_code=status_code, detail=str(exc)) from exc
        background_tasks.add_task(_run_mode_c_pipeline, episode["id"], payload.approve_all)
        return episode

    @app.get("/api/episodes/{episode_id}")
    def get_episode(episode_id: str) -> dict[str, Any]:
        return episode_or_404(episode_id)

    @app.get("/api/episodes/{episode_id}/manifest")
    def episode_manifest(episode_id: str) -> dict[str, Any]:
        manifest = repository.episode_manifest(episode_id)
        if not manifest:
            raise HTTPException(status_code=404, detail="Episode not found")
        return manifest

    @app.patch("/api/episodes/{episode_id}")
    def update_episode(episode_id: str, payload: EpisodeUpdate) -> dict[str, Any]:
        episode_or_404(episode_id)
        return repository.update_episode(episode_id, **payload.model_dump(exclude_none=True))  # type: ignore[return-value]

    @app.post("/api/episodes/{episode_id}/scenes/{scene_number}/image")
    async def upload_scene_image(
        episode_id: str, scene_number: int, background_tasks: BackgroundTasks, image: UploadFile = File(...)
    ) -> dict[str, Any]:
        episode = episode_or_404(episode_id)
        if episode["status"] != EpisodeStatus.ASSETS_APPROVED.value:
            raise HTTPException(
                status_code=409, detail="Scene images can be uploaded after the asset review is approved"
            )
        suffix = Path(image.filename or "").suffix.lower()
        if suffix not in {".jpg", ".jpeg", ".png", ".webp"}:
            raise HTTPException(status_code=422, detail="Upload a JPG, PNG, or WebP scene image")
        payload = await image.read()
        if not payload or len(payload) > 25 * 1024 * 1024:
            raise HTTPException(status_code=422, detail="Scene image must be between 1 byte and 25 MB")
        with _episode_write_lock(episode_id):
            scenes = episode_or_404(episode_id).get("storyboard") or []
            scene = next((item for item in scenes if int(item.get("number", -1)) == scene_number), None)
            if scene is None:
                raise HTTPException(status_code=404, detail="Scene not found")
            image_path = (
                repository.database_path.parent
                / "outputs"
                / episode_id
                / "images"
                / f"scene-{scene_number:03d}{suffix}"
            )
            image_path.parent.mkdir(parents=True, exist_ok=True)
            image_path.write_bytes(payload)
            scene["asset_path"] = str(image_path)
            scene["asset_status"] = "uploaded"
            repository.update_episode(episode_id, storyboard=scenes)
        repository.add_activity(episode_id, "assets", f"Uploaded image for scene {scene_number}")
        if scenes and all(Path(str(item.get("asset_path") or "")).is_file() for item in scenes):
            start_job_if_idle(episode_id, "assets", background_tasks)
        return episode_or_404(episode_id)

    @app.post("/api/episodes/{episode_id}/scenes/{scene_number}/video")
    async def upload_scene_video(
        episode_id: str, scene_number: int, background_tasks: BackgroundTasks, video: UploadFile = File(...)
    ) -> dict[str, Any]:
        episode = episode_or_404(episode_id)
        if episode["status"] != EpisodeStatus.ASSETS_READY.value:
            raise HTTPException(status_code=409, detail="Scene videos can be uploaded after all scene images are ready")
        scenes = episode.get("storyboard") or []
        scene = next((item for item in scenes if int(item.get("number", -1)) == scene_number), None)
        if scene is None:
            raise HTTPException(status_code=404, detail="Scene not found")
        suffix = Path(video.filename or "").suffix.lower()
        if suffix not in {".mp4", ".mov", ".webm"}:
            raise HTTPException(status_code=422, detail="Upload an MP4, MOV, or WebM scene video")
        destination = (
            repository.database_path.parent / "outputs" / episode_id / "videos" / f"scene-{scene_number:03d}{suffix}"
        )
        await _store_scene_video(video, destination, scene_number)
        with _episode_write_lock(episode_id):
            scenes = episode_or_404(episode_id).get("storyboard") or []
            scene = next((item for item in scenes if int(item.get("number", -1)) == scene_number), None)
            if scene is None:
                destination.unlink(missing_ok=True)
                raise HTTPException(status_code=404, detail="Scene not found")
            scene["video_path"] = str(destination)
            scene["video_status"] = "uploaded"
            repository.update_episode(episode_id, storyboard=scenes)
        repository.add_activity(episode_id, "video", f"Uploaded video for scene {scene_number}")
        if scenes and all(Path(str(item.get("video_path") or "")).is_file() for item in scenes):
            start_job_if_idle(episode_id, "assemble", background_tasks)
        return episode_or_404(episode_id)

    @app.post("/api/episodes/{episode_id}/scene-images")
    async def upload_scene_images(
        episode_id: str, background_tasks: BackgroundTasks, images: list[UploadFile] = File(...)
    ) -> dict[str, Any]:
        episode = episode_or_404(episode_id)
        if episode["status"] != EpisodeStatus.ASSETS_APPROVED.value:
            raise HTTPException(
                status_code=409, detail="Scene images can be uploaded after the asset review is approved"
            )
        scenes = episode.get("storyboard") or []
        if not images:
            raise HTTPException(status_code=422, detail="Select one or more scene images")
        numbered: list[tuple[int, UploadFile]] = []
        for image in images:
            suffix = Path(image.filename or "").suffix.lower()
            if suffix not in {".jpg", ".jpeg", ".png", ".webp"}:
                raise HTTPException(status_code=422, detail="Every file must be a JPG, PNG, or WebP scene image")
            match = re.search(
                r"(?:scene|shot|image)[^0-9]*(\d{1,3})", Path(image.filename or "").stem, flags=re.IGNORECASE
            )
            if match is None:
                raise HTTPException(
                    status_code=422,
                    detail="Name every upload with its scene number, for example scene-001.png",
                )
            numbered.append((int(match.group(1)), image))
        scene_numbers = {int(scene.get("number", -1)) for scene in scenes}
        supplied_numbers = [number for number, _ in numbered]
        if len(set(supplied_numbers)) != len(supplied_numbers) or any(
            number not in scene_numbers for number in supplied_numbers
        ):
            raise HTTPException(status_code=422, detail="Uploaded filenames must contain unique valid scene numbers")
        scene_by_number = {int(scene["number"]): scene for scene in scenes}
        # Read and validate every payload before touching the filesystem so a bad file
        # halfway through the batch cannot leave the earlier scenes already overwritten.
        payloads: list[tuple[int, bytes, str]] = []
        for scene_number, image in numbered:
            payload = await image.read()
            if not payload or len(payload) > 25 * 1024 * 1024:
                raise HTTPException(
                    status_code=422, detail=f"Scene {scene_number} image must be between 1 byte and 25 MB"
                )
            payloads.append((scene_number, payload, Path(image.filename or "").suffix.lower()))
        with _episode_write_lock(episode_id):
            scenes = episode_or_404(episode_id).get("storyboard") or []
            scene_by_number = {int(scene["number"]): scene for scene in scenes}
            for scene_number, payload, suffix in payloads:
                image_path = (
                    repository.database_path.parent
                    / "outputs"
                    / episode_id
                    / "images"
                    / f"scene-{scene_number:03d}{suffix}"
                )
                image_path.parent.mkdir(parents=True, exist_ok=True)
                image_path.write_bytes(payload)
                scene_by_number[scene_number]["asset_path"] = str(image_path)
                scene_by_number[scene_number]["asset_status"] = "uploaded"
            repository.update_episode(episode_id, storyboard=scenes)
        repository.add_activity(episode_id, "assets", f"Uploaded {len(numbered)} ordered scene image(s)")
        if scenes and all(Path(str(item.get("asset_path") or "")).is_file() for item in scenes):
            start_job_if_idle(episode_id, "assets", background_tasks)
        return episode_or_404(episode_id)

    @app.post("/api/episodes/{episode_id}/scene-videos")
    async def upload_scene_videos(
        episode_id: str, background_tasks: BackgroundTasks, videos: list[UploadFile] = File(...)
    ) -> dict[str, Any]:
        episode = episode_or_404(episode_id)
        if episode["status"] != EpisodeStatus.ASSETS_READY.value:
            raise HTTPException(status_code=409, detail="Scene videos can be uploaded after all scene images are ready")
        scenes = episode.get("storyboard") or []
        scene_by_number = {int(scene["number"]): scene for scene in scenes}
        numbered: list[tuple[int, UploadFile]] = []
        for video in videos:
            suffix = Path(video.filename or "").suffix.lower()
            match = re.search(
                r"(?:scene|shot|video)[^0-9]*(\d{1,3})", Path(video.filename or "").stem, flags=re.IGNORECASE
            )
            if suffix not in {".mp4", ".mov", ".webm"} or match is None:
                raise HTTPException(
                    status_code=422,
                    detail="Name each MP4, MOV, or WebM with its scene number, for example scene-001.mp4",
                )
            numbered.append((int(match.group(1)), video))
        supplied = [number for number, _ in numbered]
        if len(set(supplied)) != len(supplied) or any(number not in scene_by_number for number in supplied):
            raise HTTPException(
                status_code=422, detail="Uploaded video filenames must contain unique valid scene numbers"
            )
        for scene_number, video in numbered:
            destination = (
                repository.database_path.parent
                / "outputs"
                / episode_id
                / "videos"
                / f"scene-{scene_number:03d}{Path(video.filename or '').suffix.lower()}"
            )
            await _store_scene_video(video, destination, scene_number)
            scene_by_number[scene_number]["video_path"] = str(destination)
            scene_by_number[scene_number]["video_status"] = "uploaded"
        with _episode_write_lock(episode_id):
            scenes = episode_or_404(episode_id).get("storyboard") or []
            for scene_number, video in numbered:
                destination = (
                    repository.database_path.parent
                    / "outputs"
                    / episode_id
                    / "videos"
                    / f"scene-{scene_number:03d}{Path(video.filename or '').suffix.lower()}"
                )
                next(scene for scene in scenes if int(scene["number"]) == scene_number).update(
                    video_path=str(destination), video_status="uploaded"
                )
            repository.update_episode(episode_id, storyboard=scenes)
        repository.add_activity(episode_id, "video", f"Uploaded {len(numbered)} ordered scene video(s)")
        if scenes and all(Path(str(scene.get("video_path") or "")).is_file() for scene in scenes):
            start_job_if_idle(episode_id, "assemble", background_tasks)
        return episode_or_404(episode_id)

    @app.post("/api/episodes/{episode_id}/media-revision")
    def start_media_revision(episode_id: str) -> dict[str, Any]:
        episode = episode_or_404(episode_id)
        if episode["status"] not in {EpisodeStatus.VIDEO_READY.value, EpisodeStatus.AWAITING_FINAL_REVIEW.value}:
            raise HTTPException(
                status_code=409, detail="A media revision is available after an assembled video reaches final review"
            )
        scenes = apply_director_pacing(
            episode.get("storyboard") or [], episode["script_final"].strip() or episode["script_draft"].strip()
        )
        for scene in scenes:
            scene.pop("video_path", None)
            scene.pop("video_status", None)
        repository.update_episode(episode_id, storyboard=scenes, output_path="")
        repository.transition_episode(
            episode_id, EpisodeStatus.ASSETS_READY, note="Started media revision; upload replacement scene videos"
        )
        repository.add_activity(
            episode_id, "video", "Opened a new media revision; previous final artifact was retained on disk"
        )
        return episode_or_404(episode_id)

    @app.get("/api/episodes/{episode_id}/transitions")
    def episode_transitions(episode_id: str) -> dict[str, Any]:
        episode = episode_or_404(episode_id)
        return {"current": episode["status"], "targets": transitions(episode["status"])}

    @app.post("/api/episodes/{episode_id}/transition/{target}")
    def transition_episode_to(episode_id: str, target: EpisodeStatus) -> dict[str, Any]:
        episode = episode_or_404(episode_id)
        if target not in transitions(episode["status"]):
            raise HTTPException(status_code=409, detail=f"Cannot transition from {episode['status']} to {target.value}")
        return repository.transition_episode(episode_id, target, note=f"Operator moved episode to {target.value}")

    @app.get("/api/episodes/{episode_id}/reviews")
    def reviews(episode_id: str) -> list[dict[str, Any]]:
        episode_or_404(episode_id)
        return repository.list_reviews(episode_id)

    @app.get("/api/episodes/{episode_id}/activity")
    def activity(episode_id: str) -> list[dict[str, Any]]:
        episode_or_404(episode_id)
        return repository.list_activity(episode_id)

    @app.post("/api/episodes/{episode_id}/reviews", status_code=201)
    def review_episode(episode_id: str, payload: ReviewInput, background_tasks: BackgroundTasks) -> dict[str, Any]:
        episode_or_404(episode_id)
        try:
            review = repository.add_review(episode_id, **payload.model_dump())
            if payload.gate == "assets" and payload.decision == "approved":
                job = runner.enqueue(episode_id, "assets")
                background_tasks.add_task(runner.run, job["id"])
            return review
        except ValueError as exc:
            raise HTTPException(status_code=422, detail=str(exc)) from exc

    @app.get("/api/episodes/{episode_id}/jobs")
    def jobs(episode_id: str) -> list[dict[str, Any]]:
        episode_or_404(episode_id)
        return repository.list_jobs(episode_id)

    @app.get("/api/episodes/{episode_id}/llm-calls")
    def llm_calls(
        episode_id: str,
        limit: int = Query(default=200, ge=1, le=1000),
    ) -> list[dict[str, Any]]:
        """Các lời gọi LLM của tập (Mode C) — PO xem được gửi gì / nhận về gì (D-134).

        Bí mật phải mask **trước khi** ra khỏi server: payload lưu trong DB là
        raw, nhưng endpoint này là bề mặt đọc dành cho con người.
        """
        episode_or_404(episode_id)
        rows = repository.list_llm_calls(episode_id)[:limit]
        return [
            {
                **row,
                "request_json": _masked_trace_payload(row.get("request_json")),
                "response_json": _masked_trace_payload(row.get("response_json")),
                "parsed_json": _masked_trace_payload(row.get("parsed_json")),
                "error": _masked_trace_error(row.get("error")),
            }
            for row in rows
        ]

    @app.post("/api/episodes/{episode_id}/jobs/{kind}", status_code=201)
    def queue_job(episode_id: str, kind: str) -> dict[str, Any]:
        try:
            return runner.enqueue(episode_id, kind)
        except ValueError as exc:
            raise HTTPException(status_code=422, detail=str(exc)) from exc

    @app.post("/api/episodes/{episode_id}/jobs/{kind}/run")
    def run_job(episode_id: str, kind: str, background_tasks: BackgroundTasks) -> dict[str, Any]:
        try:
            if kind in {"assets", "assemble"}:
                # Long jobs go to the background; without the idle guard a double click would
                # start a second FFmpeg render racing the first on the same output file.
                start_job_if_idle(episode_id, kind, background_tasks)
                job = next(item for item in repository.list_jobs(episode_id) if item["kind"] == kind)
                return {
                    "job": job,
                    "episode": episode_or_404(episode_id),
                    "events": repository.list_job_events(job["id"]),
                }
            existing = next(
                (
                    item
                    for item in repository.list_jobs(episode_id)
                    if item["kind"] == kind and item["status"] in {"queued", "running"}
                ),
                None,
            )
            job = existing if existing else runner.enqueue(episode_id, kind)
            completed = runner.run(job["id"])
            if completed["status"] == "failed":
                raise HTTPException(status_code=422, detail=completed["error"])
            return {
                "job": completed,
                "episode": episode_or_404(episode_id),
                "events": repository.list_job_events(job["id"]),
            }
        except ValueError as exc:
            raise HTTPException(status_code=422, detail=str(exc)) from exc

    @app.get("/api/jobs/{job_id}/events")
    def job_events(job_id: str) -> list[dict[str, Any]]:
        if not repository.get_job(job_id):
            raise HTTPException(status_code=404, detail="Job not found")
        return repository.list_job_events(job_id)

    # ── Realtime stream + read-only views for the 8-route UI (D-107) ──────────
    # Every route below reads data that already exists in `data/studio.db`. Where a
    # view has no backing table yet the endpoint answers with an explicit
    # {"state": "unavailable"|"empty", "detail": ...} instead of inventing numbers.

    def provider_payload() -> dict[str, dict[str, Any]]:
        return {**public_provider_status(provider_settings), "media": public_media_status(media_settings)}

    def job_brief(job: dict[str, Any]) -> dict[str, Any]:
        return {field: job.get(field) for field in ("id", "kind", "status", "progress", "created_at", "finished_at")}

    def episode_brief(episode: dict[str, Any]) -> dict[str, Any]:
        ep_id = str(episode["id"])
        jobs = repository.list_jobs(ep_id)
        open_jobs = [job for job in jobs if job["status"] in {"queued", "running"}]
        newest = jobs[0] if jobs else None
        done_statuses = {"final_approved", "published", "awaiting_final_review"}
        blocked_reason = ""
        if episode["status"] == "failed":
            blocked_reason = "episode status is failed"
        elif episode["status"] not in done_statuses and newest is not None and newest["status"] == "failed":
            blocked_reason = str(newest.get("error") or f"{newest['kind']} job failed")
        media = _episode_media_summary(ep_id)
        verdict = repository.get_qc_verdict(ep_id)
        sb_count = len(episode.get("storyboard") or [])
        return {
            "id": ep_id,
            "project_id": episode["project_id"],
            "title": episode["title"],
            "status": episode["status"],
            "updated_at": episode["updated_at"],
            "source_url": episode.get("source_url", ""),
            "scene_count": media["scene_count"] or sb_count,
            "cost_total": episode.get("cost_total", 0),
            "open_jobs": len(open_jobs),
            "latest_job": job_brief(newest) if newest else None,
            "blocked_reason": blocked_reason,
            "thumbnail_url": media["thumbnail_url"],
            "master_video_url": media["master_video_url"],
            "duration_seconds": media["duration_seconds"],
            "size_mb": media["size_mb"],
            "youtube": media["youtube"],
            "qc_overall": verdict.get("overall") if isinstance(verdict, dict) else None,
        }

    @app.get("/api/events")
    def api_events(
        request: Request,
        episode_id: str | None = None,
        replay: int = Query(default=25, ge=0, le=500),
        limit: int | None = Query(default=None, ge=1, le=1000),
    ) -> StreamingResponse:
        """Server-sent events sourced from `job_events` (log) and `jobs` (status/progress).

        Frame shapes (one JSON object per `data:` line):

        * `event: hello`  `{generated_at, poll_seconds, heartbeat_seconds, episode_id, sources}`
        * `event: jobs`   `{generated_at, jobs: [{id, episode_id, kind, status, progress, error,
          created_at, started_at, finished_at, claimed_by, resource, attempts}]}` — only when
          the job table changes.
        * `event: log`    `{seq, id, job_id, level, message, created_at, episode_id}` — one per
          new `job_events` row; the SSE `id:` is `seq`, so a browser reconnect sends
          `Last-Event-ID` and resumes exactly where it stopped.

        `?limit=N` ends the stream after N frames (curl/debug); `?replay=N` replays the
        newest N log rows on connect.
        """
        last_event_id = (request.headers.get("last-event-id") or "").strip()
        since = int(last_event_id) if last_event_id.isdigit() else 0
        return StreamingResponse(
            event_stream(repository, episode_id=episode_id, replay=replay, since=since, max_events=limit),
            media_type="text/event-stream",
            headers={
                "cache-control": "no-cache, no-transform",
                "connection": "keep-alive",
                "x-accel-buffering": "no",
            },
        )

    @app.get("/api/control")
    def control() -> dict[str, Any]:
        """Everything the Control screen renders, in one read."""
        from . import bgm, mode_b
        from .channel_manager import load_channel_manager_policy

        episodes = [episode_brief(episode) for episode in repository.list_episodes()]
        jobs = collect_jobs(repository, limit=500)
        by_status = {
            status: sum(1 for job in jobs if job.get("status") == status)
            for status in ("queued", "running", "failed", "completed")
        }
        policy = load_channel_manager_policy()
        cadence = policy.get("daily_publish_schedule") or {}
        tpl_root = mode_b.DEFAULT_TEMPLATES_DIR
        all_tpls = list(tpl_root.glob("*.html")) if tpl_root.is_dir() else []
        yt_published = [
            e for e in episodes if (e.get("youtube") or {}).get("youtube_video_id") or e["status"] == "published"
        ]
        with_master = [e for e in episodes if e.get("master_video_url")]
        return {
            "generated_at": utc_now(),
            "episodes": episodes,
            "queue": by_status,
            "active_jobs": [
                {
                    "id": job["id"],
                    "episode_id": job.get("episode_id"),
                    "episode_title": job.get("episode_title"),
                    "kind": job["kind"],
                    "status": job["status"],
                    "progress": job.get("progress", 0),
                }
                for job in jobs
                if job.get("status") in {"queued", "running"}
            ],
            "blocked": [item for item in episodes if item["blocked_reason"]],
            "providers": provider_payload(),
            "counts": {
                "projects": len(repository.list_projects()),
                "episodes": len(episodes),
                "published": len(yt_published),
                "rendered_masters": len(with_master),
            },
            "studio_assets": {
                "templates_total": len(all_tpls),
                "action_templates": sum(1 for p in all_tpls if p.name.startswith("action_")),
                "bgm_tracks": len(bgm.discover_bgm_tracks()),
                "mode_b_gpu": mode_b.resolve_gpu_enabled(),
                "agent_roles": len(ROLE_ORDER),
            },
            "credit": {
                "state": "ok",
                "detail": "Mode B (production_mode='code') dùng 0 Google Flow credit.",
            },
            "metrics_30d": {
                "state": "ok" if yt_published else "empty",
                "published_count": len(yt_published),
                "detail": f"{len(yt_published)} tập đã lên kênh YouTube · theo dõi tự động mốc 12h/24h/48h.",
            },
            "schedule": {
                "state": "ok" if cadence.get("enabled") else "empty",
                "publish_hour_vn": int(cadence.get("publish_hour_vn", 17)),
                "production_cron_local": str(cadence.get("production_cron_local", "0 9 * * *")),
                "detail": f"Tự động 1 tập/ngày · hẹn Public lúc {int(cadence.get('publish_hour_vn', 17)):02d}:00 GMT+7.",
            },
        }

    @app.get("/api/jobs")
    def all_jobs(
        status: str | None = None,
        episode_id: str | None = None,
        limit: int = Query(default=100, ge=1, le=500),
    ) -> list[dict[str, Any]]:
        """Cross-episode job list (newest first). `status` accepts a comma-separated set."""
        if episode_id:
            episode_or_404(episode_id)
        return collect_jobs(repository, episode_id=episode_id, status=status, limit=limit)

    @app.get("/api/agent/tasks")
    def agent_tasks(role: str | None = None, limit: int = Query(default=50, ge=1, le=200)) -> dict[str, Any]:
        """Pending `agent_tasks` per role — the work the studio is waiting on the agent for."""
        try:
            pending = repository.list_pending_tasks(role, limit=limit)
        except ValueError as exc:
            raise HTTPException(status_code=422, detail=str(exc)) from exc
        return {
            "roles": list(ROLE_ORDER),
            "pending": pending,
            "pending_total": len(pending),
            "by_role": {name: sum(1 for task in pending if task.get("role") == name) for name in ROLE_ORDER},
            "detail": "Only pending tasks are readable; submitted agent_tasks have no accessor yet.",
        }

    def _episode_media_summary(episode_id: str) -> dict[str, Any]:
        from .youtube_publisher import safe_episode_output_dir

        empty_summary: dict[str, Any] = {
            "master_video_url": None,
            "thumbnail_url": None,
            "backup_thumbnail_url": None,
            "qc_frames": [],
            "youtube": None,
            "scene_count": 0,
            "duration_seconds": None,
            "size_mb": None,
        }
        try:
            out_dir = safe_episode_output_dir(db_path.parent / "outputs", episode_id)
        except ValueError:
            return empty_summary
        if not out_dir.is_dir():
            return empty_summary
        master = next(
            (
                p
                for name in (
                    "final_master_with_voiceover_story.mp4",
                    "final_master_with_voiceover.mp4",
                    "final_no_voiceover.mp4",
                )
                if (p := out_dir / name).is_file() and p.stat().st_size > 0
            ),
            None,
        )
        thumb = next(
            (
                p
                for name in ("thumbnail_a.jpg", "thumbnail_v2_dread.jpg", "thumbnail_youtube.jpg")
                if (p := out_dir / name).is_file()
            ),
            None,
        )
        backup_thumb = next(
            (p for name in ("thumbnail_b.jpg", "thumbnail_v2_backup_cctv.jpg") if (p := out_dir / name).is_file()),
            None,
        )
        srt_file = out_dir / "subtitles.srt"
        qc_dir = out_dir / "qc_frames"
        qc_frames = (
            [f"/api/media/episode/{episode_id}/qc_frames/{p.name}" for p in sorted(qc_dir.glob("*.png"))]
            if qc_dir.is_dir()
            else []
        )
        yt_meta = None
        yt_file = out_dir / "youtube_publication.json"
        if yt_file.is_file():
            try:
                yt_meta = json.loads(yt_file.read_text(encoding="utf-8"))
            except Exception:
                yt_meta = None
        yt_pkg = None
        yt_pkg_file = out_dir / "youtube_package.json"
        if yt_pkg_file.is_file():
            try:
                yt_pkg = json.loads(yt_pkg_file.read_text(encoding="utf-8"))
            except Exception:
                yt_pkg = None
        scene_count = 0
        duration_s = None
        align_file = out_dir / "story_alignment.json"
        if align_file.is_file():
            try:
                al = json.loads(align_file.read_text(encoding="utf-8"))
                al_scenes = al.get("scenes") if isinstance(al, dict) else []
                if isinstance(al_scenes, list) and al_scenes:
                    scene_count = len(al_scenes)
                    duration_s = round(float(al_scenes[-1].get("end_time", 0.0) or 0.0), 2)
            except Exception:
                pass
        if duration_s is None:
            tl_file = out_dir / "timeline.json"
            if tl_file.is_file():
                try:
                    tl = json.loads(tl_file.read_text(encoding="utf-8"))
                    if isinstance(tl, list) and tl:
                        scene_count = len(tl)
                        duration_s = round(float(tl[-1].get("end_time", 0.0) or 0.0), 2)
                except Exception:
                    pass
        return {
            "master_video_url": f"/api/media/episode/{episode_id}/{master.name}" if master else None,
            "thumbnail_url": f"/api/media/episode/{episode_id}/{thumb.name}" if thumb else None,
            "backup_thumbnail_url": (f"/api/media/episode/{episode_id}/{backup_thumb.name}" if backup_thumb else None),
            "subtitles_url": f"/api/media/episode/{episode_id}/{srt_file.name}" if srt_file.is_file() else None,
            "qc_frames": qc_frames,
            "youtube": yt_meta,
            "youtube_package": yt_pkg,
            "scene_count": scene_count,
            "duration_seconds": duration_s,
            "size_mb": round(master.stat().st_size / (1024 * 1024), 1) if master else None,
        }

    @app.get("/api/media/episode/{episode_id}/{rel_path:path}")
    def stream_episode_media(episode_id: str, rel_path: str) -> FileResponse:
        from .youtube_publisher import safe_episode_output_dir

        try:
            base_dir = safe_episode_output_dir(db_path.parent / "outputs", episode_id)
        except ValueError as exc:
            raise HTTPException(status_code=403, detail="Invalid episode id") from exc
        base_norm = os.path.normpath(str(base_dir))
        target_norm = os.path.normpath(os.path.join(base_norm, rel_path))
        if not target_norm.startswith(base_norm + os.sep):
            raise HTTPException(status_code=403, detail="Invalid media path")
        target = Path(target_norm)
        if not target.is_file():
            raise HTTPException(status_code=404, detail="Media file not found")
        return FileResponse(target)

    @app.get("/api/media/music/{filename}")
    def stream_music_track(filename: str) -> FileResponse:
        from .bgm import DEFAULT_BGM_DIR

        base_dir = DEFAULT_BGM_DIR.resolve()
        target = (base_dir / filename).resolve()
        try:
            target.relative_to(base_dir)
        except ValueError as exc:
            raise HTTPException(status_code=403, detail="Invalid audio path") from exc
        if not target.is_file():
            raise HTTPException(status_code=404, detail="Music track not found")
        return FileResponse(target)

    @app.get("/api/episodes/{episode_id}/review")
    def episode_review(episode_id: str) -> dict[str, Any]:
        """Review screen payload: product state, QC verdict, media, 8-agent tasks & packaging."""
        episode = episode_or_404(episode_id)
        decisions = [
            {**decision, "scope": "episode"} for decision in repository.list_decisions(episode_id=episode_id, limit=50)
        ]
        known = {decision["id"] for decision in decisions}
        for decision in repository.list_decisions(project_id=str(episode["project_id"]), limit=50):
            if decision["id"] not in known:
                decisions.append({**decision, "scope": "project"})
        verdict = repository.get_qc_verdict(episode_id)
        latest_jobs = repository.list_jobs(episode_id)[:50]
        acting = repository.get_acting_direction(episode_id)
        rig_counts: dict[str, int] = {}
        if acting and isinstance(acting.get("scenes"), list):
            for sc in acting["scenes"]:
                rm = str(sc.get("rig_mode", "none"))
                rig_counts[rm] = rig_counts.get(rm, 0) + 1
        with repository._connection() as conn:
            ep_tasks = [
                {
                    "id": str(r["id"]),
                    "role": str(r["role"]),
                    "kind": str(r["kind"]),
                    "status": str(r["status"]),
                    "updated_at": str(r["updated_at"]),
                }
                for r in conn.execute(
                    "SELECT id, role, kind, status, updated_at FROM agent_tasks WHERE episode_id = ? ORDER BY created_at ASC",
                    (episode_id,),
                ).fetchall()
            ]
        return {
            "generated_at": utc_now(),
            "episode": episode,
            "media": _episode_media_summary(episode_id),
            "acting_direction": (
                {
                    "summary": acting.get("summary", ""),
                    "scene_count": acting.get("scene_count", 0),
                    "rig_counts": rig_counts,
                }
                if acting
                else None
            ),
            "packaging_review": repository.get_packaging_review(episode_id),
            "checkpoints": repository.list_video_checkpoints(episode_id),
            "agent_tasks": ep_tasks,
            "verdict": verdict
            or {
                "state": "empty",
                "detail": "quality_reports has no row for this episode.",
            },
            "decisions": decisions,
            "reviews": repository.list_reviews(episode_id),
            "jobs": latest_jobs,
            "activity": repository.list_activity(episode_id)[:50],
            "feedback": {
                "endpoint": f"/api/episodes/{episode_id}/review",
                "method": "POST",
                "available": True,
            },
            "agent_replies": {
                "state": "ok" if ep_tasks else "empty",
                "count": len(ep_tasks),
            },
        }

    @app.post("/api/episodes/{episode_id}/review", status_code=201)
    def submit_operator_feedback(episode_id: str, payload: OperatorFeedbackInput) -> dict[str, Any]:
        """Record operator feedback and hand it to the orchestrator role.

        Two real writes, no approval gate: a record-only review row (`gate=operator_feedback`,
        which is not a workflow gate so no state moves) and one `agent_tasks` row in the
        orchestrator queue (D-88: the task table is the only dispatch channel).
        """
        episode = episode_or_404(episode_id)
        note = payload.note.strip()
        if not note:
            raise HTTPException(status_code=422, detail="Feedback note must not be empty")
        review = repository.add_review(episode_id, gate="operator_feedback", decision="changes_requested", note=note)
        task = repository.create_task(
            "orchestrator",
            "operator_feedback",
            {"note": note},
            episode_id=episode_id,
            project_id=str(episode["project_id"]),
        )
        repository.add_activity(episode_id, "operator", "Operator feedback recorded for orchestrator")
        return {"review": review, "task": task}

    @app.get("/api/projects/{project_id}/bible")
    def project_bible(project_id: str) -> dict[str, Any]:
        """Channel Bible: lore, roster, relationship map, real environments/props & art direction."""
        import yaml

        from .acting_direction import load_acting_policy
        from .channel_manager import load_channel_manager_policy

        project = repository.get_project(project_id)
        if not project:
            raise HTTPException(status_code=404, detail="Project not found")
        characters = repository.list_characters(project_id)

        # Build relationship graph edges directly from characters.relationships_json
        edges: list[dict[str, str]] = []
        for ch in characters:
            raw_rel = ch.get("relationships")
            if raw_rel is None:
                try:
                    raw_rel = json.loads(str(ch.get("relationships_json") or "{}"))
                except Exception:
                    raw_rel = {}
            if isinstance(raw_rel, dict):
                for target_name, desc in raw_rel.items():
                    edges.append({"source": str(ch["name"]), "target": str(target_name), "relation": str(desc)})

        # Collect real environments (bg_*.png) & props (prop_*.png, door_*.png) from project episodes
        locations: list[dict[str, str]] = []
        props: list[dict[str, str]] = []
        ep_rows = [e for e in repository.list_episodes() if str(e.get("project_id")) == project_id]
        for ep in ep_rows:
            assets_dir = db_path.parent / "outputs" / str(ep["id"]) / "assets"
            if not assets_dir.is_dir():
                continue
            for p in sorted(assets_dir.glob("bg_*.png")):
                locations.append(
                    {
                        "name": p.stem.replace("bg_", "").replace("_", " ").title(),
                        "file": p.name,
                        "episode_id": str(ep["id"]),
                        "episode_title": str(ep["title"]),
                        "image_url": f"/api/media/episode/{ep['id']}/assets/{p.name}",
                    }
                )
            for pat in ("prop_*.png", "door_*.png", "victor_torch_arm.png"):
                for p in sorted(assets_dir.glob(pat)):
                    props.append(
                        {
                            "name": p.stem.replace("prop_", "").replace("_", " ").title(),
                            "file": p.name,
                            "episode_id": str(ep["id"]),
                            "episode_title": str(ep["title"]),
                            "image_url": f"/api/media/episode/{ep['id']}/assets/{p.name}",
                        }
                    )

        # Read real Art Direction from YAML config files (D-96)
        cfg_root = Path(__file__).resolve().parents[1] / "config" / "prompt"
        narrator_cfg: dict[str, Any] = {}
        narrator_yaml = cfg_root / "narrator_victor_kane.yaml"
        if narrator_yaml.is_file():
            narrator_cfg = yaml.safe_load(narrator_yaml.read_text(encoding="utf-8")) or {}
        acting_cfg = load_acting_policy()
        cm_cfg = load_channel_manager_policy()

        return {
            "generated_at": utc_now(),
            "project": project,
            "roster": repository.character_roster_summary(project_id),
            "characters": characters,
            "relationships": edges,
            "digest": {
                "current": repository.get_character_digest(project_id),
                "superseded_count": len(repository.get_character_digest(project_id, status="superseded")),
            },
            "environments": {
                "state": "ok" if (locations or props) else "empty",
                "locations": locations[:40],
                "props": props[:24],
                "detail": f"{len(locations)} góc nền & {len(props)} đạo cụ thực tế từ các tập đã dựng.",
            },
            "art_direction": {
                "state": "ok",
                "mode_a_flow": {
                    "summary": "Mode A (Google Flow / muse2api): video AI điện ảnh (Omni 1.1/1.2, tối đa 10s/clip) + ảnh Nano Banana Pro.",
                    "video_model": media_settings.flow_model_video,
                    "image_model": media_settings.flow_model_image,
                    "resolution": media_settings.flow_video_resolution,
                },
                "mode_b_code": {
                    "summary": "Mode B (HyperFrames GPU + 8-Agent): gothic noir graphic-novel cel-shaded, tối thiểu 18 nền/tập, khớp rig 2D phân tầng cho thực thể.",
                    "rig_modes": list((acting_cfg.rig_modes or {}).keys()),
                },
                "thumbnail_style": cm_cfg.get("thumbnail_rules") or {},
                "narrator_voice": {
                    "preset": audio_settings.default_voice,
                    "speed": audio_settings.speed,
                    "perspective": narrator_cfg.get("perspective", "first_person_victor_kane"),
                    "stages": narrator_cfg.get("stages") or [],
                },
            },
        }

    @app.patch("/api/projects/{project_id}/bible")
    def update_project_bible(project_id: str, payload: dict[str, Any]) -> dict[str, Any]:
        """Allow operator to edit and persist Channel Bible lore in studio.db."""
        project = repository.get_project(project_id)
        if not project:
            raise HTTPException(status_code=404, detail="Project not found")
        updates: dict[str, Any] = {}
        if "brand_bible" in payload:
            updates["brand_bible"] = str(payload["brand_bible"])
        if "description" in payload:
            updates["description"] = str(payload["description"])
        if not updates:
            raise HTTPException(status_code=422, detail="Provide brand_bible or description")
        updated = repository.update_project(project_id, **updates)
        return {"generated_at": utc_now(), "project": updated}

    @app.get("/api/library")
    def library() -> dict[str, Any]:
        from . import bgm, mode_b

        templates = []
        tpl_root = mode_b.DEFAULT_TEMPLATES_DIR
        if tpl_root.is_dir():
            for p in sorted(tpl_root.glob("*.html")):
                ph = mode_b.extract_template_placeholders(p.read_text(encoding="utf-8"))
                templates.append(
                    {
                        "template": p.name,
                        "is_action": p.name.startswith("action_"),
                        "asset_placeholders": ph["assets"],
                        "variable_placeholders": ph["variables"],
                    }
                )
        music_tracks = [
            {
                "name": p.name,
                "size_kb": round(p.stat().st_size / 1024, 1),
                "audio_url": f"/api/media/music/{p.name}",
            }
            for p in bgm.discover_bgm_tracks()
        ]
        rendered_episodes = []
        for ep in repository.list_episodes():
            media = _episode_media_summary(ep["id"])
            if media["master_video_url"] or media["thumbnail_url"] or media["qc_frames"]:
                rendered_episodes.append(
                    {
                        "id": ep["id"],
                        "title": ep["title"],
                        "status": ep["status"],
                        "updated_at": ep["updated_at"],
                        **media,
                    }
                )
        return {
            "state": "ok",
            "generated_at": utc_now(),
            "templates": templates,
            "music_tracks": music_tracks,
            "rendered_episodes": rendered_episodes,
            "music_dir": str(bgm.DEFAULT_BGM_DIR),
        }

    youtube_tasks: dict[str, dict[str, Any]] = {}

    @app.get("/api/schedule")
    def schedule() -> dict[str, Any]:
        from .channel_manager import load_channel_manager_policy

        policy = load_channel_manager_policy()
        cadence = policy.get("daily_publish_schedule") or {}
        episodes = repository.list_episodes()
        published = []
        queued = []
        ready = []
        for episode in episodes:
            media = _episode_media_summary(episode["id"])
            yt = media.get("youtube") or {}
            pkg = media.get("youtube_package") or None
            item = {
                "id": episode["id"],
                "title": yt.get("title") or (pkg.get("title_a") if isinstance(pkg, dict) else None) or episode["title"],
                "original_title": episode["title"],
                "status": episode["status"],
                "updated_at": episode["updated_at"],
                "youtube_video_id": yt.get("youtube_video_id"),
                "watch_url": yt.get("watch_url"),
                "studio_url": yt.get("studio_url"),
                "privacy": yt.get("privacy"),
                "publish_at": yt.get("publish_at"),
                "thumbnail_url": media.get("thumbnail_url"),
                "backup_thumbnail_url": media.get("backup_thumbnail_url"),
                "master_video_url": media.get("master_video_url"),
                "subtitles_url": media.get("subtitles_url"),
                "duration_seconds": media.get("duration_seconds"),
                "size_mb": media.get("size_mb"),
                "youtube_package": pkg,
                "active_task": youtube_tasks.get(episode["id"]),
            }
            if yt.get("publish_at"):
                queued.append(item)
            elif yt.get("youtube_video_id") or episode["status"] == "published":
                published.append(item)
            elif media.get("master_video_url"):
                ready.append(item)

        queued.sort(key=lambda row: str(row.get("publish_at") or ""))

        from .youtube_publisher import summarize_seo_evidence_meta

        ev_path = db_path.parent / "youtube_seo_evidence.json"
        seo_meta: dict[str, Any] = {"available": False, "generated_at": None, "videos_analyzed": 0, "top_tags_count": 0}
        if ev_path.is_file():
            try:
                ev = json.loads(ev_path.read_text(encoding="utf-8"))
                seo_meta = summarize_seo_evidence_meta(ev)
            except Exception:
                pass

        return {
            "generated_at": utc_now(),
            "cadence": cadence,
            "seo_evidence": seo_meta,
            "ready": {
                "state": "ok" if ready else "empty",
                "items": ready,
                "detail": "Các tập đã dựng xong master video, sẵn sàng tạo gói SEO + Thumbnail A/B và lên lịch đăng YouTube.",
            },
            "due": {
                "state": "ok" if queued else "empty",
                "items": queued,
                "detail": "Tập đã upload lên YouTube và đang chờ đến giờ tự động Public (17:00 VN).",
            },
            "published": {
                "state": "ok" if published else "empty",
                "items": published,
                "detail": "Các tập đã đẩy lên kênh Mr. Kane's Horror Stories.",
            },
            "planned": {
                "state": "ok" if cadence.get("enabled") else "empty",
                "cadence": cadence,
                "detail": (
                    f"Lịch sản xuất tự động: 1 tập/ngày, hẹn Public lúc "
                    f"{int(cadence.get('publish_hour_vn', 17)):02d}:00 GMT+7 (cron {cadence.get('production_cron_local', '0 9 * * *')})."
                ),
            },
        }

    @app.post("/api/youtube/seo-evidence/refresh")
    def refresh_seo_evidence() -> dict[str, Any]:
        from .youtube_publisher import harvest_youtube_seo_evidence

        ev_path = db_path.parent / "youtube_seo_evidence.json"
        try:
            evidence = harvest_youtube_seo_evidence(out_path=ev_path)
            return {
                "status": "ok",
                "generated_at": evidence.get("generated_at"),
                "videos_analyzed": evidence.get("videos_analyzed", 0),
                "top_tags_count": len(evidence.get("top_tags") or []),
            }
        except Exception as exc:
            raise HTTPException(status_code=502, detail=f"Không thu thập được bằng chứng SEO: {exc}") from exc

    @app.post("/api/episodes/{episode_id}/youtube/prepare")
    def prepare_youtube_package(
        episode_id: str,
        payload: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        from .youtube_publisher import prepare_episode_youtube_package, safe_episode_output_dir

        episode = episode_or_404(episode_id)
        opts = payload or {}
        try:
            out_dir = safe_episode_output_dir(db_path.parent / "outputs", episode_id)
        except ValueError as exc:
            raise HTTPException(status_code=400, detail="Invalid episode id") from exc
        try:
            result = prepare_episode_youtube_package(
                episode,
                out_dir,
                repository=repository,
                evidence_path=db_path.parent / "youtube_seo_evidence.json",
                schedule_vn_hour=int(opts.get("schedule_vn_hour", 17)),
                refresh_seo=bool(opts.get("refresh_seo", False)),
                overwrite_thumbnails=bool(opts.get("overwrite_thumbnails", False)),
            )
            return {"status": "ok", **result}
        except Exception as exc:
            raise HTTPException(status_code=422, detail=str(exc)) from exc

    @app.post("/api/episodes/{episode_id}/youtube/publish", status_code=202)
    def publish_youtube_episode(
        episode_id: str,
        background_tasks: BackgroundTasks,
        payload: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        from .youtube_publisher import publish_episode_to_youtube, resolve_master_video_path, safe_episode_output_dir

        episode_or_404(episode_id)
        try:
            out_dir = safe_episode_output_dir(db_path.parent / "outputs", episode_id)
        except ValueError as exc:
            raise HTTPException(status_code=400, detail="Invalid episode id") from exc
        if resolve_master_video_path(out_dir) is None:
            raise HTTPException(status_code=409, detail="Chưa có video master hoàn chỉnh để đăng YouTube")
        if (youtube_tasks.get(episode_id) or {}).get("state") == "running":
            raise HTTPException(status_code=409, detail="Tập này đang được upload lên YouTube")

        opts = payload or {}
        thumb_var = str(opts.get("thumbnail_variant", "a")).lower()
        title_var = str(opts.get("title_variant", "a")).lower()
        privacy = str(opts.get("privacy", "private")).lower()
        if privacy not in {"private", "unlisted", "public"}:
            raise HTTPException(status_code=422, detail="privacy phải là private, unlisted hoặc public")
        publish_at = str(opts.get("publish_at") or "").strip() or None
        schedule_hour = None if privacy == "unlisted" else int(opts.get("schedule_vn_hour", 17))

        youtube_tasks[episode_id] = {"state": "running", "started_at": utc_now(), "error": ""}

        def _bg_upload() -> None:
            try:
                receipt = publish_episode_to_youtube(
                    episode_id=episode_id,
                    output_dir=out_dir,
                    repository=repository,
                    thumbnail_variant=thumb_var,
                    title_variant=title_var,
                    privacy=privacy,
                    publish_at=publish_at,
                    schedule_vn_hour=schedule_hour,
                )
                youtube_tasks[episode_id] = {
                    "state": "completed",
                    "finished_at": utc_now(),
                    "youtube_video_id": receipt.get("youtube_video_id"),
                    "studio_url": receipt.get("studio_url"),
                    "publish_at": receipt.get("publish_at"),
                }
            except Exception as exc:
                youtube_tasks[episode_id] = {
                    "state": "failed",
                    "finished_at": utc_now(),
                    "error": str(exc),
                }

        background_tasks.add_task(_bg_upload)
        return {"status": "accepted", "episode_id": episode_id, "task": youtube_tasks[episode_id]}

    watchdog_state: dict[str, Any] = {
        "auto_enabled": os.environ.get("NIGHTMARE_WATCHDOG_ENABLED", "0").strip().lower() in {"1", "true", "yes"},
        "interval_minutes": 60,
        "last_scan_at": None,
        "last_checked_count": 0,
        "last_error": "",
    }

    @app.get("/api/analytics")
    def analytics() -> dict[str, Any]:
        from .channel_manager import load_channel_manager_policy

        policy = load_channel_manager_policy()
        metrics = repository.list_video_metrics(limit=200)
        learnings = repository.list_channel_learnings(limit=30)
        checkpoints: list[dict[str, Any]] = []
        packaging_reviews: list[dict[str, Any]] = []
        published_videos: list[dict[str, Any]] = []
        for ep in repository.list_episodes():
            ep_cps = repository.list_video_checkpoints(ep["id"])
            for cp in ep_cps:
                checkpoints.append({"episode_title": ep["title"], **cp})
            pr = repository.get_packaging_review(ep["id"])
            if pr:
                packaging_reviews.append({"episode_title": ep["title"], **pr})
            media = _episode_media_summary(ep["id"])
            if media.get("youtube"):
                published_videos.append(
                    {
                        "episode_id": ep["id"],
                        "episode_title": ep["title"],
                        "thumbnail_url": media.get("thumbnail_url"),
                        **media["youtube"],
                    }
                )
        projects = repository.list_projects()
        pref_pid = _preferred_project_id(projects, None)
        strategy_row = repository.get_strategy(pref_pid) if pref_pid else None
        strategy_dict = (
            strategy_row.get("strategy")
            if isinstance(strategy_row, dict) and isinstance(strategy_row.get("strategy"), dict)
            else strategy_row
        )
        if not (isinstance(strategy_dict, dict) and strategy_dict.get("retention_feedback")) and projects:
            for p in projects:
                cand_row = repository.get_strategy(str(p["id"]))
                cand_dict = (
                    cand_row.get("strategy")
                    if isinstance(cand_row, dict) and isinstance(cand_row.get("strategy"), dict)
                    else cand_row
                )
                if isinstance(cand_dict, dict) and cand_dict.get("retention_feedback"):
                    strategy_row = cand_row
                    strategy_dict = cand_dict
                    break
        retention_fb = strategy_dict.get("retention_feedback") if isinstance(strategy_dict, dict) else None

        policy_benchmarks = list(policy.get("benchmark_channels") or [])
        bench_file = db_path.parent / "youtube_benchmarks.json"
        live_by_handle: dict[str, dict[str, Any]] = {}
        benchmarks_generated_at = None
        if bench_file.is_file():
            try:
                raw_b = json.loads(bench_file.read_text(encoding="utf-8"))
                benchmarks_generated_at = raw_b.get("generated_at")
                for ch in raw_b.get("channels") or []:
                    if isinstance(ch, dict) and ch.get("handle"):
                        live_by_handle[str(ch["handle"]).strip().lower()] = ch
            except Exception:
                pass

        merged_benchmarks: list[dict[str, Any]] = []
        for item in policy_benchmarks:
            handle = str(item.get("handle") or "").strip()
            live = live_by_handle.get(handle.lower()) or {}
            merged_benchmarks.append(
                {
                    "handle": handle,
                    "focus": str(item.get("focus") or ""),
                    "channel_url": live.get("channel_url") or f"https://www.youtube.com/{handle}",
                    "title": live.get("title") or handle,
                    "subscribers": int(live.get("subscribers") or 0),
                    "total_views": int(live.get("total_views") or 0),
                    "video_count": int(live.get("video_count") or 0),
                    "top_videos": live.get("top_videos") or [],
                }
            )

        return {
            "generated_at": utc_now(),
            "metrics": metrics,
            "metrics_state": "ok" if (metrics or checkpoints or published_videos) else "empty",
            "published_videos": published_videos,
            "checkpoints": checkpoints,
            "learnings": learnings,
            "packaging_reviews": packaging_reviews,
            "strategy": strategy_row,
            "strategy_loop_wired": True,
            "watchdog": watchdog_state,
            "benchmarks": merged_benchmarks,
            "benchmarks_generated_at": benchmarks_generated_at,
            "retention": {
                "state": "ok" if retention_fb else "monitoring",
                "feedback": retention_fb,
                "detail": "Đã nối khép kín vào prompt kịch bản Mode C (D-127). YouTube Analytics trả biểu đồ audienceWatchRatio sau ~24h Public.",
            },
            "competitors": {
                "state": "ok",
                "channels": merged_benchmarks,
            },
            "decisions": repository.list_decisions(limit=50),
            "youtube": public_provider_status(provider_settings)["youtube"],
        }

    @app.post("/api/analytics/watchdog/run")
    def run_analytics_watchdog(payload: dict[str, Any] | None = None) -> dict[str, Any]:
        from .analytics_watchdog import sync_all_video_checkpoints

        opts = payload or {}
        ep_id = str(opts.get("episode_id") or "").strip() or None
        cp_hours_raw = opts.get("checkpoint_hours")
        cp_hours = int(cp_hours_raw) if cp_hours_raw in (12, 24, 48, "12", "24", "48") else None
        imp_raw = opts.get("impressions")
        impressions = int(imp_raw) if imp_raw not in (None, "") else None
        ctr_raw = opts.get("ctr_pct")
        ctr_pct = float(ctr_raw) if ctr_raw not in (None, "") else None
        try:
            report = sync_all_video_checkpoints(
                repo=repository,
                outputs_root=db_path.parent / "outputs",
                episode_id=ep_id,
                checkpoint_hours=cp_hours,
                impressions=impressions,
                ctr_pct=ctr_pct,
                include_scheduled=bool(opts.get("include_scheduled", True)),
            )
            watchdog_state["last_scan_at"] = report["scanned_at"]
            watchdog_state["last_checked_count"] = report["checked_count"]
            watchdog_state["last_error"] = ""
            return {"status": "ok", **report}
        except Exception as exc:
            watchdog_state["last_error"] = str(exc)
            raise HTTPException(status_code=502, detail=f"Watchdog lỗi: {exc}") from exc

    @app.post("/api/analytics/benchmarks/refresh")
    def refresh_benchmark_channels() -> dict[str, Any]:
        from .analytics_watchdog import fetch_live_benchmark_channels

        try:
            data = fetch_live_benchmark_channels(out_path=db_path.parent / "youtube_benchmarks.json")
            return {"status": "ok", **data}
        except Exception as exc:
            raise HTTPException(status_code=502, detail=f"Không quét được đối thủ YouTube: {exc}") from exc

    @app.post("/api/analytics/learnings", status_code=201)
    def create_channel_learning(payload: dict[str, Any]) -> dict[str, Any]:
        lesson = str(payload.get("lesson") or "").strip()
        if not lesson:
            raise HTTPException(status_code=422, detail="Nội dung bài học không được để trống")
        projects = repository.list_projects()
        project_id = str(payload.get("project_id") or "").strip() or _preferred_project_id(projects, None)
        if not project_id:
            raise HTTPException(status_code=404, detail="Không tìm thấy project trong database")
        created = repository.add_channel_learning(
            project_id=project_id,
            category=str(payload.get("category") or "strategy").strip() or "strategy",
            lesson=lesson,
            episode_id=str(payload.get("episode_id") or "").strip() or None,
            evidence={"source": "studio_ui"},
        )
        return {"status": "ok", "learning": created}

    def _preferred_project_id(projects: list[dict[str, Any]], requested: str | None) -> str:
        if requested:
            return requested
        for p in projects:
            if "victor kane" in str(p.get("name", "")).lower():
                return str(p["id"])
        return str(projects[0]["id"]) if projects else ""

    def _read_flow_accounts_safe() -> dict[str, Any]:
        fa_path = db_path.parent / "flow-accounts.json"
        if not fa_path.is_file():
            return {"state": "empty", "active_account": None, "accounts": []}
        try:
            raw = json.loads(fa_path.read_text(encoding="utf-8-sig"))
            accounts = []
            for idx, acc in enumerate(raw.get("accounts") or [], start=1):
                if isinstance(acc, dict):
                    accounts.append(
                        {
                            "index": acc.get("index", acc.get("id", idx)),
                            "label": acc.get("label") or acc.get("name") or f"Account {idx}",
                            "project_id": acc.get("project_id", ""),
                            "status": acc.get("status", "ready"),
                        }
                    )
            return {
                "state": "ok",
                "active_account": raw.get("active_account"),
                "total": len(accounts),
                "accounts": accounts,
            }
        except Exception as exc:
            return {"state": "error", "detail": str(exc), "accounts": []}

    @app.get("/api/settings")
    def settings_view(project_id: str | None = None) -> dict[str, Any]:
        """Provider/strategy/editable config surface covering BOTH Mode A (Flow) & Mode B (GPU)."""
        from . import mode_b
        from .channel_manager import load_channel_manager_policy

        projects = repository.list_projects()
        active_project_id = _preferred_project_id(projects, project_id)
        strategy = repository.get_strategy(active_project_id) if active_project_id else None
        cm_policy = load_channel_manager_policy()
        cadence = cm_policy.get("daily_publish_schedule") or {}
        thresh = cm_policy.get("diagnostic_thresholds") or {}
        strat_dict = _strategy_settings(strategy)

        audio_status: dict[str, Any] = {
            "mode": audio_settings.audio_mode,
            "voice": audio_settings.default_voice,
            "model": audio_settings.default_model,
            "language": audio_settings.language,
            "speed": audio_settings.speed,
            "num_step": audio_settings.num_step,
            "guidance_scale": audio_settings.guidance_scale,
            "configured": audio_settings.audio_mode == "voice_studio",
        }
        if audio_settings.audio_mode == "deterministic":
            audio_status["warning"] = (
                "audio_mode=deterministic synthesises pink noise; AGENTS.md section 4.1 forbids "
                "shipping an episode built with it."
            )
        editable_config = {
            "project_id": active_project_id,
            "default_production_mode": str(strat_dict.get("default_production_mode") or "code"),
            "mode_b_gpu": bool(strat_dict.get("mode_b_gpu", mode_b.resolve_gpu_enabled())),
            "mode_a_video_model": str(strat_dict.get("mode_a_video_model") or media_settings.flow_model_video),
            "mode_a_image_model": str(strat_dict.get("mode_a_image_model") or media_settings.flow_model_image),
            "mode_a_video_duration": int(strat_dict.get("mode_a_video_duration") or media_settings.flow_video_duration),
            "bgm_volume": float(strat_dict.get("bgm_volume", 0.22)),
            "daily_publish_enabled": bool(cadence.get("enabled", True)),
            "publish_hour_vn": int(cadence.get("publish_hour_vn", 17)),
            "production_cron_local": str(cadence.get("production_cron_local", "0 9 * * *")),
            "min_ctr_pct": float(thresh.get("min_ctr_pct", 4.0)),
            "min_avg_view_pct": float(thresh.get("min_avg_view_pct", 35.0)),
        }
        return {
            "generated_at": utc_now(),
            "providers": {**provider_payload(), "audio": audio_status},
            "editable_config": editable_config,
            "flow_accounts": _read_flow_accounts_safe(),
            "media_config": {
                "image_model": editable_config["mode_a_image_model"],
                "video_model": editable_config["mode_a_video_model"],
                "video_duration_seconds": editable_config["mode_a_video_duration"],
                "aspect_ratio": media_settings.flow_aspect_ratio,
                "resolution": media_settings.flow_video_resolution,
                "video_input_mode": media_settings.flow_video_input_mode,
                "runner_backend": media_settings.flow_runner_backend,
                "timeout_seconds": media_settings.timeout_seconds,
            },
            "strategy": strategy
            or {
                "state": "empty",
                "project_id": active_project_id,
                "detail": "Chưa có dòng project_strategy; bấm Lưu cấu hình để khởi tạo.",
            },
            "budget": {
                "state": "ok",
                "detail": "Mode A dùng Google Flow theo 7 account trong data/flow-accounts.json (clip <= 10s). Mode B dùng 0 Flow credit.",
            },
            "safety": {
                "state": "available",
                "kill_switch": repository.get_kill_switch(),
                "detail": "Kill switch lưu trong studio.db — dừng toàn bộ worker ở ranh giới job kế tiếp.",
            },
            "system": {
                "database_path": str(repository.database_path),
                "output_root": str(repository.database_path.parent / "outputs"),
                "log_files": "stdout của FastAPI & Next.js server",
            },
        }

    @app.patch("/api/settings/config")
    def update_settings_config(payload: dict[str, Any]) -> dict[str, Any]:
        """Persist operator edits to channel_manager.yaml and project_strategy cleanly."""
        import yaml

        from .channel_manager import DEFAULT_POLICY_PATH, load_channel_manager_policy

        projects = repository.list_projects()
        project_id = _preferred_project_id(projects, payload.get("project_id"))
        if not project_id:
            raise HTTPException(status_code=404, detail="No project found to store strategy")

        # 1. Validate & update channel_manager.yaml (schedule + diagnostic thresholds)
        policy = load_channel_manager_policy()
        cadence = policy.setdefault("daily_publish_schedule", {})
        thresh = policy.setdefault("diagnostic_thresholds", {})

        if "daily_publish_enabled" in payload:
            cadence["enabled"] = bool(payload["daily_publish_enabled"])
        if "publish_hour_vn" in payload:
            hour = int(payload["publish_hour_vn"])
            if not (0 <= hour <= 23):
                raise HTTPException(status_code=422, detail="publish_hour_vn must be 0..23")
            cadence["publish_hour_vn"] = hour
            cadence["publish_utc_hour"] = (hour - 7) % 24
        if "production_cron_local" in payload:
            cadence["production_cron_local"] = str(payload["production_cron_local"]).strip() or "0 9 * * *"
        if "min_ctr_pct" in payload:
            thresh["min_ctr_pct"] = max(0.5, min(30.0, float(payload["min_ctr_pct"])))
        if "min_avg_view_pct" in payload:
            thresh["min_avg_view_pct"] = max(5.0, min(95.0, float(payload["min_avg_view_pct"])))

        DEFAULT_POLICY_PATH.write_text(
            yaml.safe_dump(policy, sort_keys=False, allow_unicode=True),
            encoding="utf-8",
        )

        # 2. Update project_strategy in studio.db (Mode A/B/C selection, GPU, BGM volume)
        current_strat = repository.get_strategy(project_id)
        merged = _strategy_settings(current_strat)
        if "default_production_mode" in payload:
            mode_val = str(payload["default_production_mode"]).strip().lower()
            if mode_val not in _PRODUCTION_MODE_LABELS:
                allowed = ", ".join(f"'{mode}' ({label})" for mode, label in _PRODUCTION_MODE_LABELS.items())
                raise HTTPException(
                    status_code=422,
                    detail=f"default_production_mode must be one of {allowed}",
                )
            merged["default_production_mode"] = mode_val
        if "mode_b_gpu" in payload:
            merged["mode_b_gpu"] = bool(payload["mode_b_gpu"])
        if "mode_a_video_model" in payload:
            merged["mode_a_video_model"] = str(payload["mode_a_video_model"]).strip()
        if "mode_a_image_model" in payload:
            merged["mode_a_image_model"] = str(payload["mode_a_image_model"]).strip()
        if "mode_a_video_duration" in payload:
            dur = int(payload["mode_a_video_duration"])
            if not (4 <= dur <= 10):
                raise HTTPException(status_code=422, detail="mode_a_video_duration must be 4..10s (D-97)")
            merged["mode_a_video_duration"] = dur
        if "bgm_volume" in payload:
            vol = float(payload["bgm_volume"])
            if not (0.05 <= vol <= 0.8):
                raise HTTPException(status_code=422, detail="bgm_volume must be 0.05..0.80")
            merged["bgm_volume"] = round(vol, 3)

        repository.update_strategy(
            project_id,
            merged,
            "Operator updated studio configuration via /settings UI",
            {"source": "settings_ui", "updated_keys": sorted(payload.keys())},
            role="orchestrator",
        )
        return settings_view(project_id=project_id)

    @app.get("/")
    def index() -> FileResponse:
        return FileResponse(Path(__file__).parent / "static" / "index.html")

    @app.get("/app.js")
    def app_js() -> FileResponse:
        return FileResponse(Path(__file__).parent / "static" / "app.js", media_type="application/javascript")

    @app.get("/styles.css")
    def styles() -> FileResponse:
        return FileResponse(Path(__file__).parent / "static" / "styles.css", media_type="text/css")

    @app.post("/api/kill")
    def kill_switch(payload: dict[str, Any] | None = None) -> dict[str, Any]:
        """Bật/tắt kill switch toàn cục.

        Trạng thái nằm trong DB nên worker ở process khác cũng dừng — không chỉ
        tiến trình API. Kill switch dừng ở **ranh giới job**: job đang chạy
        được chạy nốt, job kế tiếp thì không.
        """
        body = payload or {}
        active = bool(body.get("active", True))
        reason = str(body.get("reason") or "")
        state = repository.set_kill_switch(active, reason)
        return {"generated_at": utc_now(), **state}

    @app.get("/api/kill")
    def kill_switch_state() -> dict[str, Any]:
        """Trạng thái kill switch hiện tại."""
        return {"generated_at": utc_now(), **repository.get_kill_switch()}

    @app.get("/api/batches")
    def list_batches(
        project_id: str | None = Query(default=None), limit: int = Query(default=20, ge=1, le=100)
    ) -> dict[str, Any]:
        items = repository.list_episode_batches(project_id=project_id, limit=limit)
        return {"batches": items, "total": len(items)}

    @app.get("/api/episodes/{episode_id}/mode-b-overview")
    def mode_b_overview(episode_id: str) -> dict[str, Any]:
        ep = repository.get_episode(episode_id)
        if not ep:
            raise HTTPException(status_code=404, detail="Episode not found")
        assets = repository.list_assets(episode_id)
        specs = repository.list_specs(episode_id)
        acting = repository.get_acting_direction(episode_id)
        cast = repository.get_episode_cast(episode_id)
        package = repository.get_episode_package(episode_id)
        qc = repository.get_qc_verdict(episode_id)
        packaging = repository.get_packaging_review(episode_id)
        jobs = repository.list_jobs(episode_id)
        tasks = [t for t in repository.list_pending_tasks(limit=100) if t.get("episode_id") == episode_id]
        scenes = list(ep.get("storyboard") or [])
        clips_ready = sum(1 for s in scenes if s.get("video_path"))
        return {
            "episode": {
                "id": ep["id"],
                "project_id": ep["project_id"],
                "title": ep["title"],
                "status": ep["status"],
                "production_mode": ep.get("production_mode", "flow"),
                "blocked_reason": ep.get("blocked_reason", ""),
                "has_beats": bool(ep.get("script_draft")),
                "has_script": bool(ep.get("script_final")),
                "scene_count": len(scenes),
                "clips_ready": clips_ready,
                "output_path": ep.get("output_path", ""),
            },
            "cast": cast,
            "acting": acting or {"scenes": [], "summary": ""},
            "assets": assets,
            "specs_count": len(specs),
            "specs_sample": specs[:30],
            "package": package,
            "packaging_review": packaging,
            "qc_verdict": qc,
            "jobs": jobs,
            "pending_tasks": tasks,
        }

    # ACP UI Host (local interactive Orchestrator workspace, strictly isolated from Studio Core).
    from .acp import AcpSessionManager, create_acp_router

    acp_manager = AcpSessionManager(repository)
    app.state.acp_manager = acp_manager
    app.include_router(create_acp_router(lambda: app.state.acp_manager))

    watchdog_stop = threading.Event()
    if watchdog_state["auto_enabled"]:

        def _watchdog_loop() -> None:
            from .analytics_watchdog import sync_all_video_checkpoints

            while not watchdog_stop.wait(timeout=float(watchdog_state["interval_minutes"]) * 60.0):
                try:
                    rep = sync_all_video_checkpoints(
                        repo=repository,
                        outputs_root=db_path.parent / "outputs",
                        include_scheduled=False,
                    )
                    watchdog_state["last_scan_at"] = rep["scanned_at"]
                    watchdog_state["last_checked_count"] = rep["checked_count"]
                    watchdog_state["last_error"] = ""
                except Exception as exc:
                    watchdog_state["last_error"] = str(exc)

        threading.Thread(target=_watchdog_loop, name="youtube-watchdog", daemon=True).start()

    @app.on_event("shutdown")
    async def _shutdown_acp() -> None:
        watchdog_stop.set()
        await app.state.acp_manager.shutdown_all()

    return app


app = create_app()
