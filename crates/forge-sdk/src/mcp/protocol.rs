//! JSON-RPC 2.0 message types used by MCP.
//!
//! The types live in forge-primitives' `mcp_protocol` module; this module
//! re-exports them so existing `forge_sdk::mcp::protocol::*` paths keep
//! working.

pub use forge_primitives::mcp_protocol::{
    JsonRpcRequest, JsonRpcResponse, JsonRpcResult, LATEST_PROTOCOL_VERSION, McpError,
    SUPPORTED_PROTOCOL_VERSIONS, ServerInfo, ToolDescription,
};
