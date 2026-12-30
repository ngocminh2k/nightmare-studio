//! NDJSON stdio JSON-RPC 2.0 MCP server loop (`app/mcp_stdio.py`).

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::error::McpResult;
use crate::registry::{handle_mcp_jsonrpc, McpContext};

/// Process NDJSON MCP JSON-RPC requests from `reader` and emit replies to `writer` until EOF.
///
/// Shares the exact same [`handle_mcp_jsonrpc`] dispatcher as the HTTP `/mcp` server.
pub async fn run_stdio_rw<R, W>(ctx: McpContext, reader: R, mut writer: W) -> McpResult<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = reader.lines();
    let mut session_id: Option<String> = None;

    while let Some(raw_line) = lines.next_line().await? {
        let text = raw_line.trim();
        if text.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(text) {
            Ok(val) => val,
            Err(exc) => {
                let err_reply = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32700, "message": format!("Parse error: {exc}")},
                });
                let encoded = serde_json::to_string(&err_reply)?;
                writer.write_all(encoded.as_bytes()).await?;
                writer.write_all(b"\n").await?;
                writer.flush().await?;
                continue;
            }
        };

        let (reply, sid) = handle_mcp_jsonrpc(&ctx, &message, session_id.as_deref()).await;
        if sid.is_some() {
            session_id = sid;
        }
        if let Some(resp) = reply {
            let encoded = serde_json::to_string(&resp)?;
            writer.write_all(encoded.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }
    }
    Ok(())
}

/// Run the Nightmare Studio MCP server over process stdin/stdout (NDJSON JSON-RPC 2.0).
pub async fn run_mcp_stdio(ctx: McpContext) -> McpResult<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_stdio_rw(ctx, stdin, stdout).await
}
