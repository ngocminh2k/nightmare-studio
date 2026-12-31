//! Quota-resume worker for Mode A episodes blocked on `flow_quota_wait:*`.
//!
//! The worker only owns episodes whose `blocked_reason` is a `flow_quota_wait`
//! sentinel; it resumes at most one due episode per tick so in-flight stays 1.

use crate::state::AppState;
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use studio_pipeline::quota_wait::{self, QuotaWait};

/// Terminal episode statuses (shared with the batch worker).
pub const TERMINAL_EP_STATUSES: &[&str] = &[
    "awaiting_final_review",
    "final_approved",
    "completed",
    "published",
    "scheduled",
];

pub const QUOTA_WORKER_ENABLED_ENV: &str = "NIGHTMARE_QUOTA_WORKER_ENABLED";
pub const QUOTA_WORKER_INTERVAL_ENV: &str = "NIGHTMARE_QUOTA_WORKER_INTERVAL_SECONDS";
pub const QUOTA_WORKER_COOLDOWN_ENV: &str = "NIGHTMARE_QUOTA_WORKER_COOLDOWN_SECONDS";

/// Pure selection helper: Mode A episodes whose quota wait is due (`until <= now`)
/// and not in cooldown, sorted by `until` then `updated_at` (oldest first).
pub fn due_quota_wait_episodes(
    episodes: &[Value],
    now_epoch: i64,
    cooldowns: &HashMap<String, Instant>,
) -> Vec<(String, QuotaWait)> {
    let mut due: Vec<(String, QuotaWait, String)> = Vec::new();
    for ep in episodes {
        let mode = ep
            .get("production_mode")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if mode.eq_ignore_ascii_case("code") || mode.eq_ignore_ascii_case("gemini") {
            continue;
        }
        let status = ep
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if TERMINAL_EP_STATUSES.contains(&status.as_str()) {
            continue;
        }
        let Some(reason) = ep.get("blocked_reason").and_then(Value::as_str) else {
            continue;
        };
        let Some(wait) = quota_wait::parse(reason) else {
            continue;
        };
        if wait.until > now_epoch {
            continue;
        }
        let id = ep
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if id.is_empty() || cooldowns.contains_key(&id) {
            continue;
        }
        let updated = ep
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        due.push((id, wait, updated));
    }
    due.sort_by(|a, b| {
        a.1.until
            .cmp(&b.1.until)
            .then_with(|| a.2.cmp(&b.2))
    });
    due.into_iter().map(|(id, wait, _)| (id, wait)).collect()
}

pub fn quota_worker_enabled_from_env() -> bool {
    match std::env::var(QUOTA_WORKER_ENABLED_ENV) {
        Ok(raw) => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        Err(_) => true,
    }
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

/// One worker tick. Returns `true` when it attempted to resume an episode.
pub async fn quota_worker_tick(
    state: &AppState,
    cooldowns: &mut HashMap<String, Instant>,
    cooldown_window: Duration,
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
    cooldowns.retain(|_, since| since.elapsed() < cooldown_window);

    // Only running jobs in Mode A ("flow") block resuming another Mode A episode;
    // Mode C / Mode B never block Mode A.
    if let Ok(all_eps) = state.repository.list_episodes(None) {
        for ep in &all_eps {
            let mode = ep
                .get("production_mode")
                .and_then(Value::as_str)
                .unwrap_or("");
            if crate::state::normalize_pipeline_mode(mode) != "flow" {
                continue;
            }
            let id = ep.get("id").and_then(Value::as_str).unwrap_or("");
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

    let Some(lease) = state.try_lock_pipeline_for_mode("flow", "") else {
        return false;
    };
    let Ok(episodes) = state.repository.list_episodes(None) else {
        return false;
    };
    let now = chrono::Utc::now().timestamp();
    let Some((ep_id, _wait)) = due_quota_wait_episodes(&episodes, now, cooldowns)
        .into_iter()
        .find(|(id, _)| !state.episode_has_publication(id))
    else {
        return false;
    };

    lease.set_episode(&ep_id);
    match state.production.resume(&ep_id, true).await {
        Ok(_) => {
            tracing::info!(episode_id = %ep_id, "quota worker resumed episode");
            let _ = state.repository.add_activity(
                &ep_id,
                "quota_worker",
                "Đã tự chạy lại sau khi chờ quota Google Flow.",
            );
            true
        }
        Err(err) => {
            let msg = crate::error::scrub_secret_text(&err.to_string());
            tracing::error!(
                episode_id = %ep_id,
                error = %msg,
                "quota worker resume failed; cooling down"
            );
            let _ = state.repository.add_activity(
                &ep_id,
                "quota_worker",
                &format!("Lỗi tự chạy lại sau quota: {msg}"),
            );
            cooldowns.insert(ep_id, Instant::now());
            true
        }
    }
}

/// Spawn the quota-resume worker when enabled. Returns `None` when disabled.
pub fn spawn_quota_worker(
    state: AppState,
    mut stop_rx: tokio::sync::oneshot::Receiver<()>,
) -> Option<tokio::task::JoinHandle<()>> {
    if !quota_worker_enabled_from_env() {
        return None;
    }
    Some(tokio::spawn(async move {
        let interval_secs = env_u64(QUOTA_WORKER_INTERVAL_ENV, 60).max(5);
        let cooldown_secs = env_u64(QUOTA_WORKER_COOLDOWN_ENV, 900);
        let cooldown_window = Duration::from_secs(cooldown_secs);
        let mut cooldowns: HashMap<String, Instant> = HashMap::new();
        tokio::select! {
            _ = &mut stop_rx => return,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                _ = ticker.tick() => {
                    quota_worker_tick(&state, &mut cooldowns, cooldown_window).await;
                }
            }
        }
    }))
}
