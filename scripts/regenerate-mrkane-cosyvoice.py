"""Generate expressive emotional voiceovers for an episode via VoiceStudio CosyVoice 3
(supporting single local GPU or a multi-GPU LAN work-stealing pool).

Reads per-scene acting directions from ``data/studio.db`` (``acting_directions``)
and sends natural-language ``instruct`` + dynamic ``speed`` + subtle ``[breath]``
tags to VoiceStudio's ``cosyvoice`` backend (``Fun-CosyVoice3-0.5B``).

Features:
- Multi-GPU LAN pool via ``--urls "http://127.0.0.1:3900,http://192.168.1.74:3901/?pin=XXXXXX"``:
  1 worker thread per GPU node pulling dynamically from a shared queue so faster
  GPUs automatically process more scenes without ever blocking on slower nodes.
- Auto-syncs the voice profile (e.g. ``mrkane``) from ``--sync-voice-from`` to
  every remote worker node that does not yet have it.
- Non-destructive: writes into ``audio_cosyvoice/`` and leaves OmniVoice ``audio/`` intact.
- Auto-resume: skips scenes already synthesized cleanly (>1KB).
"""

from __future__ import annotations

import argparse
import json
import os
import queue
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path
from urllib.request import Request, urlopen

project_root = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(project_root))

from dotenv import load_dotenv  # noqa: E402

load_dotenv(project_root / ".env")

from app.audio import (  # noqa: E402
    AudioSettings,
    VoiceStudioAudioProvider,
    decorate_text_for_cosyvoice,
    ensure_voicestudio_engine,
    parse_voicestudio_endpoint,
    resolve_scene_voice_direction,
    sync_voicestudio_voice_profile,
)
from app.repository import StudioRepository  # noqa: E402


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Generate emotional CosyVoice 3 narration (1 or N GPUs).")
    parser.add_argument("--episode-id", default=os.environ.get("NIGHTMARE_EPISODE_ID", ""), required=False)
    parser.add_argument(
        "--urls",
        default=os.environ.get("NIGHTMARE_VOICE_STUDIO_URLS", os.environ.get("NIGHTMARE_VOICE_STUDIO_URL", "http://127.0.0.1:3900")),
        help="Comma-separated VoiceStudio URLs (supports ?pin=XXXXXX for LAN machines).",
    )
    parser.add_argument(
        "--sync-voice-from",
        default=os.environ.get("NIGHTMARE_VOICE_STUDIO_URL", "http://127.0.0.1:3900"),
        help="Source VoiceStudio URL used to sync missing voice profiles onto LAN workers.",
    )
    parser.add_argument(
        "--mode",
        choices=("all", "hybrid"),
        default="all",
        help="'all' = all scenes in CosyVoice 3; 'hybrid' = CosyVoice 3 for climax/dread + OmniVoice for calm.",
    )
    parser.add_argument("--voice", default=os.environ.get("NIGHTMARE_AUDIO_VOICE", "mrkane"))
    parser.add_argument("--cooldown", type=float, default=1.0, help="Cooldown seconds between GPU requests per node")
    parser.add_argument("--timeout", type=int, default=600, help="Per-scene HTTP timeout seconds")
    parser.add_argument("--no-sync", action="store_true", help="Skip automatic master video mux/sync after TTS")
    return parser.parse_args()


def _check_node_cosyvoice(raw_url: str) -> tuple[bool, str]:
    base, headers = parse_voicestudio_endpoint(raw_url)
    try:
        with urlopen(Request(f"{base}/health", headers=headers, method="GET"), timeout=10) as r:
            health = json.loads(r.read().decode("utf-8"))
        with urlopen(Request(f"{base}/engines", headers=headers, method="GET"), timeout=10) as r:
            engines = json.loads(r.read().decode("utf-8"))
        cosy = next((b for b in engines.get("tts", {}).get("backends", []) if b.get("id") == "cosyvoice"), None)
        dev = str(health.get("device") or "unknown")
        if cosy and cosy.get("available"):
            return True, f"{base} ({dev})"
        reason = (cosy or {}).get("reason") or "cosyvoice not installed"
        return False, f"{base} ({dev}) — SKIPPED: {reason}"
    except Exception as exc:
        return False, f"{base} — UNREACHABLE: {exc}"


def main() -> int:
    args = parse_args()
    if not args.episode_id:
        raise SystemExit("Missing --episode-id (or NIGHTMARE_EPISODE_ID env var).")

    repo = StudioRepository(project_root / "data" / "studio.db")
    episode = repo.get_episode(args.episode_id)
    if not episode:
        raise SystemExit(f"Episode not found: {args.episode_id}")

    scenes = episode.get("storyboard") or []
    acting_plan = repo.get_acting_direction(args.episode_id) or {}
    acting_by_scene = {
        int(row.get("scene_number") or 0): row
        for row in (acting_plan.get("scenes") or [])
        if isinstance(row, dict)
    }

    out_dir = project_root / "data" / "outputs" / args.episode_id
    omni_dir = out_dir / "audio"
    cosy_dir = out_dir / "audio_cosyvoice"
    cosy_dir.mkdir(parents=True, exist_ok=True)

    # Probe all configured GPU nodes, sync voice profile, and select cosyvoice
    raw_urls = [u.strip() for u in str(args.urls).split(",") if u.strip()]
    active_nodes: list[tuple[str, str, VoiceStudioAudioProvider]] = []
    for raw_url in raw_urls:
        ok, desc = _check_node_cosyvoice(raw_url)
        print(f"Node check: {desc}", flush=True)
        if not ok:
            continue
        if args.sync_voice_from:
            prof = sync_voicestudio_voice_profile(args.sync_voice_from, raw_url, voice_name=args.voice)
            print(f"  Voice '{args.voice}' ready on {desc} (id={prof.get('id')})", flush=True)
        ensure_voicestudio_engine(raw_url, "cosyvoice")
        provider = VoiceStudioAudioProvider(
            AudioSettings(
                audio_mode="voice_studio",
                voice_studio_url=raw_url,
                default_voice=args.voice,
                default_model="cosyvoice",
                response_format="mp3",
                timeout_seconds=args.timeout,
                language="en",
                speed=0.88,
            )
        )
        active_nodes.append((raw_url, desc, provider))

    if not active_nodes:
        raise SystemExit("No VoiceStudio nodes have CosyVoice 3 available. Install CosyVoice in Settings -> Models first.")

    work_q: queue.Queue[dict] = queue.Queue()
    reused = 0
    copied_omni = 0

    for scene in scenes:
        sn = int(scene["number"])
        narration = str(scene.get("narration") or "").strip()
        if not narration:
            continue
        target = cosy_dir / f"scene-{sn:03d}.mp3"
        if target.is_file() and target.stat().st_size > 1000:
            reused += 1
            continue
        act_row = acting_by_scene.get(sn) or {}
        tension = str(act_row.get("tension_level") or "").strip().lower()
        rig_mode = str(act_row.get("rig_mode") or "").strip().lower()
        wants_cosy = args.mode == "all" or tension == "climax" or rig_mode == "uncanny_horror_rig"
        if not wants_cosy:
            src_omni = omni_dir / f"scene-{sn:03d}.mp3"
            if src_omni.is_file() and src_omni.stat().st_size > 1000:
                shutil.copy2(src_omni, target)
                copied_omni += 1
                continue
        work_q.put({"scene_number": sn, "narration": narration, "target": target, "acting_row": act_row})

    total_todo = work_q.qsize()
    print(
        f"\nDispatching {total_todo} scene(s) across {len(active_nodes)} GPU node(s) "
        f"(reused={reused}, omni_copied={copied_omni})...",
        flush=True,
    )

    t0 = time.time()
    lock = threading.Lock()
    stats = {"generated": 0, "failed": 0}
    per_node_counts = {desc: 0 for _, desc, _ in active_nodes}

    def _worker(desc: str, provider: VoiceStudioAudioProvider) -> None:
        while True:
            try:
                job = work_q.get_nowait()
            except queue.Empty:
                return
            sn = job["scene_number"]
            act_row = job["acting_row"]
            instruct, speed = resolve_scene_voice_direction(act_row)
            text_for_cosy = decorate_text_for_cosyvoice(job["narration"], acting_row=act_row)
            t_sc = time.time()
            try:
                provider.generate_speech(
                    text_for_cosy,
                    job["target"],
                    voice=args.voice,
                    speed=speed,
                    instruct=instruct,
                )
                with lock:
                    stats["generated"] += 1
                    per_node_counts[desc] += 1
                    done_now = stats["generated"]
                print(
                    f"  [{done_now:03d}/{total_todo}] Scene {sn:03d} ({act_row.get('tension_level') or 'calm'}) "
                    f"OK in {time.time() - t_sc:.1f}s on {desc}",
                    flush=True,
                )
            except Exception as exc:
                attempts = int(job.get("attempts") or 0) + 1
                print(f"  WARN Scene {sn:03d} failed on {desc} (attempt {attempts}): {exc}", flush=True)
                if attempts < 3:
                    job["attempts"] = attempts
                    work_q.put(job)
                else:
                    with lock:
                        stats["failed"] += 1
            finally:
                work_q.task_done()
            if args.cooldown > 0:
                time.sleep(args.cooldown)

    threads = [
        threading.Thread(target=_worker, args=(desc, provider), daemon=True)
        for _, desc, provider in active_nodes
    ]
    for th in threads:
        th.start()
    for th in threads:
        th.join()

    print(
        f"\nCosyVoice 3 multi-GPU run finished in {time.time() - t0:.1f}s: "
        f"generated={stats['generated']}, failed={stats['failed']}, per_node={per_node_counts}",
        flush=True,
    )
    if stats["failed"] > 0:
        raise SystemExit(f"{stats['failed']} scene(s) failed after retries — re-run to auto-resume.")

    if not args.no_sync:
        out_name = (
            "final_master_with_voiceover_cosyvoice.mp4"
            if args.mode == "all"
            else "final_master_with_voiceover_hybrid_cosyvoice.mp4"
        )
        cmd = [
            sys.executable,
            str(project_root / "scripts" / "build-master-voiceover-sync.py"),
            "--episode-id",
            args.episode_id,
            "--audio-dir",
            str(cosy_dir),
            "--output-name",
            out_name,
        ]
        res = subprocess.run(cmd, check=False)
        return res.returncode
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
