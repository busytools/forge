//! Outbound stream-json frame shapes.
//!
//! These are the outbound stream-json frames the claude-headless port, acting
//! as the reference CLI, writes to its stdout; forge decodes that stream
//! through [`crate::messages::Message`] and never writes a
//! `claude --output-format stream-json` stream of its own. They are separate
//! from [`crate::messages::Message`], the tolerant decoded and client-wire
//! view: `Message` drops explicit nulls, folds `isMeta` into `isSynthetic`,
//! normalizes string user content to `[Text]` and stores usage counters as
//! `f64`, while the reference CLI's outbound frames keep every explicit
//! null, a string user content and a counter as a number, a string or
//! null.
//!
//! Each type serializes its fields in its own fixed declaration order: a
//! canonical order chosen by this module, not the reference's. Key order is
//! not a compatibility contract - the port's parity sweep deliberately
//! dropped reference key order, and the reference's per-path insertion
//! orders (a success result puts `duration_api_ms` first and `type` near the
//! end, `error_during_execution` another order, user tool-result frames put
//! `parent_tool_use_id` before `session_id`, a replay echo another) are not
//! replicated. Presence follows the reference: a tag first, the
//! always-emitted fields including their explicit nulls, then the optional
//! fields the builder supplied, then the carried extra keys flattened at the
//! top level, always after the modelled fields. In [`ResultFrame`] the
//! always-emitted `uuid` follows the optional fields and precedes the
//! extras.

use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};
use serde_json::Value;

use super::{Extras, TerminalReason, serialize_js_number};

/// An `f64` serialized through [`serialize_js_number`]: an integral value
/// prints without a fraction and a non-finite value as `null`.
struct JsNumber(f64);

impl Serialize for JsNumber {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_js_number(&self.0, serializer)
    }
}

/// A usage counter as the outbound writer prints it.
///
/// A finite numeric sum is a JSON number, written without a fractional part
/// when it is integral; a non-finite sum is `null`. Both follow
/// [`serialize_js_number`]. A counter that arrived as a string stays a
/// string, keeping spellings like `"010"` that numeric parsing would lose.
#[derive(Debug, Clone, PartialEq)]
pub enum UsageCount {
    /// A numeric counter. Non-finite values serialize as `null`.
    Number(f64),
    /// A counter that stayed a string through JavaScript concatenation.
    Text(String),
    /// An explicit `null`.
    Null,
}

impl Serialize for UsageCount {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Number(value) => serialize_js_number(value, serializer),
            Self::Text(text) => serializer.serialize_str(text),
            Self::Null => serializer.serialize_unit(),
        }
    }
}

/// The `output_tokens_details` object of a result usage block.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageDetails {
    /// Thinking tokens counted in the response.
    pub thinking_tokens: UsageCount,
}

/// The `server_tool_use` object of a result usage block.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerToolUseUsage {
    /// WebSearch requests the response made.
    pub web_search_requests: UsageCount,
    /// WebFetch requests the response made.
    pub web_fetch_requests: UsageCount,
}

/// The `cache_creation` object of a result usage block.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CacheCreationUsage {
    /// Tokens written to the one-hour cache.
    pub ephemeral_1h_input_tokens: UsageCount,
    /// Tokens written to the five-minute cache.
    pub ephemeral_5m_input_tokens: UsageCount,
}

/// The eleven-key `usage` object a result frame carries.
///
/// Every key is always emitted, in this type's documented order. `extras`
/// flattens any further carried keys at the end and is skipped when empty.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageFrame {
    /// Input tokens counted for the turn.
    pub input_tokens: UsageCount,
    /// Tokens written to the prompt cache.
    pub cache_creation_input_tokens: UsageCount,
    /// Tokens read from the prompt cache.
    pub cache_read_input_tokens: UsageCount,
    /// Output tokens counted for the turn.
    pub output_tokens: UsageCount,
    /// Thinking-token breakdown.
    pub output_tokens_details: UsageDetails,
    /// Server-tool request counts.
    pub server_tool_use: ServerToolUseUsage,
    /// Service tier the request used, `"standard"` when unset.
    pub service_tier: String,
    /// Cache-creation breakdown.
    pub cache_creation: CacheCreationUsage,
    /// Inference geography, empty when unset.
    pub inference_geo: String,
    /// Iterations the response reported; normally empty.
    pub iterations: Vec<Value>,
    /// Response speed, `"standard"` when unset.
    pub speed: String,
    /// Wire fields forge does not model, emitted at the top level.
    #[serde(flatten, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: Extras,
}

/// The `type: "result"` frame closing a turn.
///
/// `type`, `subtype`, `session_id`, `is_error`, `num_turns`, `duration_ms`,
/// `duration_api_ms`, `stop_reason` (null when absent), `total_cost_usd`
/// (null when non-finite), `usage`, `modelUsage` and `permission_denials`
/// are always emitted, in that order, followed by any supplied optional
/// fields and then the always-emitted `uuid`. `terminal_reason`, `errors`,
/// `result` and `structured_output` are omitted when `None`. `extras`
/// flattens the carried keys (`fast_mode_state`, `subagent_stats`,
/// `result_index`, `queued_turn_count`, `local_command`, timings and the
/// rest) at the end.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultFrame {
    /// Result subtype such as `"success"` or `"error_during_execution"`.
    pub subtype: String,
    /// Session the result belongs to.
    pub session_id: String,
    /// Whether the turn closed as an error.
    pub is_error: bool,
    /// Turns the turn counted.
    pub num_turns: u64,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// API duration in milliseconds.
    pub duration_api_ms: u64,
    /// Stop reason, emitted as `null` when `None`.
    pub stop_reason: Option<String>,
    /// Total cost in USD, written through `JsNumber` (an integral value
    /// prints without a fraction) and emitted as `null` when non-finite.
    pub total_cost_usd: f64,
    /// Usage block, always emitted.
    pub usage: UsageFrame,
    /// Per-model usage object, emitted under `modelUsage`.
    pub model_usage: Value,
    /// Permission denials recorded for the turn.
    pub permission_denials: Vec<Value>,
    /// Terminal reason, omitted when `None`; an `Unknown` value passes its
    /// raw wire string through.
    pub terminal_reason: Option<TerminalReason>,
    /// Error strings, omitted when `None`.
    pub errors: Option<Vec<String>>,
    /// Result text, omitted when `None`.
    pub result: Option<String>,
    /// Structured output value, omitted when `None`.
    pub structured_output: Option<Value>,
    /// Result frame uuid, always emitted after the optional fields.
    pub uuid: String,
    /// Wire fields forge does not model, emitted at the top level.
    pub extras: Extras,
}

impl Serialize for ResultFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", "result")?;
        map.serialize_entry("subtype", &self.subtype)?;
        map.serialize_entry("session_id", &self.session_id)?;
        map.serialize_entry("is_error", &self.is_error)?;
        map.serialize_entry("num_turns", &self.num_turns)?;
        map.serialize_entry("duration_ms", &self.duration_ms)?;
        map.serialize_entry("duration_api_ms", &self.duration_api_ms)?;
        map.serialize_entry("stop_reason", &self.stop_reason)?;
        map.serialize_entry("total_cost_usd", &JsNumber(self.total_cost_usd))?;
        map.serialize_entry("usage", &self.usage)?;
        map.serialize_entry("modelUsage", &self.model_usage)?;
        map.serialize_entry("permission_denials", &self.permission_denials)?;
        if let Some(terminal_reason) = &self.terminal_reason {
            map.serialize_entry("terminal_reason", terminal_reason)?;
        }
        if let Some(errors) = &self.errors {
            map.serialize_entry("errors", errors)?;
        }
        if let Some(result) = &self.result {
            map.serialize_entry("result", result)?;
        }
        if let Some(structured_output) = &self.structured_output {
            map.serialize_entry("structured_output", structured_output)?;
        }
        map.serialize_entry("uuid", &self.uuid)?;
        for (key, value) in &self.extras {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

/// The `type: "stream_event"` frame carrying one raw API stream event.
///
/// `parent_tool_use_id` is always emitted, `null` when the frame ran outside
/// a dispatch. `extras` flattens the stamped `user_message_uuid`,
/// `user_message_uuids`, `ttft_ms` and any other carried keys.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamEventFrame {
    /// The raw API stream event.
    pub event: Value,
    /// Session the event belongs to.
    pub session_id: String,
    /// Dispatch the event ran under, emitted as `null` when `None`.
    pub parent_tool_use_id: Option<String>,
    /// Frame uuid.
    pub uuid: String,
    /// Wire fields forge does not model, emitted at the top level.
    pub extras: Extras,
}

impl Serialize for StreamEventFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", "stream_event")?;
        map.serialize_entry("event", &self.event)?;
        map.serialize_entry("session_id", &self.session_id)?;
        map.serialize_entry("parent_tool_use_id", &self.parent_tool_use_id)?;
        map.serialize_entry("uuid", &self.uuid)?;
        for (key, value) in &self.extras {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

/// The `type: "assistant"` frame carrying one constructed assistant message
/// or block.
///
/// This is the shape of the reference CLI's constructed assistant frames: the
/// port's assistant_event, block-emitter and synthetic builders all emit
/// `parent_tool_use_id` (null or string), `session_id`, a string `uuid`, a
/// string `timestamp` and the raw message envelope. Verbatim replay echoes of
/// inbound assistant lines under `--replay-user-messages` (a raw
/// `{type, uuid, message}` frame with no `session_id`, `parent_tool_use_id`
/// or `timestamp` and an any-JSON `uuid`) are emitted verbatim as raw
/// frames, not through this type; that path stays a raw [`Value`].
///
/// `message` is the API message envelope passed through verbatim as a
/// [`Value`]: the constructed builder keeps the API message object's own
/// fields and their absence (nulls it keeps, keys it omits, its key order),
/// while forge's typed `AssistantEnvelope` normalizes them.
/// `parent_tool_use_id` is always emitted, `null` when the frame ran outside
/// a dispatch. `extras` flattens `request_id`, `user_message_uuid`,
/// `user_message_uuids`, `tool_use_meta`, `wire_tool_inputs`,
/// `local_command_source`, `local_command_run`, `isApiErrorMessage` and any
/// other carried keys.
#[derive(Debug, Clone, PartialEq)]
pub struct AssistantFrame {
    /// The raw API message envelope, echoed verbatim.
    pub message: Value,
    /// Dispatch the frame ran under, emitted as `null` when `None`.
    pub parent_tool_use_id: Option<String>,
    /// Session the frame belongs to.
    pub session_id: String,
    /// Frame uuid.
    pub uuid: String,
    /// RFC 3339 timestamp of the frame.
    pub timestamp: String,
    /// Wire fields forge does not model, emitted at the top level.
    pub extras: Extras,
}

impl Serialize for AssistantFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", "assistant")?;
        map.serialize_entry("message", &self.message)?;
        map.serialize_entry("parent_tool_use_id", &self.parent_tool_use_id)?;
        map.serialize_entry("session_id", &self.session_id)?;
        map.serialize_entry("uuid", &self.uuid)?;
        map.serialize_entry("timestamp", &self.timestamp)?;
        for (key, value) in &self.extras {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

/// The content of a user message: a bare string, a block array or null.
///
/// Blocks stay raw [`Value`]s so tool-result, image and unknown blocks pass
/// through verbatim. Forge's typed `ContentBlock` would add presence the
/// reference does not emit, such as `is_error: false` on a tool result.
#[derive(Debug, Clone, PartialEq)]
pub enum UserContent {
    /// A string message content, emitted as a JSON string.
    Text(String),
    /// A block array, emitted as a JSON array of the raw blocks.
    Blocks(Vec<Value>),
    /// An explicit JSON `null`: the reference accepts a user line whose
    /// `message.content` is null, and the duplicate-ack spreads that raw
    /// message back out.
    Null,
}

impl Serialize for UserContent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text(text) => serializer.serialize_str(text),
            Self::Blocks(blocks) => blocks.serialize(serializer),
            Self::Null => serializer.serialize_unit(),
        }
    }
}

/// The `message` object of a user frame.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UserMessageFrame {
    /// Message role, `"user"`.
    pub role: String,
    /// String, block-array or null content.
    pub content: UserContent,
    /// Wire fields forge does not model, emitted inside the message.
    #[serde(flatten, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: Extras,
}

/// The `type: "user"` frame carrying a user prompt, tool result or replay.
///
/// Each field is emitted in this type's documented declaration order, not the
/// reference's per-path insertion order (the reference's tool-result frames
/// put `parent_tool_use_id` before `session_id`). `parent_tool_use_id` is
/// always emitted, `null` when the frame ran outside a dispatch. `uuid` and
/// `timestamp` carry any JSON value and are emitted when present (an explicit
/// `null` stays `null`) and omitted when `None`;
/// `tool_use_result` is emitted when `Some`, including an explicit
/// `Value::Null` when a builder carried a null result. `extras` flattens
/// `isMeta`, `isReplay`, `isSynthetic`, `permissionMode`, `origin`,
/// `promptSource`, `queueSkipAttachments`, `queueTranscriptOnly` and any
/// other carried keys.
#[derive(Debug, Clone, PartialEq)]
pub struct UserFrame {
    /// The user message object.
    pub message: UserMessageFrame,
    /// Session the frame belongs to.
    pub session_id: String,
    /// Dispatch the frame ran under, emitted as `null` when `None`.
    pub parent_tool_use_id: Option<String>,
    /// Frame uuid, omitted when `None`. Carried as any JSON value: the
    /// reference's replay duplicate-ack echoes the inbound line's uuid as
    /// received, so a numeric uuid stays a number.
    pub uuid: Option<Value>,
    /// RFC 3339 timestamp of the frame, omitted when `None`. Carried as any
    /// JSON value: the duplicate-ack echoes the inbound line's timestamp as
    /// received, so a null timestamp stays `null`.
    pub timestamp: Option<Value>,
    /// Raw tool-result payload, omitted when `None`.
    pub tool_use_result: Option<Value>,
    /// Wire fields forge does not model, emitted at the top level.
    pub extras: Extras,
}

impl Serialize for UserFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", "user")?;
        map.serialize_entry("message", &self.message)?;
        map.serialize_entry("session_id", &self.session_id)?;
        map.serialize_entry("parent_tool_use_id", &self.parent_tool_use_id)?;
        if let Some(uuid) = &self.uuid {
            map.serialize_entry("uuid", uuid)?;
        }
        if let Some(timestamp) = &self.timestamp {
            map.serialize_entry("timestamp", timestamp)?;
        }
        if let Some(tool_use_result) = &self.tool_use_result {
            map.serialize_entry("tool_use_result", tool_use_result)?;
        }
        for (key, value) in &self.extras {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object_keys(value: &Value) -> Vec<&str> {
        value.as_object().expect("an object").keys().map(String::as_str).collect()
    }

    fn usage_frame() -> UsageFrame {
        UsageFrame {
            input_tokens: UsageCount::Number(12.0),
            cache_creation_input_tokens: UsageCount::Text("010".to_owned()),
            cache_read_input_tokens: UsageCount::Null,
            output_tokens: UsageCount::Number(f64::INFINITY),
            output_tokens_details: UsageDetails { thinking_tokens: UsageCount::Number(4.0) },
            server_tool_use: ServerToolUseUsage {
                web_search_requests: UsageCount::Number(1.0),
                web_fetch_requests: UsageCount::Null,
            },
            service_tier: "standard".to_owned(),
            cache_creation: CacheCreationUsage {
                ephemeral_1h_input_tokens: UsageCount::Number(2.0),
                ephemeral_5m_input_tokens: UsageCount::Number(3.5),
            },
            inference_geo: "global".to_owned(),
            iterations: vec![json!({"page": 1})],
            speed: "fast".to_owned(),
            extras: Extras::new(),
        }
    }

    fn result_frame() -> ResultFrame {
        ResultFrame {
            subtype: "success".to_owned(),
            session_id: "sess-1".to_owned(),
            is_error: false,
            num_turns: 1,
            duration_ms: 25,
            duration_api_ms: 20,
            stop_reason: None,
            total_cost_usd: 0.25,
            usage: usage_frame(),
            model_usage: json!({}),
            permission_denials: vec![],
            terminal_reason: None,
            errors: None,
            result: None,
            structured_output: None,
            uuid: "uuid-1".to_owned(),
            extras: Extras::new(),
        }
    }

    #[test]
    fn usage_frame_emits_the_eleven_keys_in_documented_order_and_the_count_shapes() {
        let mut frame = usage_frame();
        frame.extras.insert("carried_extra".to_owned(), json!("kept"));
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(
            object_keys(&value),
            vec![
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
                "output_tokens",
                "output_tokens_details",
                "server_tool_use",
                "service_tier",
                "cache_creation",
                "inference_geo",
                "iterations",
                "speed",
                "carried_extra",
            ],
        );
        assert_eq!(value["input_tokens"], json!(12));
        assert_eq!(value["cache_creation_input_tokens"], json!("010"));
        assert_eq!(value["cache_read_input_tokens"], Value::Null);
        assert_eq!(value["output_tokens"], Value::Null);
        assert_eq!(value["output_tokens_details"], json!({"thinking_tokens": 4}));
        assert_eq!(
            value["server_tool_use"],
            json!({"web_search_requests": 1, "web_fetch_requests": null}),
        );
        assert_eq!(
            object_keys(&value["server_tool_use"]),
            vec!["web_search_requests", "web_fetch_requests"],
        );
        assert_eq!(value["service_tier"], "standard");
        assert_eq!(
            value["cache_creation"],
            json!({"ephemeral_1h_input_tokens": 2, "ephemeral_5m_input_tokens": 3.5}),
        );
        assert_eq!(
            object_keys(&value["cache_creation"]),
            vec!["ephemeral_1h_input_tokens", "ephemeral_5m_input_tokens"],
        );
        assert_eq!(value["inference_geo"], "global");
        assert_eq!(value["iterations"], json!([{"page": 1}]));
        assert_eq!(value["speed"], "fast");
        assert_eq!(value["carried_extra"], "kept");
        assert!(value.get("extras").is_none());
    }

    #[test]
    fn minimal_result_frame_emits_the_always_fields_and_skips_absent_options() {
        let frame = result_frame();
        let value = serde_json::to_value(&frame).expect("serialize");
        let expected_usage = serde_json::to_value(&frame.usage).expect("serialize usage");
        assert_eq!(
            object_keys(&value),
            vec![
                "type",
                "subtype",
                "session_id",
                "is_error",
                "num_turns",
                "duration_ms",
                "duration_api_ms",
                "stop_reason",
                "total_cost_usd",
                "usage",
                "modelUsage",
                "permission_denials",
                "uuid",
            ],
        );
        assert_eq!(value["type"], "result");
        assert_eq!(value["subtype"], "success");
        assert_eq!(value["session_id"], "sess-1");
        assert_eq!(value["is_error"], false);
        assert_eq!(value["num_turns"], 1);
        assert_eq!(value["duration_ms"], 25);
        assert_eq!(value["duration_api_ms"], 20);
        assert_eq!(value["stop_reason"], Value::Null);
        assert_eq!(value["total_cost_usd"], json!(0.25));
        assert_eq!(value["usage"], expected_usage);
        assert_eq!(value["modelUsage"], json!({}));
        assert_eq!(value["permission_denials"], json!([]));
        assert_eq!(value["uuid"], "uuid-1");
    }

    #[test]
    fn full_result_frame_emits_every_optional_field_and_flattens_extras() {
        let mut frame = result_frame();
        frame.is_error = true;
        frame.stop_reason = Some("end_turn".to_owned());
        frame.model_usage = json!({"claude-x": {"inputTokens": 12}});
        frame.permission_denials = vec![json!({"tool_name": "Bash"})];
        frame.terminal_reason = Some(TerminalReason::ApiError);
        frame.errors = Some(vec!["boom".to_owned()]);
        frame.result = Some("finished".to_owned());
        frame.structured_output = Some(json!({"answer": 42}));
        frame.extras.insert("local_command".to_owned(), json!("clear"));
        frame.extras.insert("result_index".to_owned(), json!(2));
        let value = serde_json::to_value(&frame).expect("serialize");
        let expected_usage = serde_json::to_value(&frame.usage).expect("serialize usage");
        assert_eq!(
            object_keys(&value),
            vec![
                "type",
                "subtype",
                "session_id",
                "is_error",
                "num_turns",
                "duration_ms",
                "duration_api_ms",
                "stop_reason",
                "total_cost_usd",
                "usage",
                "modelUsage",
                "permission_denials",
                "terminal_reason",
                "errors",
                "result",
                "structured_output",
                "uuid",
                "local_command",
                "result_index",
            ],
        );
        assert_eq!(value["type"], "result");
        assert_eq!(value["is_error"], true);
        assert_eq!(value["stop_reason"], "end_turn");
        assert_eq!(value["usage"], expected_usage);
        assert_eq!(value["modelUsage"], json!({"claude-x": {"inputTokens": 12}}));
        assert_eq!(value["permission_denials"], json!([{"tool_name": "Bash"}]));
        assert_eq!(value["terminal_reason"], "api_error");
        assert_eq!(value["errors"], json!(["boom"]));
        assert_eq!(value["result"], "finished");
        assert_eq!(value["structured_output"], json!({"answer": 42}));
        assert_eq!(value["local_command"], "clear");
        assert_eq!(value["result_index"], 2);
        assert!(value.get("extras").is_none());
    }

    #[test]
    fn non_finite_total_cost_serializes_as_null() {
        let mut frame = result_frame();
        frame.total_cost_usd = f64::INFINITY;
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(value["total_cost_usd"], Value::Null);
    }

    #[test]
    fn total_cost_serializes_in_js_number_spelling() {
        let mut frame = result_frame();
        frame.total_cost_usd = 0.0;
        assert_eq!(serde_json::to_value(&frame).expect("serialize")["total_cost_usd"], json!(0),);
        frame.total_cost_usd = 12.0;
        assert_eq!(serde_json::to_value(&frame).expect("serialize")["total_cost_usd"], json!(12),);
        frame.total_cost_usd = 0.25;
        assert_eq!(serde_json::to_value(&frame).expect("serialize")["total_cost_usd"], json!(0.25),);
    }

    #[test]
    fn terminal_reason_serializes_known_and_unknown_reasons_as_wire_strings() {
        let mut frame = result_frame();
        frame.terminal_reason = Some(TerminalReason::ApiError);
        assert_eq!(
            serde_json::to_value(&frame).expect("serialize")["terminal_reason"],
            "api_error",
        );
        frame.terminal_reason = Some(TerminalReason::Unknown("future_reason".to_owned()));
        assert_eq!(
            serde_json::to_value(&frame).expect("serialize")["terminal_reason"],
            "future_reason",
        );
    }

    #[test]
    fn stream_event_frame_emits_the_null_parent_and_flattened_extras() {
        let event = json!({"type": "message_start", "message": {"id": "msg_1"}});
        let mut extras = Extras::new();
        extras.insert("user_message_uuid".to_owned(), json!("um-1"));
        extras.insert("user_message_uuids".to_owned(), json!(["um-1"]));
        extras.insert("ttft_ms".to_owned(), json!(15));
        let frame = StreamEventFrame {
            event: event.clone(),
            session_id: "sess-1".to_owned(),
            parent_tool_use_id: None,
            uuid: "ev-1".to_owned(),
            extras,
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(
            object_keys(&value),
            vec![
                "type",
                "event",
                "session_id",
                "parent_tool_use_id",
                "uuid",
                "user_message_uuid",
                "user_message_uuids",
                "ttft_ms",
            ],
        );
        assert_eq!(value["type"], "stream_event");
        assert_eq!(value["event"], event);
        assert_eq!(value["session_id"], "sess-1");
        assert_eq!(value["parent_tool_use_id"], Value::Null);
        assert_eq!(value["uuid"], "ev-1");
        assert_eq!(value["ttft_ms"], 15);
        let mut dispatched = frame.clone();
        dispatched.parent_tool_use_id = Some("toolu_1".to_owned());
        let value = serde_json::to_value(&dispatched).expect("serialize");
        assert_eq!(value["parent_tool_use_id"], "toolu_1");
    }

    #[test]
    fn assistant_frame_passes_the_message_verbatim_and_emits_the_outer_fields() {
        let message = json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-x",
            "content": [{"type": "text", "text": "hi"}],
            "stop_reason": null,
            "unknown_field": {"nested": [1, 2]},
        });
        let mut extras = Extras::new();
        extras.insert("request_id".to_owned(), json!("req-1"));
        extras.insert("isApiErrorMessage".to_owned(), json!(false));
        let frame = AssistantFrame {
            message: message.clone(),
            parent_tool_use_id: None,
            session_id: "sess-1".to_owned(),
            uuid: "a-1".to_owned(),
            timestamp: "2026-12-29T00:00:00.000Z".to_owned(),
            extras,
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(
            object_keys(&value),
            vec![
                "type",
                "message",
                "parent_tool_use_id",
                "session_id",
                "uuid",
                "timestamp",
                "request_id",
                "isApiErrorMessage",
            ],
        );
        assert_eq!(value["type"], "assistant");
        assert_eq!(value["message"], message);
        assert_eq!(
            value["message"].as_object().expect("a message object").get("stop_reason"),
            Some(&Value::Null),
        );
        assert_eq!(value["parent_tool_use_id"], Value::Null);
        assert_eq!(value["session_id"], "sess-1");
        assert_eq!(value["uuid"], "a-1");
        assert_eq!(value["timestamp"], "2026-12-29T00:00:00.000Z");
        assert_eq!(value["request_id"], "req-1");
        assert_eq!(value["isApiErrorMessage"], false);
        let text = serde_json::to_string(&frame).expect("serialize");
        assert!(text.contains(&format!("\"message\":{message}")));
        let mut dispatched = frame.clone();
        dispatched.parent_tool_use_id = Some("toolu_1".to_owned());
        let value = serde_json::to_value(&dispatched).expect("serialize");
        assert_eq!(value["parent_tool_use_id"], "toolu_1");
    }

    #[test]
    fn user_frame_text_content_serializes_as_a_string_with_extras_flattened() {
        let mut extras = Extras::new();
        extras.insert("isMeta".to_owned(), json!(true));
        extras.insert("isReplay".to_owned(), json!(true));
        extras.insert("queueSkipAttachments".to_owned(), json!(true));
        let mut message_extras = Extras::new();
        message_extras.insert("promptSource".to_owned(), json!("cli"));
        let frame = UserFrame {
            message: UserMessageFrame {
                role: "user".to_owned(),
                content: UserContent::Text("hello".to_owned()),
                extras: message_extras,
            },
            session_id: "sess-1".to_owned(),
            parent_tool_use_id: None,
            uuid: Some(json!("u-1")),
            timestamp: Some(json!("2026-12-29T00:00:00.000Z")),
            tool_use_result: Some(json!("done")),
            extras,
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(
            object_keys(&value),
            vec![
                "type",
                "message",
                "session_id",
                "parent_tool_use_id",
                "uuid",
                "timestamp",
                "tool_use_result",
                "isMeta",
                "isReplay",
                "queueSkipAttachments",
            ],
        );
        assert_eq!(value["type"], "user");
        assert_eq!(object_keys(&value["message"]), vec!["role", "content", "promptSource"]);
        assert_eq!(value["message"]["role"], "user");
        assert_eq!(value["message"]["content"], json!("hello"));
        assert_eq!(value["message"]["promptSource"], "cli");
        assert!(value["message"].get("extras").is_none());
        assert_eq!(value["session_id"], "sess-1");
        assert_eq!(value["parent_tool_use_id"], Value::Null);
        assert_eq!(value["uuid"], "u-1");
        assert_eq!(value["timestamp"], "2026-12-29T00:00:00.000Z");
        assert_eq!(value["tool_use_result"], "done");
        assert_eq!(value["isMeta"], true);
        assert_eq!(value["isReplay"], true);
        assert_eq!(value["queueSkipAttachments"], true);
        let mut dispatched = frame.clone();
        dispatched.parent_tool_use_id = Some("toolu_1".to_owned());
        let value = serde_json::to_value(&dispatched).expect("serialize");
        assert_eq!(value["parent_tool_use_id"], "toolu_1");
    }

    #[test]
    fn user_frame_blocks_stay_verbatim_and_absent_options_are_skipped() {
        let blocks = vec![
            json!({"type": "tool_result", "tool_use_id": "t-1", "content": "ok", "carried": 1}),
            json!({"type": "image", "source": {"type": "base64", "data": "AA=="}}),
        ];
        let frame = UserFrame {
            message: UserMessageFrame {
                role: "user".to_owned(),
                content: UserContent::Blocks(blocks.clone()),
                extras: Extras::new(),
            },
            session_id: "sess-1".to_owned(),
            parent_tool_use_id: None,
            uuid: None,
            timestamp: None,
            tool_use_result: None,
            extras: Extras::new(),
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(
            object_keys(&value),
            vec!["type", "message", "session_id", "parent_tool_use_id"],
        );
        assert_eq!(value["message"]["content"], json!(blocks));
        assert_eq!(value["parent_tool_use_id"], Value::Null);
        let text = serde_json::to_string(&frame).expect("serialize");
        let first = blocks[0].to_string();
        assert!(text.contains(&format!("\"content\":[{first}")));
    }

    #[test]
    fn user_frame_emits_an_explicit_null_tool_use_result_when_some() {
        let frame = UserFrame {
            message: UserMessageFrame {
                role: "user".to_owned(),
                content: UserContent::Blocks(vec![
                    json!({"type": "tool_result", "tool_use_id": "t-1", "content": "ok"}),
                ]),
                extras: Extras::new(),
            },
            session_id: "sess-1".to_owned(),
            parent_tool_use_id: None,
            uuid: None,
            timestamp: None,
            tool_use_result: Some(Value::Null),
            extras: Extras::new(),
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert!(value.as_object().is_some_and(|object| object.contains_key("tool_use_result")));
        assert_eq!(value["tool_use_result"], Value::Null);
    }

    #[test]
    fn user_frame_echoes_any_json_uuid_and_timestamp_as_received() {
        let frame = UserFrame {
            message: UserMessageFrame {
                role: "user".to_owned(),
                content: UserContent::Text("hello".to_owned()),
                extras: Extras::new(),
            },
            session_id: "sess-1".to_owned(),
            parent_tool_use_id: None,
            uuid: Some(json!(42)),
            timestamp: Some(Value::Null),
            tool_use_result: None,
            extras: Extras::new(),
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(value["uuid"], json!(42));
        assert!(value["timestamp"].is_null());
        assert!(value.as_object().is_some_and(|object| object.contains_key("timestamp")));
    }

    #[test]
    fn user_content_null_serializes_as_json_null() {
        let frame = UserFrame {
            message: UserMessageFrame {
                role: "user".to_owned(),
                content: UserContent::Null,
                extras: Extras::new(),
            },
            session_id: "sess-1".to_owned(),
            parent_tool_use_id: None,
            uuid: None,
            timestamp: None,
            tool_use_result: None,
            extras: Extras::new(),
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(value["message"]["content"], Value::Null);
        assert!(value["message"].as_object().is_some_and(|object| object.contains_key("content")));
    }
}
