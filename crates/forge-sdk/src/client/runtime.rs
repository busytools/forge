//! Background runtime for [`Client`](crate::Client) - owns the
//! subprocess reader, decodes incoming frames, dispatches inbound
//! `control_request`s on detached tasks, and routes outbound
//! `control_response`s to the [`PendingControls`] map so
//! [`send_control`](crate::Client::send_control) callers can `await`
//! their typed reply.
//!
//! ## Lifecycle
//!
//! 1. [`Client::spawn`](crate::Client::spawn) runs the init handshake
//!    inline (sends the `initialize` `control_request`, drains the
//!    response, captures any pre-init Messages).
//! 2. Once init completes, [`spawn_reader_task`] takes ownership of
//!    the [`Subprocess`], the dispatch handle, the events channel,
//!    and any pre-init Messages.
//! 3. The reader task pre-pumps the buffered messages, then loops on
//!    `subprocess.read_line()` until shutdown / EOF / I/O error.
//! 4. On exit, the reader task closes the subprocess and drains
//!    `pending_controls` with an EOF error so blocked
//!    [`send_control`](crate::Client::send_control) callers wake up.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use parking_lot::{Mutex as ParkingMutex, RwLock};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::Error;
use crate::client::ControlDispatchHandle;
use crate::transport::codec::{DecodedLine, decode_dispatch};
use crate::transport::process::Subprocess;
use forge_primitives::Message;

/// Outcome of one outbound `control_request` - either the success
/// payload (the inner `response` JSON) or a typed error.
pub(crate) type ControlOutcome = Result<serde_json::Value, Error>;

/// In-flight outbound `control_request`s waiting on responses.
pub(crate) type PendingControls = Arc<Mutex<HashMap<String, oneshot::Sender<ControlOutcome>>>>;

/// Request ids whose waiter was dropped before an answer arrived. A late
/// `control_response` for one of these is expected - the caller bounded
/// its wait on purpose - so the reader records it at debug instead of
/// warning about an unexpected answer.
///
/// A parking-lot lock rather than the async mutex: the drop guard records
/// an id from `Drop`, where no await is possible.
pub(crate) type AbandonedControls = Arc<ParkingMutex<VecDeque<String>>>;

/// How many abandoned ids are remembered. A dropped waiter is rare; a
/// bounded ring keeps a long session's memory flat.
pub(crate) const ABANDONED_CONTROLS_CAP: usize = 64;

/// Remember a dropped waiter's request id, evicting the oldest entry at
/// the cap.
pub(crate) fn record_abandoned(abandoned: &AbandonedControls, request_id: &str) {
    let mut ids = abandoned.lock();
    while ids.len() >= ABANDONED_CONTROLS_CAP {
        ids.pop_front();
    }
    ids.push_back(request_id.to_owned());
}

/// Whether the id names a request whose waiter was dropped. The id is
/// removed, so a repeated answer still reads as unexpected.
fn take_abandoned(abandoned: &AbandonedControls, request_id: &str) -> bool {
    let mut ids = abandoned.lock();
    match ids.iter().position(|id| id == request_id) {
        Some(at) => {
            ids.remove(at);
            true
        }
        None => false,
    }
}

/// In-flight inbound `control_request` dispatch tasks. Keyed by
/// `request_id` so a subsequent `control_cancel_request` can abort
/// the matching task instead of letting the slow callback finish and
/// write back a `control_response` the CLI has already moved past.
/// A frame carrying no `request_id` has no id to cancel it by, so its
/// task is not tracked here.
pub(crate) type InflightDispatches = Arc<Mutex<HashMap<String, JoinHandle<()>>>>;

/// Consecutive skips of unparsable lines. At
/// [`UNPARSABLE_ESCALATE_AFTER`] in a row the stream is not speaking
/// stream-json, and the near-100%-malformed session would otherwise
/// present to the user as a silent hang.
#[derive(Default)]
pub(crate) struct SkipCounters {
    consecutive: u64,
    total: u64,
}

/// Consecutive unparsable lines after which the reader escalates once
/// to a session-visible error. A sparse bad frame still just skips.
const UNPARSABLE_ESCALATE_AFTER: u64 = 50;

/// What [`handle_line_with_abandoned`] decided about one decoded line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LineOutcome {
    /// Handled normally; keep reading.
    Continue,
    /// The line was unparsable and was skipped; keep reading.
    Skipped,
    /// The events channel closed; the read loop should exit.
    Stop,
}

/// Spawn the post-init reader task.
///
/// Pre-pumps `pre_init_messages` into `events_tx` first, then runs the
/// main read loop. On shutdown signal (or EOF / I/O error / closed
/// events channel), closes the transport and drains pending controls
/// with an EOF error so blocked `send_control` callers wake up.
pub(crate) fn spawn_reader_task(
    mut subprocess: Subprocess,
    dispatch: ControlDispatchHandle,
    pending_controls: PendingControls,
    abandoned_controls: AbandonedControls,
    events_tx: mpsc::UnboundedSender<Result<Message, Error>>,
    pre_init_messages: Vec<Message>,
    mut shutdown_rx: oneshot::Receiver<()>,
) -> JoinHandle<()> {
    use tracing::Instrument;
    let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
    let span = tracing::info_span!("forge_sdk::control_reader");
    tokio::spawn(
        async move {
            // Drain anything captured during init.
            for msg in pre_init_messages {
                dispatch.capture_session_id_from(&msg);
                if events_tx.send(Ok(msg)).is_err() {
                    close_subprocess(&mut subprocess).await;
                    drain_pending(&pending_controls).await;
                    return;
                }
            }

            let mut line_number: u64 = 0;
            let mut counters = SkipCounters::default();
            loop {
                tokio::select! {
                    biased;
                    _ = &mut shutdown_rx => break,
                    line = subprocess.read_line() => {
                        match line {
                            Ok(Some(line)) => {
                                line_number += 1;
                                if handle_line_with_abandoned(
                                    &dispatch,
                                    &pending_controls,
                                    &abandoned_controls,
                                    &inflight,
                                    &events_tx,
                                    line_number,
                                    &line,
                                    &mut counters,
                                )
                                .await
                                == LineOutcome::Stop
                                {
                                    break;
                                }
                            }
                            Ok(None) => break,
                            Err(e) => {
                                let err_text = e.to_string();
                                if events_tx.send(Err(e)).is_err() {
                                    tracing::warn!(
                                        target: crate::logging::targets::SDK_READER,
                                        error = %err_text,
                                        "events channel closed; transport error dropped",
                                    );
                                }
                                break;
                            }
                        }
                    }
                }
            }

            if counters.total > 0 {
                tracing::warn!(
                    target: crate::logging::targets::SDK_READER,
                    total = counters.total,
                    "stream ended with unparsable lines skipped",
                );
            }

            close_subprocess(&mut subprocess).await;
            drain_pending(&pending_controls).await;
        }
        .instrument(span),
    )
}

/// Process one decoded line. Returns [`LineOutcome::Stop`] only when
/// the events channel has closed and the read loop should exit; a
/// line that fails to decode is skipped and the loop continues.
async fn handle_line_with_abandoned(
    dispatch: &ControlDispatchHandle,
    pending_controls: &PendingControls,
    abandoned_controls: &AbandonedControls,
    inflight: &InflightDispatches,
    events_tx: &mpsc::UnboundedSender<Result<Message, Error>>,
    line_number: u64,
    line: &str,
    counters: &mut SkipCounters,
) -> LineOutcome {
    let outcome = match decode_dispatch(line, line_number) {
        DecodedLine::Message(msg) => {
            dispatch.capture_session_id_from(&msg);
            if events_tx.send(Ok(*msg)).is_ok() { LineOutcome::Continue } else { LineOutcome::Stop }
        }
        DecodedLine::Malformed { line: line_no, reason } => {
            counters.consecutive += 1;
            counters.total += 1;
            // A recognised control_request with one bad field must
            // still be answered, or the CLI blocks on it forever.
            // Detached like the dispatch path: a full stdin pipe must
            // not stall reads.
            if let Some(request_id) = control_request_id(line) {
                let dispatch = dispatch.clone();
                let reason = reason.clone();
                tokio::spawn(async move {
                    dispatch.write_error_response(Some(&request_id), &reason).await;
                });
            }
            let raw = excerpt(line, 160);
            tracing::warn!(
                target: crate::logging::targets::SDK_READER,
                line = line_no,
                reason = %reason,
                raw = %raw,
                "unparsable stream-json line - skipping, session continues",
            );
            if counters.consecutive == UNPARSABLE_ESCALATE_AFTER {
                tracing::error!(
                    target: crate::logging::targets::BRIDGE_LIFECYCLE,
                    consecutive = counters.consecutive,
                    "subprocess is not speaking stream-json - surfacing a session failure",
                );
                let _ = events_tx.send(Err(Error::Connection {
                    reason: format!(
                        "{} consecutive unparsable stream-json lines; \
                         the subprocess is not speaking stream-json",
                        counters.consecutive
                    ),
                }));
            }
            LineOutcome::Skipped
        }
        DecodedLine::Control(req) => {
            let dispatch_clone = dispatch.clone();
            let inflight_clone = Arc::clone(inflight);
            let req = *req;
            let request_id = req.request_id.clone();
            let inflight_key = request_id.clone();
            // Park the task on a oneshot before doing work so the
            // parent can register the JoinHandle in `inflight` before
            // the task races ahead and removes itself from a still-
            // empty map (which would leak a completed handle
            // permanently). Once the parent releases the gate, the
            // task drains it and runs.
            let (gate_tx, gate_rx) = oneshot::channel::<()>();
            let handle = tokio::spawn(async move {
                let _ = gate_rx.await;
                // The dispatch logs a failure with the session and request it
                // belongs to, which this task cannot name; the result is
                // dropped here rather than logged twice without them.
                let _ = dispatch_clone.dispatch(req).await;
                if let Some(key) = inflight_key {
                    inflight_clone.lock().await.remove(&key);
                }
            });
            if let Some(key) = request_id {
                inflight.lock().await.insert(key, handle);
            }
            // Release the gate after the registration is visible.
            let _ = gate_tx.send(());
            LineOutcome::Continue
        }
        DecodedLine::ControlCancel { request_id } => {
            if let Some(handle) = inflight.lock().await.remove(&request_id) {
                handle.abort();
                tracing::debug!(
                    target: crate::logging::targets::SDK_READER,
                    %request_id,
                    "control_cancel_request: dispatch task aborted",
                );
            } else {
                tracing::debug!(
                    target: crate::logging::targets::SDK_READER,
                    %request_id,
                    "control_cancel_request: no in-flight dispatch (already completed)",
                );
            }
            LineOutcome::Continue
        }
        DecodedLine::ControlResponse { request_id, raw: value } => {
            let resp_subtype =
                value.pointer("/response/subtype").and_then(serde_json::Value::as_str);
            let outcome = if resp_subtype == Some("success") {
                Ok(value.pointer("/response/response").cloned().unwrap_or(serde_json::Value::Null))
            } else {
                let err = value
                    .pointer("/response/error")
                    .and_then(serde_json::Value::as_str)
                    .map_or_else(
                        || {
                            format!(
                                "no `error` string field; full response: {}",
                                value
                                    .pointer("/response")
                                    .map_or_else(|| "<missing>".to_string(), ToString::to_string,)
                            )
                        },
                        ToString::to_string,
                    );
                Err(Error::message_parse(format!("control failed: {err}")))
            };
            let sender = pending_controls.lock().await.remove(&request_id);
            // Any answer clears a matching abandoned id, whether or not a
            // live waiter was still registered, so the registry cannot
            // outlive the answer it describes.
            let abandoned_read = take_abandoned(abandoned_controls, &request_id);
            if let Some(tx) = sender {
                let _ = tx.send(outcome);
            } else if abandoned_read {
                tracing::debug!(
                    target: crate::logging::targets::SDK_READER,
                    event_name = "control_response_abandoned",
                    %request_id,
                    "control_response for an abandoned request - the waiter stopped waiting",
                );
            } else {
                tracing::warn!(
                    target: crate::logging::targets::SDK_READER,
                    %request_id,
                    "unexpected control_response - dropping",
                );
            }
            LineOutcome::Continue
        }
        DecodedLine::Unknown { type_str, raw } => {
            tracing::warn!(
                target: crate::logging::targets::SDK_READER,
                type = %type_str,
                raw = %raw,
                line = line_number,
                "unknown top-level stream-json type - surfacing as Message::Unknown",
            );
            if events_tx.send(Ok(Message::Unknown { type_str, raw })).is_ok() {
                LineOutcome::Continue
            } else {
                LineOutcome::Stop
            }
        }
    };
    // Only a skip keeps the run alive; anything else resets it.
    if outcome != LineOutcome::Skipped {
        counters.consecutive = 0;
    }
    outcome
}

/// First `max_chars` of `line` for logs and error strings - a corrupt
/// line can be arbitrarily large.
pub(crate) fn excerpt(line: &str, max_chars: usize) -> String {
    line.chars().take(max_chars).collect()
}

/// `request_id` of `line` when it is a `control_request`, else `None`.
fn control_request_id(line: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    if value.get("type").and_then(serde_json::Value::as_str) != Some("control_request") {
        return None;
    }
    value.pointer("/request_id").and_then(serde_json::Value::as_str).map(str::to_string)
}

async fn close_subprocess(subprocess: &mut Subprocess) {
    if let Err(e) = subprocess.close().await {
        // warn, not debug: a failed close is forge's own problem (a child
        // that outlives its reader), which is the level's meaning; the
        // reader target's default debug is for the cancel/abandoned
        // bookkeeping, not this.
        tracing::warn!(
            target: crate::logging::targets::SDK_READER,
            error = %e,
            "reader task: subprocess close error",
        );
    }
}

async fn drain_pending(pending_controls: &PendingControls) {
    let mut pending = pending_controls.lock().await;
    for (_, tx) in pending.drain() {
        let _ = tx.send(Err(Error::Connection {
            reason: "subprocess closed before control_response".into(),
        }));
    }
}

/// Shared session-id container - held by [`Client`](crate::Client),
/// [`ControlDispatchHandle`], and the reader task. Reader updates it
/// as messages arrive; consumers read the current value.
pub(crate) type SharedSessionId = Arc<RwLock<String>>;

/// Build a fresh empty session-id holder.
///
/// Test-only since the transport owns the one a [`Client`](crate::Client)
/// runs against: sharing the container is what lets a stall name the current
/// occupant after a `/new`.
#[cfg(test)]
pub(crate) fn new_shared_session_id() -> SharedSessionId {
    Arc::new(RwLock::new(String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::process::SharedWriter;

    /// `handle_line` for the decode/dispatch cases: each call gets a fresh
    /// abandoned registry, because these cases exercise line handling, not
    /// abandonment. The reader itself always passes the session's own.
    async fn handle_line(
        dispatch: &ControlDispatchHandle,
        pending: &PendingControls,
        inflight: &InflightDispatches,
        events_tx: &mpsc::UnboundedSender<Result<Message, Error>>,
        line_number: u64,
        line: &str,
        counters: &mut SkipCounters,
    ) -> LineOutcome {
        let abandoned: AbandonedControls = Arc::default();
        handle_line_with_abandoned(
            dispatch,
            pending,
            &abandoned,
            inflight,
            events_tx,
            line_number,
            line,
            counters,
        )
        .await
    }

    /// One recorded event: its level, target and fields.
    #[derive(Clone, Debug)]
    struct Caught {
        level: tracing::Level,
        target: String,
        fields: Vec<(String, String)>,
    }

    impl Caught {
        fn field(&self, name: &str) -> Option<&str> {
            self.fields.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
        }
    }

    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<Caught>>>);

    struct Fields(Vec<(String, String)>);

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push((field.name().to_owned(), format!("{value:?}")));
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push((field.name().to_owned(), value.to_owned()));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Fields(Vec::new());
            event.record(&mut fields);
            self.0.lock().expect("capture").push(Caught {
                level: *event.metadata().level(),
                target: event.metadata().target().to_owned(),
                fields: fields.0,
            });
        }
    }

    /// A late answer for a request whose waiter was dropped is consumed as
    /// the abandoned read it is - at debug, on the reader target - instead
    /// of lingering in the registry or warning about an unexpected answer.
    #[tokio::test]
    async fn a_late_answer_for_an_abandoned_request_is_consumed() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let (writer, _lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let abandoned: AbandonedControls = Arc::default();
        record_abandoned(&abandoned, "req-late");
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let mut counters = SkipCounters::default();
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"req-late","response":{}}}"#;
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry()
            .with(capture.clone())
            .with(tracing_subscriber::filter::LevelFilter::TRACE);
        let _default = tracing::subscriber::set_default(subscriber);
        let outcome = handle_line_with_abandoned(
            &dispatch,
            &pending,
            &abandoned,
            &inflight,
            &events_tx,
            1,
            line,
            &mut counters,
        )
        .await;
        assert_eq!(outcome, LineOutcome::Continue);
        assert!(
            abandoned.lock().is_empty(),
            "the late answer consumed its abandoned id instead of leaving it behind"
        );
        let events = capture.0.lock().expect("capture").clone();
        let record = events
            .iter()
            .find(|event| {
                event.field("message").is_some_and(|message| message.contains("abandoned request"))
            })
            .unwrap_or_else(|| panic!("the abandoned read is recorded: {events:?}"));
        assert_eq!(
            record.field("event_name"),
            Some("control_response_abandoned"),
            "the abandoned read names its own event: {record:?}"
        );
        assert_eq!(record.level, tracing::Level::DEBUG, "an abandoned read is debug: {record:?}");
        assert_eq!(record.target, crate::logging::targets::SDK_READER);
        assert!(
            !events.iter().any(|event| event.level == tracing::Level::WARN),
            "an abandoned read must not warn: {events:?}"
        );
    }

    /// An answer clears any matching abandoned id even when a live waiter
    /// was still registered, so the registry cannot outlive its answer.
    #[tokio::test]
    async fn an_abandoned_id_with_a_live_sender_is_cleared_by_its_answer() {
        let (writer, _lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = oneshot::channel();
        pending.lock().await.insert("req-both".to_owned(), tx);
        let abandoned: AbandonedControls = Arc::default();
        record_abandoned(&abandoned, "req-both");
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let mut counters = SkipCounters::default();
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"req-both","response":{}}}"#;
        let outcome = handle_line_with_abandoned(
            &dispatch,
            &pending,
            &abandoned,
            &inflight,
            &events_tx,
            1,
            line,
            &mut counters,
        )
        .await;
        assert_eq!(outcome, LineOutcome::Continue);
        assert!(pending.lock().await.is_empty(), "the live waiter's entry is consumed");
        assert!(
            abandoned.lock().is_empty(),
            "the abandoned record is cleared by the answer it described"
        );
        let answered = rx.await.expect("the live waiter receives the answer");
        assert!(answered.is_ok(), "the answer is delivered to the live waiter: {answered:?}");
    }

    /// An answer for no live waiter and no abandoned record is still the
    /// unexpected response the WARN exists for.
    #[tokio::test]
    async fn an_unexplained_control_response_still_warns() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let (writer, _lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let abandoned: AbandonedControls = Arc::default();
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let mut counters = SkipCounters::default();
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"req-stray","response":{}}}"#;
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry()
            .with(capture.clone())
            .with(tracing_subscriber::filter::LevelFilter::TRACE);
        let _default = tracing::subscriber::set_default(subscriber);
        let outcome = handle_line_with_abandoned(
            &dispatch,
            &pending,
            &abandoned,
            &inflight,
            &events_tx,
            1,
            line,
            &mut counters,
        )
        .await;
        assert_eq!(outcome, LineOutcome::Continue);
        let events = capture.0.lock().expect("capture").clone();
        let record = events
            .iter()
            .find(|event| {
                event
                    .field("message")
                    .is_some_and(|message| message.contains("unexpected control_response"))
            })
            .unwrap_or_else(|| panic!("a stray answer still warns: {events:?}"));
        assert_eq!(record.level, tracing::Level::WARN);
        assert_eq!(record.target, crate::logging::targets::SDK_READER);
    }

    /// A heartbeat is delivered as its own frame: the read loop continues
    /// and the message reaches the events channel, so it can cross to a
    /// client. The 30-second tick used to be dropped right here, which is
    /// a message the CLI sent that nothing downstream could see. Mutating
    /// the arm to `return false` would end the session on every tick - the
    /// blast radius this test still pins.
    #[tokio::test]
    async fn a_tool_progress_heartbeat_is_delivered_as_a_message() {
        let (writer, _lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();

        let line = r#"{"type":"tool_progress","tool_use_id":"toolu_01QhFqNDEgKeskhhiYpzeHnL-heartbeat-0","tool_name":"Bash","parent_tool_use_id":"toolu_01QhFqNDEgKeskhhiYpzeHnL","elapsed_time_seconds":30,"heartbeat":true,"session_id":"s","uuid":"u"}"#;
        let mut counters = SkipCounters::default();
        let outcome =
            handle_line(&dispatch, &pending, &inflight, &events_tx, 40, line, &mut counters).await;

        assert_eq!(outcome, LineOutcome::Continue, "a heartbeat must not end the read loop");
        let delivered = events_rx
            .try_recv()
            .expect("a heartbeat must surface an event")
            .expect("a heartbeat decodes");
        let forge_primitives::Message::ToolProgress {
            tool_use_id,
            tool_name,
            parent_tool_use_id,
            elapsed_time_seconds,
            heartbeat,
            ..
        } = delivered
        else {
            panic!("expected ToolProgress, got {delivered:?}");
        };
        assert_eq!(tool_use_id, "toolu_01QhFqNDEgKeskhhiYpzeHnL-heartbeat-0");
        assert_eq!(tool_name, "Bash");
        assert_eq!(parent_tool_use_id.as_deref(), Some("toolu_01QhFqNDEgKeskhhiYpzeHnL"));
        assert_eq!(elapsed_time_seconds, 30.0);
        assert!(heartbeat);
    }

    /// Two inbound control requests without a `request_id` must not
    /// collide in the inflight map: a frame with no id cannot be
    /// cancelled by id, so neither is keyed under an empty string.
    #[tokio::test]
    async fn request_less_control_requests_do_not_share_an_inflight_key() {
        use forge_primitives::{PermissionDecision, ToolPermissionContext};
        use tokio::sync::Semaphore;

        let (writer, _lines) = SharedWriter::test_stub();
        let entered = Arc::new(Semaphore::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let callback = {
            let entered = Arc::clone(&entered);
            let gate = Arc::clone(&gate);
            move |_ctx: ToolPermissionContext| {
                let entered = Arc::clone(&entered);
                let gate = Arc::clone(&gate);
                async move {
                    entered.add_permits(1);
                    let _permit = gate.acquire().await;
                    PermissionDecision::allow()
                }
            }
        };
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            Some(Arc::new(callback)),
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let mut counters = SkipCounters::default();
        let line = r#"{"type":"control_request","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{},"tool_use_id":"tu_1"}}"#;

        for line_no in 1..=2 {
            let outcome = handle_line(
                &dispatch,
                &pending,
                &inflight,
                &events_tx,
                line_no,
                line,
                &mut counters,
            )
            .await;
            assert_eq!(outcome, LineOutcome::Continue);
        }

        let _both_started = entered.acquire_many(2).await.expect("both dispatches started");
        assert!(
            inflight.lock().await.is_empty(),
            "request-less dispatches are not tracked under a shared id"
        );
        gate.add_permits(2);
    }

    /// A line that fails to decode is skipped: the read loop continues
    /// and nothing reaches the events channel, and the next valid frame
    /// still arrives. A decode error used to end the whole session
    /// here, one bad field from a non-Anthropic backend included.
    #[tokio::test]
    async fn a_malformed_line_is_skipped_and_the_stream_continues() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();

        let corrupt = r#"{"type":"stream_event""#;
        let mut counters = SkipCounters::default();
        let outcome =
            handle_line(&dispatch, &pending, &inflight, &events_tx, 7, corrupt, &mut counters)
                .await;

        assert_eq!(outcome, LineOutcome::Skipped, "a decode error must not end the read loop");
        assert!(events_rx.try_recv().is_err(), "a skipped line must not surface an event");
        assert!(
            lines.try_recv().is_err(),
            "a corrupt non-control line must not be answered on stdin"
        );

        let valid = r#"{"type":"stream_event","uuid":"evt-1","session_id":"sess-1","event":{"type":"message_start"}}"#;
        let not_a_request = r#"{"type":"rate_limit_event","request_id":"req_7"}"#;
        let outcome = handle_line(
            &dispatch,
            &pending,
            &inflight,
            &events_tx,
            8,
            not_a_request,
            &mut counters,
        )
        .await;
        assert_eq!(outcome, LineOutcome::Skipped);
        // The answer write is detached, so poll rather than try_recv.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), lines.recv())
                .await
                .is_err(),
            "only a corrupt control_request may be answered on stdin"
        );

        let outcome =
            handle_line(&dispatch, &pending, &inflight, &events_tx, 9, valid, &mut counters).await;

        assert_eq!(
            outcome,
            LineOutcome::Continue,
            "the read loop must still be alive after a skip"
        );
        match events_rx.try_recv() {
            Ok(Ok(Message::StreamEvent { uuid, .. })) => assert_eq!(uuid, "evt-1"),
            other => panic!("expected the next valid frame on the event stream, got {other:?}"),
        }
    }

    /// A control_request whose body fails to decode is answered with
    /// an error `control_response` before being skipped: the CLI
    /// blocks on an unanswered request, so silence would hang the
    /// turn even though the session survives.
    #[tokio::test]
    async fn a_malformed_control_request_is_answered_then_skipped() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();

        // `can_use_tool` without `tool_use_id` fails the custom
        // `ControlRequestKind` Deserialize, so the line is Malformed.
        let line = r#"{"type":"control_request","request_id":"req_9","request":{"subtype":"can_use_tool","tool_name":"Edit"}}"#;
        let mut counters = SkipCounters::default();
        let outcome =
            handle_line(&dispatch, &pending, &inflight, &events_tx, 7, line, &mut counters).await;

        assert_eq!(
            outcome,
            LineOutcome::Skipped,
            "a malformed control_request must not end the read loop"
        );
        assert!(events_rx.try_recv().is_err(), "nothing surfaces on the event stream");
        let written = tokio::time::timeout(std::time::Duration::from_secs(5), lines.recv())
            .await
            .expect("error control_response written to stdin within 5s")
            .expect("writer channel open");
        assert!(
            written.contains(r#""request_id":"req_9""#),
            "the response must name the request: {written}"
        );
        assert!(
            written.contains(r#""subtype":"error""#),
            "the response must be an error: {written}"
        );
        assert!(
            written.contains("tool_use_id"),
            "the error body must carry the real decode reason: {written}"
        );
    }

    /// A stream that is near-100% malformed presents to the user as a
    /// silent hang, so the reader escalates once to a session-visible
    /// error at the consecutive-skip threshold. A sparse bad frame
    /// never gets that far, and a good line resets the count.
    #[tokio::test]
    async fn a_degenerate_malformed_stream_escalates_once() {
        let (writer, _lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let mut counters = SkipCounters::default();
        let corrupt = r#"{"type":"stream_event""#;

        for line_no in 1..UNPARSABLE_ESCALATE_AFTER {
            let outcome = handle_line(
                &dispatch,
                &pending,
                &inflight,
                &events_tx,
                line_no,
                corrupt,
                &mut counters,
            )
            .await;
            assert_eq!(outcome, LineOutcome::Skipped);
            assert!(
                events_rx.try_recv().is_err(),
                "no escalation below the threshold (line {line_no})"
            );
        }

        let outcome = handle_line(
            &dispatch,
            &pending,
            &inflight,
            &events_tx,
            UNPARSABLE_ESCALATE_AFTER,
            corrupt,
            &mut counters,
        )
        .await;
        assert_eq!(outcome, LineOutcome::Skipped, "the escalation itself must not stop the loop");
        match events_rx.try_recv() {
            Ok(Err(_)) => {}
            other => panic!("expected the session-visible escalation error, got {other:?}"),
        }
        assert!(events_rx.try_recv().is_err(), "the escalation must fire exactly once");
    }

    #[tokio::test]
    async fn a_good_line_resets_the_consecutive_skip_count() {
        let (writer, _lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            crate::mcp::orchestration::McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let mut counters = SkipCounters::default();
        let corrupt = r#"{"type":"stream_event""#;
        let valid = r#"{"type":"stream_event","uuid":"evt-1","session_id":"sess-1","event":{"type":"message_start"}}"#;

        let mut line_no = 0;
        for _ in 0..(UNPARSABLE_ESCALATE_AFTER - 1) {
            line_no += 1;
            handle_line(
                &dispatch,
                &pending,
                &inflight,
                &events_tx,
                line_no,
                corrupt,
                &mut counters,
            )
            .await;
        }
        line_no += 1;
        handle_line(&dispatch, &pending, &inflight, &events_tx, line_no, valid, &mut counters)
            .await;
        for _ in 0..(UNPARSABLE_ESCALATE_AFTER - 1) {
            line_no += 1;
            handle_line(
                &dispatch,
                &pending,
                &inflight,
                &events_tx,
                line_no,
                corrupt,
                &mut counters,
            )
            .await;
        }

        match events_rx.try_recv() {
            Ok(Ok(Message::StreamEvent { .. })) => {}
            other => panic!("expected the valid frame's event, got {other:?}"),
        }
        assert!(
            events_rx.try_recv().is_err(),
            "a good line between runs of corrupt lines must reset the escalation count"
        );
    }
}
