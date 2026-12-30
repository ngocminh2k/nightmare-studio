//! Server-Sent Events (`sse_frame`, `GET /api/events`, and ACP session event stream).
//!
//! Matches `app/main.py::sse_frame` / `event_stream` and `app/acp/router.py::stream_session_events`.

use crate::error::ApiResult;
use crate::state::AppState;
use async_stream::stream;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, Response, StatusCode};
use axum::response::IntoResponse;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::{Duration, Instant};
use studio_core::domain::utc_now_py_iso;
use studio_db::StudioRepository;
use tokio::sync::broadcast::error::RecvError;

const JOB_STREAM_FIELDS: [&str; 12] = [
    "id",
    "episode_id",
    "kind",
    "status",
    "progress",
    "error",
    "created_at",
    "started_at",
    "finished_at",
    "claimed_by",
    "resource",
    "attempts",
];

/// Serialize one SSE frame (`id:`, `event:`, one `data:` line per payload line).
pub fn sse_frame(event: &str, data: &Value, event_id: Option<&str>) -> String {
    let mut lines = Vec::new();
    if let Some(id) = event_id {
        lines.push(format!("id: {id}"));
    }
    lines.push(format!("event: {event}"));
    let payload = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
    let mut wrote_data = false;
    for line in payload.lines() {
        lines.push(format!("data: {line}"));
        wrote_data = true;
    }
    if !wrote_data {
        lines.push("data: ".to_string());
    }
    format!("{}\n\n", lines.join("\n"))
}

/// Query parameters for `GET /api/events`.
#[derive(Debug, Default, Deserialize)]
pub struct EventsQuery {
    pub episode_id: Option<String>,
    pub replay: Option<usize>,
    pub limit: Option<usize>,
}

/// Extract a numeric `Last-Event-ID` cursor from request headers.
pub fn parse_last_event_id(headers: &HeaderMap) -> Option<i64> {
    headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        .and_then(|s| s.parse::<i64>().ok())
}

fn build_sse_response<S>(byte_stream: S) -> Response<Body>
where
    S: futures::Stream<Item = Result<String, Infallible>> + Send + 'static,
{
    let mut resp = Response::new(Body::from_stream(byte_stream));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        header::HeaderValue::from_static("no"),
    );
    headers.insert(
        header::CONNECTION,
        header::HeaderValue::from_static("keep-alive"),
    );
    resp
}

fn job_stream_snapshot(repo: &StudioRepository, episode_id: Option<&str>) -> Vec<Value> {
    let rows = repo
        .list_all_jobs(None, episode_id, 200)
        .unwrap_or_default();
    rows.into_iter()
        .map(|row| {
            let mut lean = BTreeMap::new();
            for field in JOB_STREAM_FIELDS {
                lean.insert(
                    field.to_string(),
                    row.get(field).cloned().unwrap_or(Value::Null),
                );
            }
            serde_json::to_value(lean).unwrap_or(Value::Null)
        })
        .collect()
}

fn snapshot_digest(jobs: &[Value]) -> String {
    serde_json::to_string(jobs).unwrap_or_default()
}

/// `GET /api/events` — real-time job status and `job_events` log SSE stream.
pub async fn api_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> ApiResult<impl IntoResponse> {
    let episode_id = query
        .episode_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let replay = query.replay.unwrap_or(25).min(500);
    let max_events = query.limit.map(|l| l.clamp(1, 1000));
    let since = parse_last_event_id(&headers).unwrap_or(0).max(0);
    let poll = Duration::from_secs_f64(state.sse_poll_seconds.max(0.05));
    let heartbeat = Duration::from_secs_f64(state.sse_heartbeat_seconds.max(0.05));
    let repo = state.repository.clone();

    let sse = stream! {
        let mut emitted: usize = 0;
        let mut cursor = since;
        let mut history = Vec::new();
        if cursor == 0 && replay > 0 {
            history = repo.recent_job_events(episode_id.as_deref(), replay).unwrap_or_default();
            cursor = history
                .iter()
                .filter_map(|row| row.get("seq").and_then(Value::as_i64))
                .max()
                .unwrap_or(0);
        }
        if cursor == 0 {
            cursor = repo.current_job_event_seq(episode_id.as_deref()).unwrap_or(0);
        }

        let hello = json!({
            "generated_at": utc_now_py_iso(),
            "poll_seconds": poll.as_secs_f64(),
            "heartbeat_seconds": heartbeat.as_secs_f64(),
            "episode_id": episode_id,
            "sources": ["job_events", "jobs"],
        });
        yield Ok::<String, Infallible>(sse_frame("hello", &hello, None));
        emitted += 1;
        if max_events.is_some_and(|cap| emitted >= cap) {
            return;
        }

        for row in history {
            let seq_str = row
                .get("seq")
                .and_then(Value::as_i64)
                .map(|s| s.to_string());
            yield Ok::<String, Infallible>(sse_frame("log", &row, seq_str.as_deref()));
            emitted += 1;
            if max_events.is_some_and(|cap| emitted >= cap) {
                return;
            }
        }

        let mut last_digest: Option<String> = None;
        let mut next_heartbeat = Instant::now() + heartbeat;

        loop {
            if max_events.is_some_and(|cap| emitted >= cap) {
                return;
            }
            let snapshot = job_stream_snapshot(&repo, episode_id.as_deref());
            let digest = snapshot_digest(&snapshot);
            if last_digest.as_deref() != Some(digest.as_str()) {
                last_digest = Some(digest);
                let payload = json!({
                    "generated_at": utc_now_py_iso(),
                    "jobs": snapshot,
                });
                let cursor_s = cursor.to_string();
                yield Ok::<String, Infallible>(sse_frame("jobs", &payload, Some(&cursor_s)));
                emitted += 1;
                if max_events.is_some_and(|cap| emitted >= cap) {
                    return;
                }
            }

            let new_rows = repo
                .read_job_events_after_seq(cursor, episode_id.as_deref(), 200)
                .unwrap_or_default();
            for row in new_rows {
                if let Some(seq) = row.get("seq").and_then(Value::as_i64) {
                    cursor = seq;
                }
                let cursor_s = cursor.to_string();
                yield Ok::<String, Infallible>(sse_frame("log", &row, Some(&cursor_s)));
                emitted += 1;
                if max_events.is_some_and(|cap| emitted >= cap) {
                    return;
                }
            }

            if Instant::now() >= next_heartbeat {
                next_heartbeat = Instant::now() + heartbeat;
                yield Ok::<String, Infallible>(": keep-alive\n\n".to_string());
                emitted += 1;
                if max_events.is_some_and(|cap| emitted >= cap) {
                    return;
                }
            }

            tokio::time::sleep(poll).await;
        }
    };

    Ok(build_sse_response(sse))
}

/// Build the SSE response for `GET /api/acp/sessions/{session_id}/events`.
pub async fn acp_events_response(
    state: AppState,
    session_id: String,
    after_seq: i64,
    max_events: Option<usize>,
) -> ApiResult<Response<Body>> {
    let (history, rx_opt) = state
        .acp_manager
        .subscribe_events(&session_id, after_seq)
        .await?;
    let heartbeat = Duration::from_secs_f64(state.sse_heartbeat_seconds.max(0.05));

    let sse = stream! {
        let mut emitted: usize = 0;
        let mut last_seq = after_seq;

        for ev in history {
            let seq = ev.get("seq").and_then(Value::as_i64).unwrap_or(0);
            if seq <= last_seq {
                continue;
            }
            last_seq = seq;
            let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("message");
            let seq_s = seq.to_string();
            yield Ok::<String, Infallible>(sse_frame(ev_type, &ev, Some(&seq_s)));
            emitted += 1;
            if ev_type == "session.closed" || max_events.is_some_and(|cap| emitted >= cap) {
                return;
            }
        }

        let Some(mut rx) = rx_opt else {
            return;
        };

        loop {
            if max_events.is_some_and(|cap| emitted >= cap) {
                return;
            }
            match tokio::time::timeout(heartbeat, rx.recv()).await {
                Ok(Ok(ev)) => {
                    let seq = ev.get("seq").and_then(Value::as_i64).unwrap_or(0);
                    if seq <= last_seq {
                        continue;
                    }
                    last_seq = seq;
                    let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("message");
                    let seq_s = seq.to_string();
                    yield Ok::<String, Infallible>(sse_frame(ev_type, &ev, Some(&seq_s)));
                    emitted += 1;
                    if ev_type == "session.closed" || max_events.is_some_and(|cap| emitted >= cap) {
                        return;
                    }
                }
                Ok(Err(RecvError::Lagged(_))) => {
                    // Catch up missed events from SQLite without breaking ordering.
                    let missed = state
                        .acp_manager
                        .repository()
                        .list_acp_events(&session_id, last_seq, 500)
                        .unwrap_or_default();
                    for ev in missed {
                        let seq = ev.get("seq").and_then(Value::as_i64).unwrap_or(0);
                        if seq <= last_seq {
                            continue;
                        }
                        last_seq = seq;
                        let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("message");
                        let seq_s = seq.to_string();
                        yield Ok::<String, Infallible>(sse_frame(ev_type, &ev, Some(&seq_s)));
                        emitted += 1;
                        if ev_type == "session.closed" || max_events.is_some_and(|cap| emitted >= cap) {
                            return;
                        }
                    }
                }
                Ok(Err(RecvError::Closed)) => return,
                Err(_) => {
                    yield Ok::<String, Infallible>(": keep-alive\n\n".to_string());
                    emitted += 1;
                }
            }
        }
    };

    Ok(build_sse_response(sse))
}
