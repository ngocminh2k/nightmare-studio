"""Apply a reusable horror background music track (e.g. Google Flow Music) underneath
an episode master MP4 with automatic voiceover sidechain ducking and `-c:v copy` (D-126).

Usage:
  # Drop any .mp3/.wav from Google Flow Music into data/assets/music/ then run:
  python scripts/apply_horror_bgm.py --episode-id d9baaf30-af09-4a82-8c5f-803db899d5bc

  # Or specify a track explicitly / generate a starter dark horror drone:
  python scripts/apply_horror_bgm.py --episode-id <id> --bgm data/assets/music/my_flow_horror.mp3
  python scripts/apply_horror_bgm.py --generate-starter
"""

from __future__ import annotations

import argparse
import sys
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT))

from app.bgm import (  # noqa: E402
    DEFAULT_BGM_DIR,
    apply_bgm_to_video,
    generate_starter_dark_drone,
    select_bgm_track,
)


def main() -> int:
    parser = argparse.ArgumentParser(description="Mix reusable horror BGM with voiceover auto-ducking.")
    parser.add_argument("--episode-id", default="", help="Episode UUID inside data/outputs/<id>")
    parser.add_argument("--bgm", type=Path, default=None, help="Explicit path to horror BGM audio file")
    parser.add_argument("--volume", type=float, default=0.22, help="Base BGM volume before voice ducking (default 0.22)")
    parser.add_argument("--track-index", type=int, default=0, help="Track index inside data/assets/music/")
    parser.add_argument("--generate-starter", action="store_true", help="Generate starter dark horror drone in data/assets/music/")
    parser.add_argument("--replace-master", action="store_true", help="Overwrite final_master_with_voiceover.mp4 in place")
    args = parser.parse_args()

    DEFAULT_BGM_DIR.mkdir(parents=True, exist_ok=True)
    if args.generate_starter:
        starter = DEFAULT_BGM_DIR / "00_starter_abyss_drone.mp3"
        generate_starter_dark_drone(starter, duration_s=90.0)
        print(f"[BGM] Generated starter dark horror drone: {starter} ({starter.stat().st_size / 1024:.1f} KB)")
        if not args.episode_id:
            return 0

    if not args.episode_id:
        print("ERROR: Pass --episode-id <uuid> (or --generate-starter).", file=sys.stderr)
        return 1

    bgm_path = args.bgm or select_bgm_track(DEFAULT_BGM_DIR, index=args.track_index)
    if bgm_path is None or not bgm_path.is_file():
        print(
            f"ERROR: No horror BGM track found in {DEFAULT_BGM_DIR}. "
            "Drop a Google Flow Music .mp3/.wav there or run with --generate-starter.",
            file=sys.stderr,
        )
        return 2

    out_dir = REPO_ROOT / "data" / "outputs" / args.episode_id
    src_mp4 = out_dir / "final_master_with_voiceover.mp4"
    if not src_mp4.is_file():
        print(f"ERROR: Episode master not found: {src_mp4}", file=sys.stderr)
        return 3

    dst_mp4 = out_dir / "final_master_with_bgm.mp4"
    t0 = time.time()
    apply_bgm_to_video(src_mp4, bgm_path, dst_mp4, bgm_volume=args.volume)
    if args.replace_master:
        backup = out_dir / "final_master_no_bgm_backup.mp4"
        if not backup.is_file():
            src_mp4.rename(backup)
        dst_mp4.replace(src_mp4)
        final_path = src_mp4
    else:
        final_path = dst_mp4

    print(
        f"[BGM] Done in {time.time() - t0:.1f}s | track={bgm_path.name} | "
        f"output={final_path} ({final_path.stat().st_size / 1e6:.1f} MB)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
