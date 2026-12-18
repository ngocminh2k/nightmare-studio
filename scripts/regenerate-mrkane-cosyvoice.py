"""Generate expressive emotional voiceovers for an episode via VoiceStudio CosyVoice 3.

Reads per-scene acting directions from ``data/studio.db`` (``acting_directions``)
and sends natural-language ``instruct`` + dynamic ``speed`` + subtle ``[breath]``
tags to VoiceStudio's ``cosyvoice`` backend (``Fun-CosyVoice3-0.5B``).

Features:
- Non-destructive: writes into ``audio_cosyvoice/`` and leaves OmniVoice ``audio/`` intact.
- Auto-resume: skips scenes already synthesized cleanly (>1KB).
- Modes:
  - ``--mode all``: synthesize every scene with CosyVoice 3 (~2 min/scene on GTX 1050 Ti).
  - ``--mode hybrid``: synthesize ``climax`` / ``uncanny_horror_rig`` scenes with
    CosyVoice 3 and copy existing OmniVoice audio for calm/uneasy scenes.
- Automatically runs ``scripts/build-master-voiceover-sync.py`` upon completion
  (mixing synchronized VO + SFX cues + auto-ducked horror BGM).
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

project_root = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(project_root))

from dotenv import load_dotenv  # noqa: E402

load_dotenv(project_root / ".env")

from app.audio import (  # noqa: E402
    AudioSettings,
    VoiceStudioAudioProvider,
    decorate_text_for_cosyvoice,
    ensure_voicestudio_engine,
    resolve_scene_voice_direction,
)
from app.repository import StudioRepository  # noqa: E402


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Generate emotional CosyVoice 3 narration for an episode.")
    parser.add_argument("--episode-id", default=os.environ.get("NIGHTMARE_EPISODE_ID", ""), required=False)
    parser.add_argument(
        "--mode",
        choices=("all", "hybrid"),
        default="all",
        help="'all' = all scenes in CosyVoice 3; 'hybrid' = CosyVoice 3 for climax/dread + OmniVoice for calm.",
    )
    parser.add_argument("--voice", default=os.environ.get("NIGHTMARE_AUDIO_VOICE", "mrkane"))
    parser.add_argument("--cooldown", type=float, default=2.0, help="Cooldown seconds between GPU requests")
    parser.add_argument("--timeout", type=int, default=600, help="Per-scene HTTP timeout seconds")
    parser.add_argument("--no-sync", action="store_true", help="Skip automatic master video mux/sync after TTS")
    return parser.parse_args()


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

    vs_url = os.environ.get("NIGHTMARE_VOICE_STUDIO_URL", "http://127.0.0.1:3900").rstrip("/")
    print(f"Switching VoiceStudio ({vs_url}) to CosyVoice 3...", flush=True)
    ensure_voicestudio_engine(vs_url, "cosyvoice")

    provider = VoiceStudioAudioProvider(
        AudioSettings(
            audio_mode="voice_studio",
            voice_studio_url=vs_url,
            default_voice=args.voice,
            default_model="cosyvoice",
            response_format="mp3",
            timeout_seconds=args.timeout,
            language="en",
            speed=0.88,
        )
    )

    t0 = time.time()
    generated = 0
    reused = 0
    copied_omni = 0

    for idx, scene in enumerate(scenes, start=1):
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

        instruct, speed = resolve_scene_voice_direction(act_row)
        text_for_cosy = decorate_text_for_cosyvoice(narration, acting_row=act_row)
        t_scene = time.time()
        print(
            f"[{idx:03d}/{len(scenes)}] Scene {sn:03d} ({tension or 'calm'} | speed={speed}) -> CosyVoice 3...",
            flush=True,
        )
        provider.generate_speech(
            text_for_cosy,
            target,
            voice=args.voice,
            speed=speed,
            instruct=instruct,
        )
        generated += 1
        print(
            f"   -> OK {target.name} ({target.stat().st_size:,} bytes in {time.time() - t_scene:.1f}s)",
            flush=True,
        )
        if args.cooldown > 0:
            time.sleep(args.cooldown)

    print(
        f"\nCosyVoice 3 synthesis finished in {time.time() - t0:.1f}s "
        f"(generated={generated}, reused={reused}, omni_copied={copied_omni}).",
        flush=True,
    )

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
