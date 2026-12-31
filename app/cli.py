"""CLI entry point for producing an episode from automatic source discovery."""
# -*- coding: utf-8 -*-

from __future__ import annotations

import argparse
import json
import os
import time
import uuid
from pathlib import Path
from typing import Any

from .audio import AudioSettings, configured_audio_provider
from .discovery import RedditSourceProvider
from .jobs import JobRunner
from .media import CanvasCDPSettings, configured_media_provider
from .nanobanana_prompt_rules import _detect_beat, _BEAT_LIGHTING
from .platform.scheduler import Scheduler
from .production import EpisodeProductionService
from .providers import ProviderSettings, configured_llm_provider
from .repository import StudioRepository

# A story scraped once into the local data folder is used before any network
# discovery. Module level so tests can point it away from the developer's file.
LOCAL_STORY_FILE = Path(__file__).resolve().parents[1] / "data" / "scraped_reddit_story.json"


def _make_repository() -> StudioRepository:
    database_path = Path(os.environ.get("NIGHTMARE_STUDIO_DB", Path(__file__).parents[1] / "data" / "studio.db"))
    return StudioRepository(database_path)


def _make_runner(repository: StudioRepository) -> JobRunner:
    return JobRunner(
        repository,
        llm_provider=configured_llm_provider(ProviderSettings.from_environment()),
        media_provider=configured_media_provider(CanvasCDPSettings.from_environment()),
        audio_provider=configured_audio_provider(AudioSettings.from_environment()),
    )


def _resolve_project(repository: StudioRepository, project_id: str | None, project_name: str) -> dict[str, object]:
    if project_id:
        project = repository.get_project(project_id)
        if not project:
            raise ValueError("Project does not exist")
        return project
    project = repository.find_project_by_name(project_name)
    return project or repository.create_project(project_name, "Automated horror production channel")


def _discover_source(repository: StudioRepository):
    """Return a SourceStory using local queued story, Firecrawl, Reddit, or ego-browser."""
    existing = repository.source_urls()
    local_story_file = LOCAL_STORY_FILE
    if local_story_file.is_file():
        try:
            data = json.loads(local_story_file.read_text(encoding="utf-8"))
            url = data.get("url", "").strip()
            if url and url not in existing and data.get("text"):
                from .discovery import SourceStory

                return SourceStory(title=data.get("title", "Untitled").strip(), url=url, text=data["text"].strip())
        except Exception:
            pass
    try:
        from .firecrawl_discovery import FirecrawlSourceProvider

        if FirecrawlSourceProvider.available():
            return FirecrawlSourceProvider().discover(existing)
    except Exception:
        pass
    try:
        return RedditSourceProvider().discover(existing)
    except Exception:
        from .ego_browser_discovery import EgoBrowserSourceProvider

        return EgoBrowserSourceProvider().discover(existing)


def cmd_produce(args: argparse.Namespace, repository: StudioRepository) -> dict:
    runner = _make_runner(repository)
    service = EpisodeProductionService(repository, runner)
    if args.rebuild_package:
        if not args.episode_id:
            raise SystemExit("--rebuild-package requires --episode-id")
        episode = service.rebuild_package(args.episode_id)
    elif args.episode_id:
        episode = service.resume(args.episode_id, approve_all=args.approve_all)
    else:
        project = _resolve_project(repository, args.project_id, args.project_name)
        source = _discover_source(repository)
        episode = service.produce(project["id"], source, approve_all=args.approve_all)
    return {
        "id": episode["id"],
        "title": episode["title"],
        "status": episode["status"],
        "output_path": episode["output_path"],
    }


def cmd_queue(args: argparse.Namespace, repository: StudioRepository) -> dict:
    """Scrape a specific URL and queue it as a SourceStory for the next produce run."""
    url = args.url
    existing = repository.source_urls()
    if url in existing:
        return {"queued": False, "reason": "already_known", "url": url}

    # Try Firecrawl first, fallback to CamoufoxRedditSourceProvider
    story = None
    try:
        from .firecrawl_discovery import FirecrawlSourceProvider, _scrape_post

        if FirecrawlSourceProvider.available():
            from .discovery import SourceStory

            md = _scrape_post(url)
            if md and len(md) > 200:
                lines = [ln for ln in md.splitlines() if not ln.startswith("http") and len(ln) > 20]
                text = "\n".join(lines[:200]).strip()
                title_line = next((ln for ln in md.splitlines() if ln.startswith("# ")), "")
                title = title_line.lstrip("# ").strip() or url
                story = SourceStory(title=title, url=url, text=text)
    except Exception:
        pass

    if story is None:
        try:
            from .discovery import CamoufoxRedditSourceProvider

            story = CamoufoxRedditSourceProvider().scrape_post(url)
        except Exception as exc:
            return {"queued": False, "reason": str(exc), "url": url}

    project = _resolve_project(
        repository, getattr(args, "project_id", None), getattr(args, "project_name", "Night Shift")
    )
    # Store the story as a queued episode stub
    episode = repository.create_episode(
        project_id=project["id"],
        title=story.title,
        source_url=story.url,
        source_text=story.text,
    )
    return {"queued": True, "episode_id": episode["id"], "title": story.title, "url": url}


def cmd_status(args: argparse.Namespace, repository: StudioRepository) -> list:
    limit = args.limit
    episodes = repository.list_episodes()
    rows = episodes[:limit] if limit else episodes
    return [
        {
            "id": ep["id"],
            "title": ep["title"],
            "status": ep["status"],
            "updated_at": ep.get("updated_at"),
            "output_path": ep.get("output_path"),
        }
        for ep in rows
    ]


def rate_episode_blind(episode_id: str, repository: StudioRepository) -> dict:
    episode = repository.get_episode(episode_id)
    if not episode:
        raise ValueError(f"Episode not found: {episode_id}")

    scenes = episode.get("storyboard") or []
    scene_reviews = []
    for i, scene in enumerate(scenes):
        narration = scene.get("narration") or scene.get("narration_text") or ""
        story_beat = scene.get("story_beat") or scene.get("beat") or ""
        visual = scene.get("visual_description") or scene.get("image_prompt") or ""

        beat = _detect_beat(f"{story_beat} {narration}", visual)
        lighting, palette = _BEAT_LIGHTING.get(beat, _BEAT_LIGHTING["default"])

        # Image prompt: prefer explicit field, else compose from visual
        image_prompt = scene.get("image_prompt") or visual or ""

        scene_reviews.append(
            {
                "scene_index": i,
                "scene_id": scene.get("id") or scene.get("scene_id"),
                "narration": narration,
                "story_beat": story_beat,
                "detected_beat": beat,
                "lighting": lighting,
                "palette": palette,
                "image_prompt": image_prompt,
            }
        )

    return {
        "episode_id": episode_id,
        "title": episode.get("title"),
        "status": episode.get("status"),
        "scenes": scene_reviews,
    }


def cmd_rate(args: argparse.Namespace, repository: StudioRepository) -> dict:
    return rate_episode_blind(args.episode_id, repository)


def cmd_find(args: argparse.Namespace, repository: StudioRepository) -> dict:
    story = _discover_source(repository)
    return {"title": story.title, "url": story.url, "text_preview": story.text[:300]}


def cmd_sf_status(args: argparse.Namespace, repository: StudioRepository) -> dict:
    """Show starting-frame status for an episode."""
    episode_id = args.episode_id
    if not episode_id:
        raise ValueError("--episode-id is required for sf-status")

    # Check starting_frames table
    _conn_mgr = repository._connection()
    conn = _conn_mgr.__enter__()
    episode = repository.get_episode(episode_id)
    if not episode:
        _conn_mgr.__exit__(None, None, None)
        raise ValueError(f"Episode not found: {episode_id}")

    # Get all starting frames for this episode
    rows = conn.execute(
        "SELECT scene_number, status, path, prompt, provider, model, regeneration_count, approved_at "
        "FROM starting_frames WHERE episode_id = ? ORDER BY scene_number",
        (episode_id,),
    ).fetchall()

    # Get episode scene count from storyboard
    storyboard = episode.get("storyboard") or []
    total_scenes = len(storyboard)

    # Build a map of scene numbers to status
    frame_status: dict[int, dict[str, Any]] = {}
    for row in rows:
        frame_status[row[0]] = {
            "status": row[1],
            "path": row[2],
            "prompt": row[3],
            "provider": row[4],
            "model": row[5],
            "regeneration_count": row[6] or 0,
            "approved_at": row[7],
        }

    # Fill in missing scenes
    for num in range(1, total_scenes + 1):
        if num not in frame_status:
            frame_status[num] = {
                "status": "never_generated",
                "path": "",
                "prompt": "",
                "provider": "",
                "model": "",
                "regeneration_count": 0,
                "approved_at": None,
            }

    # Summary counts
    approved = sum(1 for s in frame_status.values() if s["status"] == "approved")
    generated = sum(1 for s in frame_status.values() if s["status"] == "generated")
    failed = sum(1 for s in frame_status.values() if s["status"] in ("failed", "regenerated"))
    never = sum(1 for s in frame_status.values() if s["status"] == "never_generated")
    _conn_mgr.__exit__(None, None, None)

    # Generate contact sheet HTML
    output_dir = Path(repository.database_path.parent) / "outputs" / episode_id / "starting_frames"
    html_path = output_dir / "contact_sheet.html"

    html_rows = ""
    for num in sorted(frame_status.keys()):
        sf = frame_status[num]
        status = sf["status"]
        # Determine image path for display
        img_path = sf["path"] if sf["path"] and Path(sf["path"]).is_file() else ""
        img_markup = (
            f'<img src="{img_path}" alt="Scene {num}" style="max-width:200px;max-height:300px;">'
            if img_path
            else "<div>No image</div>"
        )
        html_rows += f"""
        <tr>
            <td>{num}</td>
            <td>{status}</td>
            <td>{sf["provider"]} / {sf["model"]}</td>
            <td>{sf["regeneration_count"]}</td>
            <td>{img_markup}</td>
        </tr>"""

    contact_sheet = (
        "<!doctype html><html><head><meta charset='utf-8'>"
        "<style>body{font:14px system-ui;background:#121416;color:#f4eee3;padding:2rem}"
        "table{border-collapse:collapse;width:100%}"
        "th,td{border:1px solid #384045;padding:.5rem;text-align:left;vertical-align:top}"
        "th{color:#d8ab63}</style>"
        "<title>Starting Frame Contact Sheet</title>"
        f"<h1>Starting Frame Contact Sheet — {episode.get('title')}</h1>"
        f"<p>Total scenes: {total_scenes} | Approved: {approved} | Generated: {generated} | Failed: {failed} | Never: {never}</p>"
        "<table><thead><tr>"
        "<th>#</th><th>Status</th><th>Provider/Model</th><th>Regenerations</th><th>Image</th>"
        "</tr></thead><tbody>"
        f"{html_rows}</tbody></table>"
        "</body></html>"
    )
    output_dir.mkdir(parents=True, exist_ok=True)
    html_path.write_text(contact_sheet, encoding="utf-8")

    return {
        "episode_id": episode_id,
        "title": episode.get("title"),
        "total_scenes": total_scenes,
        "approved": approved,
        "generated": generated,
        "failed": failed,
        "never_generated": never,
        "contact_sheet": str(html_path),
        "frame_status": {str(k): v for k, v in sorted(frame_status.items())},
    }


def cmd_sf_approve(args: argparse.Namespace, repository: StudioRepository) -> dict:
    """Approve a starting frame for a scene."""
    episode_id = args.episode_id
    scene_number = args.scene_number

    if not episode_id or not scene_number:
        raise ValueError("--episode-id and --scene-number are required for sf-approve")

    _conn_mgr = repository._connection()
    conn = _conn_mgr.__enter__()
    # Update the starting frame status to approved
    conn.execute(
        "UPDATE starting_frames SET status = 'approved', approved_at = datetime('now') WHERE episode_id = ? AND scene_number = ?",
        (episode_id, scene_number),
    )
    # Also update the episode activity
    conn.execute(
        "INSERT INTO episode_events (id, episode_id, level, message, created_at) VALUES (?, ?, 'workflow', ?, datetime('now'))",
        (str(uuid.uuid4()), episode_id, f"Starting frame {scene_number} approved"),
    )
    _conn_mgr.__exit__(None, None, None)

    return {
        "episode_id": episode_id,
        "scene_number": scene_number,
        "status": "approved",
    }


def cmd_sf_reject(args: argparse.Namespace, repository: StudioRepository) -> dict:
    """Reject a starting frame and mark for regeneration."""
    episode_id = args.episode_id
    scene_number = args.scene_number

    if not episode_id or not scene_number:
        raise ValueError("--episode-id and --scene-number are required for sf-reject")

    _conn_mgr = repository._connection()
    conn = _conn_mgr.__enter__()
    # Increment regeneration count and set status to regenerated
    conn.execute(
        "UPDATE starting_frames SET status = 'regenerated', regeneration_count = regeneration_count + 1, updated_at = datetime('now') WHERE episode_id = ? AND scene_number = ?",
        (episode_id, scene_number),
    )
    conn.execute(
        "INSERT INTO episode_events (id, episode_id, level, message, created_at) VALUES (?, ?, 'workflow', ?, datetime('now'))",
        (str(uuid.uuid4()), episode_id, f"Starting frame {scene_number} rejected, marked for regeneration"),
    )
    regen_count = conn.execute(
        "SELECT regeneration_count FROM starting_frames WHERE episode_id = ? AND scene_number = ?",
        (episode_id, scene_number),
    ).fetchone()[0]
    _conn_mgr.__exit__(None, None, None)

    return {
        "episode_id": episode_id,
        "scene_number": scene_number,
        "status": "regenerated",
        "regeneration_count": regen_count,
    }


def _evidence_path(name: str) -> Path:
    """Where a verification run stores its evidence."""
    evidence_dir = Path(__file__).resolve().parents[1] / "docs" / "testing"
    evidence_dir.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    return evidence_dir / f"{name}-{stamp}.json"


def _write_evidence(path: Path, payload: dict) -> str:
    """Write the evidence file and return its path."""
    path.write_text(json.dumps(payload, indent=2, ensure_ascii=False, default=str), encoding="utf-8")
    return str(path)


def cmd_providers_verify(args: argparse.Namespace, repository: StudioRepository) -> dict:
    """Run one real request against a declared provider and record the evidence.

    The evidence answers "is this provider really wired up?" with a measured
    fact (endpoint, elapsed time, size, result) instead of a promise (D-101).

    Two modes:
      * ``--health`` probes the provider's declared ``health.path`` — no media is
        generated, so it costs nothing and it works for a provider that serves
        several operations (a provider may declare one path per operation, so
        there is no single "the" endpoint to call).
      * the default fetches actual media through the adapter, which is the
        stronger proof but costs a generation.
    """
    from app.platform.registry import ProviderRegistry

    registry = ProviderRegistry()
    provider_id = args.provider_id
    spec = registry.provider(provider_id)
    adapter = registry.adapter(provider_id)

    started = time.monotonic()
    result: dict = {
        "provider_id": provider_id,
        "kind": spec.kind,
        "capabilities": list(spec.capabilities),
        "endpoint": getattr(adapter, "endpoint", ""),
    }
    out_path = Path(args.out) if getattr(args, "out", None) else None
    try:
        if getattr(args, "health", False):
            result.update(_probe_provider_health(spec))
        elif spec.kind == "command":
            target = out_path or Path("data/provider-verify") / f"{provider_id}.out"
            target.parent.mkdir(parents=True, exist_ok=True)
            context = {
                "text": args.text,
                "voice": args.voice,
                "out": str(target),
                "model": "",
                "format": "",
                "speed": 1.0,
            }
            adapter.fetch_to_file(context, target)
            result["size_bytes"] = target.stat().st_size
            result["output"] = str(target)
        else:
            target = out_path or Path("data/provider-verify") / f"{provider_id}.bin"
            context = {
                "text": args.text,
                "voice": args.voice,
                "model": args.voice,
                "format": "mp3",
                "speed": 1.0,
                "out": str(target),
            }
            adapter.fetch_to_file(context, target)
            result["size_bytes"] = target.stat().st_size
            result["output"] = str(target)
        result["ok"] = True
        result["error"] = ""
    except Exception as exc:  # noqa: BLE001 - a verification run reports failures
        result["ok"] = False
        result["size_bytes"] = 0
        result["error"] = f"{type(exc).__name__}: {exc}"
    result["elapsed_ms"] = round((time.monotonic() - started) * 1000, 1)
    result["evidence"] = _write_evidence(_evidence_path(f"provider-{provider_id}"), result)
    return result


def _probe_provider_health(spec) -> dict:
    """Probe a provider's declared health endpoint (no media, no cost)."""
    from app.platform.health import probe

    health = spec.health or {}
    path = str(health.get("path") or "/health")
    expect = int(health.get("expect_status") or 200)
    base_url = str(spec.base_url or "")
    if not base_url:
        raise RuntimeError(
            f"provider {spec.id!r} không khai báo base_url nên không probe được; "
            "thêm `base_url` vào config/providers.yaml."
        )
    report = probe(base_url, path, expect_status=expect)
    return {
        "mode": "health",
        "endpoint": f"{base_url.rstrip('/')}{path}",
        "size_bytes": 0,
        "output": "",
        "health": report,
    }


def cmd_tts_verify(args: argparse.Namespace, repository: StudioRepository) -> dict:
    """Synthesize one short line with a declared voice and record the evidence.

    ``--long`` pushes a paragraph that is longer than the voice's
    ``max_words_per_request`` so the chunking path is exercised too.
    """
    from app.platform.tts import PostProcessor, TtsRequest, TtsService, VoiceRegistry

    registry = VoiceRegistry()
    service = TtsService(registry)
    voice_id = args.voice_id
    voice = registry.voice(voice_id)

    text = args.text
    if getattr(args, "long", False):
        text = (
            "The corridor stretched longer than the house should allow. "
            "Each step made the floorboards answer, and something in the dark "
            "answered back, patient, counting, waiting for me to turn around."
        )

    out_path = (
        Path(args.out)
        if getattr(args, "out", None)
        else (Path("data/tts-verify") / f"{voice_id}.{voice.params.get('format', 'mp3')}")
    )
    started = time.monotonic()
    result: dict = {
        "voice_id": voice_id,
        "adapter": voice.adapter_id,
        "dsp": voice.dsp,
        "max_words_per_request": voice.max_words_per_request,
        "words": len(text.split()),
        "output": str(out_path),
    }
    try:
        service.synthesize(TtsRequest(text=text, voice_id=voice_id, out_path=out_path, fmt="mp3"))
        probe = PostProcessor(registry.dsp(voice.dsp)).probe(out_path)
        result["ok"] = True
        result["size_bytes"] = probe.size_bytes
        result["duration_s"] = round(probe.duration_s, 3)
        result["peak_dbfs"] = probe.peak_dbfs
        result["rms_dbfs"] = probe.rms_dbfs
        result["findings"] = list(probe.findings)
        result["error"] = ""
    except Exception as exc:  # noqa: BLE001 - a verification run reports failures
        result["ok"] = False
        result["size_bytes"] = 0
        result["error"] = f"{type(exc).__name__}: {exc}"
    result["elapsed_ms"] = round((time.monotonic() - started) * 1000, 1)
    result["cache_hits"] = service.cache.hits
    result["cache_misses"] = service.cache.misses
    result["evidence"] = _write_evidence(_evidence_path(f"tts-{voice_id}"), result)
    return result


def cmd_sf_contact_sheet(args: argparse.Namespace, repository: StudioRepository) -> dict:
    episode_id = args.episode_id
    if not episode_id:
        raise ValueError("--episode-id is required for sf-contact-sheet")

    _conn_mgr = repository._connection()
    conn = _conn_mgr.__enter__()
    episode = repository.get_episode(episode_id)
    if not episode:
        _conn_mgr.__exit__(None, None, None)
        raise ValueError(f"Episode not found: {episode_id}")

    # Get all starting frames for this episode
    rows = conn.execute(
        "SELECT scene_number, status, path, prompt, provider, model, regeneration_count, approved_at "
        "FROM starting_frames WHERE episode_id = ? ORDER BY scene_number",
        (episode_id,),
    ).fetchall()

    # Get episode scene count from storyboard
    storyboard = episode.get("storyboard") or []
    total_scenes = len(storyboard)

    # Build a map of scene numbers to status
    frame_status: dict[int, dict[str, Any]] = {}
    for row in rows:
        frame_status[row[0]] = {
            "status": row[1],
            "path": row[2],
            "prompt": row[3],
            "provider": row[4],
            "model": row[5],
            "regeneration_count": row[6] or 0,
            "approved_at": row[7],
        }

    # Fill in missing scenes
    for num in range(1, total_scenes + 1):
        if num not in frame_status:
            frame_status[num] = {
                "status": "never_generated",
                "path": "",
                "prompt": "",
                "provider": "",
                "model": "",
                "regeneration_count": 0,
                "approved_at": None,
            }

    # Summary counts
    approved = sum(1 for s in frame_status.values() if s["status"] == "approved")
    generated = sum(1 for s in frame_status.values() if s["status"] == "generated")
    failed = sum(1 for s in frame_status.values() if s["status"] in ("failed", "regenerated"))
    never = sum(1 for s in frame_status.values() if s["status"] == "never_generated")
    _conn_mgr.__exit__(None, None, None)

    # Generate contact sheet HTML
    output_dir = Path(repository.database_path.parent) / "outputs" / episode_id / "starting_frames"
    html_path = output_dir / "contact_sheet.html"

    html_rows = ""
    for num in sorted(frame_status.keys()):
        sf = frame_status[num]
        status = sf["status"]
        # Determine image path for display
        img_path = sf["path"] if sf["path"] and Path(sf["path"]).is_file() else ""
        if img_path:
            img_markup = (
                '<img src="' + img_path + '" alt="Scene ' + str(num) + '" style="max-width:200px;max-height:300px;">'
            )
        else:
            img_markup = "<div>No image</div>"
        html_rows += "<tr>"
        html_rows += "            <td>" + str(num) + "</td>"
        html_rows += "            <td>" + status + "</td>"
        html_rows += "            <td>" + sf["provider"] + " / " + sf["model"] + "</td>"
        html_rows += "            <td>" + str(sf["regeneration_count"]) + "</td>"
        html_rows += "            <td>" + img_markup + "</td>"
        html_rows += "</tr>"

    # Build the contact sheet HTML as a single string
    contact_sheet = "<!doctype html><html><head><meta charset='utf-8'>"
    contact_sheet += "<style>body{font:14px system-ui;background:#121416;color:#f4eee3;padding:2rem}"
    contact_sheet += "table{border-collapse:collapse;width:100%}"
    contact_sheet += "th,td{border:1px solid #384045;padding:.5rem;text-align:left;vertical-align:top}"
    contact_sheet += "th{color:#d8ab63}</style>"
    contact_sheet += "<title>Starting Frame Contact Sheet</title>"
    contact_sheet += "<h1>Starting Frame Contact Sheet � " + episode.get("title") + "</h1>"
    contact_sheet += (
        "<p>Total scenes: "
        + str(total_scenes)
        + " | Approved: "
        + str(approved)
        + " | Generated: "
        + str(generated)
        + " | Failed: "
        + str(failed)
        + " | Never: "
        + str(never)
        + "</p>"
    )
    contact_sheet += "<table><thead><tr>"
    contact_sheet += "<th>#</th><th>Status</th><th>Provider/Model</th><th>Regenerations</th><th>Image</th>"
    contact_sheet += "</tr></thead><tbody>"
    contact_sheet += html_rows
    contact_sheet += "</tbody></table>"
    contact_sheet += "</body></html>"
    output_dir.mkdir(parents=True, exist_ok=True)
    html_path.write_text(contact_sheet, encoding="utf-8")

    return {
        "episode_id": episode_id,
        "title": episode.get("title"),
        "total_scenes": total_scenes,
        "approved": approved,
        "generated": generated,
        "failed": failed,
        "never_generated": never,
        "contact_sheet": contact_sheet,
        "frame_status": {str(k): v for k, v in sorted(frame_status.items())},
    }


def cmd_worker(args: argparse.Namespace, repository: StudioRepository) -> dict:
    """Chạy worker của hàng đợi (D-105): `--once` = 1 vòng, `--forever` = liên tục."""
    from .platform.worker import Worker, main as worker_main

    if not args.once and not args.forever and not args.status:
        args.once = True

    worker_id = args.worker_id or f"worker-{os.getpid()}"
    scheduler = Scheduler(repository)
    worker = Worker(
        worker_id,
        repository,
        _make_runner(repository),
        config=scheduler.config,
        scheduler=scheduler,
        poll_interval=args.poll_interval,
    )
    if args.status:
        return worker.status()
    if args.forever:
        # `--forever` chạy liên tục cho tới khi Ctrl-C (dừng sạch, không kill process).
        return worker_main(["--forever", "--worker-id", worker_id, "--poll-interval", str(args.poll_interval)])
    worker.run_forever(max_iterations=1)
    return worker.status()


def main() -> int:
    parser = argparse.ArgumentParser(description="Nightmare Studio CLI")
    sub = parser.add_subparsers(dest="command")

    # produce
    p_produce = sub.add_parser("produce", help="Discover and produce a new episode")
    p_produce.add_argument("--episode-id", help="Resume an existing episode after a transient provider failure")
    p_produce.add_argument(
        "--rebuild-package", action="store_true", help="Rebuild deterministic package artifacts before final review"
    )
    p_produce.add_argument("--project-id")
    p_produce.add_argument("--project-name", default="Night Shift")
    p_produce.add_argument("--approve-all", action="store_true", help="Approve script and assets, but never publish")

    # queue
    p_queue = sub.add_parser("queue", help="Add a story URL to the queue")
    p_queue.add_argument("url", help="Reddit (or other) story URL to scrape and queue")
    p_queue.add_argument("--project-id")
    p_queue.add_argument("--project-name", default="Night Shift")

    # status
    p_status = sub.add_parser("status", help="List all episodes")
    p_status.add_argument("--limit", type=int, default=0, help="Max episodes to show (0 = all)")

    # rate
    p_rate = sub.add_parser("rate", help="Blind-rate an episode's scenes")
    p_rate.add_argument("episode_id", help="Episode ID to review")

    # find
    sub.add_parser("find", help="Find the next story without producing")

    # Starting-frame management
    p_sf_status = sub.add_parser("sf-status", help="Show starting-frame status for an episode")
    p_sf_status.add_argument("--episode-id", required=True, help="Episode ID")

    p_sf_approve = sub.add_parser("sf-approve", help="Approve a starting frame for a scene")
    p_sf_approve.add_argument("--episode-id", required=True, help="Episode ID")
    p_sf_approve.add_argument("--scene-number", required=True, type=int, help="Scene number")

    p_sf_reject = sub.add_parser("sf-reject", help="Reject a starting frame and mark for regeneration")
    p_sf_reject.add_argument("--episode-id", required=True, help="Episode ID")
    p_sf_reject.add_argument("--scene-number", required=True, type=int, help="Scene number")

    p_sf_contact = sub.add_parser("sf-contact-sheet", help="Generate a contact sheet of starting frames")
    p_sf_contact.add_argument("--episode-id", required=True, help="Episode ID")

    # worker (D-105) — chạy hàng đợi song song theo TÀI NGUYÊN
    p_worker = sub.add_parser("worker", help="Run the job queue worker (D-105)")
    p_worker.add_argument("--once", action="store_true", help="Run a single queue round and exit")
    p_worker.add_argument("--forever", action="store_true", help="Run continuously until Ctrl-C")
    p_worker.add_argument("--worker-id", default="", help="Worker name (default: worker-<pid>)")
    p_worker.add_argument("--poll-interval", type=float, default=5.0, help="Seconds between rounds")
    p_worker.add_argument("--status", action="store_true", help="Print queue status and exit")

    # providers
    p_providers = sub.add_parser("providers", help="Inspect and verify declared providers")
    providers_sub = p_providers.add_subparsers(dest="providers_command")
    p_providers_verify = providers_sub.add_parser("verify", help="Run one real request against a provider")
    p_providers_verify.add_argument("provider_id", help="Provider id declared in config/providers.yaml")
    p_providers_verify.add_argument("--text", default="The hallway is longer than it should be.", help="Text to send")
    p_providers_verify.add_argument("--voice", default="mrkane", help="Voice id to send")
    p_providers_verify.add_argument("--out", default="", help="Where to write the artifact")
    p_providers_verify.add_argument(
        "--health",
        action="store_true",
        help="Probe the provider's health endpoint instead of generating media (free, no credits)",
    )

    # tts
    p_tts = sub.add_parser("tts", help="Inspect and verify declared voices")
    tts_sub = p_tts.add_subparsers(dest="tts_command")
    p_tts_verify = tts_sub.add_parser("verify", help="Synthesize one short line with a declared voice")
    p_tts_verify.add_argument("voice_id", help="Voice id declared in config/tts.yaml")
    p_tts_verify.add_argument("--text", default="The hallway is longer than it should be.", help="Text to speak")
    p_tts_verify.add_argument("--long", action="store_true", help="Use a paragraph longer than the chunk limit")
    p_tts_verify.add_argument("--out", default="", help="Where to write the audio file")

    args = parser.parse_args()

    # Default to produce for backwards-compat bare invocation
    if args.command is None:
        args.command = "produce"
        args.episode_id = None
        args.rebuild_package = False
        args.project_id = None
        args.project_name = "Night Shift"
        args.approve_all = False

    repository = _make_repository()

    if args.command == "worker":
        result = cmd_worker(args, repository)
        print(json.dumps(result, ensure_ascii=False, default=str))
        return 0

    if args.command == "providers":
        if getattr(args, "providers_command", None) != "verify":
            raise SystemExit("usage: nightmare providers verify <provider_id>")
        result = cmd_providers_verify(args, repository)
        print(json.dumps(result, ensure_ascii=False, default=str))
        return 0

    if args.command == "tts":
        if getattr(args, "tts_command", None) != "verify":
            raise SystemExit("usage: nightmare tts verify <voice_id>")
        result = cmd_tts_verify(args, repository)
        print(json.dumps(result, ensure_ascii=False, default=str))
        return 0

    dispatch = {
        "produce": cmd_produce,
        "queue": cmd_queue,
        "status": cmd_status,
        "rate": cmd_rate,
        "find": cmd_find,
        "sf-status": cmd_sf_status,
        "sf-approve": cmd_sf_approve,
        "sf-reject": cmd_sf_reject,
        "sf-contact-sheet": cmd_sf_contact_sheet,
    }
    result = dispatch[args.command](args, repository)
    print(json.dumps(result, ensure_ascii=False, default=str))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
