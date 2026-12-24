//! Hook callback wire-data - input payloads, output decisions, and
//! the lifecycle plumbing.
//!
//! Workspace-shared shapes: `HookKind`, `HookContext`,
//! `HookDecision`, plus every input/output payload. The callback
//! machinery (`HookCallback` trait, `ErasedHookCallback`
//! type-erasure adapter, `Hooks` builder/registry) stays SDK-side
//! because it owns `Arc<dyn …>` pointers.
//!
//! Submodule split:
//! - [`inputs`] - `BaseHookInput`, `SubagentContext`, and every `*Input`
//!   payload struct.
//! - [`outputs`] - the `hookSpecificOutput` wrappers for all 22 hook events
//!   and their `hookEventName` tag ZSTs.
//! - [`decision`] - `HookDecision`, the callback's allow / deny /
//!   replace-input / passthrough / defer verdict.
//! - [`initialize`] - the `hooks` field of the `initialize`
//!   `control_request` and its deliberate default timeout.

pub mod decision;
pub mod initialize;
pub mod inputs;
pub mod outputs;

pub use decision::HookDecision;
pub use initialize::{DEFAULT_HOOK_TIMEOUT_SECS, HookInitializeEntry, HookInitializePayload};
pub use inputs::{
    BaseHookInput, ConfigChangeInput, DirectoryAddedInput, ElicitationInput,
    ElicitationResultInput, InstructionsLoadedInput, MessageDisplayInput, ModelSwitchInput,
    NotificationInput, PermissionDeniedInput, PermissionRequestInput, PostCompactInput,
    PostToolBatchInput, PostToolUseFailureInput, PostToolUseInput, PreCompactInput,
    PreToolUseInput, SetupInput, StopFailureInput, StopInput, SubagentContext, SubagentStartInput,
    SubagentStopInput, UserPromptExpansionInput, UserPromptSubmitInput,
};
pub use outputs::{
    CwdChangedHookSpecificOutput, ElicitationHookSpecificOutput,
    ElicitationResultHookSpecificOutput, FileChangedHookSpecificOutput,
    MessageDisplayHookSpecificOutput, NotificationHookSpecificOutput,
    PermissionDeniedHookSpecificOutput, PermissionRequestDecisionOutput,
    PermissionRequestHookSpecificOutput, PostModelSwitchHookSpecificOutput,
    PostToolBatchHookSpecificOutput, PostToolUseFailureHookSpecificOutput,
    PostToolUseHookSpecificOutput, PreModelSwitchHookSpecificOutput, PreToolUseHookSpecificOutput,
    SessionStartHookSpecificOutput, SetupHookSpecificOutput, StopHookSpecificOutput,
    SubagentStartHookSpecificOutput, SubagentStopHookSpecificOutput,
    UserPromptExpansionHookSpecificOutput, UserPromptSubmitHookSpecificOutput,
    WorktreeCreateHookSpecificOutput,
};

/// Unknown wire fields preserved verbatim through a decode/encode
/// round-trip, so a hook payload this crate does not model still crosses.
pub type HookExtras = serde_json::Map<String, serde_json::Value>;

/// Identifies which hook point a callback is registered for. Thirty event
/// kinds mirrored from the reference CLI, plus
/// `Unknown` as a fallback for forward-compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookKind {
    /// Before a tool is invoked.
    PreToolUse,
    /// After a tool completes successfully.
    PostToolUse,
    /// After a tool errors.
    PostToolUseFailure,
    /// Every user prompt (can rewrite or cancel).
    UserPromptSubmit,
    /// End of an assistant turn.
    Stop,
    /// End of a sub-agent turn.
    SubagentStop,
    /// Start of a sub-agent turn.
    SubagentStart,
    /// Before session compaction.
    PreCompact,
    /// After session compaction.
    PostCompact,
    /// Out-of-band notification to the caller.
    Notification,
    /// Permission request observation (distinct from `can_use_tool`).
    PermissionRequest,
    /// Worktree created (LLM called EnterWorktree, or claude spawned with --worktree).
    WorktreeCreate,
    /// Worktree removed (LLM called ExitWorktree, or claude session ended).
    WorktreeRemove,
    /// Session cwd changed (LLM entered/exited a worktree).
    CwdChanged,
    /// External file modification observed by claude's file-history watcher.
    FileChanged,
    /// Session lifecycle: init.
    SessionStart,
    /// Session lifecycle: end.
    SessionEnd,
    /// A model switch is about to happen.
    PreModelSwitch,
    /// A model switch completed.
    PostModelSwitch,
    /// A permission was denied.
    PermissionDenied,
    /// Session setup.
    Setup,
    /// The CLI asks the user for MCP elicitation input.
    Elicitation,
    /// The user answered an MCP elicitation request.
    ElicitationResult,
    /// A configuration file changed.
    ConfigChange,
    /// Memory/instructions files were loaded.
    InstructionsLoaded,
    /// A directory was added to the session.
    DirectoryAdded,
    /// An assistant message is being displayed.
    MessageDisplay,
    /// A batch of tool calls completed.
    PostToolBatch,
    /// The turn ended because of an API failure.
    StopFailure,
    /// A slash command or MCP prompt expanded.
    UserPromptExpansion,
    /// Fallback for hook events forge-sdk doesn't yet recognise.
    Unknown,
}

impl HookKind {
    /// Wire-name used by the `claude` binary.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::Stop => "Stop",
            Self::SubagentStop => "SubagentStop",
            Self::SubagentStart => "SubagentStart",
            Self::PreCompact => "PreCompact",
            Self::PostCompact => "PostCompact",
            Self::Notification => "Notification",
            Self::PermissionRequest => "PermissionRequest",
            Self::WorktreeCreate => "WorktreeCreate",
            Self::WorktreeRemove => "WorktreeRemove",
            Self::CwdChanged => "CwdChanged",
            Self::FileChanged => "FileChanged",
            Self::SessionStart => "SessionStart",
            Self::SessionEnd => "SessionEnd",
            Self::PreModelSwitch => "PreModelSwitch",
            Self::PostModelSwitch => "PostModelSwitch",
            Self::PermissionDenied => "PermissionDenied",
            Self::Setup => "Setup",
            Self::Elicitation => "Elicitation",
            Self::ElicitationResult => "ElicitationResult",
            Self::ConfigChange => "ConfigChange",
            Self::InstructionsLoaded => "InstructionsLoaded",
            Self::DirectoryAdded => "DirectoryAdded",
            Self::MessageDisplay => "MessageDisplay",
            Self::PostToolBatch => "PostToolBatch",
            Self::StopFailure => "StopFailure",
            Self::UserPromptExpansion => "UserPromptExpansion",
            Self::Unknown => "Unknown",
        }
    }

    /// Parse a wire-name back into the enum. Unknown strings fall through
    /// to `HookKind::Unknown` - forge-sdk is forward-compatible with new
    /// hook types Anthropic introduces between our parity checks.
    pub fn from_wire(s: &str) -> Self {
        match s {
            "PreToolUse" => Self::PreToolUse,
            "PostToolUse" => Self::PostToolUse,
            "PostToolUseFailure" => Self::PostToolUseFailure,
            "UserPromptSubmit" => Self::UserPromptSubmit,
            "Stop" => Self::Stop,
            "SubagentStop" => Self::SubagentStop,
            "SubagentStart" => Self::SubagentStart,
            "PreCompact" => Self::PreCompact,
            "PostCompact" => Self::PostCompact,
            "Notification" => Self::Notification,
            "PermissionRequest" => Self::PermissionRequest,
            "WorktreeCreate" => Self::WorktreeCreate,
            "WorktreeRemove" => Self::WorktreeRemove,
            "CwdChanged" => Self::CwdChanged,
            "FileChanged" => Self::FileChanged,
            "SessionStart" => Self::SessionStart,
            "SessionEnd" => Self::SessionEnd,
            "PreModelSwitch" => Self::PreModelSwitch,
            "PostModelSwitch" => Self::PostModelSwitch,
            "PermissionDenied" => Self::PermissionDenied,
            "Setup" => Self::Setup,
            "Elicitation" => Self::Elicitation,
            "ElicitationResult" => Self::ElicitationResult,
            "ConfigChange" => Self::ConfigChange,
            "InstructionsLoaded" => Self::InstructionsLoaded,
            "DirectoryAdded" => Self::DirectoryAdded,
            "MessageDisplay" => Self::MessageDisplay,
            "PostToolBatch" => Self::PostToolBatch,
            "StopFailure" => Self::StopFailure,
            "UserPromptExpansion" => Self::UserPromptExpansion,
            _ => Self::Unknown,
        }
    }
}

/// Context carried alongside every hook invocation.
#[derive(Debug, Clone)]
pub struct HookContext {
    /// Hook point being invoked.
    pub kind: HookKind,
    /// Tool name when applicable (`PreToolUse` / `PostToolUse`).
    pub tool_name: Option<String>,
    /// Session id.
    pub session_id: String,
    /// Tool-use id when the hook fired in a tool-use context
    /// (`PreToolUse`, `PostToolUse`). `None` for other hook kinds.
    pub tool_use_id: Option<String>,
}

#[cfg(test)]
mod hook_kind_extension_tests {
    use super::*;

    const ALL_KINDS: [(&str, HookKind); 30] = [
        ("PreToolUse", HookKind::PreToolUse),
        ("PostToolUse", HookKind::PostToolUse),
        ("PostToolUseFailure", HookKind::PostToolUseFailure),
        ("UserPromptSubmit", HookKind::UserPromptSubmit),
        ("Stop", HookKind::Stop),
        ("SubagentStop", HookKind::SubagentStop),
        ("SubagentStart", HookKind::SubagentStart),
        ("PreCompact", HookKind::PreCompact),
        ("PostCompact", HookKind::PostCompact),
        ("Notification", HookKind::Notification),
        ("PermissionRequest", HookKind::PermissionRequest),
        ("WorktreeCreate", HookKind::WorktreeCreate),
        ("WorktreeRemove", HookKind::WorktreeRemove),
        ("CwdChanged", HookKind::CwdChanged),
        ("FileChanged", HookKind::FileChanged),
        ("SessionStart", HookKind::SessionStart),
        ("SessionEnd", HookKind::SessionEnd),
        ("PreModelSwitch", HookKind::PreModelSwitch),
        ("PostModelSwitch", HookKind::PostModelSwitch),
        ("PermissionDenied", HookKind::PermissionDenied),
        ("Setup", HookKind::Setup),
        ("Elicitation", HookKind::Elicitation),
        ("ElicitationResult", HookKind::ElicitationResult),
        ("ConfigChange", HookKind::ConfigChange),
        ("InstructionsLoaded", HookKind::InstructionsLoaded),
        ("DirectoryAdded", HookKind::DirectoryAdded),
        ("MessageDisplay", HookKind::MessageDisplay),
        ("PostToolBatch", HookKind::PostToolBatch),
        ("StopFailure", HookKind::StopFailure),
        ("UserPromptExpansion", HookKind::UserPromptExpansion),
    ];

    #[test]
    fn every_event_name_round_trips() {
        for (wire, kind) in ALL_KINDS {
            assert_eq!(HookKind::from_wire(wire), kind, "{wire} parses");
            assert_eq!(kind.as_str(), wire, "{wire} renders");
        }
    }

    #[test]
    fn truly_unknown_still_routes_to_unknown() {
        assert_eq!(HookKind::from_wire("ThisIsNotARealEvent"), HookKind::Unknown);
        assert_eq!(HookKind::Unknown.as_str(), "Unknown");
    }

    #[test]
    fn cancelled_hook_response_without_exit_code_round_trips() {
        use crate::cli::messages::Message;

        let raw = serde_json::json!({
            "type": "system",
            "subtype": "hook_response",
            "hook_id": "h1",
            "hook_name": "Stop",
            "hook_event": "Stop",
            "outcome": "cancelled",
            "output": "",
            "stdout": "",
            "stderr": "",
            "uuid": "u1",
            "session_id": "s1",
        });
        let msg: Message = serde_json::from_value(raw.clone()).expect("cancelled hook decodes");
        let Message::HookResponse { exit_code, .. } = &msg else {
            panic!("expected HookResponse, got {msg:?}");
        };
        assert_eq!(*exit_code, None, "a cancelled hook has no exit code");
        let encoded = serde_json::to_value(&msg).expect("encode");
        assert!(
            encoded.get("exit_code").is_none(),
            "an absent exit code must not serialise: {encoded}"
        );
        assert_eq!(encoded, raw, "round-trip is identical");
    }

    #[test]
    fn stop_hook_summary_round_trips_with_and_without_tool_use_id() {
        use crate::cli::messages::Message;

        let with_id = serde_json::json!({
            "type": "system",
            "subtype": "stop_hook_summary",
            "hookCount": 1,
            "hookInfos": [{"command": "echo hi", "durationMs": 4}],
            "hookErrors": [],
            "hasOutput": true,
            "level": "suggestion",
            "preventedContinuation": false,
            "stopReason": "",
            "toolUseID": "toolu_1",
            "session_id": "session_0",
            "uuid": "u1",
        });
        let msg: Message = serde_json::from_value(with_id.clone()).expect("row with id decodes");
        let Message::StopHookSummary { tool_use_id, session_id, .. } = &msg else {
            panic!("expected StopHookSummary, got {msg:?}");
        };
        assert_eq!(tool_use_id.as_deref(), Some("toolu_1"));
        assert_eq!(session_id, "session_0");
        assert_eq!(serde_json::to_value(&msg).expect("encode"), with_id);

        let without_id = serde_json::json!({
            "type": "system",
            "subtype": "stop_hook_summary",
            "hookCount": 0,
            "hookInfos": [],
            "hookErrors": [],
            "hasOutput": false,
            "level": "suggestion",
            "preventedContinuation": false,
            "stopReason": "",
            "session_id": "session_0",
            "uuid": "u2",
        });
        let msg: Message =
            serde_json::from_value(without_id.clone()).expect("row without id decodes");
        let Message::StopHookSummary { tool_use_id, .. } = &msg else {
            panic!("expected StopHookSummary, got {msg:?}");
        };
        assert_eq!(*tool_use_id, None);
        let encoded = serde_json::to_value(&msg).expect("encode");
        assert!(
            encoded.get("toolUseID").is_none(),
            "an absent toolUseID must not serialise: {encoded}"
        );
        assert_eq!(encoded, without_id, "round-trip is identical");
    }
}
