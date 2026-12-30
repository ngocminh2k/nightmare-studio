//! Mode B v2 & Multi-Episode Batch: 10 MCP tools (`app/mcp_mode_b_tools.py`).

use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use studio_core::asset_library;
use studio_core::domain::{utc_now_py_iso, PRODUCTION_MODES};
use studio_db::{check_optional_role, EpisodePackageInput};
use studio_media::image_ops::maybe_apply_chroma_cutout_with_flag;
use studio_pipeline::mode_c::{
    asset_filename, scene_asset_key, ASSET_KIND_BACKGROUND, ASSET_KIND_CHARACTER,
};
use studio_pipeline::mode_c_pipeline::{
    build_scene_spec_direct, character_action_variants, character_states_from_acting,
    cluster_backgrounds,
};
use studio_pipeline::scheduler::stage_resource;

use crate::error::{McpError, McpResult};
use crate::registry::{
    decode_base64_or_path, merge_json_object, opt_bool, opt_i64, opt_str, opt_str_or, opt_str_vec,
    parse_row_metadata, req_str, require_episode, validate_png_bytes, value_as_f64, value_as_i64,
    McpContext, ToolDescriptor,
};

pub const MODE_B_TOOL_NAMES: &[&str] = &[
    "save_beats",
    "save_episode_cast",
    "get_art_set_plan",
    "upsert_project_asset",
    "build_scene_specs_auto",
    "trigger_mode_b_pipeline",
    "submit_package_metadata",
    "schedule_publish",
    "create_episode_batch",
    "get_batch_progress",
];

const VALID_ASSET_KINDS: &[&str] = &["character", "background", "prop"];
const ALLOWED_PIPELINE_STAGES: &[&str] = &["video", "audio", "assemble"];
const DONE_STATUSES: &[&str] = &[
    "published",
    "awaiting_final_review",
    "final_approved",
    "video_ready",
];

pub fn is_mode_b_tool(name: &str) -> bool {
    MODE_B_TOOL_NAMES.contains(&name)
}

pub fn mode_b_tool_descriptors() -> Vec<ToolDescriptor> {
    vec![
        ToolDescriptor::new(
            "save_beats",
            "Store Narrator-authored story beats and tension curve in episodes.script_draft (Mode B v2 step 2).",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "save_episode_cast",
            "Save episode cast roster: reuse project roster profiles unchanged, add guest characters and horror entities (role='entity') with English/Vietnamese aliases (Mode B v2 step 5).",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "get_art_set_plan",
            "Compute deterministic Mode B/C Art Set plan: background clusters (auto diversity floor >= ceil(scenes/5.5), e.g. 40 for 219 scenes when max_backgrounds is unset/0), character action variants from acting_direction, and reusable assets already present in asset_library (Mode B v2 step 7).",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "max_backgrounds": {"type": "integer"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id"],
            }),
        ),
        ToolDescriptor::new(
            "upsert_project_asset",
            "Submit an agent-generated Mode B PNG asset (character RGBA, action variant, entity, background, or prop) into assets table and project asset_library (Mode B v2 step 7).",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "build_scene_specs_auto",
            "Deterministically build baseline Mode B scene_specs (0 ghost asset keys, D-153) from storyboard + acting_direction + assets. Preserves scenes manually overridden via upsert_spec.",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "overwrite_manual": {"type": "boolean"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id"],
            }),
        ),
        ToolDescriptor::new(
            "trigger_mode_b_pipeline",
            "Queue mechanical Studio stages for a Mode B episode (video render, audio TTS, assemble) respecting the DB kill switch and resource semaphores.",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "submit_package_metadata",
            "Store YouTube package metadata (title, description, tags, chapters, srt_text, thumbnail_a_path, thumbnail_b_path). Publisher or Orchestrator.",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "schedule_publish",
            "Schedule an episode for publication at ISO-8601 planned_for timestamp. Requires passing QC verdict unless force=true is explicitly logged.",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "planned_for": {"type": "string"},
                    "force": {"type": "boolean"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id", "planned_for"],
            }),
        ),
        ToolDescriptor::new(
            "create_episode_batch",
            "Create a batch queue of N episodes (e.g. 10 Mode B episodes) tracked in SQLite so Orchestrator processes them sequentially with clean subagent contexts and resume-on-quota.",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "get_batch_progress",
            "Read compact progress for a multi-episode batch (completed, blocked, queued counts, and next_episode_id to process next without bloating Orchestrator context).",
            json!({
                "type": "object",
                "properties": {
                    "batch_id": {"type": "string"},
                    "project_id": {"type": "string"},
                },
                "required": [],
            }),
        ),
    ]
}

pub fn dispatch_mode_b_tool(
    ctx: &McpContext,
    name: &str,
    args: &Map<String, Value>,
) -> McpResult<Value> {
    match name {
        "save_beats" => handle_save_beats(ctx, args),
        "save_episode_cast" => handle_save_episode_cast(ctx, args),
        "get_art_set_plan" => handle_get_art_set_plan(ctx, args),
        "upsert_project_asset" => handle_upsert_project_asset(ctx, args),
        "build_scene_specs_auto" => handle_build_scene_specs_auto(ctx, args),
        "trigger_mode_b_pipeline" => handle_trigger_mode_b_pipeline(ctx, args),
        "submit_package_metadata" => handle_submit_package_metadata(ctx, args),
        "schedule_publish" => handle_schedule_publish(ctx, args),
        "create_episode_batch" => handle_create_episode_batch(ctx, args),
        "get_batch_progress" => handle_get_batch_progress(ctx, args),
        _ => Err(McpError::UnknownTool(format!(
            "Unknown Mode B v2 tool: {name}"
        ))),
    }
}

fn effective_cast(ctx: &McpContext, episode: &Value) -> McpResult<Vec<Value>> {
    let ep_id = episode.get("id").and_then(Value::as_str).unwrap_or("");
    let cast = ctx.repo.get_episode_cast(ep_id)?;
    if !cast.is_empty() {
        return Ok(cast);
    }
    let project_id = episode
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(ctx.repo.list_characters(Some(project_id))?)
}

fn handle_save_beats(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(opt_str(args, "role"), &["narrator", "orchestrator"])?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;
    let beats = args
        .get("beats")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| McpError::InvalidInput("beats must be a non-empty list".to_string()))?;

    let mut cleaned = Vec::with_capacity(beats.len());
    for (idx, item) in beats.iter().enumerate() {
        let beat_text = item
            .as_object()
            .and_then(|o| o.get("beat"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                McpError::InvalidInput(format!(
                    "Beat #{} must contain a non-empty 'beat' string",
                    idx + 1
                ))
            })?;
        let tension = item
            .as_object()
            .and_then(|o| o.get("tension"))
            .and_then(value_as_f64)
            .unwrap_or(5.0);
        cleaned.push(json!({
            "index": idx + 1,
            "beat": beat_text,
            "tension": tension,
        }));
    }

    let draft_payload = serde_json::to_string_pretty(&json!({"beats": cleaned}))?;
    ctx.repo
        .update_episode(episode_id, &json!({"script_draft": draft_payload}))?;
    ctx.repo.add_activity(
        episode_id,
        "mode_b_beats",
        &format!("Saved {} story beats", cleaned.len()),
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "beat_count": cleaned.len(),
        "beats": cleaned,
    }))
}

fn handle_save_episode_cast(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["director", "acting_director", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    let episode = require_episode(ctx, episode_id)?;
    let raw_cast = args
        .get("cast")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| McpError::InvalidInput("cast must be a non-empty list".to_string()))?;

    let project_id = episode
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut roster: HashMap<String, Value> = HashMap::new();
    for c in ctx.repo.list_characters(Some(project_id))? {
        let key = c
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if !key.is_empty() {
            roster.insert(key, c);
        }
    }

    let mut normalized = Vec::with_capacity(raw_cast.len());
    for item in raw_cast {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() {
            return Err(McpError::InvalidInput(
                "Every cast entry requires a non-empty name".to_string(),
            ));
        }
        let existing = roster.get(&name.to_lowercase());
        let aliases = opt_str_vec(obj, "aliases");
        let is_protag = existing
            .and_then(|e| e.get("is_protagonist"))
            .and_then(value_as_i64)
            .unwrap_or(0)
            != 0;
        let role = opt_str(obj, "role")
            .map(|r| r.trim().to_lowercase())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| {
                if is_protag {
                    "protagonist".to_string()
                } else {
                    "guest".to_string()
                }
            });
        let profile = match existing {
            Some(e) => e
                .get("profile")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            None => opt_str_or(obj, "profile", "").trim().to_string(),
        };
        let canonical_name = existing
            .and_then(|e| e.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(name)
            .to_string();
        let char_id = existing
            .and_then(|e| e.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        normalized.push(json!({
            "name": canonical_name,
            "role": role,
            "profile": profile,
            "aliases": aliases,
            "reused_from_roster": existing.is_some(),
            "character_id": char_id,
        }));
    }

    let saved = ctx.repo.save_episode_cast(episode_id, &normalized)?;
    let cast_path = ctx
        .episode_output_dir(episode_id)?
        .join("episode_cast.json");
    let file_payload = json!({
        "episode_id": episode_id,
        "characters": normalized,
    });
    std::fs::write(&cast_path, serde_json::to_string_pretty(&file_payload)?)?;
    ctx.repo.add_activity(
        episode_id,
        "mode_b_cast",
        &format!("Saved episode cast ({} entries)", normalized.len()),
    )?;
    Ok(saved)
}

fn handle_get_art_set_plan(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["artist", "acting_director", "director", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    let episode = require_episode(ctx, episode_id)?;
    let project_id = episode
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            McpError::InvalidInput(format!("Episode {episode_id} has no storyboard yet"))
        })?;

    let cast = effective_cast(ctx, &episode)?;
    let acting = ctx
        .repo
        .get_acting_direction(episode_id)?
        .unwrap_or_else(|| json!({"scenes": []}));
    let max_bg = opt_i64(args, "max_backgrounds", 0).max(0) as usize;
    let bg_clusters = cluster_backgrounds(scenes, max_bg);
    let action_variants = character_action_variants(&acting, scenes, &cast);
    let char_states = character_states_from_acting(&acting, scenes, &cast);

    let mut existing_assets: HashMap<String, Value> = HashMap::new();
    for row in ctx.repo.list_assets(episode_id)? {
        let meta = parse_row_metadata(&row);
        let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
        let label = row.get("label").and_then(Value::as_str).unwrap_or("");
        let key = meta
            .get("asset_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| scene_asset_key(kind, label));
        existing_assets.insert(key, row);
    }

    let lib_root = Some(ctx.library_root.as_path());
    let mut planned_bgs = Vec::new();
    for cluster in &bg_clusters {
        let label = cluster
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if label.is_empty() {
            continue;
        }
        let key = scene_asset_key(ASSET_KIND_BACKGROUND, label);
        let lib_entry =
            asset_library::find_by_label(project_id, label, Some(ASSET_KIND_BACKGROUND), lib_root);
        let ep_entry = existing_assets.get(&key);
        let existing_path = ep_entry
            .and_then(|e| e.get("path"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                lib_entry
                    .as_ref()
                    .map(|e| e.path.to_string_lossy().to_string())
            })
            .unwrap_or_default();
        planned_bgs.push(json!({
            "kind": ASSET_KIND_BACKGROUND,
            "label": label,
            "key": key,
            "filename": asset_filename(ASSET_KIND_BACKGROUND, label),
            "scene_numbers": cluster.get("scene_numbers").cloned().unwrap_or_else(|| json!([])),
            "hint": cluster.get("hint").and_then(Value::as_str).unwrap_or(""),
            "reused": ep_entry.is_some() || lib_entry.is_some(),
            "existing_path": existing_path,
        }));
    }

    let mut planned_chars = Vec::new();
    for char_entry in &cast {
        let name = char_entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let role = char_entry
            .get("role")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("character");
        let variants = action_variants.get(name).map(Vec::as_slice).unwrap_or(&[]);
        if !variants.is_empty() {
            for v in variants {
                let v_slug = v
                    .get("variant")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let full_label = if v_slug.is_empty() {
                    name.to_string()
                } else {
                    format!("{name}__{v_slug}")
                };
                let key = scene_asset_key(ASSET_KIND_CHARACTER, &full_label);
                let lib_entry = asset_library::find_by_label(
                    project_id,
                    &full_label,
                    Some(ASSET_KIND_CHARACTER),
                    lib_root,
                );
                let ep_entry = existing_assets.get(&key);
                let existing_path = ep_entry
                    .and_then(|e| e.get("path"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        lib_entry
                            .as_ref()
                            .map(|e| e.path.to_string_lossy().to_string())
                    })
                    .unwrap_or_default();
                planned_chars.push(json!({
                    "kind": ASSET_KIND_CHARACTER,
                    "label": full_label,
                    "base_label": name,
                    "variant": v_slug,
                    "role": role,
                    "key": key,
                    "filename": asset_filename(ASSET_KIND_CHARACTER, &full_label),
                    "state": v.get("state").and_then(Value::as_str).unwrap_or(""),
                    "scene_numbers": v.get("scenes").cloned().unwrap_or_else(|| json!([])),
                    "reused": ep_entry.is_some() || lib_entry.is_some(),
                    "existing_path": existing_path,
                }));
            }
        } else {
            let key = scene_asset_key(ASSET_KIND_CHARACTER, name);
            let lib_entry = asset_library::find_by_label(
                project_id,
                name,
                Some(ASSET_KIND_CHARACTER),
                lib_root,
            );
            let ep_entry = existing_assets.get(&key);
            let state = char_states
                .get(name)
                .and_then(|s| s.first())
                .and_then(|s| s.get("motivation"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let existing_path = ep_entry
                .and_then(|e| e.get("path"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    lib_entry
                        .as_ref()
                        .map(|e| e.path.to_string_lossy().to_string())
                })
                .unwrap_or_default();
            planned_chars.push(json!({
                "kind": ASSET_KIND_CHARACTER,
                "label": name,
                "base_label": name,
                "variant": "",
                "role": role,
                "key": key,
                "filename": asset_filename(ASSET_KIND_CHARACTER, name),
                "state": state,
                "scene_numbers": [],
                "reused": ep_entry.is_some() || lib_entry.is_some(),
                "existing_path": existing_path,
            }));
        }
    }

    let total_assets = planned_bgs.len() + planned_chars.len();
    let reused_count = planned_bgs
        .iter()
        .chain(planned_chars.iter())
        .filter(|item| item.get("reused").and_then(Value::as_bool).unwrap_or(false))
        .count();

    Ok(json!({
        "episode_id": episode_id,
        "project_id": project_id,
        "backgrounds": planned_bgs,
        "characters": planned_chars,
        "total_assets": total_assets,
        "reused_count": reused_count,
        "to_generate_count": total_assets.saturating_sub(reused_count),
    }))
}

fn handle_upsert_project_asset(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(opt_str(args, "role"), &["artist", "orchestrator"])?;
    let episode_id = req_str(args, "episode_id")?;
    let episode = require_episode(ctx, episode_id)?;
    let project_id = episode
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let kind = req_str(args, "kind")?.trim().to_lowercase();
    if !VALID_ASSET_KINDS.contains(&kind.as_str()) {
        return Err(McpError::InvalidInput(format!(
            "Invalid asset kind '{kind}'; expected one of {VALID_ASSET_KINDS:?}"
        )));
    }
    let label = req_str(args, "label")?.trim().to_string();
    let variant = opt_str_or(args, "variant", "").trim().to_string();
    let full_label = if !variant.is_empty() && !label.contains("__") {
        format!("{label}__{variant}")
    } else {
        label.clone()
    };
    let base_label = label.split("__").next().unwrap_or(&label).to_string();

    let raw_bytes = decode_base64_or_path(
        opt_str(args, "image_bytes"),
        opt_str(args, "image_path"),
        "Provide either image_bytes (base64 PNG) or image_path",
    )?;
    let (mut width, mut height, mut color_type) = validate_png_bytes(&raw_bytes)?;
    let mut png_data = raw_bytes;
    let mut chroma_cutout_applied = false;
    if (kind == ASSET_KIND_CHARACTER || kind == "prop")
        && opt_bool(args, "extract_chroma_alpha", true)
    {
        let (processed, applied) = maybe_apply_chroma_cutout_with_flag(&png_data)?;
        if applied {
            let (nw, nh, nct) = validate_png_bytes(&processed)?;
            width = nw;
            height = nh;
            color_type = nct;
            png_data = processed;
            chroma_cutout_applied = true;
        }
    }
    let has_alpha = color_type == 4 || color_type == 6;
    let digest = hex::encode(Sha256::digest(&png_data));

    let key = scene_asset_key(&kind, &full_label);
    let filename = asset_filename(&kind, &full_label);
    let dest_dir = ctx.episode_output_dir(episode_id)?.join("assets");
    std::fs::create_dir_all(&dest_dir)?;
    let dest_path = dest_dir.join(&filename);
    std::fs::write(&dest_path, &png_data)?;

    let prompt = opt_str_or(args, "prompt", "");
    let model = opt_str_or(args, "model", "nano-banana-3");
    let mut saved_library_path = String::new();
    if opt_bool(args, "save_to_library", true) {
        let lib_entry = asset_library::save_to_library(
            project_id,
            &kind,
            &full_label,
            &dest_path,
            prompt,
            episode_id,
            Some(&ctx.library_root),
        )?;
        saved_library_path = lib_entry.path.to_string_lossy().to_string();
    }

    let meta = json!({
        "asset_key": key,
        "base_label": base_label,
        "variant": variant,
        "model": model,
        "provider": "antigravity",
        "submitted_by": "agent",
        "submitted_at": utc_now_py_iso(),
        "sha256": digest,
        "width": width,
        "height": height,
        "has_alpha": has_alpha,
        "library_path": saved_library_path,
    });
    let recorded = ctx.repo.upsert_asset(
        episode_id,
        &kind,
        &full_label,
        &dest_path.to_string_lossy(),
        None,
        prompt,
        "ready",
        Some(&meta),
    )?;

    // Link primary character PNG to project roster character if present.
    if kind == ASSET_KIND_CHARACTER && variant.is_empty() {
        let asset_id = recorded.get("id").and_then(Value::as_str).unwrap_or("");
        for char_row in ctx.repo.list_characters(Some(project_id))? {
            let cname = char_row
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if cname.eq_ignore_ascii_case(&base_label) {
                if let Some(cid) = char_row.get("id").and_then(Value::as_str) {
                    let _ = ctx
                        .repo
                        .update_character(cid, &json!({"image_asset_id": asset_id}))?;
                }
                break;
            }
        }
    }

    ctx.repo.add_activity(
        episode_id,
        "mode_b_asset",
        &format!("Upserted {kind} asset '{full_label}' ({width}x{height})"),
    )?;
    Ok(merge_json_object(
        recorded,
        json!({
            "asset_key": key,
            "filename": filename,
            "width": width,
            "height": height,
            "has_alpha": has_alpha,
            "chroma_cutout_applied": chroma_cutout_applied,
            "library_path": saved_library_path,
            "sha256": digest,
        }),
    ))
}

fn handle_build_scene_specs_auto(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["artist", "director", "acting_director", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    let episode = require_episode(ctx, episode_id)?;
    let project_id = episode
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            McpError::InvalidInput(format!("Episode {episode_id} has no storyboard yet"))
        })?;

    let overwrite_manual = opt_bool(args, "overwrite_manual", false);
    let cast = effective_cast(ctx, &episode)?;
    let acting = ctx
        .repo
        .get_acting_direction(episode_id)?
        .unwrap_or_else(|| json!({"scenes": []}));
    let mut acting_by_scene: HashMap<i64, Value> = HashMap::new();
    if let Some(arr) = acting.get("scenes").and_then(Value::as_array) {
        for row in arr {
            if let Some(num) = row.get("scene_number").and_then(value_as_i64) {
                acting_by_scene.insert(num, row.clone());
            }
        }
    }

    let backgrounds = cluster_backgrounds(scenes, 0);
    let variants = character_action_variants(&acting, scenes, &cast);

    let mut asset_paths: BTreeMap<String, String> = BTreeMap::new();
    for row in ctx.repo.list_assets(episode_id)? {
        let meta = parse_row_metadata(&row);
        let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
        let label = row.get("label").and_then(Value::as_str).unwrap_or("");
        let key = meta
            .get("asset_key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| scene_asset_key(kind, label));
        let path = row.get("path").and_then(Value::as_str).unwrap_or("");
        if !key.is_empty() && !path.is_empty() {
            asset_paths.insert(key, path.to_string());
        }
    }
    for lib_entry in asset_library::list_library(project_id, None, Some(&ctx.library_root)) {
        let key = scene_asset_key(&lib_entry.kind, &lib_entry.label);
        asset_paths
            .entry(key)
            .or_insert_with(|| lib_entry.path.to_string_lossy().to_string());
    }

    let mut existing_specs: HashMap<i64, Value> = HashMap::new();
    for row in ctx.repo.list_specs(episode_id)? {
        if let Some(num) = row.get("scene_number").and_then(value_as_i64) {
            existing_specs.insert(num, row);
        }
    }

    let mut generated_count = 0usize;
    let mut preserved_count = 0usize;
    let mut prev_bg = String::new();

    for scene in scenes {
        let num = scene
            .get("number")
            .or_else(|| scene.get("scene_number"))
            .and_then(value_as_i64)
            .unwrap_or(0);
        if num <= 0 {
            continue;
        }
        if let Some(existing) = existing_specs.get(&num) {
            if !overwrite_manual {
                let existing_spec = existing.get("spec").cloned().unwrap_or_else(|| json!({}));
                let is_manual = existing_spec
                    .get("manual_override")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_action = existing
                    .get("template")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.starts_with("action_"));
                if is_manual || is_action {
                    preserved_count += 1;
                    if let Some(bg) = existing_spec
                        .get("assets")
                        .and_then(|a| a.get("background"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        prev_bg = bg.to_string();
                    }
                    continue;
                }
            }
        }

        let duration = scene
            .get("target_duration_seconds")
            .and_then(value_as_f64)
            .unwrap_or(5.0);
        let spec = build_scene_spec_direct(
            scene,
            &backgrounds,
            &asset_paths,
            &cast,
            acting_by_scene.get(&num),
            Some(&variants),
            duration,
            &prev_bg,
        );
        if let Some(bg) = spec
            .get("assets")
            .and_then(|a| a.get("background"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            prev_bg = bg.to_string();
        }
        let template = spec
            .get("template")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("comic_scene_v2.html");
        ctx.repo.upsert_spec(episode_id, num, &spec, template)?;
        generated_count += 1;
    }

    ctx.repo.add_activity(
        episode_id,
        "mode_b_specs",
        &format!(
            "Auto-built {generated_count} scene specs (preserved {preserved_count} manual overrides)"
        ),
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "generated": generated_count,
        "preserved_manual": preserved_count,
        "total_scenes": scenes.len(),
        "available_assets": asset_paths.len(),
    }))
}

fn handle_trigger_mode_b_pipeline(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["orchestrator", "artist", "publisher"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    let episode = require_episode(ctx, episode_id)?;
    let prod_mode = episode
        .get("production_mode")
        .and_then(Value::as_str)
        .unwrap_or("");
    if prod_mode != "code" {
        return Err(McpError::InvalidInput(format!(
            "Episode {episode_id} is not Mode B ('code'); got '{prod_mode}'"
        )));
    }

    let kill = ctx.repo.get_kill_switch()?;
    let active = kill
        .get("active")
        .and_then(Value::as_bool)
        .or_else(|| kill.get("enabled").and_then(Value::as_bool))
        .unwrap_or(false);
    if active {
        let reason = kill
            .get("reason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("operator paused pipeline");
        return Err(McpError::KillSwitchActive(format!(
            "Kill switch is active: {reason}"
        )));
    }

    let raw_stages: Vec<String> = match args.get("stages").and_then(Value::as_array) {
        Some(arr) if !arr.is_empty() => arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| ALLOWED_PIPELINE_STAGES.contains(&s.as_str()))
            .collect(),
        _ => vec![
            "video".to_string(),
            "audio".to_string(),
            "assemble".to_string(),
        ],
    };
    if raw_stages.is_empty() {
        return Err(McpError::InvalidInput(
            "stages must contain at least one of: video, audio, assemble".to_string(),
        ));
    }

    let mut queued_jobs = Vec::with_capacity(raw_stages.len());
    for stage in &raw_stages {
        let resource = stage_resource(stage, "code");
        let job = ctx
            .repo
            .create_job(episode_id, stage, None, Some(resource), None)?;
        queued_jobs.push(json!({
            "job_id": job.get("id").cloned().unwrap_or(Value::Null),
            "kind": stage,
            "status": job.get("status").cloned().unwrap_or(Value::Null),
        }));
    }

    ctx.repo.add_activity(
        episode_id,
        "mode_b_pipeline",
        &format!("Queued Mode B stages: {}", raw_stages.join(", ")),
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "production_mode": "code",
        "queued_jobs": queued_jobs,
    }))
}

fn handle_submit_package_metadata(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["publisher", "channel_manager", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;
    let title = req_str(args, "title")?.trim().to_string();
    let chapters = args
        .get("chapters")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let saved = ctx.repo.save_episode_package(
        episode_id,
        &EpisodePackageInput {
            title,
            description: opt_str_or(args, "description", "").to_string(),
            tags: opt_str_vec(args, "tags"),
            chapters,
            srt_text: opt_str_or(args, "srt_text", "").to_string(),
            thumbnail_a_path: opt_str_or(args, "thumbnail_a_path", "").to_string(),
            thumbnail_b_path: opt_str_or(args, "thumbnail_b_path", "").to_string(),
            scheduled_for: None,
            publish_status: None,
        },
    )?;
    let saved_title = saved.get("title").and_then(Value::as_str).unwrap_or("");
    ctx.repo.add_activity(
        episode_id,
        "package_metadata",
        &format!("Saved package metadata: {saved_title}"),
    )?;
    Ok(saved)
}

fn handle_schedule_publish(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(opt_str(args, "role"), &["publisher", "orchestrator"])?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;
    let planned_for = req_str(args, "planned_for")?.trim().to_string();
    if planned_for.is_empty() {
        return Err(McpError::InvalidInput(
            "planned_for (ISO-8601 timestamp) is required".to_string(),
        ));
    }

    let force = opt_bool(args, "force", false);
    let qc = ctx.repo.get_latest_qc_verdict(episode_id)?;
    let qc_verdict = qc
        .as_ref()
        .and_then(|q| q.get("verdict"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    if qc_verdict != "pass" && !force {
        let display = if qc_verdict.is_empty() {
            "missing"
        } else {
            &qc_verdict
        };
        return Err(McpError::InvalidInput(format!(
            "Cannot schedule publish: QC verdict is {display} (expected 'pass'). Pass force=true only after logging rationale."
        )));
    }

    let saved = ctx.repo.save_episode_package(
        episode_id,
        &EpisodePackageInput {
            scheduled_for: Some(planned_for.clone()),
            publish_status: Some("scheduled".to_string()),
            ..EpisodePackageInput::default()
        },
    )?;
    ctx.repo.add_activity(
        episode_id,
        "schedule_publish",
        &format!("Scheduled publication for {planned_for}"),
    )?;
    Ok(saved)
}

fn handle_create_episode_batch(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(opt_str(args, "role"), &["orchestrator"])?;
    let project_id = req_str(args, "project_id")?;
    if ctx.repo.get_project(project_id)?.is_none() {
        return Err(McpError::NotFound(format!(
            "Project does not exist: {project_id}"
        )));
    }

    let titles = opt_str_vec(args, "titles");
    let raw_count = opt_i64(
        args,
        "count",
        if titles.is_empty() {
            1
        } else {
            titles.len() as i64
        },
    );
    if !(1..=50).contains(&raw_count) {
        return Err(McpError::InvalidInput(
            "count must be between 1 and 50".to_string(),
        ));
    }
    let count = raw_count as usize;

    let mode = opt_str_or(args, "production_mode", "code")
        .trim()
        .to_lowercase();
    if !PRODUCTION_MODES.contains(&mode.as_str()) {
        return Err(McpError::InvalidInput(format!(
            "Invalid production_mode: '{mode}'"
        )));
    }
    let series_mode = opt_str_or(args, "series_mode", "serialized")
        .trim()
        .to_lowercase();
    let default_name = format!("Mode {} Batch ({count} episodes)", mode.to_uppercase());
    let batch_name = opt_str(args, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&default_name);

    let mut created_episodes = Vec::with_capacity(count);
    let mut episode_ids = Vec::with_capacity(count);
    for idx in 0..count {
        let title = if idx < titles.len() {
            titles[idx].clone()
        } else {
            format!("{batch_name} — Episode {:02}", idx + 1)
        };
        let ep = ctx.repo.create_episode(project_id, &title, "", "", &mode)?;
        let eid = ep
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        episode_ids.push(eid.clone());
        created_episodes.push(json!({
            "episode_id": eid,
            "title": ep.get("title").cloned().unwrap_or(Value::Null),
            "status": ep.get("status").cloned().unwrap_or(Value::Null),
        }));
    }

    let batch =
        ctx.repo
            .create_episode_batch(project_id, &episode_ids, batch_name, &mode, &series_mode)?;
    let next_episode_id = episode_ids.first().cloned().unwrap_or_default();
    Ok(json!({
        "batch": batch,
        "episodes": created_episodes,
        "count": created_episodes.len(),
        "next_episode_id": next_episode_id,
        "execution_guidance": "Process episodes sequentially through subagents (one clean context per role/episode). If image quota runs out, mark blocked_reason='image_quota_exceeded' and resume later via get_batch_progress.",
    }))
}

fn handle_get_batch_progress(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    let batch_id = opt_str_or(args, "batch_id", "").trim();
    let project_id = opt_str(args, "project_id");

    let batch = if !batch_id.is_empty() {
        ctx.repo
            .get_episode_batch(batch_id)?
            .ok_or_else(|| McpError::NotFound(format!("Batch does not exist: {batch_id}")))?
    } else {
        let batches = ctx.repo.list_episode_batches(project_id, 1)?;
        let Some(first) = batches.into_iter().next() else {
            return Ok(json!({
                "batch": Value::Null,
                "summary": {"total": 0},
                "episodes": [],
                "next_episode_id": Value::Null,
            }));
        };
        first
    };

    let ep_ids: Vec<String> = batch
        .get("episode_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut items = Vec::new();
    let mut next_episode_id: Option<String> = None;
    let mut completed = 0usize;
    let mut blocked = 0usize;
    let mut in_progress = 0usize;

    for eid in ep_ids {
        let Some(ep) = ctx.repo.get_episode(&eid)? else {
            continue;
        };
        let status = ep.get("status").and_then(Value::as_str).unwrap_or("");
        let blocked_reason = ep
            .get("blocked_reason")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !blocked_reason.is_empty() || status == "blocked" {
            blocked += 1;
            if next_episode_id.is_none() {
                next_episode_id = Some(eid.clone());
            }
        } else if DONE_STATUSES.contains(&status) {
            completed += 1;
        } else {
            in_progress += 1;
            if next_episode_id.is_none() {
                next_episode_id = Some(eid.clone());
            }
        }
        let scene_count = ep
            .get("storyboard")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let asset_count = ctx.repo.list_assets(&eid)?.len();
        let spec_count = ctx.repo.list_specs(&eid)?.len();
        items.push(json!({
            "episode_id": ep.get("id").cloned().unwrap_or(Value::Null),
            "title": ep.get("title").cloned().unwrap_or(Value::Null),
            "status": status,
            "blocked_reason": blocked_reason,
            "scene_count": scene_count,
            "asset_count": asset_count,
            "spec_count": spec_count,
        }));
    }

    Ok(json!({
        "batch": batch,
        "summary": {
            "total": items.len(),
            "completed": completed,
            "blocked": blocked,
            "remaining": in_progress + blocked,
        },
        "next_episode_id": next_episode_id,
        "episodes": items,
    }))
}
