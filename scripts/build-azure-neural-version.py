"""Build a second master video keeping the EXACT SAME rendered Mode B video clips,
swapping ONLY the voiceover track to Azure AI Speech Neural REST TTS (+ warm DSP + SFX + subtitles).

Prerequisites in `.env` (no hardcoded secrets):
  AZURE_SPEECH_KEY=<your-azure-speech-key>
  AZURE_SPEECH_REGION=<your-azure-region, e.g. eastus or southeastasia>

Usage:
  python scripts/build-azure-neural-version.py --episode-id c1e5eb5a-380b-4b33-bbea-6787d1a4ac66
  python scripts/build-azure-neural-version.py --episode-id <id> --voice en-US-AndrewMultilingualNeural
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from xml.sax.saxutils import escape as xml_escape

PROJECT_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(PROJECT_ROOT))

from app.mode_b import ffmpeg_video_encode_args  # noqa: E402

WARM_DSP = (
    "highpass=f=60,"
    "equalizer=f=250:t=q:w=1:g=3,"
    "equalizer=f=1500:t=q:w=1:g=1,"
    "equalizer=f=4000:t=q:w=1:g=-1,"
    "acompressor=threshold=-18dB:ratio=2:attack=10:release=150:makeup=1.5,"
    "alimiter=limit=0.85:attack=5:release=50"
)

#: Voices that support mstts:express-as horror/whispering styles on Azure Speech Neural.
STYLE_CAPABLE_VOICES = frozenset({"en-US-DavisNeural", "en-US-JasonNeural", "en-US-TonyNeural"})
WHISPER_BEATS = frozenset({"horror", "terror", "dread", "uncanny"})


def load_dotenv_safe(env_path: Path) -> None:
    if not env_path.is_file():
        return
    for raw in env_path.read_text(encoding="utf-8-sig").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        os.environ.setdefault(k.strip(), v.strip().strip('"').strip("'"))


def resolve_azure_credentials() -> tuple[str, str]:
    """Read AZURE_SPEECH_KEY and AZURE_SPEECH_REGION from environment.
    Fails loud — NEVER falls back to silence or pink noise (AGENTS §4.1)."""
    key = os.environ.get("AZURE_SPEECH_KEY", "").strip()
    region = os.environ.get("AZURE_SPEECH_REGION", "").strip()
    if not key or not region:
        missing = [name for name, val in (("AZURE_SPEECH_KEY", key), ("AZURE_SPEECH_REGION", region)) if not val]
        raise RuntimeError(
            f"Missing Azure AI Speech credentials ({', '.join(missing)}). "
            "Add AZURE_SPEECH_KEY and AZURE_SPEECH_REGION to .env before running."
        )
    return key, region


def build_ssml(
    text: str,
    *,
    voice: str = "en-US-DavisNeural",
    rate: str = "-10%",
    pitch: str = "-6%",
    beat: str = "tension",
) -> str:
    """Build valid W3C SSML 1.0 payload for Azure AI Speech Neural REST endpoint."""
    safe_text = xml_escape(text.strip())
    if not safe_text:
        raise ValueError("Narration text cannot be empty")
    lang = "-".join(voice.split("-")[:2]) if "-" in voice else "en-US"
    inner = f'<prosody rate="{xml_escape(rate)}" pitch="{xml_escape(pitch)}">{safe_text}</prosody>'
    if voice in STYLE_CAPABLE_VOICES:
        if beat in WHISPER_BEATS:
            inner = f'<mstts:express-as style="whispering" styledegree="0.85">{inner}</mstts:express-as>'
        elif beat in {"shock", "action"}:
            inner = f'<mstts:express-as style="terrified" styledegree="0.75">{inner}</mstts:express-as>'
        else:
            inner = f'<mstts:express-as style="sad" styledegree="0.55">{inner}</mstts:express-as>'
    return (
        f'<speak version="1.0" xmlns="http://www.w3.org/2001/10/synthesis" '
        f'xmlns:mstts="https://www.w3.org/2001/mstts" xml:lang="{xml_escape(lang)}">'
        f'<voice name="{xml_escape(voice)}">{inner}</voice>'
        f"</speak>"
    )


def compute_atempo_for_slot(audio_duration: float, clip_duration: float, lead_in_s: float = 0.18) -> float:
    """Return an FFmpeg atempo multiplier strictly clamped to [1.0, 1.35] (AGENTS §6)
    so the swapped voiceover fits cleanly inside the existing rendered video clip."""
    available = max(0.8, clip_duration - lead_in_s - 0.12)
    if audio_duration <= available:
        return 1.0
    needed = audio_duration / available
    return round(min(1.35, max(1.0, needed)), 4)


def ffprobe_duration(path: Path) -> float:
    res = subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(path)],
        capture_output=True,
        text=True,
        check=True,
    )
    return float(res.stdout.strip())


def synth_azure_scene(
    text: str,
    out_mp3: Path,
    *,
    key: str,
    region: str,
    voice: str,
    rate: str,
    pitch: str,
    beat: str,
    apply_warm_dsp: bool = True,
) -> float:
    if out_mp3.is_file() and out_mp3.stat().st_size > 2000:
        try:
            dur = ffprobe_duration(out_mp3)
            if dur >= 0.8:
                return dur
        except Exception:
            pass

    ssml = build_ssml(text, voice=voice, rate=rate, pitch=pitch, beat=beat)
    endpoint = f"https://{region}.tts.speech.microsoft.com/cognitiveservices/v1"
    raw_mp3 = out_mp3.with_suffix(".raw.mp3")
    last_err: Exception | None = None

    for attempt in range(1, 4):
        try:
            req = Request(
                endpoint,
                data=ssml.encode("utf-8"),
                headers={
                    "Ocp-Apim-Subscription-Key": key,
                    "Content-Type": "application/ssml+xml",
                    "X-Microsoft-OutputFormat": "audio-48khz-192kbitrate-mono-mp3",
                    "User-Agent": "NightmareStudio/1.0",
                },
                method="POST",
            )
            with urlopen(req, timeout=60) as resp:
                audio_bytes = resp.read()
            if len(audio_bytes) < 1000:
                raise RuntimeError(f"Azure Speech returned tiny audio payload ({len(audio_bytes)} bytes)")
            raw_mp3.write_bytes(audio_bytes)

            af = WARM_DSP if apply_warm_dsp else "anull"
            subprocess.run(
                [
                    "ffmpeg", "-y", "-i", str(raw_mp3),
                    "-af", af,
                    "-c:a", "libmp3lame", "-ar", "48000", "-ac", "2", "-b:a", "192k",
                    str(out_mp3),
                ],
                capture_output=True,
                check=True,
            )
            raw_mp3.unlink(missing_ok=True)
            return ffprobe_duration(out_mp3)
        except HTTPError as exc:
            detail = exc.read().decode("utf-8", errors="replace")[:240]
            last_err = RuntimeError(f"Azure Speech HTTP {exc.code}: {detail}")
            if exc.code in (401, 403):
                raise last_err from exc
            time.sleep(2.5 * attempt)
        except Exception as exc:
            last_err = exc
            time.sleep(2.5 * attempt)

    raise RuntimeError(f"Azure Speech synthesis failed after 3 attempts: {last_err}")


def mix_azure_with_sfx(
    voice_mp3: Path,
    clip_dur: float,
    sfx_kind: str,
    atempo: float,
    out_m4a: Path,
) -> None:
    if out_m4a.is_file() and out_m4a.stat().st_size > 2000:
        return
    tempo_filter = f"atempo={atempo:.4f}," if atempo > 1.001 else ""
    vo = (
        f"[0:a]{tempo_filter}adelay=180|180,apad=whole_dur={clip_dur:.3f},"
        f"aformat=sample_rates=48000:channel_layouts=stereo[vo];"
    )
    amb = (
        f"anoisesrc=color=brown:duration={clip_dur:.3f}:sample_rate=48000,"
        f"lowpass=f=140,volume=0.032,aformat=sample_rates=48000:channel_layouts=stereo[amb];"
    )

    extra_filters = ""
    mix_inputs = "[vo][amb]"
    n_inputs = 2

    if sfx_kind == "door_rip":
        p1, p2, p3 = int(clip_dur * 200), int(clip_dur * 440), int(clip_dur * 660)
        extra_filters = (
            f"sine=frequency=68:duration=0.22:sample_rate=48000,afade=t=in:d=0.004,afade=t=out:st=0.02:d=0.20,"
            f"volume=0.42,adelay={p1}|{p1},apad=whole_dur={clip_dur:.3f}[s1];"
            f"anoisesrc=color=white:duration=0.20:sample_rate=48000,bandpass=f=900:width_type=q:w=0.8,"
            f"afade=t=in:d=0.004,afade=t=out:st=0.02:d=0.18,volume=0.38,adelay={p2}|{p2},apad=whole_dur={clip_dur:.3f}[s2];"
            f"sine=frequency=54:duration=0.36:sample_rate=48000,afade=t=in:d=0.005,afade=t=out:st=0.04:d=0.32,"
            f"volume=0.46,adelay={p3}|{p3},apad=whole_dur={clip_dur:.3f}[s3];"
        )
        mix_inputs += "[s1][s2][s3]"
        n_inputs += 3
    elif sfx_kind == "bell_toll":
        t_ms = int(clip_dur * 420)
        extra_filters = (
            f"sine=frequency=110:duration=2.4:sample_rate=48000,afade=t=in:d=0.01,afade=t=out:st=0.15:d=2.25,"
            f"volume=0.20,adelay={t_ms}|{t_ms},apad=whole_dur={clip_dur:.3f}[s1];"
            f"sine=frequency=262:duration=1.8:sample_rate=48000,afade=t=in:d=0.01,afade=t=out:st=0.10:d=1.70,"
            f"volume=0.10,adelay={t_ms}|{t_ms},apad=whole_dur={clip_dur:.3f}[s2];"
        )
        mix_inputs += "[s1][s2]"
        n_inputs += 2
    elif sfx_kind == "clock_tick":
        ticks = []
        for k, sec in enumerate((0.6, 1.8, 3.0, 4.2)):
            if sec < clip_dur - 0.2:
                ms = int(sec * 1000)
                freq = 1400 if k % 2 == 0 else 980
                extra_filters += (
                    f"sine=frequency={freq}:duration=0.045:sample_rate=48000,"
                    f"afade=t=in:d=0.002,afade=t=out:st=0.008:d=0.037,volume=0.15,"
                    f"adelay={ms}|{ms},apad=whole_dur={clip_dur:.3f}[t{k}];"
                )
                ticks.append(f"[t{k}]")
        mix_inputs += "".join(ticks)
        n_inputs += len(ticks)
    elif sfx_kind == "low_swell":
        extra_filters = (
            f"sine=frequency=58:duration={clip_dur:.3f}:sample_rate=48000,"
            f"afade=t=in:d={clip_dur*0.45:.2f},afade=t=out:st={clip_dur*0.65:.2f}:d={clip_dur*0.35:.2f},"
            f"volume=0.13[s1];"
        )
        mix_inputs += "[s1]"
        n_inputs += 1
    elif sfx_kind == "sting":
        t_ms = int(clip_dur * 480)
        extra_filters = (
            f"sine=frequency=82:duration=1.4:sample_rate=48000,afade=t=in:d=0.02,afade=t=out:st=0.12:d=1.28,"
            f"volume=0.24,adelay={t_ms}|{t_ms},apad=whole_dur={clip_dur:.3f}[s1];"
            f"sine=frequency=311:duration=1.1:sample_rate=48000,afade=t=in:d=0.02,afade=t=out:st=0.08:d=1.02,"
            f"volume=0.08,adelay={t_ms}|{t_ms},apad=whole_dur={clip_dur:.3f}[s2];"
        )
        mix_inputs += "[s1][s2]"
        n_inputs += 2

    fc = (
        f"{vo}{amb}{extra_filters}{mix_inputs}"
        f"amix=inputs={n_inputs}:duration=first:normalize=0,alimiter=limit=0.90:attack=3:release=40[mix]"
    )
    subprocess.run(
        [
            "ffmpeg", "-y", "-i", str(voice_mp3),
            "-filter_complex", fc, "-map", "[mix]",
            "-c:a", "aac", "-b:a", "192k", "-ar", "48000", "-ac", "2",
            "-t", f"{clip_dur:.3f}", str(out_m4a),
        ],
        capture_output=True,
        check=True,
    )


def format_srt_time(seconds: float) -> str:
    ms = int(round(max(0.0, seconds) * 1000))
    h, rem = divmod(ms, 3600_000)
    m, rem = divmod(rem, 60_000)
    s, ms_part = divmod(rem, 1000)
    return f"{h:02d}:{m:02d}:{s:02d},{ms_part:03d}"


def format_ass_time(seconds: float) -> str:
    cs = int(round(max(0.0, seconds) * 100))
    h, rem = divmod(cs, 3600_00)
    m, rem = divmod(rem, 60_00)
    s, cs_part = divmod(rem, 100)
    return f"{h:d}:{m:02d}:{s:02d}.{cs_part:02d}"


def split_caption_phrases(text: str) -> list[str]:
    sentences = [s.strip() for s in re.split(r"(?<=[.!?])\s+", text.strip()) if s.strip()]
    if len(sentences) >= 2:
        return sentences
    words = text.strip().split()
    if len(words) <= 10:
        return [text.strip()]
    mid = len(words) // 2
    return [" ".join(words[:mid]), " ".join(words[mid:])]


def write_subtitles(timeline: list[dict], srt_path: Path, ass_path: Path) -> int:
    srt_blocks: list[str] = []
    ass_events: list[str] = []
    cue_idx = 1
    for entry in timeline:
        start = entry["start_time"] + 0.18
        speech_dur = min(entry["effective_audio_duration"], max(1.0, entry["clip_duration"] - 0.25))
        phrases = split_caption_phrases(entry["narration"])
        total_chars = max(1, sum(len(p) for p in phrases))
        cursor = start
        for p in phrases:
            seg_dur = max(1.0, speech_dur * (len(p) / total_chars))
            end = min(entry["end_time"] - 0.06, cursor + seg_dur)
            if end <= cursor + 0.35:
                end = min(entry["end_time"], cursor + 0.85)
            srt_blocks.append(f"{cue_idx}\n{format_srt_time(cursor)} --> {format_srt_time(end)}\n{p}\n")
            safe_p = p.replace("\\", "\\\\").replace("{", "\\{").replace("}", "\\}")
            ass_events.append(f"Dialogue: 0,{format_ass_time(cursor)},{format_ass_time(end)},Default,,0,0,0,,{safe_p}")
            cue_idx += 1
            cursor = end + 0.03
    srt_path.write_text("\n".join(srt_blocks), encoding="utf-8")
    ass_header = """[Script Info]
Title: Nightmare Studio Mode B (Azure AI Speech Neural)
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080
WrapStyle: 2
ScaledBorderAndShadow: yes

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Georgia,46,&H00F4EFE2,&H000000FF,&H0008080D,&HB006070B,0,0,0,0,100,100,0.4,0,3,2.5,0,2,120,120,54,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
"""
    ass_path.write_text(ass_header + "\n".join(ass_events) + "\n", encoding="utf-8")
    return cue_idx - 1


def chunked_concat(clips: list[Path], out_mp4: Path, tmp_dir: Path, chunk_size: int = 24) -> None:
    tmp_dir.mkdir(parents=True, exist_ok=True)
    chunk_files: list[Path] = []
    for idx in range(0, len(clips), chunk_size):
        batch = clips[idx : idx + chunk_size]
        c_idx = idx // chunk_size + 1
        c_list = tmp_dir / f"chunk_{c_idx:02d}.txt"
        c_out = tmp_dir / f"chunk_{c_idx:02d}.mp4"
        c_list.write_text("\n".join(f"file '{p.resolve().as_posix()}'" for p in batch) + "\n", encoding="utf-8")
        subprocess.run(
            ["ffmpeg", "-y", "-f", "concat", "-safe", "0", "-i", str(c_list), "-c", "copy", str(c_out)],
            capture_output=True,
            check=True,
        )
        chunk_files.append(c_out)
    final_list = tmp_dir / "chunks_all.txt"
    final_list.write_text("\n".join(f"file '{p.resolve().as_posix()}'" for p in chunk_files) + "\n", encoding="utf-8")
    subprocess.run(
        ["ffmpeg", "-y", "-f", "concat", "-safe", "0", "-i", str(final_list), "-c", "copy", str(out_mp4)],
        capture_output=True,
        check=True,
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Swap Mode B episode voiceover to Azure AI Speech Neural")
    parser.add_argument("--episode-id", required=True, help="Existing Mode B episode UUID in data/outputs/")
    parser.add_argument("--voice", default="en-US-DavisNeural", help="Azure Neural voice short name")
    parser.add_argument("--rate", default="-10%", help="SSML prosody rate (default -10%)")
    parser.add_argument("--pitch", default="-6%", help="SSML prosody pitch (default -6%)")
    parser.add_argument("--no-warm-dsp", action="store_true", help="Disable warm broadcast DSP chain")
    args = parser.parse_args()

    load_dotenv_safe(PROJECT_ROOT / ".env")
    key, region = resolve_azure_credentials()

    out_dir = PROJECT_ROOT / "data" / "outputs" / args.episode_id
    timeline_path = out_dir / "timeline.json"
    clips_dir = out_dir / "clips"
    if not timeline_path.is_file():
        raise SystemExit(f"Missing timeline.json in {out_dir}. Run the mrkane Mode B episode build first.")

    orig_timeline = json.loads(timeline_path.read_text(encoding="utf-8"))
    az_audio_dir = out_dir / "audio_azure"
    az_mixed_dir = out_dir / "audio_azure_mixed"
    az_voiced_dir = out_dir / "clips_voiced_azure"
    for d in (az_audio_dir, az_mixed_dir, az_voiced_dir):
        d.mkdir(parents=True, exist_ok=True)

    print(f"=== Azure AI Speech Neural Voice Swap ({args.voice}, region={region}) ===", flush=True)
    print(f"Episode: {args.episode_id} | Reusing {len(orig_timeline)} rendered Mode B clips (0 re-renders)", flush=True)

    az_timeline: list[dict] = []
    az_clips: list[Path] = []
    cursor = 0.0
    t0 = time.time()

    for idx, item in enumerate(orig_timeline, start=1):
        num = int(item["scene_number"])
        clip_mp4 = clips_dir / f"scene-{num:03d}.mp4"
        if not clip_mp4.is_file():
            raise SystemExit(f"Missing rendered visual clip: {clip_mp4}")

        clip_dur = ffprobe_duration(clip_mp4)
        az_mp3 = az_audio_dir / f"scene-{num:03d}.mp3"
        az_dur = synth_azure_scene(
            item["narration"],
            az_mp3,
            key=key,
            region=region,
            voice=args.voice,
            rate=args.rate,
            pitch=args.pitch,
            beat=item.get("beat", "dread"),
            apply_warm_dsp=not args.no_warm_dsp,
        )
        atempo = compute_atempo_for_slot(az_dur, clip_dur)
        eff_dur = az_dur / atempo

        mixed_m4a = az_mixed_dir / f"scene-{num:03d}-mix.m4a"
        mix_azure_with_sfx(az_mp3, clip_dur, item.get("sfx", "ambient"), atempo, mixed_m4a)

        voiced_mp4 = az_voiced_dir / f"scene-{num:03d}.mp4"
        if not (voiced_mp4.is_file() and voiced_mp4.stat().st_size > 10_000):
            subprocess.run(
                [
                    "ffmpeg", "-y", "-i", str(clip_mp4), "-i", str(mixed_m4a),
                    "-map", "0:v:0", "-map", "1:a:0",
                    *ffmpeg_video_encode_args(crf=18),
                    "-c:a", "aac", "-b:a", "192k", "-ar", "48000",
                    "-t", f"{clip_dur:.3f}", "-movflags", "+faststart",
                    str(voiced_mp4),
                ],
                capture_output=True,
                check=True,
            )
        real_dur = ffprobe_duration(voiced_mp4)
        az_clips.append(voiced_mp4)
        az_timeline.append(
            {
                "scene_number": num,
                "start_time": round(cursor, 4),
                "end_time": round(cursor + real_dur, 4),
                "clip_duration": round(real_dur, 4),
                "audio_duration": round(az_dur, 4),
                "effective_audio_duration": round(eff_dur, 4),
                "atempo": atempo,
                "narration": item["narration"],
            }
        )
        cursor += real_dur
        if idx == 1 or idx % 15 == 0 or idx == len(orig_timeline):
            print(
                f"  [{idx:03d}/{len(orig_timeline)}] scene-{num:03d} azure={az_dur:.2f}s clip={clip_dur:.2f}s "
                f"atempo={atempo:.2f}x ({time.time() - t0:.1f}s)",
                flush=True,
            )

    master_no_subs = out_dir / "final_master_azure_neural_no_subs.mp4"
    chunked_concat(az_clips, master_no_subs, out_dir / "_concat_azure_tmp", chunk_size=24)

    srt_path = out_dir / "subtitles_azure.srt"
    ass_path = out_dir / "subtitles_azure.ass"
    cues = write_subtitles(az_timeline, srt_path, ass_path)

    master_final = out_dir / "final_master_azure_neural.mp4"
    subprocess.run(
        [
            "ffmpeg", "-y", "-i", master_no_subs.name,
            "-vf", f"ass={ass_path.name}",
            *ffmpeg_video_encode_args(crf=18),
            "-c:a", "copy", "-movflags", "+faststart",
            master_final.name,
        ],
        cwd=str(out_dir),
        capture_output=True,
        check=True,
    )
    final_dur = ffprobe_duration(master_final)
    size_mb = master_final.stat().st_size / (1024 * 1024)
    print(
        f"COMPLETE! Azure Neural master={master_final} | duration={final_dur:.2f}s ({final_dur/60:.2f} min) "
        f"| size={size_mb:.1f} MB | cues={cues} | elapsed={time.time()-t0:.1f}s",
        flush=True,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
