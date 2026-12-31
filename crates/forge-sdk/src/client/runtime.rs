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
//!    and any pre-init Messages. The in-flight dispatch map is built in
//!    `Client::spawn` and shared with it so cancels cross the handshake.
//! 3. The reader task pre-pumps the buffered messages, then loops on
//!    `subprocess.read_line()` until shutdown / EOF / I/O error.
//! 4. On exit, the reader task closes the subprocess and drains
//!    `pending_controls` with an EOF error so blocked
//!    [`send_control`](crate::Client::send_control) callers wake up.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{Mutex as ParkingMutex, RwLock};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::Error;
use crate::client::ControlDispatchHandle;
use crate::control::ControlRequest;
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

/// A dispatch task registered during the initialize handshake or the
/// post-init reader loop: its handle and the token identifying this
/// registration, so a finishing task removes only its own entry.
pub(crate) struct InflightDispatch {
    handle: JoinHandle<()>,
    token: u64,
}

/// Every in-flight inbound `control_request` dispatch task. Keyed by
/// `request_id` so a subsequent `control_cancel_request` can abort
/// the matching task instead of letting the slow callback finish and
/// write back a `control_response` the CLI has already moved past.
/// A frame carrying no `request_id` cannot be cancelled by id, so its
/// task is registered under a synthetic key derived from its token that
/// no wire id can name; the initialize handshake guard still drains and
/// aborts it if the handshake fails.
///
/// Locked synchronously (parking_lot) so registration and cleanup never
/// await: a spawned task's handle is entered before its gate opens, and a
/// cancelled spawning path cannot leave the task untracked.
///
/// Shared by the init handshake in [`Client::spawn`](crate::Client::spawn)
/// and the post-init reader loop, so a request dispatched on either side
/// of the handshake is cancellable from either side.
pub(crate) type InflightDispatches = Arc<ParkingMutex<HashMap<String, InflightDispatch>>>;

/// Key prefix for a request-less dispatch. No wire request id carries a NUL
/// byte, so a request-less task's key cannot collide with an id a
/// `control_cancel_request` could name.
const REQUEST_LESS_KEY_PREFIX: &str = "\u{0}request-less:";

/// Token source for dispatch registrations: every spawned task gets its own
/// token so cleanup can tell its entry from a duplicate id's replacement.
static NEXT_INFLIGHT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Register a dispatch task under its request id. A duplicate id aborts the
/// earlier task rather than orphaning its handle, and the newer task owns
/// the key from here on.
fn register_inflight(
    inflight: &InflightDispatches,
    key: &str,
    handle: JoinHandle<()>,
    token: u64,
    session_id: &str,
) {
    let previous = inflight.lock().insert(key.to_owned(), InflightDispatch { handle, token });
    if let Some(previous) = previous {
        previous.handle.abort();
        tracing::warn!(
            target: crate::logging::targets::SDK_READER,
            event_name = "duplicate_control_request_id",
            session_id = %session_id,
            request_id = %key,
            "duplicate control_request id - aborted the earlier dispatch task",
        );
    }
}

/// Remove the registration for `key` only when it still belongs to the task
/// holding `token`; a duplicate id can replace the entry while this task
/// finishes, and removing the replacement would orphan it.
fn remove_inflight_if_owner(inflight: &InflightDispatches, key: &str, token: u64) {
    let mut map = inflight.lock();
    if map.get(key).is_some_and(|entry| entry.token == token) {
        map.remove(key);
    }
}

/// Drops the dispatch task's in-flight registration when the task finishes
/// or unwinds, so a panic escaping the dispatch arm cannot strand its
/// request id in the map.
struct InflightCleanup<'a> {
    inflight: &'a InflightDispatches,
    key: &'a str,
    token: u64,
}

impl Drop for InflightCleanup<'_> {
    fn drop(&mut self) {
        remove_inflight_if_owner(self.inflight, self.key, self.token);
    }
}

/// Aborts every dispatch task registered while the initialize handshake
/// runs if the handshake does not complete. Disarmed only once the reader
/// task takes the in-flight map over.
pub(crate) struct HandshakeInflightGuard {
    inflight: InflightDispatches,
    armed: bool,
}

impl HandshakeInflightGuard {
    pub(crate) fn new(inflight: InflightDispatches) -> Self {
        Self { inflight, armed: true }
    }

    /// Hand the map to the reader task; its dispatches live for the session.
    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HandshakeInflightGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut map = self.inflight.lock();
        for (_, dispatch) in map.drain() {
            dispatch.handle.abort();
        }
    }
}

/// Spawn a detached dispatch for one inbound `control_request`, parked on a
/// oneshot gate until its [`JoinHandle`] is registered in `inflight`.
///
/// Shared by the init handshake and the reader task: a slow callback never
/// blocks reading the next line, and a `control_cancel_request` arriving
/// afterwards can abort the matching task. Registration is synchronous, so
/// there is no await point between spawning and recording the handle and a
/// duplicate id aborts the earlier task.
pub(crate) fn spawn_control_dispatch(
    dispatch: ControlDispatchHandle,
    inflight: &InflightDispatches,
    req: ControlRequest,
) {
    let inflight_clone = Arc::clone(inflight);
    let session_id = dispatch.session_id();
    let token = NEXT_INFLIGHT_TOKEN.fetch_add(1, Ordering::Relaxed);
    // A frame with no request_id cannot be cancelled by id, but it still
    // needs a registration so the handshake guard can abort it: the
    // synthetic key is derived from the per-task token and carries a NUL
    // byte, which no wire id can match.
    let key = req.request_id.clone().unwrap_or_else(|| format!("{REQUEST_LESS_KEY_PREFIX}{token}"));
    let inflight_key = key.clone();
    // Park the task on a oneshot before doing work so the parent can
    // register the JoinHandle in `inflight` before the task races ahead and
    // removes itself from a still-empty map (which would leak a completed
    // handle permanently). Once the parent releases the gate, the task
    // drains it and runs.
    let (gate_tx, gate_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let _ = gate_rx.await;
        let _cleanup = InflightCleanup { inflight: &inflight_clone, key: &inflight_key, token };
        // The dispatch logs a failure with the session and request it
        // belongs to, which this task cannot name; the result is dropped
        // here rather than logged twice without them.
        let _ = dispatch.dispatch(req).await;
    });
    register_inflight(inflight, &key, handle, token, &session_id);
    // Release the gate after the registration is visible.
    let _ = gate_tx.send(());
}

/// Abort the in-flight dispatch task for `request_id`, when one is still
/// running, because the CLI sent `control_cancel_request`.
pub(crate) fn cancel_control_dispatch(inflight: &InflightDispatches, request_id: &str) {
    if let Some(dispatch) = inflight.lock().remove(request_id) {
        dispatch.handle.abort();
        tracing::debug!(
            target: crate::logging::targets::SDK_READER,
            event_name = "control_cancel_aborted",
            %request_id,
            "control_cancel_request: dispatch task aborted",
        );
    } else {
        tracing::debug!(
            target: crate::logging::targets::SDK_READER,
            event_name = "control_cancel_unmatched",
            %request_id,
            "control_cancel_request: no in-flight dispatch (already completed)",
        );
    }
}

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
    inflight: InflightDispatches,
    events_tx: mpsc::UnboundedSender<Result<Message, Error>>,
    pre_init_messages: Vec<Message>,
    mut shutdown_rx: oneshot::Receiver<()>,
) -> JoinHandle<()> {
    use tracing::Instrument;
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
            spawn_control_dispatch(dispatch.clone(), inflight, *req);
            LineOutcome::Continue
        }
        DecodedLine::ControlCancel { request_id } => {
            cancel_control_dispatch(inflight, &request_id);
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let abandoned: AbandonedControls = Arc::default();
        record_abandoned(&abandoned, "req-late");
        let inflight: InflightDispatches = Arc::default();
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = oneshot::channel();
        pending.lock().await.insert("req-both".to_owned(), tx);
        let abandoned: AbandonedControls = Arc::default();
        record_abandoned(&abandoned, "req-both");
        let inflight: InflightDispatches = Arc::default();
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let abandoned: AbandonedControls = Arc::default();
        let inflight: InflightDispatches = Arc::default();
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::default();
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::default();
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
        {
            let map = inflight.lock();
            assert_eq!(map.len(), 2, "each request-less dispatch is tracked under its own key");
            assert!(
                map.keys().all(|key| key.starts_with('\u{0}')),
                "request-less dispatches use synthetic keys, never an empty or wire-shaped id: {:?}",
                map.keys().collect::<Vec<_>>(),
            );
        }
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::default();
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::default();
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::default();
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let pending: PendingControls = Arc::new(Mutex::new(HashMap::new()));
        let inflight: InflightDispatches = Arc::default();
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

    /// Dropping this future flips the shared flag; the dispatch-task abort
    /// tests use it to observe that a parked callback's future was dropped.
    struct DropFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A duplicate `request_id` aborts the earlier dispatch task instead of
    /// orphaning its handle, and the newer task owns the key from then on.
    #[tokio::test]
    async fn a_duplicate_request_id_aborts_the_earlier_dispatch_and_keeps_the_newer_one() {
        use forge_primitives::{PermissionDecision, ToolPermissionContext};
        use tokio::sync::Semaphore;

        let (writer_one, _lines_one) = SharedWriter::test_stub();
        let (writer_two, _lines_two) = SharedWriter::test_stub();
        let entered_one = Arc::new(Semaphore::new(0));
        let entered_two = Arc::new(Semaphore::new(0));
        let gate_one = Arc::new(Semaphore::new(0));
        let gate_two = Arc::new(Semaphore::new(0));
        let dropped_one = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let dropped_two = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let make_dispatch =
            |writer: SharedWriter,
             entered: Arc<Semaphore>,
             gate: Arc<Semaphore>,
             dropped: Arc<std::sync::atomic::AtomicBool>| {
                let callback = move |_ctx: ToolPermissionContext| {
                    let entered = Arc::clone(&entered);
                    let gate = Arc::clone(&gate);
                    let dropped = Arc::clone(&dropped);
                    async move {
                        let _flag = DropFlag(dropped);
                        entered.add_permits(1);
                        let _permit = gate.acquire().await;
                        PermissionDecision::allow()
                    }
                };
                ControlDispatchHandle::new(
                    Arc::new(writer),
                    Some(Arc::new(callback)),
                    None,
                    None,
                    HashMap::new(),
                    new_shared_session_id(),
                )
            };
        let request = || -> crate::control::ControlRequest {
            serde_json::from_value(serde_json::json!({
                "type": "control_request",
                "request_id": "dup",
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": "Edit",
                    "input": {},
                    "tool_use_id": "tu_dup"
                }
            }))
            .expect("the duplicate-id request decodes")
        };

        let dispatch_one =
            make_dispatch(writer_one, entered_one.clone(), gate_one, dropped_one.clone());
        let dispatch_two = make_dispatch(
            writer_two,
            entered_two.clone(),
            Arc::clone(&gate_two),
            dropped_two.clone(),
        );
        let inflight: InflightDispatches = Arc::default();

        spawn_control_dispatch(dispatch_one, &inflight, request());
        let _started_one =
            tokio::time::timeout(std::time::Duration::from_secs(5), entered_one.acquire())
                .await
                .expect("the first dispatch started");
        assert_eq!(inflight.lock().len(), 1, "the first dispatch is registered");

        spawn_control_dispatch(dispatch_two, &inflight, request());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !dropped_one.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the duplicate id aborted the earlier dispatch task");
        let _started_two =
            tokio::time::timeout(std::time::Duration::from_secs(5), entered_two.acquire())
                .await
                .expect("the newer dispatch started");
        assert_eq!(inflight.lock().len(), 1, "the map holds only the newer dispatch");
        assert!(
            !dropped_two.load(std::sync::atomic::Ordering::SeqCst),
            "the newer dispatch is still running"
        );

        gate_two.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !inflight.lock().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the newer dispatch removes its own registration when it finishes");
    }

    /// Cleanup removes only the entry its own task registered: when a
    /// duplicate id replaces the map entry while the earlier task finishes,
    /// its cleanup must leave the newer handle in place.
    #[tokio::test]
    async fn dispatch_cleanup_removes_only_its_own_registration() {
        let inflight: InflightDispatches = Arc::default();
        let earlier = tokio::spawn(std::future::pending::<()>());
        register_inflight(&inflight, "dup", earlier, 1, "sess-1");
        let newer = tokio::spawn(std::future::pending::<()>());
        let replaced =
            inflight.lock().insert("dup".to_owned(), InflightDispatch { handle: newer, token: 2 });
        if let Some(replaced) = replaced {
            replaced.handle.abort();
        }

        remove_inflight_if_owner(&inflight, "dup", 1);
        assert!(
            inflight.lock().contains_key("dup"),
            "a finishing task cannot remove a newer registration under the same id"
        );
        remove_inflight_if_owner(&inflight, "dup", 2);
        assert!(inflight.lock().is_empty(), "the owning task removes its own registration");
    }

    /// A request-less dispatch spawned during the initialize handshake is
    /// registered like an id-bearing one, so `HandshakeInflightGuard` aborts
    /// it when the handshake never completes.
    #[tokio::test]
    async fn a_request_less_dispatch_is_aborted_when_the_handshake_guard_drops() {
        use forge_primitives::{PermissionDecision, ToolPermissionContext};
        use tokio::sync::Semaphore;

        let (writer, _lines) = SharedWriter::test_stub();
        let entered = Arc::new(Semaphore::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let callback = {
            let entered = Arc::clone(&entered);
            let gate = Arc::clone(&gate);
            let dropped = Arc::clone(&dropped);
            move |_ctx: ToolPermissionContext| {
                let entered = Arc::clone(&entered);
                let gate = Arc::clone(&gate);
                let dropped = Arc::clone(&dropped);
                async move {
                    let _flag = DropFlag(dropped);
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
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let inflight: InflightDispatches = Arc::default();
        let guard = HandshakeInflightGuard::new(Arc::clone(&inflight));
        let req: crate::control::ControlRequest = serde_json::from_value(serde_json::json!({
            "type": "control_request",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Edit",
                "input": {},
                "tool_use_id": "tu_request_less"
            }
        }))
        .expect("the request-less request decodes");
        assert!(req.request_id.is_none(), "the request carries no request_id");

        spawn_control_dispatch(dispatch, &inflight, req);
        let _started = tokio::time::timeout(std::time::Duration::from_secs(5), entered.acquire())
            .await
            .expect("the request-less dispatch started");
        assert_eq!(
            inflight.lock().len(),
            1,
            "a request-less dispatch is registered so the handshake guard can drain it",
        );

        drop(guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !dropped.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the armed handshake guard aborted the request-less dispatch");
        assert!(inflight.lock().is_empty(), "the guard drained the registration");
        gate.add_permits(1);
    }

    /// A panic inside a permission callback must still answer the CLI and
    /// clear the detached task's in-flight entry; an escaping unwind would
    /// strand the request id and leave the CLI hanging.
    #[tokio::test]
    async fn a_panicking_permission_callback_answers_and_clears_the_inflight_entry() {
        use forge_primitives::{PermissionDecision, ToolPermissionContext};

        async fn panicking_callback(_ctx: ToolPermissionContext) -> PermissionDecision {
            panic!("permission callback exploded");
        }

        let (writer, mut lines) = SharedWriter::test_stub();
        let dispatch = ControlDispatchHandle::new(
            Arc::new(writer),
            Some(Arc::new(panicking_callback)),
            None,
            None,
            HashMap::new(),
            new_shared_session_id(),
        );
        let inflight: InflightDispatches = Arc::default();
        let req: crate::control::ControlRequest = serde_json::from_value(serde_json::json!({
            "type": "control_request",
            "request_id": "req-panic-inflight",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": {},
                "tool_use_id": "tu_panic_inflight"
            }
        }))
        .expect("the can_use_tool request decodes");

        spawn_control_dispatch(dispatch, &inflight, req);

        let written = tokio::time::timeout(std::time::Duration::from_secs(5), lines.recv())
            .await
            .expect("error control_response written within 5s")
            .expect("writer channel open");
        let v: serde_json::Value = serde_json::from_str(&written).expect("valid json line");
        assert_eq!(v["type"], "control_response");
        assert_eq!(v["response"]["subtype"], "error");
        assert_eq!(v["response"]["request_id"], "req-panic-inflight");
        assert!(
            v["response"]["error"].as_str().is_some_and(|e| e.contains("panicked")),
            "the error names the panic: {v}"
        );

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !inflight.lock().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the in-flight entry is removed after the caught panic");
    }

    /// The cleanup guard removes its request id when the dispatch task
    /// unwinds, and a stale token unwinding never removes the replacement
    /// entry that took the same key.
    #[tokio::test]
    async fn inflight_cleanup_removes_the_entry_on_unwind_and_preserves_a_replacement() {
        let inflight: InflightDispatches = Arc::default();
        let key = "req-unwind-cleanup";
        let pending_handle = tokio::spawn(std::future::pending::<()>());
        register_inflight(&inflight, key, pending_handle, 7, "session-unwind");

        let task_inflight = Arc::clone(&inflight);
        let task_key = key.to_owned();
        let join = tokio::spawn(async move {
            let _cleanup =
                InflightCleanup { inflight: &task_inflight, key: task_key.as_str(), token: 7 };
            panic!("dispatch task exploded");
        });
        assert!(join.await.is_err(), "the panic unwinds the dispatch task");
        assert!(
            !inflight.lock().contains_key(key),
            "the guard removes the entry when its task unwinds"
        );

        let replacement_handle = tokio::spawn(std::future::pending::<()>());
        inflight
            .lock()
            .insert(key.to_owned(), InflightDispatch { handle: replacement_handle, token: 8 });

        let stale_inflight = Arc::clone(&inflight);
        let stale_key = key.to_owned();
        let join = tokio::spawn(async move {
            let _cleanup =
                InflightCleanup { inflight: &stale_inflight, key: stale_key.as_str(), token: 7 };
            panic!("stale dispatch task exploded");
        });
        assert!(join.await.is_err(), "the panic unwinds the stale dispatch task");
        let map = inflight.lock();
        let entry = map.get(key).expect("the replacement entry survives the stale unwind");
        assert_eq!(entry.token, 8, "the replacement entry keeps its own token");
    }
}
