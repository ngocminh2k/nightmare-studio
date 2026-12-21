"""Unit tests for ego-browser story discovery — no real browser or Reddit access.

`EgoBrowserSourceProvider` drives the installed `ego-browser nodejs` CLI with the
operator's Chrome profile (`Ngọc Minh`) so Reddit's bot wall cannot block the
1-click Mode C button. All subprocess calls are faked here; the live browser path
is verified separately (see docs/testing/ego-browser-discovery.tdd.md).
"""

from __future__ import annotations

import base64
import json
import shutil
import subprocess

import pytest

from app.discovery import FallbackSourceProvider, SourceStory
from app.ego_browser_discovery import (
    DEFAULT_EGO_PROFILE,
    EgoBrowserSourceProvider,
    EgoRunResult,
    build_ego_discovery_script,
    canonical_reddit_post_url,
    run_ego_browser_script,
)

STORY_TITLE = "The House That Hummed"
STORY_URL = "https://www.reddit.com/r/nosleep/comments/abc123/the_house_that_hummed/"
STORY_TEXT = "It started humming the night we moved in. " * 200


def _marker(prefix: str, value: object) -> str:
    raw = value if isinstance(value, str) else json.dumps(value)
    encoded = base64.b64encode(raw.encode("utf-8")).decode("ascii")
    return f"{prefix}{encoded}\r\n"


def _story_output(**overrides) -> EgoRunResult:
    payload = {"title": STORY_TITLE, "url": STORY_URL, "text": STORY_TEXT}
    payload.update(overrides)
    return EgoRunResult(returncode=0, stdout="", stderr=_marker("NIGHTMARE_EGO_STORY=", payload))


def _error_output(message: str) -> EgoRunResult:
    return EgoRunResult(returncode=0, stdout="", stderr=_marker("NIGHTMARE_EGO_ERROR=", message))


def _capturing_runner(result: EgoRunResult, seen: dict | None = None):
    seen = seen if seen is not None else {}

    def runner(script: str, timeout: float) -> EgoRunResult:
        seen["script"] = script
        seen["timeout"] = timeout
        return result

    return runner


# --------------------------------------------------------------------------- #
# profile / configuration
# --------------------------------------------------------------------------- #


def test_default_profile_is_ngoc_minh(monkeypatch):
    monkeypatch.delenv("NIGHTMARE_EGO_PROFILE", raising=False)

    provider = EgoBrowserSourceProvider()

    assert DEFAULT_EGO_PROFILE == "Ngọc Minh"
    assert provider.profile == "Ngọc Minh"


def test_profile_can_be_overridden_from_environment(monkeypatch):
    monkeypatch.setenv("NIGHTMARE_EGO_PROFILE", "Nhat Minh")

    provider = EgoBrowserSourceProvider()

    assert provider.profile == "Nhat Minh"


def test_explicit_profile_argument_wins_over_environment(monkeypatch):
    monkeypatch.setenv("NIGHTMARE_EGO_PROFILE", "Nhat Minh")

    provider = EgoBrowserSourceProvider(profile="Ngọc Minh")

    assert provider.profile == "Ngọc Minh"


def test_build_script_embeds_profile_listing_and_existing_urls():
    script = build_ego_discovery_script(
        {
            "profile": "Ngọc Minh",
            "listingUrl": "https://old.reddit.com/r/nosleep/top/?sort=top&t=month",
            "existingUrls": ["https://www.reddit.com/r/nosleep/comments/1abc"],
            "sequelPattern": r"\bupdate\b",
            "skipTitleTokens": ["read online"],
            "minWords": 1000,
            "maxWords": 6000,
            "minScore": 10,
            "maxCandidates": 6,
            "timeoutMs": 60000,
        }
    )

    assert "Ngọc Minh" in script
    assert "https://old.reddit.com/r/nosleep/top/?sort=top&t=month" in script
    assert "https://www.reddit.com/r/nosleep/comments/1abc" in script
    assert "NIGHTMARE_EGO_STORY=" in script
    assert "NIGHTMARE_EGO_ERROR=" in script
    assert "div.thing" in script
    assert "div.usertext-body div.md" in script
    assert "data-promoted" in script
    assert "task.finish" in script


# --------------------------------------------------------------------------- #
# URL canonicalisation
# --------------------------------------------------------------------------- #


def test_canonical_reddit_post_url_collapses_domains_slugs_and_fragments():
    canonical = "https://www.reddit.com/r/nosleep/comments/1y9djsu"

    assert canonical_reddit_post_url("https://www.reddit.com/r/nosleep/comments/1y9djsu/slug/?utm=1") == canonical
    assert canonical_reddit_post_url("https://old.reddit.com/r/nosleep/comments/1Y9DJSU/#last") == canonical
    assert canonical_reddit_post_url(canonical) == canonical


def test_canonical_reddit_post_url_normalizes_other_urls():
    assert (
        canonical_reddit_post_url("https://nightmarestudio.local/incidents/Blackwood-Well-1/#v2")
        == "https://nightmarestudio.local/incidents/blackwood-well-1"
    )
    assert canonical_reddit_post_url("") == ""


# --------------------------------------------------------------------------- #
# discover()
# --------------------------------------------------------------------------- #


def test_discover_returns_story_parsed_from_base64_marker():
    seen: dict = {}
    provider = EgoBrowserSourceProvider(runner=_capturing_runner(_story_output(), seen))

    story = provider.discover(set())

    assert story == SourceStory(title=STORY_TITLE, url=STORY_URL, text=STORY_TEXT)
    assert seen["timeout"] == provider.timeout_seconds
    assert "Ngọc Minh" in seen["script"]


def test_discover_passes_canonicalised_existing_urls_into_the_script():
    seen: dict = {}
    provider = EgoBrowserSourceProvider(runner=_capturing_runner(_story_output(), seen))

    provider.discover(
        {
            "https://old.reddit.com/r/nosleep/comments/1abc/old_slug/#mc2",
            "",
        }
    )

    script = seen["script"]
    assert '"https://www.reddit.com/r/nosleep/comments/1abc"' in script
    assert "old_slug" not in script
    assert "#mc2" not in script


def test_discover_preserves_unicode_story_text():
    text = "It\u2019s \u2014 fine.\n\n" + ("word " * 1200)
    provider = EgoBrowserSourceProvider(runner=_capturing_runner(_story_output(text=text)))

    story = provider.discover(set())

    assert story.text == text


def test_discover_rejects_missing_title_or_body():
    provider = EgoBrowserSourceProvider(runner=_capturing_runner(_story_output(text="")))
    with pytest.raises(RuntimeError, match="empty"):
        provider.discover(set())

    provider = EgoBrowserSourceProvider(runner=_capturing_runner(_story_output(title="")))
    with pytest.raises(RuntimeError, match="empty"):
        provider.discover(set())


def test_discover_surfaces_script_error_marker():
    provider = EgoBrowserSourceProvider(
        runner=_capturing_runner(_error_output("ego-browser profile not found: Ngọc Minh (available: Ava)"))
    )

    with pytest.raises(RuntimeError, match="ego-browser profile not found: Ngọc Minh"):
        provider.discover(set())


def test_discover_surfaces_nonzero_exit_without_marker():
    result = EgoRunResult(returncode=1, stdout="", stderr="Error: boom at [eval]:2\r\n")
    provider = EgoBrowserSourceProvider(runner=_capturing_runner(result))

    with pytest.raises(RuntimeError, match="boom"):
        provider.discover(set())


def test_discover_wraps_subprocess_timeout():
    def runner(script: str, timeout: float) -> EgoRunResult:
        raise subprocess.TimeoutExpired(cmd="ego-browser", timeout=timeout)

    provider = EgoBrowserSourceProvider(runner=runner, timeout_seconds=7)

    with pytest.raises(RuntimeError, match="timed out after 7s"):
        provider.discover(set())


# --------------------------------------------------------------------------- #
# run_ego_browser_script()
# --------------------------------------------------------------------------- #


def test_run_ego_browser_script_pipes_utf8_script_to_stdin(monkeypatch):
    captured: dict = {}

    class _Completed:
        returncode = 0
        stdout = b"out"
        stderr = b"err"

    def fake_run(args, **kwargs):
        captured["args"] = args
        captured.update(kwargs)
        return _Completed()

    monkeypatch.setattr(shutil, "which", lambda name: "C:/bin/ego-browser.exe")
    monkeypatch.setattr(subprocess, "run", fake_run)

    result = run_ego_browser_script('console.log("Ngọc Minh");', 42.0)

    assert captured["args"] == ["C:/bin/ego-browser.exe", "nodejs"]
    assert captured["input"] == 'console.log("Ngọc Minh");'.encode("utf-8")
    assert captured["capture_output"] is True
    assert captured["timeout"] == 42.0
    assert captured["check"] is False
    assert result == EgoRunResult(returncode=0, stdout="out", stderr="err")


def test_run_ego_browser_script_raises_when_cli_is_missing(monkeypatch, tmp_path):
    monkeypatch.setattr(shutil, "which", lambda name: None)
    monkeypatch.setattr("app.ego_browser_discovery.Path.home", lambda: tmp_path)

    with pytest.raises(RuntimeError, match="ego-browser CLI not found"):
        run_ego_browser_script("console.log(1);", 10.0)


def test_run_ego_browser_script_falls_back_to_known_install_path(monkeypatch, tmp_path):
    exe = tmp_path / ".local" / "share" / "ego" / "active_version_dir" / "ego-browser.exe"
    exe.parent.mkdir(parents=True)
    exe.write_text("stub", encoding="utf-8")
    seen: dict = {}

    class _Completed:
        returncode = 0
        stdout = b""
        stderr = b"ok"

    def fake_run(args, **kwargs):
        seen["args"] = args
        return _Completed()

    monkeypatch.setattr(shutil, "which", lambda name: None)
    monkeypatch.setattr("app.ego_browser_discovery.Path.home", lambda: tmp_path)
    monkeypatch.setattr(subprocess, "run", fake_run)

    result = run_ego_browser_script("console.log(1);", 10.0)

    assert seen["args"] == [str(exe), "nodejs"]
    assert result.stderr == "ok"


# --------------------------------------------------------------------------- #
# FallbackSourceProvider
# --------------------------------------------------------------------------- #


class _FakeProvider:
    def __init__(self, result=None, error: Exception | None = None) -> None:
        self.result = result
        self.error = error
        self.calls: list[set[str]] = []

    def discover(self, existing_urls: set[str]) -> SourceStory:
        self.calls.append(set(existing_urls))
        if self.error is not None:
            raise self.error
        return self.result


def test_fallback_provider_returns_first_success_without_calling_rest():
    first = _FakeProvider(result=SourceStory("First", "https://example.test/1", "Body one."))
    second = _FakeProvider(result=SourceStory("Second", "https://example.test/2", "Body two."))

    story = FallbackSourceProvider([first, second]).discover({"seen"})

    assert story.title == "First"
    assert first.calls == [{"seen"}]
    assert second.calls == []


def test_fallback_provider_uses_next_provider_on_discovery_errors():
    for error in (RuntimeError("blocked"), ValueError("bad"), OSError("network down")):
        first = _FakeProvider(error=error)
        second = _FakeProvider(result=SourceStory("Second", "https://example.test/2", "Body two."))

        story = FallbackSourceProvider([first, second]).discover(set())

        assert story.title == "Second"
        assert second.calls == [set()]


def test_fallback_provider_reports_every_error_when_all_fail():
    first = _FakeProvider(error=RuntimeError("reddit blocked"))
    second = _FakeProvider(error=RuntimeError("ego-browser offline"))

    with pytest.raises(RuntimeError) as excinfo:
        FallbackSourceProvider([first, second]).discover(set())

    message = str(excinfo.value)
    assert "_FakeProvider: reddit blocked" in message
    assert "_FakeProvider: ego-browser offline" in message


def test_fallback_provider_requires_a_provider():
    with pytest.raises(RuntimeError, match="no discovery providers configured"):
        FallbackSourceProvider([]).discover(set())
