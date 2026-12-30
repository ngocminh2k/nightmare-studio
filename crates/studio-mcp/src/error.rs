//! Error types for the Nightmare Studio MCP server.

use thiserror::Error;

/// Unified error type returned by MCP tool handlers and protocol dispatchers.
#[derive(Debug, Error)]
pub enum McpError {
    #[error("{0}")]
    InvalidInput(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    PermissionDenied(String),

    #[error("{0}")]
    Conflict(String),

    #[error("{0}")]
    KillSwitchActive(String),

    #[error("{0}")]
    UnknownTool(String),

    #[error("{0}")]
    Db(#[from] studio_db::DbError),

    #[error("{0}")]
    CoreConfig(#[from] studio_core::config_loader::ConfigError),

    #[error("{0}")]
    ActingDirection(#[from] studio_core::acting_direction::ActingDirectionError),

    #[error("{0}")]
    Media(#[from] studio_media::MediaError),

    #[error("{0}")]
    Provider(#[from] studio_providers::ProviderError),

    #[error("{0}")]
    Pipeline(#[from] studio_pipeline::PipelineError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Image error: {0}")]
    Image(#[from] image::ImageError),

    #[error("{0}")]
    Runtime(String),
}

pub type McpResult<T> = Result<T, McpError>;
