"""Mode B v2 & Multi-Episode Batch MCP tools (standardized from Mode C).

Keeps :mod:`app.mcp_agent_tools` lean and modular while exposing the full
Mode B v2 creative + deterministic hybrid pipeline over MCP (:8200):

1. ``save_beats`` — store story beats + tension curve in ``episodes.script_draft``.
2. ``save_episode_cast`` — persist episode cast (roster reuse + guest + ``entity`` + ``aliases``).
3. ``get_art_set_plan`` — deterministic background clustering + acting action variants + library reuse check.
4. ``upsert_project_asset`` — accept agent-generated PNG RGBA/background bytes → ``assets`` + ``asset_library``.
5. ``build_scene_specs_auto`` — deterministic Mode C ``build_scene_assets`` + ``build_scene_spec_direct`` (0 ghost keys).
6. ``trigger_mode_b_pipeline`` — queue mechanical studio jobs (``video``, ``audio``, ``assemble``) respecting kill switch.
7. ``submit_package_metadata`` — save YouTube title, description, tags, chapters, ``.srt``, Thumbnail A/B.
8. ``schedule_publish`` — schedule episode publication after QC & Channel Manager checks.
9. ``create_episode_batch`` — create an N-episode queue (e.g. 10 episodes) with ``serialized`` | ``anthology`` mode.
10. ``get_batch_progress`` — return compact per-episode progress + ``next_episode_id`` for Orchestrator loop.
"""

from __future__ import annotations

import base64
import binascii
import hashlib
import json
import struct
from pathlib import Path
from typing import Any, Mapping

from . import asset_library
from .agent_roles import require_role
from .mode_c import (
    ASSET_KIND_BACKGROUND,
    ASSET_KIND_CHARACTER,
    asset_filename,
    scene_asset_key,
)
from .mode_c_pipeline import (
    build_scene_spec_direct,
    character_action_variants,
    character_states_from_acting,
    cluster_backgrounds,
)
from .repository import PRODUCTION_MODES, StudioRepository, utc_now

_PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
_VALID_ASSET_KINDS = ("character", "background", "prop")


def _check_optional_role(role: Any, allowed: tuple[str, ...]) -> str | None:
    if role is None or str(role).strip() == "":
        return None
    require_role(str(role), allowed)
    return str(role).strip().lower()


def _decode_png(args: Mapping[str, Any]) -> tuple[bytes, int, int, int]:
    """Decode base64 or path PNG and return ``(bytes, width, height, color_type)``."""
    raw_b64 = args.get("image_bytes")
    raw_path = args.get("image_path")
    if raw_b64:
        try:
            data = base64.b64decode(str(raw_b64), validate=True)
        except (binascii.Error, ValueError) as exc:
            raise ValueError(f"Invalid base64 image_bytes: {exc}") from exc
    elif raw_path:
        src = Path(str(raw_path))
        if not src.is_file():
            raise ValueError(f"image_path does not exist: {src}")
        data = src.read_bytes()
    else:
        raise ValueError("Provide either image_bytes (base64 PNG) or image_path")

    if len(data) < 26 or not data.startswith(_PNG_SIGNATURE) or data[12:16] != b"IHDR":
        raise ValueError("Uploaded asset must be a valid PNG file")
    width, height = struct.unpack(">II", data[16:24])
    color_type = int(data[25])
    if width <= 0 or height <= 0:
        raise ValueError(f"Invalid PNG dimensions: {width}x{height}")
    return data, width, height, color_type


def _maybe_apply_chroma_cutout(png_data: bytes) -> tuple[bytes, bool]:
    """Run Mode C's HSV chroma-green cutout + 4px de-spill when an opaque sprite uses a green backdrop."""
    import io

    from PIL import Image

    with Image.open(io.BytesIO(png_data)) as img:
        rgba = img.convert("RGBA")
        alpha_min, _alpha_max = rgba.getchannel("A").getextrema()
        if int(alpha_min) < 250:
            return png_data, False
        w, h = rgba.size
        corners = [
            rgba.getpixel((0, 0)),
            rgba.getpixel((max(0, w - 1), 0)),
            rgba.getpixel((0, max(0, h - 1))),
            rgba.getpixel((max(0, w - 1), max(0, h - 1))),
        ]
        green_corners = sum(1 for r, g, b, _a in corners if g >= 140 and g >= r + 40 and g >= b + 40)
        if green_corners < 2:
            return png_data, False

    from .platform.adapters.gemini import _extract_transparent_rgba

    return _extract_transparent_rgba(png_data), True


def _require_episode(repo: StudioRepository, episode_id: str) -> dict[str, Any]:
    episode = repo.get_episode(episode_id)
    if not episode:
        raise ValueError(f"Episode does not exist: {episode_id}")
    return episode


def _effective_cast(repo: StudioRepository, episode: Mapping[str, Any]) -> list[dict[str, Any]]:
    cast = repo.get_episode_cast(str(episode["id"]))
    if cast:
        return cast
    return list(repo.list_characters(str(episode["project_id"])))


# ── Tool Schemas (zero $ref / $defs for Gemini compaction safety) ────────────

MODE_B_V2_TOOLS: list[dict[str, Any]] = [
    {
        "name": "save_beats",
        "description": "Store Narrator-authored story beats and tension curve in episodes.script_draft (Mode B v2 step 2).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "beats": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "beat": {"type": "string"},
                            "tension": {"type": "number"},
                        },
                        "required": ["beat"],
                    },
                },
                "role": {"type": "string"},
            },
            "required": ["episode_id", "beats"],
        },
    },
    {
        "name": "save_episode_cast",
        "description": (
            "Save episode cast roster: reuse project roster profiles unchanged, add guest characters "
            "and horror entities (role='entity') with English/Vietnamese aliases (Mode B v2 step 5)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "cast": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string"},
                            "role": {"type": "string"},
                            "profile": {"type": "string"},
                            "aliases": {"type": "array", "items": {"type": "string"}},
                        },
                        "required": ["name"],
                    },
                },
                "role": {"type": "string"},
            },
            "required": ["episode_id", "cast"],
        },
    },
    {
        "name": "get_art_set_plan",
        "description": (
            "Compute deterministic Mode B Art Set plan: background clusters, character action variants "
            "from acting_direction, and reusable assets already present in asset_library (Mode B v2 step 7)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "max_backgrounds": {"type": "integer"},
                "role": {"type": "string"},
            },
            "required": ["episode_id"],
        },
    },
    {
        "name": "upsert_project_asset",
        "description": (
            "Submit an agent-generated Mode B PNG asset (character RGBA, action variant, entity, "
            "background, or prop) into assets table and project asset_library (Mode B v2 step 7)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "kind": {"type": "string", "enum": ["character", "background", "prop"]},
                "label": {"type": "string"},
                "variant": {"type": "string"},
                "image_bytes": {"type": "string", "description": "Base64-encoded PNG bytes"},
                "image_path": {"type": "string", "description": "Path to PNG file on disk"},
                "prompt": {"type": "string"},
                "model": {"type": "string"},
                "save_to_library": {"type": "boolean"},
                "extract_chroma_alpha": {
                    "type": "boolean",
                    "description": "Auto-run HSV chroma-green (#00FF00) cutout + 4px de-spill for opaque character/prop sprites (default true).",
                },
                "role": {"type": "string"},
            },
            "required": ["episode_id", "kind", "label"],
        },
    },
    {
        "name": "build_scene_specs_auto",
        "description": (
            "Deterministically build baseline Mode B scene_specs (0 ghost asset keys, D-153) from "
            "storyboard + acting_direction + assets. Preserves scenes manually overridden via upsert_spec."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "overwrite_manual": {"type": "boolean"},
                "role": {"type": "string"},
            },
            "required": ["episode_id"],
        },
    },
    {
        "name": "trigger_mode_b_pipeline",
        "description": (
            "Queue mechanical Studio stages for a Mode B episode (video render, audio TTS, assemble) "
            "respecting the DB kill switch and resource semaphores."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "stages": {
                    "type": "array",
                    "items": {"type": "string", "enum": ["video", "audio", "assemble"]},
                },
                "role": {"type": "string"},
            },
            "required": ["episode_id"],
        },
    },
    {
        "name": "submit_package_metadata",
        "description": (
            "Store YouTube package metadata (title, description, tags, chapters, srt_text, "
            "thumbnail_a_path, thumbnail_b_path). Publisher or Orchestrator."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "title": {"type": "string"},
                "description": {"type": "string"},
                "tags": {"type": "array", "items": {"type": "string"}},
                "chapters": {"type": "array", "items": {"type": "object"}},
                "srt_text": {"type": "string"},
                "thumbnail_a_path": {"type": "string"},
                "thumbnail_b_path": {"type": "string"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "title"],
        },
    },
    {
        "name": "schedule_publish",
        "description": (
            "Schedule an episode for publication at ISO-8601 planned_for timestamp. "
            "Requires passing QC verdict unless force=true is explicitly logged."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "planned_for": {"type": "string"},
                "force": {"type": "boolean"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "planned_for"],
        },
    },
    {
        "name": "create_episode_batch",
        "description": (
            "Create a batch queue of N episodes (e.g. 10 Mode B episodes) tracked in SQLite so "
            "Orchestrator processes them sequentially with clean subagent contexts and resume-on-quota."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_id": {"type": "string"},
                "name": {"type": "string"},
                "count": {"type": "integer", "description": "Number of episodes to queue (1..50)"},
                "titles": {"type": "array", "items": {"type": "string"}},
                "production_mode": {"type": "string", "enum": ["flow", "code", "gemini"]},
                "series_mode": {"type": "string", "enum": ["serialized", "anthology"]},
                "role": {"type": "string"},
            },
            "required": ["project_id"],
        },
    },
    {
        "name": "get_batch_progress",
        "description": (
            "Read compact progress for a multi-episode batch (completed, blocked, queued counts, "
            "and next_episode_id to process next without bloating Orchestrator context)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "batch_id": {"type": "string"},
                "project_id": {"type": "string"},
            },
            "required": [],
        },
    },
]

MODE_B_V2_TOOL_NAMES: frozenset[str] = frozenset(tool["name"] for tool in MODE_B_V2_TOOLS)


# ── Tool Handlers ────────────────────────────────────────────────────────────


def handle_save_beats(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("narrator", "orchestrator"))
    episode_id = str(args["episode_id"])
    _require_episode(repo, episode_id)
    beats = args.get("beats")
    if not isinstance(beats, list) or not beats:
        raise ValueError("beats must be a non-empty list")
    cleaned: list[dict[str, Any]] = []
    for idx, item in enumerate(beats, start=1):
        if not isinstance(item, Mapping) or not str(item.get("beat") or "").strip():
            raise ValueError(f"Beat #{idx} must contain a non-empty 'beat' string")
        cleaned.append(
            {
                "index": idx,
                "beat": str(item["beat"]).strip(),
                "tension": float(item.get("tension", 5.0)),
            }
        )
    draft_payload = json.dumps({"beats": cleaned}, ensure_ascii=False, indent=2)
    repo.update_episode(episode_id, script_draft=draft_payload)
    repo.add_activity(episode_id, "mode_b_beats", f"Saved {len(cleaned)} story beats")
    return {"episode_id": episode_id, "beat_count": len(cleaned), "beats": cleaned}


def handle_save_episode_cast(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("director", "acting_director", "orchestrator"))
    episode_id = str(args["episode_id"])
    episode = _require_episode(repo, episode_id)
    raw_cast = args.get("cast")
    if not isinstance(raw_cast, list) or not raw_cast:
        raise ValueError("cast must be a non-empty list")

    roster = {str(c.get("name") or "").strip().lower(): c for c in repo.list_characters(str(episode["project_id"]))}
    normalized: list[dict[str, Any]] = []
    for item in raw_cast:
        if not isinstance(item, Mapping):
            continue
        name = str(item.get("name") or "").strip()
        if not name:
            raise ValueError("Every cast entry requires a non-empty name")
        existing = roster.get(name.lower())
        aliases = [str(a).strip() for a in (item.get("aliases") or []) if str(a).strip()]
        role = (
            str(item.get("role") or ("protagonist" if existing and existing.get("is_protagonist") else "guest"))
            .strip()
            .lower()
        )
        # Preserve canonical roster profile to avoid cross-episode visual drift.
        profile = str(existing.get("profile") or "").strip() if existing else str(item.get("profile") or "").strip()
        normalized.append(
            {
                "name": str(existing["name"]) if existing else name,
                "role": role,
                "profile": profile,
                "aliases": aliases,
                "reused_from_roster": bool(existing),
                "character_id": str(existing["id"]) if existing else "",
            }
        )
    saved = repo.save_episode_cast(episode_id, normalized)
    # Mirror episode_cast.json on disk for full Mode C script parity.
    cast_path = repo.database_path.parent / "outputs" / episode_id / "episode_cast.json"
    cast_path.parent.mkdir(parents=True, exist_ok=True)
    cast_path.write_text(
        json.dumps({"episode_id": episode_id, "characters": normalized}, indent=2, ensure_ascii=False),
        encoding="utf-8",
    )
    repo.add_activity(episode_id, "mode_b_cast", f"Saved episode cast ({len(normalized)} entries)")
    return saved


def handle_get_art_set_plan(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("artist", "acting_director", "director", "orchestrator"))
    episode_id = str(args["episode_id"])
    episode = _require_episode(repo, episode_id)
    project_id = str(episode["project_id"])
    scenes = list(episode.get("storyboard") or [])
    if not scenes:
        raise ValueError(f"Episode {episode_id} has no storyboard yet")

    cast = _effective_cast(repo, episode)
    acting = repo.get_acting_direction(episode_id) or {"scenes": []}
    max_bg = int(args.get("max_backgrounds") or 0)
    bg_clusters = cluster_backgrounds(scenes, max_backgrounds=max_bg)
    action_variants = character_action_variants(acting, scenes, cast)
    char_states = character_states_from_acting(acting, scenes, cast)

    existing_assets = {
        str((row.get("metadata") or {}).get("asset_key") or scene_asset_key(str(row["kind"]), str(row["label"]))): row
        for row in repo.list_assets(episode_id)
    }

    planned_bgs: list[dict[str, Any]] = []
    for cluster in bg_clusters:
        label = str(cluster.get("label") or "").strip()
        if not label:
            continue
        key = scene_asset_key(ASSET_KIND_BACKGROUND, label)
        lib_entry = asset_library.find_by_label(project_id, label, kind=ASSET_KIND_BACKGROUND)
        ep_entry = existing_assets.get(key)
        planned_bgs.append(
            {
                "kind": ASSET_KIND_BACKGROUND,
                "label": label,
                "key": key,
                "filename": asset_filename(ASSET_KIND_BACKGROUND, label),
                "scene_numbers": list(cluster.get("scene_numbers") or []),
                "hint": str(cluster.get("hint") or ""),
                "reused": bool(lib_entry or ep_entry),
                "existing_path": str(ep_entry["path"]) if ep_entry else (str(lib_entry.path) if lib_entry else ""),
            }
        )

    planned_chars: list[dict[str, Any]] = []
    for char in cast:
        name = str(char.get("name") or "").strip()
        if not name:
            continue
        variants = action_variants.get(name) or []
        if variants:
            for v in variants:
                v_slug = str(v.get("variant") or "").strip()
                full_label = f"{name}__{v_slug}" if v_slug else name
                key = scene_asset_key(ASSET_KIND_CHARACTER, full_label)
                lib_entry = asset_library.find_by_label(project_id, full_label, kind=ASSET_KIND_CHARACTER)
                ep_entry = existing_assets.get(key)
                planned_chars.append(
                    {
                        "kind": ASSET_KIND_CHARACTER,
                        "label": full_label,
                        "base_label": name,
                        "variant": v_slug,
                        "role": str(char.get("role") or "character"),
                        "key": key,
                        "filename": asset_filename(ASSET_KIND_CHARACTER, full_label),
                        "state": str(v.get("state") or ""),
                        "scene_numbers": list(v.get("scenes") or []),
                        "reused": bool(lib_entry or ep_entry),
                        "existing_path": str(ep_entry["path"])
                        if ep_entry
                        else (str(lib_entry.path) if lib_entry else ""),
                    }
                )
        else:
            key = scene_asset_key(ASSET_KIND_CHARACTER, name)
            lib_entry = asset_library.find_by_label(project_id, name, kind=ASSET_KIND_CHARACTER)
            ep_entry = existing_assets.get(key)
            states = char_states.get(name) or []
            planned_chars.append(
                {
                    "kind": ASSET_KIND_CHARACTER,
                    "label": name,
                    "base_label": name,
                    "variant": "",
                    "role": str(char.get("role") or "character"),
                    "key": key,
                    "filename": asset_filename(ASSET_KIND_CHARACTER, name),
                    "state": str(states[0].get("motivation") or "") if states else "",
                    "scene_numbers": [],
                    "reused": bool(lib_entry or ep_entry),
                    "existing_path": str(ep_entry["path"]) if ep_entry else (str(lib_entry.path) if lib_entry else ""),
                }
            )

    all_items = [*planned_bgs, *planned_chars]
    reused_count = sum(1 for item in all_items if item["reused"])
    return {
        "episode_id": episode_id,
        "project_id": project_id,
        "backgrounds": planned_bgs,
        "characters": planned_chars,
        "total_assets": len(all_items),
        "reused_count": reused_count,
        "to_generate_count": len(all_items) - reused_count,
    }


def handle_upsert_project_asset(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("artist", "orchestrator"))
    episode_id = str(args["episode_id"])
    episode = _require_episode(repo, episode_id)
    kind = str(args.get("kind") or "").strip().lower()
    if kind not in _VALID_ASSET_KINDS:
        raise ValueError(f"Invalid asset kind {kind!r}; expected one of {_VALID_ASSET_KINDS}")
    label = str(args.get("label") or "").strip()
    if not label:
        raise ValueError("label is required")
    variant = str(args.get("variant") or "").strip()
    full_label = f"{label}__{variant}" if variant and "__" not in label else label
    base_label = label.split("__", 1)[0]

    png_data, width, height, color_type = _decode_png(args)
    chroma_cutout_applied = False
    if kind in (ASSET_KIND_CHARACTER, "prop") and bool(args.get("extract_chroma_alpha", True)):
        png_data, chroma_cutout_applied = _maybe_apply_chroma_cutout(png_data)
        if chroma_cutout_applied:
            width, height = struct.unpack(">II", png_data[16:24])
            color_type = int(png_data[25])
    has_alpha = color_type in (4, 6)
    digest = hashlib.sha256(png_data).hexdigest()

    key = scene_asset_key(kind, full_label)
    filename = asset_filename(kind, full_label)
    dest_dir = repo.database_path.parent / "outputs" / episode_id / "assets"
    dest_dir.mkdir(parents=True, exist_ok=True)
    dest_path = dest_dir / filename
    dest_path.write_bytes(png_data)

    prompt = str(args.get("prompt") or "")
    model = str(args.get("model") or "nano-banana-3")
    saved_library_path = ""
    if args.get("save_to_library", True):
        lib_entry = asset_library.save_to_library(
            str(episode["project_id"]),
            kind=kind,
            label=full_label,
            image_path=dest_path,
            prompt=prompt,
            source_episode_id=episode_id,
        )
        saved_library_path = str(lib_entry.path)

    recorded = repo.upsert_asset(
        episode_id,
        kind=kind,
        label=full_label,
        path=str(dest_path),
        prompt=prompt,
        status="ready",
        metadata={
            "asset_key": key,
            "base_label": base_label,
            "variant": variant,
            "model": model,
            "provider": "antigravity",
            "submitted_by": "agent",
            "submitted_at": utc_now(),
            "sha256": digest,
            "width": width,
            "height": height,
            "has_alpha": has_alpha,
            "library_path": saved_library_path,
        },
    )

    # Link primary character PNG to project roster character if present.
    if kind == ASSET_KIND_CHARACTER and not variant:
        for char in repo.list_characters(str(episode["project_id"])):
            if str(char.get("name") or "").strip().lower() == base_label.lower():
                repo.update_character(str(char["id"]), image_asset_id=str(recorded["id"]))
                break

    repo.add_activity(episode_id, "mode_b_asset", f"Upserted {kind} asset '{full_label}' ({width}x{height})")
    return {
        **recorded,
        "asset_key": key,
        "filename": filename,
        "width": width,
        "height": height,
        "has_alpha": has_alpha,
        "chroma_cutout_applied": chroma_cutout_applied,
        "library_path": saved_library_path,
        "sha256": digest,
    }


def handle_build_scene_specs_auto(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("artist", "director", "acting_director", "orchestrator"))
    episode_id = str(args["episode_id"])
    episode = _require_episode(repo, episode_id)
    scenes = list(episode.get("storyboard") or [])
    if not scenes:
        raise ValueError(f"Episode {episode_id} has no storyboard yet")

    overwrite_manual = bool(args.get("overwrite_manual", False))
    cast = _effective_cast(repo, episode)
    acting = repo.get_acting_direction(episode_id) or {"scenes": []}
    acting_by_scene = {
        int(row.get("scene_number") or 0): row for row in (acting.get("scenes") or []) if isinstance(row, Mapping)
    }
    backgrounds = cluster_backgrounds(scenes)
    variants = character_action_variants(acting, scenes, cast)

    asset_paths: dict[str, str] = {}
    for row in repo.list_assets(episode_id):
        meta = row.get("metadata") or {}
        key = str(meta.get("asset_key") or scene_asset_key(str(row["kind"]), str(row["label"])))
        path = str(row.get("path") or "")
        if key and path:
            asset_paths[key] = path
    # Also allow library fallback paths if an asset was reused directly.
    for lib_entry in asset_library.list_library(str(episode["project_id"])):
        key = scene_asset_key(lib_entry.kind, lib_entry.label)
        asset_paths.setdefault(key, str(lib_entry.path))

    existing_specs = {int(row["scene_number"]): row for row in repo.list_specs(episode_id)}
    generated_count = 0
    preserved_count = 0
    prev_bg = ""

    for scene in scenes:
        num = int(scene.get("number") or 0)
        if num <= 0:
            continue
        existing = existing_specs.get(num)
        if existing and not overwrite_manual:
            existing_spec = existing.get("spec") or {}
            if existing_spec.get("manual_override") or str(existing.get("template") or "").startswith("action_"):
                preserved_count += 1
                prev_bg = str((existing_spec.get("assets") or {}).get("background") or prev_bg)
                continue

        duration = float(scene.get("target_duration_seconds") or 5.0)
        spec = build_scene_spec_direct(
            scene,
            backgrounds=backgrounds,
            asset_paths=asset_paths,
            characters=cast,
            acting_row=acting_by_scene.get(num),
            character_variants=variants,
            duration_seconds=duration,
            prev_background_key=prev_bg,
        )
        prev_bg = str((spec.get("assets") or {}).get("background") or prev_bg)
        repo.upsert_spec(episode_id, num, spec, template=str(spec.get("template") or "comic_scene_v2.html"))
        generated_count += 1

    repo.add_activity(
        episode_id,
        "mode_b_specs",
        f"Auto-built {generated_count} scene specs (preserved {preserved_count} manual overrides)",
    )
    return {
        "episode_id": episode_id,
        "generated": generated_count,
        "preserved_manual": preserved_count,
        "total_scenes": len(scenes),
        "available_assets": len(asset_paths),
    }


def handle_trigger_mode_b_pipeline(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("orchestrator", "artist", "publisher"))
    episode_id = str(args["episode_id"])
    episode = _require_episode(repo, episode_id)
    if str(episode.get("production_mode") or "") != "code":
        raise ValueError(f"Episode {episode_id} is not Mode B ('code'); got {episode.get('production_mode')!r}")

    kill = repo.get_kill_switch()
    if kill.get("enabled"):
        raise RuntimeError(f"Kill switch is active: {kill.get('reason') or 'operator paused pipeline'}")

    requested = args.get("stages") or ["video", "audio", "assemble"]
    allowed_stages = {"video", "audio", "assemble"}
    stages = [str(s).strip().lower() for s in requested if str(s).strip().lower() in allowed_stages]
    if not stages:
        raise ValueError("stages must contain at least one of: video, audio, assemble")

    queued_jobs: list[dict[str, Any]] = []
    for stage in stages:
        job = repo.create_job(episode_id, stage)
        queued_jobs.append({"job_id": job["id"], "kind": stage, "status": job["status"]})

    repo.add_activity(episode_id, "mode_b_pipeline", f"Queued Mode B stages: {', '.join(stages)}")
    return {
        "episode_id": episode_id,
        "production_mode": "code",
        "queued_jobs": queued_jobs,
    }


def handle_submit_package_metadata(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("publisher", "channel_manager", "orchestrator"))
    episode_id = str(args["episode_id"])
    _require_episode(repo, episode_id)
    saved = repo.save_episode_package(
        episode_id,
        title=str(args.get("title") or "").strip(),
        description=str(args.get("description") or ""),
        tags=args.get("tags") or (),
        chapters=args.get("chapters") or (),
        srt_text=str(args.get("srt_text") or ""),
        thumbnail_a_path=str(args.get("thumbnail_a_path") or ""),
        thumbnail_b_path=str(args.get("thumbnail_b_path") or ""),
    )
    repo.add_activity(episode_id, "package_metadata", f"Saved package metadata: {saved['title']}")
    return saved


def handle_schedule_publish(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("publisher", "orchestrator"))
    episode_id = str(args["episode_id"])
    _require_episode(repo, episode_id)
    planned_for = str(args.get("planned_for") or "").strip()
    if not planned_for:
        raise ValueError("planned_for (ISO-8601 timestamp) is required")

    force = bool(args.get("force", False))
    qc = repo.get_qc_verdict(episode_id)
    qc_verdict = str((qc or {}).get("verdict") or "").lower()
    if qc_verdict != "pass" and not force:
        raise ValueError(
            f"Cannot schedule publish: QC verdict is {qc_verdict or 'missing'} (expected 'pass'). "
            "Pass force=true only after logging rationale."
        )

    saved = repo.save_episode_package(
        episode_id,
        scheduled_for=planned_for,
        publish_status="scheduled",
    )
    repo.add_activity(episode_id, "schedule_publish", f"Scheduled publication for {planned_for}")
    return saved


def handle_create_episode_batch(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    _check_optional_role(args.get("role"), ("orchestrator",))
    project_id = str(args["project_id"])
    if not repo.get_project(project_id):
        raise ValueError(f"Project does not exist: {project_id}")

    titles = [str(t).strip() for t in (args.get("titles") or []) if str(t).strip()]
    count = int(args.get("count") or len(titles) or 1)
    if count < 1 or count > 50:
        raise ValueError("count must be between 1 and 50")

    mode = str(args.get("production_mode") or "code").strip().lower()
    if mode not in PRODUCTION_MODES:
        raise ValueError(f"Invalid production_mode: {mode!r}")
    series_mode = str(args.get("series_mode") or "serialized").strip().lower()
    batch_name = str(args.get("name") or f"Mode {mode.upper()} Batch ({count} episodes)").strip()

    created_episodes: list[dict[str, Any]] = []
    for index in range(count):
        title = titles[index] if index < len(titles) else f"{batch_name} — Episode {index + 1:02d}"
        ep = repo.create_episode(project_id, title, "", "", production_mode=mode)
        created_episodes.append({"episode_id": ep["id"], "title": ep["title"], "status": ep["status"]})

    batch = repo.create_episode_batch(
        project_id,
        [e["episode_id"] for e in created_episodes],
        name=batch_name,
        production_mode=mode,
        series_mode=series_mode,
    )
    return {
        "batch": batch,
        "episodes": created_episodes,
        "count": len(created_episodes),
        "next_episode_id": created_episodes[0]["episode_id"],
        "execution_guidance": (
            "Process episodes sequentially through subagents (one clean context per role/episode). "
            "If image quota runs out, mark blocked_reason='image_quota_exceeded' and resume later via get_batch_progress."
        ),
    }


def handle_get_batch_progress(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    batch_id = str(args.get("batch_id") or "").strip()
    project_id = str(args.get("project_id") or "").strip()
    if batch_id:
        batch = repo.get_episode_batch(batch_id)
        if not batch:
            raise ValueError(f"Batch does not exist: {batch_id}")
    else:
        batches = repo.list_episode_batches(project_id=project_id or None, limit=1)
        if not batches:
            return {"batch": None, "summary": {"total": 0}, "episodes": [], "next_episode_id": None}
        batch = batches[0]

    done_statuses = {"published", "awaiting_final_review", "final_approved", "video_ready"}
    items: list[dict[str, Any]] = []
    next_episode_id: str | None = None
    completed = 0
    blocked = 0
    in_progress = 0

    for eid in batch["episode_ids"]:
        ep = repo.get_episode(str(eid))
        if not ep:
            continue
        status = str(ep.get("status") or "")
        blocked_reason = str(ep.get("blocked_reason") or "")
        if blocked_reason or status == "blocked":
            blocked += 1
            if next_episode_id is None:
                next_episode_id = str(eid)
        elif status in done_statuses:
            completed += 1
        else:
            in_progress += 1
            if next_episode_id is None:
                next_episode_id = str(eid)
        items.append(
            {
                "episode_id": ep["id"],
                "title": ep["title"],
                "status": status,
                "blocked_reason": blocked_reason,
                "scene_count": len(ep.get("storyboard") or []),
                "asset_count": len(repo.list_assets(ep["id"])),
                "spec_count": len(repo.list_specs(ep["id"])),
            }
        )

    return {
        "batch": batch,
        "summary": {
            "total": len(items),
            "completed": completed,
            "blocked": blocked,
            "remaining": in_progress + blocked,
        },
        "next_episode_id": next_episode_id,
        "episodes": items,
    }


def dispatch_mode_b_tool(repo: StudioRepository, name: str, args: dict[str, Any]) -> Any:
    if name == "save_beats":
        return handle_save_beats(repo, args)
    if name == "save_episode_cast":
        return handle_save_episode_cast(repo, args)
    if name == "get_art_set_plan":
        return handle_get_art_set_plan(repo, args)
    if name == "upsert_project_asset":
        return handle_upsert_project_asset(repo, args)
    if name == "build_scene_specs_auto":
        return handle_build_scene_specs_auto(repo, args)
    if name == "trigger_mode_b_pipeline":
        return handle_trigger_mode_b_pipeline(repo, args)
    if name == "submit_package_metadata":
        return handle_submit_package_metadata(repo, args)
    if name == "schedule_publish":
        return handle_schedule_publish(repo, args)
    if name == "create_episode_batch":
        return handle_create_episode_batch(repo, args)
    if name == "get_batch_progress":
        return handle_get_batch_progress(repo, args)
    raise ValueError(f"Unknown Mode B v2 tool: {name}")
