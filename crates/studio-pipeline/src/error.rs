//! Error types for `studio-pipeline`.
//!
//! Preserves resumable block semantics (D-135) without silent fallbacks or placeholder media.

use studio_core::acting_direction::ActingDirectionError;
use studio_core::config_loader::ConfigError;
use studio_db::DbError;
use studio_media::MediaError;
use studio_providers::ProviderError;
use thiserror::Error;

pub type PipelineResult<T> = Result<T, PipelineError>;

#[derive(Debug, Error)]
pub enum PipelineError {
    /// Resumable stop (e.g. quota, missing starting frame, missing spec).
    /// Recorded in `episodes.blocked_reason` and `jobs.result_json`.
    #[error("{message}")]
    Blocked {
        reason: String,
        message: String,
        unavailable_scenes: Vec<u32>,
    },

    /// Provider returned malformed/unparseable output or violated a Mode C contract.
    /// Deliberately distinct from `Blocked` quota/throttle errors.
    #[error("{0}")]
    Contract(String),

    /// Required image/art asset is missing for rendering or assembly.
    #[error("{0}")]
    MissingAsset(String),

    /// Required Mode B/C scene spec is missing.
    #[error("{0}")]
    MissingSpec(String),

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Invalid pipeline state: {0}")]
    InvalidState(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("YAML error: {0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error("CSV error: {0}")]
    Csv(#[from] csv::Error),

    #[error("Database error: {0}")]
    Db(#[from] DbError),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Config error: {0}")]
    Config(#[from] ConfigError),

    #[error("Media error: {0}")]
    Media(#[from] MediaError),

    #[error("Provider error: {0}")]
    Provider(#[from] ProviderError),

    #[error("{0}")]
    External(String),
}

impl PipelineError {
    pub fn blocked(reason: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Blocked {
            reason: reason.into(),
            message: message.into(),
            unavailable_scenes: Vec::new(),
        }
    }

    pub fn blocked_scenes(
        reason: impl Into<String>,
        message: impl Into<String>,
        unavailable_scenes: Vec<u32>,
    ) -> Self {
        Self::Blocked {
            reason: reason.into(),
            message: message.into(),
            unavailable_scenes,
        }
    }

    pub fn contract(message: impl Into<String>) -> Self {
        Self::Contract(message.into())
    }

    pub fn missing_asset(message: impl Into<String>) -> Self {
        Self::MissingAsset(message.into())
    }

    pub fn missing_spec(message: impl Into<String>) -> Self {
        Self::MissingSpec(message.into())
    }

    /// Machine-readable `blocked_reason` when this error represents a resumable stop.
    pub fn blocked_reason(&self) -> Option<&str> {
        match self {
            Self::Blocked { reason, .. } => Some(reason.as_str()),
            _ => None,
        }
    }

    /// Affected scene numbers when a block applies to specific scenes.
    pub fn unavailable_scenes(&self) -> &[u32] {
        match self {
            Self::Blocked {
                unavailable_scenes, ..
            } => unavailable_scenes.as_slice(),
            _ => &[],
        }
    }
}

impl From<ActingDirectionError> for PipelineError {
    fn from(err: ActingDirectionError) -> Self {
        Self::Contract(err.to_string())
    }
}
