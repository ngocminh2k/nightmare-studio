"""Story discovery through ego-browser — drives the operator's real Chrome profile.

Reddit's old endpoint returns a bot wall ("Welcome to Reddit") to plain HTTP requests
from this machine, so `RedditSourceProvider.discover` finds zero posts. This adapter
runs a small script through the installed `ego-browser nodejs` CLI instead: it creates
a task space on the configured profile (default: **Ngọc Minh**, the operator's profile),
opens the r/nosleep listing, picks the highest-ranked uncrawled standalone story, reads
its full text from the post page, and closes the task space again.

The browser is the only network path used here — no direct HTTP calls to Reddit.
"""

from __future__ import annotations

import base64
import json
import os
import re
import shutil
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

from .discovery import SourceStory
from .firecrawl_discovery import _is_standalone_story, _SEQUEL_RE

DEFAULT_EGO_PROFILE = "Ngọc Minh"
DEFAULT_EGO_LISTING_URL = "https://old.reddit.com/r/nosleep/top/?sort=top&t=month"
_SKIP_TITLE_TOKENS = ("scary work stories", "read online")

_STORY_MARKER = "NIGHTMARE_EGO_STORY="
_ERROR_MARKER = "NIGHTMARE_EGO_ERROR="
_MARKER_RE = re.compile(r"NIGHTMARE_EGO_(STORY|ERROR)=([A-Za-z0-9+/=]+)")
_COMMENTS_PATH_RE = re.compile(r"/r/nosleep/comments/([a-z0-9]+)", re.IGNORECASE)


@dataclass(frozen=True)
class EgoRunResult:
    """Captured result of one `ego-browser nodejs` round."""

    returncode: int
    stdout: str
    stderr: str


ScriptRunner = Callable[[str, float], EgoRunResult]


def canonical_reddit_post_url(url: str) -> str:
    """Collapse www/old reddit post URLs (slug, query, fragment) to one canonical id URL."""
    raw = str(url or "").strip()
    if not raw:
        return ""
    match = _COMMENTS_PATH_RE.search(raw)
    if match:
        return f"https://www.reddit.com/r/nosleep/comments/{match.group(1).lower()}"
    return raw.split("#", 1)[0].split("?", 1)[0].rstrip("/").lower()


def _resolve_ego_browser() -> str:
    found = shutil.which("ego-browser")
    if found:
        return found
    known = Path.home() / ".local" / "share" / "ego" / "active_version_dir" / "ego-browser.exe"
    if known.is_file():
        return str(known)
    raise RuntimeError("ego-browser CLI not found on PATH — install ego lite and run `ego-browser skill`")


def run_ego_browser_script(script: str, timeout: float) -> EgoRunResult:
    """Feed one Node round to `ego-browser nodejs` over stdin and capture its output."""
    executable = _resolve_ego_browser()
    completed = subprocess.run(
        [executable, "nodejs"],
        input=script.encode("utf-8"),
        capture_output=True,
        timeout=timeout,
        check=False,
    )
    return EgoRunResult(
        returncode=completed.returncode,
        stdout=completed.stdout.decode("utf-8", "replace"),
        stderr=completed.stderr.decode("utf-8", "replace"),
    )


# The script runs inside `ego-browser nodejs`, where `profiles()`, `createTaskSpace()`,
# `task.page()` and `page.goto/evaluate` are globals. Results are emitted as base64 JSON
# because the CLI prints script output through the Windows console encoding.
_EGO_SCRIPT_TEMPLATE = r"""
const CONFIG = __CONFIG__;

const encode = (value) => Buffer.from(JSON.stringify(value), "utf8").toString("base64");
const emitStory = (value) => console.log("NIGHTMARE_EGO_STORY=" + encode(value));
const emitError = (message) => console.log("NIGHTMARE_EGO_ERROR=" + encode(String(message)));

const profileKey = (value) => String(value || "").trim().toLowerCase();
const canonicalPostUrl = (raw) => {
  try {
    const url = new URL(raw);
    const match = url.pathname.match(/\/r\/nosleep\/comments\/([a-z0-9]+)/i);
    if (match) return "https://www.reddit.com/r/nosleep/comments/" + match[1].toLowerCase();
    return (url.origin + url.pathname).replace(/\/+$/, "").toLowerCase();
  } catch (_) {
    return String(raw || "").split("#")[0].split("?")[0].replace(/\/+$/, "").toLowerCase();
  }
};
const normalizePostUrl = (raw) => {
  try {
    const url = new URL(raw);
    if (!/\/r\/nosleep\/comments\/[a-z0-9]+/i.test(url.pathname)) return "";
    return ("https://www.reddit.com" + url.pathname).replace(/\/+$/, "") + "/";
  } catch (_) {
    return "";
  }
};
const sequelRe = new RegExp(CONFIG.sequelPattern, "i");
const isStandalone = (title) => {
  if (sequelRe.test(title)) return false;
  const low = String(title || "").toLowerCase();
  return !CONFIG.skipTitleTokens.some((token) => low.includes(token));
};
const toScore = (value) => {
  const parsed = parseInt(String(value || "").replace(/[^0-9-]/g, ""), 10);
  return Number.isFinite(parsed) ? parsed : 0;
};

let task = null;
try {
  const available = await profiles();
  const wanted = profileKey(CONFIG.profile);
  const profile =
    available.find((item) => profileKey(item.name) === wanted) ||
    available.find((item) => profileKey(item.name).includes(wanted)) ||
    null;
  if (!profile) {
    emitError(
      "ego-browser profile not found: " + CONFIG.profile +
      " (available: " + available.map((item) => item.name).join(", ") + ")"
    );
  } else {
    const spaceName =
      "nightmare-story-" + Date.now() + "-" + Math.floor(Math.random() * 100000);
    task = await createTaskSpace(spaceName, { profileId: profile.id });
    const page = task.page("p1");
    await page.goto(CONFIG.listingUrl, { timeout: CONFIG.timeoutMs });

    const listing = await page.evaluate(() => {
      return [...document.querySelectorAll("div.thing")].map((el) => {
        const link = el.querySelector("a.title");
        const score = el.querySelector(".score.unvoted");
        return {
          title: link ? link.textContent.trim() : "",
          href: link ? link.href : "",
          stickied: el.classList.contains("stickied"),
          promoted: el.getAttribute("data-promoted") === "true",
          domain: el.getAttribute("data-domain") || "",
          score: score ? score.textContent.trim() : "",
        };
      });
    });

    const existing = new Set(CONFIG.existingUrls.map(canonicalPostUrl));
    const candidates = [];
    for (const row of listing) {
      if (!row.href || !row.title) continue;
      if (row.stickied || row.promoted) continue;
      if (row.domain && row.domain !== "self.nosleep") continue;
      if (existing.has(canonicalPostUrl(row.href))) continue;
      if (!isStandalone(row.title)) continue;
      if (toScore(row.score) < CONFIG.minScore) continue;
      candidates.push(row);
    }

    if (candidates.length === 0) {
      emitError("No uncrawled r/nosleep story found in the ego-browser listing");
    } else {
      let found = null;
      for (const candidate of candidates.slice(0, CONFIG.maxCandidates)) {
        await page.goto(candidate.href, { timeout: CONFIG.timeoutMs });
        const post = await page.evaluate(() => {
          const bodySelectors = [
            "div.entry.unvoted div.usertext-body div.md",
            "div.usertext-body div.md",
            "div[id$='-post-rtjson-content']",
            "shreddit-post [slot='text-body']",
            "div[data-click-id='text']",
          ];
          let body = "";
          for (const selector of bodySelectors) {
            const el = document.querySelector(selector);
            const text = el ? (el.innerText || el.textContent || "").trim() : "";
            if (text.length > body.length) body = text;
          }
          const heading = document.querySelector("a.title, h1[slot='title'], h1");
          return {
            title: heading ? heading.textContent.trim() : "",
            body,
          };
        });
        const title = (candidate.title || post.title || "").trim();
        const text = (post.body || "").trim();
        const words = text.split(/\s+/).filter(Boolean).length;
        if (!text || words < CONFIG.minWords || words > CONFIG.maxWords) continue;
        const url = normalizePostUrl(candidate.href) || candidate.href;
        found = { title, url, text, score: toScore(candidate.score) };
        break;
      }
      if (found) {
        emitStory(found);
      } else {
        emitError("No uncrawled r/nosleep story with extractable text was found via ego-browser");
      }
    }
  }
} catch (err) {
  emitError(err && err.message ? err.message : String(err));
} finally {
  if (task) {
    try {
      await task.finish({ keep: [] });
    } catch (_) {
      // Closing the task space is best-effort; the discovery result is already emitted.
    }
  }
}
"""


def build_ego_discovery_script(config: dict[str, Any]) -> str:
    """Render the ego-browser round script with the discovery config baked in."""
    return _EGO_SCRIPT_TEMPLATE.replace("__CONFIG__", json.dumps(config, ensure_ascii=False))


class EgoBrowserSourceProvider:
    """Discover an uncrawled r/nosleep story through `ego-browser` using a named Chrome profile."""

    def __init__(
        self,
        *,
        profile: str | None = None,
        listing_url: str = DEFAULT_EGO_LISTING_URL,
        min_words: int = 1000,
        max_words: int = 6000,
        min_score: int = 10,
        max_candidates: int = 6,
        timeout_seconds: int = 120,
        page_timeout_seconds: int = 60,
        runner: ScriptRunner | None = None,
    ) -> None:
        self.profile = (profile or os.environ.get("NIGHTMARE_EGO_PROFILE", "").strip()) or DEFAULT_EGO_PROFILE
        self.listing_url = listing_url
        self.min_words = min_words
        self.max_words = max_words
        self.min_score = min_score
        self.max_candidates = max_candidates
        self.timeout_seconds = timeout_seconds
        self.page_timeout_seconds = page_timeout_seconds
        self._runner = runner or run_ego_browser_script

    def _config(self, existing_urls: set[str]) -> dict[str, Any]:
        return {
            "profile": self.profile,
            "listingUrl": self.listing_url,
            "existingUrls": sorted({canonical_reddit_post_url(url) for url in existing_urls if url}),
            "sequelPattern": _SEQUEL_RE.pattern,
            "skipTitleTokens": list(_SKIP_TITLE_TOKENS),
            "minWords": self.min_words,
            "maxWords": self.max_words,
            "minScore": self.min_score,
            "maxCandidates": self.max_candidates,
            "timeoutMs": int(self.page_timeout_seconds * 1000),
        }

    def discover(self, existing_urls: set[str]) -> SourceStory:
        script = build_ego_discovery_script(self._config(existing_urls))
        try:
            result = self._runner(script, float(self.timeout_seconds))
        except subprocess.TimeoutExpired as exc:
            raise RuntimeError(f"ego-browser discovery timed out after {self.timeout_seconds}s") from exc
        except OSError as exc:
            raise RuntimeError(f"ego-browser discovery could not start: {exc}") from exc

        output = f"{result.stdout}\n{result.stderr}"
        match = _MARKER_RE.search(output)
        if match:
            kind, encoded = match.groups()
            try:
                decoded = base64.b64decode(encoded).decode("utf-8")
            except Exception as exc:  # noqa: BLE001 - malformed CLI output must be a clear error
                raise RuntimeError(f"ego-browser discovery returned an unreadable result: {exc}") from exc
            if kind == "ERROR":
                raise RuntimeError(decoded.strip() or "ego-browser discovery failed")
            try:
                payload = json.loads(decoded)
            except json.JSONDecodeError as exc:
                raise RuntimeError(f"ego-browser discovery returned invalid JSON: {exc}") from exc
            title = str(payload.get("title") or "").strip()
            url = str(payload.get("url") or "").strip()
            text = str(payload.get("text") or "")
            if not title or not text.strip():
                raise RuntimeError("ego-browser discovery returned an empty title or story body")
            if not _is_standalone_story(title):
                raise RuntimeError(f"ego-browser discovery returned a non-standalone story: {title}")
            return SourceStory(title=title, url=url, text=text)

        lines = [line.strip() for line in f"{result.stderr}\n{result.stdout}".splitlines() if line.strip()]
        tail = lines[-1] if lines else f"exit code {result.returncode}"
        raise RuntimeError(f"ego-browser discovery failed: {tail}")
