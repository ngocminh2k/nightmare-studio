//! HTTP error mapping returning FastAPI-compatible `{ "detail": "..." }` JSON payloads.
//!
//! Every error message is sanitized to strip URL credentials and sensitive query
//! parameters before leaving the process. Stack traces and internal secrets are
//! never exposed to HTTP clients.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use regex::Regex;
use serde_json::json;
use std::sync::OnceLock;
use studio_acp::AcpError;
use studio_core::config_loader::{mask_secrets, strip_url_credentials};
use studio_db::DbError;
use studio_pipeline::PipelineError;
use studio_providers::ProviderError;

/// Matches query parameters carrying credentials inside arbitrary error strings.
fn url_credential_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)([?&](?:key|api[_-]?key|apikey|access[_-]?token|token|auth|secret|password)=)[^&\s\x22']+",
        )
        .unwrap_or_else(|e| panic!("invalid static credential regex: {e}"))
    })
}

/// Matches full `http(s)://...` URLs embedded inside prose error messages.
fn embedded_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"https?://[^\s"'<>]+"#)
            .unwrap_or_else(|e| panic!("invalid static URL regex: {e}"))
    })
}

/// Matches `Authorization: Bearer ...` or raw `Bearer ...` tokens in error strings.
fn bearer_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]+")
            .unwrap_or_else(|e| panic!("invalid static bearer regex: {e}"))
    })
}

/// Scrub URL userinfo, secret query parameters, and bearer tokens from any text.
pub fn scrub_secret_text(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let after_urls = embedded_url_re().replace_all(input, |caps: &regex::Captures<'_>| {
        strip_url_credentials(&caps[0])
    });
    let after_params = url_credential_re().replace_all(&after_urls, "${1}***");
    bearer_re()
        .replace_all(&after_params, "${1}***")
        .into_owned()
}

/// Mask secrets inside a JSON string payload from `llm_call_traces`.
///
/// Mirrors `app/main.py::_masked_trace_payload`:
/// - Empty or unparseable strings return `""` (never leaking raw unparsed text).
/// - Objects and arrays are recursively passed through [`mask_secrets`] and re-serialized.
/// - Valid JSON primitives are preserved as-is.
pub fn mask_trace_payload(raw: Option<&serde_json::Value>) -> String {
    let text = match raw {
        None | Some(serde_json::Value::Null) => return String::new(),
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    };
    if text.trim().is_empty() {
        return String::new();
    }
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) else {
        return String::new();
    };
    match parsed {
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
            serde_json::to_string(&mask_secrets(&parsed)).unwrap_or_default()
        }
        _ => text,
    }
}

/// Typed API error mapping cleanly onto exact HTTP status codes and `{ "detail": "..." }`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub detail: String,
}

impl ApiError {
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: scrub_secret_text(&detail.into()),
        }
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, detail)
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, detail)
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, detail)
    }

    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, detail)
    }

    pub fn unprocessable(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, detail)
    }

    pub fn bad_gateway(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, detail)
    }

    pub fn service_unavailable(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, detail)
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        tracing::error!("internal API error: {}", scrub_secret_text(&detail.into()));
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            detail: "Internal server error".to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::NotFound(msg) => Self::not_found(msg),
            DbError::InvalidTransition(msg) | DbError::Conflict(msg) => Self::conflict(msg),
            DbError::InvalidInput(msg) => Self::unprocessable(msg),
            DbError::PermissionDenied(msg) => Self::forbidden(msg),
            DbError::Sqlite(e) => Self::internal(format!("database error: {e}")),
            DbError::Json(e) => Self::internal(format!("serialization error: {e}")),
        }
    }
}

impl From<PipelineError> for ApiError {
    fn from(err: PipelineError) -> Self {
        match err {
            PipelineError::NotFound(msg) => Self::not_found(msg),
            PipelineError::InvalidState(msg) => Self::conflict(msg),
            PipelineError::InvalidInput(msg)
            | PipelineError::Contract(msg)
            | PipelineError::MissingAsset(msg)
            | PipelineError::MissingSpec(msg) => Self::unprocessable(msg),
            PipelineError::Blocked { message, .. } => Self::conflict(message),
            PipelineError::Db(e) => Self::from(e),
            PipelineError::Provider(e) => Self::from(e),
            other => Self::unprocessable(other.to_string()),
        }
    }
}

impl From<ProviderError> for ApiError {
    fn from(err: ProviderError) -> Self {
        match err {
            ProviderError::InvalidInput { message, .. } => Self::unprocessable(message),
            ProviderError::Unavailable { message, .. } => Self::service_unavailable(message),
            ProviderError::Throttled { message, .. } => Self::bad_gateway(message),
            ProviderError::QuotaExceeded { message, .. } => Self::bad_gateway(message),
            ProviderError::BadOutput { message, .. } => Self::bad_gateway(message),
            ProviderError::Config { message, .. } => Self::service_unavailable(message),
        }
    }
}

impl From<AcpError> for ApiError {
    fn from(err: AcpError) -> Self {
        match err {
            AcpError::InvalidInput(msg) => Self::unprocessable(msg),
            AcpError::SessionNotLive(msg) | AcpError::PermissionNotFound(msg) => {
                Self::not_found(msg)
            }
            AcpError::TurnAlreadyRunning(msg) => Self::conflict(msg),
            AcpError::Db(e) => Self::from(e),
            other => Self::service_unavailable(format!("Failed to start agy acp session: {other}")),
        }
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
