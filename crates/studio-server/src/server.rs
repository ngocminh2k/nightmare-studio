//! Axum router assembly and server runners for both `:8000` API and `:3001` Web servers.

use crate::acp_routes::acp_router;
use crate::routes_core::core_router;
use crate::routes_views::views_router;
use crate::state::AppState;
pub use crate::web_server::{build_web_router, serve_web};
use axum::Router;
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use studio_providers::watchdog::sync_all_video_checkpoints;
use tokio::sync::oneshot;
use tower_http::trace::TraceLayer;

const TERMINAL_BATCH_EP_STATUSES: &[&str] = &[
    "awaiting_final_review",
    "final_approved",
    "completed",
    "published",
    "scheduled",
];
const BATCH_EP_FAILURE_COOLDOWN: Duration = Duration::from_secs(900);

fn batch_worker_enabled_from_env() -> bool {
    match std::env::var("NIGHTMARE_BATCH_WORKER_ENABLED") {
        Ok(raw) => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        Err(_) => true,
    }
}

/// A Mode A episode still being worked on (including a `flow_quota_wait:*`
/// episode waiting for quota reset) blocks the daily scheduler from producing a
/// new episode. Episodes parked on manual work do not block.
pub fn mode_a_in_flight(ep: &Value) -> bool {
    let mode = ep
        .get("production_mode")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let is_mode_a = mode.is_empty() || mode.eq_ignore_ascii_case("flow");
    if !is_mode_a {
        return false;
    }
    let status = ep
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if TERMINAL_BATCH_EP_STATUSES.contains(&status.as_str()) {
        return false;
    }
    let blocked = ep
        .get("blocked_reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if blocked.eq_ignore_ascii_case("manual_hold")
        || blocked.eq_ignore_ascii_case("manual_media_required")
    {
        return false;
    }
    true
}

pub fn has_mode_a_in_flight(episodes: &[Value]) -> bool {
    episodes.iter().any(mode_a_in_flight)
}

/// Advance the oldest queued/running `episode_batches` row by one episode step.
/// Returns `true` when it marked a batch completed or ran `production.resume` on an episode.
pub async fn process_one_queued_batch_step(
    state: &AppState,
    cooldowns: &mut HashMap<String, Instant>,
) -> bool {
    if state
        .repository
        .get_kill_switch()
        .ok()
        .and_then(|v| v.get("active").and_then(|b| b.as_bool()))
        .unwrap_or(false)
    {
        return false;
    }

    let Ok(_pipeline_guard) = state.pipeline_guard.try_lock() else {
        return false;
    };

    let batches = match state.repository.list_episode_batches(None, 20) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let Some(batch) = batches.into_iter().rev().find(|b| {
        matches!(
            b.get("status").and_then(|v| v.as_str()).unwrap_or(""),
            "queued" | "running"
        )
    }) else {
        return false;
    };

    let batch_id = batch
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let batch_status = batch
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let ep_ids: Vec<String> = batch
        .get("episode_ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if batch_id.is_empty() || ep_ids.is_empty() {
        return false;
    }

    // Strictly 1 active episode job at a time across the DB (protects GPU/VoiceStudio).
    if let Ok(all_eps) = state.repository.list_episodes(None) {
        for ep in &all_eps {
            let id = ep.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if id.is_empty() {
                continue;
            }
            if state
                .repository
                .list_jobs(id)
                .ok()
                .is_some_and(|jobs| {
                    jobs.iter()
                        .any(|j| j.get("status").and_then(|s| s.as_str()) == Some("running"))
                })
            {
                return false;
            }
        }
    }

    cooldowns.retain(|_, since| since.elapsed() < BATCH_EP_FAILURE_COOLDOWN);
    let mut all_terminal = true;
    let mut next_ep: Option<(String, String)> = None;
    for eid in &ep_ids {
        let Ok(Some(ep)) = state.repository.get_episode(eid) else {
            continue;
        };
        let st = ep
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if TERMINAL_BATCH_EP_STATUSES.contains(&st.as_str()) {
            continue;
        }
        all_terminal = false;
        let blocked = ep
            .get("blocked_reason")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if blocked.eq_ignore_ascii_case("manual_hold")
            || blocked.eq_ignore_ascii_case("manual_media_required")
            || blocked.starts_with("flow_quota_wait:")
            || cooldowns.contains_key(eid)
        {
            continue;
        }
        next_ep = Some((eid.clone(), st));
        break;
    }

    if all_terminal {
        let _ = state
            .repository
            .update_episode_batch_status(&batch_id, "completed");
        tracing::info!(batch_id = %batch_id, "Autonomous batch worker completed batch");
        return true;
    }
    let Some((ep_id, ep_status)) = next_ep else {
        return false;
    };

    if ep_status == "discovered" {
        let _ = state.repository.update_episode_status(&ep_id, "selected");
    }

    if batch_status == "queued" {
        let _ = state
            .repository
            .update_episode_batch_status(&batch_id, "running");
    }
    tracing::info!(
        batch_id = %batch_id,
        episode_id = %ep_id,
        "Autonomous batch worker starting episode"
    );
    if let Err(err) = state.production.resume(&ep_id, true).await {
        let msg = crate::error::scrub_secret_text(&err.to_string());
        tracing::error!(
            batch_id = %batch_id,
            episode_id = %ep_id,
            error = %msg,
            "Autonomous batch worker episode failed; cooling down 15m"
        );
        let _ = state
            .repository
            .add_activity(&ep_id, "batch_worker", &format!("Auto-batch error: {msg}"));
        cooldowns.insert(ep_id, Instant::now());
    }
    true
}

/// Assemble the full 67-route Nightmare Studio API router (58 core/view + 9 ACP).
pub fn build_api_router(state: AppState) -> Router {
    Router::new()
        .merge(core_router())
        .merge(views_router())
        .merge(acp_router())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Bind and serve the `:8000` API server, spawning the optional Watchdog loop and shutting
/// down all live ACP sessions cleanly on `shutdown`.
pub async fn serve_api(
    state: AppState,
    host: &str,
    port: u16,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let auto_enabled = state.watchdog_state.read().await.auto_enabled;
    let watchdog_handle = if auto_enabled {
        let wd_state = state.clone();
        Some(tokio::spawn(async move {
            let interval_mins = wd_state.watchdog_state.read().await.interval_minutes.max(1);
            // Run an initial scan 15s after startup instead of waiting a full hour.
            tokio::select! {
                _ = &mut stop_rx => return,
                _ = tokio::time::sleep(Duration::from_secs(15)) => {}
            }
            loop {
                match sync_all_video_checkpoints(
                    &wd_state.repository,
                    &wd_state.outputs_root,
                    None,
                    None,
                    None,
                    None,
                    false,
                    None,
                    Some(&wd_state.env_path),
                    None,
                    None,
                )
                .await
                {
                    Ok(rep) => {
                        let mut ws = wd_state.watchdog_state.write().await;
                        ws.last_scan_at = rep
                            .get("scanned_at")
                            .and_then(|v| v.as_str())
                            .map(ToString::to_string);
                        ws.last_checked_count = rep
                            .get("checked_count")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        ws.last_error.clear();
                    }
                    Err(err) => {
                        let msg = crate::error::scrub_secret_text(&err.to_string());
                        wd_state.watchdog_state.write().await.last_error = msg;
                    }
                }
                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = tokio::time::sleep(Duration::from_secs(interval_mins * 60)) => {}
                }
            }
        }))
    } else {
        None
    };

    // Lightweight daily production scheduler respecting channel_manager.yaml & kill switch.
    let (sched_stop_tx, mut sched_stop_rx) = oneshot::channel::<()>();
    let sched_state = state.clone();
    let scheduler_handle = tokio::spawn(async move {
        let mut last_run_day = String::new();
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = &mut sched_stop_rx => break,
                _ = ticker.tick() => {
                    let policy_path = sched_state.config_dir.join("prompt").join("channel_manager.yaml");
                    let Ok(raw) = std::fs::read_to_string(&policy_path) else { continue; };
                    let Ok(yaml) = serde_yaml::from_str::<serde_yaml::Value>(&raw) else { continue; };
                    let Some(cadence) = yaml.get("daily_publish_schedule") else { continue; };
                    if cadence.get("enabled").and_then(|v| v.as_bool()) != Some(true) {
                        continue;
                    }
                    let cron = cadence
                        .get("production_cron_local")
                        .and_then(|v| v.as_str())
                        .unwrap_or("0 9 * * *");
                    let parts: Vec<&str> = cron.split_whitespace().collect();
                    let (Ok(min_target), Ok(hour_target)) = (
                        parts.first().copied().unwrap_or("0").parse::<u32>(),
                        parts.get(1).copied().unwrap_or("9").parse::<u32>(),
                    ) else {
                        continue;
                    };
                    let now_local = chrono::Local::now();
                    let today = now_local.format("%Y-%m-%d").to_string();
                    let Some(target_time) =
                        chrono::NaiveTime::from_hms_opt(hour_target, min_target, 0)
                    else {
                        continue;
                    };
                    if today == last_run_day || now_local.time() < target_time {
                        continue;
                    }
                    if sched_state
                        .repository
                        .get_kill_switch()
                        .ok()
                        .and_then(|v| v.get("active").and_then(|b| b.as_bool()))
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    let episodes = sched_state
                        .repository
                        .list_episodes(None)
                        .unwrap_or_default();
                    if has_mode_a_in_flight(&episodes) {
                        tracing::debug!(
                            "Daily production scheduler deferred: Mode A episode still in flight"
                        );
                        continue;
                    }
                    let Ok(pipeline_guard) =
                        sched_state.pipeline_guard.clone().try_lock_owned()
                    else {
                        continue;
                    };
                    last_run_day = today.clone();
                    let projects = sched_state.repository.list_projects().unwrap_or_default();
                    let Some(project_id) = projects
                        .first()
                        .and_then(|p| p.get("id").and_then(|v| v.as_str()))
                        .map(str::to_string)
                    else {
                        continue;
                    };
                    let mode =
                        crate::routes_core::strategy_default_production_mode(&sched_state, &project_id);
                    let prod = sched_state.production.clone();
                    let src = sched_state.source_provider.clone();
                    let repo = sched_state.repository.clone();
                    tracing::info!(project_id = %project_id, mode = %mode, day = %today, "Daily production scheduler triggered");
                    tokio::spawn(async move {
                        let _pipeline_guard = pipeline_guard;
                        let existing = repo.source_urls().unwrap_or_default();
                        if let Ok(story) = src.discover(&existing).await {
                            if let Err(err) = prod.produce(&project_id, &story, true, &mode).await {
                                tracing::error!(error = %err, "Scheduled daily production failed");
                            }
                        }
                    });
                }
            }
        }
    });

    let (batch_stop_tx, mut batch_stop_rx) = oneshot::channel::<()>();
    let batch_handle = if batch_worker_enabled_from_env() {
        let b_state = state.clone();
        Some(tokio::spawn(async move {
            let mut cooldowns: HashMap<String, Instant> = HashMap::new();
            tokio::select! {
                _ = &mut batch_stop_rx => return,
                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
            }
            let mut ticker = tokio::time::interval(Duration::from_secs(15));
            loop {
                tokio::select! {
                    _ = &mut batch_stop_rx => break,
                    _ = ticker.tick() => {
                        let _ = process_one_queued_batch_step(&b_state, &mut cooldowns).await;
                    }
                }
            }
        }))
    } else {
        None
    };

    let (quota_stop_tx, quota_stop_rx) = oneshot::channel::<()>();
    let quota_handle = crate::quota_worker::spawn_quota_worker(state.clone(), quota_stop_rx);

    let acp_manager = state.acp_manager.clone();
    let router = build_api_router(state);
    tracing::info!("Nightmare Studio API listening on http://{addr}");
    let serve_result = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await;

    let _ = stop_tx.send(());
    let _ = sched_stop_tx.send(());
    let _ = batch_stop_tx.send(());
    let _ = quota_stop_tx.send(());
    if let Some(handle) = watchdog_handle {
        let _ = handle.await;
    }
    let _ = scheduler_handle.await;
    if let Some(handle) = batch_handle {
        let _ = handle.await;
    }
    if let Some(handle) = quota_handle {
        let _ = handle.await;
    }
    acp_manager.shutdown_all().await;
    serve_result
}
