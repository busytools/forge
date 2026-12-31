//! The MCP wire names and server capability checks, the `McpHost`
//! permission-override and instructions reads, the per-connection
//! `notifications/tools/list_changed` gate and notice queue, and the
//! tools-changed supervisor with its per-connection refetch pacer.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::config::{DeferredToolsOwner, McpHost};
use crate::host::Mode;
use crate::support::{js_truthy, locale_compare};
use crate::transport::{ConnectionStatus, McpServer};

impl McpHost {
    pub fn is_empty(&self) -> bool {
        self.read_servers().is_empty()
    }

    /// Stores (or clears, for `None`) a server's control-channel permission
    /// pin, keyed by the exact name the request carried. Returns whether a pin
    /// was already present.
    pub fn set_permission_mode_override(&self, name: &str, mode: Option<Mode>) -> bool {
        let mut overrides = self
            .permission_mode_overrides
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let had = overrides.contains_key(name);
        match mode {
            Some(mode) => {
                overrides.insert(name.to_owned(), mode);
            }
            None => {
                overrides.remove(name);
            }
        }
        had
    }

    /// The pin for one server, by its exact registered name.
    pub fn permission_mode_override(&self, name: &str) -> Option<Mode> {
        self.permission_mode_overrides
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .copied()
    }

    /// Whether a server with this name is configured or connected.
    pub fn has_server(&self, name: &str) -> bool {
        self.init_servers().iter().any(|row| row["name"].as_str() == Some(name))
    }

    /// The `system init` `mcp_servers` array.
    pub fn init_servers(&self) -> Vec<Value> {
        self.read_servers()
            .iter()
            .map(|server| {
                // The init frame reports the settled state, not the status
                // surface's startup hold: the reference's first turn starts
                // once its prewait has seen the connect, and a healthy project
                // stdio server's init row reads `connected` (measured
                // 2026-12-08), where an early `mcp_status` answer reads
                // `pending`.
                json!({
                    "name": server.name,
                    "status": server.status.as_str(),
                    "source": server.source,
                })
            })
            .collect()
    }

    /// The reference collector's view - every connected server's name paired
    /// with its truthy instructions (`instructions: ""` is skipped, matching
    /// the reference's falsy check).
    pub fn instructions_state(&self) -> Vec<(String, Option<String>)> {
        self.read_servers()
            .iter()
            .filter(|server| server.status == ConnectionStatus::Connected)
            .map(|server| {
                (
                    server.name.clone(),
                    server.instructions.as_ref().filter(|text| !text.is_empty()).cloned(),
                )
            })
            .collect()
    }

    /// The connected servers' instructions, sorted by server name as the
    /// reference reports them. Empty-string instructions are skipped, matching
    /// the reference's falsy check.
    pub fn instructions(&self) -> Vec<(String, String)> {
        let mut instructions: Vec<(String, String)> = self
            .instructions_state()
            .into_iter()
            .filter_map(|(name, text)| text.map(|text| (name, text)))
            .collect();
        instructions.sort_by(|left, right| locale_compare(&left.0, &right.0));
        instructions
    }
}

/// The reference's wire-name rule: every UTF-16 unit outside `[A-Za-z0-9_-]`
/// becomes `_`. Both parts of an `mcp__<server>__<tool>` name go through it
/// (measured 2026-12-02: a tool named `dot.tool` is advertised as
/// `mcp__...__dot_tool`).
pub(crate) fn wire_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for unit in name.encode_utf16() {
        let safe = unit == u16::from(b'_')
            || unit == u16::from(b'-')
            || u8::try_from(unit).is_ok_and(|byte| byte.is_ascii_alphanumeric());
        out.push(if safe { char::from_u32(u32::from(unit)).unwrap_or('_') } else { '_' });
    }
    out
}

/// The servers a name resolves to - the exact registered name first, else
/// every server whose wire-name form matches the requested name's (both sides
/// through `wire_name`). `RefreshMcpTools`
/// and the resource tools share this lookup.
pub(crate) fn matching_servers<'a>(servers: &'a [McpServer], name: &str) -> Vec<&'a McpServer> {
    let exact: Vec<&McpServer> = servers.iter().filter(|entry| entry.name == name).collect();
    if !exact.is_empty() {
        return exact;
    }
    let wire = wire_name(name);
    servers.iter().filter(|entry| wire_name(&entry.name) == wire).collect()
}

/// The reference's `serverDeclaresDirectoryRead`: the server's capabilities
/// carry `extensions["io.modelcontextprotocol/skills"].directoryRead === true`
/// (measured 2026-12-22).
pub(crate) fn server_declares_directory_read(capabilities: &Value) -> bool {
    capabilities
        .get("extensions")
        .and_then(|extensions| extensions.get("io.modelcontextprotocol/skills"))
        .and_then(Value::as_object)
        .is_some_and(|skills| skills.get("directoryRead") == Some(&Value::Bool(true)))
}

/// Whether the server's handshake advertises a named capability: the
/// reference's `!capabilities?.tools` / `?.resources` / `?.prompts` gates use
/// JS truthiness, so an object or array (even empty) advertises the
/// capability while a missing, null, false, zero or empty-string member does
/// not.
pub(crate) fn capability_advertised(capabilities: &Value, key: &str) -> bool {
    capabilities.get(key).is_some_and(js_truthy)
}

/// Whether the server's initialize result advertises `capabilities.tools`:
/// the reference's `fetchToolsForClient` returns no tools without a wire call
/// when `!capabilities?.tools` is JS-falsy.
pub(crate) fn tools_capability_advertised(capabilities: &Value) -> bool {
    capability_advertised(capabilities, "tools")
}

/// Whether `capabilities[section].listChanged` is JS-truthy: the reference's
/// `listChanged` conditions are truthy (`capabilities?.tools?.listChanged &&`
/// and its inverse `continue` guard), so a non-boolean truthy value
/// advertises the section.
pub(crate) fn list_changed_advertised(capabilities: &Value, section: &str) -> bool {
    capabilities.get(section).and_then(|section| section.get("listChanged")).is_some_and(js_truthy)
}

/// Whether `capabilities.tools.listChanged` is JS-truthy: the reference
/// registers its `notifications/tools/list_changed` refetch handler only for
/// a truthy value (measured 2026-12-27).
pub(crate) fn tools_list_changed_advertised(capabilities: &Value) -> bool {
    list_changed_advertised(capabilities, "tools")
}

/// The filter the connect-time `subscriptions/listen` asks for, built from
/// the server's discovered capabilities - one `*ListChanged` key per
/// advertised `listChanged` flag (JS truthiness),
/// `None` when no flag is advertised so no listen is sent.
pub(crate) fn modern_listen_filter(capabilities: &Value) -> Option<Value> {
    let mut filter = Map::new();
    for (section, key) in [
        ("tools", "toolsListChanged"),
        ("prompts", "promptsListChanged"),
        ("resources", "resourcesListChanged"),
    ] {
        if list_changed_advertised(capabilities, section) {
            filter.insert(key.to_owned(), json!(true));
        }
    }
    (!filter.is_empty()).then_some(Value::Object(filter))
}

/// One MCP connection's `notifications/tools/list_changed` gate: whether the
/// connection's handshake advertised a truthy `capabilities.tools.listChanged`,
/// plus the unique connection id that keys its refetch pacing state.
pub(crate) struct ToolsChangedGate {
    pub(crate) advertised: std::sync::atomic::AtomicBool,
    pub(crate) connection: u64,
}

/// Connection ids are unique per connection; the tools supervisor keys its
/// per-connection pacing state on them.
pub(crate) static NEXT_TOOLS_CHANGED_CONNECTION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// One connection's `notifications/tools/list_changed` forwarding state: the
/// handler is registered per connection from that connection's own handshake
/// capabilities (`onMcpToolListChanged`), so a gate is bound to the connection
/// that advertised it rather than read off the mutable row.
#[derive(Clone)]
pub(crate) struct ToolsChanged {
    sender: mpsc::UnboundedSender<ToolsChangedNotice>,
    gate: std::sync::Arc<ToolsChangedGate>,
    /// Notices a POST response stream carried, held until the round's
    /// request has been assembled (`None` forwards immediately).
    deferred: Option<std::sync::Arc<std::sync::Mutex<Vec<ToolsChangedNotice>>>>,
}

/// A forwarded `notifications/tools/list_changed` carrying the connection's
/// gate, so the supervisor can tell whether the row's current client is the
/// connection that sent it.
#[derive(Clone)]
pub(crate) struct ToolsChangedNotice {
    pub(crate) server: String,
    pub(crate) gate: std::sync::Arc<ToolsChangedGate>,
    /// The turn whose tool call's POST response stream queued this notice;
    /// `None` for a notice queued outside a turn's tool call.
    pub(crate) owner: Option<DeferredToolsOwner>,
}

/// Upper bound on notices a POST response stream defers until their owning
/// turn releases them. A turn that never releases (aborted or crashed) would
/// otherwise grow the queue for the host's lifetime, so the oldest entry is
/// dropped once the bound is reached.
pub(crate) const DEFERRED_TOOLS_CHANGED_MAX: usize = 64;

/// Queues a deferred tools-changed notice: an existing notice for the same
/// connection and owner is replaced by this latest one, and the oldest entry
/// is dropped when the queue is at [`DEFERRED_TOOLS_CHANGED_MAX`].
pub(crate) fn enqueue_deferred_tools_changed(
    queue: &std::sync::Mutex<Vec<ToolsChangedNotice>>,
    notice: ToolsChangedNotice,
) {
    let Ok(mut queue) = queue.lock() else {
        return;
    };
    if let Some(existing) = queue.iter_mut().find(|queued| {
        queued.gate.connection == notice.gate.connection
            && queued.server == notice.server
            && queued.owner == notice.owner
    }) {
        *existing = notice;
        return;
    }
    if queue.len() >= DEFERRED_TOOLS_CHANGED_MAX {
        let overflow = queue.len() + 1 - DEFERRED_TOOLS_CHANGED_MAX;
        queue.drain(..overflow);
    }
    queue.push(notice);
}

impl ToolsChanged {
    pub(crate) fn new(sender: mpsc::UnboundedSender<ToolsChangedNotice>) -> Self {
        Self {
            sender,
            gate: std::sync::Arc::new(ToolsChangedGate {
                advertised: std::sync::atomic::AtomicBool::new(false),
                connection: NEXT_TOOLS_CHANGED_CONNECTION
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            }),
            deferred: None,
        }
    }

    /// The host's deferred queue, shared so a notice a response stream carried
    /// waits for the round's request snapshot (see [`ToolsChanged::notify_deferred`]).
    pub(crate) fn with_deferred(
        mut self,
        deferred: std::sync::Arc<std::sync::Mutex<Vec<ToolsChangedNotice>>>,
    ) -> Self {
        self.deferred = Some(deferred);
        self
    }

    /// A fresh connection gate over the same host sender and deferred queue:
    /// every dial owns its gate and connection id, so one server's advertise,
    /// pacing or supersession never reaches another's.
    pub(crate) fn renew_gate(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            gate: std::sync::Arc::new(ToolsChangedGate {
                advertised: std::sync::atomic::AtomicBool::new(false),
                connection: NEXT_TOOLS_CHANGED_CONNECTION
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            }),
            deferred: self.deferred.clone(),
        }
    }

    pub(crate) fn is_advertised(&self) -> bool {
        self.gate.advertised.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn notify_deferred(&self, server: &str, owner: Option<DeferredToolsOwner>) {
        if !self.is_advertised() {
            return;
        }
        let notice = ToolsChangedNotice { server: server.to_owned(), gate: self.gate(), owner };
        match &self.deferred {
            Some(queue) => enqueue_deferred_tools_changed(queue, notice),
            None => {
                let _ = self.sender.send(notice);
            }
        }
    }

    pub(crate) fn gate(&self) -> std::sync::Arc<ToolsChangedGate> {
        std::sync::Arc::clone(&self.gate)
    }

    pub(crate) fn advertise(&self, capabilities: &Value) {
        if tools_list_changed_advertised(capabilities) {
            self.gate.advertised.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub(crate) fn notify(&self, server: &str) {
        if self.gate.advertised.load(std::sync::atomic::Ordering::Acquire) {
            let _ = self.sender.send(ToolsChangedNotice {
                server: server.to_owned(),
                gate: self.gate(),
                owner: None,
            });
        }
    }
}

pub(crate) const TOOLS_LIST_CHANGED_REFETCH_DELAY: Duration = Duration::from_millis(1000);
pub(crate) const TOOLS_LIST_CHANGED_REFETCH_MAX_DELAY: Duration = Duration::from_secs(30);

/// The reference pacer for `notifications/tools/list_changed` refetches
/// (1000 ms initial delay, 30000 ms cap). Per connection: the last settle
/// time (`None` is the reference's `-Infinity`), the delay, one coalesced
/// pending entry holding the latest cause, the idle flag (the reference's
/// reset restores the 1000 ms delay and sets idle true), and the armed timer's
/// deadline.
pub(crate) struct ToolsListChangedPacer {
    last_settle: Option<tokio::time::Instant>,
    delay: Duration,
    pending: Option<ToolsChangedNotice>,
    idle: bool,
    armed: Option<tokio::time::Instant>,
}

impl ToolsListChangedPacer {
    pub(crate) fn new() -> Self {
        Self {
            last_settle: None,
            delay: TOOLS_LIST_CHANGED_REFETCH_DELAY,
            pending: None,
            idle: true,
            armed: None,
        }
    }

    pub(crate) fn notify(
        &mut self,
        now: tokio::time::Instant,
        notice: ToolsChangedNotice,
    ) -> Option<ToolsChangedNotice> {
        if self.pending.is_none() {
            self.pending = Some(notice);
            if self.idle {
                return self.schedule(now);
            }
            return None;
        }
        // A notice with a pending run only updates the coalesced cause; the
        // armed deadline stays as it was.
        self.pending = Some(notice);
        None
    }

    pub(crate) fn schedule(&mut self, now: tokio::time::Instant) -> Option<ToolsChangedNotice> {
        self.idle = false;
        let due = self.last_settle.map(|settle| settle + self.delay);
        if due.is_some_and(|due| due > now) {
            self.armed = due;
            return None;
        }
        self.start_pending()
    }

    pub(crate) fn start_pending(&mut self) -> Option<ToolsChangedNotice> {
        self.armed = None;
        if let Some(notice) = self.pending.take() {
            Some(notice)
        } else {
            self.reset();
            None
        }
    }

    pub(crate) fn reset(&mut self) {
        self.delay = TOOLS_LIST_CHANGED_REFETCH_DELAY;
        self.idle = true;
        self.armed = None;
    }

    pub(crate) fn timer_fired(&mut self) -> Option<ToolsChangedNotice> {
        self.start_pending()
    }

    /// The reference's closed-client branch: drop the pending run and reset the
    /// delay without running again.
    pub(crate) fn cancel(&mut self) {
        self.pending = None;
        self.reset();
    }

    /// The in-flight run settled (reference `.finally`): a pending run arms at
    /// `now + delay` (the settle instant plus the delay, less now, is the
    /// delay) and the delay doubles; a run with nothing pending resets the
    /// delay to 1000 ms.
    pub(crate) fn settled(&mut self, now: tokio::time::Instant) {
        self.last_settle = Some(now);
        if self.pending.is_none() {
            self.reset();
            return;
        }
        self.idle = false;
        self.armed = Some(now + self.delay);
        self.delay = self.delay.saturating_mul(2).min(TOOLS_LIST_CHANGED_REFETCH_MAX_DELAY);
    }

    pub(crate) fn next_deadline(&self) -> Option<tokio::time::Instant> {
        self.armed
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.idle && self.pending.is_none() && self.armed.is_none()
    }
}

/// The tools supervisor's per-connection pacing state: the server the
/// connection belongs to, its gate, its pacer, whether a refetch run is in
/// flight, and whether the row's live client has superseded it.
pub(crate) struct ToolsChangedPacing {
    server: String,
    gate: std::sync::Arc<ToolsChangedGate>,
    pacer: ToolsListChangedPacer,
    in_flight: bool,
    superseded: bool,
}

impl ToolsChangedPacing {
    pub(crate) fn is_idle(&self) -> bool {
        !self.in_flight && self.pacer.is_idle()
    }

    /// Drop the entry's armed timer and pending run; a run already in flight
    /// settles into this and is then pruned.
    pub(crate) fn supersede(&mut self) {
        self.superseded = true;
        self.pacer.cancel();
    }
}

/// The tools supervisor: paces each connection's
/// `notifications/tools/list_changed` refetches with the reference policy
/// (1000 ms initial delay, 30000 ms cap). Each run reports its connection and
/// whether the row's live client was its own gate (`matched`) back on the
/// settled channel.
pub(crate) async fn run_tools_changed_supervisor(
    weak: std::sync::Weak<McpHost>,
    requests: mpsc::UnboundedReceiver<ToolsChangedNotice>,
) {
    let (settled_tx, settled_rx) = mpsc::unbounded_channel::<(u64, bool)>();
    let run_weak = std::sync::Weak::clone(&weak);
    let run = move |connection: u64, notice: ToolsChangedNotice| {
        let Some(host) = run_weak.upgrade() else {
            let _ = settled_tx.send((connection, false));
            return;
        };
        let settled = settled_tx.clone();
        tokio::spawn(async move {
            let matched = host.refresh_tools_after_connect(notice).await;
            let _ = settled.send((connection, matched));
        });
    };
    let superseded_weak = std::sync::Weak::clone(&weak);
    let superseded = move |server: &str, gate: &std::sync::Arc<ToolsChangedGate>| {
        superseded_weak
            .upgrade()
            .is_some_and(|host| host.tools_changed_gate_superseded(server, gate))
    };
    let alive = move |server: &str| weak.upgrade().is_some_and(|host| host.server_present(server));
    run_tools_changed_pacer(requests, settled_rx, run, superseded, alive).await;
}

/// Drops pacing entries that can no longer refetch anything: a superseded
/// connection once idle, and an idle connection whose server no longer exists
/// in the host (removed, failed or disabled rows keep their row, so only a
/// removed server fails this). A run still in flight stays tracked until its
/// settle arrives.
fn prune_connections<Alive>(
    connections: &mut std::collections::HashMap<u64, ToolsChangedPacing>,
    alive: &Alive,
) where
    Alive: Fn(&str) -> bool,
{
    connections.retain(|_, entry| {
        if entry.superseded && entry.is_idle() {
            return false;
        }
        let keep = !entry.is_idle() || alive(&entry.server);
        #[cfg(test)]
        if entry.is_idle() {
            prune_probe::observe(&entry.server, keep);
        }
        keep
    });
}

/// A test seam observing each idle pacing entry's keep/drop decision from the
/// production prune path, so a test can wait on the supervisor's own alive
/// check by a channel latch.
#[cfg(test)]
pub(crate) mod prune_probe {
    use std::sync::{Mutex, PoisonError};

    static OBSERVER: Mutex<Option<tokio::sync::mpsc::UnboundedSender<(String, bool)>>> =
        Mutex::new(None);

    pub(crate) fn arm() -> tokio::sync::mpsc::UnboundedReceiver<(String, bool)> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        *OBSERVER.lock().unwrap_or_else(PoisonError::into_inner) = Some(sender);
        receiver
    }

    pub(crate) fn disarm() {
        *OBSERVER.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub(crate) fn observe(server: &str, kept: bool) {
        let sender =
            OBSERVER.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(Clone::clone);
        if let Some(sender) = sender {
            let _ = sender.send((server.to_owned(), kept));
        }
    }
}

pub(crate) async fn run_tools_changed_pacer<Run, Superseded, Alive>(
    mut requests: mpsc::UnboundedReceiver<ToolsChangedNotice>,
    mut settled: mpsc::UnboundedReceiver<(u64, bool)>,
    run: Run,
    superseded: Superseded,
    alive: Alive,
) where
    Run: Fn(u64, ToolsChangedNotice),
    Superseded: Fn(&str, &std::sync::Arc<ToolsChangedGate>) -> bool,
    Alive: Fn(&str) -> bool,
{
    let mut connections: std::collections::HashMap<u64, ToolsChangedPacing> =
        std::collections::HashMap::new();
    loop {
        prune_connections(&mut connections, &alive);
        let deadline = connections.values().filter_map(|entry| entry.pacer.next_deadline()).min();
        tokio::select! {
            // Settled first under `biased;`: the reference's promise `finally`
            // is a microtask ordered before the next notification event. The
            // timer comes before new notices so an armed deadline still fires
            // while a notice stream keeps the channel non-empty.
            biased;
            Some((connection, matched)) = settled.recv() => {
                let mut matched_server = None;
                if let Some(entry) = connections.get_mut(&connection) {
                    entry.in_flight = false;
                    if matched && !entry.superseded {
                        matched_server = Some(entry.server.clone());
                        entry.pacer.settled(tokio::time::Instant::now());
                    } else {
                        entry.supersede();
                    }
                }
                if let Some(server) = matched_server {
                    for (id, entry) in &mut connections {
                        if *id != connection
                            && entry.server == server
                            && !entry.superseded
                            && superseded(&entry.server, &entry.gate)
                        {
                            entry.supersede();
                        }
                    }
                }
                prune_connections(&mut connections, &alive);
            }
            () = wait_until(deadline), if deadline.is_some() => {
                let now = tokio::time::Instant::now();
                let due: Vec<u64> = connections
                    .iter()
                    .filter(|(_, entry)| {
                        entry
                            .pacer
                            .next_deadline()
                            .is_some_and(|deadline| deadline <= now)
                    })
                    .map(|(connection, _)| *connection)
                    .collect();
                for connection in due {
                    let Some(entry) = connections.get_mut(&connection) else {
                        continue;
                    };
                    if let Some(notice) = entry.pacer.timer_fired() {
                        entry.in_flight = true;
                        run(connection, notice);
                    }
                }
                prune_connections(&mut connections, &alive);
            }
            received = requests.recv() => {
                let Some(notice) = received else {
                    break;
                };
                let connection = notice.gate.connection;
                if connections
                    .get(&connection)
                    .is_some_and(|entry| entry.superseded)
                {
                    // A superseded connection's late notice: its run would
                    // drop at the gate check; do not respawn it.
                    prune_connections(&mut connections, &alive);
                    continue;
                }
                let server = notice.server.clone();
                for (id, entry) in &mut connections {
                    if *id != connection
                        && entry.server == server
                        && !entry.superseded
                        && superseded(&entry.server, &entry.gate)
                    {
                        entry.supersede();
                    }
                }
                let gate = std::sync::Arc::clone(&notice.gate);
                let entry = connections.entry(connection).or_insert_with(|| ToolsChangedPacing {
                    server: server.clone(),
                    gate,
                    pacer: ToolsListChangedPacer::new(),
                    in_flight: false,
                    superseded: false,
                });
                if let Some(notice) = entry.pacer.notify(tokio::time::Instant::now(), notice) {
                    entry.in_flight = true;
                    run(connection, notice);
                }
                prune_connections(&mut connections, &alive);
            }
        }
    }
}

/// Waits out a supervisor deadline, staying pending when none is armed so the
/// guarded `select!` branch never fires without one.
pub(crate) async fn wait_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}
