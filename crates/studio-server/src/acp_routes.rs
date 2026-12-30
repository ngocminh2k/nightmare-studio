//! All 9 `/api/acp/*` routes wrapping [`studio_acp::AcpSessionManager`].
//!
//! Mirrors `app/acp/router.py` verbatim.

use crate::error::{ApiError, ApiResult};
use crate::sse::{acp_events_response, parse_last_event_id};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Debug, Deserialize)]
struct CreateSessionInput {
    project_id: Option<String>,
    episode_id: Option<String>,
    #[serde(default = "default_session_title")]
    title: String,
    #[serde(default)]
    model: String,
    #[serde(default = "default_approval_policy")]
    approval_policy: String,
}

fn default_session_title() -> String {
    "Orchestrator — Mode B v2".to_string()
}

fn default_approval_policy() -> String {
    "trusted_studio".to_string()
}

#[derive(Debug, Deserialize)]
struct PromptInput {
    text: String,
    #[serde(default = "default_true")]
    include_context: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct PermissionReplyInput {
    request_id: String,
    decision: String,
}

#[derive(Debug, Default, Deserialize)]
struct ListSessionsQuery {
    episode_id: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct SessionEventsQuery {
    after_seq: Option<i64>,
    max_events: Option<usize>,
}

fn attach_live_flag(item: &Value, live_ids: &HashSet<String>) -> Value {
    let mut obj = item.as_object().cloned().unwrap_or_default();
    let is_live = obj
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|id| live_ids.contains(id));
    obj.insert("live".to_string(), json!(is_live));
    Value::Object(obj)
}

pub fn acp_router() -> Router<AppState> {
    Router::new()
        .route("/api/acp/health", get(acp_health))
        .route("/api/acp/sessions", get(list_sessions).post(create_session))
        .route(
            "/api/acp/sessions/{session_id}",
            get(get_session).delete(close_session),
        )
        .route(
            "/api/acp/sessions/{session_id}/events",
            get(stream_session_events),
        )
        .route("/api/acp/sessions/{session_id}/prompt", post(send_prompt))
        .route(
            "/api/acp/sessions/{session_id}/permission",
            post(reply_permission),
        )
        .route("/api/acp/sessions/{session_id}/cancel", post(cancel_turn))
}

async fn acp_health(State(state): State<AppState>) -> Json<Value> {
    let health = state.acp_manager.health();
    Json(serde_json::to_value(health).unwrap_or_else(|_| json!({})))
}

async fn list_sessions(
    State(state): State<AppState>,
    Query(query): Query<ListSessionsQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(30).clamp(1, 200);
    let items = state.acp_manager.repository().list_acp_sessions(
        query.episode_id.as_deref(),
        query.status.as_deref(),
        limit,
    )?;
    let live_ids: HashSet<String> = state.acp_manager.live_session_ids().into_iter().collect();
    let sessions: Vec<Value> = items
        .iter()
        .map(|item| attach_live_flag(item, &live_ids))
        .collect();
    let total = sessions.len();
    Ok(Json(json!({ "sessions": sessions, "total": total })))
}

async fn create_session(
    State(state): State<AppState>,
    Json(payload): Json<CreateSessionInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let session = state
        .acp_manager
        .create_session(
            payload.project_id.as_deref(),
            payload.episode_id.as_deref(),
            &payload.title,
            &payload.model,
            &payload.approval_policy,
        )
        .await?;
    let mut obj = session.as_object().cloned().unwrap_or_default();
    obj.insert("live".to_string(), json!(true));
    Ok((StatusCode::CREATED, Json(json!({ "session": obj }))))
}

async fn get_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let Some(session) = state
        .acp_manager
        .repository()
        .get_acp_session(&session_id)?
    else {
        return Err(ApiError::not_found("ACP session not found"));
    };
    let live_ids: HashSet<String> = state.acp_manager.live_session_ids().into_iter().collect();
    let events = state
        .acp_manager
        .repository()
        .list_acp_events(&session_id, 0, 500)?;
    Ok(Json(json!({
        "session": attach_live_flag(&session, &live_ids),
        "events": events,
    })))
}

async fn stream_session_events(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<SessionEventsQuery>,
) -> ApiResult<impl IntoResponse> {
    if state
        .acp_manager
        .repository()
        .get_acp_session(&session_id)?
        .is_none()
    {
        return Err(ApiError::not_found("ACP session not found"));
    }
    let mut cursor = query.after_seq.unwrap_or(0).max(0);
    if let Some(last_id) = parse_last_event_id(&headers) {
        cursor = cursor.max(last_id);
    }
    let max_events = query.max_events.map(|m| m.clamp(1, 1000));
    acp_events_response(state, session_id, cursor, max_events).await
}

async fn send_prompt(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<PromptInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if payload.text.trim().is_empty() {
        return Err(ApiError::unprocessable("Prompt text must not be empty"));
    }
    let res = state
        .acp_manager
        .send_prompt(&session_id, &payload.text, payload.include_context)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(res)))
}

async fn reply_permission(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<PermissionReplyInput>,
) -> ApiResult<Json<Value>> {
    if payload.request_id.trim().is_empty() {
        return Err(ApiError::unprocessable("request_id must not be empty"));
    }
    if !matches!(
        payload.decision.as_str(),
        "allow_once" | "allow_session" | "deny"
    ) {
        return Err(ApiError::unprocessable(
            "decision must be allow_once, allow_session, or deny",
        ));
    }
    let res = state.acp_manager.respond_permission(
        &session_id,
        &payload.request_id,
        &payload.decision,
    )?;
    Ok(Json(res))
}

async fn cancel_turn(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let res = state.acp_manager.cancel_turn(&session_id).await?;
    Ok(Json(res))
}

async fn close_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let res = state.acp_manager.close_session(&session_id).await?;
    Ok(Json(res))
}
