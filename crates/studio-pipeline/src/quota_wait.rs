//! Resumable Google Flow quota/throttle waits for Mode A.
//!
//! Encodes the sentinel stored in `episodes.blocked_reason`:
//! `flow_quota_wait:<kind>:<until_epoch_seconds>`.
//! No fallback media is ever created for a quota wait; the episode is resumed
//! automatically once `until` is reached.

use crate::error::PipelineError;
use studio_providers::contracts::ProviderError;

pub const QUOTA_WAIT_PREFIX: &str = "flow_quota_wait:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaKind {
    Image,
    Video,
}

impl QuotaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "image" => Some(Self::Image),
            "video" => Some(Self::Video),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaWait {
    pub kind: QuotaKind,
    pub until: i64,
}

/// `flow_quota_wait:<kind>:<until_epoch_seconds>`
pub fn encode(kind: QuotaKind, until_epoch_secs: i64) -> String {
    format!("{QUOTA_WAIT_PREFIX}{}:{until_epoch_secs}", kind.as_str())
}

/// Parse a `blocked_reason` sentinel. Returns `None` for any malformed input.
pub fn parse(reason: &str) -> Option<QuotaWait> {
    let trimmed = reason.trim();
    let rest = trimmed.strip_prefix(QUOTA_WAIT_PREFIX)?;
    let mut parts = rest.split(':');
    let kind = QuotaKind::parse(parts.next()?)?;
    let until_raw = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let until = until_raw.trim().parse::<i64>().ok()?;
    if until <= 0 {
        return None;
    }
    Some(QuotaWait { kind, until })
}

pub fn is_quota_wait(reason: &str) -> bool {
    parse(reason).is_some()
}

fn env_positive_secs(key: &str, default: i64) -> i64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

/// Resolve when a quota/throttle provider error should be retried.
///
/// - If the error carries an explicit `retry_at`, use it (always in the future).
/// - `Throttled` without `retry_at` → `now + NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS` (120s).
/// - `QuotaExceeded` + `Image` → `now + NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS` (1800s).
/// - `QuotaExceeded` + `Video` → `now + NIGHTMARE_FLOW_QUOTA_FALLBACK_WAIT_SECONDS` (1800s).
/// - Any other error kind → `None`.
pub fn provider_wait(err: &ProviderError, kind: QuotaKind) -> Option<i64> {
    if !err.is_quota_or_throttle() {
        return None;
    }
    let now = chrono::Utc::now().timestamp();
    if let Some(t) = err.retry_at() {
        return Some(if t > now { t } else { now + 1 });
    }
    let wait = match err {
        ProviderError::Throttled { .. } => {
            env_positive_secs("NIGHTMARE_FLOW_THROTTLE_WAIT_SECONDS", 120)
        }
        ProviderError::QuotaExceeded { .. } => match kind {
            QuotaKind::Image => {
                env_positive_secs("NIGHTMARE_FLOW_IMAGE_QUOTA_WAIT_SECONDS", 1800)
            }
            QuotaKind::Video => {
                env_positive_secs("NIGHTMARE_FLOW_QUOTA_FALLBACK_WAIT_SECONDS", 1800)
            }
        },
        _ => return None,
    };
    Some(now + wait.max(1))
}

/// Build the resumable blocked error for a quota/throttle wait.
pub fn build_blocked(
    kind: QuotaKind,
    until: i64,
    scenes: Vec<u32>,
    message: impl Into<String>,
) -> PipelineError {
    PipelineError::blocked_scenes(encode(kind, until), message, scenes)
}
