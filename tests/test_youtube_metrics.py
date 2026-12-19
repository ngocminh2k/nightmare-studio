"""Tests for the read-only YouTube Data API metrics client.

The network is stubbed at the ``opener`` seam of ``YouTubeMetricsClient`` so
every assertion runs offline.
"""

from __future__ import annotations

import io
import json
import urllib.parse
from urllib.error import HTTPError, URLError

import pytest

from app.youtube_metrics import (
    YouTubeMetricsClient,
    YouTubeMetricsError,
    YouTubeSettings,
    configured_youtube_metrics_client,
)

YOUTUBE_ENV_VARS = (
    "NIGHTMARE_YOUTUBE_CLIENT_ID",
    "NIGHTMARE_YOUTUBE_CLIENT_SECRET",
    "NIGHTMARE_YOUTUBE_REFRESH_TOKEN",
    "NIGHTMARE_YOUTUBE_ACCESS_TOKEN",
    "NIGHTMARE_YOUTUBE_CHANNEL_ID",
    "NIGHTMARE_YOUTUBE_TOKEN_FILE",
)

CLIENT_SECRET = "s3cr3t-value"
REFRESH_TOKEN = "r3fr3sh-value"
ACCESS_TOKEN = "ya29.access-value"


@pytest.fixture(autouse=True)
def _clean_youtube_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    for name in YOUTUBE_ENV_VARS:
        monkeypatch.delenv(name, raising=False)


class _FakeResponse:
    """Minimal stand-in for the object returned by ``urllib.request.urlopen``."""

    def __init__(self, payload: object) -> None:
        self._body = payload if isinstance(payload, bytes) else json.dumps(payload).encode("utf-8")

    def read(self) -> bytes:
        return self._body

    def __enter__(self) -> "_FakeResponse":
        return self

    def __exit__(self, *exc_info: object) -> bool:
        return False


class _Recorder:
    """Record outgoing requests and reply with queued payloads."""

    def __init__(self, responses: list[object]) -> None:
        self._responses = list(responses)
        self.requests: list[object] = []

    def __call__(self, request: object, timeout: int | None = None) -> _FakeResponse:
        self.requests.append(request)
        if not self._responses:
            raise AssertionError("unexpected extra request")
        response = self._responses.pop(0)
        if isinstance(response, Exception):
            raise response
        if isinstance(response, _FakeResponse):
            return response
        return _FakeResponse(response)


def _query(request: object) -> dict[str, list[str]]:
    url = request.full_url  # type: ignore[attr-defined]
    return urllib.parse.parse_qs(urllib.parse.urlparse(url).query)


def _body(request: object) -> dict[str, list[str]]:
    data = request.data  # type: ignore[attr-defined]
    return urllib.parse.parse_qs(data.decode("utf-8"))


def _settings(**overrides: str) -> YouTubeSettings:
    base = {
        "client_id": "client-id",
        "client_secret": CLIENT_SECRET,
        "refresh_token": REFRESH_TOKEN,
        "channel_id": "UC123",
    }
    base.update(overrides)
    return YouTubeSettings(**base)  # type: ignore[arg-type]


# --- settings ---------------------------------------------------------------


def test_settings_read_every_youtube_environment_variable(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("NIGHTMARE_YOUTUBE_CLIENT_ID", "client-id")
    monkeypatch.setenv("NIGHTMARE_YOUTUBE_CLIENT_SECRET", "client-secret")
    monkeypatch.setenv("NIGHTMARE_YOUTUBE_REFRESH_TOKEN", "refresh-token")
    monkeypatch.setenv("NIGHTMARE_YOUTUBE_ACCESS_TOKEN", ACCESS_TOKEN)
    monkeypatch.setenv("NIGHTMARE_YOUTUBE_CHANNEL_ID", "UC999")

    settings = YouTubeSettings.from_environment()

    assert settings.client_id == "client-id"
    assert settings.client_secret == "client-secret"
    assert settings.refresh_token == "refresh-token"
    assert settings.access_token == ACCESS_TOKEN
    assert settings.channel_id == "UC999"
    assert settings.token_uri == "https://oauth2.googleapis.com/token"
    assert settings.api_base == "https://www.googleapis.com/youtube/v3"


def test_settings_read_the_refresh_token_from_a_secret_file(tmp_path) -> None:
    secret = tmp_path / "youtube-token.txt"
    secret.write_text("  1//file-refresh-token\n", encoding="utf-8")
    import os

    os.environ["NIGHTMARE_YOUTUBE_TOKEN_FILE"] = str(secret)

    settings = YouTubeSettings.from_environment()

    assert settings.refresh_token == "1//file-refresh-token"


def test_settings_read_an_access_token_from_a_secret_file(tmp_path) -> None:
    secret = tmp_path / "youtube-token.txt"
    secret.write_text("ya29.file-access-token", encoding="utf-8")
    import os

    os.environ["NIGHTMARE_YOUTUBE_TOKEN_FILE"] = str(secret)

    settings = YouTubeSettings.from_environment()

    assert settings.access_token == "ya29.file-access-token"
    assert settings.refresh_token == ""


def test_settings_read_a_json_token_file(monkeypatch: pytest.MonkeyPatch, tmp_path) -> None:
    secret = tmp_path / "youtube-token.json"
    secret.write_text(json.dumps({"refresh_token": "json-refresh", "access_token": "json-access"}), encoding="utf-8")
    monkeypatch.setenv("NIGHTMARE_YOUTUBE_TOKEN_FILE", str(secret))

    settings = YouTubeSettings.from_environment()

    assert settings.refresh_token == "json-refresh"
    assert settings.access_token == "json-access"


def test_settings_survive_a_missing_token_file(tmp_path) -> None:
    import os

    os.environ["NIGHTMARE_YOUTUBE_TOKEN_FILE"] = str(tmp_path / "absent.txt")

    settings = YouTubeSettings.from_environment()

    assert settings.refresh_token == ""
    assert settings.access_token == ""


def test_settings_are_empty_when_the_environment_is_missing() -> None:
    settings = YouTubeSettings.from_environment()

    assert settings.client_id == ""
    assert settings.client_secret == ""
    assert settings.refresh_token == ""
    assert settings.access_token == ""
    assert settings.channel_id == ""
    assert YouTubeMetricsClient(settings).is_configured() is False


def test_configured_client_is_none_without_a_credential() -> None:
    assert configured_youtube_metrics_client() is None


def test_configured_client_is_returned_with_a_credential(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("NIGHTMARE_YOUTUBE_REFRESH_TOKEN", REFRESH_TOKEN)

    client = configured_youtube_metrics_client()

    assert client is not None
    assert client.is_configured() is True


# --- token refresh -----------------------------------------------------------


def test_refresh_token_exchange_posts_the_oauth_grant() -> None:
    recorder = _Recorder([{"access_token": "fresh-token", "expires_in": 3600}, {"items": []}])

    client = YouTubeMetricsClient(_settings(), opener=recorder)
    assert client.fetch_video_list() == []

    token_request = recorder.requests[0]
    assert token_request.full_url == "https://oauth2.googleapis.com/token"  # type: ignore[attr-defined]
    body = _body(token_request)
    assert body["grant_type"] == ["refresh_token"]
    assert body["refresh_token"] == [REFRESH_TOKEN]
    assert body["client_id"] == ["client-id"]
    assert body["client_secret"] == [CLIENT_SECRET]

    api_request = recorder.requests[1]
    assert api_request.get_header("Authorization") == "Bearer fresh-token"  # type: ignore[attr-defined]


def test_a_static_access_token_skips_the_refresh_exchange() -> None:
    recorder = _Recorder([{"items": []}])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    client.fetch_video_list()

    assert len(recorder.requests) == 1
    assert recorder.requests[0].get_header("Authorization") == f"Bearer {ACCESS_TOKEN}"  # type: ignore[attr-defined]


def test_refresh_failure_raises_a_helpful_error_without_leaking_the_secret() -> None:
    recorder = _Recorder(
        [
            HTTPError(
                "https://oauth2.googleapis.com/token", 400, "Bad Request", {}, io.BytesIO(b'{"error":"invalid_grant"}')
            )
        ]
    )

    client = YouTubeMetricsClient(_settings(), opener=recorder)

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_video_list()

    message = str(excinfo.value)
    assert "token" in message.lower()
    assert CLIENT_SECRET not in message
    assert REFRESH_TOKEN not in message


def test_refresh_with_an_unreachable_token_endpoint_raises() -> None:
    recorder = _Recorder([URLError("connection refused")])

    client = YouTubeMetricsClient(_settings(), opener=recorder)

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_video_list()

    assert "token" in str(excinfo.value).lower()


def test_refresh_with_a_malformed_token_response_raises() -> None:
    recorder = _Recorder([_FakeResponse(b"not-json")])

    client = YouTubeMetricsClient(_settings(), opener=recorder)

    with pytest.raises(YouTubeMetricsError):
        client.fetch_video_list()


def test_refresh_without_an_access_token_in_the_response_raises() -> None:
    recorder = _Recorder([{"expires_in": 3600}])

    client = YouTubeMetricsClient(_settings(), opener=recorder)

    with pytest.raises(YouTubeMetricsError):
        client.fetch_video_list()


def test_refresh_without_client_credentials_raises() -> None:
    client = YouTubeMetricsClient(YouTubeSettings(refresh_token=REFRESH_TOKEN), opener=_Recorder([]))

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_video_metrics(["vid1"])

    assert "NIGHTMARE_YOUTUBE_CLIENT_ID" in str(excinfo.value)


# --- video metrics -----------------------------------------------------------


def test_fetch_video_metrics_normalizes_the_youtube_payload() -> None:
    payload = {
        "items": [
            {
                "id": "vid1",
                "snippet": {"title": "Episode One", "publishedAt": "2026-11-15T10:00:00Z"},
                "statistics": {
                    "viewCount": "1234",
                    "likeCount": "56",
                    "commentCount": "7",
                    "averageViewDuration": "480",
                },
                "contentDetails": {"duration": "PT15M13S"},
            }
        ]
    }
    recorder = _Recorder([payload])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    metrics = client.fetch_video_metrics(["vid1"])

    assert len(metrics) == 1
    entry = metrics[0]
    assert entry["video_id"] == "vid1"
    assert entry["title"] == "Episode One"
    assert entry["published_at"] == "2026-11-15T10:00:00+00:00"
    assert entry["views"] == 1234
    assert entry["likes"] == 56
    assert entry["comments"] == 7
    assert entry["duration_seconds"] == 913
    assert entry["average_view_duration_seconds"] == 480
    assert entry["retention_ratio"] == pytest.approx(round(480 / 913, 4))

    params = _query(recorder.requests[0])
    parts = set(params["part"][0].split(","))
    assert {"statistics", "snippet", "contentDetails"} <= parts
    assert params["id"] == ["vid1"]
    assert params["maxResults"] == ["50"]


def test_fetch_video_metrics_leaves_retention_unknown_when_avid_is_missing() -> None:
    payload = {
        "items": [
            {
                "id": "vid2",
                "snippet": {"title": "Episode Two"},
                "statistics": {"viewCount": "10"},
                "contentDetails": {"duration": "PT2M"},
            }
        ]
    }
    recorder = _Recorder([payload])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    entry = client.fetch_video_metrics(["vid2"])[0]

    assert entry["duration_seconds"] == 120
    assert entry["average_view_duration_seconds"] is None
    assert entry["retention_ratio"] is None
    assert entry["published_at"] is None


def test_fetch_video_metrics_chunks_ids_at_fifty() -> None:
    recorder = _Recorder([{"items": []}, {"items": []}, {"items": []}])
    video_ids = [f"vid{index}" for index in range(120)]

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    assert client.fetch_video_metrics(video_ids) == []

    assert len(recorder.requests) == 3
    lengths = [len(_query(request)["id"][0].split(",")) for request in recorder.requests]
    assert lengths == [50, 50, 20]


def test_an_unparseable_duration_leaves_the_retention_unknown() -> None:
    payload = {
        "items": [
            {
                "id": "vid3",
                "snippet": {"title": "Broken duration", "publishedAt": "not-a-date"},
                "statistics": {"viewCount": "5", "averageViewDuration": "100"},
                "contentDetails": {"duration": "banana"},
            }
        ]
    }
    recorder = _Recorder([payload])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    entry = client.fetch_video_metrics(["vid3"])[0]

    assert entry["duration_seconds"] is None
    assert entry["average_view_duration_seconds"] == 100
    assert entry["retention_ratio"] is None
    assert entry["published_at"] is None


def test_a_missing_client_secret_raises_before_the_token_request() -> None:
    recorder = _Recorder([])

    client = YouTubeMetricsClient(YouTubeSettings(refresh_token=REFRESH_TOKEN, client_id="client-id"), opener=recorder)

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_video_metrics(["vid1"])

    assert "NIGHTMARE_YOUTUBE_CLIENT_SECRET" in str(excinfo.value)
    assert recorder.requests == []


def test_fetch_video_metrics_without_ids_does_not_call_the_api() -> None:
    recorder = _Recorder([])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)

    assert client.fetch_video_metrics([]) == []
    assert recorder.requests == []


# --- channel metrics ---------------------------------------------------------


def test_fetch_channel_metrics_normalizes_the_youtube_payload() -> None:
    payload = {
        "items": [
            {
                "id": "UC123",
                "snippet": {"title": "Nightmare Studio", "publishedAt": "2020-01-01T00:00:00Z"},
                "statistics": {"subscriberCount": "4321", "viewCount": "99999", "videoCount": "12"},
            }
        ]
    }
    recorder = _Recorder([payload])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    metrics = client.fetch_channel_metrics()

    assert metrics["channel_id"] == "UC123"
    assert metrics["title"] == "Nightmare Studio"
    assert metrics["subscribers"] == 4321
    assert metrics["views"] == 99999
    assert metrics["video_count"] == 12
    assert metrics["published_at"] == "2020-01-01T00:00:00+00:00"

    params = _query(recorder.requests[0])
    assert params["id"] == ["UC123"]
    assert set(params["part"][0].split(",")) == {"statistics", "snippet"}


def test_fetch_channel_metrics_uses_the_explicit_channel_id() -> None:
    recorder = _Recorder([{"items": []}])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    with pytest.raises(YouTubeMetricsError):
        client.fetch_channel_metrics("UC777")

    assert _query(recorder.requests[0])["id"] == ["UC777"]


def test_fetch_channel_metrics_without_a_channel_id_raises() -> None:
    client = YouTubeMetricsClient(_settings(channel_id="", access_token=ACCESS_TOKEN), opener=_Recorder([]))

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_channel_metrics()

    assert "NIGHTMARE_YOUTUBE_CHANNEL_ID" in str(excinfo.value)


def test_fetch_channel_metrics_without_a_matching_channel_raises() -> None:
    recorder = _Recorder([{"items": []}])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_channel_metrics()

    assert "UC123" in str(excinfo.value)


# --- playlist and search ------------------------------------------------------


def test_fetch_playlist_videos_returns_video_id_title_and_position() -> None:
    payload = {
        "items": [
            {
                "snippet": {"title": "Episode One", "position": 0, "resourceId": {"videoId": "vid1"}},
                "contentDetails": {"videoId": "vid1"},
            },
            {
                "snippet": {"title": "Episode Two", "position": 1},
                "contentDetails": {"videoId": "vid2"},
            },
        ]
    }
    recorder = _Recorder([payload])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    entries = client.fetch_playlist_videos("PL123")

    assert entries == [
        {"video_id": "vid1", "title": "Episode One", "position": 0},
        {"video_id": "vid2", "title": "Episode Two", "position": 1},
    ]
    params = _query(recorder.requests[0])
    assert params["playlistId"] == ["PL123"]
    assert set(params["part"][0].split(",")) == {"snippet", "contentDetails"}


def test_fetch_playlist_videos_without_a_playlist_id_raises() -> None:
    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=_Recorder([]))

    with pytest.raises(YouTubeMetricsError):
        client.fetch_playlist_videos("")


def test_fetch_video_list_uses_the_search_endpoint() -> None:
    payload = {
        "items": [
            {"id": {"videoId": "vid9"}, "snippet": {"title": "Newest", "publishedAt": "2026-12-01T00:00:00Z"}},
        ]
    }
    recorder = _Recorder([payload])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    entries = client.fetch_video_list(published_after="2026-11-01T00:00:00Z")

    assert entries == [{"video_id": "vid9", "title": "Newest", "published_at": "2026-12-01T00:00:00+00:00"}]
    params = _query(recorder.requests[0])
    assert params["channelId"] == ["UC123"]
    assert params["type"] == ["video"]
    assert params["order"] == ["date"]
    assert params["publishedAfter"] == ["2026-11-01T00:00:00Z"]


def test_fetch_video_list_without_a_channel_id_raises() -> None:
    client = YouTubeMetricsClient(_settings(channel_id="", access_token=ACCESS_TOKEN), opener=_Recorder([]))

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_video_list()

    assert "NIGHTMARE_YOUTUBE_CHANNEL_ID" in str(excinfo.value)


def test_fetch_video_list_caps_max_results_at_fifty() -> None:
    recorder = _Recorder([{"items": []}])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    client.fetch_video_list(max_results=500)

    assert _query(recorder.requests[0])["maxResults"] == ["50"]


def test_fetch_video_list_normalizes_a_missing_video_id() -> None:
    recorder = _Recorder([{"items": [{"snippet": {"title": "No id"}}]}])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    entries = client.fetch_video_list()

    assert entries == [{"video_id": "", "title": "No id", "published_at": None}]


# --- error handling ------------------------------------------------------------


def test_http_error_raises_with_an_actionable_message() -> None:
    recorder = _Recorder(
        [HTTPError("https://www.googleapis.com/youtube/v3/videos", 403, "Forbidden", {}, io.BytesIO(b""))]
    )

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_video_metrics(["vid1"])

    message = str(excinfo.value)
    assert "403" in message
    assert "videos" in message
    assert "quota" in message.lower() or "scope" in message.lower()


def test_unreachable_api_raises_a_metrics_error() -> None:
    recorder = _Recorder([URLError("name resolution failed")])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)

    with pytest.raises(YouTubeMetricsError):
        client.fetch_video_metrics(["vid1"])


def test_malformed_api_response_raises_a_metrics_error() -> None:
    recorder = _Recorder([_FakeResponse(b"<html>not json</html>")])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)

    with pytest.raises(YouTubeMetricsError):
        client.fetch_video_metrics(["vid1"])


def test_missing_items_key_raises_a_metrics_error() -> None:
    recorder = _Recorder([{"kind": "youtube#videoListResponse"}])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)

    with pytest.raises(YouTubeMetricsError):
        client.fetch_video_metrics(["vid1"])


def test_fetching_without_a_credential_names_the_missing_environment_variable() -> None:
    client = YouTubeMetricsClient(YouTubeSettings(), opener=_Recorder([]))

    with pytest.raises(YouTubeMetricsError) as excinfo:
        client.fetch_video_metrics(["vid1"])

    message = str(excinfo.value)
    assert "NIGHTMARE_YOUTUBE_REFRESH_TOKEN" in message
    assert "NIGHTMARE_YOUTUBE_ACCESS_TOKEN" in message


def test_the_refreshed_token_is_reused_for_later_requests() -> None:
    recorder = _Recorder([{"access_token": "fresh-token", "expires_in": 3600}, {"items": []}, {"items": []}])

    client = YouTubeMetricsClient(_settings(), opener=recorder)
    client.fetch_video_list()
    client.fetch_video_list()

    assert len(recorder.requests) == 3
    assert recorder.requests[2].get_header("Authorization") == "Bearer fresh-token"  # type: ignore[attr-defined]


def test_a_timestamp_without_a_timezone_is_read_as_utc() -> None:
    payload = {
        "items": [
            {
                "id": "vid4",
                "snippet": {"title": "No zone", "publishedAt": "2026-12-01T08:30:00"},
                "statistics": {"viewCount": "1"},
            }
        ]
    }
    recorder = _Recorder([payload])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
    entry = client.fetch_video_metrics(["vid4"])[0]

    assert entry["published_at"] == "2026-12-01T08:30:00+00:00"


def test_a_token_file_with_unusable_content_is_ignored(tmp_path) -> None:
    secret = tmp_path / "youtube-token.json"
    secret.write_text("{not json", encoding="utf-8")
    monkeypatch = pytest.MonkeyPatch()
    monkeypatch.setenv("NIGHTMARE_YOUTUBE_TOKEN_FILE", str(secret))
    try:
        settings = YouTubeSettings.from_environment()
    finally:
        monkeypatch.undo()

    assert settings.refresh_token == ""
    assert settings.access_token == ""


def test_fetch_video_metrics_rejects_a_non_list_items_payload() -> None:
    recorder = _Recorder([{"items": {"unexpected": "object"}}])

    client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)

    with pytest.raises(YouTubeMetricsError):
        client.fetch_video_metrics(["vid1"])


def test_no_error_message_ever_contains_the_secret() -> None:
    failures = [
        [HTTPError("https://oauth2.googleapis.com/token", 401, "Unauthorized", {}, io.BytesIO(b""))],
        [HTTPError("https://www.googleapis.com/youtube/v3/videos", 403, "Forbidden", {}, io.BytesIO(b""))],
        [_FakeResponse(b"not-json")],
        [{"items": None}],
    ]
    for responses in failures:
        recorder = _Recorder(responses)
        client = YouTubeMetricsClient(_settings(access_token=ACCESS_TOKEN), opener=recorder)
        with pytest.raises(YouTubeMetricsError) as excinfo:
            client.fetch_video_metrics(["vid1"])
        message = str(excinfo.value)
        assert CLIENT_SECRET not in message
        assert REFRESH_TOKEN not in message
        assert ACCESS_TOKEN not in message
