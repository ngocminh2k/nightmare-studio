"""LLM Story Markup + VoiceStudio Story TTS generator for Nightmare Studio.

Pipeline per episode:
1. Uses text LLM (`minh` via 9Router) to annotate storyboard narrations with native
   VoiceStudio Story markup (`[voice:...]`, `[emotion:...]`, `[pause Xs]`, `[slow]`,
   `[fast]`, `[emphasis]`, `[spell]`, `[sigh]`, `[laughter]`, `[breath]`) while keeping
   every spoken word faithful to the original script.
2. Packs consecutive scenes into complete-sentence chunks <= `--max-chars` (default 1000).
3. Synthesizes each chunk via VoiceStudio `POST /audiobook/preview` + `GET /audio/...`
   using the upgraded `mrkane_v2` (`mrkane.ovsvoice`) profile on CUDA/LAN VoiceStudio.
4. Transcribes each rendered chunk with VoiceStudio Whisper word timestamps to slice
   exact per-scene `audio_story/scene-NNN.mp3` AND concatenates `master_story_voiceover.wav`.
5. Optionally invokes `scripts/build-master-voiceover-sync.py` to mux SFX + auto-ducked BGM
   into `final_master_with_voiceover_story.mp4`.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import httpx

project_root = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(project_root))

from dotenv import load_dotenv  # noqa: E402

load_dotenv(project_root / ".env")

from app.audio import parse_voicestudio_endpoint  # noqa: E402
from app.mode_c import GeminiBridge  # noqa: E402
from app.platform.registry import ProviderRegistry  # noqa: E402
from app.repository import StudioRepository  # noqa: E402
from app.story_tts import (  # noqa: E402
    align_chunk_scenes_from_words,
    annotate_scenes_story_markup,
    pack_story_chunks,
    render_story_chunk,
    slice_chunk_to_scene_audios,
    transcribe_chunk_words,
)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Generate VoiceStudio Story TTS with LLM markup.")
    parser.add_argument("--episode-id", default=os.environ.get("NIGHTMARE_EPISODE_ID", ""))
    parser.add_argument("--url", default="", help="VoiceStudio base URL (optionally with ?pin=XXXXXX).")
    parser.add_argument("--tts-host", default="http://192.168.1.74:3901")
    parser.add_argument("--tts-pin-file", default="", help="Optional file containing 6-digit VoiceStudio LAN PIN.")
    parser.add_argument("--voice", default=os.environ.get("NIGHTMARE_STORY_VOICE", "mrkane_v2"))
    parser.add_argument("--max-chars", type=int, default=1000)
    parser.add_argument("--batch-size", type=int, default=14)
    parser.add_argument("--force-markup", action="store_true")
    parser.add_argument("--no-sync", action="store_true")
    parser.add_argument("--output-name", default="final_master_with_voiceover_story.mp4")
    return parser.parse_args()


def _resolve_endpoint(args: argparse.Namespace) -> tuple[str, dict[str, str]]:
    raw = args.url.strip()
    if not raw and args.tts_pin_file and Path(args.tts_pin_file).is_file():
        pin = Path(args.tts_pin_file).read_text(encoding="utf-8").strip()
        raw = pin if "pin=" in pin else f"{args.tts_host.rstrip('/')}/?pin={pin}"
    if not raw:
        raw = os.environ.get("NIGHTMARE_VOICE_STUDIO_URL", "http://127.0.0.1:3900")
    return parse_voicestudio_endpoint(raw)


def _resolve_voice_id(base_url: str, headers: dict[str, str], preferred: str) -> str:
    resp = httpx.get(f"{base_url}/profiles", headers=headers, timeout=15.0)
    resp.raise_for_status()
    raw = resp.json()
    items = raw if isinstance(raw, list) else raw.get("profiles", [])
    pref_low = preferred.strip().lower()
    # Exact id match
    for p in items:
        if str(p.get("id") or "").lower() == pref_low:
            return str(p["id"])
    # Exact name match (prefer preferred, then fallback mrkane)
    for target in (pref_low, "mrkane_v2", "mrkane"):
        for p in items:
            if str(p.get("name") or "").strip().lower() == target:
                return str(p["id"])
    raise RuntimeError(f"Voice '{preferred}' not found on {base_url}. Available: {[p.get('name') for p in items]}")


def _concat_wavs(wavs: list[Path], out_wav: Path) -> Path:
    list_file = out_wav.parent / "_story_concat.txt"
    lines = [f"file '{p.resolve().as_posix()}'" for p in wavs]
    list_file.write_text("\n".join(lines) + "\n", encoding="utf-8")
    subprocess.run(
        [
            "ffmpeg",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            str(list_file),
            "-c:a",
            "pcm_s16le",
            "-ar",
            "24000",
            "-ac",
            "1",
            str(out_wav),
        ],
        check=True,
        capture_output=True,
    )
    list_file.unlink(missing_ok=True)
    return out_wav


def main() -> int:
    args = parse_args()
    episode_id = args.episode_id.strip()
    if not episode_id:
        raise SystemExit("Provide --episode-id or NIGHTMARE_EPISODE_ID.")

    repo = StudioRepository(project_root / "data" / "studio.db")
    episode = repo.get_episode(episode_id)
    if not episode:
        raise SystemExit(f"Episode not found: {episode_id}")

    scenes = episode.get("storyboard") or []
    if not scenes:
        raise SystemExit(f"Episode {episode_id} has no storyboard scenes.")

    out_dir = (project_root / "data" / "outputs" / episode_id).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    chunks_dir = out_dir / "story_chunks"
    audio_story_dir = out_dir / "audio_story"
    chunks_dir.mkdir(parents=True, exist_ok=True)
    audio_story_dir.mkdir(parents=True, exist_ok=True)

    # 1. LLM Story markup annotation (resumable)
    markup_path = out_dir / "story_voice_markup.json"
    annotated: list[dict[str, Any]] = []
    if markup_path.is_file() and not args.force_markup:
        saved = json.loads(markup_path.read_text(encoding="utf-8"))
        saved_scenes = saved.get("scenes") if isinstance(saved, dict) else saved
        if isinstance(saved_scenes, list) and len(saved_scenes) == len(scenes):
            annotated = saved_scenes
            print(f"[1/4] Reusing cached LLM Story markup ({len(annotated)} scenes): {markup_path}", flush=True)

    if not annotated:
        print(f"[1/4] Authoring VoiceStudio Story markup via LLM (minh) for {len(scenes)} scenes...", flush=True)
        t0 = time.time()
        registry = ProviderRegistry()
        bridge = GeminiBridge(
            registry.adapter("gemini"),
            repository=repo,
            episode_id=episode_id,
            project_id=str(episode.get("project_id") or ""),
            text_adapter=registry.adapter("router_text"),
        )
        acting_plan = repo.get_acting_direction(episode_id) or {}
        annotated = annotate_scenes_story_markup(
            bridge,
            title=str(episode.get("title") or "Untitled"),
            scenes=scenes,
            acting_plan=acting_plan,
            batch_size=args.batch_size,
        )
        markup_path.write_text(
            json.dumps({"episode_id": episode_id, "scenes": annotated}, indent=2, ensure_ascii=False),
            encoding="utf-8",
        )
        print(f"  LLM Story markup complete in {time.time() - t0:.1f}s -> {markup_path}", flush=True)

    # 2. Pack <= max_chars complete-sentence chunks
    chunks = pack_story_chunks(annotated, title=str(episode.get("title") or "Episode"), max_chars=args.max_chars)
    (out_dir / "story_script.txt").write_text(
        "\n\n---\n\n".join(c.text for c in chunks),
        encoding="utf-8",
    )
    (out_dir / "story_chunks.json").write_text(
        json.dumps(
            [
                {"index": c.index, "scene_numbers": c.scene_numbers, "chars": len(c.text), "text": c.text}
                for c in chunks
            ],
            indent=2,
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    print(f"[2/4] Packed {len(scenes)} scenes into {len(chunks)} complete-sentence chunks (<= {args.max_chars} chars).", flush=True)

    # 3. Synthesize each chunk on VoiceStudio + Whisper word-align into per-scene MP3s
    base_url, headers = _resolve_endpoint(args)
    health = httpx.get(f"{base_url}/health", headers=headers, timeout=15.0).json()
    voice_id = _resolve_voice_id(base_url, headers, args.voice)
    print(
        f"[3/4] Synthesizing {len(chunks)} Story chunks on {base_url} "
        f"({health.get('engine')} / {health.get('device')}, voice={args.voice} -> {voice_id})...",
        flush=True,
    )

    chunk_wavs: list[Path] = []
    all_alignments: list[dict[str, Any]] = []
    t_syn = time.time()
    for chunk in chunks:
        wav_path = (chunks_dir / f"chunk-{chunk.index:03d}.wav").resolve()
        t_c = time.time()
        res = render_story_chunk(
            chunk,
            base_url=base_url,
            voice_id=voice_id,
            output_path=wav_path,
            headers=headers,
            emo_text="Speak in a low, haunting, cinematic late-night horror storyteller voice with natural dramatic pacing.",
        )
        chunk_wavs.append(wav_path)
        dur = float(res["duration_s"])
        tag = "cached" if res["reused"] else f"{time.time() - t_c:.1f}s"

        # Align chunk scenes via VoiceStudio Whisper word timestamps
        words = transcribe_chunk_words(wav_path, base_url=base_url, headers=headers)
        spans = align_chunk_scenes_from_words(chunk.scenes, words=words, total_duration_s=dur)
        slice_chunk_to_scene_audios(wav_path, spans, audio_dir=audio_story_dir)
        all_alignments.append({"chunk": chunk.index, "duration_s": dur, "word_count": len(words), "spans": spans})
        print(
            f"  [{chunk.index:02d}/{len(chunks):02d}] scenes {chunk.scene_numbers[0]:03d}-{chunk.scene_numbers[-1]:03d} "
            f"({len(chunk.text)} chars -> {dur:.1f}s, {tag}, {len(words)} aligned words)",
            flush=True,
        )

    master_story_wav = _concat_wavs(chunk_wavs, (out_dir / "master_story_voiceover.wav").resolve())
    (out_dir / "story_alignment.json").write_text(
        json.dumps({"episode_id": episode_id, "chunks": all_alignments}, indent=2, ensure_ascii=False),
        encoding="utf-8",
    )
    print(
        f"  All {len(chunks)} Story chunks done in {time.time() - t_syn:.1f}s -> {master_story_wav} "
        f"({master_story_wav.stat().st_size:,} B)",
        flush=True,
    )

    # 4. Sync with video + SFX + auto-ducked horror BGM
    if not args.no_sync and (out_dir / "final_no_voiceover.mp4").is_file():
        print(f"[4/4] Syncing Story voiceover + SFX + BGM -> {args.output_name}...", flush=True)
        sync_res = subprocess.run(
            [
                sys.executable,
                str(project_root / "scripts" / "build-master-voiceover-sync.py"),
                "--episode-id",
                episode_id,
                "--audio-dir",
                "audio_story",
                "--output-name",
                args.output_name,
            ],
            check=False,
        )
        if sync_res.returncode != 0:
            raise SystemExit(f"build-master-voiceover-sync.py failed (rc={sync_res.returncode})")
    else:
        print("[4/4] Skipping master video sync (--no-sync or final_no_voiceover.mp4 absent).", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
