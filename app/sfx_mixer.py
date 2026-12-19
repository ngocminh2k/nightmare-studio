"""Reusable SFX catalog discovery, LLM cue planning, and master audio mixing.

Keeps all binary SFX assets in ``data/assets/sfx/`` (gitignored alongside
``data/assets/music/`` from :mod:`app.bgm`).  Zero content keywords live in
Python (D-96): the LLM selects exact SFX cues from the discovered catalog
based on each scene's narration and acting direction.
"""

from __future__ import annotations

import base64
import hashlib
import json
import logging
import os
import re
import shutil
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Mapping, Sequence
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

from .bgm import DEFAULT_BGM_DIR, build_bgm_ducking_filtergraph, discover_bgm_tracks

LOGGER = logging.getLogger("nightmare_studio.sfx_mixer")

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_SFX_DIR = REPO_ROOT / "data" / "assets" / "sfx"
DEFAULT_VOICE_STUDIO_URL = os.environ.get("NIGHTMARE_VOICE_STUDIO_URL", "http://127.0.0.1:3900").rstrip("/")
AUDIO_EXTENSIONS = frozenset({".mp3", ".wav", ".ogg", ".flac", ".m4a"})

SFX_PLAN_SCHEMA: dict[str, Any] = {
    "type": "OBJECT",
    "properties": {
        "cues": {
            "type": "ARRAY",
            "items": {
                "type": "OBJECT",
                "properties": {
                    "scene_number": {"type": "INTEGER"},
                    "sfx_id": {"type": "STRING"},
                    "generate_prompt": {"type": "STRING"},
                    "offset_s": {"type": "NUMBER"},
                    "volume": {"type": "NUMBER"},
                    "max_duration_s": {"type": "NUMBER"},
                    "reason": {"type": "STRING"},
                },
                "required": ["scene_number", "sfx_id"],
            },
        }
    },
    "required": ["cues"],
}

_SLUG_RE = re.compile(r"[^a-z0-9]+")


def _slugify(text: str) -> str:
    slug = _SLUG_RE.sub("_", text.lower()).strip("_")
    return slug[:64] or "sfx"


def discover_sfx_catalog(sfx_dir: Path = DEFAULT_SFX_DIR) -> list[dict[str, str]]:
    """Scan ``sfx_dir`` recursively and return a sorted, deterministic SFX catalog."""
    root = Path(sfx_dir)
    if not root.is_dir():
        return []

    files = sorted(
        (p for p in root.rglob("*") if p.is_file() and p.suffix.lower() in AUDIO_EXTENSIONS),
        key=lambda p: p.relative_to(root).as_posix().lower(),
    )
    used_ids: set[str] = set()
    catalog: list[dict[str, str]] = []
    for path in files:
        rel = path.relative_to(root)
        category = rel.parent.as_posix() if rel.parent != Path(".") else "root"
        base_id = _slugify(path.stem)
        sfx_id = base_id
        suffix = 2
        while sfx_id in used_ids:
            sfx_id = f"{base_id}_{suffix}"
            suffix += 1
        used_ids.add(sfx_id)
        catalog.append(
            {
                "id": sfx_id,
                "name": path.stem,
                "category": category,
                "rel_path": rel.as_posix(),
                "path": str(path.resolve()),
            }
        )
    return catalog


def _curated_prompt_catalog(catalog: Sequence[Mapping[str, str]], limit: int = 120) -> list[Mapping[str, str]]:
    """Keep prompt catalog concise by prioritizing named root SFX, Soundscapes, and SFX folders."""
    preferred: list[Mapping[str, str]] = []
    secondary: list[Mapping[str, str]] = []
    for item in catalog:
        cat = str(item.get("category") or "").lower()
        if "percussion" in cat or "midi" in cat and "percussion" in cat:
            secondary.append(item)
        else:
            preferred.append(item)
    return (preferred + secondary)[:limit]


def plan_episode_sfx(
    bridge: Any,
    *,
    title: str,
    scenes: Sequence[Mapping[str, Any]],
    acting_plan: Mapping[str, Any] | None = None,
    catalog: Sequence[Mapping[str, str]] | None = None,
    max_cues: int = 24,
    allow_generated_fallback: bool = True,
) -> list[dict[str, Any]]:
    """Ask the LLM to select tasteful, scene-aligned SFX cues from the real catalog.

    When ``allow_generated_fallback`` is True, the LLM may emit
    ``sfx_id="generate"`` with a concise English ``generate_prompt`` for rare
    bespoke sounds missing from ``data/assets/sfx/`` — later synthesized and
    cached via VoiceStudio's ``MOSS-SoundEffect-v2.0`` engine.
    """
    items = list(catalog) if catalog is not None else discover_sfx_catalog()
    if (not items and not allow_generated_fallback) or not scenes:
        return []

    by_id = {str(item["id"]).lower(): item for item in items}
    by_name = {str(item["name"]).lower(): item for item in items}

    acting_by_scene = {
        int(row.get("scene_number") or 0): row
        for row in ((acting_plan or {}).get("scenes") or ())
        if isinstance(row, Mapping)
    }
    valid_scene_nums = {int(s.get("number") or s.get("scene_number") or 0) for s in scenes}

    catalog_lines = [
        f"- {item['id']} ({item['category']}): {item['name']}"
        for item in _curated_prompt_catalog(items)
    ]
    scene_lines: list[str] = []
    for scene in scenes:
        num = int(scene.get("number") or scene.get("scene_number") or 0)
        if not num:
            continue
        act = acting_by_scene.get(num, {})
        rig = str(act.get("rig_mode") or "")
        tension = str(act.get("tension_level") or "")
        narr = str(scene.get("narration") or "").strip().replace("\n", " ")[:180]
        env = str(scene.get("environment") or "").strip()
        scene_lines.append(f"Scene {num:03d} [{env} | {rig} | {tension}]: {narr}")

    fallback_rule = (
        "2. Prefer exact `sfx_id` values from the catalog below. ONLY when a crucial story sound "
        "is genuinely missing from the catalog, set `sfx_id` to \"generate\" and supply a vivid, "
        "concise ENGLISH `generate_prompt` (<= 250 chars) for VoiceStudio MOSS-SoundEffect-v2.0.\n"
        if allow_generated_fallback
        else "2. Use ONLY exact `sfx_id` values from the catalog below. Never invent IDs.\n"
    )
    system = (
        "You are a cinematic horror sound designer for Nightmare Studio. "
        "Select subtle, impactful sound effects (SFX) for key moments across the episode "
        "(doors, vehicles, footsteps, forest wind, clicking/creeping noises, heartbeat/dread risers, "
        "distant sirens, entity reveals). Rules:\n"
        f"1. Pick at most {max_cues} well-spaced cues across the whole episode — restraint makes horror scarier.\n"
        + fallback_rule
        + "3. Keep `volume` tasteful under narration (0.18 to 0.42; louder impacts up to 0.50).\n"
        "4. Set `offset_s` (0.0 to 4.0) to land right on the dramatic beat inside the scene, "
        "and `max_duration_s` (1.5 to 6.0) so SFX never bleeds awkwardly.\n"
        "Return ONLY valid JSON matching the schema."
    )
    user_prompt = (
        f"Episode: {title}\n\n"
        "Available SFX catalog (`sfx_id (category): name`):\n"
        + ("\n".join(catalog_lines) if catalog_lines else "- (empty)")
        + "\n\nScenes:\n"
        + "\n".join(scene_lines)
        + '\n\nReturn JSON: {"cues": [{"scene_number": <int>, "sfx_id": "<exact id or generate>", '
        '"generate_prompt": "<only if sfx_id==generate>", '
        '"offset_s": <float>, "volume": <float>, "max_duration_s": <float>, "reason": "<brief>"}]}'
    )

    payload = bridge.generate_json(
        "plan_episode_sfx",
        user_prompt,
        system_instruction=system,
        schema=SFX_PLAN_SCHEMA,
    )
    raw_cues = payload.get("cues") if isinstance(payload, Mapping) else None
    if not isinstance(raw_cues, list):
        return []

    seen_scenes: set[int] = set()
    validated: list[dict[str, Any]] = []
    for raw in raw_cues:
        if not isinstance(raw, Mapping):
            continue
        try:
            scene_num = int(raw.get("scene_number") or 0)
        except (TypeError, ValueError):
            continue
        if scene_num not in valid_scene_nums or scene_num in seen_scenes:
            continue
        raw_id = str(raw.get("sfx_id") or "").strip().lower()
        offset_s = max(0.0, min(5.0, float(raw.get("offset_s") or 0.4)))
        volume = max(0.12, min(0.55, float(raw.get("volume") or 0.30)))
        max_dur = max(1.0, min(7.0, float(raw.get("max_duration_s") or 3.5)))

        if allow_generated_fallback and raw_id == "generate":
            gen_prompt = str(raw.get("generate_prompt") or "").strip()[:500]
            if not gen_prompt:
                continue
            seen_scenes.add(scene_num)
            validated.append(
                {
                    "scene_number": scene_num,
                    "sfx_id": "generate",
                    "generate_prompt": gen_prompt,
                    "sfx_name": f"MOSS SFX: {gen_prompt[:48]}",
                    "rel_path": "",
                    "offset_s": round(offset_s, 2),
                    "volume": round(volume, 3),
                    "max_duration_s": round(max_dur, 2),
                    "reason": str(raw.get("reason") or "").strip(),
                }
            )
        else:
            match = by_id.get(raw_id) or by_name.get(raw_id)
            if match is None:
                continue
            seen_scenes.add(scene_num)
            validated.append(
                {
                    "scene_number": scene_num,
                    "sfx_id": match["id"],
                    "sfx_name": match["name"],
                    "rel_path": match["rel_path"],
                    "offset_s": round(offset_s, 2),
                    "volume": round(volume, 3),
                    "max_duration_s": round(max_dur, 2),
                    "reason": str(raw.get("reason") or "").strip(),
                }
            )
        if len(validated) >= max_cues:
            break

    validated.sort(key=lambda c: int(c["scene_number"]))
    return validated


def check_voicestudio_sfx_status(
    base_url: str = DEFAULT_VOICE_STUDIO_URL,
    *,
    timeout_s: float = 10.0,
) -> dict[str, Any]:
    """Query VoiceStudio ``GET /api/sfx/status`` (MOSS-SoundEffect-v2.0 availability)."""
    endpoint = f"{base_url.rstrip('/')}/api/sfx/status"
    try:
        with urlopen(Request(endpoint, method="GET"), timeout=timeout_s) as resp:
            data = json.loads(resp.read().decode("utf-8"))
            return dict(data) if isinstance(data, Mapping) else {"available": False}
    except Exception as exc:
        return {"available": False, "error": str(exc)}


def _sfx_cache_filename(prompt: str, duration_seconds: float) -> tuple[str, str]:
    normalized = " ".join(prompt.strip().lower().split())
    digest = hashlib.sha256(f"{normalized}|{duration_seconds:.1f}".encode("utf-8")).hexdigest()[:8]
    slug = _slugify(prompt)[:40]
    sfx_id = f"gen_{slug}_{digest}"
    return sfx_id, f"{sfx_id}.mp3"


def generate_voicestudio_sfx(
    prompt: str,
    *,
    duration_seconds: float = 4.0,
    output_dir: Path = DEFAULT_SFX_DIR / "generated",
    base_url: str = DEFAULT_VOICE_STUDIO_URL,
    seed: int | None = None,
    timeout_s: float = 300.0,
) -> tuple[str, Path]:
    """Generate (or reuse cached) SFX audio via VoiceStudio MOSS-SoundEffect-v2.0.

    Prefers ``POST /elevenlabs/v1/sound-generation`` (direct audio stream),
    falling back to ``POST /api/sfx/generate`` if needed.  Saves deterministically
    into ``data/assets/sfx/generated/`` so every generated SFX becomes reusable.
    """
    clean_prompt = str(prompt or "").strip()[:500]
    if not clean_prompt:
        raise ValueError("SFX prompt cannot be empty.")
    clamped_dur = round(max(1.0, min(30.0, float(duration_seconds))), 1)

    out_root = Path(output_dir).resolve()
    out_root.mkdir(parents=True, exist_ok=True)
    sfx_id, filename = _sfx_cache_filename(clean_prompt, clamped_dur)
    target = out_root / filename
    if target.is_file() and target.stat().st_size >= 1000:
        return sfx_id, target

    root_url = base_url.rstrip("/")
    audio_bytes: bytes = b""

    # Route 1: ElevenLabs-compatible direct binary audio response
    el_req = Request(
        f"{root_url}/elevenlabs/v1/sound-generation",
        data=json.dumps({"text": clean_prompt, "duration_seconds": clamped_dur}).encode("utf-8"),
        headers={"Content-Type": "application/json", "User-Agent": "NightmareStudio/1.0"},
        method="POST",
    )
    try:
        with urlopen(el_req, timeout=timeout_s) as resp:
            ctype = str(resp.headers.get("Content-Type") or "").lower()
            raw = resp.read()
            if "json" not in ctype and len(raw) >= 1000:
                audio_bytes = raw
    except HTTPError as exc:
        if exc.code not in (404, 405):
            detail = exc.read().decode("utf-8", errors="replace")[:300]
            raise RuntimeError(f"VoiceStudio SFX generation failed: HTTP {exc.code} {detail}") from exc
    except (URLError, TimeoutError) as exc:
        raise RuntimeError(f"Cannot reach VoiceStudio SFX at {root_url}: {exc}") from exc

    # Route 2: Native /api/sfx/generate JSON response (with audio_url or audio_base64)
    if not audio_bytes:
        body: dict[str, Any] = {"prompt": clean_prompt, "duration": clamped_dur}
        if seed is not None:
            body["seed"] = int(seed)
        native_req = Request(
            f"{root_url}/api/sfx/generate",
            data=json.dumps(body).encode("utf-8"),
            headers={"Content-Type": "application/json", "User-Agent": "NightmareStudio/1.0"},
            method="POST",
        )
        with urlopen(native_req, timeout=timeout_s) as resp:
            ctype = str(resp.headers.get("Content-Type") or "").lower()
            raw = resp.read()
            if "json" not in ctype:
                audio_bytes = raw
            else:
                meta = json.loads(raw.decode("utf-8"))
                audio_url = str(meta.get("audio_url") or meta.get("url") or "").strip()
                audio_b64 = str(meta.get("audio_base64") or "").strip()
                if audio_url:
                    full_url = audio_url if audio_url.startswith("http") else f"{root_url}/{audio_url.lstrip('/')}"
                    with urlopen(Request(full_url, method="GET"), timeout=60.0) as dl:
                        audio_bytes = dl.read()
                elif audio_b64:
                    audio_bytes = base64.b64decode(audio_b64)

    if len(audio_bytes) < 1000:
        raise RuntimeError(f"VoiceStudio SFX returned empty/too-short payload ({len(audio_bytes)} bytes).")
    target.write_bytes(audio_bytes)
    return sfx_id, target


def materialize_generated_sfx_cues(
    cues: Sequence[Mapping[str, Any]],
    *,
    catalog: Sequence[Mapping[str, str]],
    generated_dir: Path = DEFAULT_SFX_DIR / "generated",
    base_url: str = DEFAULT_VOICE_STUDIO_URL,
) -> tuple[list[dict[str, Any]], list[dict[str, str]]]:
    """Resolve any ``sfx_id == 'generate'`` cues via VoiceStudio MOSS-SoundEffect-v2.0.

    Returns new immutable copies ``(resolved_cues, expanded_catalog)``.  If
    VoiceStudio SFX is unavailable, unmaterialized generate cues are safely
    dropped with a warning while all library SFX cues remain intact.
    """
    expanded_catalog: list[dict[str, str]] = [dict(item) for item in catalog]
    catalog_ids = {str(item["id"]).lower() for item in expanded_catalog}
    needs_gen = any(str(c.get("sfx_id") or "").strip().lower() == "generate" for c in cues)

    status = check_voicestudio_sfx_status(base_url=base_url) if needs_gen else {"available": False}
    sfx_ready = bool(status.get("available"))
    if needs_gen and not sfx_ready:
        LOGGER.warning("VoiceStudio MOSS-SoundEffect unavailable (%s); skipping generated SFX cues.", status)

    resolved: list[dict[str, Any]] = []
    for raw in cues:
        cue = dict(raw)
        if str(cue.get("sfx_id") or "").strip().lower() != "generate":
            resolved.append(cue)
            continue
        gen_prompt = str(cue.get("generate_prompt") or "").strip()
        if not gen_prompt or not sfx_ready:
            continue
        dur = float(cue.get("max_duration_s") or 4.0)
        try:
            sfx_id, file_path = generate_voicestudio_sfx(
                gen_prompt,
                duration_seconds=dur,
                output_dir=generated_dir,
                base_url=base_url,
            )
        except Exception as exc:
            LOGGER.warning("Failed to generate SFX for scene %s (%s): %s", cue.get("scene_number"), gen_prompt, exc)
            continue
        cue["sfx_id"] = sfx_id
        cue["rel_path"] = f"generated/{file_path.name}"
        resolved.append(cue)
        if sfx_id.lower() not in catalog_ids:
            catalog_ids.add(sfx_id.lower())
            expanded_catalog.append(
                {
                    "id": sfx_id,
                    "name": gen_prompt[:64],
                    "category": "generated",
                    "rel_path": f"generated/{file_path.name}",
                    "path": str(file_path.resolve()),
                }
            )
    return resolved, expanded_catalog


def resolve_default_bgm(music_dir: Path = DEFAULT_BGM_DIR) -> Path | None:
    """Pick the preferred dark horror ambient bed from ``data/assets/music/``."""
    tracks = discover_bgm_tracks(music_dir)
    if not tracks:
        return None
    for preferred in ("ES_Ambient Horror", "00_starter_abyss_drone"):
        for track in tracks:
            if preferred.lower() in track.name.lower():
                return track
    return tracks[0]


def mix_sfx_and_bgm_onto_track(
    voiceover_wav: Path,
    *,
    timeline: Sequence[Mapping[str, Any]],
    sfx_cues: Sequence[Mapping[str, Any]],
    catalog: Sequence[Mapping[str, str]],
    output_wav: Path,
    bgm_track: Path | None = None,
    bgm_volume: float = 0.48,
    sfx_boost: float = 2.85,
    ffmpeg_path: str = "ffmpeg",
) -> Path:
    """Mix scene-aligned normalized SFX cues and audible auto-ducked horror BGM onto ``voiceover_wav``."""
    if bgm_track is not None and not (0.0 < bgm_volume <= 1.0):
        raise ValueError(f"bgm_volume must be in (0.0, 1.0], got {bgm_volume!r}.")

    vo_path = Path(voiceover_wav).resolve()
    out_path = Path(output_wav).resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)

    timeline_by_scene = {
        int(item["scene_number"]): item for item in timeline if "scene_number" in item
    }
    catalog_by_id = {str(item["id"]).lower(): item for item in catalog}

    active_cues: list[tuple[Path, int, float, float]] = []
    for cue in sfx_cues:
        sn = int(cue.get("scene_number") or 0)
        slot = timeline_by_scene.get(sn)
        entry = catalog_by_id.get(str(cue.get("sfx_id") or "").strip().lower())
        if slot is None or entry is None:
            continue
        sfx_path = Path(entry["path"])
        if not sfx_path.is_file():
            continue
        start_s = float(slot["start_time"]) + max(0.0, float(cue.get("offset_s") or 0.0))
        slot_dur = float(slot.get("rendered_duration") or 5.0)
        dur_s = max(1.0, min(float(cue.get("max_duration_s") or 3.5), slot_dur))
        raw_vol = float(cue.get("volume") or 0.30)
        vol = max(0.55, min(1.15, raw_vol * float(sfx_boost)))
        active_cues.append((sfx_path, int(round(start_s * 1000)), dur_s, vol))

    with tempfile.TemporaryDirectory() as tmp_str:
        tmp_dir = Path(tmp_str)
        current_track = vo_path

        # Stage 1: Mix scheduled SFX cues in chunks of 16 (keeps Windows cmdline short & FFmpeg 5-8 compatible)
        # Strip leading silence + loudnorm each SFX to -16 LUFS so quiet -38 dB library SFX are crisp & unmistakable!
        if active_cues:
            chunk_size = 16
            for chunk_idx in range(0, len(active_cues), chunk_size):
                chunk = active_cues[chunk_idx : chunk_idx + chunk_size]
                sfx_mixed = tmp_dir / f"vo_plus_sfx_{chunk_idx}.wav"
                cmd: list[str] = [ffmpeg_path, "-y", "-i", str(current_track)]
                filter_lines: list[str] = ["[0:a]aformat=sample_rates=48000:channel_layouts=stereo[vo]"]
                mix_labels = ["[vo]"]
                for idx, (sfx_path, delay_ms, dur_s, vol) in enumerate(chunk, start=1):
                    cmd.extend(["-i", str(sfx_path)])
                    fade_out_start = max(0.1, dur_s - 0.28)
                    label = f"[sfx{idx}]"
                    filter_lines.append(
                        f"[{idx}:a]aformat=sample_rates=48000:channel_layouts=stereo,"
                        f"silenceremove=start_periods=1:start_threshold=-45dB:start_duration=0.04,"
                        f"atrim=0:{dur_s:.3f},asetpts=PTS-STARTPTS,"
                        f"loudnorm=I=-16:TP=-1.5:LRA=11,"
                        f"afade=t=in:st=0:d=0.05,afade=t=out:st={fade_out_start:.3f}:d=0.25,"
                        f"volume={vol:.3f},adelay={delay_ms}|{delay_ms}{label}"
                    )
                    mix_labels.append(label)
                filter_lines.append(
                    f"{''.join(mix_labels)}amix=inputs={len(mix_labels)}:duration=first:normalize=0,"
                    "alimiter=limit=0.92:attack=5:release=50[aout]"
                )
                cmd.extend(
                    [
                        "-filter_complex",
                        ";".join(filter_lines),
                        "-map",
                        "[aout]",
                        "-ar",
                        "48000",
                        "-ac",
                        "2",
                        str(sfx_mixed),
                    ]
                )
                res = subprocess.run(cmd, capture_output=True, text=True)
                if res.returncode != 0:
                    raise RuntimeError(f"FFmpeg SFX mix failed: {res.stderr[-800:]}")
                current_track = sfx_mixed

        # Stage 2: Pre-normalize BGM track ONCE (-18 LUFS), then loop with gentle sidechain ducking (10x faster!)
        if bgm_track is not None and Path(bgm_track).is_file():
            bgm_norm = tmp_dir / "bgm_norm.wav"
            norm_res = subprocess.run(
                [
                    ffmpeg_path,
                    "-y",
                    "-i",
                    str(Path(bgm_track).resolve()),
                    "-af",
                    "aformat=sample_rates=48000:channel_layouts=stereo,loudnorm=I=-18:TP=-1.5:LRA=11",
                    "-ar",
                    "48000",
                    "-ac",
                    "2",
                    str(bgm_norm),
                ],
                capture_output=True,
                text=True,
            )
            bgm_input = bgm_norm if norm_res.returncode == 0 and bgm_norm.is_file() else Path(bgm_track).resolve()
            total_dur = max(
                (float(item.get("start_time", 0.0)) + float(item.get("rendered_duration", 0.0)) for item in timeline),
                default=0.0,
            )
            fade_out_start = max(0.0, total_dur - 4.0) if total_dur > 8.0 else None
            bgm_fg = build_bgm_ducking_filtergraph(
                bgm_volume=bgm_volume,
                duck_threshold=0.055,
                duck_ratio=2.0,
                attack_ms=35.0,
                release_ms=450.0,
                fade_out_start=fade_out_start,
                lowpass_hz=9500,
                normalize_bgm=False,
            )
            bgm_cmd = [
                ffmpeg_path,
                "-y",
                "-i",
                str(current_track),
                "-stream_loop",
                "-1",
                "-i",
                str(bgm_input),
                "-filter_complex",
                bgm_fg,
                "-map",
                "[mix]",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-shortest",
                str(out_path),
            ]
            res = subprocess.run(bgm_cmd, capture_output=True, text=True)
            if res.returncode != 0:
                raise RuntimeError(f"FFmpeg BGM ducking mix failed: {res.stderr[-800:]}")
            return out_path

        shutil.copy2(current_track, out_path)
        return out_path


__all__ = [
    "DEFAULT_SFX_DIR",
    "DEFAULT_VOICE_STUDIO_URL",
    "SFX_PLAN_SCHEMA",
    "check_voicestudio_sfx_status",
    "discover_sfx_catalog",
    "generate_voicestudio_sfx",
    "materialize_generated_sfx_cues",
    "mix_sfx_and_bgm_onto_track",
    "plan_episode_sfx",
    "resolve_default_bgm",
]
