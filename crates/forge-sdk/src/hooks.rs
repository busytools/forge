//! Hook callbacks - 10 hook kinds dispatched by opaque `callback_id`.
//!
//! SDK's `HookMatcher` / `HookContext` machinery. Callbacks
//! are registered at initialize time; the CLI emits `hook_callback`
//! `control_request`s with an opaque `callback_id` (minted by the SDK) plus
//! an `input` payload whose `hook_event_name` discriminates concrete types.
//!
//! Wire-shape data (`HookKind`, `HookContext`, all `*Input`/`*Output`
//! structs) lives in forge-primitives, re-exported here. The callback
//! machinery (`HookCallback` trait, `ErasedHookCallback`,
//! `Hooks`/`HooksBuilder` registry) stays SDK-side.

pub mod callback;
pub mod registry;

pub use callback::{ErasedHookCallback, HookCallback, HookDecision};
pub use forge_primitives::hooks::{
    BaseHookInput, HookContext, HookKind, NotificationInput, PermissionRequestInput,
    PostToolUseFailureInput, PostToolUseInput, PreCompactInput, PreToolUseHookSpecificOutput,
    PreToolUseInput, StopInput, SubagentContext, SubagentStartInput, SubagentStopInput,
    UserPromptSubmitHookSpecificOutput, UserPromptSubmitInput,
};
pub use registry::{Hooks, HooksBuilder};

#[cfg(test)]
mod tests_hooks_types {
    // Test-mod `use super::*;` brings the parent's full surface in; not every test consumes every item.
    #[allow(unused_imports)]
    use super::*;

    use crate::{
        BaseHookInput, HookDecision, HookKind, NotificationInput, PermissionRequestInput,
        PostToolUseFailureInput, PostToolUseInput, PreCompactInput, PreToolUseInput, StopInput,
        SubagentContext, SubagentStartInput, SubagentStopInput, UserPromptSubmitInput,
    };
    use serde_json::json;

    fn parse<T: serde::de::DeserializeOwned>(case: &str, raw: serde_json::Value) -> T {
        serde_json::from_value(raw)
            .unwrap_or_else(|error| panic!("{case}: the frame must parse: {error}"))
    }

    /// Every hook input type decodes the CLI's frame, including the
    /// optional fields the CLI omits on some hook kinds.
    #[test]
    fn base_hook_input_parses_required_fields() {
        type Case = (&'static str, serde_json::Value, fn(&str, serde_json::Value));
        let cases: [Case; 14] = [
            (
                "base_hook_input_parses_required_fields",
                json!({
                    "session_id": "sess-123",
                    "transcript_path": "/tmp/t.jsonl",
                    "cwd": "/home/u",
                    "permission_mode": "default"
                }),
                |case, raw| {
                    let base: BaseHookInput = parse(case, raw);
                    assert_eq!(base.session_id, "sess-123", "{case}: session_id");
                    assert_eq!(base.transcript_path, "/tmp/t.jsonl", "{case}: transcript_path");
                    assert_eq!(base.cwd, "/home/u", "{case}: cwd");
                    assert_eq!(
                        base.permission_mode.as_deref(),
                        Some("default"),
                        "{case}: permission_mode"
                    );
                },
            ),
            (
                // `permission_mode` is `NotRequired` upstream - must accept
                // frames that omit it.
                "base_hook_input_permission_mode_optional",
                json!({
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c"
                }),
                |case, raw| {
                    let base: BaseHookInput = parse(case, raw);
                    assert!(base.permission_mode.is_none(), "{case}: permission_mode");
                },
            ),
            (
                "pre_tool_use_input_carries_base_and_subagent_fields",
                json!({
                    "hook_event_name": "PreToolUse",
                    "session_id": "sess",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "permission_mode": "default",
                    "agent_id": "agent-1",
                    "agent_type": "general-purpose",
                    "tool_name": "Bash",
                    "tool_input": {"command": "echo hi"},
                    "tool_use_id": "toolu_1"
                }),
                |case, raw| {
                    let input: PreToolUseInput = parse(case, raw);
                    assert_eq!(input.base.session_id, "sess", "{case}: session_id");
                    assert_eq!(input.base.transcript_path, "/t", "{case}: transcript_path");
                    assert_eq!(input.base.cwd, "/c", "{case}: cwd");
                    assert_eq!(
                        input.subagent.agent_id.as_deref(),
                        Some("agent-1"),
                        "{case}: agent_id"
                    );
                    assert_eq!(
                        input.subagent.agent_type.as_deref(),
                        Some("general-purpose"),
                        "{case}: agent_type"
                    );
                    assert_eq!(input.tool_name, "Bash", "{case}: tool_name");
                    assert_eq!(input.tool_use_id, "toolu_1", "{case}: tool_use_id");
                },
            ),
            (
                // Main-thread hook fires with no agent_id/agent_type.
                "pre_tool_use_input_subagent_fields_optional",
                json!({
                    "hook_event_name": "PreToolUse",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "tool_name": "Bash",
                    "tool_input": {"command": "ls"},
                    "tool_use_id": "toolu_1"
                }),
                |case, raw| {
                    let input: PreToolUseInput = parse(case, raw);
                    assert!(input.subagent.agent_id.is_none(), "{case}: agent_id");
                    assert!(input.subagent.agent_type.is_none(), "{case}: agent_type");
                },
            ),
            (
                "post_tool_use_input_carries_tool_response_and_tool_use_id",
                json!({
                    "hook_event_name": "PostToolUse",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "tool_name": "Bash",
                    "tool_input": {"command": "ls"},
                    "tool_response": {"stdout": "a\nb\n"},
                    "tool_use_id": "toolu_9"
                }),
                |case, raw| {
                    let input: PostToolUseInput = parse(case, raw);
                    assert_eq!(input.tool_name, "Bash", "{case}: tool_name");
                    assert_eq!(input.tool_use_id, "toolu_9", "{case}: tool_use_id");
                    assert!(input.tool_response.get("stdout").is_some(), "{case}: tool_response");
                },
            ),
            (
                "user_prompt_submit_input_carries_base_and_prompt",
                json!({
                    "hook_event_name": "UserPromptSubmit",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "prompt": "hi there"
                }),
                |case, raw| {
                    let input: UserPromptSubmitInput = parse(case, raw);
                    assert_eq!(input.prompt, "hi there", "{case}: prompt");
                    assert_eq!(input.base.session_id, "s", "{case}: session_id");
                },
            ),
            (
                // Upstream field is `stop_hook_active: bool`. forge-sdk previously modelled
                // `num_turns: u64`, which would drop on valid CLI frames.
                "stop_input_has_stop_hook_active_not_num_turns",
                json!({
                    "hook_event_name": "Stop",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "stop_hook_active": true
                }),
                |case, raw| {
                    let input: StopInput = parse(case, raw);
                    assert!(input.stop_hook_active, "{case}: stop_hook_active");
                },
            ),
            (
                "subagent_stop_input_carries_agent_metadata",
                json!({
                    "hook_event_name": "SubagentStop",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "stop_hook_active": false,
                    "agent_id": "agent-1",
                    "agent_transcript_path": "/tmp/agent-1.jsonl",
                    "agent_type": "code-reviewer"
                }),
                |case, raw| {
                    let input: SubagentStopInput = parse(case, raw);
                    assert!(!input.stop_hook_active, "{case}: stop_hook_active");
                    assert_eq!(input.agent_id, "agent-1", "{case}: agent_id");
                    assert_eq!(
                        input.agent_transcript_path, "/tmp/agent-1.jsonl",
                        "{case}: agent_transcript_path"
                    );
                    assert_eq!(input.agent_type, "code-reviewer", "{case}: agent_type");
                },
            ),
            (
                "pre_compact_input_has_trigger_and_custom_instructions",
                json!({
                    "hook_event_name": "PreCompact",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "trigger": "auto",
                    "custom_instructions": null
                }),
                |case, raw| {
                    let input: PreCompactInput = parse(case, raw);
                    assert_eq!(input.trigger, "auto", "{case}: trigger");
                    assert!(input.custom_instructions.is_none(), "{case}: custom_instructions");
                },
            ),
            (
                "post_tool_use_failure_input_carries_error_field",
                json!({
                    "hook_event_name": "PostToolUseFailure",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "tool_name": "Bash",
                    "tool_input": {"command": "false"},
                    "tool_use_id": "toolu_x",
                    "error": "exit 1",
                    "is_interrupt": false
                }),
                |case, raw| {
                    let input: PostToolUseFailureInput = parse(case, raw);
                    assert_eq!(input.error, "exit 1", "{case}: error");
                    assert_eq!(input.is_interrupt, Some(false), "{case}: is_interrupt");
                    assert_eq!(input.tool_use_id, "toolu_x", "{case}: tool_use_id");
                },
            ),
            (
                // `is_interrupt` is NotRequired upstream - absent frame must parse.
                "post_tool_use_failure_input_is_interrupt_optional",
                json!({
                    "hook_event_name": "PostToolUseFailure",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "tool_name": "Bash",
                    "tool_input": {"command": "false"},
                    "tool_use_id": "toolu_x",
                    "error": "boom"
                }),
                |case, raw| {
                    let input: PostToolUseFailureInput = parse(case, raw);
                    assert!(input.is_interrupt.is_none(), "{case}: is_interrupt");
                },
            ),
            (
                "notification_input_parses",
                json!({
                    "hook_event_name": "Notification",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "message": "Tool needs approval",
                    "title": "Permission",
                    "notification_type": "permission_request"
                }),
                |case, raw| {
                    let input: NotificationInput = parse(case, raw);
                    assert_eq!(input.message, "Tool needs approval", "{case}: message");
                    assert_eq!(input.title.as_deref(), Some("Permission"), "{case}: title");
                    assert_eq!(
                        input.notification_type, "permission_request",
                        "{case}: notification_type"
                    );
                },
            ),
            (
                "subagent_start_input_parses",
                json!({
                    "hook_event_name": "SubagentStart",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "agent_id": "agent-1",
                    "agent_type": "code-reviewer"
                }),
                |case, raw| {
                    let input: SubagentStartInput = parse(case, raw);
                    assert_eq!(input.agent_id, "agent-1", "{case}: agent_id");
                    assert_eq!(input.agent_type, "code-reviewer", "{case}: agent_type");
                },
            ),
            (
                "permission_request_input_parses",
                json!({
                    "hook_event_name": "PermissionRequest",
                    "session_id": "s",
                    "transcript_path": "/t",
                    "cwd": "/c",
                    "tool_name": "Bash",
                    "tool_input": {"command": "rm -rf /"},
                    "permission_suggestions": [{"behavior":"ask"}]
                }),
                |case, raw| {
                    let input: PermissionRequestInput = parse(case, raw);
                    assert_eq!(input.tool_name, "Bash", "{case}: tool_name");
                    assert_eq!(
                        input.permission_suggestions.as_ref().map(Vec::len),
                        Some(1),
                        "{case}: permission_suggestions"
                    );
                },
            ),
        ];
        for (case, raw, check) in cases {
            check(case, raw);
        }
    }

    #[test]
    fn subagent_context_round_trips() {
        let ctx = SubagentContext { agent_id: Some("a".into()), agent_type: Some("t".into()) };
        let v = serde_json::to_value(&ctx).expect("serialise");
        assert_eq!(v, json!({"agent_id": "a", "agent_type": "t"}));
        // None fields must not be emitted so flatten stays minimal.
        let empty = SubagentContext::default();
        let v2 = serde_json::to_value(empty).expect("serialise");
        assert_eq!(v2, json!({}));
    }

    #[test]
    fn hook_decision_allow() {
        let d = HookDecision::allow();
        assert!(d.is_allow());

        let d = HookDecision::deny("no go");
        assert!(!d.is_allow());
        assert_eq!(d.reason(), Some("no go"));

        let d = HookDecision::replace_input(json!({"command": "echo safe"}));
        assert!(d.is_allow());
        assert!(d.updated_input().is_some());

        let d = HookDecision::defer(Some(5000));
        assert!(d.is_deferred());
        assert_eq!(d.defer_timeout_ms(), Some(5000));
        // Allow / deny predicates don't apply to deferred hooks - is_allow
        // is still true (no `decision: block` is emitted), but no updated
        // input should surface.
        assert!(d.is_allow());
        assert!(d.updated_input().is_none());
        assert!(d.reason().is_none());

        let d = HookDecision::defer(None);
        assert!(d.is_deferred());
        assert!(d.defer_timeout_ms().is_none());
    }

    #[test]
    fn hook_kind_discriminants_cover_all_variants_plus_unknown() {
        for (kind, wire) in [
            (HookKind::PreToolUse, "PreToolUse"),
            (HookKind::PostToolUse, "PostToolUse"),
            (HookKind::PostToolUseFailure, "PostToolUseFailure"),
            (HookKind::UserPromptSubmit, "UserPromptSubmit"),
            (HookKind::Stop, "Stop"),
            (HookKind::SubagentStop, "SubagentStop"),
            (HookKind::SubagentStart, "SubagentStart"),
            (HookKind::PreCompact, "PreCompact"),
            (HookKind::Notification, "Notification"),
            (HookKind::PermissionRequest, "PermissionRequest"),
            (HookKind::WorktreeCreate, "WorktreeCreate"),
            (HookKind::WorktreeRemove, "WorktreeRemove"),
            (HookKind::CwdChanged, "CwdChanged"),
            (HookKind::FileChanged, "FileChanged"),
            (HookKind::SessionStart, "SessionStart"),
            (HookKind::SessionEnd, "SessionEnd"),
        ] {
            assert_eq!(kind.as_str(), wire, "HookKind::as_str for {wire}");
            assert_eq!(HookKind::from_wire(wire), kind, "HookKind::from_wire({wire})");
        }
        assert_eq!(HookKind::Unknown.as_str(), "Unknown");
        assert_eq!(HookKind::from_wire("BrandNewKind"), HookKind::Unknown);
    }
}
