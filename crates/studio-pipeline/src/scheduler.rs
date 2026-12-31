//! Resource-based scheduler: queue + union-find resource leases + fairness + budgets + kill switch.
//!
//! Mirrors `app/platform/scheduler.py` (D-105 / P-6 / I-06).

use crate::error::{PipelineError, PipelineResult};
use chrono::{SecondsFormat, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use studio_core::config_loader::{load_config, ResourceSpec, StudioConfig};
use studio_db::StudioRepository;

pub const DEFAULT_PRIORITY: i64 = 100;
pub const YIELD_PRIORITY: i64 = 50;
pub const DEFAULT_LEASE_SECONDS: i64 = 600;
pub const KILL_SWITCH_ENV: &str = "NIGHTMARE_KILL_SWITCH";
pub const VIDEO_CONCURRENCY_ENV: &str = "NIGHTMARE_VIDEO_CONCURRENCY";
const TRUTHY: &[&str] = &["1", "true", "yes", "on"];
const TERMINAL_STATUSES: &[&str] = &["published", "failed", "blocked", "discovered"];

pub const STAGE_RESOURCES: &[(&str, &str)] = &[
    ("rewrite", "code.render"),
    ("storyboard", "code.render"),
    ("assets", "code.render"),
    ("starting_frames", "muse.image"),
    ("audio", "tts.gpu"),
    ("video", "muse.video"),
    ("assemble", "ffmpeg.mix"),
    ("publish", "publish"),
];

pub const MODE_C_STAGE_RESOURCES: &[(&str, &str)] = &[
    ("rewrite", "gemini.api"),
    ("storyboard", "gemini.api"),
    ("assets", "gemini.api"),
    ("starting_frames", "gemini.api"),
    ("video", "code.render"),
    ("audio", "tts.gpu"),
    ("assemble", "ffmpeg.mix"),
    ("publish", "publish"),
];

pub fn stage_resource(kind: &str, production_mode: &str) -> &'static str {
    let mode = production_mode.trim().to_lowercase();
    if mode == "gemini" {
        return MODE_C_STAGE_RESOURCES
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, v)| *v)
            .unwrap_or("");
    }
    if kind == "video" && mode == "code" {
        return "code.render";
    }
    STAGE_RESOURCES
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, v)| *v)
        .unwrap_or("")
}

pub fn ready_stages(episode: &Value) -> &'static [&'static str] {
    let status = episode.get("status").and_then(Value::as_str).unwrap_or("");
    match status {
        "selected" => &["rewrite"],
        "script_approved" => &["storyboard"],
        "storyboarded" => &["starting_frames"],
        "awaiting_asset_review" => &["starting_frames"],
        "assets_approved" => &["assets", "starting_frames"],
        "assets_ready" => &["audio"],
        "audio_ready" => &["video"],
        "video_ready" => &["assemble"],
        "final_approved" => &["publish"],
        _ => &[],
    }
}

fn pipeline_order(status: &str) -> i32 {
    match status {
        "discovered" => 0,
        "selected" => 1,
        "rewritten" => 2,
        "awaiting_script_review" => 3,
        "script_approved" => 4,
        "storyboarded" => 5,
        "awaiting_asset_review" => 6,
        "assets_approved" => 7,
        "assets_ready" => 8,
        "audio_ready" => 9,
        "video_ready" => 10,
        "awaiting_final_review" => 11,
        "final_approved" => 12,
        "published" => 13,
        "failed" | "blocked" => 99,
        _ => -1,
    }
}

fn stage_completion_status(kind: &str) -> Option<&'static str> {
    match kind {
        "rewrite" => Some("rewritten"),
        "storyboard" => Some("storyboarded"),
        "starting_frames" => Some("storyboarded"),
        "assets" => Some("assets_approved"),
        "audio" => Some("audio_ready"),
        "video" => Some("video_ready"),
        "assemble" => Some("awaiting_final_review"),
        "publish" => Some("published"),
        _ => None,
    }
}

fn resource_capability(resource: &str) -> Option<&'static str> {
    match resource {
        "muse.video" | "flow.render" => Some("video"),
        "muse.image" | "flow.image" => Some("image"),
        "tts.gpu" => Some("tts"),
        _ => None,
    }
}

pub fn job_dedupe_key(episode_id: &str, kind: &str, extra: &[String]) -> String {
    let mut parts = vec![episode_id.to_string(), kind.to_string()];
    parts.extend(extra.iter().cloned());
    parts.join(":")
}

pub const MAX_VIDEO_CONCURRENCY: i64 = 16;

pub fn resolve_video_concurrency(resource_limit: i64, env_override: Option<&str>) -> usize {
    let mut limit = resource_limit;
    if let Some(raw) = env_override {
        if let Ok(parsed) = raw.trim().parse::<i64>() {
            limit = parsed;
        }
    }
    limit.clamp(1, MAX_VIDEO_CONCURRENCY) as usize
}

pub fn video_concurrency(config: Option<&StudioConfig>) -> usize {
    let owned;
    let cfg = match config {
        Some(c) => c,
        None => match load_config(None) {
            Ok(c) => {
                owned = c;
                &owned
            }
            Err(_) => return 1,
        },
    };
    let limit = cfg
        .resource("muse.video")
        .or_else(|_| cfg.resource("flow.render"))
        .map(|r| r.concurrency as i64)
        .unwrap_or(1);
    let env_val = std::env::var(VIDEO_CONCURRENCY_ENV).ok();
    resolve_video_concurrency(limit, env_val.as_deref())
}

fn now_micros_iso() -> String {
    let s = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    if let Some(stripped) = s.strip_suffix('Z') {
        format!("{stripped}+00:00")
    } else {
        s
    }
}

fn now_secs_iso() -> String {
    let s = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    if let Some(stripped) = s.strip_suffix('Z') {
        format!("{stripped}+00:00")
    } else {
        s
    }
}

fn exec_file_sql(
    repo: &StudioRepository,
    f: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> PipelineResult<bool> {
    let Some(path) = repo.database_path() else {
        return Ok(false);
    };
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    f(&conn)?;
    Ok(true)
}

/// Queue a job with resource, priority, dedupe key, microsecond FIFO timestamp, and optional params.
pub fn enqueue_job(
    repo: &StudioRepository,
    episode_id: &str,
    kind: &str,
    resource: &str,
    priority: i64,
    dedupe_key: &str,
    params: Option<&Value>,
) -> PipelineResult<Value> {
    if repo.get_episode(episode_id)?.is_none() {
        return Err(PipelineError::NotFound(format!(
            "Episode does not exist: {episode_id}"
        )));
    }
    let job = repo.create_job(
        episode_id,
        kind,
        Some(priority),
        Some(resource),
        Some(dedupe_key),
    )?;
    let job_id = job
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let created_at = now_micros_iso();
    let _ = exec_file_sql(repo, |conn| {
        conn.execute(
            "UPDATE jobs SET created_at = ?1 WHERE id = ?2",
            params![created_at, job_id],
        )?;
        Ok(())
    })?;
    if let Some(p) = params {
        let mut result_obj = repo
            .get_job(&job_id)?
            .and_then(|j| j.get("result").and_then(Value::as_object).cloned())
            .unwrap_or_default();
        result_obj.insert("params".to_string(), p.clone());
        let _ = repo.update_job(&job_id, None, None, None, Some(&Value::Object(result_obj)))?;
    }
    repo.get_job(&job_id)?
        .ok_or_else(|| PipelineError::NotFound(format!("Job {job_id}")))
}

// ---------------------------------------------------------------------------
// ResourcePool (union-find over `shared_lease_with`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ResourcePool {
    resources: BTreeMap<String, ResourceSpec>,
    groups: BTreeMap<String, String>,
}

impl ResourcePool {
    pub fn new(resources: BTreeMap<String, ResourceSpec>) -> Self {
        let mut parent: BTreeMap<String, String> =
            resources.keys().map(|k| (k.clone(), k.clone())).collect();

        fn find(parent: &mut BTreeMap<String, String>, name: &str) -> String {
            let mut root = name.to_string();
            while let Some(p) = parent.get(&root) {
                if p == &root {
                    break;
                }
                root = p.clone();
            }
            let mut cur = name.to_string();
            while let Some(p) = parent.get(&cur).cloned() {
                if p == root {
                    break;
                }
                parent.insert(cur, root.clone());
                cur = p;
            }
            root
        }

        fn union(parent: &mut BTreeMap<String, String>, left: &str, right: &str) {
            let mut a = find(parent, left);
            let mut b = find(parent, right);
            if a == b {
                return;
            }
            if b < a {
                std::mem::swap(&mut a, &mut b);
            }
            parent.insert(b, a);
        }

        for (name, spec) in &resources {
            for partner in &spec.shared_lease_with {
                if parent.contains_key(partner) {
                    union(&mut parent, name, partner);
                }
            }
        }

        let keys: Vec<String> = resources.keys().cloned().collect();
        let mut groups = BTreeMap::new();
        for key in keys {
            let root = find(&mut parent, &key);
            groups.insert(key, root);
        }
        Self { resources, groups }
    }

    pub fn resources(&self) -> &BTreeMap<String, ResourceSpec> {
        &self.resources
    }

    pub fn knows(&self, resource: &str) -> bool {
        self.resources.contains_key(resource)
    }

    pub fn group_of(&self, resource: &str) -> String {
        self.groups
            .get(resource)
            .cloned()
            .unwrap_or_else(|| resource.to_string())
    }

    pub fn members(&self, resource: &str) -> Vec<String> {
        let group = self.group_of(resource);
        let mut out: Vec<String> = self
            .groups
            .iter()
            .filter(|(_, g)| *g == &group)
            .map(|(name, _)| name.clone())
            .collect();
        out.sort();
        out
    }

    pub fn capacity(&self, resource: &str) -> usize {
        self.members(resource)
            .iter()
            .filter_map(|name| self.resources.get(name).map(|s| s.concurrency))
            .min()
            .unwrap_or(1)
    }

    pub fn batch_size(&self, resource: &str) -> Option<usize> {
        self.resources.get(resource).and_then(|s| s.batch_size)
    }

    pub fn cooldown_s(&self, resource: &str) -> f64 {
        self.members(resource)
            .iter()
            .filter_map(|name| self.resources.get(name).and_then(|s| s.cooldown_s))
            .fold(0.0_f64, f64::max)
    }

    pub fn reason(&self, resource: &str) -> &str {
        self.resources
            .get(resource)
            .map(|s| s.reason.as_str())
            .unwrap_or("")
    }
}

// ---------------------------------------------------------------------------
// ResourceGate (local holders + DB running count + cooldown)
// ---------------------------------------------------------------------------

pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

fn default_clock() -> ClockFn {
    let start = Instant::now();
    Arc::new(move || start.elapsed().as_secs_f64())
}

#[derive(Default)]
struct GateState {
    holders: HashMap<String, HashSet<String>>,
    owners: HashMap<String, String>,
    cooldown_until: HashMap<String, f64>,
}

#[derive(Clone)]
pub struct ResourceGate {
    pool: ResourcePool,
    repository: Option<StudioRepository>,
    clock: ClockFn,
    state: Arc<Mutex<GateState>>,
}

impl ResourceGate {
    pub fn new(
        pool: ResourcePool,
        repository: Option<StudioRepository>,
        clock: Option<ClockFn>,
    ) -> Self {
        Self {
            pool,
            repository,
            clock: clock.unwrap_or_else(default_clock),
            state: Arc::new(Mutex::new(GateState::default())),
        }
    }

    pub fn pool(&self) -> &ResourcePool {
        &self.pool
    }

    pub fn holders(&self, resource: &str) -> Vec<String> {
        let group = self.pool.group_of(resource);
        let Ok(st) = self.state.lock() else {
            return Vec::new();
        };
        let mut out: Vec<String> = st
            .holders
            .get(&group)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        out.sort();
        out
    }

    pub fn owner_of(&self, job_id: &str) -> String {
        self.state
            .lock()
            .ok()
            .and_then(|st| st.owners.get(job_id).cloned())
            .unwrap_or_default()
    }

    fn used_slots(&self, st: &GateState, resource: &str, exclude_job: &str) -> usize {
        let group = self.pool.group_of(resource);
        let local_count = st
            .holders
            .get(&group)
            .map(|s| s.iter().filter(|k| k.as_str() != exclude_job).count())
            .unwrap_or(0);
        let db_count = if let Some(ref repo) = self.repository {
            let member_owned = self.pool.members(resource);
            let member_refs: Vec<&str> = member_owned.iter().map(String::as_str).collect();
            let ex = if exclude_job.is_empty() {
                None
            } else {
                Some(exclude_job)
            };
            repo.count_running_jobs_for_resources(&member_refs, ex)
                .unwrap_or(0)
        } else {
            0
        };
        // Local slots reserved before DB write + DB running jobs (avoid double counting when same job excluded).
        local_count.max(db_count)
    }

    pub fn can_acquire(&self, resource: &str, exclude_job: &str) -> bool {
        if !self.pool.knows(resource) {
            return true;
        }
        let group = self.pool.group_of(resource);
        let Ok(st) = self.state.lock() else {
            return false;
        };
        let now = (self.clock)();
        if now < st.cooldown_until.get(&group).copied().unwrap_or(0.0) {
            return false;
        }
        self.used_slots(&st, resource, exclude_job) < self.pool.capacity(resource)
    }

    pub fn acquire(&self, resource: &str, holder: &str, job_id: &str) -> bool {
        if !self.pool.knows(resource) {
            return true;
        }
        let group = self.pool.group_of(resource);
        let Ok(mut st) = self.state.lock() else {
            return false;
        };
        let now = (self.clock)();
        if now < st.cooldown_until.get(&group).copied().unwrap_or(0.0) {
            return false;
        }
        if self.used_slots(&st, resource, job_id) >= self.pool.capacity(resource) {
            return false;
        }
        let key = if job_id.is_empty() {
            holder.to_string()
        } else {
            job_id.to_string()
        };
        st.holders.entry(group).or_default().insert(key.clone());
        st.owners.insert(key, holder.to_string());
        true
    }

    pub fn try_acquire(&self, resource: &str, holder: &str) -> bool {
        self.acquire(resource, holder, "")
    }

    pub fn release(&self, resource: &str, holder: &str, job_id: &str) {
        let group = self.pool.group_of(resource);
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        let key = if job_id.is_empty() { holder } else { job_id };
        if let Some(set) = st.holders.get_mut(&group) {
            set.remove(key);
            if set.is_empty() {
                st.holders.remove(&group);
            }
        }
        if !job_id.is_empty() {
            st.owners.remove(job_id);
        }
    }

    pub fn apply_cooldown(&self, resource: &str) -> f64 {
        let seconds = self.pool.cooldown_s(resource);
        if seconds <= 0.0 {
            return 0.0;
        }
        let group = self.pool.group_of(resource);
        if let Ok(mut st) = self.state.lock() {
            let target = (self.clock)() + seconds;
            let cur = st.cooldown_until.get(&group).copied().unwrap_or(0.0);
            st.cooldown_until.insert(group, cur.max(target));
        }
        seconds
    }

    pub fn cooldown_remaining(&self, resource: &str) -> f64 {
        let group = self.pool.group_of(resource);
        let Ok(st) = self.state.lock() else {
            return 0.0;
        };
        (st.cooldown_until.get(&group).copied().unwrap_or(0.0) - (self.clock)()).max(0.0)
    }

    pub fn snapshot(&self) -> Value {
        let mut out = Map::new();
        for name in self.pool.resources().keys() {
            let holders: Vec<Value> = self
                .holders(name)
                .into_iter()
                .map(|job_id| {
                    let worker_id = self.owner_of(&job_id);
                    json!({ "job_id": job_id, "worker_id": worker_id })
                })
                .collect();
            let cd = (self.cooldown_remaining(name) * 1000.0).round() / 1000.0;
            out.insert(
                name.clone(),
                json!({
                    "group": self.pool.group_of(name),
                    "capacity": self.pool.capacity(name),
                    "holders": holders,
                    "cooldown_remaining_s": cd,
                    "batch_size": self.pool.batch_size(name),
                    "reason": self.pool.reason(name),
                }),
            );
        }
        Value::Object(out)
    }
}

// ---------------------------------------------------------------------------
// Scheduler
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SchedulerState {
    units: HashMap<(String, String), usize>,
    yielded: HashSet<(String, String)>,
    holder: HashMap<String, String>,
    spend: HashMap<String, BTreeMap<String, f64>>,
    spend_loaded: HashSet<String>,
    caps_cache: HashMap<String, BTreeMap<String, f64>>,
    blocked: HashMap<String, String>,
    kill_reason: String,
}

#[derive(Clone)]
pub struct Scheduler {
    repository: StudioRepository,
    config: StudioConfig,
    pool: ResourcePool,
    gate: ResourceGate,
    state: Arc<Mutex<SchedulerState>>,
}

impl Scheduler {
    pub fn new(
        repository: StudioRepository,
        config: StudioConfig,
        gate: Option<ResourceGate>,
        clock: Option<ClockFn>,
    ) -> Self {
        let pool = ResourcePool::new(config.resources.clone());
        let active_gate = gate
            .unwrap_or_else(|| ResourceGate::new(pool.clone(), Some(repository.clone()), clock));
        Self {
            repository,
            config,
            pool,
            gate: active_gate,
            state: Arc::new(Mutex::new(SchedulerState::default())),
        }
    }

    pub fn from_default_config(repository: StudioRepository) -> PipelineResult<Self> {
        let cfg = load_config(None)?;
        Ok(Self::new(repository, cfg, None, None))
    }

    pub fn pool(&self) -> &ResourcePool {
        &self.pool
    }

    pub fn gate(&self) -> &ResourceGate {
        &self.gate
    }

    pub fn repository(&self) -> &StudioRepository {
        &self.repository
    }

    // ── Kill switch ─────────────────────────────────────────────────────────

    pub fn kill(&self, reason: &str) {
        let msg = if reason.trim().is_empty() {
            "dừng thủ công"
        } else {
            reason
        };
        if let Ok(mut st) = self.state.lock() {
            st.kill_reason = msg.to_string();
        }
        let _ = self.repository.set_kill_switch(true, msg);
    }

    pub fn clear_kill(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.kill_reason.clear();
        }
        let _ = self.repository.set_kill_switch(false, "");
    }

    pub fn kill_reason(&self) -> String {
        self.state
            .lock()
            .map(|st| st.kill_reason.clone())
            .unwrap_or_default()
    }

    pub fn is_killed(&self, project_id: Option<&str>) -> bool {
        if !self.kill_reason().is_empty() {
            return true;
        }
        if let Ok(env_val) = std::env::var(KILL_SWITCH_ENV) {
            if TRUTHY.contains(&env_val.trim().to_lowercase().as_str()) {
                return true;
            }
        }
        if let Ok(ks) = self.repository.get_kill_switch() {
            if ks.get("active").and_then(Value::as_bool) == Some(true) {
                return true;
            }
        }
        if let Some(pid) = project_id.filter(|s| !s.is_empty()) {
            return self.project_killed(pid);
        }
        false
    }

    fn project_killed(&self, project_id: &str) -> bool {
        let Ok(Some(row)) = self.repository.get_strategy(project_id) else {
            return false;
        };
        let Some(flags) = row.get("strategy").and_then(Value::as_object) else {
            return false;
        };
        ["kill_switch", "kill", "paused"]
            .iter()
            .any(|k| flags.get(*k).is_some_and(json_truthy))
    }

    // ── Multi-unit budgets ──────────────────────────────────────────────────

    fn caps(&self, episode_id: &str) -> BTreeMap<String, f64> {
        if let Ok(st) = self.state.lock() {
            if let Some(cached) = st.caps_cache.get(episode_id) {
                return cached.clone();
            }
        }
        let mut caps = BTreeMap::new();
        if let Some(obj) = self
            .config
            .strategic
            .raw
            .get("budget_caps")
            .and_then(Value::as_object)
        {
            for (k, v) in obj {
                if let Some(n) = json_to_f64(v) {
                    caps.insert(k.clone(), n);
                }
            }
        }
        if let Ok(Some(ep)) = self.repository.get_episode(episode_id) {
            if let Some(pid) = ep.get("project_id").and_then(Value::as_str) {
                if let Ok(Some(strat_row)) = self.repository.get_strategy(pid) {
                    if let Some(bc) = strat_row
                        .get("strategy")
                        .and_then(|s| s.get("budget_caps"))
                        .and_then(Value::as_object)
                    {
                        for (k, v) in bc {
                            if let Some(n) = json_to_f64(v) {
                                caps.insert(k.clone(), n);
                            }
                        }
                    }
                }
            }
        }
        if let Ok(mut st) = self.state.lock() {
            st.caps_cache.insert(episode_id.to_string(), caps.clone());
        }
        caps
    }

    pub fn spend(&self, episode_id: &str) -> BTreeMap<String, f64> {
        let already_loaded = self
            .state
            .lock()
            .map(|st| st.spend_loaded.contains(episode_id))
            .unwrap_or(false);
        if !already_loaded {
            let mut seeded = BTreeMap::new();
            if let Ok(jobs) = self.repository.list_jobs(episode_id) {
                for job in jobs {
                    if let Some(cost_obj) = job
                        .get("result")
                        .and_then(|r| r.get("cost"))
                        .and_then(Value::as_object)
                    {
                        for (unit, amount) in cost_obj {
                            if let Some(val) = json_to_f64(amount) {
                                *seeded.entry(unit.clone()).or_insert(0.0) += val;
                            }
                        }
                    }
                }
            }
            if let Ok(mut st) = self.state.lock() {
                st.spend_loaded.insert(episode_id.to_string());
                st.spend.insert(episode_id.to_string(), seeded);
            }
        }
        self.state
            .lock()
            .ok()
            .and_then(|st| st.spend.get(episode_id).cloned())
            .unwrap_or_default()
    }

    pub fn account(
        &self,
        job: &Value,
        duration_seconds: f64,
        result: Option<&Value>,
    ) -> BTreeMap<String, f64> {
        let episode_id = job.get("episode_id").and_then(Value::as_str).unwrap_or("");
        if episode_id.is_empty() {
            return BTreeMap::new();
        }
        let cost = self.cost_of(job, duration_seconds, result);
        if cost.is_empty() {
            return self.spend(episode_id);
        }
        let mut spend = self.spend(episode_id);
        for (unit, amount) in &cost {
            *spend.entry(unit.clone()).or_insert(0.0) += *amount;
        }
        if let Ok(mut st) = self.state.lock() {
            st.spend.insert(episode_id.to_string(), spend.clone());
        }
        self.persist_cost(job, &cost);
        let violation = self.cap_violation(episode_id, &spend);
        if !violation.is_empty() {
            self.mark_blocked(episode_id, &violation);
        }
        spend
    }

    fn cost_of(
        &self,
        job: &Value,
        duration_seconds: f64,
        result: Option<&Value>,
    ) -> BTreeMap<String, f64> {
        let mut out = BTreeMap::new();
        if let Some(cost_obj) = result
            .and_then(|r| r.get("cost"))
            .and_then(Value::as_object)
        {
            for (unit, amount) in cost_obj {
                if let Some(val) = json_to_f64(amount) {
                    out.insert(unit.clone(), val);
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        let resource = job.get("resource").and_then(Value::as_str).unwrap_or("");
        let Some(capability) = resource_capability(resource) else {
            return out;
        };
        let Some(route) = self.config.capabilities.get(capability) else {
            return out;
        };
        let Ok(provider) = self.config.provider(&route.primary) else {
            return out;
        };
        let Some(cost_obj) = provider.cost.as_object() else {
            return out;
        };
        let unit = cost_obj.get("unit").and_then(Value::as_str).unwrap_or("");
        if unit.is_empty() {
            return out;
        }
        let per = cost_obj
            .get("per")
            .and_then(Value::as_str)
            .unwrap_or("second")
            .to_lowercase();
        let amount = if matches!(per.as_str(), "second" | "seconds" | "s") {
            duration_seconds.max(0.0)
        } else {
            1.0
        };
        out.insert(unit.to_string(), amount);
        out
    }

    fn persist_cost(&self, job: &Value, cost: &BTreeMap<String, f64>) {
        let job_id = job.get("id").and_then(Value::as_str).unwrap_or("");
        if job_id.is_empty() || cost.is_empty() {
            return;
        }
        let Ok(Some(stored)) = self.repository.get_job(job_id) else {
            return;
        };
        let mut result_obj = stored
            .get("result")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut merged_cost = result_obj
            .get("cost")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (unit, amount) in cost {
            merged_cost.insert(unit.clone(), json!(*amount));
        }
        result_obj.insert("cost".to_string(), Value::Object(merged_cost));
        let _ =
            self.repository
                .update_job(job_id, None, None, None, Some(&Value::Object(result_obj)));
    }

    fn cap_violation(&self, episode_id: &str, spend: &BTreeMap<String, f64>) -> String {
        let caps = self.caps(episode_id);
        for (unit, limit) in caps {
            let used = spend.get(&unit).copied().unwrap_or(0.0);
            if used > limit {
                return format!(
                    "Budget cap exceeded: {unit} {used:.2} > cap {limit:.2}. \
                     Tập bị chặn; trần không được tự nới (D-45/D-66)."
                );
            }
        }
        String::new()
    }

    fn mark_blocked(&self, episode_id: &str, reason: &str) {
        if reason.is_empty() {
            return;
        }
        if let Ok(mut st) = self.state.lock() {
            st.blocked
                .insert(episode_id.to_string(), reason.to_string());
        }
        let now = now_secs_iso();
        // Match Python scheduler.py: mark episodes.status = 'blocked' directly on file-backed DBs.
        let updated = exec_file_sql(&self.repository, |conn| {
            conn.execute(
                "UPDATE episodes SET status = 'blocked', blocked_reason = ?1, updated_at = ?2 WHERE id = ?3",
                params![reason, now, episode_id],
            )?;
            Ok(())
        });
        if !matches!(updated, Ok(true)) {
            let _ = self
                .repository
                .set_episode_blocked_reason(episode_id, reason);
        }
        let _ = self.repository.add_activity(episode_id, "blocked", reason);
    }

    fn blocked_reason(&self, episode_id: &str) -> String {
        if let Ok(st) = self.state.lock() {
            if let Some(r) = st.blocked.get(episode_id) {
                return r.clone();
            }
        }
        if let Ok(events) = self.repository.list_activity(episode_id) {
            for event in events {
                if event.get("level").and_then(Value::as_str) == Some("blocked") {
                    let msg = event
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if let Ok(mut st) = self.state.lock() {
                        st.blocked.insert(episode_id.to_string(), msg.clone());
                    }
                    return msg;
                }
            }
        }
        String::new()
    }

    pub fn episode_state(&self, episode_id: &str) -> Value {
        let ep = self
            .repository
            .get_episode(episode_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| json!({}));
        let status = ep.get("status").and_then(Value::as_str).unwrap_or("");
        let reason = self.blocked_reason(episode_id);
        let blocked = !reason.is_empty() || status == "blocked";
        json!({
            "episode_id": episode_id,
            "status": status,
            "blocked": blocked,
            "blocked_reason": reason,
            "spend": self.spend(episode_id),
            "caps": self.caps(episode_id),
        })
    }

    // ── Plan ────────────────────────────────────────────────────────────────

    pub fn plan(&self, episode: &Value) -> PipelineResult<Vec<Value>> {
        let episode_id = episode.get("id").and_then(Value::as_str).unwrap_or("");
        let status = episode.get("status").and_then(Value::as_str).unwrap_or("");
        if episode_id.is_empty() || TERMINAL_STATUSES.contains(&status) {
            return Ok(Vec::new());
        }
        if self
            .episode_state(episode_id)
            .get("blocked")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Ok(Vec::new());
        }
        let mode = episode
            .get("production_mode")
            .and_then(Value::as_str)
            .unwrap_or("flow");
        let mut planned = Vec::new();
        for &kind in ready_stages(episode) {
            let resource = stage_resource(kind, mode);
            if resource.is_empty() {
                continue;
            }
            if let Some(existing) = self.find_open_job(episode_id, kind) {
                planned.push(existing);
                continue;
            }
            if self.stage_already_done(episode_id, kind, status) {
                continue;
            }
            planned.push(self.enqueue_stage(episode_id, kind, resource)?);
        }
        Ok(planned)
    }

    pub fn plan_all(&self) -> PipelineResult<Vec<Value>> {
        let mut planned = Vec::new();
        for ep in self.repository.list_episodes(None)? {
            planned.extend(self.plan(&ep)?);
        }
        Ok(planned)
    }

    pub fn plan_batch(&self, episode: &Value, kind: &str) -> PipelineResult<Option<Value>> {
        let episode_id = episode.get("id").and_then(Value::as_str).unwrap_or("");
        if episode_id.is_empty() {
            return Ok(None);
        }
        let mode = episode
            .get("production_mode")
            .and_then(Value::as_str)
            .unwrap_or("flow");
        let resource = stage_resource(kind, mode);
        if resource.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.enqueue_stage(episode_id, kind, resource)?))
    }

    fn enqueue_stage(&self, episode_id: &str, kind: &str, resource: &str) -> PipelineResult<Value> {
        let attempt = self.completed_count(episode_id, kind);
        let params = self
            .pool
            .batch_size(resource)
            .filter(|_| kind == "video")
            .map(|batch| {
                json!({
                    "batch_offset": attempt * batch,
                    "batch_size": batch,
                })
            });
        let dedupe = job_dedupe_key(episode_id, kind, &[attempt.to_string()]);
        let priority = self.priority_for(episode_id, resource);
        enqueue_job(
            &self.repository,
            episode_id,
            kind,
            resource,
            priority,
            &dedupe,
            params.as_ref(),
        )
    }

    fn completed_count(&self, episode_id: &str, kind: &str) -> usize {
        self.repository
            .list_jobs(episode_id)
            .map(|jobs| {
                jobs.iter()
                    .filter(|j| {
                        j.get("kind").and_then(Value::as_str) == Some(kind)
                            && j.get("status").and_then(Value::as_str) == Some("completed")
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    fn find_open_job(&self, episode_id: &str, kind: &str) -> Option<Value> {
        let jobs = self.repository.list_jobs(episode_id).ok()?;
        jobs.into_iter().find(|j| {
            j.get("kind").and_then(Value::as_str) == Some(kind)
                && matches!(
                    j.get("status").and_then(Value::as_str),
                    Some("queued" | "running")
                )
        })
    }

    fn stage_already_done(&self, episode_id: &str, kind: &str, status: &str) -> bool {
        let Ok(jobs) = self.repository.list_jobs(episode_id) else {
            return false;
        };
        let Some(latest) = jobs
            .iter()
            .find(|j| j.get("kind").and_then(Value::as_str) == Some(kind))
        else {
            return false;
        };
        if latest.get("status").and_then(Value::as_str) != Some("completed") {
            return false;
        }
        let Some(completion) = stage_completion_status(kind) else {
            return true;
        };
        pipeline_order(status) >= pipeline_order(completion)
    }

    // ── Tick / claim / release ──────────────────────────────────────────────

    fn candidates(&self, resource_filter: &str) -> Vec<Value> {
        let Ok(queued) = self.repository.list_all_jobs(Some("queued"), None, 1000) else {
            return Vec::new();
        };
        let mut out: Vec<Value> = queued
            .into_iter()
            .filter(|j| {
                resource_filter.is_empty()
                    || j.get("resource").and_then(Value::as_str) == Some(resource_filter)
            })
            .filter_map(|mut j| {
                let ep_id = j.get("episode_id").and_then(Value::as_str)?.to_string();
                let ep = self.repository.get_episode(&ep_id).ok().flatten();
                if let Some(obj) = j.as_object_mut() {
                    if let Some(e) = ep {
                        obj.insert(
                            "project_id".to_string(),
                            e.get("project_id").cloned().unwrap_or(Value::Null),
                        );
                        obj.insert(
                            "episode_status".to_string(),
                            e.get("status").cloned().unwrap_or(Value::Null),
                        );
                    }
                }
                Some(j)
            })
            .collect();
        out.sort_by(|a, b| {
            let pa = a.get("priority").and_then(Value::as_i64).unwrap_or(0);
            let pb = b.get("priority").and_then(Value::as_i64).unwrap_or(0);
            pb.cmp(&pa)
                .then_with(|| {
                    let ca = a.get("created_at").and_then(Value::as_str).unwrap_or("");
                    let cb = b.get("created_at").and_then(Value::as_str).unwrap_or("");
                    ca.cmp(cb)
                })
                .then_with(|| {
                    let ia = a.get("id").and_then(Value::as_str).unwrap_or("");
                    let ib = b.get("id").and_then(Value::as_str).unwrap_or("");
                    ia.cmp(ib)
                })
        });
        out
    }

    fn can_run(&self, candidate: &Value) -> bool {
        if candidate.get("episode_status").and_then(Value::as_str) == Some("blocked") {
            return false;
        }
        if let Some(pid) = candidate.get("project_id").and_then(Value::as_str) {
            if !pid.is_empty() && self.project_killed(pid) {
                return false;
            }
        }
        let episode_id = candidate
            .get("episode_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !episode_id.is_empty()
            && self
                .episode_state(episode_id)
                .get("blocked")
                .and_then(Value::as_bool)
                == Some(true)
        {
            return false;
        }
        let resource = candidate
            .get("resource")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !resource.is_empty() {
            let holder = self.holder_of(resource);
            if !holder.is_empty() && holder != episode_id {
                return false;
            }
            let job_id = candidate.get("id").and_then(Value::as_str).unwrap_or("");
            if !self.gate.can_acquire(resource, job_id) {
                return false;
            }
        }
        true
    }

    /// Reclaim expired leases, honor kill switch, and atomically claim one runnable job.
    pub fn tick(&self, worker_id: &str, resource: &str) -> Option<Value> {
        let _ = self.repository.reclaim_expired_job_leases(3);
        if self.is_killed(None) {
            return None;
        }
        for candidate in self.candidates(resource) {
            if !self.can_run(&candidate) {
                continue;
            }
            let job_id = candidate.get("id").and_then(Value::as_str).unwrap_or("");
            let job_resource = candidate
                .get("resource")
                .and_then(Value::as_str)
                .unwrap_or("");
            let Ok(Some(claimed)) =
                self.repository
                    .claim_job_by_id(job_id, worker_id, DEFAULT_LEASE_SECONDS)
            else {
                continue;
            };
            if !self.gate.acquire(job_resource, worker_id, job_id) {
                self.release_claim(job_id);
                continue;
            }
            self.on_claim(&claimed);
            return Some(claimed);
        }
        None
    }

    pub fn run_once(&self, worker_id: &str, resource: &str) -> Option<Value> {
        self.tick(worker_id, resource)
    }

    fn release_claim(&self, job_id: &str) {
        let updated = exec_file_sql(&self.repository, |conn| {
            conn.execute(
                "UPDATE jobs SET status = 'queued', claimed_by = NULL, lease_until = NULL \
                 WHERE id = ?1 AND status = 'running'",
                params![job_id],
            )?;
            Ok(())
        });
        if !matches!(updated, Ok(true)) {
            let _ = self
                .repository
                .update_job(job_id, Some("queued"), None, None, None);
        }
    }

    /// Release lease & gate slot and start configured cooldown.
    pub fn release(&self, worker_id: &str, job: &Value) -> f64 {
        let job_id = job.get("id").and_then(Value::as_str).unwrap_or("");
        if !job_id.is_empty() {
            let _ = exec_file_sql(&self.repository, |conn| {
                conn.execute(
                    "UPDATE jobs SET lease_until = NULL, claimed_by = NULL \
                     WHERE id = ?1 AND status IN ('completed', 'failed', 'cancelled')",
                    params![job_id],
                )?;
                Ok(())
            });
        }
        let resource = job.get("resource").and_then(Value::as_str).unwrap_or("");
        self.gate.release(resource, worker_id, job_id);
        self.gate.apply_cooldown(resource)
    }

    pub fn resource_available(&self, resource: &str) -> bool {
        if resource.is_empty() || !self.pool.knows(resource) {
            return true;
        }
        self.gate.can_acquire(resource, "")
    }

    // ── Fairness (batch_size yielding 100 -> 50) ───────────────────────────

    pub fn priority_for(&self, episode_id: &str, resource: &str) -> i64 {
        let group = self.pool.group_of(resource);
        let yielded = self
            .state
            .lock()
            .map(|st| st.yielded.contains(&(group, episode_id.to_string())))
            .unwrap_or(false);
        if yielded {
            YIELD_PRIORITY
        } else {
            DEFAULT_PRIORITY
        }
    }

    fn on_claim(&self, job: &Value) {
        let resource = job.get("resource").and_then(Value::as_str).unwrap_or("");
        if resource.is_empty() {
            return;
        }
        let group = self.pool.group_of(resource);
        let episode_id = job
            .get("episode_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Ok(mut st) = self.state.lock() {
            st.yielded.remove(&(group.clone(), episode_id.clone()));
            st.holder.insert(group, episode_id);
        }
    }

    /// Record consumed units; once `>= batch_size`, yield resource & lower next priority `100 -> 50`.
    pub fn report_units(&self, job: &Value, units: usize) -> bool {
        let resource = job.get("resource").and_then(Value::as_str).unwrap_or("");
        let episode_id = job.get("episode_id").and_then(Value::as_str).unwrap_or("");
        if resource.is_empty() || episode_id.is_empty() {
            return false;
        }
        let group = self.pool.group_of(resource);
        let key = (group.clone(), episode_id.to_string());
        let batch = self.pool.batch_size(resource);
        let Ok(mut st) = self.state.lock() else {
            return false;
        };
        let total = st.units.get(&key).copied().unwrap_or(0) + units.max(1);
        st.units.insert(key.clone(), total);
        let Some(limit) = batch.filter(|&b| b > 0) else {
            return false;
        };
        if total < limit {
            return false;
        }
        st.units.insert(key.clone(), 0);
        st.yielded.insert(key);
        if st.holder.get(&group).map(String::as_str) == Some(episode_id) {
            st.holder.remove(&group);
        }
        true
    }

    pub fn holder_of(&self, resource: &str) -> String {
        let group = self.pool.group_of(resource);
        let holder = self
            .state
            .lock()
            .ok()
            .and_then(|st| st.holder.get(&group).cloned())
            .unwrap_or_default();
        if !holder.is_empty() && !self.holder_has_open_job(&holder, &group) {
            if let Ok(mut st) = self.state.lock() {
                if st.holder.get(&group) == Some(&holder) {
                    st.holder.remove(&group);
                }
            }
            return String::new();
        }
        holder
    }

    fn holder_has_open_job(&self, episode_id: &str, group: &str) -> bool {
        let members: HashSet<String> = self
            .pool
            .groups
            .iter()
            .filter(|(_, g)| *g == group)
            .map(|(n, _)| n.clone())
            .collect();
        if members.is_empty() {
            return false;
        }
        self.repository
            .list_jobs(episode_id)
            .map(|jobs| {
                jobs.iter().any(|j| {
                    matches!(
                        j.get("status").and_then(Value::as_str),
                        Some("queued" | "running")
                    ) && j
                        .get("resource")
                        .and_then(Value::as_str)
                        .is_some_and(|r| members.contains(r))
                })
            })
            .unwrap_or(false)
    }

    pub fn yielded(&self, episode_id: &str, resource: &str) -> bool {
        let group = self.pool.group_of(resource);
        self.state
            .lock()
            .map(|st| st.yielded.contains(&(group, episode_id.to_string())))
            .unwrap_or(false)
    }

    pub fn status(&self) -> Value {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        if let Ok(jobs) = self.repository.list_all_jobs(None, None, 10_000) {
            for j in jobs {
                if let Some(st) = j.get("status").and_then(Value::as_str) {
                    let key = match st {
                        "queued" => "queued",
                        "running" => "running",
                        "completed" => "completed",
                        "failed" => "failed",
                        "blocked" => "blocked",
                        _ => continue,
                    };
                    *counts.entry(key).or_insert(0) += 1;
                }
            }
        }
        json!({
            "queued": counts.get("queued").copied().unwrap_or(0),
            "running": counts.get("running").copied().unwrap_or(0),
            "completed": counts.get("completed").copied().unwrap_or(0),
            "failed": counts.get("failed").copied().unwrap_or(0),
            "blocked": counts.get("blocked").copied().unwrap_or(0),
            "killed": self.is_killed(None),
            "kill_reason": self.kill_reason(),
            "resources": self.gate.snapshot(),
        })
    }
}

fn json_truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Null => false,
    }
}

fn json_to_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

#[cfg(test)]
mod concurrency_tests {
    use super::*;

    #[test]
    fn resolve_video_concurrency_supports_ten_and_clamps_bounds() {
        assert_eq!(resolve_video_concurrency(1, None), 1);
        assert_eq!(resolve_video_concurrency(1, Some("10")), 10);
        assert_eq!(resolve_video_concurrency(1, Some("99")), 16);
        assert_eq!(resolve_video_concurrency(1, Some("0")), 1);
        assert_eq!(resolve_video_concurrency(1, Some("-5")), 1);
        assert_eq!(resolve_video_concurrency(1, Some("bad")), 1);
    }
}
