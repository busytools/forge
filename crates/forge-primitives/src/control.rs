//! Control-protocol messages exchanged over the main stream-json stdio channel.
//!
//! These carry out-of-band requests that the SDK must answer synchronously,
//! such as permission checks (`can_use_tool`). The shapes here mirror what
//! the CLI emits on that channel, observed rather than specified.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A control request emitted by the `claude` binary. The SDK must respond
/// with a matching [`ControlResponse`] carrying the same `request_id`.
///
/// `request_id` is optional on the reference wire: the port tolerates a
/// request that carries none, so this decodes one rather than calling it
/// malformed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlRequest {
    /// Fixed discriminant `"control_request"`.
    #[serde(rename = "type")]
    pub ty: ControlRequestType,
    /// Opaque id correlating request to response. Absent on some
    /// reference-emitted frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The request body.
    pub request: ControlRequestKind,
}

/// The MCP server serving a tool, as the `can_use_tool` request attributes
/// it: `{ "name": ..., "source": ... }`. `source` is an open string set
/// (`sdk`, `plugin`, `user`, `project`, `local`, `dynamic`, `managed`,
/// `enterprise`, `claudeai`, `agent`, ...), kept verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerAttribution {
    /// The server's config key.
    pub name: String,
    /// Where the server is configured from.
    pub source: String,
}

/// The discriminant type for [`ControlRequest`]. Always `"control_request"`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ControlRequestType {
    /// The only current variant.
    ControlRequest,
}

/// Enumerates the kinds of control requests we handle.
///
/// `Unknown` is the forward-compat catch-all - any `subtype` the CLI
/// ships that forge-sdk doesn't yet model lands here with the full
/// payload captured. The dispatcher responds with a `control_response`
/// error (since we have no handler) and logs a `tracing::warn!` so
/// callers notice drift.
/// The `CanUseTool` arm mirrors the reference's flat `can_use_tool` request
/// (every wire field as its own named field for exhaustive matching). Its
/// serialization order matches the reference CLI's measured emission for the
/// fields the reference emits; `title` (placed after `display_name`) and
/// `agent_id` (placed after `tool_use_id`) are unmeasured placement choices
/// kept for decode compatibility. A request is decoded once per ask, so the
/// byte gap between arms is not paid in any loop; boxing a field would add
/// an allocation per permission ask.
#[expect(
    clippy::large_enum_variant,
    reason = "the CanUseTool arm models the flat wire request, decoded once per ask"
)]
#[derive(Debug, Clone)]
pub enum ControlRequestKind {
    /// A permission check for a tool call.
    CanUseTool {
        /// Tool name the model wants to invoke.
        tool_name: String,
        /// The MCP server serving an `mcp__*` tool, when applicable.
        mcp_server: Option<McpServerAttribution>,
        /// Display name for the tool call (often a humanised tool name). The
        /// reference always emits it, so a caller building a reference-shaped
        /// request must set `Some`; the field stays `Option<String>` to
        /// tolerate malformed frames on decode.
        display_name: Option<String>,
        /// Short title the CLI suggests for the prompt
        /// (e.g. `"Run tests"`).
        title: Option<String>,
        /// The JSON input the model generated.
        input: Value,
        /// Long-form description the CLI surfaces in the prompt body.
        description: Option<String>,
        /// Permission-suggestion hints from the binary. `None` omits the
        /// wire key; `Some(list)` emits it even when the list is empty.
        permission_suggestions: Option<Vec<Value>>,
        /// Path blocked by workspace sandboxing, when applicable.
        blocked_path: Option<String>,
        /// Free-form reason the CLI surfaced for why human review is
        /// needed (e.g. `"workspace not yet trusted"`).
        decision_reason: Option<String>,
        /// Structured discriminator for why the ask escalated
        /// (e.g. `"safetyCheck"`, `"rule"`, `"subcommandResults"`).
        decision_reason_type: Option<String>,
        /// Closed-set code a host can act on beside `decision_reason_type`
        /// (e.g. `"outside_reads_blocked"`).
        decision_reason_code: Option<String>,
        /// Whether a safety check may be classifier-approved. Absent when
        /// no safety check is involved.
        classifier_approvable: Option<bool>,
        /// The bare ask rule that forced the prompt, when applicable.
        matched_ask_rule: Option<Value>,
        /// Identifier of this tool-use (required; string).
        tool_use_id: String,
        /// Agent identifier when this is a sub-agent request.
        agent_id: Option<String>,
        /// True for an MCP tool whose `_meta` requires user interaction.
        suppress_always_allow_rule: Option<bool>,
        /// True when one-tap Approve/Deny must not be offered.
        requires_user_interaction: Option<bool>,
    },
    /// A host-native tool invocation. The host answers with a
    /// `control_response` whose `response` body is a
    /// [`crate::host_tools::HostToolReply`].
    HostToolCall {
        /// Tool name the model wants to invoke.
        name: String,
        /// The JSON input the model generated; `{}` when the request carried
        /// none.
        input: Value,
        /// Identifier of this tool-use, when the request carries one.
        tool_use_id: Option<String>,
    },
    /// Hook callback invocation. `callback_id` was registered at connect
    /// time via the `initialize` `control_request`. See Plan 3 hooks section.
    HookCallback {
        /// Opaque id assigned by forge at initialize time.
        callback_id: String,
        /// Hook-specific payload; includes `hook_event_name` to discriminate.
        input: Value,
        /// Tool-use id when the hook fired in a tool-use context.
        tool_use_id: Option<String>,
    },
    /// Forward-compat fallback for `subtype` values forge-sdk doesn't
    /// recognise. The dispatcher responds with an error (since no handler
    /// is registered) and logs a warning. This prevents an unknown CLI
    /// subtype from panicking the session.
    Unknown {
        /// The unrecognised `subtype` value.
        subtype: String,
        /// Full request JSON including `request` body.
        raw: Value,
    },
}

impl Serialize for ControlRequestKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Self::CanUseTool {
                tool_name,
                mcp_server,
                display_name,
                title,
                input,
                description,
                permission_suggestions,
                blocked_path,
                decision_reason,
                decision_reason_type,
                decision_reason_code,
                classifier_approvable,
                matched_ask_rule,
                tool_use_id,
                agent_id,
                suppress_always_allow_rule,
                requires_user_interaction,
            } => {
                // The key order matches the reference CLI's measured
                // `can_use_tool` emission for the fields the reference
                // emits: subtype, tool_name, [mcp_server], display_name,
                // input, [description], [permission_suggestions],
                // [blocked_path], [decision_reason], [decision_reason_type],
                // [decision_reason_code], [classifier_approvable],
                // [matched_ask_rule], tool_use_id,
                // [suppress_always_allow_rule], [requires_user_interaction].
                // `title` (after display_name) and `agent_id` (after
                // tool_use_id) are unmeasured placement choices kept for
                // decode compatibility.
                let mut field_count = 4;
                for present in [
                    mcp_server.is_some(),
                    display_name.is_some(),
                    title.is_some(),
                    description.is_some(),
                    permission_suggestions.is_some(),
                    blocked_path.is_some(),
                    decision_reason.is_some(),
                    decision_reason_type.is_some(),
                    decision_reason_code.is_some(),
                    classifier_approvable.is_some(),
                    matched_ask_rule.as_ref().is_some_and(|v| !v.is_null()),
                    agent_id.is_some(),
                    suppress_always_allow_rule.is_some(),
                    requires_user_interaction.is_some(),
                ] {
                    if present {
                        field_count += 1;
                    }
                }
                let mut map = serializer.serialize_map(Some(field_count))?;
                map.serialize_entry("subtype", "can_use_tool")?;
                map.serialize_entry("tool_name", tool_name)?;
                if let Some(server) = mcp_server {
                    map.serialize_entry("mcp_server", server)?;
                }
                if let Some(dn) = display_name {
                    map.serialize_entry("display_name", dn)?;
                }
                if let Some(t) = title {
                    map.serialize_entry("title", t)?;
                }
                map.serialize_entry("input", input)?;
                if let Some(d) = description {
                    map.serialize_entry("description", d)?;
                }
                if let Some(suggestions) = permission_suggestions {
                    map.serialize_entry("permission_suggestions", suggestions)?;
                }
                if let Some(bp) = blocked_path {
                    map.serialize_entry("blocked_path", bp)?;
                }
                if let Some(dr) = decision_reason {
                    map.serialize_entry("decision_reason", dr)?;
                }
                if let Some(kind) = decision_reason_type {
                    map.serialize_entry("decision_reason_type", kind)?;
                }
                if let Some(code) = decision_reason_code {
                    map.serialize_entry("decision_reason_code", code)?;
                }
                if let Some(flag) = classifier_approvable {
                    map.serialize_entry("classifier_approvable", flag)?;
                }
                if let Some(rule) = matched_ask_rule
                    && !rule.is_null()
                {
                    map.serialize_entry("matched_ask_rule", rule)?;
                }
                map.serialize_entry("tool_use_id", tool_use_id)?;
                if let Some(aid) = agent_id {
                    map.serialize_entry("agent_id", aid)?;
                }
                if let Some(flag) = suppress_always_allow_rule {
                    map.serialize_entry("suppress_always_allow_rule", flag)?;
                }
                if let Some(flag) = requires_user_interaction {
                    map.serialize_entry("requires_user_interaction", flag)?;
                }
                map.end()
            }
            Self::HostToolCall { name, input, tool_use_id } => {
                let mut field_count = 3;
                if tool_use_id.is_some() {
                    field_count += 1;
                }
                let mut map = serializer.serialize_map(Some(field_count))?;
                map.serialize_entry("subtype", "host_tool_call")?;
                map.serialize_entry("name", name)?;
                map.serialize_entry("input", input)?;
                if let Some(tid) = tool_use_id {
                    map.serialize_entry("tool_use_id", tid)?;
                }
                map.end()
            }
            Self::HookCallback { callback_id, input, tool_use_id } => {
                let mut field_count = 3;
                if tool_use_id.is_some() {
                    field_count += 1;
                }
                let mut map = serializer.serialize_map(Some(field_count))?;
                map.serialize_entry("subtype", "hook_callback")?;
                map.serialize_entry("callback_id", callback_id)?;
                map.serialize_entry("input", input)?;
                if let Some(tid) = tool_use_id {
                    map.serialize_entry("tool_use_id", tid)?;
                }
                map.end()
            }
            Self::Unknown { raw, .. } => raw.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ControlRequestKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(deserializer)?;
        // `subtype` is required per the wire spec. Distinguish "missing"
        // (wire corruption / CLI bug) from "unrecognised" (forward-compat
        // drift) so debug logs + `Unknown` payloads carry the right
        // signal for the dispatcher.
        let subtype = raw.get("subtype").and_then(Value::as_str).unwrap_or("<missing>").to_string();
        match subtype.as_str() {
            "can_use_tool" => {
                let tool_name = raw
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::missing_field("tool_name"))?
                    .to_string();
                let input = raw.get("input").cloned().unwrap_or(Value::Null);
                let permission_suggestions = raw
                    .get("permission_suggestions")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_array().cloned().unwrap_or_default());
                let blocked_path =
                    raw.get("blocked_path").and_then(Value::as_str).map(str::to_string);
                let tool_use_id = raw
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::missing_field("tool_use_id"))?
                    .to_string();
                let agent_id = raw.get("agent_id").and_then(Value::as_str).map(str::to_string);
                let decision_reason =
                    raw.get("decision_reason").and_then(Value::as_str).map(str::to_string);
                let title = raw.get("title").and_then(Value::as_str).map(str::to_string);
                let display_name =
                    raw.get("display_name").and_then(Value::as_str).map(str::to_string);
                let description =
                    raw.get("description").and_then(Value::as_str).map(str::to_string);
                let mcp_server = raw
                    .get("mcp_server")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .map(serde_json::from_value::<McpServerAttribution>)
                    .transpose()
                    .map_err(serde::de::Error::custom)?;
                let decision_reason_type =
                    raw.get("decision_reason_type").and_then(Value::as_str).map(str::to_string);
                let decision_reason_code =
                    raw.get("decision_reason_code").and_then(Value::as_str).map(str::to_string);
                let requires_user_interaction =
                    raw.get("requires_user_interaction").and_then(Value::as_bool);
                let classifier_approvable =
                    raw.get("classifier_approvable").and_then(Value::as_bool);
                let matched_ask_rule =
                    raw.get("matched_ask_rule").filter(|v| !v.is_null()).cloned();
                let suppress_always_allow_rule =
                    raw.get("suppress_always_allow_rule").and_then(Value::as_bool);
                Ok(Self::CanUseTool {
                    tool_name,
                    mcp_server,
                    display_name,
                    title,
                    input,
                    description,
                    permission_suggestions,
                    blocked_path,
                    decision_reason,
                    decision_reason_type,
                    decision_reason_code,
                    classifier_approvable,
                    matched_ask_rule,
                    tool_use_id,
                    agent_id,
                    suppress_always_allow_rule,
                    requires_user_interaction,
                })
            }
            "host_tool_call" => {
                let name = raw
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::missing_field("name"))?
                    .to_string();
                let input = match raw.get("input") {
                    None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
                    Some(input) => input.clone(),
                };
                let tool_use_id =
                    raw.get("tool_use_id").and_then(Value::as_str).map(str::to_string);
                Ok(Self::HostToolCall { name, input, tool_use_id })
            }
            "hook_callback" => {
                let callback_id = raw
                    .get("callback_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| serde::de::Error::missing_field("callback_id"))?
                    .to_string();
                let input = raw.get("input").cloned().unwrap_or(Value::Null);
                let tool_use_id =
                    raw.get("tool_use_id").and_then(Value::as_str).map(str::to_string);
                Ok(Self::HookCallback { callback_id, input, tool_use_id })
            }
            // Forward-compat catch-all. NOTE: when adding a new known
            // `ControlRequestKind` variant, add a matching arm above -
            // a new variant without an arm here will silently land in
            // `Unknown` instead of being recognised.
            other => Ok(Self::Unknown { subtype: other.to_string(), raw }),
        }
    }
}

/// Control response from SDK back to the `claude` binary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlResponse {
    /// Fixed discriminant `"control_response"`.
    #[serde(rename = "type", default = "default_control_response_type")]
    pub ty: ControlResponseType,
    /// The response payload.
    pub response: ControlResponseKind,
}

fn default_control_response_type() -> ControlResponseType {
    ControlResponseType::ControlResponse
}

/// The discriminant type for [`ControlResponse`]. Always `"control_response"`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ControlResponseType {
    /// The only current variant.
    ControlResponse,
}

/// Response body, success or error.
///
/// Both `request_id` and a success's `response` are optional on the
/// reference wire: `success_empty` writes `{"subtype":"success"}` with no
/// payload, and the port tolerates a response that names no request.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum ControlResponseKind {
    /// Successful response. `response` carries the control-specific
    /// payload, absent for an empty success.
    Success {
        /// Request id being answered, when the request carried one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The nested payload (e.g. an [`AllowBehavior`] serialised to
        /// JSON). `None` is the reference's `success_empty` shape.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<Value>,
    },
    /// Error response. `error` is human-readable.
    Error {
        /// Request id being answered, when the request carried one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// Error message.
        error: String,
    },
}

/// Serialisable shape for the `response` field inside a successful
/// `can_use_tool` response.
///
/// Wraps the CLI's `PermissionResultAllow` / `PermissionResultDeny`.
/// NOTE: wire keys are camelCase (`updatedInput`, `updatedPermissions`) -
/// do not rename to `snake_case`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
pub enum AllowBehavior {
    /// Allow the call. `updated_input` is ALWAYS populated on the wire -
    /// when the callback had no override, caller must echo the original
    /// `input` into this field (the CLI always does).
    Allow {
        /// The input to invoke the tool with (possibly modified by the
        /// callback). Serialised on the wire as `updatedInput`.
        #[serde(rename = "updatedInput")]
        updated_input: Value,
        /// Optional permission-policy updates (advanced). Serialised as
        /// `updatedPermissions`. Typically `None` in v0.1 usage.
        #[serde(default, rename = "updatedPermissions", skip_serializing_if = "Option::is_none")]
        updated_permissions: Option<Value>,
    },
    /// Deny the call with a user-visible message, optionally signalling
    /// that the model should be interrupted rather than continue a turn.
    Deny {
        /// Feedback forwarded to the model.
        message: String,
        /// Interrupt flag. The CLI emits this only when truthy;
        /// mirror that by skipping when
        /// `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
    },
}

impl ControlRequest {
    /// Helper: build a `control_response` envelope corresponding to this
    /// request given an allow/deny behaviour.
    ///
    /// # Errors
    ///
    /// [`serde_json::Error`] if the decision can't be serialised (practically
    /// impossible for valid decisions).
    pub fn build_response(
        &self,
        behavior: AllowBehavior,
    ) -> Result<ControlResponse, serde_json::Error> {
        let response_value = serde_json::to_value(behavior)?;
        Ok(ControlResponse {
            ty: ControlResponseType::ControlResponse,
            response: ControlResponseKind::Success {
                request_id: self.request_id.clone(),
                response: Some(response_value),
            },
        })
    }

    /// For a `CanUseTool` request, return a reference to the original
    /// `input` JSON. Used to echo the original input back in an allow
    /// response when the callback supplied no override (the CLI always
    /// populates `updatedInput`).
    pub fn original_tool_input(&self) -> Option<&Value> {
        match &self.request {
            ControlRequestKind::CanUseTool { input, .. } => Some(input),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests_control_types {
    // Test-mod `use super::*;` brings the parent's full surface in; not every test consumes every item.
    #[allow(unused_imports)]
    use super::*;

    use crate::control::{
        AllowBehavior, ControlRequest, ControlRequestKind, ControlResponse, ControlResponseKind,
        ControlResponseType,
    };
    use serde_json::json;

    #[test]
    fn parse_can_use_tool_request() {
        let raw = json!({
            "type": "control_request",
            "request_id": "req_1_a1b2c3d4",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Edit",
                "input": {"file_path": "/tmp/x"},
                "permission_suggestions": [],
                "blocked_path": null,
                "tool_use_id": "toolu_01abc",
                "agent_id": null
            }
        });
        let req: ControlRequest = serde_json::from_value(raw).expect("parse");
        assert_eq!(req.request_id.as_deref(), Some("req_1_a1b2c3d4"));
        match req.request {
            ControlRequestKind::CanUseTool { tool_name, input, tool_use_id, .. } => {
                assert_eq!(tool_name, "Edit");
                assert_eq!(input["file_path"], "/tmp/x");
                assert_eq!(tool_use_id, "toolu_01abc");
            }
            other => panic!("expected CanUseTool, got: {other:?}"),
        }
    }

    #[test]
    fn parse_can_use_tool_request_with_the_extra_wire_fields() {
        let raw = json!({
            "type": "control_request",
            "request_id": "req_2",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "mcp__probe__echo",
                "mcp_server": {"name": "probe", "source": "dynamic"},
                "input": {},
                "permission_suggestions": [],
                "decision_reason_type": "safetyCheck",
                "decision_reason_code": "outside_reads_blocked",
                "classifier_approvable": false,
                "matched_ask_rule": {"tool": "Bash", "content": "git push:*"},
                "tool_use_id": "toolu_02",
                "suppress_always_allow_rule": true,
                "requires_user_interaction": true
            }
        });
        let req: ControlRequest = serde_json::from_value(raw).expect("parse");
        match &req.request {
            ControlRequestKind::CanUseTool {
                mcp_server,
                permission_suggestions,
                decision_reason_type,
                decision_reason_code,
                classifier_approvable,
                matched_ask_rule,
                suppress_always_allow_rule,
                requires_user_interaction,
                ..
            } => {
                assert_eq!(
                    mcp_server,
                    &Some(McpServerAttribution {
                        name: "probe".to_owned(),
                        source: "dynamic".to_owned(),
                    })
                );
                assert_eq!(permission_suggestions, &Some(Vec::new()));
                assert_eq!(decision_reason_type.as_deref(), Some("safetyCheck"));
                assert_eq!(decision_reason_code.as_deref(), Some("outside_reads_blocked"));
                assert_eq!(*classifier_approvable, Some(false));
                assert_eq!(
                    matched_ask_rule,
                    &Some(json!({"tool": "Bash", "content": "git push:*"}))
                );
                assert_eq!(*suppress_always_allow_rule, Some(true));
                assert_eq!(*requires_user_interaction, Some(true));
            }
            other => panic!("expected CanUseTool, got: {other:?}"),
        }
        let back = serde_json::to_value(&req).expect("serialize");
        let request = &back["request"];
        assert_eq!(request["mcp_server"]["name"], "probe");
        assert_eq!(request["mcp_server"]["source"], "dynamic");
        assert_eq!(request["permission_suggestions"], json!([]));
        assert_eq!(request["decision_reason_type"], "safetyCheck");
        assert_eq!(request["decision_reason_code"], "outside_reads_blocked");
        assert_eq!(request["classifier_approvable"], false);
        assert_eq!(request["matched_ask_rule"], json!({"tool": "Bash", "content": "git push:*"}));
        assert_eq!(request["suppress_always_allow_rule"], true);
        assert_eq!(request["requires_user_interaction"], true);
    }

    #[test]
    fn can_use_tool_non_empty_permission_suggestions_survive_round_trip() {
        let suggestion = json!({
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "git status"}],
            "behavior": "allow",
            "destination": "session"
        });
        let raw = json!({
            "type": "control_request",
            "request_id": "req_suggestions",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": {"command": "git status"},
                "permission_suggestions": [suggestion.clone()],
                "tool_use_id": "toolu_suggestions"
            }
        });
        let req: ControlRequest = serde_json::from_value(raw).expect("parse");
        match &req.request {
            ControlRequestKind::CanUseTool { permission_suggestions, .. } => {
                assert_eq!(permission_suggestions, &Some(vec![suggestion.clone()]));
            }
            other => panic!("expected CanUseTool, got: {other:?}"),
        }
        let back = serde_json::to_value(&req).expect("serialize");
        assert_eq!(back["request"]["permission_suggestions"], json!([suggestion]));
    }

    #[test]
    fn host_tool_call_round_trips_and_defaults_an_absent_input() {
        let with_id = ControlRequestKind::HostToolCall {
            name: "vault__search".to_owned(),
            input: json!({ "query": "bank" }),
            tool_use_id: Some("toolu_09".to_owned()),
        };
        let wire = serde_json::to_value(&with_id).expect("serialize");
        assert_eq!(wire["subtype"], "host_tool_call");
        assert_eq!(wire["name"], "vault__search");
        assert_eq!(wire["input"]["query"], "bank");
        assert_eq!(wire["tool_use_id"], "toolu_09");
        match serde_json::from_value::<ControlRequestKind>(wire).expect("deserialize") {
            ControlRequestKind::HostToolCall { name, input, tool_use_id } => {
                assert_eq!(name, "vault__search");
                assert_eq!(input, json!({ "query": "bank" }));
                assert_eq!(tool_use_id.as_deref(), Some("toolu_09"));
            }
            other => panic!("expected HostToolCall, got: {other:?}"),
        }

        let without_id = ControlRequestKind::HostToolCall {
            name: "cron__list".to_owned(),
            input: json!({}),
            tool_use_id: None,
        };
        let wire = serde_json::to_value(&without_id).expect("serialize");
        assert!(wire.get("tool_use_id").is_none(), "absent tool_use_id must stay omitted");
        match serde_json::from_value::<ControlRequestKind>(wire).expect("deserialize") {
            ControlRequestKind::HostToolCall { name, tool_use_id, .. } => {
                assert_eq!(name, "cron__list");
                assert!(tool_use_id.is_none());
            }
            other => panic!("expected HostToolCall, got: {other:?}"),
        }

        for raw in [
            json!({ "subtype": "host_tool_call", "name": "cron__list" }),
            json!({ "subtype": "host_tool_call", "name": "cron__list", "input": null }),
        ] {
            match serde_json::from_value::<ControlRequestKind>(raw).expect("deserialize") {
                ControlRequestKind::HostToolCall { name, input, tool_use_id } => {
                    assert_eq!(name, "cron__list");
                    assert_eq!(
                        input,
                        json!({}),
                        "an absent or null input defaults to the empty object"
                    );
                    assert!(tool_use_id.is_none());
                }
                other => panic!("expected HostToolCall, got: {other:?}"),
            }
        }
    }

    #[test]
    fn can_use_tool_omits_absent_extra_fields() {
        let raw = json!({
            "type": "control_request",
            "request_id": "req_3",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Edit",
                "input": {},
                "tool_use_id": "toolu_03"
            }
        });
        let req: ControlRequest = serde_json::from_value(raw).expect("parse");
        let back = serde_json::to_value(&req).expect("serialize");
        let request = back["request"].as_object().expect("request object");
        for key in [
            "mcp_server",
            "decision_reason_type",
            "decision_reason_code",
            "classifier_approvable",
            "matched_ask_rule",
            "suppress_always_allow_rule",
            "requires_user_interaction",
            "permission_suggestions",
        ] {
            assert!(!request.contains_key(key), "absent {key} must stay omitted");
        }
    }

    #[test]
    fn can_use_tool_serializes_fields_in_the_documented_order() {
        let kind = ControlRequestKind::CanUseTool {
            tool_name: "mcp__probe__echo".to_owned(),
            mcp_server: Some(McpServerAttribution {
                name: "probe".to_owned(),
                source: "dynamic".to_owned(),
            }),
            display_name: Some("Echo".to_owned()),
            title: Some("Run tests".to_owned()),
            input: json!({"message": "hi"}),
            description: Some("Echo a message".to_owned()),
            permission_suggestions: Some(Vec::new()),
            blocked_path: Some("/tmp/outside".to_owned()),
            decision_reason: Some("workspace not yet trusted".to_owned()),
            decision_reason_type: Some("safetyCheck".to_owned()),
            decision_reason_code: Some("outside_reads_blocked".to_owned()),
            classifier_approvable: Some(false),
            matched_ask_rule: Some(json!({"tool": "Bash"})),
            tool_use_id: "toolu_04".to_owned(),
            agent_id: Some("agent-1".to_owned()),
            suppress_always_allow_rule: Some(true),
            requires_user_interaction: Some(true),
        };
        let wire = serde_json::to_string(&kind).expect("serialize");
        let value: Value = serde_json::from_str(&wire).expect("valid json");
        let keys: Vec<&str> =
            value.as_object().expect("request object").keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "subtype",
                "tool_name",
                "mcp_server",
                "display_name",
                "title",
                "input",
                "description",
                "permission_suggestions",
                "blocked_path",
                "decision_reason",
                "decision_reason_type",
                "decision_reason_code",
                "classifier_approvable",
                "matched_ask_rule",
                "tool_use_id",
                "agent_id",
                "suppress_always_allow_rule",
                "requires_user_interaction",
            ],
            "the serialized key order must match the documented can_use_tool emission order"
        );
        assert_eq!(value["matched_ask_rule"], json!({"tool": "Bash"}));
        assert_eq!(value["suppress_always_allow_rule"], true);
    }

    #[test]
    fn can_use_tool_false_suppress_always_allow_rule_round_trips() {
        let kind = ControlRequestKind::CanUseTool {
            tool_name: "Edit".to_owned(),
            mcp_server: None,
            display_name: None,
            title: None,
            input: json!({}),
            description: None,
            permission_suggestions: None,
            blocked_path: None,
            decision_reason: None,
            decision_reason_type: None,
            decision_reason_code: None,
            classifier_approvable: None,
            matched_ask_rule: None,
            tool_use_id: "toolu_08".to_owned(),
            agent_id: None,
            suppress_always_allow_rule: Some(false),
            requires_user_interaction: None,
        };
        let wire = serde_json::to_value(&kind).expect("serialize");
        assert_eq!(
            wire["suppress_always_allow_rule"],
            json!(false),
            "Some(false) must serialize as an explicit false"
        );
        match serde_json::from_value::<ControlRequestKind>(wire).expect("deserialize") {
            ControlRequestKind::CanUseTool { suppress_always_allow_rule, .. } => {
                assert_eq!(suppress_always_allow_rule, Some(false));
            }
            other => panic!("expected CanUseTool, got: {other:?}"),
        }
    }

    #[test]
    fn can_use_tool_wire_null_optionals_decode_none_and_omit_on_reserialize() {
        let raw = json!({
            "type": "control_request",
            "request_id": "req_null_optionals",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": {},
                "matched_ask_rule": null,
                "permission_suggestions": null,
                "tool_use_id": "toolu_09"
            }
        });
        let req: ControlRequest = serde_json::from_value(raw).expect("parse");
        match &req.request {
            ControlRequestKind::CanUseTool { matched_ask_rule, permission_suggestions, .. } => {
                assert_eq!(matched_ask_rule, &None);
                assert_eq!(permission_suggestions, &None);
            }
            other => panic!("expected CanUseTool, got: {other:?}"),
        }
        let back = serde_json::to_value(&req).expect("serialize");
        let request = back["request"].as_object().expect("request object");
        assert!(!request.contains_key("matched_ask_rule"));
        assert!(!request.contains_key("permission_suggestions"));
    }

    #[test]
    fn can_use_tool_null_matched_ask_rule_omits_key_and_decodes_none() {
        let kind = ControlRequestKind::CanUseTool {
            tool_name: "Bash".to_owned(),
            mcp_server: None,
            display_name: None,
            title: None,
            input: json!({"command": "git status"}),
            description: None,
            permission_suggestions: None,
            blocked_path: None,
            decision_reason: None,
            decision_reason_type: None,
            decision_reason_code: None,
            classifier_approvable: None,
            matched_ask_rule: Some(Value::Null),
            tool_use_id: "toolu_06".to_owned(),
            agent_id: None,
            suppress_always_allow_rule: None,
            requires_user_interaction: None,
        };
        let wire = serde_json::to_value(&kind).expect("serialize");
        assert!(
            !wire.as_object().expect("request object").contains_key("matched_ask_rule"),
            "Some(Value::Null) must omit the matched_ask_rule key"
        );
        match serde_json::from_value::<ControlRequestKind>(wire).expect("deserialize") {
            ControlRequestKind::CanUseTool { matched_ask_rule, .. } => {
                assert_eq!(matched_ask_rule, None, "an omitted matched_ask_rule decodes to None");
            }
            other => panic!("expected CanUseTool, got: {other:?}"),
        }
    }

    #[test]
    fn can_use_tool_permission_suggestions_emits_only_when_some() {
        let minimal = ControlRequestKind::CanUseTool {
            tool_name: "Edit".to_owned(),
            mcp_server: None,
            display_name: None,
            title: None,
            input: json!({}),
            description: None,
            permission_suggestions: None,
            blocked_path: None,
            decision_reason: None,
            decision_reason_type: None,
            decision_reason_code: None,
            classifier_approvable: None,
            matched_ask_rule: None,
            tool_use_id: "toolu_05".to_owned(),
            agent_id: None,
            suppress_always_allow_rule: None,
            requires_user_interaction: None,
        };
        let without = serde_json::to_value(&minimal).expect("serialize");
        let object = without.as_object().expect("request object");
        assert!(
            !object.contains_key("permission_suggestions"),
            "None must omit the permission_suggestions key"
        );
        assert!(!object.contains_key("matched_ask_rule"), "None must omit matched_ask_rule");
        assert!(
            !object.contains_key("suppress_always_allow_rule"),
            "None must omit suppress_always_allow_rule"
        );

        let mut with_empty = minimal.clone();
        if let ControlRequestKind::CanUseTool { permission_suggestions, .. } = &mut with_empty {
            *permission_suggestions = Some(Vec::new());
        }
        let value = serde_json::to_value(&with_empty).expect("serialize");
        assert_eq!(
            value["permission_suggestions"],
            json!([]),
            "Some(empty) must still emit the permission_suggestions key"
        );
    }

    #[test]
    fn control_request_without_request_id_decodes() {
        let raw = json!({
            "type": "control_request",
            "request": {"subtype": "interrupt"}
        });
        let req: ControlRequest = serde_json::from_value(raw).expect("parse");
        assert!(req.request_id.is_none());
        match &req.request {
            ControlRequestKind::Unknown { subtype, raw } => {
                assert_eq!(subtype, "interrupt");
                assert_eq!(raw["subtype"], "interrupt");
            }
            other => panic!("expected Unknown, got: {other:?}"),
        }
        let back = serde_json::to_value(&req).expect("serialize");
        assert!(back.get("request_id").is_none(), "an absent request_id stays absent");
    }

    #[test]
    fn malformed_can_use_tool_missing_tool_use_id_is_rejected() {
        let raw = json!({
            "type": "control_request",
            "request_id": "req_4",
            "request": {"subtype": "can_use_tool", "tool_name": "Edit"}
        });
        assert!(
            serde_json::from_value::<ControlRequest>(raw).is_err(),
            "the reference requires tool_use_id"
        );
    }

    #[test]
    fn control_request_without_a_request_body_is_rejected() {
        let raw = json!({"type": "control_request", "request_id": "req_5"});
        assert!(
            serde_json::from_value::<ControlRequest>(raw).is_err(),
            "a control_request with no request body is fatal on the reference"
        );
    }

    #[test]
    fn success_empty_response_omits_the_response_field() {
        for raw in [
            json!({"type": "control_response", "response": {"subtype": "success"}}),
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "r1"}}),
        ] {
            let resp: ControlResponse = serde_json::from_value(raw).expect("parse");
            match &resp.response {
                ControlResponseKind::Success { request_id, response } => {
                    assert!(response.is_none());
                    assert!(request_id.is_none() || request_id.as_deref() == Some("r1"));
                }
                other @ ControlResponseKind::Error { .. } => {
                    panic!("expected Success, got: {other:?}")
                }
            }
            let back = serde_json::to_value(&resp).expect("serialize");
            assert!(back["response"].get("response").is_none());
            assert_eq!(back["response"]["subtype"], "success");
        }
        let with_id: ControlResponse = serde_json::from_value(
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "r1"}}),
        )
        .expect("parse");
        let back = serde_json::to_value(&with_id).expect("serialize");
        assert_eq!(back["response"]["request_id"], "r1");
    }

    #[test]
    fn error_response_tolerates_a_missing_request_id() {
        let raw = json!({
            "type": "control_response",
            "response": {"subtype": "error", "error": "nope"}
        });
        let resp: ControlResponse = serde_json::from_value(raw).expect("parse");
        match resp.response {
            ControlResponseKind::Error { request_id, error } => {
                assert!(request_id.is_none());
                assert_eq!(error, "nope");
            }
            other @ ControlResponseKind::Success { .. } => {
                panic!("expected Error, got: {other:?}")
            }
        }
    }

    #[test]
    fn serialize_allow_response_uses_camelcase_updated_input() {
        let allow = AllowBehavior::Allow {
            updated_input: json!({"file_path": "/tmp/x"}),
            updated_permissions: None,
        };
        let raw = serde_json::to_value(&allow).expect("ser");
        assert_eq!(raw["behavior"], "allow");
        // CRITICAL: wire is camelCase `updatedInput`, not snake_case.
        assert_eq!(raw["updatedInput"]["file_path"], "/tmp/x");
        assert!(raw.get("updated_input").is_none(), "must NOT serialise snake_case");
    }

    #[test]
    fn serialize_deny_response_with_interrupt_true() {
        let deny = AllowBehavior::Deny { message: "not allowed".into(), interrupt: true };
        let raw = serde_json::to_value(&deny).expect("ser");
        assert_eq!(raw["behavior"], "deny");
        assert_eq!(raw["message"], "not allowed");
        assert_eq!(raw["interrupt"], true);
    }

    #[test]
    fn deny_with_interrupt_false_omits_field() {
        let deny = AllowBehavior::Deny { message: "nope".into(), interrupt: false };
        let raw = serde_json::to_value(&deny).expect("ser");
        assert_eq!(raw["behavior"], "deny");
        assert!(raw.get("interrupt").is_none(), "interrupt must be absent when false");
    }

    #[test]
    fn full_control_response_envelope() {
        let resp = ControlResponse {
            ty: ControlResponseType::ControlResponse,
            response: ControlResponseKind::Success {
                request_id: Some("req_1_a1b2c3d4".into()),
                response: Some(
                    serde_json::to_value(AllowBehavior::Allow {
                        updated_input: json!({"file_path": "/tmp/x"}),
                        updated_permissions: None,
                    })
                    .unwrap(),
                ),
            },
        };
        let raw = serde_json::to_value(&resp).expect("serialize");
        assert_eq!(raw["type"], "control_response");
        assert_eq!(raw["response"]["subtype"], "success");
        assert_eq!(raw["response"]["request_id"], "req_1_a1b2c3d4");
        assert_eq!(raw["response"]["response"]["behavior"], "allow");
        assert_eq!(raw["response"]["response"]["updatedInput"]["file_path"], "/tmp/x");
    }

    #[test]
    fn deserialize_missing_subtype_lands_in_unknown_with_missing_sentinel() {
        // A `control_request` without `subtype` is wire corruption.
        // The Deserialize impl distinguishes this from forward-compat
        // drift by using the `<missing>` sentinel - pinned here so a
        // future refactor can't silently flip back to `unwrap_or("")`
        // without breaking a test.
        let raw = json!({
            "type": "control_request",
            "request_id": "r1",
            "request": {"some": "shape"}
        });
        let req: ControlRequest = serde_json::from_value(raw).expect("parse");
        match req.request {
            ControlRequestKind::Unknown { subtype, .. } => {
                assert_eq!(
                    subtype, "<missing>",
                    "missing-subtype must use the explicit sentinel, not empty string"
                );
            }
            other => panic!("expected ControlRequestKind::Unknown, got: {other:?}"),
        }
    }

    #[test]
    fn deserialize_unrecognised_subtype_distinguishable_from_missing() {
        // Pairs with the test above. A real-but-unknown subtype must
        // round-trip its actual string into Unknown so debug logs +
        // dispatcher branches can tell forward-compat drift from
        // wire corruption.
        let raw = json!({
            "type": "control_request",
            "request_id": "r1",
            "request": {"subtype": "future_thing", "data": 1}
        });
        let req: ControlRequest = serde_json::from_value(raw).expect("parse");
        match req.request {
            ControlRequestKind::Unknown { subtype, raw } => {
                assert_eq!(subtype, "future_thing");
                assert_ne!(subtype, "<missing>");
                assert_eq!(raw["subtype"], "future_thing");
                assert_eq!(raw["data"], 1);
            }
            other => panic!("expected ControlRequestKind::Unknown, got: {other:?}"),
        }
    }
}
