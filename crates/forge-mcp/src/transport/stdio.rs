//! The stdio MCP transport: spawning a server child in its own process group
//! and closing it on drop, the reader task that answers legacy server
//! requests and routes responses by id, and the result-schema validation the
//! tool and prompt paths share.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};

use crate::call::{CallActivity, ConnectionActivity, ServerRequestClaim};
use crate::client::{
    CancelHandle, Client, DecodedModernResult, InputRequiredError, InputRequiredReplay,
    PendingToolCall, call_params_with_replay, decode_modern_input_required_result,
    stdio_cancel_handle,
};
use crate::config::{
    CLIENT_INFO, DISCOVER_PROBE_ID, DISCOVER_VERSION, MCP_TIMEOUT_SENTENCE, PROTOCOL_VERSION,
    connect_budget, modern_protocol,
};
use crate::control::staged::CONTROL_RESOURCE_MAX_CHARS;
use crate::elicitation::{
    PendingRequestAbortGuard, cancel_server_request_notification, elicitation_complete,
    spawn_answer_server_request_stdio,
};
use crate::host::Host;
use crate::list::{
    fetch_resource_rows, list_all_walk, list_modern_tools_checked, list_walk_checked,
};
use crate::skills::parse_skill_read_text;
use crate::support::{
    DeepJson, ParseFailure, clone_deep, json_pretty, json_text, parse_json_checked, utf16_len,
};
use crate::tools::{ToolsChanged, capability_advertised, tools_capability_advertised};
use crate::transport::remote::{AbortOnDrop, MAX_SSE_BUFFER, RemoteKind, SharedCell, until};
use crate::transport::schema::{
    CompiledOutputSchema, ListPageFailure, ModernListings, classify_probe_message, envelope_meta,
    enveloped_params, initialize_result_failure, modern_server_info, output_validator_for_tool,
};
use crate::transport::stream::message_union_dump;
use crate::transport::{
    ConnectionStatus, Handshake, NegotiatedEra, Negotiation, report_json_parser_unavailable_for,
    report_json_too_deep_for,
};

/// Kills the helper's process group and reaps the shell. The group is the
/// shell's own (`process_group(0)`), so a helper's children die with it
/// instead of reparenting to launchd. The pid is the one captured at spawn:
/// `Child::id()` answers `None` once the child has been polled to
/// completion, which would make the group kill a silent no-op. The guard's
/// pid is retired here, after the reap, so every failure arm that reaps
/// through this call leaves nothing for a later group signal to aim at.
pub(crate) async fn kill_helper_group(group: &mut GroupGuard) {
    // A pid of zero would address this process's own group, so an unknown pid
    // skips the group signal.
    if group.pid != 0 {
        signal_group(group.pid);
    }
    if let Some(child) = group.child.as_mut() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    group.mark_reaped();
}

/// The pid as a `rustix` process id: a zero or out-of-range value names no
/// process.
fn raw_pid(pid: u32) -> Option<rustix::process::Pid> {
    i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw)
}

/// Signals the child's process group. The pre-reap call sites run while the
/// leader is unreaped, so a zombie keeps the pid allocated and the group id
/// cannot name a stranger; the non-zero-exit arm calls it immediately after
/// the reap, where a backgrounded child keeps the group id allocated.
pub(crate) fn signal_group(pid: u32) {
    if pid != 0
        && let Some(pgrp) = raw_pid(pid)
    {
        let _ = rustix::process::kill_process_group(pgrp, rustix::process::Signal::KILL);
    }
}

/// Sends `signal` to the process leader named by `pid`. A zero or out-of-range
/// pid names no process.
fn kill_process(pid: u32, signal: rustix::process::Signal) {
    if pid != 0
        && let Some(leader) = raw_pid(pid)
    {
        let _ = rustix::process::kill_process(leader, signal);
    }
}

/// Owns a spawned child that leads its own process group. While armed, Drop
/// closes the child: a connected MCP server runs the reference's SIGINT-then-
/// wait close ladder (its first rung signalled synchronously, the remaining
/// windows on a tracked close thread), and any other child gets the silent
/// process-group kill: a future dropped mid-flight (the whole-connect budget)
/// cannot leak the shell or its subtree, and a dropped never-connected stdio
/// client takes its grandchildren with it. `disarm` keeps a clean helper
/// exit's group, which the reference leaves alone.
pub(crate) struct GroupGuard {
    pid: u32,
    pub(crate) child: Option<tokio::process::Child>,
    armed: bool,
    /// The MCP server this guard fronts, when its close follows the
    /// reference's SIGINT-then-wait protocol; the helper guard has none.
    server: Option<String>,
}

impl GroupGuard {
    pub(crate) fn new(pid: u32, child: tokio::process::Child) -> Self {
        Self { pid, child: Some(child), armed: true, server: None }
    }

    /// Marks a stdio client's guard connected: its drop then runs the
    /// reference's close. A guard whose handshake never completed keeps the
    /// silent group kill (measured 2026-11-26: a timed-out connect closes
    /// nothing).
    pub(crate) fn mark_connected(&mut self, server: &str) {
        self.server = Some(server.to_owned());
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }

    /// Whether this guard fronts a server whose handshake completed, so its
    /// close runs the reference's signal ladder rather than the silent group
    /// kill.
    fn is_connected(&self) -> bool {
        self.server.is_some()
    }

    /// The leader has been reaped: its pid is free for reuse, so a later
    /// group signal could name a stranger. `kill_helper_group` then skips its
    /// group signal and only reaps the (dead) child; an arm that must still
    /// reach a backgrounded child signals the spawn-captured pid itself
    /// before calling it.
    pub(crate) fn mark_reaped(&mut self) {
        self.pid = 0;
    }

    /// Tears the child down without the reference's close ladder: signals its
    /// process group, starts the direct kill, retires the pid, and hands the
    /// killed child to tokio's orphan queue for reaping.
    pub(crate) fn fail_now(&mut self) {
        let leader_live = self.child.as_ref().is_some_and(|child| child.id().is_some());
        if leader_live {
            signal_group(self.pid);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        // The child is only handed to tokio's orphan queue here, not reaped,
        // so retire the pid explicitly: the group was signalled before this
        // clear, and a later group signal could otherwise name a reused pid.
        self.pid = 0;
        self.disarm();
    }

    /// Waits for the guard's child. A guard whose child was already handed to
    /// the close thread reports an error instead of panicking.
    pub(crate) async fn wait_child(&mut self) -> std::io::Result<std::process::ExitStatus> {
        match self.child.as_mut() {
            Some(child) => child.wait().await,
            None => Err(std::io::Error::other("stdio child is not held")),
        }
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // The child id is None once a leader has been polled to completion:
        // its pid is free for reuse, so nothing may be signalled.
        let leader_live = self.child.as_ref().is_some_and(|child| child.id().is_some());
        if self.server.take().is_some() {
            // A connected stdio server closes through the reference's signal
            // ladder, whose first rung is SIGINT to the leader only. Send it
            // here so it is delivered even if the process would exit as soon
            // as the drop returns, then hand the remaining windows to the
            // tracked close thread so the drop never blocks.
            if leader_live {
                kill_process(self.pid, rustix::process::Signal::INT);
            }
            let pid = if leader_live { self.pid } else { 0 };
            if let Some(child) = self.child.take() {
                spawn_close_thread(StdioCloseJob { pid, child });
            }
            return;
        }
        // A never-connected guard closes silently: signal the process group
        // and start the kill synchronously, so a timed-out connect leaves
        // nothing behind. The group signal reaches the child's descendants.
        if leader_live {
            signal_group(self.pid);
        }
        if let Some(child) = self.child.as_mut() {
            // A plain kill_on_drop only reaches the direct child; this reaches
            // a still-running leader too. Tokio's orphan queue reaps it.
            let _ = child.start_kill();
        }
    }
}

/// The close threads spawned by dropped connected stdio guards: a bounded
/// registry so host teardown can join their wait ladders with a bounded wait.
const MAX_TRACKED_CLOSE_THREADS: usize = 64;

fn close_threads() -> &'static std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> {
    static WORKERS: OnceLock<std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>> = OnceLock::new();
    WORKERS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn track_close_thread(thread: std::thread::JoinHandle<()>) {
    let mut threads = close_threads().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    threads.retain(|thread| !thread.is_finished());
    if threads.len() >= MAX_TRACKED_CLOSE_THREADS {
        // The oldest thread was already signalled before its thread started
        // and finishes its bounded wait on its own; detaching it keeps the
        // drop path non-blocking and the registry bounded.
        threads.remove(0);
    }
    threads.push(thread);
}

/// Joins the tracked close threads, waiting at most `wait` for them to
/// finish. A thread still running at the deadline is left to finish its
/// bounded wait on its own.
pub(crate) fn join_close_threads(wait: Duration) {
    let deadline = std::time::Instant::now() + wait;
    loop {
        let finished: Vec<std::thread::JoinHandle<()>> = {
            let mut threads =
                close_threads().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut finished = Vec::new();
            let mut running = Vec::new();
            for thread in threads.drain(..) {
                if thread.is_finished() {
                    finished.push(thread);
                } else {
                    running.push(thread);
                }
            }
            *threads = running;
            finished
        };
        for thread in finished {
            let _ = thread.join();
        }
        let empty = match close_threads().lock() {
            Ok(threads) => threads.is_empty(),
            Err(_) => true,
        };
        if empty || std::time::Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Runs the reference's stdio close ladder on a tracked close thread so the
/// drop that starts it never blocks the caller. The connected guard has
/// already sent SIGINT to the leader; a failed thread spawn must not run the
/// ladder inline in Drop, so the child and its process group are SIGKILLed
/// non-blockingly and tokio's orphan queue reaps the child.
fn spawn_close_thread(job: StdioCloseJob) {
    let shared = std::sync::Arc::new(std::sync::Mutex::new(Some(job)));
    let thread = std::sync::Arc::clone(&shared);
    let spawned = std::thread::Builder::new().name("mcp-stdio-close".to_owned()).spawn(move || {
        let job = thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(job) = job {
            job.run();
        }
    });
    if let Ok(thread) = spawned {
        track_close_thread(thread);
    } else {
        let job = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(mut job) = job {
            job.force_kill();
        }
    }
}

/// The reference's stdio close (measured 2026-11-26): SIGINT and a 100 ms
/// wait, then SIGTERM with a 400 ms wait, then SIGKILL; ~50 ms later unless
/// the process had to be SIGKILLed. The connected guard's Drop has already
/// sent the SIGINT rung synchronously, so this waits out that window and
/// sends the remaining signals. The pid stays beside the child so the group
/// SIGKILL can still address the group once the child id is gone.
struct StdioCloseJob {
    pid: u32,
    child: tokio::process::Child,
}

impl StdioCloseJob {
    fn run(mut self) {
        const SIGINT_WAIT: Duration = Duration::from_millis(100);
        const SIGTERM_WAIT: Duration = Duration::from_millis(400);
        const SIGKILL_WAIT: Duration = Duration::from_millis(100);
        let mut clean = self.wait_exit(SIGINT_WAIT);
        if !clean {
            clean = self.signal_and_wait(rustix::process::Signal::TERM, SIGTERM_WAIT);
            if !clean {
                self.force_kill();
                let _ = self.wait_exit(SIGKILL_WAIT);
            }
        }
        if clean {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Sends `signal` to the leader, then polls the child for `window`; true
    /// when it exited.
    fn signal_and_wait(&mut self, signal: rustix::process::Signal, window: Duration) -> bool {
        if self.pid == 0 {
            return true;
        }
        kill_process(self.pid, signal);
        self.wait_exit(window)
    }

    /// The final rung: SIGKILL the leader and its process group, then start
    /// the child's own kill. Also the non-blocking fallback when the close
    /// thread could not start, so a child that already got SIGINT leaves no
    /// orphan behind.
    fn force_kill(&mut self) {
        kill_process(self.pid, rustix::process::Signal::KILL);
        if let Some(leader) = raw_pid(self.pid) {
            let _ = rustix::process::kill_process_group(leader, rustix::process::Signal::KILL);
        }
        let _ = self.child.start_kill();
    }

    fn wait_exit(&mut self, window: Duration) -> bool {
        let deadline = std::time::Instant::now() + window;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return true,
                Ok(None) => {}
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A stdio spawn failure as the reference reports it: it names the transport,
/// not the command path (`ENOENT: ..., posix_spawn 'stdio'`; measured 2.1.280
/// for a missing command, a non-executable file and an ENOTDIR parent).
pub(crate) fn spawn_error(error: &std::io::Error) -> String {
    let (code, message) = match error.raw_os_error() {
        Some(libc::ENOENT) => ("ENOENT", "no such file or directory"),
        Some(libc::EACCES) => ("EACCES", "permission denied"),
        Some(libc::EPERM) => ("EPERM", "operation not permitted"),
        Some(libc::ENOTDIR) => ("ENOTDIR", "not a directory"),
        Some(libc::ENOEXEC) => ("ENOEXEC", "exec format error"),
        Some(libc::ELOOP) => ("ELOOP", "too many symbolic links encountered"),
        Some(libc::ENAMETOOLONG) => ("ENAMETOOLONG", "name too long"),
        _ => return error.to_string(),
    };
    format!("{code}: {message}, posix_spawn 'stdio'")
}

/// A stdio MCP client whose reader owns the server's stdout for the whole
/// connection, so a legacy-era server-initiated request is answered when it
/// arrives rather than only while one of the client's own requests is in
/// flight; while the modern-era `server/discover` probe is in flight or once
/// the modern era is negotiated, it is dropped silently (the reference's
/// probe wrapper and `_shouldDropInbound`).
pub(crate) struct StdioClient {
    /// Aborts the reader before the group guard's close protocol runs.
    reader: AbortOnDrop<()>,
    /// The server's own process group: dropping the client signals the group,
    /// so a server's grandchildren die with it (a plain kill_on_drop reaches
    /// only the direct child). Shared with the teardown handle, while the
    /// client's Drop takes the guard out so its own close protocol runs when
    /// the client drops rather than when the last teardown clone drops.
    group: std::sync::Arc<std::sync::Mutex<Option<GroupGuard>>>,
    /// Shared with the reader, which answers legacy-era server requests on the
    /// same pipe (a modern-era one is dropped with no reply).
    stdin: std::sync::Arc<tokio::sync::Mutex<ChildStdin>>,
    /// Responses the reader forwards, keyed by JSON-RPC id so several calls
    /// may be in flight at once; notifications and server requests never
    /// reach this router.
    router: std::sync::Arc<ResponseRouter>,
    /// The connection's shared call state, updated by progress notifications
    /// and elicitation handlers.
    pub(crate) activity: std::sync::Arc<ConnectionActivity>,
    /// The connection's shared teardown handle.
    teardown: StdioTeardown,
    pub(crate) next_id: u64,
    /// The negotiated protocol version once the modern era is adopted; unset
    /// on the legacy handshake, whose every request carries no envelope.
    /// Shared with the reader so a modern-era server request is dropped with
    /// no reply (the reference's `_shouldDropInbound`).
    pub(crate) protocol: SharedCell<Option<String>>,
    /// Set while the modern-era `server/discover` probe is in flight; the
    /// reader drops inbound server requests until the era is decided.
    probing: SharedCell<bool>,
    /// The config key, which the elicitation hook input names.
    server: String,
    /// This connection's tools-changed forwarding state, advertised from the
    /// handshake capability and shared with its reader.
    pub(crate) tools_changed: Option<ToolsChanged>,
    /// The newest `tools/list` entries while the connection is modern: the
    /// modern call-time output-schema validation reads them.
    pub(crate) tools_listing: Vec<Value>,
    /// The host seam the probe budget's settings read arrives through.
    host: Host,
}

/// A clonable, idempotent teardown of one stdio connection: closing its
/// router with the transport close sentence, aborting its reader, closing the
/// child's process group through the reference's close ladder for a connected
/// server or the silent group kill for a never-connected one, and closing the
/// shared activity. The client's write path and the reader's server-request
/// reply path share it so any failure that leaves the pipe in an unknown
/// state tears the whole connection down and the connection state matches
/// reality.
#[derive(Clone)]
pub(crate) struct StdioTeardown {
    router: std::sync::Arc<ResponseRouter>,
    /// Filled once the reader task is spawned; the reader waits for that
    /// registration before it starts reading, so every teardown after the
    /// client is built aborts it.
    reader: std::sync::Arc<std::sync::OnceLock<tokio::task::AbortHandle>>,
    group: std::sync::Arc<std::sync::Mutex<Option<GroupGuard>>>,
    activity: std::sync::Arc<ConnectionActivity>,
}

impl StdioTeardown {
    pub(crate) fn tear_down(&self) {
        self.activity.abort_server_requests();
        self.router.close("Connection closed");
        if let Some(reader) = self.reader.get() {
            reader.abort();
        }
        let group = self.group.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(mut group) = group {
            if group.is_connected() {
                // Dropping a connected guard sends SIGINT to the leader and
                // hands the wait ladder to the close thread, the same close
                // protocol a client drop runs.
                drop(group);
            } else {
                group.fail_now();
            }
        }
        self.activity.close();
    }
}

/// Tears down a connection through its teardown handle when it has one, and
/// closes only the shared activity for a raw write test with no client-owned
/// transport pieces.
fn tear_down_connection(
    activity: &std::sync::Arc<ConnectionActivity>,
    teardown: Option<&StdioTeardown>,
) {
    match teardown {
        Some(teardown) => teardown.tear_down(),
        None => activity.close(),
    }
}

/// Whether `deadline` has already passed: a request that arrives at an expired
/// deadline times out without touching the connection, since nothing of it
/// was ever written.
fn deadline_expired(deadline: Option<tokio::time::Instant>) -> bool {
    deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
}

impl Drop for StdioClient {
    /// A dropped client ends its connection: the group guard is taken first,
    /// before the shared activity is closed (which aborts tracked tasks) and
    /// before a concurrent teardown can claim it, so the guard's own Drop
    /// runs in the client's drop - the reference close ladder for a connected
    /// server, the silent group kill for a never-connected one. The reader is
    /// then aborted, and the guard dropped last.
    fn drop(&mut self) {
        // Take the group guard out first, before closing the activity and
        // before a concurrent handler or write-task teardown could claim it,
        // so its own Drop runs now, not when the last teardown clone is
        // dropped: the close ladder for a connected guard, the silent group
        // kill for a never-connected one. A teardown that claims the guard
        // first runs the same Drop for a connected guard, or fail_now for a
        // never-connected one.
        let group = self.group.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        self.activity.close();
        self.reader.abort();
        drop(group);
    }
}

#[cfg(test)]
impl StdioClient {
    /// Whether the reader task has stopped.
    pub(crate) fn reader_is_stopped(&self) -> bool {
        self.reader.is_finished()
    }

    /// The cancellation handle for this connection's current protocol state,
    /// mirroring the handle registered on a call's activity.
    pub(crate) fn test_cancel_handle(&self) -> CancelHandle {
        self.cancel_handle_for()
    }

    /// The connection's shared stdin writer, for asserting a timed-out write
    /// released its guard.
    pub(crate) fn test_stdin(&self) -> std::sync::Arc<tokio::sync::Mutex<ChildStdin>> {
        std::sync::Arc::clone(&self.stdin)
    }
}

/// One line the stdio reader forwards to the request path.
pub(crate) enum Incoming {
    /// A response message, carrying the id that settles a request.
    Message(Value),
    /// A message that failed the JSON-RPC union and carried this numeric id:
    /// the request awaiting it never settles, and a later valid answer for the
    /// id does not settle it either (measured 2026-11-25).
    Poison(u64),
    /// The reader stopped with an error (a line over the cap, or a read
    /// failure), which the waiting request reports as its own.
    Closed(String),
}

/// The id-keyed pending-response router for a connection whose reader runs in
/// its own task. Responses are buffered until their waiter takes them, so a
/// request may be written before its waiter starts and several requests may
/// be in flight at once: the reference's MCP client settles concurrent calls
/// over one connection by JSON-RPC id. A poisoned id never settles (the
/// reader drops a malformed response line), and a closed connection answers
/// every waiter with no buffered response by its close sentence.
pub(crate) struct ResponseRouter {
    state: std::sync::Mutex<ResponseRouterState>,
    notify: tokio::sync::Notify,
}

struct ResponseRouterState {
    events: VecDeque<RouterEvent>,
    poisoned: HashSet<String>,
    /// The poisoned ids in insertion order, so the oldest can be evicted once
    /// the set reaches [`MAX_POISONED_IDS`].
    poisoned_order: VecDeque<String>,
    closed: Option<String>,
}

enum RouterEvent {
    Message(String, Value),
    Poison(String),
}

/// The most unclaimed events held before the oldest is dropped, so a server
/// flooding answers nobody awaits cannot grow the buffer without bound.
pub(crate) const MAX_ROUTER_EVENTS: usize = 4096;

/// The most poisoned ids remembered; past this the oldest id is forgotten so
/// a long-lived connection cannot grow the set without bound.
pub(crate) const MAX_POISONED_IDS: usize = MAX_ROUTER_EVENTS;

impl ResponseRouter {
    pub(crate) fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(ResponseRouterState {
                events: VecDeque::new(),
                poisoned: HashSet::new(),
                poisoned_order: VecDeque::new(),
                closed: None,
            }),
            notify: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ResponseRouterState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the connection's reader has already closed this router, whatever
    /// sentence it routed.
    pub(crate) fn is_closed(&self) -> bool {
        self.lock().closed.is_some()
    }

    /// Routes one message from the connection's reader.
    pub(crate) fn route(&self, incoming: Incoming) {
        let mut state = self.lock();
        match incoming {
            Incoming::Message(message) => {
                let Some(id) = message.get("id") else {
                    return;
                };
                let key = response_key(id);
                if state.poisoned.contains(&key) {
                    return;
                }
                state.events.push_back(RouterEvent::Message(key, message));
            }
            Incoming::Poison(id) => {
                state.events.push_back(RouterEvent::Poison(id.to_string()));
            }
            Incoming::Closed(error) => {
                if state.closed.is_none() {
                    state.closed = Some(error);
                }
            }
        }
        if state.events.len() > MAX_ROUTER_EVENTS {
            state.events.pop_front();
        }
        drop(state);
        self.notify.notify_waiters();
    }

    /// Marks the connection closed with `error` (the first close sentence
    /// wins): buffered responses still settle their waiters, and a waiter
    /// with none answers that sentence.
    pub(crate) fn close(&self, error: impl Into<String>) {
        let mut state = self.lock();
        if state.closed.is_none() {
            state.closed = Some(error.into());
        }
        state.poisoned.clear();
        state.poisoned_order.clear();
        drop(state);
        self.notify.notify_waiters();
    }

    /// Waits for the response whose JSON-RPC id is `key`.
    pub(crate) async fn wait(
        &self,
        key: &str,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.lock();
                if let Some(message) = state.take(key) {
                    return Ok(message);
                }
                if let Some(error) = &state.closed {
                    return Err(error.clone());
                }
            }
            until(deadline, notified).await?;
        }
    }

    /// Waits for the first response among `keys`, answering its index in that
    /// list. `Ok(None)` when `keys` is empty.
    pub(crate) async fn wait_any(
        &self,
        keys: &[String],
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Option<(usize, Value)>, String> {
        if keys.is_empty() {
            return Ok(None);
        }
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.lock();
                for (index, key) in keys.iter().enumerate() {
                    if let Some(message) = state.take(key) {
                        return Ok(Some((index, message)));
                    }
                }
                if let Some(error) = &state.closed {
                    return Err(error.clone());
                }
            }
            until(deadline, notified).await?;
        }
    }
}

impl ResponseRouterState {
    /// Consumes the first event settling `key`: a message before its poison
    /// settles it, a poison first leaves it unsettled and drops any later
    /// message for the id.
    fn take(&mut self, key: &str) -> Option<Value> {
        let mut poisoned = self.poisoned.contains(key);
        let mut index = 0;
        while index < self.events.len() {
            let event_key = match &self.events[index] {
                RouterEvent::Message(event_key, _) | RouterEvent::Poison(event_key) => {
                    event_key.as_str()
                }
            };
            if event_key != key {
                index += 1;
                continue;
            }
            match self.events.remove(index) {
                Some(RouterEvent::Message(_, message)) => {
                    if poisoned {
                        continue;
                    }
                    return Some(message);
                }
                Some(RouterEvent::Poison(_)) => {
                    poisoned = true;
                    self.mark_poisoned(key);
                }
                None => {}
            }
        }
        None
    }

    /// Remembers `key` as poisoned, evicting the oldest remembered id once
    /// the set passes [`MAX_POISONED_IDS`].
    fn mark_poisoned(&mut self, key: &str) {
        if !self.poisoned.insert(key.to_owned()) {
            return;
        }
        self.poisoned_order.push_back(key.to_owned());
        while self.poisoned_order.len() > MAX_POISONED_IDS {
            if let Some(oldest) = self.poisoned_order.pop_front() {
                self.poisoned.remove(&oldest);
            }
        }
    }
}

/// The router key of a JSON-RPC id: its JSON text, so numeric `1` and string
/// `"1"` stay distinct as the reference's `Map` keys do by value.
pub(crate) fn response_key(id: &Value) -> String {
    json_text(id)
}

/// Closes a connection's router when its reader or dispatcher task ends,
/// including on an abort, without overriding a close sentence the reader
/// already routed.
pub(crate) struct RouterCloseGuard(pub(crate) std::sync::Arc<ResponseRouter>);

impl Drop for RouterCloseGuard {
    fn drop(&mut self) {
        self.0.close("Connection closed");
    }
}

impl StdioClient {
    pub(crate) async fn spawn(
        host: &Host,
        server: &str,
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        tools_changed: Option<ToolsChanged>,
    ) -> Result<Self, String> {
        // `CLAUDE_CODE_SHELL_PREFIX` prefixes the server command; with a
        // prefix that is not an executable the spawn fails and the init
        // reports the server failed (measured).
        let shell_prefix = host.session().shell_prefix();
        let program = shell_prefix.as_deref().unwrap_or(command);
        // The child's `PATH` decides a bare program name: the server's own env
        // wins over the inherited map, and the resolved path keeps std on its
        // `posix_spawn` path (a cleared env plus a bare name takes the macOS
        // fork+exec fallback).
        let mut path = host.child_env().inherited_path();
        if let Some(value) = env.get("PATH") {
            path = Some(std::ffi::OsString::from(value.as_str()));
        }
        let resolved = host
            .child_env()
            .resolve_program(program, path.as_deref(), None)
            .map_err(|error| spawn_error(&error))?;
        let mut child_command = tokio::process::Command::new(&resolved);
        child_command.arg0(program);
        if shell_prefix.is_some() {
            child_command.arg(command);
        }
        child_command.args(args);
        // The reference launches a stdio server from the session's map minus
        // CLAUDE_CODE_CHILD_SESSION and CLAUDE_CODE_CHROME_MCP_ORG_DENIED,
        // then adds CLAUDE_PROJECT_DIR, CLAUDE_CODE_SESSION_ID and
        // CLAUDECODE=1, then the server's own env (measured 2026-12-09); it
        // also applies a browser-extension policy gate over the inherited
        // child environment, which this crate does not. Here the child
        // inherits the session map minus CLAUDE_CODE_CHILD_SESSION and
        // CLAUDE_CODE_CHROME_MCP_ORG_DENIED, plus CLAUDE_PROJECT_DIR, then
        // the server's own env. No scrub runs on this spawn.
        host.child_env().apply_inherited_env(&mut child_command).await;
        child_command.env_remove("CLAUDE_CODE_CHILD_SESSION");
        child_command.env_remove("CLAUDE_CODE_CHROME_MCP_ORG_DENIED");
        if let Some(project_dir) = host.session().installed_session_cwd() {
            child_command.env("CLAUDE_PROJECT_DIR", project_dir);
        }
        child_command.envs(env);
        let child = child_command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| spawn_error(&error))?;
        let pid = child.id().unwrap_or_default();
        let mut group = GroupGuard::new(pid, child);
        let stdin = group.child.as_mut().and_then(|child| child.stdin.take()).ok_or("no stdin")?;
        let stdout =
            group.child.as_mut().and_then(|child| child.stdout.take()).ok_or("no stdout")?;
        if let Some(stderr) = group.child.as_mut().and_then(|child| child.stderr.take()) {
            // Drain stderr so a chatty server cannot block on a full pipe; the
            // bounded drain discards an over-long line while still reading.
            tokio::spawn(drain_stderr(BufReader::new(stderr)));
        }
        let stdin = std::sync::Arc::new(tokio::sync::Mutex::new(stdin));
        let router = std::sync::Arc::new(ResponseRouter::new());
        let activity = std::sync::Arc::new(ConnectionActivity::default());
        let protocol = SharedCell::new(None);
        let probing = SharedCell::new(false);
        let group = std::sync::Arc::new(std::sync::Mutex::new(Some(group)));
        let reader_abort = std::sync::Arc::new(std::sync::OnceLock::new());
        let teardown = StdioTeardown {
            router: std::sync::Arc::clone(&router),
            reader: std::sync::Arc::clone(&reader_abort),
            group: std::sync::Arc::clone(&group),
            activity: std::sync::Arc::clone(&activity),
        };
        let (start_tx, start_rx) = tokio::sync::oneshot::channel::<()>();
        let reader = tokio::spawn(stdio_reader(
            host.clone(),
            server.to_owned(),
            BufReader::new(stdout),
            stdin.clone(),
            router.clone(),
            std::sync::Arc::clone(&activity),
            protocol.clone(),
            probing.clone(),
            tools_changed.clone(),
            teardown.clone(),
            start_rx,
        ));
        let _ = reader_abort.set(reader.abort_handle());
        let _ = start_tx.send(());
        Ok(Self {
            reader: AbortOnDrop::new(reader),
            group,
            stdin,
            router,
            activity,
            teardown,
            next_id: 1,
            protocol,
            probing,
            server: server.to_owned(),
            tools_changed,
            tools_listing: Vec::new(),
            host: host.clone(),
        })
    }

    /// Marks the connection's process-group guard connected so its drop runs
    /// the reference's SIGINT-then-wait close protocol.
    fn mark_group_connected(&self, server: &str) {
        if let Some(group) =
            self.group.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut()
        {
            group.mark_connected(server);
        }
    }

    /// `initialize`, `notifications/initialized`, then the capability lists.
    /// `deadline` is the whole-connect deadline during a connect (`None`
    /// there: the outer race is the only bound) and the request's own
    /// deadline elsewhere. In auto the version-negotiation probe runs first
    /// over the same pipe; a 2026-07-28 DiscoverResult replaces the whole
    /// legacy handshake (measured 2026-12-08).
    pub(crate) async fn handshake(
        &mut self,
        deadline: Option<tokio::time::Instant>,
        negotiation: Negotiation,
    ) -> Result<Handshake, String> {
        if let Negotiation::Stdio { probe: true } = negotiation
            && let NegotiatedEra::Modern { version, discover } = self.negotiate_era().await
        {
            return self.finish_modern_connect(version, discover, deadline).await;
        }
        let request = format!(
            r#"{{"method":"initialize","params":{{"protocolVersion":"{PROTOCOL_VERSION}","capabilities":{{"roots":{{"listChanged":true}},"elicitation":{{}}}},"clientInfo":{CLIENT_INFO}}},"jsonrpc":"2.0","id":0}}"#
        );
        // One deadline covers the write and its answer.
        self.write_line(&request, deadline).await?;
        let response = self.read_response(0, deadline).await?;
        let Some(result) = response.get("result") else {
            // A JSON-RPC error answer's own message is the row's sentence
            // (measured 2026-11-21: a server answering initialize with
            // `{error:{code:-32602,message:"probe failure"}}` reports
            // `probe failure`; a /bin/cat echo reports `Method not found`).
            if let Some(message) =
                response.get("error").and_then(|error| error.get("message")).and_then(Value::as_str)
            {
                return Err(message.to_owned());
            }
            return Err("initialize failed".to_owned());
        };
        if let Some(sentence) = initialize_result_failure(result) {
            return Err(sentence);
        }
        if let Some(tools_changed) = &self.tools_changed
            && let Some(capabilities) = result.get("capabilities")
        {
            tools_changed.advertise(capabilities);
        }
        self.write_line(r#"{"method":"notifications/initialized","jsonrpc":"2.0"}"#, deadline)
            .await?;
        // The reference lists tools only when the initialize result
        // advertises the capability: a prompts-only server never sees
        // `tools/list`. A `tools/list` failure keeps the connection with no
        // tools.
        let capabilities = result.get("capabilities");
        let tools = if capabilities.is_some_and(tools_capability_advertised) {
            self.list_all("tools/list", deadline).await
        } else {
            Vec::new()
        };
        let (prompts, resource_rows) = self.list_capabilities(capabilities, deadline).await;
        // The reader has been consuming the server's lines for the whole
        // handshake, so a notification it wrote during the connect has
        // already reached its handler.
        // The reference closes a connected server with its SIGINT protocol and
        // kills a never-connected one silently.
        let server = self.server.clone();
        self.mark_group_connected(&server);
        Ok(Handshake {
            tools,
            prompts,
            resource_rows,
            instructions: result.get("instructions").and_then(Value::as_str).map(str::to_owned),
            server_info: result.get("serverInfo").cloned(),
            resources: capabilities
                .is_some_and(|capabilities| capability_advertised(capabilities, "resources")),
            capabilities: result.get("capabilities").cloned().unwrap_or(json!({})),
            protocol_version: result
                .get("protocolVersion")
                .and_then(Value::as_str)
                .map(str::to_owned),
            skills: Vec::new(),
        })
    }

    /// `prompts/list` then `resources/list`, each only when the server
    /// advertised the capability; a listing error keeps the connection. The
    /// prompts are kept for the command list and the resource rows for the
    /// connect-time memo `ListMcpResourcesTool` reads.
    pub(crate) async fn list_capabilities(
        &mut self,
        capabilities: Option<&Value>,
        deadline: Option<tokio::time::Instant>,
    ) -> (Vec<Value>, Option<Vec<Value>>) {
        let Some(capabilities) = capabilities else {
            return (Vec::new(), None);
        };
        let mut prompts = Vec::new();
        if capability_advertised(capabilities, "prompts") {
            prompts = self.list_all("prompts/list", deadline).await;
        }
        let mut resource_rows = None;
        if capability_advertised(capabilities, "resources") {
            // A failed listing leaves no memo, so the tool re-lists later (the
            // reference drops the cache entry on any error).
            resource_rows = fetch_resource_rows(self, deadline).await;
        }
        (prompts, resource_rows)
    }

    /// One JSON-RPC request; the answer's `result`, or its error sentence.
    pub(crate) async fn request(
        &mut self,
        method: &str,
        params: Option<Value>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        let response = self.request_full(method, params, deadline).await?;
        if let Some(result) = response.get("result") {
            return Ok(result.clone());
        }
        if let Some(message) =
            response.get("error").and_then(|error| error.get("message")).and_then(Value::as_str)
        {
            return Err(message.to_owned());
        }
        Err("the request failed".to_owned())
    }

    /// The whole response message, so a caller can classify an error by its
    /// `code` the way the reference's resource read does. A modern-era
    /// request carries the `_meta` envelope in its `params`.
    pub(crate) async fn request_full(
        &mut self,
        method: &str,
        params: Option<Value>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        if deadline_expired(deadline) {
            return Err(MCP_TIMEOUT_SENTENCE.to_owned());
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({"method": method, "jsonrpc": "2.0", "id": id});
        let protocol = self.protocol.get();
        let params = match (params, protocol.as_deref()) {
            (Some(params), Some(version)) => Some(enveloped_params(version, params)),
            (None, Some(version)) => Some(enveloped_params(version, json!({}))),
            (params, None) => params,
        };
        if let Some(params) = params {
            message["params"] = params;
        }
        self.write_line(&json_text(&message), deadline).await?;
        self.read_response(id, deadline).await
    }

    /// The skills extension's concurrent `resources/read` batch: every
    /// request is written first, then responses are collected by id until all
    /// settle or `deadline` passes. A failed, poisoned or late request stays
    /// `None`.
    pub(crate) async fn read_skill_uris(
        &mut self,
        uris: &[String],
        deadline: tokio::time::Instant,
    ) -> Vec<Option<String>> {
        if uris.is_empty() {
            return Vec::new();
        }
        if deadline_expired(Some(deadline)) {
            return vec![None; uris.len()];
        }
        let ids: Vec<u64> = (0..uris.len())
            .map(|_| {
                let id = self.next_id;
                self.next_id += 1;
                id
            })
            .collect();
        let protocol = self.protocol.get();
        for (id, uri) in ids.iter().zip(uris) {
            let params = match protocol.as_deref() {
                Some(version) => enveloped_params(version, json!({"uri": uri})),
                None => json!({"uri": uri}),
            };
            let message = json!({
                "method": "resources/read",
                "params": params,
                "jsonrpc": "2.0",
                "id": id,
            });
            if self.write_line(&json_text(&message), Some(deadline)).await.is_err() {
                return vec![None; uris.len()];
            }
        }
        let mut results: Vec<Option<Option<String>>> = vec![None; uris.len()];
        let mut pending: Vec<(usize, String)> =
            ids.iter().enumerate().map(|(index, id)| (index, id.to_string())).collect();
        while !pending.is_empty() {
            let keys: Vec<String> = pending.iter().map(|(_, key)| key.clone()).collect();
            let Ok(Some(settled)) = self.router.wait_any(&keys, Some(deadline)).await else {
                break;
            };
            let (slot, message) = settled;
            let Some((index, _)) = pending.get(slot).cloned() else {
                break;
            };
            pending.remove(slot);
            results[index] = Some(
                called_result(&message).ok().and_then(|result| parse_skill_read_text(&result)),
            );
        }
        results.into_iter().map(Option::flatten).collect()
    }

    pub(crate) async fn list_all(
        &mut self,
        method: &str,
        deadline: Option<tokio::time::Instant>,
    ) -> Vec<Value> {
        list_all_walk(self, method, deadline).await
    }

    /// The paginated listing behind `list_all`, reporting the failing page so
    /// the modern cycle can classify it (the reference's shared list walk).
    pub(crate) async fn list_all_checked(
        &mut self,
        method: &str,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Vec<Value>, ListPageFailure> {
        list_walk_checked(self, method, deadline).await
    }

    /// Whether the modern era was negotiated; the envelope and the 2026 list
    /// schemas apply only there.
    pub(crate) fn modern(&self) -> bool {
        modern_protocol(self.protocol.get().as_deref())
    }

    /// The modern era's listing pass, mirroring the remote client's: one
    /// attempt per unfinished list per cycle at the reference's 250/500/1000
    /// ms cadence, a rejected result retryable, and a list that gives up
    /// leaves no entries (measured 2026-12-08). Modern `tools/list` rides the
    /// reference SDK's `_listAllPages` walk
    /// (`list_modern_tools_checked`), while `prompts/list` and
    /// `resources/list` keep the shared list walk.
    pub(crate) async fn list_modern(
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

    /// The stdio version-negotiation probe (`transportKind: stdio`, measured
    /// 2026-12-08): one `server/discover` over the pipe with the
    /// 3 s budget. A timeout, a closed pipe, an id mismatch, a malformed body
    /// or an error answer falls back to the legacy handshake (it never fails
    /// the connect); a DiscoverResult listing `2026-07-28` selects the modern
    /// era.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the probe budget is a positive millisecond count rounded to microseconds"
    )]
    pub(crate) async fn negotiate_era(&mut self) -> NegotiatedEra {
        let probe_millis = (connect_budget(&self.host).millis / 3.0).floor().min(3000.0);
        let deadline = Some(
            tokio::time::Instant::now()
                + Duration::from_micros((probe_millis * 1000.0).round() as u64),
        );
        let request = json!({
            "jsonrpc": "2.0",
            "id": DISCOVER_PROBE_ID,
            "method": "server/discover",
            "params": {"_meta": envelope_meta(DISCOVER_VERSION)},
        });
        self.probing.set(true);
        if self.write_line(&json_text(&request), deadline).await.is_err() {
            self.probing.set(false);
            return NegotiatedEra::Legacy;
        }
        if let Ok(response) = self.read_response_for(&json!(DISCOVER_PROBE_ID), deadline).await {
            let era = classify_probe_message(&response);
            if !matches!(era, NegotiatedEra::Modern { .. }) {
                self.probing.set(false);
            }
            era
        } else {
            self.probing.set(false);
            NegotiatedEra::Legacy
        }
    }

    /// Completes a modern-era stdio connect: the validated DiscoverResult is
    /// the whole handshake (no initialize, no initialized notification), the
    /// listings run the modern cycle, and the client speaks the envelope from
    /// here on.
    pub(crate) async fn finish_modern_connect(
        &mut self,
        version: String,
        discover: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Handshake, String> {
        let capabilities = discover.get("capabilities").cloned().unwrap_or(Value::Null);
        let server_info = modern_server_info(&discover);
        self.protocol.set(Some(version.clone()));
        // The negotiated protocol is visible before the probe gate clears, so
        // a request read after the discover result stays dropped.
        self.probing.set(false);
        // The modern handshake replaces `initialize` (which spends the legacy
        // wire's id 0) with the string-id discover probe, so the reference's
        // first modern request is id 0 (measured: tools/list 0, tools/call 1).
        self.next_id = 0;
        // A modern stdio connect completes the reference's connect: its close
        // protocol applies from here on.
        let server = self.server.clone();
        self.mark_group_connected(&server);
        let has_tools = tools_capability_advertised(&capabilities);
        let has_resources = capability_advertised(&capabilities, "resources");
        if let Some(tools_changed) = &self.tools_changed {
            tools_changed.advertise(&capabilities);
        }
        let listings = self
            .list_modern(
                has_tools,
                has_resources,
                capability_advertised(&capabilities, "prompts"),
                deadline,
            )
            .await;
        Ok(Handshake {
            tools: listings.tools.unwrap_or_default(),
            prompts: listings.prompts.unwrap_or_default(),
            resource_rows: (has_resources && listings.resources_ok)
                .then(|| listings.resources.unwrap_or_default()),
            instructions: discover.get("instructions").and_then(Value::as_str).map(str::to_owned),
            server_info,
            resources: has_resources,
            capabilities,
            protocol_version: Some(version),
            skills: Vec::new(),
        })
    }

    /// Waits for the response whose `id` equals `id` (the probe's id is a
    /// string, which `read_response`'s numeric comparison does not match).
    pub(crate) async fn read_response_for(
        &mut self,
        id: &Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        self.router.wait(&response_key(id), deadline).await
    }

    pub(crate) async fn write_line(
        &mut self,
        line: &str,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(), String> {
        write_stdin_line(&self.stdin, line, deadline, &self.activity, Some(&self.teardown), None)
            .await
    }

    /// The cancellation handle for this connection's current protocol state
    /// and teardown handle, registered when a call allocates its request id.
    fn cancel_handle_for(&self) -> CancelHandle {
        stdio_cancel_handle(
            std::sync::Arc::clone(&self.stdin),
            self.protocol.get().filter(|_| self.modern()),
            std::sync::Arc::clone(&self.activity),
            Some(self.teardown.clone()),
        )
    }

    /// Waits for the response for `id` from the reader's router. A message
    /// that failed the JSON-RPC union with this id poisons the request, and a
    /// later valid answer for the id does not settle it either (measured
    /// 2026-11-25).
    pub(crate) async fn read_response(
        &mut self,
        id: u64,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        self.router.wait(&id.to_string(), deadline).await
    }

    /// Starts one `tools/call`: the request line is written now and the
    /// handle awaits the response by id, so a concurrent call to the same
    /// server overlaps this one outside the client lock.
    pub(crate) async fn start_tool_call(
        &mut self,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        activity: Option<std::sync::Arc<CallActivity>>,
        replay: Option<&InputRequiredReplay>,
    ) -> Result<PendingToolCall, String> {
        let deadline = activity.as_ref().and_then(|activity| activity.deadline());
        if deadline_expired(deadline) {
            return Err(MCP_TIMEOUT_SENTENCE.to_owned());
        }
        let id = self.next_id;
        self.next_id += 1;
        if let Some(activity) = activity.as_ref() {
            activity.set_request_id(id);
            activity.set_cancel_handle(self.cancel_handle_for());
        }
        // The request map is built directly: the `json!` macro serialises an
        // expression value through `serde_json::to_value`, which recurses over
        // the deep `params`.
        let protocol = self.protocol.get();
        let params = match protocol.as_deref() {
            Some(version) => enveloped_params(
                version,
                call_params_with_replay(tool, arguments, tool_use_id, id, replay),
            ),
            None => call_params_with_replay(tool, arguments, tool_use_id, id, replay),
        };
        let mut request = Map::new();
        request.insert("method".to_owned(), json!("tools/call"));
        request.insert("params".to_owned(), params);
        request.insert("jsonrpc".to_owned(), json!("2.0"));
        request.insert("id".to_owned(), json!(id));
        let request = DeepJson::new(Value::Object(request));
        // The host's tool timeout and idle watchdog bound the call; the
        // transport itself imposes none.
        let call = self.activity.call_watchdog();
        self.write_line(&json_text(request.value()), deadline).await?;
        let watch = activity.map(|activity| self.activity.watch(&id.to_string(), activity));
        Ok(PendingToolCall::Response { router: self.router.clone(), id, deadline, watch, call })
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

/// The largest stderr line the drain buffers before discarding the rest of
/// the line while continuing to drain the pipe.
pub(crate) const STDERR_LINE_CAP: usize = 64 * 1024;

/// Reads one line from stderr into `kept`, keeping at most `cap` bytes and
/// consuming (and counting as discarded) the rest of an over-long line so the
/// pipe keeps draining. Returns the discarded byte count, or `None` at EOF
/// with no bytes read.
pub(crate) async fn read_stderr_line<R>(
    reader: &mut R,
    kept: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<Option<usize>>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    kept.clear();
    let mut discarded = 0;
    let mut read_any = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(read_any.then_some(discarded));
        }
        read_any = true;
        let end = available.iter().position(|byte| *byte == b'\n');
        let take = end.map_or(available.len(), |at| at + 1);
        for byte in &available[..take] {
            if kept.len() < cap {
                kept.push(*byte);
            } else {
                discarded += 1;
            }
        }
        reader.consume(take);
        if end.is_some() {
            return Ok(Some(discarded));
        }
    }
}

/// Drains a child's stderr to EOF without retaining more than
/// [`STDERR_LINE_CAP`] bytes of any line: an over-long line is skipped to its
/// newline as it is read, so a chatty server cannot block on a full pipe and a
/// huge stderr line cannot grow memory.
pub(crate) async fn drain_stderr<R>(mut reader: R)
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut kept = Vec::new();
    loop {
        match read_stderr_line(&mut reader, &mut kept, STDERR_LINE_CAP).await {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return,
        }
    }
}

/// Reads one newline-terminated line, capped at the SSE buffer bound; an
/// over-cap line is an error instead of an unbounded allocation.
pub(crate) async fn read_line_capped<R>(reader: &mut R, line: &mut Vec<u8>) -> Result<usize, String>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    use tokio::io::AsyncBufReadExt;
    line.clear();
    loop {
        let available = reader.fill_buf().await.map_err(|error| error.to_string())?;
        if available.is_empty() {
            return Ok(line.len());
        }
        if let Some(at) = available.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&available[..=at]);
            reader.consume(at + 1);
            return Ok(line.len());
        }
        let take = available.len();
        line.extend_from_slice(available);
        reader.consume(take);
        if line.len() > MAX_SSE_BUFFER {
            return Err("MCP response line exceeded the cap".to_owned());
        }
    }
}

/// Writes one newline-terminated line to the server's stdin. The reader and
/// the request path share the pipe, so a reply and a request never interleave
/// inside a line. The line is written whole on a tracked task owning the
/// writer guard, whose guarded phase records whether the write claimed
/// (`Started`), fully flushed (`Completed`), or was abandoned before its first
/// poll (`Abandoned`). A deadline expiry or a dropped awaiting future settles
/// an unstarted write as abandoned without teardown, aborts a started one and
/// tears the connection down synchronously through `teardown` (router closed,
/// reader aborted, child's process group closed, activity closed), and leaves
/// a completed one open. A write that never started writes nothing, and one
/// that already completed has flushed its whole frame, so neither leaves a
/// partial line for a later frame to append onto. A deadline already expired
/// before the write task starts answers the timeout sentence without touching
/// the connection, since nothing was written. An aborted write task answers
/// the transport close sentence `Connection closed`.
///
/// A caller whose deadline expires waiting for the stdin mutex writes nothing
/// and does not tear the connection down by itself: every write holder is
/// itself bounded, and a holder whose own write stalls tears the connection
/// down at its deadline. An optional server-request claim suppresses the line
/// when the handler latch fired while waiting for the writer.
pub(crate) async fn write_stdin_line(
    stdin: &std::sync::Arc<tokio::sync::Mutex<ChildStdin>>,
    line: &str,
    deadline: Option<tokio::time::Instant>,
    activity: &std::sync::Arc<ConnectionActivity>,
    teardown: Option<&StdioTeardown>,
    abort_check: Option<&ServerRequestClaim>,
) -> Result<(), String> {
    if activity.is_closed() {
        tear_down_connection(activity, teardown);
        return Err("Connection closed".to_owned());
    }
    if deadline_expired(deadline) {
        return Err(MCP_TIMEOUT_SENTENCE.to_owned());
    }
    let mut framed = line.to_owned();
    framed.push('\n');
    let guard = match deadline {
        Some(deadline) => {
            let Ok(guard) =
                tokio::time::timeout_at(deadline, std::sync::Arc::clone(stdin).lock_owned()).await
            else {
                return Err(MCP_TIMEOUT_SENTENCE.to_owned());
            };
            guard
        }
        None => std::sync::Arc::clone(stdin).lock_owned().await,
    };
    if deadline_expired(deadline) {
        return Err(MCP_TIMEOUT_SENTENCE.to_owned());
    }
    if abort_check.is_some_and(ServerRequestClaim::is_aborted) {
        return Ok(());
    }
    let progress = std::sync::Arc::new(WriteProgress::new());
    let task_progress = std::sync::Arc::clone(&progress);
    let task_activity = std::sync::Arc::clone(activity);
    let task = tokio::spawn(async move {
        if task_activity.is_closed() {
            return Err("Connection closed".to_owned());
        }
        let mut stdin = guard;
        if !task_progress.begin() {
            return Err("Connection closed".to_owned());
        }
        stdin.write_all(framed.as_bytes()).await.map_err(write_error_sentence)?;
        stdin.flush().await.map_err(write_error_sentence)?;
        task_progress.complete();
        Ok(())
    });
    let abort = task.abort_handle();
    activity.track_abort_handle(abort.clone());
    let mut abort_on_drop = WriteTaskAbortGuard {
        abort: Some(abort),
        activity: std::sync::Arc::clone(activity),
        teardown: teardown.cloned(),
        progress: std::sync::Arc::clone(&progress),
    };
    match deadline {
        Some(deadline) => match tokio::time::timeout_at(deadline, task).await {
            Ok(Ok(result)) => {
                abort_on_drop.disarm();
                if result.is_err() {
                    tear_down_connection(activity, teardown);
                }
                result
            }
            Ok(Err(join_error)) => {
                abort_on_drop.disarm();
                if progress.abandon() == AbandonOutcome::TearDown {
                    tear_down_connection(activity, teardown);
                }
                if join_error.is_cancelled() {
                    Err("Connection closed".to_owned())
                } else {
                    Err(join_error.to_string())
                }
            }
            Err(_) => {
                // Settle the phase and abort the task, tearing the connection
                // down only if the write had started and had not completed.
                abort_on_drop.abandon();
                Err(MCP_TIMEOUT_SENTENCE.to_owned())
            }
        },
        None => match task.await {
            Ok(result) => {
                abort_on_drop.disarm();
                if result.is_err() {
                    tear_down_connection(activity, teardown);
                }
                result
            }
            Err(join_error) => {
                abort_on_drop.disarm();
                if progress.abandon() == AbandonOutcome::TearDown {
                    tear_down_connection(activity, teardown);
                }
                if join_error.is_cancelled() {
                    Err("Connection closed".to_owned())
                } else {
                    Err(join_error.to_string())
                }
            }
        },
    }
}

/// Phase of the spawned line-write task. The mutex serializes the task's
/// `Unstarted -> Started -> Completed` progress against a caller's
/// abandonment, so a first poll the runtime admitted before an abort still
/// observes `Abandoned` instead of writing, and a completed flush is never
/// mistaken for a partial one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WritePhase {
    /// The task has not started writing.
    Unstarted,
    /// The task claimed the write and is inside `write_all` or `flush`.
    Started,
    /// The whole frame was written and flushed.
    Completed,
    /// A dropping or timed-out caller abandoned the write before completion.
    Abandoned,
}

/// The connection action a settled abandonment requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbandonOutcome {
    /// The write may have left a partial frame on the pipe.
    TearDown,
    /// Nothing was written, or the whole frame already flushed.
    LeaveOpen,
}

struct WriteProgress {
    phase: std::sync::Mutex<WritePhase>,
}

impl WriteProgress {
    fn new() -> Self {
        Self { phase: std::sync::Mutex::new(WritePhase::Unstarted) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WritePhase> {
        self.phase.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Claims the write for the spawned task: false once a caller abandoned it
    /// before this first poll, so the task exits without writing.
    fn begin(&self) -> bool {
        let mut phase = self.lock();
        if *phase == WritePhase::Abandoned {
            return false;
        }
        *phase = WritePhase::Started;
        true
    }

    /// Records that the whole frame flushed; an abandoned write stays
    /// abandoned so the caller's teardown stands.
    fn complete(&self) {
        let mut phase = self.lock();
        if *phase == WritePhase::Started {
            *phase = WritePhase::Completed;
        }
    }

    /// Settles an abandonment and reports whether the connection must be torn
    /// down: a started write may have left a partial line, while an unstarted
    /// one wrote nothing and a completed one already flushed its frame.
    fn abandon(&self) -> AbandonOutcome {
        let mut phase = self.lock();
        match *phase {
            WritePhase::Unstarted => {
                *phase = WritePhase::Abandoned;
                AbandonOutcome::LeaveOpen
            }
            WritePhase::Started => {
                *phase = WritePhase::Abandoned;
                AbandonOutcome::TearDown
            }
            WritePhase::Completed | WritePhase::Abandoned => AbandonOutcome::LeaveOpen,
        }
    }
}

/// Aborts the spawned line-write task when the awaiting future is dropped
/// before the task completes, unless the completion path disarmed it. The
/// abandonment phase settles before the abort so an admitted first poll sees
/// it, and the connection is torn down synchronously when the write had
/// started and had not completed.
struct WriteTaskAbortGuard {
    abort: Option<tokio::task::AbortHandle>,
    activity: std::sync::Arc<ConnectionActivity>,
    teardown: Option<StdioTeardown>,
    progress: std::sync::Arc<WriteProgress>,
}

impl WriteTaskAbortGuard {
    fn disarm(&mut self) {
        self.abort = None;
    }

    fn abandon(&mut self) {
        if let Some(abort) = self.abort.take() {
            let outcome = self.progress.abandon();
            abort.abort();
            if outcome == AbandonOutcome::TearDown {
                tear_down_connection(&self.activity, self.teardown.as_ref());
            }
        }
    }
}

impl Drop for WriteTaskAbortGuard {
    fn drop(&mut self) {
        self.abandon();
    }
}

/// A write that fails because the pipe is closed is the transport's close:
/// the reference's MCP client rejects its pending request with
/// `Connection closed` on the child's close event, not with the OS error a
/// broken pipe carries (measured 2026-12-06: a project-scope
/// `{"command":"false"}` row reads `Connection closed`, where the raw write
/// error reads `Broken pipe (os error 32)`).
#[allow(
    clippy::needless_pass_by_value,
    reason = "call sites pass it straight to map_err, which hands the io::Error by value"
)]
pub(crate) fn write_error_sentence(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::BrokenPipe {
        "Connection closed".to_owned()
    } else {
        error.to_string()
    }
}

/// Stops the connection's reader: withdraws every pending server-request
/// handler before the router reports the close, so a pending dialog ask is
/// withdrawn before an in-flight call settles with the close sentence.
pub(crate) fn stop_reader(
    activity: &ConnectionActivity,
    router: &ResponseRouter,
    error: Option<String>,
) {
    activity.abort_server_requests();
    if let Some(error) = error {
        router.route(Incoming::Closed(error));
    }
}

/// Reads the server's lines for the life of the connection: notifications
/// reach their handler, server-initiated requests are answered as they
/// arrive (dropped silently while the modern-era probe is in flight and in
/// the modern era, the reference's probe wrapper and `_shouldDropInbound`),
/// and responses are queued for the request path. The
/// reference's transport runs one reader for the whole connection, so an
/// idle server's request is answered even while the client has none of its
/// own in flight (measured 2026-12-01).
pub(crate) async fn stdio_reader(
    host: Host,
    server: String,
    mut stdout: BufReader<ChildStdout>,
    stdin: std::sync::Arc<tokio::sync::Mutex<ChildStdin>>,
    router: std::sync::Arc<ResponseRouter>,
    activity: std::sync::Arc<ConnectionActivity>,
    protocol: SharedCell<Option<String>>,
    probing: SharedCell<bool>,
    tools_changed: Option<ToolsChanged>,
    teardown: StdioTeardown,
    start: tokio::sync::oneshot::Receiver<()>,
) {
    // The client registers the reader's abort handle in the teardown before
    // releasing this gate, so a teardown triggered at startup still aborts the
    // reader.
    let _ = start.await;
    let _close = RouterCloseGuard(std::sync::Arc::clone(&router));
    // The normal exit paths call `stop_reader` so the pending server-request
    // handlers are withdrawn before the router reports the close; this guard
    // covers an aborted reader task and drops before the router close guard.
    let _pending = PendingRequestAbortGuard(std::sync::Arc::clone(&activity));
    let mut line: Vec<u8> = Vec::new();
    loop {
        match read_line_capped(&mut stdout, &mut line).await {
            Ok(0) => {
                stop_reader(&activity, &router, None);
                return;
            }
            Ok(_) => {}
            Err(error) => {
                // The waiting request reports the read's own error, as the
                // polled reader did before the reader was split out.
                stop_reader(&activity, &router, Some(error));
                return;
            }
        }
        let text = String::from_utf8_lossy(&line);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message = match parse_json_checked(trimmed) {
            Ok(message) => message,
            Err(ParseFailure::TooDeep) => {
                report_json_too_deep_for(&host, &server, Some(&activity));
                continue;
            }
            Err(ParseFailure::Unavailable) => {
                report_json_parser_unavailable_for(&host, &server, Some(&activity));
                continue;
            }
            // The reference skips a line it cannot parse.
            Err(ParseFailure::Invalid) => continue,
        };
        // The reference's reader skips a message that fails the JSON-RPC
        // union and keeps reading; a response carrying the pending id never
        // settles the request.
        if message_union_dump(&message).is_some() {
            if let Some(id) = message.get("id").and_then(Value::as_u64) {
                router.route(Incoming::Poison(id));
            }
            continue;
        }
        if let Some(method) = message.get("method").and_then(Value::as_str)
            && message.get("id").is_none()
        {
            // A server notification: progress keeps the call's idle
            // watchdog alive, a cancel aborts the named pending server
            // request, the completion row is the one the elicitation flow
            // needs, and a tools list change asks the host to refetch this
            // server's tools; every other is dropped as before.
            if method == "notifications/progress" {
                activity.progress(message.get("params").unwrap_or(&Value::Null));
            } else if method == "notifications/cancelled" {
                cancel_server_request_notification(
                    &activity,
                    message.get("params").unwrap_or(&Value::Null),
                );
            } else if method == "notifications/elicitation/complete" {
                elicitation_complete(&host, &server, message.get("params").unwrap_or(&Value::Null));
            } else if method == "notifications/tools/list_changed"
                && let Some(tools_changed) = &tools_changed
            {
                tools_changed.notify(&server);
            }
            continue;
        }
        if let Some(request_id) = message.get("id").cloned() {
            if let Some(method) = message.get("method").and_then(Value::as_str).map(str::to_owned) {
                // The reference's probe wrapper drops inbound messages while
                // `server/discover` is in flight, and the modern-era
                // `_shouldDropInbound` drops a server request afterwards: no
                // handler runs and no reply is written. Legacy connections
                // answer as before.
                if probing.get() || modern_protocol(protocol.get().as_deref()) {
                    continue;
                }
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                spawn_answer_server_request_stdio(
                    &host,
                    server.clone(),
                    stdin.clone(),
                    std::sync::Arc::clone(&activity),
                    method,
                    params,
                    request_id,
                    teardown.clone(),
                );
                continue;
            }
            router.route(Incoming::Message(message));
        }
    }
}

/// The `tools/call` parameters the clients send. The reference's
/// `callMCPTool` always passes an `onprogress` callback, so every tool call
/// carries `_meta.progressToken` set to its JSON-RPC request id - a
/// control-channel `mcp_call` and a model-issued tool call alike; a model
/// call also carries `_meta["claudecode/toolUseId"]`.
pub(crate) fn call_params(
    tool: &str,
    arguments: &Value,
    tool_use_id: Option<&str>,
    id: u64,
) -> Value {
    let mut params = Map::new();
    params.insert("name".to_owned(), json!(tool));
    params.insert("arguments".to_owned(), clone_deep(arguments));
    let meta = match tool_use_id {
        Some(tool_use_id) => json!({"claudecode/toolUseId": tool_use_id, "progressToken": id}),
        None => json!({"progressToken": id}),
    };
    params.insert("_meta".to_owned(), meta);
    Value::Object(params)
}

/// One `tools/call` failure, keeping a JSON-RPC error's code and data so the
/// model-facing URL-elicitation wrapper can recognize `-32042`.
#[derive(Debug, Clone)]
pub(crate) struct ToolCallError {
    pub(crate) message: String,
    pub(crate) code: Option<i64>,
    pub(crate) data: Option<Value>,
    /// Set when a client cancel aborted the call, so the control channel can
    /// answer the reference's cancelled sentence.
    pub(crate) aborted: bool,
    /// Set when a staged `mcp_call` deadline expired, so the staged envelope
    /// answers the reference's `timeout` failure instead of a tool error.
    pub(crate) timeout: bool,
}

impl ToolCallError {
    pub(crate) fn message(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None, data: None, aborted: false, timeout: false }
    }

    pub(crate) fn aborted(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None, data: None, aborted: true, timeout: false }
    }

    /// A staged `mcp_call` whose single deadline expired.
    pub(crate) fn staged_timeout() -> Self {
        Self { message: String::new(), code: None, data: None, aborted: false, timeout: true }
    }

    pub(crate) fn from_rpc_error(error: &Value) -> Self {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| json_text(error), str::to_owned);
        Self {
            code: error.get("code").and_then(Value::as_i64),
            data: error.get("data").cloned(),
            message,
            aborted: false,
            timeout: false,
        }
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

/// A response's `result`, or its JSON-RPC error with its code and data kept.
pub(crate) fn called_tool_result(response: &Value) -> Result<Value, ToolCallError> {
    if let Some(error) = response.get("error") {
        return Err(ToolCallError::from_rpc_error(error));
    }
    Ok(response.get("result").cloned().unwrap_or(Value::Null))
}

/// A response's `result`, or its error message.
pub(crate) fn called_result(response: &Value) -> Result<Value, String> {
    called_tool_result(response).map_err(ToolCallError::into_message)
}

/// The reference's session-expiry classifier's 400 arm: a body naming a
/// missing or expired session (`ref/js/cli.js` 2.1.280, measured 2026-12-13).
pub(crate) fn names_session_expiry(body: &str) -> bool {
    let body = body.to_lowercase();
    body.contains("server not initialized")
        || body.contains("no valid session id")
        || body.contains("mcp-session-id header is required")
}

/// One zod issue the CallToolResult validation would produce, keeping the
/// non-aborting (`continue: true`) flag the union collapse reads before the
/// public JSON drops it.
#[derive(Clone)]
pub(crate) struct SchemaIssue {
    pub(crate) value: Value,
    pub(crate) continues: bool,
}

impl SchemaIssue {
    pub(crate) fn invalid_type(expected: &str, path: &[Value]) -> Self {
        Self {
            value: json!({
                "expected": expected,
                "code": "invalid_type",
                "path": path,
                "message": "Invalid input",
            }),
            continues: false,
        }
    }

    pub(crate) fn invalid_value(values: &[&str], path: &[Value]) -> Self {
        Self {
            value: json!({
                "code": "invalid_value",
                "values": values,
                "path": path,
                "message": "Invalid input",
            }),
            continues: false,
        }
    }

    pub(crate) fn custom(path: &[Value], message: &str, continues: bool) -> Self {
        Self {
            value: json!({
                "code": "custom",
                "path": path,
                "message": message,
            }),
            continues,
        }
    }

    pub(crate) fn invalid_union(errors: &[Value], path: &[Value]) -> Self {
        Self {
            value: json!({
                "code": "invalid_union",
                "errors": errors,
                "path": path,
                "message": "Invalid input",
            }),
            continues: false,
        }
    }

    pub(crate) fn invalid_format(
        format: &str,
        pattern: &str,
        message: &str,
        path: &[Value],
    ) -> Self {
        Self {
            value: json!({
                "origin": "string",
                "code": "invalid_format",
                "format": format,
                "pattern": pattern,
                "path": path,
                "message": message,
            }),
            continues: true,
        }
    }

    /// Zod prefixes a child issue's path when an object key or array index
    /// wraps it; the issue object's key order stays as constructed.
    pub(crate) fn with_prefix(mut self, part: Value) -> Self {
        if let Some(path) = self.value.get_mut("path").and_then(Value::as_array_mut) {
            path.insert(0, part);
        }
        self
    }
}

/// The pieces of the 2025-11-25 CallToolResult schema this crate validates.
pub(crate) enum Schema {
    String,
    Boolean,
    Number,
    /// A safe integer: a finite integral value within the safe integer range,
    /// with zod's non-aborting `too_big`/`too_small` range issues.
    SafeInt,
    /// A safe integer at least zero.
    NonNegativeInt,
    /// A number between 0 and 1 inclusive.
    UnitInterval,
    Literal(&'static str),
    Base64,
    /// `ZodISODateTime` with `{offset: true}`: the reference's calendar date,
    /// an optional seconds/fraction time and a required `Z` or `+/-HH:MM`
    /// suffix.
    IsoDateTime,
    Enum(&'static [&'static str]),
    Optional(Box<Self>),
    Array(Box<Self>),
    Object(Vec<(&'static str, Self)>),
    Record,
    /// A record schema: the container must be a JSON object and every value
    /// validates against `inner`.
    RecordOf(Box<Self>),
    Union(Vec<Self>),
}

/// zod's safe-integer bound rejection: the issue keeps `continue` true, so a
/// union whose sibling branch aborts collapses to this one.
pub(crate) fn safe_int_range_issue(code: &str, bound_key: &str, limit: i64) -> SchemaIssue {
    let mut object = serde_json::Map::new();
    object.insert("code".to_owned(), json!(code));
    object.insert(bound_key.to_owned(), json!(limit));
    object.insert("note".to_owned(), json!("Integers must be within the safe integer range."));
    object.insert("origin".to_owned(), json!("int"));
    object.insert("inclusive".to_owned(), json!(true));
    object.insert("path".to_owned(), json!([]));
    object.insert("message".to_owned(), json!("Invalid input"));
    SchemaIssue { value: Value::Object(object), continues: true }
}

pub(crate) fn schema_issues(schema: &Schema, value: Option<&Value>) -> Vec<SchemaIssue> {
    match schema {
        Schema::Optional(inner) => match value {
            None => Vec::new(),
            Some(value) => schema_issues(inner, Some(value)),
        },
        Schema::String => match value {
            Some(Value::String(_)) => Vec::new(),
            _ => vec![SchemaIssue::invalid_type("string", &[])],
        },
        Schema::Boolean => match value {
            Some(Value::Bool(_)) => Vec::new(),
            _ => vec![SchemaIssue::invalid_type("boolean", &[])],
        },
        Schema::Number => match value {
            Some(Value::Number(_)) => Vec::new(),
            _ => vec![SchemaIssue::invalid_type("number", &[])],
        },
        Schema::SafeInt => match value {
            Some(Value::Number(number)) => match number.as_f64() {
                Some(value) if !value.is_finite() || value.fract() != 0.0 => {
                    vec![SchemaIssue {
                        value: json!({
                            "expected": "int",
                            "format": "safeint",
                            "code": "invalid_type",
                            "path": [],
                            "message": "Invalid input",
                        }),
                        continues: false,
                    }]
                }
                Some(value) if value > 9_007_199_254_740_991.0 => {
                    vec![safe_int_range_issue("too_big", "maximum", 9_007_199_254_740_991)]
                }
                Some(value) if value < -9_007_199_254_740_991.0 => {
                    vec![safe_int_range_issue("too_small", "minimum", -9_007_199_254_740_991)]
                }
                Some(_) => Vec::new(),
                None => vec![SchemaIssue::invalid_type("number", &[])],
            },
            _ => vec![SchemaIssue::invalid_type("number", &[])],
        },
        Schema::UnitInterval => match value {
            Some(Value::Number(number)) => match number.as_f64() {
                None => vec![SchemaIssue::invalid_type("number", &[])],
                Some(value) if value < 0.0 => vec![SchemaIssue {
                    value: json!({
                        "origin": "number",
                        "code": "too_small",
                        "minimum": 0,
                        "inclusive": true,
                        "path": [],
                        "message": "Invalid input",
                    }),
                    continues: true,
                }],
                Some(value) if value > 1.0 => vec![SchemaIssue {
                    value: json!({
                        "origin": "number",
                        "code": "too_big",
                        "maximum": 1,
                        "inclusive": true,
                        "path": [],
                        "message": "Invalid input",
                    }),
                    continues: true,
                }],
                Some(_) => Vec::new(),
            },
            _ => vec![SchemaIssue::invalid_type("number", &[])],
        },
        Schema::NonNegativeInt => match value {
            Some(Value::Number(number)) => match number.as_f64() {
                None => vec![SchemaIssue::invalid_type("number", &[])],
                Some(value) if !value.is_finite() || value.fract() != 0.0 => {
                    vec![SchemaIssue {
                        value: json!({
                            "expected": "int",
                            "format": "safeint",
                            "code": "invalid_type",
                            "path": [],
                            "message": "Invalid input",
                        }),
                        continues: false,
                    }]
                }
                Some(value) => {
                    let mut issues = Vec::new();
                    if value > 9_007_199_254_740_991.0 {
                        issues.push(safe_int_range_issue(
                            "too_big",
                            "maximum",
                            9_007_199_254_740_991,
                        ));
                    } else if value < -9_007_199_254_740_991.0 {
                        issues.push(safe_int_range_issue(
                            "too_small",
                            "minimum",
                            -9_007_199_254_740_991,
                        ));
                    }
                    // zod's non-aborting safeint check is followed by the
                    // min-0 check.
                    if value < 0.0 {
                        issues.push(SchemaIssue {
                            value: json!({
                                "origin": "number",
                                "code": "too_small",
                                "minimum": 0,
                                "inclusive": true,
                                "path": [],
                                "message": "Invalid input",
                            }),
                            continues: true,
                        });
                    }
                    issues
                }
            },
            _ => vec![SchemaIssue::invalid_type("number", &[])],
        },
        Schema::Literal(expected) => match value {
            Some(Value::String(text)) if text == expected => Vec::new(),
            _ => vec![SchemaIssue::invalid_value(&[*expected], &[])],
        },
        Schema::Base64 => match value {
            Some(Value::String(text)) if js_atob_valid(text) => Vec::new(),
            Some(Value::String(_)) => {
                vec![SchemaIssue::custom(&[], "Invalid Base64 string", true)]
            }
            _ => vec![SchemaIssue::invalid_type("string", &[])],
        },
        Schema::IsoDateTime => match value {
            Some(Value::String(text)) if iso_datetime_with_offset_valid(text) => Vec::new(),
            Some(Value::String(_)) => vec![SchemaIssue::invalid_format(
                "datetime",
                ZOD_ISO_DATETIME_WITH_OFFSET_PATTERN,
                "Invalid input",
                &[],
            )],
            _ => vec![SchemaIssue::invalid_type("string", &[])],
        },
        Schema::Enum(values) => match value {
            Some(Value::String(text)) if values.contains(&text.as_str()) => Vec::new(),
            _ => vec![SchemaIssue::invalid_value(values, &[])],
        },
        Schema::Array(element) => match value {
            Some(Value::Array(items)) => {
                let mut out = Vec::new();
                for (index, item) in items.iter().enumerate() {
                    for issue in schema_issues(element, Some(item)) {
                        out.push(issue.with_prefix(json!(index)));
                    }
                }
                out
            }
            _ => vec![SchemaIssue::invalid_type("array", &[])],
        },
        Schema::Object(fields) => match value {
            Some(Value::Object(map)) => {
                let mut out = Vec::new();
                for (key, field_schema) in fields {
                    for issue in schema_issues(field_schema, map.get(*key)) {
                        out.push(issue.with_prefix(json!(key)));
                    }
                }
                out
            }
            _ => vec![SchemaIssue::invalid_type("object", &[])],
        },
        Schema::Record => match value {
            Some(Value::Object(_)) => Vec::new(),
            _ => vec![SchemaIssue::invalid_type("record", &[])],
        },
        Schema::RecordOf(inner) => match value {
            Some(Value::Object(map)) => {
                let mut out = Vec::new();
                for key in map.keys() {
                    // Zod's record parse iterates Reflect.ownKeys and skips
                    // `__proto__` without validating its value.
                    if key == "__proto__" {
                        continue;
                    }
                    for issue in schema_issues(inner, map.get(key.as_str())) {
                        out.push(issue.with_prefix(json!(key)));
                    }
                }
                out
            }
            _ => vec![SchemaIssue::invalid_type("record", &[])],
        },
        Schema::Union(options) => {
            let mut branches: Vec<Vec<SchemaIssue>> = Vec::new();
            for option in options {
                let issues = schema_issues(option, value);
                if issues.is_empty() {
                    return Vec::new();
                }
                branches.push(issues);
            }
            // Zod collapses a union to its one non-aborting branch: an issue
            // whose `continue` stays true (the base64 refine) lets that
            // branch's issues through without the invalid_union wrapper.
            let continuing: Vec<&Vec<SchemaIssue>> = branches
                .iter()
                .filter(|issues| issues.iter().all(|issue| issue.continues))
                .collect();
            if continuing.len() == 1 {
                return continuing[0].clone();
            }
            let errors: Vec<Value> = branches
                .iter()
                .map(|issues| {
                    Value::Array(issues.iter().map(|issue| issue.value.clone()).collect())
                })
                .collect();
            vec![SchemaIssue::invalid_union(&errors, &[])]
        }
    }
}

pub(crate) fn annotations_schema() -> Schema {
    Schema::Object(vec![
        (
            "audience",
            Schema::Optional(Box::new(Schema::Array(Box::new(Schema::Enum(&[
                "user",
                "assistant",
            ]))))),
        ),
        ("priority", Schema::Optional(Box::new(Schema::UnitInterval))),
        ("lastModified", Schema::Optional(Box::new(Schema::IsoDateTime))),
    ])
}

/// The reference's date table plus its optional-seconds time, in the
/// `ZodISODateTime({offset: true})` form the annotations schema uses: a `Z` or
/// `+/-HH:MM` suffix is required and the local (offset-less) form is not
/// accepted. Zod compiles `\d` in JS as ASCII digits, so the classes spell
/// `[0-9]` here.
pub(crate) const ISO_DATETIME_WITH_OFFSET_PATTERN: &str = concat!(
    "^(?:(?:[0-9][0-9][2468][048]|[0-9][0-9][13579][26]|[0-9][0-9]0[48]|",
    "[02468][048]00|[13579][26]00)-02-29|",
    "[0-9]{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12][0-9]|3[01])|",
    "(?:0[469]|11)-(?:0[1-9]|[12][0-9]|30)|",
    "(?:02)-(?:0[1-9]|1[0-9]|2[0-8])))",
    "T(?:[01][0-9]|2[0-3]):[0-5][0-9](?::[0-5][0-9](?:\\.[0-9]+)?)?",
    "(?:Z|([+-](?:[01][0-9]|2[0-3]):[0-5][0-9]))$"
);

/// The reference's `ZodISODateTime({offset: true})` regex source as zod
/// reports it in an `invalid_format` issue: the `\d` spelling, wrapped in
/// slashes, with the default `Invalid input` message.
pub(crate) const ZOD_ISO_DATETIME_WITH_OFFSET_PATTERN: &str = r"/^(?:(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|(?:02)-(?:0[1-9]|1\d|2[0-8])))T(?:(?:[01]\d|2[0-3]):[0-5]\d(?::[0-5]\d(?:\.\d+)?)?(?:Z|([+-](?:[01]\d|2[0-3]):[0-5]\d)))$/";

pub(crate) fn iso_datetime_with_offset_valid(text: &str) -> bool {
    static PATTERN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| regex::Regex::new(ISO_DATETIME_WITH_OFFSET_PATTERN).ok())
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

pub(crate) fn icon_schema() -> Schema {
    Schema::Object(vec![
        ("src", Schema::String),
        ("mimeType", Schema::Optional(Box::new(Schema::String))),
        ("sizes", Schema::Optional(Box::new(Schema::Array(Box::new(Schema::String))))),
        ("theme", Schema::Optional(Box::new(Schema::Enum(&["light", "dark"])))),
    ])
}

pub(crate) fn text_block_schema() -> Schema {
    Schema::Object(vec![
        ("type", Schema::Literal("text")),
        ("text", Schema::String),
        ("annotations", Schema::Optional(Box::new(annotations_schema()))),
        ("_meta", Schema::Optional(Box::new(Schema::Record))),
    ])
}

pub(crate) fn image_block_schema() -> Schema {
    Schema::Object(vec![
        ("type", Schema::Literal("image")),
        ("data", Schema::Base64),
        ("mimeType", Schema::String),
        ("annotations", Schema::Optional(Box::new(annotations_schema()))),
        ("_meta", Schema::Optional(Box::new(Schema::Record))),
    ])
}

pub(crate) fn audio_block_schema() -> Schema {
    Schema::Object(vec![
        ("type", Schema::Literal("audio")),
        ("data", Schema::Base64),
        ("mimeType", Schema::String),
        ("annotations", Schema::Optional(Box::new(annotations_schema()))),
        ("_meta", Schema::Optional(Box::new(Schema::Record))),
    ])
}

pub(crate) fn resource_text_schema() -> Schema {
    Schema::Object(vec![
        ("uri", Schema::String),
        ("mimeType", Schema::Optional(Box::new(Schema::String))),
        ("_meta", Schema::Optional(Box::new(Schema::Record))),
        ("text", Schema::String),
    ])
}

pub(crate) fn resource_blob_schema() -> Schema {
    Schema::Object(vec![
        ("uri", Schema::String),
        ("mimeType", Schema::Optional(Box::new(Schema::String))),
        ("_meta", Schema::Optional(Box::new(Schema::Record))),
        ("blob", Schema::Base64),
    ])
}

pub(crate) fn resource_link_schema() -> Schema {
    Schema::Object(vec![
        ("name", Schema::String),
        ("title", Schema::Optional(Box::new(Schema::String))),
        ("icons", Schema::Optional(Box::new(Schema::Array(Box::new(icon_schema()))))),
        ("uri", Schema::String),
        ("description", Schema::Optional(Box::new(Schema::String))),
        ("mimeType", Schema::Optional(Box::new(Schema::String))),
        ("size", Schema::Optional(Box::new(Schema::Number))),
        ("annotations", Schema::Optional(Box::new(annotations_schema()))),
        ("_meta", Schema::Optional(Box::new(Schema::Object(Vec::new())))),
        ("type", Schema::Literal("resource_link")),
    ])
}

pub(crate) fn resource_block_schema() -> Schema {
    Schema::Object(vec![
        ("type", Schema::Literal("resource")),
        ("resource", Schema::Union(vec![resource_text_schema(), resource_blob_schema()])),
        ("annotations", Schema::Optional(Box::new(annotations_schema()))),
        ("_meta", Schema::Optional(Box::new(Schema::Record))),
    ])
}

pub(crate) fn content_block_schema() -> Schema {
    Schema::Union(vec![
        text_block_schema(),
        image_block_schema(),
        audio_block_schema(),
        resource_link_schema(),
        resource_block_schema(),
    ])
}

pub(crate) fn meta_schema() -> Schema {
    Schema::Object(vec![
        (
            "progressToken",
            Schema::Optional(Box::new(Schema::Union(vec![Schema::String, Schema::SafeInt]))),
        ),
        (
            "io.modelcontextprotocol/related-task",
            Schema::Optional(Box::new(Schema::Object(vec![("taskId", Schema::String)]))),
        ),
    ])
}

pub(crate) fn call_tool_result_schema() -> Schema {
    Schema::Object(vec![
        ("_meta", Schema::Optional(Box::new(meta_schema()))),
        ("content", Schema::Array(Box::new(content_block_schema()))),
        ("structuredContent", Schema::Optional(Box::new(Schema::Record))),
        ("isError", Schema::Optional(Box::new(Schema::Boolean))),
    ])
}

/// The reference's schema for an `mcp_read_resource` result:
/// `{contents: [{uri, mimeType?, text?, blob?, _meta?}]}`.
pub(crate) fn read_resource_result_schema() -> Schema {
    Schema::Object(vec![(
        "contents",
        Schema::Array(Box::new(Schema::Object(vec![
            ("uri", Schema::String),
            ("mimeType", Schema::Optional(Box::new(Schema::String))),
            ("text", Schema::Optional(Box::new(Schema::String))),
            ("blob", Schema::Optional(Box::new(Schema::String))),
            ("_meta", Schema::Optional(Box::new(Schema::Record))),
        ]))),
    )])
}

/// The validated and projected `mcp_read_resource` result: the schema check,
/// each content projected in reference order `uri`, `mimeType`, `text`,
/// `blob`, `_meta` with unknown fields dropped and absent keys omitted, then
/// the 10,485,760 UTF-16-unit cap over the projected `contents` array.
pub(crate) fn read_control_resource_result(result: &Value) -> Result<Value, String> {
    let issues = schema_issues(&read_resource_result_schema(), Some(result));
    if !issues.is_empty() {
        let values: Vec<Value> = issues.into_iter().map(|issue| issue.value).collect();
        let pretty = json_pretty(&Value::Array(values)).unwrap_or_default();
        return Err(format!("mcp_read_resource: Invalid result for resources/read: {pretty}"));
    }
    let contents: Vec<Value> = result
        .get("contents")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|content| {
                    let mut projected = Map::new();
                    for key in ["uri", "mimeType", "text", "blob", "_meta"] {
                        if let Some(value) = content.get(key) {
                            projected.insert(key.to_owned(), value.clone());
                        }
                    }
                    Value::Object(projected)
                })
                .collect()
        })
        .unwrap_or_default();
    let serialized = json_text(&Value::Array(contents.clone()));
    if utf16_len(&serialized) > CONTROL_RESOURCE_MAX_CHARS {
        return Err(format!(
            "mcp_read_resource: the resource exceeds the {CONTROL_RESOURCE_MAX_CHARS}-character limit"
        ));
    }
    Ok(json!({ "contents": contents }))
}

/// The reference's `GetPromptResultSchema`: `{_meta?, description?,
/// messages: [{role: "user" | "assistant", content: ContentBlock}]}`. Each
/// message's `content` is one content block, not an array; the reference SDK
/// validates every `prompts/get` result against this schema.
pub(crate) fn get_prompt_result_schema() -> Schema {
    Schema::Object(vec![
        ("_meta", Schema::Optional(Box::new(meta_schema()))),
        ("description", Schema::Optional(Box::new(Schema::String))),
        (
            "messages",
            Schema::Array(Box::new(Schema::Object(vec![
                ("role", Schema::Enum(&["user", "assistant"])),
                ("content", content_block_schema()),
            ]))),
        ),
    ])
}

/// The 2026-07-28 era's `GetPromptResultSchema`: the legacy shape plus a loose
/// object `_meta` and the string `resultType`.
pub(crate) fn modern_get_prompt_result_schema() -> Schema {
    Schema::Object(vec![
        ("_meta", Schema::Optional(Box::new(Schema::Object(Vec::new())))),
        ("resultType", Schema::Optional(Box::new(Schema::String))),
        ("description", Schema::Optional(Box::new(Schema::String))),
        (
            "messages",
            Schema::Array(Box::new(Schema::Object(vec![
                ("role", Schema::Enum(&["user", "assistant"])),
                ("content", content_block_schema()),
            ]))),
        ),
    ])
}

/// The era-independent `resources/read` contents array: a text resource or
/// a base64 blob resource (`resource_text_schema` / `resource_blob_schema`).
pub(crate) fn read_resource_contents_schema() -> Schema {
    Schema::Array(Box::new(Schema::Union(vec![resource_text_schema(), resource_blob_schema()])))
}

/// The legacy era's `ReadResourceResultSchema`: `{_meta?, contents}`. Zod
/// strips unknown keys, so a legacy `resultType` is ignored.
pub(crate) fn legacy_read_resource_result_schema() -> Schema {
    Schema::Object(vec![
        ("_meta", Schema::Optional(Box::new(meta_schema()))),
        ("contents", read_resource_contents_schema()),
    ])
}

/// The 2026-07-28 era's `ReadResourceResultSchema`: the cacheability pair is
/// required beside `contents`, and `_meta` is a loose object with the string
/// `resultType`.
pub(crate) fn modern_read_resource_result_schema() -> Schema {
    Schema::Object(vec![
        ("_meta", Schema::Optional(Box::new(Schema::Object(Vec::new())))),
        ("resultType", Schema::Optional(Box::new(Schema::String))),
        ("ttlMs", Schema::NonNegativeInt),
        ("cacheScope", Schema::Enum(&["public", "private"])),
        ("contents", read_resource_contents_schema()),
    ])
}

/// The reference's modern `decodeResult` envelope check: a modern result is a
/// plain object carrying a string `resultType`.
/// `complete` passes this gate. A modern request driver already fulfils a
/// conformant `input_required` before this validator runs; a body reaching
/// this gate directly decodes through the shared `input_required` decode
/// (malformed keeps the decodeResult carries-neither sentence; a conformant
/// one is rejected as unsupported rather than validated as complete). `task`
/// and any other kind are unsupported for a method with no task support.
/// Returns the reference's sentence on failure.
pub(crate) fn modern_result_envelope_failure(method: &str, result: &Value) -> Option<String> {
    if !result.is_object() {
        return Some(format!("Invalid result for {method}: not an object"));
    }
    let Some(result_type) = result.get("resultType") else {
        return Some(format!(
            "Invalid result for {method}: missing required resultType \u{2014} servers implementing protocol revision 2026-07-28 MUST include it (the absent-means-complete bridge applies only to earlier-revision servers)"
        ));
    };
    let Some(result_type) = result_type.as_str() else {
        return Some(format!("Invalid result for {method}: non-string resultType"));
    };
    match result_type {
        "complete" => None,
        "input_required" => match decode_modern_input_required_result(method, result.clone()) {
            DecodedModernResult::Invalid(message) => Some(message),
            DecodedModernResult::InputRequired { .. } => {
                Some(format!("Unsupported result type 'input_required' for {method}"))
            }
            DecodedModernResult::Complete(_) => None,
        },
        // `task` is rejected for a method with no task support with the same
        // sentence as any other unsupported kind.
        other => Some(format!("Unsupported result type '{other}' for {method}")),
    }
}

/// Validates a result against one method schema and renders the reference's
/// `Invalid result for {method}: <pretty zod issues>` sentence on failure.
pub(crate) fn result_schema_failure(
    method: &str,
    schema: &Schema,
    result: &Value,
) -> Option<String> {
    let issues = schema_issues(schema, Some(result));
    if issues.is_empty() {
        return None;
    }
    let values: Vec<Value> = issues.into_iter().map(|issue| issue.value).collect();
    let pretty = json_pretty(&Value::Array(values)).unwrap_or_default();
    Some(format!("Invalid result for {method}: {pretty}"))
}

/// The `prompts/get` result validation: a modern connection decodes the
/// `resultType` envelope before its modern schema; a legacy one validates the
/// legacy schema and ignores `resultType`.
pub(crate) fn prompt_result_failure(result: &Value, modern: bool) -> Option<String> {
    if modern {
        if let Some(reason) = modern_result_envelope_failure("prompts/get", result) {
            return Some(reason);
        }
        return result_schema_failure("prompts/get", &modern_get_prompt_result_schema(), result);
    }
    result_schema_failure("prompts/get", &get_prompt_result_schema(), result)
}

/// The transport a prompt command's `prompts/get` runs over, for the error
/// class the reference SDK wraps a failed request in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PromptTransport {
    Stdio,
    Ws,
    StreamableHttp,
    Sse,
}

impl PromptTransport {
    pub(crate) fn of(client: &Client) -> Self {
        match client {
            Client::Stdio(_) => Self::Stdio,
            Client::Ws(_) => Self::Ws,
            Client::Remote(remote) => match remote.kind {
                RemoteKind::Http => Self::StreamableHttp,
                RemoteKind::Sse => Self::Sse,
            },
        }
    }
}

/// The reference's `String(error)` rendering of a failed `prompts/get`
/// request: the reference SDK's client rejects a transport close with
/// `SdkError(ConnectionClosed, "Connection closed")`, the streamable-HTTP
/// transport's POST failure with an `SdkHttpError`, and the legacy SSE
/// transport's POST failure is a plain `Error`. Unclassified sentences pass
/// through unchanged.
pub(crate) fn prompt_request_failure_sentence(transport: PromptTransport, error: String) -> String {
    match transport {
        PromptTransport::Stdio | PromptTransport::Ws if error == "Connection closed" => {
            format!("SdkError: {error}")
        }
        PromptTransport::StreamableHttp if error.starts_with("Error POSTing to endpoint:") => {
            format!("SdkHttpError: {error}")
        }
        PromptTransport::Sse if error.starts_with("Error POSTing to endpoint (HTTP ") => {
            format!("Error: {error}")
        }
        _ => error,
    }
}

/// The reference's sentence for a prompt command whose server is not connected
/// when its expansion runs: it resolves the connection first and throws a
/// TelemetrySafeError.
pub(crate) fn prompt_connection_sentence(server: &str, status: Option<ConnectionStatus>) -> String {
    match status {
        Some(ConnectionStatus::NeedsAuth) => {
            format!("TelemetrySafeError: MCP server \"{server}\" needs authentication")
        }
        Some(ConnectionStatus::Disabled) => format!(
            "TelemetrySafeError: MCP server \"{server}\" is disabled \u{2014} re-enable it via /mcp to use its tools"
        ),
        _ => format!("TelemetrySafeError: MCP server \"{server}\" is not connected"),
    }
}

/// The reference SDK's default per-request timeout (60000 ms in the
/// reference), bounding each control request round (`prompts/get`,
/// `resources/read`).
pub(crate) const PROMPT_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// One request round bounded by a caller-computed deadline, so a wait for the
/// per-server client lock and the request round share one bound. A round that
/// outlives the deadline fails as `InputRequiredError::Timeout`, which the
/// lane renders as its reference SDK timeout sentence.
pub(crate) async fn request_round_within_deadline<T>(
    deadline: tokio::time::Instant,
    request: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, InputRequiredError> {
    match tokio::time::timeout_at(deadline, request).await {
        Ok(Ok(value)) => Ok(value),
        // A transport that enforces the round deadline itself answers the
        // same timeout sentence `until` uses; keep it in the timeout class
        // the lane renders as its SDK timeout sentence.
        Ok(Err(message)) if message == MCP_TIMEOUT_SENTENCE => Err(InputRequiredError::Timeout),
        Ok(Err(message)) => Err(InputRequiredError::Request(message)),
        Err(_) => Err(InputRequiredError::Timeout),
    }
}

/// `atob`'s forgiving-base64 acceptance: ASCII whitespace is dropped, one or
/// two trailing pads are dropped when the length divides by four, a length of
/// one mod four fails, and every remaining byte must be in the alphabet.
pub(crate) fn js_atob_valid(text: &str) -> bool {
    let filtered: Vec<u8> =
        text.bytes().filter(|byte| !matches!(byte, 0x09 | 0x0a | 0x0c | 0x0d | 0x20)).collect();
    let mut end = filtered.len();
    if end % 4 == 0 && end >= 2 && filtered[end - 1] == b'=' {
        end -= 1;
        if end >= 1 && filtered[end - 1] == b'=' {
            end -= 1;
        }
    }
    if end % 4 == 1 {
        return false;
    }
    filtered[..end].iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'+' | b'/'))
}

/// The `CallToolResultWireSchema` bridge: an object without `content` (and
/// without another result family's keys) defaults to `content: []`; a body
/// carrying `task`, `inputRequests` or `requestState` but no content is the
/// superRefine custom issue. Other shapes pass through to the object schema.
pub(crate) fn bridge_tool_call_result(result: &Value) -> Result<Value, Vec<SchemaIssue>> {
    let Some(object) = result.as_object() else {
        return Ok(result.clone());
    };
    if object.contains_key("content") {
        return Ok(result.clone());
    }
    for family in ["task", "inputRequests", "requestState"] {
        if object.contains_key(family) {
            let issue = SchemaIssue {
                value: json!({
                    "code": "custom",
                    "message": format!("content is required when the body carries '{family}' \u{2014} another result family cannot default into an empty tools/call success"),
                    "path": [],
                }),
                continues: true,
            };
            return Err(vec![issue]);
        }
    }
    let mut object = object.clone();
    object.insert("content".to_owned(), json!([]));
    Ok(Value::Object(object))
}

/// The `McpResponseSchemaError` sentence around the pretty JSON issues.
pub(crate) fn schema_error(server: &str, issues: Vec<SchemaIssue>) -> String {
    let values: Vec<Value> = issues.into_iter().map(|issue| issue.value).collect();
    let pretty = json_pretty(&Value::Array(values)).unwrap_or_default();
    format!(
        "MCP server \"{server}\" returned a malformed result that failed schema validation: Invalid result for tools/call: {pretty}"
    )
}

/// Validate one `tools/call` result the way the reference SDK does,
/// returning the bridged result or the schema-error sentence (measured
/// 2026-12-21).
#[allow(
    clippy::needless_pass_by_value,
    reason = "callers hand the decode's owned result to validate; borrowing would touch call sites outside this module"
)]
pub(crate) fn validate_tool_call_result(server: &str, result: Value) -> Result<Value, String> {
    let bridged = match bridge_tool_call_result(&result) {
        Ok(bridged) => bridged,
        Err(issues) => return Err(schema_error(server, issues)),
    };
    let issues = schema_issues(&call_tool_result_schema(), Some(&bridged));
    if issues.is_empty() { Ok(bridged) } else { Err(schema_error(server, issues)) }
}

#[cfg(test)]
mod tests {
    use super::{
        AbandonOutcome, Incoming, MAX_POISONED_IDS, ResponseRouter, STDERR_LINE_CAP, WriteProgress,
        drain_stderr, read_stderr_line,
    };

    #[test]
    fn a_write_abandoned_before_its_first_poll_writes_nothing_and_leaves_the_connection_open() {
        let progress = WriteProgress::new();
        assert_eq!(progress.abandon(), AbandonOutcome::LeaveOpen);
        assert!(
            !progress.begin(),
            "an admitted first poll sees the abandonment and exits without writing"
        );
    }

    #[test]
    fn a_write_abandoned_after_starting_requires_teardown() {
        let progress = WriteProgress::new();
        assert!(progress.begin(), "the first poll claims the write");
        assert_eq!(progress.abandon(), AbandonOutcome::TearDown);
    }

    #[test]
    fn a_write_abandoned_after_completing_leaves_the_connection_open() {
        let progress = WriteProgress::new();
        assert!(progress.begin(), "the first poll claims the write");
        progress.complete();
        assert_eq!(progress.abandon(), AbandonOutcome::LeaveOpen);
    }

    #[test]
    fn the_poisoned_set_evicts_the_oldest_id_at_the_bound() {
        let router = ResponseRouter::new();
        let newest = u64::try_from(MAX_POISONED_IDS).expect("the bound fits u64") + 10;
        for id in 0..=newest {
            router.route(Incoming::Poison(id));
            let key = id.to_string();
            assert!(router.lock().take(&key).is_none(), "a poisoned id never settles");
        }
        {
            let state = router.lock();
            assert_eq!(state.poisoned.len(), MAX_POISONED_IDS);
            assert!(!state.poisoned.contains("0"), "the oldest id is evicted at the bound");
            assert!(state.poisoned.contains(&newest.to_string()), "the newest id stays remembered");
        }
        let blocked = serde_json::json!({"jsonrpc": "2.0", "id": newest, "result": {}});
        router.route(Incoming::Message(blocked));
        assert!(
            router.lock().take(&newest.to_string()).is_none(),
            "a later answer for a remembered poisoned id is dropped"
        );
        router.close("Connection closed");
        assert!(router.lock().poisoned.is_empty(), "close clears the remembered poisons");
    }

    #[tokio::test]
    async fn a_stderr_line_longer_than_the_cap_is_discarded_while_the_drain_keeps_reading() {
        use tokio::io::{AsyncWriteExt, BufReader, duplex};

        let (client, mut server) = duplex(256);
        let writer = tokio::spawn(async move {
            let mut data = vec![b'a'; 100];
            data.push(b'\n');
            data.extend_from_slice(b"short\n");
            server.write_all(&data).await.expect("write stderr");
            server.shutdown().await.expect("close stderr");
        });
        let mut reader = BufReader::new(client);
        let mut kept = Vec::new();
        let discarded = read_stderr_line(&mut reader, &mut kept, 8)
            .await
            .expect("the long line reads")
            .expect("a line was read");
        assert_eq!(kept.len(), 8, "only the cap is kept");
        assert_eq!(discarded, 93, "the rest of the long line is discarded");
        let discarded = read_stderr_line(&mut reader, &mut kept, 8)
            .await
            .expect("the next line reads")
            .expect("a line was read");
        assert_eq!(kept.as_slice(), b"short\n");
        assert_eq!(discarded, 0);
        assert_eq!(read_stderr_line(&mut reader, &mut kept, 8).await.expect("eof"), None);
        writer.await.expect("writer task");
    }

    #[tokio::test]
    async fn draining_a_huge_stderr_line_reads_to_eof() {
        use tokio::io::{AsyncWriteExt, BufReader, duplex};

        let (client, mut server) = duplex(256);
        let writer = tokio::spawn(async move {
            server
                .write_all(&vec![b'x'; STDERR_LINE_CAP + 1024])
                .await
                .expect("write the huge line");
            server.write_all(b"\n").await.expect("end the line");
            server.shutdown().await.expect("close stderr");
        });
        drain_stderr(BufReader::new(client)).await;
        writer.await.expect("the drain reads the huge line to eof");
    }

    #[tokio::test]
    async fn drain_stderr_discards_an_over_cap_line_and_still_drains_later_lines() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::{Context, Poll};

        use tokio::io::{AsyncBufRead, AsyncRead, AsyncWriteExt, BufReader, ReadBuf, duplex};

        struct Counting {
            inner: BufReader<tokio::io::DuplexStream>,
            newlines: Arc<AtomicUsize>,
        }

        impl AsyncRead for Counting {
            fn poll_read(
                mut self: std::pin::Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut ReadBuf<'_>,
            ) -> Poll<std::io::Result<()>> {
                std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
            }
        }

        impl AsyncBufRead for Counting {
            fn poll_fill_buf(
                self: std::pin::Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<std::io::Result<&[u8]>> {
                std::pin::Pin::new(&mut self.get_mut().inner).poll_fill_buf(cx)
            }

            fn consume(self: std::pin::Pin<&mut Self>, amt: usize) {
                let this = self.get_mut();
                let mut newlines = 0_usize;
                let end = amt.min(this.inner.buffer().len());
                for byte in &this.inner.buffer()[..end] {
                    if *byte == b'\n' {
                        newlines += 1;
                    }
                }
                this.newlines.fetch_add(newlines, Ordering::SeqCst);
                std::pin::Pin::new(&mut this.inner).consume(amt);
            }
        }

        let (client, mut server) = duplex(256);
        let writer = tokio::spawn(async move {
            let mut data = vec![b'x'; STDERR_LINE_CAP + 1024];
            data.push(b'\n');
            data.extend_from_slice(b"short\n");
            data.extend_from_slice(b"tail\n");
            server.write_all(&data).await.expect("write stderr");
            server.shutdown().await.expect("close stderr");
        });
        let newlines = Arc::new(AtomicUsize::new(0));
        let reader = Counting { inner: BufReader::new(client), newlines: Arc::clone(&newlines) };
        drain_stderr(reader).await;
        writer.await.expect("the drain writes the whole stream");
        assert_eq!(
            newlines.load(Ordering::SeqCst),
            3,
            "the over-cap line is discarded while both later lines drain"
        );
    }
}
