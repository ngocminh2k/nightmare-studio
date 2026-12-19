"""Autonomous Channel Manager Watchdog (12h/24h/48h), Live Benchmarks & D-127 Feedback Engine.

Replaces manual CLI polling with a first-class backend service wired directly into:
  - FastAPI ``/api/analytics`` + background watchdog loop
  - ``studio.db`` tables (``video_checkpoints``, ``channel_learnings``, ``project_strategy``)
  - Mode C script generation (``format_strategy_memory_for_prompt`` -> ``write_script``)
"""

from __future__ import annotations

import json
import urllib.parse
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Callable, Mapping, Sequence
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from scripts.upload_youtube_episode import ENV_PATH, load_env, refresh_access_token

from .channel_manager import (
    analyze_retention_dropoffs,
    build_strategy_patch_from_retention,
    load_channel_manager_policy,
)


def _http_json(url: str, *, headers: dict[str, str] | None = None, opener: Callable[..., Any] = urlopen) -> Any:
    req = Request(url, headers=headers or {})
    with opener(req, timeout=20) as resp:
        return json.loads(resp.read().decode("utf-8"))


def load_episode_timeline_scenes(output_dir: Path) -> list[dict[str, Any]]:
    """Load scene timestamps for retention mapping (prefers ``story_alignment.json``)."""
    align_file = output_dir / "story_alignment.json"
    if align_file.is_file():
        try:
            raw = json.loads(align_file.read_text(encoding="utf-8"))
            scenes = raw.get("scenes") if isinstance(raw, dict) else raw
            if isinstance(scenes, list) and scenes:
                return [dict(s) for s in scenes if isinstance(s, dict)]
        except Exception:
            pass
    tl_file = output_dir / "timeline.json"
    if tl_file.is_file():
        try:
            raw = json.loads(tl_file.read_text(encoding="utf-8"))
            if isinstance(raw, list) and raw:
                return [dict(s) for s in raw if isinstance(s, dict)]
        except Exception:
            pass
    return []


def fetch_retention_curve(
    video_id: str,
    access_token: str,
    *,
    opener: Callable[..., Any] = urlopen,
) -> list[tuple[float, float]]:
    """Fetch YouTube Analytics ``audienceWatchRatio`` by ``elapsedVideoTimeRatio``."""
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
        data = _http_json(url, headers=hdr, opener=opener)
        return [(float(r[0]), float(r[1])) for r in (data.get("rows") or []) if len(r) >= 2]
    except Exception:
        return []


def fetch_youtube_checkpoint_metrics(
    video_id: str,
    access_token: str,
    *,
    opener: Callable[..., Any] = urlopen,
) -> dict[str, Any]:
    """Pull live YouTube Data API v3 stats + YouTube Analytics API v2 retention summary."""
    hdr = {"Authorization": f"Bearer {access_token}"}
    v_url = f"https://www.googleapis.com/youtube/v3/videos?part=statistics,snippet,status&id={urllib.parse.quote(video_id)}"
    v_data = _http_json(v_url, headers=hdr, opener=opener)
    items = v_data.get("items") or []
    if not items:
        raise RuntimeError(f"Video not found on YouTube: {video_id}")
    st = items[0].get("statistics") or {}
    sn = items[0].get("snippet") or {}
    status_block = items[0].get("status") or {}
    metrics: dict[str, Any] = {
        "views": int(st.get("viewCount", 0) or 0),
        "likes": int(st.get("likeCount", 0) or 0),
        "comments": int(st.get("commentCount", 0) or 0),
        "privacy": str(status_block.get("privacyStatus") or ""),
        "publish_at": status_block.get("publishAt"),
        "published_at": sn.get("publishedAt"),
        "title": str(sn.get("title") or ""),
        "impressions": 0,
        "ctr_pct": None,
        "avg_view_pct": None,
        "avg_view_duration_s": None,
    }

    end_date = datetime.now(timezone.utc).strftime("%Y-%m-%d")
    start_date = (datetime.now(timezone.utc) - timedelta(days=30)).strftime("%Y-%m-%d")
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
        a_data = _http_json(a_url, headers=hdr, opener=opener)
        rows = a_data.get("rows") or []
        if rows:
            row = rows[0]
            metrics["analytics_views"] = int(row[0] or 0)
            metrics["avg_view_duration_s"] = float(row[2] or 0.0)
            metrics["avg_view_pct"] = float(row[3] or 0.0)
    except HTTPError as exc:
        metrics["analytics_note"] = f"YouTube Analytics API HTTP {exc.code} (chờ 24-48h sau Public hoặc bật Analytics API)"
    except Exception as exc:
        metrics["analytics_note"] = f"Analytics unavailable: {exc}"
    return metrics


def _resolve_checkpoint_hours(metrics: Mapping[str, Any], explicit_hours: int | None = None) -> int:
    if explicit_hours in (12, 24, 48):
        return int(explicit_hours)
    pub_raw = str(metrics.get("published_at") or "").strip()
    if pub_raw:
        try:
            dt = datetime.fromisoformat(pub_raw.replace("Z", "+00:00"))
            age_hours = (datetime.now(timezone.utc) - dt).total_seconds() / 3600.0
            if age_hours >= 48.0:
                return 48
            if age_hours >= 24.0:
                return 24
        except ValueError:
            pass
    return 12


def run_watchdog_for_episode(
    *,
    repo: Any,
    outputs_root: Path,
    episode_id: str,
    video_id: str,
    checkpoint_hours: int | None = None,
    access_token: str | None = None,
    impressions: int | None = None,
    ctr_pct: float | None = None,
    env_path: Path = ENV_PATH,
    fetch_metrics_fn: Callable[..., dict[str, Any]] = fetch_youtube_checkpoint_metrics,
    fetch_curve_fn: Callable[..., list[tuple[float, float]]] = fetch_retention_curve,
) -> dict[str, Any]:
    """Execute one Channel Manager Watchdog cycle for an episode and apply D-127 feedback."""
    token = access_token or refresh_access_token(load_env(env_path))
    metrics = dict(fetch_metrics_fn(video_id, token))
    if impressions is not None:
        metrics["impressions"] = int(impressions)
    if ctr_pct is not None:
        metrics["ctr_pct"] = float(ctr_pct)

    resolved_hours = _resolve_checkpoint_hours(metrics, checkpoint_hours)
    timeline = load_episode_timeline_scenes(outputs_root / episode_id)
    curve = fetch_curve_fn(video_id, token)
    retention_analysis: dict[str, Any] = {
        "hook_30s_retention": None,
        "cliff_drops": [],
        "content_directives": [],
    }
    if curve and timeline:
        retention_analysis = analyze_retention_dropoffs(curve, timeline)
        metrics["retention_analysis"] = retention_analysis
        metrics["retention_curve_points"] = len(curve)

    checkpoint = repo.record_video_checkpoint(
        episode_id,
        video_id,
        resolved_hours,
        metrics,
        role="channel_manager",
    )

    strategy_updated = False
    if retention_analysis.get("content_directives"):
        ep = repo.get_episode(episode_id)
        if ep:
            project_id = str(ep["project_id"])
            existing_row = repo.get_strategy(project_id) or {}
            existing_dict = (
                existing_row.get("strategy")
                if isinstance(existing_row.get("strategy"), dict)
                else existing_row
            )
            patched = build_strategy_patch_from_retention(
                episode_id,
                video_id,
                retention_analysis,
                existing_strategy=existing_dict,
            )
            repo.update_strategy(
                project_id,
                patched,
                rationale=f"Automated {resolved_hours}h retention drop-off feedback from {video_id}",
                evidence_json={
                    "video_id": video_id,
                    "checkpoint_hours": resolved_hours,
                    "hook_30s_retention": retention_analysis.get("hook_30s_retention"),
                    "cliff_count": len(retention_analysis.get("cliff_drops") or []),
                },
                role="orchestrator",
            )
            strategy_updated = True

    return {
        "episode_id": episode_id,
        "video_id": video_id,
        "checkpoint_hours": resolved_hours,
        "checkpoint": checkpoint,
        "retention_analysis": retention_analysis,
        "strategy_updated": strategy_updated,
    }


def sync_all_video_checkpoints(
    *,
    repo: Any,
    outputs_root: Path,
    episode_id: str | None = None,
    checkpoint_hours: int | None = None,
    impressions: int | None = None,
    ctr_pct: float | None = None,
    include_scheduled: bool = True,
    access_token: str | None = None,
    env_path: Path = ENV_PATH,
) -> dict[str, Any]:
    """Scan all uploaded YouTube episodes (or a single episode) and capture Watchdog checkpoints."""
    token = access_token or refresh_access_token(load_env(env_path))
    targets: list[tuple[str, str]] = []
    episodes = [repo.get_episode(episode_id)] if episode_id else repo.list_episodes()
    for ep in episodes:
        if not ep:
            continue
        eid = str(ep["id"])
        pub_file = outputs_root / eid / "youtube_publication.json"
        if not pub_file.is_file():
            continue
        try:
            pub = json.loads(pub_file.read_text(encoding="utf-8"))
        except Exception:
            continue
        vid = str(pub.get("youtube_video_id") or "").strip()
        if not vid:
            continue
        if not include_scheduled and pub.get("publish_at"):
            try:
                pub_dt = datetime.fromisoformat(str(pub["publish_at"]).replace("Z", "+00:00"))
                if pub_dt > datetime.now(timezone.utc):
                    continue
            except ValueError:
                pass
        targets.append((eid, vid))

    results: list[dict[str, Any]] = []
    errors: list[dict[str, str]] = []
    for eid, vid in targets:
        try:
            res = run_watchdog_for_episode(
                repo=repo,
                outputs_root=outputs_root,
                episode_id=eid,
                video_id=vid,
                checkpoint_hours=checkpoint_hours,
                access_token=token,
                impressions=impressions if episode_id else None,
                ctr_pct=ctr_pct if episode_id else None,
            )
            results.append(res)
        except Exception as exc:
            errors.append({"episode_id": eid, "video_id": vid, "error": str(exc)})

    return {
        "scanned_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "checked_count": len(results),
        "error_count": len(errors),
        "results": results,
        "errors": errors,
    }


def fetch_live_benchmark_channels(
    benchmarks: Sequence[Mapping[str, Any]] | None = None,
    *,
    out_path: Path,
    access_token: str | None = None,
    env_path: Path = ENV_PATH,
    opener: Callable[..., Any] = urlopen,
) -> dict[str, Any]:
    """Fetch live subscribers, total views & top recent viral videos for benchmark channels."""
    policy_channels = (
        list(benchmarks)
        if benchmarks is not None
        else list(load_channel_manager_policy().get("benchmark_channels") or [])
    )
    token = access_token or refresh_access_token(load_env(env_path), opener=opener)
    hdr = {"Authorization": f"Bearer {token}"}

    enriched: list[dict[str, Any]] = []
    for entry in policy_channels:
        handle = str(entry.get("handle") or "").strip()
        focus = str(entry.get("focus") or "").strip()
        if not handle:
            continue
        row: dict[str, Any] = {
            "handle": handle,
            "focus": focus,
            "channel_url": f"https://www.youtube.com/{handle}",
            "title": handle,
            "subscribers": 0,
            "total_views": 0,
            "video_count": 0,
            "top_videos": [],
        }
        try:
            items: list[dict[str, Any]] = []
            candidates = [handle] if handle.startswith("@") else [f"@{handle.replace(' ', '')}"]
            for cand in candidates:
                ch_data = _http_json(
                    f"https://www.googleapis.com/youtube/v3/channels?part=snippet,statistics,contentDetails&forHandle={urllib.parse.quote(cand)}",
                    headers=hdr,
                    opener=opener,
                )
                items = ch_data.get("items") or []
                if items:
                    row["channel_url"] = f"https://www.youtube.com/{cand}"
                    break
            if not items:
                srch = _http_json(
                    f"https://www.googleapis.com/youtube/v3/search?part=snippet&type=channel&maxResults=1&q={urllib.parse.quote(handle)}",
                    headers=hdr,
                    opener=opener,
                )
                s_items = srch.get("items") or []
                cid = ((s_items[0].get("id") or {}).get("channelId") if s_items else "") or ""
                if cid:
                    ch_data = _http_json(
                        f"https://www.googleapis.com/youtube/v3/channels?part=snippet,statistics,contentDetails&id={urllib.parse.quote(cid)}",
                        headers=hdr,
                        opener=opener,
                    )
                    items = ch_data.get("items") or []
                    row["channel_url"] = f"https://www.youtube.com/channel/{cid}"
            if items:
                ch = items[0]
                sn = ch.get("snippet") or {}
                st = ch.get("statistics") or {}
                row["channel_id"] = ch.get("id", "")
                row["title"] = str(sn.get("title") or handle)
                row["subscribers"] = int(st.get("subscriberCount") or 0)
                row["total_views"] = int(st.get("viewCount") or 0)
                row["video_count"] = int(st.get("videoCount") or 0)
                uploads_id = ((ch.get("contentDetails") or {}).get("relatedPlaylists") or {}).get("uploads")
                if uploads_id:
                    pl = _http_json(
                        f"https://www.googleapis.com/youtube/v3/playlistItems?part=snippet&playlistId={uploads_id}&maxResults=10",
                        headers=hdr,
                        opener=opener,
                    )
                    vids = [
                        ((it.get("snippet") or {}).get("resourceId") or {}).get("videoId")
                        for it in (pl.get("items") or [])
                    ]
                    vids = [v for v in vids if v]
                    if vids:
                        vdet = _http_json(
                            f"https://www.googleapis.com/youtube/v3/videos?part=snippet,statistics&id={','.join(vids)}",
                            headers=hdr,
                            opener=opener,
                        )
                        parsed_vids = []
                        for vit in vdet.get("items") or []:
                            vsn = vit.get("snippet") or {}
                            vst = vit.get("statistics") or {}
                            thumbs = vsn.get("thumbnails") or {}
                            thumb_url = (
                                (thumbs.get("medium") or thumbs.get("default") or {}).get("url") or ""
                            )
                            parsed_vids.append(
                                {
                                    "video_id": vit.get("id", ""),
                                    "title": str(vsn.get("title") or ""),
                                    "views": int(vst.get("viewCount") or 0),
                                    "published_at": vsn.get("publishedAt"),
                                    "thumbnail_url": thumb_url,
                                    "watch_url": f"https://www.youtube.com/watch?v={vit.get('id', '')}",
                                }
                            )
                        parsed_vids.sort(key=lambda x: x["views"], reverse=True)
                        row["top_videos"] = parsed_vids[:3]
        except Exception as exc:
            row["error"] = str(exc)
        enriched.append(row)

    payload = {
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "channels": enriched,
    }
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8")
    return payload


def format_strategy_memory_for_prompt(repo: Any, project_id: str, *, max_learnings: int = 5) -> str:
    """Format active D-127 retention directives + channel learnings for LLM script prompts."""
    if not repo or not project_id:
        return ""
    lines: list[str] = []
    strategy_row = repo.get_strategy(project_id) if hasattr(repo, "get_strategy") else None
    strategy_dict = (
        strategy_row.get("strategy")
        if isinstance(strategy_row, Mapping) and isinstance(strategy_row.get("strategy"), Mapping)
        else strategy_row
    )
    rf = (strategy_dict or {}).get("retention_feedback") if isinstance(strategy_dict, Mapping) else None
    directives = (rf or {}).get("content_directives") if isinstance(rf, Mapping) else None
    if isinstance(directives, list) and directives:
        lines.append("ACTIVE RETENTION DIRECTIVES (D-127 — apply strictly when writing this episode):")
        for d in directives[:6]:
            if isinstance(d, Mapping) and d.get("instruction"):
                role = str(d.get("target_role") or "narrator").upper()
                prio = str(d.get("priority") or "medium").upper()
                lines.append(f"- [{role} / {prio}] {d['instruction']}")

    learnings = (
        repo.list_channel_learnings(project_id=project_id, limit=max_learnings)
        if hasattr(repo, "list_channel_learnings")
        else []
    )
    if learnings:
        lines.append("CHANNEL MEMORY & PROVEN LEARNINGS:")
        for item in learnings:
            lesson = str(item.get("lesson") or "").strip()
            cat = str(item.get("category") or "general").strip()
            if lesson:
                lines.append(f"- ({cat}) {lesson}")

    return "\n".join(lines).strip()
