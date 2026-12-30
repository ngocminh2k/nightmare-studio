//! Axum Streamable HTTP MCP server (`:8200 /mcp` + legacy REST endpoints).
//!
//! Mirrors `app/mcp_server.py`.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};
use tower_http::cors::{Any, CorsLayer};

use crate::error::McpResult;
use crate::registry::{
    all_tool_names, all_tools, dispatch_tool, extract_tool_args, handle_mcp_jsonrpc, McpContext,
};

pub const MCP_SESSION_HEADER: &str = "mcp-session-id";

/// Build the Axum `Router` exposing legacy REST (`/`, `/tools`, `/tools/call`)
/// and Streamable HTTP JSON-RPC 2.0 (`/mcp` POST & DELETE) with permissive CORS.
pub fn build_mcp_router(ctx: McpContext) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any)
        .expose_headers(Any);

    Router::new()
        .route("/", get(manifest_handler))
        .route("/tools", get(list_tools_handler))
        .route("/tools/call", post(legacy_call_tool_handler))
        .route(
            "/mcp",
            post(mcp_streamable_http_handler).delete(mcp_close_session_handler),
        )
        .layer(cors)
        .with_state(ctx)
}

/// Serve the MCP HTTP server on `host:port` until shutdown.
pub async fn serve_mcp_http(ctx: McpContext, host: &str, port: u16) -> McpResult<()> {
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(addr = %addr, "Nightmare Studio MCP HTTP server listening");
    let router = build_mcp_router(ctx);
    axum::serve(listener, router).await?;
    Ok(())
}

async fn manifest_handler() -> Json<Value> {
    Json(json!({
        "name": "nightmare-studio",
        "version": "1.0.0",
        "description": "Horror episode production pipeline — find stories, produce, rate quality",
        "tools": all_tool_names(),
    }))
}

async fn list_tools_handler() -> Json<Value> {
    Json(json!({
        "tools": all_tools(),
    }))
}

async fn legacy_call_tool_handler(State(ctx): State<McpContext>, body: Bytes) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("Invalid JSON body: {err}")})),
            )
                .into_response();
        }
    };
    let Some(obj) = payload.as_object() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Request body must be a JSON object"})),
        )
            .into_response();
    };
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let args: Map<String, Value> = match extract_tool_args(obj) {
        Ok(m) => m,
        Err(msg) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": msg})),
            )
                .into_response();
        }
    };

    match dispatch_tool(&ctx, name, &args).await {
        Ok(result) => {
            let text = serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string());
            (
                StatusCode::OK,
                Json(json!({
                    "content": [{"type": "text", "text": text}],
                })),
            )
                .into_response()
        }
        Err(err) => {
            tracing::error!(tool = %name, error = %err, "Legacy tool call failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": err.to_string()})),
            )
                .into_response()
        }
    }
}

fn attach_session_header(headers: &mut HeaderMap, session_id: Option<&str>) {
    if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(MCP_SESSION_HEADER.as_bytes()),
            HeaderValue::from_str(sid),
        ) {
            headers.insert(name, val);
        }
    }
}

async fn mcp_streamable_http_handler(
    State(ctx): State<McpContext>,
    req_headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32700, "message": "Invalid JSON payload"},
                })),
            )
                .into_response();
        }
    };

    let incoming_sid = req_headers
        .get(MCP_SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if let Some(items) = payload.as_array() {
        let mut replies = Vec::new();
        let mut emit_sid = incoming_sid;
        for item in items {
            if !item.is_object() {
                continue;
            }
            let (reply, sid) = handle_mcp_jsonrpc(&ctx, item, emit_sid.as_deref()).await;
            if sid.is_some() {
                emit_sid = sid;
            }
            if let Some(r) = reply {
                replies.push(r);
            }
        }
        let mut resp_headers = HeaderMap::new();
        attach_session_header(&mut resp_headers, emit_sid.as_deref());
        if replies.is_empty() {
            return (StatusCode::ACCEPTED, resp_headers).into_response();
        }
        return (StatusCode::OK, resp_headers, Json(Value::Array(replies))).into_response();
    }

    if !payload.is_object() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {"code": -32600, "message": "Invalid Request"},
            })),
        )
            .into_response();
    }

    let (reply, emit_sid) = handle_mcp_jsonrpc(&ctx, &payload, incoming_sid.as_deref()).await;
    let mut resp_headers = HeaderMap::new();
    attach_session_header(&mut resp_headers, emit_sid.as_deref());
    match reply {
        None => (StatusCode::ACCEPTED, resp_headers).into_response(),
        Some(r) => (StatusCode::OK, resp_headers, Json(r)).into_response(),
    }
}

async fn mcp_close_session_handler(
    State(ctx): State<McpContext>,
    req_headers: HeaderMap,
) -> StatusCode {
    if let Some(sid) = req_headers
        .get(MCP_SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        ctx.remove_session(sid);
    }
    StatusCode::NO_CONTENT
}
