"""Synchronize all 155 scene VoiceStudio voiceovers into a single continuous master track
and mux it with the assembled video, while also restoring individual voiced scene clips.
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
sys.path.insert(0, str(project_root))

from dotenv import load_dotenv
load_dotenv(project_root / ".env")

from app.jobs import clip_duration_seconds
from app.repository import StudioRepository
from app.sfx_mixer import (
    DEFAULT_SFX_DIR,
    discover_sfx_catalog,
    materialize_generated_sfx_cues,
    mix_sfx_and_bgm_onto_track,
    resolve_default_bgm,
)
from app.validation import validate_generated_video

DEFAULT_EPISODE_ID = "a87b7580-84af-49b8-a658-36e94a851352"
FFMPEG = "F:/ffmpeg7/bin/ffmpeg.exe"
FFPROBE = "F:/ffmpeg7/bin/ffprobe.exe"


def parse_args() -> argparse.Namespace:
    """Parse CLI options: --episode-id, optional --audio-dir, --output-name, --sfx-plan, --bgm."""
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--episode-id", default=os.environ.get("NIGHTMARE_EPISODE_ID", DEFAULT_EPISODE_ID))
    parser.add_argument("--audio-dir", default="audio", help="Subdir under output_dir containing scene-NNN.mp3")
    parser.add_argument(
        "--output-name",
        default="final_master_with_voiceover.mp4",
        help="Output master MP4 filename inside output_dir",
    )
    parser.add_argument("--sfx-plan", default="", help="Optional path to sfx_plan.json (auto-detected if present)")
    parser.add_argument("--bgm", default="", help="Optional horror BGM track path (auto-detected when SFX/BGM enabled)")
    parser.add_argument("--no-bgm", action="store_true", help="Disable horror BGM auto-ducking bed")
    parser.add_argument("--bgm-volume", type=float, default=0.48, help="BGM volume (after -18 LUFS normalization)")
    parser.add_argument(
        "--fast-remix",
        action="store_true",
        help="Reuse existing conformed final_no_voiceover_story.mp4 (-c:v copy) and skip clip re-slicing for 15s audio remix.",
    )
    parser.add_argument(
        "--audio-driven",
        action="store_true",
        help="Match video clip durations to untouched Story voiceover (auto-enabled for audio_story + master_story_voiceover.wav).",
    )
    parser.add_argument(
        "--video-driven",
        action="store_true",
        help="Force legacy video-driven sync (atempo audio to fit fixed EDL clips).",
    )
    return parser.parse_known_args()[0]


def resolve_episode_id() -> str:
    """Episode to assemble: --episode-id > NIGHTMARE_EPISODE_ID > last known default."""
    return parse_args().episode_id


def get_duration(path: Path) -> float:
    out = subprocess.run(
        [FFPROBE, "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(path)],
        capture_output=True, text=True, check=True
    )
    return float(out.stdout.strip())


def _build_story_timeline(
    edl: list[dict],
    audio_dir: Path,
    alignment_path: Path,
) -> list[dict]:
    """Build continuous audio-driven timeline matching exact Story chunk/scene timings."""
    span_by_scene: dict[int, float] = {}
    if alignment_path.is_file():
        align = json.loads(alignment_path.read_text(encoding="utf-8"))
        for ch in align.get("chunks") or []:
            for sp in ch.get("spans") or []:
                sn = int(sp["scene_number"])
                dur = max(0.25, float(sp["end_s"]) - float(sp["start_s"]))
                span_by_scene[sn] = span_by_scene.get(sn, 0.0) + dur

    timeline: list[dict] = []
    curr_time = 0.0
    for item in edl:
        num = int(item["scene_number"])
        audio_path = audio_dir / f"scene-{num:03d}.mp3"
        if not audio_path.is_file():
            raise SystemExit(f"Missing audio file for scene {num}: {audio_path}")
        aud_dur = span_by_scene.get(num) or get_duration(audio_path)
        edl_dur = (item["end_seconds"] - item["start_seconds"]) / item["playback_rate"]
        timeline.append(
            {
                "scene_number": num,
                "start_time": curr_time,
                "end_time": curr_time + aud_dur,
                "rendered_duration": aud_dur,
                "edl_duration": edl_dur,
                "audio_path": audio_path,
                "audio_duration": aud_dur,
            }
        )
        curr_time += aud_dur
    return timeline


def _fit_video_to_audio_timeline(
    *,
    final_no_vo: Path,
    edl: list[dict],
    timeline: list[dict],
    temp_dir: Path,
    out_video: Path,
) -> Path:
    """Conform each EDL video slice to its exact natural Story audio duration (zero audio speedup)."""
    edl_start = 0.0
    edl_windows: dict[int, tuple[float, float]] = {}
    for item in edl:
        sn = int(item["scene_number"])
        dur = (item["end_seconds"] - item["start_seconds"]) / item["playback_rate"]
        edl_windows[sn] = (edl_start, dur)
        edl_start += dur

    vconcat_lines: list[str] = []
    for idx, item in enumerate(timeline, start=1):
        sn = int(item["scene_number"])
        target_dur = float(item["rendered_duration"])
        src_start, src_dur = edl_windows[sn]
        fitted = temp_dir / f"vfit-{sn:03d}.mp4"
        extra = max(0.0, target_dur - src_dur)
        if extra > 0.02:
            vf = f"tpad=stop_mode=clone:stop_duration={extra + 0.25:.4f},fps=30,format=yuv420p"
        else:
            vf = "fps=30,format=yuv420p"
        cmd = [
            FFMPEG,
            "-y",
            "-ss",
            f"{src_start:.4f}",
            "-t",
            f"{src_dur:.4f}",
            "-i",
            str(final_no_vo),
            "-vf",
            vf,
            "-t",
            f"{target_dur:.4f}",
            "-an",
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p4",
            "-rc",
            "vbr",
            "-cq",
            "19",
            "-pix_fmt",
            "yuv420p",
            str(fitted),
        ]
        res = subprocess.run(cmd, capture_output=True, text=True)
        if res.returncode != 0:
            raise RuntimeError(f"Failed fitting video for scene {sn}: {res.stderr[-500:]}")
        vconcat_lines.append(f"file '{fitted.resolve().as_posix()}'")
        if idx % 25 == 0 or idx == len(timeline):
            print(f"  Conformed {idx}/{len(timeline)} video clips to natural Story voiceover...", flush=True)

    vconcat_file = temp_dir / "concat_video.txt"
    vconcat_file.write_text("\n".join(vconcat_lines) + "\n", encoding="utf-8")
    res = subprocess.run(
        [FFMPEG, "-y", "-f", "concat", "-safe", "0", "-i", str(vconcat_file), "-c", "copy", str(out_video)],
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        raise RuntimeError(f"Audio-driven video concat failed: {res.stderr[-500:]}")
    return out_video


def main() -> int:
    args = parse_args()
    episode_id = args.episode_id
    out_dir = project_root / "data" / "outputs" / episode_id
    audio_dir = Path(args.audio_dir) if Path(args.audio_dir).is_absolute() else (out_dir / args.audio_dir)
    clips_dir = out_dir / "clips"
    clips_dir.mkdir(parents=True, exist_ok=True)

    final_no_vo = out_dir / "final_no_voiceover.mp4"
    if not final_no_vo.is_file():
        raise SystemExit(f"Missing master video: {final_no_vo}")

    edl_file = out_dir / "edit_decision_list.json"
    edl = json.load(open(edl_file, "r", encoding="utf-8"))["edl"]

    repo = StudioRepository(project_root / "data" / "studio.db")
    episode = repo.get_episode(episode_id)
    scenes = episode["storyboard"]
    scene_by_num = {int(s["number"]): s for s in scenes}

    print(f"=== Episode {episode_id} ===")
    print(f"Total EDL scenes: {len(edl)}")
    video_total_duration = get_duration(final_no_vo)
    print(f"Master video duration: {video_total_duration:.3f}s")

    master_story_wav = out_dir / "master_story_voiceover.wav"
    use_audio_driven = (not args.video_driven) and (
        args.audio_driven or (audio_dir.name == "audio_story" and master_story_wav.is_file())
    )

    t0 = time.time()
    temp_dir = out_dir / "_audio_temp"
    temp_dir.mkdir(parents=True, exist_ok=True)
    master_track = out_dir / "master_synchronized_voiceover.wav"
    video_source_for_mux = final_no_vo

    if use_audio_driven and master_story_wav.is_file():
        print("\n[Mode] AUDIO-DRIVEN STORY SYNC (100% untouched voiceover, zero atempo, video conforms to audio)")
        timeline = _build_story_timeline(edl, audio_dir, out_dir / "story_alignment.json")
        story_dur = get_duration(master_story_wav)
        print(
            f"Story timeline: {len(timeline)} scenes spanning {timeline[-1]['end_time']:.3f}s "
            f"(master_story_voiceover.wav = {story_dur:.3f}s)"
        )
        print("\n[Step 1/4] Preparing untouched 48kHz stereo Story voiceover track...")
        res = subprocess.run(
            [
                FFMPEG,
                "-y",
                "-i",
                str(master_story_wav),
                "-ar",
                "48000",
                "-ac",
                "2",
                "-c:a",
                "pcm_s16le",
                str(master_track),
            ],
            capture_output=True,
            text=True,
        )
        if res.returncode != 0:
            raise RuntimeError(f"Failed preparing Story master track: {res.stderr[-500:]}")
        master_track_dur = get_duration(master_track)
        print(f"-> Untouched Story audio track ready: {master_track_dur:.3f}s ({master_track.stat().st_size:,} bytes)")

        conformed_vid = out_dir / "final_no_voiceover_story.mp4"
        if args.fast_remix and conformed_vid.is_file() and conformed_vid.stat().st_size > 1_000_000:
            print(f"\n[Step 2/4] Fast-remix: reusing existing conformed video {conformed_vid.name} (-c:v copy)...")
            video_source_for_mux = conformed_vid
        else:
            print("\n[Step 2/4] Conforming video clip durations to natural Story voiceover (no audio speedup)...")
            video_source_for_mux = _fit_video_to_audio_timeline(
                final_no_vo=final_no_vo,
                edl=edl,
                timeline=timeline,
                temp_dir=temp_dir,
                out_video=conformed_vid,
            )
            print(f"-> Conformed video ready: {get_duration(video_source_for_mux):.3f}s ({video_source_for_mux.stat().st_size:,} bytes)")
    else:
        # Legacy video-driven mode (fits audio into fixed EDL video durations)
        curr_time = 0.0
        timeline = []
        for item in edl:
            num = item["scene_number"]
            rend_dur = (item["end_seconds"] - item["start_seconds"]) / item["playback_rate"]
            audio_path = audio_dir / f"scene-{num:03d}.mp3"
            if not audio_path.is_file():
                raise SystemExit(f"Missing audio file for scene {num}: {audio_path}")

            audio_dur = get_duration(audio_path)
            timeline.append({
                "scene_number": num,
                "start_time": curr_time,
                "end_time": curr_time + rend_dur,
                "rendered_duration": rend_dur,
                "audio_path": audio_path,
                "audio_duration": audio_dur,
            })
            curr_time += rend_dur

        print(f"Timeline calculated: {len(timeline)} scenes spanning {curr_time:.3f}s")
        concat_list = temp_dir / "concat_audio.txt"
        concat_lines = []

        print("\n[Step 1/4] Preparing per-scene padded audio segments...")
        for idx, item in enumerate(timeline, start=1):
            num = item["scene_number"]
            src_audio = item["audio_path"]
            dur = item["audio_duration"]
            rend = item["rendered_duration"]

            target_seg = temp_dir / f"seg-{num:03d}.wav"

            if dur > rend - 0.05:
                speed = min(1.35, max(1.0, dur / max(0.5, rend - 0.1)))
                filter_str = f"atempo={speed:.4f},apad=whole_dur={rend:.4f}"
            else:
                filter_str = f"apad=whole_dur={rend:.4f}"

            cmd = [
                FFMPEG, "-y", "-i", str(src_audio),
                "-filter_complex", f"[0:a]{filter_str}[a]",
                "-map", "[a]",
                "-t", f"{rend:.4f}",
                "-ar", "48000", "-ac", "2",
                str(target_seg)
            ]
            res = subprocess.run(cmd, capture_output=True, text=True)
            if res.returncode != 0:
                raise RuntimeError(f"Failed to pad audio for scene {num}: {res.stderr[-500:]}")

            concat_lines.append(f"file '{target_seg.resolve().as_posix()}'")
            if idx % 25 == 0 or idx == len(timeline):
                print(f"  Processed {idx}/{len(timeline)} scene audio segments...")

        concat_list.write_text("\n".join(concat_lines), encoding="utf-8")

        print("\n[Step 2/4] Concatenating full synchronized voiceover track...")
        concat_cmd = [
            FFMPEG, "-y", "-f", "concat", "-safe", "0",
            "-i", str(concat_list),
            "-c", "copy",
            str(master_track)
        ]
        res = subprocess.run(concat_cmd, capture_output=True, text=True)
        if res.returncode != 0:
            raise RuntimeError(f"Audio concatenation failed: {res.stderr[-500:]}")

        master_track_dur = get_duration(master_track)
        print(f"-> Master synchronized audio track created: {master_track_dur:.3f}s ({master_track.stat().st_size:,} bytes)")

    # Optional Step 2b: Mix curated SFX cues + auto-ducked dark horror BGM bed
    sfx_plan_path = Path(args.sfx_plan) if args.sfx_plan else (out_dir / "sfx_plan.json")
    sfx_cues: list[dict] = []
    if sfx_plan_path.is_file():
        raw_plan = json.loads(sfx_plan_path.read_text(encoding="utf-8"))
        sfx_cues = raw_plan.get("cues", raw_plan) if isinstance(raw_plan, dict) else list(raw_plan)

    bgm_track: Path | None = None
    if not args.no_bgm:
        if args.bgm:
            bgm_track = Path(args.bgm)
        else:
            bgm_track = resolve_default_bgm()

    if sfx_cues or bgm_track is not None:
        catalog = discover_sfx_catalog(DEFAULT_SFX_DIR)
        sfx_cues, catalog = materialize_generated_sfx_cues(sfx_cues, catalog=catalog)
        print(
            f"\n[Step 2b] Mixing {len(sfx_cues)} SFX cue(s)"
            + (f" + auto-ducked BGM ({bgm_track.name}, vol={args.bgm_volume:.2f})" if bgm_track else "")
            + "..."
        )
        mixed_track = out_dir / "master_synchronized_with_sfx_bgm.wav"
        mix_sfx_and_bgm_onto_track(
            master_track,
            timeline=timeline,
            sfx_cues=sfx_cues,
            catalog=catalog,
            output_wav=mixed_track,
            bgm_track=bgm_track,
            bgm_volume=args.bgm_volume,
            ffmpeg_path=FFMPEG,
        )
        mixed_track.replace(master_track)
        print(f"-> Master sound-designed track ready: {master_track.stat().st_size:,} bytes")

    # Step 3: Mux with final_no_voiceover.mp4 into output master
    print("\n[Step 3/4] Muxing master video with synchronized VoiceStudio voiceover...")
    master_vo = out_dir / args.output_name
    temp_vo = out_dir / f".tmp_{args.output_name}"

    mux_cmd = [
        FFMPEG, "-y",
        "-i", str(video_source_for_mux),
        "-i", str(master_track),
        "-map", "0:v:0",
        "-map", "1:a:0",
        "-c:v", "copy",
        "-c:a", "aac",
        "-b:a", "192k",
        "-ar", "48000",
        "-shortest",
        "-movflags", "+faststart",
        str(temp_vo)
    ]
    res = subprocess.run(mux_cmd, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"FFmpeg mux failed: {res.stderr[-1000:]}")

    temp_vo.replace(master_vo)
    master_vo_dur = get_duration(master_vo)
    print(f"-> Master video with VoiceStudio Voiceover written: {master_vo}")
    print(f"   Size: {master_vo.stat().st_size:,} bytes | Duration: {master_vo_dur:.2f}s")

    # Step 4: Restore all individual scene clips in clips/ (skip when --fast-remix)
    if not args.fast_remix:
        print("\n[Step 4/4] Restoring all individual scene clips with synchronized voiceover...")
        for idx, item in enumerate(timeline, start=1):
            num = item["scene_number"]
            dest_clip = clips_dir / f"scene-{num:03d}.mp4"
            start_t = item["start_time"]
            dur = item["rendered_duration"]

            # Slice video + synchronized audio directly from master_track so clips carry SFX + BGM too
            slice_cmd = [
                FFMPEG, "-y",
                "-ss", f"{start_t:.4f}",
                "-t", f"{dur:.4f}",
                "-i", str(video_source_for_mux),
                "-ss", f"{start_t:.4f}",
                "-t", f"{dur:.4f}",
                "-i", str(master_track),
                "-map", "0:v:0",
                "-map", "1:a:0",
                "-c:v", "copy",
                "-c:a", "aac",
                "-b:a", "192k",
                "-ar", "48000",
                "-shortest",
                "-movflags", "+faststart",
                str(dest_clip)
            ]
            res = subprocess.run(slice_cmd, capture_output=True, text=True)
            if res.returncode != 0:
                raise RuntimeError(f"Failed to slice scene clip {num}: {res.stderr[-500:]}")

            scene = scene_by_num.get(num)
            if scene:
                scene["video_path"] = str(dest_clip)
                scene["audio_duration_seconds"] = round(item["audio_duration"], 2)

            if idx % 25 == 0 or idx == len(timeline):
                print(f"  Restored {idx}/{len(timeline)} scene clips...")

    # Update DB storyboard
    repo.update_episode(episode_id, storyboard=scenes, output_path=str(master_vo))

    # Clean up temp files
    shutil.rmtree(temp_dir, ignore_errors=True)
    master_track.unlink(missing_ok=True)

    # Validate output
    errs = validate_generated_video(master_vo)
    if errs:
        raise RuntimeError(f"Master video validation errors: {errs}")

    # Volume detect check
    vol_out = subprocess.run([FFMPEG, "-i", str(master_vo), "-af", "volumedetect", "-f", "null", "-"], capture_output=True, text=True)
    mean_v = "unknown"
    max_v = "unknown"
    for line in vol_out.stderr.splitlines():
        if "mean_volume" in line:
            mean_v = line.split("mean_volume:")[1].strip()
        if "max_volume" in line:
            max_v = line.split("max_volume:")[1].strip()

    print("\n" + "=" * 70)
    print("      NIGHTMARE STUDIO - MASTER VOICEOVER SYNCHRONIZATION COMPLETE")
    print("=" * 70)
    print(f"Episode ID      : {episode_id}")
    print(f"Master Video    : {master_vo} ({master_vo.stat().st_size:,} bytes)")
    print(f"Duration        : {master_vo_dur:.2f}s (~{master_vo_dur/60:.1f} minutes)")
    print(f"Audio Mean Vol  : {mean_v} (Broadcast clear dialogue)")
    print(f"Audio Max Vol   : {max_v}")
    print(f"Total Clips     : {len(timeline)} in {clips_dir}")
    print(f"Total Time      : {time.time() - t0:.1f}s")
    print("=" * 70)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
