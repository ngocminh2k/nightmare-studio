//! Error types for `studio-media`.

use std::path::PathBuf;
use thiserror::Error;

/// Unified error type returned by image, FFmpeg/FFprobe, audio sync, and Mode B operations.
#[derive(Debug, Error)]
pub enum MediaError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Image error: {0}")]
    Image(String),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Font error: {0}")]
    Font(String),

    #[error("Required binary '{0}' not found on PATH")]
    BinaryNotFound(String),

    #[error("Command '{cmd}' failed (status={status:?}): {stderr}")]
    CommandFailed {
        cmd: String,
        status: Option<i32>,
        stderr: String,
    },

    #[error("Command '{cmd}' timed out after {timeout_s:.1}s")]
    CommandTimeout { cmd: String, timeout_s: f64 },

    #[error("Media probe failed for '{path}': {message}")]
    ProbeFailed { path: PathBuf, message: String },

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("Path escapes allowed directory: {0}")]
    PathTraversal(String),

    #[error("Mode B template not found: {0}")]
    TemplateNotFound(PathBuf),

    #[error("Mode B action template already exists: {0}")]
    TemplateAlreadyExists(PathBuf),

    #[error("{}", format_contract_error(.0))]
    TemplateContract(Vec<String>),

    #[error("Mode B render error: {0}")]
    ModeBRender(String),
}

impl MediaError {
    /// Returns the contract violation list when this error is `MediaError::TemplateContract`.
    pub fn violations(&self) -> Option<&[String]> {
        match self {
            Self::TemplateContract(list) => Some(list.as_slice()),
            _ => None,
        }
    }
}

impl From<image::ImageError> for MediaError {
    fn from(err: image::ImageError) -> Self {
        Self::Image(err.to_string())
    }
}

fn format_contract_error(violations: &[String]) -> String {
    let mut out = format!(
        "Mode B template violates the Mode B template contract ({} violation(s)):",
        violations.len()
    );
    for v in violations {
        out.push_str("\n  - ");
        out.push_str(v);
    }
    out
}
