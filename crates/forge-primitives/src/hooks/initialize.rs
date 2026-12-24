//! The `hooks` field of the `initialize` `control_request`.
//!
//! The CLI matches each hook callback by the event wire name and, where an
//! event takes one, a tool-name matcher. Each entry carries the opaque
//! `hookCallbackIds` the SDK minted at initialize time and the per-matcher
//! timeout the CLI applies to the callback reply.

use std::collections::BTreeMap;

use serde::Serialize;

/// Timeout (seconds) emitted per hook matcher when no override is set.
/// Raised from the CLI's per-matcher default of 30 so a hook response
/// already written by forge survives a CLI stdin pump wedged on an inline
/// `get_context_usage` computation.
pub const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 120;

/// The `hooks` field of the `initialize` `control_request`: the CLI's
/// hook event wire names each mapped to that event's matcher entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct HookInitializePayload {
    /// Per-event entries keyed by the hook event wire name (`PreToolUse`,
    /// `Stop`, …). A `BTreeMap` keeps the serialized key order deterministic.
    pub events: BTreeMap<String, Vec<HookInitializeEntry>>,
}

/// One matcher group under a hook event in the `initialize` `hooks` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookInitializeEntry {
    /// Tool-name glob the CLI matches for this entry, omitted when the
    /// hook is not scoped to a matcher.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    /// Opaque callback ids minted by the SDK for this event and matcher.
    pub hook_callback_ids: Vec<String>,
    /// Seconds the CLI waits on each callback's reply before cancelling it.
    pub timeout: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_serialises_with_the_initialize_wire_keys() {
        let mut events = BTreeMap::new();
        events.insert(
            "PreToolUse".to_string(),
            vec![HookInitializeEntry {
                matcher: Some("*".to_string()),
                hook_callback_ids: vec!["hook_0".to_string()],
                timeout: DEFAULT_HOOK_TIMEOUT_SECS,
            }],
        );
        events.insert(
            "Stop".to_string(),
            vec![HookInitializeEntry {
                matcher: None,
                hook_callback_ids: vec!["hook_1".to_string()],
                timeout: 60,
            }],
        );
        let payload = HookInitializePayload { events };
        let raw = serde_json::to_value(&payload).expect("serialise");
        assert_eq!(
            raw,
            serde_json::json!({
                "PreToolUse": [{
                    "matcher": "*",
                    "hookCallbackIds": ["hook_0"],
                    "timeout": 120
                }],
                "Stop": [{
                    "hookCallbackIds": ["hook_1"],
                    "timeout": 60
                }]
            })
        );
        let stop = &raw["Stop"][0];
        assert!(stop.get("matcher").is_none(), "an unscoped hook omits `matcher`");
    }
}
