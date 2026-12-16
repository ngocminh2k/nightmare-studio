"""12h / 24h / 48h YouTube Checkpoint Monitor for Agent #8 Channel Manager (D-125).

Pulls live statistics from YouTube Data API v3 (views, likes, comments) plus
retention/duration metrics from YouTube Analytics API (when available), runs
`diagnose_checkpoint()`, persists the snapshot & learning into `data/studio.db`,
and prints an actionable report (e.g., whether to swap Thumbnail B).

Usage:
  python scripts/monitor_youtube_checkpoints.py --episode-id <ep_id> --video-id <yt_id> --checkpoint 12
"""

from __future__ import annotations

import argparse
import json
import sys
import urllib.parse
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any
from urllib.error import HTTPError
from urllib.request import Request, urlopen

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT))
sys.path.insert(0, str(REPO_ROOT / "scripts"))

from app.channel_manager import (  # noqa: E402
    analyze_retention_dropoffs,
    build_strategy_patch_from_retention,
)
from app.mcp_agent_tools import dispatch_agent_tool  # noqa: E402
from app.repository import StudioRepository  # noqa: E402
import upload_youtube_episode as yt_up  # noqa: E402


def fetch_retention_curve(video_id: str, access_token: str) -> list[tuple[float, float]]:
    """Fetch YouTube Analytics audienceWatchRatio curve by elapsedVideoTimeRatio."""
    hdr = {"Authorization": f"Bearer {access_token}"}
    end_date = datetime.now(timezone.utc).strftime("%Y-%m-%d")
    start_date = (datetime.now(timezone.utc) - timedelta(days=30)).strftime("%Y-%m-%d")
    qs = urllib.parse.urlencode(
        {
            "ids": "channel==MINE",
            "startDate": start_date,
            "endDate": end_date,
            "metrics": "audienceWatchRatio",
            "dimensions": "elapsedVideoTimeRatio",
            "filters": f"video=={video_id}",
            "sort": "elapsedVideoTimeRatio",
        }
    )
    url = f"https://youtubeanalytics.googleapis.com/v2/reports?{qs}"
    try:
        data = json.loads(urlopen(Request(url, headers=hdr), timeout=20).read().decode("utf-8"))
        return [(float(r[0]), float(r[1])) for r in (data.get("rows") or []) if len(r) >= 2]
    except Exception:
        return []


def fetch_youtube_checkpoint_metrics(video_id: str, access_token: str) -> dict[str, Any]:
    hdr = {"Authorization": f"Bearer {access_token}"}
    v_url = f"https://www.googleapis.com/youtube/v3/videos?part=statistics,snippet,status&id={urllib.parse.quote(video_id)}"
    v_data = json.loads(urlopen(Request(v_url, headers=hdr), timeout=20).read().decode("utf-8"))
    items = v_data.get("items") or []
    if not items:
        raise RuntimeError(f"Video not found on YouTube: {video_id}")
    st = items[0].get("statistics") or {}
    metrics: dict[str, Any] = {
        "views": int(st.get("viewCount", 0) or 0),
        "likes": int(st.get("likeCount", 0) or 0),
        "comments": int(st.get("commentCount", 0) or 0),
        "privacy": (items[0].get("status") or {}).get("privacyStatus", ""),
        "title": (items[0].get("snippet") or {}).get("title", ""),
        "impressions": 0,
        "ctr_pct": None,
        "avg_view_pct": None,
        "avg_view_duration_s": None,
    }

    # Try YouTube Analytics API (requires Analytics API enabled + 24-48h data window)
    end_date = datetime.now(timezone.utc).strftime("%Y-%m-%d")
    start_date = (datetime.now(timezone.utc) - timedelta(days=7)).strftime("%Y-%m-%d")
    qs = urllib.parse.urlencode(
        {
            "ids": "channel==MINE",
            "startDate": start_date,
            "endDate": end_date,
            "metrics": "views,estimatedMinutesWatched,averageViewDuration,averageViewPercentage",
            "filters": f"video=={video_id}",
        }
    )
    a_url = f"https://youtubeanalytics.googleapis.com/v2/reports?{qs}"
    try:
        a_data = json.loads(urlopen(Request(a_url, headers=hdr), timeout=20).read().decode("utf-8"))
        rows = a_data.get("rows") or []
        if rows:
            row = rows[0]
            metrics["analytics_views"] = int(row[0] or 0)
            metrics["avg_view_duration_s"] = float(row[2] or 0.0)
            metrics["avg_view_pct"] = float(row[3] or 0.0)
    except HTTPError as exc:
        metrics["analytics_note"] = f"YouTube Analytics API HTTP {exc.code} (enable YouTube Analytics API or wait 24-48h window)"
    except Exception as exc:
        metrics["analytics_note"] = f"Analytics unavailable: {exc}"
    return metrics


def main() -> int:
    parser = argparse.ArgumentParser(description="Capture 12h/24h/48h YouTube performance checkpoint.")
    parser.add_argument("--episode-id", required=True)
    parser.add_argument("--video-id", required=True)
    parser.add_argument("--checkpoint", type=int, required=True, choices=[12, 24, 48])
    parser.add_argument("--impressions", type=int, default=None, help="Optional Studio impressions override")
    parser.add_argument("--ctr", type=float, default=None, help="Optional Studio CTR%% override (e.g. 5.4)")
    args = parser.parse_args()

    env = yt_up.load_env()
    tok = yt_up.refresh_access_token(env)
    metrics = fetch_youtube_checkpoint_metrics(args.video_id, tok)
    if args.impressions is not None:
        metrics["impressions"] = args.impressions
    if args.ctr is not None:
        metrics["ctr_pct"] = args.ctr

    # Pull retention curve and map steepest drop-offs directly to episode timeline.json scenes (D-127)
    curve = fetch_retention_curve(args.video_id, tok)
    timeline_path = REPO_ROOT / "data" / "outputs" / args.episode_id / "timeline.json"
    retention_analysis: dict[str, Any] = {"hook_30s_retention": None, "cliff_drops": [], "content_directives": []}
    if curve and timeline_path.is_file():
        timeline = json.loads(timeline_path.read_text(encoding="utf-8"))
        retention_analysis = analyze_retention_dropoffs(curve, timeline)
        metrics["retention_analysis"] = retention_analysis
        metrics["retention_curve_points"] = len(curve)

    repo = StudioRepository(REPO_ROOT / "data" / "studio.db")
    saved = dispatch_agent_tool(
        repo,
        "record_video_checkpoint",
        {
            "episode_id": args.episode_id,
            "video_id": args.video_id,
            "checkpoint_hours": args.checkpoint,
            "metrics": metrics,
            "role": "channel_manager",
        },
    )

    # Push concrete rewrite/visual directives straight into project_strategy for next episode!
    if retention_analysis.get("content_directives"):
        ep = repo.get_episode(args.episode_id)
        if ep:
            project_id = ep["project_id"]
            existing = repo.get_strategy(project_id) or {}
            patched = build_strategy_patch_from_retention(
                args.episode_id, args.video_id, retention_analysis, existing_strategy=existing
            )
            dispatch_agent_tool(
                repo,
                "update_strategy",
                {
                    "project_id": project_id,
                    "strategy": patched,
                    "rationale": f"Automated {args.checkpoint}h retention drop-off feedback from {args.video_id}",
                    "evidence_json": {
                        "video_id": args.video_id,
                        "checkpoint_hours": args.checkpoint,
                        "hook_30s_retention": retention_analysis.get("hook_30s_retention"),
                        "cliff_count": len(retention_analysis.get("cliff_drops") or []),
                    },
                    "role": "orchestrator",
                },
            )
            saved["strategy_updated"] = True
    print(json.dumps(saved, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
