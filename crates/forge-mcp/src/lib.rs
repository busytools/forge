//! `forge-mcp` - forge's external MCP client.
//!
//! Four names this crate's comments use: **the claude-headless port** is the
//! engine repository this client moved from (forge drives it as the built-in
//! engine), and **this crate** is the moved implementation that lives here.
//! **The reference CLI** is the `claude` binary whose behaviour both follow,
//! and **the reference SDK** is the TypeScript MCP SDK the reference CLI
//! bundles.
//!
//! The crate owns everything a session needs to drive the external MCP
//! servers a user configures in files: the server config shape and its
//! project filters, the stdio and remote transports. When negotiation is
//! enabled (`MCP_PROTOCOL_NEGOTIATION` or the transport's feature gate;
//! stdio's defaults off) and the endpoint is not on the era denylist, stdio
//! and streamable HTTP negotiate one of two protocol eras - the pre-2026-07-28
//! legacy initialize wire (falling back to it when the probe fails) and the
//! 2026-07-28 modern `server/discover` wire; HTTP+SSE and ws use the legacy
//! wire only. It also owns the WebSocket client the ws transport uses (the
//! Monitor tool's `ws` source will share it once the claude-headless port
//! adopts the crate),
//! the ToolSearch schema, matcher and empty-result guidance, the five glue tools
//! (`ListMcpResourcesTool`, `ReadMcpResourceDirTool`, `ReadMcpResourceTool`,
//! `RefreshMcpTools` and `WaitForMcpServers`), the status-error redaction,
//! the image pipeline and the pure helpers in [`support`].
//!
//! It serves external servers only: there is no in-process SDK-server
//! transport and no JavaScript-formatting JSON layer. JSON text is plain
//! `serde_json` (with `preserve_order`), and the JavaScript-shaped helpers in
//! [`support`] keep the behavioural coercions (`Number(value)`,
//! `String(value)`, trim, truthiness, UTF-16 lengths), not formatting
//! emulation.
//!
//! It carries no host of its own. Everything the client cannot work out for
//! itself - settings and feature gates, the child environment, HTTP trust,
//! the control channel, hooks, the session paths, skills frontmatter and the
//! stderr sink - arrives through the [`host`] seam's eight traits
//! ([`SettingsHost`], [`ChildEnvHost`], [`HttpHost`], [`ControlBridgeHost`],
//! [`HookHost`], [`SessionHost`], [`SkillsHost`] and [`StderrHost`]),
//! composed as a [`Host`].

pub mod call;
pub mod client;
pub mod config;
pub mod control;
pub mod deferred;
pub mod elicitation;
pub mod host;
pub mod image;
pub mod list;
pub mod redact;
pub mod resources;
pub mod skills;
pub mod support;
pub mod tools;
pub mod transport;
pub mod websocket;

#[cfg(test)]
mod tests;

pub use call::mcp_call_connect_deadline;
pub use config::{
    DeferredToolsOwner, HeadersHelper, McpHost, ProjectMcpFilters, RemoteAuth, load, status_rows,
};
pub use control::staged::{StagedOutcome, control_sanitize};
pub use control::{ControlCallError, ToolDisplay};
pub use deferred::{
    Entry, EntryOrigin, SearchMcp, TOOL_SEARCH_SCHEMA_JSON, decide, search_hint,
    search_max_results, tool_search_empty_message, tool_search_empty_message_with_gate,
    tool_search_schema, tool_search_validation,
};
pub use elicitation::{
    ElicitationContext, elicitation_complete_row, install_elicitation_context, note_turn_recording,
    roots_list, set_workspace_roots, take_pending_elicitation_completions,
    take_streamed_elicitation_completions,
};
pub use host::{
    AbortHandle, AbortReason, AbortSetter, AllowRule, AskCanceller, BoxFuture, ChildEnvHost,
    ControlAnswer, ControlBridgeHost, ControlChannel, ElicitationHook, ElicitationResultHook,
    HookCancel, HookEvent, HookHost, HookRunOutcome, Host, HttpHost, LiveSession, LiveSessionCell,
    Mode, PendingAsk, SessionHost, SettingsHost, SettingsView, SkillsHost, StderrHost, TrustState,
    TunnelStatus, elicitation_input, elicitation_result_input,
};
pub use image::{
    DEFAULT_IMAGE_LIMITS, IMAGE_BYTE_BUDGET, ImageDimensions, ImageLimits, MAX_BASE64_SIZE,
    ProcessedImage, process_image, shrink_inline_image,
};
pub use redact::{RedactionSource, sanitize_status_error};
pub use resources::{
    RESOURCE_DIR_DISABLED, RESOURCE_TOOL_NAMES, refresh_mcp_tools_schema, resource_tool_schemas,
    wait_for_mcp_servers_schema,
};
pub use skills::McpSkill;
pub use transport::{
    Handshake, McpPromptCommand, McpServer, ServerSpec, Transport, connect_failure,
};
pub use websocket::{Connection, DialError, MAX_MESSAGE_BYTES, Reader, Writer};
