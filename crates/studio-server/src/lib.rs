//! Axum HTTP API (:8000, 67 routes + 2 SSE streams) and Web UI static/proxy server (:3001).

pub mod acp_routes;
pub mod error;
pub mod quota_worker;
pub mod routes_core;
pub mod routes_views;
pub mod server;
pub mod sse;
pub mod state;
pub mod web_server;

pub use error::{mask_trace_payload, scrub_secret_text, ApiError, ApiResult};
pub use server::{build_api_router, build_web_router, serve_api, serve_web};
pub use sse::sse_frame;
pub use state::{AppState, WatchdogState, DEFAULT_SSE_HEARTBEAT_SECONDS, DEFAULT_SSE_POLL_SECONDS};
pub use web_server::{WebProxyState, SPA_ROUTES};
