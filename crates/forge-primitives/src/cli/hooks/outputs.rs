//! `hookSpecificOutput` typed wrappers for every hook kind the reference
//! accepts a structured answer for.
//!
//! Each carries a zero-sized `event_name` field that serde always emits
//! as the correct `hookEventName` string, so the discriminator is present
//! however the wrapper is serialised.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{HookExtras, HookKind};

/// Tag ZST helpers that serialise as a fixed `hookEventName` string and
/// ignore the actual value on the way back in. One ZST per event kind keeps
/// the wrapper structs `Default`, `Clone`, and roundtrip-safe without
/// requiring nightly-only const-generic string parameters.
macro_rules! declare_event_name_tag {
    ($name:ident, $tag:literal) => {
        #[doc = concat!("Zero-sized tag that always serialises as `\"", $tag, "\"`.")]
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
        pub struct $name;

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
                ser.serialize_str($tag)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
                let _ = String::deserialize(de)?;
                Ok(Self)
            }
        }
    };
}

declare_event_name_tag!(PreToolUseTag, "PreToolUse");
declare_event_name_tag!(UserPromptSubmitTag, "UserPromptSubmit");
declare_event_name_tag!(UserPromptExpansionTag, "UserPromptExpansion");
declare_event_name_tag!(SessionStartTag, "SessionStart");
declare_event_name_tag!(SetupTag, "Setup");
declare_event_name_tag!(PreModelSwitchTag, "PreModelSwitch");
declare_event_name_tag!(PostModelSwitchTag, "PostModelSwitch");
declare_event_name_tag!(SubagentStartTag, "SubagentStart");
declare_event_name_tag!(PostToolUseTag, "PostToolUse");
declare_event_name_tag!(PostToolUseFailureTag, "PostToolUseFailure");
declare_event_name_tag!(PostToolBatchTag, "PostToolBatch");
declare_event_name_tag!(StopTag, "Stop");
declare_event_name_tag!(SubagentStopTag, "SubagentStop");
declare_event_name_tag!(PermissionDeniedTag, "PermissionDenied");
declare_event_name_tag!(NotificationTag, "Notification");
declare_event_name_tag!(PermissionRequestTag, "PermissionRequest");
declare_event_name_tag!(ElicitationTag, "Elicitation");
declare_event_name_tag!(ElicitationResultTag, "ElicitationResult");
declare_event_name_tag!(CwdChangedTag, "CwdChanged");
declare_event_name_tag!(FileChangedTag, "FileChanged");
declare_event_name_tag!(WorktreeCreateTag, "WorktreeCreate");
declare_event_name_tag!(MessageDisplayTag, "MessageDisplay");

/// `hookSpecificOutput` shape for `PreToolUse` hook responses.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreToolUseHookSpecificOutput {
    /// Fixed `"PreToolUse"` discriminator on the wire.
    #[serde(rename = "hookEventName", default)]
    pub event_name: PreToolUseTag,
    /// `allow`, `deny`, `ask` or `defer`.
    #[serde(default, rename = "permissionDecision", skip_serializing_if = "Option::is_none")]
    pub permission_decision: Option<String>,
    /// Reason carried with `permissionDecision`.
    #[serde(default, rename = "permissionDecisionReason", skip_serializing_if = "Option::is_none")]
    pub permission_decision_reason: Option<String>,
    /// Substitute input the tool should run with instead of the proposed one.
    #[serde(default, rename = "updatedInput", skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<Value>,
    /// Context injected alongside the tool call.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `UserPromptSubmit`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserPromptSubmitHookSpecificOutput {
    /// Fixed `"UserPromptSubmit"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: UserPromptSubmitTag,
    /// Out-of-band context to inject alongside the submitted prompt.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Session title the hook proposes.
    #[serde(default, rename = "sessionTitle", skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    /// Whether to omit the original prompt from the turn.
    #[serde(default, rename = "suppressOriginalPrompt", skip_serializing_if = "Option::is_none")]
    pub suppress_original_prompt: Option<bool>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `UserPromptExpansion`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserPromptExpansionHookSpecificOutput {
    /// Fixed `"UserPromptExpansion"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: UserPromptExpansionTag,
    /// Out-of-band context.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Whether to omit the original prompt from the turn.
    #[serde(default, rename = "suppressOriginalPrompt", skip_serializing_if = "Option::is_none")]
    pub suppress_original_prompt: Option<bool>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `SessionStart`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionStartHookSpecificOutput {
    /// Fixed `"SessionStart"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: SessionStartTag,
    /// Context injected at session start.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// First user message the hook suggests.
    #[serde(default, rename = "initialUserMessage", skip_serializing_if = "Option::is_none")]
    pub initial_user_message: Option<String>,
    /// Session title the hook proposes.
    #[serde(default, rename = "sessionTitle", skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    /// Paths the session should watch for changes.
    #[serde(default, rename = "watchPaths", skip_serializing_if = "Option::is_none")]
    pub watch_paths: Option<Vec<String>>,
    /// Whether skills should be reloaded.
    #[serde(default, rename = "reloadSkills", skip_serializing_if = "Option::is_none")]
    pub reload_skills: Option<bool>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `Setup`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetupHookSpecificOutput {
    /// Fixed `"Setup"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: SetupTag,
    /// Context injected during setup.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `PreModelSwitch`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreModelSwitchHookSpecificOutput {
    /// Fixed `"PreModelSwitch"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: PreModelSwitchTag,
    /// `allow`, `deny` or `ask`.
    #[serde(default, rename = "permissionDecision", skip_serializing_if = "Option::is_none")]
    pub permission_decision: Option<String>,
    /// Reason carried with `permissionDecision`.
    #[serde(default, rename = "permissionDecisionReason", skip_serializing_if = "Option::is_none")]
    pub permission_decision_reason: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `PostModelSwitch`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PostModelSwitchHookSpecificOutput {
    /// Fixed `"PostModelSwitch"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: PostModelSwitchTag,
    /// Context injected after the switch.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `SubagentStart`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubagentStartHookSpecificOutput {
    /// Fixed `"SubagentStart"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: SubagentStartTag,
    /// Context injected into the sub-agent.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `PostToolUse`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PostToolUseHookSpecificOutput {
    /// Fixed `"PostToolUse"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: PostToolUseTag,
    /// Context injected after the tool call.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Classifier context carried with the answer.
    #[serde(default, rename = "classifierContext", skip_serializing_if = "Option::is_none")]
    pub classifier_context: Option<String>,
    /// Substitute tool output.
    #[serde(default, rename = "updatedToolOutput", skip_serializing_if = "Option::is_none")]
    pub updated_tool_output: Option<Value>,
    /// Substitute MCP tool output.
    #[serde(default, rename = "updatedMCPToolOutput", skip_serializing_if = "Option::is_none")]
    pub updated_mcp_tool_output: Option<Value>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `PostToolUseFailure`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PostToolUseFailureHookSpecificOutput {
    /// Fixed `"PostToolUseFailure"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: PostToolUseFailureTag,
    /// Context injected after the failed tool call.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `PostToolBatch`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PostToolBatchHookSpecificOutput {
    /// Fixed `"PostToolBatch"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: PostToolBatchTag,
    /// Context injected after the batch.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `Stop`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StopHookSpecificOutput {
    /// Fixed `"Stop"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: StopTag,
    /// Context injected at the stop.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `SubagentStop`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubagentStopHookSpecificOutput {
    /// Fixed `"SubagentStop"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: SubagentStopTag,
    /// Context injected at the sub-agent stop.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `PermissionDenied`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionDeniedHookSpecificOutput {
    /// Fixed `"PermissionDenied"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: PermissionDeniedTag,
    /// Whether the denied call should be retried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<bool>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `Notification`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotificationHookSpecificOutput {
    /// Fixed `"Notification"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: NotificationTag,
    /// Context injected with the notification.
    #[serde(default, rename = "additionalContext", skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// One `PermissionRequest` hook's `hookSpecificOutput.decision` object.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionRequestDecisionOutput {
    /// `allow` or `deny`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior: Option<String>,
    /// Substitute input for an allow.
    #[serde(default, rename = "updatedInput", skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<Value>,
    /// Permission updates for an allow.
    #[serde(default, rename = "updatedPermissions", skip_serializing_if = "Option::is_none")]
    pub updated_permissions: Option<Vec<Value>>,
    /// Message carried with a deny.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Whether a deny interrupts the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt: Option<bool>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `PermissionRequest`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionRequestHookSpecificOutput {
    /// Fixed `"PermissionRequest"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: PermissionRequestTag,
    /// The allow/deny decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<PermissionRequestDecisionOutput>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `Elicitation`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ElicitationHookSpecificOutput {
    /// Fixed `"Elicitation"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: ElicitationTag,
    /// `accept`, `decline` or `cancel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Submitted content (string or object).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `ElicitationResult`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ElicitationResultHookSpecificOutput {
    /// Fixed `"ElicitationResult"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: ElicitationResultTag,
    /// `accept`, `decline` or `cancel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Submitted content (string or object).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `CwdChanged`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CwdChangedHookSpecificOutput {
    /// Fixed `"CwdChanged"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: CwdChangedTag,
    /// Paths the session should watch.
    #[serde(default, rename = "watchPaths", skip_serializing_if = "Option::is_none")]
    pub watch_paths: Option<Vec<String>>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `FileChanged`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileChangedHookSpecificOutput {
    /// Fixed `"FileChanged"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: FileChangedTag,
    /// Paths the session should watch.
    #[serde(default, rename = "watchPaths", skip_serializing_if = "Option::is_none")]
    pub watch_paths: Option<Vec<String>>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `WorktreeCreate`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorktreeCreateHookSpecificOutput {
    /// Fixed `"WorktreeCreate"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: WorktreeCreateTag,
    /// Path of the created worktree.
    #[serde(default, rename = "worktreePath", skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// `hookSpecificOutput` shape for `MessageDisplay`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageDisplayHookSpecificOutput {
    /// Fixed `"MessageDisplay"` discriminator.
    #[serde(rename = "hookEventName", default)]
    pub event_name: MessageDisplayTag,
    /// Substitute display content.
    #[serde(default, rename = "displayContent", skip_serializing_if = "Option::is_none")]
    pub display_content: Option<String>,
    /// Unknown wire fields preserved through a round-trip.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: HookExtras,
}

/// Encode a `replace_input` `forge_sdk::HookDecision` into a
/// `hookSpecificOutput` wrapper for the given hook kind.
///
/// Returns `None` when the hook kind has no wire field for an input
/// override (anything other than `PreToolUse` / `UserPromptSubmit`) or
/// when the supplied value doesn't match the wrapper's expected shape
/// (e.g. a non-string payload for `UserPromptSubmit`, whose wire struct
/// only carries `additionalContext: str`). Emits a `tracing::warn!` in
/// every drop path so misuse is visible rather than silent.
pub fn encode_updated_input_wrapper(kind: HookKind, updated: &Value) -> Option<Value> {
    match kind {
        HookKind::PreToolUse => {
            let typed = PreToolUseHookSpecificOutput {
                updated_input: Some(updated.clone()),
                ..Default::default()
            };
            serde_json::to_value(typed)
                .map_err(|e| {
                    tracing::warn!(
                        ?kind,
                        error = %e,
                        "PreToolUse hookSpecificOutput serialise failed; \
                         dropping updated_input"
                    );
                })
                .ok()
        }
        HookKind::UserPromptSubmit => {
            // Upstream `UserPromptSubmitHookSpecificOutput` only carries
            // `additionalContext: str`. If the caller hands us a JSON
            // string, forward it there; otherwise drop the payload and
            // warn - there is no wire field to land a structured
            // replacement.
            updated.as_str().map_or_else(
                || {
                    tracing::warn!(
                        ?kind,
                        "UserPromptSubmit replace_input expects a JSON string \
                         (used as additionalContext); dropping non-string payload"
                    );
                    None
                },
                |s| {
                    let typed = UserPromptSubmitHookSpecificOutput {
                        additional_context: Some(s.to_string()),
                        ..Default::default()
                    };
                    serde_json::to_value(typed)
                        .map_err(|e| {
                            tracing::warn!(
                                ?kind,
                                error = %e,
                                "UserPromptSubmit hookSpecificOutput serialise failed; \
                                 dropping updated_input"
                            );
                        })
                        .ok()
                },
            )
        }
        _ => {
            tracing::warn!(
                ?kind,
                "hook returned updated_input but hook kind doesn't support it; ignoring"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests_hooks_specific_output {
    // Test-mod `use super::*;` brings the parent's full surface in; not every test consumes every item.
    #[allow(unused_imports)]
    use super::*;

    use crate::cli::hooks::{PreToolUseHookSpecificOutput, UserPromptSubmitHookSpecificOutput};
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
    fn pre_tool_use_hook_specific_output_serialises_with_updated_input() {
        let out = PreToolUseHookSpecificOutput {
            updated_input: Some(json!({"command": "echo safe"})),
            ..Default::default()
        };
        let v = serde_json::to_value(&out).expect("serialise");
        assert_eq!(v["hookEventName"], "PreToolUse");
        assert_eq!(v["updatedInput"], json!({"command": "echo safe"}));

        let v = serde_json::to_value(PreToolUseHookSpecificOutput::default()).expect("serialise");
        assert_eq!(v["hookEventName"], "PreToolUse");
        assert!(v.get("updatedInput").is_none(), "None-valued fields must not serialise");

        let out = UserPromptSubmitHookSpecificOutput {
            additional_context: Some("context to inject".into()),
            ..Default::default()
        };
        let v = serde_json::to_value(&out).expect("serialise");
        assert_eq!(v["hookEventName"], "UserPromptSubmit");
        assert_eq!(v["additionalContext"], "context to inject");
    }

    #[test]
    fn every_hook_specific_output_variant_round_trips_its_wire_shape() {
        round_trips::<PreToolUseHookSpecificOutput>(
            "PreToolUse",
            json!({
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "no",
                "updatedInput": {"command": "echo safe"},
                "additionalContext": "ctx",
            }),
        );
        round_trips::<UserPromptSubmitHookSpecificOutput>(
            "UserPromptSubmit",
            json!({
                "hookEventName": "UserPromptSubmit",
                "additionalContext": "ctx",
                "sessionTitle": "title",
                "suppressOriginalPrompt": true,
            }),
        );
        round_trips::<UserPromptExpansionHookSpecificOutput>(
            "UserPromptExpansion",
            json!({
                "hookEventName": "UserPromptExpansion",
                "additionalContext": "ctx",
                "suppressOriginalPrompt": false,
            }),
        );
        round_trips::<SessionStartHookSpecificOutput>(
            "SessionStart",
            json!({
                "hookEventName": "SessionStart",
                "additionalContext": "ctx",
                "initialUserMessage": "hi",
                "sessionTitle": "title",
                "watchPaths": ["/a", "/b"],
                "reloadSkills": true,
            }),
        );
        round_trips::<SetupHookSpecificOutput>(
            "Setup",
            json!({"hookEventName": "Setup", "additionalContext": "ctx"}),
        );
        round_trips::<PreModelSwitchHookSpecificOutput>(
            "PreModelSwitch",
            json!({
                "hookEventName": "PreModelSwitch",
                "permissionDecision": "ask",
                "permissionDecisionReason": "why",
            }),
        );
        round_trips::<PostModelSwitchHookSpecificOutput>(
            "PostModelSwitch",
            json!({"hookEventName": "PostModelSwitch", "additionalContext": "ctx"}),
        );
        round_trips::<SubagentStartHookSpecificOutput>(
            "SubagentStart",
            json!({"hookEventName": "SubagentStart", "additionalContext": "ctx"}),
        );
        round_trips::<PostToolUseHookSpecificOutput>(
            "PostToolUse",
            json!({
                "hookEventName": "PostToolUse",
                "additionalContext": "ctx",
                "classifierContext": "class",
                "updatedToolOutput": {"stdout": "ok"},
                "updatedMCPToolOutput": "ok",
            }),
        );
        round_trips::<PostToolUseFailureHookSpecificOutput>(
            "PostToolUseFailure",
            json!({"hookEventName": "PostToolUseFailure", "additionalContext": "ctx"}),
        );
        round_trips::<PostToolBatchHookSpecificOutput>(
            "PostToolBatch",
            json!({"hookEventName": "PostToolBatch", "additionalContext": "ctx"}),
        );
        round_trips::<StopHookSpecificOutput>(
            "Stop",
            json!({"hookEventName": "Stop", "additionalContext": "ctx"}),
        );
        round_trips::<SubagentStopHookSpecificOutput>(
            "SubagentStop",
            json!({"hookEventName": "SubagentStop", "additionalContext": "ctx"}),
        );
        round_trips::<PermissionDeniedHookSpecificOutput>(
            "PermissionDenied",
            json!({"hookEventName": "PermissionDenied", "retry": true}),
        );
        round_trips::<NotificationHookSpecificOutput>(
            "Notification",
            json!({"hookEventName": "Notification", "additionalContext": "ctx"}),
        );
        round_trips::<PermissionRequestHookSpecificOutput>(
            "PermissionRequest",
            json!({
                "hookEventName": "PermissionRequest",
                "decision": {
                    "behavior": "allow",
                    "updatedInput": {"command": "ls"},
                    "updatedPermissions": [{"type": "addRules"}],
                },
            }),
        );
        round_trips::<PermissionRequestHookSpecificOutput>(
            "PermissionRequest deny",
            json!({
                "hookEventName": "PermissionRequest",
                "decision": {"behavior": "deny", "message": "no", "interrupt": true},
            }),
        );
        round_trips::<ElicitationHookSpecificOutput>(
            "Elicitation",
            json!({
                "hookEventName": "Elicitation",
                "action": "accept",
                "content": {"answer": "yes"},
            }),
        );
        round_trips::<ElicitationResultHookSpecificOutput>(
            "ElicitationResult",
            json!({"hookEventName": "ElicitationResult", "action": "cancel"}),
        );
        round_trips::<CwdChangedHookSpecificOutput>(
            "CwdChanged",
            json!({"hookEventName": "CwdChanged", "watchPaths": ["/a"]}),
        );
        round_trips::<FileChangedHookSpecificOutput>(
            "FileChanged",
            json!({"hookEventName": "FileChanged", "watchPaths": ["/b"]}),
        );
        round_trips::<WorktreeCreateHookSpecificOutput>(
            "WorktreeCreate",
            json!({"hookEventName": "WorktreeCreate", "worktreePath": "/wt"}),
        );
        round_trips::<MessageDisplayHookSpecificOutput>(
            "MessageDisplay",
            json!({"hookEventName": "MessageDisplay", "displayContent": "shown"}),
        );
    }
}
