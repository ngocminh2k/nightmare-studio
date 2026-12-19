"""Reusable Horror Background Music (BGM) auto-ducking mixer (D-126).

Allows the Product Owner to drop reusable dark ambient / horror music tracks
(e.g., generated via Google Flow Music) into ``data/assets/music/`` and apply
them cleanly underneath any rendered episode with voice-driven sidechain ducking
and ZERO video re-encoding (``-c:v copy``).
"""

from __future__ import annotations

import subprocess
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BGM_DIR = REPO_ROOT / "data" / "assets" / "music"
AUDIO_EXTENSIONS = frozenset({".mp3", ".wav", ".m4a", ".flac", ".ogg"})


def discover_bgm_tracks(bgm_dir: Path = DEFAULT_BGM_DIR) -> list[Path]:
    """Return sorted reusable horror BGM audio files in ``bgm_dir``."""
    if not bgm_dir.is_dir():
        return []
    return sorted(p for p in bgm_dir.iterdir() if p.is_file() and p.suffix.lower() in AUDIO_EXTENSIONS)


def select_bgm_track(bgm_dir: Path = DEFAULT_BGM_DIR, *, index: int = 0) -> Path | None:
    """Deterministically pick a reusable BGM track by rotating index."""
    tracks = discover_bgm_tracks(bgm_dir)
    if not tracks:
        return None
    return tracks[index % len(tracks)]


def build_bgm_ducking_filtergraph(
    *,
    bgm_volume: float = 0.22,
    duck_threshold: float = 0.035,
    duck_ratio: float = 5.0,
    attack_ms: float = 25.0,
    release_ms: float = 350.0,
    fade_out_start: float | None = None,
    fade_out_duration: float = 4.0,
    lowpass_hz: int = 3600,
    normalize_bgm: bool = False,
) -> str:
    """Build an FFmpeg filtergraph that loops BGM and ducks it smoothly under voiceover.

    Input ``[0:a]`` is the episode voiceover+SFX mix; input ``[1:a]`` is the looped
    horror BGM track. Uses ``asplit`` + ``sidechaincompress`` so narration stays
    crystal-clear while eerie music rises naturally during pauses.
    """
    if not (0.0 < bgm_volume <= 1.0):
        raise ValueError(f"bgm_volume must be in (0.0, 1.0], got {bgm_volume!r}.")
    fade_clause = (
        f",afade=t=out:st={fade_out_start:.2f}:d={fade_out_duration:.2f}"
        if fade_out_start is not None and fade_out_start > 0
        else ""
    )
    norm_clause = "loudnorm=I=-18:TP=-1.5:LRA=11," if normalize_bgm else ""
    return (
        "[0:a]aformat=sample_rates=48000:channel_layouts=stereo,asplit=2[vo_main][vo_sc];"
        f"[1:a]aformat=sample_rates=48000:channel_layouts=stereo,"
        f"{norm_clause}highpass=f=45,lowpass=f={int(lowpass_hz)},volume={bgm_volume:.3f}{fade_clause}[bgm_shaped];"
        f"[bgm_shaped][vo_sc]sidechaincompress=threshold={duck_threshold}:ratio={duck_ratio}"
        f":attack={attack_ms}:release={release_ms}:makeup=1[bgm_ducked];"
        "[vo_main][bgm_ducked]amix=inputs=2:duration=first:normalize=0,"
        "alimiter=limit=0.90:attack=3:release=40[mix]"
    )


def apply_bgm_to_video(
    input_mp4: Path,
    bgm_track: Path,
    output_mp4: Path,
    *,
    bgm_volume: float = 0.22,
) -> Path:
    """Mix a looped horror BGM track under ``input_mp4`` with ``-c:v copy`` (fast, lossless video)."""
    probe = subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(input_mp4)],
        capture_output=True,
        text=True,
        check=True,
    )
    dur = float(probe.stdout.strip())
    fg = build_bgm_ducking_filtergraph(
        bgm_volume=bgm_volume,
        fade_out_start=max(0.0, dur - 4.0),
        fade_out_duration=4.0,
    )
    output_mp4.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-i",
            str(input_mp4),
            "-stream_loop",
            "-1",
            "-i",
            str(bgm_track),
            "-filter_complex",
            fg,
            "-map",
            "0:v:0",
            "-map",
            "[mix]",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-shortest",
            "-movflags",
            "+faststart",
            str(output_mp4),
        ],
        capture_output=True,
        check=True,
    )
    return output_mp4


def generate_starter_dark_drone(out_mp3: Path, *, duration_s: float = 90.0) -> Path:
    """Synthesize a seamless eerie minor-second dark horror drone loop for immediate testing."""
    out_mp3.parent.mkdir(parents=True, exist_ok=True)
    fc = (
        f"sine=frequency=55:duration={duration_s}:sample_rate=48000,volume=0.22[d1];"
        f"sine=frequency=58.27:duration={duration_s}:sample_rate=48000,volume=0.14[d2];"
        f"sine=frequency=110:duration={duration_s}:sample_rate=48000,tremolo=f=0.14:d=0.65,volume=0.08[d3];"
        f"sine=frequency=164.81:duration={duration_s}:sample_rate=48000,tremolo=f=0.18:d=0.80,volume=0.04[d4];"
        f"anoisesrc=color=brown:duration={duration_s}:sample_rate=48000,bandpass=f=220:width_type=q:w=1.2,volume=0.08[w];"
        f"[d1][d2][d3][d4][w]amix=inputs=5:duration=first:normalize=0,"
        f"lowpass=f=1800,afade=t=in:d=3.0,afade=t=out:st={max(1.0, duration_s - 3.0):.2f}:d=3.0[out]"
    )
    subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-filter_complex",
            fc,
            "-map",
            "[out]",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "192k",
            "-ar",
            "48000",
            "-ac",
            "2",
            str(out_mp3),
        ],
        capture_output=True,
        check=True,
    )
    return out_mp3
