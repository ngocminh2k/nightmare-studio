"""Autonomous YouTube SEO, packaging, A/B thumbnail & scheduled publishing engine.

Encapsulates the full post-render YouTube workflow inside ``app/`` so the studio
app (FastAPI + Web UI + job runner) handles it natively without ad-hoc scripts:

1. Empirical SEO evidence harvesting (YouTube Data API v3 competitor videos + US
   YouTube Search Autocomplete ``hl=en&gl=US``) -> ``data/youtube_seo_evidence.json``.
2. Exact ``.srt`` subtitle & ``00:00`` chapter extraction from ``story_alignment.json``.
3. Evidence-backed LLM metadata generation (Title A/B, Description, Chapters,
   14-16 proven tags, Thumbnail A/B hook lines & photorealistic prompts).
4. ``1280x720`` (<2 MB) ``text_left_subject_right`` Thumbnail A/B generation & composition.
5. Resumable YouTube Data API v3 upload with ``private`` + ``publishAt`` daily
   17:00 VN scheduling, local receipt saving, and ``studio.db`` recording.
"""

from __future__ import annotations

import json
import os
import re
import urllib.parse
from collections import Counter
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Callable, Mapping, Sequence
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from scripts.upload_youtube_episode import (
    ENV_PATH,
    build_video_metadata,
    compose_thumbnail_with_hook,
    fetch_occupied_vn_publish_dates,
    load_env,
    next_daily_vn_publish_iso,
    refresh_access_token,
    upload_thumbnail,
    upload_video_resumable,
)

VN_TZ = timezone(timedelta(hours=7))

DEFAULT_COMPETITOR_HANDLES: tuple[str, ...] = (
    "@mrnightmare",
    "@LetsReadPodcast",
    "@LighthouseHorror",
    "@TheDarkSomnium",
)

DEFAULT_AUTOCOMPLETE_SEEDS: tuple[str, ...] = (
    "reddit horror stories",
    "nosleep stories",
    "scary stories from reddit",
    "true scary stories",
    "creepy stories from reddit",
    "horror stories narration",
    "creepypasta narration",
    "disturbing reddit stories",
    "scary stories to fall asleep to",
    "nosleep horror story",
    "mr nightmare scary stories",
)

YOUTUBE_PACKAGE_SCHEMA: dict[str, Any] = {
    "type": "object",
    "properties": {
        "title_a": {"type": "string"},
        "title_b": {"type": "string"},
        "description": {"type": "string"},
        "tags": {"type": "array", "items": {"type": "string"}},
        "thumb_a_hook_lines": {"type": "array", "items": {"type": "string"}},
        "thumb_a_prompt": {"type": "string"},
        "thumb_b_hook_lines": {"type": "array", "items": {"type": "string"}},
        "thumb_b_prompt": {"type": "string"},
    },
    "required": [
        "title_a",
        "title_b",
        "description",
        "tags",
        "thumb_a_hook_lines",
        "thumb_a_prompt",
        "thumb_b_hook_lines",
        "thumb_b_prompt",
    ],
}


def safe_episode_output_dir(outputs_root: Path, episode_id: str) -> Path:
    """Validate ``episode_id`` and return a normalized path strictly under ``outputs_root``."""
    safe_id = str(episode_id or "").strip()
    if not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", safe_id):
        raise ValueError(f"Invalid episode_id: {episode_id!r}")
    root_norm = os.path.normpath(str(outputs_root.resolve()))
    full_norm = os.path.normpath(os.path.join(root_norm, safe_id))
    if not full_norm.startswith(root_norm + os.sep):
        raise ValueError("Episode output path escapes outputs root")
    return Path(full_norm)


def _safe_child_path(base_dir: Path, filename: str) -> Path:
    """Return a normalized child path strictly inside ``base_dir``."""
    root_norm = os.path.normpath(str(base_dir.resolve()))
    full_norm = os.path.normpath(os.path.join(root_norm, filename))
    if not full_norm.startswith(root_norm + os.sep):
        raise ValueError(f"Path escapes base directory: {filename!r}")
    return Path(full_norm)


def resolve_master_video_path(output_dir: Path) -> Path | None:
    """Return the highest-priority rendered master video file for an episode."""
    for name in (
        "final_master_with_voiceover_story.mp4",
        "final_master_with_voiceover.mp4",
        "final_no_voiceover.mp4",
    ):
        candidate = _safe_child_path(output_dir, name)
        if candidate.is_file() and candidate.stat().st_size > 0:
            return candidate
    return None


def _fmt_srt_time(seconds: float) -> str:
    ms_total = max(0, int(round(seconds * 1000)))
    hours, rem = divmod(ms_total, 3_600_000)
    minutes, rem = divmod(rem, 60_000)
    secs, ms = divmod(rem, 1000)
    return f"{hours:02d}:{minutes:02d}:{secs:02d},{ms:03d}"


def _fmt_chapter_time(seconds: float) -> str:
    total = max(0, int(seconds))
    hours, rem = divmod(total, 3600)
    minutes, secs = divmod(rem, 60)
    if hours > 0:
        return f"{hours}:{minutes:02d}:{secs:02d}"
    return f"{minutes:02d}:{secs:02d}"


def _load_alignment_scenes(alignment_path: Path) -> list[dict[str, Any]]:
    if not alignment_path.is_file():
        return []
    raw = json.loads(alignment_path.read_text(encoding="utf-8"))
    if isinstance(raw, dict):
        scenes = raw.get("scenes") or []
    elif isinstance(raw, list):
        scenes = raw
    else:
        scenes = []
    return [dict(item) for item in scenes if isinstance(item, dict)]


def generate_srt_from_alignment(alignment_path: Path, out_srt: Path) -> int:
    """Write sequential ``.srt`` cues from ``story_alignment.json`` or ``timeline.json``."""
    scenes = _load_alignment_scenes(alignment_path)
    lines: list[str] = []
    cue_idx = 0
    for scene in scenes:
        text = str(scene.get("narration") or scene.get("text") or "").strip()
        if not text:
            continue
        start = float(scene.get("start_time", scene.get("start", 0.0)) or 0.0)
        end = float(scene.get("end_time", scene.get("end", start + 3.0)) or (start + 3.0))
        if end <= start:
            end = start + 1.0
        cue_idx += 1
        lines.append(f"{cue_idx}\n{_fmt_srt_time(start)} --> {_fmt_srt_time(end)}\n{text}\n")
    out_srt.parent.mkdir(parents=True, exist_ok=True)
    out_srt.write_text("\n".join(lines), encoding="utf-8")
    return cue_idx


def extract_chapters_from_alignment(
    alignment_path: Path,
    *,
    num_chapters: int = 6,
) -> list[dict[str, Any]]:
    """Sample evenly spaced chapter anchor timestamps starting strictly at ``00:00``."""
    scenes = _load_alignment_scenes(alignment_path)
    if not scenes:
        return [{"timestamp": "00:00", "seconds": 0.0, "excerpt": "Opening"}]
    total = len(scenes)
    count = max(1, min(num_chapters, total))
    anchors: list[dict[str, Any]] = []
    for i in range(count):
        idx = 0 if i == 0 else min(total - 1, int(round(i * total / count)))
        scene = scenes[idx]
        start = 0.0 if i == 0 else float(scene.get("start_time", scene.get("start", 0.0)) or 0.0)
        excerpt = str(scene.get("narration") or scene.get("text") or "").strip()[:140]
        anchors.append(
            {
                "timestamp": "00:00" if i == 0 else _fmt_chapter_time(start),
                "seconds": round(start, 2),
                "excerpt": excerpt,
            }
        )
    return anchors


def _http_json(url: str, *, headers: dict[str, str] | None = None, opener: Callable[..., Any] = urlopen) -> Any:
    req = Request(url, headers=headers or {})
    with opener(req, timeout=20) as resp:
        return json.loads(resp.read().decode("utf-8"))


def harvest_youtube_seo_evidence(
    *,
    access_token: str | None = None,
    out_path: Path,
    handles: Sequence[str] = DEFAULT_COMPETITOR_HANDLES,
    autocomplete_seeds: Sequence[str] = DEFAULT_AUTOCOMPLETE_SEEDS,
    env_path: Path = ENV_PATH,
    opener: Callable[..., Any] = urlopen,
) -> dict[str, Any]:
    """Harvest empirical competitor YouTube tags/views and US search autocomplete."""
    token = access_token or refresh_access_token(load_env(env_path), opener=opener)
    auth = {"Authorization": f"Bearer {token}"}

    video_ids: list[str] = []
    seen_ids: set[str] = set()
    for handle in handles:
        try:
            q_handle = urllib.parse.quote(handle)
            ch = _http_json(
                f"https://www.googleapis.com/youtube/v3/channels?part=contentDetails&forHandle={q_handle}",
                headers=auth,
                opener=opener,
            )
            items = ch.get("items") or []
            if not items:
                continue
            uploads = items[0]["contentDetails"]["relatedPlaylists"]["uploads"]
            pl = _http_json(
                f"https://www.googleapis.com/youtube/v3/playlistItems?part=snippet&playlistId={uploads}&maxResults=12",
                headers=auth,
                opener=opener,
            )
            for entry in pl.get("items") or []:
                vid = ((entry.get("snippet") or {}).get("resourceId") or {}).get("videoId")
                if vid and vid not in seen_ids:
                    seen_ids.add(vid)
                    video_ids.append(vid)
        except Exception:
            continue

    try:
        srch = _http_json(
            "https://www.googleapis.com/youtube/v3/search?part=id&type=video&order=viewCount"
            "&maxResults=15&q=" + urllib.parse.quote("r/nosleep reddit horror story narration"),
            headers=auth,
            opener=opener,
        )
        for entry in srch.get("items") or []:
            vid = (entry.get("id") or {}).get("videoId")
            if vid and vid not in seen_ids:
                seen_ids.add(vid)
                video_ids.append(vid)
    except Exception:
        pass

    videos: list[dict[str, Any]] = []
    tag_counter: Counter[str] = Counter()
    for start in range(0, len(video_ids), 45):
        batch = ",".join(video_ids[start : start + 45])
        if not batch:
            continue
        try:
            det = _http_json(
                f"https://www.googleapis.com/youtube/v3/videos?part=snippet,statistics&id={batch}",
                headers=auth,
                opener=opener,
            )
            for item in det.get("items") or []:
                sn = item.get("snippet") or {}
                st = item.get("statistics") or {}
                views = int(st.get("viewCount") or 0)
                tags = [str(t).strip() for t in (sn.get("tags") or []) if str(t).strip()]
                for t in tags:
                    tag_counter[t.lower()] += 1
                videos.append(
                    {
                        "video_id": item.get("id"),
                        "channel": sn.get("channelTitle", ""),
                        "title": sn.get("title", ""),
                        "views": views,
                        "tags": tags,
                    }
                )
        except Exception:
            continue

    videos.sort(key=lambda row: row["views"], reverse=True)

    autocomplete: dict[str, list[str]] = {}
    for seed in autocomplete_seeds:
        try:
            url = (
                "https://suggestqueries.google.com/complete/search?client=firefox&ds=yt&hl=en&gl=US&q="
                + urllib.parse.quote(seed)
            )
            raw = _http_json(url, opener=opener)
            suggestions = [str(s).strip() for s in (raw[1] if isinstance(raw, list) and len(raw) > 1 else []) if s]
            autocomplete[seed] = suggestions[:10]
        except Exception:
            autocomplete[seed] = []

    evidence = {
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "videos_analyzed": len(videos),
        "total_views_analyzed": sum(v["views"] for v in videos),
        "top_tags": [{"tag": tag, "count": count} for tag, count in tag_counter.most_common(45)],
        "autocomplete": autocomplete,
        "top_videos": videos[:25],
    }
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(evidence, indent=2, ensure_ascii=False), encoding="utf-8")
    return evidence


def _clamp_hook_lines(raw_lines: Sequence[str], fallback: tuple[str, str]) -> list[str]:
    cleaned = [re.sub(r"\s+", " ", str(x).strip()).upper() for x in raw_lines if str(x).strip()]
    if len(cleaned) >= 2:
        return [cleaned[0][:18], cleaned[1][:18]]
    if len(cleaned) == 1:
        words = cleaned[0].split()
        if len(words) >= 2:
            mid = max(1, len(words) // 2)
            return [" ".join(words[:mid])[:18], " ".join(words[mid:])[:18]]
        return [cleaned[0][:18], fallback[1]]
    return [fallback[0], fallback[1]]


def summarize_seo_evidence_meta(evidence: Mapping[str, Any]) -> dict[str, Any]:
    """Return normalized SEO evidence counters across current and legacy JSON layouts."""
    top_tags = evidence.get("top_tags") or evidence.get("top_benchmark_tags") or []
    videos_count = int(evidence.get("videos_analyzed") or 0)
    if not videos_count:
        raw_channels = evidence.get("channels")
        ch_iter = raw_channels.values() if isinstance(raw_channels, Mapping) else (raw_channels or [])
        ch_videos = sum(
            len((ch or {}).get("top_videos") or (ch or {}).get("videos") or [])
            for ch in ch_iter
            if isinstance(ch, Mapping)
        )
        videos_count = ch_videos + len(evidence.get("top_search_videos_with_tags") or [])
    return {
        "available": bool(videos_count or top_tags),
        "generated_at": evidence.get("generated_at"),
        "videos_analyzed": videos_count,
        "top_tags_count": len(top_tags),
    }


def _summarize_seo_evidence(evidence: Mapping[str, Any]) -> str:
    raw_tags = evidence.get("top_tags") or evidence.get("top_benchmark_tags") or []
    top_tags = []
    for row in raw_tags[:25]:
        if isinstance(row, Mapping) and row.get("tag"):
            top_tags.append(f"{row['tag']} ({row.get('count', 1)}x)")
        elif isinstance(row, (list, tuple)) and len(row) >= 2:
            top_tags.append(f"{row[0]} ({row[1]}x)")
    ac_src = (
        evidence.get("autocomplete")
        or evidence.get("youtube_autocomplete_us")
        or evidence.get("youtube_autocomplete")
        or {}
    )
    ac_lines = []
    for seed, items in ac_src.items():
        if items:
            ac_lines.append(f"- {seed}: {', '.join(str(x) for x in items[:6])}")
    raw_vids = evidence.get("top_videos") or evidence.get("top_search_videos_with_tags") or []
    top_titles = [
        f"- {v.get('title')} ({int(v.get('views') or 0):,} views)" for v in raw_vids[:10] if isinstance(v, Mapping)
    ]
    meta = summarize_seo_evidence_meta(evidence)
    return (
        f"EMPIRICAL SEO EVIDENCE ({meta['videos_analyzed']} competitor videos analyzed):\n"
        f"PROVEN HIGH-FREQUENCY TAGS: {', '.join(top_tags)}\n"
        "US YOUTUBE AUTOCOMPLETE QUERIES:\n" + "\n".join(ac_lines[:8]) + "\n"
        "TOP VIRAL COMPETITOR TITLES:\n" + "\n".join(top_titles)
    )


def _default_bridge(episode_id: str, repository: Any | None = None) -> Any:
    from .mode_c import GeminiBridge
    from .platform.adapters.gemini import build_gemini_adapter

    return GeminiBridge(
        adapter=build_gemini_adapter(),
        repository=repository,
        episode_id=episode_id,
    )


def build_episode_youtube_package(
    episode: Mapping[str, Any],
    output_dir: Path,
    *,
    evidence_path: Path,
    schedule_utc: str = "",
    bridge: Any | None = None,
) -> dict[str, Any]:
    """Generate evidence-backed YouTube metadata, chapters & A/B thumbnail specs via LLM."""
    evidence = (
        json.loads(evidence_path.read_text(encoding="utf-8"))
        if evidence_path.is_file()
        else {"videos_analyzed": 0, "top_tags": [], "autocomplete": {}, "top_videos": []}
    )
    alignment_path = _safe_child_path(output_dir, "story_alignment.json")
    if not alignment_path.is_file():
        alignment_path = _safe_child_path(output_dir, "timeline.json")
    chapters = extract_chapters_from_alignment(alignment_path, num_chapters=6)
    chapter_guide = "\n".join(f"{c['timestamp']} — {c['excerpt']}" for c in chapters)
    script_excerpt = str(episode.get("script_final") or episode.get("script_draft") or "")[:3600]

    system_instruction = (
        "You are the Channel Manager & YouTube Horror SEO Strategist for 'Mr. Kane's Horror Stories'. "
        "Every tag and title pattern MUST be grounded strictly in the provided empirical SEO evidence. "
        "Thumbnails MUST follow the viral Left-Text -> Right-Subject layout (pitch-black empty left 50% "
        "for text overlay, photorealistic dread or night CCTV subject on right 45%, zero text inside image)."
    )
    user_prompt = (
        f"EPISODE ORIGINAL TITLE: {episode.get('title', '')}\n"
        f"SOURCE URL: {episode.get('source_url', '')}\n\n"
        f"{_summarize_seo_evidence(evidence)}\n\n"
        f"EXACT CHAPTER TIMESTAMPS (preserve timestamps verbatim, write atmospheric 2-5 word titles):\n"
        f"{chapter_guide}\n\n"
        f"SCRIPT EXCERPT:\n{script_excerpt}\n\n"
        "Return strict JSON with:\n"
        "- title_a: <=72 chars curiosity-gap title ending with '| Reddit Horror Story'\n"
        "- title_b: alternative A/B title ending with '| Scary Story'\n"
        "- description: 2 atmospheric hook sentences + 'Chapters:' block using the exact timestamps above "
        "+ short channel CTA for Mr. Kane's Horror Stories + 3 hashtags (#RedditHorror #NoSleep #ScaryStories)\n"
        "- tags: 14 to 16 tags selected ONLY from the empirical evidence above (plus at most 2 exact story terms)\n"
        "- thumb_a_hook_lines: array of EXACTLY 2 short punchy ALL-CAPS lines (2-3 words each, <=16 chars/line)\n"
        "- thumb_a_prompt: 16:9 photorealistic 35mm dread scene on right half, pure pitch-black left 50%, NO text\n"
        "- thumb_b_hook_lines: alternative 2 short punchy ALL-CAPS lines (<=16 chars/line)\n"
        "- thumb_b_prompt: 16:9 analog night CCTV / found-footage horror still on right half, pure pitch-black left 50%, NO text"
    )

    llm_bridge = bridge or _default_bridge(str(episode.get("id") or "episode"))
    raw = llm_bridge.generate_json(
        step="youtube_package",
        system_instruction=system_instruction,
        user_prompt=user_prompt,
        schema=YOUTUBE_PACKAGE_SCHEMA,
    )

    schedule_vn = ""
    if schedule_utc:
        dt_vn = datetime.fromisoformat(schedule_utc.replace("Z", "+00:00")).astimezone(VN_TZ)
        schedule_vn = dt_vn.strftime("%Y-%m-%d %H:%M VN")

    pkg = {
        "episode_id": str(episode.get("id") or ""),
        "original_title": str(episode.get("title") or ""),
        "source_url": str(episode.get("source_url") or ""),
        "schedule_utc": schedule_utc,
        "schedule_vn": schedule_vn,
        "title_a": str(raw.get("title_a") or episode.get("title") or "").strip()[:100],
        "title_b": str(raw.get("title_b") or episode.get("title") or "").strip()[:100],
        "description": str(raw.get("description") or "").strip()[:5000],
        "tags": [str(t).strip() for t in (raw.get("tags") or []) if str(t).strip()][:18],
        "thumb_a_hook_lines": _clamp_hook_lines(raw.get("thumb_a_hook_lines") or [], ("DO NOT", "LOOK BACK")),
        "thumb_a_prompt": str(raw.get("thumb_a_prompt") or "").strip(),
        "thumb_b_hook_lines": _clamp_hook_lines(raw.get("thumb_b_hook_lines") or [], ("NO ONE", "WAS THERE")),
        "thumb_b_prompt": str(raw.get("thumb_b_prompt") or "").strip(),
        "seo_evidence_generated_at": str(evidence.get("generated_at") or ""),
    }
    output_dir.mkdir(parents=True, exist_ok=True)
    _safe_child_path(output_dir, "youtube_package.json").write_text(
        json.dumps(pkg, indent=2, ensure_ascii=False), encoding="utf-8"
    )
    _safe_child_path(output_dir, "youtube_description.txt").write_text(pkg["description"], encoding="utf-8")
    return pkg


def generate_episode_thumbnails(
    output_dir: Path,
    *,
    pkg: Mapping[str, Any],
    image_generator: Callable[[str, Path], Path] | None = None,
    bridge: Any | None = None,
    overwrite: bool = False,
) -> dict[str, Path]:
    """Generate/compose 1280x720 (<2 MB) ``thumbnail_a.jpg`` & ``thumbnail_b.jpg``."""
    output_dir.mkdir(parents=True, exist_ok=True)
    gen = image_generator
    if gen is None:
        img_bridge = bridge or _default_bridge(str(pkg.get("episode_id") or "thumb"))

        def _gemini_gen(prompt: str, dest: Path) -> Path:
            img_bytes = img_bridge.generate_image(
                step="youtube_thumbnail",
                prompt=prompt,
                aspect_ratio="16:9",
                image_size="2K",
                background="opaque",
            )
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(img_bytes)
            return dest

        gen = _gemini_gen

    outputs: dict[str, Path] = {}
    for variant, prompt_key, hook_key in (
        ("a", "thumb_a_prompt", "thumb_a_hook_lines"),
        ("b", "thumb_b_prompt", "thumb_b_hook_lines"),
    ):
        final_jpg = _safe_child_path(output_dir, f"thumbnail_{variant}.jpg")
        raw_path = _safe_child_path(output_dir, f"thumbnail_{variant}_raw.png")
        if not final_jpg.is_file() or overwrite:
            if not raw_path.is_file() or overwrite:
                prompt = str(pkg.get(prompt_key) or "").strip()
                if not prompt:
                    raise ValueError(f"Missing {prompt_key} in youtube_package.json")
                raw_path = gen(prompt, raw_path)
            hook_lines = [str(line) for line in (pkg.get(hook_key) or []) if str(line).strip()]
            compose_thumbnail_with_hook(raw_path, final_jpg, hook_lines)
        outputs[f"thumbnail_{variant}"] = final_jpg
    return outputs


def prepare_episode_youtube_package(
    episode: Mapping[str, Any],
    output_dir: Path,
    *,
    repository: Any | None = None,
    evidence_path: Path | None = None,
    schedule_vn_hour: int = 17,
    refresh_seo: bool = False,
    overwrite_thumbnails: bool = False,
    bridge: Any | None = None,
    image_generator: Callable[[str, Path], Path] | None = None,
) -> dict[str, Any]:
    """One-call pipeline: SEO evidence -> SRT -> LLM metadata -> Thumbnail A/B -> DB save."""
    safe_dir = Path(os.path.normpath(str(output_dir.resolve())))
    data_root = safe_dir.parent.parent
    ev_path = evidence_path or (data_root / "youtube_seo_evidence.json")
    if refresh_seo or not ev_path.is_file():
        harvest_youtube_seo_evidence(out_path=ev_path)

    alignment_path = _safe_child_path(safe_dir, "story_alignment.json")
    if not alignment_path.is_file():
        alignment_path = _safe_child_path(safe_dir, "timeline.json")
    srt_path = _safe_child_path(safe_dir, "subtitles.srt")
    srt_cues = generate_srt_from_alignment(alignment_path, srt_path) if alignment_path.is_file() else 0

    schedule_utc = ""
    try:
        tok = refresh_access_token(load_env(ENV_PATH))
        occupied = fetch_occupied_vn_publish_dates(tok)
        schedule_utc = next_daily_vn_publish_iso(hour_vn=schedule_vn_hour, occupied_dates=occupied)
    except Exception:
        schedule_utc = next_daily_vn_publish_iso(hour_vn=schedule_vn_hour)

    pkg = build_episode_youtube_package(
        episode,
        safe_dir,
        evidence_path=ev_path,
        schedule_utc=schedule_utc,
        bridge=bridge,
    )
    thumbs = generate_episode_thumbnails(
        safe_dir,
        pkg=pkg,
        image_generator=image_generator,
        bridge=bridge,
        overwrite=overwrite_thumbnails,
    )

    if repository is not None and hasattr(repository, "save_episode_package"):
        repository.save_episode_package(
            str(episode["id"]),
            title=pkg["title_a"],
            description=pkg["description"],
            tags=pkg["tags"],
            srt_text=srt_path.read_text(encoding="utf-8") if srt_path.is_file() else "",
            thumbnail_a_path=str(thumbs["thumbnail_a"]),
            thumbnail_b_path=str(thumbs["thumbnail_b"]),
            scheduled_for=schedule_utc,
            publish_status="ready",
        )

    return {
        "package": pkg,
        "srt_cues": srt_cues,
        "thumbnail_a": str(thumbs["thumbnail_a"]),
        "thumbnail_b": str(thumbs["thumbnail_b"]),
    }


def publish_episode_to_youtube(
    *,
    episode_id: str,
    output_dir: Path,
    repository: Any | None = None,
    thumbnail_variant: str = "a",
    title_variant: str = "a",
    privacy: str = "private",
    publish_at: str | None = None,
    schedule_vn_hour: int | None = 17,
    access_token: str | None = None,
    env_path: Path = ENV_PATH,
    upload_video_fn: Callable[..., str] = upload_video_resumable,
    upload_thumb_fn: Callable[..., dict[str, Any]] = upload_thumbnail,
) -> dict[str, Any]:
    """Upload master video + chosen A/B thumbnail + schedule to YouTube and record receipt."""
    safe_dir = Path(os.path.normpath(str(output_dir.resolve())))
    video_path = resolve_master_video_path(safe_dir)
    if video_path is None:
        raise FileNotFoundError(f"No rendered master video found in {safe_dir}")

    pkg_file = _safe_child_path(safe_dir, "youtube_package.json")
    pkg = json.loads(pkg_file.read_text(encoding="utf-8")) if pkg_file.is_file() else {}
    desc_file = _safe_child_path(safe_dir, "youtube_description.txt")
    description = desc_file.read_text(encoding="utf-8") if desc_file.is_file() else str(pkg.get("description") or "")

    t_var = "b" if str(title_variant).lower() == "b" else "a"
    th_var = "b" if str(thumbnail_variant).lower() == "b" else "a"
    title = str(pkg.get(f"title_{t_var}") or pkg.get("title_a") or pkg.get("original_title") or episode_id).strip()
    tags = [str(t).strip() for t in (pkg.get("tags") or []) if str(t).strip()]
    thumb_path = _safe_child_path(safe_dir, f"thumbnail_{th_var}.jpg")
    if not thumb_path.is_file():
        thumb_path = _safe_child_path(safe_dir, "thumbnail_a.jpg")

    token = access_token or refresh_access_token(load_env(env_path))
    resolved_publish_at = (publish_at or "").strip() or None
    if not resolved_publish_at and privacy != "unlisted" and schedule_vn_hour is not None:
        occupied = fetch_occupied_vn_publish_dates(token)
        resolved_publish_at = next_daily_vn_publish_iso(hour_vn=schedule_vn_hour, occupied_dates=occupied)

    metadata = build_video_metadata(
        title=title,
        description=description,
        tags=tags,
        privacy_status=privacy,
        publish_at=resolved_publish_at,
    )
    video_id = upload_video_fn(video_path, metadata, token)
    watch_url = f"https://www.youtube.com/watch?v={video_id}"
    studio_url = f"https://studio.youtube.com/video/{video_id}/edit"

    thumb_ok = False
    if thumb_path.is_file():
        try:
            upload_thumb_fn(video_id, thumb_path, token)
            thumb_ok = True
        except HTTPError:
            thumb_ok = False

    receipt = {
        "episode_id": episode_id,
        "youtube_video_id": video_id,
        "watch_url": watch_url,
        "studio_url": studio_url,
        "privacy": metadata["status"]["privacyStatus"],
        "publish_at": resolved_publish_at,
        "title": metadata["snippet"]["title"],
        "title_variant": t_var,
        "thumbnail_variant": th_var,
        "tags_count": len(metadata["snippet"]["tags"]),
        "thumbnail_uploaded": thumb_ok,
        "captions_uploaded": False,
        "video_file": video_path.name,
    }
    _safe_child_path(safe_dir, "youtube_publication.json").write_text(json.dumps(receipt, indent=2), encoding="utf-8")

    if repository is not None and hasattr(repository, "record_publication"):
        repository.record_publication(
            episode_id=episode_id,
            platform="youtube",
            platform_video_id=video_id,
            url=watch_url,
            status="scheduled" if resolved_publish_at else metadata["status"]["privacyStatus"],
            publish_at=resolved_publish_at,
            studio_url=studio_url,
            metadata=receipt,
        )
    return receipt
