"""Unit tests for YouTube resumable uploader & CTR packaging helpers."""

from __future__ import annotations

import json
import sys
from io import BytesIO
from pathlib import Path
from unittest.mock import MagicMock

import pytest
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts"))

import upload_youtube_episode as yt_up  # noqa: E402


def test_build_video_metadata_enforces_youtube_limits_and_safe_default() -> None:
    meta = yt_up.build_video_metadata(
        title="I Worked at a Lighthouse. Not Everything We Signal Is a Ship | Scary Story",
        description="Line 1\n00:00 Intro",
        tags=["scary stories", "creepypasta", "nosleep", "lighthouse horror", "scary stories"],
    )
    assert meta["snippet"]["title"].startswith("I Worked at a Lighthouse")
    assert len(meta["snippet"]["title"]) <= 100
    assert meta["snippet"]["categoryId"] == "24"
    # Deduplicated tags, within 500-char YouTube cap
    assert len(meta["snippet"]["tags"]) == 4
    assert sum(len(t) for t in meta["snippet"]["tags"]) <= 500
    assert meta["status"]["privacyStatus"] == "unlisted"
    assert meta["status"]["selfDeclaredMadeForKids"] is False


def test_build_video_metadata_rejects_invalid_privacy() -> None:
    with pytest.raises(ValueError, match="privacy"):
        yt_up.build_video_metadata(title="Test", description="Desc", tags=[], privacy_status="invalid")


def test_build_video_metadata_supports_scheduled_publish_at_forces_private() -> None:
    meta = yt_up.build_video_metadata(
        title="Scheduled Lighthouse Episode",
        description="00:00 Intro",
        tags=["horror"],
        privacy_status="unlisted",
        publish_at="2026-12-16T10:00:00Z",
    )
    # YouTube requires privacyStatus='private' whenever publishAt is set
    assert meta["status"]["privacyStatus"] == "private"
    assert meta["status"]["publishAt"] == "2026-12-16T10:00:00Z"


def test_next_daily_vn_publish_iso_targets_17_00_gmt7() -> None:
    from datetime import datetime, timezone

    # 2026-12-15 03:30 GMT+7 == 2026-12-14 20:30 UTC -> today's 17:00 GMT+7 == 2026-12-15T10:00:00Z
    now_morning = datetime(2026, 12, 14, 20, 30, tzinfo=timezone.utc)
    assert yt_up.next_daily_vn_publish_iso(hour_vn=17, now_utc=now_morning) == "2026-12-15T10:00:00Z"

    # 2026-12-15 17:30 GMT+7 == 2026-12-15 10:30 UTC -> tomorrow's 17:00 GMT+7 == 2026-12-16T10:00:00Z
    now_evening = datetime(2026, 12, 15, 10, 30, tzinfo=timezone.utc)
    assert yt_up.next_daily_vn_publish_iso(hour_vn=17, now_utc=now_evening) == "2026-12-16T10:00:00Z"

    # Skip already-occupied slots (queue day-by-day automatically)
    assert (
        yt_up.next_daily_vn_publish_iso(
            hour_vn=17,
            now_utc=now_morning,
            occupied_dates={"2026-12-15"},
        )
        == "2026-12-16T10:00:00Z"
    )


def test_compose_thumbnail_with_hook_outputs_1280x720_under_2mb(tmp_path: Path) -> None:
    import numpy as np

    src = tmp_path / "raw.png"
    Image.new("RGB", (1920, 1080), (14, 24, 38)).save(src, "PNG")
    out = tmp_path / "thumb.jpg"

    yt_up.compose_thumbnail_with_hook(src, out, ["DON'T", "SIGNAL IT"])

    assert out.is_file()
    assert out.stat().st_size < 2 * 1024 * 1024
    with Image.open(out) as im:
        assert im.size == (1280, 720)
        arr = np.array(im)
        # Left-Text -> Right-Subject: bright typography pixels appear on the LEFT half, not the right half
        left_bright = int((arr[:, :640].max(axis=2) > 180).sum())
        right_bright = int((arr[:, 720:].max(axis=2) > 180).sum())
        assert left_bright > 1000
        assert right_bright == 0


def test_upload_video_resumable_performs_init_and_put(tmp_path: Path) -> None:
    video = tmp_path / "ep.mp4"
    video.write_bytes(b"fake-mp4-stream-bytes" * 100)

    init_resp = MagicMock()
    init_resp.__enter__.return_value = init_resp
    init_resp.headers = {"Location": "https://upload.example/session-1"}
    init_resp.read.return_value = b""

    put_resp = MagicMock()
    put_resp.__enter__.return_value = put_resp
    put_resp.read.return_value = json.dumps({"id": "vid_abc123"}).encode("utf-8")

    calls: list[tuple[str, str]] = []

    def fake_urlopen(req, timeout=300):  # noqa: ANN001
        calls.append((req.get_method(), req.full_url))
        return init_resp if len(calls) == 1 else put_resp

    meta = yt_up.build_video_metadata("Test Title", "Test Desc", ["horror"])
    vid = yt_up.upload_video_resumable(video, meta, "fake-token", opener=fake_urlopen)

    assert vid == "vid_abc123"
    assert calls[0][0] == "POST"
    assert "uploadType=resumable" in calls[0][1]
    assert calls[1] == ("PUT", "https://upload.example/session-1")


def test_upload_thumbnail_and_captions_send_expected_requests(tmp_path: Path) -> None:
    thumb = tmp_path / "thumb.jpg"
    thumb.write_bytes(b"\xff\xd8\xff\xe0jpeg-bytes")
    srt = tmp_path / "subtitles.srt"
    srt.write_text("1\n00:00:00,000 --> 00:00:03,000\nHello.\n", encoding="utf-8")

    seen: list[tuple[str, str, str]] = []

    def fake_urlopen(req, timeout=60):  # noqa: ANN001
        seen.append((req.get_method(), req.full_url, req.get_header("Content-type") or ""))
        resp = MagicMock()
        resp.__enter__.return_value = resp
        resp.read.return_value = BytesIO(b'{"id":"ok"}').read()
        return resp

    yt_up.upload_thumbnail("vid_abc123", thumb, "tok", opener=fake_urlopen)
    yt_up.upload_captions_srt("vid_abc123", srt, "tok", opener=fake_urlopen)

    assert seen[0][0] == "POST"
    assert "thumbnails/set?videoId=vid_abc123" in seen[0][1]
    assert seen[0][2] == "image/jpeg"
    assert seen[1][0] == "POST"
    assert "captions?part=snippet" in seen[1][1]
    assert "multipart/related" in seen[1][2]
