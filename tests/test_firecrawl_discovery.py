"""Unit tests for app.firecrawl_discovery — no network, API key only via env."""

from __future__ import annotations

import json
from unittest.mock import patch
from urllib.error import HTTPError

import pytest

from app.firecrawl_discovery import (
    FirecrawlSourceProvider,
    _api_key,
    _post,
    _scrape_post,
    discover_firecrawl,
)

STORY_URL = "https://www.reddit.com/r/nosleep/comments/abc123/some_story/"
LONG_BODY = "x" * 600


class _FakeResponse:
    def __init__(self, payload: dict) -> None:
        self._payload = json.dumps(payload).encode("utf-8")

    def read(self) -> bytes:
        return self._payload

    def __enter__(self) -> "_FakeResponse":
        return self

    def __exit__(self, *exc: object) -> bool:
        return False


@pytest.fixture(autouse=True)
def _api_key_env(monkeypatch):
    monkeypatch.setenv("FIRECRAWL_API_KEY", "test-key")


# --------------------------------------------------------------------------- #
# helpers
# --------------------------------------------------------------------------- #


def test_api_key_requires_environment(monkeypatch):
    monkeypatch.delenv("FIRECRAWL_API_KEY", raising=False)

    with pytest.raises(RuntimeError, match="FIRECRAWL_API_KEY not set"):
        _api_key()


def test_api_key_trims_whitespace(monkeypatch):
    monkeypatch.setenv("FIRECRAWL_API_KEY", "  spaced-key  ")

    assert _api_key() == "spaced-key"


def test_post_returns_parsed_json():
    with patch(
        "app.firecrawl_discovery.urlopen", return_value=_FakeResponse({"data": [{"url": STORY_URL}]})
    ) as mock_open:
        result = _post("/search", {"query": "x"})

    assert result == {"data": [{"url": STORY_URL}]}
    request = mock_open.call_args[0][0]
    assert request.full_url == "https://api.firecrawl.dev/v2/search"
    assert request.headers["Authorization"] == "Bearer test-key"


def test_post_wraps_http_error():
    error = HTTPError("https://api.firecrawl.dev/v2/search", 402, "Payment Required", {}, None)

    with patch("app.firecrawl_discovery.urlopen", side_effect=error):
        with pytest.raises(RuntimeError, match="Firecrawl /search HTTP 402"):
            _post("/search", {"query": "x"})


def test_post_propagates_missing_api_key(monkeypatch):
    monkeypatch.delenv("FIRECRAWL_API_KEY", raising=False)

    with pytest.raises(RuntimeError, match="FIRECRAWL_API_KEY not set"):
        _post("/search", {"query": "x"})


def test_scrape_post_returns_markdown():
    payload = {"data": {"markdown": LONG_BODY}}

    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(payload)):
        assert _scrape_post(STORY_URL) == LONG_BODY


def test_scrape_post_returns_empty_when_markdown_missing():
    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse({"data": {}})):
        assert _scrape_post(STORY_URL) == ""


# --------------------------------------------------------------------------- #
# discover_firecrawl
# --------------------------------------------------------------------------- #


def test_discover_returns_story_from_pre_scraped_markdown():
    result = {
        "data": [
            {
                "url": STORY_URL,
                "title": "A Noisy Story",
                "markdown": LONG_BODY,
            }
        ]
    }

    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(result)):
        story = discover_firecrawl(set())

    assert story.title == "A Noisy Story"
    assert story.url == STORY_URL
    assert story.text == LONG_BODY


def test_discover_uses_metadata_title_and_content_fallback():
    result = {
        "data": [
            {
                "url": STORY_URL,
                "metadata": {"title": "Metadata Title"},
                "content": LONG_BODY,
            }
        ]
    }

    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(result)):
        story = discover_firecrawl(set())

    assert story.title == "Metadata Title"
    assert story.text == LONG_BODY


def test_discover_fetches_post_when_markdown_missing():
    search_result = {"data": [{"url": STORY_URL, "title": "Fetched"}]}
    scrape_result = {"data": {"markdown": LONG_BODY}}

    with patch(
        "app.firecrawl_discovery.urlopen", side_effect=[_FakeResponse(search_result), _FakeResponse(scrape_result)]
    ):
        story = discover_firecrawl(set())

    assert story.title == "Fetched"
    assert story.text == LONG_BODY


def test_discover_skips_existing_and_unrelated_urls():
    result = {
        "data": [
            {"url": "", "markdown": LONG_BODY},
            {"url": "https://example.com/not-reddit", "markdown": LONG_BODY},
            {"url": STORY_URL, "markdown": LONG_BODY},
        ]
    }

    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(result)):
        with pytest.raises(RuntimeError, match="No uncrawled r/nosleep story found via Firecrawl"):
            discover_firecrawl({STORY_URL})


def test_discover_skips_post_when_scrape_fails():
    search_result = {"data": [{"url": STORY_URL, "title": "Broken"}]}
    error = HTTPError("https://api.firecrawl.dev/v1/scrape", 500, "Server Error", {}, None)

    with patch("app.firecrawl_discovery.urlopen", side_effect=[_FakeResponse(search_result), error]):
        with pytest.raises(RuntimeError, match="No uncrawled r/nosleep story found via Firecrawl"):
            discover_firecrawl(set())


def test_discover_raises_when_body_is_too_short():
    result = {"data": [{"url": STORY_URL, "title": "Short", "markdown": "too short"}]}

    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(result)):
        with pytest.raises(RuntimeError, match="No uncrawled r/nosleep story found via Firecrawl"):
            discover_firecrawl(set())


def test_discover_strips_link_lines_from_body():
    body = f"https://example.com/redirect\n{LONG_BODY}"
    result = {"data": [{"url": STORY_URL, "title": "Linked", "markdown": body}]}

    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(result)):
        story = discover_firecrawl(set())

    assert "https://example.com/redirect" not in story.text
    assert story.text == LONG_BODY


# --------------------------------------------------------------------------- #
# FirecrawlSourceProvider
# --------------------------------------------------------------------------- #


def test_provider_delegates_to_discover_firecrawl():
    result = {"data": [{"url": STORY_URL, "title": "Provider Story", "markdown": LONG_BODY}]}

    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(result)):
        story = FirecrawlSourceProvider().discover(set())

    assert story.title == "Provider Story"


def test_provider_available_depends_on_api_key(monkeypatch):
    monkeypatch.setenv("FIRECRAWL_API_KEY", "  ")
    assert FirecrawlSourceProvider.available() is False

    monkeypatch.setenv("FIRECRAWL_API_KEY", "key")
    assert FirecrawlSourceProvider.available() is True

    monkeypatch.delenv("FIRECRAWL_API_KEY", raising=False)
    assert FirecrawlSourceProvider.available() is False


def test_discover_firecrawl_batch_deduplicates_and_skips_sequels():
    from app.firecrawl_discovery import discover_firecrawl_batch

    body = "A chilling paragraph of horror narration. " * 40
    payload = {
        "data": [
            {
                "url": "https://www.reddit.com/r/nosleep/comments/1/story_one/",
                "title": "The Night Shift",
                "markdown": body,
            },
            {
                "url": "https://www.reddit.com/r/nosleep/comments/2/story_part2/",
                "title": "The Night Shift (Part 2)",
                "markdown": body,
            },
            {"url": "https://www.reddit.com/r/nosleep/comments/1/story_one/", "title": "Duplicate", "markdown": body},
            {
                "url": "https://www.reddit.com/r/nosleep/comments/3/story_three/",
                "title": "The Locked Cellar",
                "markdown": body,
            },
        ]
    }
    with (
        patch("app.firecrawl_discovery.discover_nosleep_batch", side_effect=RuntimeError("offline")),
        patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(payload)),
    ):
        stories = discover_firecrawl_batch(set(), count=2)

    assert len(stories) == 2
    assert [s.title for s in stories] == ["The Night Shift", "The Locked Cellar"]


def test_discover_nosleep_batch_filters_ranks_and_deduplicates():
    from app.firecrawl_discovery import discover_nosleep_batch

    good_text = " ".join(["shadow"] * 1200)
    short_text = " ".join(["short"] * 150)
    payload = {
        "data": [
            {
                "title": "Already Used Story",
                "permalink": "/r/nosleep/comments/used1/already_used/",
                "selftext": good_text,
                "score": 900,
                "created_utc": 1700000100,
            },
            {
                "title": "Removed Post",
                "permalink": "/r/nosleep/comments/rem1/removed/",
                "selftext": "[removed]",
                "score": 500,
                "created_utc": 1700000090,
            },
            {
                "title": "My Town Has Rules (Part 2)",
                "permalink": "/r/nosleep/comments/seq1/part_2/",
                "selftext": good_text,
                "score": 800,
                "created_utc": 1700000080,
            },
            {
                "title": "Too Short Tale",
                "permalink": "/r/nosleep/comments/short1/short/",
                "selftext": short_text,
                "score": 700,
                "created_utc": 1700000070,
            },
            {
                "title": "Lower Score Standalone",
                "permalink": "/r/nosleep/comments/ok1/lower_score/",
                "selftext": good_text,
                "score": 45,
                "created_utc": 1700000060,
            },
            {
                "title": "Highest Score Standalone",
                "permalink": "/r/nosleep/comments/ok2/highest_score/",
                "selftext": good_text,
                "score": 320,
                "created_utc": 1700000050,
            },
        ]
    }
    existing = {"https://www.reddit.com/r/nosleep/comments/used1/already_used"}
    with patch("app.firecrawl_discovery.urlopen", return_value=_FakeResponse(payload)):
        stories = discover_nosleep_batch(existing, count=2, min_words=1000, min_score=10)

    assert [s.title for s in stories] == ["Highest Score Standalone", "Lower Score Standalone"]
    assert all("/r/nosleep/comments/" in s.url for s in stories)


def test_discover_nosleep_batch_paginates_with_before_cursor():
    from app.firecrawl_discovery import discover_nosleep_batch

    good_text = " ".join(["corridor"] * 1100)
    page1 = {
        "data": [
            {
                "title": "Page One Story",
                "permalink": "/r/nosleep/comments/p1/page_one/",
                "selftext": good_text,
                "score": 120,
                "created_utc": 1700001000,
            }
        ]
    }
    page2 = {
        "data": [
            {
                "title": "Page Two Story",
                "permalink": "/r/nosleep/comments/p2/page_two/",
                "selftext": good_text,
                "score": 210,
                "created_utc": 1700000500,
            }
        ]
    }
    with patch(
        "app.firecrawl_discovery.urlopen", side_effect=[_FakeResponse(page1), _FakeResponse(page2)]
    ) as mock_open:
        stories = discover_nosleep_batch(set(), count=2, min_words=1000, min_score=10, max_pages=2)

    assert len(stories) == 2
    assert stories[0].title == "Page Two Story"
    assert stories[1].title == "Page One Story"
    second_url = mock_open.call_args_list[1][0][0].full_url
    assert "before=1700001000" in second_url


def test_discover_firecrawl_batch_prefers_nosleep_first():
    from app.discovery import SourceStory
    from app.firecrawl_discovery import discover_firecrawl_batch

    nosleep = [
        SourceStory(
            title="Real Nosleep",
            url="https://www.reddit.com/r/nosleep/comments/xyz/real_nosleep/",
            text="word " * 1200,
        )
    ]
    with (
        patch("app.firecrawl_discovery.discover_nosleep_batch", return_value=nosleep),
        patch("app.firecrawl_discovery.urlopen") as mock_open,
    ):
        stories = discover_firecrawl_batch(set(), count=1)

    assert stories == nosleep
    mock_open.assert_not_called()
