//! Axum router assembly and server runners for both `:8000` API and `:3001` Web servers.

use crate::acp_routes::acp_router;
use crate::routes_core::core_router;
use crate::routes_views::views_router;
use crate::state::{AppState, PipelineLease};
pub use crate::web_server::{build_web_router, serve_web};
use axum::Router;
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use studio_core::channel_manager::{
    is_schedule_due, local_date, parse_daily_cron, production_schedules_from_policy,
    schedule_timezone_from_policy,
};
use studio_core::domain::utc_now_py_iso;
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

/// Per-mode production schedule modes (same order as `PRODUCTION_SCHEDULES`).
pub const SCHEDULE_MODES: [&str; 3] = ["flow", "code", "gemini"];
/// Episode statuses that are finished (or never started) for in-flight purposes.
pub const SCHEDULE_TERMINAL_EP_STATUSES: &[&str] = &[
    "published",
    "failed",
    "blocked",
    "completed",
    "scheduled",
    "final_approved",
    "discovered",
];

pub fn normalize_episode_mode(mode: &str) -> String {
    let trimmed = mode.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "flow".to_string()
    } else {
        trimmed
    }
}

pub fn episode_mode(ep: &Value) -> String {
    normalize_episode_mode(ep.get("production_mode").and_then(Value::as_str).unwrap_or(""))
}

pub fn episode_blocked_reason(ep: &Value) -> String {
    ep.get("blocked_reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeActivityClass {
    ActiveInFlight,
    Parked,
    Stalled,
    Terminal,
}

/// Episode plus whether it currently has a queued/running job or verified publication.
#[derive(Debug, Clone)]
pub struct EpisodeSnapshot {
    pub episode: Value,
    pub has_active_job: bool,
    pub has_publication: bool,
}

/// Jobs left `running` without a lease can only be orphans from a previous server process
/// (in-process pipeline jobs never set `lease_until`). They block the quota/recovery
/// workers forever, so fail them once at startup.
pub fn fail_orphaned_jobs(repo: &studio_db::StudioRepository) -> usize {
    let Ok(episodes) = repo.list_episodes(None) else {
        return 0;
    };
    let mut failed = 0;
    for ep in episodes {
        let Some(ep_id) = ep.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Ok(jobs) = repo.list_jobs(ep_id) else {
            continue;
        };
        for job in jobs {
            let running = job.get("status").and_then(Value::as_str) == Some("running");
            let no_lease = job
                .get("lease_until")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .is_empty();
            let Some(job_id) = job.get("id").and_then(Value::as_str) else {
                continue;
            };
            if running
                && no_lease
                && !job_id.is_empty()
                && repo
                    .update_job(
                        job_id,
                        Some("failed"),
                        Some(100),
                        Some("orphaned: server restarted while job was running (no lease)"),
                        None,
                    )
                    .is_ok()
            {
                failed += 1;
            }
        }
    }
    failed
}

/// Classify an episode for scheduler in-flight / recovery decisions.
pub fn classify_episode(
    ep: &Value,
    has_active_job: bool,
    pipeline_owner: Option<&str>,
) -> EpisodeActivityClass {
    let status = ep
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let blocked_raw = episode_blocked_reason(ep);
    let blocked = blocked_raw.to_ascii_lowercase();
    if matches!(
        blocked.as_str(),
        "manual_hold" | "missing_scene_spec"
    ) || status.starts_with("awaiting_")
    {
        return EpisodeActivityClass::Parked;
    }
    if SCHEDULE_TERMINAL_EP_STATUSES.contains(&status.as_str()) {
        return EpisodeActivityClass::Terminal;
    }
    let id = ep.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let guard_owned = !id.is_empty() && pipeline_owner.map(str::trim) == Some(id);
    if has_active_job || guard_owned || blocked_raw.starts_with("flow_quota_wait:") {
        return EpisodeActivityClass::ActiveInFlight;
    }
    EpisodeActivityClass::Stalled
}

fn episode_has_active_job(state: &AppState, episode_id: &str) -> bool {
    if episode_id.is_empty() {
        return false;
    }
    state
        .repository
        .list_jobs(episode_id)
        .ok()
        .is_some_and(|jobs| {
            jobs.iter().any(|j| {
                matches!(
                    j.get("status").and_then(Value::as_str),
                    Some("queued" | "running")
                )
            })
        })
}

/// Classify an episode snapshot, forcing already-published episodes to `Terminal`.
pub fn classify_snapshot(
    s: &EpisodeSnapshot,
    pipeline_owner: Option<&str>,
) -> EpisodeActivityClass {
    if s.has_publication {
        return EpisodeActivityClass::Terminal;
    }
    classify_episode(&s.episode, s.has_active_job, pipeline_owner)
}

/// Snapshot every episode with its current queued/running job and publication flags.
pub fn episode_snapshots(state: &AppState) -> Vec<EpisodeSnapshot> {
    let episodes = state.repository.list_episodes(None).unwrap_or_default();
    episodes
        .into_iter()
        .map(|episode| {
            let id = episode
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            EpisodeSnapshot {
                has_active_job: episode_has_active_job(state, &id),
                has_publication: !id.is_empty() && state.episode_has_publication(&id),
                episode,
            }
        })
        .collect()
}

fn episode_updated_at(ep: &Value) -> &str {
    ep.get("updated_at").and_then(Value::as_str).unwrap_or("")
}

fn episode_id(ep: &Value) -> &str {
    ep.get("id").and_then(Value::as_str).unwrap_or("")
}

/// First active in-flight episode of `mode` (most recently updated first).
pub fn active_in_flight_for_mode(
    snapshots: &[EpisodeSnapshot],
    mode: &str,
    pipeline_owner: Option<&str>,
) -> Option<Value> {
    let target = normalize_episode_mode(mode);
    let mut matches: Vec<&EpisodeSnapshot> = snapshots
        .iter()
        .filter(|s| episode_mode(&s.episode) == target)
        .filter(|s| classify_snapshot(s, pipeline_owner) == EpisodeActivityClass::ActiveInFlight)
        .collect();
    matches.sort_by(|a, b| {
        episode_updated_at(&b.episode)
            .cmp(episode_updated_at(&a.episode))
            .then_with(|| episode_id(&b.episode).cmp(episode_id(&a.episode)))
    });
    matches.first().map(|s| s.episode.clone())
}

/// Stalled episodes of `mode`, oldest `updated_at` first.
pub fn stalled_episodes_for_mode(
    snapshots: &[EpisodeSnapshot],
    mode: &str,
    pipeline_owner: Option<&str>,
) -> Vec<Value> {
    let target = normalize_episode_mode(mode);
    let mut out: Vec<Value> = snapshots
        .iter()
        .filter(|s| episode_mode(&s.episode) == target)
        .filter(|s| classify_snapshot(s, pipeline_owner) == EpisodeActivityClass::Stalled)
        .map(|s| s.episode.clone())
        .collect();
    out.sort_by(|a, b| {
        episode_updated_at(a)
            .cmp(episode_updated_at(b))
            .then_with(|| episode_id(a).cmp(episode_id(b)))
    });
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduledAction {
    ResumeEpisode(String),
    CreateEpisode,
}

/// Prefer resuming the oldest stalled episode of `mode`; otherwise create a new one.
pub fn next_scheduled_action(
    snapshots: &[EpisodeSnapshot],
    mode: &str,
    pipeline_owner: Option<&str>,
) -> ScheduledAction {
    match stalled_episodes_for_mode(snapshots, mode, pipeline_owner).first() {
        Some(ep) => ScheduledAction::ResumeEpisode(episode_id(ep).to_string()),
        None => ScheduledAction::CreateEpisode,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateBlock {
    pub code: String,
    pub detail: String,
    pub retry_at: Option<String>,
}

impl GateBlock {
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "detail": self.detail,
            "retry_at": self.retry_at,
        })
    }
}

/// Gate order: kill_switch -> invalid_cron -> pipeline_busy -> mode_in_flight.
pub fn evaluate_schedule_gates(
    kill_switch_active: bool,
    cron_local: &str,
    pipeline_free: bool,
    active_in_flight: Option<&Value>,
) -> Result<(), GateBlock> {
    if kill_switch_active {
        return Err(GateBlock {
            code: "kill_switch".to_string(),
            detail: "Kill switch đang bật — scheduler không khởi chạy pipeline.".to_string(),
            retry_at: None,
        });
    }
    if let Err(err) = parse_daily_cron(cron_local) {
        return Err(GateBlock {
            code: "invalid_cron".to_string(),
            detail: err.to_string(),
            retry_at: None,
        });
    }
    if !pipeline_free {
        return Err(GateBlock {
            code: "pipeline_busy".to_string(),
            detail: "Một pipeline khác đang giữ guard.".to_string(),
            retry_at: None,
        });
    }
    if let Some(ep) = active_in_flight {
        let id = episode_id(ep);
        let status = ep.get("status").and_then(Value::as_str).unwrap_or("");
        return Err(GateBlock {
            code: "mode_in_flight".to_string(),
            detail: format!("Episode {id} vẫn đang xử lý ({status})"),
            retry_at: None,
        });
    }
    Ok(())
}

/// Advance the oldest runnable queued/running `episode_batches` row by one episode step,
/// respecting per-mode lanes so Mode A never waits on Mode C or Mode B.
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

    let batches = match state.repository.list_episode_batches(None, 20) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let all_eps = state.repository.list_episodes(None).unwrap_or_default();
    cooldowns.retain(|_, since| since.elapsed() < BATCH_EP_FAILURE_COOLDOWN);

    for batch in batches.into_iter().rev() {
        let batch_status = batch
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !matches!(batch_status.as_str(), "queued" | "running") {
            continue;
        }
        let batch_id = batch
            .get("id")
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
            continue;
        }

        let batch_mode = crate::state::normalize_pipeline_mode(
            batch
                .get("production_mode")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        );
        // Only running jobs in the SAME mode block this batch.
        let mode_busy = all_eps.iter().any(|ep| {
            let mode = ep
                .get("production_mode")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if crate::state::normalize_pipeline_mode(mode) != batch_mode {
                return false;
            }
            let id = ep.get("id").and_then(|v| v.as_str()).unwrap_or("");
            !id.is_empty()
                && state
                    .repository
                    .list_jobs(id)
                    .ok()
                    .is_some_and(|jobs| {
                        jobs.iter()
                            .any(|j| j.get("status").and_then(|s| s.as_str()) == Some("running"))
                    })
        });
        if mode_busy {
            continue;
        }

        let Some(pipeline_lease) = state.try_lock_pipeline_for_mode(batch_mode, "") else {
            continue;
        };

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
            if TERMINAL_BATCH_EP_STATUSES.contains(&st.as_str())
                || state.episode_has_publication(eid)
            {
                continue;
            }
            all_terminal = false;
            let blocked = ep
                .get("blocked_reason")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if blocked.eq_ignore_ascii_case("manual_hold")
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
            tracing::info!(batch_id = %batch_id, mode = %batch_mode, "Autonomous batch worker completed batch");
            return true;
        }
        let Some((ep_id, ep_status)) = next_ep else {
            continue;
        };

        pipeline_lease.set_episode(&ep_id);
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
            mode = %batch_mode,
            episode_id = %ep_id,
            "Autonomous batch worker starting episode"
        );
        if let Err(err) = state.production.resume(&ep_id, true).await {
            let msg = crate::error::scrub_secret_text(&err.to_string());
            tracing::error!(
                batch_id = %batch_id,
                mode = %batch_mode,
                episode_id = %ep_id,
                error = %msg,
                "Autonomous batch worker episode failed; cooling down 15m"
            );
            let _ = state
                .repository
                .add_activity(&ep_id, "batch_worker", &format!("Auto-batch error: {msg}"));
            cooldowns.insert(ep_id, Instant::now());
        }
        return true;
    }
    false
}

fn env_u64_or(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    pub max_attempts_per_day: u32,
    pub discover_backoff_seconds: i64,
}

impl SchedulerConfig {
    pub fn from_env() -> Self {
        Self {
            max_attempts_per_day: env_u64_or("NIGHTMARE_SCHEDULE_MAX_ATTEMPTS_PER_DAY", 3)
                .clamp(1, 100) as u32,
            discover_backoff_seconds: env_u64_or(
                "NIGHTMARE_SCHEDULE_DISCOVER_BACKOFF_SECONDS",
                600,
            )
            .max(1) as i64,
        }
    }
}

fn run_str(row: &Value, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn run_i64(row: &Value, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn iso_at(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn retry_at_future(row: &Value, now: DateTime<Utc>) -> bool {
    row.get("gate_retry_at")
        .and_then(Value::as_str)
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .is_some_and(|dt| dt.with_timezone(&Utc) > now)
}

fn kill_switch_active(state: &AppState) -> bool {
    state
        .repository
        .get_kill_switch()
        .ok()
        .and_then(|v| v.get("active").and_then(|b| b.as_bool()))
        .unwrap_or(false)
}

fn update_run_with(state: &AppState, current: &Value, patch: Value) -> Value {
    let Some(run_id) = current.get("id").and_then(Value::as_str) else {
        return patch;
    };
    match state.repository.update_schedule_run(run_id, &patch) {
        Ok(Some(row)) => row,
        Ok(None) => patch,
        Err(err) => {
            tracing::error!(run_id = %run_id, error = %err, "Failed to update production_schedule_runs");
            let mut merged = current.clone();
            if let (Some(base), Some(p)) = (merged.as_object_mut(), patch.as_object()) {
                for (k, v) in p {
                    base.insert(k.clone(), v.clone());
                }
            }
            merged
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScheduleAttemptOutcome {
    pub run: Value,
    pub started: bool,
    pub gate: Option<GateBlock>,
}

fn gate_outcome(state: &AppState, run: &Value, gate: GateBlock) -> ScheduleAttemptOutcome {
    let run = update_run_with(
        state,
        run,
        json!({
            "status": "waiting",
            "gate_code": gate.code,
            "gate_detail": gate.detail,
            "gate_retry_at": gate.retry_at,
            "error": "",
            "finished_at": null,
        }),
    );
    ScheduleAttemptOutcome {
        run,
        started: false,
        gate: Some(gate),
    }
}

/// Evaluate gates then either resume the oldest stalled episode or discover + create one.
/// Shared by cron ticks and `POST /api/schedule/run`.
#[allow(clippy::too_many_arguments)]
pub async fn attempt_schedule_run(
    state: &AppState,
    project_id: &str,
    mode: &str,
    run: &Value,
    cron_local: &str,
    now: DateTime<Utc>,
    config: &SchedulerConfig,
) -> ScheduleAttemptOutcome {
    let max_attempts = config.max_attempts_per_day.max(1);
    let base_attempts = run_i64(run, "attempts");
    let kill = kill_switch_active(state);

    // kill_switch -> invalid_cron first (without needing the guard).
    if let Err(gate) = evaluate_schedule_gates(kill, cron_local, true, None) {
        return gate_outcome(state, run, gate);
    }

    let Some(lease) = state.try_lock_pipeline_for_mode(mode, "") else {
        let gate = GateBlock {
            code: "pipeline_busy".to_string(),
            detail: format!("Mode {mode} đang có một pipeline chạy."),
            retry_at: None,
        };
        return gate_outcome(state, run, gate);
    };

    let snapshots = episode_snapshots(state);
    let owner = state.pipeline_owner_for_mode(mode);
    if let Some(active) = active_in_flight_for_mode(&snapshots, mode, owner.as_deref()) {
        drop(lease);
        let gate = evaluate_schedule_gates(false, cron_local, true, Some(&active))
            .err()
            .unwrap_or_else(|| GateBlock {
                code: "mode_in_flight".to_string(),
                detail: format!("Episode {} đang xử lý", episode_id(&active)),
                retry_at: None,
            });
        return gate_outcome(state, run, gate);
    }

    let resume_episode = match next_scheduled_action(&snapshots, mode, owner.as_deref()) {
        ScheduledAction::ResumeEpisode(id) => {
            state.repository.get_episode(&id).ok().flatten()
        }
        ScheduledAction::CreateEpisode => None,
    };

    if let Some(episode) = resume_episode {
        let ep_id = episode_id(&episode).to_string();
        let attempts = base_attempts + 1;
        let run = update_run_with(
            state,
            run,
            json!({
                "status": "running",
                "gate_code": "",
                "gate_detail": "",
                "gate_retry_at": null,
                "episode_id": ep_id,
                "action": "resume_episode",
                "attempts": attempts,
                "error": "",
                "started_at": utc_now_py_iso(),
                "finished_at": null,
            }),
        );
        lease.set_episode(&ep_id);
        spawn_scheduled_pipeline(state, run_str(&run, "id"), &episode, Some(lease), config.clone());
        return ScheduleAttemptOutcome {
            run,
            started: true,
            gate: None,
        };
    }

    // Create path: attempts counts discover/start tries so max_attempts_per_day caps retries.
    let attempts = base_attempts + 1;
    let existing_urls = state.repository.source_urls().unwrap_or_default();
    let story = match state.source_provider.discover(&existing_urls).await {
        Ok(story) => story,
        Err(err) => {
            drop(lease);
            let msg = crate::error::scrub_secret_text(&err.to_string());
            let exhausted = attempts.max(0) as u32 >= max_attempts;
            let retry_at = if exhausted {
                Value::Null
            } else {
                json!(iso_at(
                    now + ChronoDuration::seconds(config.discover_backoff_seconds.max(1))
                ))
            };
            let run = update_run_with(
                state,
                run,
                json!({
                    "status": if exhausted { "failed" } else { "waiting" },
                    "gate_code": "discover_failed",
                    "gate_detail": msg,
                    "gate_retry_at": retry_at,
                    "episode_id": null,
                    "action": "create_episode",
                    "attempts": attempts,
                    "error": msg,
                    "finished_at": if exhausted { Some(utc_now_py_iso()) } else { None },
                    "started_at": null,
                }),
            );
            tracing::error!(mode = %mode, project_id = %project_id, error = %msg, "Scheduled discover failed");
            let gate = GateBlock {
                code: "discover_failed".to_string(),
                detail: msg,
                retry_at: run
                    .get("gate_retry_at")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            };
            return ScheduleAttemptOutcome {
                run,
                started: false,
                gate: Some(gate),
            };
        }
    };

    match state.production.start(project_id, &story, mode) {
        Err(err) => {
            drop(lease);
            let msg = crate::error::scrub_secret_text(&err.to_string());
            let exhausted = attempts.max(0) as u32 >= max_attempts;
            let retry_at = if exhausted {
                Value::Null
            } else {
                json!(iso_at(
                    now + ChronoDuration::seconds(config.discover_backoff_seconds.max(1))
                ))
            };
            let run = update_run_with(
                state,
                run,
                json!({
                    "status": "failed",
                    "gate_code": "pipeline_failed",
                    "gate_detail": msg,
                    "gate_retry_at": retry_at,
                    "episode_id": null,
                    "action": "create_episode",
                    "attempts": attempts,
                    "error": msg,
                    "finished_at": utc_now_py_iso(),
                }),
            );
            tracing::error!(mode = %mode, project_id = %project_id, error = %msg, "Scheduled episode start failed");
            let gate = GateBlock {
                code: "pipeline_failed".to_string(),
                detail: msg,
                retry_at: run
                    .get("gate_retry_at")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            };
            return ScheduleAttemptOutcome {
                run,
                started: false,
                gate: Some(gate),
            };
        }
        Ok(episode) => {
            let ep_id = episode_id(&episode).to_string();
            let run = update_run_with(
                state,
                run,
                json!({
                    "status": "running",
                    "gate_code": "",
                    "gate_detail": "",
                    "gate_retry_at": null,
                    "episode_id": ep_id,
                    "action": "create_episode",
                    "attempts": attempts,
                    "error": "",
                    "started_at": utc_now_py_iso(),
                    "finished_at": null,
                }),
            );
            lease.set_episode(&ep_id);
            spawn_scheduled_pipeline(state, run_str(&run, "id"), &episode, Some(lease), config.clone());
            ScheduleAttemptOutcome {
                run,
                started: true,
                gate: None,
            }
        }
    }
}

/// Run `production.resume(approve_all=true)` holding the lease, then finalize the run row
/// as `succeeded` or `failed` (with scrubbed error + retry backoff) when it finishes.
fn spawn_scheduled_pipeline(
    state: &AppState,
    run_id: String,
    episode: &Value,
    lease: Option<PipelineLease>,
    config: SchedulerConfig,
) {
    let Some(handle) =
        crate::routes_core::spawn_pipeline_resume(state, episode, true, lease)
    else {
        return;
    };
    let repo = state.repository.clone();
    let production = state.production.clone();
    let fallback_episode_id = episode
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    tokio::spawn(async move {
        let outcome: Result<Value, String> = match handle.await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(msg)) => Err(msg),
            Err(join_err) => Err(crate::error::scrub_secret_text(&format!(
                "pipeline task failed: {join_err}"
            ))),
        };
        let Some(current) = repo.get_schedule_run(&run_id).ok().flatten() else {
            return;
        };
        let now_iso = utc_now_py_iso();
        match outcome {
            Ok(_) => {
                // Spec: a run that stops at `final_approved` because auto-publish is off still
                // succeeds, but surfaces the stop reason to the operator (UI renders last_run.error).
                let ep_id = current
                    .get("episode_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or(fallback_episode_id);
                let final_approved = repo
                    .get_episode(&ep_id)
                    .ok()
                    .flatten()
                    .and_then(|ep| {
                        ep.get("status")
                            .and_then(Value::as_str)
                            .map(|s| s == "final_approved")
                    })
                    .unwrap_or(false);
                let stop_reason = if final_approved && !production.auto_publish_enabled(&ep_id) {
                    "auto-publish disabled"
                } else {
                    ""
                };
                let _ = repo.update_schedule_run(
                    &run_id,
                    &json!({
                        "status": "succeeded",
                        "gate_code": "",
                        "gate_detail": "",
                        "gate_retry_at": null,
                        "error": stop_reason,
                        "finished_at": now_iso,
                    }),
                );
            }
            Err(msg) => {
                let attempts = run_i64(&current, "attempts").max(0) as u32;
                let exhausted = attempts >= config.max_attempts_per_day.max(1);
                let retry_at = if exhausted {
                    Value::Null
                } else {
                    json!(iso_at(
                        Utc::now()
                            + ChronoDuration::seconds(config.discover_backoff_seconds.max(1))
                    ))
                };
                let _ = repo.update_schedule_run(
                    &run_id,
                    &json!({
                        "status": "failed",
                        "gate_code": "pipeline_failed",
                        "gate_detail": msg,
                        "gate_retry_at": retry_at,
                        "error": msg,
                        "finished_at": now_iso,
                    }),
                );
                tracing::error!(run_id = %run_id, error = %msg, "Scheduled pipeline failed");
            }
        }
    });
}

/// One scheduler tick: evaluate each enabled mode independently against its own cron.
/// Returns the attempt outcomes for observability/tests.
pub async fn production_scheduler_tick(
    state: &AppState,
    now: DateTime<Utc>,
    config: &SchedulerConfig,
) -> Vec<Value> {
    let policy_path = state
        .config_dir
        .join("prompt")
        .join("channel_manager.yaml");
    let policy = studio_core::channel_manager::load_channel_manager_policy(Some(&policy_path))
        .unwrap_or_else(|_| json!({}));
    let timezone = schedule_timezone_from_policy(&policy);
    let schedules = production_schedules_from_policy(&policy);
    let today = local_date(now, &timezone);
    let max_attempts = config.max_attempts_per_day.max(1);
    let mut outcomes = Vec::new();

    for entry in schedules {
        if !entry.enabled {
            continue;
        }
        let mode = entry.mode.clone();
        let cron_valid = parse_daily_cron(&entry.cron_local).is_ok();
        let due = if cron_valid {
            is_schedule_due(&entry.cron_local, &timezone, now).unwrap_or(false)
        } else {
            // Still record an invalid_cron run instead of guessing a trigger time.
            true
        };
        if !due {
            continue;
        }
        let project_id = match state.default_project_id() {
            Ok(id) => id,
            Err(err) => {
                tracing::error!(mode = %mode, error = ?err, "Scheduler could not resolve project");
                continue;
            }
        };
        let run = match state
            .repository
            .ensure_cron_schedule_run(&project_id, &mode, &today)
        {
            Ok(run) => run,
            Err(err) => {
                tracing::error!(mode = %mode, error = %err, "Scheduler could not create run row");
                continue;
            }
        };
        let status = run_str(&run, "status");
        if status == "succeeded" || status == "running" {
            continue;
        }
        if status == "failed" || status == "waiting" {
            let attempts = run_i64(&run, "attempts").max(0) as u32;
            if attempts >= max_attempts {
                continue;
            }
            if retry_at_future(&run, now) {
                continue;
            }
        }
        tracing::info!(
            mode = %mode,
            project_id = %project_id,
            run_id = %run_str(&run, "id"),
            day = %today,
            "Scheduled production run evaluating gates"
        );
        let outcome =
            attempt_schedule_run(state, &project_id, &mode, &run, &entry.cron_local, now, config)
                .await;
        outcomes.push(json!({
            "mode": mode,
            "project_id": project_id,
            "started": outcome.started,
            "gate": outcome.gate.as_ref().map(GateBlock::to_json),
            "run": outcome.run,
        }));
    }
    outcomes
}

// ── Recovery worker for stalled episodes ────────────────────────────────────

pub const RECOVERY_BASE_COOLDOWN: Duration = Duration::from_secs(15 * 60);
pub const RECOVERY_MAX_COOLDOWN: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryCooldown {
    pub failures: u32,
    pub until: Instant,
}

/// Exponential cooldown per episode: 15m, 30m, 1h, 2h, capped at 4h.
pub fn recovery_cooldown_for_failures(failures: u32) -> Duration {
    let exp = failures.saturating_sub(1).min(4);
    let secs = RECOVERY_BASE_COOLDOWN
        .as_secs()
        .saturating_mul(1u64 << exp);
    Duration::from_secs(secs.min(RECOVERY_MAX_COOLDOWN.as_secs()))
}

/// Oldest stalled episode not in cooldown. Parked/quota-wait/active episodes are never picked.
pub fn next_recovery_candidate(
    snapshots: &[EpisodeSnapshot],
    cooldowns: &HashMap<String, RecoveryCooldown>,
    now: Instant,
    pipeline_owner: Option<&str>,
) -> Option<Value> {
    let mut candidates: Vec<&Value> = snapshots
        .iter()
        .filter(|s| classify_snapshot(s, pipeline_owner) == EpisodeActivityClass::Stalled)
        .filter(|s| {
            let id = episode_id(&s.episode);
            !id.is_empty()
                && cooldowns
                    .get(id)
                    .is_none_or(|cd| cd.until <= now)
        })
        .map(|s| &s.episode)
        .collect();
    candidates.sort_by(|a, b| {
        episode_updated_at(a)
            .cmp(episode_updated_at(b))
            .then_with(|| episode_id(a).cmp(episode_id(b)))
    });
    candidates.first().map(|ep| (*ep).clone())
}

/// Oldest stalled episode for a specific production mode lane, not in cooldown.
pub fn next_recovery_candidate_for_mode(
    snapshots: &[EpisodeSnapshot],
    mode: &str,
    cooldowns: &HashMap<String, RecoveryCooldown>,
    now: Instant,
    mode_owner: Option<&str>,
) -> Option<Value> {
    let target = normalize_episode_mode(mode);
    let mut candidates: Vec<&Value> = snapshots
        .iter()
        .filter(|s| episode_mode(&s.episode) == target)
        .filter(|s| classify_snapshot(s, mode_owner) == EpisodeActivityClass::Stalled)
        .filter(|s| {
            let id = episode_id(&s.episode);
            !id.is_empty() && cooldowns.get(id).is_none_or(|cd| cd.until <= now)
        })
        .map(|s| &s.episode)
        .collect();
    candidates.sort_by(|a, b| {
        episode_updated_at(a)
            .cmp(episode_updated_at(b))
            .then_with(|| episode_id(a).cmp(episode_id(b)))
    });
    candidates.first().map(|ep| (*ep).clone())
}

async fn run_recovery_for_episode(
    state: AppState,
    lease: PipelineLease,
    ep_id: String,
    status: String,
) -> (String, String, Result<(), String>) {
    let _lease = lease;
    let at = utc_now_py_iso();
    match state.production.resume(&ep_id, true).await {
        Ok(_) => {
            let _ = state.repository.add_activity(
                &ep_id,
                "recovery_worker",
                &format!("Đã tự phục hồi episode {ep_id} (trạng thái {status})."),
            );
            tracing::info!(episode_id = %ep_id, status = %status, "recovery worker resumed stalled episode");
            let mut rs = state.recovery_state.write().await;
            rs.last_action = Some(json!({
                "action": "resume_episode",
                "episode_id": ep_id,
                "ok": true,
                "at": at,
            }));
            rs.last_error.clear();
            (ep_id, at, Ok(()))
        }
        Err(err) => {
            let msg = crate::error::scrub_secret_text(&err.to_string());
            let _ = state.repository.add_activity(
                &ep_id,
                "recovery_worker",
                &format!("Lỗi tự phục hồi episode {ep_id}: {msg}"),
            );
            tracing::error!(episode_id = %ep_id, error = %msg, "recovery worker resume failed; cooling down");
            let mut rs = state.recovery_state.write().await;
            rs.last_action = Some(json!({
                "action": "resume_episode",
                "episode_id": ep_id,
                "ok": false,
                "error": msg,
                "at": at,
            }));
            rs.last_error = msg.clone();
            (ep_id, at, Err(msg))
        }
    }
}

fn apply_recovery_cooldown(
    cooldowns: &mut HashMap<String, RecoveryCooldown>,
    ep_id: String,
    outcome: &Result<(), String>,
    now: Instant,
) {
    match outcome {
        Ok(()) => {
            cooldowns.remove(&ep_id);
        }
        Err(_) => {
            let failures = cooldowns
                .get(&ep_id)
                .map(|cd| cd.failures.saturating_add(1))
                .unwrap_or(1);
            let cooldown = recovery_cooldown_for_failures(failures);
            cooldowns.insert(
                ep_id,
                RecoveryCooldown {
                    failures,
                    until: now + cooldown,
                },
            );
        }
    }
}

/// One recovery tick: evaluate every mode lane independently and run each free mode's oldest
/// stalled episode concurrently via `JoinSet`. Returns `true` when at least one mode ran.
pub async fn recovery_worker_tick(
    state: &AppState,
    cooldowns: &mut HashMap<String, RecoveryCooldown>,
    now: Instant,
) -> bool {
    if kill_switch_active(state) {
        return false;
    }
    {
        let mut rs = state.recovery_state.write().await;
        rs.last_scan_at = Some(utc_now_py_iso());
    }
    let snapshots = episode_snapshots(state);
    let mut work: Vec<(PipelineLease, String, String)> = Vec::new();
    for mode in SCHEDULE_MODES {
        let mode_has_active_job = snapshots
            .iter()
            .any(|s| episode_mode(&s.episode) == mode && s.has_active_job);
        if mode_has_active_job {
            continue;
        }
        let Some(lease) = state.try_lock_pipeline_for_mode(mode, "") else {
            continue;
        };
        let Some(episode) = next_recovery_candidate_for_mode(&snapshots, mode, cooldowns, now, None)
        else {
            continue;
        };
        let ep_id = episode_id(&episode).to_string();
        let status = episode
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        lease.set_episode(&ep_id);
        work.push((lease, ep_id, status));
    }
    if work.is_empty() {
        return false;
    }

    let mut set = tokio::task::JoinSet::new();
    for (lease, ep_id, status) in work {
        let st = state.clone();
        set.spawn(async move { run_recovery_for_episode(st, lease, ep_id, status).await });
    }
    while let Some(joined) = set.join_next().await {
        if let Ok((ep_id, _at, outcome)) = joined {
            apply_recovery_cooldown(cooldowns, ep_id, &outcome, now);
        }
    }
    true
}

pub fn spawn_recovery_worker(
    state: AppState,
    mut stop_rx: oneshot::Receiver<()>,
) -> Option<tokio::task::JoinHandle<()>> {
    let (enabled, interval_seconds) = match state.recovery_state.try_read() {
        Ok(rs) => (rs.enabled, rs.interval_seconds.max(5)),
        Err(_) => (true, 300),
    };
    if !enabled {
        return None;
    }
    Some(tokio::spawn(async move {
        let cooldowns = std::sync::Arc::new(tokio::sync::Mutex::new(
            HashMap::<String, RecoveryCooldown>::new(),
        ));
        tokio::select! {
            _ = &mut stop_rx => return,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_seconds));
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                _ = ticker.tick() => {
                    if kill_switch_active(&state) {
                        continue;
                    }
                    {
                        let mut rs = state.recovery_state.write().await;
                        rs.last_scan_at = Some(utc_now_py_iso());
                    }
                    let snapshots = episode_snapshots(&state);
                    let now = Instant::now();
                    for mode in SCHEDULE_MODES {
                        let mode_has_active_job = snapshots
                            .iter()
                            .any(|s| episode_mode(&s.episode) == mode && s.has_active_job);
                        if mode_has_active_job {
                            continue;
                        }
                        let Some(lease) = state.try_lock_pipeline_for_mode(mode, "") else {
                            continue;
                        };
                        let candidate = {
                            let guard = cooldowns.lock().await;
                            next_recovery_candidate_for_mode(&snapshots, mode, &guard, now, None)
                        };
                        let Some(episode) = candidate else {
                            continue;
                        };
                        let ep_id = episode_id(&episode).to_string();
                        let status = episode
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        lease.set_episode(&ep_id);
                        let st = state.clone();
                        let cds = cooldowns.clone();
                        tokio::spawn(async move {
                            let (ep_id, _at, outcome) =
                                run_recovery_for_episode(st, lease, ep_id, status).await;
                            let mut guard = cds.lock().await;
                            apply_recovery_cooldown(&mut guard, ep_id, &outcome, Instant::now());
                        });
                    }
                }
            }
        }
    }))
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

    // Per-mode production scheduler (cron from `production_schedules`, runs in DB).
    if let Ok(n) = state
        .repository
        .fail_orphaned_schedule_runs("server restarted while run was in progress")
    {
        if n > 0 {
            tracing::warn!(count = n, "Marked orphaned running schedule runs as failed");
        }
    }
    let orphan_jobs = fail_orphaned_jobs(&state.repository);
    if orphan_jobs > 0 {
        tracing::warn!(count = orphan_jobs, "Marked orphaned running jobs as failed");
    }
    let (sched_stop_tx, mut sched_stop_rx) = oneshot::channel::<()>();
    let sched_state = state.clone();
    let scheduler_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = &mut sched_stop_rx => break,
                _ = ticker.tick() => {
                    let config = SchedulerConfig::from_env();
                    let _ = production_scheduler_tick(&sched_state, Utc::now(), &config).await;
                }
            }
        }
    });

    let (recovery_stop_tx, recovery_stop_rx) = oneshot::channel::<()>();
    let recovery_handle = spawn_recovery_worker(state.clone(), recovery_stop_rx);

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
    let _ = recovery_stop_tx.send(());
    let _ = batch_stop_tx.send(());
    let _ = quota_stop_tx.send(());
    if let Some(handle) = watchdog_handle {
        let _ = handle.await;
    }
    let _ = scheduler_handle.await;
    if let Some(handle) = recovery_handle {
        let _ = handle.await;
    }
    if let Some(handle) = batch_handle {
        let _ = handle.await;
    }
    if let Some(handle) = quota_handle {
        let _ = handle.await;
    }
    acp_manager.shutdown_all().await;
    serve_result
}

#[cfg(test)]
mod scheduler_tests {
    use super::*;
    use chrono::TimeZone;

    fn ep(id: &str, mode: &str, status: &str, blocked: &str) -> Value {
        json!({
            "id": id,
            "production_mode": mode,
            "status": status,
            "blocked_reason": blocked,
            "updated_at": "2026-12-30T01:00:00Z",
        })
    }

    #[test]
    fn classifier_covers_in_flight_parked_stalled_terminal_and_empty_mode() {
        // Active in-flight: active job, pipeline guard owner, quota wait.
        assert_eq!(
            classify_episode(&ep("e1", "flow", "audio_ready", ""), true, None),
            EpisodeActivityClass::ActiveInFlight
        );
        assert_eq!(
            classify_episode(&ep("e1", "flow", "audio_ready", ""), false, Some("e1")),
            EpisodeActivityClass::ActiveInFlight
        );
        assert_eq!(
            classify_episode(
                &ep("e1", "flow", "video_ready", "flow_quota_wait:123:abc"),
                false,
                None
            ),
            EpisodeActivityClass::ActiveInFlight
        );
        // Parked: manual holds and awaiting_* review statuses.
        for (status, blocked) in [
            ("audio_ready", "manual_hold"),
            ("audio_ready", "missing_scene_spec"),
            ("awaiting_script_review", ""),
            ("awaiting_asset_review", ""),
            ("awaiting_final_review", ""),
        ] {
            assert_eq!(
                classify_episode(&ep("e2", "flow", status, blocked), false, None),
                EpisodeActivityClass::Parked,
                "expected parked for {status}/{blocked}"
            );
        }
        // Terminal statuses.
        for status in [
            "published",
            "failed",
            "blocked",
            "completed",
            "scheduled",
            "final_approved",
            "discovered",
        ] {
            assert_eq!(
                classify_episode(&ep("e3", "flow", status, ""), false, None),
                EpisodeActivityClass::Terminal,
                "expected terminal for {status}"
            );
        }
        // Stalled: audio_ready with no job/guard/hold, or manual_media_required (auto-retried by recovery).
        assert_eq!(
            classify_episode(&ep("e4", "flow", "audio_ready", ""), false, None),
            EpisodeActivityClass::Stalled
        );
        assert_eq!(
            classify_episode(&ep("e4", "flow", "video_ready", "manual_media_required"), false, None),
            EpisodeActivityClass::Stalled
        );
        // unknown blocked reason still stalled (non-terminal, no job)
        assert_eq!(
            classify_episode(&ep("e4", "flow", "audio_ready", "gemini_missing_asset"), false, None),
            EpisodeActivityClass::Stalled
        );
        // Empty production_mode is treated as flow.
        assert_eq!(
            classify_episode(&ep("e5", "", "audio_ready", ""), false, None),
            EpisodeActivityClass::Stalled
        );
        assert_eq!(episode_mode(&ep("e5", "", "audio_ready", "")), "flow");
        assert_eq!(episode_mode(&ep("e5", "gemini", "audio_ready", "")), "gemini");
    }

    #[test]
    fn scheduler_uses_per_mode_in_flight_and_resumes_oldest_stalled() {
        let snapshots = vec![
            EpisodeSnapshot {
                episode: json!({"id": "old","production_mode":"flow","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-30T00:00:01Z"}),
                has_active_job: false,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "new","production_mode":"","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-30T00:00:05Z"}),
                has_active_job: false,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "active","production_mode":"flow","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-30T00:00:09Z"}),
                has_active_job: true,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "parked","production_mode":"flow","status":"audio_ready","blocked_reason":"manual_hold","updated_at":"2026-12-29T23:00:00Z"}),
                has_active_job: false,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "gem","production_mode":"gemini","status":"awaiting_final_review","blocked_reason":"","updated_at":"2026-12-29T22:00:00Z"}),
                has_active_job: false,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "gemstall","production_mode":"gemini","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-29T22:00:00Z"}),
                has_active_job: false,
                has_publication: false,
            },
        ];
        // Flow has an active in-flight episode (not blocked by parked/stalled).
        let active = active_in_flight_for_mode(&snapshots, "flow", None).expect("active flow");
        assert_eq!(episode_id(&active), "active");
        assert!(active_in_flight_for_mode(&snapshots, "gemini", None).is_none());
        // Stalled list excludes active/parked/terminal; oldest first; mode-independent.
        let stalled_flow: Vec<String> = stalled_episodes_for_mode(&snapshots, "flow", None)
            .iter()
            .map(|e| episode_id(e).to_string())
            .collect();
        assert_eq!(stalled_flow, vec!["old".to_string(), "new".to_string()]);
        let stalled_gem = stalled_episodes_for_mode(&snapshots, "gemini", None);
        assert_eq!(stalled_gem.len(), 1);
        assert_eq!(episode_id(&stalled_gem[0]), "gemstall");
        assert_eq!(
            next_scheduled_action(&snapshots, "flow", None),
            ScheduledAction::ResumeEpisode("old".to_string())
        );
        assert_eq!(
            next_scheduled_action(&snapshots, "code", None),
            ScheduledAction::CreateEpisode
        );
    }

    #[test]
    fn gates_evaluate_in_documented_order() {
        let active = ep("e1", "flow", "video_ready", "");
        // kill_switch beats everything.
        let g = evaluate_schedule_gates(true, "bad cron", false, Some(&active)).unwrap_err();
        assert_eq!(g.code, "kill_switch");
        // invalid_cron beats pipeline_busy / mode_in_flight.
        let g = evaluate_schedule_gates(false, "bad cron", false, Some(&active)).unwrap_err();
        assert_eq!(g.code, "invalid_cron");
        // pipeline_busy beats mode_in_flight.
        let g = evaluate_schedule_gates(false, "0 9 * * *", false, Some(&active)).unwrap_err();
        assert_eq!(g.code, "pipeline_busy");
        // mode_in_flight when pipeline free but mode active.
        let g = evaluate_schedule_gates(false, "0 9 * * *", true, Some(&active)).unwrap_err();
        assert_eq!(g.code, "mode_in_flight");
        assert!(g.detail.contains("e1"));
        assert!(g.detail.contains("video_ready"));
        assert!(evaluate_schedule_gates(false, "0 9 * * *", true, None).is_ok());
    }

    #[test]
    fn recovery_cooldown_is_exponential_and_capped() {
        assert_eq!(recovery_cooldown_for_failures(1), Duration::from_secs(15 * 60));
        assert_eq!(recovery_cooldown_for_failures(2), Duration::from_secs(30 * 60));
        assert_eq!(recovery_cooldown_for_failures(3), Duration::from_secs(60 * 60));
        assert_eq!(recovery_cooldown_for_failures(4), Duration::from_secs(120 * 60));
        assert_eq!(recovery_cooldown_for_failures(5), Duration::from_secs(4 * 60 * 60));
        assert_eq!(recovery_cooldown_for_failures(9), Duration::from_secs(4 * 60 * 60));
    }

    #[test]
    fn recovery_candidate_skips_parked_quota_active_and_cooled_down() {
        let now = Instant::now();
        let snapshots = vec![
            EpisodeSnapshot {
                episode: json!({"id": "parked","production_mode":"flow","status":"awaiting_script_review","blocked_reason":"","updated_at":"2026-12-29T00:00:00Z"}),
                has_active_job: false,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "quota","production_mode":"flow","status":"video_ready","blocked_reason":"flow_quota_wait:1","updated_at":"2026-12-29T00:00:00Z"}),
                has_active_job: false,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "active","production_mode":"flow","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-29T00:00:00Z"}),
                has_active_job: true,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "cool","production_mode":"flow","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-29T00:00:01Z"}),
                has_active_job: false,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "stalled-old","production_mode":"flow","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-29T00:00:02Z"}),
                has_active_job: false,
                has_publication: false,
            },
            EpisodeSnapshot {
                episode: json!({"id": "stalled-new","production_mode":"gemini","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-29T00:00:03Z"}),
                has_active_job: false,
                has_publication: false,
            },
        ];
        let mut cooldowns = HashMap::new();
        cooldowns.insert(
            "cool".to_string(),
            RecoveryCooldown {
                failures: 1,
                until: now + Duration::from_secs(60),
            },
        );
        let picked = next_recovery_candidate(&snapshots, &cooldowns, now, None).unwrap();
        assert_eq!(episode_id(&picked), "stalled-old");
        // Once cooldown expires the previously cooled episode (older) wins.
        let later = now + Duration::from_secs(61);
        let picked = next_recovery_candidate(&snapshots, &cooldowns, later, None).unwrap();
        assert_eq!(episode_id(&picked), "cool");
        // Guard owner makes an episode active and it is never chosen.
        let only_active = vec![EpisodeSnapshot {
            episode: json!({"id": "owned","production_mode":"flow","status":"audio_ready","blocked_reason":"","updated_at":"2026-12-29T00:00:00Z"}),
            has_active_job: false,
            has_publication: false,
        }];
        assert!(next_recovery_candidate(&only_active, &HashMap::new(), now, Some("owned")).is_none());
    }

    #[test]
    fn scheduler_config_env_defaults_and_clamps() {
        // Explicit struct values are what tests pass; from_env must at least be sane defaults.
        let cfg = SchedulerConfig {
            max_attempts_per_day: 3,
            discover_backoff_seconds: 600,
        };
        assert_eq!(cfg.max_attempts_per_day, 3);
        let env_cfg = SchedulerConfig::from_env();
        assert!(env_cfg.max_attempts_per_day >= 1);
        assert!(env_cfg.discover_backoff_seconds >= 1);
        let _ = Utc.with_ymd_and_hms(2026, 12, 30, 2, 0, 0).unwrap();
    }

    #[test]
    fn startup_sweep_fails_running_jobs_without_lease() {
        let repo = studio_db::StudioRepository::open_in_memory().expect("repo");
        let project = repo.create_project("P", "", "").expect("project");
        let project_id = project["id"].as_str().unwrap();
        let episode = repo
            .create_episode(project_id, "Ep", "", "story", "flow")
            .expect("episode");
        let ep_id = episode["id"].as_str().unwrap();
        let orphan = repo.create_job(ep_id, "assets", None, None, None).expect("job1");
        let queued = repo.create_job(ep_id, "video", None, None, None).expect("job2");
        let orphan_id = orphan["id"].as_str().unwrap();
        let queued_id = queued["id"].as_str().unwrap();
        repo.update_job(orphan_id, Some("running"), None, None, None).unwrap();

        assert_eq!(fail_orphaned_jobs(&repo), 1);

        let jobs = repo.list_jobs(ep_id).unwrap();
        let find = |id: &str| jobs.iter().find(|j| j["id"] == id).cloned().unwrap();
        assert_eq!(find(orphan_id)["status"], "failed");
        assert!(find(orphan_id)["error"].as_str().unwrap().contains("orphaned"));
        assert_eq!(find(queued_id)["status"], "queued");
    }
}
