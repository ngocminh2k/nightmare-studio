"""Agent <-> Studio MCP tool schemas and handlers (M2, D-55…D-92).

Separated from ``app/mcp_server.py`` to keep both modules concise and cohesive.
Every handler takes a :class:`~app.repository.StudioRepository` instance so it
never touches provider factories (TTS/Flow) when performing pure state or asset
persistence.
"""

from __future__ import annotations

import base64
import binascii
import hashlib
import struct
from pathlib import Path
from typing import Any

from .agent_roles import require_role
from .mcp_agent_runtime_tools import (
    AGENT_RUNTIME_TOOL_NAMES,
    AGENT_RUNTIME_TOOLS,
    dispatch_agent_runtime_tool,
)
from .mcp_mode_b_tools import MODE_B_V2_TOOL_NAMES, MODE_B_V2_TOOLS, dispatch_mode_b_tool
from .repository import StudioRepository, utc_now

_PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"

AGENT_TOOLS: list[dict[str, Any]] = [
    {
        "name": "create_episode",
        "description": (
            "Create a new episode under a project with a fixed production_mode (D-32): "
            "'flow' = Mode A (Google Flow / muse2api), 'code' = Mode B (HyperFrames), "
            "'gemini' = Mode C (Gemini API trực tiếp, code + LLM)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_id": {"type": "string"},
                "title": {"type": "string"},
                "source_url": {"type": "string"},
                "source_text": {"type": "string"},
                "story_id": {"type": "string", "description": "Story library ID; when present title/source fields are snapshotted from the library."},
                "production_mode": {
                    "type": "string",
                    "enum": ["flow", "code", "gemini"],
                    "description": "Immutable for the episode lifetime (D-32).",
                },
                "role": {"type": "string"},
            },
            "required": ["project_id", "title"],
        },
    },
    {
        "name": "save_script",
        "description": "Store agent-authored narration script verbatim on an episode (D-52, AC-I3-04).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "script_md": {"type": "string"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "script_md"],
        },
    },
    {
        "name": "save_storyboard",
        "description": "Store agent-authored storyboard scenes on an episode (D-52, D-55).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "scenes": {"type": "array", "items": {"type": "object"}},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "scenes"],
        },
    },
    {
        "name": "save_acting_direction",
        "description": (
            "Store validated per-scene acting & rig choreography (rig_mode, active_joints, "
            "required_action_asset, motivation). Acting Director role only (D-124)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "scenes": {"type": "array", "items": {"type": "object"}},
                "summary": {"type": "string"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "scenes"],
        },
    },
    {
        "name": "get_acting_direction",
        "description": "Read per-scene acting & rig choreography authored by Acting Director (D-124).",
        "inputSchema": {
            "type": "object",
            "properties": {"episode_id": {"type": "string"}},
            "required": ["episode_id"],
        },
    },
    {
        "name": "save_packaging_review",
        "description": (
            "Adversarially critique & approve/reject YouTube Thumbnail, Title, Description, Chapters & Tags "
            "against benchmark channels before publishing. Channel Manager role only (D-125)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "package": {"type": "object"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "package"],
        },
    },
    {
        "name": "get_packaging_review",
        "description": "Read the Channel Manager's pre-publish packaging review for an episode (D-125).",
        "inputSchema": {
            "type": "object",
            "properties": {"episode_id": {"type": "string"}},
            "required": ["episode_id"],
        },
    },
    {
        "name": "record_video_checkpoint",
        "description": (
            "Record 12h/24h/48h post-publish YouTube metrics (views, impressions, CTR, avg_view_pct), "
            "run automated diagnosis, and store channel learnings. Channel Manager role only (D-125)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "video_id": {"type": "string"},
                "checkpoint_hours": {"type": "integer", "enum": [12, 24, 48]},
                "metrics": {"type": "object"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "video_id", "checkpoint_hours", "metrics"],
        },
    },
    {
        "name": "list_channel_learnings",
        "description": "List accumulated YouTube packaging & retention lessons from 12h/24h/48h checkpoints (D-125).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_id": {"type": "string"},
                "limit": {"type": "integer"},
            },
        },
    },
    {
        "name": "list_mode_b_templates",
        "description": (
            "Discover all Mode B HTML templates currently on disk (including novel action_*.html templates) "
            "along with their required asset & variable placeholders (D-128)."
        ),
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "register_action_template",
        "description": (
            "Validate (assert_valid_template) and persist a brand-new agent-authored action_<slug>.html "
            "Mode B HyperFrames template when a story requires an action not yet in templates/mode_b/ (D-128)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "slug": {"type": "string"},
                "html": {"type": "string"},
                "overwrite": {"type": "boolean"},
                "role": {"type": "string"},
            },
            "required": ["slug", "html"],
        },
    },
    {
        "name": "upsert_starting_frame",
        "description": "Submit an agent-generated PNG starting frame (base64 image_bytes or image_path) for a scene (D-56, D-61).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "scene_number": {"type": "integer"},
                "image_bytes": {"type": "string", "description": "Base64-encoded PNG bytes"},
                "image_path": {"type": "string", "description": "Path to a PNG file on disk"},
                "prompt": {"type": "string"},
                "model": {"type": "string"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "scene_number"],
        },
    },
    {
        "name": "upsert_spec",
        "description": "Store an agent-authored Mode B scene spec JSON verbatim alongside optional template reference (D-73).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "scene_number": {"type": "integer"},
                "spec_json": {"description": "Arbitrary JSON object or JSON string"},
                "template": {"type": "string"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "scene_number", "spec_json"],
        },
    },
    {
        "name": "get_episode_context",
        "description": "Read full episode context: episode, project bible, characters, starting frames, specs, canon, QC verdict, metrics.",
        "inputSchema": {
            "type": "object",
            "properties": {"episode_id": {"type": "string"}},
            "required": ["episode_id"],
        },
    },
    {
        "name": "get_character_digest",
        "description": "Read two-tier character memory digest for a project (defaults to status='current', D-83/D-85).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_id": {"type": "string"},
                "character_id": {"type": "string"},
                "status": {"type": "string", "enum": ["current", "superseded"]},
            },
            "required": ["project_id"],
        },
    },
    {
        "name": "get_digest_entry_history",
        "description": "Look up historical/superseded character digest entries by episode or scene numbers (D-85).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "character_id": {"type": "string"},
                "episode_id": {"type": "string"},
                "scene_numbers": {"type": "array", "items": {"type": "integer"}},
            },
            "required": ["character_id"],
        },
    },
    {
        "name": "get_project_bible",
        "description": "Read project bible, character roster, and 12-character roster summary (D-80).",
        "inputSchema": {
            "type": "object",
            "properties": {"project_id": {"type": "string"}},
            "required": ["project_id"],
        },
    },
    {
        "name": "list_pending_tasks",
        "description": "List pending agent_tasks, optionally filtered by role (D-89).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "role": {"type": "string"},
                "limit": {"type": "integer"},
            },
            "required": [],
        },
    },
    {
        "name": "claim_task",
        "description": "Claim a pending agent task for its owning role (D-89).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {"type": "string"},
                "role": {"type": "string"},
            },
            "required": ["task_id", "role"],
        },
    },
    {
        "name": "submit_task",
        "description": "Submit the result of a claimed agent task (D-89, D-91).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {"type": "string"},
                "role": {"type": "string"},
                "result": {"type": "object"},
                "status": {"type": "string", "enum": ["completed", "failed"]},
            },
            "required": ["task_id", "role", "result"],
        },
    },
    {
        "name": "get_strategy",
        "description": "Read project_strategy for a project (D-71, D-88).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_id": {"type": "string"},
                "role": {"type": "string"},
            },
            "required": ["project_id"],
        },
    },
    {
        "name": "update_strategy",
        "description": "Update project_strategy with rationale and evidence. Orchestrator only (D-88).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_id": {"type": "string"},
                "strategy": {"type": "object"},
                "rationale": {"type": "string"},
                "evidence_json": {"type": "object"},
                "role": {"type": "string"},
            },
            "required": ["project_id", "strategy", "rationale"],
        },
    },
    {
        "name": "get_metrics",
        "description": "Read stored video metrics. Orchestrator only when role is provided (D-88).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "limit": {"type": "integer"},
                "role": {"type": "string"},
            },
            "required": [],
        },
    },
    {
        "name": "submit_qc_verdict",
        "description": "Submit creative QC pass/fail verdict and failing scenes. QC role only (D-65, D-88).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "verdict": {"type": "object"},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "verdict"],
        },
    },
    {
        "name": "save_canon_entries",
        "description": "Append canon entries for an episode (Narrator, D-34/D-86).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "entries": {"type": "array", "items": {"type": "object"}},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "entries"],
        },
    },
    {
        "name": "save_character_digest",
        "description": "Write canon-backed 4-field character digest entries for a published episode (D-84/D-86).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "episode_id": {"type": "string"},
                "entries": {"type": "array", "items": {"type": "object"}},
                "role": {"type": "string"},
            },
            "required": ["episode_id", "entries"],
        },
    },
    {
        "name": "log_decision",
        "description": "Record an agent decision with rationale and evidence strength (D-24, R-PIPE-03).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "decision_type": {"type": "string"},
                "rationale": {"type": "string"},
                "evidence_json": {"type": "object"},
                "evidence_strength": {"type": "string", "enum": ["weak", "medium", "strong"]},
                "episode_id": {"type": "string"},
                "project_id": {"type": "string"},
            },
            "required": ["decision_type", "rationale"],
        },
    },
    {
        "name": "list_story_library",
        "description": "List stories from the project library with lifecycle, filters, ranking and exclusion metadata.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_id": {"type": "string"}, "status": {"type": "string"},
                "genre": {"type": "string"}, "topic": {"type": "string"},
                "tag": {"type": "string"}, "search": {"type": "string"},
                "eligible_only": {"type": "boolean"}, "limit": {"type": "integer"},
                "offset": {"type": "integer"},
            },
            "required": ["project_id"],
        },
    },
    {
        "name": "get_story_ranking",
        "description": "Read latest immutable ranking snapshots and evidence for a project.",
        "inputSchema": {"type": "object", "properties": {"project_id": {"type": "string"}, "limit": {"type": "integer"}}, "required": ["project_id"]},
    },
    {
        "name": "select_story",
        "description": "Atomically reserve one eligible story for flow, code or gemini; selection history is mandatory.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project_id": {"type": "string"}, "story_id": {"type": "string"},
                "production_mode": {"type": "string", "enum": ["flow", "code", "gemini"]},
                "trigger": {"type": "string"}, "actor": {"type": "string"}, "rationale": {"type": "string"},
            },
            "required": ["project_id", "production_mode"],
        },
    },
    *MODE_B_V2_TOOLS,
    *AGENT_RUNTIME_TOOLS,
]

AGENT_TOOL_NAMES: frozenset[str] = frozenset(tool["name"] for tool in AGENT_TOOLS)


def check_optional_role(role: Any, allowed: tuple[str, ...]) -> str | None:
    """Validate optional role argument; omitted role stays allowed for direct HTTP callers."""
    if role is None or str(role).strip() == "":
        return None
    canonical = str(role).strip()
    require_role(canonical, allowed)
    return canonical


def validate_png_bytes(data: bytes) -> tuple[int, int]:
    """Verify real PNG magic bytes and extract (width, height) from the IHDR chunk."""
    if len(data) < 24 or data[:8] != _PNG_SIGNATURE or data[12:16] != b"IHDR":
        raise ValueError("Invalid image: payload is not a valid PNG file (missing PNG signature or IHDR)")
    width, height = struct.unpack(">II", data[16:24])
    if width <= 0 or height <= 0:
        raise ValueError(f"Invalid PNG dimensions: {width}x{height}")
    return int(width), int(height)


def _decode_png_payload(image_bytes: str | None, image_path: str | None) -> bytes:
    if image_bytes:
        try:
            return base64.b64decode(image_bytes, validate=True)
        except (binascii.Error, ValueError) as exc:
            raise ValueError(f"image_bytes is not valid base64: {exc}") from exc
    if image_path:
        src = Path(image_path)
        if not src.is_file():
            raise ValueError(f"image_path does not exist: {image_path}")
        return src.read_bytes()
    raise ValueError("upsert_starting_frame requires image_bytes (base64) or image_path")


def _normalize_storyboard_scene(raw: dict[str, Any], index: int) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValueError(f"Storyboard scene #{index} must be an object")
    scene = dict(raw)
    number = int(scene.get("scene_number") or scene.get("number") or index)
    if number < 1:
        raise ValueError(f"Invalid scene number: {number}")
    scene["number"] = number
    scene["scene_number"] = number
    if "target_duration" in scene and "target_duration_seconds" not in scene:
        scene["target_duration_seconds"] = float(scene["target_duration"])
    if "image_prompt" in scene and "prompt" not in scene:
        scene["prompt"] = str(scene["image_prompt"])
    scene.setdefault("asset_status", "pending")
    return scene


def handle_save_script(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    check_optional_role(args.get("role"), ("narrator", "orchestrator"))
    episode_id = args["episode_id"]
    script_md = args["script_md"]
    if not repo.get_episode(episode_id):
        raise ValueError(f"Episode does not exist: {episode_id}")
    if not isinstance(script_md, str) or not script_md.strip():
        raise ValueError("script_md must be a non-empty string")
    updated = repo.update_episode(episode_id, script_draft=script_md, script_final=script_md)
    repo.add_activity(episode_id, "script", f"Agent submitted script verbatim ({len(script_md)} chars)")
    return {
        "episode_id": episode_id,
        "status": updated["status"] if updated else "",
        "chars": len(script_md),
        "words": len(script_md.split()),
    }


def handle_save_storyboard(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    check_optional_role(args.get("role"), ("director", "orchestrator"))
    episode_id = args["episode_id"]
    scenes = args["scenes"]
    if not repo.get_episode(episode_id):
        raise ValueError(f"Episode does not exist: {episode_id}")
    if not isinstance(scenes, list) or not scenes:
        raise ValueError("scenes must be a non-empty list of scene objects")
    normalized = [_normalize_storyboard_scene(item, idx) for idx, item in enumerate(scenes, start=1)]
    updated = repo.update_episode(episode_id, storyboard=normalized)
    repo.add_activity(episode_id, "storyboard", f"Agent submitted storyboard ({len(normalized)} scene(s))")
    return {
        "episode_id": episode_id,
        "status": updated["status"] if updated else "",
        "scene_count": len(normalized),
    }


def handle_upsert_starting_frame(repo: StudioRepository, args: dict[str, Any]) -> dict[str, Any]:
    check_optional_role(args.get("role"), ("artist", "orchestrator"))
    episode_id = args["episode_id"]
    episode = repo.get_episode(episode_id)
    if not episode:
        raise ValueError(f"Episode does not exist: {episode_id}")
    scene_num = int(args["scene_number"])
    if scene_num < 1:
        raise ValueError(f"scene_number must be >= 1, got {args['scene_number']!r}")
    storyboard = episode.get("storyboard") or []
    if storyboard:
        known = {int(s.get("number") or s.get("scene_number") or 0) for s in storyboard}
        if scene_num not in known:
            raise ValueError(f"Scene {scene_num} does not exist in episode {episode_id} storyboard")

    png_data = _decode_png_payload(args.get("image_bytes"), args.get("image_path"))
    width, height = validate_png_bytes(png_data)
    digest = hashlib.sha256(png_data).hexdigest()

    dest_dir = repo.database_path.parent / "outputs" / episode_id / "assets"
    dest_dir.mkdir(parents=True, exist_ok=True)
    dest_path = dest_dir / f"scene-{scene_num:03d}.png"
    dest_path.write_bytes(png_data)

    submitted_at = utc_now()
    recorded = repo.upsert_starting_frame(
        episode_id,
        scene_num,
        str(dest_path),
        prompt=str(args.get("prompt") or ""),
        provider="antigravity",
        model=str(args.get("model") or "nano-banana-3"),
        status="generated",
        submitted_by="agent",
        metadata={
            "submitted_by": "agent",
            "submitted_at": submitted_at,
            "sha256": digest,
            "width": width,
            "height": height,
            "bytes": len(png_data),
        },
    )
    return {
        **recorded,
        "submitted_by": "agent",
        "submitted_at": submitted_at,
        "width": width,
        "height": height,
        "sha256": digest,
    }


def dispatch_agent_tool(repo: StudioRepository, name: str, args: dict[str, Any]) -> Any:
    """Execute one Agent <-> Studio contract MCP tool against ``repo``."""
    if name == "create_episode":
        check_optional_role(args.get("role"), ("orchestrator",))
        if args.get("story_id"):
            return repo.create_episode_from_story(
                args["project_id"], args["story_id"],
                production_mode=args.get("production_mode", "flow"),
                trigger="mcp", actor=str(args.get("role") or "agent"),
            )
        return repo.create_episode(
            args["project_id"],
            args["title"],
            args.get("source_url", ""),
            args.get("source_text", ""),
            production_mode=args.get("production_mode", "flow"),
            source_type="manual",
        )
    if name == "list_story_library":
        return {
            "stories": repo.list_stories(
                args["project_id"], status=args.get("status"), genre=args.get("genre"),
                topic=args.get("topic"), tag=args.get("tag"), search=args.get("search"),
                eligible_only=bool(args.get("eligible_only", False)),
                limit=int(args.get("limit", 50)), offset=int(args.get("offset", 0)),
            ),
        }
    if name == "get_story_ranking":
        return {"ranking": repo.latest_ranking(args["project_id"], limit=int(args.get("limit", 50)))}
    if name == "select_story":
        return repo.select_next_story(
            args["project_id"], story_id=args.get("story_id"),
            production_mode=args.get("production_mode", "flow"),
            trigger=args.get("trigger", "mcp"), actor=args.get("actor", "agent"),
            rationale=args.get("rationale", ""),
        )
    if name == "save_script":
        return handle_save_script(repo, args)
    if name == "save_storyboard":
        return handle_save_storyboard(repo, args)
    if name == "save_acting_direction":
        effective = check_optional_role(args.get("role"), ("acting_director", "orchestrator")) or "acting_director"
        return repo.save_acting_direction(
            args["episode_id"],
            args["scenes"],
            summary=str(args.get("summary") or ""),
            role=effective,
        )
    if name == "get_acting_direction":
        result = repo.get_acting_direction(args["episode_id"])
        return result or {"episode_id": args["episode_id"], "summary": "", "scenes": [], "scene_count": 0}
    if name == "upsert_starting_frame":
        return handle_upsert_starting_frame(repo, args)
    if name == "upsert_spec":
        check_optional_role(args.get("role"), ("artist", "director", "orchestrator"))
        return repo.upsert_spec(
            args["episode_id"],
            int(args["scene_number"]),
            args["spec_json"],
            template=str(args.get("template") or ""),
        )
    if name == "get_episode_context":
        episode_id = args["episode_id"]
        episode = repo.get_episode(episode_id)
        if not episode:
            raise ValueError(f"Episode does not exist: {episode_id}")
        return {
            "episode": episode,
            "project": repo.get_project(episode["project_id"]),
            "characters": repo.list_characters(episode["project_id"]),
            "episode_cast": repo.get_episode_cast(episode_id),
            "assets": repo.list_assets(episode_id),
            "starting_frames": repo.list_starting_frames(episode_id),
            "specs": repo.list_specs(episode_id),
            "acting_direction": repo.get_acting_direction(episode_id),
            "packaging_review": repo.get_packaging_review(episode_id),
            "package": repo.get_episode_package(episode_id),
            "video_checkpoints": repo.list_video_checkpoints(episode_id),
            "canon_entries": repo.list_canon_entries(episode_id=episode_id),
            "qc_verdict": repo.get_qc_verdict(episode_id),
            "metrics": repo.list_video_metrics(episode_id=episode_id),
        }
    if name == "get_character_digest":
        status = args.get("status", "current")
        entries = repo.get_character_digest(args["project_id"], character_id=args.get("character_id"), status=status)
        return {"project_id": args["project_id"], "status": status, "entries": entries}
    if name == "get_digest_entry_history":
        entries = repo.get_digest_entry_history(
            args["character_id"],
            episode_id=args.get("episode_id"),
            scene_numbers=args.get("scene_numbers"),
        )
        return {"character_id": args["character_id"], "entries": entries}
    if name == "get_project_bible":
        project_id = args["project_id"]
        project = repo.get_project(project_id)
        if not project:
            raise ValueError(f"Project does not exist: {project_id}")
        return {
            "project": project,
            "characters": repo.list_characters(project_id),
            "roster_summary": repo.character_roster_summary(project_id),
        }
    if name == "list_pending_tasks":
        tasks = repo.list_pending_tasks(role=args.get("role"), limit=int(args.get("limit", 50)))
        return {"tasks": tasks, "total": len(tasks)}
    if name == "claim_task":
        return repo.claim_task(args["task_id"], args["role"])
    if name == "submit_task":
        return repo.submit_task(args["task_id"], args["role"], args["result"], status=args.get("status", "completed"))
    if name == "get_strategy":
        check_optional_role(args.get("role"), ("orchestrator",))
        return {"project_id": args["project_id"], "strategy": repo.get_strategy(args["project_id"])}
    if name == "update_strategy":
        effective = check_optional_role(args.get("role"), ("orchestrator",)) or "orchestrator"
        return repo.update_strategy(
            args["project_id"],
            args["strategy"],
            args["rationale"],
            args.get("evidence_json") or {},
            role=effective,
        )
    if name == "get_metrics":
        check_optional_role(args.get("role"), ("orchestrator", "channel_manager"))
        items = repo.list_video_metrics(episode_id=args.get("episode_id"), limit=int(args.get("limit", 50)))
        return {"metrics": items, "total": len(items)}
    if name == "save_packaging_review":
        effective = check_optional_role(args.get("role"), ("channel_manager", "orchestrator")) or "channel_manager"
        return repo.save_packaging_review(args["episode_id"], args["package"], role=effective)
    if name == "get_packaging_review":
        result = repo.get_packaging_review(args["episode_id"])
        return result or {"episode_id": args["episode_id"], "verdict": "pending", "violations": [], "warnings": []}
    if name == "record_video_checkpoint":
        effective = check_optional_role(args.get("role"), ("channel_manager", "orchestrator")) or "channel_manager"
        return repo.record_video_checkpoint(
            args["episode_id"],
            args["video_id"],
            int(args["checkpoint_hours"]),
            args["metrics"],
            role=effective,
        )
    if name == "list_channel_learnings":
        items = repo.list_channel_learnings(project_id=args.get("project_id"), limit=int(args.get("limit", 20)))
        return {"learnings": items, "total": len(items)}
    if name == "list_mode_b_templates":
        from . import mode_b

        root = mode_b.DEFAULT_TEMPLATES_DIR
        templates = []
        if root.is_dir():
            for p in sorted(root.glob("*.html")):
                ph = mode_b.extract_template_placeholders(p.read_text(encoding="utf-8"))
                templates.append(
                    {
                        "template": p.name,
                        "is_action": p.name.startswith("action_"),
                        "asset_placeholders": ph["assets"],
                        "variable_placeholders": ph["variables"],
                    }
                )
        return {"templates": templates, "total": len(templates)}
    if name == "register_action_template":
        from . import mode_b

        check_optional_role(args.get("role"), ("artist", "acting_director", "orchestrator"))
        saved_path = mode_b.register_novel_action_template(
            args["slug"],
            args["html"],
            overwrite=bool(args.get("overwrite", False)),
        )
        ph = mode_b.extract_template_placeholders(args["html"])
        return {
            "template": saved_path.name,
            "path": str(saved_path),
            "asset_placeholders": ph["assets"],
            "variable_placeholders": ph["variables"],
        }
    if name == "submit_qc_verdict":
        effective = check_optional_role(args.get("role"), ("qc",)) or "qc"
        return repo.save_qc_verdict(args["episode_id"], args["verdict"], role=effective)
    if name == "save_canon_entries":
        check_optional_role(args.get("role"), ("narrator", "orchestrator"))
        saved = repo.save_canon_entries(args["episode_id"], args["entries"])
        return {"episode_id": args["episode_id"], "saved": saved, "count": len(saved)}
    if name == "save_character_digest":
        check_optional_role(args.get("role"), ("narrator", "orchestrator"))
        saved = repo.save_character_digest(args["episode_id"], args["entries"])
        return {"episode_id": args["episode_id"], "saved": saved, "count": len(saved)}
    if name == "log_decision":
        return repo.save_decision(
            args["decision_type"],
            args["rationale"],
            args.get("evidence_json") or {},
            args.get("evidence_strength", "weak"),
            episode_id=args.get("episode_id"),
            project_id=args.get("project_id"),
        )
    if name in MODE_B_V2_TOOL_NAMES:
        return dispatch_mode_b_tool(repo, name, args)
    if name in AGENT_RUNTIME_TOOL_NAMES:
        return dispatch_agent_runtime_tool(repo, name, args)
    raise ValueError(f"Unknown tool: {name}")
