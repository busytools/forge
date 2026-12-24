//! Public types that don't yet participate in any wire-path in
//! forge-sdk but are useful for callers that build or inspect
//! configuration values. The serde impls match the CLI's wire shape
//! exactly.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Streaming partial-message event surfaced when
/// `Options.include_partial_messages` is set. Wire shape:
/// `StreamEvent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamEvent {
    /// Unique identifier for this stream event.
    pub uuid: String,
    /// Session the event belongs to.
    pub session_id: String,
    /// Raw Anthropic API stream event (delta / `message_start` / etc.).
    pub event: Value,
    /// Parent `tool_use` id when the emitting assistant turn is a sub-agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
}

/// One session-listing row from `list_sessions()`. Wire shape:
/// `SDKSessionInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SDKSessionInfo {
    /// Session UUID.
    pub session_id: String,
    /// Display title.
    pub summary: String,
    /// Last-modified time (ms since Unix epoch).
    pub last_modified: u64,
    /// File size in bytes. Local JSONL only; `None` for remote backends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    /// User-set or AI-generated custom title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    /// First meaningful user prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    /// Git branch at session end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// Working directory for the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// On-disk project-key directory (`projects/<KEY>/`) this session was
    /// scanned from - the storage folder, independent of the head-read `cwd`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub storage_key: String,
    /// User-set tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Creation time (ms since Unix epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<u64>,
}

/// One row of a session transcript, as returned by
/// `get_session_messages()`: a turn, or a `system` frame the scan keeps
/// for a view to draw.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMessage {
    /// Message kind.
    #[serde(rename = "type")]
    pub kind: SessionMessageKind,
    /// Unique message identifier.
    pub uuid: String,
    /// Session this message belongs to.
    pub session_id: String,
    /// Raw Anthropic API message (role, content, usage, …) for a turn.
    /// For a `system` kind the row itself, which nests no envelope.
    pub message: Value,
    /// Always `None` for top-level messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
    /// When the CLI wrote the row, RFC 3339. The row's own clock, and the
    /// only record of when a turn ran: no result frame reaches a transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// The CLI's record of the tool result this row carries, which the
    /// tool-result block beside it holds only as prose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_result: Option<Value>,
    /// The CLI's own mark that nobody typed this row: any of `isMeta`,
    /// `isCompactSummary`, `isVisibleInTranscriptOnly` or `turnCompanion`.
    /// The wire spells the same mark `isSynthetic`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synthetic: bool,
}

/// What a [`SessionMessage`] holds. The two halves the SDK knows are its
/// own `Literal["user", "assistant"]` on `SessionMessage.type`; `System` is
/// forge's, for a frame the SDK does not read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionMessageKind {
    /// User turn.
    User,
    /// Assistant turn.
    Assistant,
    /// A `system` frame with something to replay: a turn's hook summary and
    /// a compaction boundary are the two the scan keeps. Its `message` is the
    /// frame itself, because a system row has no inner envelope.
    System,
}

/// Possible connection statuses for an MCP server. Wire shape:
/// `McpServerConnectionStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpServerConnectionStatus {
    /// Server is up and healthy.
    Connected,
    /// Last connect attempt failed.
    Failed,
    /// Server requires authentication before it can be used.
    NeedsAuth,
    /// Connect attempt hasn't finished yet.
    #[default]
    Pending,
    /// Server is registered but explicitly disabled.
    Disabled,
}

/// MCP tool annotations. Wire keys are camelCase.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolAnnotations {
    /// Tool doesn't mutate state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// Tool may cause irreversible harm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive: Option<bool>,
    /// Tool reaches the open Internet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world: Option<bool>,
}

/// Info about a tool exposed by an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolInfo {
    /// Tool name (e.g. `"search-web"`).
    pub name: String,
    /// Short description shown to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional annotations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<McpToolAnnotations>,
}

/// Server info from the MCP `initialize` handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerInfo {
    /// Server product name.
    pub name: String,
    /// Server product version.
    pub version: String,
}

/// Per-server status entry inside [`McpStatusResponse`]. Wire shape:
/// `McpServerStatus`. Wire shape matches the CLI's
/// JSON response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatus {
    /// Server name as configured.
    pub name: String,
    /// Current connection status.
    pub status: McpServerConnectionStatus,
    /// Handshake info - present when `status == Connected`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_info: Option<McpServerInfo>,
    /// Error message when `status == Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Opaque config blob - one of the CLI's `McpServerStatusConfig`
    /// variants. Typed as Value here since the CLI accepts claudeai-proxy
    /// which isn't a first-class forge-sdk input type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Value>,
    /// Configuration scope (`"project" | "user" | "local" | "claudeai"
    /// | "managed"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Tools - present when connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<McpToolInfo>>,
    /// Whether the server has been wired with a model-sampling
    /// callback. CLI-emitted; surfaced for UIs that show a "sampling
    /// configured" badge next to a server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling_configured: Option<bool>,
    /// Whether the server *requires* sampling support to function.
    /// `true` when the server's MCP manifest declares it. UIs use this
    /// to warn the user when `sampling_configured == Some(false)` and
    /// `sampling_required == Some(true)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling_required: Option<bool>,
}

/// Response from `Client::mcp_status()`. Wire shape:
/// `McpStatusResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatusResponse {
    /// Per-server status entries.
    pub mcp_servers: Vec<McpServerStatus>,
}

/// Response from `Client::mcp_set_servers()`. Wire shape: the CLI's
/// `mcp_set_servers` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSetServersResponse {
    /// Server names the CLI newly connected.
    pub added: Vec<String>,
    /// Server names the CLI dropped.
    pub removed: Vec<String>,
    /// Per-server connect errors, keyed by server name.
    #[serde(default)]
    pub errors: std::collections::HashMap<String, String>,
}

/// Response from `Client::get_context_usage()`. Wire shape:
/// `ContextUsageResponse`. Only the commonly-used
/// fields are typed here; the `Value`-backed vectors capture the
/// long-tail fields the CLI emits for the `/context` UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageResponse {
    /// Total tokens currently in the context window.
    pub total_tokens: u64,
    /// Effective max tokens (possibly reduced by autocompact).
    pub max_tokens: u64,
    /// Raw model context-window size.
    pub raw_max_tokens: u64,
    /// Percentage of context window used (0-100).
    pub percentage: f64,
    /// Model the usage is calculated for.
    pub model: String,
    /// Whether autocompact is enabled.
    pub is_auto_compact_enabled: bool,
    /// Loaded `CLAUDE.md` / memory files.
    pub memory_files: Vec<Value>,
    /// MCP tools with metadata.
    pub mcp_tools: Vec<Value>,
    /// Agent definitions by source.
    pub agents: Vec<Value>,
    /// Grid rows used by the CLI display.
    pub grid_rows: Vec<Vec<Value>>,
    /// Autocompact trigger threshold (tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold: Option<u64>,
    /// Deferred built-in tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_builtin_tools: Option<Vec<Value>>,
    /// Built-in system tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_tools: Option<Vec<Value>>,
    /// System-prompt sections with token counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_sections: Option<Vec<Value>>,
    /// Slash-command usage summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash_commands: Option<Value>,
}

/// External MCP server wire-config (non-SDK variants). Wire shape:
/// `McpStdioServerConfig / McpSSEServerConfig / McpHttpServerConfig`.
/// The in-process SDK variant lives on the `McpServer` handle
/// directly - use `forge_sdk::OptionsBuilder::mcp_server` for that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpServerConfig {
    /// stdio transport - spawned subprocess.
    Stdio {
        /// Command to spawn.
        command: String,
        /// Arguments to the command.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Environment variables for the child process.
        #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
        env: std::collections::HashMap<String, String>,
    },
    /// Server-Sent Events transport.
    Sse {
        /// Endpoint URL.
        url: String,
        /// Extra request headers.
        #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
        headers: std::collections::HashMap<String, String>,
    },
    /// HTTP transport.
    Http {
        /// Endpoint URL.
        url: String,
        /// Extra request headers.
        #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
        headers: std::collections::HashMap<String, String>,
    },
}

#[cfg(test)]
mod mcp_server_status_tests {
    use super::{McpServerConnectionStatus, McpServerStatus};

    /// The default is whichever variant is cheapest to be wrong about: a
    /// wrong `Pending` costs one fast re-poll that the next snapshot
    /// corrects, while a wrong `Connected` counts a dead server as healthy.
    #[test]
    fn default_status_claims_nothing_about_the_server() {
        let status = McpServerStatus::default();
        assert_eq!(status.status, McpServerConnectionStatus::Pending);
    }
}
