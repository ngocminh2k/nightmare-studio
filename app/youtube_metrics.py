"""Read-only YouTube Data API client used by the studio learning loop.

The Product Owner supplies the OAuth credential later (D-78), so this module must
import cleanly without any credential present and must never fall back to fake
numbers: a missing credential or an unusable API response raises
``YouTubeMetricsError`` with a message that says what to do next.

Only the standard library is used — ``urllib.request`` for the HTTP calls.
"""

from __future__ import annotations

import json
import os
import re
import time
import urllib.parse
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


DEFAULT_TOKEN_URI = "https://oauth2.googleapis.com/token"
DEFAULT_API_BASE = "https://www.googleapis.com/youtube/v3"
REQUEST_TIMEOUT_SECONDS = 30
MAX_IDS_PER_REQUEST = 50
# Refresh slightly early so a token never expires mid-request.
TOKEN_EXPIRY_MARGIN_SECONDS = 60

_ISO_DURATION = re.compile(r"^P(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?$")


class YouTubeMetricsError(RuntimeError):
    """Raised when YouTube metrics cannot be read or the payload is unusable."""


@dataclass(frozen=True)
class YouTubeSettings:
    """Presence-only YouTube credential configuration sourced from the environment."""

    client_id: str = ""
    client_secret: str = ""
    refresh_token: str = ""
    channel_id: str = ""
    access_token: str = ""
    token_uri: str = DEFAULT_TOKEN_URI
    api_base: str = DEFAULT_API_BASE

    @classmethod
    def from_environment(cls) -> "YouTubeSettings":
        """Load the YouTube credential from the environment.

        Never raises: a missing credential yields empty strings so the studio can
        report "YouTube not configured" instead of crashing.
        """

        file_refresh, file_access = _read_token_file(os.environ.get("NIGHTMARE_YOUTUBE_TOKEN_FILE", "").strip())
        return cls(
            client_id=os.environ.get("NIGHTMARE_YOUTUBE_CLIENT_ID", "").strip(),
            client_secret=os.environ.get("NIGHTMARE_YOUTUBE_CLIENT_SECRET", "").strip(),
            refresh_token=os.environ.get("NIGHTMARE_YOUTUBE_REFRESH_TOKEN", "").strip() or file_refresh,
            access_token=os.environ.get("NIGHTMARE_YOUTUBE_ACCESS_TOKEN", "").strip() or file_access,
            channel_id=os.environ.get("NIGHTMARE_YOUTUBE_CHANNEL_ID", "").strip(),
            token_uri=os.environ.get("NIGHTMARE_YOUTUBE_TOKEN_URI", "").strip() or DEFAULT_TOKEN_URI,
            api_base=(os.environ.get("NIGHTMARE_YOUTUBE_API_BASE", "").strip() or DEFAULT_API_BASE).rstrip("/"),
        )


def _read_token_file(path: str) -> tuple[str, str]:
    """Return ``(refresh_token, access_token)`` stored in a PO-managed secret file.

    A plain text file holds either a refresh token or an access token; a JSON
    object may hold both. Unreadable files yield no token instead of raising.
    """

    if not path:
        return "", ""
    try:
        content = Path(path).read_text(encoding="utf-8").strip()
    except OSError:
        return "", ""
    if not content:
        return "", ""
    if content.startswith("{"):
        try:
            payload = json.loads(content)
        except json.JSONDecodeError:
            return "", ""
        if not isinstance(payload, dict):
            return "", ""
        refresh = str(payload.get("refresh_token", "")).strip()
        access = str(payload.get("access_token", "")).strip()
        return refresh, access
    # Google access tokens carry the "ya29." prefix; anything else is a refresh token.
    if content.startswith("ya29."):
        return "", content
    return content, ""


def _to_int(value: Any, default: int = 0) -> int:
    try:
        return int(str(value))
    except (TypeError, ValueError):
        return default


def _to_optional_int(value: Any) -> int | None:
    if value is None:
        return None
    try:
        return int(str(value))
    except (TypeError, ValueError):
        return None


def _normalize_timestamp(value: Any) -> str | None:
    """Return a UTC ISO-8601 timestamp with second precision, or None."""

    if not isinstance(value, str) or not value.strip():
        return None
    text = value.strip()
    if text.endswith(("Z", "z")):
        text = f"{text[:-1]}+00:00"
    try:
        parsed = datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc).isoformat(timespec="seconds")


def _parse_iso8601_duration(value: Any) -> int | None:
    """Parse an ISO-8601 duration such as ``PT15M13S`` into whole seconds."""

    if not isinstance(value, str):
        return None
    match = _ISO_DURATION.match(value.strip())
    if not match:
        return None
    days, hours, minutes, seconds = match.groups()
    return (
        int(days or 0) * 86400 + int(hours or 0) * 3600 + int(minutes or 0) * 60 + int(seconds or 0)
    )


def _chunks(values: list[str], size: int) -> list[list[str]]:
    return [values[index : index + size] for index in range(0, len(values), size)]


class YouTubeMetricsClient:
    """Read-only client for channel, video and retention metrics."""

    def __init__(self, settings: YouTubeSettings, *, opener: Callable[..., Any] | None = None) -> None:
        self.settings = settings
        self._opener = opener or urlopen
        self._cached_token = ""
        self._cached_token_expires_at = 0.0

    # --- credential ---------------------------------------------------------

    def is_configured(self) -> bool:
        """Report whether an access token or a refresh token is available."""

        return bool(self.settings.access_token or self.settings.refresh_token)

    def _access_token(self) -> str:
        if self._cached_token and time.monotonic() < self._cached_token_expires_at:
            return self._cached_token
        if self.settings.access_token:
            return self.settings.access_token
        if not self.settings.refresh_token:
            raise YouTubeMetricsError(
                "YouTube is not configured: set NIGHTMARE_YOUTUBE_ACCESS_TOKEN or "
                "NIGHTMARE_YOUTUBE_REFRESH_TOKEN (or point NIGHTMARE_YOUTUBE_TOKEN_FILE at a "
                "credential file) before fetching metrics."
            )
        if not self.settings.client_id or not self.settings.client_secret:
            raise YouTubeMetricsError(
                "YouTube token refresh needs the OAuth client: set NIGHTMARE_YOUTUBE_CLIENT_ID and "
                "NIGHTMARE_YOUTUBE_CLIENT_SECRET before fetching metrics."
            )
        return self._refresh_access_token()

    def _refresh_access_token(self) -> str:
        """Exchange the refresh token for a short-lived access token."""

        payload = urllib.parse.urlencode(
            {
                "grant_type": "refresh_token",
                "refresh_token": self.settings.refresh_token,
                "client_id": self.settings.client_id,
                "client_secret": self.settings.client_secret,
            }
        ).encode("utf-8")
        request = Request(
            self.settings.token_uri,
            data=payload,
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )
        try:
            with self._opener(request, timeout=REQUEST_TIMEOUT_SECONDS) as response:
                raw = response.read().decode("utf-8")
        except HTTPError as exc:
            raise YouTubeMetricsError(
                f"YouTube token refresh failed (HTTP {exc.code}). Check that the refresh token is still valid "
                "and that the OAuth client has the youtube.readonly scope, then retry."
            ) from exc
        except (URLError, TimeoutError, OSError) as exc:
            raise YouTubeMetricsError(
                f"YouTube token refresh failed: {exc}. Check network access to {self.settings.token_uri} and retry."
            ) from exc
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError as exc:
            raise YouTubeMetricsError(
                "YouTube token refresh returned a malformed response. Retry, and check for a proxy "
                "intercepting the token endpoint."
            ) from exc
        if not isinstance(parsed, dict):
            raise YouTubeMetricsError("YouTube token refresh returned an unexpected response shape. Retry.")
        access_token = str(parsed.get("access_token", "")).strip()
        if not access_token:
            raise YouTubeMetricsError(
                "YouTube token refresh returned no access token. Re-authorize the credential and retry."
            )
        expires_in = _to_int(parsed.get("expires_in"), default=0)
        self._cached_token = access_token
        self._cached_token_expires_at = time.monotonic() + max(0, expires_in - TOKEN_EXPIRY_MARGIN_SECONDS)
        return access_token

    # --- HTTP ---------------------------------------------------------------

    def _build_url(self, path: str, params: dict[str, str]) -> str:
        query = "&".join(
            f"{key}={urllib.parse.quote(str(value), safe=',')}" for key, value in params.items()
        )
        return f"{self.settings.api_base.rstrip('/')}/{path}?{query}"

    def _get(self, path: str, params: dict[str, str], resource: str) -> dict[str, Any]:
        """GET a YouTube collection endpoint and return the decoded payload."""

        token = self._access_token()
        request = Request(self._build_url(path, params), headers={"Authorization": f"Bearer {token}"})
        try:
            with self._opener(request, timeout=REQUEST_TIMEOUT_SECONDS) as response:
                raw = response.read().decode("utf-8")
        except HTTPError as exc:
            raise YouTubeMetricsError(
                f"YouTube API request failed (HTTP {exc.code}) for {resource}. Check the API quota, the OAuth "
                "scope of the credential and the request parameters, then retry."
            ) from exc
        except (URLError, TimeoutError, OSError) as exc:
            raise YouTubeMetricsError(
                f"YouTube API request failed for {resource}: {exc}. Check network access and retry."
            ) from exc
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError as exc:
            raise YouTubeMetricsError(
                f"YouTube API returned a malformed response for {resource}. Retry the request."
            ) from exc
        if not isinstance(parsed, dict) or not isinstance(parsed.get("items"), list):
            raise YouTubeMetricsError(
                f"YouTube API returned no items for {resource}. Retry the request, and check that the "
                "credential may read this resource."
            )
        return parsed

    # --- public API ---------------------------------------------------------

    def fetch_video_metrics(self, video_ids: list[str]) -> list[dict[str, Any]]:
        """Return per-video statistics plus the retention ratio for each video."""

        ids = [video_id.strip() for video_id in video_ids if video_id and video_id.strip()]
        if not ids:
            return []
        metrics: list[dict[str, Any]] = []
        for chunk in _chunks(ids, MAX_IDS_PER_REQUEST):
            payload = self._get(
                "videos",
                {
                    "part": "statistics,snippet,contentDetails",
                    "id": ",".join(chunk),
                    "maxResults": str(MAX_IDS_PER_REQUEST),
                },
                "videos",
            )
            for item in payload["items"]:
                metrics.append(_normalize_video(item))
        return metrics

    def fetch_channel_metrics(self, channel_id: str | None = None) -> dict[str, Any]:
        """Return the subscriber, view and video counts of one channel."""

        target = (channel_id or self.settings.channel_id or "").strip()
        if not target:
            raise YouTubeMetricsError(
                "YouTube channel is not configured: set NIGHTMARE_YOUTUBE_CHANNEL_ID before fetching "
                "channel metrics."
            )
        payload = self._get("channels", {"part": "statistics,snippet", "id": target}, "channels")
        items = payload["items"]
        if not items:
            raise YouTubeMetricsError(
                f"YouTube API returned no channel for id {target}. Check the channel id and the "
                "credential's channel access, then retry."
            )
        snippet = items[0].get("snippet") or {}
        statistics = items[0].get("statistics") or {}
        return {
            "channel_id": items[0].get("id", target),
            "title": snippet.get("title", ""),
            "subscribers": _to_int(statistics.get("subscriberCount")),
            "views": _to_int(statistics.get("viewCount")),
            "video_count": _to_int(statistics.get("videoCount")),
            "published_at": _normalize_timestamp(snippet.get("publishedAt")),
        }

    def fetch_playlist_videos(self, playlist_id: str) -> list[dict[str, Any]]:
        """Return the videos of a playlist in playlist order."""

        target = (playlist_id or "").strip()
        if not target:
            raise YouTubeMetricsError("A YouTube playlist id is required to list playlist videos.")
        payload = self._get(
            "playlistItems",
            {"part": "snippet,contentDetails", "playlistId": target, "maxResults": str(MAX_IDS_PER_REQUEST)},
            "playlistItems",
        )
        entries: list[dict[str, Any]] = []
        for item in payload["items"]:
            snippet = item.get("snippet") or {}
            content_details = item.get("contentDetails") or {}
            resource = snippet.get("resourceId") or {}
            entries.append(
                {
                    "video_id": content_details.get("videoId") or resource.get("videoId") or "",
                    "title": snippet.get("title", ""),
                    "position": _to_int(snippet.get("position")),
                }
            )
        return entries

    def fetch_video_list(
        self, *, published_after: str | None = None, max_results: int = 50
    ) -> list[dict[str, Any]]:
        """Return the channel's videos, newest first."""

        channel_id = (self.settings.channel_id or "").strip()
        if not channel_id:
            raise YouTubeMetricsError(
                "YouTube channel is not configured: set NIGHTMARE_YOUTUBE_CHANNEL_ID before listing videos."
            )
        params = {
            "part": "snippet",
            "channelId": channel_id,
            "type": "video",
            "order": "date",
            "maxResults": str(max(1, min(_to_int(max_results, default=50), MAX_IDS_PER_REQUEST))),
        }
        if published_after:
            params["publishedAfter"] = published_after
        payload = self._get("search", params, "search")
        entries: list[dict[str, Any]] = []
        for item in payload["items"]:
            snippet = item.get("snippet") or {}
            identifiers = item.get("id") or {}
            entries.append(
                {
                    "video_id": identifiers.get("videoId", ""),
                    "title": snippet.get("title", ""),
                    "published_at": _normalize_timestamp(snippet.get("publishedAt")),
                }
            )
        return entries


def _normalize_video(item: dict[str, Any]) -> dict[str, Any]:
    """Normalize one ``videos.list`` item into the studio's flat metric shape."""

    snippet = item.get("snippet") or {}
    statistics = item.get("statistics") or {}
    content_details = item.get("contentDetails") or {}
    duration_seconds = _parse_iso8601_duration(content_details.get("duration"))
    average_view_duration_seconds = _to_optional_int(statistics.get("averageViewDuration"))
    retention_ratio = None
    if duration_seconds and average_view_duration_seconds is not None:
        retention_ratio = round(average_view_duration_seconds / duration_seconds, 4)
    return {
        "video_id": item.get("id", ""),
        "title": snippet.get("title", ""),
        "published_at": _normalize_timestamp(snippet.get("publishedAt")),
        "views": _to_int(statistics.get("viewCount")),
        "likes": _to_int(statistics.get("likeCount")),
        "comments": _to_int(statistics.get("commentCount")),
        "duration_seconds": duration_seconds,
        "average_view_duration_seconds": average_view_duration_seconds,
        "retention_ratio": retention_ratio,
    }


def configured_youtube_metrics_client() -> YouTubeMetricsClient | None:
    """Return a client only when the credential is present; None otherwise (never raise)."""

    settings = YouTubeSettings.from_environment()
    client = YouTubeMetricsClient(settings)
    return client if client.is_configured() else None
