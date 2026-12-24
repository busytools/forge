//! Runtime status - mode/model state, available models/commands/agents,
//! retry classification, session status, terminal reason, monitor
//! records. Wire-shape state the agent ↔ UI channel passes around to
//! describe "what's the live session doing right now".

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
