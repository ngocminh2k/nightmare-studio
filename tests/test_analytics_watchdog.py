"""Unit & integration tests for app.analytics_watchdog and closed-loop D-127 feedback."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from fastapi.testclient import TestClient

from app.analytics_watchdog import (
    fetch_live_benchmark_channels,
    format_strategy_memory_for_prompt,
    load_episode_timeline_scenes,
    run_watchdog_for_episode,
)
from app.main import create_app
from app.mode_c import load_mode_c_prompts
from app.mode_c_pipeline import write_script
from app.repository import StudioRepository


class _FakeHTTPResp:
    def __init__(self, payload: Any) -> None:
        self._raw = json.dumps(payload).encode("utf-8")

    def read(self) -> bytes:
        return self._raw

    def __enter__(self) -> "_FakeHTTPResp":
        return self

    def __exit__(self, *args: Any) -> bool:
        return False


def test_load_episode_timeline_prefers_story_alignment(tmp_path: Path) -> None:
    out_dir = tmp_path / "ep"
    out_dir.mkdir()
    (out_dir / "story_alignment.json").write_text(
        json.dumps(
            {
                "scenes": [
                    {"scene_number": 1, "start_time": 0.0, "end_time": 12.0, "narration": "Opening hook"},
                    {"scene_number": 2, "start_time": 12.0, "end_time": 30.0, "narration": "Second beat"},
                ]
            }
        ),
        encoding="utf-8",
    )
    scenes = load_episode_timeline_scenes(out_dir)
    assert len(scenes) == 2
    assert scenes[0]["scene_number"] == 1
    assert scenes[1]["end_time"] == 30.0


def test_run_watchdog_records_checkpoint_learning_and_updates_strategy_d127(tmp_path: Path) -> None:
    repo = StudioRepository(tmp_path / "studio.db")
    proj = repo.create_project("Mr. Kane", "Horror")
    repo.create_episode(proj["id"], "Seed Ep", "https://reddit.com/r/nosleep/seed", "body")
    ep = repo.create_episode(proj["id"], "Roof Umbrella", "https://reddit.com/r/nosleep/1", "body")
    out_dir = tmp_path / "outputs" / ep["id"]
    out_dir.mkdir(parents=True)
    (out_dir / "story_alignment.json").write_text(
        json.dumps(
            {
                "scenes": [
                    {"scene_number": 1, "start_time": 0.0, "end_time": 20.0, "narration": "Slow opening"},
                    {"scene_number": 2, "start_time": 20.0, "end_time": 60.0, "narration": "Rain fell"},
                    {"scene_number": 3, "start_time": 60.0, "end_time": 120.0, "narration": "He turned"},
                ]
            }
        ),
        encoding="utf-8",
    )

    def fake_metrics(video_id: str, token: str) -> dict[str, Any]:
        return {
            "views": 420,
            "likes": 31,
            "comments": 5,
            "privacy": "public",
            "title": "Roof Umbrella | Reddit Horror Story",
            "impressions": 0,
            "ctr_pct": None,
            "avg_view_pct": 28.5,
            "avg_view_duration_s": 34.2,
        }

    def fake_curve(video_id: str, token: str) -> list[tuple[float, float]]:
        return [
            (0.0, 1.0),
            (0.15, 0.72),  # steep 28% drop right inside Scene 1 (18s)
            (0.5, 0.45),
            (1.0, 0.25),
        ]

    result = run_watchdog_for_episode(
        repo=repo,
        outputs_root=tmp_path / "outputs",
        episode_id=ep["id"],
        video_id="ytTest123",
        checkpoint_hours=24,
        access_token="fake-token",
        impressions=800,
        ctr_pct=2.8,
        fetch_metrics_fn=fake_metrics,
        fetch_curve_fn=fake_curve,
    )

    assert result["checkpoint"]["diagnosis"]["health"] == "needs_packaging_swap"
    assert result["checkpoint"]["diagnosis"]["recommended_action"] == "swap_thumbnail_and_title"
    assert result["strategy_updated"] is True

    checkpoints = repo.list_video_checkpoints(ep["id"])
    assert len(checkpoints) == 1
    assert checkpoints[0]["checkpoint_hours"] == 24

    learnings = repo.list_channel_learnings(project_id=proj["id"])
    assert len(learnings) >= 1
    assert "CTR underperformed" in learnings[0]["lesson"]

    strategy = repo.get_strategy(proj["id"])
    assert strategy is not None
    rf = strategy["strategy"]["retention_feedback"]
    assert rf["last_video_id"] == "ytTest123"
    assert len(rf["content_directives"]) >= 1

    memory_block = format_strategy_memory_for_prompt(repo, proj["id"])
    assert "Opening drop" in memory_block
    assert "CTR underperformed" in memory_block


def test_write_script_injects_d127_retention_directives_and_learnings(tmp_path: Path) -> None:
    repo = StudioRepository(tmp_path / "studio.db")
    proj = repo.create_project("Mr. Kane", "Horror")
    repo.create_episode(proj["id"], "Seed Ep", "https://reddit.com/r/nosleep/seed", "body")
    repo.update_strategy(
        proj["id"],
        {
            "retention_feedback": {
                "last_video_id": "v1",
                "hook_30s_retention": 0.61,
                "content_directives": [
                    {
                        "target_role": "narrator",
                        "priority": "high",
                        "instruction": "Cut slow exposition and open with an eerie sound in 10 seconds.",
                    }
                ],
            }
        },
        rationale="test",
        evidence_json={"source": "unit_test"},
    )
    ep = repo.create_episode(proj["id"], "New Story", "https://reddit.com/r/nosleep/2", "source")
    repo.add_channel_learning(
        project_id=proj["id"],
        episode_id=ep["id"],
        category="packaging",
        lesson="Curiosity-gap titles under 65 chars lifted CTR.",
    )

    captured: list[str] = []

    class _FakeBridge:
        repository = repo
        episode_id = ep["id"]

        def generate_text(self, step: str, user_prompt: str, *, system_instruction: str = "") -> str:
            captured.append(user_prompt)
            return "First person horror narration."

    bridge = _FakeBridge()

    prompts = load_mode_c_prompts()
    out = write_script(
        bridge,  # type: ignore[arg-type]
        prompts,
        title="New Story",
        brand_bible="Victor Kane voice",
        beats=[{"beat": 1, "summary": "Strange knock"}],
    )

    assert out == "First person horror narration."
    assert captured
    assert "Cut slow exposition and open with an eerie sound in 10 seconds." in captured[0]
    assert "Curiosity-gap titles under 65 chars lifted CTR." in captured[0]


def test_fetch_live_benchmark_channels_collects_stats_and_top_videos(tmp_path: Path) -> None:
    def fake_opener(req: Any, timeout: int = 20) -> _FakeHTTPResp:
        url = req.full_url if hasattr(req, "full_url") else str(req)
        if "/channels?" in url:
            return _FakeHTTPResp(
                {
                    "items": [
                        {
                            "id": "UC123",
                            "snippet": {"title": "Mr. Nightmare"},
                            "statistics": {"subscriberCount": "6500000", "viewCount": "950000000", "videoCount": "420"},
                            "contentDetails": {"relatedPlaylists": {"uploads": "UU123"}},
                        }
                    ]
                }
            )
        if "/playlistItems?" in url:
            return _FakeHTTPResp({"items": [{"snippet": {"resourceId": {"videoId": "vidA"}}}]})
        if "/videos?" in url:
            return _FakeHTTPResp(
                {
                    "items": [
                        {
                            "id": "vidA",
                            "snippet": {
                                "title": "3 True Rainstorm Horror Stories",
                                "publishedAt": "2026-12-01T00:00:00Z",
                                "thumbnails": {"medium": {"url": "https://i.ytimg.com/vi/vidA/mqdefault.jpg"}},
                            },
                            "statistics": {"viewCount": "1500000"},
                        }
                    ]
                }
            )
        return _FakeHTTPResp({})

    out_path = tmp_path / "youtube_benchmarks.json"
    data = fetch_live_benchmark_channels(
        [{"handle": "@mrnightmare", "focus": "Pacing & thumbnails"}],
        out_path=out_path,
        access_token="fake-token",
        opener=fake_opener,
    )

    assert out_path.is_file()
    assert len(data["channels"]) == 1
    ch = data["channels"][0]
    assert ch["title"] == "Mr. Nightmare"
    assert ch["subscribers"] == 6_500_000
    assert ch["top_videos"][0]["views"] == 1_500_000


def test_api_analytics_merges_benchmarks_and_accepts_learning(tmp_path: Path) -> None:
    db_path = tmp_path / "studio.db"
    app = create_app(database_path=db_path)
    repo = StudioRepository(db_path)
    proj = repo.create_project("Mr. Kane", "Horror")
    repo.create_episode(proj["id"], "Seed Ep", "https://reddit.com/r/nosleep/seed", "body")
    (tmp_path / "youtube_benchmarks.json").write_text(
        json.dumps(
            {
                "generated_at": "2026-12-20T00:00:00Z",
                "channels": [
                    {
                        "handle": "@mrnightmare",
                        "title": "Mr. Nightmare",
                        "subscribers": 6_500_000,
                        "total_views": 950_000_000,
                        "video_count": 420,
                        "top_videos": [{"video_id": "vidA", "title": "3 True Stories", "views": 1_500_000}],
                    }
                ],
            }
        ),
        encoding="utf-8",
    )

    client = TestClient(app)
    add_resp = client.post(
        "/api/analytics/learnings",
        json={"category": "hook", "lesson": "Open with sensory dread inside 8 seconds.", "project_id": proj["id"]},
    )
    assert add_resp.status_code == 201

    get_resp = client.get("/api/analytics")
    assert get_resp.status_code == 200
    payload = get_resp.json()
    assert payload["strategy_loop_wired"] is True
    assert any("sensory dread" in item["lesson"] for item in payload["learnings"])
    mrn = next(b for b in payload["benchmarks"] if b["handle"].lower() == "@mrnightmare")
    assert mrn["subscribers"] == 6_500_000
    assert mrn["top_videos"][0]["views"] == 1_500_000
