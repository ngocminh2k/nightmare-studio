//! Error types for the isolated ACP Host (`studio-acp`).

use std::time::Duration;

use thiserror::Error;

/// Typed errors emitted by the ACP transport and session manager.
#[derive(Debug, Error)]
pub enum AcpError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("ACP session '{0}' is not live; create a new session first")]
    SessionNotLive(String),

    #[error("ACP session '{0}' already has a running turn")]
    TurnAlreadyRunning(String),

    #[error("no pending permission request '{0}'")]
    PermissionNotFound(String),

    #[error("transport error: {0}")]
    Transport(String),

    #[error("ACP error {code}: {message}")]
    Rpc { code: i64, message: String },

    #[error("ACP request '{method}' timed out after {timeout:?}")]
    Timeout { method: String, timeout: Duration },

    #[error("agy acp exited with code {0:?}")]
    ProcessExited(Option<i32>),

    #[error("database error: {0}")]
    Db(#[from] studio_db::DbError),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Convenience alias for fallible ACP operations.
pub type AcpResult<T> = Result<T, AcpError>;
