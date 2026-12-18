"""Firecrawl-based story discovery — replaces Reddit scraping with Firecrawl API.

Set FIRECRAWL_API_KEY in .env. Discovers r/nosleep stories via Firecrawl search/scrape.
Falls back to existing RedditSourceProvider if key not set.
"""

from __future__ import annotations

import json
import os
from urllib.request import Request, urlopen
from urllib.error import HTTPError

from .discovery import SourceStory

FIRECRAWL_BASE = "https://api.firecrawl.dev/v2"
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
    low = url.lower().rstrip("/")
    if "/r/nosleep/comments/" in low:
        return True
    if "creepypasta.com/" in low:
        # Exclude root homepage, category/tag listings, author pages, and pagination
        if low in ("https://www.creepypasta.com", "http://www.creepypasta.com"):
            return False
        if any(seg in low for seg in ("/category/", "/tag/", "/author/", "/page/", "/submit", "/about", "/wiki")):
            return False
        return True
    return False


def _is_standalone_story(title: str) -> bool:
    low = title.lower()
    return not any(
        tok in low
        for tok in ("part 2", "part 3", "part 4", "part 5", "[update]", "update:", "scary work stories", "read online")
    )


def discover_firecrawl_batch(
    existing_urls: set[str],
    *,
    count: int = 10,
    min_chars: int = 1200,
) -> list[SourceStory]:
    """Discover up to ``count`` distinct uncrawled standalone horror stories via Firecrawl v2."""
    seen = set(existing_urls)
    found: list[SourceStory] = []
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
            canonical = url.split("#", 1)[0].split("?", 1)[0].rstrip("/")
            if not url or url in seen or canonical in seen or not _is_valid_story_url(url):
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
            seen.add(url)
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
