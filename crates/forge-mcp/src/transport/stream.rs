//! The SSE frame scanner and stream readers, the response-stream dispatch and
//! tail reader, and the modern `subscriptions/listen` watcher.

use std::time::Duration;

use futures_util::{FutureExt, Stream, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::call::{CallAbortEntry, CallSettleAbort, ConnectionActivity};
use crate::config::{DeferredToolsOwner, MCP_TIMEOUT_SENTENCE, SUBSCRIPTION_ID_META};
use crate::elicitation::{
    answer_elicitation_request, elicitation_complete, handle_server_notification,
    post_server_reply, spawn_answer_server_request_later,
};
use crate::host::Host;
use crate::list::ListFailureKind;
use crate::support::{
    JSON_MAX_DEPTH, ParseFailure, invalid_json_error, json_pretty, parse_json_frame_checked,
    parse_json_raw_checked,
};
use crate::tools::ToolsChanged;
use crate::transport::remote::{
    LEGACY_DRAIN_YIELD_EVERY, LegacySseReader, MAX_LEGACY_DRAIN_BYTES, MAX_LEGACY_DRAIN_CHUNKS,
    MAX_SSE_BUFFER, RemoteWire, SseEvent, resolve_endpoint, until,
};
use crate::transport::schema::{
    enveloped_params, id_issues, invalid_type, is_safe_int, jsonrpc_issue, safe_int_issue,
    unknown_keys,
};
use crate::transport::{
    report_json_parser_unavailable, report_json_parser_unavailable_for, report_json_too_deep,
    report_json_too_deep_for,
};

pub(crate) fn message_union_dump(message: &Value) -> Option<String> {
    let Some(object) = message.as_object() else {
        // zod parses a non-object against every union branch and reports
        // `invalid_type: object` on all four; an array-body element parses
        // through the same union, so the transport throws before dispatching
        // any element (measured 2026-12-23: a JSON array body `[42, ...]`
        // fails the request where `[null, ...]` does the same).
        let branch = json!([invalid_type("object", &[])]);
        let branches = vec![branch.clone(), branch.clone(), branch.clone(), branch];
        return json_pretty(&json!([{
            "code": "invalid_union",
            "errors": branches,
            "path": [],
            "message": "Invalid input",
        }]));
    };
    let mut branches: Vec<Value> = Vec::new();
    // Request: jsonrpc, id, method, params?.
    let mut issues = Vec::new();
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        issues.push(jsonrpc_issue());
    }
    issues.extend(id_issues(object, true));
    if !object.get("method").is_some_and(Value::is_string) {
        issues.push(invalid_type("string", &["method"]));
    }
    if object.get("params").is_some_and(|params| !params.is_object()) {
        issues.push(invalid_type("object", &["params"]));
    }
    unknown_keys(object, &["jsonrpc", "id", "method", "params"], &mut issues);
    branches.push(Value::Array(issues));
    // Notification: jsonrpc, method, params?.
    let mut issues = Vec::new();
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        issues.push(jsonrpc_issue());
    }
    if !object.get("method").is_some_and(Value::is_string) {
        issues.push(invalid_type("string", &["method"]));
    }
    if object.get("params").is_some_and(|params| !params.is_object()) {
        issues.push(invalid_type("object", &["params"]));
    }
    unknown_keys(object, &["jsonrpc", "method", "params"], &mut issues);
    branches.push(Value::Array(issues));
    // Result response: jsonrpc, id, result.
    let mut issues = Vec::new();
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        issues.push(jsonrpc_issue());
    }
    issues.extend(id_issues(object, true));
    if !object.get("result").is_some_and(Value::is_object) {
        issues.push(invalid_type("object", &["result"]));
    }
    unknown_keys(object, &["jsonrpc", "id", "result"], &mut issues);
    branches.push(Value::Array(issues));
    // Error response: jsonrpc, id?, error{code, message, data?}.
    let mut issues = Vec::new();
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        issues.push(jsonrpc_issue());
    }
    issues.extend(id_issues(object, false));
    match object.get("error").and_then(Value::as_object) {
        Some(error) => {
            match error.get("code") {
                Some(code) if code.is_number() => {
                    if !is_safe_int(code) {
                        issues.push(safe_int_issue(&["error", "code"]));
                    }
                }
                _ => issues.push(invalid_type("number", &["error", "code"])),
            }
            if !error.get("message").is_some_and(Value::is_string) {
                issues.push(invalid_type("string", &["error", "message"]));
            }
        }
        None => issues.push(invalid_type("object", &["error"])),
    }
    unknown_keys(object, &["jsonrpc", "id", "error"], &mut issues);
    branches.push(Value::Array(issues));
    if branches.iter().any(|branch| branch.as_array().is_some_and(Vec::is_empty)) {
        return None;
    }
    json_pretty(&json!([{
        "code": "invalid_union",
        "errors": branches,
        "path": [],
        "message": "Invalid input",
    }]))
}

/// The server-frame queue's bound. A bounded channel backpressures a server
/// that streams while idle instead of growing the process without limit.
pub(crate) const MAX_MCP_EVENTS: usize = 1024;
/// One MCP request's deadline, covering the write, the response headers and a
/// non-streamed body as well as the streamed reads.
pub(crate) const MCP_TIMEOUT: Duration = Duration::from_secs(30);

/// The earliest SSE frame terminator, as the frame's end offset and the
/// terminator length. A frame ends at an empty line under the reference
/// parser's CR, LF or CRLF line rule; a trailing CR is held because it may
/// still be the first half of a CRLF.
///
/// The scanner carries its position across stream chunks: both readers hold
/// one scanner and append each chunk to the buffer, so a chunk that ends on
/// a line break or mid-line resumes where it stopped instead of rescanning
/// from a slice that begins inside a break.
pub(crate) struct SseFrameScanner {
    scan: usize,
    line_start: usize,
    previous_break: Option<(usize, usize)>,
}

impl SseFrameScanner {
    pub(crate) fn new() -> Self {
        Self { scan: 0, line_start: 0, previous_break: None }
    }

    /// Resets to a fresh scan at buffer offset 0, for a drained buffer.
    pub(crate) fn reset(&mut self) {
        *self = Self::new();
    }

    /// The first complete frame's content end and terminator length relative
    /// to `buffer`, or `None` when no empty line has arrived yet. A returned
    /// boundary resets the scanner for the frame after the caller drains it.
    pub(crate) fn next_frame(&mut self, buffer: &[u8]) -> Option<(usize, usize)> {
        let mut index = self.scan;
        while index < buffer.len() {
            let length = match buffer[index] {
                b'\r' => {
                    if index + 1 == buffer.len() {
                        self.scan = index;
                        return None;
                    }
                    if buffer[index + 1] == b'\n' { 2 } else { 1 }
                }
                b'\n' => 1,
                _ => {
                    index += 1;
                    continue;
                }
            };
            if index == self.line_start {
                let boundary = match self.previous_break {
                    Some((at, previous)) => (at, previous + length),
                    None => (0, length),
                };
                self.reset();
                return Some(boundary);
            }
            self.previous_break = Some((index, length));
            index += length;
            self.line_start = index;
        }
        self.scan = index;
        None
    }
}

/// One-shot scan over a buffer already in hand: the first complete frame's
/// boundary, or `None`. The streaming readers use [`SseFrameScanner`] directly;
/// this wrapper serves the framing tests.
#[cfg(test)]
pub(crate) fn frame_boundary(buffer: &[u8]) -> Option<(usize, usize)> {
    SseFrameScanner::new().next_frame(buffer)
}

/// Splits a frame's text into lines on CR, LF or CRLF. CR and LF are ASCII
/// bytes, so every slice stays on a UTF-8 boundary.
pub(crate) fn frame_lines(frame: &str) -> Vec<&str> {
    let bytes = frame.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' => {
                lines.push(&frame[start..index]);
                index += if bytes.get(index + 1) == Some(&b'\n') { 2 } else { 1 };
                start = index;
            }
            b'\n' => {
                lines.push(&frame[start..index]);
                index += 1;
                start = index;
            }
            _ => index += 1,
        }
    }
    if start < bytes.len() {
        lines.push(&frame[start..]);
    }
    lines
}

/// Strips a UTF-8 BOM once at stream start. A buffered prefix shorter than
/// the BOM keeps the flag set, since the BOM can straddle chunk edges.
/// Returns whether it drained the BOM, so the caller resets its frame
/// scanner to the drained buffer's start (a BOM split across chunks was
/// already scanned as line bytes while the prefix waited).
pub(crate) fn strip_stream_bom(buffer: &mut Vec<u8>, at_stream_start: &mut bool) -> bool {
    const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
    if !*at_stream_start {
        return false;
    }
    if buffer.starts_with(&BOM) {
        buffer.drain(..BOM.len());
        *at_stream_start = false;
        true
    } else if buffer.len() >= BOM.len() || !BOM.starts_with(buffer.as_slice()) {
        *at_stream_start = false;
        false
    } else {
        false
    }
}

/// The sentence a response body nested deeper than [`JSON_MAX_DEPTH`] answers:
/// the `JSON Parse error` prefix with this crate's depth refusal naming the
/// cap, never serde's recursion-limit sentence.
pub(crate) fn json_depth_refusal_sentence() -> String {
    format!("JSON Parse error: response nested deeper than {JSON_MAX_DEPTH} levels")
}

/// The reference's `JSON.parse` sentence for a response body its runtime
/// rejects (`response.json()` throwing in the transport): the parse message
/// behind the reference's prefix. The caller reaches this only when the
/// lenient parser refused the body, so serde has an error to shape. A payload
/// nested deeper than the cap is reported through the host stderr sink and
/// answers [`json_depth_refusal_sentence`]; a parse that needs the unavailable
/// shared worker is reported through the host stderr sink and answers a
/// parser-unavailable sentence. A body nested 128 through the cap is shaped
/// with its real syntax error, parsed on a bounded scratch stack with serde's
/// recursion limit disabled, never serde's recursion-limit sentence.
pub(crate) fn json_parse_sentence(host: &Host, server: &str, body: &str) -> String {
    match parse_json_raw_checked(body) {
        Ok(_) => return "JSON Parse error".to_owned(),
        Err(ParseFailure::TooDeep) => {
            report_json_too_deep(host, server);
            return json_depth_refusal_sentence();
        }
        Err(ParseFailure::Unavailable) => {
            report_json_parser_unavailable(host, server);
            return format!("JSON Parse error: {}", ParseFailure::Unavailable);
        }
        Err(ParseFailure::Invalid) => {}
    }
    match invalid_json_error(body) {
        Some(error) => format!("JSON Parse error: {}", host.http().json_parse_error(body, &error)),
        None => "JSON Parse error".to_owned(),
    }
}

/// A response body bounded at the SSE buffer cap.
pub(crate) async fn capped_body(response: reqwest::Response) -> Result<String, String> {
    let mut stream = response.bytes_stream();
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| error.to_string())?;
        body.extend_from_slice(&chunk);
        if body.len() > MAX_SSE_BUFFER {
            return Err("MCP response exceeded the cap".to_owned());
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// The version-negotiation probe's timeout sentence (`Gc`: `Version
/// negotiation probe timed out after ${timeoutMs}ms`).
pub(crate) fn probe_timeout_sentence(millis: f64) -> String {
    format!("Version negotiation probe timed out after {millis}ms")
}

/// One SSE body's event payloads: the `data:` lines joined per event. The
/// reference probes with `text/event-stream` only when the server answers so;
/// an empty body is a stream that ended with no message.
pub(crate) fn sse_event_data(body: &str) -> Vec<String> {
    let mut events = Vec::new();
    let mut data = Vec::new();
    for line in body.lines() {
        if line.is_empty() {
            if !data.is_empty() {
                events.push(data.join("\n"));
                data.clear();
            }
            continue;
        }
        if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value).to_owned());
        }
    }
    if !data.is_empty() {
        events.push(data.join("\n"));
    }
    events
}

/// The reference's modern 400 delivery (`mge` + the id match): the body parses
/// as a strict JSON-RPC error response whose id equals the sent request's. The
/// message is then the request's answer instead of the POST sentence. A body
/// nested deeper than the cap is reported through the host stderr sink (at
/// most once per connection when `activity` is Some) and answers `None`; a
/// worker-unavailable parse is reported through the host stderr sink (at most
/// once per connection when `activity` is Some) and answers `None`.
pub(crate) fn delivered_jsonrpc_error(
    host: &Host,
    server: &str,
    body: &str,
    id: u64,
    activity: Option<&ConnectionActivity>,
) -> Option<Value> {
    let message = match parse_json_raw_checked(body) {
        Ok(message) => message,
        Err(ParseFailure::TooDeep) => {
            report_json_too_deep_for(host, server, activity);
            return None;
        }
        Err(ParseFailure::Unavailable) => {
            report_json_parser_unavailable_for(host, server, activity);
            return None;
        }
        Err(ParseFailure::Invalid) => return None,
    };
    let object = message.as_object()?;
    if object.keys().any(|key| !matches!(key.as_str(), "jsonrpc" | "id" | "error")) {
        return None;
    }
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return None;
    }
    if object.get("id").and_then(Value::as_u64) != Some(id) {
        return None;
    }
    let error = object.get("error")?.as_object()?;
    // The error object's own unknown keys are stripped by the schema, not
    // rejected.
    error.get("code")?.as_i64()?;
    error.get("message")?.as_str()?;
    Some(message)
}

/// A streaming SSE reader's scan state: the bytes of the frame in progress,
/// the frame scanner that resumes across chunks, the stream-start BOM flag and
/// the events an endpoint quiescence window is withholding.
pub(crate) struct SseReadState {
    buffer: Vec<u8>,
    scanner: SseFrameScanner,
    at_stream_start: bool,
    deferred: Option<Vec<SseEvent>>,
}

/// Whether scanning one legacy chunk leaves the read running or ends it: the
/// sender closed or an endpoint event failed to resolve.
pub(crate) enum ChunkScan {
    Continue,
    Stop,
}

impl SseReadState {
    fn new() -> Self {
        Self {
            buffer: Vec::new(),
            scanner: SseFrameScanner::new(),
            at_stream_start: true,
            deferred: None,
        }
    }

    /// Appends one body chunk and scans every frame it completes. `Ok(Stop)`
    /// ends the read without an error: the receiver closed or an `endpoint`
    /// event failed to resolve (with the error recorded on `legacy`).
    async fn push_chunk(
        &mut self,
        chunk: &[u8],
        sender: &mpsc::Sender<SseEvent>,
        last_event_id: &mut Option<String>,
        server_retry_ms: &mut Option<u64>,
        mut legacy: Option<&mut LegacySseReader>,
    ) -> Result<ChunkScan, String> {
        self.buffer.extend_from_slice(chunk);
        if strip_stream_bom(&mut self.buffer, &mut self.at_stream_start) {
            self.scanner.reset();
        }
        while let Some((end, length)) = self.scanner.next_frame(&self.buffer) {
            let frame = String::from_utf8_lossy(&self.buffer[..end]).into_owned();
            self.buffer.drain(..end + length);
            // The frame's own id, independent of whether it carried data: an
            // id-only frame still advances the reconnect cursor.
            if let Some(id) = frame_lines(&frame)
                .into_iter()
                .filter_map(|line| line.strip_prefix("id:"))
                .next_back()
            {
                *last_event_id = Some(id.trim_start().to_owned());
            }
            let parsed = parse_frame(&frame);
            if let Some(retry) = parsed.retry {
                *server_retry_ms = Some(retry);
            }
            if let Some(event) = parsed.event {
                if event.event == "endpoint"
                    && let Some(legacy) = legacy.as_deref_mut()
                {
                    match resolve_endpoint(&legacy.stream_url, event.data.trim()) {
                        Ok(endpoint) => {
                            legacy.endpoint.set(endpoint);
                            legacy.seen = true;
                        }
                        Err(error) => {
                            legacy.error = Some(error);
                            // The withheld endpoint events stay withheld (the
                            // connect must not post to one), but every other
                            // event collected before the error still reaches
                            // the dispatcher in order.
                            let _ = self.flush_deferred_non_endpoint(sender).await;
                            return Ok(ChunkScan::Stop);
                        }
                    }
                }
                let defer = legacy.as_deref().is_some_and(|legacy| {
                    self.deferred.is_some()
                        || (event.event == "endpoint" && !legacy.handshake_complete())
                });
                if defer {
                    self.deferred.get_or_insert_with(Vec::new).push(event);
                } else if sender.send(event).await.is_err() {
                    return Ok(ChunkScan::Stop);
                }
            }
        }
        if self.buffer.len() > MAX_SSE_BUFFER {
            // An unbounded frame is a broken stream, and the reference's own
            // overflow is a terminal error.
            return Err("MCP response exceeded the frame buffer".to_owned());
        }
        Ok(ChunkScan::Continue)
    }

    /// Sends every event a quiescence window withheld, in order. Returns
    /// whether the receiver is still open.
    async fn flush_deferred(&mut self, sender: &mpsc::Sender<SseEvent>) -> bool {
        if let Some(deferred) = self.deferred.take() {
            for event in deferred {
                if sender.send(event).await.is_err() {
                    return false;
                }
            }
        }
        true
    }

    /// Sends the withheld events that are not `endpoint` frames, in order,
    /// dropping the withheld endpoint events so the connect still cannot post
    /// to one. Returns whether the receiver is still open.
    async fn flush_deferred_non_endpoint(&mut self, sender: &mpsc::Sender<SseEvent>) -> bool {
        if let Some(deferred) = self.deferred.take() {
            for event in deferred {
                if event.event != "endpoint" && sender.send(event).await.is_err() {
                    return false;
                }
            }
        }
        true
    }
}

/// Reads SSE frames from a response body into `sender` until the stream ends
/// or fails. The scan resumes where the last one stopped, so a long body costs
/// one pass. `last_event_id` is updated as frames arrive, and it survives a
/// read error: the reference reconnects with the last id it saw whether the
/// stream ended or dropped (measured 2026-11-27).
/// `server_retry_ms` takes every frame's `retry:` value, the transport-scoped
/// delay that survives stream ends and reconnects. `legacy` resolves every
/// `endpoint` event for the legacy HTTP+SSE transport against its stream URL
/// and moves the shared POST target; an invalid endpoint records its error
/// and ends the read.
pub(crate) async fn read_sse(
    response: reqwest::Response,
    sender: mpsc::Sender<SseEvent>,
    last_event_id: &mut Option<String>,
    server_retry_ms: &mut Option<u64>,
    legacy: Option<&mut LegacySseReader>,
) -> Result<(), String> {
    read_sse_stream(
        response.bytes_stream().map(|chunk| chunk.map_err(|error| terminal_error_sentence(&error))),
        sender,
        last_event_id,
        server_retry_ms,
        legacy,
    )
    .await
}

/// Reads SSE frames from a body chunk stream into `sender` until the stream
/// ends or fails. `read_sse` maps reqwest's response body onto this seam, so a
/// test can drive the reader over a synthetic multi-item stream; an item's
/// error carries the terminal-error sentence.
pub(crate) async fn read_sse_stream<S>(
    mut stream: S,
    sender: mpsc::Sender<SseEvent>,
    last_event_id: &mut Option<String>,
    server_retry_ms: &mut Option<u64>,
    mut legacy: Option<&mut LegacySseReader>,
) -> Result<(), String>
where
    S: Stream<Item = Result<bytes::Bytes, String>> + Unpin,
{
    let mut state = SseReadState::new();
    loop {
        let Some(chunk) = stream.next().await else {
            break;
        };
        // A clean end is not an error; a read failure is the terminal error
        // the retry ladder counts (measured 2026-11-28).
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => return Err(error),
        };
        match state
            .push_chunk(&chunk, &sender, last_event_id, server_retry_ms, legacy.as_deref_mut())
            .await?
        {
            ChunkScan::Continue => {}
            ChunkScan::Stop => return Ok(()),
        }
        if legacy.is_none() || state.deferred.is_none() {
            continue;
        }
        // Hyper hands back one body item per decoded chunk, so one response
        // read can arrive as several items; while an `endpoint` event is
        // withheld, give the connection task a turn and drain what it has
        // ready, repeating until a whole yield-and-drain turn pulls no chunk
        // before releasing the withheld events. One yield is scheduler
        // dependent: the connection task may hand over the second item on the
        // next turn instead. An invalid `endpoint` found in any turn therefore
        // fails the connect before a valid one is delivered and the handshake
        // posts to it. Every drained chunk is scanned as it arrives, under an
        // explicit chunk and byte budget that also bounds the number of turns
        // (a turn repeats only after pulling a chunk), and the drain yields
        // periodically so a continuously ready body cannot grow memory without
        // bound or spin without letting other tasks run. A busy stream that
        // outruns the budget keeps streaming: the withheld events are flushed
        // in order and normal reading resumes rather than failing the read.
        let mut read_error = None;
        let mut ended = false;
        let mut budget_exhausted = false;
        let mut window_chunks = 0usize;
        let mut window_bytes = 0usize;
        loop {
            tokio::task::yield_now().await;
            let mut pulled = 0usize;
            loop {
                match stream.next().now_or_never() {
                    Some(Some(Ok(chunk))) => {
                        window_chunks += 1;
                        window_bytes = window_bytes.saturating_add(chunk.len());
                        let over_budget = window_chunks > MAX_LEGACY_DRAIN_CHUNKS
                            || window_bytes > MAX_LEGACY_DRAIN_BYTES;
                        match state
                            .push_chunk(
                                &chunk,
                                &sender,
                                last_event_id,
                                server_retry_ms,
                                legacy.as_deref_mut(),
                            )
                            .await?
                        {
                            ChunkScan::Continue => {}
                            ChunkScan::Stop => return Ok(()),
                        }
                        pulled += 1;
                        if over_budget {
                            budget_exhausted = true;
                            break;
                        }
                        if window_chunks.is_multiple_of(LEGACY_DRAIN_YIELD_EVERY) {
                            tokio::task::yield_now().await;
                        }
                    }
                    Some(Some(Err(error))) => {
                        read_error = Some(error);
                        break;
                    }
                    Some(None) => {
                        ended = true;
                        break;
                    }
                    None => break,
                }
            }
            if pulled == 0 || read_error.is_some() || ended || budget_exhausted {
                break;
            }
        }
        if !state.flush_deferred(&sender).await {
            return Ok(());
        }
        if let Some(error) = read_error {
            return Err(error);
        }
        if ended {
            break;
        }
    }
    Ok(())
}

/// The reference's terminal-error sentence (`pi`): it matches the error text
/// against seven fixed keys, and anything else is the error's own text behind
/// `Connection error: ` (measured 2026-11-28). The chain is
/// searched because the socket error sits under reqwest's body error.
pub(crate) fn terminal_error_sentence(error: &reqwest::Error) -> String {
    let mut chain = String::new();
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        chain.push_str(&current.to_string());
        chain.push('\n');
        source = current.source();
    }
    let lower = chain.to_ascii_lowercase();
    // A body error that is not a decode error is the socket dying mid-stream;
    // reqwest reports it only as "error decoding response body", with no
    // source chain to classify.
    let sentence = if error.is_timeout() || lower.contains("timed out") {
        Some("Connection timeout - network issue or server unresponsive")
    } else if error.is_body() || error.is_decode() || lower.contains("reset") {
        Some("Connection reset - server may have crashed or restarted")
    } else if lower.contains("refused") {
        Some("Connection refused - server may be down")
    } else if lower.contains("broken pipe") {
        Some("Broken pipe - server closed connection unexpectedly")
    } else if lower.contains("unreachable") {
        Some("Host unreachable - network connectivity issue")
    } else {
        None
    };
    match sentence {
        Some(sentence) => sentence.to_owned(),
        None => format!("Connection error: {error}"),
    }
}

/// The connection state a one-shot response stream needs to dispatch the
/// server's own frames, as the connection's reader does for the GET stream.
pub(crate) struct ResponseStreamDispatch {
    pub(crate) wire: RemoteWire,
    pub(crate) tools_changed: Option<ToolsChanged>,
    /// The turn that owns the request whose response stream this is, when a
    /// model-issued tool call set it: a `tools/list_changed` notice the stream
    /// carries queues under this owner.
    pub(crate) notice_owner: Option<DeferredToolsOwner>,
}

/// One `elicitation/create` riding a POST response stream: the abort watch
/// tells the handler the last active tool call settled, and the settle entry
/// withdraws the pending dialog ask when it clears.
pub(crate) struct ResponseStreamElicitation {
    pub(crate) abort: Option<tokio::sync::watch::Receiver<bool>>,
    /// The settle entry the dialog's pending-ask canceller attaches to, so the
    /// last active call withdraws the pending ask when it clears.
    pub(crate) call_abort: Option<std::sync::Arc<CallAbortEntry>>,
}

impl ResponseStreamElicitation {
    /// Whether the enclosing call has already settled.
    pub(crate) fn is_aborted(&self) -> bool {
        self.abort.as_ref().is_some_and(|abort| *abort.borrow())
    }

    pub(crate) async fn wait_aborted(&mut self) {
        let Some(abort) = self.abort.as_mut() else {
            std::future::pending::<()>().await;
            return;
        };
        let aborted = *abort.borrow();
        if aborted {
            return;
        }
        let _ = abort.changed().await;
    }
}

/// Spawns the handler for an `elicitation/create` that rides a POST response
/// stream. The handler runs off the reader so the whole delivery batch (and
/// the enclosing call's settle) is processed before the handler's first poll;
/// a settle registered by the batch is already aborted when the handler opens
/// its dialog ask, which the attached canceller withdraws, matching the
/// reference's same-turn handler-start and call-settle ordering.
pub(crate) fn spawn_response_stream_elicitation(
    wire: RemoteWire,
    params: Value,
    id: Value,
    abort: Option<CallSettleAbort>,
) {
    if wire.activity.is_closed() {
        return;
    }
    let (abort, call_abort) = match abort {
        Some(settle) => (Some(settle.receiver), Some(settle.entry)),
        None => (None, None),
    };
    let activity = std::sync::Arc::clone(&wire.activity);
    let handle = tokio::spawn(async move {
        let stream = ResponseStreamElicitation { abort, call_abort };
        let reply = answer_elicitation_request(
            &wire.host,
            &wire.server,
            &params,
            &id,
            wire.activity.as_ref(),
            Some(stream),
        )
        .await;
        post_server_reply(&wire, reply).await;
    });
    activity.track_task(handle);
}

/// One SSE frame read from a POST response body: parses the message and
/// dispatches it the way the connection's reader does. Returns the matching
/// response when this frame carries it. A legacy-era server request's handler
/// is spawned without awaiting it, so the reader finishes the delivery batch
/// (and the enclosing call settles) before the handler's first poll; a
/// modern-era server request is dropped with no handler and no reply. A frame
/// nested deeper than the cap is reported through the host stderr sink (at
/// most once per connection when `dispatch` is Some) and answers `None`; a
/// worker-unavailable parse is reported through the host stderr sink (at most
/// once per connection when `dispatch` is Some) and answers `None`.
pub(crate) fn dispatch_response_frame(
    host: &Host,
    server: &str,
    frame: &str,
    id: u64,
    dispatch: Option<&ResponseStreamDispatch>,
) -> Option<Value> {
    let event = parse_frame(frame).event?;
    if event.event != "message" {
        return None;
    }
    let message = match parse_json_frame_checked(&event.data) {
        Ok(message) => message,
        Err(ParseFailure::TooDeep) => {
            report_json_too_deep_for(
                host,
                server,
                dispatch.map(|dispatch| dispatch.wire.activity.as_ref()),
            );
            return None;
        }
        Err(ParseFailure::Unavailable) => {
            report_json_parser_unavailable_for(
                host,
                server,
                dispatch.map(|dispatch| dispatch.wire.activity.as_ref()),
            );
            return None;
        }
        Err(ParseFailure::Invalid) => return None,
    };
    // The reference's stream reader drops a frame that fails the
    // JSON-RPC union and keeps waiting (measured 2026-11-26: the
    // server stays `pending` on a numeric error `message`).
    if message_union_dump(&message).is_some() {
        return None;
    }
    let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    if let Some(method) = method {
        if message.get("id").is_some() {
            let request_id = message["id"].clone();
            // The reference's modern-era `_shouldDropInbound` drops a server
            // request silently: no handler runs, no reply is posted and no
            // call-settle abort is registered.
            if let Some(dispatch) = dispatch
                && !dispatch.wire.modern()
            {
                if method == "elicitation/create" {
                    let abort = dispatch.wire.activity.call_settle_abort();
                    spawn_response_stream_elicitation(
                        dispatch.wire.clone(),
                        params,
                        request_id,
                        abort,
                    );
                } else {
                    spawn_answer_server_request_later(
                        host,
                        dispatch.wire.clone(),
                        method,
                        params,
                        request_id,
                    );
                }
            }
            return None;
        }
        if let Some(dispatch) = dispatch {
            // A `tools/list_changed` riding a POST response stream is held
            // until the round's next request has been assembled: the
            // reference's notification handler runs on a microtask after the
            // response-frame continuation, so the round's own request keeps
            // the pre-refetch pool (measured on 2.1.280, deferral-on
            // 2026-12-27, on the red-tail-list-changed case).
            if method == "notifications/tools/list_changed" {
                if let Some(tools_changed) = dispatch.tools_changed.as_ref() {
                    tools_changed.notify_deferred(&dispatch.wire.server, dispatch.notice_owner);
                }
            } else {
                handle_server_notification(
                    &dispatch.wire.host,
                    &method,
                    &params,
                    &dispatch.wire.server,
                    &dispatch.wire.activity,
                    None,
                );
            }
        }
        return None;
    }
    if message.get("id").and_then(Value::as_u64) == Some(id) {
        return Some(message);
    }
    None
}

/// Reads a one-shot SSE response body until the response for `id`, dispatching
/// the server's own requests and notifications as the connection's reader
/// does. A body that ends without the response leaves the request pending
/// until the deadline (or the default request timeout) settles it. A frame
/// nested deeper than the cap is reported through the host stderr sink (at
/// most once per connection when `dispatch` is Some) and skipped, and a
/// worker-unavailable parse is reported through the host stderr sink the same
/// way and is skipped; the reader keeps waiting for the response.
pub(crate) async fn read_response_frames(
    host: &Host,
    server: &str,
    response: reqwest::Response,
    id: u64,
    dispatch: Option<&ResponseStreamDispatch>,
    deadline: Option<tokio::time::Instant>,
) -> Result<Value, String> {
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut scanner = SseFrameScanner::new();
    let mut at_stream_start = true;
    loop {
        while let Some((end, length)) = scanner.next_frame(&buffer) {
            let frame = String::from_utf8_lossy(&buffer[..end]).into_owned();
            buffer.drain(..end + length);
            if let Some(response) = dispatch_response_frame(host, server, &frame, id, dispatch) {
                // The reference starts its response-stream reader without
                // awaiting it: the caller resumes on the matching response
                // while the body is still read to its end. Frames already
                // buffered beside the response dispatch here, and the body's
                // already-ready chunks are drained before the tail reader
                // takes over, while the enclosing tool call's watchdog is
                // still active: the reference reads a delivery batch whole
                // while the call is running, so a same-batch elicitation sees
                // an active call and cancels, while a genuinely later one
                // sees an empty set and waits for its answer.
                if let Some(dispatch) = dispatch {
                    let mut ended = false;
                    loop {
                        while let Some((end, length)) = scanner.next_frame(&buffer) {
                            let frame = String::from_utf8_lossy(&buffer[..end]).into_owned();
                            buffer.drain(..end + length);
                            // A second response for the same id is ignored:
                            // the first settled the request.
                            let _ =
                                dispatch_response_frame(host, server, &frame, id, Some(dispatch));
                        }
                        match stream.next().now_or_never() {
                            Some(Some(Ok(chunk))) => {
                                buffer.extend_from_slice(chunk.as_ref());
                                if strip_stream_bom(&mut buffer, &mut at_stream_start) {
                                    scanner.reset();
                                }
                                if buffer.len() > MAX_SSE_BUFFER {
                                    ended = true;
                                    break;
                                }
                            }
                            Some(Some(Err(_)) | None) => {
                                ended = true;
                                break;
                            }
                            None => break,
                        }
                    }
                    if !ended {
                        spawn_response_tail_reader(
                            host.clone(),
                            stream,
                            buffer,
                            scanner,
                            at_stream_start,
                            ResponseStreamDispatch {
                                wire: dispatch.wire.clone(),
                                tools_changed: dispatch.tools_changed.clone(),
                                notice_owner: dispatch.notice_owner,
                            },
                            id,
                            &dispatch.wire.activity,
                        );
                    }
                }
                return Ok(response);
            }
        }
        let chunk = until(deadline, stream.next()).await?;
        match chunk {
            Some(Ok(chunk)) => {
                buffer.extend_from_slice(&chunk);
                if strip_stream_bom(&mut buffer, &mut at_stream_start) {
                    scanner.reset();
                }
                if buffer.len() > MAX_SSE_BUFFER {
                    return Err("MCP response exceeded the frame buffer".to_owned());
                }
            }
            Some(Err(error)) => return Err(error.to_string()),
            None => {
                // The reference's stream reader drops frames that fail JSON or
                // the JSON-RPC union and, when the body ends without the
                // response, leaves the request pending for the caller's
                // timeout. A None deadline is the connect's whole-connect
                // race, which produces the connection-timeout sentence; the
                // reference SDK's default 60 s request timeout keeps a
                // None-deadline caller outside the connect (the tools/list
                // walk) from waiting forever.
                let deadline = deadline
                    .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(60));
                tokio::time::sleep_until(deadline).await;
                return Err(MCP_TIMEOUT_SENTENCE.to_owned());
            }
        }
    }
}

/// Reads the rest of a POST response stream after the matching response has
/// settled the request, dispatching the server's later frames through the
/// connection's active-call watchdog state at dispatch time: an elicitation
/// in the same delivery batch as the response still rides the active call and
/// cancels; one arriving after the call completed waits for its answer, as
/// the reference's handler-start watch check does. The reader ends at body EOF
/// or a read error as the reference's reader does, is bounded by
/// `MAX_SSE_BUFFER`, and is aborted when the client is dropped.
pub(crate) fn spawn_response_tail_reader<S, C>(
    host: Host,
    mut stream: S,
    mut buffer: Vec<u8>,
    mut scanner: SseFrameScanner,
    mut at_stream_start: bool,
    dispatch: ResponseStreamDispatch,
    id: u64,
    activity: &std::sync::Arc<ConnectionActivity>,
) where
    S: Stream<Item = Result<C, reqwest::Error>> + Unpin + Send + 'static,
    C: AsRef<[u8]> + Send + 'static,
{
    if activity.is_closed() {
        return;
    }
    let handle = tokio::spawn(async move {
        loop {
            while let Some((end, length)) = scanner.next_frame(&buffer) {
                let frame = String::from_utf8_lossy(&buffer[..end]).into_owned();
                buffer.drain(..end + length);
                let _ = dispatch_response_frame(
                    &host,
                    &dispatch.wire.server,
                    &frame,
                    id,
                    Some(&dispatch),
                );
            }
            match stream.next().await {
                Some(Ok(chunk)) => {
                    buffer.extend_from_slice(chunk.as_ref());
                    if strip_stream_bom(&mut buffer, &mut at_stream_start) {
                        scanner.reset();
                    }
                    if buffer.len() > MAX_SSE_BUFFER {
                        break;
                    }
                }
                _ => break,
            }
        }
    });
    activity.track_task(handle);
}

/// The change-notification refetch filter flag this crate can act on: a reopen
/// whose filter asked for `toolsListChanged` notifies the connection's
/// `ToolsChanged` gate (`ys`'s tools entry). Prompts and resources refetch
/// have no path here (deferred).
pub(crate) const LISTEN_TOOLS_CHANGED_KEY: &str = "toolsListChanged";

/// The reference's `Nt`: the reopen ladder's delays in milliseconds, one rung
/// per failed or closed stream.
pub(crate) const LISTEN_REOPEN_DELAYS_MS: [u64; 3] = [1000, 2000, 4000];

/// The reference's `ds`: a stream held at least this long resets the reopen
/// delay index to rung 0 when it closes.
pub(crate) const LISTEN_REOPEN_HELD_RESET: Duration = Duration::from_secs(10);

/// The reference's `us`: a graceful close waits this long before re-listing.
pub(crate) const LISTEN_GRACEFUL_RELIST_DELAY: Duration = Duration::from_secs(5);

/// The watcher's reopen timings. Production runs the reference constants;
/// the watcher tests shrink the timings so every ladder branch runs in
/// milliseconds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ListenLadder {
    pub(crate) reopen_delays: [Duration; 3],
    pub(crate) held_reset: Duration,
    pub(crate) graceful_relist_delay: Duration,
}

impl ListenLadder {
    pub(crate) const REFERENCE: Self = Self {
        reopen_delays: [
            Duration::from_millis(LISTEN_REOPEN_DELAYS_MS[0]),
            Duration::from_millis(LISTEN_REOPEN_DELAYS_MS[1]),
            Duration::from_millis(LISTEN_REOPEN_DELAYS_MS[2]),
        ],
        held_reset: LISTEN_REOPEN_HELD_RESET,
        graceful_relist_delay: LISTEN_GRACEFUL_RELIST_DELAY,
    };
}

/// The reference's `ps`: the trailing window successful reopens are counted
/// against before the watcher parks re-listen.
pub(crate) const LISTEN_PARK_WINDOW: Duration = Duration::from_secs(3600);

/// The reference's `hs`: how often a parked watcher polls its park gate.
pub(crate) const LISTEN_PARK_POLL: Duration = Duration::from_millis(5000);

/// The reference's `ms`: the default number of successful reopens inside the
/// trailing window that parks re-listen.
pub(crate) const LISTEN_PARK_WINDOW_MAX: usize = 5;

/// The reference's `fs`: the default park delay in minutes (21600000 ms).
pub(crate) const LISTEN_PARK_DELAY_MINUTES: f64 = 360.0;

/// The reference's `x("tengu_mcp_listen_reopen_park", !0)`: whether the
/// trailing-window park is on (default true).
pub(crate) fn listen_reopen_park_enabled(host: &Host) -> bool {
    host.settings().feature_gate("tengu_mcp_listen_reopen_park", true)
}

/// The reference's `gs().safeParse(x("tengu_mcp_listen_reopen_park_tuning",
/// null))`: the park's `(windowMax, parkDelayMinutes)` tuning, defaulting to
/// `(5, 360.0)`. A non-object, an out-of-range or non-integer `windowMax`
/// (`1..=100`), or an out-of-range or non-number `parkDelayMinutes`
/// (`1.0..=1440.0`) fails the whole parse and takes the defaults; unknown
/// keys are stripped.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the range check holds the value an integral number from 1 to 100, so the cast is exact and non-negative"
)]
pub(crate) fn listen_reopen_park_tuning(_host: &Host, value: Option<&Value>) -> (usize, f64) {
    let defaults = (LISTEN_PARK_WINDOW_MAX, LISTEN_PARK_DELAY_MINUTES);
    let Some(object) = value.and_then(Value::as_object) else {
        return defaults;
    };
    let window_max = match object.get("windowMax") {
        None => LISTEN_PARK_WINDOW_MAX,
        Some(raw) => {
            let in_range = raw
                .as_f64()
                .filter(|number| number.is_finite())
                .filter(|number| number.fract() == 0.0)
                .filter(|number| (1.0..=100.0).contains(number));
            match in_range {
                Some(number) => number as usize,
                None => return defaults,
            }
        }
    };
    let delay_minutes = match object.get("parkDelayMinutes") {
        None => LISTEN_PARK_DELAY_MINUTES,
        Some(raw) => {
            let in_range = raw
                .as_f64()
                .filter(|number| number.is_finite())
                .filter(|number| (1.0..=1440.0).contains(number));
            match in_range {
                Some(number) => number,
                None => return defaults,
            }
        }
    };
    (window_max, delay_minutes)
}

/// The reference's `Math.round(ve*(0.8+Math.random()*0.4))`: the park delay
/// scaled by the jitter factor, rounded to whole milliseconds.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "base_ms is a park delay far below 2^53 and the jitter factor is positive, so the rounded product is a non-negative whole millisecond count"
)]
pub(crate) fn listen_park_delay_ms(base_ms: u64, factor: f64) -> u64 {
    (base_ms as f64 * factor).round() as u64
}

/// The reference's uniform jitter draw in `[0.8, 1.2)`.
pub(crate) fn listen_park_factor(_host: &Host) -> f64 {
    0.8 + (f64::from(uuid::Uuid::new_v4().as_bytes()[0]) / 256.0) * 0.4
}

/// What one JSON-RPC message on a `subscriptions/listen` stream means to its
/// owner. Matching is by the listen id: an acknowledged notification whose
/// `params._meta["io.modelcontextprotocol/subscriptionId"]` equals it opens
/// the subscription, a `notifications/cancelled` naming it closes it from the
/// server, and a response frame whose string id is the listen id closes it
/// (gracefully when it carries a result, remotely when it carries an error).
pub(crate) enum ListenMessage {
    Acknowledged,
    Cancelled,
    Closed { graceful: bool },
    Other,
}

/// Classifies one message on a `subscriptions/listen` stream. Every message
/// that is not the ack, cancellation or closing response keeps its dispatch:
/// a tools list change goes through the connection's `ToolsChanged` gate,
/// progress and elicitation completion keep their existing handling, and
/// server requests are answered off the read loop when the wire is legacy-era
/// and dropped silently when it negotiated the modern era.
pub(crate) fn listen_message(
    host: &Host,
    message: &Value,
    listen_id: &str,
    wire: &RemoteWire,
    tools_changed: Option<&ToolsChanged>,
) -> ListenMessage {
    if let Some(method) = message.get("method").and_then(Value::as_str)
        && message.get("id").is_none()
    {
        if method == "notifications/subscriptions/acknowledged"
            && message
                .get("params")
                .and_then(|params| params.get("_meta"))
                .and_then(|meta| meta.get(SUBSCRIPTION_ID_META))
                .and_then(Value::as_str)
                == Some(listen_id)
        {
            return ListenMessage::Acknowledged;
        }
        if method == "notifications/cancelled"
            && message
                .get("params")
                .and_then(|params| params.get("requestId"))
                .and_then(Value::as_str)
                == Some(listen_id)
        {
            return ListenMessage::Cancelled;
        }
        if method == "notifications/tools/list_changed" {
            if let Some(tools_changed) = tools_changed {
                tools_changed.notify(&wire.server);
            }
        } else if method == "notifications/progress" {
            wire.activity.progress(message.get("params").unwrap_or(&Value::Null));
        } else if method == "notifications/elicitation/complete" {
            elicitation_complete(host, &wire.server, message.get("params").unwrap_or(&Value::Null));
        }
        return ListenMessage::Other;
    }
    if let Some(method) = message.get("method").and_then(Value::as_str)
        && message.get("id").is_some()
    {
        spawn_answer_server_request_later(
            host,
            wire.clone(),
            method.to_owned(),
            message.get("params").cloned().unwrap_or(Value::Null),
            message["id"].clone(),
        );
        return ListenMessage::Other;
    }
    if message.get("id").and_then(Value::as_str) == Some(listen_id) {
        return ListenMessage::Closed { graceful: message.get("error").is_none() };
    }
    ListenMessage::Other
}

/// One response step the stream's owner waits for under a deadline.
pub(crate) enum ListenStep {
    Message(Value),
    TimedOut,
    Closed,
}

/// One open `subscriptions/listen` response stream. The stream carries the
/// acknowledged notification, change notifications, server requests and,
/// when the subscription ends, the server's closing response or cancellation;
/// frame parsing matches the other SSE stream readers (BOM stripping, the
/// shared frame scanner and buffer cap, the JSON-RPC union check).
pub(crate) struct ModernListenStream {
    /// The host seam, for the stream's server-request handlers.
    host: Host,
    stream: std::pin::Pin<
        Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>,
    >,
    buffer: Vec<u8>,
    scanner: SseFrameScanner,
    at_stream_start: bool,
    /// When the acknowledged notification arrived: a stream held at least
    /// `LISTEN_REOPEN_HELD_RESET` resets the reopen delay index when it
    /// closes.
    opened_at: tokio::time::Instant,
    listen_id: String,
    wire: RemoteWire,
    tools_changed: Option<ToolsChanged>,
}

impl ModernListenStream {
    fn new(
        host: Host,
        response: reqwest::Response,
        listen_id: &str,
        wire: RemoteWire,
        tools_changed: Option<ToolsChanged>,
    ) -> Self {
        Self {
            host,
            stream: Box::pin(response.bytes_stream()),
            buffer: Vec::new(),
            scanner: SseFrameScanner::new(),
            at_stream_start: true,
            opened_at: tokio::time::Instant::now(),
            listen_id: listen_id.to_owned(),
            wire,
            tools_changed,
        }
    }

    /// The next complete JSON-RPC message already sitting in the buffer, or
    /// `None` when no complete frame has arrived. Non-message events, frames
    /// that fail to parse and messages that fail the JSON-RPC union are
    /// dropped, matching the reference's stream reader.
    fn next_message(&mut self) -> Option<Value> {
        while let Some((end, length)) = self.scanner.next_frame(&self.buffer) {
            let frame = String::from_utf8_lossy(&self.buffer[..end]).into_owned();
            self.buffer.drain(..end + length);
            let Some(event) = parse_frame(&frame).event else {
                continue;
            };
            if event.event != "message" {
                continue;
            }
            let message = match parse_json_frame_checked(&event.data) {
                Ok(message) => message,
                Err(ParseFailure::TooDeep) => {
                    report_json_too_deep_for(
                        &self.host,
                        &self.wire.server,
                        Some(self.wire.activity.as_ref()),
                    );
                    continue;
                }
                Err(ParseFailure::Unavailable) => {
                    report_json_parser_unavailable_for(
                        &self.host,
                        &self.wire.server,
                        Some(self.wire.activity.as_ref()),
                    );
                    continue;
                }
                Err(ParseFailure::Invalid) => continue,
            };
            // The reference's stream reader drops a frame that fails the
            // JSON-RPC union and keeps waiting.
            if message_union_dump(&message).is_some() {
                continue;
            }
            return Some(message);
        }
        None
    }

    /// Appends one response chunk, stripping a stream-start BOM and failing
    /// when the buffered frame outgrows the shared SSE bound.
    fn append_chunk(&mut self, chunk: &[u8]) -> bool {
        self.buffer.extend_from_slice(chunk);
        if strip_stream_bom(&mut self.buffer, &mut self.at_stream_start) {
            self.scanner.reset();
        }
        self.buffer.len() <= MAX_SSE_BUFFER
    }

    /// The next message under an absolute `deadline`: buffered frames first,
    /// then the next network chunk. The deadline is independent of stream
    /// activity: once it has passed with no buffered frame, the wait times
    /// out. `Closed` is the stream's end, a read error or the frame-buffer
    /// cap.
    async fn next_step(&mut self, deadline: tokio::time::Instant) -> ListenStep {
        loop {
            if let Some(message) = self.next_message() {
                return ListenStep::Message(message);
            }
            if tokio::time::Instant::now() >= deadline {
                return ListenStep::TimedOut;
            }
            match tokio::time::timeout_at(deadline, self.stream.next()).await {
                Ok(Some(Ok(chunk))) => {
                    if !self.append_chunk(&chunk) {
                        return ListenStep::Closed;
                    }
                }
                Ok(Some(Err(_)) | None) => return ListenStep::Closed,
                Err(_) => return ListenStep::TimedOut,
            }
        }
    }

    /// Reads the open subscription until it closes. Buffered frames after
    /// the ack are processed first, then chunks arrive until the server
    /// cancels or answers the listen, or the stream ends, errors or overruns
    /// the frame buffer (a remote close). Change notifications and server
    /// requests keep dispatching the whole time.
    async fn read_until_close(&mut self) -> ListenClose {
        loop {
            if let Some(message) = self.next_message() {
                let outcome = listen_message(
                    &self.host,
                    &message,
                    &self.listen_id,
                    &self.wire,
                    self.tools_changed.as_ref(),
                );
                match outcome {
                    ListenMessage::Cancelled => return ListenClose::Remote,
                    ListenMessage::Closed { graceful } => {
                        return if graceful { ListenClose::Graceful } else { ListenClose::Remote };
                    }
                    ListenMessage::Acknowledged | ListenMessage::Other => {}
                }
                continue;
            }
            match self.stream.next().await {
                Some(Ok(chunk)) => {
                    if !self.append_chunk(&chunk) {
                        return ListenClose::Remote;
                    }
                }
                Some(Err(_)) | None => return ListenClose::Remote,
            }
        }
    }
}

/// How an open subscription's stream ended: the server closed it remotely
/// (stream end, read error, `notifications/cancelled` or an error response)
/// or gracefully (a response frame carrying a result).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListenClose {
    Remote,
    Graceful,
}

/// Why one listen attempt did not open a subscription: the attempt timed out
/// (which posts a best-effort `notifications/cancelled`) or the server
/// refused it (HTTP error, non-SSE answer, or the stream closed, cancelled or
/// answered before acknowledging; no cancel).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListenAttemptFailure {
    TimedOut,
    Refused,
}

/// The reference's listen cancel `v()`: after a listen attempt times out (the
/// connect-time `on()` POST or ack wait, or a reopen's `Nc()` POST or ack
/// wait) posts `notifications/cancelled` naming the listen id that timed out,
/// fired without awaiting so the caller still proceeds. The reference's
/// notification carries no timeout (`notification()` ->
/// `_notificationViaCodec` -> `transport.send(s, r)` has none; `Pr` is the
/// default for `request()`, `listen()`'s ack timer and the era-negotiation
/// probe's `defaultTimeoutMs`); this crate's 60 s bound on the detached POST is
/// its own so a hung cancel cannot pin a pooled connection.
pub(crate) fn spawn_listen_cancelled(wire: &RemoteWire, version: &str, listen_id: &str) {
    if wire.activity.is_closed() {
        return;
    }
    let body = json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": enveloped_params(version, json!({"requestId": listen_id})),
    });
    let wire = wire.clone();
    let activity = std::sync::Arc::clone(&wire.activity);
    let handle = tokio::spawn(async move {
        let deadline = Some(tokio::time::Instant::now() + Duration::from_secs(60));
        let _ = wire.post(body, deadline).await;
    });
    activity.track_task(handle);
}

/// Opens one `subscriptions/listen` attempt under `timeout` and waits for its
/// acknowledged notification. A timeout at any point (the POST itself or the
/// ack read) posts `notifications/cancelled` naming `listen_id` best-effort
/// and answers `TimedOut`; any refusal or pre-ack close answers `Refused`
/// without a cancel. On success the stream is returned with `opened_at` set
/// to the ack's instant.
pub(crate) async fn open_listen_attempt(
    host: &Host,
    wire: &RemoteWire,
    version: &str,
    listen_id: &str,
    filter: &Value,
    timeout: Duration,
    tools_changed: Option<ToolsChanged>,
) -> Result<ModernListenStream, ListenAttemptFailure> {
    let deadline = tokio::time::Instant::now() + timeout;
    let params = enveloped_params(version, json!({"notifications": filter}));
    let response = match wire.open_listen(listen_id, params, Some(deadline)).await {
        Ok(response) => response,
        Err(failure) => {
            if failure.kind == ListFailureKind::Timeout {
                spawn_listen_cancelled(wire, version, listen_id);
                return Err(ListenAttemptFailure::TimedOut);
            }
            return Err(ListenAttemptFailure::Refused);
        }
    };
    let mut stream =
        ModernListenStream::new(host.clone(), response, listen_id, wire.clone(), tools_changed);
    loop {
        match stream.next_step(deadline).await {
            ListenStep::Message(message) => {
                let outcome = listen_message(
                    host,
                    &message,
                    &stream.listen_id,
                    &stream.wire,
                    stream.tools_changed.as_ref(),
                );
                match outcome {
                    ListenMessage::Acknowledged => {
                        stream.opened_at = tokio::time::Instant::now();
                        return Ok(stream);
                    }
                    ListenMessage::Cancelled | ListenMessage::Closed { .. } => {
                        return Err(ListenAttemptFailure::Refused);
                    }
                    ListenMessage::Other => {}
                }
            }
            ListenStep::TimedOut => {
                drop(stream);
                spawn_listen_cancelled(wire, version, listen_id);
                return Err(ListenAttemptFailure::TimedOut);
            }
            ListenStep::Closed => return Err(ListenAttemptFailure::Refused),
        }
    }
}

/// The connect-time ack signal: settled `true` when the initial `listen:0`
/// attempt acknowledged, and `false` on drop for every other outcome (a
/// refused attempt, a timeout, or the watcher task being aborted), so the
/// connect waits only on the initial attempt rather than the whole listen
/// lifecycle.
pub(crate) struct InitialListenAck(pub(crate) Option<tokio::sync::oneshot::Sender<bool>>);

impl InitialListenAck {
    fn acked(mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(true);
        }
    }
}

impl Drop for InitialListenAck {
    fn drop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(false);
        }
    }
}

/// The reference's `Cs`: the connection's listen lifecycle. The first attempt
/// is the connect-time `subscriptions/listen` (`listen:0`, bounded by `on()`
/// and reported to the connect through `initial_ack`); its failure leaves the
/// connection without a subscription and the watcher opens from zero. Each
/// close then re-lists from the current delay index: every rung sleeps its
/// `[1000, 2000, 4000]` ms delay, a stream held at least 10 s resets the
/// index to 0, and a graceful close waits 5 s first and gives up when the
/// index is past the ladder. While streams are held under 10 s, three failed
/// rungs or the third reopen's close ends the ladder. After `windowMax`
/// (default 5) successful reopens inside the trailing hour, with the
/// `tengu_mcp_listen_reopen_park` gate on (default) and the delay index still
/// inside the ladder, the reference parks re-listen for `parkDelayMinutes`
/// (default 360, +/-20 %), polling the gate every 5 s and then relisting from
/// rung 0. Every attempt takes the
/// next `listen:N` id and is bounded by `reopen_timeout` (`Nc()`). A
/// successful reopen or open-from-zero refetches the lists the filter asked
/// for; this crate's only refetch path is tools, so a `toolsListChanged` filter
/// notifies the connection's `ToolsChanged` gate.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "delay_minutes is validated to the 1..=1440 range, so the rounded millisecond product is a non-negative whole count"
)]
pub(crate) async fn modern_listen_watcher(
    host: Host,
    wire: RemoteWire,
    version: String,
    filter: Value,
    tools_changed: Option<ToolsChanged>,
    initial_timeout: Duration,
    reopen_timeout: Duration,
    ladder: ListenLadder,
    mut initial_ack: Option<InitialListenAck>,
) {
    let mut next_listen_id: u64 = 0;
    let initial_id = format!("listen:{next_listen_id}");
    next_listen_id += 1;
    let initial = open_listen_attempt(
        &host,
        &wire,
        &version,
        &initial_id,
        &filter,
        initial_timeout,
        tools_changed.clone(),
    )
    .await;
    let mut current = if let Ok(stream) = initial {
        if let Some(signal) = initial_ack.take() {
            signal.acked();
        }
        Some(stream)
    } else {
        drop(initial_ack.take());
        None
    };
    let mut delay_index: usize = 0;
    let mut reopen_times: Vec<tokio::time::Instant> = Vec::new();
    loop {
        let start_index = match current.take() {
            Some(mut stream) => {
                let close = stream.read_until_close().await;
                let held = stream.opened_at.elapsed();
                drop(stream);
                let mut index = if held >= ladder.held_reset { 0 } else { delay_index };
                reopen_times.retain(|at| at.elapsed() < LISTEN_PARK_WINDOW);
                let tuning =
                    host.settings().cached_growth_book_value("tengu_mcp_listen_reopen_park_tuning");
                let (window_max, delay_minutes) = listen_reopen_park_tuning(&host, tuning.as_ref());
                if reopen_times.len() >= window_max
                    && index < ladder.reopen_delays.len()
                    && listen_reopen_park_enabled(&host)
                {
                    let base_ms = (delay_minutes * 60000.0).round() as u64;
                    let until = tokio::time::Instant::now()
                        + Duration::from_millis(listen_park_delay_ms(
                            base_ms,
                            listen_park_factor(&host),
                        ));
                    loop {
                        let remaining =
                            until.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        tokio::time::sleep(remaining.min(LISTEN_PARK_POLL)).await;
                        if !listen_reopen_park_enabled(&host) {
                            break;
                        }
                    }
                    index = 0;
                } else if close == ListenClose::Graceful {
                    if index >= ladder.reopen_delays.len() {
                        return;
                    }
                    tokio::time::sleep(ladder.graceful_relist_delay).await;
                }
                index
            }
            None => 0,
        };
        let mut opened = None;
        for (w, delay) in ladder.reopen_delays.iter().enumerate().skip(start_index) {
            tokio::time::sleep(*delay).await;
            let listen_id = format!("listen:{next_listen_id}");
            next_listen_id += 1;
            if let Ok(stream) = open_listen_attempt(
                &host,
                &wire,
                &version,
                &listen_id,
                &filter,
                reopen_timeout,
                tools_changed.clone(),
            )
            .await
            {
                opened = Some((stream, w));
                break;
            }
        }
        let Some((stream, w)) = opened else {
            return;
        };
        reopen_times.push(tokio::time::Instant::now());
        if filter.get(LISTEN_TOOLS_CHANGED_KEY).and_then(Value::as_bool) == Some(true)
            && let Some(tools_changed) = &tools_changed
        {
            tools_changed.notify(&wire.server);
        }
        delay_index = w + 1;
        current = Some(stream);
    }
}

/// One parsed SSE frame: the event its `data:` lines make (if any) and the
/// `retry:` value its lines carried (if any). A retry-only frame still
/// updates the transport's reconnect delay.
pub(crate) struct ParsedSseFrame {
    pub(crate) event: Option<SseEvent>,
    pub(crate) retry: Option<u64>,
}

/// One SSE frame's `event` and `data` lines, plus its `retry:` field.
pub(crate) fn parse_frame(frame: &str) -> ParsedSseFrame {
    let mut event = String::from("message");
    let mut data: Vec<&str> = Vec::new();
    let mut retry = None;
    for line in frame_lines(frame) {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(value) = line.strip_prefix("event:") {
            // The reference strips at most one leading space and treats an
            // empty value as no event type, which the transport reads as a
            // message.
            let value = value.strip_prefix(' ').unwrap_or(value);
            event = if value.is_empty() { String::from("message") } else { value.to_owned() };
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value));
        } else if let Some(value) = line.strip_prefix("retry:") {
            // The reference accepts only a non-empty all-digit value after at
            // most one leading space and ignores anything else.
            let value = value.strip_prefix(' ').unwrap_or(value);
            if !value.is_empty()
                && value.bytes().all(|byte| byte.is_ascii_digit())
                && let Ok(millis) = value.parse::<u64>()
            {
                retry = Some(millis);
            }
        }
    }
    let event =
        if data.is_empty() { None } else { Some(SseEvent { event, data: data.join("\n") }) };
    ParsedSseFrame { event, retry }
}
