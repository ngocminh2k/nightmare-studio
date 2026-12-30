//! MCP context, tool descriptors, argument helpers, central 49-tool dispatcher,
//! and shared JSON-RPC 2.0 protocol handler (`app/mcp_server.py`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use studio_core::config_loader::default_config_root;
use studio_db::StudioRepository;
use studio_pipeline::{EpisodeProductionService, JobRunner};
use studio_providers::SourceProvider;
use uuid::Uuid;

use crate::agent_tools::{agent_tool_descriptors, dispatch_agent_tool, is_agent_tool};
use crate::error::{McpError, McpResult};
use crate::legacy_tools::{dispatch_legacy_tool, is_legacy_tool, legacy_tool_descriptors};
use crate::mode_b_tools::{dispatch_mode_b_tool, is_mode_b_tool, mode_b_tool_descriptors};
use crate::runtime_tools::{dispatch_runtime_tool, is_runtime_tool, runtime_tool_descriptors};

/// Default MCP protocol version advertised by this server.
pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// Exact number of MCP tools exposed by Nightmare Studio.
pub const TOOL_COUNT: usize = 49;

/// Public descriptor for one MCP tool (`inputSchema` never contains `$ref` or `$defs`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

impl ToolDescriptor {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }
}

/// Shared runtime state injected into all MCP HTTP and stdio handlers.
#[derive(Clone)]
pub struct McpContext {
    pub repo: StudioRepository,
    pub output_root: PathBuf,
    pub templates_dir: PathBuf,
    pub library_root: PathBuf,
    pub sfx_dir: PathBuf,
    pub music_dir: PathBuf,
    pub evidence_path: PathBuf,
    pub config_dir: PathBuf,
    pub job_runner: Option<JobRunner>,
    pub production_service: Option<EpisodeProductionService>,
    pub source_provider: Option<Arc<dyn SourceProvider>>,
    sessions: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for McpContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpContext")
            .field("output_root", &self.output_root)
            .field("templates_dir", &self.templates_dir)
            .field("library_root", &self.library_root)
            .field("sfx_dir", &self.sfx_dir)
            .field("music_dir", &self.music_dir)
            .field("evidence_path", &self.evidence_path)
            .field("config_dir", &self.config_dir)
            .field("has_job_runner", &self.job_runner.is_some())
            .field("has_production_service", &self.production_service.is_some())
            .field("has_source_provider", &self.source_provider.is_some())
            .finish()
    }
}

impl McpContext {
    /// Construct a new `McpContext` with paths derived from the repository's database directory
    /// (falling back to `data/` when using an in-memory repository).
    pub fn new(repo: StudioRepository) -> Self {
        let data_root = repo
            .database_path()
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("data"));
        let templates_dir = default_templates_dir();
        let config_dir = default_config_root();

        Self {
            repo,
            output_root: data_root.join("outputs"),
            templates_dir,
            library_root: data_root.join("assets").join("library"),
            sfx_dir: data_root.join("assets").join("sfx"),
            music_dir: data_root.join("assets").join("music"),
            evidence_path: data_root.join("youtube_seo_evidence.json"),
            config_dir,
            job_runner: None,
            production_service: None,
            source_provider: None,
            sessions: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn with_output_root(mut self, path: impl Into<PathBuf>) -> Self {
        self.output_root = path.into();
        self
    }

    pub fn with_templates_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.templates_dir = path.into();
        self
    }

    pub fn with_library_root(mut self, path: impl Into<PathBuf>) -> Self {
        self.library_root = path.into();
        self
    }

    pub fn with_sfx_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.sfx_dir = path.into();
        self
    }

    pub fn with_music_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.music_dir = path.into();
        self
    }

    pub fn with_evidence_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.evidence_path = path.into();
        self
    }

    pub fn with_config_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_dir = path.into();
        self
    }

    pub fn with_job_runner(mut self, runner: JobRunner) -> Self {
        self.job_runner = Some(runner);
        self
    }

    pub fn with_production_service(mut self, service: EpisodeProductionService) -> Self {
        self.production_service = Some(service);
        self
    }

    pub fn with_source_provider(mut self, provider: Arc<dyn SourceProvider>) -> Self {
        self.source_provider = Some(provider);
        self
    }

    pub fn register_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.sessions.lock() {
            guard.insert(session_id.to_string());
        }
    }

    pub fn remove_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.sessions.lock() {
            guard.remove(session_id);
        }
    }

    pub fn has_session(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .map(|guard| guard.contains(session_id))
            .unwrap_or(false)
    }

    pub fn episode_output_dir(&self, episode_id: &str) -> McpResult<PathBuf> {
        let dir = self.output_root.join(episode_id);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }
}

fn default_templates_dir() -> PathBuf {
    let repo_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("templates")
        .join("mode_b");
    if repo_dir.is_dir() {
        repo_dir
    } else {
        PathBuf::from("templates").join("mode_b")
    }
}

/// Return all 49 MCP tool descriptors in canonical registration order.
pub fn all_tools() -> Vec<ToolDescriptor> {
    let mut tools = Vec::with_capacity(TOOL_COUNT);
    tools.extend(legacy_tool_descriptors());
    tools.extend(agent_tool_descriptors());
    tools.extend(mode_b_tool_descriptors());
    tools.extend(runtime_tool_descriptors());
    tools
}

/// Return the list of all 49 MCP tool names.
pub fn all_tool_names() -> Vec<String> {
    all_tools().into_iter().map(|t| t.name).collect()
}

/// Dispatch one named tool call against `ctx`.
pub async fn dispatch_tool(
    ctx: &McpContext,
    name: &str,
    args: &Map<String, Value>,
) -> McpResult<Value> {
    if is_legacy_tool(name) {
        return dispatch_legacy_tool(ctx, name, args).await;
    }
    if is_agent_tool(name) {
        return dispatch_agent_tool(ctx, name, args);
    }
    if is_mode_b_tool(name) {
        return dispatch_mode_b_tool(ctx, name, args);
    }
    if is_runtime_tool(name) {
        return dispatch_runtime_tool(ctx, name, args).await;
    }
    Err(McpError::UnknownTool(format!("Unknown tool: {name}")))
}

/// Process one MCP JSON-RPC 2.0 request or notification.
///
/// Returns `(response_value_or_none, session_id_to_emit)`. Notifications
/// (messages without a non-null `id`, or `notifications/initialized`) return `None`.
pub async fn handle_mcp_jsonrpc(
    ctx: &McpContext,
    message: &Value,
    session_id: Option<&str>,
) -> (Option<Value>, Option<String>) {
    let Some(obj) = message.as_object() else {
        return (
            Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {"code": -32600, "message": "Invalid Request"},
            })),
            session_id.map(str::to_string),
        );
    };

    let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
    let has_id = obj.get("id").is_some_and(|v| !v.is_null());
    let req_id = obj.get("id").cloned().unwrap_or(Value::Null);
    let params = obj
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if method == "initialize" {
        let new_sid = session_id
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
        ctx.register_session(&new_sid);
        let client_ver = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(MCP_PROTOCOL_VERSION);
        return (
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": client_ver,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "nightmare-studio", "version": "2.0.0"},
                },
            })),
            Some(new_sid),
        );
    }

    if method == "notifications/initialized" || !has_id {
        return (None, session_id.map(str::to_string));
    }

    if method == "ping" {
        return (
            Some(json!({"jsonrpc": "2.0", "id": req_id, "result": {}})),
            session_id.map(str::to_string),
        );
    }

    if method == "tools/list" {
        let tools_json = serde_json::to_value(all_tools()).unwrap_or_else(|_| json!([]));
        return (
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {"tools": tools_json},
            })),
            session_id.map(str::to_string),
        );
    }

    if method == "tools/call" {
        let tool_name = params
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if tool_name.is_empty() {
            return (
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602, "message": "Missing tool name"},
                })),
                session_id.map(str::to_string),
            );
        }
        let tool_args = match extract_tool_args(&params) {
            Ok(m) => m,
            Err(msg) => {
                return (
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {"code": -32602, "message": msg},
                    })),
                    session_id.map(str::to_string),
                );
            }
        };

        let response = match dispatch_tool(ctx, tool_name, &tool_args).await {
            Ok(result) => {
                let text =
                    serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string());
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": text}],
                        "isError": false,
                    },
                })
            }
            Err(err) => {
                tracing::error!(tool = %tool_name, error = %err, "MCP tool call failed");
                let text = serde_json::to_string(&json!({"error": err.to_string()}))
                    .unwrap_or_else(|_| r#"{"error":"tool failed"}"#.to_string());
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": text}],
                        "isError": true,
                    },
                })
            }
        };
        return (Some(response), session_id.map(str::to_string));
    }

    (
        Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32601, "message": format!("Method not found: {method}")},
        })),
        session_id.map(str::to_string),
    )
}

pub(crate) fn extract_tool_args(
    container: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let raw = container
        .get("arguments")
        .filter(|v| !v.is_null())
        .or_else(|| container.get("input").filter(|v| !v.is_null()));
    match raw {
        None => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(_) => Err("Tool arguments must be a JSON object".to_string()),
    }
}

// ── Shared argument & data helpers ──────────────────────────────────────────

pub(crate) fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> McpResult<&'a str> {
    let val = args.get(key).and_then(Value::as_str).ok_or_else(|| {
        McpError::InvalidInput(format!("Missing required string argument: {key}"))
    })?;
    if val.is_empty() {
        return Err(McpError::InvalidInput(format!(
            "Argument '{key}' must be a non-empty string"
        )));
    }
    Ok(val)
}

pub(crate) fn opt_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(crate) fn opt_str_or<'a>(args: &'a Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

pub(crate) fn opt_bool(args: &Map<String, Value>, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub(crate) fn req_i64(args: &Map<String, Value>, key: &str) -> McpResult<i64> {
    let val = args.get(key).ok_or_else(|| {
        McpError::InvalidInput(format!("Missing required integer argument: {key}"))
    })?;
    value_as_i64(val)
        .ok_or_else(|| McpError::InvalidInput(format!("Argument '{key}' must be an integer")))
}

pub(crate) fn opt_i64(args: &Map<String, Value>, key: &str, default: i64) -> i64 {
    args.get(key).and_then(value_as_i64).unwrap_or(default)
}

pub(crate) fn value_as_i64(val: &Value) -> Option<i64> {
    match val {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

pub(crate) fn value_as_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

pub(crate) fn opt_str_vec(args: &Map<String, Value>, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn require_episode(ctx: &McpContext, episode_id: &str) -> McpResult<Value> {
    ctx.repo
        .get_episode(episode_id)?
        .ok_or_else(|| McpError::NotFound(format!("Episode does not exist: {episode_id}")))
}

pub(crate) fn decode_base64_or_path(
    image_bytes: Option<&str>,
    image_path: Option<&str>,
    missing_msg: &str,
) -> McpResult<Vec<u8>> {
    if let Some(b64) = image_bytes.filter(|s| !s.trim().is_empty()) {
        return BASE64_STANDARD
            .decode(b64.trim())
            .map_err(|e| McpError::InvalidInput(format!("Invalid base64 image_bytes: {e}")));
    }
    if let Some(path_str) = image_path.filter(|s| !s.trim().is_empty()) {
        let src = PathBuf::from(path_str);
        if !src.is_file() {
            return Err(McpError::InvalidInput(format!(
                "image_path does not exist: {path_str}"
            )));
        }
        return Ok(std::fs::read(&src)?);
    }
    Err(McpError::InvalidInput(missing_msg.to_string()))
}

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Verify PNG magic bytes, IHDR header, non-zero dimensions, and decodability.
/// Returns `(width, height, color_type)`.
pub(crate) fn validate_png_bytes(data: &[u8]) -> McpResult<(u32, u32, u8)> {
    if data.len() < 26 || &data[..8] != PNG_SIGNATURE || &data[12..16] != b"IHDR" {
        return Err(McpError::InvalidInput(
            "Invalid image: payload is not a valid PNG file (missing PNG signature or IHDR)"
                .to_string(),
        ));
    }
    let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    let color_type = data[25];
    if width == 0 || height == 0 {
        return Err(McpError::InvalidInput(format!(
            "Invalid PNG dimensions: {width}x{height}"
        )));
    }
    let img = image::load_from_memory_with_format(data, image::ImageFormat::Png)
        .map_err(|e| McpError::InvalidInput(format!("Invalid PNG image payload: {e}")))?;
    if img.width() == 0 || img.height() == 0 {
        return Err(McpError::InvalidInput(
            "Invalid PNG dimensions: 0x0".to_string(),
        ));
    }
    Ok((width, height, color_type))
}

/// Extract parsed metadata object from a `studio-db` row (`metadata` or `metadata_json`).
pub(crate) fn parse_row_metadata(row: &Value) -> Value {
    if let Some(obj) = row.get("metadata").filter(|v| v.is_object()) {
        return obj.clone();
    }
    if let Some(raw) = row.get("metadata_json").and_then(Value::as_str) {
        if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
            if parsed.is_object() {
                return parsed;
            }
        }
    }
    json!({})
}

/// Merge `extras` into a base JSON object value.
pub(crate) fn merge_json_object(base: Value, extras: Value) -> Value {
    let mut map = match base {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if let Value::Object(extra_map) = extras {
        for (k, v) in extra_map {
            map.insert(k, v);
        }
    }
    Value::Object(map)
}
