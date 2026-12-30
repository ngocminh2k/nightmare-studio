//! Lease-based queue worker executing claimed `'running'` jobs via `runner.run(job_id, true)`.
//!
//! Mirrors `app/platform/worker.py` (D-105 / §5.2–5.4) and fixes the Python worker deadlock
//! where claimed `'running'` jobs were skipped unless `allow_running == true`.

use crate::error::PipelineResult;
use crate::scheduler::{ClockFn, Scheduler, DEFAULT_LEASE_SECONDS};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use studio_db::StudioRepository;

pub const DEFAULT_POLL_INTERVAL_S: f64 = 5.0;

/// Minimal runner contract required by [`Worker`].
#[async_trait]
pub trait JobExecutor: Send + Sync {
    async fn run(&self, job_id: &str, allow_running: bool) -> PipelineResult<Value>;
}

#[derive(Clone)]
pub struct Worker {
    pub worker_id: String,
    pub repository: StudioRepository,
    pub runner: Arc<dyn JobExecutor>,
    pub scheduler: Scheduler,
    pub lease_seconds: i64,
    pub poll_interval_s: f64,
    clock: ClockFn,
    stop: Arc<AtomicBool>,
    held: Arc<Mutex<BTreeMap<String, Value>>>,
}

impl Worker {
    pub fn new(
        worker_id: impl Into<String>,
        repository: StudioRepository,
        runner: Arc<dyn JobExecutor>,
        scheduler: Scheduler,
    ) -> Self {
        let start = Instant::now();
        Self {
            worker_id: worker_id.into(),
            repository,
            runner,
            scheduler,
            lease_seconds: DEFAULT_LEASE_SECONDS,
            poll_interval_s: DEFAULT_POLL_INTERVAL_S,
            clock: Arc::new(move || start.elapsed().as_secs_f64()),
            stop: Arc::new(AtomicBool::new(false)),
            held: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn with_poll_interval(mut self, seconds: f64) -> Self {
        self.poll_interval_s = seconds.max(0.0);
        self
    }

    pub fn with_lease_seconds(mut self, seconds: i64) -> Self {
        self.lease_seconds = seconds.max(1);
        self
    }

    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Run one tick: claim a runnable job and execute it with `allow_running = true`.
    pub async fn run_once(&self) -> Option<Value> {
        if self.stopped() {
            return None;
        }
        let job = self.scheduler.tick(&self.worker_id, "")?;
        Some(self.run_job(&job).await)
    }

    /// Execute an already-claimed job, settle costs/units/leases, and plan the next stage.
    pub async fn run_job(&self, job: &Value) -> Value {
        let job_id = job.get("id").and_then(Value::as_str).unwrap_or("");
        if let Ok(mut held) = self.held.lock() {
            held.insert(job_id.to_string(), job.clone());
        }
        let started = (self.clock)();
        let outcome = self.execute(job_id).await;
        let duration = ((self.clock)() - started).max(0.0);
        self.settle(job, Some(&outcome), duration);
        outcome
    }

    async fn execute(&self, job_id: &str) -> Value {
        let _ = self.repository.add_job_event(
            job_id,
            "info",
            &format!("Worker {} started", self.worker_id),
        );
        match self.runner.run(job_id, true).await {
            Ok(outcome) => {
                let status = outcome
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                let level = if status == "completed" {
                    "success"
                } else {
                    "error"
                };
                let _ = self.repository.add_job_event(
                    job_id,
                    level,
                    &format!("Worker {} finished", self.worker_id),
                );
                outcome
            }
            Err(err) => {
                let message = err.to_string();
                let _ = self.repository.add_job_event(job_id, "error", &message);
                let blocked_payload = err.blocked_reason().map(|reason| {
                    let _ = self.repository.add_job_event(job_id, "blocked", reason);
                    json!({
                        "blocked_reason": reason,
                        "unavailable_scenes": err.unavailable_scenes(),
                    })
                });
                self.repository
                    .update_job(
                        job_id,
                        Some("failed"),
                        Some(100),
                        Some(&message),
                        blocked_payload.as_ref(),
                    )
                    .ok()
                    .flatten()
                    .unwrap_or_else(
                        || json!({ "id": job_id, "status": "failed", "error": message }),
                    )
            }
        }
    }

    fn settle(&self, job: &Value, result: Option<&Value>, duration_s: f64) {
        let job_id = job.get("id").and_then(Value::as_str).unwrap_or("");
        if let Ok(mut held) = self.held.lock() {
            held.remove(job_id);
        }
        if let Some(res) = result {
            let _ = self.scheduler.account(job, duration_s, Some(res));
        }
        self.report_units(job, result);
        self.scheduler.release(&self.worker_id, job);
        self.advance(job);
    }

    fn report_units(&self, job: &Value, result: Option<&Value>) {
        let mut units = 0usize;
        if let Some(res) = result {
            // Check top-level or nested `result` object (JobRunner returns full job row).
            let inner = res.get("result").filter(|v| v.is_object()).unwrap_or(res);
            for key in ["clip_count", "units", "scene_count"] {
                if let Some(val) = inner.get(key).and_then(Value::as_u64) {
                    if val > 0 {
                        units = val as usize;
                        break;
                    }
                }
            }
        }
        if units == 0 {
            units = 1;
        }
        let _ = self.scheduler.report_units(job, units);
    }

    fn advance(&self, job: &Value) {
        let episode_id = job.get("episode_id").and_then(Value::as_str).unwrap_or("");
        if episode_id.is_empty() {
            return;
        }
        if let Ok(Some(episode)) = self.repository.get_episode(episode_id) {
            let _ = self.scheduler.plan(&episode);
        }
    }

    /// Loop continuously until [`Self::stop`] is called or `max_iterations` is reached.
    pub async fn run_forever(
        &self,
        max_iterations: Option<usize>,
        poll_interval_s: Option<f64>,
    ) -> usize {
        let interval = poll_interval_s.unwrap_or(self.poll_interval_s).max(0.0);
        let mut iterations = 0usize;
        while !self.stopped() {
            let _ = self.run_once().await;
            iterations += 1;
            if let Some(max) = max_iterations {
                if iterations >= max {
                    break;
                }
            }
            if self.stopped() {
                break;
            }
            if interval > 0.0 {
                tokio::time::sleep(Duration::from_secs_f64(interval)).await;
            } else {
                tokio::task::yield_now().await;
            }
        }
        iterations
    }

    /// Snapshot of worker + scheduler queue and resource states.
    pub fn status_snapshot(&self) -> Value {
        let mut snapshot = self.scheduler.status();
        let held_jobs: Vec<String> = self
            .held
            .lock()
            .map(|h| h.keys().cloned().collect())
            .unwrap_or_default();
        if let Some(obj) = snapshot.as_object_mut() {
            obj.insert("worker_id".to_string(), json!(self.worker_id));
            obj.insert("stopped".to_string(), json!(self.stopped()));
            obj.insert("held_jobs".to_string(), json!(held_jobs));
        }
        snapshot
    }
}
