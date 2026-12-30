//! Rust Web UI static asset + zero-buffered API/SSE reverse proxy server (`:3001`).
//!
//! Replaces `web/src/app/api/[...path]/route.ts` and Next.js static serving with pure Axum.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::json;
use std::path::{Component, Path as StdPath, PathBuf};
use std::time::Duration;

/// All 9 client-side SPA routes served by `dist/index.html`.
pub const SPA_ROUTES: [&str; 9] = [
    "/",
    "/studio",
    "/monitor",
    "/review",
    "/bible",
    "/library",
    "/schedule",
    "/analytics",
    "/settings",
];

#[derive(Clone)]
pub struct WebProxyState {
    pub dist_dir: PathBuf,
    pub api_base_url: String,
    pub client: reqwest::Client,
}

impl WebProxyState {
    pub fn new(dist_dir: PathBuf, api_base_url: String) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            // No overall read timeout so long-lived SSE streams never get severed.
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            dist_dir,
            api_base_url: api_base_url.trim_end_matches('/').to_string(),
            client,
        }
    }
}

/// Build the Axum router serving `dist_dir` static files, SPA routes, and `/api/*` reverse proxy.
pub fn build_web_router(dist_dir: PathBuf, api_base_url: String) -> Router {
    let state = WebProxyState::new(dist_dir, api_base_url);
    Router::new()
        .route("/api", any(proxy_api_root))
        .route("/api/{*path}", any(proxy_api_request))
        .fallback(serve_static_or_spa)
        .with_state(state)
}

async fn proxy_api_root(State(state): State<WebProxyState>, req: Request) -> Response {
    forward_to_upstream(&state, "", req).await
}

async fn proxy_api_request(State(state): State<WebProxyState>, req: Request) -> Response {
    let raw_path = req.uri().path();
    let suffix = raw_path
        .strip_prefix("/api/")
        .or_else(|| raw_path.strip_prefix("/api"))
        .unwrap_or("")
        .to_string();
    forward_to_upstream(&state, &suffix, req).await
}

async fn forward_to_upstream(state: &WebProxyState, path_suffix: &str, req: Request) -> Response {
    let method = req.method().clone();
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let upstream_url = if path_suffix.is_empty() {
        format!("{}/api{query}", state.api_base_url)
    } else {
        format!("{}/api/{path_suffix}{query}", state.api_base_url)
    };

    let mut builder = state.client.request(method.clone(), &upstream_url);
    for name in [
        "content-type",
        "accept",
        "last-event-id",
        "range",
        "if-range",
    ] {
        if let Some(val) = req.headers().get(name) {
            builder = builder.header(name, val.clone());
        }
    }

    if method != axum::http::Method::GET && method != axum::http::Method::HEAD {
        let body_stream = req.into_body().into_data_stream();
        builder = builder.body(reqwest::Body::wrap_stream(body_stream));
    }

    let upstream_resp = match builder.send().await {
        Ok(resp) => resp,
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "detail": format!(
                        "Nightmare Studio API is unavailable at {}",
                        state.api_base_url
                    )
                })),
            )
                .into_response();
        }
    };

    let status =
        StatusCode::from_u16(upstream_resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let upstream_content_type = upstream_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let streamed = upstream_content_type
        .to_ascii_lowercase()
        .starts_with("text/event-stream");

    // Preserve Range/Entity headers so <video> seeking + HTTP 206 work through
    // the proxy (browsers otherwise fail to play or seek media).
    let pass_through_headers = [
        "content-range",
        "accept-ranges",
        "content-length",
        "etag",
        "last-modified",
        "content-disposition",
    ];
    let mut resp_headers = HeaderMap::new();
    if let Ok(ct) = HeaderValue::from_str(&upstream_content_type) {
        resp_headers.insert(header::CONTENT_TYPE, ct);
    }
    for name in pass_through_headers {
        if let Some(val) = upstream_resp.headers().get(name) {
            if let Ok(hname) = header::HeaderName::from_bytes(name.as_bytes()) {
                resp_headers.insert(hname, val.clone());
            }
        }
    }
    if streamed {
        resp_headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-transform"),
        );
        resp_headers.insert(
            header::HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        );
        resp_headers.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    } else {
        resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }

    let mut response = Response::new(Body::from_stream(upstream_resp.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = resp_headers;
    response
}

fn mime_for_asset(path: &StdPath) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("wasm") => "application/wasm",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        _ => mime_guess::from_path(path)
            .first_raw()
            .unwrap_or("application/octet-stream"),
    }
}

fn is_spa_client_route(req_path: &str) -> bool {
    let trimmed = if req_path.len() > 1 {
        req_path.trim_end_matches('/')
    } else {
        req_path
    };
    SPA_ROUTES.iter().any(|route| {
        if *route == "/" {
            trimmed == "/"
        } else {
            trimmed == *route || trimmed.starts_with(&format!("{route}/"))
        }
    })
}

fn resolve_dist_file(dist_dir: &StdPath, rel_path: &str) -> Option<PathBuf> {
    if rel_path.is_empty() || rel_path.contains('\0') || rel_path.contains('\\') {
        return None;
    }
    let p = StdPath::new(rel_path);
    if p.is_absolute() {
        return None;
    }
    for comp in p.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return None;
        }
    }
    let candidate = dist_dir.join(p);
    let canonical_base = std::fs::canonicalize(dist_dir).ok()?;
    let canonical_target = std::fs::canonicalize(&candidate).ok()?;
    if canonical_target.starts_with(&canonical_base) && canonical_target.is_file() {
        Some(canonical_target)
    } else {
        None
    }
}

async fn serve_static_or_spa(State(state): State<WebProxyState>, req: Request) -> Response {
    let raw_path = req.uri().path();
    let rel = raw_path.trim_start_matches('/');

    // 1. Try exact static asset inside dist_dir.
    if !rel.is_empty() {
        if let Some(asset_path) = resolve_dist_file(&state.dist_dir, rel) {
            let content_type = mime_for_asset(&asset_path);
            match tokio::fs::read(&asset_path).await {
                Ok(bytes) => {
                    return (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, content_type)],
                        Body::from(bytes),
                    )
                        .into_response();
                }
                Err(_) => {
                    return (StatusCode::NOT_FOUND, "Asset not found").into_response();
                }
            }
        }
    }

    // 2. Serve dist/index.html for all 9 SPA client routes (or extension-less paths).
    let looks_like_asset = StdPath::new(rel).extension().is_some();
    if is_spa_client_route(raw_path) || !looks_like_asset {
        let index_path = state.dist_dir.join("index.html");
        if let Ok(bytes) = tokio::fs::read(&index_path).await {
            return (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                Body::from(bytes),
            )
                .into_response();
        }
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Web dist/index.html not found" })),
        )
            .into_response();
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": format!("Asset not found: {raw_path}") })),
    )
        .into_response()
}

/// Bind and serve the Rust Web UI static + reverse-proxy server with graceful shutdown.
pub async fn serve_web(
    dist_dir: PathBuf,
    api_base_url: String,
    host: &str,
    port: u16,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    let router = build_web_router(dist_dir, api_base_url);
    tracing::info!("Nightmare Studio Web server listening on http://{addr}");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
}
