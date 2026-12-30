//! Session manager bridging Nightmare Studio UI (REST + SSE) to `agy acp` Orchestrator sessions.
//!
//! Mirrors `app/acp/manager.py` with SQLite-backed event logs and `tokio::sync::broadcast` fanout.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use studio_db::StudioRepository;
use tokio::sync::{broadcast, oneshot, Mutex};
use tokio::task::JoinHandle;
use tracing::warn;
use uuid::Uuid;

use crate::error::{AcpError, AcpResult};
use crate::process::{
    resolve_agy_binary, AcpTransport, SubprocessAcpTransport, TransportCallbacks,
};
use crate::protocol::{
    build_initialize, build_permission_reply, build_session_cancel, build_session_new,
    build_session_prompt, clean_path_string, normalize_session_update, pick_option_id,
    should_auto_approve, ApprovalPolicy, DEFAULT_MCP_URL,
};

const BROADCAST_CAPACITY: usize = 256;
const DEFAULT_EVENT_REPLAY_LIMIT: usize = 5000;
const INIT_TIMEOUT: Duration = Duration::from_secs(30);
const SESSION_NEW_TIMEOUT: Duration = Duration::from_secs(90);
const TURN_TIMEOUT: Duration = Duration::from_secs(1800);
const DEFAULT_SESSION_TITLE: &str = "Orchestrator — Mode B v2";

/// Factory closure producing an [`AcpTransport`] per new Orchestrator session.
pub type TransportFactory = Arc<dyn Fn() -> Arc<dyn AcpTransport> + Send + Sync>;

/// Health snapshot matching `/api/acp/health` and `web/src/lib/acp.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpHealth {
    pub agy_installed: bool,
    pub agy_path: String,
    pub mcp_url: String,
    pub agents_discovered: Vec<String>,
    pub active_sessions: usize,
    pub live_session_ids: Vec<String>,
}

struct PendingPermission {
    sender: oneshot::Sender<Option<String>>,
    options: Vec<Value>,
}

struct ActiveTurn {
    cancel_tx: Option<oneshot::Sender<()>>,
    handle: JoinHandle<()>,
}

struct LiveSession {
    acp_session_id: RwLock<String>,
    approval_policy: ApprovalPolicy,
    transport: Arc<dyn AcpTransport>,
    next_req_id: AtomicI64,
    active_turn_id: RwLock<String>,
    turn_state: Mutex<Option<ActiveTurn>>,
    closing: AtomicBool,
    events_tx: broadcast::Sender<Value>,
    pending_permissions: std::sync::Mutex<HashMap<String, PendingPermission>>,
}

impl LiveSession {
    fn alloc_id(&self) -> i64 {
        self.next_req_id.fetch_add(1, Ordering::Relaxed)
    }

    fn current_turn_id(&self) -> String {
        self.active_turn_id
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn set_turn_id(&self, turn_id: String) {
        if let Ok(mut guard) = self.active_turn_id.write() {
            *guard = turn_id;
        }
    }

    fn current_acp_session_id(&self) -> String {
        self.acp_session_id
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn set_acp_session_id(&self, acp_id: String) {
        if let Ok(mut guard) = self.acp_session_id.write() {
            *guard = acp_id;
        }
    }

    fn cancel_all_permissions(&self) {
        if let Ok(mut map) = self.pending_permissions.lock() {
            for (_, entry) in map.drain() {
                let _ = entry.sender.send(None);
            }
        }
    }
}

/// Manages local interactive Orchestrator ACP sessions backed by SQLite event logs.
#[derive(Clone)]
pub struct AcpSessionManager {
    repo: StudioRepository,
    workspace_root: PathBuf,
    mcp_url: String,
    transport_factory: TransportFactory,
    live: Arc<RwLock<HashMap<String, Arc<LiveSession>>>>,
}

impl AcpSessionManager {
    /// Construct a manager using the real [`SubprocessAcpTransport`] for `agy acp --stdio`.
    pub fn new(
        repo: StudioRepository,
        workspace_root: impl Into<PathBuf>,
        mcp_url: impl Into<String>,
    ) -> Self {
        let raw_root = workspace_root.into();
        let resolved_root = raw_root.canonicalize().unwrap_or(raw_root);
        let raw_mcp = mcp_url.into();
        let mcp_url = if raw_mcp.trim().is_empty() {
            DEFAULT_MCP_URL.to_string()
        } else {
            raw_mcp
        };
        let factory_root = resolved_root.clone();
        let transport_factory: TransportFactory =
            Arc::new(move || Arc::new(SubprocessAcpTransport::new(factory_root.clone())));

        Self {
            repo,
            workspace_root: resolved_root,
            mcp_url,
            transport_factory,
            live: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Replace the transport factory (primarily for injecting mock transports in tests).
    pub fn with_transport_factory(mut self, factory: TransportFactory) -> Self {
        self.transport_factory = factory;
        self
    }

    /// Borrow the backing SQLite repository.
    pub fn repository(&self) -> &StudioRepository {
        &self.repo
    }

    /// Return the resolved workspace root directory.
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Return the configured MCP HTTP endpoint URL.
    pub fn mcp_url(&self) -> &str {
        &self.mcp_url
    }

    /// Check `agy` availability, discover `.agents/agents/*.md`, and report live sessions.
    pub fn health(&self) -> AcpHealth {
        let agy = resolve_agy_binary();
        let agents_discovered = discover_agents(&self.workspace_root);
        let live_session_ids = self.live_session_ids();
        AcpHealth {
            agy_installed: agy.is_some(),
            agy_path: agy.map(|p| clean_path_string(&p)).unwrap_or_default(),
            mcp_url: self.mcp_url.clone(),
            agents_discovered,
            active_sessions: live_session_ids.len(),
            live_session_ids,
        }
    }

    /// Return sorted IDs of all currently live sessions.
    pub fn live_session_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .live
            .read()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// Return whether `session_id` currently has a live transport handle.
    pub fn is_live(&self, session_id: &str) -> bool {
        self.live
            .read()
            .map(|m| m.contains_key(session_id))
            .unwrap_or(false)
    }

    /// Create a persistent ACP session, start its transport, and run `initialize` + `session/new`.
    pub async fn create_session(
        &self,
        project_id: Option<&str>,
        episode_id: Option<&str>,
        title: &str,
        model: &str,
        approval_policy: &str,
    ) -> AcpResult<Value> {
        let policy = ApprovalPolicy::parse_or_default(approval_policy)?;
        let eff_title = if title.trim().is_empty() {
            DEFAULT_SESSION_TITLE
        } else {
            title.trim()
        };
        let record = self.repo.create_acp_session(
            project_id,
            episode_id,
            "orchestrator",
            "",
            eff_title,
            model,
            policy.as_str(),
            None,
        )?;
        let sid = record
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let (events_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let transport = (self.transport_factory)();
        let live = Arc::new(LiveSession {
            acp_session_id: RwLock::new(String::new()),
            approval_policy: policy,
            transport: Arc::clone(&transport),
            next_req_id: AtomicI64::new(10),
            active_turn_id: RwLock::new(String::new()),
            turn_state: Mutex::new(None),
            closing: AtomicBool::new(false),
            events_tx,
            pending_permissions: std::sync::Mutex::new(HashMap::new()),
        });

        if let Ok(mut guard) = self.live.write() {
            guard.insert(sid.clone(), Arc::clone(&live));
        }

        let callbacks = self.build_callbacks(sid.clone(), Arc::clone(&live));
        let init_result = self
            .start_and_handshake(&sid, &live, callbacks, project_id, episode_id)
            .await;

        match init_result {
            Ok(updated) => Ok(updated),
            Err(err) => {
                let _ = self
                    .repo
                    .update_acp_session(&sid, &json!({ "status": "error" }));
                self.emit_with_tx(
                    &sid,
                    "session.error",
                    &json!({
                        "code": "INIT_FAILED",
                        "message": err.to_string(),
                        "recoverable": false,
                    }),
                    "",
                    Some(&live.events_tx),
                );
                if let Ok(mut guard) = self.live.write() {
                    guard.remove(&sid);
                }
                live.closing.store(true, Ordering::SeqCst);
                live.cancel_all_permissions();
                if let Err(close_err) = transport.close().await {
                    warn!("failed closing ACP transport after init error for {sid}: {close_err}");
                }
                Err(err)
            }
        }
    }

    /// Start an async Orchestrator prompt turn on a live session.
    pub async fn send_prompt(
        &self,
        session_id: &str,
        text: &str,
        include_context: bool,
    ) -> AcpResult<Value> {
        let live = self
            .get_live(session_id)
            .ok_or_else(|| AcpError::SessionNotLive(session_id.to_string()))?;

        let cleaned = text.trim();
        if cleaned.is_empty() {
            return Err(AcpError::InvalidInput(
                "Prompt text cannot be empty".to_string(),
            ));
        }

        let mut turn_guard = live.turn_state.lock().await;
        if turn_guard
            .as_ref()
            .is_some_and(|active| !active.handle.is_finished())
        {
            return Err(AcpError::TurnAlreadyRunning(session_id.to_string()));
        }

        let session_row = self
            .repo
            .get_acp_session(session_id)?
            .unwrap_or_else(|| json!({}));
        let final_prompt = if include_context {
            let preamble = orchestrator_preamble(
                &self.repo,
                session_row.get("project_id").and_then(Value::as_str),
                session_row.get("episode_id").and_then(Value::as_str),
                &self.mcp_url,
            );
            format!("{preamble}\n\n---\nYêu cầu của PO:\n{cleaned}")
        } else {
            cleaned.to_string()
        };

        let turn_hex = Uuid::new_v4().simple().to_string();
        let turn_id = format!("turn_{}", &turn_hex[..10]);
        live.set_turn_id(turn_id.clone());

        let _ = self
            .repo
            .update_acp_session(session_id, &json!({ "status": "running" }));
        self.emit_with_tx(
            session_id,
            "turn.started",
            &json!({ "turn_id": turn_id, "user_text": cleaned }),
            &turn_id,
            Some(&live.events_tx),
        );

        let (cancel_tx, cancel_rx) = oneshot::channel();
        let req_id = live.alloc_id();
        let acp_sid = live.current_acp_session_id();
        let prompt_msg = build_session_prompt(req_id, &acp_sid, &final_prompt);
        let mgr = self.clone();
        let sid = session_id.to_string();
        let live_task = Arc::clone(&live);
        let task_turn_id = turn_id.clone();

        let handle = tokio::spawn(async move {
            let outcome = tokio::select! {
                res = live_task.transport.send_request("session/prompt", prompt_msg, TURN_TIMEOUT) => Some(res),
                _ = cancel_rx => None,
            };

            if live_task.closing.load(Ordering::SeqCst) {
                return;
            }

            let _ = mgr
                .repo
                .update_acp_session(&sid, &json!({ "status": "ready" }));
            match outcome {
                Some(Ok(res)) => {
                    let stop_reason = res
                        .get("stopReason")
                        .or_else(|| res.get("stop_reason"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("end_turn");
                    mgr.emit_with_tx(
                        &sid,
                        "turn.completed",
                        &json!({ "turn_id": task_turn_id, "stop_reason": stop_reason }),
                        &task_turn_id,
                        Some(&live_task.events_tx),
                    );
                }
                None => {
                    mgr.emit_with_tx(
                        &sid,
                        "turn.completed",
                        &json!({ "turn_id": task_turn_id, "stop_reason": "cancelled" }),
                        &task_turn_id,
                        Some(&live_task.events_tx),
                    );
                }
                Some(Err(err)) => {
                    mgr.emit_with_tx(
                        &sid,
                        "session.error",
                        &json!({
                            "code": "TURN_FAILED",
                            "message": err.to_string(),
                            "recoverable": true,
                        }),
                        &task_turn_id,
                        Some(&live_task.events_tx),
                    );
                }
            }

            if live_task.current_turn_id() == task_turn_id {
                live_task.set_turn_id(String::new());
            }
        });

        *turn_guard = Some(ActiveTurn {
            cancel_tx: Some(cancel_tx),
            handle,
        });

        Ok(json!({
            "session_id": session_id,
            "turn_id": turn_id,
            "status": "running",
        }))
    }

    /// Resolve a pending manual permission prompt and emit `permission.resolved`.
    pub fn respond_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: &str,
    ) -> AcpResult<Value> {
        if !matches!(decision, "allow_once" | "allow_session" | "deny") {
            return Err(AcpError::InvalidInput(format!(
                "Invalid permission decision: '{decision}'. Expected allow_once, allow_session, or deny"
            )));
        }
        let live = self
            .get_live(session_id)
            .ok_or_else(|| AcpError::SessionNotLive(session_id.to_string()))?;

        let entry = live
            .pending_permissions
            .lock()
            .map_err(|_| AcpError::Transport("permission lock poisoned".to_string()))?
            .remove(request_id)
            .ok_or_else(|| AcpError::PermissionNotFound(request_id.to_string()))?;

        let option_id = pick_option_id(&entry.options, decision);
        let _ = entry.sender.send(option_id.clone());
        let turn_id = live.current_turn_id();

        self.emit_with_tx(
            session_id,
            "permission.resolved",
            &json!({
                "request_id": request_id,
                "decision": decision,
                "option_id": option_id.unwrap_or_default(),
                "resolved_by": "user",
            }),
            &turn_id,
            Some(&live.events_tx),
        );

        Ok(json!({
            "ok": true,
            "request_id": request_id,
            "decision": decision,
        }))
    }

    /// Send `session/cancel` to the transport and signal the active turn task to cancel.
    pub async fn cancel_turn(&self, session_id: &str) -> AcpResult<Value> {
        let live = self
            .get_live(session_id)
            .ok_or_else(|| AcpError::SessionNotLive(session_id.to_string()))?;
        let acp_sid = live.current_acp_session_id();
        live.transport
            .send_notification(build_session_cancel(&acp_sid))
            .await?;

        if let Some(active) = live.turn_state.lock().await.as_mut() {
            if let Some(cancel_tx) = active.cancel_tx.take() {
                let _ = cancel_tx.send(());
            }
        }
        Ok(json!({
            "session_id": session_id,
            "cancelled": true,
        }))
    }

    /// Close a session, terminate its transport, update DB status, and emit `session.closed`.
    pub async fn close_session(&self, session_id: &str) -> AcpResult<Value> {
        let removed = self
            .live
            .write()
            .ok()
            .and_then(|mut map| map.remove(session_id));

        let events_tx = if let Some(live) = removed {
            live.closing.store(true, Ordering::SeqCst);
            if let Some(mut active) = live.turn_state.lock().await.take() {
                if let Some(cancel_tx) = active.cancel_tx.take() {
                    let _ = cancel_tx.send(());
                }
                active.handle.abort();
            }
            live.cancel_all_permissions();
            if let Err(err) = live.transport.close().await {
                warn!("error closing ACP transport for session {session_id}: {err}");
            }
            Some(live.events_tx.clone())
        } else {
            None
        };

        let _ = self
            .repo
            .update_acp_session(session_id, &json!({ "status": "closed" }));
        self.emit_with_tx(
            session_id,
            "session.closed",
            &json!({ "reason": "user_closed" }),
            "",
            events_tx.as_ref(),
        );

        Ok(json!({
            "session_id": session_id,
            "closed": true,
        }))
    }

    /// Cleanly shut down every live ACP session.
    pub async fn shutdown_all(&self) {
        for sid in self.live_session_ids() {
            if let Err(err) = self.close_session(&sid).await {
                warn!("failed shutting down ACP session {sid}: {err}");
            }
        }
    }

    /// Return persisted historical events (`seq > after_seq`) plus a live broadcast receiver
    /// when the session is currently live. Subscribes before reading SQLite to avoid gaps.
    pub async fn subscribe_events(
        &self,
        session_id: &str,
        after_seq: i64,
    ) -> AcpResult<(Vec<Value>, Option<broadcast::Receiver<Value>>)> {
        let rx = self.get_live(session_id).map(|l| l.events_tx.subscribe());
        let history =
            self.repo
                .list_acp_events(session_id, after_seq.max(0), DEFAULT_EVENT_REPLAY_LIMIT)?;
        Ok((history, rx))
    }

    async fn start_and_handshake(
        &self,
        sid: &str,
        live: &Arc<LiveSession>,
        callbacks: TransportCallbacks,
        project_id: Option<&str>,
        episode_id: Option<&str>,
    ) -> AcpResult<Value> {
        live.transport.start(callbacks).await?;
        let _ = live
            .transport
            .send_request("initialize", build_initialize(1), INIT_TIMEOUT)
            .await?;
        let cwd = clean_path_string(&self.workspace_root);
        let sess_res = live
            .transport
            .send_request(
                "session/new",
                build_session_new(2, &cwd, &self.mcp_url),
                SESSION_NEW_TIMEOUT,
            )
            .await?;

        let acp_sid = sess_res
            .get("sessionId")
            .or_else(|| sess_res.get("session_id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        live.set_acp_session_id(acp_sid.clone());

        let updated = self
            .repo
            .update_acp_session(
                sid,
                &json!({ "acp_session_id": acp_sid, "status": "ready" }),
            )?
            .unwrap_or_else(|| json!({ "id": sid, "acp_session_id": acp_sid, "status": "ready" }));

        self.emit_with_tx(
            sid,
            "session.ready",
            &json!({
                "acp_session_id": acp_sid,
                "role": "orchestrator",
                "episode_id": episode_id.unwrap_or_default(),
                "project_id": project_id.unwrap_or_default(),
                "approval_policy": live.approval_policy.as_str(),
                "mcp_servers": ["nightmare-studio"],
            }),
            "",
            Some(&live.events_tx),
        );
        Ok(updated)
    }

    fn build_callbacks(&self, sid: String, live: Arc<LiveSession>) -> TransportCallbacks {
        let notif_mgr = self.clone();
        let notif_sid = sid.clone();
        let notif_live = Arc::clone(&live);
        let on_notification = Arc::new(move |method: String, params: Value| {
            let mgr = notif_mgr.clone();
            let sid = notif_sid.clone();
            let live = Arc::clone(&notif_live);
            Box::pin(async move {
                if method == "session/update" {
                    let (ev_type, ev_payload) = normalize_session_update(&params);
                    let turn_id = live.current_turn_id();
                    mgr.emit_with_tx(&sid, &ev_type, &ev_payload, &turn_id, Some(&live.events_tx));
                }
            }) as futures::future::BoxFuture<'static, ()>
        });

        let req_mgr = self.clone();
        let req_sid = sid.clone();
        let req_live = Arc::clone(&live);
        let on_request = Arc::new(move |req_id: Value, method: String, params: Value| {
            let mgr = req_mgr.clone();
            let sid = req_sid.clone();
            let live = Arc::clone(&req_live);
            Box::pin(async move {
                mgr.handle_server_request(&sid, &live, req_id, method, params)
                    .await
            }) as futures::future::BoxFuture<'static, Value>
        });

        let exit_mgr = self.clone();
        let exit_sid = sid;
        let exit_live = live;
        let on_exit = Arc::new(move |code: Option<i32>| {
            let mgr = exit_mgr.clone();
            let sid = exit_sid.clone();
            let live = Arc::clone(&exit_live);
            Box::pin(async move {
                let removed = mgr
                    .live
                    .write()
                    .ok()
                    .and_then(|mut map| map.remove(&sid))
                    .is_some();
                if removed && !live.closing.load(Ordering::SeqCst) {
                    live.closing.store(true, Ordering::SeqCst);
                    live.cancel_all_permissions();
                    let _ = mgr
                        .repo
                        .update_acp_session(&sid, &json!({ "status": "closed" }));
                    mgr.emit_with_tx(
                        &sid,
                        "session.closed",
                        &json!({ "reason": "process_exited", "exit_code": code }),
                        "",
                        Some(&live.events_tx),
                    );
                }
            }) as futures::future::BoxFuture<'static, ()>
        });

        TransportCallbacks {
            on_notification,
            on_request,
            on_exit,
        }
    }

    async fn handle_server_request(
        &self,
        sid: &str,
        live: &Arc<LiveSession>,
        req_id: Value,
        method: String,
        params: Value,
    ) -> Value {
        if method != "session/request_permission" {
            return json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32601,
                    "message": format!("Unsupported client method: {method}"),
                },
            });
        }

        if let Some(auto_opt) =
            should_auto_approve(&params, live.approval_policy, &self.workspace_root)
        {
            let turn_id = live.current_turn_id();
            self.emit_with_tx(
                sid,
                "permission.resolved",
                &json!({
                    "request_id": json_id_to_string(&req_id),
                    "decision": "auto_approved",
                    "option_id": auto_opt,
                    "policy": live.approval_policy.as_str(),
                }),
                &turn_id,
                Some(&live.events_tx),
            );
            return build_permission_reply(&req_id, Some(&auto_opt));
        }

        let perm_id = json_id_to_string(&req_id);
        let options: Vec<Value> = params
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter(|v| v.is_object()).cloned().collect())
            .unwrap_or_default();
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = live.pending_permissions.lock() {
            map.insert(
                perm_id.clone(),
                PendingPermission {
                    sender: tx,
                    options: options.clone(),
                },
            );
        }

        let tool_call = params
            .get("toolCall")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let title = tool_call
            .get("title")
            .or_else(|| params.get("title"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Tool approval");
        let kind = tool_call
            .get("kind")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("other");
        let turn_id = live.current_turn_id();

        self.emit_with_tx(
            sid,
            "permission.requested",
            &json!({
                "request_id": perm_id,
                "title": title,
                "kind": kind,
                "options": options,
                "details": tool_call,
            }),
            &turn_id,
            Some(&live.events_tx),
        );

        let chosen = rx.await.ok().flatten();
        if let Ok(mut map) = live.pending_permissions.lock() {
            map.remove(&perm_id);
        }
        build_permission_reply(&req_id, chosen.as_deref())
    }

    fn get_live(&self, session_id: &str) -> Option<Arc<LiveSession>> {
        self.live
            .read()
            .ok()
            .and_then(|m| m.get(session_id).cloned())
    }

    fn emit_with_tx(
        &self,
        session_id: &str,
        event_type: &str,
        payload: &Value,
        turn_id: &str,
        events_tx: Option<&broadcast::Sender<Value>>,
    ) {
        let event = match self
            .repo
            .append_acp_event(session_id, event_type, payload, turn_id)
        {
            Ok(ev) => ev,
            Err(err) => {
                warn!("failed persisting ACP event '{event_type}' for session {session_id}: {err}");
                return;
            }
        };
        if let Some(tx) = events_tx {
            let _ = tx.send(event);
        }
    }
}

fn discover_agents(workspace_root: &Path) -> Vec<String> {
    let agents_dir = workspace_root.join(".agents").join("agents");
    let Ok(entries) = std::fs::read_dir(&agents_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md") {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

fn orchestrator_preamble(
    repo: &StudioRepository,
    project_id: Option<&str>,
    episode_id: Option<&str>,
    mcp_url: &str,
) -> String {
    let mut lines = vec![
        "Bạn đang chạy trong Nightmare Studio Mode B v2 với vai trò Orchestrator duy nhất."
            .to_string(),
        "Đọc `.agents/agents/orchestrator.md` và tự điều phối 7 subagent trong `.agents/agents/*.md` qua `invoke_subagent`.".to_string(),
        format!("Mọi dữ liệu studio đi qua MCP `nightmare-studio` (`{mcp_url}`)."),
    ];
    if let Some(pid) = project_id.filter(|s| !s.is_empty()) {
        if let Ok(Some(proj)) = repo.get_project(pid) {
            let name = proj.get("name").and_then(Value::as_str).unwrap_or_default();
            lines.push(format!("Project đang chọn: {name} (`project_id={pid}`)."));
        }
    }
    if let Some(eid) = episode_id.filter(|s| !s.is_empty()) {
        if let Ok(Some(ep)) = repo.get_episode(eid) {
            let title = ep.get("title").and_then(Value::as_str).unwrap_or_default();
            let mode = ep
                .get("production_mode")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let status = ep.get("status").and_then(Value::as_str).unwrap_or_default();
            lines.push(format!(
                "Episode đang chọn: {title} (`episode_id={eid}`, mode={mode}, status={status})."
            ));
        }
    }
    lines.join("\n")
}

fn json_id_to_string(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}
