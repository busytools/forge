//! Stream-json line encode / decode.

use serde_json::{Value, json};

use crate::cli::control::ControlRequest;
use crate::cli::messages::Message;

/// Error from encoding a local stream-json payload.
///
/// The codec's own error, so the wire vocabulary carries no dependency on
/// the SDK's error type; the SDK converts it into its own `Error::Encode`.
#[derive(Debug)]
pub struct CodecError {
    /// What was being encoded.
    pub context: &'static str,
    /// The underlying serde error.
    pub source: serde_json::Error,
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "failed to encode local {}: {}", self.context, self.source)
    }
}

impl std::error::Error for CodecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// A single stream-json line from the subprocess - either a regular message
/// or a control request.
#[derive(Debug, Clone)]
pub enum DecodedLine {
    /// An assistant/user/system/result message.
    ///
    /// Boxed: a `Message` is 536 bytes and every other variant here is a
    /// fraction of that (clippy::large_enum_variant). The value is decoded
    /// once per line and moved straight into the reader, so the
    /// indirection costs one allocation and saves the enum being 536
    /// bytes wherever a line is passed around.
    Message(Box<Message>),
    /// A control request (e.g. permission check, MCP message, hook callback).
    ///
    /// Boxed for the same reason as [`Self::Message`]: it is 312 bytes of
    /// its own and is dispatched once and dropped.
    Control(Box<ControlRequest>),
    /// The CLI has withdrawn a previously-issued `control_request` - the
    /// handler matching `request_id` should be cancelled if still in flight.
    /// Wire shape `{"type":"control_cancel_request","request_id":"..."}`
    ///.
    ControlCancel {
        /// `request_id` of the `control_request` being withdrawn.
        request_id: String,
    },
    /// The CLI is responding to an outbound `control_request` we sent
    /// (initialize, interrupt, `set_permission_mode`, …). These arrive on
    /// stdout and are normally consumed synchronously by the client's
    /// outbound-control wait loop - the read-dispatch loop in
    /// the SDK's client events stream never sees them.
    /// Represented here so callers (the decode tests, debug captures) can
    /// recognise and categorise the frame instead of mis-flagging it as
    /// `Unknown`.
    ControlResponse {
        /// `request_id` of the outbound `control_request` this responds to.
        request_id: String,
        /// Full JSON payload - useful for inspection and replay.
        raw: Value,
    },
    /// Forward-compat fallback: the CLI emitted a frame with an unrecognised
    /// top-level `type` field. Forge-sdk doesn't crash on these - it logs
    /// a warning via `tracing::warn!` in the dispatch path and lets the
    /// reader continue. Callers can detect and report these explicitly by
    /// matching this variant.
    ///
    /// `type_str` is the raw `type` field value the CLI sent; `raw` is the
    /// full JSON object for inspection / logging / replay. Neither is
    /// typed - by definition, we don't know what this frame is.
    Unknown {
        /// The unrecognised `type` field value.
        type_str: String,
        /// Full JSON payload for later inspection.
        raw: Value,
    },
    /// A line that failed to decode: not valid JSON, or valid JSON that
    /// matched no message shape. Typed rather than an `Err` so the read
    /// loop skips the line and continues - a per-line decode failure
    /// must not end the session, the same rule `Unknown` applies to
    /// unknown types. The reader warns with the line number, reason and
    /// a 160-char excerpt, and answers a corrupt `control_request` that
    /// carries a `request_id`.
    Malformed {
        /// 1-based number of the offending line.
        line: u64,
        /// Why the line failed to decode.
        reason: String,
    },
}

/// Decode one stream-json line, dispatching on the `type` field.
///
/// Returns one of [`DecodedLine`]'s variants and never fails. For
/// forward-compat with future `claude` CLI releases, any top-level
/// `type` value forge-sdk doesn't recognise lands in
/// [`DecodedLine::Unknown`], and a line that cannot be decoded at all
/// lands in [`DecodedLine::Malformed`] - callers can detect both by
/// matching the variant.
/// The SDK's read loop warns on either and continues reading.
pub fn decode_dispatch(line: &str, line_number: u64) -> DecodedLine {
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(e) => {
            return DecodedLine::Malformed {
                line: line_number,
                reason: format!("invalid JSON: {e}"),
            };
        }
    };
    let Some(ty) = value.get("type").and_then(|v| v.as_str()) else {
        return DecodedLine::Malformed {
            line: line_number,
            reason: "missing `type` field".to_string(),
        };
    };
    match ty {
        "control_request" => match serde_json::from_value::<ControlRequest>(value) {
            Ok(req) => DecodedLine::Control(Box::new(req)),
            Err(e) => DecodedLine::Malformed { line: line_number, reason: e.to_string() },
        },
        "control_cancel_request" => {
            let request_id = value.get("request_id").and_then(Value::as_str);
            match request_id {
                Some(rid) => DecodedLine::ControlCancel { request_id: rid.to_string() },
                None => DecodedLine::Malformed {
                    line: line_number,
                    reason: "control_cancel_request missing `request_id`".to_string(),
                },
            }
        }
        "control_response" => {
            // `response.request_id` is where the CLI echoes the
            // request_id we originally sent. A `control_response` with
            // no `request_id` is wire corruption - route it through
            // `DecodedLine::Unknown` so callers see an unknown frame
            // rather than a "valid" ControlResponse. The reader loop
            // warns and surfaces an unknown frame as `Message::Unknown`
            // on `ClientEvents`.
            match value.pointer("/response/request_id").and_then(Value::as_str) {
                Some(rid) => {
                    DecodedLine::ControlResponse { request_id: rid.to_string(), raw: value }
                }
                None => DecodedLine::Unknown {
                    type_str: "control_response (missing /response/request_id)".to_string(),
                    raw: value,
                },
            }
        }
        "assistant" | "user" | "system" | "result" | "rate_limit_event" | "stream_event"
        | "command_lifecycle" | "error" => match serde_json::from_value::<Message>(value) {
            Ok(msg) => DecodedLine::Message(Box::new(msg)),
            Err(e) => DecodedLine::Malformed { line: line_number, reason: e.to_string() },
        },
        "tool_progress" => {
            // A heartbeat that fails to fit is an unrecognised shape,
            // not a corrupt line: degrade to `Unknown` so callers see
            // an unknown frame rather than a corrupt line.
            match serde_json::from_value::<Message>(value.clone()) {
                Ok(msg) => DecodedLine::Message(Box::new(msg)),
                Err(_) => DecodedLine::Unknown {
                    type_str: "tool_progress (unparseable payload)".to_string(),
                    raw: value,
                },
            }
        }
        other => DecodedLine::Unknown { type_str: other.to_string(), raw: value },
    }
}

/// Encode a user prompt as one line of stream-json input.
///
/// Returns a string terminated by `\n` suitable for writing directly to the
/// subprocess's stdin.
///
/// `uuid` is the prompt's own id, and it is stamped on every frame: the CLI
/// emits that prompt's `command_lifecycle` frames (queued, started, …) only
/// when the frame carries one (measured: zero frames without), and a reused id
/// makes the CLI drop the prompt outright with no error anywhere. Mint a fresh
/// one per send (the SDK's `request_id::next_prompt_id`).
///
/// # Errors
///
/// [`CodecError`] wrapping a JSON serialization failure (extraordinarily
/// rare for string inputs; included for totality).
pub fn encode_user_prompt(
    prompt: &str,
    session_id: &str,
    uuid: &str,
) -> Result<String, CodecError> {
    // The CLI accepts both the bare-string and
    // `[{"type":"text","text":prompt}]` shapes for `content` on
    // user turns. forge-sdk emits the simpler bare-string form.
    let payload = json!({
        "type": "user",
        "message": {"role": "user", "content": prompt},
        "session_id": session_id,
        "parent_tool_use_id": null,
        "uuid": uuid,
    });
    let mut line = serde_json::to_string(&payload)
        .map_err(|e| CodecError { context: "user prompt", source: e })?;
    line.push('\n');
    Ok(line)
}

/// Encode a user-turn line with structured content blocks (text +
/// image) as the message body. Use this when the prompt includes
/// images or other non-text blocks; for plain text use
/// [`encode_user_prompt`] which emits the simpler bare-string form.
///
/// `content` is forwarded verbatim as the message body's `content`
/// field - callers must build CLI-compatible block objects (e.g.
/// `{"type":"text","text":"..."}`,
/// `{"type":"image","source":{...}}`).
///
/// `uuid` is stamped as it is on the text form, for the same reason.
///
/// # Errors
///
/// [`CodecError`] wrapping a JSON serialization failure.
pub fn encode_user_prompt_with_content(
    content: &[Value],
    session_id: &str,
    uuid: &str,
) -> Result<String, CodecError> {
    let payload = json!({
        "type": "user",
        "message": {"role": "user", "content": content},
        "session_id": session_id,
        "parent_tool_use_id": null,
        "uuid": uuid,
    });
    let mut line = serde_json::to_string(&payload)
        .map_err(|e| CodecError { context: "user prompt blocks", source: e })?;
    line.push('\n');
    Ok(line)
}
