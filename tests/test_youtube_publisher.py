"""Unit & API integration tests for app.youtube_publisher and YouTube publish wiring."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from fastapi.testclient import TestClient
from PIL import Image

from app.main import create_app
from app.repository import StudioRepository
from app.youtube_publisher import (
    build_episode_youtube_package,
    extract_chapters_from_alignment,
    generate_episode_thumbnails,
    generate_srt_from_alignment,
    harvest_youtube_seo_evidence,
    publish_episode_to_youtube,
    resolve_master_video_path,
)


def _make_sample_jpg(path: Path, color: tuple[int, int, int] = (20, 24, 30)) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    Image.new("RGB", (1280, 720), color=color).save(path, "JPEG", quality=90)
    return path


class _FakeHTTPResp:
    def __init__(self, payload: Any) -> None:
        self._raw = json.dumps(payload).encode("utf-8")

    def read(self) -> bytes:
        return self._raw

    def __enter__(self) -> "_FakeHTTPResp":
        return self

    def __exit__(self, *args: Any) -> bool:
        return False


def test_generate_srt_from_story_alignment(tmp_path: Path) -> None:
    alignment = tmp_path / "story_alignment.json"
    alignment.write_text(
        json.dumps(
            {
                "scenes": [
                    {
                        "scene_number": 1,
                        "start_time": 0.0,
                        "end_time": 4.25,
                        "narration": "The porch light flickered twice.",
                    },
                    {
                        "scene_number": 2,
                        "start_time": 4.25,
                        "end_time": 9.5,
                        "narration": "Something stood outside the glass.",
                    },
                ]
            }
        ),
        encoding="utf-8",
    )
    out_srt = tmp_path / "subtitles.srt"
    count = generate_srt_from_alignment(alignment, out_srt)

    assert count == 2
    txt = out_srt.read_text(encoding="utf-8")
    assert "00:00:00,000 --> 00:00:04,250" in txt
    assert "The porch light flickered twice." in txt
    assert "00:00:04,250 --> 00:00:09,500" in txt


def test_extract_chapters_always_starts_at_zero(tmp_path: Path) -> None:
    alignment = tmp_path / "story_alignment.json"
    scenes = [
        {
            "scene_number": i + 1,
            "start_time": float(i * 60),
            "end_time": float((i + 1) * 60),
            "narration": f"Scene {i + 1} event.",
        }
        for i in range(12)
    ]
    alignment.write_text(json.dumps({"scenes": scenes}), encoding="utf-8")
    anchors = extract_chapters_from_alignment(alignment, num_chapters=6)
    assert len(anchors) == 6
    assert anchors[0]["timestamp"] == "00:00"
    assert anchors[1]["timestamp"] == "02:00"


def test_harvest_youtube_seo_evidence_collects_tags_and_autocomplete(tmp_path: Path) -> None:
    def fake_opener(req: Any, timeout: int = 20) -> _FakeHTTPResp:
        url = req.full_url if hasattr(req, "full_url") else str(req)
        if "suggestqueries.google.com" in url:
            return _FakeHTTPResp(["reddit horror stories", ["reddit horror stories", "reddit horror stories nosleep"]])
        if "/channels?" in url:
            return _FakeHTTPResp({"items": [{"contentDetails": {"relatedPlaylists": {"uploads": "UU123"}}}]})
        if "/playlistItems?" in url:
            return _FakeHTTPResp({"items": [{"snippet": {"resourceId": {"videoId": "vid1"}}}]})
        if "/search?" in url:
            return _FakeHTTPResp({"items": [{"id": {"videoId": "vid2"}}]})
        if "/videos?" in url:
            return _FakeHTTPResp(
                {
                    "items": [
                        {
                            "id": "vid1",
                            "snippet": {
                                "title": "3 True Scary Stories",
                                "channelTitle": "Mr. Nightmare",
                                "tags": ["scary stories", "reddit horror stories", "nosleep"],
                            },
                            "statistics": {"viewCount": "1500000"},
                        }
                    ]
                }
            )
        return _FakeHTTPResp({})

    out_path = tmp_path / "youtube_seo_evidence.json"
    evidence = harvest_youtube_seo_evidence(
        access_token="fake-token",
        out_path=out_path,
        handles=["@mrnightmare"],
        autocomplete_seeds=["reddit horror stories"],
        opener=fake_opener,
    )

    assert out_path.is_file()
    assert evidence["videos_analyzed"] >= 1
    assert any(t["tag"] == "scary stories" for t in evidence["top_tags"])
    assert "reddit horror stories nosleep" in evidence["autocomplete"]["reddit horror stories"]


def test_build_episode_youtube_package_injects_seo_evidence(tmp_path: Path) -> None:
    evidence_path = tmp_path / "youtube_seo_evidence.json"
    evidence_path.write_text(
        json.dumps(
            {
                "generated_at": "2026-12-20T00:00:00Z",
                "videos_analyzed": 51,
                "top_tags": [
                    {"tag": "reddit horror stories", "count": 30},
                    {"tag": "nosleep stories", "count": 25},
                    {"tag": "scary stories", "count": 40},
                ],
                "autocomplete": {"reddit horror stories": ["reddit horror stories nosleep"]},
                "top_videos": [{"title": "Example Horror | Reddit Horror Story", "views": 800000}],
            }
        ),
        encoding="utf-8",
    )
    out_dir = tmp_path / "ep1"
    out_dir.mkdir()
    (out_dir / "story_alignment.json").write_text(
        json.dumps(
            {
                "scenes": [
                    {"scene_number": 1, "start_time": 0.0, "end_time": 120.0, "narration": "I found a note."},
                    {"scene_number": 2, "start_time": 120.0, "end_time": 240.0, "narration": "The door opened."},
                ]
            }
        ),
        encoding="utf-8",
    )

    captured_prompts: list[str] = []

    class _FakeBridge:
        def generate_json(self, **kwargs: Any) -> dict[str, Any]:
            captured_prompts.append(str(kwargs.get("user_prompt", "")))
            return {
                "title_a": "The Door Opened Twice | Reddit Horror Story",
                "title_b": "I Found a Note Behind My Door | Scary Story",
                "description": "A chilling r/nosleep story.\n\nChapters:\n00:00 The Note\n02:00 The Door",
                "tags": ["reddit horror stories", "nosleep stories", "scary stories"],
                "thumb_a_hook_lines": ["DO NOT", "OPEN IT"],
                "thumb_a_prompt": "Photorealistic dark hallway door slightly ajar on right half, pitch black left half.",
                "thumb_b_hook_lines": ["WHO WAS", "OUTSIDE?"],
                "thumb_b_prompt": "Night CCTV doorway on right half, pitch black left half.",
            }

    pkg = build_episode_youtube_package(
        episode={
            "id": "ep-1",
            "title": "I found a note behind my door",
            "source_url": "https://reddit.com/r/nosleep/comments/abc",
            "script_final": "I found a note behind my door. Then the door opened.",
        },
        output_dir=out_dir,
        evidence_path=evidence_path,
        schedule_utc="2026-12-26T10:00:00Z",
        bridge=_FakeBridge(),
    )

    assert captured_prompts
    assert "reddit horror stories" in captured_prompts[0]
    assert "nosleep stories" in captured_prompts[0]
    assert pkg["title_a"] == "The Door Opened Twice | Reddit Horror Story"
    assert (out_dir / "youtube_package.json").is_file()
    assert (out_dir / "youtube_description.txt").is_file()
    assert "00:00 The Note" in (out_dir / "youtube_description.txt").read_text(encoding="utf-8")


def test_generate_episode_thumbnails_composes_1280x720_ab_jpegs(tmp_path: Path) -> None:
    out_dir = tmp_path / "ep-thumb"
    out_dir.mkdir()
    pkg = {
        "thumb_a_hook_lines": ["NEVER LOOK", "BACK"],
        "thumb_a_prompt": "Dark staircase right half",
        "thumb_b_hook_lines": ["IT WAS", "BEHIND ME"],
        "thumb_b_prompt": "CCTV staircase right half",
    }

    def fake_image_gen(prompt: str, dest: Path) -> Path:
        return _make_sample_jpg(dest, color=(15, 20, 25))

    result = generate_episode_thumbnails(out_dir, pkg=pkg, image_generator=fake_image_gen)
    assert result["thumbnail_a"].is_file()
    assert result["thumbnail_b"].is_file()
    assert Image.open(result["thumbnail_a"]).size == (1280, 720)
    assert Image.open(result["thumbnail_b"]).size == (1280, 720)
    assert result["thumbnail_a"].stat().st_size < 2_000_000


def test_publish_episode_to_youtube_uses_story_master_and_records_db(tmp_path: Path) -> None:
    repo = StudioRepository(tmp_path / "studio.db")
    proj = repo.create_project("Mr. Kane", "Horror")
    ep = repo.create_episode(proj["id"], "Test Ep", "https://reddit.com/r/nosleep/1", "body")
    out_dir = tmp_path / "outputs" / ep["id"]
    out_dir.mkdir(parents=True)

    story_mp4 = out_dir / "final_master_with_voiceover_story.mp4"
    story_mp4.write_bytes(b"fake-mp4-story")
    (out_dir / "final_master_with_voiceover.mp4").write_bytes(b"old-mp4")
    _make_sample_jpg(out_dir / "thumbnail_a.jpg")
    _make_sample_jpg(out_dir / "thumbnail_b.jpg")
    (out_dir / "youtube_description.txt").write_text("Desc\n00:00 Start", encoding="utf-8")
    (out_dir / "youtube_package.json").write_text(
        json.dumps(
            {
                "title_a": "Title A | Reddit Horror Story",
                "title_b": "Title B | Scary Story",
                "tags": ["reddit horror stories", "nosleep"],
                "schedule_utc": "2026-12-26T10:00:00Z",
            }
        ),
        encoding="utf-8",
    )

    assert resolve_master_video_path(out_dir) == story_mp4

    uploaded: dict[str, Any] = {}

    def fake_upload_video(video_path: Path, metadata: dict[str, Any], token: str) -> str:
        uploaded["video_path"] = video_path
        uploaded["metadata"] = metadata
        return "ytVid999"

    def fake_upload_thumb(video_id: str, thumb: Path, token: str) -> dict[str, Any]:
        uploaded["thumb"] = thumb
        return {"ok": True}

    receipt = publish_episode_to_youtube(
        episode_id=ep["id"],
        output_dir=out_dir,
        repository=repo,
        thumbnail_variant="b",
        title_variant="b",
        privacy="private",
        publish_at="2026-12-26T10:00:00Z",
        access_token="fake-token",
        upload_video_fn=fake_upload_video,
        upload_thumb_fn=fake_upload_thumb,
    )

    assert uploaded["video_path"] == story_mp4
    assert uploaded["thumb"] == out_dir / "thumbnail_b.jpg"
    assert uploaded["metadata"]["snippet"]["title"] == "Title B | Scary Story"
    assert uploaded["metadata"]["status"]["privacyStatus"] == "private"
    assert uploaded["metadata"]["status"]["publishAt"] == "2026-12-26T10:00:00Z"
    assert receipt["youtube_video_id"] == "ytVid999"
    assert (out_dir / "youtube_publication.json").is_file()

    saved_pkg = repo.get_episode_package(ep["id"])
    assert saved_pkg is not None
    assert saved_pkg["publication"]["youtube_video_id"] == "ytVid999"


def test_api_schedule_exposes_ready_episodes_with_story_master_and_ab_thumbs(tmp_path: Path) -> None:
    db_path = tmp_path / "studio.db"
    app = create_app(database_path=db_path)
    repo = StudioRepository(db_path)
    proj = repo.create_project("Mr. Kane", "Horror")
    ep_ready = repo.create_episode(proj["id"], "Ready Story", "https://reddit.com/r/nosleep/r1", "body")
    ep_sched = repo.create_episode(proj["id"], "Scheduled Story", "https://reddit.com/r/nosleep/s1", "body")

    d_ready = tmp_path / "outputs" / ep_ready["id"]
    d_ready.mkdir(parents=True)
    (d_ready / "final_master_with_voiceover_story.mp4").write_bytes(b"mp4-ready")
    _make_sample_jpg(d_ready / "thumbnail_a.jpg")
    _make_sample_jpg(d_ready / "thumbnail_b.jpg")
    (d_ready / "youtube_package.json").write_text(
        json.dumps({"title_a": "Ready A", "title_b": "Ready B", "tags": ["nosleep"]}),
        encoding="utf-8",
    )

    d_sched = tmp_path / "outputs" / ep_sched["id"]
    d_sched.mkdir(parents=True)
    (d_sched / "final_master_with_voiceover_story.mp4").write_bytes(b"mp4-sched")
    _make_sample_jpg(d_sched / "thumbnail_a.jpg")
    (d_sched / "youtube_publication.json").write_text(
        json.dumps(
            {
                "youtube_video_id": "abc12345",
                "watch_url": "https://www.youtube.com/watch?v=abc12345",
                "studio_url": "https://studio.youtube.com/video/abc12345/edit",
                "privacy": "private",
                "publish_at": "2026-12-20T10:00:00Z",
                "title": "Scheduled Title A",
            }
        ),
        encoding="utf-8",
    )

    client = TestClient(app)
    resp = client.get("/api/schedule")
    assert resp.status_code == 200
    payload = resp.json()

    assert len(payload["ready"]["items"]) == 1
    ready_item = payload["ready"]["items"][0]
    assert ready_item["id"] == ep_ready["id"]
    assert ready_item["thumbnail_url"].endswith("/thumbnail_a.jpg")
    assert ready_item["backup_thumbnail_url"].endswith("/thumbnail_b.jpg")
    assert ready_item["master_video_url"].endswith("/final_master_with_voiceover_story.mp4")
    assert ready_item["youtube_package"]["title_a"] == "Ready A"

    assert len(payload["due"]["items"]) == 1
    due_item = payload["due"]["items"][0]
    assert due_item["youtube_video_id"] == "abc12345"
    assert due_item["thumbnail_url"].endswith("/thumbnail_a.jpg")
