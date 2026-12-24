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
    /// Time to first token (ms) the CLI measured for this turn, attached
    /// to the `message_start` frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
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
    /// Human-readable tool title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Tool doesn't mutate state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    /// Tool may cause irreversible harm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    /// Tool reaches the open Internet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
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
    /// MCP Apps metadata (`ui` resource, visibility) the server attached.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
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
    /// Where the server definition came from: an SDK/plugin registration or
    /// the config scope it was authored in (`"sdk" | "plugin" | "user" |
    /// "project" | "local" | "dynamic" | "managed" | "enterprise" |
    /// "claudeai" | "agent"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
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

/// One category row of the `/context` breakdown inside
/// [`ContextUsageResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageCategory {
    /// Category label as the CLI displays it.
    pub name: String,
    /// Tokens counted under this category.
    pub tokens: u64,
    /// CLI colour token for the grid cell.
    pub color: String,
    /// True when the row is deferred and occupies no context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_deferred: Option<bool>,
    /// Row kind: `"used" | "deferred" | "buffer" | "free"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// One skill entry in [`ContextUsageSkills`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageSkillFrontmatter {
    /// Skill name.
    pub name: String,
    /// Where the skill was loaded from.
    pub source: String,
    /// Plugin that shipped the skill, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_name: Option<String>,
    /// Tokens the skill's frontmatter occupies.
    pub tokens: u64,
}

/// Skill listing summary and frontmatter rows inside
/// [`ContextUsageResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageSkills {
    /// Skills discovered in the session.
    pub total_skills: u64,
    /// Skills included in the listing.
    pub included_skills: u64,
    /// Tokens the skill listing occupies.
    pub tokens: u64,
    /// Per-skill frontmatter rows.
    #[serde(default)]
    pub skill_frontmatter: Vec<ContextUsageSkillFrontmatter>,
}

/// One tool-call row of [`ContextUsageMessageBreakdown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageToolCallRow {
    /// Tool name.
    pub name: String,
    /// Tokens spent on the tool's input blocks.
    pub call_tokens: u64,
    /// Tokens spent on the tool's result blocks.
    pub result_tokens: u64,
}

/// One attachment-type row of [`ContextUsageMessageBreakdown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageAttachmentRow {
    /// Attachment type.
    pub name: String,
    /// Tokens the attachments occupy.
    pub tokens: u64,
}

/// Per-message-kind token breakdown inside [`ContextUsageResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageMessageBreakdown {
    /// Tokens in tool-call input blocks.
    pub tool_call_tokens: u64,
    /// Tokens in tool-result blocks.
    pub tool_result_tokens: u64,
    /// Tokens in non-tool attachments.
    pub attachment_tokens: u64,
    /// Tokens in assistant message text.
    pub assistant_message_tokens: u64,
    /// Tokens in user message text.
    pub user_message_tokens: u64,
    /// Tokens redirected out of the context window.
    #[serde(default)]
    pub redirected_context_tokens: u64,
    /// Tokens the estimator could not attribute.
    #[serde(default)]
    pub unattributed_tokens: u64,
    /// Tool calls grouped by tool name.
    #[serde(default)]
    pub tool_calls_by_type: Vec<ContextUsageToolCallRow>,
    /// Attachments grouped by type.
    #[serde(default)]
    pub attachments_by_type: Vec<ContextUsageAttachmentRow>,
}

/// The last API response's token usage inside [`ContextUsageResponse`].
/// Wire keys stay snake_case, matching the Anthropic API usage object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsageApiUsage {
    /// Input tokens reported by the API.
    pub input_tokens: u64,
    /// Output tokens reported by the API.
    pub output_tokens: u64,
    /// Cache-write input tokens reported by the API.
    pub cache_creation_input_tokens: u64,
    /// Cache-read input tokens reported by the API.
    pub cache_read_input_tokens: u64,
}

/// Default for the wire's `autocompactSource` when a payload omits it.
fn default_autocompact_source() -> String {
    "model-default".to_owned()
}

/// Response from `Client::get_context_usage()`. Wire shape:
/// `ContextUsageResponse`. The `Value`-backed vectors capture the
/// long-tail rows (`memoryFiles`, `mcpTools` including `isLoaded`,
/// `agents`, `gridRows`) verbatim so no field is lost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageResponse {
    /// Per-category token rows.
    #[serde(default)]
    pub categories: Vec<ContextUsageCategory>,
    /// Total tokens currently in the context window.
    pub total_tokens: u64,
    /// Effective max tokens (possibly reduced by autocompact).
    pub max_tokens: u64,
    /// Raw model context-window size.
    pub raw_max_tokens: u64,
    /// Where the auto-compact window came from (`"auto"`,
    /// `"model-default"`, `"unknown-model"`, ...).
    #[serde(default = "default_autocompact_source")]
    pub autocompact_source: String,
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
    /// Skill listing summary and frontmatter rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<ContextUsageSkills>,
    /// Per-message-kind token breakdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_breakdown: Option<ContextUsageMessageBreakdown>,
    /// Usage the API reported for the last response, `null` when none.
    #[serde(default)]
    pub api_usage: Option<ContextUsageApiUsage>,
}

/// OAuth settings on a remote MCP server config.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthConfig {
    /// OAuth client id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Local callback port for the OAuth redirect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<u32>,
    /// `https://` URL of the authorization server metadata document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_server_metadata_url: Option<String>,
    /// Space-separated OAuth scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<String>,
    /// Cross-app access flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xaa: Option<bool>,
}

/// External MCP server wire-config (non-SDK variants). Wire shape:
/// `McpStdioServerConfig / McpSSEServerConfig / McpHttpServerConfig /
/// McpWebSocketServerConfig / McpSdkServerConfig`. The in-process SDK
/// variant lives on the `McpServer` handle directly - use
/// `forge_sdk::OptionsBuilder::mcp_server` for that.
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
        /// Per-call tool timeout (ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<u64>,
        /// Display name shown in UIs.
        #[serde(default, rename = "displayName", skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        /// Icon URL shown in UIs.
        #[serde(default, rename = "iconUrl", skip_serializing_if = "Option::is_none")]
        icon_url: Option<String>,
    },
    /// Server-Sent Events transport.
    Sse {
        /// Endpoint URL.
        url: String,
        /// Extra request headers.
        #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
        headers: std::collections::HashMap<String, String>,
        /// Command that prints a JSON object of request headers.
        #[serde(default, rename = "headersHelper", skip_serializing_if = "Option::is_none")]
        headers_helper: Option<String>,
        /// OAuth settings for the server.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth: Option<McpOAuthConfig>,
        /// Per-call tool timeout (ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<u64>,
        /// Display name shown in UIs.
        #[serde(default, rename = "displayName", skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        /// Icon URL shown in UIs.
        #[serde(default, rename = "iconUrl", skip_serializing_if = "Option::is_none")]
        icon_url: Option<String>,
    },
    /// HTTP transport. The reference also accepts `streamable-http`.
    #[serde(rename = "http", alias = "streamable-http")]
    Http {
        /// Endpoint URL.
        url: String,
        /// Extra request headers.
        #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
        headers: std::collections::HashMap<String, String>,
        /// Command that prints a JSON object of request headers.
        #[serde(default, rename = "headersHelper", skip_serializing_if = "Option::is_none")]
        headers_helper: Option<String>,
        /// OAuth settings for the server.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth: Option<McpOAuthConfig>,
        /// Per-call tool timeout (ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<u64>,
        /// Display name shown in UIs.
        #[serde(default, rename = "displayName", skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        /// Icon URL shown in UIs.
        #[serde(default, rename = "iconUrl", skip_serializing_if = "Option::is_none")]
        icon_url: Option<String>,
    },
    /// WebSocket transport.
    Ws {
        /// Endpoint URL.
        url: String,
        /// Extra request headers.
        #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
        headers: std::collections::HashMap<String, String>,
        /// Command that prints a JSON object of request headers.
        #[serde(default, rename = "headersHelper", skip_serializing_if = "Option::is_none")]
        headers_helper: Option<String>,
        /// OAuth settings for the server.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth: Option<McpOAuthConfig>,
        /// Per-call tool timeout (ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<u64>,
        /// Display name shown in UIs.
        #[serde(default, rename = "displayName", skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        /// Icon URL shown in UIs.
        #[serde(default, rename = "iconUrl", skip_serializing_if = "Option::is_none")]
        icon_url: Option<String>,
    },
    /// SDK registration - names an in-process server the host runs.
    Sdk {
        /// Registered server name.
        name: String,
        /// Per-call tool timeout (ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<u64>,
    },
}

#[cfg(test)]
mod mcp_server_status_tests {
    use super::{
        ContextUsageResponse, McpServerConfig, McpServerConnectionStatus, McpServerStatus,
        McpToolAnnotations, McpToolInfo, StreamEvent,
    };
    use serde::Serialize;
    use serde::de::DeserializeOwned;

    /// The default is whichever variant is cheapest to be wrong about: a
    /// wrong `Pending` costs one fast re-poll that the next snapshot
    /// corrects, while a wrong `Connected` counts a dead server as healthy.
    #[test]
    fn default_status_claims_nothing_about_the_server() {
        let status = McpServerStatus::default();
        assert_eq!(status.status, McpServerConnectionStatus::Pending);
    }

    /// Decode the wire JSON and require the re-encoded form to be the same
    /// bytes; the input is written in declaration order so key order holds.
    fn round_trip<T: DeserializeOwned + Serialize>(wire: &str) -> T {
        let value: T = serde_json::from_str(wire).expect("decode wire JSON");
        let encoded = serde_json::to_string(&value).expect("encode wire JSON");
        assert_eq!(encoded, wire, "round trip changed the wire shape");
        value
    }

    #[test]
    fn stream_event_carries_ttft_ms() {
        let event: StreamEvent = round_trip(
            r#"{"uuid":"evt-1","session_id":"sess-1","event":{"type":"message_start"},"parent_tool_use_id":"tool-1","ttft_ms":42}"#,
        );
        assert_eq!(event.ttft_ms, Some(42));
    }

    #[test]
    fn tool_annotations_use_the_reference_wire_names() {
        let annotations: McpToolAnnotations = round_trip(
            r#"{"title":"Search","readOnlyHint":true,"destructiveHint":false,"openWorldHint":true}"#,
        );
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(true));
    }

    #[test]
    fn tool_info_carries_description_annotations_and_meta() {
        let tool: McpToolInfo = round_trip(
            r#"{"name":"search","description":"Search the web","annotations":{"title":"Search","readOnlyHint":true},"_meta":{"ui":{"resourceUri":"ui://search"}}}"#,
        );
        assert_eq!(tool.description.as_deref(), Some("Search the web"));
        assert_eq!(tool.meta.expect("_meta decodes")["ui"]["resourceUri"], "ui://search");
    }

    #[test]
    fn server_status_carries_source_and_tool_description() {
        let status: McpServerStatus = round_trip(
            r#"{"name":"forge","status":"connected","serverInfo":{"name":"forge","version":"1.0"},"config":{"type":"http","url":"https://example.test/mcp"},"scope":"dynamic","source":"sdk","tools":[{"name":"whoami","description":"Who am I","annotations":{},"_meta":{"ui":{"resourceUri":"ui://whoami"}}}]}"#,
        );
        assert_eq!(status.source.as_deref(), Some("sdk"));
        let tools = status.tools.expect("tools decode");
        assert_eq!(tools[0].description.as_deref(), Some("Who am I"));
    }

    #[test]
    fn mcp_server_config_round_trips_every_transport_shape() {
        let cases = [
            r#"{"type":"stdio","command":"npx","args":["-y","srv"],"env":{"A":"B"},"timeout":5000,"displayName":"Demo","iconUrl":"https://example.test/i.png"}"#,
            r#"{"type":"sse","url":"https://example.test/sse","headers":{"X":"1"},"headersHelper":"/bin/headers","oauth":{"clientId":"client","callbackPort":8080,"authServerMetadataUrl":"https://example.test/.well-known/oauth","scopes":"read write","xaa":true},"timeout":5000,"displayName":"Demo","iconUrl":"https://example.test/i.png"}"#,
            r#"{"type":"http","url":"https://example.test/mcp","headers":{"X":"1"},"headersHelper":"/bin/headers","oauth":{"clientId":"client"},"timeout":5000,"displayName":"Demo","iconUrl":"https://example.test/i.png"}"#,
            r#"{"type":"ws","url":"wss://example.test/mcp","headers":{"X":"1"},"headersHelper":"/bin/headers","oauth":{"clientId":"client"},"timeout":5000,"displayName":"Demo","iconUrl":"https://example.test/i.png"}"#,
            r#"{"type":"sdk","name":"forge","timeout":30000}"#,
        ];
        for wire in cases {
            let _: McpServerConfig = round_trip(wire);
        }
    }

    #[test]
    fn http_config_accepts_the_streamable_http_alias() {
        let config: McpServerConfig =
            serde_json::from_str(r#"{"type":"streamable-http","url":"https://example.test/mcp"}"#)
                .expect("decode streamable-http");
        assert!(matches!(config, McpServerConfig::Http { .. }));
        let encoded = serde_json::to_string(&config).expect("encode config");
        assert!(encoded.contains(r#""type":"http""#), "canonical tag: {encoded}");
    }

    #[test]
    fn context_usage_round_trips_the_port_payload() {
        let wire = r#"{"categories":[{"name":"System prompt","tokens":100,"color":"promptBorder","kind":"used"},{"name":"System tools (deferred)","tokens":5,"color":"inactive","isDeferred":true,"kind":"deferred"}],"totalTokens":110,"maxTokens":200,"rawMaxTokens":200,"autocompactSource":"model-default","percentage":55.0,"model":"claude-opus-4","isAutoCompactEnabled":true,"memoryFiles":[{"path":"/CLAUDE.md","type":"project","tokens":12}],"mcpTools":[{"name":"search","serverName":"forge","tokens":3,"isLoaded":true}],"agents":[{"agentType":"general","source":"builtin","tokens":4}],"gridRows":[[{"color":"promptBorder","isFilled":true,"categoryName":"Messages","tokens":10,"percentage":0.05,"squareFullness":0.5}]],"autoCompactThreshold":1000,"slashCommands":{"totalCommands":2,"includedCommands":1,"tokens":5},"skills":{"totalSkills":1,"includedSkills":1,"tokens":6,"skillFrontmatter":[{"name":"handoff","source":"user","pluginName":"p","tokens":6}]},"messageBreakdown":{"toolCallTokens":1,"toolResultTokens":2,"attachmentTokens":3,"assistantMessageTokens":4,"userMessageTokens":5,"redirectedContextTokens":0,"unattributedTokens":0,"toolCallsByType":[{"name":"Bash","callTokens":1,"resultTokens":2}],"attachmentsByType":[{"name":"image","tokens":3}]},"apiUsage":{"input_tokens":10,"output_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":4}}"#;
        let usage: ContextUsageResponse = round_trip(wire);
        assert_eq!(usage.categories.len(), 2);
        assert_eq!(usage.autocompact_source, "model-default");
        assert_eq!(usage.skills.expect("skills decode").total_skills, 1);
        assert_eq!(usage.message_breakdown.expect("breakdown decodes").tool_call_tokens, 1);
        assert_eq!(usage.api_usage.expect("api usage decodes").input_tokens, 10);
    }

    #[test]
    fn context_usage_api_usage_null_round_trips_as_null() {
        let wire = r#"{"categories":[],"totalTokens":0,"maxTokens":200,"rawMaxTokens":200,"autocompactSource":"auto","percentage":0.0,"model":"claude-opus-4","isAutoCompactEnabled":false,"memoryFiles":[],"mcpTools":[],"agents":[],"gridRows":[],"apiUsage":null}"#;
        let usage: ContextUsageResponse = round_trip(wire);
        assert!(usage.api_usage.is_none());
    }
}
