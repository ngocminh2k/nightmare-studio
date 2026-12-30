//! Agent <-> Studio contract: 27 MCP tools (`app/mcp_agent_tools.py`).

use std::collections::HashSet;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use studio_core::acting_direction::{load_acting_policy, validate_acting_plan};
use studio_core::channel_manager::{
    diagnose_checkpoint, load_channel_manager_policy, validate_packaging_submission,
};
use studio_core::domain::utc_now_py_iso;
use studio_core::qc_rubric::{validate_verdict, AXIS_KEYS};
use studio_db::{check_optional_role, ROLE_ORDER};
use studio_media::mode_b::{
    extract_template_placeholders, list_mode_b_templates, register_novel_action_template,
};

use crate::error::{McpError, McpResult};
use crate::registry::{
    decode_base64_or_path, merge_json_object, opt_bool, opt_i64, opt_str, opt_str_or, req_i64,
    req_str, require_episode, validate_png_bytes, value_as_f64, value_as_i64, McpContext,
    ToolDescriptor,
};

pub const AGENT_TOOL_NAMES: &[&str] = &[
    "create_episode",
    "save_script",
    "save_storyboard",
    "save_acting_direction",
    "get_acting_direction",
    "save_packaging_review",
    "get_packaging_review",
    "record_video_checkpoint",
    "list_channel_learnings",
    "list_mode_b_templates",
    "register_action_template",
    "upsert_starting_frame",
    "upsert_spec",
    "get_episode_context",
    "get_character_digest",
    "get_digest_entry_history",
    "get_project_bible",
    "list_pending_tasks",
    "claim_task",
    "submit_task",
    "get_strategy",
    "update_strategy",
    "get_metrics",
    "submit_qc_verdict",
    "save_canon_entries",
    "save_character_digest",
    "log_decision",
];

pub fn is_agent_tool(name: &str) -> bool {
    AGENT_TOOL_NAMES.contains(&name)
}

pub fn agent_tool_descriptors() -> Vec<ToolDescriptor> {
    vec![
        ToolDescriptor::new(
            "create_episode",
            "Create a new episode under a project with a fixed production_mode (D-32): 'flow' = Mode A (muse2api: Meta Muse + Flow bridge), 'code' = Mode B (HyperFrames), 'gemini' = Mode C (Gemini API direct, code + LLM).",
            json!({
                "type": "object",
                "properties": {
                    "project_id": {"type": "string"},
                    "title": {"type": "string"},
                    "source_url": {"type": "string"},
                    "source_text": {"type": "string"},
                    "production_mode": {
                        "type": "string",
                        "enum": ["flow", "code", "gemini"],
                        "description": "Immutable for the episode lifetime (D-32).",
                    },
                    "role": {"type": "string"},
                },
                "required": ["project_id", "title"],
            }),
        ),
        ToolDescriptor::new(
            "save_script",
            "Store agent-authored narration script verbatim on an episode (D-52, AC-I3-04).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "script_md": {"type": "string"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "script_md"],
            }),
        ),
        ToolDescriptor::new(
            "save_storyboard",
            "Store agent-authored storyboard scenes on an episode (D-52, D-55).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "scenes": {"type": "array", "items": {"type": "object"}},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "scenes"],
            }),
        ),
        ToolDescriptor::new(
            "save_acting_direction",
            "Store validated per-scene acting & rig choreography (rig_mode, active_joints, required_action_asset, motivation). Acting Director role only (D-124).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "scenes": {"type": "array", "items": {"type": "object"}},
                    "summary": {"type": "string"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "scenes"],
            }),
        ),
        ToolDescriptor::new(
            "get_acting_direction",
            "Read per-scene acting & rig choreography authored by Acting Director (D-124).",
            json!({
                "type": "object",
                "properties": {"episode_id": {"type": "string"}},
                "required": ["episode_id"],
            }),
        ),
        ToolDescriptor::new(
            "save_packaging_review",
            "Adversarially critique & approve/reject YouTube Thumbnail, Title, Description, Chapters & Tags against benchmark channels before publishing. Channel Manager role only (D-125).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "package": {"type": "object"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "package"],
            }),
        ),
        ToolDescriptor::new(
            "get_packaging_review",
            "Read the Channel Manager's pre-publish packaging review for an episode (D-125).",
            json!({
                "type": "object",
                "properties": {"episode_id": {"type": "string"}},
                "required": ["episode_id"],
            }),
        ),
        ToolDescriptor::new(
            "record_video_checkpoint",
            "Record 12h/24h/48h post-publish YouTube metrics (views, impressions, CTR, avg_view_pct), run automated diagnosis, and store channel learnings. Channel Manager role only (D-125).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "video_id": {"type": "string"},
                    "checkpoint_hours": {"type": "integer", "enum": [12, 24, 48]},
                    "metrics": {"type": "object"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "video_id", "checkpoint_hours", "metrics"],
            }),
        ),
        ToolDescriptor::new(
            "list_channel_learnings",
            "List accumulated YouTube packaging & retention lessons from 12h/24h/48h checkpoints (D-125).",
            json!({
                "type": "object",
                "properties": {
                    "project_id": {"type": "string"},
                    "limit": {"type": "integer"},
                },
            }),
        ),
        ToolDescriptor::new(
            "list_mode_b_templates",
            "Discover all Mode B HTML templates currently on disk (including novel action_*.html templates) along with their required asset & variable placeholders (D-128).",
            json!({"type": "object", "properties": {}}),
        ),
        ToolDescriptor::new(
            "register_action_template",
            "Validate (assert_valid_template) and persist a brand-new agent-authored action_<slug>.html Mode B HyperFrames template when a story requires an action not yet in templates/mode_b/ (D-128).",
            json!({
                "type": "object",
                "properties": {
                    "slug": {"type": "string"},
                    "html": {"type": "string"},
                    "overwrite": {"type": "boolean"},
                    "role": {"type": "string"},
                },
                "required": ["slug", "html"],
            }),
        ),
        ToolDescriptor::new(
            "upsert_starting_frame",
            "Submit an agent-generated PNG starting frame (base64 image_bytes or image_path) for a scene (D-56, D-61).",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "upsert_spec",
            "Store an agent-authored Mode B scene spec JSON verbatim alongside optional template reference (D-73).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "scene_number": {"type": "integer"},
                    "spec_json": {"description": "Arbitrary JSON object or JSON string"},
                    "template": {"type": "string"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "scene_number", "spec_json"],
            }),
        ),
        ToolDescriptor::new(
            "get_episode_context",
            "Read full episode context: episode, project bible, characters, starting frames, specs, canon, QC verdict, metrics.",
            json!({
                "type": "object",
                "properties": {"episode_id": {"type": "string"}},
                "required": ["episode_id"],
            }),
        ),
        ToolDescriptor::new(
            "get_character_digest",
            "Read two-tier character memory digest for a project (defaults to status='current', D-83/D-85).",
            json!({
                "type": "object",
                "properties": {
                    "project_id": {"type": "string"},
                    "character_id": {"type": "string"},
                    "status": {"type": "string", "enum": ["current", "superseded"]},
                },
                "required": ["project_id"],
            }),
        ),
        ToolDescriptor::new(
            "get_digest_entry_history",
            "Look up historical/superseded character digest entries by episode or scene numbers (D-85).",
            json!({
                "type": "object",
                "properties": {
                    "character_id": {"type": "string"},
                    "episode_id": {"type": "string"},
                    "scene_numbers": {"type": "array", "items": {"type": "integer"}},
                },
                "required": ["character_id"],
            }),
        ),
        ToolDescriptor::new(
            "get_project_bible",
            "Read project bible, character roster, and 12-character roster summary (D-80).",
            json!({
                "type": "object",
                "properties": {"project_id": {"type": "string"}},
                "required": ["project_id"],
            }),
        ),
        ToolDescriptor::new(
            "list_pending_tasks",
            "List pending agent_tasks, optionally filtered by role (D-89).",
            json!({
                "type": "object",
                "properties": {
                    "role": {"type": "string"},
                    "limit": {"type": "integer"},
                },
                "required": [],
            }),
        ),
        ToolDescriptor::new(
            "claim_task",
            "Claim a pending agent task for its owning role (D-89).",
            json!({
                "type": "object",
                "properties": {
                    "task_id": {"type": "string"},
                    "role": {"type": "string"},
                },
                "required": ["task_id", "role"],
            }),
        ),
        ToolDescriptor::new(
            "submit_task",
            "Submit the result of a claimed agent task (D-89, D-91).",
            json!({
                "type": "object",
                "properties": {
                    "task_id": {"type": "string"},
                    "role": {"type": "string"},
                    "result": {"type": "object"},
                    "status": {"type": "string", "enum": ["completed", "failed"]},
                },
                "required": ["task_id", "role", "result"],
            }),
        ),
        ToolDescriptor::new(
            "get_strategy",
            "Read project_strategy for a project (D-71, D-88).",
            json!({
                "type": "object",
                "properties": {
                    "project_id": {"type": "string"},
                    "role": {"type": "string"},
                },
                "required": ["project_id"],
            }),
        ),
        ToolDescriptor::new(
            "update_strategy",
            "Update project_strategy with rationale and evidence. Orchestrator only (D-88).",
            json!({
                "type": "object",
                "properties": {
                    "project_id": {"type": "string"},
                    "strategy": {"type": "object"},
                    "rationale": {"type": "string"},
                    "evidence_json": {"type": "object"},
                    "role": {"type": "string"},
                },
                "required": ["project_id", "strategy", "rationale"],
            }),
        ),
        ToolDescriptor::new(
            "get_metrics",
            "Read stored video metrics. Orchestrator only when role is provided (D-88).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "limit": {"type": "integer"},
                    "role": {"type": "string"},
                },
                "required": [],
            }),
        ),
        ToolDescriptor::new(
            "submit_qc_verdict",
            "Submit creative QC pass/fail verdict and failing scenes. QC role only (D-65, D-88).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "verdict": {"type": "object"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "verdict"],
            }),
        ),
        ToolDescriptor::new(
            "save_canon_entries",
            "Append canon entries for an episode (Narrator, D-34/D-86).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "entries": {"type": "array", "items": {"type": "object"}},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "entries"],
            }),
        ),
        ToolDescriptor::new(
            "save_character_digest",
            "Write canon-backed 4-field character digest entries for a published episode (D-84/D-86).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "entries": {"type": "array", "items": {"type": "object"}},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "entries"],
            }),
        ),
        ToolDescriptor::new(
            "log_decision",
            "Record an agent decision with rationale and evidence strength (D-24, R-PIPE-03).",
            json!({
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
            }),
        ),
    ]
}

pub fn dispatch_agent_tool(
    ctx: &McpContext,
    name: &str,
    args: &Map<String, Value>,
) -> McpResult<Value> {
    match name {
        "create_episode" => {
            check_optional_role(opt_str(args, "role"), &["orchestrator"])?;
            let project_id = req_str(args, "project_id")?;
            let title = req_str(args, "title")?;
            let source_url = opt_str_or(args, "source_url", "");
            let source_text = opt_str_or(args, "source_text", "");
            let production_mode = opt_str_or(args, "production_mode", "flow");
            Ok(ctx.repo.create_episode(
                project_id,
                title,
                source_url,
                source_text,
                production_mode,
            )?)
        }
        "save_script" => handle_save_script(ctx, args),
        "save_storyboard" => handle_save_storyboard(ctx, args),
        "save_acting_direction" => handle_save_acting_direction(ctx, args),
        "get_acting_direction" => {
            let episode_id = req_str(args, "episode_id")?;
            Ok(ctx
                .repo
                .get_acting_direction(episode_id)?
                .unwrap_or_else(|| {
                    json!({
                        "episode_id": episode_id,
                        "summary": "",
                        "scenes": [],
                        "scene_count": 0,
                    })
                }))
        }
        "save_packaging_review" => handle_save_packaging_review(ctx, args),
        "get_packaging_review" => {
            let episode_id = req_str(args, "episode_id")?;
            Ok(ctx
                .repo
                .get_packaging_review(episode_id)?
                .unwrap_or_else(|| {
                    json!({
                        "episode_id": episode_id,
                        "verdict": "pending",
                        "violations": [],
                        "warnings": [],
                    })
                }))
        }
        "record_video_checkpoint" => handle_record_video_checkpoint(ctx, args),
        "list_channel_learnings" => {
            let project_id = opt_str(args, "project_id");
            let limit = opt_i64(args, "limit", 20).max(0) as usize;
            let items = ctx.repo.list_channel_learnings(project_id, limit)?;
            let total = items.len();
            Ok(json!({"learnings": items, "total": total}))
        }
        "list_mode_b_templates" => handle_list_mode_b_templates(ctx),
        "register_action_template" => handle_register_action_template(ctx, args),
        "upsert_starting_frame" => handle_upsert_starting_frame(ctx, args),
        "upsert_spec" => handle_upsert_spec(ctx, args),
        "get_episode_context" => handle_get_episode_context(ctx, args),
        "get_character_digest" => {
            let project_id = req_str(args, "project_id")?;
            let character_id = opt_str(args, "character_id");
            let status = opt_str_or(args, "status", "current");
            let entries = ctx
                .repo
                .get_character_digest(project_id, character_id, status)?;
            Ok(json!({
                "project_id": project_id,
                "status": status,
                "entries": entries,
            }))
        }
        "get_digest_entry_history" => {
            let character_id = req_str(args, "character_id")?;
            let episode_id = opt_str(args, "episode_id");
            let scene_nums: Option<Vec<i64>> = args
                .get("scene_numbers")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(value_as_i64).collect());
            let entries = ctx.repo.get_digest_entry_history(
                character_id,
                episode_id,
                scene_nums.as_deref(),
            )?;
            Ok(json!({
                "character_id": character_id,
                "entries": entries,
            }))
        }
        "get_project_bible" => {
            let project_id = req_str(args, "project_id")?;
            let project = ctx.repo.get_project(project_id)?.ok_or_else(|| {
                McpError::NotFound(format!("Project does not exist: {project_id}"))
            })?;
            Ok(json!({
                "project": project,
                "characters": ctx.repo.list_characters(Some(project_id))?,
                "roster_summary": ctx.repo.roster_summary(project_id)?,
            }))
        }
        "list_pending_tasks" => {
            let role = opt_str(args, "role");
            let limit = opt_i64(args, "limit", 50).max(0) as usize;
            let tasks = ctx.repo.list_pending_tasks(role, limit)?;
            let total = tasks.len();
            Ok(json!({"tasks": tasks, "total": total}))
        }
        "claim_task" => {
            let task_id = req_str(args, "task_id")?;
            let role = req_str(args, "role")?;
            Ok(ctx.repo.claim_task(task_id, role)?)
        }
        "submit_task" => {
            let task_id = req_str(args, "task_id")?;
            let role = req_str(args, "role")?;
            let result = args.get("result").ok_or_else(|| {
                McpError::InvalidInput("Missing required object argument: result".to_string())
            })?;
            let status = opt_str_or(args, "status", "completed");
            Ok(ctx.repo.submit_task(task_id, role, result, status)?)
        }
        "get_strategy" => {
            // Fixed per agent_roles.py: every valid role (or omitted role) may read project strategy.
            check_optional_role(opt_str(args, "role"), &ROLE_ORDER)?;
            let project_id = req_str(args, "project_id")?;
            Ok(json!({
                "project_id": project_id,
                "strategy": ctx.repo.get_strategy(project_id)?,
            }))
        }
        "update_strategy" => {
            let effective = check_optional_role(opt_str(args, "role"), &["orchestrator"])?
                .unwrap_or("orchestrator");
            let project_id = req_str(args, "project_id")?;
            let strategy = args.get("strategy").ok_or_else(|| {
                McpError::InvalidInput("Missing required object argument: strategy".to_string())
            })?;
            let rationale = opt_str_or(args, "rationale", "");
            let evidence = args
                .get("evidence_json")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            Ok(ctx
                .repo
                .update_strategy(project_id, strategy, rationale, &evidence, effective)?)
        }
        "get_metrics" => {
            check_optional_role(opt_str(args, "role"), &["orchestrator", "channel_manager"])?;
            let episode_id = opt_str(args, "episode_id");
            let limit = opt_i64(args, "limit", 50).max(0) as usize;
            let items = ctx.repo.list_video_metrics(episode_id, limit)?;
            let total = items.len();
            Ok(json!({"metrics": items, "total": total}))
        }
        "submit_qc_verdict" => handle_submit_qc_verdict(ctx, args),
        "save_canon_entries" => {
            check_optional_role(opt_str(args, "role"), &["narrator", "orchestrator"])?;
            let episode_id = req_str(args, "episode_id")?;
            let entries = args
                .get("entries")
                .and_then(Value::as_array)
                .ok_or_else(|| McpError::InvalidInput("entries must be a list".to_string()))?;
            let saved = ctx.repo.save_canon_entries(episode_id, entries)?;
            let count = saved.len();
            Ok(json!({"episode_id": episode_id, "saved": saved, "count": count}))
        }
        "save_character_digest" => {
            check_optional_role(opt_str(args, "role"), &["narrator", "orchestrator"])?;
            let episode_id = req_str(args, "episode_id")?;
            let entries = args
                .get("entries")
                .and_then(Value::as_array)
                .ok_or_else(|| McpError::InvalidInput("entries must be a list".to_string()))?;
            let saved = ctx.repo.save_character_digest(episode_id, entries)?;
            let count = saved.len();
            Ok(json!({"episode_id": episode_id, "saved": saved, "count": count}))
        }
        "log_decision" => {
            let decision_type = req_str(args, "decision_type")?;
            let rationale = opt_str_or(args, "rationale", "");
            let evidence = args
                .get("evidence_json")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let strength = opt_str_or(args, "evidence_strength", "weak");
            let episode_id = opt_str(args, "episode_id");
            let project_id = opt_str(args, "project_id");
            Ok(ctx.repo.log_decision(
                decision_type,
                rationale,
                &evidence,
                strength,
                episode_id,
                project_id,
            )?)
        }
        _ => Err(McpError::UnknownTool(format!("Unknown agent tool: {name}"))),
    }
}

fn handle_save_script(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(opt_str(args, "role"), &["narrator", "orchestrator"])?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;
    let script_md = args
        .get("script_md")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            McpError::InvalidInput("script_md must be a non-empty string".to_string())
        })?;
    let updated = ctx.repo.update_episode(
        episode_id,
        &json!({
            "script_draft": script_md,
            "script_final": script_md,
        }),
    )?;
    ctx.repo.add_activity(
        episode_id,
        "script",
        &format!(
            "Agent submitted script verbatim ({} chars)",
            script_md.chars().count()
        ),
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "status": updated.as_ref().and_then(|u| u.get("status")).and_then(Value::as_str).unwrap_or(""),
        "chars": script_md.chars().count(),
        "words": script_md.split_whitespace().count(),
    }))
}

fn normalize_storyboard_scene(raw: &Value, index: usize) -> McpResult<Value> {
    let Some(obj) = raw.as_object() else {
        return Err(McpError::InvalidInput(format!(
            "Storyboard scene #{index} must be an object"
        )));
    };
    let mut scene = obj.clone();
    let number = scene
        .get("scene_number")
        .and_then(value_as_i64)
        .filter(|&n| n != 0)
        .or_else(|| {
            scene
                .get("number")
                .and_then(value_as_i64)
                .filter(|&n| n != 0)
        })
        .unwrap_or(index as i64);
    if number < 1 {
        return Err(McpError::InvalidInput(format!(
            "Invalid scene number: {number}"
        )));
    }
    scene.insert("number".to_string(), json!(number));
    scene.insert("scene_number".to_string(), json!(number));
    if !scene.contains_key("target_duration_seconds") {
        if let Some(dur) = scene.get("target_duration").and_then(value_as_f64) {
            scene.insert("target_duration_seconds".to_string(), json!(dur));
        }
    }
    if !scene.contains_key("prompt") {
        if let Some(img_prompt) = scene.get("image_prompt").and_then(Value::as_str) {
            scene.insert("prompt".to_string(), json!(img_prompt));
        }
    }
    scene
        .entry("asset_status".to_string())
        .or_insert_with(|| json!("pending"));
    Ok(Value::Object(scene))
}

fn handle_save_storyboard(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(opt_str(args, "role"), &["director", "orchestrator"])?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;
    let scenes = args
        .get("scenes")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            McpError::InvalidInput("scenes must be a non-empty list of scene objects".to_string())
        })?;
    let mut normalized = Vec::with_capacity(scenes.len());
    for (idx, item) in scenes.iter().enumerate() {
        normalized.push(normalize_storyboard_scene(item, idx + 1)?);
    }
    let updated = ctx
        .repo
        .update_episode(episode_id, &json!({"storyboard": normalized}))?;
    ctx.repo.add_activity(
        episode_id,
        "storyboard",
        &format!("Agent submitted storyboard ({} scene(s))", normalized.len()),
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "status": updated.as_ref().and_then(|u| u.get("status")).and_then(Value::as_str).unwrap_or(""),
        "scene_count": normalized.len(),
    }))
}

fn handle_save_acting_direction(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let effective =
        check_optional_role(opt_str(args, "role"), &["acting_director", "orchestrator"])?
            .unwrap_or("acting_director");
    let episode_id = req_str(args, "episode_id")?;
    let scenes = args
        .get("scenes")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::InvalidInput("scenes must be a JSON array".to_string()))?;
    let summary = opt_str_or(args, "summary", "");

    let policy_path = ctx.config_dir.join("prompt").join("acting_direction.yaml");
    let policy = if policy_path.is_file() {
        load_acting_policy(Some(&policy_path))?
    } else {
        load_acting_policy(None)?
    };
    let validated = validate_acting_plan(scenes, Some(&policy))?;
    Ok(ctx
        .repo
        .save_acting_direction(episode_id, summary, &Value::Array(validated), effective)?)
}

fn handle_save_packaging_review(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let effective =
        check_optional_role(opt_str(args, "role"), &["channel_manager", "orchestrator"])?
            .unwrap_or("channel_manager");
    let episode_id = req_str(args, "episode_id")?;
    let package = args
        .get("package")
        .filter(|v| v.is_object())
        .ok_or_else(|| McpError::InvalidInput("package must be a JSON object".to_string()))?;

    let policy_path = ctx.config_dir.join("prompt").join("channel_manager.yaml");
    let policy = if policy_path.is_file() {
        load_channel_manager_policy(Some(&policy_path))?
    } else {
        load_channel_manager_policy(None)?
    };
    let eval = validate_packaging_submission(package, Some(&policy))?;
    let verdict = eval
        .get("verdict")
        .and_then(Value::as_str)
        .unwrap_or("reject");
    let score = eval.get("score").and_then(Value::as_f64).unwrap_or(1.0);
    let violations = eval.get("violations").cloned().unwrap_or_else(|| json!([]));
    let warnings = eval.get("warnings").cloned().unwrap_or_else(|| json!([]));
    let critique_notes = eval
        .get("critique_notes")
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(ctx.repo.save_packaging_review(
        episode_id,
        package,
        verdict,
        score,
        &violations,
        &warnings,
        critique_notes,
        effective,
    )?)
}

fn handle_record_video_checkpoint(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let effective =
        check_optional_role(opt_str(args, "role"), &["channel_manager", "orchestrator"])?
            .unwrap_or("channel_manager");
    let episode_id = req_str(args, "episode_id")?;
    let video_id = req_str(args, "video_id")?;
    let checkpoint_hours = req_i64(args, "checkpoint_hours")?;
    let metrics = args
        .get("metrics")
        .filter(|v| v.is_object())
        .ok_or_else(|| McpError::InvalidInput("metrics must be a JSON object".to_string()))?;

    let policy_path = ctx.config_dir.join("prompt").join("channel_manager.yaml");
    let policy = if policy_path.is_file() {
        load_channel_manager_policy(Some(&policy_path))?
    } else {
        load_channel_manager_policy(None)?
    };
    let diagnosis = diagnose_checkpoint(checkpoint_hours, metrics, Some(&policy))?;
    Ok(ctx.repo.record_video_checkpoint(
        episode_id,
        video_id,
        checkpoint_hours,
        metrics,
        &diagnosis,
        effective,
    )?)
}

fn handle_list_mode_b_templates(ctx: &McpContext) -> McpResult<Value> {
    let mut templates = Vec::new();
    for path in list_mode_b_templates(&ctx.templates_dir) {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(html) = std::fs::read_to_string(&path) else {
            continue;
        };
        let ph = extract_template_placeholders(&html);
        templates.push(json!({
            "template": name,
            "is_action": name.starts_with("action_"),
            "asset_placeholders": ph.assets,
            "variable_placeholders": ph.variables,
        }));
    }
    let total = templates.len();
    Ok(json!({"templates": templates, "total": total}))
}

fn handle_register_action_template(
    ctx: &McpContext,
    args: &Map<String, Value>,
) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["artist", "acting_director", "orchestrator"],
    )?;
    let slug = req_str(args, "slug")?;
    let html = req_str(args, "html")?;
    let overwrite = opt_bool(args, "overwrite", false);
    let saved_path = register_novel_action_template(slug, html, &ctx.templates_dir, overwrite)?;
    let ph = extract_template_placeholders(html);
    let name = saved_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    Ok(json!({
        "template": name,
        "path": saved_path.to_string_lossy(),
        "asset_placeholders": ph.assets,
        "variable_placeholders": ph.variables,
    }))
}

fn handle_upsert_starting_frame(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(opt_str(args, "role"), &["artist", "orchestrator"])?;
    let episode_id = req_str(args, "episode_id")?;
    let episode = require_episode(ctx, episode_id)?;
    let scene_num = req_i64(args, "scene_number")?;
    if scene_num < 1 {
        return Err(McpError::InvalidInput(format!(
            "scene_number must be >= 1, got {scene_num}"
        )));
    }

    if let Some(sb) = episode.get("storyboard").and_then(Value::as_array) {
        if !sb.is_empty() {
            let known: HashSet<i64> = sb
                .iter()
                .filter_map(|s| {
                    s.get("number")
                        .or_else(|| s.get("scene_number"))
                        .and_then(value_as_i64)
                })
                .collect();
            if !known.contains(&scene_num) {
                return Err(McpError::InvalidInput(format!(
                    "Scene {scene_num} does not exist in episode {episode_id} storyboard"
                )));
            }
        }
    }

    let png_data = decode_base64_or_path(
        opt_str(args, "image_bytes"),
        opt_str(args, "image_path"),
        "upsert_starting_frame requires image_bytes (base64) or image_path",
    )?;
    let (width, height, _color_type) = validate_png_bytes(&png_data)?;
    let digest = hex::encode(Sha256::digest(&png_data));

    let dest_dir = ctx.episode_output_dir(episode_id)?.join("assets");
    std::fs::create_dir_all(&dest_dir)?;
    let dest_path = dest_dir.join(format!("scene-{scene_num:03}.png"));
    std::fs::write(&dest_path, &png_data)?;

    let submitted_at = utc_now_py_iso();
    let prompt = opt_str_or(args, "prompt", "");
    let model = opt_str_or(args, "model", "nano-banana-3");
    let meta = json!({
        "submitted_by": "agent",
        "submitted_at": submitted_at,
        "sha256": digest,
        "width": width,
        "height": height,
        "bytes": png_data.len(),
    });
    let recorded = ctx.repo.upsert_starting_frame(
        episode_id,
        scene_num,
        &dest_path.to_string_lossy(),
        prompt,
        "antigravity",
        model,
        "generated",
        Some(&meta),
        "agent",
    )?;
    Ok(merge_json_object(
        recorded,
        json!({
            "submitted_by": "agent",
            "submitted_at": submitted_at,
            "width": width,
            "height": height,
            "sha256": digest,
        }),
    ))
}

fn handle_upsert_spec(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["artist", "director", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    let scene_num = req_i64(args, "scene_number")?;
    let raw_spec = args.get("spec_json").ok_or_else(|| {
        McpError::InvalidInput("Missing required argument: spec_json".to_string())
    })?;
    let parsed_spec: Value = match raw_spec {
        Value::String(s) => serde_json::from_str(s).map_err(|e| {
            McpError::InvalidInput(format!("spec_json string is not valid JSON: {e}"))
        })?,
        other => other.clone(),
    };
    let template = opt_str_or(args, "template", "");
    Ok(ctx
        .repo
        .upsert_spec(episode_id, scene_num, &parsed_spec, template)?)
}

fn handle_get_episode_context(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let episode_id = req_str(args, "episode_id")?;
    let episode = require_episode(ctx, episode_id)?;
    let project_id = episode
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(json!({
        "episode": episode,
        "project": ctx.repo.get_project(project_id)?,
        "characters": ctx.repo.list_characters(Some(project_id))?,
        "episode_cast": ctx.repo.get_episode_cast(episode_id)?,
        "assets": ctx.repo.list_assets(episode_id)?,
        "starting_frames": ctx.repo.list_starting_frames(episode_id)?,
        "specs": ctx.repo.list_specs(episode_id)?,
        "acting_direction": ctx.repo.get_acting_direction(episode_id)?,
        "packaging_review": ctx.repo.get_packaging_review(episode_id)?,
        "package": ctx.repo.get_episode_package(episode_id)?,
        "video_checkpoints": ctx.repo.list_video_checkpoints(episode_id)?,
        "canon_entries": ctx.repo.list_canon_entries(Some(episode_id), None)?,
        "qc_verdict": ctx.repo.get_latest_qc_verdict(episode_id)?,
        "metrics": ctx.repo.list_video_metrics(Some(episode_id), 50)?,
    }))
}

fn handle_submit_qc_verdict(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let effective = check_optional_role(opt_str(args, "role"), &["qc"])?.unwrap_or("qc");
    let episode_id = req_str(args, "episode_id")?;
    let verdict = args
        .get("verdict")
        .filter(|v| v.is_object())
        .ok_or_else(|| McpError::InvalidInput("verdict must be a JSON object".to_string()))?;

    // If the caller supplies rubric axis scores, enforce full `qc_rubric::validate_verdict` rules.
    let uses_rubric_axes = verdict
        .get("scores")
        .and_then(Value::as_object)
        .is_some_and(|scores| AXIS_KEYS.iter().any(|k| scores.contains_key(*k)));
    if uses_rubric_axes {
        let mut candidate = verdict.clone();
        if let Some(obj) = candidate.as_object_mut() {
            obj.entry("episode_id".to_string())
                .or_insert_with(|| json!(episode_id));
        }
        let violations = validate_verdict(&candidate, None);
        if !violations.is_empty() {
            return Err(McpError::InvalidInput(format!(
                "QC verdict failed rubric validation: {}",
                violations.join("; ")
            )));
        }
    }

    Ok(ctx.repo.save_qc_verdict(episode_id, verdict, effective)?)
}
