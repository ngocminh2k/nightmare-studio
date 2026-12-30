//! Async stdio JSON-RPC 2.0 subprocess transport for unmodified `agy acp`.
//!
//! Mirrors `app/acp/process.py` with bounded NDJSON line reading (4 MB),
//! concurrent server-request dispatch, and clean shutdown/kill semantics.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::error::{AcpError, AcpResult};
use crate::protocol::clean_path_string;

/// Maximum NDJSON line length accepted from `agy acp` stdout/stderr (4 MB).
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Async callback invoked for JSON-RPC notifications (`method`, `params`).
pub type NotificationHandler = Arc<dyn Fn(String, Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// Async callback invoked for server-initiated JSON-RPC requests (`id`, `method`, `params`).
pub type RequestHandler =
    Arc<dyn Fn(Value, String, Value) -> BoxFuture<'static, Value> + Send + Sync>;

/// Async callback invoked when the underlying transport exits unexpectedly.
pub type ExitHandler = Arc<dyn Fn(Option<i32>) -> BoxFuture<'static, ()> + Send + Sync>;

/// Event callbacks registered with an [`AcpTransport`] on [`AcpTransport::start`].
#[derive(Clone)]
pub struct TransportCallbacks {
    pub on_notification: NotificationHandler,
    pub on_request: RequestHandler,
    pub on_exit: ExitHandler,
}

/// Minimal transport interface shared by live `agy acp` subprocesses and test fakes.
#[async_trait]
pub trait AcpTransport: Send + Sync {
    async fn start(&self, callbacks: TransportCallbacks) -> AcpResult<()>;

    async fn send_request(
        &self,
        method: &str,
        message: Value,
        timeout: Duration,
    ) -> AcpResult<Value>;

    async fn send_notification(&self, message: Value) -> AcpResult<()>;

    async fn close(&self) -> AcpResult<()>;
}

/// Locate the installed unmodified `agy` CLI binary on `PATH`.
pub fn resolve_agy_binary() -> Option<PathBuf> {
    which::which("agy")
        .ok()
        .or_else(|| which::which("agy.exe").ok())
}

/// Drives unmodified `agy acp --stdio` via NDJSON JSON-RPC over stdin/stdout.
pub struct SubprocessAcpTransport {
    workspace_root: PathBuf,
    agy_binary: Option<PathBuf>,
    extra_args: Vec<String>,
    state: Arc<TransportState>,
}

struct TransportState {
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    pending: Mutex<HashMap<String, oneshot::Sender<AcpResult<Value>>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    closed: AtomicBool,
}

impl SubprocessAcpTransport {
    /// Create a transport targeting `workspace_root` using `agy` resolved from `PATH`.
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            agy_binary: None,
            extra_args: Vec::new(),
            state: Arc::new(TransportState {
                stdin: Mutex::new(None),
                child: Mutex::new(None),
                pending: Mutex::new(HashMap::new()),
                tasks: Mutex::new(Vec::new()),
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// Override the `agy` executable path.
    pub fn with_binary(mut self, binary: PathBuf) -> Self {
        self.agy_binary = Some(binary);
        self
    }

    /// Append extra CLI arguments after `--add-dir <workspace_root>`.
    pub fn with_extra_args(mut self, extra_args: Vec<String>) -> Self {
        self.extra_args = extra_args;
        self
    }
}

#[async_trait]
impl AcpTransport for SubprocessAcpTransport {
    async fn start(&self, callbacks: TransportCallbacks) -> AcpResult<()> {
        let binary = self
            .agy_binary
            .clone()
            .or_else(resolve_agy_binary)
            .unwrap_or_else(|| PathBuf::from("agy"));
        let workspace_arg = clean_path_string(&self.workspace_root);

        let mut cmd = Command::new(&binary);
        cmd.arg("acp")
            .arg("--stdio")
            .arg("--add-dir")
            .arg(&workspace_arg)
            .args(&self.extra_args)
            .current_dir(&self.workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            AcpError::Transport(format!("failed to spawn '{}': {e}", binary.display()))
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::Transport("missing piped stdin on agy acp".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Transport("missing piped stdout on agy acp".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AcpError::Transport("missing piped stderr on agy acp".to_string()))?;

        *self.state.stdin.lock().await = Some(stdin);
        *self.state.child.lock().await = Some(child);

        let reader_state = Arc::clone(&self.state);
        let reader_task = tokio::spawn(async move {
            read_stdout_loop(reader_state, stdout, callbacks).await;
        });
        let stderr_task = tokio::spawn(async move {
            drain_stderr_loop(stderr).await;
        });

        let mut tasks = self.state.tasks.lock().await;
        tasks.push(reader_task);
        tasks.push(stderr_task);
        Ok(())
    }

    async fn send_request(
        &self,
        method: &str,
        message: Value,
        timeout: Duration,
    ) -> AcpResult<Value> {
        let req_id = message.get("id").filter(|v| !v.is_null()).ok_or_else(|| {
            AcpError::InvalidInput(format!(
                "JSON-RPC request for {method} must include an 'id'"
            ))
        })?;
        let key = id_key(req_id);
        let (tx, rx) = oneshot::channel();
        self.state.pending.lock().await.insert(key.clone(), tx);

        if let Err(err) = write_json_line(&self.state, &message).await {
            self.state.pending.lock().await.remove(&key);
            return Err(err);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                self.state.pending.lock().await.remove(&key);
                Err(AcpError::ProcessExited(None))
            }
            Err(_) => {
                self.state.pending.lock().await.remove(&key);
                Err(AcpError::Timeout {
                    method: method.to_string(),
                    timeout,
                })
            }
        }
    }

    async fn send_notification(&self, message: Value) -> AcpResult<()> {
        write_json_line(&self.state, &message).await
    }

    async fn close(&self) -> AcpResult<()> {
        self.state.closed.store(true, Ordering::SeqCst);
        {
            // Drop stdin to signal EOF to the child process.
            let _ = self.state.stdin.lock().await.take();
        }
        if let Some(mut child) = self.state.child.lock().await.take() {
            match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
                Ok(_) => {}
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                }
            }
        }
        fail_all_pending(&self.state, None).await;
        let tasks: Vec<JoinHandle<()>> = self.state.tasks.lock().await.drain(..).collect();
        for task in tasks {
            if !task.is_finished() {
                task.abort();
            }
        }
        Ok(())
    }
}

fn id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

async fn write_json_line(state: &TransportState, message: &Value) -> AcpResult<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    let mut guard = state.stdin.lock().await;
    let stdin = guard
        .as_mut()
        .ok_or_else(|| AcpError::Transport("ACP subprocess is not running".to_string()))?;
    stdin.write_all(&line).await?;
    stdin.flush().await?;
    Ok(())
}

async fn fail_all_pending(state: &TransportState, exit_code: Option<i32>) {
    let pending: Vec<_> = state.pending.lock().await.drain().collect();
    for (_, tx) in pending {
        let _ = tx.send(Err(AcpError::ProcessExited(exit_code)));
    }
}

async fn read_stdout_loop<R: AsyncRead + Unpin>(
    state: Arc<TransportState>,
    stdout: R,
    callbacks: TransportCallbacks,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        match read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Some(bytes)) => {
                let text = String::from_utf8_lossy(&bytes);
                let line = text.trim();
                if line.is_empty() || !line.starts_with('{') {
                    continue;
                }
                let msg: Value = match serde_json::from_str(line) {
                    Ok(v) => v,
                    Err(_) => {
                        let preview: String = line.chars().take(120).collect();
                        debug!("Ignoring non-JSON line from agy acp: {preview}");
                        continue;
                    }
                };
                handle_incoming(&state, msg, &callbacks).await;
            }
            Ok(None) => break,
            Err(err) => {
                debug!("stdout read warning from agy acp: {err}");
                break;
            }
        }
    }

    let exit_code = match state.child.lock().await.as_mut() {
        Some(child) => child.wait().await.ok().and_then(|s| s.code()),
        None => None,
    };
    fail_all_pending(&state, exit_code).await;
    if !state.closed.load(Ordering::SeqCst) {
        (callbacks.on_exit)(exit_code).await;
    }
}

async fn drain_stderr_loop<R: AsyncRead + Unpin>(stderr: R) {
    let mut reader = BufReader::new(stderr);
    while let Ok(Some(bytes)) = read_bounded_line(&mut reader, MAX_LINE_BYTES).await {
        let line = String::from_utf8_lossy(&bytes);
        let trimmed = line.trim_end();
        if !trimmed.is_empty() {
            debug!("agy acp stderr: {trimmed}");
        }
    }
}

async fn handle_incoming(state: &Arc<TransportState>, msg: Value, callbacks: &TransportCallbacks) {
    let Some(obj) = msg.as_object() else {
        return;
    };
    let has_method = obj.contains_key("method");
    let id_opt = obj.get("id").filter(|v| !v.is_null()).cloned();

    if let Some(id) = id_opt.as_ref().filter(|_| !has_method) {
        let key = id_key(id);
        if let Some(tx) = state.pending.lock().await.remove(&key) {
            let outcome = if let Some(err) = obj.get("error").and_then(Value::as_object) {
                let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32603);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown ACP error")
                    .to_string();
                Err(AcpError::Rpc { code, message })
            } else {
                Ok(obj.get("result").cloned().unwrap_or_else(|| json!({})))
            };
            let _ = tx.send(outcome);
        }
        return;
    }

    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    if let Some(id) = id_opt {
        // Dispatch server-initiated requests concurrently so manual permission waits
        // never deadlock the stdout reader loop.
        let req_state = Arc::clone(state);
        let on_request = Arc::clone(&callbacks.on_request);
        tokio::spawn(async move {
            let reply = on_request(id, method, params).await;
            if let Err(err) = write_json_line(&req_state, &reply).await {
                debug!("failed to write ACP request reply: {err}");
            }
        });
        return;
    }

    if has_method {
        (callbacks.on_notification)(method, params).await;
    }
}

/// Read a single newline-delimited line up to `max_bytes`, discarding oversized tails safely.
async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max_bytes: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() && !oversized {
                return Ok(None);
            }
            return Ok(Some(if oversized { Vec::new() } else { buf }));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !oversized {
                if buf.len().saturating_add(pos + 1) <= max_bytes {
                    buf.extend_from_slice(&available[..=pos]);
                } else {
                    oversized = true;
                    buf.clear();
                    debug!("Dropping oversized NDJSON line exceeding {max_bytes} bytes");
                }
            }
            reader.consume(pos + 1);
            return Ok(Some(if oversized { Vec::new() } else { buf }));
        }
        let len = available.len();
        if !oversized {
            if buf.len().saturating_add(len) <= max_bytes {
                buf.extend_from_slice(available);
            } else {
                oversized = true;
                buf.clear();
                debug!("Dropping oversized NDJSON line exceeding {max_bytes} bytes");
            }
        }
        reader.consume(len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn read_bounded_line_accepts_large_lines_within_limit() {
        let payload = format!("{{\"text\":\"{}\"}}\nnext\n", "a".repeat(256 * 1024));
        let mut reader = BufReader::new(Cursor::new(payload.into_bytes()));

        let first = read_bounded_line(&mut reader, MAX_LINE_BYTES)
            .await
            .expect("first read");
        assert!(first.is_some());
        let first_str = String::from_utf8(first.unwrap_or_default()).expect("utf8");
        assert!(first_str.starts_with("{\"text\":\""));
        assert!(first_str.ends_with('\n'));

        let second = read_bounded_line(&mut reader, MAX_LINE_BYTES)
            .await
            .expect("second read");
        assert_eq!(second.as_deref(), Some(&b"next\n"[..]));

        let eof = read_bounded_line(&mut reader, MAX_LINE_BYTES)
            .await
            .expect("eof read");
        assert!(eof.is_none());
    }

    #[tokio::test]
    async fn read_bounded_line_skips_oversized_line_and_recovers() {
        let data = b"1234567890abcdef\nok\n";
        let mut reader = BufReader::new(Cursor::new(&data[..]));

        let dropped = read_bounded_line(&mut reader, 8).await.expect("dropped");
        assert_eq!(dropped.as_deref(), Some(&b""[..]));

        let next = read_bounded_line(&mut reader, 8).await.expect("next");
        assert_eq!(next.as_deref(), Some(&b"ok\n"[..]));
    }

    #[tokio::test]
    async fn handle_incoming_correlates_response_and_rpc_error() {
        let state = Arc::new(TransportState {
            stdin: Mutex::new(None),
            child: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        });
        let callbacks = TransportCallbacks {
            on_notification: Arc::new(|_, _| Box::pin(async {})),
            on_request: Arc::new(|id, _, _| Box::pin(async move { json!({"id": id}) })),
            on_exit: Arc::new(|_| Box::pin(async {})),
        };

        let (tx_ok, rx_ok) = oneshot::channel();
        let (tx_err, rx_err) = oneshot::channel();
        state.pending.lock().await.insert(id_key(&json!(1)), tx_ok);
        state.pending.lock().await.insert(id_key(&json!(2)), tx_err);

        handle_incoming(
            &state,
            json!({"jsonrpc": "2.0", "id": 1, "result": {"sessionId": "abc"}}),
            &callbacks,
        )
        .await;
        handle_incoming(
            &state,
            json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -32601, "message": "nope"}}),
            &callbacks,
        )
        .await;

        let ok_res = rx_ok.await.expect("ok recv").expect("ok val");
        assert_eq!(ok_res["sessionId"], "abc");

        let err_res = rx_err.await.expect("err recv");
        assert!(
            matches!(err_res, Err(AcpError::Rpc { code: -32601, message }) if message == "nope")
        );
    }
}
