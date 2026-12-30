//! MCP Streamable HTTP (:8200 /mcp + legacy REST) and stdio server exposing all 49 tools.

pub mod agent_tools;
pub mod error;
pub mod http;
pub mod legacy_tools;
pub mod mode_b_tools;
pub mod registry;
pub mod runtime_tools;
pub mod stdio;

pub use error::{McpError, McpResult};
pub use http::{build_mcp_router, serve_mcp_http, MCP_SESSION_HEADER};
pub use registry::{
    all_tool_names, all_tools, dispatch_tool, handle_mcp_jsonrpc, McpContext, ToolDescriptor,
    MCP_PROTOCOL_VERSION, TOOL_COUNT,
};
pub use stdio::{run_mcp_stdio, run_stdio_rw};
