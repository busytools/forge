//! The per-server MCP client surface: pending tool calls and their cancel
//! handles, the modern-era `input_required` driver, and the `Client` enum over
//! the stdio, remote and ws transports.

use std::time::Duration;

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};
use tokio::process::ChildStdin;

use crate::call::{
    CallActivity, ConnectionActivity, StagedStop, StagedStopSignal, WatchGuard,
    abort_cancel_reason, cancelled_message, send_cancelled_notification, staged_stop_error,
    tool_call_timeout_ms,
};
use crate::config::{MCP_TIMEOUT_SENTENCE, connect_budget, millis_duration};
use crate::control::STAGED_TIMEOUT_CANCEL_REASON;
use crate::elicitation::{ElicitationOpenGuard, elicitation_reply, roots_list};
use crate::host::{AbortHandle, Host};
use crate::list::{ListSource, RequestFailure, list_modern_tools_checked, list_walk_checked};
use crate::support::{DeepJson, clone_deep, json_text, value_depth};
use crate::tools::ToolsChangedGate;
use crate::transport::remote::{RemoteClient, RemoteWire, TOOL_LIST_RETRY_DELAYS_MS};
use crate::transport::schema::{
    CompiledOutputSchema, HEADER_MISMATCH_ERROR_CODE, enveloped_params, validate_modern_tool_output,
};
use crate::transport::stdio::{
    ResponseRouter, StdioClient, StdioTeardown, ToolCallError, call_params, called_result,
    called_tool_result, request_round_within_deadline, write_stdin_line,
};
use crate::transport::{ConnectionStatus, Transport, WsClient};

/// A detached tool call's future: it owns its transport snapshot and router,
/// so it can outlive the client lock guard.
pub(crate) type DetachedCall =
    std::pin::Pin<Box<dyn std::future::Future<Output = ToolCallOutcome> + Send + 'static>>;

/// One started `tools/call`. A connection with an id-keyed response router
/// writes the request under the per-server client lock and returns a handle
/// whose `finish` awaits the answer outside it, so concurrent same-server
/// calls multiplex by JSON-RPC id; a transport with no reader task keeps its
/// whole round trip under the lock and returns a ready outcome.
pub(crate) enum PendingToolCall {
    Response {
        router: std::sync::Arc<ResponseRouter>,
        id: u64,
        deadline: Option<tokio::time::Instant>,
        watch: Option<WatchGuard>,
    },
    Detached(DetachedCall),
    Ready(ToolCallOutcome),
}

/// A settled tool call: the result and whether the transport reported a
/// session expiry (the tool-call layer re-initializes and retries once).
pub(crate) struct ToolCallOutcome {
    pub(crate) result: Result<Value, ToolCallError>,
    pub(crate) session_expired: bool,
}

impl ToolCallOutcome {
    pub(crate) fn ready(result: Result<Value, ToolCallError>) -> Self {
        Self { result, session_expired: false }
    }
}

impl PendingToolCall {
    pub(crate) async fn finish(self) -> ToolCallOutcome {
        match self {
            Self::Response { router, id, deadline, watch: _watch } => {
                let response = router.wait(&id.to_string(), deadline).await;
                let result = response
                    .map_err(ToolCallError::message)
                    .and_then(|message| called_tool_result(&message));
                ToolCallOutcome::ready(result)
            }
            Self::Detached(call) => call.await,
            Self::Ready(outcome) => outcome,
        }
    }
}

/// The reference's `notifications/cancelled` notification carrying `params`.
pub(crate) fn cancelled_notification(params: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": params,
    })
}

/// The `params` a cancellation `notifications/cancelled` carries for the
/// request id its `tools/call` allocated and the reference's reason string.
pub(crate) fn cancelled_params(request_id: u64, reason: &str) -> Value {
    json!({
        "requestId": request_id,
        "reason": reason,
    })
}

/// The newline-terminated JSON line a stdio cancellation writes: `params`
/// carries the modern-era envelope when the connection adopted it.
pub(crate) fn stdio_cancelled_line(request_id: u64, reason: &str, version: Option<&str>) -> String {
    let params = cancelled_params(request_id, reason);
    let params = match version {
        Some(version) => enveloped_params(version, params),
        None => params,
    };
    json_text(&cancelled_notification(&params))
}

/// The future a cancellation send returns; boxed so the handle's concrete
/// transport types stay behind the trait object and do not grow the host's
/// future type chain.
pub(crate) type CancelSend =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>;

/// The boxed per-connection send a [`CancelHandle`] carries; `None` marks a
/// handle that posts nothing.
type CancelSendFn =
    Box<dyn FnOnce(u64, &'static str, tokio::time::Instant) -> CancelSend + Send + 'static>;

/// The transport-side sender for a call's `notifications/cancelled`: the
/// connection's own write path, captured when the transport allocates the
/// request id. Every handle owns everything the send needs, so the cancel
/// branch never waits behind another call's round trip on the shared
/// per-server client lock; its concrete captures stay behind the boxed
/// closure so the host's future type chain stays shallow.
pub(crate) struct CancelHandle {
    send: Option<CancelSendFn>,
}

impl CancelHandle {
    pub(crate) fn new<F, Fut>(send: F) -> Self
    where
        F: FnOnce(u64, &'static str, tokio::time::Instant) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
    {
        Self {
            send: Some(Box::new(move |request_id, reason, deadline| {
                Box::pin(send(request_id, reason, deadline))
            })),
        }
    }

    /// A handle for a connection whose cancel and timeout paths post
    /// nothing: the modern Streamable HTTP POST is aborted by dropping the
    /// call future, so no `notifications/cancelled` is sent.
    pub(crate) fn noop() -> Self {
        Self { send: None }
    }

    /// Whether this handle has nothing to send, so a cancel skips the
    /// detached send task.
    pub(crate) fn is_noop(&self) -> bool {
        self.send.is_none()
    }

    /// Posts the reference's `notifications/cancelled` for `request_id` on
    /// the transport this handle was registered for; the modern-era
    /// transports carry the outbound envelope on its params as
    /// `_envelopeOutbound` does. The ws write is queued whole on `deadline`
    /// (which bounds only the wait for the writer, never the write itself).
    /// The stdio write rides the same deadline-bounded, teardown-aware line
    /// path as other stdio frames: a stalled cancellation write times out and
    /// tears its connection down instead of holding the stdin guard, and a
    /// dropped cancel future only tears down a started, uncompleted write.
    pub(crate) async fn send(
        self,
        request_id: u64,
        reason: &'static str,
        deadline: tokio::time::Instant,
    ) -> Result<(), String> {
        match self.send {
            Some(send) => send(request_id, reason, deadline).await,
            None => Ok(()),
        }
    }
}

/// The stdio cancellation handle for one connection: its stdin pipe, the
/// negotiated modern protocol version, whose envelope rides the
/// notification's `params`; `None` on the legacy handshake, and the
/// connection's teardown handle so the cancellation line writes through the
/// deadline-bounded, teardown-aware line path as other stdio frames.
pub(crate) fn stdio_cancel_handle(
    stdin: std::sync::Arc<tokio::sync::Mutex<ChildStdin>>,
    version: Option<String>,
    activity: std::sync::Arc<ConnectionActivity>,
    teardown: Option<StdioTeardown>,
) -> CancelHandle {
    CancelHandle::new(move |request_id, reason, deadline| async move {
        if activity.is_closed() {
            return Err("Connection closed".to_owned());
        }
        let line = stdio_cancelled_line(request_id, reason, version.as_deref());
        write_stdin_line(&stdin, &line, Some(deadline), &activity, teardown.as_ref()).await
    })
}

/// The remote connection's cancellation handle, posting on the wire snapshot
/// captured when the call's request id was allocated, bounded by the caller's
/// cancellation deadline. The reference creates a per-request AbortController
/// only in the modern era over a transport with a per-request stream
/// (Streamable HTTP): its cancel and timeout paths abort that POST and post
/// no `notifications/cancelled`, which the dropped call future already does
/// here by closing the POST, so the handle posts nothing. Every other remote
/// connection posts the notification through the transport, as the
/// reference's abort path does when it has no controller.
pub(crate) fn remote_cancel_handle(wire: RemoteWire) -> CancelHandle {
    if wire.modern() && wire.streamable {
        return CancelHandle::noop();
    }
    CancelHandle::new(move |request_id, reason, deadline| async move {
        let params = wire.envelope_params(cancelled_params(request_id, reason));
        wire.post(cancelled_notification(&params), Some(deadline))
            .await
            .map(|_| ())
            .map_err(RequestFailure::message)
    })
}

/// The ws connection's cancellation handle: its writer, shared with the
/// connection's own sends, and the generation's write-task list so a rebuild
/// or abandonment aborts a stalled cancellation frame with the socket. The
/// generation liveness flag and the connection activity are checked before
/// the writer is acquired and again inside the spawned task, so a handle
/// captured for an abandoned generation writes nothing.
pub(crate) fn ws_cancel_handle(
    writer: std::sync::Arc<tokio::sync::Mutex<crate::websocket::Writer>>,
    activity: std::sync::Arc<ConnectionActivity>,
    write_tasks: std::sync::Arc<std::sync::Mutex<Vec<tokio::task::AbortHandle>>>,
    generation_live: std::sync::Arc<AtomicBool>,
) -> CancelHandle {
    CancelHandle::new(move |request_id, reason, deadline| async move {
        if !generation_live.load(Ordering::SeqCst) || activity.is_closed() {
            return Err("Connection closed".to_owned());
        }
        let message = cancelled_notification(&cancelled_params(request_id, reason));
        let payload = serde_json::to_vec(&message).map_err(|error| error.to_string())?;
        let open_activity = std::sync::Arc::clone(&activity);
        let open_generation = std::sync::Arc::clone(&generation_live);
        send_whole_frame(
            writer,
            deadline,
            move || open_generation.load(Ordering::SeqCst) && !open_activity.is_closed(),
            move |writer| async move {
                let mut writer = writer;
                writer.send(0x1, &payload).await
            },
            move |abort| {
                activity.track_abort_handle(abort.clone());
                if let Ok(mut tasks) = write_tasks.lock() {
                    tasks.retain(|task| !task.is_finished());
                    tasks.push(abort);
                }
            },
        )
        .await
    })
}

/// Queues one timeout cancellation frame as a whole frame owned by a writer
/// task: `deadline` bounds only the wait for the writer's lock (the queued
/// send), and once the lock is held it moves into the task so the frame is
/// always written whole. A stalled socket or pipe therefore cannot leave a
/// partial frame for a later write to concatenate onto, and later writes wait
/// on the same lock until this frame finishes. `open` is checked before the
/// writer is acquired and again at task entry before writing, so a connection
/// that closed while the frame queued never writes it. Every spawned task is
/// reported to `track`, which registers its abort handle on the connection's
/// activity (and any generation-scoped write list), so closing the connection
/// aborts a write that stays blocked.
pub(crate) async fn send_whole_frame<W, F, Fut, T, O>(
    writer: std::sync::Arc<tokio::sync::Mutex<W>>,
    deadline: tokio::time::Instant,
    open: O,
    write: F,
    track: T,
) -> Result<(), String>
where
    W: Send + 'static,
    F: FnOnce(tokio::sync::OwnedMutexGuard<W>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
    T: FnOnce(tokio::task::AbortHandle),
    O: Fn() -> bool + Send + 'static,
{
    if !open() {
        return Err("Connection closed".to_owned());
    }
    let guard = tokio::time::timeout_at(deadline, writer.lock_owned())
        .await
        .map_err(|_| "the cancellation writer stayed busy".to_owned())?;
    if !open() {
        return Err("Connection closed".to_owned());
    }
    let task = tokio::spawn(async move {
        if !open() {
            return;
        }
        let _ = write(guard).await;
    });
    track(task.abort_handle());
    Ok(())
}

/// The reference's `inputRequired` driver cap (10 in 2.1.280): a
/// request still answering `input_required` after 10 re-sends fails.
pub(crate) const INPUT_REQUIRED_MAX_ROUNDS: usize = 10;

/// The reference's pause before re-sending a `requestState`-only
/// `input_required` result (250 ms in 2.1.280).
pub(crate) const INPUT_REQUIRED_STATE_DELAY: Duration = Duration::from_millis(250);

/// One modern-era `input_required` result's continuation onto the re-sent
/// request: the fulfilled input responses by record key (present only when
/// the result named input requests) and the `requestState` echoed when the
/// result carried a string one.
#[derive(Clone, Debug, Default)]
pub(crate) struct InputRequiredReplay {
    input_responses: Option<Value>,
    request_state: Option<String>,
}

/// Applies one continuation's `inputResponses`/`requestState` onto a request's
/// params object, matching the reference's object spread.
pub(crate) fn apply_input_required_params(
    params: &mut Map<String, Value>,
    replay: Option<&InputRequiredReplay>,
) {
    let Some(replay) = replay else {
        return;
    };
    if let Some(responses) = &replay.input_responses {
        params.insert("inputResponses".to_owned(), responses.clone());
    }
    if let Some(state) = &replay.request_state {
        params.insert("requestState".to_owned(), json!(state));
    }
}

/// The `tools/call` parameters with one modern-era `input_required`
/// continuation applied.
pub(crate) fn call_params_with_replay(
    tool: &str,
    arguments: &Value,
    tool_use_id: Option<&str>,
    id: u64,
    replay: Option<&InputRequiredReplay>,
) -> Value {
    let mut params = call_params(tool, arguments, tool_use_id, id);
    if let Some(object) = params.as_object_mut() {
        apply_input_required_params(object, replay);
    }
    params
}

/// A boxed `Send` future used at driver boundaries so the engine's composed
/// state machines stay within its `Send` recursion limit.
pub(crate) type BoxedFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// One modern-era result after the reference's `decodeResult`: a
/// `resultType: "input_required"` body splits into its input requests and
/// `requestState`, every other result passes through to complete validation.
pub(crate) enum DecodedModernResult {
    Complete(Value),
    InputRequired { input_requests: Map<String, Value>, request_state: Option<String> },
    Invalid(String),
}

/// The reference's modern `decodeResult` on the `input_required` branch for
/// any request method: `inputRequests` that is not an object counts as
/// empty, `requestState` counts only as a string, and a result carrying
/// neither is the reference SDK's bare `InvalidResult` sentence (measured
/// 2026-12-27).
pub(crate) fn decode_modern_input_required_result(
    method: &str,
    result: Value,
) -> DecodedModernResult {
    match result {
        Value::Object(mut object)
            if object.get("resultType").and_then(Value::as_str) == Some("input_required") =>
        {
            let input_requests = match object.remove("inputRequests") {
                Some(Value::Object(requests)) => requests,
                _ => Map::new(),
            };
            let request_state = match object.remove("requestState") {
                Some(Value::String(state)) => Some(state),
                _ => None,
            };
            if input_requests.is_empty() && request_state.is_none() {
                return DecodedModernResult::Invalid(format!(
                    "Invalid result for {method}: input_required carries neither inputRequests nor requestState (every input_required result must include at least one of the two)"
                ));
            }
            DecodedModernResult::InputRequired { input_requests, request_state }
        }
        other => DecodedModernResult::Complete(other),
    }
}

/// One failure from the modern-era `input_required` driver, keeping the
/// reference SDK error class so each request lane renders it its own way:
/// `InvalidResult` (wrapped by the tools/call lane's malformed-result
/// sentence, bare elsewhere), the MCP `ProtocolError` class (prefixed only
/// by prompts/get), another reference SDK error (`CapabilityNotSupported`,
/// `InputRequiredRoundsExceeded`), a request round's transport failure or its
/// per-round request timeout.
#[derive(Clone, Debug)]
pub(crate) enum InputRequiredError {
    Request(String),
    Timeout,
    InvalidResult(String),
    Protocol(String),
    /// The reference SDK's own error class, carried as its message.
    Sdk(String),
}

impl InputRequiredError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Request(message)
            | Self::InvalidResult(message)
            | Self::Protocol(message)
            | Self::Sdk(message) => message,
            Self::Timeout => "Request timed out".to_owned(),
        }
    }
}

/// The `McpResponseSchemaError` sentence the tools/call lane wraps a reference
/// SDK `InvalidResult` error in.
pub(crate) fn malformed_tool_result_sentence(server: &str, message: &str) -> String {
    format!(
        "MCP server \"{server}\" returned a malformed result that failed schema validation: {message}"
    )
}

/// The reference's bare `InvalidResult` sentence for an invalid embedded
/// input request entry.
pub(crate) fn invalid_input_request(key: &str, detail: &str) -> String {
    format!("Invalid input request '{key}': {detail}")
}

/// The retry bound sentence the driver's maxRounds failure carries.
pub(crate) fn input_required_max_rounds_sentence(method: &str) -> String {
    format!(
        "Multi-round-trip request '{method}' still required input after {INPUT_REQUIRED_MAX_ROUNDS} rounds (inputRequired.maxRounds)"
    )
}

/// Fulfils one `input_required` result's embedded input requests through
/// the same handlers a server-initiated request uses, returning the
/// continuation the re-sent request carries. Every entry starts together
/// like the reference's `Promise.all`, so a failing entry cancels its
/// siblings; a result with no input requests waits the reference's 250 ms
/// before re-sending.
pub(crate) async fn fulfil_input_required(
    host: &Host,
    server: &str,
    input_requests: &Map<String, Value>,
    request_state: Option<String>,
    activity: &std::sync::Arc<CallActivity>,
) -> Result<InputRequiredReplay, InputRequiredError> {
    let input_responses = if input_requests.is_empty() {
        tokio::time::sleep(INPUT_REQUIRED_STATE_DELAY).await;
        None
    } else {
        let requests = input_requests.iter().map(|(key, request)| {
            let key = key.clone();
            async move {
                let response = fulfil_input_request(host, server, &key, request, activity).await?;
                Ok::<(String, Value), InputRequiredError>((key, response))
            }
        });
        let responses = futures_util::future::try_join_all(requests).await?;
        Some(Value::Object(responses.into_iter().collect()))
    };
    Ok(InputRequiredReplay { input_responses, request_state })
}

/// Fulfils one embedded input request entry: an `elicitation/create` runs
/// the host elicitation handler (with no [`crate::elicitation::install_elicitation_context`]
/// installed it answers `cancel`), a `roots/list` answers the client's
/// roots, `sampling/createMessage` has no registered handler on this client,
/// and any other method is not an embedded request the 2026-07-28 revision
/// defines.
pub(crate) async fn fulfil_input_request(
    host: &Host,
    server: &str,
    key: &str,
    request: &Value,
    activity: &std::sync::Arc<CallActivity>,
) -> Result<Value, InputRequiredError> {
    let Some(object) = request.as_object() else {
        return Err(InputRequiredError::InvalidResult(invalid_input_request(
            key,
            "each inputRequests entry must be an embedded request object with a method",
        )));
    };
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Err(InputRequiredError::InvalidResult(invalid_input_request(
            key,
            "each inputRequests entry must be an embedded request object with a method",
        )));
    };
    match method {
        "elicitation/create" => {
            let params = object
                .get("params")
                .filter(|params| params.is_object())
                .cloned()
                .unwrap_or(Value::Null);
            fulfil_elicitation_request(host, server, &params, activity).await
        }
        "roots/list" => Ok(roots_list(host)),
        "sampling/createMessage" => Err(InputRequiredError::Sdk(format!(
            "Cannot fulfil input request '{key}': no handler is registered for 'sampling/createMessage' on this client. Declare the corresponding capability and register a handler, or handle input_required results manually."
        ))),
        other => Err(InputRequiredError::InvalidResult(invalid_input_request(
            key,
            &format!(
                "'{other}' is not an embedded request the 2026-07-28 revision defines (expected elicitation/create, sampling/createMessage, or roots/list)"
            ),
        ))),
    }
}

/// Runs one embedded `elicitation/create` through the host elicitation
/// handler, keeping the connection's open-elicitation marker set while the
/// dialog is open; with no [`crate::elicitation::install_elicitation_context`] installed the
/// handler answers `cancel`.
pub(crate) async fn fulfil_elicitation_request(
    host: &Host,
    server: &str,
    params: &Value,
    activity: &std::sync::Arc<CallActivity>,
) -> Result<Value, InputRequiredError> {
    activity.connection.begin_elicitation();
    let _open = ElicitationOpenGuard(activity.connection.as_ref());
    // Erase the elicitation handler's future type so the driver's composed
    // state machine stays within the engine's `Send` recursion limit.
    let reply: BoxedFuture<'_, Result<Value, (i64, &'static str)>> =
        Box::pin(elicitation_reply(host, server, params, None));
    match reply.await {
        Ok(reply) => Ok(reply),
        Err((_, message)) => Err(InputRequiredError::Protocol(message.to_owned())),
    }
}

/// Runs one request under the reference's modern-era `inputRequired` driver
/// (`autoFulfill` default true, `maxRounds` default 10): each
/// `input_required` result is fulfilled through the server-request handlers
/// and the request re-sent with its continuation until a complete result
/// arrives, or 10 re-sends were spent. The tools/call lanes render driver
/// errors as tool-call errors, wrapping `InvalidResult` in the malformed
/// result sentence.
pub(crate) async fn run_input_required_loop<F, Fut>(
    host: &Host,
    server: &str,
    method: &str,
    client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
    activity: &std::sync::Arc<CallActivity>,
    mut round: F,
) -> Result<Value, ToolCallError>
where
    F: FnMut(Option<InputRequiredReplay>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, ToolCallError>> + Send,
{
    let mut replay: Option<InputRequiredReplay> = None;
    let mut fulfilled_rounds = 0usize;
    loop {
        let result = match round(replay).await {
            Ok(result) => result,
            Err(error) => {
                // A round answered with a JSON-RPC error (every error response
                // carries a code) has settled: clear its id and cancel handle
                // so a stop landing before a retry posts no cancellation for
                // it. A transport timeout or abort carries no code and stays
                // live so the stop result can post `notifications/cancelled`.
                if error.code.is_some() {
                    activity.clear_call();
                }
                return Err(error);
            }
        };
        activity.clear_call();
        let lock_deadline = tool_lock_deadline(host, activity.deadline());
        let Ok(guard) = tokio::time::timeout_at(lock_deadline, client.lock()).await else {
            return Err(ToolCallError::message(MCP_TIMEOUT_SENTENCE.to_owned()));
        };
        if !guard.modern_protocol() {
            return Ok(result);
        }
        drop(guard);
        match decode_modern_input_required_result(method, result) {
            DecodedModernResult::Complete(result) => return Ok(result),
            DecodedModernResult::Invalid(message) => {
                return Err(ToolCallError::message(malformed_tool_result_sentence(
                    server, &message,
                )));
            }
            DecodedModernResult::InputRequired { input_requests, request_state } => {
                fulfilled_rounds += 1;
                if fulfilled_rounds > INPUT_REQUIRED_MAX_ROUNDS {
                    return Err(ToolCallError::message(input_required_max_rounds_sentence(method)));
                }
                // The reference's per-round `onprogress` resets the idle
                // watchdog baseline before the round's handlers run.
                activity.touch();
                replay = Some(
                    fulfil_input_required(host, server, &input_requests, request_state, activity)
                        .await
                        .map_err(|error| match error {
                            InputRequiredError::InvalidResult(message) => ToolCallError::message(
                                malformed_tool_result_sentence(server, &message),
                            ),
                            other => ToolCallError::message(other.into_message()),
                        })?,
                );
            }
        }
    }
}

/// The original request params with one `input_required` continuation
/// applied; a request without params gets a params object carrying only the
/// continuation.
pub(crate) fn params_with_replay(
    params: Option<&Value>,
    replay: Option<&InputRequiredReplay>,
) -> Option<Value> {
    let Some(replay) = replay else {
        return params.cloned();
    };
    let mut object = params.and_then(Value::as_object).cloned().unwrap_or_default();
    apply_input_required_params(&mut object, Some(replay));
    Some(Value::Object(object))
}

/// Acquires one server's client lock under `deadline`, answering
/// `InputRequiredError::Timeout` when another holder blocks past it.
pub(crate) async fn lock_client_until(
    client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
    deadline: tokio::time::Instant,
) -> Result<tokio::sync::MutexGuard<'_, Client>, InputRequiredError> {
    tokio::time::timeout_at(deadline, client.lock()).await.map_err(|_| InputRequiredError::Timeout)
}

/// The deadline bounding a tool-call path's lock wait: the caller's deadline
/// when it has one, else the tool timeout.
fn tool_lock_deadline(host: &Host, deadline: Option<tokio::time::Instant>) -> tokio::time::Instant {
    deadline.unwrap_or_else(|| {
        tokio::time::Instant::now() + millis_duration(tool_call_timeout_ms(host, None))
    })
}

/// Runs one modern-era JSON-RPC request under the reference's
/// `input_required` driver: the request message is sent, an `input_required`
/// result is fulfilled and the request re-sent with its continuation until a
/// complete response message arrives. `round_timeout` bounds each request
/// round alone, as the reference's per-request timeout does; handler
/// waits and the 250 ms state pause are outside it. Every caller supplies a
/// finite timeout, so the per-server client lock - including its acquisition
/// wait - is held for at most one bounded round; an expired round drops the
/// lock guard with its future. A JSON-RPC error message and a non-modern
/// connection pass through unchanged.
pub(crate) async fn request_full_with_input_required(
    host: &Host,
    client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
    server: &str,
    method: &str,
    params: Option<Value>,
    round_timeout: std::time::Duration,
) -> Result<Value, InputRequiredError> {
    let activity = {
        let deadline = tokio::time::Instant::now() + round_timeout;
        let guard = lock_client_until(client, deadline).await?;
        CallActivity::new(guard.connection_activity())
    };
    let mut replay: Option<InputRequiredReplay> = None;
    let mut fulfilled_rounds = 0usize;
    loop {
        let round_params = params_with_replay(params.as_ref(), replay.as_ref());
        let response = {
            let deadline = tokio::time::Instant::now() + round_timeout;
            let mut guard = lock_client_until(client, deadline).await?;
            let request = guard.request_full(method, round_params, Some(deadline));
            request_round_within_deadline(deadline, request).await?
        };
        let modern = {
            let deadline = tokio::time::Instant::now() + round_timeout;
            let guard = lock_client_until(client, deadline).await?;
            guard.modern_protocol()
        };
        if !modern {
            return Ok(response);
        }
        let result_is_input_required = response
            .get("result")
            .and_then(|result| result.get("resultType"))
            .and_then(Value::as_str)
            == Some("input_required");
        if !result_is_input_required {
            return Ok(response);
        }
        match decode_modern_input_required_result(
            method,
            response.get("result").cloned().unwrap_or(Value::Null),
        ) {
            DecodedModernResult::Complete(_) => return Ok(response),
            DecodedModernResult::Invalid(message) => {
                return Err(InputRequiredError::InvalidResult(message));
            }
            DecodedModernResult::InputRequired { input_requests, request_state } => {
                fulfilled_rounds += 1;
                if fulfilled_rounds > INPUT_REQUIRED_MAX_ROUNDS {
                    return Err(InputRequiredError::Sdk(input_required_max_rounds_sentence(
                        method,
                    )));
                }
                replay = Some(
                    fulfil_input_required(host, server, &input_requests, request_state, &activity)
                        .await?,
                );
            }
        }
    }
}

/// Runs one tools/call lane through the modern-era output-schema wrapper:
/// compiles the tool's outputSchema before the call, runs `drive` (the
/// input_required rounds), retries the whole call once after a `-32020`
/// HeaderMismatch refreshes `tools/list`, and validates the final complete
/// result's structuredContent.
pub(crate) async fn run_modern_tool_call<F, Fut>(
    host: &Host,
    client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
    tool: &str,
    deadline: Option<tokio::time::Instant>,
    mut drive: F,
) -> Result<Value, ToolCallError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Value, ToolCallError>> + Send,
{
    let lock_deadline = tool_lock_deadline(host, deadline);
    let mut modern = {
        let Ok(guard) = tokio::time::timeout_at(lock_deadline, client.lock()).await else {
            return Err(ToolCallError::message(MCP_TIMEOUT_SENTENCE.to_owned()));
        };
        guard.modern_tool_output_pre(tool).map_err(ToolCallError::message)?
    };
    let mut result = drive().await;
    if modern.is_some()
        && result.as_ref().err().and_then(|error| error.code) == Some(HEADER_MISMATCH_ERROR_CODE)
    {
        // The refresh runs under one connect-budget deadline covering both
        // the client lock wait and the `tools/list` refetch, so a server that
        // ignores the refetch cannot hold the per-server client lock.
        let refresh_deadline = tokio::time::Instant::now() + connect_budget(host).duration;
        let refreshed = match tokio::time::timeout_at(refresh_deadline, async {
            let mut guard = client.lock().await;
            guard.modern_tool_output_refresh(tool, Some(refresh_deadline)).await
        })
        .await
        {
            Ok(result) => result.map_err(ToolCallError::message)?,
            Err(_) => return Err(ToolCallError::message(MCP_TIMEOUT_SENTENCE.to_owned())),
        };
        if refreshed.is_some() {
            modern = refreshed;
        }
        result = drive().await;
    }
    let value = result?;
    if let Some(validator) = &modern {
        validate_modern_tool_output(tool, &value, validator.as_ref())
            .map_err(ToolCallError::message)?;
    }
    Ok(value)
}

pub(crate) enum Client {
    Stdio(StdioClient),
    Remote(RemoteClient),
    Ws(WsClient),
}

/// One registry row `RefreshMcpTools` refreshes: its name, status, live
/// client, transport and advertised capabilities.
pub(crate) type RefreshRow = (
    String,
    ConnectionStatus,
    Option<std::sync::Arc<tokio::sync::Mutex<Client>>>,
    Transport,
    DeepJson,
);

/// One server's whole `tools/list`: the era picks the walk, so a modern
/// connection rides the reference SDK's `_listAllPages` walk
/// (`list_modern_tools_checked`, 64 pages, a repeated cursor ends the walk
/// silently) while the legacy era and every other caller ride the shared list
/// walk (`list_walk_checked`, twenty pages). Both validate every page and
/// element against the era, and this wrapper retries a retryable failure by
/// re-running the WHOLE walk on the 250/500/1000 ms ladder (four walks). The
/// final failure keeps the reference's error sentence, so a schema failure
/// reads `Invalid result for tools/list: <path>: Invalid input` and the
/// modern cap reads `tools/list: exceeded listMaxPages (64); server pagination
/// did not terminate`. `deadline` bounds every page and the retry waits
/// together, so a server that accepts `tools/list` and never answers ends the
/// walk with the timeout sentence instead of blocking its caller forever.
pub(crate) async fn list_all_tools(
    client: &mut Client,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<Value>, String> {
    list_all_tools_walk(client, deadline).await
}

/// [`list_all_tools`] over any [`ListSource`], so the retry ladder and its
/// deadline can be driven over a scripted source.
pub(crate) async fn list_all_tools_walk<S: ListSource>(
    client: &mut S,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<Value>, String> {
    let mut attempt = 0;
    loop {
        let walked = if client.modern_era() {
            list_modern_tools_checked(client, deadline).await
        } else {
            list_walk_checked(client, "tools/list", deadline).await
        };
        match walked {
            Ok(tools) => return Ok(tools),
            Err(failure) if failure.retryable() => {
                let Some(delay) = TOOL_LIST_RETRY_DELAYS_MS.get(attempt) else {
                    return Err(failure.sentence());
                };
                let wait = Duration::from_millis(*delay);
                if let Some(deadline) = deadline {
                    let wake = (tokio::time::Instant::now() + wait).min(deadline);
                    tokio::time::sleep_until(wake).await;
                    if tokio::time::Instant::now() >= deadline {
                        return Err(MCP_TIMEOUT_SENTENCE.to_owned());
                    }
                } else {
                    tokio::time::sleep(wait).await;
                }
                attempt += 1;
            }
            Err(failure) => return Err(failure.sentence()),
        }
    }
}

/// The reference's transport-serializer stack limit for a tool call's
/// `arguments`, measured 2026-12-27 on the pinned reference: a staged
/// `mcp_call` with `arguments: {"a": <D nested arrays>}` succeeds through
/// D = 39_997 and answers `Maximum call stack size exceeded.` from D =
/// 39_998 (repeatable twice). For that shape `value_depth` of `arguments` is
/// D + 2.
pub(crate) const MCP_TOOL_ARGUMENTS_MAX_DEPTH: usize = 39_999;

pub(crate) fn mcp_arguments_over_stack_limit(arguments: &Value) -> bool {
    value_depth(arguments) > MCP_TOOL_ARGUMENTS_MAX_DEPTH
}

impl Client {
    /// Whether this connection is the one whose handshake advertised the
    /// tools-changed gate; only a connection that forwarded the notice for
    /// this gate may refetch the row.
    pub(crate) fn tools_changed_gate_matches(
        &self,
        gate: &std::sync::Arc<ToolsChangedGate>,
    ) -> bool {
        match self {
            Client::Stdio(client) => client
                .tools_changed
                .as_ref()
                .is_some_and(|tools| std::sync::Arc::ptr_eq(&tools.gate(), gate)),
            Client::Remote(client) => client
                .tools_changed
                .as_ref()
                .is_some_and(|tools| std::sync::Arc::ptr_eq(&tools.gate(), gate)),
            Client::Ws(client) => client
                .tools_changed
                .as_ref()
                .is_some_and(|tools| std::sync::Arc::ptr_eq(&tools.gate(), gate)),
        }
    }

    /// The connection's shared activity state, which the reader and the
    /// server-request handlers also hold.
    pub(crate) fn connection_activity(&self) -> std::sync::Arc<ConnectionActivity> {
        match self {
            Client::Stdio(client) => std::sync::Arc::clone(&client.activity),
            Client::Remote(client) => std::sync::Arc::clone(&client.activity),
            Client::Ws(client) => std::sync::Arc::clone(&client.activity),
        }
    }

    /// Whether the connection negotiated the modern protocol era
    /// (2026-07-28), whose results decode `resultType`, auto-fulfil
    /// `input_required` results and validate the era's method schemas.
    pub(crate) fn modern_protocol(&self) -> bool {
        match self {
            Client::Stdio(client) => client.modern(),
            Client::Remote(client) => client.modern(),
            Client::Ws(_) => false,
        }
    }

    /// The compiled outputSchema validator for `tool` on a modern stdio or
    /// remote client (`Some(None)` when the connection is modern but the tool
    /// declares no schema), or `None` when this connection runs no modern
    /// output-schema validation.
    #[allow(
        clippy::option_option,
        reason = "outer None is 'no output-schema validation' and inner None is 'modern connection, no declared schema'"
    )]
    fn modern_tool_output_pre(
        &self,
        tool: &str,
    ) -> Result<Option<Option<CompiledOutputSchema>>, String> {
        match self {
            Client::Stdio(client) if client.modern() => {
                client.modern_output_validator(tool).map(Some)
            }
            Client::Remote(client) if client.modern() => {
                client.modern_output_validator(tool).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Evicts and refetches `tools/list` after a `-32020` HeaderMismatch and
    /// recompiles the tool's validator; `None` when the connection runs no
    /// modern output-schema validation. The refetch is the reference's
    /// `listTools(undefined, {cacheMode:"refresh"})`, so it rides the modern
    /// `_listAllPages` walk.
    async fn modern_tool_output_refresh(
        &mut self,
        tool: &str,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Option<Option<CompiledOutputSchema>>, String> {
        match self {
            Client::Stdio(client) if client.modern() => {
                client.tools_listing.clear();
                let _ = list_modern_tools_checked(client, deadline).await;
                client.modern_output_validator(tool).map(Some)
            }
            Client::Remote(client) if client.modern() => {
                client.tools_listing.clear();
                let _ = list_modern_tools_checked(client, deadline).await;
                client.modern_output_validator(tool).map(Some)
            }
            _ => Ok(None),
        }
    }

    async fn call_tool_structured(
        &mut self,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        activity: Option<std::sync::Arc<CallActivity>>,
        replay: Option<&InputRequiredReplay>,
    ) -> Result<Value, ToolCallError> {
        if mcp_arguments_over_stack_limit(arguments) {
            return Err(ToolCallError::message("Maximum call stack size exceeded."));
        }
        match self {
            Client::Stdio(client) => {
                let call = client
                    .start_tool_call(tool, arguments, tool_use_id, activity, replay)
                    .await
                    .map_err(ToolCallError::message)?;
                call.finish().await.result
            }
            Client::Remote(client) => {
                client.call_tool(tool, arguments, tool_use_id, activity, replay).await
            }
            Client::Ws(client) => {
                client.call_tool(tool, arguments, tool_use_id, activity, replay).await
            }
        }
    }

    async fn reinitialize_session(&mut self) -> Result<(), String> {
        match self {
            Client::Remote(client) => client.reinitialize_session().await,
            Client::Stdio(_) | Client::Ws(_) => {
                Err("the session-expired recovery is HTTP-only".to_owned())
            }
        }
    }

    /// One model-facing tool call with the reference's session-expiry
    /// recovery and modern-era `input_required` driver: one round's request
    /// starts under the client lock and awaits its answer outside it so
    /// same-server calls multiplex by JSON-RPC id; a session-expiry failure
    /// re-initializes the connection and retries that round once (measured
    /// 2026-12-13). A modern call compiles the tool's outputSchema, retries
    /// the whole call once on `-32020` and
    /// validates the final result against the schema. Only the top-level tool
    /// call recovers; a control-channel `mcp_call` does not.
    pub(crate) fn call_tool_recovering(
        host: Host,
        client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
        server: &str,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        activity: std::sync::Arc<CallActivity>,
    ) -> BoxedFuture<'static, Result<Value, ToolCallError>> {
        let client = std::sync::Arc::clone(client);
        let server = server.to_owned();
        let tool = tool.to_owned();
        // Deep arguments cross the driver's rounds through `DeepJson` so
        // every copy and drop stays iterative, as the transports require.
        let arguments = DeepJson::new(clone_deep(arguments));
        let tool_use_id = tool_use_id.map(str::to_owned);
        // The boxed future is returned from a synchronous helper so the
        // caller's composed state machine stays within the engine's `Send`
        // recursion limit.
        Box::pin(async move {
            run_modern_tool_call(&host, &client, &tool, activity.deadline(), || {
                let host = host.clone();
                let client = std::sync::Arc::clone(&client);
                let server = server.clone();
                let tool = tool.clone();
                let arguments = arguments.clone();
                let tool_use_id = tool_use_id.clone();
                let activity = std::sync::Arc::clone(&activity);
                async move {
                    run_input_required_loop(
                        &host,
                        &server,
                        "tools/call",
                        &client,
                        &activity,
                        |replay| {
                            let host = host.clone();
                            let client = std::sync::Arc::clone(&client);
                            let tool = tool.clone();
                            let arguments = arguments.clone();
                            let tool_use_id = tool_use_id.clone();
                            let activity = std::sync::Arc::clone(&activity);
                            async move {
                                let lock_deadline = tool_lock_deadline(&host, activity.deadline());
                                Client::call_tool_recovering_round(
                                    &client,
                                    &tool,
                                    arguments.value(),
                                    tool_use_id.as_deref(),
                                    activity,
                                    replay,
                                    lock_deadline,
                                )
                                .await
                            }
                        },
                    )
                    .await
                }
            })
            .await
        })
    }

    /// One model-facing tool call round with the session-expiry recovery:
    /// the request starts under the client lock, its answer is awaited
    /// outside it, and a session expiring the connection re-initializes and
    /// retries the round once.
    async fn call_tool_recovering_round(
        client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        activity: std::sync::Arc<CallActivity>,
        replay: Option<InputRequiredReplay>,
        lock_deadline: tokio::time::Instant,
    ) -> Result<Value, ToolCallError> {
        let started = {
            let Ok(mut guard) = tokio::time::timeout_at(lock_deadline, client.lock()).await else {
                return Err(ToolCallError::message(MCP_TIMEOUT_SENTENCE.to_owned()));
            };
            guard
                .start_tool_call_recovering(
                    tool,
                    arguments,
                    tool_use_id,
                    std::sync::Arc::clone(&activity),
                    replay.as_ref(),
                )
                .await
        };
        let outcome = started.finish().await;
        if outcome.session_expired && outcome.result.is_err() {
            // The expired round was answered (the 400/404 response settled it
            // with no JSON-RPC code): clear its id and cancel handle so a stop
            // landing during the re-initialization or the retry's lock wait
            // posts no cancellation for it.
            activity.clear_call();
            let Ok(mut guard) = tokio::time::timeout_at(lock_deadline, client.lock()).await else {
                return Err(ToolCallError::message(MCP_TIMEOUT_SENTENCE.to_owned()));
            };
            guard.reinitialize_session().await.map_err(ToolCallError::message)?;
            let retry = guard
                .start_tool_call_recovering(tool, arguments, tool_use_id, activity, replay.as_ref())
                .await;
            drop(guard);
            return retry.finish().await.result;
        }
        outcome.result
    }

    /// One control-channel call (`mcp_call`) under the modern-era
    /// `input_required` driver: no session-expiry recovery, as the
    /// reference's control lane calls the client directly.
    pub(crate) fn call_tool_control(
        host: Host,
        client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
        server: &str,
        tool: &str,
        arguments: &Value,
        activity: std::sync::Arc<CallActivity>,
    ) -> BoxedFuture<'static, Result<Value, ToolCallError>> {
        let client = std::sync::Arc::clone(client);
        let server = server.to_owned();
        let tool = tool.to_owned();
        let arguments = DeepJson::new(clone_deep(arguments));
        Box::pin(async move {
            run_modern_tool_call(&host, &client, &tool, activity.deadline(), || {
                let host = host.clone();
                let client = std::sync::Arc::clone(&client);
                let server = server.clone();
                let tool = tool.clone();
                let arguments = arguments.clone();
                let activity = std::sync::Arc::clone(&activity);
                async move {
                    run_input_required_loop(
                        &host,
                        &server,
                        "tools/call",
                        &client,
                        &activity,
                        |replay| {
                            let host = host.clone();
                            let client = std::sync::Arc::clone(&client);
                            let tool = tool.clone();
                            let arguments = arguments.clone();
                            let activity = std::sync::Arc::clone(&activity);
                            async move {
                                let lock_deadline = tool_lock_deadline(&host, activity.deadline());
                                let started = {
                                    let Ok(mut guard) =
                                        tokio::time::timeout_at(lock_deadline, client.lock()).await
                                    else {
                                        return Err(ToolCallError::message(
                                            MCP_TIMEOUT_SENTENCE.to_owned(),
                                        ));
                                    };
                                    guard
                                        .start_tool_call_round(
                                            &tool,
                                            arguments.value(),
                                            activity,
                                            replay.as_ref(),
                                        )
                                        .await
                                };
                                started.finish().await.result
                            }
                        },
                    )
                    .await
                }
            })
            .await
        })
    }

    /// One staged `mcp_call` under the modern-era `input_required` driver:
    /// each round keeps the locked whole-round-trip start the staged lane
    /// uses, releasing the client lock between rounds. A client abort or an
    /// expired deadline drops the call, posts `notifications/cancelled`
    /// through the call's activity handle and answers the matching error. The
    /// call activity carries the staged deadline so transports and lock waits
    /// use it, and the final select polls the stop signal before the result so
    /// a round expiring at that shared deadline reaches the stop branch with
    /// the cancel handle still live.
    pub(crate) fn call_tool_staged(
        host: Host,
        client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
        server: &str,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        stop: Option<&StagedStopSignal>,
    ) -> BoxedFuture<'static, Result<Value, ToolCallError>> {
        let client = std::sync::Arc::clone(client);
        let server = server.to_owned();
        let tool = tool.to_owned();
        let arguments = DeepJson::new(clone_deep(arguments));
        let tool_use_id = tool_use_id.map(str::to_owned);
        let stop = stop.cloned();
        Box::pin(async move {
            let round_abort = stop.as_ref().and_then(|stop| stop.abort.clone());
            let round_deadline = stop.as_ref().and_then(StagedStopSignal::deadline);
            let activity = {
                let guard = if let Some(stop) = &stop {
                    let mut stopped = std::pin::pin!(stop.stopped());
                    tokio::select! {
                        biased;
                        kind = &mut stopped => return Err(staged_stop_error(kind, &server)),
                        guard = client.lock() => guard,
                    }
                } else {
                    let deadline = tool_lock_deadline(&host, None);
                    let Ok(guard) = tokio::time::timeout_at(deadline, client.lock()).await else {
                        return Err(ToolCallError::message(MCP_TIMEOUT_SENTENCE.to_owned()));
                    };
                    guard
                };
                let activity = CallActivity::new(guard.connection_activity());
                // The staged deadline bounds the input_required rounds' lock
                // waits and the transports that read the activity deadline
                // (stdio and ws), so a ws call uses the staged budget rather
                // than the connect budget and a held client lock waits for
                // the staged deadline rather than the tool timeout. A locked
                // remote round passes no deadline and is bounded by the stop
                // select below. The final select polls the stop signal
                // first, so a round that expires at this same deadline still
                // reaches the stop branch with the cancel handle live.
                if let Some(deadline) = round_deadline {
                    activity.set_deadline(deadline);
                }
                activity
            };
            if let Some(stop) = &stop
                && let Some(kind) = stop.poll_stop()
            {
                return Err(staged_stop_error(kind, &server));
            }
            let mut call =
                Box::pin(run_modern_tool_call(&host, &client, &tool, activity.deadline(), || {
                    let host = host.clone();
                    let client = std::sync::Arc::clone(&client);
                    let server = server.clone();
                    let tool = tool.clone();
                    let arguments = arguments.clone();
                    let tool_use_id = tool_use_id.clone();
                    let activity = std::sync::Arc::clone(&activity);
                    let abort = round_abort.clone();
                    async move {
                        run_input_required_loop(
                            &host,
                            &server,
                            "tools/call",
                            &client,
                            &activity,
                            |replay| {
                                let host = host.clone();
                                let client = std::sync::Arc::clone(&client);
                                let tool = tool.clone();
                                let arguments = arguments.clone();
                                let tool_use_id = tool_use_id.clone();
                                let activity = std::sync::Arc::clone(&activity);
                                let abort = abort.clone();
                                let cancelled = cancelled_message(&server);
                                async move {
                                    let mut guard = match abort.as_ref() {
                                        Some(handle) => tokio::select! {
                                            biased;
                                            _ = handle.aborted() => {
                                                return Err(ToolCallError::aborted(cancelled));
                                            }
                                            guard = client.lock() => guard,
                                        },
                                        None => {
                                            if let Some(deadline) = round_deadline {
                                                let Ok(guard) = tokio::time::timeout_at(
                                                    deadline,
                                                    client.lock(),
                                                )
                                                .await
                                                else {
                                                    return Err(ToolCallError::staged_timeout());
                                                };
                                                guard
                                            } else {
                                                let deadline = tool_lock_deadline(&host, None);
                                                let Ok(guard) = tokio::time::timeout_at(
                                                    deadline,
                                                    client.lock(),
                                                )
                                                .await
                                                else {
                                                    return Err(ToolCallError::message(
                                                        MCP_TIMEOUT_SENTENCE.to_owned(),
                                                    ));
                                                };
                                                guard
                                            }
                                        }
                                    };
                                    if abort.as_ref().is_some_and(AbortHandle::is_aborted) {
                                        return Err(ToolCallError::aborted(cancelled));
                                    }
                                    guard
                                        .call_tool_structured(
                                            &tool,
                                            arguments.value(),
                                            tool_use_id.as_deref(),
                                            Some(activity),
                                            replay.as_ref(),
                                        )
                                        .await
                                }
                            },
                        )
                        .await
                    }
                }));
            let Some(stop) = &stop else {
                let result = (&mut call).await;
                activity.clear_call();
                return result;
            };
            let stop_result = |kind: StagedStop| match kind {
                StagedStop::Timeout => {
                    send_cancelled_notification(&activity, STAGED_TIMEOUT_CANCEL_REASON);
                    Err(ToolCallError::staged_timeout())
                }
                StagedStop::Abort(reason) => {
                    send_cancelled_notification(&activity, abort_cancel_reason(reason));
                    Err(ToolCallError::aborted(cancelled_message(&server)))
                }
            };
            let mut stopped = std::pin::pin!(stop.stopped());
            tokio::select! {
                biased;
                kind = &mut stopped => {
                    drop(call);
                    stop_result(kind)
                }
                result = &mut call => {
                    // A round that returns a transport error at the shared
                    // deadline can beat the stop timer's poll; a transport
                    // error leaves the call state uncleared, so re-checking the
                    // stop here keeps the timeout on the stop branch with the
                    // cancel handle live.
                    if let Some(kind) = stop.poll_stop() {
                        return stop_result(kind);
                    }
                    activity.clear_call();
                    if result.as_ref().is_err_and(|error| error.aborted) {
                        // The call may answer the abort through its own
                        // handle before this select observes the stop; the
                        // request still fires its hook cancel.
                        stop.cancel().fire();
                    }
                    result
                }
            }
        })
    }

    /// Starts a model-facing tool call: the transports with an id router
    /// write the request under the client lock and await its response outside
    /// it; the rest keep the old whole-round-trip-under-the-lock path.
    async fn start_tool_call_recovering(
        &mut self,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        activity: std::sync::Arc<CallActivity>,
        replay: Option<&InputRequiredReplay>,
    ) -> PendingToolCall {
        if mcp_arguments_over_stack_limit(arguments) {
            return PendingToolCall::Ready(ToolCallOutcome::ready(Err(ToolCallError::message(
                "Maximum call stack size exceeded.",
            ))));
        }
        match self {
            Client::Stdio(client) => {
                match client
                    .start_tool_call(tool, arguments, tool_use_id, Some(activity), replay)
                    .await
                {
                    Ok(call) => call,
                    Err(error) => PendingToolCall::Ready(ToolCallOutcome::ready(Err(
                        ToolCallError::message(error),
                    ))),
                }
            }
            Client::Remote(client) => {
                client
                    .start_tool_call(tool, arguments, tool_use_id, true, Some(activity), replay)
                    .await
            }
            Client::Ws(client) => PendingToolCall::Ready(ToolCallOutcome::ready(
                client.call_tool(tool, arguments, tool_use_id, Some(activity), replay).await,
            )),
        }
    }

    /// Starts one control-channel call round (`mcp_call`) on the raw
    /// transport path, without the modern output-schema wrapper the driver's
    /// lane applies around the whole call.
    async fn start_tool_call_round(
        &mut self,
        tool: &str,
        arguments: &Value,
        activity: std::sync::Arc<CallActivity>,
        replay: Option<&InputRequiredReplay>,
    ) -> PendingToolCall {
        if mcp_arguments_over_stack_limit(arguments) {
            return PendingToolCall::Ready(ToolCallOutcome::ready(Err(ToolCallError::message(
                "Maximum call stack size exceeded.",
            ))));
        }
        match self {
            Client::Stdio(client) => {
                match client.start_tool_call(tool, arguments, None, Some(activity), replay).await {
                    Ok(call) => call,
                    Err(error) => PendingToolCall::Ready(ToolCallOutcome::ready(Err(
                        ToolCallError::message(error),
                    ))),
                }
            }
            Client::Remote(client) => {
                client.start_tool_call(tool, arguments, None, false, Some(activity), replay).await
            }
            Client::Ws(client) => PendingToolCall::Ready(ToolCallOutcome::ready(
                client.call_tool(tool, arguments, None, Some(activity), replay).await,
            )),
        }
    }

    /// One JSON-RPC request, for the tools that read server state
    /// (`resources/list`, `resources/read`). `deadline` is the caller's round
    /// deadline, which every transport honours.
    pub(crate) async fn request(
        &mut self,
        method: &str,
        params: Option<Value>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        match self {
            Client::Stdio(client) => client.request(method, params, deadline).await,
            Client::Remote(client) => {
                let response =
                    client.request(method, params.unwrap_or_else(|| json!({})), deadline).await?;
                // RemoteClient::request answers the whole JSON-RPC message;
                // every other arm answers only the response's `result`.
                called_result(&response)
            }
            Client::Ws(client) => {
                let params = params.unwrap_or_else(|| json!({}));
                let response = match deadline {
                    Some(deadline) => client.request_within(method, params, Some(deadline)).await?,
                    None => client.request(method, params).await?,
                };
                // WsClient requests answer the whole JSON-RPC message; this
                // accessor's contract is its `result`, as every other arm
                // returns.
                called_result(&response)
            }
        }
    }

    /// The same request answering the whole response message, so a caller can
    /// classify a JSON-RPC error by its `code` the way the reference's
    /// resource read does.
    pub(crate) async fn request_full(
        &mut self,
        method: &str,
        params: Option<Value>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        match self {
            Client::Stdio(client) => client.request_full(method, params, deadline).await,
            Client::Remote(client) => {
                client.request(method, params.unwrap_or_else(|| json!({})), deadline).await
            }
            Client::Ws(client) => {
                let params = params.unwrap_or_else(|| json!({}));
                match deadline {
                    Some(deadline) => client.request_within(method, params, Some(deadline)).await,
                    None => client.request(method, params).await,
                }
            }
        }
    }

    /// Reads a batch of skill resources for the MCP skills extension: one
    /// SKILL.md text per URI in input order, `None` when the read failed or
    /// `deadline` passed. Every transport issues all requests before waiting,
    /// so a hanging read costs one deadline window rather than one per entry
    /// (the reference's `Promise.all` over `resources/read`).
    pub(crate) async fn read_skill_uris(
        &mut self,
        uris: &[String],
        deadline: tokio::time::Instant,
    ) -> Vec<Option<String>> {
        match self {
            Client::Stdio(client) => client.read_skill_uris(uris, deadline).await,
            Client::Ws(client) => client.read_skill_uris(uris, deadline).await,
            Client::Remote(client) => client.read_skill_uris(uris, deadline).await,
        }
    }
}
