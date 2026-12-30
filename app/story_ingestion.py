"""Ingest coordinator cho story library.

Adapter discovery chỉ cung cấp candidate; coordinator chịu canonical URL, giới hạn
body, idempotent upsert và checkpoint từng candidate. Module không gọi mạng.
"""
from __future__ import annotations

from dataclasses import asdict, dataclass
from typing import Any, Iterable, Protocol

from .repository import StudioRepository
from .story_library import DEFAULT_MAX_BODY_CHARS, DEFAULT_MIN_BODY_CHARS, StoryError, canonicalize_url


@dataclass(frozen=True)
class IngestCandidate:
    title: str
    url: str
    text: str = ""
    source: str = "reddit"
    subreddit: str = ""
    author: str = ""
    metadata: dict[str, Any] | None = None


class StoryCandidateAdapter(Protocol):
    def discover_candidates(self, config: dict[str, Any]) -> Iterable[IngestCandidate]: ...


class StaticCandidateAdapter:
    """Adapter fixture dùng cho dry-run/test, không có side effect mạng."""

    def __init__(self, candidates: Iterable[IngestCandidate]):
        self.candidates = tuple(candidates)

    def discover_candidates(self, config: dict[str, Any]) -> Iterable[IngestCandidate]:
        return self.candidates


class StoryIngestionCoordinator:
    def __init__(
        self,
        repository: StudioRepository,
        *,
        min_body_chars: int = DEFAULT_MIN_BODY_CHARS,
        max_body_chars: int = DEFAULT_MAX_BODY_CHARS,
        max_candidates: int = 100,
    ) -> None:
        self.repository = repository
        self.min_body_chars = max(0, int(min_body_chars))
        self.max_body_chars = max(1, int(max_body_chars))
        self.max_candidates = max(1, int(max_candidates))

    def ingest_candidates(
        self,
        project_id: str,
        candidates: Iterable[IngestCandidate],
        *,
        run_id: str | None = None,
        trigger: str = "manual",
        config: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        run = self.repository.get_crawl_run(run_id) if run_id else self.repository.create_crawl_run(
            project_id, trigger=trigger, config=config or {}
        )
        if not run or run["project_id"] != project_id:
            raise StoryError("Crawl run không thuộc project", code="crawl_run_project_mismatch", status_code=409)
        stats = dict(run.get("stats") or {})
        stats.setdefault("seen", 0)
        stats.setdefault("ingested", 0)
        stats.setdefault("duplicates", 0)
        stats.setdefault("rejected", 0)
        stats.setdefault("failed", 0)
        checkpoint = dict(run.get("checkpoint") or {})
        processed = set(checkpoint.get("canonical_urls") or [])
        results: list[dict[str, Any]] = []

        for index, candidate in enumerate(candidates):
            if index >= self.max_candidates:
                break
            stats["seen"] += 1
            canonical = canonicalize_url(candidate.url)
            if not canonical:
                stats["failed"] += 1
                results.append({"url": candidate.url, "status": "failed", "error": "invalid_url"})
                continue
            crawl_candidate = self.repository.upsert_crawl_candidate(
                run["id"], url=candidate.url, title=candidate.title,
                metadata={"source": candidate.source, **(candidate.metadata or {})},
            )
            if canonical in processed:
                stats["duplicates"] += 1
                results.append({"url": canonical, "status": "duplicate", "candidate_id": crawl_candidate["id"]})
                continue
            try:
                story, created = self.repository.upsert_story_candidate(
                    project_id, url=candidate.url, title=candidate.title, text=candidate.text,
                    source=candidate.source, subreddit=candidate.subreddit, author=candidate.author,
                    metadata=candidate.metadata or {}, min_body_chars=self.min_body_chars,
                    max_body_chars=self.max_body_chars, status="crawled",
                )
                processed.add(canonical)
                checkpoint["canonical_urls"] = sorted(processed)
                checkpoint["last_index"] = index
                if created:
                    stats["ingested"] += 1
                else:
                    stats["duplicates"] += 1
                self.repository.record_candidate_attempt(
                    crawl_candidate["id"], story_id=story["id"], status="completed"
                )
                results.append({"url": canonical, "status": "ingested" if created else "duplicate", "story_id": story["id"]})
            except (StoryError, ValueError) as exc:
                stats["failed"] += 1
                self.repository.record_candidate_attempt(
                    crawl_candidate["id"], status="failed", error_code=getattr(exc, "code", "ingest_error"),
                    error_message=str(exc), retryable=False,
                )
                results.append({"url": canonical, "status": "failed", "error": str(exc)})
            self.repository.update_crawl_run(run["id"], checkpoint=checkpoint, stats=stats)

        self.repository.update_crawl_run(run["id"], status="completed", checkpoint=checkpoint, stats=stats, finish=True)
        return {"run_id": run["id"], "stats": stats, "results": results, "episode_created": False}


def candidate_from_source_story(source: Any, *, source_name: str = "reddit") -> IngestCandidate:
    """Convert existing SourceStory-like adapters without importing discovery modules."""
    return IngestCandidate(
        title=str(getattr(source, "title", "")), url=str(getattr(source, "url", "")),
        text=str(getattr(source, "text", "")), source=source_name,
    )
