//! Pure ACP JSON-RPC 2.0 message builders, event normalizers, and permission policy.
//!
//! Mirrors `app/acp/protocol.py` verbatim.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::AcpError;

/// ACP wire protocol version supported by Nightmare Studio.
pub const ACP_PROTOCOL_VERSION: u32 = 1;

/// Default local MCP HTTP endpoint attached to every `session/new` call.
pub const DEFAULT_MCP_URL: &str = "http://127.0.0.1:8200/mcp";

const TRUSTED_TOOL_PREFIXES: &[&str] = &[
    "mcp_nightmare-studio_",
    "nightmare-studio/",
    "mcp(nightmare-studio",
];

const TRUSTED_EXACT_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "grep_search",
    "find_by_name",
    "invoke_subagent",
    "define_subagent",
    "send_message",
    "manage_subagents",
    "image-generator",
    "update_steps",
];

const TRUSTED_WRITE_SUBDIRS: &[&str] = &["templates/mode_b/", "data/outputs/"];

/// Tool approval policy controlling automatic vs. user-gated permission responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    Strict,
    #[default]
    TrustedStudio,
    FullAuto,
}

impl ApprovalPolicy {
    /// Return the canonical snake_case wire/DB representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::TrustedStudio => "trusted_studio",
            Self::FullAuto => "full_auto",
        }
    }

    /// Parse a policy string, treating blank strings as [`Self::TrustedStudio`].
    pub fn parse_or_default(raw: &str) -> Result<Self, AcpError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            Ok(Self::TrustedStudio)
        } else {
            Self::from_str(trimmed)
        }
    }
}

impl fmt::Display for ApprovalPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ApprovalPolicy {
    type Err = AcpError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "strict" => Ok(Self::Strict),
            "trusted_studio" => Ok(Self::TrustedStudio),
            "full_auto" => Ok(Self::FullAuto),
            other => Err(AcpError::InvalidInput(format!(
                "Invalid approval_policy: '{other}'. Expected one of ['trusted_studio', 'full_auto', 'strict']"
            ))),
        }
    }
}

/// Build an ACP `initialize` JSON-RPC request.
pub fn build_initialize(req_id: i64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "initialize",
        "params": {
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {"readTextFile": true, "writeTextFile": true},
                "terminal": false,
            },
            "clientInfo": {"name": "nightmare-studio", "version": "2.0.0"},
        },
    })
}

/// Build an ACP `session/new` JSON-RPC request attaching the HTTP `nightmare-studio` MCP server.
pub fn build_session_new(req_id: i64, cwd: &str, mcp_url: &str) -> Value {
    let url = if mcp_url.trim().is_empty() {
        DEFAULT_MCP_URL
    } else {
        mcp_url
    };
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": [
                {
                    "name": "nightmare-studio",
                    "type": "http",
                    "url": url,
                    "headers": [],
                }
            ],
        },
    })
}

/// Build an ACP `session/prompt` JSON-RPC request.
pub fn build_session_prompt(req_id: i64, acp_session_id: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/prompt",
        "params": {
            "sessionId": acp_session_id,
            "prompt": [{"type": "text", "text": text}],
        },
    })
}

/// Build an ACP `session/cancel` JSON-RPC notification.
pub fn build_session_cancel(acp_session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": {"sessionId": acp_session_id},
    })
}

/// Build a JSON-RPC reply to a server-initiated `session/request_permission` request.
pub fn build_permission_reply(req_id: &Value, option_id: Option<&str>) -> Value {
    match option_id.filter(|s| !s.is_empty()) {
        None => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"outcome": {"outcome": "cancelled"}},
        }),
        Some(opt) => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"outcome": {"outcome": "selected", "optionId": opt}},
        }),
    }
}

/// Resolve a UI decision (`"allow_once"`, `"allow_session"`, `"deny"`) to an ACP `optionId`.
pub fn pick_option_id(options: &[Value], decision: &str) -> Option<String> {
    let wanted: &[&str] = match decision {
        "allow_once" => &["allow_once", "allow"],
        "allow_session" => &["allow_always", "allow_session", "allow_once"],
        "deny" => &["reject_once", "reject_always", "deny"],
        _ => &[],
    };
    for target_kind in wanted {
        for opt in options {
            let kind = opt
                .get("kind")
                .map(value_as_plain_string)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if kind == *target_kind {
                if let Some(id) = extract_option_id(opt) {
                    return Some(id);
                }
            }
        }
    }
    if decision.starts_with("allow") {
        for opt in options {
            if let Some(id) = extract_option_id(opt) {
                return Some(id);
            }
        }
    }
    None
}

/// Return an ACP `optionId` to auto-approve, or `None` when manual user approval is required.
pub fn should_auto_approve(
    params: &Value,
    approval_policy: ApprovalPolicy,
    workspace_root: &Path,
) -> Option<String> {
    let options: Vec<Value> = params
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter(|v| v.is_object()).cloned().collect())
        .unwrap_or_default();

    match approval_policy {
        ApprovalPolicy::Strict => return None,
        ApprovalPolicy::FullAuto => {
            return pick_option_id(&options, "allow_session")
                .or_else(|| pick_option_id(&options, "allow_once"));
        }
        ApprovalPolicy::TrustedStudio => {}
    }

    let tool_call = params.get("toolCall").filter(|v| v.is_object());
    let title = str_field(tool_call, "title")
        .or_else(|| str_field(Some(params), "title"))
        .unwrap_or_default();
    let title = title.trim();
    let kind = str_field(tool_call, "kind")
        .or_else(|| str_field(Some(params), "kind"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let lower_title = title.to_ascii_lowercase();

    if matches!(kind.as_str(), "read" | "search" | "think" | "fetch") {
        return pick_option_id(&options, "allow_once");
    }
    if TRUSTED_EXACT_TOOLS.contains(&lower_title.as_str())
        || TRUSTED_TOOL_PREFIXES
            .iter()
            .any(|prefix| lower_title.starts_with(prefix))
    {
        return pick_option_id(&options, "allow_once");
    }
    if lower_title.contains("nightmare-studio")
        || lower_title.contains("invoke_subagent")
        || lower_title.contains("image-generator")
    {
        return pick_option_id(&options, "allow_once");
    }

    if matches!(kind.as_str(), "edit" | "write") {
        let raw_input = tool_call
            .and_then(|tc| tc.get("rawInput"))
            .filter(|v| v.is_object());
        let target_raw = str_field(raw_input, "path")
            .or_else(|| str_field(raw_input, "Path"))
            .unwrap_or_default();
        if is_trusted_write_path(&target_raw, workspace_root) {
            return pick_option_id(&options, "allow_once");
        }
    }

    None
}

/// Map an ACP `session/update` notification into `(browser_event_type, payload)`.
pub fn normalize_session_update(params: &Value) -> (String, Value) {
    let update = params
        .get("update")
        .filter(|v| v.is_object())
        .unwrap_or(params);
    let kind = non_empty_str_field(Some(update), "sessionUpdate")
        .or_else(|| non_empty_str_field(Some(update), "type"))
        .unwrap_or_else(|| "update".to_string());
    let kind = kind.trim();

    match kind {
        "agent_message_chunk" | "message_chunk" => (
            "message.delta".to_string(),
            json!({ "chunk": extract_chunk_text(update) }),
        ),
        "agent_thought_chunk" | "thought_chunk" => (
            "thought.delta".to_string(),
            json!({ "chunk": extract_chunk_text(update) }),
        ),
        "plan" => {
            let entries = update
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            ("plan.updated".to_string(), json!({ "entries": entries }))
        }
        "tool_call" => normalize_tool_call(update),
        "tool_call_update" => {
            let output_raw = update
                .get("rawOutput")
                .filter(|v| is_json_truthy(v))
                .or_else(|| update.get("content").filter(|v| is_json_truthy(v)));
            let output_preview = output_raw
                .map(|v| truncate_chars(&value_as_plain_string(v), 400))
                .unwrap_or_default();
            (
                "tool.update".to_string(),
                json!({
                    "tool_call_id": str_field(Some(update), "toolCallId").unwrap_or_default(),
                    "status": non_empty_str_field(Some(update), "status")
                        .unwrap_or_else(|| "running".to_string()),
                    "output_preview": output_preview,
                }),
            )
        }
        _ => {
            let payload = if update.is_object() {
                update.clone()
            } else {
                json!({})
            };
            ("session.update".to_string(), payload)
        }
    }
}

/// Strip Windows extended-length prefixes (`\\?\`) and normalize backslashes to `/`.
pub fn normalize_posix_path(raw: &str) -> String {
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!("//{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| raw.to_string());
    let posix = stripped.replace('\\', "/");
    posix
        .strip_prefix("//?/UNC/")
        .map(|rest| format!("//{rest}"))
        .or_else(|| posix.strip_prefix("//?/").map(str::to_string))
        .unwrap_or(posix)
}

/// Return a clean filesystem path string without Windows `\\?\` verbatim prefixes.
pub fn clean_path_string(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| raw.into_owned())
}

fn normalize_tool_call(update: &Value) -> (String, Value) {
    let title = non_empty_str_field(Some(update), "title")
        .or_else(|| non_empty_str_field(Some(update), "name"))
        .unwrap_or_default();
    let raw_input = update.get("rawInput").filter(|v| v.is_object());
    let tool_call_id = str_field(Some(update), "toolCallId").unwrap_or_default();

    if title.to_ascii_lowercase().contains("invoke_subagent") {
        let role = non_empty_str_field(raw_input, "TypeName")
            .or_else(|| non_empty_str_field(raw_input, "Role"))
            .unwrap_or_else(|| "subagent".to_string());
        let summary_raw = non_empty_str_field(raw_input, "Role")
            .or_else(|| non_empty_str_field(raw_input, "Prompt"))
            .unwrap_or_default();
        return (
            "subagent.update".to_string(),
            json!({
                "tool_call_id": tool_call_id,
                "role": role,
                "status": non_empty_str_field(Some(update), "status")
                    .unwrap_or_else(|| "running".to_string()),
                "summary": truncate_chars(&summary_raw, 200),
            }),
        );
    }

    let input_preview = raw_input
        .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
        .map(|v| truncate_chars(&value_as_plain_string(v), 300))
        .unwrap_or_default();

    (
        "tool.call".to_string(),
        json!({
            "tool_call_id": tool_call_id,
            "name": title,
            "kind": non_empty_str_field(Some(update), "kind")
                .unwrap_or_else(|| "other".to_string()),
            "status": non_empty_str_field(Some(update), "status")
                .unwrap_or_else(|| "pending".to_string()),
            "input_preview": input_preview,
        }),
    )
}

fn is_trusted_write_path(target_raw: &str, workspace_root: &Path) -> bool {
    if target_raw.is_empty() {
        return false;
    }
    let target_posix = normalize_posix_path(target_raw);
    let resolved_root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let root_posix = normalize_posix_path(&resolved_root.to_string_lossy());
    let mut rel = match strip_workspace_prefix(&target_posix, &root_posix) {
        Some(suffix) => suffix,
        None => {
            let mut r = target_posix.as_str();
            while let Some(stripped) = r.strip_prefix("./") {
                r = stripped;
            }
            r
        }
    };
    while let Some(stripped) = rel.strip_prefix("./") {
        rel = stripped;
    }
    TRUSTED_WRITE_SUBDIRS
        .iter()
        .any(|prefix| rel.starts_with(prefix))
        && !rel.contains("..")
}

fn strip_workspace_prefix<'a>(target: &'a str, root: &str) -> Option<&'a str> {
    let prefix = format!("{}/", root.trim_end_matches('/'));
    if let Some(rest) = target.strip_prefix(&prefix) {
        return Some(rest);
    }
    #[cfg(windows)]
    {
        if target.len() >= prefix.len()
            && target.is_char_boundary(prefix.len())
            && target[..prefix.len()].eq_ignore_ascii_case(&prefix)
        {
            return Some(&target[prefix.len()..]);
        }
    }
    None
}

fn extract_option_id(opt: &Value) -> Option<String> {
    non_empty_str_field(Some(opt), "optionId").or_else(|| non_empty_str_field(Some(opt), "id"))
}

fn extract_chunk_text(update: &Value) -> String {
    if let Some(content) = update.get("content").and_then(Value::as_object) {
        content
            .get("text")
            .map(value_as_plain_string)
            .unwrap_or_default()
    } else {
        update
            .get("text")
            .map(value_as_plain_string)
            .unwrap_or_default()
    }
}

fn str_field(obj: Option<&Value>, key: &str) -> Option<String> {
    let val = obj?.get(key)?;
    if val.is_null() {
        return None;
    }
    Some(value_as_plain_string(val))
}

fn non_empty_str_field(obj: Option<&Value>, key: &str) -> Option<String> {
    str_field(obj, key).filter(|s| !s.is_empty())
}

fn is_json_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn value_as_plain_string(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        text.chars().take(max_chars).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_options() -> Vec<Value> {
        vec![
            json!({"optionId": "opt_allow_once", "kind": "allow_once", "name": "Allow once"}),
            json!({"optionId": "opt_allow_always", "kind": "allow_always", "name": "Allow always"}),
            json!({"optionId": "opt_deny", "kind": "reject_once", "name": "Deny"}),
        ]
    }

    #[test]
    fn approval_policy_parse_and_display() {
        assert_eq!(ApprovalPolicy::Strict.to_string(), "strict");
        assert_eq!(ApprovalPolicy::TrustedStudio.to_string(), "trusted_studio");
        assert_eq!(ApprovalPolicy::FullAuto.to_string(), "full_auto");

        assert_eq!(
            ApprovalPolicy::from_str("STRICT").ok(),
            Some(ApprovalPolicy::Strict)
        );
        assert_eq!(
            ApprovalPolicy::from_str(" trusted_studio ").ok(),
            Some(ApprovalPolicy::TrustedStudio)
        );
        assert_eq!(
            ApprovalPolicy::from_str("full_auto").ok(),
            Some(ApprovalPolicy::FullAuto)
        );
        assert_eq!(
            ApprovalPolicy::parse_or_default("").ok(),
            Some(ApprovalPolicy::TrustedStudio)
        );
        assert!(ApprovalPolicy::from_str("yolo").is_err());
    }

    #[test]
    fn builders_emit_expected_jsonrpc_envelopes() {
        let init = build_initialize(1);
        assert_eq!(init["jsonrpc"], "2.0");
        assert_eq!(init["id"], 1);
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["protocolVersion"], 1);
        assert_eq!(init["params"]["clientCapabilities"]["terminal"], false);

        let sess = build_session_new(2, "/repo", "http://127.0.0.1:9999/mcp");
        assert_eq!(sess["method"], "session/new");
        assert_eq!(sess["params"]["cwd"], "/repo");
        assert_eq!(sess["params"]["mcpServers"][0]["name"], "nightmare-studio");
        assert_eq!(sess["params"]["mcpServers"][0]["type"], "http");
        assert_eq!(
            sess["params"]["mcpServers"][0]["url"],
            "http://127.0.0.1:9999/mcp"
        );

        let default_sess = build_session_new(3, "/repo", "");
        assert_eq!(
            default_sess["params"]["mcpServers"][0]["url"],
            DEFAULT_MCP_URL
        );

        let prompt = build_session_prompt(10, "acp_1", "Hello");
        assert_eq!(prompt["method"], "session/prompt");
        assert_eq!(prompt["params"]["sessionId"], "acp_1");
        assert_eq!(prompt["params"]["prompt"][0]["text"], "Hello");

        let cancel = build_session_cancel("acp_1");
        assert_eq!(cancel["method"], "session/cancel");
        assert!(cancel.get("id").is_none());
        assert_eq!(cancel["params"]["sessionId"], "acp_1");

        let reply_ok = build_permission_reply(&json!(99), Some("opt_1"));
        assert_eq!(reply_ok["result"]["outcome"]["outcome"], "selected");
        assert_eq!(reply_ok["result"]["outcome"]["optionId"], "opt_1");

        let reply_cancel = build_permission_reply(&json!(99), None);
        assert_eq!(reply_cancel["result"]["outcome"]["outcome"], "cancelled");
    }

    #[test]
    fn pick_option_id_resolves_decisions() {
        let opts = sample_options();
        assert_eq!(
            pick_option_id(&opts, "allow_once").as_deref(),
            Some("opt_allow_once")
        );
        assert_eq!(
            pick_option_id(&opts, "allow_session").as_deref(),
            Some("opt_allow_always")
        );
        assert_eq!(pick_option_id(&opts, "deny").as_deref(), Some("opt_deny"));
        assert_eq!(pick_option_id(&opts, "unknown"), None);
    }

    #[test]
    fn should_auto_approve_enforces_all_three_policies() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path();
        let options = sample_options();

        let mcp_req = json!({
            "toolCall": {"title": "mcp_nightmare-studio_save_script", "kind": "other"},
            "options": options,
        });
        let read_req = json!({
            "toolCall": {"title": "inspect", "kind": "read"},
            "options": options,
        });
        let search_req = json!({
            "toolCall": {"title": "custom_search", "kind": "search"},
            "options": options,
        });
        let think_req = json!({
            "toolCall": {"title": "plan", "kind": "think"},
            "options": options,
        });
        let fetch_req = json!({
            "toolCall": {"title": "fetch_url", "kind": "fetch"},
            "options": options,
        });
        let subagent_req = json!({
            "toolCall": {"title": "invoke_subagent", "kind": "other"},
            "options": options,
        });
        let image_gen_req = json!({
            "toolCall": {"title": "image-generator", "kind": "other"},
            "options": options,
        });
        let template_write = json!({
            "toolCall": {
                "title": "edit_file",
                "kind": "edit",
                "rawInput": {"path": root.join("templates").join("mode_b").join("attic.html").to_string_lossy()},
            },
            "options": options,
        });
        let outputs_write = json!({
            "toolCall": {
                "title": "write_file",
                "kind": "write",
                "rawInput": {"Path": root.join("data").join("outputs").join("ep1").join("meta.json").to_string_lossy()},
            },
            "options": options,
        });
        let traversal_write = json!({
            "toolCall": {
                "title": "write_file",
                "kind": "write",
                "rawInput": {"path": "templates/mode_b/../../app/jobs.py"},
            },
            "options": options,
        });
        let outside_write = json!({
            "toolCall": {
                "title": "edit_file",
                "kind": "edit",
                "rawInput": {"path": root.join("app").join("jobs.py").to_string_lossy()},
            },
            "options": options,
        });
        let shell_req = json!({
            "toolCall": {"title": "run_command", "kind": "execute", "rawInput": {"command": "rm -rf /"}},
            "options": options,
        });

        // TrustedStudio allows studio/read/search/think/fetch/subagent/image-generator & scoped writes.
        for req in [
            &mcp_req,
            &read_req,
            &search_req,
            &think_req,
            &fetch_req,
            &subagent_req,
            &image_gen_req,
            &template_write,
            &outputs_write,
        ] {
            assert_eq!(
                should_auto_approve(req, ApprovalPolicy::TrustedStudio, root).as_deref(),
                Some("opt_allow_once"),
                "expected auto-approve for {req}"
            );
        }
        for req in [&traversal_write, &outside_write, &shell_req] {
            assert_eq!(
                should_auto_approve(req, ApprovalPolicy::TrustedStudio, root),
                None,
                "expected manual approval for {req}"
            );
        }

        // Strict blocks everything.
        assert_eq!(
            should_auto_approve(&mcp_req, ApprovalPolicy::Strict, root),
            None
        );
        assert_eq!(
            should_auto_approve(&read_req, ApprovalPolicy::Strict, root),
            None
        );

        // FullAuto approves everything, preferring allow_session/allow_always.
        assert_eq!(
            should_auto_approve(&shell_req, ApprovalPolicy::FullAuto, root).as_deref(),
            Some("opt_allow_always")
        );
    }

    #[test]
    fn normalize_session_update_handles_all_event_kinds() {
        let (t, p) = normalize_session_update(&json!({
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "Hello"}}
        }));
        assert_eq!(t, "message.delta");
        assert_eq!(p, json!({"chunk": "Hello"}));

        let (t, p) = normalize_session_update(&json!({
            "update": {"sessionUpdate": "agent_thought_chunk", "content": {"text": "Thinking"}}
        }));
        assert_eq!(t, "thought.delta");
        assert_eq!(p, json!({"chunk": "Thinking"}));

        let (t, p) = normalize_session_update(&json!({
            "update": {"sessionUpdate": "plan", "entries": [{"content": "Step 1"}]}
        }));
        assert_eq!(t, "plan.updated");
        assert_eq!(p, json!({"entries": [{"content": "Step 1"}]}));

        let (t, p) = normalize_session_update(&json!({
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc_sub",
                "title": "invoke_subagent",
                "status": "running",
                "rawInput": {"TypeName": "artist", "Role": "Mode B Artist"},
            }
        }));
        assert_eq!(t, "subagent.update");
        assert_eq!(p["role"], "artist");
        assert_eq!(p["tool_call_id"], "tc_sub");
        assert_eq!(p["summary"], "Mode B Artist");

        let (t, p) = normalize_session_update(&json!({
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc_1",
                "title": "mcp_nightmare-studio_save_script",
                "kind": "other",
                "status": "pending",
                "rawInput": {"episode_id": "ep_1"},
            }
        }));
        assert_eq!(t, "tool.call");
        assert_eq!(p["name"], "mcp_nightmare-studio_save_script");
        assert_eq!(p["kind"], "other");
        assert_eq!(p["status"], "pending");
        assert!(p["input_preview"]
            .as_str()
            .unwrap_or_default()
            .contains("ep_1"));

        let (t, p) = normalize_session_update(&json!({
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc_1",
                "status": "completed",
                "rawOutput": "saved",
            }
        }));
        assert_eq!(t, "tool.update");
        assert_eq!(p["tool_call_id"], "tc_1");
        assert_eq!(p["status"], "completed");
        assert_eq!(p["output_preview"], "saved");

        let (t, p) = normalize_session_update(&json!({
            "update": {"sessionUpdate": "custom_ping", "seq": 7}
        }));
        assert_eq!(t, "session.update");
        assert_eq!(p["seq"], 7);
    }

    #[test]
    fn normalize_session_update_truncates_multibyte_utf8_safely() {
        let long_vi = "đ".repeat(500);
        let (t, p) = normalize_session_update(&json!({
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc_utf8",
                "title": "invoke_subagent",
                "rawInput": {"TypeName": "narrator", "Prompt": long_vi},
            }
        }));
        assert_eq!(t, "subagent.update");
        assert_eq!(p["summary"].as_str().map(|s| s.chars().count()), Some(200));

        let (t2, p2) = normalize_session_update(&json!({
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc_utf8",
                "rawOutput": long_vi,
            }
        }));
        assert_eq!(t2, "tool.update");
        assert_eq!(
            p2["output_preview"].as_str().map(|s| s.chars().count()),
            Some(400)
        );
    }

    #[test]
    fn windows_verbatim_prefixes_are_stripped_safely() {
        assert_eq!(
            normalize_posix_path(r"\\?\F:\truyen_ma\nightmare_studio\templates\mode_b\a.html"),
            "F:/truyen_ma/nightmare_studio/templates/mode_b/a.html"
        );
        assert_eq!(
            normalize_posix_path(r"\\?\UNC\server\share\dir\file.json"),
            "//server/share/dir/file.json"
        );
        assert_eq!(
            clean_path_string(Path::new(r"\\?\F:\truyen_ma\nightmare_studio")),
            r"F:\truyen_ma\nightmare_studio"
        );

        let root = Path::new(r"F:\truyen_ma\nightmare_studio");
        let req = json!({
            "toolCall": {
                "title": "write_file",
                "kind": "write",
                "rawInput": {"path": r"\\?\F:\truyen_ma\nightmare_studio\templates\mode_b\ok.html"},
            },
            "options": sample_options(),
        });
        assert_eq!(
            should_auto_approve(&req, ApprovalPolicy::TrustedStudio, root).as_deref(),
            Some("opt_allow_once")
        );
    }
}
