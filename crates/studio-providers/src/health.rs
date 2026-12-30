//! Provider health: probe, circuit breaker, error markers, and registry-driven cooldowns.
//!
//! Mirrors `app/platform/health.py`.

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use studio_core::config_loader::{strip_url_credentials, ProviderSpec};

/// Error text fragments that mean "this provider is throttling us".
pub const THROTTLE_MARKERS: [&str; 7] = [
    "unusual_activity",
    "unusual activity",
    "too_much_traffic",
    "too much traffic",
    "429",
    "rate limit",
    "rate_limit",
];

/// Error text fragments that mean "the account is out of quota".
pub const QUOTA_MARKERS: [&str; 8] = [
    "quota_reached",
    "quota_exceeded",
    "daily_quota",
    "user_quota",
    "per_model_daily_quota",
    "out of credits",
    "insufficient_credits",
    "resource_exhausted",
];

/// Epoch seconds helper using system clock.
pub fn epoch_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Per-provider health snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthState {
    pub provider_id: String,
    pub consecutive_failures: u32,
    pub blocked_until: f64,
    pub last_error: String,
    pub last_checked: f64,
}

impl HealthState {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            consecutive_failures: 0,
            blocked_until: 0.0,
            last_error: String::new(),
            last_checked: 0.0,
        }
    }

    pub fn blocked_at(&self, now: f64) -> bool {
        now < self.blocked_until
    }

    pub fn remaining_at(&self, now: f64) -> f64 {
        (self.blocked_until - now).max(0.0)
    }

    pub fn blocked(&self) -> bool {
        self.blocked_at(epoch_now())
    }

    pub fn remaining_cooldown(&self) -> f64 {
        self.remaining_at(epoch_now())
    }
}

type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Per-provider circuit breaker: counts consecutive failures and opens cooldown gate.
#[derive(Clone)]
pub struct CircuitBreaker {
    pub cooldown_seconds: f64,
    pub threshold: u32,
    clock: ClockFn,
    states: Arc<Mutex<HashMap<String, HealthState>>>,
}

impl std::fmt::Debug for CircuitBreaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CircuitBreaker")
            .field("cooldown_seconds", &self.cooldown_seconds)
            .field("threshold", &self.threshold)
            .finish()
    }
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new(1800.0, 3)
    }
}

impl CircuitBreaker {
    pub fn new(cooldown_seconds: f64, threshold: u32) -> Self {
        Self {
            cooldown_seconds,
            threshold: threshold.max(1),
            clock: Arc::new(epoch_now),
            states: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_clock(
        cooldown_seconds: f64,
        threshold: u32,
        clock: impl Fn() -> f64 + Send + Sync + 'static,
    ) -> Self {
        Self {
            cooldown_seconds,
            threshold: threshold.max(1),
            clock: Arc::new(clock),
            states: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn lock_states(&self) -> std::sync::MutexGuard<'_, HashMap<String, HealthState>> {
        self.states.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self, provider_id: &str) -> HealthState {
        let mut states = self.lock_states();
        states
            .entry(provider_id.to_string())
            .or_insert_with(|| HealthState::new(provider_id))
            .clone()
    }

    pub fn is_blocked(&self, provider_id: &str) -> bool {
        let now = (self.clock)();
        self.state(provider_id).blocked_at(now)
    }

    pub fn remaining(&self, provider_id: &str) -> f64 {
        let now = (self.clock)();
        self.state(provider_id).remaining_at(now)
    }

    pub fn record_success(&self, provider_id: &str) {
        let now = (self.clock)();
        let mut states = self.lock_states();
        let entry = states
            .entry(provider_id.to_string())
            .or_insert_with(|| HealthState::new(provider_id));
        entry.consecutive_failures = 0;
        entry.blocked_until = 0.0;
        entry.last_error.clear();
        entry.last_checked = now;
    }

    pub fn record_failure(&self, provider_id: &str, error: &str, cooldown_seconds: Option<f64>) {
        let now = (self.clock)();
        let seconds = cooldown_seconds.unwrap_or(self.cooldown_seconds);
        let mut states = self.lock_states();
        let entry = states
            .entry(provider_id.to_string())
            .or_insert_with(|| HealthState::new(provider_id));
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        entry.last_error = error.to_string();
        entry.last_checked = now;
        if entry.consecutive_failures >= self.threshold.max(1) {
            entry.blocked_until = now + seconds;
        }
    }

    pub fn open_gate(&self, provider_id: &str, seconds: f64) {
        let now = (self.clock)();
        let mut states = self.lock_states();
        let entry = states
            .entry(provider_id.to_string())
            .or_insert_with(|| HealthState::new(provider_id));
        entry.blocked_until = now + seconds;
    }

    pub fn reset(&self, provider_id: Option<&str>) {
        let mut states = self.lock_states();
        match provider_id {
            Some(id) => {
                states.remove(id);
            }
            None => states.clear(),
        }
    }
}

/// True when the error text looks like a rate limit / anti-abuse block.
pub fn is_throttle_error(message: &str) -> bool {
    let low = message.to_ascii_lowercase();
    THROTTLE_MARKERS.iter().any(|m| low.contains(m))
}

/// True when the error text looks like an exhausted quota.
pub fn is_quota_error(message: &str) -> bool {
    let low = message.to_ascii_lowercase();
    QUOTA_MARKERS.iter().any(|m| low.contains(m))
}

/// Read declared cooldown seconds for `provider`, falling back to `default_seconds`.
pub fn cooldown_seconds_for(provider: &ProviderSpec, message: &str, default_seconds: f64) -> f64 {
    let Some(declared) = provider.cooldown.as_object() else {
        return default_seconds;
    };
    let Some(seconds) = declared.get("seconds").and_then(JsonValue::as_f64) else {
        return default_seconds;
    };
    if let Some(triggers) = declared.get("on").and_then(JsonValue::as_array) {
        let names: Vec<String> = triggers
            .iter()
            .filter_map(JsonValue::as_str)
            .map(|s| s.to_ascii_lowercase())
            .collect();
        if is_quota_error(message)
            && names
                .iter()
                .any(|n| n == "quota" || n == "unusual_activity")
        {
            return seconds;
        }
        if is_throttle_error(message)
            && names
                .iter()
                .any(|n| n == "unusual_activity" || n == "throttle" || n == "rate_limit")
        {
            return seconds;
        }
    }
    seconds
}

/// Result of one non-throwing health probe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub ok: bool,
    pub status: u16,
    pub elapsed_ms: f64,
    pub url: String,
    pub error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider_id: String,
}

/// Cheap reachability check against `base_url + path`. Never returns Err / panics.
pub async fn probe(base_url: &str, path: &str, expect_status: u16, timeout_s: f64) -> ProbeResult {
    let (parsed_base, extra_headers) = crate::audio::parse_voicestudio_endpoint(base_url);
    let base = parsed_base.trim_end_matches('/');
    let suffix = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let raw_url = format!("{base}{suffix}");
    let safe_url = strip_url_credentials(&raw_url);
    let started = Instant::now();

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs_f64(timeout_s.max(0.5)))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return ProbeResult {
                ok: false,
                status: 0,
                elapsed_ms: round1(started.elapsed().as_secs_f64() * 1000.0),
                url: safe_url,
                error: err.to_string(),
                provider_id: String::new(),
            };
        }
    };

    let mut req = client.get(&raw_url);
    for (k, v) in &extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let _ = resp.bytes().await;
            let elapsed_ms = round1(started.elapsed().as_secs_f64() * 1000.0);
            ProbeResult {
                ok: status == expect_status,
                status,
                elapsed_ms,
                url: safe_url,
                error: if status == expect_status {
                    String::new()
                } else {
                    format!("HTTP {status} (mong đợi {expect_status})")
                },
                provider_id: String::new(),
            }
        }
        Err(err) => ProbeResult {
            ok: false,
            status: 0,
            elapsed_ms: round1(started.elapsed().as_secs_f64() * 1000.0),
            url: safe_url,
            error: strip_url_credentials(&err.to_string()),
            provider_id: String::new(),
        },
    }
}

/// Probe one declared provider using its `health` block.
pub async fn provider_health(provider: &ProviderSpec) -> ProbeResult {
    let health = provider.health.as_object();
    let base_url = provider.base_url().unwrap_or("");
    let path = health
        .and_then(|h| h.get("path"))
        .and_then(JsonValue::as_str)
        .unwrap_or("/health");
    let expect_status = health
        .and_then(|h| h.get("expect_status"))
        .and_then(JsonValue::as_u64)
        .unwrap_or(200) as u16;
    let timeout_s = health
        .and_then(|h| h.get("timeout_s"))
        .and_then(JsonValue::as_f64)
        .unwrap_or(5.0);

    let mut result = probe(base_url, path, expect_status, timeout_s).await;
    result.provider_id = provider.id.clone();
    result
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}
