//! The remote transports: legacy HTTP+SSE and streamable HTTP, with their
//! wire headers, proxy preflight, modern-era listing and session recovery.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::call::{CallActivity, ConnectionActivity};
use crate::client::{
    InputRequiredReplay, PendingToolCall, ToolCallOutcome, call_params_with_replay,
    remote_cancel_handle,
};
use crate::config::{
    CLIENT_INFO, DISCOVER_PROBE_ID, DISCOVER_VERSION, DeferredToolsOwner, MCP_TIMEOUT_SENTENCE,
    PROTOCOL_VERSION, RemoteAuth, connect_budget, modern_listen_timeout, modern_protocol,
};
use crate::elicitation::{
    PendingRequestAbortGuard, cancel_server_request_notification, elicitation_complete,
    handle_server_notification, spawn_answer_server_request_later,
};
use crate::host::{Host, TunnelStatus};
use crate::list::{
    ListFailureKind, RequestFailure, fetch_resource_rows, list_all_walk, list_modern_tools_checked,
    list_walk_checked, response_request_failure,
};
use crate::skills::parse_skill_read_text;
use crate::support::{
    DeepJson, ParseFailure, base64_encode, js_number, js_trim, json_text, parse_json_checked,
    parse_json_frame_checked, parse_json_raw_checked,
};
use crate::tools::{
    ToolsChanged, capability_advertised, modern_listen_filter, tools_capability_advertised,
};
use crate::transport::schema::{
    CompiledOutputSchema, ListPageFailure, ModernListings, classify_probe_body, classify_probe_sse,
    enveloped_params, initialize_result_failure, modern_server_info, output_validator_for_tool,
};
use crate::transport::stdio::{
    Incoming, ResponseRouter, RouterCloseGuard, ToolCallError, called_result, called_tool_result,
    names_session_expiry,
};
use crate::transport::stream::{
    InitialListenAck, ListenLadder, MAX_MCP_EVENTS, MCP_TIMEOUT, ResponseStreamDispatch,
    capped_body, delivered_jsonrpc_error, json_depth_refusal_sentence, json_parse_sentence,
    message_union_dump, modern_listen_watcher, probe_timeout_sentence, read_response_frames,
    read_sse,
};
use crate::transport::{
    Handshake, NegotiatedEra, Negotiation, listen_denylisted, negotiation_env,
    report_json_parser_unavailable_for, report_json_too_deep_for,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RemoteKind {
    Sse,
    Http,
}

/// One Server-Sent-Events frame.
pub(crate) struct SseEvent {
    pub(crate) event: String,
    pub(crate) data: String,
}

/// The reference's SSE-stream reconnection options: the first reconnect waits
/// 1 s, each later one grows by 1.5x up to 30 s, at most two reconnects run
/// after a stream ends, and an opened stream resets the attempt count. A
/// `retry:` field on the stream replaces the computed delay.
pub(crate) const STREAM_RECONNECT_INITIAL_DELAY_MS: u64 = 1000;
pub(crate) const STREAM_RECONNECT_MAX_DELAY_MS: u64 = 30000;
pub(crate) const STREAM_RECONNECT_MAX_RETRIES: u32 = 2;

/// The reference's `_getNextReconnectionDelay`: the server's `retry:` value
/// when the stream carried one, else `min(initial * 1.5^attempt, max)`.
pub(crate) fn stream_reconnect_delay(server_retry_ms: Option<u64>, attempt: u32) -> Duration {
    if let Some(millis) = server_retry_ms {
        return Duration::from_millis(millis);
    }
    let mut millis = STREAM_RECONNECT_INITIAL_DELAY_MS;
    for _ in 0..attempt {
        millis = (millis.saturating_mul(3) / 2).min(STREAM_RECONNECT_MAX_DELAY_MS);
    }
    Duration::from_millis(millis)
}

/// The reference's replay-stream retry ladder (measured 2026-11-28):
/// each destroyed live stream counts a failure; a healthy reconnect does not
/// reset the counter; the third consecutive failure closes the connection and
/// posts the server name to the reconnect queue, which drops the client and
/// re-dials.
#[derive(Default)]
pub(crate) struct RetryLadder {
    /// Consecutive read errors since the last fresh transport.
    failures: u32,
}

/// A value shared between a remote client and its stream reader: a legacy
/// SSE reconnect's `endpoint` event updates the POST target every POST path
/// reads, and the negotiated protocol version reaches the reader's re-dial.
/// The stdio client and its reader share one the same way, for the negotiated
/// protocol version (the modern-era drop) and the probe-in-flight state.
#[derive(Clone)]
pub(crate) struct SharedCell<T>(std::sync::Arc<std::sync::Mutex<T>>);

impl<T: Clone> SharedCell<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(value)))
    }

    pub(crate) fn get(&self) -> T {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub(crate) fn set(&self, value: T) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = value;
    }

    pub(crate) fn update<R>(&self, update: impl FnOnce(&mut T) -> R) -> R {
        update(&mut self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

/// The legacy SSE reader's terminal endpoint error and the connect's
/// handshake completion in one state under one lock, so the two orderings
/// are exclusive: an error after completion asks the host to re-dial, while
/// an error before completion fails the connect and queues no reconnect.
#[derive(Clone, Default)]
pub(crate) struct LegacySseState {
    pub(crate) error: Option<String>,
    pub(crate) handshake_complete: bool,
}

impl LegacySseState {
    /// The reader records its terminal endpoint error and answers whether
    /// the handshake had completed (so the host should be asked to re-dial).
    pub(crate) fn close_with_error(&mut self, error: String) -> bool {
        self.error = Some(error);
        self.handshake_complete
    }

    /// The connect completes the handshake unless an error was recorded;
    /// refuses with that error otherwise.
    pub(crate) fn complete(&mut self) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        self.handshake_complete = true;
        Ok(())
    }
}

/// Why the legacy SSE connect's endpoint wait gave up: the stream ended
/// before an `endpoint` event arrived (the connect wraps this in
/// `SSE error: `), or an `endpoint` event failed `resolve_endpoint` (reported
/// raw).
pub(crate) enum LegacySseOutcome {
    StreamEnd(String),
    Endpoint(String),
}

/// The legacy SSE reader's per-stream endpoint state: every stream's
/// `endpoint` event resolves against the original stream URL and moves the
/// shared POST target; a failed resolution stops the reader and fails the
/// connect.
pub(crate) struct LegacySseReader {
    pub(crate) stream_url: String,
    pub(crate) endpoint: SharedCell<String>,
    /// Whether any stream has carried a valid `endpoint` event.
    pub(crate) seen: bool,
    /// The first `endpoint` event that failed `resolve_endpoint`.
    pub(crate) error: Option<String>,
    /// The connection's shared handshake state: once the connect completed,
    /// only the connect's endpoint wait needs endpoint ordering, so a
    /// reconnect's events are delivered without a quiet window.
    pub(crate) legacy_state: SharedCell<LegacySseState>,
}

impl LegacySseReader {
    /// Whether the connect's handshake finished on this connection.
    pub(crate) fn handshake_complete(&self) -> bool {
        self.legacy_state.get().handshake_complete
    }
}

/// The EventSource polyfill's reconnect delay when no frame carried a
/// `retry:` value.
pub(crate) const LEGACY_SSE_RECONNECT_DELAY_MS: u64 = 3000;

/// An SSE or streamable-HTTP MCP client.
pub(crate) struct RemoteClient {
    /// The host seam, cloned from the dialing caller.
    host: Host,
    pub(crate) kind: RemoteKind,
    http: reqwest::Client,
    /// The POST target: the endpoint event's URL for SSE, the config URL for
    /// streamable HTTP. Shared with the legacy SSE reader so a reconnect's
    /// endpoint event moves every POST path.
    pub(crate) endpoint: SharedCell<String>,
    headers: BTreeMap<String, String>,
    user_agent: String,
    /// The status of the last response; the connect's auth-required path reads
    /// it rather than the request's own sentence (measured 2026-11-26).
    last_status: std::sync::Arc<std::sync::Mutex<Option<u16>>>,
    /// Shared with the dial's `RemoteAuth`: the discover probe timed out.
    probe_timed_out: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Shared with the dial's `RemoteAuth`: the discover probe failed before
    /// answering.
    probe_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The config key, which an elicitation hook input names.
    server: String,
    /// The `mcp-session-id`, shared with the dispatcher so its replies and the
    /// client's own requests read and rotate one value.
    session_id: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// An HTTP request that failed as a session expiry: a 404, or a 400 whose
    /// body names a missing or expired session, on a carried session. Consumed
    /// by the locked tool-call recovery, which clears it before its own round
    /// so an earlier request's latch cannot answer for it (measured
    /// 2026-12-13).
    session_expired: bool,
    /// The negotiated protocol version; shared with the legacy SSE reader so
    /// a re-dial carries `mcp-protocol-version` once the handshake set it.
    protocol: SharedCell<Option<String>>,
    /// The terminal sentence the legacy SSE reader ended on (an unresolvable
    /// `endpoint` event) and whether the legacy handshake finished, in one
    /// state shared by the connect, the reader and the dispatcher: a closed
    /// router or connect reports the sentence instead of the generic close
    /// sentence, and an endpoint error after the handshake asks the host to
    /// re-dial the server while a connect-time error is left to the connect's
    /// own failure path.
    legacy_state: SharedCell<LegacySseState>,
    next_id: u64,
    /// Messages arriving on the long-lived stream, until `start_reader` hands
    /// the stream to the dispatcher.
    events: Option<mpsc::Receiver<SseEvent>>,
    /// The dispatcher's id-keyed response router once it owns the stream:
    /// server requests and notifications are handled there, and responses
    /// reach their waiter by JSON-RPC id, so concurrent calls overlap.
    pub(crate) responses: Option<std::sync::Arc<ResponseRouter>>,
    /// The connection's shared call state, updated by progress notifications
    /// and elicitation handlers.
    pub(crate) activity: std::sync::Arc<ConnectionActivity>,
    /// The connection's dispatcher: answers legacy-era server-initiated
    /// requests as they arrive (a modern-era connection drops them silently,
    /// with no handler and no reply) and forwards responses to `responses`.
    dispatch: Option<tokio::task::JoinHandle<()>>,
    /// Signals when the spawned dispatcher finished, so a later `start_reader`
    /// can await a retirement even when its own await was cancelled.
    dispatch_done: Option<tokio::sync::watch::Receiver<bool>>,
    stream: tokio::task::JoinHandle<()>,
    /// The modern `subscriptions/listen` lifecycle task (the connect-time
    /// open plus the reopen ladder), aborted on drop so an open
    /// subscription's response stream closes with the connection.
    listen: Option<tokio::task::JoinHandle<()>>,
    /// The replay stream's retry ladder, shared with its reader task.
    ladder: std::sync::Arc<std::sync::Mutex<RetryLadder>>,
    /// The host's reconnect queue: the reader task posts the server name here
    /// when the third consecutive terminal error closes the transport, and the
    /// host's supervisor recreates it (measured 2026-11-28).
    reconnect: Option<mpsc::UnboundedSender<String>>,
    /// The host's tools-changed queue: the dispatcher posts this connection's
    /// notice here on `notifications/tools/list_changed`, gated on the
    /// capability this handshake advertised (measured 2026-12-01).
    pub(crate) tools_changed: Option<ToolsChanged>,
    /// The newest modern `tools/list` entries, read by the modern `tools/call`
    /// outputSchema compile (the reference client's tools/list cache); empty on
    /// a legacy connection and cleared before a -32020 refetch.
    pub(crate) tools_listing: Vec<Value>,
    /// The tunnel classification of the last failed request's send, when the
    /// error chain carried one. The legacy dial has no preflight, so the
    /// initialize's own failure is where a refused `CONNECT` surfaces.
    dial_tunnel: Option<TunnelRefusal>,
}

/// Aborts a spawned reader when its owner goes away - including when the
/// enclosing connect future is cancelled by the whole-connect budget, where
/// none of the function's early returns run. A bare `JoinHandle` only
/// detaches on drop.
pub(crate) struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> AbortOnDrop<T> {
    pub(crate) fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }

    /// Disarms the guard and hands the handle to the constructed client.
    fn take(mut self) -> Option<tokio::task::JoinHandle<T>> {
        self.0.take()
    }

    /// Aborts the guarded task now and disarms the guard.
    pub(crate) fn abort(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }

    /// Whether the guarded task is finished or the guard already aborted it.
    #[cfg(test)]
    pub(crate) fn is_finished(&self) -> bool {
        self.0.as_ref().is_none_or(tokio::task::JoinHandle::is_finished)
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// The 2026-07-28 (SEP-2243) header form of a name or URI: plain when it is
/// safe as an HTTP field value, else the Base64 sentinel the spec defines.
/// A plain value that itself matches the sentinel pattern is encoded too,
/// as the spec requires to keep decoding unambiguous.
pub(crate) fn header_value(value: &str) -> String {
    let safe = value.chars().all(|c| c == '\t' || (' '..='~').contains(&c))
        && value.trim() == value
        && !(value.starts_with("=?base64?") && value.ends_with("?="));
    if safe { value.to_owned() } else { format!("=?base64?{}?=", base64_encode(value.as_bytes())) }
}

/// The `Mcp-Name` a method's params carry: `name` for tools/call and
/// prompts/get, `uri` for resources/read.
pub(crate) fn request_name<'a>(method: &str, params: Option<&'a Value>) -> Option<&'a str> {
    let field = match method {
        "tools/call" | "prompts/get" => "name",
        "resources/read" => "uri",
        _ => return None,
    };
    params?.get(field)?.as_str()
}

/// The inputSchema keyword declaring a parameter header.
const X_MCP_HEADER_KEYWORD: &str = "x-mcp-header";

/// The prefix of a derived tools/call parameter header.
const MCP_PARAM_HEADER_PREFIX: &str = "Mcp-Param-";

/// The reference's primitive `type` set.
const X_MCP_HEADER_TYPES: [&str; 4] = ["string", "integer", "boolean", "number"];

/// The schema keywords walked outside a `properties` chain.
const X_MCP_HEADER_KEYWORDS: [&str; 18] = [
    "items",
    "prefixItems",
    "contains",
    "additionalProperties",
    "unevaluatedProperties",
    "unevaluatedItems",
    "propertyNames",
    "patternProperties",
    "dependentSchemas",
    "oneOf",
    "anyOf",
    "allOf",
    "not",
    "if",
    "then",
    "else",
    "$defs",
    "definitions",
];

/// Keywords whose object value is a map of subschemas walked by value rather
/// than one schema.
const X_MCP_HEADER_VALUE_KEYWORDS: [&str; 4] =
    ["patternProperties", "dependentSchemas", "$defs", "definitions"];

/// The largest integer JS represents exactly (`Number.MAX_SAFE_INTEGER`).
const JS_MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// One `x-mcp-header` declaration a tool's `inputSchema` carries: the
/// property path from the root and the header name to send.
pub(crate) struct XMcpHeaderDeclaration {
    pub(crate) path: Vec<String>,
    pub(crate) header_name: String,
}

/// Walks a modern tool's `inputSchema` and collects its `x-mcp-header`
/// declarations, rejecting the schema when a declaration sits
/// outside a chain of `properties` keys, names a non-primitive-typed
/// property, carries an invalid RFC 9110 token or duplicates another header
/// name case-insensitively.
pub(crate) fn x_mcp_header_scan(schema: &Value) -> Result<Vec<XMcpHeaderDeclaration>, String> {
    let mut declarations = Vec::new();
    let mut seen = BTreeMap::new();
    let mut path = Vec::new();
    x_mcp_header_scan_node(schema, &mut path, true, &mut seen, &mut declarations)?;
    Ok(declarations)
}

/// One schema node of the walk. `via_properties` stays true down a chain
/// of `properties` keys and turns false at every other keyword.
fn x_mcp_header_scan_node(
    node: &Value,
    path: &mut Vec<String>,
    via_properties: bool,
    seen: &mut BTreeMap<String, String>,
    declarations: &mut Vec<XMcpHeaderDeclaration>,
) -> Result<(), String> {
    let Some(object) = node.as_object() else {
        return Ok(());
    };
    if let Some(value) = object.get(X_MCP_HEADER_KEYWORD) {
        if !via_properties || path.is_empty() {
            return Err(format!(
                "{}: x-mcp-header is only permitted on properties statically reachable via a chain of 'properties' keys (not under items, additionalProperties, oneOf/anyOf/allOf/not, if/then/else, or $ref)",
                render_x_mcp_path(path)
            ));
        }
        let Some(name) = value.as_str().filter(|name| !name.is_empty()) else {
            return Err(format!(
                "{}: x-mcp-header MUST be a non-empty string",
                render_x_mcp_path(path)
            ));
        };
        if !is_rfc9110_token(name) {
            return Err(format!(
                "{}: x-mcp-header '{}' is not a valid RFC 9110 token (no spaces, control characters or HTTP delimiters)",
                render_x_mcp_path(path),
                name
            ));
        }
        let header_type = object.get("type").and_then(Value::as_str);
        if !header_type.is_some_and(|kind| X_MCP_HEADER_TYPES.contains(&kind)) {
            return Err(format!(
                "{}: x-mcp-header is only permitted on primitive-typed properties (string, integer, boolean); got {}",
                render_x_mcp_path(path),
                header_type.unwrap_or("<none>")
            ));
        }
        let lowercased = name.to_lowercase();
        if let Some(existing) = seen.get(&lowercased) {
            return Err(format!(
                "x-mcp-header '{name}' is not case-insensitively unique (also declared as '{existing}')"
            ));
        }
        seen.insert(lowercased, name.to_owned());
        declarations
            .push(XMcpHeaderDeclaration { path: path.clone(), header_name: name.to_owned() });
    }
    if let Some(properties) = object.get("properties") {
        match properties {
            Value::Object(map) => {
                for key in map.keys() {
                    let Some(child) = map.get(key) else {
                        continue;
                    };
                    x_mcp_header_scan_at(
                        child,
                        key.clone(),
                        via_properties,
                        path,
                        seen,
                        declarations,
                    )?;
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    x_mcp_header_scan_at(
                        child,
                        index.to_string(),
                        via_properties,
                        path,
                        seen,
                        declarations,
                    )?;
                }
            }
            _ => {}
        }
    }
    for keyword in X_MCP_HEADER_KEYWORDS {
        let Some(value) = object.get(keyword) else {
            continue;
        };
        match value {
            Value::Array(items) => {
                for item in items {
                    x_mcp_header_scan_at(
                        item,
                        format!("<{keyword}>"),
                        false,
                        path,
                        seen,
                        declarations,
                    )?;
                }
            }
            Value::Object(map) if X_MCP_HEADER_VALUE_KEYWORDS.contains(&keyword) => {
                for key in map.keys() {
                    let Some(child) = map.get(key) else {
                        continue;
                    };
                    x_mcp_header_scan_at(
                        child,
                        format!("<{keyword}>"),
                        false,
                        path,
                        seen,
                        declarations,
                    )?;
                }
            }
            other => {
                x_mcp_header_scan_at(
                    other,
                    format!("<{keyword}>"),
                    false,
                    path,
                    seen,
                    declarations,
                )?;
            }
        }
    }
    Ok(())
}

/// Walks one child node with a path segment pushed, popping it again on both
/// outcomes.
fn x_mcp_header_scan_at(
    child: &Value,
    segment: String,
    via_properties: bool,
    path: &mut Vec<String>,
    seen: &mut BTreeMap<String, String>,
    declarations: &mut Vec<XMcpHeaderDeclaration>,
) -> Result<(), String> {
    path.push(segment);
    let outcome = x_mcp_header_scan_node(child, path, via_properties, seen, declarations);
    path.pop();
    outcome
}

/// A declaration path spelled for an error message, or `<root>` at the schema
/// root.
fn render_x_mcp_path(path: &[String]) -> String {
    if path.is_empty() { "<root>".to_owned() } else { path.join(".") }
}

/// The RFC 9110 token byte set every `x-mcp-header` name must match whole.
fn is_rfc9110_token(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// The reference's `_excludeInvalidXMcpHeaderTools`: drops each tools/list
/// entry whose `inputSchema` carries an invalid `x-mcp-header` declaration;
/// an absent `inputSchema` is valid. The reference's console.warn has no
/// sink here.
pub(crate) fn exclude_invalid_x_mcp_header_tools(tools: Vec<Value>) -> Vec<Value> {
    tools
        .into_iter()
        .filter(|tool| {
            tool.get("inputSchema").is_none_or(|schema| x_mcp_header_scan(schema).is_ok())
        })
        .collect()
}

/// The `Mcp-Param-*` headers a modern `tools/call` derives from its arguments
/// (the reference's parameter-header mapping): the newest `tools/list` entry
/// for the tool supplies the declarations, and an absent tool, an invalid
/// schema or an empty declaration list yields no headers.
pub(crate) fn x_mcp_param_headers(
    tools: &[Value],
    tool: &str,
    arguments: &Value,
) -> Vec<(String, String)> {
    let Some(entry) =
        tools.iter().rev().find(|entry| entry.get("name").and_then(Value::as_str) == Some(tool))
    else {
        return Vec::new();
    };
    let Some(schema) = entry.get("inputSchema") else {
        return Vec::new();
    };
    let Ok(declarations) = x_mcp_header_scan(schema) else {
        return Vec::new();
    };
    let mut headers = Vec::new();
    for declaration in declarations {
        let Some(value) = x_mcp_argument_value(arguments, &declaration.path) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let Some(rendered) = render_x_mcp_header_value(&value) else {
            continue;
        };
        headers.push((
            format!("{MCP_PARAM_HEADER_PREFIX}{}", declaration.header_name),
            encode_x_mcp_header_value(&rendered),
        ));
    }
    headers
}

/// Walks the call's arguments along a declaration's path. Objects read the
/// named member; arrays also answer `length` and canonical decimal index
/// strings (JS property access); any other current value yields nothing. The
/// walked value borrows the arguments instead of cloning them, so a deeply
/// nested argument is never copied recursively here.
fn x_mcp_argument_value<'a>(
    arguments: &'a Value,
    path: &[String],
) -> Option<std::borrow::Cow<'a, Value>> {
    let mut current = arguments;
    for (index, segment) in path.iter().enumerate() {
        match current {
            Value::Object(map) => current = map.get(segment)?,
            Value::Array(items) => {
                if segment == "length" {
                    // A number has no further JS members.
                    return (index + 1 == path.len())
                        .then(|| std::borrow::Cow::Owned(Value::from(items.len())));
                }
                current = items.get(js_array_index(segment)?)?;
            }
            _ => return None,
        }
    }
    Some(std::borrow::Cow::Borrowed(current))
}

/// A canonical JS array-index key: digits only, no leading zero unless "0".
fn js_array_index(segment: &str) -> Option<usize> {
    if segment.is_empty() || (segment.starts_with('0') && segment != "0") {
        return None;
    }
    if !segment.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    segment.parse().ok()
}

/// Renders a looked-up argument as a header value. Strings pass as-is,
/// booleans spell `true`/`false`, numbers follow JS `String` except non-finite
/// values and integers outside the safe range; any other JSON type yields
/// nothing.
fn render_x_mcp_header_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(if *flag { "true".to_owned() } else { "false".to_owned() }),
        Value::Number(number) => {
            let number = number.as_f64()?;
            if !number.is_finite() {
                return None;
            }
            if number.fract() == 0.0 && number.abs() > JS_MAX_SAFE_INTEGER {
                return None;
            }
            Some(js_number(number).to_string())
        }
        _ => None,
    }
}

/// Whether a header value needs the base64 sentinel - empty, already
/// sentinel-shaped, changed by JS `String.prototype.trim`, or carrying any
/// code point outside tab and printable ASCII.
fn x_mcp_header_needs_encoding(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if value.starts_with("=?base64?") && value.ends_with("?=") {
        return true;
    }
    if js_trim(value) != value {
        return true;
    }
    value.chars().any(|character| {
        let code = character as u32;
        code != 9 && !(32..=126).contains(&code)
    })
}

/// Encodes a value with the `=?base64?...?=` sentinel when it is not a safe
/// plain header value.
fn encode_x_mcp_header_value(value: &str) -> String {
    if x_mcp_header_needs_encoding(value) {
        format!("=?base64?{}?=", base64_encode(value.as_bytes()))
    } else {
        value.to_owned()
    }
}

/// The POST side of a remote connection, cloned out of the client so the
/// dispatcher can answer a legacy-era server request without borrowing the
/// client (a modern-era wire drops server requests silently). The session id
/// is shared with the client.
#[derive(Clone)]
pub(crate) struct RemoteWire {
    pub(crate) host: Host,
    pub(crate) http: reqwest::Client,
    pub(crate) endpoint: SharedCell<String>,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) user_agent: String,
    pub(crate) server: String,
    pub(crate) protocol: Option<String>,
    /// The connection's legacy SSE state, cloned from the client so the
    /// dispatcher's router closes with the endpoint error's sentence.
    pub(crate) legacy_state: SharedCell<LegacySseState>,
    pub(crate) kind: RemoteKind,
    pub(crate) session_id: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    pub(crate) last_status: std::sync::Arc<std::sync::Mutex<Option<u16>>>,
    /// The connection's shared call state, which the dispatcher's
    /// progress and elicitation handling updates.
    pub(crate) activity: std::sync::Arc<ConnectionActivity>,
    /// Whether this wire is the Streamable HTTP transport: the 2026-07-28
    /// metadata headers ride only its POSTs, and the SSE wire adds neither.
    pub(crate) streamable: bool,
}

impl RemoteWire {
    fn from_client(client: &RemoteClient) -> Self {
        Self {
            host: client.host.clone(),
            http: client.http.clone(),
            endpoint: client.endpoint.clone(),
            headers: client.headers.clone(),
            user_agent: client.user_agent.clone(),
            server: client.server.clone(),
            protocol: client.protocol.get(),
            legacy_state: client.legacy_state.clone(),
            kind: client.kind,
            session_id: client.session_id.clone(),
            last_status: client.last_status.clone(),
            activity: std::sync::Arc::clone(&client.activity),
            streamable: client.kind == RemoteKind::Http,
        }
    }

    /// Whether the connection negotiated the modern era: the request
    /// envelope applies only there (the reference: version >= `2026-07-28`).
    pub(crate) fn modern(&self) -> bool {
        modern_protocol(self.protocol.as_deref())
    }

    /// The modern-era outbound envelope on `params`, matching
    /// `RemoteClient::envelope_params`; the legacy era leaves it unchanged.
    pub(crate) fn envelope_params(&self, params: Value) -> Value {
        if !self.modern() {
            return params;
        }
        let version = self.protocol.as_deref().unwrap_or(DISCOVER_VERSION);
        enveloped_params(version, params)
    }

    /// One client-to-server message. A response's `mcp-session-id` lands on
    /// the shared cell, so the client and the dispatcher always agree.
    pub(crate) fn post(
        &self,
        body: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> impl Future<Output = Result<reqwest::StatusCode, RequestFailure>> {
        self.post_with_headers(body, deadline, &[])
    }

    /// `post` carrying per-request headers after the connection's own.
    async fn post_with_headers(
        &self,
        body: Value,
        deadline: Option<tokio::time::Instant>,
        extra: &[(String, String)],
    ) -> Result<reqwest::StatusCode, RequestFailure> {
        let body = DeepJson::new(body);
        let endpoint = self.endpoint.get();
        let mut request = self
            .http
            .post(&endpoint)
            .header("accept", "application/json, text/event-stream")
            .header("accept-encoding", "identity")
            .header("content-type", "application/json")
            .header("user-agent", &self.user_agent)
            .body(json_text(body.value()));
        if let Some(protocol) = &self.protocol {
            request = request.header("mcp-protocol-version", protocol);
        }
        let session = self.session_id.lock().ok().and_then(|cell| cell.clone());
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        if self.streamable
            && let Some(method) = body.value().get("method").and_then(Value::as_str)
        {
            request = request.header("mcp-method", method);
            if let Some(name) = request_name(method, body.value().get("params")) {
                request = request.header("mcp-name", header_value(name));
            }
        }
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        for (name, value) in extra {
            request = request.header(name, value);
        }
        let response = until(deadline, request.send())
            .await
            .map_err(RequestFailure::timeout)?
            .map_err(|error| {
                let message = error.to_string();
                if error.is_timeout() {
                    RequestFailure::timeout(message)
                } else {
                    RequestFailure::transport(message)
                }
            })?;
        if let Some(session) =
            response.headers().get("mcp-session-id").and_then(|value| value.to_str().ok())
            && let Ok(mut cell) = self.session_id.lock()
        {
            *cell = Some(session.to_owned());
        }
        let status = response.status();
        note_response(&self.last_status, status);
        if status.is_success() {
            return Ok(status);
        }
        if self.kind == RemoteKind::Sse {
            // The legacy sse transport answers the status and the raw body
            // (measured 2026-12-13); the streamable-HTTP transport's own
            // sentence stays below.
            let body = match until(deadline, capped_body(response)).await {
                Ok(Ok(body)) => body,
                Ok(Err(_)) | Err(_) => "null".to_owned(),
            };
            return Err(RequestFailure::http(
                status.as_u16(),
                format!("Error POSTing to endpoint (HTTP {}): {body}", status.as_u16()),
            ));
        }
        Err(RequestFailure::http(status.as_u16(), format!("HTTP {status}")))
    }

    /// The POST that opens one `subscriptions/listen` request stream. The
    /// response stays unread so its SSE body is the subscription's request
    /// stream; the header set mirrors the modern streamable-HTTP POSTs (the
    /// EX-4 metadata headers included).
    pub(crate) async fn open_listen(
        &self,
        id: &str,
        params: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<reqwest::Response, RequestFailure> {
        let endpoint = self.endpoint.get();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "subscriptions/listen",
            "params": params,
        });
        let mut request = self
            .http
            .post(&endpoint)
            .header("accept", "application/json, text/event-stream")
            .header("accept-encoding", "identity")
            .header("content-type", "application/json")
            .header("user-agent", &self.user_agent)
            .json(&body);
        if let Some(protocol) = &self.protocol {
            request = request.header("mcp-protocol-version", protocol);
        }
        if self.streamable {
            request = request.header("mcp-method", "subscriptions/listen");
        }
        let session = self.session_id.lock().ok().and_then(|cell| cell.clone());
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        let response = until(deadline, request.send())
            .await
            .map_err(RequestFailure::timeout)?
            .map_err(|error| {
                RequestFailure::transport(format!("subscriptions/listen request failed: {error}"))
            })?;
        if let Some(session) =
            response.headers().get("mcp-session-id").and_then(|value| value.to_str().ok())
            && let Ok(mut cell) = self.session_id.lock()
        {
            *cell = Some(session.to_owned());
        }
        let status = response.status();
        note_response(&self.last_status, status);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        listen_response_check(status, content_type.as_deref())?;
        Ok(response)
    }
}

/// The sentence a closed stream reports: the legacy SSE endpoint error the
/// reader recorded on the shared state, else the generic close sentence.
fn stream_closed_sentence(legacy_state: &SharedCell<LegacySseState>) -> String {
    legacy_state.get().error.unwrap_or_else(|| "MCP server closed its stream".to_owned())
}

/// The remote connection's one reader: it answers server-initiated requests
/// as they arrive in the legacy era and drops them silently in the modern era
/// (the reference's `_shouldDropInbound`), handles notifications, and
/// forwards responses to the client's queue. The reference's transport runs a
/// single reader for the whole connection, so in the legacy era an idle
/// server's request is answered even while the client has none of its own in
/// flight (measured 2026-12-01). The natural exit sweeps the connection's
/// pending server-request handlers and closes the router with the stream's
/// recorded sentence; the pending-request guard is declared after the router
/// close guard, so its drop covers abort and unwind exits with the same
/// sweep-then-close order, and `start_reader` awaits the retired dispatcher
/// before spawning a replacement while `RemoteClient::drop` closes the
/// activity before aborting it, so the guard cannot touch a newer
/// generation.
async fn remote_dispatcher(
    mut events: mpsc::Receiver<SseEvent>,
    responses: std::sync::Arc<ResponseRouter>,
    wire: RemoteWire,
    tools_changed: Option<ToolsChanged>,
) {
    let _close = RouterCloseGuard(std::sync::Arc::clone(&responses));
    let _pending = PendingRequestAbortGuard(std::sync::Arc::clone(&wire.activity));
    let host = wire.host.clone();
    while let Some(event) = events.recv().await {
        if event.event != "message" {
            continue;
        }
        let message = match parse_json_frame_checked(&event.data) {
            Ok(message) => message,
            Err(ParseFailure::TooDeep) => {
                report_json_too_deep_for(&host, &wire.server, Some(wire.activity.as_ref()));
                continue;
            }
            Err(ParseFailure::Unavailable) => {
                report_json_parser_unavailable_for(
                    &host,
                    &wire.server,
                    Some(wire.activity.as_ref()),
                );
                continue;
            }
            Err(ParseFailure::Invalid) => continue,
        };
        // The reference's stream reader drops a frame that fails the
        // JSON-RPC union and keeps waiting (measured 2026-11-26: the server
        // stays `pending` on a numeric error `message`).
        if message_union_dump(&message).is_some() {
            continue;
        }
        if let Some(method) = message.get("method").and_then(Value::as_str)
            && message.get("id").is_none()
        {
            handle_server_notification(
                &host,
                method,
                message.get("params").unwrap_or(&Value::Null),
                &wire.server,
                &wire.activity,
                tools_changed.as_ref(),
            );
            continue;
        }
        if let Some(method) = message.get("method").and_then(Value::as_str).map(str::to_owned)
            && message.get("id").is_some()
        {
            let request_id = message["id"].clone();
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            spawn_answer_server_request_later(&host, wire.clone(), method, params, request_id);
            continue;
        }
        responses.route(Incoming::Message(message));
    }
    // A dispatcher that stops naturally withdraws its connection's pending
    // server-request handlers before closing the router with the stream's
    // recorded sentence (the first close sentence wins; the guards keep the
    // same sweep-then-close order on abort and unwind exits).
    wire.activity.abort_server_requests();
    responses.close(stream_closed_sentence(&wire.legacy_state));
}

/// Records one response's status on the connection's cell: the connect's
/// auth-required path reads it, because the request's own sentence for a 401
/// or 403 is the POST error, not the classification (measured 2026-11-26).
fn note_response(last_status: &std::sync::Mutex<Option<u16>>, status: reqwest::StatusCode) {
    if let Ok(mut cell) = last_status.lock() {
        *cell = Some(status.as_u16());
    }
}

/// Awaits `future`, bounded by `deadline` when one is given. The connect
/// passes `None` for every phase: the whole-connect race is its only bound, so
/// the reference's connection-timeout sentence stays authoritative and a
/// budget above the old 30 s per-phase caps is honoured. A tool call after the
/// connect passes its own request deadline.
pub(crate) async fn until<F: std::future::Future>(
    deadline: Option<tokio::time::Instant>,
    future: F,
) -> Result<F::Output, String> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, future)
            .await
            .map_err(|_| MCP_TIMEOUT_SENTENCE.to_owned()),
        None => Ok(future.await),
    }
}

/// Why a remote connect failed. A tunnel refusal carries the proxy's status
/// line, which the transport's own error discards, so the caller can log the
/// reference's sentence.
pub(crate) enum ConnectRefusal {
    Plain(String),
    Tunnel { status: String },
}

impl From<String> for ConnectRefusal {
    fn from(message: String) -> Self {
        Self::Plain(message)
    }
}

impl From<&str> for ConnectRefusal {
    fn from(message: &str) -> Self {
        Self::Plain(message.to_owned())
    }
}

impl ConnectRefusal {
    fn message(&self) -> String {
        match self {
            Self::Plain(message) => message.clone(),
            Self::Tunnel { status, .. } => format!("Proxy refused to open a tunnel: {status}"),
        }
    }
}

/// The tunnel layer's own classification of a refused `CONNECT`: hyper-util
/// 0.1.21 keeps the 407 case apart from every other status but discards the
/// status line itself (measured 2026-12-09). The legacy dial has no preflight,
/// so its 407 sentence is rebuilt from this and any other status is re-read
/// from the proxy.
#[derive(Clone, Copy)]
pub(crate) enum TunnelRefusal {
    Auth,
    Other,
}

/// Walks a request error's source chain for the tunnel layer's marker:
/// hyper-util 0.1.21 displays `tunnel error: proxy authorization required`
/// or `tunnel error: unsuccessful`.
fn tunnel_refusal(error: &(dyn std::error::Error + 'static)) -> Option<TunnelRefusal> {
    let mut source = Some(error);
    while let Some(error) = source {
        let text = error.to_string();
        if text.contains("tunnel error: proxy authorization required") {
            return Some(TunnelRefusal::Auth);
        }
        if text.contains("tunnel error: unsuccessful") {
            return Some(TunnelRefusal::Other);
        }
        source = std::error::Error::source(error);
    }
    None
}

/// Spells a proxy refusal's status code the way the proxy's status line does.
fn tunnel_status_line(code: u16) -> String {
    match reqwest::StatusCode::from_u16(code).ok().and_then(|status| status.canonical_reason()) {
        Some(reason) => format!("{code} {reason}"),
        None => code.to_string(),
    }
}

/// Re-reads a refused `CONNECT`'s status line when the transport's error kept
/// the refusal but not the line (hyper-util keeps only the 407 variant).
async fn re_read_tunnel_status(host: &Host, url: &str) -> Option<String> {
    match host.http().probe_proxy(url).await {
        TunnelStatus::Refused(status) | TunnelStatus::AuthRequired(status) => {
            Some(tunnel_status_line(status))
        }
        _ => None,
    }
}

/// One streamable-HTTP `resources/read` POST in the skills fetch batch: the
/// POST's own response settled the entry, or the answer rides the server's
/// event stream for the request id.
pub(crate) enum RemoteSkillRead {
    Settled(Option<String>),
    Deferred,
}

/// The batch index a stream-carried message settles, when its id belongs to
/// a still-pending skill read.
fn pending_skill_index(ids: &[u64], pending: &[bool], message: &Value) -> Option<usize> {
    let id = message.get("id").and_then(Value::as_u64)?;
    let index = ids.iter().position(|candidate| *candidate == id)?;
    pending[index].then_some(index)
}

/// The remote transports' reqwest client: the reference's fetch trusts
/// `NODE_EXTRA_CA_CERTS` process-wide, so its remote MCP dials trust the same
/// extra roots (measured 2026-12-07: a remote dial trusts the probe harness's
/// MITM leaf).
fn remote_http_client(host: &Host, url: &str) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder();
    if reqwest::Url::parse(url).is_ok_and(|target| target.scheme() == "https") {
        for certificate in host.http().extra_ca_certs(url) {
            let certificate = reqwest::Certificate::from_der(certificate.as_slice())
                .map_err(|error| error.to_string())?;
            builder = builder.add_root_certificate(certificate);
        }
    }
    builder.build().map_err(|error| error.to_string())
}

/// The initialize request's params on the legacy handshake.
fn legacy_initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"roots": {"listChanged": true}, "elicitation": {}},
        "clientInfo": serde_json::from_str::<Value>(CLIENT_INFO).unwrap_or(Value::Null),
    })
}

/// A streamable-HTTP initialize POST failure the reference's legacy HTTP+SSE
/// rescue accepts: a 4xx other than 401/403/429 whose body is not a JSON-RPC
/// error response (the reference's rescue check on the body).
pub(crate) struct LegacySseCandidate {
    pub(crate) post_method_not_allowed: bool,
}

/// Whether a failed initialize POST is a legacy HTTP+SSE rescue candidate. A
/// body nested deeper than the cap is reported through the host stderr sink
/// (at most once per connection when `activity` is Some) and answers `Some`
/// (a non-JSON-RPC-error body), so the rescue proceeds; a worker-unavailable
/// parse is reported the same way and answers `Some` too.
pub(crate) fn legacy_sse_candidate(
    host: &Host,
    server: &str,
    failure: &RequestFailure,
    activity: Option<&ConnectionActivity>,
) -> Option<LegacySseCandidate> {
    let ListFailureKind::Http(status) = failure.kind else {
        return None;
    };
    if !(400..500).contains(&status) || matches!(status, 401 | 403 | 429) {
        return None;
    }
    let body = failure.http_body.as_deref()?;
    (!is_jsonrpc_error_response(host, server, body, activity))
        .then_some(LegacySseCandidate { post_method_not_allowed: status == 405 })
}

/// Whether a rejected response body is a JSON-RPC error response (`id`
/// optional; an explicit `id: null` is dropped before the strict schema check).
/// An SSE-framed body uses its first `data:` line, as
/// the reference's `split(/\r?\n/).find(...)` does. A payload nested deeper
/// than the cap is reported through the host stderr sink (at most once per
/// connection when `activity` is Some) and answers `false`; a
/// worker-unavailable parse is reported the same way and answers `false`.
fn is_jsonrpc_error_response(
    host: &Host,
    server: &str,
    body: &str,
    activity: Option<&ConnectionActivity>,
) -> bool {
    let payload = body
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .find(|line| line.starts_with("data:"))
        .and_then(|line| line.strip_prefix("data:"))
        .unwrap_or(body);
    let payload = payload.strip_prefix('\u{feff}').unwrap_or(payload);
    let parsed = match parse_json_raw_checked(payload) {
        Ok(parsed) => parsed,
        Err(ParseFailure::TooDeep) => {
            report_json_too_deep_for(host, server, activity);
            return false;
        }
        Err(ParseFailure::Unavailable) => {
            report_json_parser_unavailable_for(host, server, activity);
            return false;
        }
        Err(ParseFailure::Invalid) => return false,
    };
    let Some(object) = parsed.as_object() else {
        return false;
    };
    if !object.keys().all(|key| matches!(key.as_str(), "jsonrpc" | "id" | "error")) {
        return false;
    }
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return false;
    }
    if let Some(id) = object.get("id")
        && !id.is_null()
        && !(id.is_string() || is_jsonrpc_integer(id))
    {
        return false;
    }
    let Some(error) = object.get("error").and_then(Value::as_object) else {
        return false;
    };
    let error_keys = error.keys().all(|key| matches!(key.as_str(), "code" | "message" | "data"));
    error_keys
        && error.get("code").is_some_and(is_jsonrpc_integer)
        && error.get("message").is_some_and(Value::is_string)
}

/// A JSON integer in the reference's safe-integer sense.
#[allow(
    clippy::cast_precision_loss,
    reason = "MAX_SAFE is 2^53 - 1, which is exactly representable in f64"
)]
fn is_jsonrpc_integer(value: &Value) -> bool {
    const MAX_SAFE: i64 = 9_007_199_254_740_991;
    let Value::Number(number) = value else {
        return false;
    };
    if let Some(integer) = number.as_i64() {
        return (-MAX_SAFE..=MAX_SAFE).contains(&integer);
    }
    if let Some(integer) = number.as_u64() {
        return integer <= MAX_SAFE as u64;
    }
    number.as_f64().is_some_and(|value| {
        value.is_finite() && value.fract() == 0.0 && value.abs() <= MAX_SAFE as f64
    })
}

/// Whether the reference builds a legacy HTTP+SSE transport for this dial: a
/// first-party Design/test endpoint has none. This crate models neither
/// bridge-carried nor CLI-owned configs, the reference's other two guards.
pub(crate) fn legacy_sse_available(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return true;
    };
    let first_party_design = parsed.scheme() == "https"
        && parsed.host_str() == Some("api.anthropic.com")
        && (parsed.path().starts_with("/v1/design/")
            || parsed.path().starts_with("/v1/claude/test/"));
    !first_party_design
}

/// The outcome of one streamable-HTTP request's response handling: an answer
/// settled by the POST itself, or `Deferred` when the answer rides the event
/// stream, plus the session-expiry and tunnel classifications the caller
/// records on the client.
pub(crate) struct HttpExchangeOutcome {
    reply: HttpReply,
    session_expired: bool,
    dial_tunnel: Option<TunnelRefusal>,
}

pub(crate) enum HttpReply {
    Answer(Result<Value, RequestFailure>),
    Deferred,
}

/// What a streamable-HTTP response's content type names: the modern transport
/// compares the normalized media type, the legacy HTTP+SSE transport
/// substring-matches the raw header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HttpResponseContentKind {
    EventStream,
    Json,
    Other,
}

/// The reference's media-type extraction: the part before the first `;`,
/// trimmed (compared case-insensitively by the caller).
fn content_type_media_type(raw: &str) -> &str {
    raw.split_once(';').map_or(raw, |(media, _)| media).trim()
}

/// Classifies a 2xx response's content type by era: modern equality on the
/// lowercased media type, legacy substring on the raw header.
pub(crate) fn response_content_kind(raw: Option<&str>, modern: bool) -> HttpResponseContentKind {
    let Some(raw) = raw else {
        return HttpResponseContentKind::Other;
    };
    if modern {
        if content_type_media_type(raw).eq_ignore_ascii_case("text/event-stream") {
            HttpResponseContentKind::EventStream
        } else if content_type_media_type(raw).eq_ignore_ascii_case("application/json") {
            HttpResponseContentKind::Json
        } else {
            HttpResponseContentKind::Other
        }
    } else if raw.contains("text/event-stream") {
        HttpResponseContentKind::EventStream
    } else if raw.contains("application/json") {
        HttpResponseContentKind::Json
    } else {
        HttpResponseContentKind::Other
    }
}

/// Checks a `subscriptions/listen` response: a 2xx answer whose modern
/// content kind is an event stream opens the subscription; a non-2xx answer
/// is the `RequestFailure::http` refusal and a non-event-stream answer a
/// transport refusal, both naming `subscriptions/listen` and the refused
/// answer.
pub(crate) fn listen_response_check(
    status: reqwest::StatusCode,
    content_type: Option<&str>,
) -> Result<(), RequestFailure> {
    if !status.is_success() {
        return Err(RequestFailure::http(
            status.as_u16(),
            format!("subscriptions/listen answered HTTP {status}"),
        ));
    }
    if response_content_kind(content_type, true) != HttpResponseContentKind::EventStream {
        return Err(RequestFailure::transport(format!(
            "subscriptions/listen answered content-type {}",
            content_type.unwrap_or("null")
        )));
    }
    Ok(())
}

/// The streamable-HTTP request exchange without the per-server client lock:
/// the fields one POST needs, cloned out of the connection so a multiplexed
/// tool call can run beside its siblings. `request_classified` builds one
/// from `&RemoteClient`; a detached tool call owns one.
pub(crate) struct RemoteExchange {
    host: Host,
    http: reqwest::Client,
    endpoint: SharedCell<String>,
    headers: BTreeMap<String, String>,
    user_agent: String,
    server: String,
    protocol: Option<String>,
    session_id: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    last_status: std::sync::Arc<std::sync::Mutex<Option<u16>>>,
    activity: std::sync::Arc<ConnectionActivity>,
    tools_changed: Option<ToolsChanged>,
    /// The turn that owns this request, when a model-issued tool call set it:
    /// a `tools/list_changed` notice its response stream carries queues under
    /// this owner.
    notice_owner: Option<DeferredToolsOwner>,
}

impl RemoteExchange {
    fn from_client(client: &RemoteClient, notice_owner: Option<DeferredToolsOwner>) -> Self {
        Self {
            host: client.host.clone(),
            http: client.http.clone(),
            endpoint: client.endpoint.clone(),
            headers: client.headers.clone(),
            user_agent: client.user_agent.clone(),
            server: client.server.clone(),
            protocol: client.protocol.get(),
            session_id: client.session_id.clone(),
            last_status: client.last_status.clone(),
            activity: std::sync::Arc::clone(&client.activity),
            tools_changed: client.tools_changed.clone(),
            notice_owner,
        }
    }

    fn session_header(&self) -> Option<String> {
        self.session_id.lock().ok().and_then(|cell| cell.clone())
    }

    fn set_session_header(&self, session: Option<String>) {
        if let Some(session) = session
            && let Ok(mut cell) = self.session_id.lock()
        {
            *cell = Some(session);
        }
    }

    fn modern(&self) -> bool {
        modern_protocol(self.protocol.as_deref())
    }

    fn wire(&self) -> RemoteWire {
        RemoteWire {
            host: self.host.clone(),
            http: self.http.clone(),
            endpoint: self.endpoint.clone(),
            headers: self.headers.clone(),
            user_agent: self.user_agent.clone(),
            server: self.server.clone(),
            protocol: self.protocol.clone(),
            legacy_state: SharedCell::new(LegacySseState::default()),
            kind: RemoteKind::Http,
            session_id: self.session_id.clone(),
            last_status: self.last_status.clone(),
            activity: std::sync::Arc::clone(&self.activity),
            streamable: true,
        }
    }

    fn exchange(
        &self,
        id: u64,
        method: &str,
        body: Value,
        carried_session: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> impl Future<Output = HttpExchangeOutcome> {
        self.exchange_with_headers(id, method, body, carried_session, deadline, &[])
    }

    /// `exchange` carrying per-request headers after the connection's own.
    async fn exchange_with_headers(
        &self,
        id: u64,
        method: &str,
        body: Value,
        carried_session: bool,
        deadline: Option<tokio::time::Instant>,
        extra: &[(String, String)],
    ) -> HttpExchangeOutcome {
        let body = DeepJson::new(body);
        let endpoint = self.endpoint.get();
        let mut request = self
            .http
            .post(&endpoint)
            .header("accept", "application/json, text/event-stream")
            .header("accept-encoding", "identity")
            .header("content-type", "application/json")
            .header("user-agent", &self.user_agent)
            .body(json_text(body.value()));
        if let Some(protocol) = &self.protocol {
            request = request.header("mcp-protocol-version", protocol);
        }
        // EX-4 (ratified 2026-12-13): the reference sends Mcp-Method only on
        // its server/discover probe; this client mirrors the method (and the
        // named call's params value) into headers on every request, because
        // servers such as mcp.cloudflare.com validate them against the body
        // and reject the call when they are absent (MCP 2026-07-28, SEP-2243).
        request = request.header("mcp-method", method);
        if let Some(name) = request_name(method, body.value().get("params")) {
            request = request.header("mcp-name", header_value(name));
        }
        if let Some(session) = self.session_header() {
            request = request.header("mcp-session-id", session);
        }
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        for (name, value) in extra {
            request = request.header(name, value);
        }
        let response = match until(deadline, request.send()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                // Keep the tunnel classification: the legacy dial reports a
                // refused CONNECT from this failure, and the message alone
                // does not carry it.
                let dial_tunnel = tunnel_refusal(&error);
                let message = error.to_string();
                let failure = if error.is_timeout() {
                    RequestFailure::timeout(message)
                } else {
                    RequestFailure::transport(message)
                };
                return HttpExchangeOutcome {
                    reply: HttpReply::Answer(Err(failure)),
                    session_expired: false,
                    dial_tunnel,
                };
            }
            Err(message) => {
                return HttpExchangeOutcome {
                    reply: HttpReply::Answer(Err(RequestFailure::timeout(message))),
                    session_expired: false,
                    dial_tunnel: None,
                };
            }
        };
        if let Some(session) =
            response.headers().get("mcp-session-id").and_then(|value| value.to_str().ok())
        {
            self.set_session_header(Some(session.to_owned()));
        }
        let status = response.status();
        note_response(&self.last_status, status);
        // The reference checks the status before it looks at the body at all:
        // a non-2xx answer is the POST sentence over the body text, never
        // parsed as a JSON-RPC message (measured 2026-12-08: a 500 answers
        // `Error POSTing to endpoint: {}` where this crate dumped the union).
        if !status.is_success() {
            // The reference's body-text read failure lands in the template as
            // `null`, so an unreadable body spells that.
            let body = match until(deadline, capped_body(response)).await {
                Ok(Ok(body)) => body,
                Ok(Err(_)) | Err(_) => "null".to_owned(),
            };
            // A modern-era 400 whose body is a JSON-RPC error echoing the sent
            // request is DELIVERED as the request's answer instead of raising
            // the POST sentence (measured 2026-12-08: a tools/list 400 settles
            // the list and the dial stays connected).
            if status.as_u16() == 400
                && self.modern()
                && let Some(message) = delivered_jsonrpc_error(
                    &self.host,
                    &self.server,
                    &body,
                    id,
                    Some(self.activity.as_ref()),
                )
            {
                return HttpExchangeOutcome {
                    reply: HttpReply::Answer(Ok(message)),
                    session_expired: false,
                    dial_tunnel: None,
                };
            }
            // A 404, or a 400 whose body names a missing or expired session,
            // is the reference's session-expiry classifier (2.1.280) when this
            // request carried a session id; the tool-call layer re-initializes
            // and retries once (measured 2026-12-13).
            let session_expiry =
                status.as_u16() == 404 || (status.as_u16() == 400 && names_session_expiry(&body));
            let message = format!("Error POSTing to endpoint: {body}");
            return HttpExchangeOutcome {
                reply: HttpReply::Answer(Err(RequestFailure::http_with_body(
                    status.as_u16(),
                    body,
                    message,
                ))),
                session_expired: carried_session && session_expiry,
                dial_tunnel: None,
            };
        }
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let status_code = status.as_u16();
        let is_202 = status_code == 202;
        let kind = response_content_kind(content_type.as_deref(), self.modern());
        // The reference's transport refuses a non-202 2xx answer whose content
        // type names neither JSON nor an event stream before reading its body
        // (measured 2026-12-27); a missing header spells `null` the way JS
        // `headers.get` does.
        if !is_202 && kind == HttpResponseContentKind::Other {
            let raw = content_type.as_deref().unwrap_or("null");
            return HttpExchangeOutcome {
                reply: HttpReply::Answer(Err(RequestFailure::transport(format!(
                    "Unexpected content type: {raw}"
                )))),
                session_expired: false,
                dial_tunnel: None,
            };
        }
        // A 202 keeps the raw-header event-stream test unchanged.
        let event_stream = if is_202 {
            content_type.as_deref().is_some_and(|raw| raw.contains("text/event-stream"))
        } else {
            kind == HttpResponseContentKind::EventStream
        };
        if event_stream {
            let stream = ResponseStreamDispatch {
                wire: self.wire(),
                tools_changed: self.tools_changed.clone(),
                notice_owner: self.notice_owner,
            };
            let result = read_response_frames(
                &self.host,
                &self.server,
                response,
                id,
                Some(&stream),
                deadline,
            )
            .await
            .map_err(response_request_failure);
            return HttpExchangeOutcome {
                reply: HttpReply::Answer(result),
                session_expired: false,
                dial_tunnel: None,
            };
        }
        let body = match until(deadline, capped_body(response)).await {
            Ok(Ok(body)) => body,
            Ok(Err(error)) => {
                return HttpExchangeOutcome {
                    reply: HttpReply::Answer(Err(RequestFailure::transport(error))),
                    session_expired: false,
                    dial_tunnel: None,
                };
            }
            Err(message) => {
                return HttpExchangeOutcome {
                    reply: HttpReply::Answer(Err(RequestFailure::timeout(message))),
                    session_expired: false,
                    dial_tunnel: None,
                };
            }
        };
        let mut too_deep = false;
        let mut parser_unavailable = false;
        let parsed = match parse_json_checked(&body) {
            Ok(parsed) => Some(parsed),
            Err(ParseFailure::TooDeep) => {
                too_deep = true;
                report_json_too_deep_for(&self.host, &self.server, Some(self.activity.as_ref()));
                None
            }
            Err(ParseFailure::Unavailable) => {
                parser_unavailable = true;
                report_json_parser_unavailable_for(
                    &self.host,
                    &self.server,
                    Some(self.activity.as_ref()),
                );
                None
            }
            Err(ParseFailure::Invalid) => None,
        };
        if let Some(parsed) = parsed {
            // The reference's streamable-HTTP transport parses every element
            // of a JSON array body and delivers each to the client in order: a
            // notification ahead of the response is handled, a response with
            // another id is ignored, and the element whose id matches settles
            // the request (measured 2026-12-22).
            let messages = match parsed {
                Value::Array(entries) => entries,
                other => vec![other],
            };
            for message in &messages {
                if let Some(dump) = message_union_dump(message) {
                    return HttpExchangeOutcome {
                        reply: HttpReply::Answer(Err(RequestFailure::transport(dump))),
                        session_expired: false,
                        dial_tunnel: None,
                    };
                }
            }
            let mut matched: Option<Value> = None;
            for message in messages {
                if let Some(method) = message.get("method").and_then(Value::as_str) {
                    if message.get("id").is_none() {
                        handle_server_notification(
                            &self.host,
                            method,
                            message.get("params").unwrap_or(&Value::Null),
                            &self.server,
                            &self.activity,
                            self.tools_changed.as_ref(),
                        );
                        continue;
                    }
                    let request_id = message["id"].clone();
                    let method = method.to_owned();
                    let params = message.get("params").cloned().unwrap_or(Value::Null);
                    // The reference's modern-era `_shouldDropInbound` drops a
                    // server request silently: no handler runs, no reply is
                    // posted, and no call-settle abort is registered.
                    if self.modern() {
                        continue;
                    }
                    // The reference starts a server-request handler without
                    // awaiting it (`Promise.resolve().then(...)` in
                    // `_onrequest`), so the matching response later in the
                    // same body settles the pending request concurrently. The
                    // handler claims its per-request latch and, for an
                    // elicitation, the active-call settle latch synchronously,
                    // so the matching response that settles the call right
                    // after `exchange` returns withdraws the pending dialog
                    // and answers `cancel`, while a deferred body keeps the
                    // call pending so the elicitation waits for its answer; a
                    // non-tool-call request has no watchdog and waits.
                    spawn_answer_server_request_later(
                        &self.host,
                        self.wire(),
                        method,
                        params,
                        request_id,
                    );
                    continue;
                }
                // Every element is dispatched in order: the first matching
                // response settles the request, and later notifications still
                // run before the caller resumes. In the legacy era a server
                // request's handler still runs before the caller resumes; on a
                // modern-era connection a server request is dropped silently
                // (no handler, no reply).
                if message.get("id").and_then(Value::as_u64) == Some(id) && matched.is_none() {
                    matched = Some(message);
                }
            }
            if let Some(response) = matched {
                return HttpExchangeOutcome {
                    reply: HttpReply::Answer(Ok(response)),
                    session_expired: false,
                    dial_tunnel: None,
                };
            }
            return HttpExchangeOutcome {
                reply: HttpReply::Deferred,
                session_expired: false,
                dial_tunnel: None,
            };
        }
        if !is_202 && kind == HttpResponseContentKind::Json {
            // A non-202 JSON body the parser rejects is the reference's
            // runtime parse sentence, which settles the request instead of
            // leaving it waiting on a stream that will never answer (measured
            // 2026-12-08: a malformed handshake answers
            // `JSON Parse error: Unexpected identifier "not"`). A null-body
            // status (204/205) has no body for `Response.json()`, so its
            // empty-input failure is the runtime's own sentence (measured
            // 2026-12-27).
            let sentence = if matches!(status_code, 204 | 205) {
                "Unexpected end of JSON input".to_owned()
            } else if too_deep {
                json_depth_refusal_sentence()
            } else if parser_unavailable {
                format!("JSON Parse error: {}", ParseFailure::Unavailable)
            } else {
                json_parse_sentence(&self.host, &self.server, &body)
            };
            return HttpExchangeOutcome {
                reply: HttpReply::Answer(Err(RequestFailure::transport(sentence))),
                session_expired: false,
                dial_tunnel: None,
            };
        }
        HttpExchangeOutcome {
            reply: HttpReply::Deferred,
            session_expired: false,
            dial_tunnel: None,
        }
    }
}

/// Runs one streamable-HTTP `tools/call` exchange as a task tracked on the
/// connection and awaits its outcome. Dropping the awaiting future detaches
/// the task, so the POST keeps running until the server answers or the
/// connection closes: the reference's legacy-era transport has no per-request
/// AbortController, so its cancel and timeout paths post
/// `notifications/cancelled` and leave the fetch running. The connection's
/// close aborts the task, as the reference transport's close aborts its
/// controller. A task aborted by the connection's close reports
/// `closed_sentence`; a panic inside the exchange resumes in the caller, as it
/// did when the exchange ran inline. The body stays behind `DeepJson` until
/// the spawned task runs, so an unpolled aborted task drops its deep arguments
/// iteratively.
async fn exchange_in_task(
    connection: &std::sync::Arc<ConnectionActivity>,
    exchange: RemoteExchange,
    id: u64,
    body: DeepJson,
    carried_session: bool,
    closed_sentence: &str,
) -> HttpExchangeOutcome {
    let task = tokio::spawn(async move {
        exchange.exchange(id, "tools/call", body.into_value(), carried_session, None).await
    });
    connection.track_abort_handle(task.abort_handle());
    match task.await {
        Ok(outcome) => outcome,
        Err(join_error) if join_error.is_cancelled() => HttpExchangeOutcome {
            reply: HttpReply::Answer(Err(RequestFailure::transport(closed_sentence.to_owned()))),
            session_expired: false,
            dial_tunnel: None,
        },
        Err(join_error) => std::panic::resume_unwind(join_error.into_panic()),
    }
}

impl RemoteClient {
    /// Records one response's status for the connect's auth-required check.
    fn note_challenge(&self, status: reqwest::StatusCode) {
        note_response(&self.last_status, status);
    }

    /// The `mcp-session-id` the connection currently holds.
    fn session_header(&self) -> Option<String> {
        self.session_id.lock().ok().and_then(|cell| cell.clone())
    }

    /// Records the `mcp-session-id` a response carried.
    fn set_session_header(&self, session: Option<String>) {
        if let Some(session) = session
            && let Ok(mut cell) = self.session_id.lock()
        {
            *cell = Some(session);
        }
    }

    /// Clears or replaces the held `mcp-session-id`.
    fn put_session_header(&self, session: Option<String>) {
        if let Ok(mut cell) = self.session_id.lock() {
            *cell = session;
        }
    }

    /// Whether the last request failed as a session expiry; consuming it so
    /// one failure earns one recovery.
    fn take_session_expired(&mut self) -> bool {
        std::mem::take(&mut self.session_expired)
    }

    /// Hands the connection's event stream to a dispatcher that answers
    /// legacy-era server-initiated requests as they arrive and drops modern-era
    /// ones silently (the reference's `_shouldDropInbound`). The reference's
    /// transport dispatches from its one reader, so in the legacy era an idle
    /// server's request is answered while the client has none of its own in
    /// flight (measured 2026-12-01). Responses reach `read_response` through
    /// the dispatcher's queue. A retired dispatcher is aborted and awaited
    /// (through the done watch) before the pending-request sweep and before
    /// the replacement dispatcher spawns, so the retired task's final poll
    /// cannot claim a latch or abort a later generation; the retired
    /// dispatcher's `PendingRequestAbortGuard` sweeps its pending asks before
    /// its router close. `reinitialize_session` is the production re-open path
    /// (session-expiry recovery calls `open_stream` again): withdrawing the
    /// old session's pending asks there matches closing the old transport,
    /// which a fresh transport has none of. A cancelled re-open leaves the
    /// receiver and router in place and the pending retirement recorded, so
    /// the next re-open still waits for it before sweeping and installing the
    /// replacement.
    pub(crate) async fn start_reader(&mut self) {
        if let Some(done) = self.dispatch_done.clone() {
            if let Some(dispatch) = self.dispatch.take() {
                dispatch.abort();
            }
            let mut done = done;
            while !*done.borrow() {
                if done.changed().await.is_err() {
                    break;
                }
            }
            self.dispatch_done = None;
            self.activity.abort_server_requests();
        }
        let Some(events) = self.events.take() else {
            return;
        };
        if let Some(previous) = self.responses.take() {
            previous.close("Connection closed");
        }
        let router = std::sync::Arc::new(ResponseRouter::new());
        let dispatch_router = std::sync::Arc::clone(&router);
        let wire = RemoteWire::from_client(self);
        let tools_changed = self.tools_changed.clone();
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        let handle = tokio::spawn(async move {
            remote_dispatcher(events, dispatch_router, wire, tools_changed).await;
            let _ = done_tx.send(true);
        });
        self.dispatch = Some(handle);
        self.dispatch_done = Some(done_rx);
        self.responses = Some(router);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the dial parameters pass through unchanged beside the ladder's reconnect hook"
    )]
    pub(crate) async fn connect(
        host: &Host,
        kind: RemoteKind,
        server: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        user_agent: &str,
        auth: &RemoteAuth,
        deadline: Option<tokio::time::Instant>,
        reconnect: Option<mpsc::UnboundedSender<String>>,
        tools_changed: Option<ToolsChanged>,
        open_server_stream: bool,
        negotiation: Negotiation,
    ) -> Result<(Self, Handshake), String> {
        // The reference does not retry the connect on a proxy refusal: its two
        // CONNECTs on a 407 are the era probe and the pinned-legacy fallback
        // inside one connect, and the refusal is reported once (measured
        // 2026-12-09). The pre-scoping 2026-11-25 figure of four was the
        // unscoped counter's total, the startup prefetch's other-host traffic
        // included; commit 2102a038 scoped the counter but left the figure
        // standing, and the whole-connect retry it suggested is gone.
        Self::connect_once(
            host,
            kind,
            server,
            url,
            headers,
            user_agent,
            auth,
            deadline,
            reconnect,
            tools_changed,
            open_server_stream,
            negotiation,
        )
        .await
        .map_err(|refusal| refusal.message())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the dial parameters pass through unchanged beside the ladder's reconnect hook"
    )]
    async fn connect_once(
        host: &Host,
        kind: RemoteKind,
        server: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        user_agent: &str,
        auth: &RemoteAuth,
        deadline: Option<tokio::time::Instant>,
        reconnect: Option<mpsc::UnboundedSender<String>>,
        tools_changed: Option<ToolsChanged>,
        open_server_stream: bool,
        negotiation: Negotiation,
    ) -> Result<(Self, Handshake), ConnectRefusal> {
        let started = tokio::time::Instant::now();
        // The reference's era decision pins the plain handshake under
        // `MCP_PROTOCOL_NEGOTIATION=legacy`: no era probe at all (measured
        // 2026-12-09). This crate's tunnel pre-check stands in for that probe,
        // so a legacy dial skips it too; the initialize's own failure is
        // where a refused `CONNECT` surfaces, one CONNECT in total.
        let legacy_dial = kind == RemoteKind::Http && negotiation_env(host) == Some(false);
        // The reference's first connect attempt is a proxy tunnel probe, and
        // its refusal sentence carries the proxy's own status line, which the
        // HTTP stack discards (measured 2026-11-25: hyper-util keeps only
        // "tunnel unsuccessful"). An answered probe is the round's
        // connectivity test, so the transport's own warm-up is skipped;
        // without a proxy, or when the proxy cannot be asked, the warm-up
        // runs as before.
        let mut probed = false;
        let mut refusal: Option<String> = None;
        if !legacy_dial {
            match host.http().probe_proxy(url).await {
                TunnelStatus::Open => probed = true,
                TunnelStatus::Refused(status) | TunnelStatus::AuthRequired(status) => {
                    probed = true;
                    refusal = Some(tunnel_status_line(status));
                }
                TunnelStatus::Unavailable => {}
            }
        }
        let http = remote_http_client(host, url)?;
        let (sender, receiver) = mpsc::channel(MAX_MCP_EVENTS);
        let rescue_reconnect = reconnect.clone();
        let rescue_tools_changed = tools_changed.clone();
        let mut client = match kind {
            RemoteKind::Sse => {
                Self::open_sse_client(
                    host,
                    http,
                    sender,
                    receiver,
                    server,
                    url,
                    headers,
                    user_agent,
                    auth,
                    deadline,
                    reconnect,
                    tools_changed,
                )
                .await?
            }
            RemoteKind::Http => Self {
                host: host.clone(),
                kind,
                http,
                endpoint: SharedCell::new(url.to_owned()),
                headers: headers.clone(),
                user_agent: user_agent.to_owned(),
                last_status: auth.last_status.clone(),
                probe_timed_out: auth.probe_timed_out.clone(),
                probe_failed: auth.probe_failed.clone(),
                server: server.to_owned(),
                session_id: std::sync::Arc::new(std::sync::Mutex::new(None)),
                session_expired: false,
                protocol: SharedCell::new(None),
                legacy_state: SharedCell::new(LegacySseState::default()),
                next_id: 0,
                events: Some(receiver),
                responses: None,
                activity: std::sync::Arc::new(ConnectionActivity::default()),
                dispatch: None,
                dispatch_done: None,
                stream: tokio::spawn(async {}),
                listen: None,
                ladder: std::sync::Arc::new(std::sync::Mutex::new(RetryLadder::default())),
                reconnect,
                tools_changed,
                tools_listing: Vec::new(),
                dial_tunnel: None,
            },
        };
        // The era probe runs before any handshake: in auto the reference posts
        // `server/discover` and adopts the modern era when the result lists
        // 2026-07-28 (measured 2026-12-08 on a plain http server). Every probe
        // outcome but a timeout falls back to the legacy handshake; a timeout
        // is an error here, which the plain transport's caller rescues with a
        // pinned-legacy reconnect.
        // A tunnel pre-check that already answered with a refusal IS the
        // reference's first attempt (it carries the proxy's status line), and
        // its next step is the pinned-legacy reconnect: measured at
        // `a_refused_mcp_connect_reports_the_proxys_status_line` (2026-12-09),
        // the reference makes two CONNECTs and its debug says "version
        // negotiation probe failed on the http transport; reconnecting pinned
        // legacy". Running the era probe after a refused pre-check would add
        // a third CONNECT and change the failure's shape.
        let era = match negotiation {
            Negotiation::Http { probe: true } if kind == RemoteKind::Http && refusal.is_none() => {
                client.negotiate_era().await?
            }
            _ => NegotiatedEra::Legacy,
        };
        // The streamable-HTTP revision probe is the un-negotiated path's
        // warm-up (the 401 retry still takes it); a plain http dial's resolved
        // decision replaces it, and a legacy decision sends no probe at all
        // (measured 2026-12-08).
        if kind == RemoteKind::Http && !probed && matches!(negotiation, Negotiation::Legacy) {
            client.discover(deadline).await;
        }
        if let NegotiatedEra::Modern { version, discover } = era {
            return Self::finish_modern_connect(client, version, discover, deadline).await;
        }
        let init_request =
            client.request_classified("initialize", legacy_initialize_params(), deadline).await;
        let init = match init_request {
            Ok(init) => init,
            Err(failure) => {
                let candidate =
                    legacy_sse_candidate(host, server, &failure, Some(client.activity.as_ref()));
                let message = failure.message();
                if let Some(candidate) = candidate
                    && kind == RemoteKind::Http
                    && client.protocol.get().is_none()
                    && legacy_sse_available(url)
                    && host.settings().feature_gate("tengu_mcp_legacy_sse_fallback", true)
                {
                    // Reference: close the streamable-HTTP dial and rescue the
                    // connection as a legacy HTTP+SSE client on the same URL.
                    let had_challenge = matches!(auth.last_status(), Some(401 | 403));
                    let remaining = connect_budget(host).duration.saturating_sub(started.elapsed());
                    let window =
                        remaining.max(Duration::from_millis(1000)).min(Duration::from_millis(5000));
                    drop(client);
                    let rescue = tokio::time::timeout(
                        window,
                        Self::dial_legacy_sse(
                            host,
                            server,
                            url,
                            headers,
                            user_agent,
                            auth,
                            deadline,
                            rescue_reconnect,
                            rescue_tools_changed,
                        ),
                    )
                    .await;
                    return match rescue {
                        Ok(Ok(pair)) => Ok(pair),
                        Ok(Err(rescue_error)) => {
                            let new_challenge =
                                !had_challenge && matches!(auth.last_status(), Some(401 | 403));
                            let auth_failure =
                                new_challenge || matches!(auth.last_status(), Some(401 | 403));
                            if candidate.post_method_not_allowed && auth_failure {
                                Err(ConnectRefusal::Plain(rescue_error))
                            } else {
                                Err(ConnectRefusal::Plain(message))
                            }
                        }
                        Err(_) => {
                            let new_challenge =
                                !had_challenge && matches!(auth.last_status(), Some(401 | 403));
                            if candidate.post_method_not_allowed && new_challenge {
                                Err(ConnectRefusal::Plain(format!(
                                    "MCP server \"{server}\" requires authorization: its legacy HTTP+SSE stream answered with an auth challenge and the authorization flow did not finish within the connect budget"
                                )))
                            } else {
                                Err(ConnectRefusal::Plain(message))
                            }
                        }
                    };
                }
                // The probe answered but the real attempt did not: the
                // reference reports the refusal here, once.
                if let Some(status) = refusal {
                    return Err(ConnectRefusal::Tunnel { status });
                }
                // The legacy dial has no preflight, so a refused tunnel
                // arrives only as the initialize's own failure. hyper-util
                // keeps the 407 apart from every other status but discards
                // the status line, so that sentence is rebuilt; any other
                // status is re-read from the proxy (one extra CONNECT), the
                // only way left to carry the proxy's own line.
                if legacy_dial {
                    match client.dial_tunnel {
                        Some(TunnelRefusal::Auth) => {
                            let status = "407 Proxy Authentication Required".to_owned();
                            return Err(ConnectRefusal::Tunnel { status });
                        }
                        Some(TunnelRefusal::Other) => {
                            if let Some(status) = re_read_tunnel_status(host, url).await {
                                return Err(ConnectRefusal::Tunnel { status });
                            }
                        }
                        None => {}
                    }
                }
                return Err(ConnectRefusal::Plain(message));
            }
        };
        Self::finish_legacy_handshake(client, init, deadline, open_server_stream)
            .await
            .map_err(ConnectRefusal::from)
    }

    /// The legacy handshake after a client exists: validate the initialize
    /// answer, notify initialized, start the transport's reader and list the
    /// server's capabilities. Shared by the plain connect and the legacy
    /// HTTP+SSE rescue.
    async fn finish_legacy_handshake(
        mut client: Self,
        init: Value,
        deadline: Option<tokio::time::Instant>,
        open_server_stream: bool,
    ) -> Result<(Self, Handshake), String> {
        let Some(result) = init.get("result") else {
            // A JSON-RPC error answer's own message is the failure sentence,
            // as on the stdio path (measured 2026-11-26: a remote server
            // answering initialize with `{error:{code:-32603,message:"boom"}}`
            // reports `boom`).
            if let Some(message) =
                init.get("error").and_then(|error| error.get("message")).and_then(Value::as_str)
            {
                return Err(message.to_owned());
            }
            return Err("initialize failed".to_owned());
        };
        // A result that passes the JSON-RPC union but fails the reference SDK's
        // InitializeResultSchema fails the connect with the issues' dump;
        // this transport does not retry (measured 2026-11-26: one
        // initialize, then the sentence).
        if let Some(sentence) = initialize_result_failure(result) {
            return Err(sentence);
        }
        if let Some(tools_changed) = &client.tools_changed
            && let Some(capabilities) = result.get("capabilities")
        {
            tools_changed.advertise(capabilities);
        }
        client.protocol.set(Some(
            result
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION)
                .to_owned(),
        ));
        let status = client
            .post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), deadline)
            .await?;
        // The SSE stream has been open since before initialize; from here the
        // dispatcher owns it. The HTTP transport opens its GET stream only when
        // `notifications/initialized` is answered 202, and starts its
        // dispatcher with it: any other 2xx answer cancels its body and opens
        // no stream.
        if client.kind == RemoteKind::Sse {
            client.start_reader().await;
        }
        if client.kind == RemoteKind::Http
            && open_server_stream
            && status == reqwest::StatusCode::ACCEPTED
        {
            client.open_stream().await;
        }
        let capabilities = result.get("capabilities").cloned().unwrap_or(Value::Null);
        let tools = if tools_capability_advertised(&capabilities) {
            client.list_all("tools/list", deadline).await
        } else {
            Vec::new()
        };
        // The reference lists resources before prompts when both are
        // advertised (measured 2026-11-27: the wire is tools, resources,
        // prompts on the http and sse transports alike). A recreation
        // re-lists them too, concurrently with the tools pages, so their
        // token reads land before the pagination completes (measured
        // 2026-11-28).
        let resource_rows = if capability_advertised(&capabilities, "resources") {
            fetch_resource_rows(&mut client, deadline).await
        } else {
            None
        };
        let prompts = if capability_advertised(&capabilities, "prompts") {
            client.list_all("prompts/list", deadline).await
        } else {
            Vec::new()
        };
        let instructions = result.get("instructions").and_then(Value::as_str).map(str::to_owned);
        // An invalid `endpoint` event that arrived while the listings ran
        // made the reader record its sentence on the shared state and stop;
        // the listings above swallowed the closed router into empty lists, so
        // the connect fails on it here instead of reporting a connected
        // client with a dead reader. The handshake has not completed, so the
        // reader left the reconnect queue to the connect's own error path.
        client.legacy_state.update(LegacySseState::complete)?;
        Ok((
            client,
            Handshake {
                tools,
                prompts,
                resource_rows,
                instructions,
                server_info: result.get("serverInfo").cloned(),
                resources: capability_advertised(&capabilities, "resources"),
                capabilities: capabilities.clone(),
                protocol_version: result
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                skills: Vec::new(),
            },
        ))
    }

    /// Opens a legacy HTTP+SSE client: the GET stream's `endpoint` event
    /// supplies the POST target. Shared by an `sse` server and the streamable-
    /// HTTP rescue.
    #[expect(
        clippy::too_many_arguments,
        reason = "the dial parameters pass through unchanged beside the stream's channel"
    )]
    async fn open_sse_client(
        host: &Host,
        http: reqwest::Client,
        sender: mpsc::Sender<SseEvent>,
        mut receiver: mpsc::Receiver<SseEvent>,
        server: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        user_agent: &str,
        auth: &RemoteAuth,
        deadline: Option<tokio::time::Instant>,
        reconnect: Option<mpsc::UnboundedSender<String>>,
        tools_changed: Option<ToolsChanged>,
    ) -> Result<Self, ConnectRefusal> {
        let mut request = http
            .get(url)
            .header("accept", "text/event-stream")
            .header("accept-encoding", "identity")
            .header("user-agent", user_agent);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        // The body is the long-lived SSE stream and is never cut; the
        // response's headers phase is bounded only by the whole-connect race
        // (the reference has no per-phase cap).
        let response = request.send().await.map_err(|error| format!("SSE error: {error}"))?;
        // The reference EventSource polyfill's fetch handler: 204 closes
        // without reconnecting, any other non-200 answers the status
        // sentence, and a 200 must carry a `text/event-stream` content type
        // (absent header reads as empty). The SSE client wraps each in
        // `SSE error: `. The stream request precedes the client; its status
        // lands on the connect's own cell.
        let status = response.status();
        if status.as_u16() == 204 {
            auth.record_response(status);
            return Err("SSE error: Server sent HTTP 204, not reconnecting".into());
        }
        if status.as_u16() != 200 {
            auth.record_response(status);
            return Err(format!("SSE error: Non-200 status code ({})", status.as_u16()).into());
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if !content_type.starts_with("text/event-stream") {
            return Err("SSE error: Invalid content type, expected \"text/event-stream\"".into());
        }
        // The guard aborts the reader on any early return AND on a
        // cancellation by the whole-connect deadline; `take` disarms it once
        // the client owns the stream.
        let outcome: std::sync::Arc<std::sync::Mutex<Option<LegacySseOutcome>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let outcome_cell = std::sync::Arc::clone(&outcome);
        let endpoint_cell = SharedCell::new(String::new());
        let protocol_cell = SharedCell::new(None);
        let legacy_state = SharedCell::new(LegacySseState::default());
        let reader_endpoint = endpoint_cell.clone();
        let reader_protocol = protocol_cell.clone();
        let reader_legacy_state = legacy_state.clone();
        let reader_reconnect = reconnect.clone();
        let reader_server = server.to_owned();
        let stream_url = url.to_owned();
        let reader_http = http.clone();
        let reader_headers = headers.clone();
        let reader_user_agent = user_agent.to_owned();
        let stream = AbortOnDrop::new(tokio::spawn(async move {
            let mut server_retry_ms = None;
            let mut legacy = LegacySseReader {
                stream_url,
                endpoint: reader_endpoint,
                seen: false,
                error: None,
                legacy_state: reader_legacy_state.clone(),
            };
            let mut response = Some(response);
            loop {
                let current = if let Some(response) = response.take() {
                    response
                } else {
                    // The EventSource polyfill dispatches a non-terminal
                    // error when the stream ends and re-dials after the
                    // transport's retry delay (3000 ms unless a frame
                    // carried `retry:`). Keeping the sender across the gap
                    // keeps the dispatcher and its router alive.
                    tokio::time::sleep(Duration::from_millis(
                        server_retry_ms.unwrap_or(LEGACY_SSE_RECONNECT_DELAY_MS),
                    ))
                    .await;
                    if sender.is_closed() {
                        return;
                    }
                    let mut request = reader_http
                        .get(&legacy.stream_url)
                        .header("accept", "text/event-stream")
                        .header("accept-encoding", "identity")
                        .header("user-agent", &reader_user_agent);
                    if let Some(protocol) = reader_protocol.get() {
                        request = request.header("mcp-protocol-version", protocol);
                    }
                    for (name, value) in &reader_headers {
                        request = request.header(name, value);
                    }
                    // The reference's wrapped fetch replaces the
                    // EventSource headers, so the re-dial never carries
                    // last-event-id.
                    match request.send().await {
                        Ok(response) => {
                            let content_type = response
                                .headers()
                                .get(reqwest::header::CONTENT_TYPE)
                                .and_then(|value| value.to_str().ok())
                                .unwrap_or_default();
                            if response.status().as_u16() != 200
                                || !content_type.starts_with("text/event-stream")
                            {
                                // The EventSource polyfill closes on a 204,
                                // any other non-200 answer or a 200 without
                                // the event-stream content type, but the
                                // error is non-terminal for the transport:
                                // park the reader holding its sender so the
                                // dispatcher and router stay up and later
                                // calls run to their own deadline. Dropping
                                // the response first releases its body, so a
                                // held-open wrong-content-type answer does
                                // not keep its connection checked out while
                                // the reader is parked; dropping the client
                                // aborts the parked reader.
                                drop(response);
                                loop {
                                    std::future::pending::<()>().await;
                                }
                            }
                            response
                        }
                        // EventSource schedules another reconnect after a
                        // send error.
                        Err(_) => continue,
                    }
                };
                let mut last_event_id = None;
                let ended = read_sse(
                    current,
                    sender.clone(),
                    &mut last_event_id,
                    &mut server_retry_ms,
                    Some(&mut legacy),
                )
                .await;
                if sender.is_closed() {
                    return;
                }
                if let Some(error) = legacy.error.take() {
                    let complete =
                        reader_legacy_state.update(|state| state.close_with_error(error.clone()));
                    if let Ok(mut cell) = outcome_cell.lock() {
                        *cell = Some(LegacySseOutcome::Endpoint(error));
                    }
                    // The reference's EventSource polyfill closes on an
                    // invalid `endpoint` and the host re-dials the whole
                    // server; the reconnect queue is that signal once the
                    // handshake has completed, because a connect-time error
                    // is reported by the connect's own failure path.
                    if complete && let Some(reconnect) = &reader_reconnect {
                        let _ = reconnect.send(reader_server.clone());
                    }
                    return;
                }
                if !legacy.seen {
                    // A stream that ended before any endpoint event is the
                    // reference's message-less EventSource error (`undefined`
                    // when the stream ended cleanly), which fails the connect
                    // immediately rather than after a retry.
                    let reason = match ended {
                        Ok(()) => "undefined".to_owned(),
                        Err(error) => error,
                    };
                    if let Ok(mut cell) = outcome_cell.lock() {
                        *cell = Some(LegacySseOutcome::StreamEnd(reason));
                    }
                    return;
                }
            }
        }));
        loop {
            let Some(event) = until(deadline, receiver.recv()).await? else {
                let failure = outcome.lock().ok().and_then(|mut cell| cell.take());
                return Err(match failure {
                    Some(LegacySseOutcome::Endpoint(error)) => error.into(),
                    Some(LegacySseOutcome::StreamEnd(reason)) => {
                        format!("SSE error: {reason}").into()
                    }
                    None => "SSE error: undefined".into(),
                });
            };
            if event.event == "endpoint" {
                break;
            }
        }
        if let Some(error) = legacy_state.get().error {
            return Err(error.into());
        }
        Ok(Self {
            host: host.clone(),
            kind: RemoteKind::Sse,
            http,
            endpoint: endpoint_cell,
            headers: headers.clone(),
            user_agent: user_agent.to_owned(),
            last_status: auth.last_status.clone(),
            probe_timed_out: auth.probe_timed_out.clone(),
            probe_failed: auth.probe_failed.clone(),
            server: server.to_owned(),
            session_id: std::sync::Arc::new(std::sync::Mutex::new(None)),
            session_expired: false,
            protocol: protocol_cell,
            legacy_state,
            next_id: 0,
            events: Some(receiver),
            responses: None,
            activity: std::sync::Arc::new(ConnectionActivity::default()),
            dispatch: None,
            dispatch_done: None,
            stream: stream.take().unwrap_or_else(|| tokio::spawn(async {})),
            listen: None,
            ladder: std::sync::Arc::new(std::sync::Mutex::new(RetryLadder::default())),
            reconnect,
            tools_changed,
            tools_listing: Vec::new(),
            dial_tunnel: None,
        })
    }

    /// Runs the legacy HTTP+SSE rescue on the same URL: a fresh SSE GET for
    /// the `endpoint` event, then the handshake and listings over it.
    async fn dial_legacy_sse(
        host: &Host,
        server: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        user_agent: &str,
        auth: &RemoteAuth,
        deadline: Option<tokio::time::Instant>,
        reconnect: Option<mpsc::UnboundedSender<String>>,
        tools_changed: Option<ToolsChanged>,
    ) -> Result<(Self, Handshake), String> {
        let http = remote_http_client(host, url)?;
        let (sender, receiver) = mpsc::channel(MAX_MCP_EVENTS);
        let mut client = Self::open_sse_client(
            host,
            http,
            sender,
            receiver,
            server,
            url,
            headers,
            user_agent,
            auth,
            deadline,
            reconnect,
            tools_changed,
        )
        .await
        .map_err(|refusal| refusal.message())?;
        let init = client
            .request_classified("initialize", legacy_initialize_params(), deadline)
            .await
            .map_err(RequestFailure::message)?;
        Self::finish_legacy_handshake(client, init, deadline, false).await
    }

    /// The version-negotiation probe (`server/discover`) and its classification
    /// (measured 2026-12-08): a reply that echoes `DISCOVER_PROBE_ID` and
    /// validates as a DiscoverResult selecting `2026-07-28` picks the modern
    /// era; an id mismatch, a malformed reply body, a stream that ends before
    /// the reply, a 202 and a 2xx reply that is neither JSON nor an event
    /// stream all fall back to legacy; a probe that times out returns the
    /// `Version negotiation probe timed out after <ms>ms` failure (the plain
    /// http dial rescues it with a pinned-legacy reconnect); a non-2xx answer
    /// falls back to legacy, with a 401 recorded for the connect's auth
    /// classification.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the connect budget is positive and probe_millis is clamped to 5000, so the rounded microsecond count is a non-negative whole value"
    )]
    async fn negotiate_era(&self) -> Result<NegotiatedEra, String> {
        let probe_millis = (connect_budget(&self.host).millis / 3.0).floor().min(5000.0);
        let deadline = Some(
            tokio::time::Instant::now()
                + Duration::from_micros((probe_millis * 1000.0).round() as u64),
        );
        let body = json!({
            "jsonrpc": "2.0",
            "id": DISCOVER_PROBE_ID,
            "method": "server/discover",
            "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": DISCOVER_VERSION,
                "io.modelcontextprotocol/clientInfo": serde_json::from_str::<Value>(CLIENT_INFO).unwrap_or(Value::Null),
                "io.modelcontextprotocol/clientCapabilities": {"roots": {"listChanged": true}, "elicitation": {}},
            }},
        });
        let endpoint = self.endpoint.get();
        let mut request = self
            .http
            .post(&endpoint)
            .header("accept", "application/json, text/event-stream")
            .header("accept-encoding", "identity")
            .header("content-type", "application/json")
            .header("mcp-method", "server/discover")
            .header("mcp-protocol-version", DISCOVER_VERSION)
            .header("user-agent", &self.user_agent)
            .json(&body);
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        let response = match until(deadline, request.send()).await {
            Err(_) => {
                self.probe_timed_out.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(probe_timeout_sentence(probe_millis));
            }
            // A transport failure before any reply is the reference's
            // `EraNegotiationFailed`: the probe fails, and the plain-http
            // caller's rescue reconnects pinned legacy (measured
            // 2026-12-09 on the https failed discovery and the refused
            // connect). The flag lets that rescue tell this from a timeout.
            Ok(Err(error)) => {
                self.probe_failed.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(format!("Version negotiation probe failed: {error}"));
            }
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        self.note_challenge(status);
        if status.as_u16() == 401 {
            // A 401 with no auth challenge is the reference's plain
            // http-error arm: its body carries no JSON-RPC error, so the
            // probe falls back to the legacy initialize (measured 2026-12-09,
            // `discover-401`). The status stays recorded above, so a 401 the
            // initialize itself answers still drives the connect's auth
            // classification. A challenged 401 keeps the auth path here.
            if !response.headers().contains_key(reqwest::header::WWW_AUTHENTICATE) {
                return Ok(NegotiatedEra::Legacy);
            }
            let body = match until(deadline, capped_body(response)).await {
                Ok(Ok(body)) => body,
                Ok(Err(_)) | Err(_) => "null".to_owned(),
            };
            return Err(format!("Error POSTing to endpoint: {body}"));
        }
        if !status.is_success() {
            // The reference's `http-error` arm parses only a JSON-RPC error
            // answer; with none it falls back to legacy (measured 2026-12-08:
            // a 500 `{}` answer reconnects legacy).
            return Ok(NegotiatedEra::Legacy);
        }
        // The reference's transport returns at a 202 without delivering a
        // reply, so the probe exchange sees its request stream end and falls
        // back to the legacy initialize (measured 2026-12-09: an empty 202
        // answer to `server/discover` still completes the handshake and
        // advertises the server's tools).
        if status.as_u16() == 202 {
            return Ok(NegotiatedEra::Legacy);
        }
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if content_type.contains("text/event-stream") {
            let body = match until(deadline, capped_body(response)).await {
                Ok(Ok(body)) => body,
                // A read error or an early close is the stream-end arm.
                Ok(Err(_)) => String::new(),
                Err(_) => {
                    self.probe_timed_out.store(true, std::sync::atomic::Ordering::SeqCst);
                    return Err(probe_timeout_sentence(probe_millis));
                }
            };
            return Ok(classify_probe_sse(&self.host, &self.server, &body));
        }
        if !content_type.contains("application/json") {
            // A 2xx reply with neither a JSON nor an event-stream content
            // type is the probe's legacy fallback whatever its body: the
            // reference's probe classification folds the transport's
            // unexpected-content-type failure into the legacy arm (measured
            // 2026-12-09, `discover-nonjson-200`: a 200 `text/plain`
            // "not json" answer reconnects legacy; a bodyless reply and a 204
            // do too). The transport-level unexpected-content failure belongs
            // to later requests, not this probe.
            return Ok(NegotiatedEra::Legacy);
        }
        let body = match until(deadline, capped_body(response)).await {
            Ok(Ok(body)) => body,
            Ok(Err(error)) => {
                self.probe_failed.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(format!("Version negotiation probe failed: {error}"));
            }
            Err(_) => {
                self.probe_timed_out.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(probe_timeout_sentence(probe_millis));
            }
        };
        Ok(classify_probe_body(&self.host, &self.server, &body))
    }

    /// The streamable-HTTP revision probe; its outcome only decides whether
    /// the older `initialize` follows, which it always does here.
    async fn discover(&self, deadline: Option<tokio::time::Instant>) {
        let body = json!({
            "jsonrpc": "2.0",
            "id": "server-discover-probe-1",
            "method": "server/discover",
            "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": DISCOVER_VERSION,
                "io.modelcontextprotocol/clientInfo": serde_json::from_str::<Value>(CLIENT_INFO).unwrap_or(Value::Null),
                "io.modelcontextprotocol/clientCapabilities": {"roots": {"listChanged": true}, "elicitation": {}},
            }},
        });
        // Bounded like every other handshake phase: a probe endpoint that
        // accepts the connection and never answers must not park connect.
        let endpoint = self.endpoint.get();
        let mut request = self
            .http
            .post(&endpoint)
            .header("accept", "application/json, text/event-stream")
            .header("accept-encoding", "identity")
            .header("content-type", "application/json")
            .header("mcp-method", "server/discover")
            .header("mcp-protocol-version", DISCOVER_VERSION)
            .header("user-agent", &self.user_agent)
            .json(&body);
        // The reference's transport sends its configured headers on the probe
        // too (measured 2026-12-07: the mock saw the resolved Authorization on
        // `server/discover`).
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        let _ = until(deadline, request.send()).await;
    }

    /// Opens the streamable-HTTP server's GET stream for server messages. The
    /// request is not awaited: a server that never answers the stream must not
    /// hold up the handshake.
    pub(crate) async fn open_stream(&mut self) {
        let (sender, receiver) = mpsc::channel(MAX_MCP_EVENTS);
        let previous = self.events.replace(receiver);
        drop(previous);
        // The request is rebuilt per attempt so a dropped stream can reconnect
        // with the last event id it saw (measured 2026-11-27: the reference
        // reconnects with `Last-Event-ID` after the server ends the stream).
        let http = self.http.clone();
        let endpoint = self.endpoint.get();
        let user_agent = self.user_agent.clone();
        let session = self.session_header();
        let protocol = self.protocol.get();
        let headers = self.headers.clone();
        let server = self.server.clone();
        let ladder = self.ladder.clone();
        // The third terminal error hands the server to the host's reconnect
        // supervisor.
        let reconnect = self.reconnect.clone();
        // A replaced or dropped client must not leave the previous reader
        // parked on its stream: a dropped JoinHandle only detaches.
        self.stream.abort();
        self.stream = tokio::spawn(async move {
            let mut last_event_id: Option<String> = None;
            let mut server_retry_ms: Option<u64> = None;
            // `None` is the initial GET; `Some(t)` is a reconnect scheduled
            // after a stream ended (t = 0, a fresh delay ladder) or after
            // reconnect attempt t - 1 failed.
            let mut scheduled: Option<u32> = None;
            loop {
                if let Some(attempt) = scheduled {
                    if attempt >= STREAM_RECONNECT_MAX_RETRIES {
                        // The reconnect ladder is exhausted, whether it
                        // started after failed GETs or a cleanly ended stream:
                        // hand the server to the host's reconnect supervisor
                        // instead of leaving the GET stream dead behind a
                        // connected row.
                        if let Some(reconnect) = &reconnect {
                            let _ = reconnect.send(server.clone());
                        }
                        return;
                    }
                    tokio::time::sleep(stream_reconnect_delay(server_retry_ms, attempt)).await;
                    if sender.is_closed() {
                        return;
                    }
                }
                let mut request = http
                    .get(&endpoint)
                    .header("accept", "text/event-stream")
                    .header("accept-encoding", "identity")
                    .header("user-agent", &user_agent);
                if let Some(session) = &session {
                    request = request.header("mcp-session-id", session);
                }
                if let Some(protocol) = &protocol {
                    request = request.header("mcp-protocol-version", protocol);
                }
                for (name, value) in &headers {
                    request = request.header(name, value);
                }
                if let Some(id) = &last_event_id {
                    request = request.header("last-event-id", id);
                }
                let response = request.send().await;
                let ok = match &response {
                    Ok(response) => response.status().is_success(),
                    Err(_) => false,
                };
                if !ok {
                    // The initial GET never retries; a failed reconnect
                    // advances the attempt index and schedules the next one.
                    let Some(attempt) = scheduled else {
                        return;
                    };
                    scheduled = Some(attempt + 1);
                    continue;
                }
                let Ok(response) = response else { return };
                let is_stream = response
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value.starts_with("text/event-stream"));
                let ended = read_sse(
                    response,
                    sender.clone(),
                    &mut last_event_id,
                    &mut server_retry_ms,
                    None,
                )
                .await;
                if sender.is_closed() {
                    return;
                }
                // A cleanly ended stream is not a terminal error: the reference
                // retries it silently (measured 2026-11-28).
                // A read error is: the third consecutive one closes the
                // transport and asks the host to recreate it. A 202/JSON answer
                // is no live stream.
                if is_stream && ended.is_err() {
                    let failures = ladder.lock().ok().map(|mut ladder| {
                        ladder.failures += 1;
                        ladder.failures
                    });
                    if failures.is_some_and(|failures| failures >= 3) {
                        if let Some(reconnect) = &reconnect {
                            let _ = reconnect.send(server.clone());
                        }
                        return;
                    }
                }
                // The stream ended: a fresh reconnect ladder starts at t = 0.
                scheduled = Some(0);
            }
        });
        // Let the GET reach the wire before the first list request.
        tokio::task::yield_now().await;
        // The stream exists now; its reader answers server requests from here
        // on in the legacy era (dropping modern-era ones silently), whether or
        // not a request of ours is in flight.
        self.start_reader().await;
    }

    /// Whether this connection negotiated the modern era: the request
    /// envelope and the 400 delivery apply only there (the reference: version
    /// >= `2026-07-28`).
    pub(crate) fn modern(&self) -> bool {
        modern_protocol(self.protocol.get().as_deref())
    }

    /// A modern-era request's `params` carries the outbound envelope
    /// (`_envelopeOutbound`): the negotiated protocol version, client info and
    /// client capabilities under `_meta`, with any request-specific meta
    /// winning. The legacy era sends `params` unchanged.
    fn envelope_params(&self, params: Value) -> Value {
        if !self.modern() {
            return params;
        }
        let version = self.protocol.get().unwrap_or_else(|| DISCOVER_VERSION.to_owned());
        enveloped_params(&version, params)
    }

    /// The JSON-RPC request message for `method` with `id`: `params` carries
    /// the connection's outbound envelope, and an empty params object is
    /// omitted.
    fn request_body(&self, method: &str, id: u64, params: Value) -> Value {
        let params = self.envelope_params(params);
        let mut body = json!({"method": method, "jsonrpc": "2.0", "id": id});
        if params.as_object().is_none_or(|params| !params.is_empty()) {
            body["params"] = params;
        }
        body
    }

    /// One JSON-RPC request whose response may arrive in the POST body or on
    /// the stream.
    pub(crate) async fn request(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        self.request_classified(method, params, deadline).await.map_err(RequestFailure::message)
    }

    /// `request` keeping why it failed, so the list loops classify a transport
    /// failure, timeout or HTTP status the way the reference does.
    pub(crate) fn request_classified(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> impl Future<Output = Result<Value, RequestFailure>> {
        self.request_classified_with_headers(method, params, deadline, &[], None)
    }

    /// `request_classified` carrying per-request headers (a modern tools/call
    /// sends its derived `Mcp-Param-*` headers here) and the turn owner a
    /// model-issued tool call stamps on its deferred tools-changed notices.
    async fn request_classified_with_headers(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<tokio::time::Instant>,
        extra: &[(String, String)],
        notice_owner: Option<DeferredToolsOwner>,
    ) -> Result<Value, RequestFailure> {
        let id = self.next_id;
        self.next_id += 1;
        // A list without a cursor carries no `params` member at all.
        let body = self.request_body(method, id, params);
        if self.kind == RemoteKind::Sse {
            let _ = RemoteWire::from_client(self).post_with_headers(body, deadline, extra).await?;
            return self.read_response(id, deadline).await.map_err(response_request_failure);
        }
        let carried_session = self.session_header().is_some();
        let outcome = RemoteExchange::from_client(self, notice_owner)
            .exchange_with_headers(id, method, body, carried_session, deadline, extra)
            .await;
        self.dial_tunnel = outcome.dial_tunnel;
        if outcome.session_expired {
            self.session_expired = true;
        }
        match outcome.reply {
            HttpReply::Answer(result) => result,
            // A 202 or an id-less body means the answer rides the stream.
            HttpReply::Deferred => {
                self.read_response(id, deadline).await.map_err(response_request_failure)
            }
        }
    }

    /// A notification: no response is expected.
    async fn post(
        &mut self,
        body: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<reqwest::StatusCode, String> {
        RemoteWire::from_client(self).post(body, deadline).await.map_err(RequestFailure::message)
    }

    pub(crate) async fn list_all(
        &mut self,
        method: &str,
        deadline: Option<tokio::time::Instant>,
    ) -> Vec<Value> {
        list_all_walk(self, method, deadline).await
    }

    /// `list_all`'s inner loop, reporting the failing page so the modern
    /// listing cycle can classify it (the reference's shared list walk).
    async fn list_all_checked(
        &mut self,
        method: &str,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Vec<Value>, ListPageFailure> {
        list_walk_checked(self, method, deadline).await
    }

    /// The modern era's listing pass. The reference runs the three lists
    /// concurrently and retries each failed one at the same 250/500/1000 ms
    /// cadence, so their attempts interleave; this walks one attempt per
    /// unfinished list per cycle, keeps a list whose result arrived, and
    /// finalizes a list still failing after four attempts with no entries
    /// while the connection stays connected (measured 2026-12-08: the modern
    /// fixtures' list results fail the 2026 schema and each list is attempted
    /// four times; a 400 arm costs four `tools/list` POSTs). Modern
    /// `tools/list` rides the reference SDK's `_listAllPages` walk
    /// (`list_modern_tools_checked`), while `prompts/list` and
    /// `resources/list` keep the shared list walk.
    async fn list_modern(
        &mut self,
        tools: bool,
        resources: bool,
        prompts: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> ModernListings {
        const RETRY_DELAYS: [Duration; 3] =
            [Duration::from_millis(250), Duration::from_millis(500), Duration::from_millis(1000)];
        let mut listings = ModernListings {
            tools: if tools { None } else { Some(Vec::new()) },
            resources: if resources { None } else { Some(Vec::new()) },
            resources_ok: true,
            prompts: if prompts { None } else { Some(Vec::new()) },
        };
        let mut attempt = 0;
        while listings.pending() {
            let mut retry = false;
            if listings.tools.is_none() {
                match list_modern_tools_checked(self, deadline).await {
                    Ok(entries) => listings.tools = Some(entries),
                    Err(failure) if failure.retryable() && RETRY_DELAYS.get(attempt).is_some() => {
                        retry = true;
                    }
                    Err(_) => {
                        listings.tools = Some(Vec::new());
                    }
                }
            }
            if listings.resources.is_none() {
                match self.list_all_checked("resources/list", deadline).await {
                    Ok(entries) => listings.resources = Some(entries),
                    Err(failure) if failure.retryable() && RETRY_DELAYS.get(attempt).is_some() => {
                        retry = true;
                    }
                    Err(_) => {
                        listings.resources = Some(Vec::new());
                        listings.resources_ok = false;
                    }
                }
            }
            if listings.prompts.is_none() {
                match self.list_all_checked("prompts/list", deadline).await {
                    Ok(entries) => listings.prompts = Some(entries),
                    Err(failure) if failure.retryable() && RETRY_DELAYS.get(attempt).is_some() => {
                        retry = true;
                    }
                    Err(_) => {
                        listings.prompts = Some(Vec::new());
                    }
                }
            }
            // A list left unfinished can only be a retryable failure (every
            // other outcome above sets `Some`), so a pending cycle retries.
            if retry {
                tokio::time::sleep(RETRY_DELAYS[attempt]).await;
                attempt += 1;
            }
        }
        listings
    }

    /// Waits for the response for `id`: from the dispatcher's queue once it
    /// owns the stream, or from the raw stream during the connect, where the
    /// dispatcher has not taken over yet.
    pub(crate) async fn read_response(
        &mut self,
        id: u64,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        if let Some(responses) = self.responses.clone() {
            return responses.wait(&id.to_string(), deadline).await;
        }
        loop {
            let event = match self.events.as_mut() {
                Some(events) => until(deadline, events.recv()).await?,
                None => None,
            };
            let Some(event) = event else {
                return Err(stream_closed_sentence(&self.legacy_state));
            };
            if event.event != "message" {
                continue;
            }
            let message = match parse_json_frame_checked(&event.data) {
                Ok(message) => message,
                Err(ParseFailure::TooDeep) => {
                    report_json_too_deep_for(
                        &self.host,
                        &self.server,
                        Some(self.activity.as_ref()),
                    );
                    continue;
                }
                Err(ParseFailure::Unavailable) => {
                    report_json_parser_unavailable_for(
                        &self.host,
                        &self.server,
                        Some(self.activity.as_ref()),
                    );
                    continue;
                }
                Err(ParseFailure::Invalid) => continue,
            };
            // The reference's stream reader drops a frame that fails the
            // JSON-RPC union and keeps waiting (measured 2026-11-26: the
            // server stays `pending` on a numeric error `message`).
            if message_union_dump(&message).is_some() {
                continue;
            }
            if let Some(method) = message.get("method").and_then(Value::as_str)
                && message.get("id").is_none()
            {
                // Server notifications ride the same stream; progress keeps
                // the call's idle watchdog alive, a cancel aborts the named
                // pending server request, and the elicitation completion is
                // the one the handler needs.
                if method == "notifications/progress" {
                    self.activity.progress(message.get("params").unwrap_or(&Value::Null));
                } else if method == "notifications/cancelled" {
                    cancel_server_request_notification(
                        &self.activity,
                        message.get("params").unwrap_or(&Value::Null),
                    );
                } else if method == "notifications/elicitation/complete" {
                    elicitation_complete(
                        &self.host,
                        &self.server,
                        message.get("params").unwrap_or(&Value::Null),
                    );
                }
                continue;
            }
            if let Some(method) = message.get("method").and_then(Value::as_str).map(str::to_owned)
                && message.get("id").is_some()
            {
                let request_id = message["id"].clone();
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let wire = RemoteWire::from_client(self);
                spawn_answer_server_request_later(&self.host, wire, method, params, request_id);
                continue;
            }
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                // The caller owns the returned message's release.
                return Ok(message);
            }
        }
    }

    /// Reads a batch of skill resources concurrently: every POST is in
    /// flight before any answer is awaited, so a hanging read costs one
    /// deadline window rather than one per entry (the reference's
    /// `Promise.all` over `resources/read`). Entries stay in input order; a
    /// failed or late read is `None`.
    pub(crate) async fn read_skill_uris(
        &mut self,
        uris: &[String],
        deadline: tokio::time::Instant,
    ) -> Vec<Option<String>> {
        if uris.is_empty() {
            return Vec::new();
        }
        let ids: Vec<u64> = uris
            .iter()
            .map(|_| {
                let id = self.next_id;
                self.next_id += 1;
                id
            })
            .collect();
        let bodies: Vec<Value> = ids
            .iter()
            .zip(uris)
            .map(|(id, uri)| {
                let params = self.envelope_params(json!({"uri": uri}));
                let mut body = json!({"method": "resources/read", "jsonrpc": "2.0", "id": id});
                if params.as_object().is_none_or(|params| !params.is_empty()) {
                    body["params"] = params;
                }
                body
            })
            .collect();
        let mut results: Vec<Option<String>> = vec![None; uris.len()];
        let mut pending = vec![true; uris.len()];
        match self.kind {
            RemoteKind::Sse => {
                let wire = RemoteWire::from_client(self);
                let outcomes = {
                    let posts = bodies.iter().map(|body| wire.post(body.clone(), Some(deadline)));
                    futures_util::future::join_all(posts).await
                };
                for (index, outcome) in outcomes.into_iter().enumerate() {
                    if outcome.is_err() {
                        pending[index] = false;
                    }
                }
            }
            RemoteKind::Http => {
                let outcomes = {
                    let reads = ids.iter().zip(&bodies).zip(uris).map(|((id, body), uri)| {
                        self.http_skill_read(*id, uri, body.clone(), Some(deadline))
                    });
                    futures_util::future::join_all(reads).await
                };
                for (index, outcome) in outcomes.into_iter().enumerate() {
                    if let RemoteSkillRead::Settled(text) = outcome {
                        results[index] = text;
                        pending[index] = false;
                    }
                }
            }
        }
        if pending.iter().any(|pending| *pending) {
            self.collect_skill_reads(&ids, &mut pending, &mut results, deadline).await;
        }
        results
    }

    /// One streamable-HTTP `resources/read` POST for the skills batch. A
    /// response body carrying the answer settles the entry; a non-202 2xx
    /// whose content type names neither JSON nor an event stream settles the
    /// entry as absent before reading its body (the transport's content-type
    /// gate); a 202 or id-less answer defers to the shared event stream.
    pub(crate) async fn http_skill_read(
        &self,
        id: u64,
        uri: &str,
        body: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> RemoteSkillRead {
        let endpoint = self.endpoint.get();
        let mut request = self
            .http
            .post(&endpoint)
            .header("accept", "application/json, text/event-stream")
            .header("accept-encoding", "identity")
            .header("content-type", "application/json")
            .header("user-agent", &self.user_agent)
            .json(&body);
        if let Some(protocol) = self.protocol.get() {
            request = request.header("mcp-protocol-version", protocol);
        }
        request = request.header("mcp-method", "resources/read");
        request = request.header("mcp-name", header_value(uri));
        if let Some(session) = self.session_header() {
            request = request.header("mcp-session-id", session);
        }
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        let Ok(Ok(response)) = until(deadline, request.send()).await else {
            return RemoteSkillRead::Settled(None);
        };
        if let Some(session) =
            response.headers().get("mcp-session-id").and_then(|value| value.to_str().ok())
        {
            self.set_session_header(Some(session.to_owned()));
        }
        let status = response.status();
        self.note_challenge(status);
        if !status.is_success() {
            let _ = until(deadline, capped_body(response)).await;
            return RemoteSkillRead::Settled(None);
        }
        let raw_content_type =
            response.headers().get("content-type").and_then(|value| value.to_str().ok());
        let is_202 = status.as_u16() == 202;
        let kind = response_content_kind(raw_content_type, self.modern());
        if !is_202 && kind == HttpResponseContentKind::Other {
            return RemoteSkillRead::Settled(None);
        }
        if kind == HttpResponseContentKind::EventStream {
            let stream = ResponseStreamDispatch {
                wire: RemoteWire::from_client(self),
                tools_changed: self.tools_changed.clone(),
                notice_owner: None,
            };
            return match read_response_frames(
                &self.host,
                &self.server,
                response,
                id,
                Some(&stream),
                deadline,
            )
            .await
            {
                Ok(message) => RemoteSkillRead::Settled(
                    called_result(&message).ok().and_then(|result| parse_skill_read_text(&result)),
                ),
                Err(_) => RemoteSkillRead::Settled(None),
            };
        }
        let Ok(Ok(body)) = until(deadline, capped_body(response)).await else {
            return RemoteSkillRead::Settled(None);
        };
        let parsed = match parse_json_checked(&body) {
            Ok(parsed) => Some(parsed),
            Err(ParseFailure::TooDeep) => {
                report_json_too_deep_for(&self.host, &self.server, Some(self.activity.as_ref()));
                None
            }
            Err(ParseFailure::Unavailable) => {
                report_json_parser_unavailable_for(
                    &self.host,
                    &self.server,
                    Some(self.activity.as_ref()),
                );
                None
            }
            Err(ParseFailure::Invalid) => None,
        };
        if let Some(parsed) = parsed {
            let messages = match parsed {
                Value::Array(entries) => entries,
                other => vec![other],
            };
            if messages.iter().any(|message| message_union_dump(message).is_some()) {
                return RemoteSkillRead::Settled(None);
            }
            let mut matched: Option<Value> = None;
            for message in messages {
                if let Some(method) = message.get("method").and_then(Value::as_str) {
                    if message.get("id").is_none() {
                        handle_server_notification(
                            &self.host,
                            method,
                            message.get("params").unwrap_or(&Value::Null),
                            &self.server,
                            &self.activity,
                            self.tools_changed.as_ref(),
                        );
                        continue;
                    }
                    let request_id = message["id"].clone();
                    let method = method.to_owned();
                    let params = message.get("params").cloned().unwrap_or(Value::Null);
                    let wire = RemoteWire::from_client(self);
                    spawn_answer_server_request_later(&self.host, wire, method, params, request_id);
                    continue;
                }
                if message.get("id").and_then(Value::as_u64) == Some(id) && matched.is_none() {
                    matched = Some(message);
                }
            }
            if let Some(response) = matched {
                return RemoteSkillRead::Settled(
                    called_result(&response).ok().and_then(|result| parse_skill_read_text(&result)),
                );
            }
            return RemoteSkillRead::Deferred;
        }
        if !is_202 && kind == HttpResponseContentKind::Json {
            return RemoteSkillRead::Settled(None);
        }
        RemoteSkillRead::Deferred
    }

    /// Awaits the batch's stream-carried answers, matching each message's id
    /// to its entry (one shared reader dispatching by id). Entries stay in
    /// input order; an entry left when the stream ends, fails or `deadline`
    /// passes stays `None`.
    async fn collect_skill_reads(
        &mut self,
        ids: &[u64],
        pending: &mut [bool],
        results: &mut [Option<String>],
        deadline: tokio::time::Instant,
    ) {
        let mut remaining = pending.iter().filter(|pending| **pending).count();
        if let Some(responses) = self.responses.clone() {
            let mut waiting: Vec<(usize, String)> = ids
                .iter()
                .enumerate()
                .filter(|(index, _)| pending[*index])
                .map(|(index, id)| (index, id.to_string()))
                .collect();
            while !waiting.is_empty() && remaining > 0 {
                let keys: Vec<String> = waiting.iter().map(|(_, key)| key.clone()).collect();
                let Ok(Some(settled)) = responses.wait_any(&keys, Some(deadline)).await else {
                    break;
                };
                let (slot, message) = settled;
                let Some((index, _)) = waiting.get(slot).cloned() else {
                    break;
                };
                waiting.remove(slot);
                if !pending[index] {
                    continue;
                }
                results[index] =
                    called_result(&message).ok().and_then(|result| parse_skill_read_text(&result));
                pending[index] = false;
                remaining -= 1;
            }
            return;
        }
        while remaining > 0 {
            let event = {
                let Some(events) = self.events.as_mut() else {
                    break;
                };
                match until(Some(deadline), events.recv()).await {
                    Ok(Some(event)) => event,
                    Ok(None) | Err(_) => break,
                }
            };
            if event.event != "message" {
                continue;
            }
            let message = match parse_json_frame_checked(&event.data) {
                Ok(message) => message,
                Err(ParseFailure::TooDeep) => {
                    report_json_too_deep_for(
                        &self.host,
                        &self.server,
                        Some(self.activity.as_ref()),
                    );
                    continue;
                }
                Err(ParseFailure::Unavailable) => {
                    report_json_parser_unavailable_for(
                        &self.host,
                        &self.server,
                        Some(self.activity.as_ref()),
                    );
                    continue;
                }
                Err(ParseFailure::Invalid) => continue,
            };
            if message_union_dump(&message).is_some() {
                continue;
            }
            if let Some(method) = message.get("method").and_then(Value::as_str) {
                if message.get("id").is_none() {
                    if method == "notifications/progress" {
                        self.activity.progress(message.get("params").unwrap_or(&Value::Null));
                    } else if method == "notifications/elicitation/complete" {
                        elicitation_complete(
                            &self.host,
                            &self.server,
                            message.get("params").unwrap_or(&Value::Null),
                        );
                    }
                    continue;
                }
                let request_id = message["id"].clone();
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let wire = RemoteWire::from_client(self);
                spawn_answer_server_request_later(
                    &self.host,
                    wire,
                    method.to_owned(),
                    params,
                    request_id,
                );
                continue;
            }
            if let Some(index) = pending_skill_index(ids, pending, &message) {
                results[index] =
                    called_result(&message).ok().and_then(|result| parse_skill_read_text(&result));
                pending[index] = false;
                remaining -= 1;
            }
        }
    }

    /// Completes a modern-era connect: the validated DiscoverResult is the
    /// whole handshake (no initialize, no initialized notification), the
    /// status row's `serverInfo` comes from the result's `_meta` (absent in
    /// the measured answers), and the listings run the modern retry ladders,
    /// so a 400 whose body is a JSON-RPC error for the sent request settles
    /// the list, and a result the era's schema rejects is retried, both
    /// leaving the connection connected with no entries (measured 2026-12-08).
    /// The modern client opens no standalone GET stream: the measured GET log
    /// is empty for the modern case while the legacy handshake opens one.
    async fn finish_modern_connect(
        mut client: RemoteClient,
        version: String,
        discover: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(RemoteClient, Handshake), ConnectRefusal> {
        let capabilities = discover.get("capabilities").cloned().unwrap_or(Value::Null);
        let server_info = modern_server_info(&discover);
        client.protocol.set(Some(version.clone()));
        let has_tools = tools_capability_advertised(&capabilities);
        let has_resources = capability_advertised(&capabilities, "resources");
        if let Some(tools_changed) = &client.tools_changed {
            tools_changed.advertise(&capabilities);
        }
        let listings = client
            .list_modern(
                has_tools,
                has_resources,
                capability_advertised(&capabilities, "prompts"),
                deadline,
            )
            .await;
        client.open_modern_listen(&version, &capabilities, deadline).await;
        let instructions = discover.get("instructions").and_then(Value::as_str).map(str::to_owned);
        Ok((
            client,
            Handshake {
                tools: listings.tools.unwrap_or_default(),
                prompts: listings.prompts.unwrap_or_default(),
                resource_rows: (has_resources && listings.resources_ok)
                    .then(|| listings.resources.unwrap_or_default()),
                instructions,
                server_info,
                resources: has_resources,
                capabilities,
                protocol_version: Some(version),
                skills: Vec::new(),
            },
        ))
    }

    /// The reference's connect-time `subscriptions/listen`
    /// (`_autoOpenedSubscription`): opened after the modern list cycles when
    /// the discovered capabilities advertise a listChanged flag, awaited for
    /// its acknowledged notification, then handed to the connection's listen
    /// lifecycle task (`listen`). The POST and the ack wait are bounded by the
    /// reference's listen-level connect timeout (`modern_listen_timeout`,
    /// clamped by the whole-connect deadline), so an unacknowledged listen
    /// gives up and the connect proceeds without a subscription before the
    /// whole-connect race fails it: a timeout abandons the pending POST or the
    /// ack read and posts `notifications/cancelled` naming `listen:0`
    /// (best-effort). A denial, a refused or non-SSE POST, or a stream that
    /// ends before the ack (no cancel) leaves the connect without a
    /// subscription.
    ///
    /// The spawned watcher runs the reference's reopen ladder after that: a
    /// connect-time failure opens from zero, and an open stream's close
    /// re-lists after `[1000, 2000, 4000]` ms starting at the current delay
    /// index (a stream held at least 10 s resets the index to 0; a graceful
    /// close waits 5 s first and gives up when the index is past the ladder;
    /// with streams held under 10 s, the third reopen's close or three failed
    /// rungs ends the ladder). After `windowMax` (default 5) successful
    /// reopens inside the trailing hour, with the
    /// `tengu_mcp_listen_reopen_park` gate on (default) and the delay index
    /// still inside the ladder, the reference parks re-listen for
    /// `parkDelayMinutes` (default 360, +/-20 %), polling the gate every 5 s
    /// and then relisting from rung 0.
    /// Every attempt takes the next `listen:N` id, failed attempts included,
    /// and is bounded by the connect budget (`connect_budget().duration`); a
    /// timed-out attempt posts `notifications/cancelled` naming its own id. A
    /// successful reopen (or open-from-zero) refetches the lists the filter
    /// asked for: this crate's only refetch path is tools, so a
    /// `toolsListChanged` filter notifies the connection's `ToolsChanged`
    /// gate. Prompts and resources refetch have no path here (deferred), and
    /// the reference's `mcpDebug` telemetry for a refused POST keeps no sink
    /// here; the refused POST's error sentence still names
    /// `subscriptions/listen` and the refused status or content type.
    async fn open_modern_listen(
        &mut self,
        version: &str,
        capabilities: &Value,
        deadline: Option<tokio::time::Instant>,
    ) {
        let Some(filter) = modern_listen_filter(capabilities) else {
            return;
        };
        if listen_denylisted(&self.host, Some(&self.endpoint.get())) {
            return;
        }
        let on_timeout = modern_listen_timeout(connect_budget(&self.host));
        let initial_timeout = deadline.map_or(on_timeout, |outer| {
            outer.saturating_duration_since(tokio::time::Instant::now()).min(on_timeout)
        });
        let reopen_timeout = connect_budget(&self.host).duration;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let reader = AbortOnDrop::new(tokio::spawn(modern_listen_watcher(
            self.host.clone(),
            RemoteWire::from_client(self),
            version.to_owned(),
            filter,
            self.tools_changed.clone(),
            initial_timeout,
            reopen_timeout,
            ListenLadder::REFERENCE,
            Some(InitialListenAck(Some(tx))),
        )));
        // The watcher settles the receiver when the connect-time attempt
        // acknowledges, fails or times out; a cancelled connect drops the
        // guard, aborting the watcher and settling the receiver too.
        let _ = rx.await;
        let handle = reader.take();
        if let Some(handle) = handle
            && let Some(previous) = self.listen.replace(handle)
        {
            previous.abort();
        }
    }

    /// The reference's expired-session recovery: two re-initializations in
    /// the measured wire order - both server/discover probes, both
    /// initializes, then each transport's own notifications/initialized -
    /// leaving the newest session on the connection for the retried call
    /// (measured 2026-12-13: discover, discover, initialize, initialize,
    /// notifications/initialized s2, notifications/initialized s3, tools/call
    /// s3).
    pub(crate) async fn reinitialize_session(&mut self) -> Result<(), String> {
        let deadline = Some(tokio::time::Instant::now() + MCP_TIMEOUT);
        // The stale session must not ride a fresh handshake.
        self.put_session_header(None);
        self.discover(deadline).await;
        self.discover(deadline).await;
        let first = self.initialize_session(deadline).await?;
        self.put_session_header(None);
        let second = self.initialize_session(deadline).await?;
        // Each re-initialization's notification rides its own session.
        self.put_session_header(first);
        let _ = self
            .post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), deadline)
            .await?;
        self.put_session_header(second);
        let status = self
            .post(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), deadline)
            .await?;
        // The reference builds a fresh transport on the recovery and its GET
        // stream opens only when the newest notification is answered 202
        // (measured 2026-12-13: GET sid=s3 after the re-initializations).
        if status == reqwest::StatusCode::ACCEPTED {
            self.open_stream().await;
        }
        Ok(())
    }

    /// One re-initialization's `initialize`, answering the session the
    /// server assigned.
    async fn initialize_session(
        &mut self,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Option<String>, String> {
        let init = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"roots": {"listChanged": true}, "elicitation": {}},
                    "clientInfo": serde_json::from_str::<Value>(CLIENT_INFO).unwrap_or(Value::Null),
                }),
                deadline,
            )
            .await?;
        let Some(result) = init.get("result") else {
            if let Some(message) =
                init.get("error").and_then(|error| error.get("message")).and_then(Value::as_str)
            {
                return Err(message.to_owned());
            }
            return Err("initialize failed".to_owned());
        };
        if let Some(sentence) = initialize_result_failure(result) {
            return Err(sentence);
        }
        if let Some(version) = result.get("protocolVersion").and_then(Value::as_str) {
            self.protocol.set(Some(version.to_owned()));
        }
        Ok(self.session_header())
    }

    /// The detached form of one `tools/call` when the connection has a
    /// response router: the request body and transport snapshot are taken
    /// now, and the returned future posts and settles by JSON-RPC id outside
    /// the per-server client lock, so same-server concurrent calls overlap
    /// (the reference's id multiplexing).
    fn detached_tool_call(
        &mut self,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        activity: Option<std::sync::Arc<CallActivity>>,
        replay: Option<&InputRequiredReplay>,
    ) -> Option<PendingToolCall> {
        let router = self.responses.clone()?;
        let id = self.next_id;
        self.next_id += 1;
        if let Some(activity) = activity.as_ref() {
            activity.set_request_id(id);
            if let Some(handle) = remote_cancel_handle(RemoteWire::from_client(self)) {
                activity.set_cancel_handle(handle);
            }
        }
        let params = call_params_with_replay(tool, arguments, tool_use_id, id, replay);
        // The detached future can be dropped before it runs; holding the
        // deep arguments behind `DeepJson` keeps that drop iterative.
        let body = DeepJson::new(self.request_body("tools/call", id, params));
        let deadline = activity.as_ref().and_then(|activity| activity.deadline());
        let notice_owner = activity.as_ref().and_then(|activity| activity.notice_owner());
        let watch = activity.map(|activity| self.activity.watch(&id.to_string(), activity));
        let activity = std::sync::Arc::clone(&self.activity);
        match self.kind {
            RemoteKind::Sse => {
                let wire = RemoteWire::from_client(self);
                Some(PendingToolCall::Detached(Box::pin(async move {
                    let _call = activity.call_watchdog();
                    let _watch = watch;
                    let response = match wire.post(body.into_value(), None).await {
                        Ok(_) => router.wait(&id.to_string(), deadline).await,
                        Err(failure) => Err(failure.message()),
                    };
                    let result = response
                        .map_err(ToolCallError::message)
                        .and_then(|message| called_tool_result(&message));
                    ToolCallOutcome::ready(result)
                })))
            }
            RemoteKind::Http => {
                let carried_session = self.session_header().is_some();
                let modern = self.modern();
                let exchange = RemoteExchange::from_client(self, notice_owner);
                let closed_sentence = stream_closed_sentence(&self.legacy_state);
                Some(PendingToolCall::Detached(Box::pin(async move {
                    let _call = activity.call_watchdog();
                    let _watch = watch;
                    let outcome = if modern {
                        exchange
                            .exchange(id, "tools/call", body.into_value(), carried_session, None)
                            .await
                    } else {
                        exchange_in_task(
                            &activity,
                            exchange,
                            id,
                            body,
                            carried_session,
                            &closed_sentence,
                        )
                        .await
                    };
                    let response = match outcome.reply {
                        HttpReply::Answer(result) => result.map_err(RequestFailure::message),
                        HttpReply::Deferred => router.wait(&id.to_string(), deadline).await,
                    };
                    let result = response
                        .map_err(ToolCallError::message)
                        .and_then(|message| called_tool_result(&message));
                    ToolCallOutcome { result, session_expired: outcome.session_expired }
                })))
            }
        }
    }

    /// Starts one tool call on the remote transport: detached when the
    /// connection has a response router, else the locked round trip (with the
    /// session-expiry recovery when `recover` asks for it, as the tool-call
    /// layer does).
    pub(crate) async fn start_tool_call(
        &mut self,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        recover: bool,
        activity: Option<std::sync::Arc<CallActivity>>,
        replay: Option<&InputRequiredReplay>,
    ) -> PendingToolCall {
        if let Some(call) =
            self.detached_tool_call(tool, arguments, tool_use_id, activity.clone(), replay)
        {
            return call;
        }
        // Scope the expiry latch to this round: a non-tool request's stale
        // 404 must not make a later failed call look answered.
        self.session_expired = false;
        let result = self.call_tool(tool, arguments, tool_use_id, activity.clone(), replay).await;
        if recover && result.is_err() && self.take_session_expired() {
            // The expired round was answered (the 400/404 response settled it
            // with no JSON-RPC code): clear its id and cancel handle so a stop
            // landing during the re-initialization posts no cancellation for
            // it.
            if let Some(activity) = activity.as_ref() {
                activity.clear_call();
            }
            return match self.reinitialize_session().await {
                Ok(()) => PendingToolCall::Ready(ToolCallOutcome::ready(
                    self.call_tool(tool, arguments, tool_use_id, activity, replay).await,
                )),
                Err(error) => PendingToolCall::Ready(ToolCallOutcome::ready(Err(
                    ToolCallError::message(error),
                ))),
            };
        }
        PendingToolCall::Ready(ToolCallOutcome::ready(result))
    }

    /// One streamable-HTTP `tools/call` round whose exchange runs as a
    /// connection-tracked task (legacy era): dropping the caller's future
    /// leaves the POST running until the server answers or the connection
    /// closes, while a cancel or timeout posts its notification.
    async fn request_tool_call_in_task(
        &mut self,
        params: Value,
        notice_owner: Option<DeferredToolsOwner>,
    ) -> Result<Value, RequestFailure> {
        let id = self.next_id;
        self.next_id += 1;
        let body = DeepJson::new(self.request_body("tools/call", id, params));
        let carried_session = self.session_header().is_some();
        let exchange = RemoteExchange::from_client(self, notice_owner);
        let closed_sentence = stream_closed_sentence(&self.legacy_state);
        let outcome =
            exchange_in_task(&self.activity, exchange, id, body, carried_session, &closed_sentence)
                .await;
        self.dial_tunnel = outcome.dial_tunnel;
        if outcome.session_expired {
            self.session_expired = true;
        }
        match outcome.reply {
            HttpReply::Answer(result) => result,
            HttpReply::Deferred => {
                self.read_response(id, None).await.map_err(response_request_failure)
            }
        }
    }

    pub(crate) async fn call_tool(
        &mut self,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        activity: Option<std::sync::Arc<CallActivity>>,
        replay: Option<&InputRequiredReplay>,
    ) -> Result<Value, ToolCallError> {
        let _call = self.activity.call_watchdog();
        let id = self.next_id;
        if let Some(activity) = activity.as_ref() {
            activity.set_request_id(id);
            if let Some(handle) = remote_cancel_handle(RemoteWire::from_client(self)) {
                activity.set_cancel_handle(handle);
            }
        }
        let params = call_params_with_replay(tool, arguments, tool_use_id, id, replay);
        let _watch = activity
            .as_ref()
            .map(|activity| self.activity.watch(&id.to_string(), std::sync::Arc::clone(activity)));
        let notice_owner = activity.as_ref().and_then(|activity| activity.notice_owner());
        // The host's tool timeout and idle watchdog bound the call.
        if !self.modern() {
            if self.kind == RemoteKind::Http {
                let response = self
                    .request_tool_call_in_task(params, notice_owner)
                    .await
                    .map_err(|failure| ToolCallError::message(failure.message()))?;
                return called_tool_result(&response);
            }
            let response = self
                .request_classified_with_headers("tools/call", params, None, &[], notice_owner)
                .await
                .map_err(|failure| ToolCallError::message(failure.message()))?;
            return called_tool_result(&response);
        }
        let headers = x_mcp_param_headers(&self.tools_listing, tool, arguments);
        let message = self
            .request_classified_with_headers("tools/call", params, None, &headers, notice_owner)
            .await
            .map_err(|failure| ToolCallError::message(failure.message()))?;
        called_tool_result(&message)
    }

    /// The modern `tools/call` outputSchema compile: the tool's newest
    /// `tools/list` entry's `outputSchema` compiled into an Ajv-compatible
    /// validator, if the listing declared one.
    pub(crate) fn modern_output_validator(
        &self,
        tool: &str,
    ) -> Result<Option<CompiledOutputSchema>, String> {
        output_validator_for_tool(&self.tools_listing, tool)
    }
}

impl Drop for RemoteClient {
    /// A dropped client withdraws every pending server-request ask first
    /// (`activity.close()`), before the stream reader, the dispatcher and the
    /// listen task are aborted, so no router close guard can settle an
    /// in-flight call ahead of the withdrawal. Dropping a tokio `JoinHandle`
    /// only detaches the task, and the reader would stay parked on the
    /// response stream (holding its socket) until its next send, so the tasks
    /// are aborted next. The connection's tracked tasks - tail readers and
    /// detached server-request handlers, which the response-stream
    /// elicitations ride - are aborted for the same reason.
    fn drop(&mut self) {
        self.activity.close();
        self.stream.abort();
        if let Some(dispatch) = self.dispatch.take() {
            dispatch.abort();
        }
        if let Some(listen) = self.listen.take() {
            listen.abort();
        }
    }
}

/// Resolves an SSE `endpoint` value against the stream URL, the reference's
/// `new URL(data, url)` plus its origin check: an unparseable URL is `Invalid
/// URL`, and an endpoint on another origin is refused with that origin.
pub(crate) fn resolve_endpoint(base: &str, endpoint: &str) -> Result<String, String> {
    let base = reqwest::Url::parse(base).map_err(|_| "Invalid URL".to_owned())?;
    let parsed = base.join(endpoint).map_err(|_| "Invalid URL".to_owned())?;
    if parsed.origin() != base.origin() {
        return Err(format!(
            "Endpoint origin does not match connection origin: {}",
            parsed.origin().ascii_serialization()
        ));
    }
    Ok(parsed.to_string())
}

/// The buffer a single SSE frame may occupy before the stream is treated as
/// broken.
pub(crate) const MAX_SSE_BUFFER: usize = 16 * 1024 * 1024;
/// The most a legacy read's endpoint-quiescence window may pull from the body
/// before it flushes its withheld events and resumes normal streaming: an
/// explicit chunk and byte budget checked as each drained chunk is scanned, so
/// a burst or continuous stream cannot grow memory without bound.
pub(crate) const MAX_LEGACY_DRAIN_CHUNKS: usize = 1024;
pub(crate) const MAX_LEGACY_DRAIN_BYTES: usize = MAX_SSE_BUFFER;
/// How many drained chunks a legacy window pulls before giving other tasks a
/// turn, so a continuously ready body cannot spin without yielding.
pub(crate) const LEGACY_DRAIN_YIELD_EVERY: usize = 16;
/// The legacy list walk's bounds (legacy-era `tools/list` and the modern
/// era's `prompts/list` and `resources/list`): twenty pages and 10,000
/// entries, so a server that always returns a cursor or unbounded entries
/// cannot grow the process without limit. The modern `tools/list`
/// walk is bounded by `MODERN_LIST_MAX_PAGES` alone, matching the
/// reference's `_listAllPages`.
pub(crate) const MAX_MCP_PAGES: usize = 20;
pub(crate) const MAX_MCP_ENTRIES: usize = 10_000;
/// The reference SDK's `_listAllPages` pagination bound (`_listMaxPages`, 64):
/// `tools/list` throws `ListPaginationExceeded` once 64 pages are fetched and
/// the server still hands out an unvisited cursor, unlike the legacy list
/// walk's silent twenty-page cap.
pub(crate) const MODERN_LIST_MAX_PAGES: usize = 64;

/// The reference's tools/list retry ladder (measured 2026-12-09): a
/// reply that fails the tools/list parse is asked again three times, 250, 500
/// and 1000 ms apart, so the server sees four `tools/list` calls in all. A
/// list that still fails is discarded whole; the connection survives and the
/// server reads `connected` with no tools.
pub(crate) const TOOL_LIST_RETRY_DELAYS_MS: [u64; 3] = [250, 500, 1000];
