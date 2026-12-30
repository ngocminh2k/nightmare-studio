//! Isolated ACP Host wrapping `agy acp --stdio` over NDJSON JSON-RPC 2.0.
//!
//! Strictly isolated from pipeline and provider crates (only depends on
//! `studio-core` and `studio-db`).

pub mod error;
pub mod manager;
pub mod process;
pub mod protocol;

pub use error::{AcpError, AcpResult};
pub use manager::{AcpHealth, AcpSessionManager, TransportFactory};
pub use process::{
    resolve_agy_binary, AcpTransport, ExitHandler, NotificationHandler, RequestHandler,
    SubprocessAcpTransport, TransportCallbacks, MAX_LINE_BYTES,
};
pub use protocol::{
    build_initialize, build_permission_reply, build_session_cancel, build_session_new,
    build_session_prompt, normalize_session_update, pick_option_id, should_auto_approve,
    ApprovalPolicy, ACP_PROTOCOL_VERSION, DEFAULT_MCP_URL,
};
