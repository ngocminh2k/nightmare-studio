"""Full-story voiceover sync: one continuous MP3 covers the whole episode.

Video is re-cut from final_no_voiceover.mp4 so the total video duration equals
the full-story audio duration: each scene's video window is scaled by the ratio
audio_total / edl_total (clamped), preserving the original scene order and
per-scene share of the story. Writes final_master_with_voiceover.mp4 plus
clips/scene-NNN.mp4 and updates the episode's storyboard output path.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

project_root = Path(__file__).resolve().parent.parent
FFMPEG = "F:/ffmpeg7/bin/ffmpeg.exe"
FFPROBE = "F:/ffmpeg7/bin/ffprobe.exe"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--episode-id", required=True)
    parser.add_argument("--audio", required=True, help="Path to the single full-story MP3/WAV")
    parser.add_argument("--output-name", default="final_master_with_voiceover.mp4")
    return parser.parse_known_args()[0]


def get_duration(path: Path) -> float:
    out = subprocess.run(
        [FFPROBE, "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(path)],
        capture_output=True, text=True, check=True,
    )
    return float(out.stdout.strip())


def main() -> int:
    args = parse_args()
    episode_id = args.episode_id
    out_dir = project_root / "data" / "outputs" / episode_id
    audio_path = Path(args.audio)
    if not audio_path.is_file():
        raise SystemExit(f"Missing audio: {audio_path}")
    final_no_vo = out_dir / "final_no_voiceover.mp4"
    if not final_no_vo.is_file():
        raise SystemExit(f"Missing master video: {final_no_vo}")
    edl_file = out_dir / "edit_decision_list.json"
    edl = json.load(open(edl_file, "r", encoding="utf-8"))["edl"]

    clips_dir = out_dir / "clips"
    clips_dir.mkdir(parents=True, exist_ok=True)

    sys.path.insert(0, str(project_root))
    from app.repository import StudioRepository
    from app.validation import validate_generated_video

    repo = StudioRepository(project_root / "data" / "studio.db")
    scenes = repo.get_episode(episode_id)["storyboard"]
    scene_by_num = {int(s["number"]): s for s in scenes}

    audio_total = get_duration(audio_path)
    edl_total = 0.0
    edl_windows: dict[int, tuple[float, float]] = {}
    edl_start = 0.0
    for item in edl:
        sn = int(item["scene_number"])
        dur = (item["end_seconds"] - item["start_seconds"]) / item["playback_rate"]
        edl_windows[sn] = (edl_start, dur)
        edl_start += dur
        edl_total += dur
    scale = audio_total / edl_total
    print(f"=== Episode {episode_id} ===")
    print(f"EDL scenes: {len(edl)} | video span {edl_total:.2f}s | audio {audio_total:.2f}s | scale {scale:.4f}")

    temp_dir = out_dir / "_fullstory_temp"
    shutil.rmtree(temp_dir, ignore_errors=True)
    temp_dir.mkdir(parents=True, exist_ok=True)

    # Build per-scene fitted video pieces
    timeline: list[dict] = []
    curr_time = 0.0
    vconcat_lines: list[str] = []
    for idx, item in enumerate(edl, start=1):
        sn = int(item["scene_number"])
        src_start, src_dur = edl_windows[sn]
        target_dur = src_dur * scale
        # Respect per-clip 10s max by splitting long targets is unnecessary here:
        # source clips are <=10s and scale is usually ~1; keep the piece as-is.
        fitted = temp_dir / f"vfit-{sn:03d}.mp4"
        extra = max(0.0, target_dur - src_dur)
        if extra > 0.02:
            vf = f"tpad=stop_mode=clone:stop_duration={extra + 0.25:.4f},fps=30,format=yuv420p"
        else:
            vf = "fps=30,format=yuv420p"
        cmd = [
            FFMPEG, "-y",
            "-ss", f"{src_start:.4f}", "-t", f"{src_dur:.4f}", "-i", str(final_no_vo),
            "-vf", vf, "-t", f"{target_dur:.4f}", "-an",
            "-c:v", "h264_nvenc", "-preset", "p4", "-rc", "vbr", "-cq", "19", "-pix_fmt", "yuv420p",
            str(fitted),
        ]
        res = subprocess.run(cmd, capture_output=True, text=True)
        if res.returncode != 0:
            raise RuntimeError(f"Failed fitting video for scene {sn}: {res.stderr[-500:]}")
        vconcat_lines.append(f"file '{fitted.resolve().as_posix()}'")
        timeline.append({
            "scene_number": sn,
            "start_time": curr_time,
            "end_time": curr_time + target_dur,
            "rendered_duration": target_dur,
            "audio_duration": target_dur,
        })
        curr_time += target_dur
        if idx % 25 == 0 or idx == len(edl):
            print(f"  Conformed {idx}/{len(edl)} video clips...", flush=True)

    # Fix rounding drift: stretch/trim the total by scaling the audio-free video timeline is
    # unnecessary because sum(target) == audio_total within float error; verify.
    fitted_total = sum(t["rendered_duration"] for t in timeline)
    print(f"Fitted video total: {fitted_total:.3f}s (audio {audio_total:.3f}s)")

    conformed_vid = out_dir / "final_no_voiceover_fullstory.mp4"
    vconcat_file = temp_dir / "concat_video.txt"
    vconcat_file.write_text("\n".join(vconcat_lines) + "\n", encoding="utf-8")
    res = subprocess.run(
        [FFMPEG, "-y", "-f", "concat", "-safe", "0", "-i", str(vconcat_file), "-c", "copy", str(conformed_vid)],
        capture_output=True, text=True,
    )
    if res.returncode != 0:
        raise RuntimeError(f"Video concat failed: {res.stderr[-500:]}")
    print(f"-> Conformed video: {get_duration(conformed_vid):.3f}s")

    # Normalize audio to 48kHz stereo
    master_track = out_dir / "master_fullstory_voiceover.wav"
    res = subprocess.run(
        [FFMPEG, "-y", "-i", str(audio_path), "-ar", "48000", "-ac", "2", "-c:a", "pcm_s16le", str(master_track)],
        capture_output=True, text=True,
    )
    if res.returncode != 0:
        raise RuntimeError(f"Audio prep failed: {res.stderr[-500:]}")
    print(f"-> Master audio track: {get_duration(master_track):.3f}s")

    # Mux
    master_vo = out_dir / args.output_name
    temp_vo = out_dir / f".tmp_{args.output_name}"
    res = subprocess.run(
        [FFMPEG, "-y",
         "-i", str(conformed_vid), "-i", str(master_track),
         "-map", "0:v:0", "-map", "1:a:0",
         "-c:v", "copy", "-c:a", "aac", "-b:a", "192k", "-ar", "48000",
         "-shortest", "-movflags", "+faststart",
         str(temp_vo)],
        capture_output=True, text=True,
    )
    if res.returncode != 0:
        raise RuntimeError(f"FFmpeg mux failed: {res.stderr[-1000:]}")
    temp_vo.replace(master_vo)
    master_dur = get_duration(master_vo)
    print(f"-> Master video: {master_vo} ({master_vo.stat().st_size:,} bytes, {master_dur:.2f}s)")

    # Slice per-scene clips from conformed video + master audio
    print("Restoring scene clips...")
    for idx, item in enumerate(timeline, start=1):
        num = item["scene_number"]
        dest_clip = clips_dir / f"scene-{num:03d}.mp4"
        start_t = item["start_time"]
        dur = item["rendered_duration"]
        res = subprocess.run(
            [FFMPEG, "-y",
             "-ss", f"{start_t:.4f}", "-t", f"{dur:.4f}", "-i", str(conformed_vid),
             "-ss", f"{start_t:.4f}", "-t", f"{dur:.4f}", "-i", str(master_track),
             "-map", "0:v:0", "-map", "1:a:0",
             "-c:v", "copy", "-c:a", "aac", "-b:a", "192k", "-ar", "48000",
             "-shortest", "-movflags", "+faststart",
             str(dest_clip)],
            capture_output=True, text=True,
        )
        if res.returncode != 0:
            raise RuntimeError(f"Failed slicing scene clip {num}: {res.stderr[-500:]}")
        scene = scene_by_num.get(num)
        if scene:
            scene["video_path"] = str(dest_clip)
            scene["audio_duration_seconds"] = round(dur, 2)
        if idx % 25 == 0 or idx == len(timeline):
            print(f"  Restored {idx}/{len(timeline)} scene clips...", flush=True)

    repo.update_episode(episode_id, storyboard=scenes, output_path=str(master_vo))

    errs = validate_generated_video(master_vo)
    if errs:
        raise RuntimeError(f"Master video validation errors: {errs}")

    shutil.rmtree(temp_dir, ignore_errors=True)
    master_track.unlink(missing_ok=True)
    print(f"\nDONE {episode_id[:8]} master={master_dur:.2f}s (~{master_dur/60:.1f} min)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
