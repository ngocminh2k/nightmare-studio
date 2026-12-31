//! Core 35 HTTP routes: health/dashboard/providers, projects/episodes CRUD + Mode C,
//! multipart scene uploads, transitions, reviews, jobs, masked LLM traces, agent tasks,
//! and legacy static files (`/`, `/app.js`, `/styles.css`).

use crate::error::{mask_trace_payload, scrub_secret_text, ApiError, ApiResult};
use crate::state::AppState;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path as StdPath, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::sync::OnceLock;
use sha2::{Digest, Sha256};
use studio_core::config_loader::load_config;
use studio_core::domain::{transitions, EpisodeStatus, PRODUCTION_MODES};
use studio_db::ROLE_ORDER;
use studio_media::ffmpeg::which_bin;
use studio_pipeline::apply_director_pacing;
use studio_providers::contracts::SourceStory;
use tokio::io::AsyncWriteExt;

const MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;
const MAX_VIDEO_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_UPLOAD_BODY_BYTES: usize = 2 * 1024 * 1024 * 1024 + 32 * 1024 * 1024;
const VIDEO_CONTAINERS: [&[u8]; 3] = [b"\x1aE\xdf\xa3", b"ftyp", b"qt  "];

fn scene_filename_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:scene|shot|image|video)[^0-9]*(\d{1,3})")
            .unwrap_or_else(|e| panic!("invalid scene filename regex: {e}"))
    })
}

pub fn core_router() -> Router<AppState> {
    Router::new()
        // Health / Dashboard / Providers (3)
        .route("/api/health", get(health))
        .route("/api/dashboard", get(dashboard))
        .route("/api/providers", get(providers))
        // Projects & Episodes CRUD + Manifest + Auto-produce + Mode C (12)
        .route("/api/projects", get(list_projects).post(create_project))
        .route(
            "/api/projects/{project_id}",
            get(get_project).patch(update_project),
        )
        .route("/api/projects/{project_id}/episodes", get(project_episodes))
        .route("/api/episodes", get(list_episodes).post(create_episode))
        .route("/api/episodes/mode-a", post(create_mode_a_episode))
        .route("/api/episodes/{episode_id}/mode-a-manual", get(mode_a_workspace))
        .route("/api/episodes/{episode_id}/mode-a-manual/scenes/{scene_number}", post(ensure_mode_a_manual_task))
        .route("/api/episodes/{episode_id}/storyboard-view", get(storyboard_view))
        .route("/api/episodes/{episode_id}/mode-a-manual/{task_id}/upload", post(upload_mode_a_artifact).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)))
        .route("/api/episodes/{episode_id}/mode-a-manual/{task_id}/confirm", post(confirm_mode_a_task))
        .route("/api/episodes/{episode_id}/resume", post(resume_episode))
        .route("/api/episodes/auto-produce", post(auto_produce_episode))
        .route("/api/episodes/mode-c", post(start_mode_c_episode))
        .route(
            "/api/episodes/{episode_id}",
            get(get_episode).patch(update_episode).delete(delete_episode),
        )
        .route("/api/episodes/{episode_id}/manifest", get(episode_manifest))
        // Uploads, media-revision & transitions (7)
        .route(
            "/api/episodes/{episode_id}/scenes/{scene_number}/image",
            post(upload_scene_image).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)),
        )
        .route(
            "/api/episodes/{episode_id}/scenes/{scene_number}/video",
            post(upload_scene_video).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)),
        )
        .route(
            "/api/episodes/{episode_id}/scene-images",
            post(upload_scene_images).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)),
        )
        .route(
            "/api/episodes/{episode_id}/scene-videos",
            post(upload_scene_videos).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)),
        )
        .route(
            "/api/episodes/{episode_id}/media-revision",
            post(start_media_revision),
        )
        .route(
            "/api/episodes/{episode_id}/transitions",
            get(episode_transitions),
        )
        .route(
            "/api/episodes/{episode_id}/transition/{target}",
            post(transition_episode_to),
        )
        // Reviews / Activity / Jobs / LLM traces / Agent tasks (10)
        .route(
            "/api/episodes/{episode_id}/reviews",
            get(list_reviews).post(review_episode),
        )
        .route("/api/episodes/{episode_id}/activity", get(list_activity))
        .route("/api/episodes/{episode_id}/jobs", get(list_episode_jobs))
        .route("/api/episodes/{episode_id}/llm-calls", get(llm_calls))
        .route("/api/episodes/{episode_id}/jobs/{kind}", post(queue_job))
        .route("/api/episodes/{episode_id}/jobs/{kind}/run", post(run_job))
        .route("/api/jobs/{job_id}/events", get(job_events))
        .route("/api/jobs", get(all_jobs))
        .route("/api/agent/tasks", get(agent_tasks))
        // Legacy static (3)
        .route("/", get(legacy_index))
        .route("/app.js", get(legacy_app_js))
        .route("/styles.css", get(legacy_styles_css))
}

// ── Input / Query DTOs ──────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct ProjectInput {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    brand_bible: String,
}

#[derive(Debug, Deserialize)]
struct ProjectUpdate {
    name: Option<String>,
    description: Option<String>,
    brand_bible: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EpisodeInput {
    project_id: String,
    title: String,
    #[serde(default)]
    source_url: String,
    #[serde(default)]
    source_text: String,
    #[serde(default = "default_flow_mode")]
    production_mode: String,
}

fn default_flow_mode() -> String {
    "flow".to_string()
}

#[derive(Debug, Deserialize)]
struct ModeCStartInput {
    project_id: Option<String>,
    title: String,
    #[serde(default)]
    source_url: String,
    source_text: String,
    #[serde(default = "default_true")]
    approve_all: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct EpisodeUpdate {
    title: Option<String>,
    source_url: Option<String>,
    source_text: Option<String>,
    script_final: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReviewInput {
    gate: String,
    decision: String,
    #[serde(default)]
    note: String,
}

#[derive(Debug, Default, Deserialize)]
struct EpisodesQuery {
    project_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LlmCallsQuery {
    limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct JobsQuery {
    status: Option<String>,
    episode_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct AgentTasksQuery {
    role: Option<String>,
    limit: Option<usize>,
}

// ── Health / Dashboard / Providers ──────────────────────────────────────────

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "app": "Nightmare Studio" }))
}

async fn dashboard(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(state.repository.dashboard()?))
}

async fn providers(State(state): State<AppState>) -> Json<Value> {
    Json(state.provider_payload())
}

// ── Projects & Episodes ─────────────────────────────────────────────────────

async fn list_projects(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(Value::Array(state.repository.list_projects()?)))
}

async fn create_project(
    State(state): State<AppState>,
    Json(payload): Json<ProjectInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let name = payload.name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(ApiError::unprocessable(
            "Project name must be between 1 and 120 characters",
        ));
    }
    if payload.description.chars().count() > 2000 {
        return Err(ApiError::unprocessable(
            "Project description must be at most 2000 characters",
        ));
    }
    if payload.brand_bible.chars().count() > 20000 {
        return Err(ApiError::unprocessable(
            "Project brand_bible must be at most 20000 characters",
        ));
    }
    let created =
        state
            .repository
            .create_project(name, &payload.description, &payload.brand_bible)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn get_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = state
        .repository
        .get_project(&project_id)?
        .ok_or_else(|| ApiError::not_found("Project not found"))?;
    Ok(Json(project))
}

async fn update_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Json(payload): Json<ProjectUpdate>,
) -> ApiResult<Json<Value>> {
    let mut changes = serde_json::Map::new();
    if let Some(name) = payload.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 120 {
            return Err(ApiError::unprocessable(
                "Project name must be between 1 and 120 characters",
            ));
        }
        changes.insert("name".to_string(), json!(trimmed));
    }
    if let Some(desc) = payload.description {
        if desc.chars().count() > 2000 {
            return Err(ApiError::unprocessable(
                "Project description must be at most 2000 characters",
            ));
        }
        changes.insert("description".to_string(), json!(desc));
    }
    if let Some(bible) = payload.brand_bible {
        if bible.chars().count() > 20000 {
            return Err(ApiError::unprocessable(
                "Project brand_bible must be at most 20000 characters",
            ));
        }
        changes.insert("brand_bible".to_string(), json!(bible));
    }
    let updated = state
        .repository
        .update_project(&project_id, &Value::Object(changes))?
        .ok_or_else(|| ApiError::not_found("Project not found"))?;
    Ok(Json(updated))
}

async fn project_episodes(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Value>> {
    if state.repository.get_project(&project_id)?.is_none() {
        return Err(ApiError::not_found("Project not found"));
    }
    Ok(Json(Value::Array(
        state.repository.list_episodes(Some(&project_id))?,
    )))
}

async fn list_episodes(
    State(state): State<AppState>,
    Query(query): Query<EpisodesQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(Value::Array(
        state
            .repository
            .list_episodes(query.project_id.as_deref())?
            .into_iter()
            .map(with_blocked_reason)
            .collect(),
    )))
}

/// Ensure `blocked_reason` is always present as a string in episode payloads.
fn with_blocked_reason(mut episode: Value) -> Value {
    if let Some(obj) = episode.as_object_mut() {
        let present = obj
            .get("blocked_reason")
            .is_some_and(|v| v.as_str().is_some());
        if !present {
            obj.insert("blocked_reason".to_string(), json!(""));
        }
    }
    episode
}

async fn create_episode(
    State(state): State<AppState>,
    Json(payload): Json<EpisodeInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let title = payload.title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err(ApiError::unprocessable(
            "Episode title must be between 1 and 200 characters",
        ));
    }
    if payload.source_url.chars().count() > 2000 {
        return Err(ApiError::unprocessable(
            "source_url must be at most 2000 characters",
        ));
    }
    if payload.source_text.chars().count() > 100000 {
        return Err(ApiError::unprocessable(
            "source_text must be at most 100000 characters",
        ));
    }
    let mode = payload.production_mode.trim().to_ascii_lowercase();
    let eff_mode = if mode.is_empty() {
        "flow"
    } else {
        mode.as_str()
    };
    if !PRODUCTION_MODES.contains(&eff_mode) {
        return Err(ApiError::unprocessable(format!(
            "production_mode must be one of {} (flow = Mode A Google Flow, code = Mode B HyperFrames, gemini = Mode C Gemini API)",
            PRODUCTION_MODES.join(", ")
        )));
    }
    let created = state
        .repository
        .create_episode(
            &payload.project_id,
            title,
            &payload.source_url,
            &payload.source_text,
            eff_mode,
        )
        .map_err(|err| match err {
            studio_db::DbError::NotFound(msg) => ApiError::not_found(msg),
            other => ApiError::from(other),
        })?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn create_mode_a_episode(
    State(state): State<AppState>,
    Json(payload): Json<EpisodeInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if payload.production_mode.trim().is_empty() || !payload.production_mode.eq_ignore_ascii_case("flow") {
        return Err(ApiError::unprocessable("Mode A endpoint requires production_mode='flow'"));
    }
    let title = payload.title.trim();
    if title.is_empty() || title.chars().count() > 200 { return Err(ApiError::unprocessable("Episode title must be between 1 and 200 characters")); }
    if payload.source_url.chars().count() > 2000 || payload.source_text.chars().count() > 100000 { return Err(ApiError::unprocessable("source_url/source_text exceeds limit")); }
    let project_id = if payload.project_id.trim().is_empty() {
        state.default_project_id()?
    } else {
        payload.project_id.trim().to_string()
    };
    let episode = state.repository.create_episode(&project_id, title, &payload.source_url, &payload.source_text, "flow")
        .map_err(|e| match e { studio_db::DbError::NotFound(m) => ApiError::not_found(m), other => ApiError::from(other) })?;
    Ok((StatusCode::CREATED, Json(episode)))
}

async fn mode_a_workspace(State(state): State<AppState>, Path(episode_id): Path<String>) -> ApiResult<Json<Value>> {
    match state.repository.get_manual_workspace(&episode_id)? {
        Some(workspace) => Ok(Json(workspace)),
        None => Err(ApiError::not_found("Episode not found")),
    }
}

/// GET /api/episodes/{id}/storyboard-view — unified per-scene media status for
/// Mode A (`flow`), Mode B (`code`), and Mode C (`gemini`) episodes.
/// Preserves all original fields and adds `production_mode`, `missing_audio_count`,
/// `master_audio_url`, `master_video_url`, `art_assets`, and per-scene `audio_url`,
/// `audio_missing`, `character_image_url`, `template`, `environment`, `subject`.
async fn storyboard_view(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let episode = state
        .repository
        .get_episode(&episode_id)?
        .ok_or_else(|| ApiError::not_found("Episode not found"))?;
    let production_mode = crate::state::normalize_pipeline_mode(
        episode
            .get("production_mode")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let frame_paths = state.repository.starting_frame_paths(&episode_id)?;
    let spec_by_scene: std::collections::BTreeMap<i64, Value> = state
        .repository
        .list_specs(&episode_id)?
        .into_iter()
        .filter_map(|row| {
            row.get("scene_number")
                .and_then(Value::as_i64)
                .map(|n| (n, row))
        })
        .collect();
    let db_assets = state.repository.list_assets(&episode_id)?;
    let ep_out_dir = state.outputs_root.join(&episode_id);
    let db_asset_map = build_db_asset_map(&db_assets);
    let db_asset_kinds = build_db_asset_kinds(&db_assets);
    let (open_manual, workspace) = if production_mode == "flow" {
        (
            state.repository.open_manual_scene_numbers(&episode_id)?,
            state
                .repository
                .get_manual_workspace(&episode_id)?
                .unwrap_or(Value::Null),
        )
    } else {
        (Vec::new(), Value::Null)
    };
    let task_by_scene: std::collections::BTreeMap<i64, &Value> = workspace
        .get("tasks")
        .and_then(Value::as_array)
        .map(|tasks| {
            tasks
                .iter()
                .filter_map(|t| {
                    t.get("scene_number")
                        .and_then(Value::as_i64)
                        .map(|n| (n, t))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut out_scenes: Vec<Value> = Vec::with_capacity(scenes.len());
    let mut missing_image_count = 0u64;
    let mut missing_video_count = 0u64;
    let mut missing_audio_count = 0u64;
    for (idx, scene) in scenes.iter().enumerate() {
        let num = scene
            .get("number")
            .or_else(|| scene.get("scene_number"))
            .and_then(Value::as_i64)
            .filter(|&n| n > 0)
            .unwrap_or((idx + 1) as i64);
        let spec_row = spec_by_scene.get(&num);
        let spec_obj = spec_row.and_then(|r| r.get("spec"));
        let spec_assets = spec_obj.and_then(|s| s.get("assets")).and_then(Value::as_object);

        let image_path = resolve_scene_image_path(
            scene,
            num,
            &frame_paths,
            spec_assets,
            &ep_out_dir,
            &db_asset_map,
        );
        let image_missing = image_path.is_none();
        let character_image_path = resolve_character_image_path(
            spec_assets,
            image_path.as_deref(),
            &ep_out_dir,
            &db_asset_map,
        );
        let video_path = resolve_scene_video_path(scene, num, &ep_out_dir);
        let video_missing = video_path.is_none();
        let audio_path = resolve_scene_audio_path(scene, num, &ep_out_dir);
        let audio_missing = audio_path.is_none();

        let task = task_by_scene.get(&num).copied();
        let uploaded_roles: Vec<&str> = task
            .and_then(|t| t.get("artifacts"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.get("role").and_then(Value::as_str)).collect())
            .unwrap_or_default();
        let missing_roles: Vec<&str> = task
            .and_then(|t| t.get("required_roles"))
            .and_then(Value::as_array)
            .map(|roles| {
                roles
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|r| {
                        !uploaded_roles.contains(r)
                            && !(*r == "output_image" && !image_missing)
                            && !(*r == "output_video" && !video_missing)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let needs_manual = (image_missing || video_missing) || open_manual.contains(&num);
        if image_missing {
            missing_image_count += 1;
        }
        if video_missing {
            missing_video_count += 1;
        }
        if audio_missing {
            missing_audio_count += 1;
        }
        let duration_seconds = scene
            .get("audio_duration_seconds")
            .filter(|v| !v.is_null())
            .or_else(|| scene.get("target_duration_seconds").filter(|v| !v.is_null()))
            .or_else(|| scene.get("target_duration").filter(|v| !v.is_null()))
            .or_else(|| {
                spec_obj
                    .and_then(|s| s.get("duration_seconds"))
                    .filter(|v| !v.is_null())
            })
            .cloned()
            .unwrap_or(Value::Null);
        let shot = scene
            .get("shot_id")
            .or_else(|| scene.get("shot_type"))
            .or_else(|| scene.get("shot"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("main");
        let template = spec_row
            .and_then(|r| r.get("template"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                spec_obj
                    .and_then(|s| s.get("template"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| scene.get("template").and_then(Value::as_str))
            .unwrap_or("");
        let environment = scene
            .get("environment")
            .and_then(Value::as_str)
            .unwrap_or("");
        let subject = scene
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or("");

        out_scenes.push(json!({
            "scene_number": num,
            "shot": shot,
            "narration": scene.get("narration").cloned().unwrap_or(json!("")),
            "duration_seconds": duration_seconds,
            "image_url": image_path
                .as_ref()
                .map(|p| format!("/api/media/episode/{episode_id}/{}", media_rel_from_episode_dir(&ep_out_dir, p, &episode_id))),
            "image_missing": image_missing,
            "character_image_url": character_image_path
                .as_ref()
                .map(|p| format!("/api/media/episode/{episode_id}/{}", media_rel_from_episode_dir(&ep_out_dir, p, &episode_id))),
            "image_prompt": scene
                .get("prompt")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| scene.get("visual_description").and_then(Value::as_str).filter(|s| !s.is_empty()))
                .or_else(|| task.and_then(|t| t.get("image_prompt_snapshot")).and_then(Value::as_str))
                .unwrap_or(""),
            "video_url": video_path
                .as_ref()
                .map(|p| format!("/api/media/episode/{episode_id}/{}", media_rel_from_episode_dir(&ep_out_dir, p, &episode_id))),
            "video_missing": video_missing,
            "video_prompt": scene
                .get("motion_prompt")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| task.and_then(|t| t.get("video_prompt_snapshot")).and_then(Value::as_str))
                .unwrap_or(""),
            "audio_url": audio_path
                .as_ref()
                .map(|p| format!("/api/media/episode/{episode_id}/{}", media_rel_from_episode_dir(&ep_out_dir, p, &episode_id))),
            "audio_missing": audio_missing,
            "template": template,
            "environment": environment,
            "subject": subject,
            "manual_task": task.map(|t| json!({
                "task_id": t.get("id").cloned().unwrap_or(Value::Null),
                "status": t.get("status").cloned().unwrap_or(Value::Null),
                "missing": missing_roles,
                "reason": t.get("reason").or_else(|| t.get("fallback_reason")).cloned().unwrap_or(json!("")),
            })),
            "needs_manual": needs_manual,
        }));
    }
    let total = out_scenes.len() as u64;
    let complete = out_scenes
        .iter()
        .filter(|s| {
            !s.get("image_missing").and_then(Value::as_bool).unwrap_or(false)
                && !s.get("video_missing").and_then(Value::as_bool).unwrap_or(false)
        })
        .count() as u64;
    let master_audio_url = crate::state::resolve_master_audio_filename(&ep_out_dir)
        .map(|name| format!("/api/media/episode/{episode_id}/{name}"));
    let media_summary = state.episode_media_summary(&episode_id);
    let master_video_url = media_summary
        .get("master_video_url")
        .cloned()
        .unwrap_or(Value::Null);
    let art_assets = collect_episode_art_assets(&ep_out_dir, &episode_id, &db_asset_kinds);

    Ok(Json(json!({
        "episode_id": episode_id,
        "title": episode.get("title").cloned().unwrap_or(json!("")),
        "production_mode": production_mode,
        "total_scenes": total,
        "complete_scenes": complete,
        "missing_image_count": missing_image_count,
        "missing_video_count": missing_video_count,
        "missing_audio_count": missing_audio_count,
        "master_audio_url": master_audio_url,
        "master_video_url": master_video_url,
        "art_assets": art_assets,
        "scenes": out_scenes,
    })))
}

fn is_image_ext(path: &StdPath) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp"))
}

fn build_db_asset_map(db_assets: &[Value]) -> std::collections::HashMap<String, PathBuf> {
    let mut map = std::collections::HashMap::new();
    for asset in db_assets {
        let Some(path_str) = asset.get("path").and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            continue;
        };
        let path = PathBuf::from(path_str);
        if !path.is_file() {
            continue;
        }
        let kind = asset.get("kind").and_then(Value::as_str).unwrap_or("").trim();
        let label = asset.get("label").and_then(Value::as_str).unwrap_or("").trim();
        let mut keys = Vec::new();
        if !label.is_empty() {
            keys.push(label.to_string());
            if !kind.is_empty() {
                keys.push(format!("{kind}_{label}"));
            }
        }
        if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
            keys.push(fname.to_string());
        }
        if let Some(stem) = path.file_stem().and_then(|n| n.to_str()) {
            keys.push(stem.to_string());
        }
        for key in keys {
            map.entry(key.clone()).or_insert_with(|| path.clone());
            map.entry(key.to_ascii_lowercase())
                .or_insert_with(|| path.clone());
        }
    }
    map
}

fn build_db_asset_kinds(db_assets: &[Value]) -> std::collections::HashMap<String, String> {
    let mut kinds = std::collections::HashMap::new();
    for asset in db_assets {
        let kind = asset.get("kind").and_then(Value::as_str).unwrap_or("").trim();
        if kind.is_empty() {
            continue;
        }
        if let Some(path_str) = asset.get("path").and_then(Value::as_str) {
            if let Some(fname) = StdPath::new(path_str).file_name().and_then(|n| n.to_str()) {
                kinds.insert(fname.to_ascii_lowercase(), kind.to_string());
            }
        }
    }
    kinds
}

fn resolve_asset_key_file(
    ep_out_dir: &StdPath,
    db_asset_map: &std::collections::HashMap<String, PathBuf>,
    raw_key: &str,
) -> Option<PathBuf> {
    let key = raw_key.trim();
    if key.is_empty() {
        return None;
    }
    let direct = PathBuf::from(key);
    if direct.is_file() {
        return Some(direct);
    }
    let assets_dir = ep_out_dir.join("assets");
    let joined = assets_dir.join(key);
    if joined.is_file() {
        return Some(joined);
    }
    for ext in ["png", "jpg", "jpeg", "webp"] {
        let candidate = assets_dir.join(format!("{key}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    db_asset_map
        .get(key)
        .or_else(|| db_asset_map.get(&key.to_ascii_lowercase()))
        .filter(|p| p.is_file())
        .cloned()
}

fn resolve_scene_image_path(
    scene: &Value,
    num: i64,
    frame_paths: &std::collections::BTreeMap<i64, String>,
    spec_assets: Option<&serde_json::Map<String, Value>>,
    ep_out_dir: &StdPath,
    db_asset_map: &std::collections::HashMap<String, PathBuf>,
) -> Option<PathBuf> {
    if let Some(p) = scene
        .get("starting_frame_path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    if let Some(p) = frame_paths
        .get(&num)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    if let Some(p) = scene
        .get("asset_path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .filter(|p| is_image_ext(p) && p.is_file())
    {
        return Some(p);
    }
    if let Some(assets) = spec_assets {
        for key in ["background", "character"] {
            if let Some(val) = assets.get(key).and_then(Value::as_str) {
                if let Some(p) = resolve_asset_key_file(ep_out_dir, db_asset_map, val) {
                    return Some(p);
                }
            }
        }
        for val in assets.values().filter_map(Value::as_str) {
            if let Some(p) = resolve_asset_key_file(ep_out_dir, db_asset_map, val) {
                return Some(p);
            }
        }
    }
    if let Some(bg) = scene.get("background").and_then(Value::as_str) {
        if let Some(p) = resolve_asset_key_file(ep_out_dir, db_asset_map, bg) {
            return Some(p);
        }
    }
    for ext in ["png", "jpg", "jpeg", "webp"] {
        let candidate = ep_out_dir
            .join("starting_frames")
            .join(format!("scene-{num:03}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn resolve_character_image_path(
    spec_assets: Option<&serde_json::Map<String, Value>>,
    base_image: Option<&StdPath>,
    ep_out_dir: &StdPath,
    db_asset_map: &std::collections::HashMap<String, PathBuf>,
) -> Option<PathBuf> {
    let assets = spec_assets?;
    for key in ["character", "character_open", "character_secondary"] {
        let Some(val) = assets.get(key).and_then(Value::as_str) else {
            continue;
        };
        let Some(p) = resolve_asset_key_file(ep_out_dir, db_asset_map, val) else {
            continue;
        };
        if base_image.is_some_and(|b| b == p.as_path()) {
            continue;
        }
        return Some(p);
    }
    None
}

fn resolve_scene_video_path(scene: &Value, num: i64, ep_out_dir: &StdPath) -> Option<PathBuf> {
    if let Some(p) = scene
        .get("video_path")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    for sub in ["clips_voiced", "clips"] {
        let candidate = ep_out_dir.join(sub).join(format!("scene-{num:03}.mp4"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for ext in ["mp4", "mov", "webm"] {
        let candidate = ep_out_dir
            .join("videos")
            .join(format!("scene-{num:03}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn resolve_scene_audio_path(scene: &Value, num: i64, ep_out_dir: &StdPath) -> Option<PathBuf> {
    if let Some(p) = scene
        .get("audio_path")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    for sub in ["audio", "audio_story"] {
        for ext in ["mp3", "wav", "m4a", "ogg"] {
            let candidate = ep_out_dir
                .join(sub)
                .join(format!("scene-{num:03}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mixed = ep_out_dir
        .join("audio_mixed")
        .join(format!("scene-{num:03}-mix.m4a"));
    if mixed.is_file() {
        return Some(mixed);
    }
    for ext in ["mp3", "wav", "m4a"] {
        let candidate = ep_out_dir
            .join("audio_mixed")
            .join(format!("scene-{num:03}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn infer_asset_kind(filename: &str) -> &'static str {
    let lower = filename.to_ascii_lowercase();
    if lower.starts_with("background_") || lower.starts_with("bg_") {
        "background"
    } else if lower.starts_with("character_")
        || lower.starts_with("char_")
        || lower.starts_with("victor_")
        || lower.starts_with("hand_")
    {
        "character"
    } else if lower.starts_with("prop_") || lower.starts_with("door_") {
        "prop"
    } else {
        "asset"
    }
}

fn collect_episode_art_assets(
    ep_out_dir: &StdPath,
    episode_id: &str,
    db_asset_kinds: &std::collections::HashMap<String, String>,
) -> Vec<Value> {
    let assets_dir = ep_out_dir.join("assets");
    let Ok(entries) = std::fs::read_dir(&assets_dir) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.is_file() && is_image_ext(&path) {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
            } else {
                None
            }
        })
        .collect();
    files.sort();
    files.dedup();
    files
        .into_iter()
        .map(|filename| {
            let kind = db_asset_kinds
                .get(&filename.to_ascii_lowercase())
                .map(String::as_str)
                .unwrap_or_else(|| infer_asset_kind(&filename))
                .to_string();
            let stem = StdPath::new(&filename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&filename)
                .replace('_', " ");
            json!({
                "kind": kind,
                "label": stem,
                "filename": filename,
                "image_url": format!("/api/media/episode/{episode_id}/assets/{filename}"),
            })
        })
        .collect()
}

fn media_rel_from_episode_dir(ep_out_dir: &StdPath, path: &StdPath, episode_id: &str) -> String {
    if let Ok(rel) = path.strip_prefix(ep_out_dir) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    if let (Ok(base), Ok(target)) = (std::fs::canonicalize(ep_out_dir), std::fs::canonicalize(path))
    {
        if let Ok(rel) = target.strip_prefix(&base) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    media_rel_from_root(path, episode_id)
}

/// Convert an absolute output path to the relative path served by
/// `/api/media/episode/{id}/{rel}` — the media handler roots at the episode
/// output directory (`outputs/{episode_id}/…`), so the relative path must be
/// everything AFTER `outputs/{episode_id}/` (not after `outputs/`).
fn media_rel_from_root(path: &std::path::Path, episode_id: &str) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let marker = format!("outputs/{episode_id}/");
    if let Some(idx) = s.find(&marker) {
        return s[idx + marker.len()..].to_string();
    }
    // Fallback: keep everything after `outputs/` and drop its first segment
    // (which is expected to be the episode id directory).
    if let Some(idx) = s.find("outputs/") {
        let rest = &s[idx + "outputs/".len()..];
        if let Some(slash) = rest.find('/') {
            return rest[slash + 1..].to_string();
        }
    }
    path.file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// POST /api/episodes/{id}/mode-a-manual/scenes/{scene_number} — ensure a manual
/// task exists for a scene so the storyboard grid can accept uploads for scenes
/// that failed before a task was created (STORYBOARD_VIEW_SPEC §2.2).
async fn ensure_mode_a_manual_task(
    State(state): State<AppState>,
    Path((episode_id, scene_number)): Path<(String, i64)>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let episode = state
        .repository
        .get_episode(&episode_id)?
        .ok_or_else(|| ApiError::not_found("Episode not found"))?;
    let scene = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().find(|s| s.get("number").and_then(Value::as_i64) == Some(scene_number)))
        .ok_or_else(|| ApiError::not_found(format!("Scene {scene_number} not in storyboard")))?;
    let shot_id = scene
        .get("shot_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("main");
    let image_prompt = ["visual_prompt", "prompt", "visual_description"]
        .iter()
        .map(|key| scene.get(key).and_then(Value::as_str).unwrap_or(""))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let video_prompt = scene.get("motion_prompt").and_then(Value::as_str).unwrap_or("");
    let references = scene
        .get("references")
        .or_else(|| scene.get("reference_images"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let existing = state.repository.get_manual_workspace(&episode_id)?;
    if let Some(ws) = existing {
        if let Some(task) = ws["tasks"].as_array().and_then(|tasks| {
            tasks
                .iter()
                .find(|t| t.get("scene_number").and_then(Value::as_i64) == Some(scene_number))
        }) {
            return Ok((StatusCode::OK, Json(task.clone())));
        }
    }
    let task = state.repository.create_manual_task(
        &episode_id,
        scene_number,
        shot_id,
        "created from storyboard view (scene missing media)",
        image_prompt,
        video_prompt,
        &references,
    )?;
    Ok((StatusCode::CREATED, Json(task)))
}

async fn upload_mode_a_artifact(
    State(state): State<AppState>, Path((episode_id, task_id)): Path<(String, String)>, mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let workspace = state.repository.get_manual_workspace(&episode_id)?.ok_or_else(|| ApiError::not_found("Episode not found"))?;
    let task = workspace.get("tasks").and_then(Value::as_array).and_then(|ts| ts.iter().find(|t| t.get("id").and_then(Value::as_str) == Some(task_id.as_str()))).ok_or_else(|| ApiError::not_found("Manual task not found"))?;
    let mut role = String::new(); let mut file_name = String::new(); let mut mime = String::new(); let mut data = Vec::new();
    while let Some(field) = multipart.next_field().await.map_err(|e| ApiError::unprocessable(format!("Invalid multipart payload: {e}")))? {
        match field.name() {
            Some("role") => role = field.text().await.map_err(|e| ApiError::unprocessable(e.to_string()))?,
            Some("file") | Some("artifact") => { file_name = field.file_name().unwrap_or("upload").to_string(); mime = field.content_type().unwrap_or("").to_string(); data = field.bytes().await.map_err(|e| ApiError::unprocessable(e.to_string()))?.to_vec(); },
            _ => {}
        }
    }
    if !["output_image", "output_video", "background", "character", "reference"].contains(&role.as_str()) { return Err(ApiError::unprocessable("role must be background, character, reference, output_image, or output_video")); }
    if data.is_empty() { return Err(ApiError::unprocessable("Missing 'file' multipart file")); }
    let is_image = role != "output_video";
    if is_image && (data.len() > MAX_IMAGE_BYTES || (!data.starts_with(b"\x89PNG\r\n\x1a\n") && !data.starts_with(b"\xff\xd8\xff") && !data.windows(4).any(|w| w == b"RIFF"))) { return Err(ApiError::unprocessable("Invalid image magic bytes or size")); }
    if !is_image && (data.len() as u64 > MAX_VIDEO_BYTES || (!data.windows(4).any(|w| w == b"ftyp") && !data.starts_with(b"\x1aE\xdf\xa3"))) { return Err(ApiError::unprocessable("Invalid video magic bytes or size")); }
    let checksum = format!("{:x}", Sha256::digest(&data));
    let dir = state.outputs_root.join(&episode_id).join("manual").join(&task_id); tokio::fs::create_dir_all(&dir).await.map_err(|e| ApiError::internal(e.to_string()))?;
    let path = dir.join(format!("{}-{}", uuid::Uuid::new_v4(), StdPath::new(&file_name).file_name().and_then(|s| s.to_str()).unwrap_or("upload")));
    write_bytes_atomically(&path, &data).await?;
    let artifact = state.repository.add_manual_artifact(&task_id, &role, &file_name, &mime, data.len() as u64, &checksum, &path.to_string_lossy(), &json!({"preview": true}))?;
    // Wire the uploaded output media into the scene storyboard so the pipeline
    // (and storyboard-view) sees the scene as renderable.
    if let Some(scene_number) = task.get("scene_number").and_then(Value::as_i64) {
        let role_lower = role.to_ascii_lowercase();
        let is_video = role_lower.contains("video");
        let is_image = role_lower.contains("image");
        if is_video || is_image {
            let lock = state.episode_write_lock(&episode_id).await;
            let _guard = lock.lock().await;
            let scenes = state
                .repository
                .get_episode(&episode_id)?
                .and_then(|ep| ep.get("storyboard").and_then(Value::as_array).cloned())
                .unwrap_or_default();
            let mut scenes = scenes;
            if let Some(scene) = scenes.iter_mut().find(|s| scene_number_of(s) == scene_number) {
                let media_path = if is_video {
                    let clip = state
                        .outputs_root
                        .join(&episode_id)
                        .join("clips")
                        .join(format!("scene-{scene_number:03}.mp4"));
                    if let Some(parent) = clip.parent() {
                        tokio::fs::create_dir_all(parent)
                            .await
                            .map_err(|e| ApiError::internal(e.to_string()))?;
                    }
                    tokio::fs::copy(&path, &clip)
                        .await
                        .map_err(|e| ApiError::internal(e.to_string()))?;
                    clip
                } else {
                    path.clone()
                };
                if let Some(obj) = scene.as_object_mut() {
                    let stored = media_path.to_string_lossy().into_owned();
                    if is_video {
                        obj.insert("video_path".to_string(), json!(stored));
                        obj.insert("video_status".to_string(), json!("uploaded"));
                        obj.remove("video_missing");
                    } else {
                        obj.insert("asset_path".to_string(), json!(stored.clone()));
                        obj.insert("starting_frame_path".to_string(), json!(stored));
                        obj.insert("asset_status".to_string(), json!("uploaded"));
                    }
                }
                state
                    .repository
                    .update_episode_storyboard(&episode_id, &Value::Array(scenes))?;
            }
        }
    }
    Ok(Json(artifact))
}

async fn confirm_mode_a_task(State(state): State<AppState>, Path((episode_id, task_id)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    let workspace = state.repository.get_manual_workspace(&episode_id)?
        .ok_or_else(|| ApiError::not_found("Episode not found"))?;
    let belongs = workspace["tasks"].as_array().is_some_and(|tasks| {
        tasks.iter().any(|task| task["id"].as_str() == Some(task_id.as_str()))
    });
    if !belongs {
        return Err(ApiError::not_found("Manual task not found"));
    }
    let task = state.repository.confirm_manual_task(&task_id)?;
    if let Some(episode) = state.repository.get_episode(&episode_id)? {
        let status = episode.get("status").and_then(Value::as_str).unwrap_or("");
        let reason = episode.get("blocked_reason").and_then(Value::as_str).unwrap_or("");
        let blocked = status == "blocked" || studio_pipeline::quota_wait::is_quota_wait(reason);
        if !blocked {
            spawn_mode_c_pipeline(&state, &episode, true);
        }
    }
    Ok(Json(task))
}

/// POST /api/episodes/{id}/resume — continue an episode through the production
/// pipeline (`EpisodeProductionService::resume`). Body is optional
/// `{"approve_all": bool}` (default `true`).
async fn resume_episode(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let episode = state.episode_or_404(&episode_id)?;
    let trimmed = std::str::from_utf8(&body)
        .map_err(|_| ApiError::unprocessable("Request body must be valid UTF-8 JSON"))?
        .trim();
    let approve_all = if trimmed.is_empty() || trimmed == "null" {
        true
    } else {
        let value: Value = serde_json::from_str(trimmed)
            .map_err(|e| ApiError::unprocessable(format!("Invalid resume payload: {e}")))?;
        value.get("approve_all").and_then(Value::as_bool).unwrap_or(true)
    };
    let busy = state.repository.list_jobs(&episode_id)?.iter().any(|job| {
        matches!(
            job.get("status").and_then(Value::as_str),
            Some("queued" | "running")
        )
    });
    if busy {
        return Err(ApiError::conflict(
            "Episode already has a queued or running job",
        ));
    }
    let mode = crate::state::normalize_pipeline_mode(
        episode
            .get("production_mode")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let Some(lease) = state.try_lock_pipeline_for_mode(mode, &episode_id) else {
        return Err(ApiError::conflict(format!(
            "Another {mode} pipeline run is in progress"
        )));
    };
    spawn_pipeline_resume(&state, &episode, approve_all, Some(lease));
    Ok((StatusCode::ACCEPTED, Json(json!({"status": "started", "approve_all": approve_all, "episode": episode}))))
}

/// Read `default_production_mode` from a project's persisted strategy, falling back to `"flow"`.
pub fn strategy_default_production_mode(state: &AppState, project_id: &str) -> String {
    state
        .repository
        .get_strategy(project_id)
        .ok()
        .flatten()
        .and_then(|s| {
            s.get("strategy")
                .and_then(|m| m.get("default_production_mode"))
                .or_else(|| s.get("default_production_mode"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "flow".to_string())
}

async fn auto_produce_episode(
    State(state): State<AppState>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let project_id = state.default_project_id()?;
    let existing_urls = state.repository.source_urls()?;
    let source = state
        .source_provider
        .discover(&existing_urls)
        .await
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let mode = strategy_default_production_mode(&state, &project_id);
    let episode = state
        .production
        .auto_prepare(&project_id, &source, &mode)
        .await
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    Ok((StatusCode::CREATED, Json(episode)))
}

async fn start_mode_c_episode(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let trimmed = std::str::from_utf8(&body)
        .map_err(|_| ApiError::unprocessable("Request body must be valid UTF-8 JSON"))?
        .trim();

    if trimmed.is_empty() || trimmed == "null" {
        let project_id = state.default_project_id()?;
        let existing_urls = state.repository.source_urls()?;
        let source = state
            .source_provider
            .discover(&existing_urls)
            .await
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
        let episode = state
            .production
            .start(&project_id, &source, "gemini")
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
        spawn_mode_c_pipeline(&state, &episode, true);
        return Ok((StatusCode::CREATED, Json(episode)));
    }

    let payload: ModeCStartInput = serde_json::from_str(trimmed)
        .map_err(|e| ApiError::unprocessable(format!("Invalid Mode C payload: {e}")))?;
    let title = payload.title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err(ApiError::unprocessable(
            "title must be between 1 and 200 characters",
        ));
    }
    if payload.source_url.chars().count() > 2000 {
        return Err(ApiError::unprocessable(
            "source_url must be at most 2000 characters",
        ));
    }
    if payload.source_text.trim().is_empty() || payload.source_text.chars().count() > 100000 {
        return Err(ApiError::unprocessable(
            "source_text must be between 1 and 100000 characters",
        ));
    }
    if payload
        .project_id
        .as_deref()
        .is_some_and(|id| id.chars().count() > 64)
    {
        return Err(ApiError::unprocessable(
            "project_id must be at most 64 characters",
        ));
    }

    let project_id = match payload.project_id.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => state.default_project_id()?,
    };
    let unique_url = state.unique_source_url(&payload.source_url)?;
    let source = SourceStory {
        title: title.to_string(),
        url: unique_url,
        text: payload.source_text,
    };
    let episode = match state.production.start(&project_id, &source, "gemini") {
        Ok(ep) => ep,
        Err(err) => {
            if state.repository.get_project(&project_id)?.is_none() {
                return Err(ApiError::not_found(err.to_string()));
            }
            return Err(ApiError::conflict(err.to_string()));
        }
    };
    spawn_mode_c_pipeline(&state, &episode, payload.approve_all);
    Ok((StatusCode::CREATED, Json(episode)))
}

fn spawn_mode_c_pipeline(state: &AppState, episode: &Value, approve_all: bool) {
    let ep_id = episode
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mode = crate::state::normalize_pipeline_mode(
        episode
            .get("production_mode")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if let Some(lease) = state.try_lock_pipeline_for_mode(mode, ep_id) {
        let _ = spawn_pipeline_resume(state, episode, approve_all, Some(lease));
    } else {
        tracing::info!(
            episode_id = %ep_id,
            mode = %mode,
            "skipping background pipeline spawn because mode lane is already busy"
        );
    }
}

/// Spawn `production.resume` in the background, holding `lease` until it finishes.
/// Returns the join handle whose result is `Ok(pipeline_value)` or `Err(scrubbed_error)`.
pub(crate) fn spawn_pipeline_resume(
    state: &AppState,
    episode: &Value,
    approve_all: bool,
    lease: Option<crate::state::PipelineLease>,
) -> Option<tokio::task::JoinHandle<Result<Value, String>>> {
    let ep_id = episode
        .get("id")
        .and_then(Value::as_str)
        .map(ToString::to_string)?;
    let production = state.production.clone();
    let repo = state.repository.clone();
    Some(tokio::spawn(async move {
        let _lease = lease;
        match production.resume(&ep_id, approve_all).await {
            Ok(value) => Ok(value),
            Err(err) => {
                let safe_msg = scrub_secret_text(&err.to_string());
                let _ = repo.add_activity(
                    &ep_id,
                    "error",
                    &format!("Pipeline dừng ở bước nền: {safe_msg}"),
                );
                Err(safe_msg)
            }
        }
    }))
}

async fn get_episode(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(with_blocked_reason(state.episode_or_404(&episode_id)?)))
}

async fn delete_episode(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.episode_or_404(&episode_id)?;
    if state.repository.episode_has_active_jobs(&episode_id)? {
        return Err(ApiError::conflict(
            "Episode has running or queued jobs — stop/cancel them first",
        ));
    }
    if !state.repository.delete_episode(&episode_id)? {
        return Err(ApiError::not_found("Episode not found"));
    }
    let outputs_dir = state.outputs_root.join(&episode_id);
    let outputs_removed = outputs_dir.is_dir() && std::fs::remove_dir_all(&outputs_dir).is_ok();
    if outputs_dir.exists() && !outputs_removed {
        tracing::warn!(episode_id = %episode_id, path = %outputs_dir.display(), "failed to remove episode outputs");
    }
    Ok(Json(json!({
        "deleted": true,
        "episode_id": episode_id,
        "outputs_removed": outputs_removed,
    })))
}

async fn episode_manifest(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let manifest = state
        .repository
        .episode_manifest(&episode_id)?
        .ok_or_else(|| ApiError::not_found("Episode not found"))?;
    Ok(Json(manifest))
}

async fn update_episode(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    Json(payload): Json<EpisodeUpdate>,
) -> ApiResult<Json<Value>> {
    state.episode_or_404(&episode_id)?;
    let mut changes = serde_json::Map::new();
    if let Some(title) = payload.title {
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 200 {
            return Err(ApiError::unprocessable(
                "Episode title must be between 1 and 200 characters",
            ));
        }
        changes.insert("title".to_string(), json!(trimmed));
    }
    if let Some(url) = payload.source_url {
        if url.chars().count() > 2000 {
            return Err(ApiError::unprocessable(
                "source_url must be at most 2000 characters",
            ));
        }
        changes.insert("source_url".to_string(), json!(url));
    }
    if let Some(text) = payload.source_text {
        if text.chars().count() > 100000 {
            return Err(ApiError::unprocessable(
                "source_text must be at most 100000 characters",
            ));
        }
        changes.insert("source_text".to_string(), json!(text));
    }
    if let Some(script) = payload.script_final {
        if script.chars().count() > 100000 {
            return Err(ApiError::unprocessable(
                "script_final must be at most 100000 characters",
            ));
        }
        changes.insert("script_final".to_string(), json!(script));
    }
    let updated = state
        .repository
        .update_episode(&episode_id, &Value::Object(changes))?
        .ok_or_else(|| ApiError::not_found("Episode not found"))?;
    Ok(Json(updated))
}

// ── Uploads, Media Revision & Transitions ───────────────────────────────────

fn lower_extension(filename: &str) -> String {
    StdPath::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn is_allowed_image_ext(ext: &str) -> bool {
    matches!(ext, ".jpg" | ".jpeg" | ".png" | ".webp")
}

fn is_allowed_video_ext(ext: &str) -> bool {
    matches!(ext, ".mp4" | ".mov" | ".webm")
}

fn validate_image_magic(bytes: &[u8], ext: &str) -> ApiResult<()> {
    let valid = match ext {
        ".png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        ".jpg" | ".jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        ".webp" => bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    };
    if !valid {
        return Err(ApiError::unprocessable(
            "Uploaded file is not a valid JPG, PNG, or WebP image",
        ));
    }
    Ok(())
}

async fn write_bytes_atomically(dest: &StdPath, bytes: &[u8]) -> ApiResult<()> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| ApiError::internal(format!("mkdir failed: {e}")))?;
    }
    let stem = dest
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("upload");
    let staging = dest.with_file_name(format!("{stem}.{}.part", uuid::Uuid::new_v4().simple()));
    let write_res = async {
        tokio::fs::write(&staging, bytes)
            .await
            .map_err(|e| ApiError::internal(format!("write staging failed: {e}")))?;
        tokio::fs::rename(&staging, dest)
            .await
            .map_err(|e| ApiError::internal(format!("atomic rename failed: {e}")))?;
        Ok::<(), ApiError>(())
    }
    .await;
    if write_res.is_err() {
        let _ = tokio::fs::remove_file(&staging).await;
    }
    write_res
}

async fn probe_video_file(path: PathBuf) -> ApiResult<()> {
    let mut header = [0u8; 12];
    let n = {
        use tokio::io::AsyncReadExt;
        let mut f = tokio::fs::File::open(&path)
            .await
            .map_err(|e| ApiError::internal(format!("open video staging failed: {e}")))?;
        f.read(&mut header)
            .await
            .map_err(|e| ApiError::internal(format!("read video header failed: {e}")))?
    };
    let slice = &header[..n];
    let has_container = VIDEO_CONTAINERS
        .iter()
        .any(|sig| slice.windows(sig.len()).any(|w| w == *sig));
    if !has_container {
        return Err(ApiError::unprocessable(
            "Uploaded file is not a playable MP4/MOV/WebM video",
        ));
    }

    if let Ok(ffprobe) = which_bin("ffprobe") {
        let probe_path = path.clone();
        let ok = tokio::task::spawn_blocking(move || {
            Command::new(ffprobe)
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type",
                    "-of",
                    "csv=p=0",
                ])
                .arg(&probe_path)
                .output()
                .ok()
                .is_some_and(|out| {
                    out.status.success() && String::from_utf8_lossy(&out.stdout).contains("video")
                })
        })
        .await
        .unwrap_or(false);
        if !ok {
            return Err(ApiError::unprocessable(
                "Uploaded file is not a playable MP4/MOV/WebM video",
            ));
        }
    }
    Ok(())
}

async fn store_uploaded_video_field(
    mut field: axum::extract::multipart::Field<'_>,
    dest: &StdPath,
    scene_number: i64,
) -> ApiResult<()> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| ApiError::internal(format!("mkdir failed: {e}")))?;
    }
    let stem = dest.file_stem().and_then(|s| s.to_str()).unwrap_or("video");
    let staging = dest.with_file_name(format!("{stem}.{}.part", uuid::Uuid::new_v4().simple()));
    let res =
        async {
            let mut out = tokio::fs::File::create(&staging)
                .await
                .map_err(|e| ApiError::internal(format!("create staging failed: {e}")))?;
            let mut size: u64 = 0;
            while let Some(chunk) = field.chunk().await.map_err(|e| {
                ApiError::unprocessable(format!("Failed reading upload stream: {e}"))
            })? {
                size += chunk.len() as u64;
                if size > MAX_VIDEO_BYTES {
                    return Err(ApiError::unprocessable(format!(
                        "Scene {scene_number} video exceeds the 2 GB limit"
                    )));
                }
                out.write_all(&chunk)
                    .await
                    .map_err(|e| ApiError::internal(format!("write video staging failed: {e}")))?;
            }
            out.flush()
                .await
                .map_err(|e| ApiError::internal(format!("flush video staging failed: {e}")))?;
            drop(out);
            if size == 0 {
                return Err(ApiError::unprocessable(format!(
                    "Scene {scene_number} video is empty"
                )));
            }
            probe_video_file(staging.clone()).await?;
            tokio::fs::rename(&staging, dest)
                .await
                .map_err(|e| ApiError::internal(format!("atomic rename failed: {e}")))?;
            Ok::<(), ApiError>(())
        }
        .await;
    if res.is_err() {
        let _ = tokio::fs::remove_file(&staging).await;
    }
    res
}

fn scene_number_of(scene: &Value) -> i64 {
    scene
        .get("number")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(-1)
}

fn all_scenes_have_file(scenes: &[Value], key: &str) -> bool {
    !scenes.is_empty()
        && scenes.iter().all(|item| {
            item.get(key)
                .and_then(Value::as_str)
                .is_some_and(|p| !p.trim().is_empty() && StdPath::new(p).is_file())
        })
}

fn parse_scene_number_from_filename(filename: &str) -> Option<i64> {
    let stem = StdPath::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let caps = scene_filename_re().captures(stem)?;
    caps.get(1)?.as_str().parse::<i64>().ok()
}

async fn upload_scene_image(
    State(state): State<AppState>,
    Path((episode_id, scene_number)): Path<(String, i64)>,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let episode = state.episode_or_404(&episode_id)?;
    if episode.get("status").and_then(Value::as_str) != Some(EpisodeStatus::AssetsApproved.as_str())
    {
        return Err(ApiError::conflict(
            "Scene images can be uploaded after the asset review is approved",
        ));
    }
    let mut found: Option<(String, Vec<u8>)> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::unprocessable(format!("Invalid multipart payload: {e}")))?
    {
        if field.name() != Some("image") {
            continue;
        }
        let filename = field.file_name().unwrap_or("").to_string();
        let ext = lower_extension(&filename);
        if !is_allowed_image_ext(&ext) {
            return Err(ApiError::unprocessable(
                "Upload a JPG, PNG, or WebP scene image",
            ));
        }
        let data = field
            .bytes()
            .await
            .map_err(|e| ApiError::unprocessable(format!("Failed reading image upload: {e}")))?;
        if data.is_empty() || data.len() > MAX_IMAGE_BYTES {
            return Err(ApiError::unprocessable(
                "Scene image must be between 1 byte and 25 MB",
            ));
        }
        validate_image_magic(&data, &ext)?;
        found = Some((ext, data.to_vec()));
        break;
    }
    let Some((ext, payload)) = found else {
        return Err(ApiError::unprocessable("Missing 'image' multipart file"));
    };

    let lock = state.episode_write_lock(&episode_id).await;
    let should_trigger_assets = {
        let _guard = lock.lock().await;
        let current = state.episode_or_404(&episode_id)?;
        let mut scenes = current
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(scene) = scenes
            .iter_mut()
            .find(|s| scene_number_of(s) == scene_number)
        else {
            return Err(ApiError::not_found("Scene not found"));
        };
        let image_path = state
            .outputs_root
            .join(&episode_id)
            .join("images")
            .join(format!("scene-{scene_number:03}{ext}"));
        write_bytes_atomically(&image_path, &payload).await?;
        if let Some(obj) = scene.as_object_mut() {
            obj.insert(
                "asset_path".to_string(),
                json!(image_path.to_string_lossy().into_owned()),
            );
            obj.insert("asset_status".to_string(), json!("uploaded"));
        }
        state
            .repository
            .update_episode_storyboard(&episode_id, &Value::Array(scenes.clone()))?;
        all_scenes_have_file(&scenes, "asset_path")
    };

    state.repository.add_activity(
        &episode_id,
        "assets",
        &format!("Uploaded image for scene {scene_number}"),
    )?;
    if should_trigger_assets {
        state.start_job_if_idle(&episode_id, "assets")?;
    }
    Ok(Json(state.episode_or_404(&episode_id)?))
}

async fn upload_scene_video(
    State(state): State<AppState>,
    Path((episode_id, scene_number)): Path<(String, i64)>,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let episode = state.episode_or_404(&episode_id)?;
    if episode.get("status").and_then(Value::as_str) != Some(EpisodeStatus::AssetsReady.as_str()) {
        return Err(ApiError::conflict(
            "Scene videos can be uploaded after all scene images are ready",
        ));
    }
    let scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !scenes.iter().any(|s| scene_number_of(s) == scene_number) {
        return Err(ApiError::not_found("Scene not found"));
    }

    let mut stored_dest: Option<PathBuf> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::unprocessable(format!("Invalid multipart payload: {e}")))?
    {
        if field.name() != Some("video") {
            continue;
        }
        let filename = field.file_name().unwrap_or("").to_string();
        let ext = lower_extension(&filename);
        if !is_allowed_video_ext(&ext) {
            return Err(ApiError::unprocessable(
                "Upload an MP4, MOV, or WebM scene video",
            ));
        }
        let dest = state
            .outputs_root
            .join(&episode_id)
            .join("videos")
            .join(format!("scene-{scene_number:03}{ext}"));
        store_uploaded_video_field(field, &dest, scene_number).await?;
        stored_dest = Some(dest);
        break;
    }
    let Some(dest) = stored_dest else {
        return Err(ApiError::unprocessable("Missing 'video' multipart file"));
    };

    let lock = state.episode_write_lock(&episode_id).await;
    let should_trigger_assemble = {
        let _guard = lock.lock().await;
        let current = state.episode_or_404(&episode_id)?;
        let mut scenes = current
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(scene) = scenes
            .iter_mut()
            .find(|s| scene_number_of(s) == scene_number)
        else {
            let _ = tokio::fs::remove_file(&dest).await;
            return Err(ApiError::not_found("Scene not found"));
        };
        if let Some(obj) = scene.as_object_mut() {
            obj.insert(
                "video_path".to_string(),
                json!(dest.to_string_lossy().into_owned()),
            );
            obj.insert("video_status".to_string(), json!("uploaded"));
        }
        state
            .repository
            .update_episode_storyboard(&episode_id, &Value::Array(scenes.clone()))?;
        all_scenes_have_file(&scenes, "video_path")
    };

    state.repository.add_activity(
        &episode_id,
        "video",
        &format!("Uploaded video for scene {scene_number}"),
    )?;
    if should_trigger_assemble {
        state.start_job_if_idle(&episode_id, "assemble")?;
    }
    Ok(Json(state.episode_or_404(&episode_id)?))
}

async fn upload_scene_images(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let episode = state.episode_or_404(&episode_id)?;
    if episode.get("status").and_then(Value::as_str) != Some(EpisodeStatus::AssetsApproved.as_str())
    {
        return Err(ApiError::conflict(
            "Scene images can be uploaded after the asset review is approved",
        ));
    }
    let valid_numbers: HashSet<i64> = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(scene_number_of).collect())
        .unwrap_or_default();

    let mut payloads: Vec<(i64, Vec<u8>, String)> = Vec::new();
    let mut seen_numbers: HashSet<i64> = HashSet::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::unprocessable(format!("Invalid multipart payload: {e}")))?
    {
        if field.name() != Some("images") {
            continue;
        }
        let filename = field.file_name().unwrap_or("").to_string();
        let ext = lower_extension(&filename);
        if !is_allowed_image_ext(&ext) {
            return Err(ApiError::unprocessable(
                "Every file must be a JPG, PNG, or WebP scene image",
            ));
        }
        let Some(scene_number) = parse_scene_number_from_filename(&filename) else {
            return Err(ApiError::unprocessable(
                "Name every upload with its scene number, for example scene-001.png",
            ));
        };
        if !valid_numbers.contains(&scene_number) || !seen_numbers.insert(scene_number) {
            return Err(ApiError::unprocessable(
                "Uploaded filenames must contain unique valid scene numbers",
            ));
        }
        let data = field
            .bytes()
            .await
            .map_err(|e| ApiError::unprocessable(format!("Failed reading image upload: {e}")))?;
        if data.is_empty() || data.len() > MAX_IMAGE_BYTES {
            return Err(ApiError::unprocessable(format!(
                "Scene {scene_number} image must be between 1 byte and 25 MB"
            )));
        }
        validate_image_magic(&data, &ext)?;
        payloads.push((scene_number, data.to_vec(), ext));
    }
    if payloads.is_empty() {
        return Err(ApiError::unprocessable("Select one or more scene images"));
    }

    let uploaded_count = payloads.len();
    let lock = state.episode_write_lock(&episode_id).await;
    let should_trigger_assets = {
        let _guard = lock.lock().await;
        let current = state.episode_or_404(&episode_id)?;
        let mut scenes = current
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (scene_number, data, ext) in payloads {
            let dest = state
                .outputs_root
                .join(&episode_id)
                .join("images")
                .join(format!("scene-{scene_number:03}{ext}"));
            write_bytes_atomically(&dest, &data).await?;
            if let Some(scene) = scenes
                .iter_mut()
                .find(|s| scene_number_of(s) == scene_number)
            {
                if let Some(obj) = scene.as_object_mut() {
                    obj.insert(
                        "asset_path".to_string(),
                        json!(dest.to_string_lossy().into_owned()),
                    );
                    obj.insert("asset_status".to_string(), json!("uploaded"));
                }
            }
        }
        state
            .repository
            .update_episode_storyboard(&episode_id, &Value::Array(scenes.clone()))?;
        all_scenes_have_file(&scenes, "asset_path")
    };

    state.repository.add_activity(
        &episode_id,
        "assets",
        &format!("Uploaded {uploaded_count} ordered scene image(s)"),
    )?;
    if should_trigger_assets {
        state.start_job_if_idle(&episode_id, "assets")?;
    }
    Ok(Json(state.episode_or_404(&episode_id)?))
}

async fn upload_scene_videos(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let episode = state.episode_or_404(&episode_id)?;
    if episode.get("status").and_then(Value::as_str) != Some(EpisodeStatus::AssetsReady.as_str()) {
        return Err(ApiError::conflict(
            "Scene videos can be uploaded after all scene images are ready",
        ));
    }
    let valid_numbers: HashSet<i64> = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(scene_number_of).collect())
        .unwrap_or_default();

    let mut staged: Vec<(i64, PathBuf)> = Vec::new();
    let mut seen_numbers: HashSet<i64> = HashSet::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::unprocessable(format!("Invalid multipart payload: {e}")))?
    {
        if field.name() != Some("videos") {
            continue;
        }
        let filename = field.file_name().unwrap_or("").to_string();
        let ext = lower_extension(&filename);
        let Some(scene_number) = parse_scene_number_from_filename(&filename) else {
            return Err(ApiError::unprocessable(
                "Name each MP4, MOV, or WebM with its scene number, for example scene-001.mp4",
            ));
        };
        if !is_allowed_video_ext(&ext) {
            return Err(ApiError::unprocessable(
                "Name each MP4, MOV, or WebM with its scene number, for example scene-001.mp4",
            ));
        }
        if !valid_numbers.contains(&scene_number) || !seen_numbers.insert(scene_number) {
            return Err(ApiError::unprocessable(
                "Uploaded video filenames must contain unique valid scene numbers",
            ));
        }
        let dest = state
            .outputs_root
            .join(&episode_id)
            .join("videos")
            .join(format!("scene-{scene_number:03}{ext}"));
        store_uploaded_video_field(field, &dest, scene_number).await?;
        staged.push((scene_number, dest));
    }
    if staged.is_empty() {
        return Err(ApiError::unprocessable("Select one or more scene videos"));
    }

    let uploaded_count = staged.len();
    let lock = state.episode_write_lock(&episode_id).await;
    let should_trigger_assemble = {
        let _guard = lock.lock().await;
        let current = state.episode_or_404(&episode_id)?;
        let mut scenes = current
            .get("storyboard")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (scene_number, dest) in staged {
            if let Some(scene) = scenes
                .iter_mut()
                .find(|s| scene_number_of(s) == scene_number)
            {
                if let Some(obj) = scene.as_object_mut() {
                    obj.insert(
                        "video_path".to_string(),
                        json!(dest.to_string_lossy().into_owned()),
                    );
                    obj.insert("video_status".to_string(), json!("uploaded"));
                }
            }
        }
        state
            .repository
            .update_episode_storyboard(&episode_id, &Value::Array(scenes.clone()))?;
        all_scenes_have_file(&scenes, "video_path")
    };

    state.repository.add_activity(
        &episode_id,
        "video",
        &format!("Uploaded {uploaded_count} ordered scene video(s)"),
    )?;
    if should_trigger_assemble {
        state.start_job_if_idle(&episode_id, "assemble")?;
    }
    Ok(Json(state.episode_or_404(&episode_id)?))
}

async fn start_media_revision(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let episode = state.episode_or_404(&episode_id)?;
    let status = episode.get("status").and_then(Value::as_str).unwrap_or("");
    if status != EpisodeStatus::VideoReady.as_str()
        && status != EpisodeStatus::AwaitingFinalReview.as_str()
    {
        return Err(ApiError::conflict(
            "A media revision is available after an assembled video reaches final review",
        ));
    }
    let mut scenes = episode
        .get("storyboard")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let script = {
        let final_s = episode
            .get("script_final")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !final_s.is_empty() {
            final_s
        } else {
            episode
                .get("script_draft")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
        }
    };
    if let Ok(cfg) = load_config(Some(&state.config_dir)) {
        apply_director_pacing(&mut scenes, script, None, &cfg);
    }
    for scene in &mut scenes {
        if let Some(obj) = scene.as_object_mut() {
            obj.remove("video_path");
            obj.remove("video_status");
        }
    }
    state.repository.update_episode(
        &episode_id,
        &json!({ "storyboard": scenes, "output_path": "" }),
    )?;
    state.repository.transition_episode(
        &episode_id,
        EpisodeStatus::AssetsReady.as_str(),
        "Started media revision; upload replacement scene videos",
    )?;
    state.repository.add_activity(
        &episode_id,
        "video",
        "Opened a new media revision; previous final artifact was retained on disk",
    )?;
    Ok(Json(state.episode_or_404(&episode_id)?))
}

async fn episode_transitions(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let episode = state.episode_or_404(&episode_id)?;
    let current = episode.get("status").and_then(Value::as_str).unwrap_or("");
    let targets = transitions(current).map_err(ApiError::unprocessable)?;
    Ok(Json(json!({ "current": current, "targets": targets })))
}

async fn transition_episode_to(
    State(state): State<AppState>,
    Path((episode_id, target)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let parsed_target = EpisodeStatus::from_str(&target)
        .map_err(|_| ApiError::unprocessable("Unknown target status"))?;
    let episode = state.episode_or_404(&episode_id)?;
    let current = episode.get("status").and_then(Value::as_str).unwrap_or("");
    let allowed = transitions(current).map_err(ApiError::unprocessable)?;
    if !allowed.iter().any(|t| t == parsed_target.as_str()) {
        return Err(ApiError::conflict(format!(
            "Cannot transition from {current} to {}",
            parsed_target.as_str()
        )));
    }
    let updated = state.repository.transition_episode(
        &episode_id,
        parsed_target.as_str(),
        &format!("Operator moved episode to {}", parsed_target.as_str()),
    )?;
    Ok(Json(updated))
}

// ── Reviews / Activity / Jobs / LLM traces / Agent tasks ────────────────────

async fn list_reviews(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.episode_or_404(&episode_id)?;
    Ok(Json(Value::Array(
        state.repository.list_reviews(&episode_id)?,
    )))
}

async fn list_activity(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.episode_or_404(&episode_id)?;
    Ok(Json(Value::Array(
        state.repository.list_activity(&episode_id)?,
    )))
}

async fn review_episode(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    Json(payload): Json<ReviewInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    state.episode_or_404(&episode_id)?;
    if payload.note.chars().count() > 4000 {
        return Err(ApiError::unprocessable(
            "Review note must be at most 4000 characters",
        ));
    }
    let review = state.repository.create_review(
        &episode_id,
        &payload.gate,
        &payload.decision,
        &payload.note,
    )?;
    if payload.gate == "assets" && payload.decision == "approved" {
        let job = state.runner.enqueue(&episode_id, "assets")?;
        if let Some(job_id) = job
            .get("id")
            .and_then(Value::as_str)
            .map(ToString::to_string)
        {
            let runner = state.runner.clone();
            tokio::spawn(async move {
                if let Err(err) = runner.run(&job_id, false).await {
                    tracing::warn!("assets job ({job_id}) after review failed: {err}");
                }
            });
        }
    }
    Ok((StatusCode::CREATED, Json(review)))
}

async fn list_episode_jobs(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.episode_or_404(&episode_id)?;
    Ok(Json(Value::Array(state.repository.list_jobs(&episode_id)?)))
}

async fn llm_calls(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    Query(query): Query<LlmCallsQuery>,
) -> ApiResult<Json<Value>> {
    state.episode_or_404(&episode_id)?;
    let limit = query.limit.unwrap_or(200).clamp(1, 1000);
    let rows = state.repository.list_llm_calls(&episode_id)?;
    let masked: Vec<Value> = rows
        .into_iter()
        .take(limit)
        .map(|mut row| {
            if let Some(obj) = row.as_object_mut() {
                let req = mask_trace_payload(obj.get("request_json"));
                let resp = mask_trace_payload(obj.get("response_json"));
                let parsed = mask_trace_payload(obj.get("parsed_json"));
                let err_raw = obj
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let err = scrub_secret_text(&err_raw);
                obj.insert("request_json".to_string(), json!(req));
                obj.insert("response_json".to_string(), json!(resp));
                obj.insert("parsed_json".to_string(), json!(parsed));
                obj.insert("error".to_string(), json!(err));
            }
            row
        })
        .collect();
    Ok(Json(Value::Array(masked)))
}

async fn queue_job(
    State(state): State<AppState>,
    Path((episode_id, kind)): Path<(String, String)>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let job = state.runner.enqueue(&episode_id, &kind)?;
    Ok((StatusCode::CREATED, Json(job)))
}

async fn run_job(
    State(state): State<AppState>,
    Path((episode_id, kind)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    if kind == "assets" || kind == "assemble" {
        state.start_job_if_idle(&episode_id, &kind)?;
        let jobs = state.repository.list_jobs(&episode_id)?;
        let job = jobs
            .into_iter()
            .find(|j| j.get("kind").and_then(Value::as_str) == Some(kind.as_str()))
            .ok_or_else(|| ApiError::not_found("Job not found"))?;
        let job_id = job.get("id").and_then(Value::as_str).unwrap_or("");
        let events = state.repository.list_job_events(job_id)?;
        return Ok(Json(json!({
            "job": job,
            "episode": state.episode_or_404(&episode_id)?,
            "events": events,
        })));
    }
    let existing = state
        .repository
        .list_jobs(&episode_id)?
        .into_iter()
        .find(|j| {
            j.get("kind").and_then(Value::as_str) == Some(kind.as_str())
                && matches!(
                    j.get("status").and_then(Value::as_str),
                    Some("queued" | "running")
                )
        });
    let job = match existing {
        Some(j) => j,
        None => state.runner.enqueue(&episode_id, &kind)?,
    };
    let job_id = job
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::internal("Job missing id"))?
        .to_string();
    let completed = state.runner.run(&job_id, false).await?;
    if completed.get("status").and_then(Value::as_str) == Some("failed") {
        let err = completed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Job failed");
        return Err(ApiError::unprocessable(err));
    }
    let events = state.repository.list_job_events(&job_id)?;
    Ok(Json(json!({
        "job": completed,
        "episode": state.episode_or_404(&episode_id)?,
        "events": events,
    })))
}

async fn job_events(
    State(state): State<AppState>,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Value>> {
    if state.repository.get_job(&job_id)?.is_none() {
        return Err(ApiError::not_found("Job not found"));
    }
    Ok(Json(Value::Array(
        state.repository.list_job_events(&job_id)?,
    )))
}

async fn all_jobs(
    State(state): State<AppState>,
    Query(query): Query<JobsQuery>,
) -> ApiResult<Json<Value>> {
    if let Some(ep_id) = query.episode_id.as_deref().filter(|s| !s.is_empty()) {
        state.episode_or_404(ep_id)?;
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let jobs = state.repository.list_all_jobs(
        query.status.as_deref(),
        query.episode_id.as_deref(),
        limit,
    )?;
    Ok(Json(Value::Array(jobs)))
}

async fn agent_tasks(
    State(state): State<AppState>,
    Query(query): Query<AgentTasksQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let pending = state
        .repository
        .list_pending_tasks(query.role.as_deref(), limit)?;
    let mut by_role = serde_json::Map::new();
    for role in ROLE_ORDER {
        let count = pending
            .iter()
            .filter(|t| t.get("role").and_then(Value::as_str) == Some(role))
            .count();
        by_role.insert(role.to_string(), json!(count));
    }
    let roles: Vec<&str> = ROLE_ORDER.to_vec();
    let total = pending.len();
    Ok(Json(json!({
        "roles": roles,
        "pending": pending,
        "pending_total": total,
        "by_role": by_role,
        "detail": "Only pending tasks are readable; submitted agent_tasks have no accessor yet.",
    })))
}

// ── Legacy Static (`app/static/`) ───────────────────────────────────────────

async fn serve_legacy_static(
    static_dir: &StdPath,
    filename: &str,
    content_type: &'static str,
) -> ApiResult<Response> {
    let path = static_dir.join(filename);
    if !path.is_file() {
        return Err(ApiError::not_found(format!(
            "Static asset not found: {filename}"
        )));
    }
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| ApiError::internal(format!("read static asset failed: {e}")))?;
    Ok(([(header::CONTENT_TYPE, content_type)], Body::from(bytes)).into_response())
}

async fn legacy_index(State(state): State<AppState>) -> ApiResult<impl IntoResponse> {
    serve_legacy_static(&state.static_dir, "index.html", "text/html; charset=utf-8").await
}

async fn legacy_app_js(State(state): State<AppState>) -> ApiResult<impl IntoResponse> {
    serve_legacy_static(&state.static_dir, "app.js", "application/javascript").await
}

async fn legacy_styles_css(State(state): State<AppState>) -> ApiResult<impl IntoResponse> {
    serve_legacy_static(&state.static_dir, "styles.css", "text/css").await
}
