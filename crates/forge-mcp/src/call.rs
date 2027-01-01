//! The tool-call watchdog and cancellation plumbing: the per-call timeout and
//! idle window, the connection's shared call state, the request stop signal
//! and `run_mcp_tool_call`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::client::CancelHandle;
use crate::config::{
    DEFAULT_TOOL_TIMEOUT_MS, DeferredToolsOwner, MAX_TOOL_TIMEOUT_MS, env_int, millis_duration,
};
use crate::control::control_sanitize;
use crate::elicitation::HookCancelMonitor;
use crate::host::{AbortHandle, AbortReason, AskCanceller, HookCancel, Host};
use crate::transport::Transport;
use crate::transport::stdio::{ToolCallError, response_key};

/// The per-call tool timeout. A config `timeout` of at least
/// 1000 ms wins; else `MCP_TOOL_TIMEOUT` (int min 1); else 1e8 ms; clamped to
/// [1000, 2147483647] ms.
pub(crate) fn tool_call_timeout_ms(host: &Host, server_timeout: Option<f64>) -> f64 {
    let raw = server_timeout
        .filter(|timeout| *timeout >= 1000.0)
        .or_else(|| env_int(host, "MCP_TOOL_TIMEOUT", Some(1.0)))
        .unwrap_or(DEFAULT_TOOL_TIMEOUT_MS);
    raw.clamp(1000.0, MAX_TOOL_TIMEOUT_MS)
}

/// The idle watchdog window. Stdio defaults to 1800000 ms and
/// remote transports to 300000 ms; a non-positive
/// `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT` disables it; the window is clamped to
/// [max(env-or-default, config timeout when >= 1000, 1000), tool timeout].
pub(crate) fn tool_idle_window_ms(
    host: &Host,
    transport: &Transport,
    server_timeout: Option<f64>,
    tool_timeout_ms: f64,
) -> f64 {
    let default_ms = match transport {
        Transport::Stdio { .. } => 1_800_000.0,
        Transport::Sse { .. } | Transport::Http { .. } | Transport::Ws { .. } => 300_000.0,
    };
    let raw = env_int(host, "CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", None).unwrap_or(default_ms);
    if raw <= 0.0 {
        return 0.0;
    }
    let server_ceiling = server_timeout.filter(|timeout| *timeout >= 1000.0).unwrap_or(0.0);
    raw.max(server_ceiling).max(1000.0).min(tool_timeout_ms)
}

/// The reference's per-call timeout sentence (`MCP tool timeout`).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "callers pass a positive timeout at least 1000 ms, well inside u64"
)]
pub(crate) fn tool_timeout_sentence(server: &str, tool: &str, timeout_ms: f64) -> String {
    format!(
        "MCP server \"{server}\" tool \"{tool}\" timed out after {}s",
        (timeout_ms / 1000.0).floor() as u64
    )
}

/// The reference's idle-timeout sentence (`MCP tool idle timeout`).
pub(crate) fn tool_idle_timeout_sentence(server: &str, tool: &str, seconds: u64) -> String {
    format!(
        "MCP server \"{server}\" tool \"{tool}\" sent no response or progress for {seconds}s; aborting. If this server is configured in your MCP settings, set a per-server \"timeout\" (ms) to allow longer silent runs for just this server; otherwise set CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT (ms) globally (0 disables)."
    )
}

/// One abort latch shared by the active-call watchdog set and the
/// connection's per-request handler controllers (the reference's
/// `activeCallWatchdogs` and `_requestHandlerAbortControllers` entries): the
/// watch wakes a handler racing it, and the attached pending-ask canceller
/// withdraws the dialog synchronously on abort.
pub(crate) struct AbortEntry {
    sender: tokio::sync::watch::Sender<bool>,
    state: std::sync::Mutex<CallAbortState>,
}

pub(crate) struct CallAbortState {
    aborted: bool,
    canceller: Option<std::sync::Arc<dyn AskCanceller>>,
}

impl AbortEntry {
    pub(crate) fn new() -> std::sync::Arc<Self> {
        let (sender, _) = tokio::sync::watch::channel(false);
        std::sync::Arc::new(Self {
            sender,
            state: std::sync::Mutex::new(CallAbortState { aborted: false, canceller: None }),
        })
    }

    /// Whether the latch has fired.
    pub(crate) fn is_aborted(&self) -> bool {
        match self.state.lock() {
            Ok(state) => state.aborted,
            Err(poisoned) => poisoned.into_inner().aborted,
        }
    }

    /// Waits until the latch fires, returning at once when it already has.
    pub(crate) async fn wait_aborted(&self) {
        let mut receiver = self.sender.subscribe();
        if *receiver.borrow() {
            return;
        }
        let _ = receiver.changed().await;
    }

    /// Attaches the dialog's pending-ask canceller; when the latch has
    /// already fired, withdraws the ask now.
    pub(crate) fn attach(&self, canceller: std::sync::Arc<dyn AskCanceller>) {
        let cancel_now = match self.state.lock() {
            Ok(state) if state.aborted => Some(canceller),
            Ok(mut state) => {
                state.canceller = Some(canceller);
                None
            }
            Err(_) => None,
        };
        if let Some(canceller) = cancel_now {
            canceller.cancel();
        }
    }

    /// Fires the latch: set the abort flag and take the pending dialog ask's
    /// canceller under the state lock, then wake every waiter and withdraw the
    /// ask. The abort flag and canceller are updated before the watch wake, so
    /// a task woken by `wait_aborted` sees `is_aborted() == true`.
    /// `send_replace` updates the watch even with no receivers subscribed. An
    /// answer that the dispatcher already resolved before the withdrawal wins
    /// (first settlement); a later answer finds no pending entry and is
    /// ignored, as the reference's abort listener removes it before the
    /// control_response arrives.
    pub(crate) fn abort(&self) {
        let canceller = match self.state.lock() {
            Ok(mut state) => {
                state.aborted = true;
                state.canceller.take()
            }
            Err(_) => None,
        };
        self.sender.send_replace(true);
        if let Some(canceller) = canceller {
            canceller.cancel();
        }
    }
}

/// The connection's active tool-call set and the settle latches riding it: one
/// critical section keeps the active count and its abort entries consistent,
/// so registering a call and the last call's settle cannot race.
#[derive(Default)]
struct CallSet {
    active: usize,
    aborts: Vec<Arc<AbortEntry>>,
}

/// The most live connection-owned tasks tracked before the oldest is
/// aborted, so tail readers and detached server-request handlers cannot grow
/// the set without bound.
pub(crate) const MAX_CONNECTION_TASKS: usize = 1024;

/// One connection's call-state shared between its in-flight tool calls, its
/// reader and its server-request handlers: how many elicitations are open,
/// when the last one closed (the reference's `transportErrorState`), the
/// in-flight calls a `notifications/progress` resolves by progress token, the
/// tool-call watchdog set a server-request elicitation's abort rides (the
/// reference's `activeCallWatchdogs`), the per-request handler latches (the
/// reference's `_requestHandlerAbortControllers`), and the connection-owned
/// tasks (response-stream tail readers, detached server-request handlers,
/// response-stream elicitations and best-effort notification sends) the client
/// drop aborts.
#[derive(Default)]
pub(crate) struct ConnectionActivity {
    pending_elicitations: AtomicUsize,
    last_elicitation_closed: Mutex<Option<tokio::time::Instant>>,
    watches: Mutex<HashMap<String, Arc<CallActivity>>>,
    call_set: Mutex<CallSet>,
    pending_requests: Mutex<HashMap<String, Arc<AbortEntry>>>,
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
    /// Set by [`Self::close`]: a task tracked afterwards is aborted at once
    /// instead of parked, so a task spawned during teardown cannot outlive the
    /// connection.
    closed: AtomicBool,
    /// Whether this connection's reader already reported a too-deep JSON
    /// payload: one connection's readers report at most one such line through
    /// the host stderr sink, while per-call paths without this claim report
    /// once per payload.
    too_deep_reported: std::sync::atomic::AtomicBool,
    /// Whether this connection's reader already reported a JSON payload the
    /// shared deep-parse worker could not take: one connection's readers
    /// report at most one such line through the host stderr sink, while
    /// per-call paths without this claim report once per payload.
    parser_unavailable_reported: std::sync::atomic::AtomicBool,
}

impl ConnectionActivity {
    /// Claims this connection's one too-deep payload report: true for the
    /// first caller only.
    pub(crate) fn claim_too_deep_report(&self) -> bool {
        !self.too_deep_reported.swap(true, Ordering::SeqCst)
    }

    /// Claims this connection's one parser-unavailable report: true for the
    /// first caller only.
    pub(crate) fn claim_parser_unavailable_report(&self) -> bool {
        !self.parser_unavailable_reported.swap(true, Ordering::SeqCst)
    }

    /// Records a task owned by this connection; finished handles are pruned
    /// first so the list stays bounded to the live tasks, and past
    /// [`MAX_CONNECTION_TASKS`] the oldest live task is aborted at once. A
    /// task tracked after the connection closed is aborted at once.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "taking the join handle consumes it so the task stays detached unless the connection aborts it"
    )]
    pub(crate) fn track_task<T>(&self, handle: tokio::task::JoinHandle<T>) {
        self.track_abort_handle(handle.abort_handle());
    }

    /// [`Self::track_task`] for a caller that keeps the join handle to await
    /// its result: only the abortable handle needs storing.
    pub(crate) fn track_abort_handle(&self, handle: tokio::task::AbortHandle) {
        let mut tasks = match self.tasks.lock() {
            Ok(tasks) => tasks,
            Err(poisoned) => poisoned.into_inner(),
        };
        tasks.retain(|handle| !handle.is_finished());
        if self.closed.load(Ordering::SeqCst) {
            handle.abort();
            return;
        }
        tasks.push(handle);
        if tasks.len() > MAX_CONNECTION_TASKS {
            let excess = tasks.len() - MAX_CONNECTION_TASKS;
            for oldest in tasks.drain(..excess) {
                oldest.abort();
            }
        }
    }

    /// Whether [`Self::close`] has run for this connection.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Marks the connection closed, aborts every pending server request and
    /// aborts every tracked task. The closed flag is stored before the pending
    /// map and the tasks lock, so a close racing a handler claim or a task
    /// tracked concurrently observes it under the same lock and aborts itself
    /// instead of escaping.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.abort_server_requests();
        let mut tasks = match self.tasks.lock() {
            Ok(tasks) => tasks,
            Err(poisoned) => poisoned.into_inner(),
        };
        tasks.retain(|handle| !handle.is_finished());
        for handle in tasks.iter() {
            handle.abort();
        }
        tasks.clear();
    }

    /// Registers one inbound server request's handler latch under its response
    /// key (the reference's `_requestHandlerAbortControllers` entry) and
    /// returns the claim that ties the latch to the handler task's lifetime. A
    /// newer request reusing the key keeps its own latch: an older claim's
    /// drop leaves the newer entry registered. A connection already closed
    /// answers an already-aborted claim at once, so a close landing between a
    /// spawner's `is_closed` check and this claim still withdraws the pending
    /// dialog.
    pub(crate) fn begin_server_request(self: &Arc<Self>, key: &str) -> ServerRequestClaim {
        let entry = AbortEntry::new();
        let mut pending =
            self.pending_requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::SeqCst) {
            entry.abort();
        } else {
            pending.insert(key.to_owned(), Arc::clone(&entry));
        }
        ServerRequestClaim { activity: Arc::clone(self), key: key.to_owned(), entry }
    }

    /// Removes one inbound server request's handler latch when its handler task
    /// ends: only the claim's own entry is removed, so a newer request reusing
    /// the key keeps its own latch. A claim that was never registered because
    /// the connection closed leaves the map alone.
    fn release_server_request(&self, key: &str, entry: &Arc<AbortEntry>) {
        let mut pending =
            self.pending_requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending.get(key).is_some_and(|stored| Arc::ptr_eq(stored, entry)) {
            pending.remove(key);
        }
    }

    /// How many inbound server-request handler latches are registered, used by
    /// tests to wait for a handler task and its claim to finish.
    #[cfg(test)]
    pub(crate) fn pending_server_requests(&self) -> usize {
        self.pending_requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
    }

    /// Aborts one inbound server request's handler latch, withdrawing its
    /// pending dialog ask; the entry stays registered until its handler ends.
    pub(crate) fn cancel_server_request(&self, key: &str) {
        let entry = {
            let pending =
                self.pending_requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.get(key).cloned()
        };
        if let Some(entry) = entry {
            entry.abort();
        }
    }

    /// Aborts every registered inbound server request's handler latch (the
    /// reference's `_onclose` aborting every handler controller): used when
    /// the connection closes or the reader that owned them stops.
    pub(crate) fn abort_server_requests(&self) {
        let entries: Vec<Arc<AbortEntry>> = {
            let mut pending =
                self.pending_requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *pending).into_values().collect()
        };
        for entry in entries {
            entry.abort();
        }
    }

    pub(crate) fn begin_elicitation(&self) {
        self.pending_elicitations.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn end_elicitation(&self) {
        if let Ok(mut closed) = self.last_elicitation_closed.lock() {
            *closed = Some(tokio::time::Instant::now());
        }
        self.pending_elicitations.fetch_sub(1, Ordering::SeqCst);
    }

    pub(crate) fn pending_elicitations(&self) -> usize {
        self.pending_elicitations.load(Ordering::SeqCst)
    }

    pub(crate) fn last_elicitation_closed(&self) -> Option<tokio::time::Instant> {
        self.last_elicitation_closed.lock().ok().and_then(|closed| *closed)
    }

    /// Registers one in-flight call under its progress token; the returned
    /// guard removes it when the call settles or its future is dropped.
    pub(crate) fn watch(self: &Arc<Self>, key: &str, activity: Arc<CallActivity>) -> WatchGuard {
        if let Ok(mut watches) = self.watches.lock() {
            watches.insert(key.to_owned(), activity);
        }
        WatchGuard { connection: Arc::clone(self), key: key.to_owned() }
    }

    /// Registers one active tool call - the reference's `activeCallWatchdogs`
    /// entry - and returns the guard that clears it when the call settles.
    pub(crate) fn call_watchdog(self: &Arc<Self>) -> CallWatchdogGuard {
        let mut call_set = self.call_set.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        call_set.active += 1;
        CallWatchdogGuard { connection: Arc::clone(self) }
    }

    /// Registers an abort watch for an elicitation that rides a tool call
    /// (the reference's `activeCallWatchdogs` set): `Some` when at least one
    /// call is active, flipped when the last active call's watchdog clears.
    /// `None` when no call is active: the elicitation is not settle-cancelled
    /// and waits for its host or hook answer.
    pub(crate) fn call_settle_abort(&self) -> Option<Arc<AbortEntry>> {
        let mut call_set = self.call_set.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if call_set.active == 0 {
            return None;
        }
        let entry = AbortEntry::new();
        call_set.aborts.push(Arc::clone(&entry));
        Some(entry)
    }

    /// One `notifications/progress`: the call owning `progressToken` counts
    /// the notification as activity.
    pub(crate) fn progress(&self, params: &Value) {
        let Some(token) = params.get("progressToken") else {
            return;
        };
        let key = response_key(token);
        let activity = self.watches.lock().ok().and_then(|watches| watches.get(&key).cloned());
        if let Some(activity) = activity {
            activity.touch();
        }
    }
}

/// Holds one inbound server request's handler latch for the lifetime of its
/// handler task: dropping the claim removes the latch from the connection, so
/// the map stays tied to the task that owns the reply (including on abort or
/// eviction). A newer request reusing the id keeps its own latch, and a claim
/// made on a closed connection drops without touching the map.
pub(crate) struct ServerRequestClaim {
    activity: Arc<ConnectionActivity>,
    key: String,
    entry: Arc<AbortEntry>,
}

impl ServerRequestClaim {
    /// The handler latch tied to this claim's lifetime.
    pub(crate) fn entry(&self) -> Arc<AbortEntry> {
        Arc::clone(&self.entry)
    }

    /// Whether the handler latch fired.
    pub(crate) fn is_aborted(&self) -> bool {
        self.entry.is_aborted()
    }
}

impl Drop for ServerRequestClaim {
    fn drop(&mut self) {
        self.activity.release_server_request(&self.key, &self.entry);
    }
}

/// Removes a call's progress watch when the call ends, including on drop.
pub(crate) struct WatchGuard {
    connection: Arc<ConnectionActivity>,
    key: String,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        if let Ok(mut watches) = self.connection.watches.lock() {
            watches.remove(&self.key);
        }
    }
}

/// Clears one active tool call's watchdog and aborts the pending
/// server-request elicitations waiting on the call set when the last call
/// settles.
pub(crate) struct CallWatchdogGuard {
    connection: Arc<ConnectionActivity>,
}

impl Drop for CallWatchdogGuard {
    fn drop(&mut self) {
        let aborts = {
            let mut call_set =
                self.connection.call_set.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            call_set.active -= 1;
            if call_set.active == 0 { std::mem::take(&mut call_set.aborts) } else { Vec::new() }
        };
        for entry in aborts {
            entry.abort();
        }
    }
}

/// One tool call's last-activity baseline: the call start, moved forward by
/// progress notifications and, at a watchdog tick, by elicitations.
pub(crate) struct CallActivity {
    /// The connection's shared call state, which the reader and the
    /// server-request handlers also hold.
    pub(crate) connection: Arc<ConnectionActivity>,
    last_activity: Mutex<tokio::time::Instant>,
    /// The call's hard timeout deadline, once `run_mcp_tool_call` set it.
    deadline: Mutex<Option<tokio::time::Instant>>,
    /// The JSON-RPC id the transport allocated for this call's `tools/call`,
    /// which a timeout's `notifications/cancelled` names; `None` until the
    /// transport starts the request.
    request_id: Mutex<Option<u64>>,
    /// The transport's own cancellation writer, registered when the
    /// transport allocates the request id so the timeout branch posts
    /// `notifications/cancelled` without taking the shared per-server client
    /// lock.
    cancel: Mutex<Option<CancelHandle>>,
    /// The turn that owns this call, when a model-issued tool call set it: a
    /// `tools/list_changed` notice the call's POST response stream carries
    /// queues under this owner.
    notice_owner: Mutex<Option<DeferredToolsOwner>>,
}

impl CallActivity {
    pub(crate) fn new(connection: Arc<ConnectionActivity>) -> Arc<Self> {
        Arc::new(Self {
            connection,
            last_activity: Mutex::new(tokio::time::Instant::now()),
            deadline: Mutex::new(None),
            request_id: Mutex::new(None),
            cancel: Mutex::new(None),
            notice_owner: Mutex::new(None),
        })
    }

    pub(crate) fn set_notice_owner(&self, owner: DeferredToolsOwner) {
        if let Ok(mut notice_owner) = self.notice_owner.lock() {
            *notice_owner = Some(owner);
        }
    }

    pub(crate) fn notice_owner(&self) -> Option<DeferredToolsOwner> {
        self.notice_owner.lock().ok().and_then(|owner| *owner)
    }

    pub(crate) fn touch(&self) {
        self.touch_at(tokio::time::Instant::now());
    }

    pub(crate) fn touch_at(&self, at: tokio::time::Instant) {
        if let Ok(mut last) = self.last_activity.lock() {
            *last = at;
        }
    }

    pub(crate) fn last(&self) -> tokio::time::Instant {
        match self.last_activity.lock() {
            Ok(last) => *last,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    pub(crate) fn set_deadline(&self, at: tokio::time::Instant) {
        if let Ok(mut deadline) = self.deadline.lock() {
            *deadline = Some(at);
        }
    }

    pub(crate) fn deadline(&self) -> Option<tokio::time::Instant> {
        self.deadline.lock().ok().and_then(|deadline| *deadline)
    }

    pub(crate) fn set_request_id(&self, id: u64) {
        if let Ok(mut request_id) = self.request_id.lock() {
            *request_id = Some(id);
        }
    }

    pub(crate) fn request_id(&self) -> Option<u64> {
        self.request_id.lock().ok().and_then(|request_id| *request_id)
    }

    pub(crate) fn set_cancel_handle(&self, handle: CancelHandle) {
        if let Ok(mut cancel) = self.cancel.lock() {
            *cancel = Some(handle);
        }
    }

    pub(crate) fn take_cancel_handle(&self) -> Option<CancelHandle> {
        self.cancel.lock().ok().and_then(|mut cancel| cancel.take())
    }

    /// Clears the round's JSON-RPC id and cancellation handle once the
    /// response settles, so an abort between rounds posts no
    /// `notifications/cancelled` for an already-answered request (the
    /// reference removes its abort listener when the round's promise
    /// settles).
    pub(crate) fn clear_call(&self) {
        if let Ok(mut request_id) = self.request_id.lock() {
            *request_id = None;
        }
        let _ = self.take_cancel_handle();
    }
}

/// The idle watchdog's decision at one tick: an open elicitation on the
/// connection counts as activity now, a close after the baseline counts as
/// that close time, and a silence longer than `idle_ms` aborts with the
/// elapsed seconds (the reference's idle-watchdog logic).
pub(crate) struct IdleWatch {
    activity: Arc<CallActivity>,
    idle_ms: f64,
}

impl IdleWatch {
    pub(crate) fn tick(&self, now: tokio::time::Instant) -> Option<u64> {
        let connection = &self.activity.connection;
        if connection.pending_elicitations() > 0 {
            self.activity.touch_at(now);
        } else if let Some(closed) = connection.last_elicitation_closed()
            && closed > self.activity.last()
        {
            self.activity.touch_at(closed);
        }
        let elapsed = now.checked_duration_since(self.activity.last()).unwrap_or_default();
        if elapsed.as_secs_f64() * 1000.0 > self.idle_ms { Some(elapsed.as_secs()) } else { None }
    }
}

/// The bound on the timeout branch's `notifications/cancelled` send: the call
/// has already timed out, so a stalled transport must not delay its sentence
/// indefinitely.
pub(crate) const TIMEOUT_CANCEL_BOUND: Duration = Duration::from_secs(2);

/// The reference's `notifications/cancelled` reason for a per-call timeout:
/// the reference SDK request-timeout error stringified.
pub(crate) const TIMEOUT_CANCEL_REASON: &str = "SdkError: Request timed out";

/// The reference's reason when a `control_cancel_request` aborts the call:
/// the `DOMException("remote-cancel", "AbortError")` the controller aborts
/// with, stringified.
pub(crate) const CLIENT_CANCEL_REASON: &str = "AbortError: remote-cancel";

/// The reference's reason for a silenced call (the host's control channel
/// closed or a duplicate request id): the default
/// `AbortController.abort()` `DOMException`, stringified (measured on 2.1.280
/// with Bun).
pub(crate) const SILENCED_CANCEL_REASON: &str = "AbortError: The operation was aborted.";

/// The cancellation reason an abort of the control request carries.
pub(crate) fn abort_cancel_reason(reason: AbortReason) -> &'static str {
    match reason {
        AbortReason::Cancelled => CLIENT_CANCEL_REASON,
        AbortReason::Silenced => SILENCED_CANCEL_REASON,
    }
}

/// Sleeps until `deadline` when one is set, or stays pending forever.
pub(crate) async fn sleep_until_deadline(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

/// Resolves with the abort reason when the handle is set and aborted, or
/// stays pending forever without one.
pub(crate) async fn abort_wake(abort: Option<&AbortHandle>) -> AbortReason {
    match abort {
        Some(handle) => handle.aborted().await,
        None => std::future::pending::<AbortReason>().await,
    }
}

/// The first stop that fired for one request. The reference's staged timer
/// races the client's abort signal, and whoever fires first wins: a timer
/// that observes an already-aborted signal never sets its timeout flag, and
/// a timer that fired first stays the timeout even if a cancel lands later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StagedStop {
    Timeout,
    Abort(AbortReason),
}

/// Request-scoped stop signal shared by the call and its URL-elicitation
/// step: latches the first stop, wakes waiters without a lost race, answers
/// an already-set abort or an expired deadline from that same latch, and
/// owns the request's hook-cancel signal.
#[derive(Clone)]
pub(crate) struct StagedStopSignal {
    stop: Arc<Mutex<Option<StagedStop>>>,
    notify: Arc<tokio::sync::Notify>,
    pub(crate) abort: Option<AbortHandle>,
    deadline: Option<tokio::time::Instant>,
    /// The request's hook-cancel signal: every hook the request runs shares
    /// it, so a later abort or deadline still reaches a hook that backgrounded
    /// itself out of its event await.
    hook_cancel: HookCancel,
}

impl StagedStopSignal {
    pub(crate) fn new(abort: Option<AbortHandle>, deadline: Option<tokio::time::Instant>) -> Self {
        Self {
            stop: Arc::new(Mutex::new(None)),
            notify: Arc::new(tokio::sync::Notify::new()),
            abort,
            deadline,
            hook_cancel: HookCancel::new(),
        }
    }

    /// The request's hook-cancel signal.
    pub(crate) fn cancel(&self) -> HookCancel {
        self.hook_cancel.clone()
    }

    /// Whether the request has stopped, recording an already-set abort or an
    /// expired deadline in the latch.
    pub(crate) fn is_stopped(&self) -> bool {
        self.poll_stop().is_some()
    }

    /// Spawns the task that fires the request's hook-cancel signal on its
    /// first stop; the guard aborts it when the request ends.
    pub(crate) fn monitor(&self) -> HookCancelMonitor {
        let signal = self.clone();
        let stop = self.clone();
        HookCancelMonitor {
            task: tokio::spawn(async move {
                signal.stopped().await;
                signal.cancel().fire();
            }),
            stop,
        }
    }

    /// The latched stop; unset until the first stop fires.
    pub(crate) fn current(&self) -> Option<StagedStop> {
        *self.stop.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The request's deadline, when it carries one.
    pub(crate) fn deadline(&self) -> Option<tokio::time::Instant> {
        self.deadline
    }

    /// The abort reason once the request's abort signal is set.
    pub(crate) fn abort_reason(&self) -> Option<AbortReason> {
        self.abort.as_ref().and_then(AbortHandle::reason)
    }

    /// Records an abort, first-wins: a latched timeout stays. The request's
    /// hook-cancel signal fires in the same step, so a stop that lands on a
    /// path which never polls the monitor task still reaches a running hook.
    pub(crate) fn record_abort(&self, reason: AbortReason) {
        let mut latch = match self.stop.lock() {
            Ok(latch) => latch,
            Err(poisoned) => poisoned.into_inner(),
        };
        if latch.is_none() {
            *latch = Some(StagedStop::Abort(reason));
            drop(latch);
            self.notify.notify_waiters();
            self.cancel().fire();
        }
    }

    /// Records the timer's stop, first-wins: the reference's timer callback
    /// returns without setting its timeout flag when the signal is already
    /// aborted, so an abort that crossed the deadline answers cancelled.
    pub(crate) fn record_timeout(&self) {
        if let Some(reason) = self.abort_reason() {
            self.record_abort(reason);
            return;
        }
        let mut latch = match self.stop.lock() {
            Ok(latch) => latch,
            Err(poisoned) => poisoned.into_inner(),
        };
        if latch.is_none() {
            *latch = Some(StagedStop::Timeout);
            drop(latch);
            self.notify.notify_waiters();
            self.cancel().fire();
        }
    }

    /// The stop once one has fired, without waiting: reads the latch, then
    /// records an already-set abort or an expired deadline. An abort already
    /// applied wins over a deadline that passed, as the reference's timer
    /// callback returns when the signal is already aborted.
    pub(crate) fn poll_stop(&self) -> Option<StagedStop> {
        if let Some(stop) = self.current() {
            return Some(stop);
        }
        if let Some(reason) = self.abort_reason() {
            return Some(self.latch_abort(reason));
        }
        if self.deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            self.record_timeout();
            return self.current();
        }
        None
    }

    /// Records an abort from the request's abort watch and returns the
    /// latched stop: a stop that latched first (a timeout or a silenced
    /// abort) stays, otherwise the fresh abort is recorded and returned.
    pub(crate) fn latch_abort(&self, reason: AbortReason) -> StagedStop {
        self.record_abort(reason);
        self.current().unwrap_or(StagedStop::Abort(reason))
    }

    /// Resolves with the first stop that fires: the latched stop, an
    /// already-set abort or an expired deadline, otherwise the next abort
    /// signal, deadline or latch notification.
    pub(crate) async fn stopped(&self) -> StagedStop {
        loop {
            if let Some(stop) = self.poll_stop() {
                return stop;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // Arm the notification before re-checking, so a stop recorded
            // between the poll and the await cannot be lost.
            notified.as_mut().enable();
            if let Some(stop) = self.poll_stop() {
                return stop;
            }
            tokio::select! {
                () = &mut notified => {}
                reason = abort_wake(self.abort.as_ref()) => {
                    return self.latch_abort(reason);
                }
                () = sleep_until_deadline(self.deadline) => {
                    self.record_timeout();
                }
            }
        }
    }
}

/// The error a stopped check answers before any call activity exists: the
/// staged timeout or the client's cancelled sentence.
pub(crate) fn staged_stop_error(stop: StagedStop, server: &str) -> ToolCallError {
    match stop {
        StagedStop::Timeout => ToolCallError::staged_timeout(),
        StagedStop::Abort(_) => ToolCallError::aborted(cancelled_message(server)),
    }
}

/// The reference's `mcp_call` cancellation sentence: the client cancelled the
/// request before the tool answered.
pub(crate) fn cancelled_message(server: &str) -> String {
    format!("mcp_call cancelled by client: {}", control_sanitize(server))
}

/// The reference's timestamp parser: `Date.parse` of a timestamp matching its
/// ISO-like pattern, or `None` where JS yields `NaN`. The pattern accepts a `T`, `t` or
/// space separator, fractional seconds and a `Z`/`z` or `+HH:MM`/`+HHMM` zone;
/// an out-of-range clock part is `NaN`, while a day past its month overflows
/// into the following month as JS `MakeDay` does.
pub(crate) fn parse_expires_at_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = bytes.get(range)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = digits(0..4)?;
    let month = digits(5..7)?;
    let day = digits(8..10)?;
    let hour = digits(11..13)?;
    let minute = digits(14..16)?;
    let second = digits(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut index = 19;
    let mut millis = 0i64;
    let mut extra_fraction_nonzero = false;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start {
            return None;
        }
        let fraction = &bytes[start..index];
        for (position, byte) in fraction.iter().enumerate() {
            let digit = i64::from(byte - b'0');
            if position < 3 {
                millis = millis * 10 + digit;
            } else if digit != 0 {
                // JS `Date.parse` rejects an hour-24 midnight with any
                // non-zero digit past the first three fractional places.
                extra_fraction_nonzero = true;
            }
        }
        for _ in fraction.len()..3 {
            millis *= 10;
        }
    }
    let (offset_ms, zone_len) = match bytes.get(index) {
        Some(b'Z' | b'z') => (0i64, 1),
        Some(sign @ (b'+' | b'-')) => {
            let sign = if *sign == b'-' { -1 } else { 1 };
            let hour_start = index + 1;
            let offset_hour = digits(hour_start..hour_start + 2)?;
            let (offset_minute, end) = if bytes.get(hour_start + 2) == Some(&b':') {
                (digits(hour_start + 3..hour_start + 5)?, hour_start + 5)
            } else {
                (digits(hour_start + 2..hour_start + 4)?, hour_start + 4)
            };
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            (sign * (offset_hour * 60 + offset_minute) * 60_000, end - index)
        }
        _ => return None,
    };
    if index + zone_len != bytes.len() {
        return None;
    }
    if hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    if hour == 24 && (minute != 0 || second != 0 || millis != 0 || extra_fraction_nonzero) {
        return None;
    }
    let days = days_from_civil(year, month, 1) + (day - 1);
    Some(
        days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1000 + millis - offset_ms,
    )
}

/// Days from 1970-01-01 for a proleptic Gregorian civil date (`month` 1..=12);
/// the caller carries any day overflow past the month by adding to the
/// month's first day, matching JS `MakeDay`.
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month_shift = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * month_shift + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The `mcp_call` connect-wait deadline the reference computes:
/// `min(now + 30 s, expires_at)` with an unparseable or past `expires_at`
/// clamping to now (the timestamp parser yields `NaN` and `Math.min` picks `now`).
pub fn mcp_call_connect_deadline(expires_at: Option<&str>) -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    let Some(expires_at) = expires_at else {
        return now + Duration::from_secs(30);
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX));
    let Some(expires_ms) = parse_expires_at_ms(expires_at) else {
        return now;
    };
    let remaining =
        u64::try_from(expires_ms.saturating_sub(now_ms).clamp(0, 30_000)).unwrap_or_default();
    now + Duration::from_millis(remaining)
}

/// Sends the reference's `notifications/cancelled` for a timed-out or
/// client-cancelled call through the connection's own cancellation handle on
/// a detached task, as the reference's unawaited transport send does: the
/// caller returns at once and the bounded send survives the caller's future
/// being dropped. The call future must already be dropped so a transport
/// that awaits its round trip under the client lock (ws) releases that lock
/// before the notification.
pub(crate) fn send_cancelled_notification(activity: &CallActivity, reason: &'static str) {
    if let Some(handle) = activity.take_cancel_handle()
        && let Some(request_id) = activity.request_id()
    {
        let deadline = tokio::time::Instant::now() + TIMEOUT_CANCEL_BOUND;
        tokio::spawn(async move {
            let _ =
                tokio::time::timeout_at(deadline, handle.send(request_id, reason, deadline)).await;
        });
    }
}

/// How one `run_mcp_tool_call` select ended.
pub(crate) enum CallEnd {
    Finished(Result<Value, ToolCallError>),
    Timeout,
    Aborted(AbortReason),
}

/// Runs one MCP tool call under the reference's per-call timeout, 30 s
/// idle-watchdog tick and an optional client abort: a call that outlives its
/// timeout sends the reference's `notifications/cancelled` and answers the
/// timeout sentence, one silent past the idle window at a tick answers the
/// idle sentence, and one aborted by the client sends the same cancellation
/// and answers the cancelled sentence. An abort already set before the call
/// starts answers the cancelled sentence without polling the call future or
/// sending a notification: nothing was ever sent. `abort` is `None` on the
/// model-facing turn path.
pub(crate) async fn run_mcp_tool_call<F>(
    host: &Host,
    server: &str,
    tool: &str,
    transport: &Transport,
    server_timeout: Option<f64>,
    activity: Arc<CallActivity>,
    abort: Option<AbortHandle>,
    call: F,
) -> Result<Value, ToolCallError>
where
    F: std::future::Future<Output = Result<Value, ToolCallError>> + Send,
{
    if abort.as_ref().is_some_and(AbortHandle::is_aborted) {
        return Err(ToolCallError::aborted(cancelled_message(server)));
    }
    let timeout_ms = tool_call_timeout_ms(host, server_timeout);
    let idle_ms = tool_idle_window_ms(host, transport, server_timeout, timeout_ms);
    let started = activity.last();
    let timeout_at = started + millis_duration(timeout_ms);
    activity.set_deadline(timeout_at);
    // Erase the caller's future type so the host's own future chain stays
    // shallow enough for the engine's `Send` recursion limit.
    let mut call: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Value, ToolCallError>> + Send + '_>,
    > = Box::pin(call);
    // Biased so the timeout branch answers the reference's timeout sentence
    // when a detached wait carries the same deadline, and a ready result
    // still beats a same-poll abort.
    let timeout = tokio::time::sleep_until(timeout_at);
    tokio::pin!(timeout);
    let aborted = async move {
        match abort {
            Some(handle) => handle.aborted().await,
            None => std::future::pending::<AbortReason>().await,
        }
    };
    tokio::pin!(aborted);
    let end = if idle_ms <= 0.0 {
        tokio::select! {
            biased;
            () = &mut timeout => CallEnd::Timeout,
            result = &mut call => CallEnd::Finished(result),
            reason = &mut aborted => CallEnd::Aborted(reason),
        }
    } else {
        let mut ticks =
            tokio::time::interval_at(started + Duration::from_secs(30), Duration::from_secs(30));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let watch = IdleWatch { activity: Arc::clone(&activity), idle_ms };
        loop {
            tokio::select! {
                biased;
                () = &mut timeout => break CallEnd::Timeout,
                result = &mut call => break CallEnd::Finished(result),
                reason = &mut aborted => break CallEnd::Aborted(reason),
                _ = ticks.tick() => {
                    if let Some(seconds) = watch.tick(tokio::time::Instant::now()) {
                        return Err(ToolCallError::message(tool_idle_timeout_sentence(
                            server, tool, seconds,
                        )));
                    }
                }
            }
        }
    };
    match end {
        CallEnd::Finished(result) => {
            activity.clear_call();
            result
        }
        CallEnd::Timeout => {
            drop(call);
            send_cancelled_notification(&activity, TIMEOUT_CANCEL_REASON);
            Err(ToolCallError::message(tool_timeout_sentence(server, tool, timeout_ms)))
        }
        CallEnd::Aborted(reason) => {
            drop(call);
            send_cancelled_notification(&activity, abort_cancel_reason(reason));
            Err(ToolCallError::aborted(cancelled_message(server)))
        }
    }
}
