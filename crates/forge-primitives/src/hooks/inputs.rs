//! Typed input payloads for each hook event.
//!
//! Every concrete
//! input flattens [`BaseHookInput`] so callbacks can access `session_id`,
//! `transcript_path`, `cwd`, and (optionally) `permission_mode` without
//! reaching back into [`super::HookContext`].
//!
//! Each struct carries `extras` last, preserving any wire field this crate
//! does not model so a decode/encode round-trip loses nothing.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::HookExtras;

/// Fields shared by every hook input the CLI emits. Every concrete
/// input type below flattens this struct so callbacks can access
/// `session_id`, `transcript_path`, `cwd`, and (optionally)
/// `permission_mode` without reaching back into
/// [`super::HookContext`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseHookInput {
    /// Session identifier the hook fired in.
    pub session_id: String,
    /// Filesystem path of the session transcript JSONL file.
    pub transcript_path: String,
    /// Working directory of the CLI when the hook fired.
    pub cwd: String,
    /// Turn prompt identifier the hook belongs to. Present on events
    /// fired once a prompt exists; absent before one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    /// Permission mode active for the call (e.g. `"default"`,
    /// `"bypassPermissions"`). Absent for hook frames that predate this
    /// field or where the CLI omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Active effort level at the moment the hook fired (CLI 2.1.133+).
    /// `None` for older CLI versions or hook frames that predate the
    /// field. The wire shape is `{"effort": {"level": "max"}}` per the
    /// 2.1.133 changelog ("Hooks now receive the active effort level
    /// via the `effort.level` JSON input field"). Defensive Option lets
    /// older baselines decode without the field present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortInfo>,
}

/// Wrapper for the `effort` field on hook inputs. Currently only
/// carries `level` but kept as a struct so future fields (budget,
/// adaptive flags, …) can be added without breaking decode-side
/// pattern matches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffortInfo {
    /// Effort level string (`"low"` / `"medium"` / `"high"` /
    /// `"xhigh"` / `"max"`). Kept as `String` rather than a typed
    /// enum so future levels the CLI introduces don't fail decode;
    /// consumers map to `crate::EffortLevel` when they need typed
    /// access.
    pub level: String,
}

/// Optional sub-agent attribution present on tool-lifecycle hook
/// inputs (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`,
/// `PermissionRequest`, `StopFailure`). Fields are populated when the hook
/// fires inside a `Task`-spawned sub-agent so tool events can be
/// attributed back to the right agent when multiple sub-agents
/// interleave over the same control channel.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubagentContext {
    /// Sub-agent identifier. Matches the `agent_id` emitted by that
    /// sub-agent's `SubagentStart` / `SubagentStop` hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Agent type name (e.g. `"general-purpose"`, `"code-reviewer"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
}

/// Optional MCP server attribution carried by a hook for a tool that an MCP
/// server registered: the server's `{name, source}` registration object.
pub type McpServerInfo = Value;

/// Input payload for `PreToolUse`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreToolUseInput {
    /// Shared hook context (`session_id`, `transcript_path`, `cwd`, …).
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Optional sub-agent attribution.
    #[serde(flatten)]
    pub subagent: SubagentContext,
    /// Tool the model wants to invoke.
    pub tool_name: String,
    /// The model's proposed input.
    pub tool_input: Value,
    /// Opaque tool-use identifier the CLI will reference in the matching
    /// `PostToolUse` / `PostToolUseFailure` frame.
    pub tool_use_id: String,
    /// Time the tool call took, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// The MCP server that registered the tool, when the call is an MCP
    /// tool's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<McpServerInfo>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `PostToolUse`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostToolUseInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Optional sub-agent attribution.
    #[serde(flatten)]
    pub subagent: SubagentContext,
    /// Tool that was invoked.
    pub tool_name: String,
    /// The input the tool actually ran with.
    pub tool_input: Value,
    /// The tool's response payload.
    pub tool_response: Value,
    /// Tool-use identifier matching the preceding `PreToolUse` frame.
    pub tool_use_id: String,
    /// Time the tool call took, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// The MCP server that registered the tool, when the call is an MCP
    /// tool's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<McpServerInfo>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `PostToolUseFailure`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostToolUseFailureInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Optional sub-agent attribution.
    #[serde(flatten)]
    pub subagent: SubagentContext,
    /// Tool that was invoked and failed.
    pub tool_name: String,
    /// Input the tool ran with.
    pub tool_input: Value,
    /// Tool-use identifier matching the preceding `PreToolUse` frame.
    pub tool_use_id: String,
    /// Error message the tool surfaced.
    pub error: String,
    /// `Some(true)` when the failure was caused by user interruption; `None`
    /// when the CLI omits the field (upstream `NotRequired`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_interrupt: Option<bool>,
    /// Time the tool call took before failing, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// The MCP server that registered the tool, when the call is an MCP
    /// tool's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<McpServerInfo>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `UserPromptSubmit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPromptSubmitInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Raw prompt text the user submitted.
    pub prompt: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `Stop`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// `true` when the stop-hook chain was previously active (re-entrant
    /// call). Callbacks typically return `HookDecision::passthrough()`
    /// when this is set to avoid infinite loops.
    pub stop_hook_active: bool,
    /// The turn's closing assistant message.
    #[serde(default)]
    pub last_assistant_message: String,
    /// The session's running background tasks.
    #[serde(default)]
    pub background_tasks: Vec<Value>,
    /// The session's configured cron entries.
    #[serde(default)]
    pub session_crons: Vec<Value>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `SubagentStop`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentStopInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Re-entrancy indicator (see [`StopInput::stop_hook_active`]).
    pub stop_hook_active: bool,
    /// Sub-agent identifier.
    pub agent_id: String,
    /// Filesystem path of the sub-agent's transcript JSONL file.
    pub agent_transcript_path: String,
    /// Agent type (e.g. `"general-purpose"`).
    pub agent_type: String,
    /// The sub-agent's closing assistant message.
    #[serde(default)]
    pub last_assistant_message: String,
    /// The session's running background tasks.
    #[serde(default)]
    pub background_tasks: Vec<Value>,
    /// The session's configured cron entries.
    #[serde(default)]
    pub session_crons: Vec<Value>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `PreCompact`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreCompactInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Trigger that prompted the compaction - `"manual"` or `"auto"`.
    pub trigger: String,
    /// Caller-supplied compaction guidance. `None` when the CLI did not
    /// pass custom instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_instructions: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `PostCompact`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostCompactInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Trigger that prompted the compaction - `"manual"` or `"auto"`.
    pub trigger: String,
    /// Summary the compaction produced.
    pub compact_summary: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `PreModelSwitch` and `PostModelSwitch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSwitchInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Model the session was on.
    pub from_model: String,
    /// Model the session is switching to.
    pub to_model: String,
    /// The requested spelling; `None` for a `default` switch (serialised as
    /// `null`, as the reference does).
    #[serde(default)]
    pub requested_model: Option<String>,
    /// What caused the switch.
    pub source: String,
    /// Context tokens at the time of the switch.
    pub context_tokens: u64,
    /// Whether the prompt cache is warm at the switch.
    pub prompt_cache_warm: bool,
    /// Cache TTL label.
    pub cache_ttl: String,
    /// Estimated cache-write cost.
    pub estimated_cache_write_usd: f64,
    /// Pricing label.
    pub pricing: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `PermissionDenied`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionDeniedInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Tool the CLI denied.
    pub tool_name: String,
    /// Proposed tool input.
    pub tool_input: Value,
    /// Tool-use identifier of the denied call.
    pub tool_use_id: String,
    /// Why the call was denied.
    pub reason: String,
    /// The MCP server that registered the tool, when the call is an MCP
    /// tool's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<McpServerInfo>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `Setup`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Setup trigger.
    pub trigger: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `ConfigChange`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigChangeInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Source of the configuration change.
    pub source: String,
    /// Path of the changed configuration file.
    pub file_path: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `InstructionsLoaded`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstructionsLoadedInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Path of the instructions file that was loaded.
    pub file_path: String,
    /// Memory type of the file.
    pub memory_type: String,
    /// Why the file was loaded.
    pub load_reason: String,
    /// Globs the file was loaded for, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub globs: Option<Value>,
    /// File that triggered the load, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_file_path: Option<String>,
    /// Parent file that referenced this one, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_file_path: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `Elicitation`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElicitationInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// MCP server requesting input.
    pub mcp_server_name: String,
    /// Prompt message shown to the user.
    pub message: String,
    /// Elicitation mode.
    pub mode: String,
    /// URL the user opens, when the mode provides one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Elicitation request identifier, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation_id: Option<String>,
    /// JSON schema of the requested input.
    pub requested_schema: Value,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `ElicitationResult`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElicitationResultInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// MCP server that requested input.
    pub mcp_server_name: String,
    /// Elicitation request identifier, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation_id: Option<String>,
    /// Elicitation mode.
    pub mode: String,
    /// The user's action (`accept`, `decline`, `cancel`).
    pub action: String,
    /// The user's submitted content, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `DirectoryAdded`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryAddedInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Directory that was added.
    pub directory: String,
    /// Source of the addition.
    pub source: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `MessageDisplay`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageDisplayInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Turn identifier.
    pub turn_id: String,
    /// Message identifier.
    pub message_id: String,
    /// Index of this delta within the message.
    pub index: u64,
    /// Whether this is the final delta of the message (`final` on the wire).
    #[serde(rename = "final")]
    pub final_delta: bool,
    /// The delta text being displayed.
    pub delta: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `PostToolBatch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostToolBatchInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Tool calls in the batch.
    pub tool_calls: Value,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `StopFailure`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopFailureInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Sub-agent attribution when a sub-agent's own API call failed; absent
    /// for the main session.
    #[serde(flatten)]
    pub subagent: SubagentContext,
    /// Error classification.
    pub error: String,
    /// Error details, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<Value>,
    /// The turn's last assistant message.
    pub last_assistant_message: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `UserPromptExpansion`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPromptExpansionInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// `slash_command` for a skill or command, `mcp_prompt` for an MCP prompt.
    pub expansion_type: String,
    /// Name of the expanded command.
    pub command_name: String,
    /// Arguments passed to the command.
    pub command_args: String,
    /// Where the command came from.
    pub command_source: String,
    /// The prompt exactly as the user typed it.
    pub prompt: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `Notification`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Body of the notification.
    pub message: String,
    /// Optional title; absent when the CLI omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Notification classification (e.g. `"permission_request"`).
    pub notification_type: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `SubagentStart`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentStartInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Sub-agent identifier for this spawn.
    pub agent_id: String,
    /// Agent type (e.g. `"general-purpose"`).
    pub agent_type: String,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Input payload for `PermissionRequest`.
///
/// Observed when the CLI asks the SDK to confirm a tool invocation. This is
/// distinct from the `can_use_tool` `control_request` path - `PermissionRequest`
/// hooks are observational; actual allow/deny decisions still flow through
/// `can_use_tool`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRequestInput {
    /// Shared hook context.
    #[serde(flatten)]
    pub base: BaseHookInput,
    /// Optional sub-agent attribution.
    #[serde(flatten)]
    pub subagent: SubagentContext,
    /// Tool the CLI is asking about.
    pub tool_name: String,
    /// Proposed tool input.
    pub tool_input: Value,
    /// Tool-use identifier of the proposed call, when the CLI provides it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// Optional list of permission-rule suggestions the CLI proposes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_suggestions: Option<Vec<Value>>,
    /// The MCP server that registered the tool, when the call is an MCP
    /// tool's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<McpServerInfo>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn round_trips<T>(case: &str, raw: Value) -> T
    where
        T: serde::de::DeserializeOwned + Serialize,
    {
        let expected = raw.clone();
        let decoded: T =
            serde_json::from_value(raw).unwrap_or_else(|error| panic!("{case}: decode: {error}"));
        let encoded = serde_json::to_value(&decoded).expect("encode");
        assert_eq!(encoded, expected, "{case}: round-trip is identical");
        decoded
    }

    #[test]
    fn existing_inputs_round_trip_with_the_new_fields() {
        round_trips::<PreToolUseInput>(
            "PreToolUse",
            json!({
                "hook_event_name": "PreToolUse",
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "effort": {"level": "high"},
                "agent_id": "agent-1",
                "agent_type": "general-purpose",
                "tool_name": "mcp__probe__echo",
                "tool_input": {"text": "hi"},
                "tool_use_id": "toolu_1",
                "mcp_server": {"name": "probe", "source": "dynamic"},
            }),
        );
        round_trips::<PostToolUseInput>(
            "PostToolUse",
            json!({
                "hook_event_name": "PostToolUse",
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "tool_name": "Bash",
                "tool_input": {"command": "ls"},
                "tool_response": {"stdout": "a\n"},
                "tool_use_id": "toolu_9",
                "duration_ms": 42,
            }),
        );
        round_trips::<PostToolUseFailureInput>(
            "PostToolUseFailure",
            json!({
                "hook_event_name": "PostToolUseFailure",
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "tool_name": "Bash",
                "tool_input": {"command": "false"},
                "tool_use_id": "toolu_x",
                "error": "exit 1",
                "is_interrupt": false,
                "duration_ms": 7,
                "mcp_server": {"name": "probe", "source": "dynamic"},
            }),
        );
        round_trips::<UserPromptSubmitInput>(
            "UserPromptSubmit",
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "prompt": "hi there",
            }),
        );
        round_trips::<StopInput>(
            "Stop",
            json!({
                "hook_event_name": "Stop",
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "effort": {"level": "max"},
                "stop_hook_active": true,
                "last_assistant_message": "done",
                "background_tasks": [{"task_id": "b1"}],
                "session_crons": [{"id": "c1"}],
            }),
        );
        round_trips::<SubagentStopInput>(
            "SubagentStop",
            json!({
                "hook_event_name": "SubagentStop",
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "agent_id": "agent-1",
                "agent_type": "code-reviewer",
                "effort": {"level": "low"},
                "stop_hook_active": false,
                "agent_transcript_path": "/tmp/agent-1.jsonl",
                "last_assistant_message": "done",
                "background_tasks": [],
                "session_crons": [],
            }),
        );
        round_trips::<PermissionRequestInput>(
            "PermissionRequest",
            json!({
                "hook_event_name": "PermissionRequest",
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "effort": {"level": "medium"},
                "tool_name": "Bash",
                "tool_input": {"command": "rm -rf /"},
                "tool_use_id": "toolu_p",
                "permission_suggestions": [{"behavior": "ask"}],
                "mcp_server": {"name": "probe", "source": "dynamic"},
            }),
        );
    }

    #[test]
    fn every_new_event_input_round_trips_its_wire_shape() {
        round_trips::<PostCompactInput>(
            "PostCompact",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "hook_event_name": "PostCompact",
                "trigger": "auto",
                "compact_summary": "sum",
            }),
        );
        round_trips::<ModelSwitchInput>(
            "PreModelSwitch",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "hook_event_name": "PreModelSwitch",
                "from_model": "a",
                "to_model": "b",
                "requested_model": null,
                "source": "user",
                "context_tokens": 1234,
                "prompt_cache_warm": true,
                "cache_ttl": "5m",
                "estimated_cache_write_usd": 0.5,
                "pricing": "standard",
            }),
        );
        round_trips::<ModelSwitchInput>(
            "PostModelSwitch",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "hook_event_name": "PostModelSwitch",
                "from_model": "a",
                "to_model": "b",
                "requested_model": "b",
                "source": "user",
                "context_tokens": 1234,
                "prompt_cache_warm": false,
                "cache_ttl": "1h",
                "estimated_cache_write_usd": 0.0,
                "pricing": "standard",
            }),
        );
        round_trips::<PermissionDeniedInput>(
            "PermissionDenied",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "effort": {"level": "high"},
                "hook_event_name": "PermissionDenied",
                "tool_name": "mcp__probe__echo",
                "tool_input": {"text": "hi"},
                "tool_use_id": "toolu_d",
                "reason": "denied",
                "mcp_server": {"name": "probe", "source": "dynamic"},
            }),
        );
        round_trips::<SetupInput>(
            "Setup",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "hook_event_name": "Setup",
                "trigger": "startup",
            }),
        );
        round_trips::<ConfigChangeInput>(
            "ConfigChange",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "hook_event_name": "ConfigChange",
                "source": "user",
                "file_path": "/home/u/.claude/settings.json",
            }),
        );
        round_trips::<InstructionsLoadedInput>(
            "InstructionsLoaded",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "hook_event_name": "InstructionsLoaded",
                "file_path": "/repo/CLAUDE.md",
                "memory_type": "project",
                "load_reason": "startup",
                "globs": ["**/*.rs"],
                "trigger_file_path": "/repo/src/lib.rs",
                "parent_file_path": "/repo/CLAUDE.md",
            }),
        );
        round_trips::<ElicitationInput>(
            "Elicitation",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "hook_event_name": "Elicitation",
                "mcp_server_name": "probe",
                "message": "fill this",
                "mode": "form",
                "url": "https://example.test",
                "elicitation_id": "e1",
                "requested_schema": {"type": "object"},
            }),
        );
        round_trips::<ElicitationResultInput>(
            "ElicitationResult",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "hook_event_name": "ElicitationResult",
                "mcp_server_name": "probe",
                "elicitation_id": "e1",
                "mode": "form",
                "action": "accept",
                "content": {"answer": "yes"},
            }),
        );
        round_trips::<DirectoryAddedInput>(
            "DirectoryAdded",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "hook_event_name": "DirectoryAdded",
                "directory": "/repo",
                "source": "user",
            }),
        );
        round_trips::<MessageDisplayInput>(
            "MessageDisplay",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "hook_event_name": "MessageDisplay",
                "turn_id": "t1",
                "message_id": "m1",
                "index": 3,
                "final": true,
                "delta": "hello",
            }),
        );
        round_trips::<PostToolBatchInput>(
            "PostToolBatch",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "effort": {"level": "low"},
                "hook_event_name": "PostToolBatch",
                "tool_calls": [{"tool_name": "Bash"}],
            }),
        );
        round_trips::<StopFailureInput>(
            "StopFailure",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "agent_id": "agent-1",
                "agent_type": "code-reviewer",
                "effort": {"level": "high"},
                "hook_event_name": "StopFailure",
                "error": "rate_limit",
                "error_details": {"status": 429},
                "last_assistant_message": "partial",
            }),
        );
        round_trips::<UserPromptExpansionInput>(
            "UserPromptExpansion",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "permission_mode": "default",
                "hook_event_name": "UserPromptExpansion",
                "expansion_type": "slash_command",
                "command_name": "commit",
                "command_args": "-m hi",
                "command_source": "skill",
                "prompt": "/commit -m hi",
            }),
        );
        round_trips::<NotificationInput>(
            "Notification",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "hook_event_name": "Notification",
                "message": "Tool needs approval",
                "title": "Permission",
                "notification_type": "permission_request",
            }),
        );
        round_trips::<SubagentStartInput>(
            "SubagentStart",
            json!({
                "session_id": "s",
                "transcript_path": "/t",
                "cwd": "/c",
                "prompt_id": "p1",
                "agent_id": "agent-1",
                "agent_type": "code-reviewer",
                "hook_event_name": "SubagentStart",
            }),
        );
    }
}
