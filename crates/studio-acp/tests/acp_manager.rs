//! Integration tests for `AcpSessionManager` using a mock `AcpTransport`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use studio_acp::{AcpError, AcpSessionManager, AcpTransport, TransportCallbacks, DEFAULT_MCP_URL};
use studio_db::StudioRepository;
use tempfile::TempDir;
use tokio::sync::{broadcast, Notify};

#[derive(Default)]
struct MockTransportState {
    callbacks: Option<TransportCallbacks>,
    init_message: Option<Value>,
    session_new_message: Option<Value>,
    sent_prompts: Vec<String>,
    sent_notifications: Vec<Value>,
    manual_perm_reply: Option<Value>,
    auto_perm_reply: Option<Value>,
    closed: bool,
    fail_init: bool,
    emit_manual_perm: bool,
    hold_prompt: bool,
}

struct MockAcpTransport {
    state: Arc<Mutex<MockTransportState>>,
    prompt_gate: Arc<Notify>,
    prompt_started: Arc<Notify>,
    perm_requested: Arc<Notify>,
    closed_flag: Arc<AtomicBool>,
}

impl MockAcpTransport {
    fn new(
        fail_init: bool,
        emit_manual_perm: bool,
        hold_prompt: bool,
    ) -> (
        Self,
        Arc<Mutex<MockTransportState>>,
        Arc<Notify>,
        Arc<Notify>,
        Arc<Notify>,
        Arc<AtomicBool>,
    ) {
        let mut init_state = MockTransportState::default();
        init_state.fail_init = fail_init;
        init_state.emit_manual_perm = emit_manual_perm;
        init_state.hold_prompt = hold_prompt;
        let state = Arc::new(Mutex::new(init_state));
        let prompt_gate = Arc::new(Notify::new());
        let prompt_started = Arc::new(Notify::new());
        let perm_requested = Arc::new(Notify::new());
        let closed_flag = Arc::new(AtomicBool::new(false));
        let transport = Self {
            state: Arc::clone(&state),
            prompt_gate: Arc::clone(&prompt_gate),
            prompt_started: Arc::clone(&prompt_started),
            perm_requested: Arc::clone(&perm_requested),
            closed_flag: Arc::clone(&closed_flag),
        };
        (
            transport,
            state,
            prompt_gate,
            prompt_started,
            perm_requested,
            closed_flag,
        )
    }
}

#[async_trait]
impl AcpTransport for MockAcpTransport {
    async fn start(&self, callbacks: TransportCallbacks) -> studio_acp::AcpResult<()> {
        if let Ok(mut guard) = self.state.lock() {
            guard.callbacks = Some(callbacks);
        }
        Ok(())
    }

    async fn send_request(
        &self,
        method: &str,
        message: Value,
        _timeout: Duration,
    ) -> studio_acp::AcpResult<Value> {
        let (callbacks, fail_init, emit_manual_perm, hold_prompt) = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| AcpError::Transport("mock lock poisoned".into()))?;
            if method == "initialize" {
                guard.init_message = Some(message.clone());
            } else if method == "session/new" {
                guard.session_new_message = Some(message.clone());
            }
            (
                guard.callbacks.clone(),
                guard.fail_init,
                guard.emit_manual_perm,
                guard.hold_prompt,
            )
        };

        if method == "initialize" {
            if fail_init {
                return Err(AcpError::Transport("mock init failure".into()));
            }
            return Ok(json!({ "protocolVersion": 1, "agentCapabilities": {} }));
        }
        if method == "session/new" {
            return Ok(json!({ "sessionId": "acp_mock_sess_01" }));
        }
        if method == "session/prompt" {
            let text = message["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if let Ok(mut guard) = self.state.lock() {
                guard.sent_prompts.push(text);
            }
            self.prompt_started.notify_waiters();

            if hold_prompt {
                self.prompt_gate.notified().await;
                return Ok(json!({ "stopReason": "end_turn" }));
            }

            let cb = callbacks.ok_or_else(|| AcpError::Transport("callbacks missing".into()))?;

            (cb.on_notification)(
                "session/update".into(),
                json!({"update": {"sessionUpdate": "agent_thought_chunk", "content": {"text": "Dispatching narrator..."}}}),
            )
            .await;

            (cb.on_notification)(
                "session/update".into(),
                json!({
                    "update": {
                        "sessionUpdate": "plan",
                        "entries": [{"content": "Draft script", "status": "in_progress"}]
                    }
                }),
            )
            .await;

            (cb.on_notification)(
                "session/update".into(),
                json!({
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc_sub_1",
                        "title": "invoke_subagent",
                        "status": "running",
                        "rawInput": {"TypeName": "narrator", "Role": "Narrator"}
                    }
                }),
            )
            .await;

            (cb.on_notification)(
                "session/update".into(),
                json!({
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc_mcp_1",
                        "title": "mcp_nightmare-studio_save_script",
                        "kind": "other",
                        "status": "pending",
                        "rawInput": {"episode_id": "ep_1"}
                    }
                }),
            )
            .await;

            let auto_reply = (cb.on_request)(
                json!(101),
                "session/request_permission".into(),
                json!({
                    "toolCall": {"title": "mcp_nightmare-studio_save_script", "kind": "other"},
                    "options": [
                        {"optionId": "auto_opt", "kind": "allow_once"},
                        {"optionId": "deny_opt", "kind": "reject_once"}
                    ]
                }),
            )
            .await;
            if let Ok(mut guard) = self.state.lock() {
                guard.auto_perm_reply = Some(auto_reply);
            }

            (cb.on_notification)(
                "session/update".into(),
                json!({
                    "update": {
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": "tc_mcp_1",
                        "status": "completed",
                        "rawOutput": "script saved"
                    }
                }),
            )
            .await;

            if emit_manual_perm {
                self.perm_requested.notify_waiters();
                let manual_reply = (cb.on_request)(
                    json!(202),
                    "session/request_permission".into(),
                    json!({
                        "toolCall": {
                            "title": "run_command",
                            "kind": "execute",
                            "rawInput": {"command": "echo hi"}
                        },
                        "options": [
                            {"optionId": "manual_allow", "kind": "allow_once"},
                            {"optionId": "manual_deny", "kind": "reject_once"}
                        ]
                    }),
                )
                .await;
                if let Ok(mut guard) = self.state.lock() {
                    guard.manual_perm_reply = Some(manual_reply);
                }
            }

            (cb.on_notification)(
                "session/update".into(),
                json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "Episode 1 complete!"}}}),
            )
            .await;

            return Ok(json!({ "stopReason": "end_turn" }));
        }
        Ok(json!({}))
    }

    async fn send_notification(&self, message: Value) -> studio_acp::AcpResult<()> {
        if let Ok(mut guard) = self.state.lock() {
            guard.sent_notifications.push(message);
        }
        Ok(())
    }

    async fn close(&self) -> studio_acp::AcpResult<()> {
        self.closed_flag.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.state.lock() {
            guard.closed = true;
        }
        Ok(())
    }
}

fn setup_workspace() -> (TempDir, StudioRepository, String, String) {
    let tmp = TempDir::new().expect("tempdir");
    let agents_dir = tmp.path().join(".agents").join("agents");
    std::fs::create_dir_all(&agents_dir).expect("agents dir");
    std::fs::write(agents_dir.join("orchestrator.md"), "# orchestrator").expect("write");
    std::fs::write(agents_dir.join("artist.md"), "# artist").expect("write");
    std::fs::write(agents_dir.join("notes.txt"), "ignored").expect("write");

    let db_path = tmp.path().join("studio.db");
    let repo = StudioRepository::open(&db_path).expect("open db");
    let project = repo
        .create_project("Night Shift", "Horror anthology", "")
        .expect("create project");
    let project_id = project["id"].as_str().unwrap_or_default().to_string();
    let episode = repo
        .create_episode(&project_id, "The Attic Ledger", "", "", "code")
        .expect("create episode");
    let episode_id = episode["id"].as_str().unwrap_or_default().to_string();
    (tmp, repo, project_id, episode_id)
}

async fn wait_for_event(repo: &StudioRepository, sid: &str, event_type: &str) -> Option<Value> {
    for _ in 0..100 {
        if let Ok(events) = repo.list_acp_events(sid, 0, 500) {
            if let Some(ev) = events.into_iter().find(|e| e["type"] == event_type) {
                return Some(ev);
            }
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    None
}

async fn recv_matching(rx: &mut broadcast::Receiver<Value>, expected_type: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let ev = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("timed out waiting for broadcast event")
            .expect("broadcast channel closed");
        if ev["type"] == expected_type {
            return ev;
        }
    }
}

#[tokio::test]
async fn health_discovers_agents_and_tracks_live_sessions() {
    let (tmp, repo, project_id, episode_id) = setup_workspace();
    let (mock, _, _, _, _, _) = MockAcpTransport::new(false, false, false);
    let mock_arc = Arc::new(mock);
    let mgr = AcpSessionManager::new(repo, tmp.path(), DEFAULT_MCP_URL).with_transport_factory(
        Arc::new(move || Arc::clone(&mock_arc) as Arc<dyn AcpTransport>),
    );

    let h0 = mgr.health();
    assert_eq!(h0.agents_discovered, vec!["artist", "orchestrator"]);
    assert_eq!(h0.mcp_url, DEFAULT_MCP_URL);
    assert_eq!(h0.active_sessions, 0);
    assert!(h0.live_session_ids.is_empty());

    let session = mgr
        .create_session(
            Some(&project_id),
            Some(&episode_id),
            "",
            "",
            "trusted_studio",
        )
        .await
        .expect("create session");
    let sid = session["id"].as_str().unwrap_or_default().to_string();

    let h1 = mgr.health();
    assert_eq!(h1.active_sessions, 1);
    assert_eq!(h1.live_session_ids, vec![sid.clone()]);

    mgr.shutdown_all().await;
    let h2 = mgr.health();
    assert_eq!(h2.active_sessions, 0);
    assert!(h2.live_session_ids.is_empty());
}

#[tokio::test]
async fn full_session_lifecycle_streaming_manual_permission_replay_and_close() {
    let (tmp, repo, project_id, episode_id) = setup_workspace();
    let (mock, state, _, _, _, closed_flag) = MockAcpTransport::new(false, true, false);
    let mock_arc: Arc<dyn AcpTransport> = Arc::new(mock);
    let mgr = AcpSessionManager::new(repo.clone(), tmp.path(), "http://127.0.0.1:8299/mcp")
        .with_transport_factory(Arc::new(move || Arc::clone(&mock_arc)));

    let created = mgr
        .create_session(
            Some(&project_id),
            Some(&episode_id),
            "Orchestrator Ep 1",
            "",
            "trusted_studio",
        )
        .await
        .expect("create session");
    let sid = created["id"].as_str().unwrap_or_default().to_string();
    assert_eq!(created["acp_session_id"], "acp_mock_sess_01");
    assert_eq!(created["status"], "ready");

    // Verify initialize and session/new attach nightmare-studio MCP.
    {
        let guard = state.lock().expect("lock");
        let sess_new = guard.session_new_message.clone().expect("session/new sent");
        assert_eq!(
            sess_new["params"]["mcpServers"][0]["name"],
            "nightmare-studio"
        );
        assert_eq!(
            sess_new["params"]["mcpServers"][0]["url"],
            "http://127.0.0.1:8299/mcp"
        );
    }

    // Subscribe before prompt to test live fanout.
    let (hist_before, rx_opt) = mgr.subscribe_events(&sid, 0).await.expect("subscribe");
    assert_eq!(hist_before.len(), 1);
    assert_eq!(hist_before[0]["type"], "session.ready");
    let ready_seq = hist_before[0]["seq"].as_i64().unwrap_or(0);
    let mut rx = rx_opt.expect("live broadcast receiver");

    // Start prompt with Orchestrator context preamble.
    let turn_res = mgr
        .send_prompt(&sid, "Tạo 1 tập Mode B mới", true)
        .await
        .expect("send_prompt");
    assert_eq!(turn_res["status"], "running");

    // Wait for manual permission request and verify it blocks until resolved.
    let perm_ev = wait_for_event(&repo, &sid, "permission.requested")
        .await
        .expect("permission.requested emitted");
    assert_eq!(perm_ev["payload"]["request_id"], "202");
    assert_eq!(perm_ev["payload"]["title"], "run_command");

    let reply_res = mgr
        .respond_permission(&sid, "202", "allow_once")
        .expect("respond_permission");
    assert_eq!(reply_res["ok"], true);

    // Wait for turn completion on live broadcast channel.
    let completed = recv_matching(&mut rx, "turn.completed").await;
    assert_eq!(completed["payload"]["stop_reason"], "end_turn");

    // Verify preamble + both auto & manual permission replies.
    {
        let guard = state.lock().expect("lock");
        let sent = guard.sent_prompts.first().expect("prompt sent");
        assert!(sent.contains("Night Shift"));
        assert!(sent.contains(&project_id));
        assert!(sent.contains("The Attic Ledger"));
        assert!(sent.contains(&episode_id));
        assert!(sent.contains("http://127.0.0.1:8299/mcp"));
        assert!(sent.contains("Tạo 1 tập Mode B mới"));

        let auto_reply = guard.auto_perm_reply.clone().expect("auto reply");
        assert_eq!(auto_reply["result"]["outcome"]["optionId"], "auto_opt");
        let manual_reply = guard.manual_perm_reply.clone().expect("manual reply");
        assert_eq!(
            manual_reply["result"]["outcome"]["optionId"],
            "manual_allow"
        );
    }

    // Historical replay after session.ready seq returns all turn events.
    let (replay, _) = mgr.subscribe_events(&sid, ready_seq).await.expect("replay");
    let types: Vec<&str> = replay.iter().filter_map(|e| e["type"].as_str()).collect();
    for expected in [
        "turn.started",
        "thought.delta",
        "plan.updated",
        "subagent.update",
        "tool.call",
        "permission.resolved",
        "tool.update",
        "permission.requested",
        "message.delta",
        "turn.completed",
    ] {
        assert!(
            types.contains(&expected),
            "missing event {expected} in {types:?}"
        );
    }

    // Close session propagates session.closed to live subscriber and marks DB closed.
    let close_res = mgr.close_session(&sid).await.expect("close_session");
    assert_eq!(close_res["closed"], true);
    let closed_ev = recv_matching(&mut rx, "session.closed").await;
    assert_eq!(closed_ev["payload"]["reason"], "user_closed");
    assert!(closed_flag.load(Ordering::SeqCst));
    assert!(!mgr.is_live(&sid));

    let row = repo
        .get_acp_session(&sid)
        .expect("get session")
        .expect("row exists");
    assert_eq!(row["status"], "closed");

    // Closed session replay still returns history with no live receiver.
    let (post_hist, post_rx) = mgr.subscribe_events(&sid, 0).await.expect("post replay");
    assert!(post_rx.is_none());
    assert!(post_hist.iter().any(|e| e["type"] == "session.closed"));
}

#[tokio::test]
async fn cancel_turn_and_duplicate_turn_guard() {
    let (tmp, repo, project_id, episode_id) = setup_workspace();
    let (mock, state, _prompt_gate, prompt_started, _, _) =
        MockAcpTransport::new(false, false, true);
    let mock_arc: Arc<dyn AcpTransport> = Arc::new(mock);
    let mgr = AcpSessionManager::new(repo.clone(), tmp.path(), DEFAULT_MCP_URL)
        .with_transport_factory(Arc::new(move || Arc::clone(&mock_arc)));

    let created = mgr
        .create_session(
            Some(&project_id),
            Some(&episode_id),
            "Cancel Test",
            "",
            "strict",
        )
        .await
        .expect("create");
    let sid = created["id"].as_str().unwrap_or_default().to_string();
    let (_, rx_opt) = mgr.subscribe_events(&sid, 0).await.expect("subscribe");
    let mut rx = rx_opt.expect("rx");

    mgr.send_prompt(&sid, "Long task", false)
        .await
        .expect("start turn");
    prompt_started.notified().await;

    // Concurrent turn must be rejected.
    let dup = mgr.send_prompt(&sid, "Another task", false).await;
    assert!(matches!(dup, Err(AcpError::TurnAlreadyRunning(_))));

    let cancel_res = mgr.cancel_turn(&sid).await.expect("cancel_turn");
    assert_eq!(cancel_res["cancelled"], true);

    let completed = recv_matching(&mut rx, "turn.completed").await;
    assert_eq!(completed["payload"]["stop_reason"], "cancelled");

    {
        let guard = state.lock().expect("lock");
        assert!(guard
            .sent_notifications
            .iter()
            .any(|n| n["method"] == "session/cancel"
                && n["params"]["sessionId"] == "acp_mock_sess_01"));
    }

    // After cancel finishes, session is ready for a new turn or clean shutdown.
    let row = repo.get_acp_session(&sid).expect("db").expect("row");
    assert_eq!(row["status"], "ready");
    mgr.shutdown_all().await;
}

#[tokio::test]
async fn init_failure_marks_session_error_and_closes_transport() {
    let (tmp, repo, project_id, episode_id) = setup_workspace();
    let (mock, _, _, _, _, closed_flag) = MockAcpTransport::new(true, false, false);
    let mock_arc: Arc<dyn AcpTransport> = Arc::new(mock);
    let mgr = AcpSessionManager::new(repo.clone(), tmp.path(), DEFAULT_MCP_URL)
        .with_transport_factory(Arc::new(move || Arc::clone(&mock_arc)));

    let err = mgr
        .create_session(
            Some(&project_id),
            Some(&episode_id),
            "Fail",
            "",
            "trusted_studio",
        )
        .await;
    assert!(err.is_err());
    assert!(closed_flag.load(Ordering::SeqCst));
    assert!(mgr.live_session_ids().is_empty());

    let sessions = repo
        .list_acp_sessions(Some(&episode_id), Some("error"), 10)
        .expect("list");
    assert_eq!(sessions.len(), 1);
    let sid = sessions[0]["id"].as_str().unwrap_or_default();
    let events = repo.list_acp_events(sid, 0, 50).expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "session.error");
    assert_eq!(events[0]["payload"]["code"], "INIT_FAILED");
}

#[tokio::test]
async fn shutdown_all_closes_multiple_sessions_and_exit_callback_marks_closed() {
    let (tmp, repo, project_id, episode_id) = setup_workspace();
    let closed_flags: Arc<Mutex<Vec<Arc<AtomicBool>>>> = Arc::new(Mutex::new(Vec::new()));
    let states: Arc<Mutex<Vec<Arc<Mutex<MockTransportState>>>>> = Arc::new(Mutex::new(Vec::new()));
    let flags_clone = Arc::clone(&closed_flags);
    let states_clone = Arc::clone(&states);

    let mgr = AcpSessionManager::new(repo.clone(), tmp.path(), DEFAULT_MCP_URL)
        .with_transport_factory(Arc::new(move || {
            let (mock, st, _, _, _, closed) = MockAcpTransport::new(false, false, false);
            if let Ok(mut g) = flags_clone.lock() {
                g.push(closed);
            }
            if let Ok(mut g) = states_clone.lock() {
                g.push(st);
            }
            Arc::new(mock)
        }));

    let s1 = mgr
        .create_session(
            Some(&project_id),
            Some(&episode_id),
            "S1",
            "",
            "trusted_studio",
        )
        .await
        .expect("s1");
    let s2 = mgr
        .create_session(Some(&project_id), Some(&episode_id), "S2", "", "full_auto")
        .await
        .expect("s2");
    let sid1 = s1["id"].as_str().unwrap_or_default().to_string();
    let sid2 = s2["id"].as_str().unwrap_or_default().to_string();

    // Simulate unexpected exit on session 1.
    let cb1 = states
        .lock()
        .expect("lock")
        .first()
        .and_then(|st| st.lock().ok().and_then(|g| g.callbacks.clone()))
        .expect("callbacks");
    (cb1.on_exit)(Some(137)).await;
    assert!(!mgr.is_live(&sid1));
    let ev1 = wait_for_event(&repo, &sid1, "session.closed")
        .await
        .expect("process_exited event");
    assert_eq!(ev1["payload"]["reason"], "process_exited");
    assert_eq!(ev1["payload"]["exit_code"], 137);

    // shutdown_all cleanly closes session 2.
    assert!(mgr.is_live(&sid2));
    mgr.shutdown_all().await;
    assert!(mgr.live_session_ids().is_empty());
    let flag2 = closed_flags.lock().expect("lock")[1].load(Ordering::SeqCst);
    assert!(flag2);
}

#[tokio::test]
async fn validation_and_error_variants() {
    let (tmp, repo, _, _) = setup_workspace();
    let mgr = AcpSessionManager::new(repo, tmp.path(), DEFAULT_MCP_URL);

    let missing_prompt = mgr.send_prompt("acp_missing", "hi", false).await;
    assert!(matches!(missing_prompt, Err(AcpError::SessionNotLive(_))));

    let missing_cancel = mgr.cancel_turn("acp_missing").await;
    assert!(matches!(missing_cancel, Err(AcpError::SessionNotLive(_))));

    let bad_perm = mgr.respond_permission("acp_missing", "1", "maybe");
    assert!(matches!(bad_perm, Err(AcpError::InvalidInput(_))));

    let missing_perm = mgr.respond_permission("acp_missing", "1", "deny");
    assert!(matches!(missing_perm, Err(AcpError::SessionNotLive(_))));

    let bad_policy = mgr.create_session(None, None, "X", "", "invalid").await;
    assert!(matches!(bad_policy, Err(AcpError::InvalidInput(_))));
}

#[tokio::test]
async fn live_validation_unsupported_method_and_deny_permission() {
    let (tmp, repo, project_id, episode_id) = setup_workspace();
    let (mock, state, _, _, _, _) = MockAcpTransport::new(false, true, false);
    let state_ref = Arc::clone(&state);
    let mock_arc: Arc<dyn AcpTransport> = Arc::new(mock);
    let mgr = AcpSessionManager::new(repo.clone(), tmp.path(), DEFAULT_MCP_URL)
        .with_transport_factory(Arc::new(move || Arc::clone(&mock_arc)));

    let created = mgr
        .create_session(
            Some(&project_id),
            Some(&episode_id),
            "Strict Deny",
            "",
            "strict",
        )
        .await
        .expect("create");
    let sid = created["id"].as_str().unwrap_or_default().to_string();

    // Empty prompt text is rejected.
    let empty = mgr.send_prompt(&sid, "   ", false).await;
    assert!(matches!(empty, Err(AcpError::InvalidInput(_))));

    // Unknown pending permission id returns PermissionNotFound.
    let unknown_perm = mgr.respond_permission(&sid, "999", "deny");
    assert!(matches!(unknown_perm, Err(AcpError::PermissionNotFound(_))));

    // Unsupported server-initiated RPC method returns -32601 error object.
    let cb = state_ref
        .lock()
        .expect("lock")
        .callbacks
        .clone()
        .expect("callbacks");
    let unsupported = (cb.on_request)(json!(77), "unknown/method".into(), json!({})).await;
    assert_eq!(unsupported["error"]["code"], -32601);

    // Under strict policy, even MCP tool permission requires manual resolution; deny works cleanly.
    let (_, rx_opt) = mgr.subscribe_events(&sid, 0).await.expect("subscribe");
    let mut rx = rx_opt.expect("rx");
    mgr.send_prompt(&sid, "Run strict", false)
        .await
        .expect("start prompt");

    let first_perm = recv_matching(&mut rx, "permission.requested").await;
    assert_eq!(first_perm["payload"]["request_id"], "101");
    mgr.respond_permission(&sid, "101", "deny")
        .expect("deny first perm");

    let second_perm = recv_matching(&mut rx, "permission.requested").await;
    assert_eq!(second_perm["payload"]["request_id"], "202");
    mgr.respond_permission(&sid, "202", "deny")
        .expect("deny second perm");

    let _ = recv_matching(&mut rx, "turn.completed").await;
    let guard = state_ref.lock().expect("lock");
    assert_eq!(
        guard
            .auto_perm_reply
            .as_ref()
            .and_then(|v| v["result"]["outcome"]["optionId"].as_str()),
        Some("deny_opt")
    );
    assert_eq!(
        guard
            .manual_perm_reply
            .as_ref()
            .and_then(|v| v["result"]["outcome"]["optionId"].as_str()),
        Some("manual_deny")
    );
    drop(guard);

    mgr.shutdown_all().await;
}

#[tokio::test]
async fn subprocess_transport_reports_missing_binary() {
    let tmp = TempDir::new().expect("tempdir");
    let transport = studio_acp::SubprocessAcpTransport::new(tmp.path().to_path_buf())
        .with_binary(tmp.path().join("nonexistent-agy-binary-xyz"));
    let callbacks = TransportCallbacks {
        on_notification: Arc::new(|_, _| Box::pin(async {})),
        on_request: Arc::new(|id, _, _| Box::pin(async move { json!({"id": id}) })),
        on_exit: Arc::new(|_| Box::pin(async {})),
    };
    let err = transport.start(callbacks).await;
    assert!(matches!(err, Err(AcpError::Transport(_))));
}
