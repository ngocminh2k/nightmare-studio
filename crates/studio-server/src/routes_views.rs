//! View aggregators, safe Range-capable media streaming, YouTube, Analytics, Settings,
//! Kill switch, Batches, and Mode B overview routes (22 routes + `GET /api/events` = 23).

use crate::error::{ApiError, ApiResult};
use crate::sse::api_events;
use crate::state::{round1, round3, AppState};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path as StdPath, PathBuf};
use studio_core::acting_direction::load_acting_policy;
use studio_core::channel_manager::{
    load_channel_manager_policy, local_date, next_run_at, parse_daily_cron,
    production_schedules_from_policy, schedule_timezone_from_policy,
};
use studio_core::config_loader::yaml_to_json;
use studio_core::domain::utc_now_py_iso;
use crate::server::{
    active_in_flight_for_mode, attempt_schedule_run, episode_blocked_reason, episode_snapshots,
    stalled_episodes_for_mode, SchedulerConfig,
};
use studio_db::ROLE_ORDER;
use studio_media::bgm::list_music_tracks;
use studio_media::mode_b::{
    extract_template_placeholders, list_mode_b_templates, resolve_gpu_enabled,
};
use studio_providers::llm::ProviderSettings;
use studio_providers::media::CanvasCDPSettings;
use studio_providers::watchdog::{fetch_live_benchmark_channels, sync_all_video_checkpoints};
use studio_providers::youtube::{
    build_youtube_oauth_url, exchange_oauth_code, fetch_authenticated_channel,
    harvest_youtube_seo_evidence, load_env, prepare_episode_youtube_package,
    publish_episode_to_youtube, refresh_access_token, resolve_master_video_path,
    safe_episode_output_dir, summarize_seo_evidence_meta, upsert_env_file, verify_youtube_oauth,
    DEFAULT_AUTOCOMPLETE_SEEDS, DEFAULT_COMPETITOR_HANDLES, DEFAULT_OAUTH_REDIRECT_HOST,
};
use tower::ServiceExt;
use tower_http::services::ServeFile;

const STRATEGY_ROW_KEYS: &[&str] = &[
    "id",
    "project_id",
    "rationale",
    "evidence",
    "updated_at",
    "created_at",
];
const STRATEGY_SETTING_KEYS: &[&str] = &[
    "default_production_mode",
    "mode_b_gpu",
    "mode_a_video_model",
    "mode_a_image_model",
    "mode_a_video_duration",
    "mode_a_shot_mode",
    "mode_a_multishot_max_seconds",
    "mode_a_multishot_max_scenes",
    "bgm_volume",
    "mode_a_llm_model",
    "mode_a_llm_fallback_models",
    "mode_a_image_fallback_models",
    "mode_a_video_fallback_models",
    "mode_a_video_resolution",
];
const PRODUCTION_MODE_LABELS: [(&str, &str); 3] = [
    ("flow", "Mode A (Google Flow)"),
    ("code", "Mode B (HyperFrames)"),
    ("gemini", "Mode C (Gemini API)"),
];

pub fn views_router() -> Router<AppState> {
    Router::new()
        .route("/api/events", get(api_events))
        .route("/api/control", get(control))
        .route(
            "/api/media/episode/{episode_id}/{*rel_path}",
            get(stream_episode_media),
        )
        .route("/api/media/music/{filename}", get(stream_music_track))
        .route(
            "/api/episodes/{episode_id}/review",
            get(episode_review).post(submit_operator_feedback),
        )
        .route(
            "/api/projects/{project_id}/bible",
            get(project_bible).patch(update_project_bible),
        )
        .route("/api/library", get(library))
        .route("/api/schedule", get(schedule))
        .route("/api/schedule/run", post(run_schedule_now))
        .route(
            "/api/youtube/seo-evidence/refresh",
            post(refresh_seo_evidence),
        )
        .route("/api/youtube/oauth/status", get(youtube_oauth_status))
        .route("/api/youtube/oauth/start", post(youtube_oauth_start))
        .route("/api/youtube/oauth/verify", post(youtube_oauth_verify))
        .route(
            "/api/episodes/{episode_id}/youtube/prepare",
            post(prepare_youtube_package),
        )
        .route(
            "/api/episodes/{episode_id}/youtube/publish",
            post(publish_youtube_episode),
        )
        .route("/api/analytics", get(analytics))
        .route("/api/analytics/analyze", post(run_analytics_self_analysis))
        .route("/api/analytics/watchdog/run", post(run_analytics_watchdog))
        .route(
            "/api/analytics/benchmarks/refresh",
            post(refresh_benchmark_channels),
        )
        .route("/api/analytics/learnings", post(create_channel_learning))
        .route(
            "/api/settings",
            get(settings_view)
                .patch(update_settings_config)
                .put(update_settings_config),
        )
        .route(
            "/api/settings/config",
            axum::routing::patch(update_settings_config),
        )
        .route("/api/providers/models", get(providers_models_view))
        .route(
            "/api/providers/models/refresh-credits",
            post(refresh_providers_models_credits),
        )
        .route("/api/kill", get(kill_switch_state).post(kill_switch))
        .route("/api/batches", get(list_batches))
        .route(
            "/api/episodes/{episode_id}/mode-b-overview",
            get(mode_b_overview),
        )
}

#[derive(Debug, Default, Deserialize)]
struct SettingsQuery {
    project_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct BatchesQuery {
    project_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct OperatorFeedbackInput {
    note: String,
}

fn parse_optional_json_object(body: &Bytes) -> ApiResult<Map<String, Value>> {
    let text = std::str::from_utf8(body)
        .map_err(|_| ApiError::unprocessable("Request body must be valid UTF-8 JSON"))?
        .trim();
    if text.is_empty() || text == "null" {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_str(text)
        .map_err(|e| ApiError::unprocessable(format!("Invalid JSON payload: {e}")))?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Err(ApiError::unprocessable("Expected a JSON object payload")),
    }
}

fn load_policy_or_default(config_dir: &StdPath) -> Value {
    let path = config_dir.join("prompt").join("channel_manager.yaml");
    load_channel_manager_policy(Some(&path)).unwrap_or_else(|_| json!({}))
}

fn read_json_file(path: &StdPath) -> Option<Value> {
    if !path.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(trimmed).ok()
}

fn strategy_settings(strategy: Option<&Value>) -> Map<String, Value> {
    let mut merged = Map::new();
    let Some(Value::Object(row)) = strategy else {
        return merged;
    };
    let nested = row.get("strategy").and_then(Value::as_object);
    for (k, v) in row {
        if STRATEGY_ROW_KEYS.contains(&k.as_str()) || k == "strategy" {
            continue;
        }
        merged.insert(k.clone(), v.clone());
    }
    if let Some(nest) = nested {
        for (k, v) in nest {
            merged.insert(k.clone(), v.clone());
        }
    }
    for key in STRATEGY_SETTING_KEYS {
        let in_nested = nested.is_some_and(|n| n.contains_key(*key));
        if !in_nested {
            if let Some(v) = row.get(*key) {
                merged.insert((*key).to_string(), v.clone());
            }
        }
    }
    merged
}

fn is_safe_relative_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return false;
    }
    let p = StdPath::new(raw);
    if p.is_absolute() {
        return false;
    }
    let mut has_normal = false;
    for comp in p.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}

fn resolve_safe_child_file(
    base_dir: &StdPath,
    rel_path: &str,
    invalid_msg: &str,
    not_found_msg: &str,
) -> ApiResult<PathBuf> {
    if !is_safe_relative_path(rel_path) {
        return Err(ApiError::forbidden(invalid_msg));
    }
    let candidate = base_dir.join(rel_path);
    if !candidate.exists() {
        return Err(ApiError::not_found(not_found_msg));
    }
    let canonical_base =
        std::fs::canonicalize(base_dir).map_err(|_| ApiError::not_found(not_found_msg))?;
    let canonical_target =
        std::fs::canonicalize(&candidate).map_err(|_| ApiError::not_found(not_found_msg))?;
    if !canonical_target.starts_with(&canonical_base) || canonical_target == canonical_base {
        return Err(ApiError::forbidden(invalid_msg));
    }
    if !canonical_target.is_file() {
        return Err(ApiError::not_found(not_found_msg));
    }
    Ok(canonical_target)
}

async fn serve_file_with_range(target: PathBuf, req: Request) -> ApiResult<Response> {
    let resp = ServeFile::new(target)
        .oneshot(req)
        .await
        .map_err(|e| ApiError::internal(format!("file serve error: {e}")))?;
    Ok(resp.map(Body::new))
}

// ── Control ─────────────────────────────────────────────────────────────────

async fn control(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let raw_episodes = state.repository.list_episodes(None)?;
    let episodes: Vec<Value> = raw_episodes
        .iter()
        .map(|ep| state.episode_brief(ep))
        .collect();
    let jobs = state.repository.list_all_jobs(None, None, 500)?;
    let mut queue = Map::new();
    for status in ["queued", "running", "failed", "completed"] {
        let count = jobs
            .iter()
            .filter(|j| j.get("status").and_then(Value::as_str) == Some(status))
            .count();
        queue.insert(status.to_string(), json!(count));
    }
    let active_jobs: Vec<Value> = jobs
        .iter()
        .filter(|j| {
            matches!(
                j.get("status").and_then(Value::as_str),
                Some("queued" | "running")
            )
        })
        .map(|j| {
            json!({
                "id": j.get("id").cloned().unwrap_or(Value::Null),
                "episode_id": j.get("episode_id").cloned().unwrap_or(Value::Null),
                "episode_title": j.get("episode_title").cloned().unwrap_or(Value::Null),
                "kind": j.get("kind").cloned().unwrap_or(Value::Null),
                "status": j.get("status").cloned().unwrap_or(Value::Null),
                "progress": j.get("progress").cloned().unwrap_or(json!(0)),
            })
        })
        .collect();
    let blocked: Vec<Value> = episodes
        .iter()
        .filter(|ep| {
            ep.get("blocked_reason")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
        .cloned()
        .collect();
    let yt_published_count = episodes
        .iter()
        .filter(|e| {
            e.get("youtube")
                .and_then(|y| y.get("youtube_video_id"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                || e.get("status").and_then(Value::as_str) == Some("published")
        })
        .count();
    let rendered_masters = episodes
        .iter()
        .filter(|e| {
            e.get("master_video_url")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
        .count();

    let policy = load_policy_or_default(&state.config_dir);
    let cadence = policy.get("daily_publish_schedule");
    let cadence_enabled = cadence
        .and_then(|c| c.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let publish_hour_vn = cadence
        .and_then(|c| c.get("publish_hour_vn"))
        .and_then(Value::as_i64)
        .unwrap_or(17);
    let cron = cadence
        .and_then(|c| c.get("production_cron_local"))
        .and_then(Value::as_str)
        .unwrap_or("0 9 * * *");

    let all_tpls = list_mode_b_templates(&state.templates_dir);
    let action_templates = all_tpls
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("action_"))
        })
        .count();
    let bgm_tracks = list_music_tracks(&state.music_dir).len();
    let projects_count = state.repository.list_projects()?.len();

    Ok(Json(json!({
        "generated_at": utc_now_py_iso(),
        "episodes": episodes,
        "queue": queue,
        "active_jobs": active_jobs,
        "blocked": blocked,
        "providers": state.provider_payload(),
        "counts": {
            "projects": projects_count,
            "episodes": episodes.len(),
            "published": yt_published_count,
            "rendered_masters": rendered_masters,
        },
        "studio_assets": {
            "templates_total": all_tpls.len(),
            "action_templates": action_templates,
            "bgm_tracks": bgm_tracks,
            "mode_b_gpu": resolve_gpu_enabled(None),
            "agent_roles": ROLE_ORDER.len(),
        },
        "credit": {
            "state": "ok",
            "detail": "Mode B (production_mode='code') dùng 0 Google Flow credit.",
        },
        "metrics_30d": {
            "state": if yt_published_count > 0 { "ok" } else { "empty" },
            "published_count": yt_published_count,
            "detail": format!("{yt_published_count} tập đã lên kênh YouTube · theo dõi tự động mốc 12h/24h/48h."),
        },
        "schedule": {
            "state": if cadence_enabled { "ok" } else { "empty" },
            "publish_hour_vn": publish_hour_vn,
            "production_cron_local": cron,
            "detail": format!("Tự động 1 tập/ngày · hẹn Public lúc {publish_hour_vn:02}:00 GMT+7."),
        },
    })))
}

// ── Safe Media Streaming (HTTP Range via tower-http ServeFile) ──────────────

async fn stream_episode_media(
    State(state): State<AppState>,
    Path((episode_id, rel_path)): Path<(String, String)>,
    req: Request,
) -> ApiResult<Response> {
    let base_dir = safe_episode_output_dir(&state.outputs_root, &episode_id)
        .map_err(|_| ApiError::forbidden("Invalid episode id"))?;
    let target = resolve_safe_child_file(
        &base_dir,
        &rel_path,
        "Invalid media path",
        "Media file not found",
    )?;
    serve_file_with_range(target, req).await
}

async fn stream_music_track(
    State(state): State<AppState>,
    Path(filename): Path<String>,
    req: Request,
) -> ApiResult<Response> {
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return Err(ApiError::forbidden("Invalid audio path"));
    }
    let target = resolve_safe_child_file(
        &state.music_dir,
        &filename,
        "Invalid audio path",
        "Music track not found",
    )?;
    serve_file_with_range(target, req).await
}

// ── Episode Review & Operator Feedback ──────────────────────────────────────

async fn episode_review(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let episode = state.episode_or_404(&episode_id)?;
    let project_id = episode
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut decisions = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for mut d in state
        .repository
        .list_decisions(Some(&episode_id), None, 50)?
    {
        if let Some(id) = d.get("id").and_then(Value::as_str) {
            seen_ids.insert(id.to_string());
        }
        if let Some(obj) = d.as_object_mut() {
            obj.insert("scope".to_string(), json!("episode"));
        }
        decisions.push(d);
    }
    if !project_id.is_empty() {
        for mut d in state
            .repository
            .list_decisions(None, Some(project_id), 50)?
        {
            let id = d.get("id").and_then(Value::as_str).unwrap_or("");
            if seen_ids.contains(id) {
                continue;
            }
            if let Some(obj) = d.as_object_mut() {
                obj.insert("scope".to_string(), json!("project"));
            }
            decisions.push(d);
        }
    }
    let verdict = state.repository.get_latest_qc_verdict(&episode_id)?;
    let latest_jobs: Vec<Value> = state
        .repository
        .list_jobs(&episode_id)?
        .into_iter()
        .take(50)
        .collect();
    let acting = state.repository.get_acting_direction(&episode_id)?;
    let acting_summary = acting.as_ref().map(|a| {
        let mut rig_counts: BTreeMap<String, usize> = BTreeMap::new();
        if let Some(scenes) = a.get("scenes").and_then(Value::as_array) {
            for sc in scenes {
                let rm = sc.get("rig_mode").and_then(Value::as_str).unwrap_or("none");
                *rig_counts.entry(rm.to_string()).or_insert(0) += 1;
            }
        }
        json!({
            "summary": a.get("summary").and_then(Value::as_str).unwrap_or(""),
            "scene_count": a.get("scene_count").cloned().unwrap_or(json!(0)),
            "rig_counts": rig_counts,
        })
    });
    let ep_tasks: Vec<Value> = state
        .repository
        .list_tasks_for_episode(&episode_id)?
        .into_iter()
        .map(|t| {
            json!({
                "id": t.get("id").cloned().unwrap_or(Value::Null),
                "role": t.get("role").cloned().unwrap_or(Value::Null),
                "kind": t.get("kind").cloned().unwrap_or(Value::Null),
                "status": t.get("status").cloned().unwrap_or(Value::Null),
                "updated_at": t.get("updated_at").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let task_count = ep_tasks.len();
    let activity: Vec<Value> = state
        .repository
        .list_activity(&episode_id)?
        .into_iter()
        .take(50)
        .collect();

    Ok(Json(json!({
        "generated_at": utc_now_py_iso(),
        "episode": episode,
        "media": state.episode_media_summary(&episode_id),
        "acting_direction": acting_summary,
        "packaging_review": state.repository.get_packaging_review(&episode_id)?,
        "checkpoints": state.repository.list_video_checkpoints(&episode_id)?,
        "agent_tasks": ep_tasks,
        "verdict": verdict.unwrap_or_else(|| json!({
            "state": "empty",
            "detail": "quality_reports has no row for this episode.",
        })),
        "decisions": decisions,
        "reviews": state.repository.list_reviews(&episode_id)?,
        "jobs": latest_jobs,
        "activity": activity,
        "feedback": {
            "endpoint": format!("/api/episodes/{episode_id}/review"),
            "method": "POST",
            "available": true,
        },
        "agent_replies": {
            "state": if task_count > 0 { "ok" } else { "empty" },
            "count": task_count,
        },
    })))
}

async fn submit_operator_feedback(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    Json(payload): Json<OperatorFeedbackInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let episode = state.episode_or_404(&episode_id)?;
    let note = payload.note.trim();
    if note.is_empty() {
        return Err(ApiError::unprocessable("Feedback note must not be empty"));
    }
    if note.chars().count() > 4000 {
        return Err(ApiError::unprocessable(
            "Feedback note must be at most 4000 characters",
        ));
    }
    let review = state.repository.create_review(
        &episode_id,
        "operator_feedback",
        "changes_requested",
        note,
    )?;
    let project_id = episode.get("project_id").and_then(Value::as_str);
    let task = state.repository.create_task(
        "orchestrator",
        "operator_feedback",
        &json!({ "note": note }),
        Some(&episode_id),
        project_id,
        None,
    )?;
    state.repository.add_activity(
        &episode_id,
        "operator",
        "Operator feedback recorded for orchestrator",
    )?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "review": review, "task": task })),
    ))
}

// ── Channel Bible ───────────────────────────────────────────────────────────

fn titleize_stem(stem: &str, prefix: &str) -> String {
    stem.strip_prefix(prefix)
        .unwrap_or(stem)
        .split('_')
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

async fn project_bible(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = state
        .repository
        .get_project(&project_id)?
        .ok_or_else(|| ApiError::not_found("Project not found"))?;
    let characters = state.repository.list_characters(Some(&project_id))?;

    let mut edges = Vec::new();
    for ch in &characters {
        let name = ch.get("name").and_then(Value::as_str).unwrap_or("");
        let rel_val = ch.get("relationships").cloned().or_else(|| {
            ch.get("relationships_json")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
        });
        if let Some(Value::Object(rel_map)) = rel_val {
            for (target, desc) in rel_map {
                let desc_s = match desc {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                edges.push(json!({
                    "source": name,
                    "target": target,
                    "relation": desc_s,
                }));
            }
        }
    }

    let mut locations = Vec::new();
    let mut props = Vec::new();
    let eps = state.repository.list_episodes(Some(&project_id))?;
    for ep in &eps {
        let ep_id = ep.get("id").and_then(Value::as_str).unwrap_or("");
        let ep_title = ep.get("title").and_then(Value::as_str).unwrap_or("");
        let assets_dir = state.outputs_root.join(ep_id).join("assets");
        if !assets_dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&assets_dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.is_file() {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(ToString::to_string)
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        for fname in names {
            if !fname.ends_with(".png") {
                continue;
            }
            let stem = fname.trim_end_matches(".png");
            if fname.starts_with("bg_") {
                locations.push(json!({
                    "name": titleize_stem(stem, "bg_"),
                    "file": fname,
                    "episode_id": ep_id,
                    "episode_title": ep_title,
                    "image_url": format!("/api/media/episode/{ep_id}/assets/{fname}"),
                }));
            } else if fname.starts_with("prop_")
                || fname.starts_with("door_")
                || fname == "victor_torch_arm.png"
            {
                props.push(json!({
                    "name": titleize_stem(stem, "prop_"),
                    "file": fname,
                    "episode_id": ep_id,
                    "episode_title": ep_title,
                    "image_url": format!("/api/media/episode/{ep_id}/assets/{fname}"),
                }));
            }
        }
    }

    let narrator_yaml_path = state
        .config_dir
        .join("prompt")
        .join("narrator_victor_kane.yaml");
    let narrator_cfg = std::fs::read_to_string(&narrator_yaml_path)
        .ok()
        .and_then(|raw| serde_yaml::from_str::<serde_yaml::Value>(&raw).ok())
        .map(|y| yaml_to_json(&y))
        .unwrap_or_else(|| json!({}));

    let acting_path = state
        .config_dir
        .join("prompt")
        .join("acting_direction.yaml");
    let rig_modes: Vec<String> = load_acting_policy(Some(&acting_path))
        .map(|p| p.rig_modes.keys().cloned().collect())
        .unwrap_or_default();
    let cm_cfg = load_policy_or_default(&state.config_dir);

    let loc_count = locations.len();
    let prop_count = props.len();
    locations.truncate(40);
    props.truncate(24);
    let current_digest = state
        .repository
        .get_character_digest(&project_id, None, "current")?;
    let superseded_count = state
        .repository
        .get_character_digest(&project_id, None, "superseded")?
        .len();

    Ok(Json(json!({
        "generated_at": utc_now_py_iso(),
        "project": project,
        "roster": state.repository.roster_summary(&project_id)?,
        "characters": characters,
        "relationships": edges,
        "digest": {
            "current": current_digest,
            "superseded_count": superseded_count,
        },
        "environments": {
            "state": if loc_count > 0 || prop_count > 0 { "ok" } else { "empty" },
            "locations": locations,
            "props": props,
            "detail": format!("{loc_count} góc nền & {prop_count} đạo cụ thực tế từ các tập đã dựng."),
        },
        "art_direction": {
            "state": "ok",
            "mode_a_flow": {
                "summary": "Mode A (muse2api / Meta Muse + Flow bridge): mặc định Multi-shot (4–30s Muse 2.0 / <= 10s Flow), tùy chọn One-shot + ảnh muse-image/2.0 + LLM muse-spark.",
                "video_model": state.media_settings.muse2api_video_model,
                "image_model": state.media_settings.muse2api_image_model,
                "resolution": state.media_settings.muse2api_video_size,
            },
            "mode_b_code": {
                "summary": "Mode B (HyperFrames GPU + 8-Agent): gothic noir graphic-novel cel-shaded, tối thiểu 18 nền/tập, khớp rig 2D phân tầng cho thực thể.",
                "rig_modes": rig_modes,
            },
            "thumbnail_style": cm_cfg.get("thumbnail_rules").cloned().unwrap_or_else(|| json!({})),
            "narrator_voice": {
                "preset": state.audio_settings.default_voice,
                "speed": state.audio_settings.speed,
                "perspective": narrator_cfg.get("perspective").and_then(Value::as_str).unwrap_or("first_person_victor_kane"),
                "stages": narrator_cfg.get("stages").cloned().unwrap_or_else(|| json!([])),
            },
        },
    })))
}

async fn update_project_bible(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Json(payload): Json<Map<String, Value>>,
) -> ApiResult<Json<Value>> {
    if state.repository.get_project(&project_id)?.is_none() {
        return Err(ApiError::not_found("Project not found"));
    }
    let mut updates = Map::new();
    if let Some(bible) = payload.get("brand_bible") {
        let s = match bible {
            Value::String(st) => st.clone(),
            other => other.to_string(),
        };
        updates.insert("brand_bible".to_string(), json!(s));
    }
    if let Some(desc) = payload.get("description") {
        let s = match desc {
            Value::String(st) => st.clone(),
            other => other.to_string(),
        };
        updates.insert("description".to_string(), json!(s));
    }
    if updates.is_empty() {
        return Err(ApiError::unprocessable(
            "Provide brand_bible or description",
        ));
    }
    let updated = state
        .repository
        .update_project(&project_id, &Value::Object(updates))?
        .ok_or_else(|| ApiError::not_found("Project not found"))?;
    Ok(Json(json!({
        "generated_at": utc_now_py_iso(),
        "project": updated,
    })))
}

// ── Library ─────────────────────────────────────────────────────────────────

async fn library(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let mut templates = Vec::new();
    for p in list_mode_b_templates(&state.templates_dir) {
        let Ok(html) = std::fs::read_to_string(&p) else {
            continue;
        };
        let ph = extract_template_placeholders(&html);
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        templates.push(json!({
            "template": name,
            "is_action": name.starts_with("action_"),
            "asset_placeholders": ph.assets,
            "variable_placeholders": ph.variables,
        }));
    }

    let music_tracks: Vec<Value> = list_music_tracks(&state.music_dir)
        .into_iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?.to_string();
            let size_kb = round1(p.metadata().ok()?.len() as f64 / 1024.0);
            Some(json!({
                "name": name,
                "size_kb": size_kb,
                "audio_url": format!("/api/media/music/{name}"),
            }))
        })
        .collect();

    let mut rendered_episodes = Vec::new();
    for ep in state.repository.list_episodes(None)? {
        let ep_id = ep.get("id").and_then(Value::as_str).unwrap_or("");
        let media = state.episode_media_summary(ep_id);
        let has_master = media.get("master_video_url").is_some_and(|v| !v.is_null());
        let has_thumb = media.get("thumbnail_url").is_some_and(|v| !v.is_null());
        let has_qc = media
            .get("qc_frames")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if has_master || has_thumb || has_qc {
            let mut obj = media.as_object().cloned().unwrap_or_default();
            obj.insert("id".to_string(), json!(ep_id));
            obj.insert(
                "title".to_string(),
                ep.get("title").cloned().unwrap_or(Value::Null),
            );
            obj.insert(
                "status".to_string(),
                ep.get("status").cloned().unwrap_or(Value::Null),
            );
            obj.insert(
                "updated_at".to_string(),
                ep.get("updated_at").cloned().unwrap_or(Value::Null),
            );
            rendered_episodes.push(Value::Object(obj));
        }
    }

    Ok(Json(json!({
        "state": "ok",
        "generated_at": utc_now_py_iso(),
        "templates": templates,
        "music_tracks": music_tracks,
        "rendered_episodes": rendered_episodes,
        "music_dir": state.music_dir.to_string_lossy().into_owned(),
    })))
}


// ── Production schedule settings & automation ───────────────────────────────

fn production_schedules_json(policy: &Value) -> Value {
    let mut obj = Map::new();
    for entry in production_schedules_from_policy(policy) {
        obj.insert(
            entry.mode,
            json!({ "enabled": entry.enabled, "cron_local": entry.cron_local }),
        );
    }
    Value::Object(obj)
}

/// Validate `production_schedules` / legacy `production_cron_local` from a settings payload and
/// return the full three-mode map to persist (omitted modes keep their current resolved value).
fn build_production_schedules_from_payload(
    policy: &Value,
    payload: &Map<String, Value>,
) -> ApiResult<Value> {
    let mut entries: BTreeMap<String, (bool, String)> = production_schedules_from_policy(policy)
        .into_iter()
        .map(|e| (e.mode, (e.enabled, e.cron_local)))
        .collect();
    let legacy_cron = payload
        .get("production_cron_local")
        .and_then(Value::as_str)
        .map(str::trim);
    if let Some(cron) = legacy_cron.filter(|c| !c.is_empty()) {
        parse_daily_cron(cron)
            .map_err(|e| ApiError::unprocessable(format!("production_cron_local: {e}")))?;
    }
    let mut explicit_flow_cron = false;
    if let Some(val) = payload.get("production_schedules") {
        let obj = val.as_object().ok_or_else(|| {
            ApiError::unprocessable("production_schedules must be an object keyed by mode")
        })?;
        for (mode, entry_val) in obj {
            if !PRODUCTION_MODE_LABELS.iter().any(|(k, _)| *k == mode) {
                return Err(ApiError::unprocessable(format!(
                    "Unknown production_schedules mode '{mode}'"
                )));
            }
            let entry_obj = entry_val.as_object().ok_or_else(|| {
                ApiError::unprocessable(format!("production_schedules.{mode} must be an object"))
            })?;
            let current = entries
                .get(mode)
                .cloned()
                .unwrap_or((false, "0 9 * * *".to_string()));
            let enabled = match entry_obj.get("enabled") {
                Some(Value::Bool(b)) => *b,
                Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
                Some(_) => {
                    return Err(ApiError::unprocessable(format!(
                        "production_schedules.{mode}.enabled must be boolean"
                    )))
                }
                None => current.0,
            };
            let cron = match entry_obj.get("cron_local") {
                Some(Value::String(s)) => s.trim().to_string(),
                Some(_) => {
                    return Err(ApiError::unprocessable(format!(
                        "production_schedules.{mode}.cron_local must be a string"
                    )))
                }
                None => current.1.clone(),
            };
            let cron = if cron.is_empty() {
                if enabled {
                    return Err(ApiError::unprocessable(format!(
                        "production_schedules.{mode}.cron_local is required when enabled"
                    )));
                }
                "0 9 * * *".to_string()
            } else {
                parse_daily_cron(&cron).map_err(|e| {
                    ApiError::unprocessable(format!("production_schedules.{mode}.cron_local: {e}"))
                })?;
                cron
            };
            if mode == "flow" && entry_obj.contains_key("cron_local") {
                explicit_flow_cron = true;
            }
            entries.insert(mode.clone(), (enabled, cron));
        }
    }
    if let Some(cron) = legacy_cron.filter(|c| !c.is_empty()) {
        if !explicit_flow_cron {
            if let Some(slot) = entries.get_mut("flow") {
                slot.1 = cron.to_string();
            }
        }
    }
    let mut out = Map::new();
    for (mode, (enabled, cron)) in entries {
        out.insert(mode, json!({ "enabled": enabled, "cron_local": cron }));
    }
    Ok(Value::Object(out))
}

const SCHEDULE_STEPS: [(&str, &str, &[&str]); 7] = [
    ("rewrite", "Viết lời", &["rewrite"]),
    ("storyboard", "Storyboard", &["storyboard"]),
    ("assets", "Ảnh", &["assets", "starting_frames", "image", "images"]),
    ("audio", "Audio", &["audio"]),
    ("video", "Video", &["video"]),
    ("assemble", "Dựng final", &["assemble"]),
    ("package", "Đóng gói", &["publish", "package"]),
];

fn episode_stage_progress(state: &AppState, episode_id: &str, status: &str) -> (Value, Vec<Value>) {
    let jobs = state
        .repository
        .list_jobs(episode_id)
        .unwrap_or_default();
    let terminal_done = matches!(
        status,
        "published" | "final_approved" | "ready_to_publish" | "completed" | "scheduled"
    );
    let mut stages: Vec<(&str, &str, &str)> = Vec::with_capacity(SCHEDULE_STEPS.len());
    for (step, label, kinds) in SCHEDULE_STEPS {
        let job = jobs.iter().find(|j| {
            kinds.contains(&j.get("kind").and_then(Value::as_str).unwrap_or(""))
        });
        let job_state = match job {
            Some(j) => match j.get("status").and_then(Value::as_str).unwrap_or("") {
                "succeeded" | "completed" | "done" | "ok" => "done",
                "running" | "queued" | "pending" | "in_progress" => "current",
                "failed" | "error" => "failed",
                _ => "pending",
            },
            None => {
                if terminal_done {
                    "done"
                } else {
                    "pending"
                }
            }
        };
        stages.push((step, label, job_state));
    }
    let has_current = stages.iter().any(|(_, _, st)| *st == "current");
    if !terminal_done && !has_current {
        if let Some((_, _, st)) = stages.iter_mut().find(|(_, _, st)| *st == "pending") {
            *st = "current";
        }
    }
    let completed = stages.iter().filter(|(_, _, st)| *st == "done").count() as u64;
    let total = stages.len() as u64;
    let current_step = stages
        .iter()
        .find(|(_, _, st)| *st != "done")
        .map(|(_, label, _)| (*label).to_string())
        .unwrap_or_else(|| "Đóng gói".to_string());
    let percent = round1((completed as f64 / total.max(1) as f64) * 100.0);
    let timeline: Vec<Value> = stages
        .into_iter()
        .map(|(step, label, st)| json!({ "step": step, "label": label, "state": st }))
        .collect();
    (
        json!({
            "completed_jobs": completed,
            "total_steps": total,
            "current_step": current_step,
            "percent": percent,
        }),
        timeline,
    )
}

fn schedule_run_gate(row: &Value) -> Value {
    let code = row
        .get("gate_code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if code.is_empty() {
        return Value::Null;
    }
    let status = row.get("status").and_then(Value::as_str).unwrap_or("");
    if matches!(status, "succeeded" | "running") {
        return Value::Null;
    }
    json!({
        "code": code,
        "detail": row.get("gate_detail").and_then(Value::as_str).unwrap_or(""),
        "retry_at": row.get("gate_retry_at").cloned().unwrap_or(Value::Null),
    })
}

fn build_automation_block(state: &AppState, policy: &Value) -> Value {
    let timezone = schedule_timezone_from_policy(policy);
    let schedules = production_schedules_from_policy(policy);
    let now = Utc::now();
    let projects = state.repository.list_projects().unwrap_or_default();
    let project_id = state.preferred_project_id(&projects, None);
    let snapshots = episode_snapshots(state);
    let mut modes = Vec::new();

    for (mode_key, label) in PRODUCTION_MODE_LABELS {
        let mode_owner = state.pipeline_owner_for_mode(mode_key);
        let entry = schedules.iter().find(|e| e.mode == mode_key);
        let enabled = entry.map(|e| e.enabled).unwrap_or(false);
        let cron = entry.map(|e| e.cron_local.clone()).unwrap_or_default();
        let runs = if project_id.is_empty() {
            Vec::new()
        } else {
            state
                .repository
                .list_schedule_runs(Some(&project_id), Some(mode_key), 30)
                .unwrap_or_default()
        };
        let active = runs
            .iter()
            .find(|r| r.get("status").and_then(Value::as_str) == Some("running"))
            .cloned();
        let last = runs.first().cloned();

        let (state_name, gate) = if !enabled {
            ("disabled", Value::Null)
        } else if let Some(active_row) = active.as_ref() {
            ("running", schedule_run_gate(active_row))
        } else if let Some(last_row) = last.as_ref() {
            let status = last_row.get("status").and_then(Value::as_str).unwrap_or("");
            let retry_future = last_row
                .get("gate_retry_at")
                .and_then(Value::as_str)
                .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .is_some_and(|dt| dt.with_timezone(&Utc) > now);
            let state_name = match status {
                "succeeded" => "succeeded",
                "failed" => {
                    if retry_future {
                        "cooling_down"
                    } else {
                        "failed"
                    }
                }
                "running" => "running",
                "waiting" => {
                    if retry_future {
                        "cooling_down"
                    } else {
                        "waiting"
                    }
                }
                _ => "waiting",
            };
            (state_name, schedule_run_gate(last_row))
        } else {
            ("waiting", Value::Null)
        };

        let next_run = if enabled && parse_daily_cron(&cron).is_ok() {
            next_run_at(&cron, &timezone, now)
                .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
        } else {
            None
        };

        let last_run = last.as_ref().map(|r| {
            let ep_id = r
                .get("episode_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let ep_title = ep_id.and_then(|id| {
                state
                    .repository
                    .get_episode(id)
                    .ok()
                    .flatten()
                    .and_then(|ep| ep.get("title").and_then(Value::as_str).map(str::to_string))
            });
            json!({
                "status": r.get("status").cloned().unwrap_or(Value::Null),
                "trigger": r.get("trigger").cloned().unwrap_or(Value::Null),
                "started_at": r.get("started_at").cloned().unwrap_or(Value::Null),
                "finished_at": r.get("finished_at").cloned().unwrap_or(Value::Null),
                "episode_id": ep_id,
                "episode_title": ep_title,
                "error": r.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()),
            })
        });

        let current_episode_obj = active
            .as_ref()
            .and_then(|r| r.get("episode_id").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .and_then(|id| state.repository.get_episode(id).ok().flatten())
            .or_else(|| active_in_flight_for_mode(&snapshots, mode_key, mode_owner.as_deref()));
        let current_episode = current_episode_obj.as_ref().map(|ep| {
            let id = ep.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let title = ep.get("title").and_then(Value::as_str).unwrap_or("").to_string();
            let status = ep.get("status").and_then(Value::as_str).unwrap_or("").to_string();
            let status_label = studio_core::domain::status_label(&status).unwrap_or_else(|_| status.clone());
            let blocked = episode_blocked_reason(ep);
            let (progress, timeline) = episode_stage_progress(state, &id, &status);
            json!({
                "id": id,
                "title": title,
                "status": status,
                "status_label": status_label,
                "blocked_reason": if blocked.is_empty() { Value::Null } else { json!(blocked) },
                "progress": progress,
                "stage_timeline": timeline,
            })
        });

        let stalled_episodes: Vec<Value> = stalled_episodes_for_mode(&snapshots, mode_key, mode_owner.as_deref())
            .into_iter()
            .map(|ep| {
                json!({
                    "id": ep.get("id").and_then(Value::as_str).unwrap_or(""),
                    "title": ep.get("title").and_then(Value::as_str).unwrap_or(""),
                    "status": ep.get("status").and_then(Value::as_str).unwrap_or(""),
                    "updated_at": ep.get("updated_at").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();

        modes.push(json!({
            "mode": mode_key,
            "label": label,
            "enabled": enabled,
            "cron_local": cron,
            "timezone": timezone,
            "next_run_at": next_run,
            "state": state_name,
            "gate": gate,
            "last_run": last_run,
            "active_run": active.clone().unwrap_or(Value::Null),
            "current_episode": current_episode,
            "stalled_episodes": stalled_episodes,
        }));
    }

    let recovery = state
        .recovery_state
        .try_read()
        .ok()
        .map(|rs| {
            json!({
                "enabled": rs.enabled,
                "interval_seconds": rs.interval_seconds,
                "last_scan_at": rs.last_scan_at,
                "last_action": rs.last_action,
                "last_error": if rs.last_error.is_empty() { Value::Null } else { json!(rs.last_error) },
            })
        })
        .unwrap_or(Value::Null);

    json!({ "modes": modes, "recovery": recovery })
}

async fn run_schedule_now(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let payload = parse_optional_json_object(&body)?;
    let mode = payload
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mode.is_empty() {
        return Err(ApiError::unprocessable(
            "mode is required (flow|code|gemini)",
        ));
    }
    let Some((_, label)) = PRODUCTION_MODE_LABELS.iter().find(|(k, _)| *k == mode) else {
        return Err(ApiError::unprocessable(format!(
            "mode must be one of flow, code, gemini (got '{mode}')"
        )));
    };
    let policy = load_policy_or_default(&state.config_dir);
    let timezone = schedule_timezone_from_policy(&policy);
    let cron_local = production_schedules_from_policy(&policy)
        .into_iter()
        .find(|e| e.mode == mode)
        .map(|e| e.cron_local)
        .unwrap_or_default();
    let project_id = state.default_project_id()?;
    let now = Utc::now();
    let today = local_date(now, &timezone);
    let run = state
        .repository
        .create_manual_schedule_run(&project_id, &mode, &today)?;
    let config = SchedulerConfig::from_env();
    let outcome = attempt_schedule_run(&state, &project_id, &mode, &run, &cron_local, now, &config).await;
    let status = outcome
        .run
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("waiting")
        .to_string();
    let gate_json = outcome.gate.as_ref().map(|g| g.to_json());
    let gate_code = outcome
        .gate
        .as_ref()
        .map(|g| g.code.clone())
        .unwrap_or_default();
    let detail = outcome
        .gate
        .as_ref()
        .map(|g| g.detail.clone())
        .unwrap_or_default();
    Ok(Json(json!({
        "ok": outcome.started,
        "started": outcome.started,
        "mode": mode,
        "label": label,
        "status": status,
        "gate": gate_json,
        "gate_code": gate_code,
        "detail": detail,
        "run": outcome.run,
    })))
}

// ── Schedule & YouTube ──────────────────────────────────────────────────────

async fn schedule(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let policy = load_policy_or_default(&state.config_dir);
    let cadence = policy
        .get("daily_publish_schedule")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let cadence_enabled = cadence
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let publish_hour_vn = cadence
        .get("publish_hour_vn")
        .and_then(Value::as_i64)
        .unwrap_or(17);
    let cron = cadence
        .get("production_cron_local")
        .and_then(Value::as_str)
        .unwrap_or("0 9 * * *")
        .to_string();
    let timezone = schedule_timezone_from_policy(&policy);
    let production_schedules = production_schedules_json(&policy);
    let mut cadence = cadence;
    if let Some(obj) = cadence.as_object_mut() {
        obj.entry("timezone".to_string()).or_insert_with(|| json!(timezone));
    }

    let tasks_snapshot = state.youtube_tasks.read().await.clone();
    let mut published = Vec::new();
    let mut queued = Vec::new();
    let mut ready = Vec::new();

    for ep in state.repository.list_episodes(None)? {
        let ep_id = ep.get("id").and_then(Value::as_str).unwrap_or("");
        let ep_title = ep.get("title").and_then(Value::as_str).unwrap_or("");
        let ep_status = ep.get("status").and_then(Value::as_str).unwrap_or("");
        let media = state.episode_media_summary(ep_id);
        let yt = media.get("youtube").and_then(Value::as_object);
        let pkg = media.get("youtube_package");
        let title = yt
            .and_then(|y| y.get("title"))
            .and_then(Value::as_str)
            .or_else(|| pkg.and_then(|p| p.get("title_a")).and_then(Value::as_str))
            .unwrap_or(ep_title);
        let publish_at = yt.and_then(|y| y.get("publish_at")).and_then(Value::as_str);
        let yt_video_id = yt
            .and_then(|y| y.get("youtube_video_id"))
            .and_then(Value::as_str);
        let item = json!({
            "id": ep_id,
            "title": title,
            "original_title": ep_title,
            "status": ep_status,
            "updated_at": ep.get("updated_at").cloned().unwrap_or(Value::Null),
            "youtube_video_id": yt.and_then(|y| y.get("youtube_video_id")).cloned().unwrap_or(Value::Null),
            "watch_url": yt.and_then(|y| y.get("watch_url")).cloned().unwrap_or(Value::Null),
            "studio_url": yt.and_then(|y| y.get("studio_url")).cloned().unwrap_or(Value::Null),
            "privacy": yt.and_then(|y| y.get("privacy")).cloned().unwrap_or(Value::Null),
            "publish_at": yt.and_then(|y| y.get("publish_at")).cloned().unwrap_or(Value::Null),
            "thumbnail_url": media.get("thumbnail_url").cloned().unwrap_or(Value::Null),
            "backup_thumbnail_url": media.get("backup_thumbnail_url").cloned().unwrap_or(Value::Null),
            "master_video_url": media.get("master_video_url").cloned().unwrap_or(Value::Null),
            "subtitles_url": media.get("subtitles_url").cloned().unwrap_or(Value::Null),
            "duration_seconds": media.get("duration_seconds").cloned().unwrap_or(Value::Null),
            "size_mb": media.get("size_mb").cloned().unwrap_or(Value::Null),
            "youtube_package": pkg.cloned().unwrap_or(Value::Null),
            "active_task": tasks_snapshot.get(ep_id).cloned().unwrap_or(Value::Null),
        });
        if publish_at.is_some_and(|s| !s.is_empty()) {
            queued.push(item);
        } else if yt_video_id.is_some_and(|s| !s.is_empty()) || ep_status == "published" {
            published.push(item);
        } else if media
            .get("master_video_url")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            ready.push(item);
        }
    }
    queued.sort_by(|a, b| {
        let sa = a.get("publish_at").and_then(Value::as_str).unwrap_or("");
        let sb = b.get("publish_at").and_then(Value::as_str).unwrap_or("");
        sa.cmp(sb)
    });

    let seo_meta = read_json_file(&state.evidence_path)
        .map(|ev| summarize_seo_evidence_meta(&ev))
        .unwrap_or_else(|| {
            json!({
                "available": false,
                "generated_at": Value::Null,
                "videos_analyzed": 0,
                "top_tags_count": 0,
            })
        });

    Ok(Json(json!({
        "generated_at": utc_now_py_iso(),
        "cadence": cadence,
        "seo_evidence": seo_meta,
        "ready": {
            "state": if ready.is_empty() { "empty" } else { "ok" },
            "items": ready,
            "detail": "Các tập đã dựng xong master video, sẵn sàng tạo gói SEO + Thumbnail A/B và lên lịch đăng YouTube.",
        },
        "due": {
            "state": if queued.is_empty() { "empty" } else { "ok" },
            "items": queued,
            "detail": "Tập đã upload lên YouTube và đang chờ đến giờ tự động Public (17:00 VN).",
        },
        "published": {
            "state": if published.is_empty() { "empty" } else { "ok" },
            "items": published,
            "detail": "Các tập đã đẩy lên kênh Mr. Kane's Horror Stories.",
        },
        "planned": {
            "state": if cadence_enabled { "ok" } else { "empty" },
            "cadence": cadence,
            "production_schedules": production_schedules,
            "detail": format!(
                "Lịch sản xuất theo Mode (cron Mode A cũ: {cron}); hẹn Public lúc {publish_hour_vn:02}:00 GMT+7."
            ),
        },
        "automation": build_automation_block(&state, &policy),
    })))
}

async fn refresh_seo_evidence(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let env_map = load_env(&state.env_path);
    let token = refresh_access_token(&env_map, None)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("Không thu thập được bằng chứng SEO: {e}")))?;
    let evidence = harvest_youtube_seo_evidence(
        &token,
        &state.evidence_path,
        &DEFAULT_COMPETITOR_HANDLES,
        &DEFAULT_AUTOCOMPLETE_SEEDS,
        None,
        None,
    )
    .await
    .map_err(|e| ApiError::bad_gateway(format!("Không thu thập được bằng chứng SEO: {e}")))?;
    let top_tags_count = evidence
        .get("top_tags")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    Ok(Json(json!({
        "status": "ok",
        "generated_at": evidence.get("generated_at").cloned().unwrap_or(Value::Null),
        "videos_analyzed": evidence.get("videos_analyzed").cloned().unwrap_or(json!(0)),
        "top_tags_count": top_tags_count,
    })))
}

// ── YouTube OAuth2 Re-Auth (Loopback http://localhost:8080/) ────────────────

#[derive(Debug, Default, Deserialize)]
struct OAuthCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn oauth_html_page(ok: bool, heading: &str, body_text: &str) -> axum::response::Response {
    let accent = if ok { "#4fb57e" } else { "#df6b63" };
    let script = if ok {
        "<script>setTimeout(function(){window.close();},2500);</script>"
    } else {
        ""
    };
    let html = format!(
        "<!doctype html><html lang=\"vi\"><head><meta charset=\"utf-8\">\
         <title>{h}</title>\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;\
         background:#0d0e11;color:#f1f3f7;font-family:system-ui,-apple-system,sans-serif;}}\
         .card{{max-width:480px;padding:28px 32px;border-radius:12px;background:#14161b;\
         border:1px solid #282d3a;box-shadow:0 18px 48px rgba(0,0,0,.45);}}\
         h1{{margin:0 0 12px;font-size:20px;color:{accent};}}\
         p{{margin:0;line-height:1.6;color:#cbd5e1;font-size:14px;}}</style>\
         </head><body><div class=\"card\"><h1>{h}</h1><p>{b}</p></div>{script}</body></html>",
        h = escape_html(heading),
        b = escape_html(body_text),
    );
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    axum::response::Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Body::from(html))
        .unwrap_or_else(|_| {
            axum::response::Response::new(Body::from("YouTube OAuth callback completed"))
        })
}

fn format_youtube_oauth_error(err: &studio_providers::ProviderError) -> String {
    let scrubbed = crate::error::scrub_secret_text(&err.to_string());
    if scrubbed.to_ascii_lowercase().contains("invalid_grant") {
        "Refresh token đã hết hạn hoặc bị thu hồi (invalid_grant) — bấm Re-auth YouTube OAuth để cấp lại.".to_string()
    } else {
        scrubbed
    }
}

async fn build_youtube_oauth_status_payload(state: &AppState) -> Value {
    let env_map = load_env(&state.env_path);
    let has = |k: &str| env_map.get(k).is_some_and(|v| !v.trim().is_empty());
    let has_client_id = has("NIGHTMARE_YOUTUBE_CLIENT_ID");
    let has_client_secret = has("NIGHTMARE_YOUTUBE_CLIENT_SECRET");
    let has_refresh_token = has("NIGHTMARE_YOUTUBE_REFRESH_TOKEN");
    let env_channel_id = env_map
        .get("NIGHTMARE_YOUTUBE_CHANNEL_ID")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut sess = state.youtube_oauth.write().await;
    if sess.session_status == "pending" {
        if let Some(exp) = sess
            .expires_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        {
            if exp.with_timezone(&chrono::Utc) <= chrono::Utc::now() {
                sess.session_status = "error".to_string();
                sess.auth_url = None;
                sess.error =
                    "Phiên xác thực đã hết hạn (5 phút). Bấm Re-auth YouTube OAuth để thử lại."
                        .to_string();
                sess.updated_at = Some(utc_now_py_iso());
            }
        }
    }

    let pending_url = if sess.session_status == "pending" {
        sess.auth_url.clone()
    } else {
        None
    };
    let channel_id = sess.channel_id.clone().or(env_channel_id);
    json!({
        "has_client_id": has_client_id,
        "has_client_secret": has_client_secret,
        "has_refresh_token": has_refresh_token,
        "configured": has_client_id && has_client_secret && has_refresh_token,
        "channel_id": channel_id,
        "channel_title": sess.channel_title,
        "session_status": sess.session_status,
        "auth_url": pending_url,
        "redirect_uri": sess.redirect_uri,
        "token_valid": sess.token_valid,
        "last_verified_at": sess.last_verified_at,
        "updated_at": sess.updated_at,
        "expires_at": sess.expires_at,
        "error": sess.error,
    })
}

async fn youtube_oauth_status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(build_youtube_oauth_status_payload(&state).await))
}

async fn youtube_oauth_verify(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let env_map = load_env(&state.env_path);
    let now = utc_now_py_iso();
    let result = verify_youtube_oauth(
        &env_map,
        state.youtube_token_url.as_deref(),
        state.youtube_api_base.as_deref(),
    )
    .await;
    {
        let mut sess = state.youtube_oauth.write().await;
        sess.last_verified_at = Some(now.clone());
        sess.updated_at = Some(now);
        match result {
            Ok(ch) => {
                sess.token_valid = Some(true);
                sess.channel_id = Some(ch.channel_id);
                sess.channel_title = Some(ch.channel_title);
                sess.error.clear();
            }
            Err(err) => {
                sess.token_valid = Some(false);
                sess.error = format_youtube_oauth_error(&err);
            }
        }
    }
    Ok(Json(build_youtube_oauth_status_payload(&state).await))
}

async fn handle_youtube_oauth_callback(
    Query(query): Query<OAuthCallbackQuery>,
    state: AppState,
    expected_csrf: String,
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    done_tx: std::sync::Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
) -> axum::response::Response {
    let finish = |tx_slot: std::sync::Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>| {
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            if let Some(tx) = tx_slot.lock().await.take() {
                let _ = tx.send(());
            }
        });
    };

    if let Some(err_code) = query.error.as_deref().filter(|s| !s.trim().is_empty()) {
        let desc = query.error_description.as_deref().unwrap_or(err_code);
        let msg = crate::error::scrub_secret_text(&format!("Google từ chối xác thực: {desc}"));
        let mut sess = state.youtube_oauth.write().await;
        sess.session_status = "error".to_string();
        sess.auth_url = None;
        sess.error = msg.clone();
        sess.updated_at = Some(utc_now_py_iso());
        drop(sess);
        finish(done_tx);
        return oauth_html_page(false, "Xác thực YouTube thất bại", &msg);
    }

    let got_state = query.state.as_deref().unwrap_or("");
    if got_state.is_empty() || got_state != expected_csrf {
        let msg = "CSRF state không khớp — đã từ chối callback.".to_string();
        let mut sess = state.youtube_oauth.write().await;
        sess.session_status = "error".to_string();
        sess.auth_url = None;
        sess.error = msg.clone();
        sess.updated_at = Some(utc_now_py_iso());
        drop(sess);
        finish(done_tx);
        return oauth_html_page(false, "Xác thực không hợp lệ", &msg);
    }

    let code = query.code.as_deref().unwrap_or("").trim();
    if code.is_empty() {
        let msg = "Callback không chứa authorization code.".to_string();
        let mut sess = state.youtube_oauth.write().await;
        sess.session_status = "error".to_string();
        sess.auth_url = None;
        sess.error = msg.clone();
        sess.updated_at = Some(utc_now_py_iso());
        drop(sess);
        finish(done_tx);
        return oauth_html_page(false, "Thiếu mã xác thực", &msg);
    }

    let exchanged = match exchange_oauth_code(
        &client_id,
        &client_secret,
        code,
        &redirect_uri,
        state.youtube_token_url.as_deref(),
    )
    .await
    {
        Ok(tok) => tok,
        Err(err) => {
            let msg = format_youtube_oauth_error(&err);
            let mut sess = state.youtube_oauth.write().await;
            sess.session_status = "error".to_string();
            sess.auth_url = None;
            sess.error = msg.clone();
            sess.updated_at = Some(utc_now_py_iso());
            drop(sess);
            finish(done_tx);
            return oauth_html_page(false, "Đổi token thất bại", &msg);
        }
    };

    let Some(refresh_token) = exchanged
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        let msg = "Google không trả về refresh_token — hãy vào myaccount.google.com/permissions gỡ quyền ứng dụng rồi bấm Re-auth lại.".to_string();
        let mut sess = state.youtube_oauth.write().await;
        sess.session_status = "error".to_string();
        sess.auth_url = None;
        sess.error = msg.clone();
        sess.updated_at = Some(utc_now_py_iso());
        drop(sess);
        finish(done_tx);
        return oauth_html_page(false, "Thiếu Refresh Token", &msg);
    };

    let channel_res = fetch_authenticated_channel(
        &exchanged.access_token,
        state.youtube_api_base.as_deref(),
    )
    .await;
    let (channel_id, channel_title) = match channel_res {
        Ok(ch) => (Some(ch.channel_id), Some(ch.channel_title)),
        Err(_) => (
            load_env(&state.env_path)
                .get("NIGHTMARE_YOUTUBE_CHANNEL_ID")
                .cloned()
                .filter(|s| !s.is_empty()),
            None,
        ),
    };

    let mut updates = BTreeMap::new();
    updates.insert("NIGHTMARE_YOUTUBE_REFRESH_TOKEN".to_string(), refresh_token);
    if let Some(ref cid) = channel_id {
        updates.insert("NIGHTMARE_YOUTUBE_CHANNEL_ID".to_string(), cid.clone());
    }
    if let Err(err) = upsert_env_file(&state.env_path, &updates) {
        let msg = crate::error::scrub_secret_text(&format!("Không ghi được file .env: {err}"));
        let mut sess = state.youtube_oauth.write().await;
        sess.session_status = "error".to_string();
        sess.auth_url = None;
        sess.error = msg.clone();
        sess.updated_at = Some(utc_now_py_iso());
        drop(sess);
        finish(done_tx);
        return oauth_html_page(false, "Lỗi lưu cấu hình .env", &msg);
    }

    let now = utc_now_py_iso();
    let display_channel = channel_title
        .as_deref()
        .or(channel_id.as_deref())
        .unwrap_or("YouTube")
        .to_string();
    {
        let mut sess = state.youtube_oauth.write().await;
        sess.session_status = "completed".to_string();
        sess.auth_url = None;
        sess.channel_id = channel_id;
        sess.channel_title = channel_title.clone();
        sess.token_valid = Some(true);
        sess.last_verified_at = Some(now.clone());
        sess.updated_at = Some(now);
        sess.expires_at = None;
        sess.error.clear();
    }
    state.watchdog_state.write().await.last_error.clear();
    finish(done_tx);
    oauth_html_page(
        true,
        "Đã kết nối YouTube thành công!",
        &format!(
            "Kênh: {display_channel}. NIGHTMARE_YOUTUBE_REFRESH_TOKEN đã được tự động lưu vào .env. Bạn có thể đóng tab này."
        ),
    )
}

async fn youtube_oauth_start(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let env_map = load_env(&state.env_path);
    let client_id = env_map
        .get("NIGHTMARE_YOUTUBE_CLIENT_ID")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::unprocessable(
                "Thiếu NIGHTMARE_YOUTUBE_CLIENT_ID hoặc NIGHTMARE_YOUTUBE_CLIENT_SECRET trong .env",
            )
        })?;
    let client_secret = env_map
        .get("NIGHTMARE_YOUTUBE_CLIENT_SECRET")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::unprocessable(
                "Thiếu NIGHTMARE_YOUTUBE_CLIENT_ID hoặc NIGHTMARE_YOUTUBE_CLIENT_SECRET trong .env",
            )
        })?;

    if let Some(prev_cancel) = state.youtube_oauth_cancel.lock().await.take() {
        let _ = prev_cancel.send(());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let port = state.youtube_oauth_callback_port;
    let listener = tokio::net::TcpListener::bind((DEFAULT_OAUTH_REDIRECT_HOST, port))
        .await
        .map_err(|_| {
            ApiError::conflict(format!(
                "Cổng {port} đang được tiến trình khác sử dụng — đóng tiến trình đó rồi bấm Re-auth lại."
            ))
        })?;
    let actual_port = listener
        .local_addr()
        .map_err(|e| ApiError::internal(format!("Failed to read OAuth listener addr: {e}")))?
        .port();
    let redirect_uri = format!("http://localhost:{actual_port}/");
    let csrf_state = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let auth_url = build_youtube_oauth_url(&client_id, &redirect_uri, &csrf_state)
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;

    let now = chrono::Utc::now();
    let expires_at = (now + chrono::Duration::seconds(300)).to_rfc3339();
    {
        let mut sess = state.youtube_oauth.write().await;
        sess.session_status = "pending".to_string();
        sess.auth_url = Some(auth_url);
        sess.redirect_uri = redirect_uri.clone();
        sess.expires_at = Some(expires_at);
        sess.updated_at = Some(now.to_rfc3339());
        sess.error.clear();
    }

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    *state.youtube_oauth_cancel.lock().await = Some(cancel_tx);
    let done_slot = std::sync::Arc::new(tokio::sync::Mutex::new(Some(done_tx)));

    let cb_state = state.clone();
    let cb_router = Router::new()
        .route(
            "/favicon.ico",
            get(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/",
            get({
                let cb_state = cb_state.clone();
                let expected_csrf = csrf_state.clone();
                let cid = client_id.clone();
                let csec = client_secret.clone();
                let ruri = redirect_uri.clone();
                let done_slot = done_slot.clone();
                move |q: Query<OAuthCallbackQuery>| {
                    handle_youtube_oauth_callback(
                        q,
                        cb_state.clone(),
                        expected_csrf.clone(),
                        cid.clone(),
                        csec.clone(),
                        ruri.clone(),
                        done_slot.clone(),
                    )
                }
            }),
        );

    let timeout_state = state.clone();
    let timeout_csrf = csrf_state;
    tokio::spawn(async move {
        let shutdown = async move {
            tokio::select! {
                _ = cancel_rx => {}
                _ = done_rx => {}
                _ = tokio::time::sleep(std::time::Duration::from_secs(300)) => {
                    let mut sess = timeout_state.youtube_oauth.write().await;
                    if sess.session_status == "pending"
                        && sess.auth_url.as_deref().is_some_and(|u| u.contains(&timeout_csrf))
                    {
                        sess.session_status = "error".to_string();
                        sess.auth_url = None;
                        sess.error = "Phiên xác thực đã hết hạn (5 phút). Bấm Re-auth YouTube OAuth để thử lại.".to_string();
                        sess.updated_at = Some(utc_now_py_iso());
                    }
                }
            }
        };
        let _ = axum::serve(listener, cb_router)
            .with_graceful_shutdown(shutdown)
            .await;
    });

    Ok(Json(build_youtube_oauth_status_payload(&state).await))
}

async fn prepare_youtube_package(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let episode = state.episode_or_404(&episode_id)?;
    let opts = parse_optional_json_object(&body)?;
    let out_dir = safe_episode_output_dir(&state.outputs_root, &episode_id)
        .map_err(|_| ApiError::bad_request("Invalid episode id"))?;
    let schedule_hour = opts
        .get("schedule_vn_hour")
        .and_then(Value::as_u64)
        .unwrap_or(17) as u32;
    let refresh_seo = opts
        .get("refresh_seo")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let overwrite_thumbnails = opts
        .get("overwrite_thumbnails")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let combined = studio_providers::capabilities::StudioCapabilities::from_environment(Some(
        &state.config_dir,
    ))
    .resolve_combined_bridge()
    .ok();
    let bridge_ref: Option<&dyn studio_providers::contracts::StructuredLlmBridge> = combined
        .as_deref()
        .map(|b| b as &dyn studio_providers::contracts::StructuredLlmBridge);
    let result = prepare_episode_youtube_package(
        &episode,
        &out_dir,
        Some(&state.repository),
        Some(&state.evidence_path),
        schedule_hour,
        refresh_seo,
        overwrite_thumbnails,
        bridge_ref,
        Some(&state.env_path),
    )
    .await
    .map_err(|e| ApiError::unprocessable(e.to_string()))?;

    let mut resp = result.as_object().cloned().unwrap_or_default();
    resp.insert("status".to_string(), json!("ok"));
    Ok(Json(Value::Object(resp)))
}

async fn publish_youtube_episode(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    state.episode_or_404(&episode_id)?;
    let out_dir = safe_episode_output_dir(&state.outputs_root, &episode_id)
        .map_err(|_| ApiError::bad_request("Invalid episode id"))?;
    if resolve_master_video_path(&out_dir).is_none() {
        return Err(ApiError::conflict(
            "Chưa có video master hoàn chỉnh để đăng YouTube",
        ));
    }
    let already_running = state
        .youtube_tasks
        .read()
        .await
        .get(&episode_id)
        .and_then(|t| t.get("state"))
        .and_then(Value::as_str)
        == Some("running");
    if already_running {
        return Err(ApiError::conflict("Tập này đang được upload lên YouTube"));
    }

    let opts = parse_optional_json_object(&body)?;
    let thumb_var = opts
        .get("thumbnail_variant")
        .and_then(Value::as_str)
        .unwrap_or("a")
        .to_ascii_lowercase();
    let title_var = opts
        .get("title_variant")
        .and_then(Value::as_str)
        .unwrap_or("a")
        .to_ascii_lowercase();
    let privacy = opts
        .get("privacy")
        .and_then(Value::as_str)
        .unwrap_or("private")
        .to_ascii_lowercase();
    if !matches!(privacy.as_str(), "private" | "unlisted" | "public") {
        return Err(ApiError::unprocessable(
            "privacy phải là private, unlisted hoặc public",
        ));
    }
    let publish_at = opts
        .get("publish_at")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let schedule_hour = if privacy == "private" {
        Some(
            opts.get("schedule_vn_hour")
                .and_then(Value::as_u64)
                .unwrap_or(17) as u32,
        )
    } else {
        None
    };

    let episode_snap = state.episode_or_404(&episode_id)?;
    let evidence_path = state.evidence_path.clone();
    let config_dir = state.config_dir.clone();
    let task = json!({
        "state": "running",
        "started_at": utc_now_py_iso(),
        "error": "",
    });
    state
        .youtube_tasks
        .write()
        .await
        .insert(episode_id.clone(), task.clone());

    let tasks_map = state.youtube_tasks.clone();
    let repo = state.repository.clone();
    let env_path = state.env_path.clone();
    let ep_id_bg = episode_id.clone();
    tokio::spawn(async move {
        if !out_dir.join("youtube_package.json").is_file()
            || !out_dir.join("thumbnail_a.jpg").is_file()
        {
            let combined = studio_providers::capabilities::StudioCapabilities::from_environment(
                Some(&config_dir),
            )
            .resolve_combined_bridge()
            .ok();
            let bridge_ref: Option<&dyn studio_providers::contracts::StructuredLlmBridge> =
                combined
                    .as_deref()
                    .map(|b| b as &dyn studio_providers::contracts::StructuredLlmBridge);
            if let Err(err) = prepare_episode_youtube_package(
                &episode_snap,
                &out_dir,
                Some(&repo),
                Some(&evidence_path),
                schedule_hour.unwrap_or(17),
                false,
                false,
                bridge_ref,
                Some(&env_path),
            )
            .await
            {
                tasks_map.write().await.insert(
                    ep_id_bg,
                    json!({
                        "state": "failed",
                        "finished_at": utc_now_py_iso(),
                        "error": crate::error::scrub_secret_text(&format!("Tự động tạo gói SEO/Thumbnail thất bại: {err}")),
                    }),
                );
                return;
            }
        }
        let outcome = publish_episode_to_youtube(
            &ep_id_bg,
            &out_dir,
            Some(&repo),
            &thumb_var,
            &title_var,
            &privacy,
            publish_at.as_deref(),
            schedule_hour,
            None,
            Some(&env_path),
            None,
            None,
        )
        .await;
        let next_state = match outcome {
            Ok(receipt) => json!({
                "state": "completed",
                "finished_at": utc_now_py_iso(),
                "youtube_video_id": receipt.get("youtube_video_id").cloned().unwrap_or(Value::Null),
                "studio_url": receipt.get("studio_url").cloned().unwrap_or(Value::Null),
                "publish_at": receipt.get("publish_at").cloned().unwrap_or(Value::Null),
            }),
            Err(err) => json!({
                "state": "failed",
                "finished_at": utc_now_py_iso(),
                "error": crate::error::scrub_secret_text(&err.to_string()),
            }),
        };
        tasks_map.write().await.insert(ep_id_bg, next_state);
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "status": "accepted",
            "episode_id": episode_id,
            "task": task,
        })),
    ))
}

// ── Analytics / Watchdog / Benchmarks / Learnings ───────────────────────────

async fn analytics(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let policy = load_policy_or_default(&state.config_dir);
    let metrics = state.repository.list_video_metrics(None, 200)?;
    let learnings = state.repository.list_channel_learnings(None, 30)?;
    let mut checkpoints = Vec::new();
    let mut packaging_reviews = Vec::new();
    let mut published_videos = Vec::new();

    for ep in state.repository.list_episodes(None)? {
        let ep_id = ep.get("id").and_then(Value::as_str).unwrap_or("");
        let ep_title = ep.get("title").and_then(Value::as_str).unwrap_or("");
        for mut cp in state.repository.list_video_checkpoints(ep_id)? {
            if let Some(obj) = cp.as_object_mut() {
                obj.insert("episode_title".to_string(), json!(ep_title));
            }
            checkpoints.push(cp);
        }
        if let Some(mut pr) = state.repository.get_packaging_review(ep_id)? {
            if let Some(obj) = pr.as_object_mut() {
                obj.insert("episode_title".to_string(), json!(ep_title));
            }
            packaging_reviews.push(pr);
        }
        let media = state.episode_media_summary(ep_id);
        if let Some(Value::Object(yt_map)) = media.get("youtube") {
            let mut merged = yt_map.clone();
            merged.insert("episode_id".to_string(), json!(ep_id));
            merged.insert("episode_title".to_string(), json!(ep_title));
            merged.insert(
                "thumbnail_url".to_string(),
                media.get("thumbnail_url").cloned().unwrap_or(Value::Null),
            );
            published_videos.push(Value::Object(merged));
        }
    }

    let projects = state.repository.list_projects()?;
    let pref_pid = state.preferred_project_id(&projects, None);
    let mut strategy_row = if !pref_pid.is_empty() {
        state.repository.get_strategy(&pref_pid)?
    } else {
        None
    };
    let mut retention_fb = extract_retention_feedback(strategy_row.as_ref());
    if retention_fb.is_none() {
        for p in &projects {
            let pid = p.get("id").and_then(Value::as_str).unwrap_or("");
            if pid.is_empty() {
                continue;
            }
            let cand = state.repository.get_strategy(pid)?;
            if let Some(fb) = extract_retention_feedback(cand.as_ref()) {
                strategy_row = cand;
                retention_fb = Some(fb);
                break;
            }
        }
    }

    let policy_benchmarks = policy
        .get("benchmark_channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut live_by_handle: HashMap<String, Value> = HashMap::new();
    let mut benchmarks_generated_at = Value::Null;
    if let Some(raw_b) = read_json_file(&state.benchmarks_path) {
        benchmarks_generated_at = raw_b.get("generated_at").cloned().unwrap_or(Value::Null);
        if let Some(channels) = raw_b.get("channels").and_then(Value::as_array) {
            for ch in channels {
                if let Some(handle) = ch.get("handle").and_then(Value::as_str) {
                    live_by_handle.insert(handle.trim().to_ascii_lowercase(), ch.clone());
                }
            }
        }
    }
    let merged_benchmarks: Vec<Value> = policy_benchmarks
        .iter()
        .map(|item| {
            let handle = item
                .get("handle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let focus = item
                .get("focus")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let live = live_by_handle.get(&handle.to_ascii_lowercase());
            json!({
                "handle": handle,
                "focus": focus,
                "channel_url": live.and_then(|l| l.get("channel_url")).and_then(Value::as_str).map(ToString::to_string).unwrap_or_else(|| format!("https://www.youtube.com/{handle}")),
                "title": live.and_then(|l| l.get("title")).and_then(Value::as_str).unwrap_or(handle),
                "subscribers": live.and_then(|l| l.get("subscribers")).and_then(Value::as_u64).unwrap_or(0),
                "total_views": live.and_then(|l| l.get("total_views")).and_then(Value::as_u64).unwrap_or(0),
                "video_count": live.and_then(|l| l.get("video_count")).and_then(Value::as_u64).unwrap_or(0),
                "top_videos": live.and_then(|l| l.get("top_videos")).cloned().unwrap_or_else(|| json!([])),
            })
        })
        .collect();

    let metrics_state =
        if !metrics.is_empty() || !checkpoints.is_empty() || !published_videos.is_empty() {
            "ok"
        } else {
            "empty"
        };
    let watchdog = state.watchdog_state.read().await.clone();
    let yt_status = state
        .provider_payload()
        .get("youtube")
        .cloned()
        .unwrap_or_else(|| json!({ "configured": false, "mode": "manual approval required" }));

    Ok(Json(json!({
        "generated_at": utc_now_py_iso(),
        "metrics": metrics,
        "metrics_state": metrics_state,
        "published_videos": published_videos,
        "checkpoints": checkpoints,
        "learnings": learnings,
        "packaging_reviews": packaging_reviews,
        "strategy": strategy_row,
        "strategy_loop_wired": true,
        "watchdog": watchdog,
        "benchmarks": merged_benchmarks,
        "benchmarks_generated_at": benchmarks_generated_at,
        "retention": {
            "state": if retention_fb.is_some() { "ok" } else { "monitoring" },
            "feedback": retention_fb,
            "detail": "Đã nối khép kín vào prompt kịch bản Mode C (D-127). YouTube Analytics trả biểu đồ audienceWatchRatio sau ~24h Public.",
        },
        "competitors": {
            "state": "ok",
            "channels": merged_benchmarks,
        },
        "decisions": state.repository.list_decisions(None, None, 50)?,
        "youtube": yt_status,
    })))
}

fn extract_retention_feedback(row: Option<&Value>) -> Option<Value> {
    let row = row?;
    let dict = row.get("strategy").filter(|v| v.is_object()).unwrap_or(row);
    let fb = dict.get("retention_feedback")?;
    if fb.is_null() {
        None
    } else {
        Some(fb.clone())
    }
}

async fn run_analytics_self_analysis(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let opts = parse_optional_json_object(&body)?;
    let pid = opts
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let ev_path = state
        .outputs_root
        .parent()
        .unwrap_or_else(|| std::path::Path::new("data"))
        .join("youtube_seo_evidence.json");
    let analysis = studio_providers::watchdog::run_self_analysis_and_persist(
        &state.repository,
        pid,
        &ev_path,
    )
    .map_err(|e| ApiError::internal(format!("Self-analysis failed: {e}")))?;
    Ok(Json(json!({ "ok": true, "analysis": analysis })))
}

async fn run_analytics_watchdog(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let opts = parse_optional_json_object(&body)?;
    let ep_id = opts
        .get("episode_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cp_hours = opts
        .get("checkpoint_hours")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .filter(|h| matches!(h, 12 | 24 | 48));
    let impressions = opts.get("impressions").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    });
    let ctr_pct = opts.get("ctr_pct").and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    });
    let include_scheduled = opts
        .get("include_scheduled")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let report = sync_all_video_checkpoints(
        &state.repository,
        &state.outputs_root,
        ep_id,
        cp_hours,
        impressions,
        ctr_pct,
        include_scheduled,
        None,
        Some(&state.env_path),
        None,
        None,
    )
    .await;

    match report {
        Ok(rep) => {
            let mut ws = state.watchdog_state.write().await;
            ws.last_scan_at = rep
                .get("scanned_at")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            ws.last_checked_count = rep
                .get("checked_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            ws.last_error.clear();
            let mut out = rep.as_object().cloned().unwrap_or_default();
            out.insert("status".to_string(), json!("ok"));
            Ok(Json(Value::Object(out)))
        }
        Err(err) => {
            let msg = crate::error::scrub_secret_text(&err.to_string());
            state.watchdog_state.write().await.last_error = msg.clone();
            Err(ApiError::bad_gateway(format!("Watchdog lỗi: {msg}")))
        }
    }
}

async fn refresh_benchmark_channels(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let env_map = load_env(&state.env_path);
    let token = refresh_access_token(&env_map, None)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("Không quét được đối thủ YouTube: {e}")))?;
    let policy = load_policy_or_default(&state.config_dir);
    let bench_slice: Option<Vec<Value>> = policy
        .get("benchmark_channels")
        .and_then(Value::as_array)
        .cloned();
    let data =
        fetch_live_benchmark_channels(bench_slice.as_deref(), &state.benchmarks_path, &token, None)
            .await
            .map_err(|e| ApiError::bad_gateway(format!("Không quét được đối thủ YouTube: {e}")))?;
    let mut out = data.as_object().cloned().unwrap_or_default();
    out.insert("status".to_string(), json!("ok"));
    Ok(Json(Value::Object(out)))
}

async fn create_channel_learning(
    State(state): State<AppState>,
    Json(payload): Json<Map<String, Value>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let lesson = payload
        .get("lesson")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if lesson.is_empty() {
        return Err(ApiError::unprocessable(
            "Nội dung bài học không được để trống",
        ));
    }
    let projects = state.repository.list_projects()?;
    let requested_pid = payload
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let project_id = state.preferred_project_id(&projects, requested_pid);
    if project_id.is_empty() {
        return Err(ApiError::not_found("Không tìm thấy project trong database"));
    }
    let category = payload
        .get("category")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("strategy");
    let ep_id = payload
        .get("episode_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let created = state.repository.add_channel_learning(
        &project_id,
        category,
        lesson,
        ep_id,
        Some(&json!({ "source": "studio_ui" })),
    )?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "status": "ok", "learning": created })),
    ))
}

// ── Settings & Kill Switch ──────────────────────────────────────────────────

fn read_flow_accounts_safe(data_root: &StdPath) -> Value {
    let fa_path = data_root.join("flow-accounts.json");
    if !fa_path.is_file() {
        return json!({ "state": "empty", "active_account": Value::Null, "accounts": [] });
    }
    let Ok(raw_text) = std::fs::read_to_string(&fa_path) else {
        return json!({ "state": "error", "detail": "Unable to read flow-accounts.json", "accounts": [] });
    };
    let text = raw_text.strip_prefix('\u{feff}').unwrap_or(&raw_text);
    let Ok(raw) = serde_json::from_str::<Value>(text) else {
        return json!({ "state": "error", "detail": "Invalid JSON in flow-accounts.json", "accounts": [] });
    };
    let mut accounts = Vec::new();
    if let Some(arr) = raw.get("accounts").and_then(Value::as_array) {
        for (idx, acc) in arr.iter().enumerate() {
            if let Some(obj) = acc.as_object() {
                let n = idx + 1;
                accounts.push(json!({
                    "index": obj.get("index").or_else(|| obj.get("id")).cloned().unwrap_or(json!(n)),
                    "label": obj.get("label").or_else(|| obj.get("name")).and_then(Value::as_str).map(ToString::to_string).unwrap_or_else(|| format!("Account {n}")),
                    "project_id": obj.get("project_id").and_then(Value::as_str).unwrap_or(""),
                    "status": obj.get("status").and_then(Value::as_str).unwrap_or("ready"),
                }));
            }
        }
    }
    let total = accounts.len();
    json!({
        "state": "ok",
        "active_account": raw.get("active_account").cloned().unwrap_or(Value::Null),
        "total": total,
        "accounts": accounts,
    })
}

fn is_flow_video_model(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("flow-") || lower.contains("omni") || lower.contains("veo")
}

fn effective_mode_a_media(state: &AppState, strat: &Map<String, Value>) -> CanvasCDPSettings {
    use studio_providers::models::{parse_model_list_value, strategy_media_settings};
    let base = &state.media_settings;
    let image_fallbacks = match strat.get("mode_a_image_fallback_models") {
        Some(v) => parse_model_list_value(v),
        None => base.muse2api_image_fallback_models.clone(),
    };
    let video_fallbacks = match strat.get("mode_a_video_fallback_models") {
        Some(v) => parse_model_list_value(v),
        None => base.muse2api_video_fallback_models.clone(),
    };
    let resolution = strat
        .get("mode_a_video_resolution")
        .and_then(Value::as_str)
        .unwrap_or(&base.muse2api_video_resolution);
    let duration = strat
        .get("mode_a_video_duration")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
        .map(|d| d as u32);
    strategy_media_settings(
        base,
        strat.get("mode_a_image_model").and_then(Value::as_str),
        image_fallbacks,
        strat.get("mode_a_video_model").and_then(Value::as_str),
        video_fallbacks,
        Some(resolution),
        duration,
    )
}

fn effective_mode_a_llm(state: &AppState, strat: &Map<String, Value>) -> ProviderSettings {
    use studio_providers::models::{normalize_model_list, parse_model_list_value};
    let mut ps = state.provider_settings.clone();
    if let Some(m) = strat
        .get("mode_a_llm_model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ps.llm_model = m.to_string();
    }
    if let Some(v) = strat.get("mode_a_llm_fallback_models") {
        ps.llm_fallback_models = normalize_model_list(Some(&ps.llm_model), parse_model_list_value(v));
        ps.llm_fallback_model.clear();
    }
    ps
}

fn editable_model_lists(
    strat: &Map<String, Value>,
    media: &CanvasCDPSettings,
    llm: &ProviderSettings,
) -> Value {
    use studio_providers::models::{normalize_model_list, parse_model_list_value};
    let llm_fallbacks = match strat.get("mode_a_llm_fallback_models") {
        Some(v) => normalize_model_list(Some(&llm.llm_model), parse_model_list_value(v)),
        None => {
            if !llm.llm_fallback_models.is_empty() {
                normalize_model_list(Some(&llm.llm_model), llm.llm_fallback_models.clone())
            } else if !llm.llm_fallback_model.trim().is_empty() {
                normalize_model_list(Some(&llm.llm_model), [llm.llm_fallback_model.clone()])
            } else {
                Vec::new()
            }
        }
    };
    let image_fallbacks = match strat.get("mode_a_image_fallback_models") {
        Some(v) => parse_model_list_value(v),
        None => media.muse2api_image_fallback_models.clone(),
    };
    let video_fallbacks = match strat.get("mode_a_video_fallback_models") {
        Some(v) => parse_model_list_value(v),
        None => media.muse2api_video_fallback_models.clone(),
    };
    json!({
        "mode_a_llm_model": llm.llm_model,
        "mode_a_llm_fallback_models": normalize_model_list(Some(&llm.llm_model), llm_fallbacks),
        "mode_a_image_fallback_models": normalize_model_list(Some(&media.muse2api_image_model), image_fallbacks),
        "mode_a_video_fallback_models": normalize_model_list(Some(&media.muse2api_video_model), video_fallbacks),
        "mode_a_video_resolution": media.muse2api_video_resolution,
    })
}

async fn providers_models_view(
    State(state): State<AppState>,
    Query(query): Query<SettingsQuery>,
) -> ApiResult<Json<Value>> {
    let projects = state.repository.list_projects()?;
    let active_pid = state.preferred_project_id(&projects, query.project_id.as_deref());
    let strategy = if !active_pid.is_empty() {
        state.repository.get_strategy(&active_pid)?
    } else {
        None
    };
    let strat = strategy_settings(strategy.as_ref());
    let media = effective_mode_a_media(&state, &strat);
    let llm = effective_mode_a_llm(&state, &strat);
    let needed = studio_providers::models::needed_video_credits(
        media.muse2api_video_duration,
        &media.muse2api_video_resolution,
    );
    let snapshot = studio_providers::models::models_snapshot_cached(&media, &llm, needed, false).await;
    Ok(Json(json!(snapshot)))
}

async fn refresh_providers_models_credits(
    State(state): State<AppState>,
    Query(query): Query<SettingsQuery>,
) -> ApiResult<Json<Value>> {
    let projects = state.repository.list_projects()?;
    let active_pid = state.preferred_project_id(&projects, query.project_id.as_deref());
    let strategy = if !active_pid.is_empty() {
        state.repository.get_strategy(&active_pid)?
    } else {
        None
    };
    let strat = strategy_settings(strategy.as_ref());
    let media = effective_mode_a_media(&state, &strat);
    let llm = effective_mode_a_llm(&state, &strat);
    let refresh_error = studio_providers::models::refresh_flow_credits(&media)
        .await
        .err();
    let needed = studio_providers::models::needed_video_credits(
        media.muse2api_video_duration,
        &media.muse2api_video_resolution,
    );
    let snapshot =
        studio_providers::models::models_snapshot_cached(&media, &llm, needed, true).await;
    let mut body = serde_json::to_value(&snapshot).unwrap_or_else(|_| json!({}));
    if let Some(err) = refresh_error {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("refresh_error".to_string(), json!(err));
        }
    }
    Ok(Json(body))
}

fn fallback_events(state: &AppState, project_id: &str) -> Vec<String> {
    let Ok(episodes) = state.repository.list_episodes(Some(project_id)) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for ep in episodes.iter().take(3) {
        let ep_id = ep.get("id").and_then(Value::as_str).unwrap_or("");
        if ep_id.is_empty() {
            continue;
        }
        let Ok(acts) = state.repository.list_activity(ep_id) else {
            continue;
        };
        for a in acts {
            let msg = a.get("message").and_then(Value::as_str).unwrap_or("");
            if msg.contains("fallback") || msg.contains("dự phòng") {
                out.push(msg.to_string());
                if out.len() >= 5 {
                    out.reverse();
                    return out;
                }
            }
        }
    }
    out.reverse();
    out
}

fn build_settings_payload(
    state: &AppState,
    requested_project_id: Option<&str>,
) -> ApiResult<Value> {
    let projects = state.repository.list_projects()?;
    let active_pid = state.preferred_project_id(&projects, requested_project_id);
    let strategy = if !active_pid.is_empty() {
        state.repository.get_strategy(&active_pid)?
    } else {
        None
    };
    let cm_policy = load_policy_or_default(&state.config_dir);
    let cadence = cm_policy.get("daily_publish_schedule");
    let thresh = cm_policy.get("diagnostic_thresholds");
    let production_schedules = production_schedules_json(&cm_policy);
    let schedule_timezone = schedule_timezone_from_policy(&cm_policy);
    let strat = strategy_settings(strategy.as_ref());
    let effective_media = effective_mode_a_media(state, &strat);
    let effective_llm = effective_mode_a_llm(state, &strat);
    let model_lists = editable_model_lists(&strat, &effective_media, &effective_llm);
    let fallback_events = if active_pid.is_empty() {
        Vec::new()
    } else {
        fallback_events(state, &active_pid)
    };

    let mut audio_status = json!({
        "mode": state.audio_settings.audio_mode,
        "voice": state.audio_settings.default_voice,
        "model": state.audio_settings.default_model,
        "language": state.audio_settings.language,
        "speed": state.audio_settings.speed,
        "num_step": state.audio_settings.num_step,
        "guidance_scale": state.audio_settings.guidance_scale,
        "configured": state.audio_settings.audio_mode == "voice_studio",
    });
    if state.audio_settings.audio_mode == "deterministic" {
        if let Some(obj) = audio_status.as_object_mut() {
            obj.insert(
                "warning".to_string(),
                json!(
                    "audio_mode=deterministic synthesises pink noise; AGENTS.md section 4.1 forbids shipping an episode built with it."
                ),
            );
        }
    }

    let eff_video_model = effective_media.muse2api_video_model.as_str();
    let eff_image_model = effective_media.muse2api_image_model.as_str();
    let is_flow_vid = is_flow_video_model(eff_video_model);
    let default_ms_max_s = if is_flow_vid { 10 } else { 24 };
    let default_ms_max_scenes = if is_flow_vid { 4 } else { 4 };
    let editable_config = json!({
        "project_id": active_pid,
        "default_production_mode": strat.get("default_production_mode").and_then(Value::as_str).unwrap_or("code"),
        "mode_b_gpu": strat.get("mode_b_gpu").and_then(Value::as_bool).unwrap_or_else(|| resolve_gpu_enabled(None)),
        "mode_a_video_model": eff_video_model,
        "mode_a_image_model": eff_image_model,
        "mode_a_llm_model": model_lists["mode_a_llm_model"],
        "mode_a_llm_fallback_models": model_lists["mode_a_llm_fallback_models"],
        "mode_a_image_fallback_models": model_lists["mode_a_image_fallback_models"],
        "mode_a_video_fallback_models": model_lists["mode_a_video_fallback_models"],
        "mode_a_video_resolution": model_lists["mode_a_video_resolution"],
        "mode_a_video_duration": strat.get("mode_a_video_duration").and_then(Value::as_i64).unwrap_or(state.media_settings.muse2api_video_duration as i64).clamp(if is_flow_vid { 3 } else { 4 }, 10),
        "mode_a_shot_mode": strat.get("mode_a_shot_mode").and_then(Value::as_str).unwrap_or("multishot"),
        "mode_a_multishot_max_seconds": strat.get("mode_a_multishot_max_seconds").and_then(Value::as_i64).unwrap_or(default_ms_max_s).clamp(if is_flow_vid { 3 } else { 8 }, if is_flow_vid { 10 } else { 30 }),
        "mode_a_multishot_max_scenes": strat.get("mode_a_multishot_max_scenes").and_then(Value::as_i64).unwrap_or(default_ms_max_scenes).clamp(2, if is_flow_vid { 4 } else { 6 }),
        "bgm_volume": strat.get("bgm_volume").and_then(Value::as_f64).unwrap_or(0.22),
        "daily_publish_enabled": cadence.and_then(|c| c.get("enabled")).and_then(Value::as_bool).unwrap_or(true),
        "publish_hour_vn": cadence.and_then(|c| c.get("publish_hour_vn")).and_then(Value::as_i64).unwrap_or(17),
        "production_cron_local": cadence.and_then(|c| c.get("production_cron_local")).and_then(Value::as_str).unwrap_or("0 9 * * *"),
        "production_schedules": production_schedules,
        "min_ctr_pct": thresh.and_then(|t| t.get("min_ctr_pct")).and_then(Value::as_f64).unwrap_or(4.0),
        "min_avg_view_pct": thresh.and_then(|t| t.get("min_avg_view_pct")).and_then(Value::as_f64).unwrap_or(35.0),
    });

    let mut providers = state
        .provider_payload()
        .as_object()
        .cloned()
        .unwrap_or_default();
    providers.insert("audio".to_string(), audio_status);

    let db_path_str = state
        .repository
        .database_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ":memory:".to_string());

    Ok(json!({
        "generated_at": utc_now_py_iso(),
        "providers": providers,
        "editable_config": editable_config,
        "production_schedules": production_schedules,
        "timezone": schedule_timezone,
        "fallback_events": fallback_events,
        "flow_accounts": read_flow_accounts_safe(&state.data_root()),
        "media_config": {
            "image_model": editable_config["mode_a_image_model"],
            "video_model": editable_config["mode_a_video_model"],
            "video_model_options": ["muse-video-2.0", "muse-video", "flow-video"],
            "image_model_options": ["muse-image", "muse-image-2.0", "flow-image"],
            "video_duration_seconds": editable_config["mode_a_video_duration"],
            "shot_mode": editable_config["mode_a_shot_mode"],
            "multishot_max_seconds": editable_config["mode_a_multishot_max_seconds"],
            "multishot_max_scenes": editable_config["mode_a_multishot_max_scenes"],
            "aspect_ratio": state.media_settings.flow_aspect_ratio,
            "resolution": effective_media.muse2api_video_resolution,
            "video_resolution": effective_media.muse2api_video_resolution,
            "video_input_mode": state.media_settings.flow_video_input_mode,
            "runner_backend": state.media_settings.flow_runner_backend,
            "timeout_seconds": state.media_settings.timeout_seconds,
        },
        "strategy": strategy.unwrap_or_else(|| json!({
            "state": "empty",
            "project_id": active_pid,
            "detail": "Chưa có dòng project_strategy; bấm Lưu cấu hình để khởi tạo.",
        })),
        "budget": {
            "state": "ok",
            "detail": "Mode A dùng muse2api (:18610): mặc định Multi-shot (Muse 2.0 tối đa 30s, Flow <= 10s), giữ One-shot làm tùy chọn. Mode B dùng 0 credit.",
        },
        "safety": {
            "state": "available",
            "kill_switch": state.repository.get_kill_switch()?,
            "detail": "Kill switch lưu trong studio.db — dừng toàn bộ worker ở ranh giới job kế tiếp.",
        },
        "system": {
            "database_path": db_path_str,
            "output_root": state.outputs_root.to_string_lossy().into_owned(),
            "log_files": "stdout của Rust studio-server",
        },
    }))
}

async fn settings_view(
    State(state): State<AppState>,
    Query(query): Query<SettingsQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(build_settings_payload(
        &state,
        query.project_id.as_deref(),
    )?))
}

async fn update_settings_config(
    State(state): State<AppState>,
    Json(payload): Json<Map<String, Value>>,
) -> ApiResult<Json<Value>> {
    let projects = state.repository.list_projects()?;
    let requested_pid = payload.get("project_id").and_then(Value::as_str);
    let project_id = state.preferred_project_id(&projects, requested_pid);
    if project_id.is_empty() {
        return Err(ApiError::not_found("No project found to store strategy"));
    }

    // 1. Validate strategy changes first before touching YAML on disk.
    let current_strat = state.repository.get_strategy(&project_id)?;
    let mut merged = strategy_settings(current_strat.as_ref());
    if let Some(mode_val) = payload
        .get("default_production_mode")
        .and_then(Value::as_str)
    {
        let mode = mode_val.trim().to_ascii_lowercase();
        if !PRODUCTION_MODE_LABELS.iter().any(|(k, _)| *k == mode) {
            let allowed = PRODUCTION_MODE_LABELS
                .iter()
                .map(|(k, label)| format!("'{k}' ({label})"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ApiError::unprocessable(format!(
                "default_production_mode must be one of {allowed}"
            )));
        }
        merged.insert("default_production_mode".to_string(), json!(mode));
    }
    if let Some(gpu) = payload.get("mode_b_gpu").and_then(Value::as_bool) {
        merged.insert("mode_b_gpu".to_string(), json!(gpu));
    }
    if let Some(vm) = payload.get("mode_a_video_model").and_then(Value::as_str) {
        merged.insert("mode_a_video_model".to_string(), json!(vm.trim()));
    }
    if let Some(im) = payload.get("mode_a_image_model").and_then(Value::as_str) {
        merged.insert("mode_a_image_model".to_string(), json!(im.trim()));
    }
    {
        use studio_providers::models::{
            normalize_model_list, normalize_video_resolution, parse_model_list_value,
        };
        let base = &state.media_settings;
        let eff_image = merged
            .get("mode_a_image_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&base.muse2api_image_model)
            .to_string();
        let eff_video = merged
            .get("mode_a_video_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&base.muse2api_video_model)
            .to_string();
        let eff_llm = payload
            .get("mode_a_llm_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                merged
                    .get("mode_a_llm_model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| state.provider_settings.llm_model.clone());

        if let Some(v) = payload.get("mode_a_llm_model") {
            let raw = v.as_str().map(str::trim).unwrap_or("");
            if raw.is_empty() {
                return Err(ApiError::unprocessable(
                    "mode_a_llm_model is required and must be a non-empty string",
                ));
            }
            merged.insert("mode_a_llm_model".to_string(), json!(raw));
        }
        for (key, primary) in [
            ("mode_a_llm_fallback_models", eff_llm.as_str()),
            ("mode_a_image_fallback_models", eff_image.as_str()),
            ("mode_a_video_fallback_models", eff_video.as_str()),
        ] {
            if let Some(v) = payload.get(key) {
                if !(v.is_null() || v.is_array() || v.is_string()) {
                    return Err(ApiError::unprocessable(format!(
                        "{key} must be an array of model ids or null"
                    )));
                }
                let normalized = normalize_model_list(Some(primary), parse_model_list_value(v));
                merged.insert(key.to_string(), json!(normalized));
            }
        }
        if let Some(v) = payload.get("mode_a_video_resolution") {
            let raw = v.as_str().unwrap_or("").trim();
            let resolution = normalize_video_resolution(raw)
                .map_err(|e| ApiError::unprocessable(e))?;
            merged.insert("mode_a_video_resolution".to_string(), json!(resolution));
        }
    }
    let effective_vm = merged
        .get("mode_a_video_model")
        .and_then(Value::as_str)
        .unwrap_or(&state.media_settings.muse2api_video_model)
        .to_string();
    let is_flow_vid = is_flow_video_model(&effective_vm);
    let min_one_shot = if is_flow_vid { 3 } else { 4 };
    let min_ms_s = if is_flow_vid { 3 } else { 8 };
    let max_ms_s = if is_flow_vid { 10 } else { 30 };
    let max_ms_scenes = if is_flow_vid { 4 } else { 6 };

    if let Some(dur_val) = payload.get("mode_a_video_duration") {
        let dur = dur_val
            .as_i64()
            .or_else(|| dur_val.as_str().and_then(|s| s.parse::<i64>().ok()))
            .ok_or_else(|| {
                ApiError::unprocessable(format!(
                    "mode_a_video_duration must be {min_one_shot}..=10s"
                ))
            })?;
        if !(min_one_shot..=10).contains(&dur) {
            return Err(ApiError::unprocessable(format!(
                "mode_a_video_duration must be {min_one_shot}..=10s"
            )));
        }
        merged.insert("mode_a_video_duration".to_string(), json!(dur));
    }
    if let Some(sm_val) = payload.get("mode_a_shot_mode").and_then(Value::as_str) {
        let sm = sm_val.trim().to_ascii_lowercase();
        if !matches!(sm.as_str(), "multishot" | "oneshot") {
            return Err(ApiError::unprocessable(
                "mode_a_shot_mode must be 'multishot' or 'oneshot'",
            ));
        }
        merged.insert("mode_a_shot_mode".to_string(), json!(sm));
    }
    if let Some(ms_val) = payload.get("mode_a_multishot_max_seconds") {
        let ms = ms_val
            .as_i64()
            .or_else(|| ms_val.as_str().and_then(|s| s.parse::<i64>().ok()))
            .ok_or_else(|| {
                ApiError::unprocessable(format!(
                    "mode_a_multishot_max_seconds must be {min_ms_s}..={max_ms_s}"
                ))
            })?;
        let clamped = if is_flow_vid {
            ms.clamp(min_ms_s, max_ms_s)
        } else if !(min_ms_s..=max_ms_s).contains(&ms) {
            return Err(ApiError::unprocessable(format!(
                "mode_a_multishot_max_seconds must be {min_ms_s}..={max_ms_s}"
            )));
        } else {
            ms
        };
        merged.insert("mode_a_multishot_max_seconds".to_string(), json!(clamped));
    }
    if let Some(cnt_val) = payload.get("mode_a_multishot_max_scenes") {
        let cnt = cnt_val
            .as_i64()
            .or_else(|| cnt_val.as_str().and_then(|s| s.parse::<i64>().ok()))
            .ok_or_else(|| {
                ApiError::unprocessable(format!(
                    "mode_a_multishot_max_scenes must be 2..={max_ms_scenes}"
                ))
            })?;
        let clamped = if is_flow_vid {
            cnt.clamp(2, max_ms_scenes)
        } else if !(2..=max_ms_scenes).contains(&cnt) {
            return Err(ApiError::unprocessable(format!(
                "mode_a_multishot_max_scenes must be 2..={max_ms_scenes}"
            )));
        } else {
            cnt
        };
        merged.insert("mode_a_multishot_max_scenes".to_string(), json!(clamped));
    }
    if let Some(vol_val) = payload.get("bgm_volume") {
        let vol = vol_val
            .as_f64()
            .or_else(|| vol_val.as_str().and_then(|s| s.parse::<f64>().ok()))
            .ok_or_else(|| ApiError::unprocessable("bgm_volume must be 0.05..0.80"))?;
        if !(0.05..=0.8).contains(&vol) {
            return Err(ApiError::unprocessable("bgm_volume must be 0.05..0.80"));
        }
        merged.insert("bgm_volume".to_string(), json!(round3(vol)));
    }

    // 2. Validate & update channel_manager.yaml under state.config_dir.
    let mut policy = load_policy_or_default(&state.config_dir);
    let production_schedules_value =
        build_production_schedules_from_payload(&policy, &payload)?;
    let policy_obj = policy
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("channel_manager policy must be an object"))?;
    let cadence = policy_obj
        .entry("daily_publish_schedule".to_string())
        .or_insert_with(|| json!({}));
    if !cadence.is_object() {
        *cadence = json!({});
    }
    if let Some(c_obj) = cadence.as_object_mut() {
        if let Some(enabled) = payload
            .get("daily_publish_enabled")
            .and_then(Value::as_bool)
        {
            c_obj.insert("enabled".to_string(), json!(enabled));
        }
        if let Some(hour_val) = payload.get("publish_hour_vn") {
            let hour = hour_val
                .as_i64()
                .or_else(|| hour_val.as_str().and_then(|s| s.parse::<i64>().ok()))
                .ok_or_else(|| ApiError::unprocessable("publish_hour_vn must be 0..23"))?;
            if !(0..=23).contains(&hour) {
                return Err(ApiError::unprocessable("publish_hour_vn must be 0..23"));
            }
            c_obj.insert("publish_hour_vn".to_string(), json!(hour));
            c_obj.insert(
                "publish_utc_hour".to_string(),
                json!((hour - 7).rem_euclid(24)),
            );
        }
        if let Some(cron) = payload.get("production_cron_local").and_then(Value::as_str) {
            let trimmed = cron.trim();
            let resolved = if trimmed.is_empty() {
                "0 9 * * *"
            } else {
                parse_daily_cron(trimmed)
                    .map_err(|e| ApiError::unprocessable(format!("production_cron_local: {e}")))?;
                trimmed
            };
            c_obj.insert(
                "production_cron_local".to_string(),
                json!(resolved),
            );
        }
    }
    policy_obj.insert(
        "production_schedules".to_string(),
        production_schedules_value,
    );
    let thresh = policy_obj
        .entry("diagnostic_thresholds".to_string())
        .or_insert_with(|| json!({}));
    if !thresh.is_object() {
        *thresh = json!({});
    }
    if let Some(t_obj) = thresh.as_object_mut() {
        if let Some(ctr) = payload.get("min_ctr_pct").and_then(Value::as_f64) {
            t_obj.insert("min_ctr_pct".to_string(), json!(ctr.clamp(0.5, 30.0)));
        }
        if let Some(avg) = payload.get("min_avg_view_pct").and_then(Value::as_f64) {
            t_obj.insert("min_avg_view_pct".to_string(), json!(avg.clamp(5.0, 95.0)));
        }
    }

    let policy_path = state.config_dir.join("prompt").join("channel_manager.yaml");
    if let Some(parent) = policy_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| ApiError::internal(format!("mkdir config prompt failed: {e}")))?;
    }
    let yaml_out = serde_yaml::to_string(&policy)
        .map_err(|e| ApiError::internal(format!("serialize channel_manager.yaml failed: {e}")))?;
    let staging =
        policy_path.with_extension(format!("yaml.{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&staging, yaml_out)
        .and_then(|_| std::fs::rename(&staging, &policy_path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&staging);
            ApiError::internal(format!("write channel_manager.yaml failed: {e}"))
        })?;

    // 3. Persist project_strategy in studio.db.
    let mut updated_keys: Vec<String> = payload.keys().cloned().collect();
    updated_keys.sort();
    state.repository.update_strategy(
        &project_id,
        &Value::Object(merged),
        "Operator updated studio configuration via /settings UI",
        &json!({ "source": "settings_ui", "updated_keys": updated_keys }),
        "orchestrator",
    )?;
    Ok(Json(build_settings_payload(&state, Some(&project_id))?))
}

async fn kill_switch_state(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let mut obj = state
        .repository
        .get_kill_switch()?
        .as_object()
        .cloned()
        .unwrap_or_default();
    obj.insert("generated_at".to_string(), json!(utc_now_py_iso()));
    Ok(Json(Value::Object(obj)))
}

async fn kill_switch(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Value>> {
    let opts = parse_optional_json_object(&body)?;
    let active = opts.get("active").and_then(Value::as_bool).unwrap_or(true);
    let reason = opts.get("reason").and_then(Value::as_str).unwrap_or("");
    let mut obj = state
        .repository
        .set_kill_switch(active, reason)?
        .as_object()
        .cloned()
        .unwrap_or_default();
    obj.insert("generated_at".to_string(), json!(utc_now_py_iso()));
    Ok(Json(Value::Object(obj)))
}

// ── Batches & Mode B Overview ───────────────────────────────────────────────

async fn list_batches(
    State(state): State<AppState>,
    Query(query): Query<BatchesQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let items = state
        .repository
        .list_episode_batches(query.project_id.as_deref(), limit)?;
    let total = items.len();
    Ok(Json(json!({ "batches": items, "total": total })))
}

async fn mode_b_overview(
    State(state): State<AppState>,
    Path(episode_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let ep = state.episode_or_404(&episode_id)?;
    let assets = state.repository.list_assets(&episode_id)?;
    let specs = state.repository.list_specs(&episode_id)?;
    let acting = state.repository.get_acting_direction(&episode_id)?;
    let cast = state.repository.get_episode_cast(&episode_id)?;
    let package = state.repository.get_episode_package(&episode_id)?;
    let qc = state.repository.get_latest_qc_verdict(&episode_id)?;
    let packaging = state.repository.get_packaging_review(&episode_id)?;
    let jobs = state.repository.list_jobs(&episode_id)?;
    let pending_tasks: Vec<Value> = state
        .repository
        .list_pending_tasks(None, 100)?
        .into_iter()
        .filter(|t| t.get("episode_id").and_then(Value::as_str) == Some(episode_id.as_str()))
        .collect();
    let scenes = ep
        .get("storyboard")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let clips_ready = scenes
        .iter()
        .filter(|s| {
            s.get("video_path")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.trim().is_empty())
        })
        .count();
    let specs_count = specs.len();
    let specs_sample: Vec<Value> = specs.into_iter().take(30).collect();

    Ok(Json(json!({
        "episode": {
            "id": ep.get("id").cloned().unwrap_or(Value::Null),
            "project_id": ep.get("project_id").cloned().unwrap_or(Value::Null),
            "title": ep.get("title").cloned().unwrap_or(Value::Null),
            "status": ep.get("status").cloned().unwrap_or(Value::Null),
            "production_mode": ep.get("production_mode").and_then(Value::as_str).unwrap_or("flow"),
            "blocked_reason": ep.get("blocked_reason").and_then(Value::as_str).unwrap_or(""),
            "has_beats": ep.get("script_draft").and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
            "has_script": ep.get("script_final").and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
            "scene_count": scenes.len(),
            "clips_ready": clips_ready,
            "output_path": ep.get("output_path").and_then(Value::as_str).unwrap_or(""),
        },
        "cast": cast,
        "acting": acting.unwrap_or_else(|| json!({ "scenes": [], "summary": "" })),
        "assets": assets,
        "specs_count": specs_count,
        "specs_sample": specs_sample,
        "package": package,
        "packaging_review": packaging,
        "qc_verdict": qc,
        "jobs": jobs,
        "pending_tasks": pending_tasks,
    })))
}
