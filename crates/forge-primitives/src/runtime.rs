//! Runtime status - mode/model state, available models/commands/agents,
//! retry classification, session status, terminal reason, monitor
//! records. Wire-shape state the agent ↔ UI channel passes around to
//! describe "what's the live session doing right now". The CLI's own
//! `CliAvailable*` row shapes for the commands, agents and models tables
//! sit beside the forge view shapes of the same names.

use serde::de::Deserializer;
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeInfo {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeState {
    pub current_mode_id: String,
    pub current_mode_name: String,
    pub available_modes: Vec<ModeInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableCommand {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
}

impl AvailableCommand {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self { name: name.into(), description: description.into(), input_hint: None }
    }

    pub fn input_hint(mut self, input_hint: impl Into<String>) -> Self {
        self.input_hint = Some(input_hint.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableAgent {
    pub name: String,
    pub description: String,
    pub model: Option<String>,
}

impl AvailableAgent {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self { name: name.into(), description: description.into(), model: None }
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EffortLevel {
    #[serde(rename = "low")]
    Low,
    #[serde(rename = "medium")]
    Medium,
    #[serde(rename = "high")]
    High,
    #[serde(rename = "xhigh")]
    Xhigh,
    #[serde(rename = "max")]
    Max,
}

impl EffortLevel {
    pub const fn as_stored(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Xhigh => "Extra High",
            Self::Max => "Max",
        }
    }

    pub fn from_stored(value: &str) -> Option<Self> {
        match value {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" | "extra_high" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableModel {
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub supports_effort: bool,
    #[serde(default)]
    pub supported_effort_levels: Vec<EffortLevel>,
    pub supports_adaptive_thinking: Option<bool>,
    pub supports_auto_mode: Option<bool>,
}

impl AvailableModel {
    pub fn new(id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            description: None,
            supports_effort: false,
            supported_effort_levels: Vec::new(),
            supports_adaptive_thinking: None,
            supports_auto_mode: None,
        }
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn supports_effort(mut self, supports_effort: bool) -> Self {
        self.supports_effort = supports_effort;
        self
    }

    pub fn supported_effort_levels(mut self, supported_effort_levels: Vec<EffortLevel>) -> Self {
        self.supported_effort_levels = supported_effort_levels;
        self
    }

    pub fn supports_adaptive_thinking(mut self, supports_adaptive_thinking: Option<bool>) -> Self {
        self.supports_adaptive_thinking = supports_adaptive_thinking;
        self
    }

    pub fn supports_auto_mode(mut self, supports_auto_mode: Option<bool>) -> Self {
        self.supports_auto_mode = supports_auto_mode;
        self
    }
}

/// The CLI wire row for one command, as the initialize and reload
/// responses list it. Wire shape: `AvailableCommand`, camelCase.
///
/// `argumentHint` is emitted (`""` when the command takes no argument) and
/// is present on initialize's and reload's builtin/discovered rows; the
/// reload response's MCP prompt rows may omit it, and a missing key decodes
/// as `""`. `aliases` is omitted when empty and `builtin` only when true.
/// Distinct from the forge view [`AvailableCommand`], whose snake_case
/// `input_hint` shape the agent channel carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliAvailableCommand {
    /// Command name, without the leading slash.
    pub name: String,
    /// Command description.
    pub description: String,
    /// Argument hint; emitted as `""` when the command takes none, and a
    /// missing key decodes as `""`.
    #[serde(default)]
    pub argument_hint: String,
    /// Alias names; the key is omitted when the list is empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Whether the command is built in; the key is emitted only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub builtin: bool,
}

/// The CLI wire row for one agent, as the initialize and reload
/// responses list it. Wire shape: `AvailableAgent`.
///
/// `model` is omitted when the definition names none, where the forge
/// view [`AvailableAgent`] serializes the same absence as `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliAvailableAgent {
    /// Agent name.
    pub name: String,
    /// Agent description.
    pub description: String,
    /// Model the agent runs on; the key is omitted when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// The CLI wire row for one selectable model, as the initialize response's
/// `models` list carries it. Wire shape: `AvailableModel`, camelCase.
///
/// Every field is always present, with the opaque picker `value` beside the
/// resolved id; distinct from the forge view [`AvailableModel`], whose
/// snake_case shape names the same model `id` and `display_name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliAvailableModel {
    /// Opaque value the picker sends back.
    pub value: String,
    /// Model id the value resolves to.
    pub resolved_model: String,
    /// Display name the picker shows.
    pub display_name: String,
    /// Row description.
    pub description: String,
    /// Whether the model supports reasoning effort.
    pub supports_effort: bool,
    /// Effort levels the model accepts.
    pub supported_effort_levels: Vec<EffortLevel>,
    /// Whether the model supports adaptive thinking.
    pub supports_adaptive_thinking: bool,
    /// Whether the model supports auto mode.
    pub supports_auto_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentModel {
    pub requested_id: Option<String>,
    pub resolved_id: String,
    pub display_name_short: String,
    pub display_name_long: String,
    pub catalog_id: Option<String>,
    pub supports_effort: bool,
    #[serde(default)]
    pub supported_effort_levels: Vec<EffortLevel>,
    pub supports_auto_mode: Option<bool>,
    pub supports_adaptive_thinking: Option<bool>,
    pub is_authoritative: bool,
}

impl CurrentModel {
    pub fn new(
        resolved_id: impl Into<String>,
        display_name_short: impl Into<String>,
        display_name_long: impl Into<String>,
    ) -> Self {
        Self {
            requested_id: None,
            resolved_id: resolved_id.into(),
            display_name_short: display_name_short.into(),
            display_name_long: display_name_long.into(),
            catalog_id: None,
            supports_effort: false,
            supported_effort_levels: Vec::new(),
            supports_auto_mode: None,
            supports_adaptive_thinking: None,
            is_authoritative: false,
        }
    }

    pub fn requested_id(mut self, requested_id: impl Into<String>) -> Self {
        self.requested_id = Some(requested_id.into());
        self
    }

    pub fn catalog_id(mut self, catalog_id: impl Into<String>) -> Self {
        self.catalog_id = Some(catalog_id.into());
        self
    }

    pub fn supports_effort(mut self, supports_effort: bool) -> Self {
        self.supports_effort = supports_effort;
        self
    }

    pub fn supported_effort_levels(mut self, supported_effort_levels: Vec<EffortLevel>) -> Self {
        self.supported_effort_levels = supported_effort_levels;
        self
    }

    pub fn supports_adaptive_thinking(mut self, supports_adaptive_thinking: Option<bool>) -> Self {
        self.supports_adaptive_thinking = supports_adaptive_thinking;
        self
    }

    pub fn supports_auto_mode(mut self, supports_auto_mode: Option<bool>) -> Self {
        self.supports_auto_mode = supports_auto_mode;
        self
    }

    pub fn authoritative(mut self, is_authoritative: bool) -> Self {
        self.is_authoritative = is_authoritative;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiRetryError {
    AuthenticationFailed,
    BillingError,
    RateLimit,
    InvalidRequest,
    ServerError,
    MaxOutputTokens,
    Overloaded,
    /// A retry class forge does not recognise, carrying the wire value so a
    /// re-encode emits the original string.
    Unknown(String),
}

impl ApiRetryError {
    fn as_wire(&self) -> &str {
        match self {
            Self::AuthenticationFailed => "authentication_failed",
            Self::BillingError => "billing_error",
            Self::RateLimit => "rate_limit",
            Self::InvalidRequest => "invalid_request",
            Self::ServerError => "server_error",
            Self::MaxOutputTokens => "max_output_tokens",
            Self::Overloaded => "overloaded",
            Self::Unknown(raw) => raw,
        }
    }
}

impl Serialize for ApiRetryError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_wire())
    }
}

impl<'de> Deserialize<'de> for ApiRetryError {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "authentication_failed" => Self::AuthenticationFailed,
            "billing_error" => Self::BillingError,
            "rate_limit" => Self::RateLimit,
            "invalid_request" => Self::InvalidRequest,
            "server_error" => Self::ServerError,
            "max_output_tokens" => Self::MaxOutputTokens,
            "overloaded" => Self::Overloaded,
            _ => Self::Unknown(raw),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeSessionState {
    Idle,
    Running,
    RequiresAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiRetryUpdate {
    pub attempt: u64,
    pub max_retries: u64,
    pub retry_delay_ms: u64,
    pub error_status: Option<u16>,
    pub error: ApiRetryError,
}

/// Why a turn ended - surfaced by `AgentEvent::TurnComplete` /
/// `TurnError` to the UI for status-line classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalReason {
    BlockingLimit,
    RapidRefillBreaker,
    PromptTooLong,
    ImageError,
    ModelError,
    AbortedStreaming,
    AbortedTools,
    StopHookPrevented,
    HookStopped,
    ToolDeferred,
    MaxTurns,
    Completed,
    ApiError,
    MalformedToolUseExhausted,
    ToolDeferredUnavailable,
    /// A reason forge does not recognise, carrying the wire value so a
    /// re-encode emits the original string.
    Unknown(String),
}

impl TerminalReason {
    pub fn as_stored(&self) -> &str {
        match self {
            Self::BlockingLimit => "blocking_limit",
            Self::RapidRefillBreaker => "rapid_refill_breaker",
            Self::PromptTooLong => "prompt_too_long",
            Self::ImageError => "image_error",
            Self::ModelError => "model_error",
            Self::AbortedStreaming => "aborted_streaming",
            Self::AbortedTools => "aborted_tools",
            Self::StopHookPrevented => "stop_hook_prevented",
            Self::HookStopped => "hook_stopped",
            Self::ToolDeferred => "tool_deferred",
            Self::MaxTurns => "max_turns",
            Self::Completed => "completed",
            Self::ApiError => "api_error",
            Self::MalformedToolUseExhausted => "malformed_tool_use_exhausted",
            Self::ToolDeferredUnavailable => "tool_deferred_unavailable",
            Self::Unknown(raw) => raw,
        }
    }
}

impl Serialize for TerminalReason {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_stored())
    }
}

impl<'de> Deserialize<'de> for TerminalReason {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            "blocking_limit" => Self::BlockingLimit,
            "rapid_refill_breaker" => Self::RapidRefillBreaker,
            "prompt_too_long" => Self::PromptTooLong,
            "image_error" => Self::ImageError,
            "model_error" => Self::ModelError,
            "aborted_streaming" => Self::AbortedStreaming,
            "aborted_tools" => Self::AbortedTools,
            "stop_hook_prevented" => Self::StopHookPrevented,
            "hook_stopped" => Self::HookStopped,
            "tool_deferred" => Self::ToolDeferred,
            "max_turns" => Self::MaxTurns,
            "completed" => Self::Completed,
            "api_error" => Self::ApiError,
            "malformed_tool_use_exhausted" => Self::MalformedToolUseExhausted,
            "tool_deferred_unavailable" => Self::ToolDeferredUnavailable,
            _ => Self::Unknown(raw),
        })
    }
}

#[cfg(test)]
mod tests_runtime_wire_enums {
    use super::*;
    use serde_json::json;

    #[test]
    fn new_terminal_and_retry_error_variants_round_trip() {
        for (wire, expected) in [
            ("api_error", TerminalReason::ApiError),
            ("malformed_tool_use_exhausted", TerminalReason::MalformedToolUseExhausted),
            ("tool_deferred_unavailable", TerminalReason::ToolDeferredUnavailable),
        ] {
            let decoded: TerminalReason = serde_json::from_value(json!(wire)).expect("decode");
            assert_eq!(decoded, expected);
            assert_eq!(serde_json::to_value(&decoded).expect("encode"), json!(wire));
        }

        let decoded: ApiRetryError = serde_json::from_value(json!("overloaded")).expect("decode");
        assert_eq!(decoded, ApiRetryError::Overloaded);
        assert_eq!(serde_json::to_value(&decoded).expect("encode"), json!("overloaded"));
    }

    #[test]
    fn unknown_terminal_and_retry_error_strings_round_trip() {
        let foreign = "some_future_value_forge_does_not_know";
        let terminal: TerminalReason = serde_json::from_value(json!(foreign)).expect("decode");
        assert_eq!(terminal, TerminalReason::Unknown(foreign.to_owned()));
        assert_eq!(serde_json::to_value(&terminal).expect("encode"), json!(foreign));

        let retry: ApiRetryError = serde_json::from_value(json!(foreign)).expect("decode");
        assert_eq!(retry, ApiRetryError::Unknown(foreign.to_owned()));
        assert_eq!(serde_json::to_value(&retry).expect("encode"), json!(foreign));
    }
}

#[cfg(test)]
mod tests_cli_available_rows {
    use super::*;

    #[test]
    fn cli_available_command_serializes_minimal_and_full_rows_in_wire_order() {
        let minimal = CliAvailableCommand {
            name: "compact".to_owned(),
            description: "Compact the conversation".to_owned(),
            argument_hint: String::new(),
            aliases: Vec::new(),
            builtin: false,
        };
        assert_eq!(
            serde_json::to_string(&minimal).expect("encode"),
            r#"{"name":"compact","description":"Compact the conversation","argumentHint":""}"#
        );

        let full = CliAvailableCommand {
            name: "clear".to_owned(),
            description: "Clear the conversation".to_owned(),
            argument_hint: "[name]".to_owned(),
            aliases: vec!["reset".to_owned(), "new".to_owned()],
            builtin: true,
        };
        assert_eq!(
            serde_json::to_string(&full).expect("encode"),
            r#"{"name":"clear","description":"Clear the conversation","argumentHint":"[name]","aliases":["reset","new"],"builtin":true}"#
        );
    }

    #[test]
    fn cli_available_command_round_trips_its_wire_rows() {
        for wire in [
            r#"{"name":"compact","description":"Compact the conversation","argumentHint":""}"#,
            r#"{"name":"clear","description":"Clear the conversation","argumentHint":"[name]","aliases":["reset","new"],"builtin":true}"#,
        ] {
            let decoded: CliAvailableCommand = serde_json::from_str(wire).expect("decode");
            assert_eq!(serde_json::to_string(&decoded).expect("encode"), wire);
        }
    }

    #[test]
    fn cli_available_command_decodes_a_row_without_an_argument_hint() {
        let decoded: CliAvailableCommand =
            serde_json::from_str(r#"{"name":"x","description":"y"}"#).expect("decode");
        assert_eq!(decoded.argument_hint, "");
        let encoded = serde_json::to_value(&decoded).expect("encode");
        assert_eq!(encoded["argumentHint"], "");
        assert_eq!(encoded["name"], "x");
        assert_eq!(encoded["description"], "y");
        assert!(encoded.get("aliases").is_none());
        assert!(encoded.get("builtin").is_none());
    }

    #[test]
    fn cli_available_model_serializes_minimal_and_full_rows_in_wire_order() {
        let minimal = CliAvailableModel {
            value: "default".to_owned(),
            resolved_model: "default".to_owned(),
            display_name: "Default".to_owned(),
            description: String::new(),
            supports_effort: false,
            supported_effort_levels: Vec::new(),
            supports_adaptive_thinking: false,
            supports_auto_mode: false,
        };
        assert_eq!(
            serde_json::to_string(&minimal).expect("encode"),
            r#"{"value":"default","resolvedModel":"default","displayName":"Default","description":"","supportsEffort":false,"supportedEffortLevels":[],"supportsAdaptiveThinking":false,"supportsAutoMode":false}"#
        );

        let full = CliAvailableModel {
            value: "deepseek-v4.1-flash".to_owned(),
            resolved_model: "deepseek-v4.1-flash".to_owned(),
            display_name: "deepseek-v4.1-flash".to_owned(),
            description: "Custom model".to_owned(),
            supports_effort: true,
            supported_effort_levels: vec![
                EffortLevel::Low,
                EffortLevel::Medium,
                EffortLevel::High,
                EffortLevel::Xhigh,
                EffortLevel::Max,
            ],
            supports_adaptive_thinking: true,
            supports_auto_mode: true,
        };
        assert_eq!(
            serde_json::to_string(&full).expect("encode"),
            r#"{"value":"deepseek-v4.1-flash","resolvedModel":"deepseek-v4.1-flash","displayName":"deepseek-v4.1-flash","description":"Custom model","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"],"supportsAdaptiveThinking":true,"supportsAutoMode":true}"#
        );
    }

    #[test]
    fn cli_available_model_round_trips_the_measured_row() {
        let wire = r#"{"value":"deepseek-v4.1-flash","resolvedModel":"deepseek-v4.1-flash","displayName":"deepseek-v4.1-flash","description":"Custom model","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"],"supportsAdaptiveThinking":true,"supportsAutoMode":true}"#;
        let decoded: CliAvailableModel = serde_json::from_str(wire).expect("decode");
        assert_eq!(serde_json::to_string(&decoded).expect("encode"), wire);
    }

    #[test]
    fn cli_available_agent_serializes_minimal_and_full_rows_in_wire_order() {
        let minimal = CliAvailableAgent {
            name: "general-purpose".to_owned(),
            description: "General-purpose agent".to_owned(),
            model: None,
        };
        assert_eq!(
            serde_json::to_string(&minimal).expect("encode"),
            r#"{"name":"general-purpose","description":"General-purpose agent"}"#
        );

        let full = CliAvailableAgent {
            name: "Explore".to_owned(),
            description: "Fast read-only search agent".to_owned(),
            model: Some("inherit".to_owned()),
        };
        assert_eq!(
            serde_json::to_string(&full).expect("encode"),
            r#"{"name":"Explore","description":"Fast read-only search agent","model":"inherit"}"#
        );
    }

    #[test]
    fn cli_available_agent_round_trips_its_wire_rows() {
        for wire in [
            r#"{"name":"general-purpose","description":"General-purpose agent"}"#,
            r#"{"name":"Explore","description":"Fast read-only search agent","model":"inherit"}"#,
        ] {
            let decoded: CliAvailableAgent = serde_json::from_str(wire).expect("decode");
            assert_eq!(serde_json::to_string(&decoded).expect("encode"), wire);
        }
    }
}
