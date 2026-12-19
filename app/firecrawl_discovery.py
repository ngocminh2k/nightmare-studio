"""Firecrawl-based story discovery — replaces Reddit scraping with Firecrawl API.

Set FIRECRAWL_API_KEY in .env. Discovers r/nosleep stories via Firecrawl search/scrape.
Falls back to existing RedditSourceProvider if key not set.
"""

from __future__ import annotations

import html
import json
import os
import re
from urllib.error import HTTPError
from urllib.parse import urlencode, urlparse
from urllib.request import Request, urlopen

from .discovery import SourceStory

FIRECRAWL_BASE = "https://api.firecrawl.dev/v2"
ARCTIC_SHIFT_POSTS_URL = "https://arctic-shift.photon-reddit.com/api/posts/search"
_NOSLEEP_LISTING = "https://www.reddit.com/r/nosleep/top/?t=week"


def _api_key() -> str:
    key = os.getenv("FIRECRAWL_API_KEY", "").strip()
    if not key:
        raise RuntimeError("FIRECRAWL_API_KEY not set")
    return key


def _post(path: str, body: dict) -> dict:
    data = json.dumps(body).encode()
    req = Request(
        f"{FIRECRAWL_BASE}{path}",
        data=data,
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {_api_key()}"},
    )
    try:
        with urlopen(req, timeout=60) as r:
            return json.loads(r.read())
    except HTTPError as e:
        raise RuntimeError(f"Firecrawl {path} HTTP {e.code}: {e.read().decode()[:200]}") from e


def _scrape_post(url: str) -> str:
    """Scrape a single Reddit post, return markdown body."""
    result = _post("/scrape", {"url": url, "formats": ["markdown"]})
    return result.get("data", {}).get("markdown") or ""


def _extract_search_posts(result: dict) -> list[dict]:
    """Support both Firecrawl v2 (`data.web`) and legacy v1 (`data` list) shapes."""
    data = result.get("data")
    if isinstance(data, dict):
        return list(data.get("web") or [])
    if isinstance(data, list):
        return list(data)
    return []


def _clean_story_markdown(md: str) -> str:
    """Strip nav links/images/boilerplate from scraped markdown, keeping prose paragraphs."""
    lines: list[str] = []
    for raw in md.splitlines():
        ln = raw.strip()
        if not ln or len(ln) <= 20:
            continue
        if ln.startswith(("http", "![", "[![", "Share ", "Tweet ", "Pin ", "Copyright ", "Subscribe")):
            continue
        if ln.startswith("[") and "](" in ln and ln.endswith(")"):
            continue
        lines.append(ln)
    return "\n".join(lines[:260]).strip()


def discover_firecrawl(existing_urls: set[str]) -> SourceStory:
    """Find an uncrawled horror story via Firecrawl v2 search."""
    result = _post(
        "/search",
        {
            "query": "site:reddit.com/r/nosleep horror story",
            "limit": 20,
            "scrapeOptions": {"formats": ["markdown"]},
        },
    )
    posts = _extract_search_posts(result)

    for post in posts:
        url = post.get("url", "")
        if not url or url in existing_urls:
            continue
        if "/r/nosleep/comments/" not in url and "creepypasta.com/" not in url:
            continue

        title = post.get("title") or post.get("metadata", {}).get("title") or ""
        md = post.get("markdown") or post.get("content") or ""
        if not md:
            try:
                md = _scrape_post(url)
            except Exception:
                continue

        text = _clean_story_markdown(md)
        if len(text) > 500:
            return SourceStory(title=title.strip(), url=url, text=text)

    raise RuntimeError("No uncrawled r/nosleep story found via Firecrawl")


_DISCOVERY_QUERIES: tuple[str, ...] = (
    "site:creepypasta.com horror story forest tunnel night shift",
    "site:creepypasta.com abandoned house rules basement door",
    "site:creepypasta.com rural highway cabin woods entity",
    "site:creepypasta.com lighthouse ocean bunker stalking",
)


def _is_valid_story_url(url: str) -> bool:
    parsed = urlparse(url.strip())
    host = (parsed.hostname or "").lower()
    path = (parsed.path or "").lower().rstrip("/")
    if host in ("reddit.com", "www.reddit.com", "old.reddit.com") and "/r/nosleep/comments/" in path:
        return True
    if host in ("creepypasta.com", "www.creepypasta.com") and path:
        # Exclude root homepage, category/tag listings, author pages, and pagination
        if any(seg in path for seg in ("/category/", "/tag/", "/author/", "/page/", "/submit", "/about", "/wiki")):
            return False
        return True
    return False


_SEQUEL_RE = re.compile(
    r"(?:\b(?:part|pt\.?)\s*(?:[2-9]|\d{2,}|ii|iii|iv|v|vi|final)\b|\bfinal\s+part\b|\[?\bupdate\b\]?:?|\booc\b)",
    re.IGNORECASE,
)


def _is_standalone_story(title: str) -> bool:
    low = title.lower()
    if _SEQUEL_RE.search(title):
        return False
    return not any(tok in low for tok in ("scary work stories", "read online"))


def _clean_nosleep_text(raw: str) -> str:
    """Unescape Reddit entities and strip zero-width/markdown link noise."""
    text = html.unescape(raw or "").replace("\u200b", "").replace("\r\n", "\n")
    lines: list[str] = []
    for line in text.splitlines():
        s = line.strip()
        if not s:
            if lines and lines[-1] != "":
                lines.append("")
            continue
        if s.startswith(("http://", "https://", "Edit:", "EDIT:")):
            continue
        lines.append(s)
    return "\n".join(lines).strip()


def _canonical_url(url: str) -> str:
    return url.split("#", 1)[0].split("?", 1)[0].rstrip("/")


def _fetch_nosleep_page(*, limit: int = 100, before: int | None = None) -> list[dict]:
    params: dict[str, object] = {
        "subreddit": "nosleep",
        "limit": max(1, min(limit, 100)),
        "sort": "desc",
    }
    if before is not None:
        params["before"] = int(before)
    req = Request(
        f"{ARCTIC_SHIFT_POSTS_URL}?{urlencode(params)}",
        headers={"User-Agent": "nightmare-studio/1.0 (+r/nosleep-discovery)"},
    )
    with urlopen(req, timeout=30) as resp:
        payload = json.loads(resp.read())
    return list(payload.get("data") or [])


def discover_nosleep_batch(
    existing_urls: set[str],
    *,
    count: int = 10,
    min_words: int = 1000,
    max_words: int = 6000,
    min_score: int = 10,
    max_pages: int = 5,
) -> list[SourceStory]:
    """Discover up to ``count`` standalone uncrawled r/nosleep stories ranked by score."""
    seen = {_canonical_url(u) for u in existing_urls if u}
    candidates: list[tuple[int, SourceStory]] = []
    before: int | None = None

    for _ in range(max(1, max_pages)):
        rows = _fetch_nosleep_page(limit=100, before=before)
        if not rows:
            break
        oldest_utc: int | None = None
        for row in rows:
            created = row.get("created_utc")
            if isinstance(created, (int, float)):
                c_int = int(created)
                oldest_utc = c_int if oldest_utc is None else min(oldest_utc, c_int)

            permalink = str(row.get("permalink") or "").strip()
            if "/r/nosleep/comments/" not in permalink:
                continue
            url = f"https://www.reddit.com{permalink}" if permalink.startswith("/") else permalink
            canonical = _canonical_url(url)
            if canonical in seen:
                continue

            title = html.unescape(str(row.get("title") or "")).strip()
            if not title or not _is_standalone_story(title):
                continue

            raw_body = str(row.get("selftext") or "").strip()
            if not raw_body or raw_body.lower() in ("[removed]", "[deleted]"):
                continue
            text = _clean_nosleep_text(raw_body)
            word_count = len(text.split())
            if word_count < min_words or word_count > max_words:
                continue

            score = int(row.get("score") or 0)
            if score < min_score:
                continue

            seen.add(canonical)
            candidates.append((score, SourceStory(title=title, url=url, text=text)))

        if len(candidates) >= count * 2 or oldest_utc is None or oldest_utc == before:
            break
        before = oldest_utc

    candidates.sort(key=lambda item: item[0], reverse=True)
    return [story for _, story in candidates[:count]]


def discover_firecrawl_batch(
    existing_urls: set[str],
    *,
    count: int = 10,
    min_chars: int = 1200,
) -> list[SourceStory]:
    """Discover up to ``count`` distinct uncrawled standalone stories (r/nosleep first, Firecrawl fallback)."""
    seen = {_canonical_url(u) for u in existing_urls if u}
    found: list[SourceStory] = []

    try:
        nosleep = discover_nosleep_batch(existing_urls, count=count)
        for story in nosleep:
            seen.add(_canonical_url(story.url))
            found.append(story)
    except Exception:
        pass

    if len(found) >= count:
        return found[:count]

    for query in _DISCOVERY_QUERIES:
        if len(found) >= count:
            break
        result = _post(
            "/search",
            {
                "query": query,
                "limit": 15,
                "scrapeOptions": {"formats": ["markdown"]},
            },
        )
        for post in _extract_search_posts(result):
            if len(found) >= count:
                break
            url = str(post.get("url") or "").strip()
            canonical = _canonical_url(url)
            if not url or canonical in seen or not _is_valid_story_url(url):
                continue
            title = str(post.get("title") or (post.get("metadata") or {}).get("title") or "").strip()
            title = (
                title.replace(" - Creepypasta", "")
                .replace(" | Creepypasta", "")
                .replace(" : nosleep", "")
                .replace(" - Reddit", "")
                .strip()
            )
            if not title or not _is_standalone_story(title):
                continue
            md = str(post.get("markdown") or post.get("content") or "")
            if not md:
                try:
                    md = _scrape_post(url)
                except Exception:
                    continue
            text = _clean_story_markdown(md)
            if len(text) < min_chars:
                continue
            seen.add(canonical)
            found.append(SourceStory(title=title, url=url, text=text))
    return found


class FirecrawlSourceProvider:
    """Drop-in replacement for RedditSourceProvider using Firecrawl API."""

    def discover(self, existing_urls: set[str]) -> SourceStory:
        return discover_firecrawl(existing_urls)

    def discover_batch(self, existing_urls: set[str], *, count: int = 10) -> list[SourceStory]:
        return discover_firecrawl_batch(existing_urls, count=count)

    @staticmethod
    def available() -> bool:
        return bool(os.getenv("FIRECRAWL_API_KEY", "").strip())
