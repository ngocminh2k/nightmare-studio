//! Agent Runtime parity 6 MCP tools (`app/mcp_agent_runtime_tools.py`):
//! `list_sfx_catalog`, `save_sfx_plan`, `save_story_tts_markup`, `save_edl`,
//! `get_youtube_seo_evidence`, `compose_thumbnail_ab`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde_json::{json, Map, Value};
use studio_db::{check_optional_role, EpisodePackageInput};
use studio_media::bgm::list_music_tracks;
use studio_media::image_ops::compose_thumbnail_with_hook;
use studio_providers::sfx::discover_sfx_catalog;
use studio_providers::youtube::{
    extract_chapters_from_alignment, generate_srt_from_alignment, harvest_youtube_seo_evidence,
    load_env, refresh_access_token, summarize_seo_evidence_meta, DEFAULT_AUTOCOMPLETE_SEEDS,
    DEFAULT_COMPETITOR_HANDLES,
};

use crate::error::{McpError, McpResult};
use crate::registry::{
    opt_bool, opt_str, opt_str_or, opt_str_vec, req_str, require_episode, value_as_f64,
    value_as_i64, McpContext, ToolDescriptor,
};

pub const RUNTIME_TOOL_NAMES: &[&str] = &[
    "list_sfx_catalog",
    "save_sfx_plan",
    "save_story_tts_markup",
    "save_edl",
    "get_youtube_seo_evidence",
    "compose_thumbnail_ab",
];

pub fn is_runtime_tool(name: &str) -> bool {
    RUNTIME_TOOL_NAMES.contains(&name)
}

pub fn runtime_tool_descriptors() -> Vec<ToolDescriptor> {
    vec![
        ToolDescriptor::new(
            "list_sfx_catalog",
            "Discover all reusable SFX files in data/assets/sfx/ and dark horror BGM tracks in data/assets/music/ so Agent Runtime can author sfx_plan.json without 9Router.",
            json!({"type": "object", "properties": {}, "required": []}),
        ),
        ToolDescriptor::new(
            "save_sfx_plan",
            "Save Agent Runtime-authored SFX cue plan to data/outputs/<ep>/sfx_plan.json for automatic +30% loudnorm SFX + -18 LUFS horror BGM mixing during assembly.",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "save_story_tts_markup",
            "Save Agent Runtime-authored VoiceStudio Story TTS emotional markup to data/outputs/<ep>/story_voice_markup.json so Story TTS runs with zero 9Router calls.",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "save_edl",
            "Save Agent Runtime-authored Edit Decision List (edit_decision_list.json) for deterministic Mode B final assembly (zero 9Router/Gemini calls).",
            json!({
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
            }),
        ),
        ToolDescriptor::new(
            "get_youtube_seo_evidence",
            "Harvest empirical YouTube SEO evidence (competitor titles/tags + US Autocomplete) and extract exact .srt + 00:00 chapters from story_alignment.json for Channel Manager / Publisher.",
            json!({
                "type": "object",
                "properties": {
                    "episode_id": {"type": "string"},
                    "refresh_network": {"type": "boolean"},
                    "role": {"type": "string"},
                },
                "required": ["episode_id"],
            }),
        ),
        ToolDescriptor::new(
            "compose_thumbnail_ab",
            "Compose Agent Runtime (Nano Banana 3) Thumbnail A & B backgrounds into 1280x720 (<2MB) text_left_subject_right JPEGs with clean sans-serif hook text and save to episode_packages.",
            json!({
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
            }),
        ),
    ]
}

pub async fn dispatch_runtime_tool(
    ctx: &McpContext,
    name: &str,
    args: &Map<String, Value>,
) -> McpResult<Value> {
    match name {
        "list_sfx_catalog" => handle_list_sfx_catalog(ctx),
        "save_sfx_plan" => handle_save_sfx_plan(ctx, args),
        "save_story_tts_markup" => handle_save_story_tts_markup(ctx, args),
        "save_edl" => handle_save_edl(ctx, args),
        "get_youtube_seo_evidence" => handle_get_youtube_seo_evidence(ctx, args).await,
        "compose_thumbnail_ab" => handle_compose_thumbnail_ab(ctx, args),
        _ => Err(McpError::UnknownTool(format!(
            "Unknown Agent Runtime tool: {name}"
        ))),
    }
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn handle_list_sfx_catalog(ctx: &McpContext) -> McpResult<Value> {
    let sfx = discover_sfx_catalog(&ctx.sfx_dir);
    let bgm: Vec<Value> = list_music_tracks(&ctx.music_dir)
        .into_iter()
        .map(|p| {
            let name = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let filename = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            json!({
                "name": name,
                "filename": filename,
                "path": p.to_string_lossy(),
            })
        })
        .collect();
    Ok(json!({
        "sfx": sfx,
        "sfx_count": sfx.len(),
        "bgm": bgm,
        "bgm_count": bgm.len(),
    }))
}

fn handle_save_sfx_plan(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["acting_director", "director", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;

    let raw_cues = args
        .get("cues")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::InvalidInput("cues must be a list".to_string()))?;

    let mut cleaned = Vec::with_capacity(raw_cues.len());
    for item in raw_cues {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let sn = obj.get("scene_number").and_then(value_as_i64).unwrap_or(0);
        let sfx_id = obj
            .get("sfx_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if sn <= 0 || sfx_id.is_empty() {
            return Err(McpError::InvalidInput(
                "Each SFX cue requires positive scene_number and non-empty sfx_id".to_string(),
            ));
        }
        cleaned.push(json!({
            "scene_number": sn,
            "sfx_id": sfx_id,
            "generate_prompt": opt_str_or(obj, "generate_prompt", "").trim(),
            "offset_s": obj.get("offset_s").and_then(value_as_f64).unwrap_or(0.0),
            "volume": obj.get("volume").and_then(value_as_f64).unwrap_or(1.0),
            "max_duration_s": obj.get("max_duration_s").and_then(value_as_f64).unwrap_or(4.0),
            "reason": opt_str_or(obj, "reason", "").trim(),
        }));
    }

    let plan_path = ctx.episode_output_dir(episode_id)?.join("sfx_plan.json");
    let payload = json!({
        "episode_id": episode_id,
        "source": "agent_runtime",
        "cues": cleaned,
    });
    std::fs::write(&plan_path, serde_json::to_string_pretty(&payload)?)?;
    ctx.repo.add_activity(
        episode_id,
        "agent_runtime_sfx",
        &format!("Saved SFX plan ({} cues)", cleaned.len()),
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "cue_count": cleaned.len(),
        "path": plan_path.to_string_lossy(),
    }))
}

fn handle_save_story_tts_markup(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["narrator", "acting_director", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    let ep = require_episode(ctx, episode_id)?;

    let raw_scenes = args
        .get("scenes")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| McpError::InvalidInput("scenes must be a non-empty list".to_string()))?;

    let mut by_num: BTreeMap<i64, String> = BTreeMap::new();
    if let Some(sb) = ep.get("storyboard").and_then(Value::as_array) {
        for s in sb {
            let sn = s
                .get("number")
                .or_else(|| s.get("scene_number"))
                .and_then(value_as_i64)
                .unwrap_or(0);
            let narr = s.get("narration").and_then(Value::as_str).unwrap_or("");
            by_num.insert(sn, narr.to_string());
        }
    }

    let mut normalized = Vec::with_capacity(raw_scenes.len());
    for item in raw_scenes {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let sn = obj.get("scene_number").and_then(value_as_i64).unwrap_or(0);
        let markup = obj
            .get("markup")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if sn <= 0 || markup.is_empty() {
            return Err(McpError::InvalidInput(
                "Each Story TTS scene requires positive scene_number and non-empty markup"
                    .to_string(),
            ));
        }
        let emotion = opt_str_or(obj, "emotion", "uneasy").trim();
        let raw_narr = opt_str_or(obj, "narration", "").trim();
        let narration = if raw_narr.is_empty() {
            by_num.get(&sn).map(String::as_str).unwrap_or("").trim()
        } else {
            raw_narr
        };
        normalized.push(json!({
            "scene_number": sn,
            "emotion": if emotion.is_empty() { "uneasy" } else { emotion },
            "narration": narration,
            "markup": markup,
        }));
    }

    let markup_path = ctx
        .episode_output_dir(episode_id)?
        .join("story_voice_markup.json");
    let payload = json!({
        "episode_id": episode_id,
        "source": "agent_runtime",
        "scenes": normalized,
    });
    std::fs::write(&markup_path, serde_json::to_string_pretty(&payload)?)?;
    ctx.repo.add_activity(
        episode_id,
        "agent_runtime_story_tts",
        &format!("Saved Story TTS markup ({} scenes)", normalized.len()),
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "scene_count": normalized.len(),
        "path": markup_path.to_string_lossy(),
    }))
}

fn handle_save_edl(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(opt_str(args, "role"), &["director", "orchestrator"])?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;

    let raw_edl = args
        .get("edl")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| McpError::InvalidInput("edl must be a non-empty list".to_string()))?;

    let mut cleaned = Vec::with_capacity(raw_edl.len());
    for item in raw_edl {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let sn = obj.get("scene_number").and_then(value_as_i64).unwrap_or(0);
        let start_s = obj
            .get("start_seconds")
            .and_then(value_as_f64)
            .unwrap_or(0.0);
        let end_s = obj.get("end_seconds").and_then(value_as_f64).unwrap_or(0.0);
        let rate = obj
            .get("playback_rate")
            .and_then(value_as_f64)
            .unwrap_or(1.0);
        if sn <= 0 || end_s <= start_s {
            return Err(McpError::InvalidInput(format!(
                "Invalid EDL entry for scene {sn}: end_seconds must exceed start_seconds"
            )));
        }
        let transition = opt_str_or(obj, "transition", "cut");
        cleaned.push(json!({
            "scene_number": sn,
            "start_seconds": round3(start_s),
            "end_seconds": round3(end_s),
            "playback_rate": round3(rate.clamp(0.5, 1.7)),
            "transition": if transition.is_empty() { "cut" } else { transition },
        }));
    }

    let edl_path = ctx
        .episode_output_dir(episode_id)?
        .join("edit_decision_list.json");
    let payload = json!({
        "episode_id": episode_id,
        "source": "agent_runtime",
        "edl": cleaned,
    });
    std::fs::write(&edl_path, serde_json::to_string_pretty(&payload)?)?;
    ctx.repo.add_activity(
        episode_id,
        "agent_runtime_edl",
        &format!("Saved EDL ({} entries)", cleaned.len()),
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "entry_count": cleaned.len(),
        "path": edl_path.to_string_lossy(),
    }))
}

async fn resolve_youtube_access_token(ctx: &McpContext) -> McpResult<String> {
    if let Ok(tok) = std::env::var("NIGHTMARE_YOUTUBE_ACCESS_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    let mut env = ctx
        .evidence_path
        .parent()
        .and_then(|data_dir| data_dir.parent())
        .map(|repo_root| load_env(&repo_root.join(".env")))
        .unwrap_or_default();
    for key in [
        "NIGHTMARE_YOUTUBE_CLIENT_ID",
        "NIGHTMARE_YOUTUBE_CLIENT_SECRET",
        "NIGHTMARE_YOUTUBE_REFRESH_TOKEN",
    ] {
        if let Ok(val) = std::env::var(key) {
            if !val.trim().is_empty() {
                env.insert(key.to_string(), val.trim().to_string());
            }
        }
    }
    Ok(refresh_access_token(&env, None).await?)
}

async fn handle_get_youtube_seo_evidence(
    ctx: &McpContext,
    args: &Map<String, Value>,
) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["channel_manager", "publisher", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;

    let out_dir = ctx.episode_output_dir(episode_id)?;
    let align_path = out_dir.join("story_alignment.json");
    let srt_path = out_dir.join("subtitles.srt");
    let mut srt_cues = 0usize;
    let mut chapters: Vec<Value> = Vec::new();
    if align_path.is_file() {
        srt_cues = generate_srt_from_alignment(&align_path, &srt_path)?;
        chapters = extract_chapters_from_alignment(&align_path, 6);
    }

    let evidence_file = &ctx.evidence_path;
    let evidence = if opt_bool(args, "refresh_network", false) {
        let access_token = resolve_youtube_access_token(ctx).await?;
        // Typed Rust signature fixes Python's `cache_path=` vs `out_path=` bug.
        harvest_youtube_seo_evidence(
            &access_token,
            evidence_file,
            &DEFAULT_COMPETITOR_HANDLES,
            &DEFAULT_AUTOCOMPLETE_SEEDS,
            None,
            None,
        )
        .await?
    } else if evidence_file.is_file() {
        std::fs::read_to_string(evidence_file)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_else(|| json!({}))
    } else {
        json!({})
    };

    let has_evidence = evidence.as_object().is_some_and(|m| !m.is_empty());
    let seo_summary = if has_evidence {
        summarize_seo_evidence_meta(&evidence)
    } else {
        json!({})
    };

    Ok(json!({
        "episode_id": episode_id,
        "srt_path": if srt_cues > 0 { srt_path.to_string_lossy().to_string() } else { String::new() },
        "srt_cue_count": srt_cues,
        "chapters": chapters,
        "seo_summary": seo_summary,
        "seo_evidence_path": if evidence_file.is_file() { evidence_file.to_string_lossy().to_string() } else { String::new() },
    }))
}

fn materialize_thumb_source(
    out_dir: &Path,
    slot: &str,
    path_arg: Option<&str>,
    b64_arg: Option<&str>,
) -> McpResult<Option<PathBuf>> {
    if let Some(b64) = b64_arg.filter(|s| !s.trim().is_empty()) {
        let bytes = BASE64_STANDARD.decode(b64.trim()).map_err(|e| {
            McpError::InvalidInput(format!("Invalid base64 bytes for thumbnail {slot}: {e}"))
        })?;
        let raw_path = out_dir.join(format!("thumb_{slot}_raw.png"));
        std::fs::write(&raw_path, bytes)?;
        return Ok(Some(raw_path));
    }
    if let Some(path_str) = path_arg.filter(|s| !s.trim().is_empty()) {
        let src = PathBuf::from(path_str);
        if !src.is_file() {
            return Err(McpError::InvalidInput(format!(
                "Thumbnail {slot} source path does not exist: {path_str}"
            )));
        }
        return Ok(Some(src));
    }
    Ok(None)
}

fn handle_compose_thumbnail_ab(ctx: &McpContext, args: &Map<String, Value>) -> McpResult<Value> {
    check_optional_role(
        opt_str(args, "role"),
        &["artist", "channel_manager", "publisher", "orchestrator"],
    )?;
    let episode_id = req_str(args, "episode_id")?;
    require_episode(ctx, episode_id)?;
    let out_dir = ctx.episode_output_dir(episode_id)?;

    let src_a = materialize_thumb_source(
        &out_dir,
        "a",
        opt_str(args, "thumb_a_path"),
        opt_str(args, "thumb_a_bytes"),
    )?
    .ok_or_else(|| {
        McpError::InvalidInput("Provide thumb_a_path or thumb_a_bytes for Thumbnail A".to_string())
    })?;

    let lines_a = opt_str_vec(args, "thumb_a_hook_lines");
    if lines_a.is_empty() {
        return Err(McpError::InvalidInput(
            "thumb_a_hook_lines must be non-empty".to_string(),
        ));
    }
    let out_a = compose_thumbnail_with_hook(&src_a, &out_dir.join("thumbnail_a.jpg"), &lines_a, 1)?;

    let mut out_b_str = String::new();
    if let Some(src_b) = materialize_thumb_source(
        &out_dir,
        "b",
        opt_str(args, "thumb_b_path"),
        opt_str(args, "thumb_b_bytes"),
    )? {
        let raw_lines_b = opt_str_vec(args, "thumb_b_hook_lines");
        let lines_b = if raw_lines_b.is_empty() {
            &lines_a
        } else {
            &raw_lines_b
        };
        let out_b =
            compose_thumbnail_with_hook(&src_b, &out_dir.join("thumbnail_b.jpg"), lines_b, 1)?;
        out_b_str = out_b.to_string_lossy().to_string();
    }

    let out_a_str = out_a.to_string_lossy().to_string();
    let pkg = ctx.repo.save_episode_package(
        episode_id,
        &EpisodePackageInput {
            thumbnail_a_path: out_a_str.clone(),
            thumbnail_b_path: out_b_str.clone(),
            ..EpisodePackageInput::default()
        },
    )?;
    ctx.repo.add_activity(
        episode_id,
        "agent_runtime_thumbnail",
        "Composed text_left_subject_right thumbnails (thumbnail_a.jpg)",
    )?;
    Ok(json!({
        "episode_id": episode_id,
        "layout": "text_left_subject_right",
        "thumbnail_a_path": out_a_str,
        "thumbnail_b_path": out_b_str,
        "package": pkg,
    }))
}
