"""Mode B Agent Runtime parity tools (replacing all Mode C LLM/image calls with Antigravity).

Exposes deterministic Studio utilities as MCP tools so Antigravity Agent Runtime
replaces 100% of Mode C's 9Router/Gemini AI calls while reusing 100% of Mode C's
hardened mechanical pipelines:

1. ``list_sfx_catalog`` — discover curated ``data/assets/sfx/`` + horror BGM tracks.
2. ``save_sfx_plan`` — save agent-authored ``sfx_plan.json`` (consumed by ``sfx_mixer.py`` +30% loudnorm + -18 LUFS BGM).
3. ``save_story_tts_markup`` — save agent-authored ``story_voice_markup.json`` (skips 9Router in ``regenerate-mrkane-story.py``).
4. ``save_edl`` — save agent-authored ``edit_decision_list.json`` for ``_run_mode_b_assemble``.
5. ``get_youtube_seo_evidence`` — harvest competitor YouTube SEO + US Autocomplete + exact ``.srt`` & ``00:00`` chapters.
6. ``compose_thumbnail_ab`` — composite agent-generated Nano Banana 3 backgrounds into ``1280x720`` ``text_left_subject_right`` JPEGs.
"""

from __future__ import annotations

import base64
import binascii
import json
from pathlib import Path
from typing import Any, Mapping

from .agent_roles import require_role
from .bgm import discover_bgm_tracks
from .repository import StudioRepository
from .sfx_mixer import discover_sfx_catalog


def _check_optional_role(role: Any, allowed: tuple[str, ...]) -> str | None:
    if role is None or str(role).strip() == "":
        return None
    require_role(str(role), allowed)
    return str(role).strip().lower()


def _require_episode(repo: StudioRepository, episode_id: str) -> dict[str, Any]:
    ep = repo.get_episode(episode_id)
    if not ep:
        raise ValueError(f"Episode does not exist: {episode_id}")
    return ep


def _output_dir(repo: StudioRepository, episode_id: str) -> Path:
    out = repo.database_path.parent / "outputs" / episode_id
    out.mkdir(parents=True, exist_ok=True)
    return out


AGENT_RUNTIME_TOOLS: list[dict[str, Any]] = [
    {
        "name": "list_sfx_catalog",
        "description": (
            "Discover all reusable SFX files in data/assets/sfx/ and dark horror BGM tracks in "
            "data/assets/music/ so Agent Runtime can author sfx_plan.json without 9Router."
        ),
        "inputSchema": {"type": "object", "properties": {}, "required": []},
    },
    {
        "name": "save_sfx_plan",
        "description": (
            "Save Agent Runtime-authored SFX cue plan to data/outputs/<ep>/sfx_plan.json "
            "for automatic +30% loudnorm SFX + -18 LUFS horror BGM mixing during assembly."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "cues": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "scene_number": {"type": "integer"},
                            "sfx_id": {"type": "string"},
                            "generate_prompt": {"type": "string"},
                            "offset_s": {"type": "number"},
                            "volume": {"type": "number"},
                            "max_duration_s": {"type": "number"},
                            "reason": {"type": "string"},
                        },
                        "required": ["scene_number", "sfx_id"],
                    },
                },
                "role": {"type": "string"},
            },
            "required": ["episode_id", "cues"],
        },
    },
    {
        "name": "save_story_tts_markup",
        "description": (
            "Save Agent Runtime-authored VoiceStudio Story TTS emotional markup to "
            "data/outputs/<ep>/story_voice_markup.json so Story TTS runs with zero 9Router calls."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "scenes": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "scene_number": {"type": "integer"},
                            "emotion": {"type": "string"},
                            "narration": {"type": "string"},
                            "markup": {"type": "string"},
                        },
                        "required": ["scene_number", "markup"],
                    },
                },
                "role": {"type": "string"},
            },
            "required": ["episode_id", "scenes"],
        },
    },
    {
        "name": "save_edl",
        "description": (
            "Save Agent Runtime-authored Edit Decision List (edit_decision_list.json) "
            "for deterministic Mode B final assembly (zero 9Router/Gemini calls)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "edl": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "scene_number": {"type": "integer"},
                            "start_seconds": {"type": "number"},
                            "end_seconds": {"type": "number"},
                            "playback_rate": {"type": "number"},
                            "transition": {"type": "string"},
                        },
                        "required": ["scene_number", "start_seconds", "end_seconds"],
                    },
                },
                "role": {"type": "string"},
            },
            "required": ["episode_id", "edl"],
        },
    },
    {
        "name": "get_youtube_seo_evidence",
        "description": (
            "Harvest empirical YouTube SEO evidence (competitor titles/tags + US Autocomplete) "
            "and extract exact .srt + 00:00 chapters from story_alignment.json for Channel Manager / Publisher."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "refresh_network": {"type": "boolean"},
                "role": {"type": "string"},
            },
            "required": ["episode_id"],
        },
    },
    {
        "name": "compose_thumbnail_ab",
        "description": (
            "Compose Agent Runtime (Nano Banana 3) Thumbnail A & B backgrounds into 1280x720 (<2MB) "
            "text_left_subject_right JPEGs with clean sans-serif hook text and save to episode_packages."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "thumb_a_path": {"type": "string"},
                "thumb_a_bytes": {"type": "string", "description": "Optional base64 PNG/JPG bytes for Thumbnail A"},
                "thumb_a_hook_lines": {"type": "array", "items": {"type": "string"}},
                "thumb_b_path": {"type": "string"},
                "thumb_b_bytes": {"type": "string", "description": "Optional base64 PNG/JPG bytes for Thumbnail B"},
                "thumb_b_hook_lines": {"type": "array", "items": {"type": "string"}},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "thumb_a_hook_lines"],
        },
    },
]

AGENT_RUNTIME_TOOL_NAMES: frozenset[str] = frozenset(t["name"] for t in AGENT_RUNTIME_TOOLS)


def handle_list_sfx_catalog(_repo: StudioRepository, _args: dict[str, Any]) -> dict[str, Any]:
    sfx = discover_sfx_catalog()
    bgm = [{"name": p.stem, "filename": p.name, "path": str(p)} for p in discover_bgm_tracks()]
    return {"sfx": sfx, "sfx_count": len(sfx), "bgm": bgm, "bgm_count": len(bgm)}


def handle_save_sfx_plan(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("acting_director", "director", "orchestrator"))
    episode_id = str(args["episode_id"])
    _require_episode(repo, episode_id)
    raw_cues = args.get("cues")
    if not isinstance(raw_cues, list):
        raise ValueError("cues must be a list")

    cleaned: list[dict[str, Any]] = []
    for item in raw_cues:
        if not isinstance(item, Mapping):
            continue
        sn = int(item.get("scene_number") or 0)
        sfx_id = str(item.get("sfx_id") or "").strip()
        if sn <= 0 or not sfx_id:
            raise ValueError("Each SFX cue requires positive scene_number and non-empty sfx_id")
        cleaned.append(
            {
                "scene_number": sn,
                "sfx_id": sfx_id,
                "generate_prompt": str(item.get("generate_prompt") or "").strip(),
                "offset_s": float(item.get("offset_s", 0.0)),
                "volume": float(item.get("volume", 1.0)),
                "max_duration_s": float(item.get("max_duration_s", 4.0)),
                "reason": str(item.get("reason") or "").strip(),
            }
        )

    plan_path = _output_dir(repo, episode_id) / "sfx_plan.json"
    plan_path.write_text(
        json.dumps(
            {"episode_id": episode_id, "source": "agent_runtime", "cues": cleaned}, indent=2, ensure_ascii=False
        ),
        encoding="utf-8",
    )
    repo.add_activity(episode_id, "agent_runtime_sfx", f"Saved SFX plan ({len(cleaned)} cues)")
    return {"episode_id": episode_id, "cue_count": len(cleaned), "path": str(plan_path)}


def handle_save_story_tts_markup(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("narrator", "acting_director", "orchestrator"))
    episode_id = str(args["episode_id"])
    ep = _require_episode(repo, episode_id)
    raw_scenes = args.get("scenes")
    if not isinstance(raw_scenes, list) or not raw_scenes:
        raise ValueError("scenes must be a non-empty list")

    by_num = {int(s.get("number") or 0): str(s.get("narration") or "") for s in (ep.get("storyboard") or [])}
    normalized: list[dict[str, Any]] = []
    for item in raw_scenes:
        if not isinstance(item, Mapping):
            continue
        sn = int(item.get("scene_number") or 0)
        markup = str(item.get("markup") or "").strip()
        if sn <= 0 or not markup:
            raise ValueError("Each Story TTS scene requires positive scene_number and non-empty markup")
        normalized.append(
            {
                "scene_number": sn,
                "emotion": str(item.get("emotion") or "uneasy").strip(),
                "narration": str(item.get("narration") or by_num.get(sn, "")).strip(),
                "markup": markup,
            }
        )

    markup_path = _output_dir(repo, episode_id) / "story_voice_markup.json"
    markup_path.write_text(
        json.dumps(
            {"episode_id": episode_id, "source": "agent_runtime", "scenes": normalized}, indent=2, ensure_ascii=False
        ),
        encoding="utf-8",
    )
    repo.add_activity(episode_id, "agent_runtime_story_tts", f"Saved Story TTS markup ({len(normalized)} scenes)")
    return {"episode_id": episode_id, "scene_count": len(normalized), "path": str(markup_path)}


def handle_save_edl(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("director", "orchestrator"))
    episode_id = str(args["episode_id"])
    _require_episode(repo, episode_id)
    raw_edl = args.get("edl")
    if not isinstance(raw_edl, list) or not raw_edl:
        raise ValueError("edl must be a non-empty list")

    cleaned: list[dict[str, Any]] = []
    for item in raw_edl:
        if not isinstance(item, Mapping):
            continue
        sn = int(item.get("scene_number") or 0)
        start_s = float(item.get("start_seconds", 0.0))
        end_s = float(item.get("end_seconds", 0.0))
        rate = float(item.get("playback_rate", 1.0))
        if sn <= 0 or end_s <= start_s:
            raise ValueError(f"Invalid EDL entry for scene {sn}: end_seconds must exceed start_seconds")
        cleaned.append(
            {
                "scene_number": sn,
                "start_seconds": round(start_s, 3),
                "end_seconds": round(end_s, 3),
                "playback_rate": round(max(0.5, min(1.7, rate)), 3),
                "transition": str(item.get("transition") or "cut"),
            }
        )

    edl_path = _output_dir(repo, episode_id) / "edit_decision_list.json"
    edl_path.write_text(
        json.dumps({"episode_id": episode_id, "source": "agent_runtime", "edl": cleaned}, indent=2, ensure_ascii=False),
        encoding="utf-8",
    )
    repo.add_activity(episode_id, "agent_runtime_edl", f"Saved EDL ({len(cleaned)} entries)")
    return {"episode_id": episode_id, "entry_count": len(cleaned), "path": str(edl_path)}


def handle_get_youtube_seo_evidence(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("channel_manager", "publisher", "orchestrator"))
    from .youtube_publisher import (
        extract_chapters_from_alignment,
        generate_srt_from_alignment,
        harvest_youtube_seo_evidence,
        summarize_seo_evidence_meta,
    )

    episode_id = str(args["episode_id"])
    _require_episode(repo, episode_id)
    out_dir = _output_dir(repo, episode_id)
    align_path = out_dir / "story_alignment.json"

    srt_path = out_dir / "subtitles.srt"
    srt_cues = 0
    chapters: list[dict[str, Any]] = []
    if align_path.is_file():
        srt_cues = generate_srt_from_alignment(align_path, srt_path)
        chapters = extract_chapters_from_alignment(align_path)

    evidence_file = repo.database_path.parent / "youtube_seo_evidence.json"
    evidence: dict[str, Any] = {}
    if bool(args.get("refresh_network", False)):
        evidence = harvest_youtube_seo_evidence(cache_path=evidence_file)
    elif evidence_file.is_file():
        try:
            evidence = json.loads(evidence_file.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            evidence = {}

    return {
        "episode_id": episode_id,
        "srt_path": str(srt_path) if srt_cues else "",
        "srt_cue_count": srt_cues,
        "chapters": chapters,
        "seo_summary": summarize_seo_evidence_meta(evidence) if evidence else {},
        "seo_evidence_path": str(evidence_file) if evidence_file.is_file() else "",
    }


def _materialize_thumb_source(out_dir: Path, slot: str, path_arg: Any, b64_arg: Any) -> Path | None:
    if b64_arg:
        try:
            data = base64.b64decode(str(b64_arg), validate=True)
        except (binascii.Error, ValueError) as exc:
            raise ValueError(f"Invalid base64 bytes for thumbnail {slot}: {exc}") from exc
        raw_path = out_dir / f"thumb_{slot}_raw.png"
        raw_path.write_bytes(data)
        return raw_path
    if path_arg:
        src = Path(str(path_arg))
        if not src.is_file():
            raise ValueError(f"Thumbnail {slot} source path does not exist: {src}")
        return src
    return None


def handle_compose_thumbnail_ab(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("artist", "channel_manager", "publisher", "orchestrator"))
    from scripts.upload_youtube_episode import compose_thumbnail_with_hook

    episode_id = str(args["episode_id"])
    _require_episode(repo, episode_id)
    out_dir = _output_dir(repo, episode_id)

    src_a = _materialize_thumb_source(out_dir, "a", args.get("thumb_a_path"), args.get("thumb_a_bytes"))
    if src_a is None:
        raise ValueError("Provide thumb_a_path or thumb_a_bytes for Thumbnail A")
    lines_a = [str(line).strip() for line in (args.get("thumb_a_hook_lines") or []) if str(line).strip()]
    if not lines_a:
        raise ValueError("thumb_a_hook_lines must be non-empty")

    out_a = compose_thumbnail_with_hook(src_a, out_dir / "thumbnail_a.jpg", lines_a)

    out_b_str = ""
    src_b = _materialize_thumb_source(out_dir, "b", args.get("thumb_b_path"), args.get("thumb_b_bytes"))
    if src_b is not None:
        lines_b = [str(line).strip() for line in (args.get("thumb_b_hook_lines") or lines_a) if str(line).strip()]
        out_b = compose_thumbnail_with_hook(src_b, out_dir / "thumbnail_b.jpg", lines_b)
        out_b_str = str(out_b)

    pkg = repo.save_episode_package(
        episode_id,
        thumbnail_a_path=str(out_a),
        thumbnail_b_path=out_b_str,
    )
    repo.add_activity(
        episode_id, "agent_runtime_thumbnail", f"Composed text_left_subject_right thumbnails ({out_a.name})"
    )
    return {
        "episode_id": episode_id,
        "layout": "text_left_subject_right",
        "thumbnail_a_path": str(out_a),
        "thumbnail_b_path": out_b_str,
        "package": pkg,
    }


def dispatch_agent_runtime_tool(repo: StudioRepository, name: str, args: dict[str, Any]) -> Any:
    if name == "list_sfx_catalog":
        return handle_list_sfx_catalog(repo, args)
    if name == "save_sfx_plan":
        return handle_save_sfx_plan(repo, args)
    if name == "save_story_tts_markup":
        return handle_save_story_tts_markup(repo, args)
    if name == "save_edl":
        return handle_save_edl(repo, args)
    if name == "get_youtube_seo_evidence":
        return handle_get_youtube_seo_evidence(repo, args)
    if name == "compose_thumbnail_ab":
        return handle_compose_thumbnail_ab(repo, args)
    raise ValueError(f"Unknown Agent Runtime tool: {name}")
