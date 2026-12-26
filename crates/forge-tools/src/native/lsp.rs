//! The LSP tool: nine language-server operations over a stdio JSON-RPC
//! client, as the reference's `chunk-9yybzjm7` tool and its server manager
//! implement them.
//!
//! What the host provides comes through [`LspHost`]: the session's working
//! directory, the Claude config directory whose `lsp.json` is the user
//! scope, whether discovery is reduced (safe/simple mode), the host's
//! `${NAME}` expansion and JS-compatible JSON parse, the published child
//! environment and its program resolution. The module supplies the tool's
//! name, description and input schema ([`tool`]); the connector keeps which
//! tools are advertised and their order, the schema coercions, the tool-name
//! dispatch into [`validate_input`], the permission gate (`validate` hands
//! it the resolved path spellings; `execute` runs after the gate allows),
//! the write-sync hook, the `ToolContext` and the engine dispatch.
//!
//! The interrupt scope travels with the tool because its waits are the
//! tool's: the host creates one per turn, registers and fires it, and reads
//! the signal flag; [`InterruptScope`], [`with_scope`] and the `interrupt_*`
//! calls are that seam.
//!
//! The observable contract, measured against 2.1.280:
//! - `validateInput` refuses a missing file (`File does not exist: <path>`),
//!   a directory (`Path is not a file: <path>`) and a stat that fails for
//!   any other reason (`Cannot access file: <path>. <message>`).
//! - A file whose stat succeeds but whose read fails (mode 000) is not a
//!   validation refusal: the call proceeds and answers Node's own sentence
//!   as a successful result, `Error performing <operation>: EACCES:
//!   permission denied, open '<path>'` (measured 2026-11-20).
//! - The read permission check runs on the file path under the Read tool's
//!   rules: a `Read(...)` rule refuses or asks an LSP call, an `LSP(<path>)`
//!   rule does neither, and a deny refusal uses the LSP tool's own sentence
//!   (`Permission to read <path> has been denied.`).
//! - A file over 10 MB answers the size sentence instead of opening.
//! - A file type no configured server handles answers
//!   `No LSP server available for file type: <ext>`.
//! - The nine operations map to their LSP methods, with `line` and
//!   `character` converted from 1-based to 0-based. `workspaceSymbol` sends
//!   the query. The two call-hierarchy calls run `prepareCallHierarchy`
//!   first and then the incoming/outgoing request on the first item.
//! - Definition, reference, implementation and workspace-symbol results drop
//!   locations under a git-ignored path (`git check-ignore`).
//! - Results are formatted by the reference's formatters, and the result
//!   object is `{operation, result, filePath}` with `resultCount` and
//!   `fileCount` when the operation counts locations.
//! - For the nine schema-valid operations, failures are successful tool
//!   results carrying `Error performing <operation>: <message>`, never
//!   `is_error`. An operation outside the schema is refused by [`execute`]
//!   with `is_error: true` and `Unknown LSP operation: '<operation>'`, as
//!   defence in depth after [`validate_input`] refuses it.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Condvar;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::native::js::{clone_deep, js_float_string};
use crate::native::paths::{normalise, resolve_path};
use crate::native::{NativeInvalid, NativeOutcome, NativeResult, NativeTool};

/// What the moved LSP tool needs from its host: the session state the
/// module no longer reads itself. Implemented by the connector.
pub trait LspHost: Send + Sync {
    /// The session's working directory: config discovery, `filePath`
    /// resolution, git-ignore checks and the `workspaceFolder` fallback.
    fn cwd(&self) -> &Path;

    /// The Claude config directory whose `lsp.json` is the user scope
    /// (`$CLAUDE_CONFIG_DIR`, else `~/.claude`).
    fn config_dir(&self) -> Option<PathBuf>;

    /// Whether safe or simple mode reduced discovery, so no server config
    /// registers and the tool is not advertised.
    fn discovery_reduced(&self) -> bool;

    /// Expands the `${NAME}` environment pass on a server field (the host's
    /// `env_expand::expand_env_vars`, with no missing-name log).
    fn expand_env_vars(&self, text: &str) -> String;

    /// The published child-environment entries a spawned server inherits.
    fn child_env(&self) -> Vec<(String, OsString)>;

    /// Resolves a configured command against the child `PATH` (the host's
    /// `child_env::resolve_program`), with the spawn failure's `io::Error`.
    fn resolve_program(
        &self,
        command: &str,
        path: Option<&OsStr>,
        working: Option<&Path>,
    ) -> std::io::Result<PathBuf>;

    /// Parses an `lsp.json` document with the host's JS-compatible JSON
    /// parser (the port's `js_json::Document::parse` semantics).
    fn parse_json(&self, text: &str) -> Option<Value>;
}

/// The LSP tool's advertisement: its captured name, description and input
/// schema.
pub fn tool() -> NativeTool {
    NativeTool {
        name: "LSP".to_owned(),
        description: LSP_DESCRIPTION.to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "operation": {
                    "description": "The LSP operation to perform",
                    "type": "string",
                    "enum": [
                        "goToDefinition",
                        "findReferences",
                        "hover",
                        "documentSymbol",
                        "workspaceSymbol",
                        "goToImplementation",
                        "prepareCallHierarchy",
                        "incomingCalls",
                        "outgoingCalls"
                    ]
                },
                "filePath": {
                    "description": "The absolute or relative path to the file",
                    "type": "string"
                },
                "line": {
                    "description": "The line number (1-based, as shown in editors)",
                    "type": "integer",
                    "exclusiveMinimum": 0,
                    "maximum": 9_007_199_254_740_991_i64
                },
                "character": {
                    "description": "The character offset (1-based, as shown in editors)",
                    "type": "integer",
                    "exclusiveMinimum": 0,
                    "maximum": 9_007_199_254_740_991_i64
                },
                "query": {
                    "description": "The symbol name or partial name to search for (workspaceSymbol only). Most language servers return no results for an empty query, so always provide it when using workspaceSymbol.",
                    "type": "string"
                }
            },
            "required": [
                "operation",
                "filePath",
                "line",
                "character"
            ],
            "additionalProperties": false
        }),
    }
}

/// The captured LSP description; `\u{2014}` is the reference's em dash.
const LSP_DESCRIPTION: &str = "Interact with Language Server Protocol (LSP) servers to get code intelligence features.\n\nSupported operations:\n- goToDefinition: Find where a symbol is defined\n- findReferences: Find all references to a symbol\n- hover: Get hover information (documentation, type info) for a symbol\n- documentSymbol: Get all symbols (functions, classes, variables) in a document\n- workspaceSymbol: Search for symbols matching a query across the entire workspace\n- goToImplementation: Find implementations of an interface or abstract method\n- prepareCallHierarchy: Get call hierarchy item at a position (functions/methods)\n- incomingCalls: Find all functions/methods that call the function at a position\n- outgoingCalls: Find all functions/methods called by the function at a position\n\nAll operations require:\n- filePath: The file to operate on\n- line: The line number (1-based, as shown in editors)\n- character: The character offset (1-based, as shown in editors)\n\nThe workspaceSymbol operation also takes:\n- query: The symbol name or partial name to search for. Always provide it \u{2014} most language servers return no results for an empty query.\n\nNote: LSP servers must be configured for the file type. If no server is available, an error will be returned.";

/// The reference's maximum file size for LSP analysis.
const MAX_FILE_SIZE: u64 = 10_000_000;
/// A guard for a server that never answers: the reference has no request
/// timeout, but a hung language server must not hang the session forever
/// (recorded port guard; the initialize handshake has its own, shorter one).
/// A queued call waits up to one guard for the reply queue and each exchange
/// then gets its own full guard once it holds the queue, so a call can block
/// for up to 2x REQUEST_GUARD (queue wait plus one exchange), or 3x for the
/// two-exchange call-hierarchy operations, plus the startup handshake's own
/// guard. The queue wait never evicts the server.
const REQUEST_GUARD: Duration = Duration::from_secs(600);
/// The default bound on a server's `initialize` handshake. The reference has
/// no startup timeout of its own, but a server that accepts the process and
/// never answers must not hold a turn for the request guard's minutes.
const STARTUP_GUARD: Duration = Duration::from_secs(30);
#[cfg(test)]
thread_local! {
    /// A test's request guard, so a timeout can be driven through the real
    /// operation path without waiting the production 600 s. Test builds only:
    /// the release binary carries no seam.
    static TEST_REQUEST_GUARD: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    /// A test's default startup guard, so the `startup_timeout: None` call
    /// site can be driven without waiting the production 30 s. Test builds
    /// only: the release binary carries no seam.
    static TEST_STARTUP_GUARD: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}
/// The guard an ordinary request uses: the test override when one is set.
fn request_guard() -> Duration {
    #[cfg(test)]
    if let Some(guard) = TEST_REQUEST_GUARD.with(std::cell::Cell::get) {
        return guard;
    }
    REQUEST_GUARD
}

/// The guard an `initialize` handshake uses: the configured startup timeout,
/// else the shorter startup guard (the test override when one is set).
fn startup_guard(configured: Option<Duration>) -> Duration {
    if let Some(configured) = configured {
        return configured;
    }
    #[cfg(test)]
    if let Some(guard) = TEST_STARTUP_GUARD.with(std::cell::Cell::get) {
        return guard;
    }
    STARTUP_GUARD
}

/// The synthetic denial a fire carries: the tool-result kind and content, and
/// whether the close also emits the interrupt user line (the reference
/// suppresses it for its `F7` reason set).
#[derive(Clone, Copy)]
pub struct Denial {
    pub kind: &'static str,
    pub content: &'static str,
    pub show_line: bool,
}

impl Denial {
    /// The default user-rejected denial with its interrupt line.
    pub const DEFAULT: Denial =
        Denial { kind: "user-rejected", content: INTERRUPT_SENTENCE, show_line: true };
}

/// One turn tree's interrupt scope: the turn that owns it and the subagent
/// turns it spawns share it, and an interrupt marks all of their waits
/// interrupted while nothing outside the tree sees it (measured: the `-p`
/// interrupt kills the background tasks it spawned). An exchange already
/// sent holds the interrupt until its reply, timeout or dispose and then
/// reports the stored denial; a call queued for the server or reply-queue
/// lock cancels before sending on its own turn interrupt or a session
/// shutdown; a stop exchange aborts on a turn interrupt; a start or restart
/// that fails after an interrupt reports the interruption; and
/// [`interrupt_all`] (a session shutdown) abandons even an already-sent wait
/// promptly. The first fire fixes the denial; later fires only advance the
/// epoch.
pub struct InterruptScope {
    epoch: std::sync::atomic::AtomicU64,
    /// The first fire's denial, stored under the same lock the check uses so
    /// a reader that sees the epoch bumped always sees the stored denial;
    /// later fires keep it (the reference's abort controller is a no-op once
    /// aborted, so `signal.reason` is the first).
    denial: std::sync::Mutex<Option<Denial>>,
}

impl InterruptScope {
    /// A fresh per-turn interrupt scope.
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            epoch: std::sync::atomic::AtomicU64::new(0),
            denial: std::sync::Mutex::new(None),
        })
    }

    /// Whether the scope fired since `baseline` was read.
    pub fn fired_since(&self, baseline: u64) -> bool {
        self.epoch() != baseline
    }

    /// The first fire's denial, readable outside the dispatch seam.
    pub fn denial(&self) -> Denial {
        match self.denial.lock() {
            Ok(denial) => denial.unwrap_or(Denial::DEFAULT),
            Err(poisoned) => poisoned.into_inner().unwrap_or(Denial::DEFAULT),
        }
    }

    fn fire(&self, denial: Denial) {
        // First abort wins: a later SIGINT or end_session does not overwrite a
        // control reason's kind or line gate. The store happens under the
        // lock before the epoch bumps, so a reader gating on `fired_since`
        // cannot see the bump with the denial still default.
        {
            let mut slot = match self.denial.lock() {
                Ok(slot) => slot,
                Err(poisoned) => poisoned.into_inner(),
            };
            if slot.is_none() {
                *slot = Some(denial);
            }
        }
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Bumped when the whole session ends, so every pending wait returns.
static SHUTDOWN_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// The scope the executing turn installs around every tool dispatch. Tools run
// synchronously on their turn's thread; a background subagent runs on its own
// thread but carries the same tree scope in its options.
thread_local! {
    static CURRENT_SCOPE: std::cell::RefCell<Option<std::sync::Arc<InterruptScope>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs one tool dispatch under `scope`: an LSP wait it blocks in watches this
/// turn's epoch rather than a process-global one. The previous scope returns
/// however `run` ends - a normal return, a nested [`with_scope`], or a panic
/// unwinding through it. The scope is thread-local, so `run` must do the
/// tool's blocking work on this thread: [`execute`] can block through the
/// queue wait and each exchange's guard (up to 2x `REQUEST_GUARD`, or 3x for
/// the two-exchange call-hierarchy operations, plus the startup handshake),
/// and a wait offloaded to another thread would see no scope.
pub fn with_scope<T>(scope: &std::sync::Arc<InterruptScope>, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<std::sync::Arc<InterruptScope>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            let _ = CURRENT_SCOPE.try_with(|slot| *slot.borrow_mut() = previous);
        }
    }
    let previous = CURRENT_SCOPE.with(|slot| slot.borrow_mut().replace(scope.clone()));
    let _restore = Restore(previous);
    run()
}

/// The epochs a wait samples before it blocks: its own turn's and the
/// session-wide shutdown.
#[derive(Clone, Copy, PartialEq, Eq)]
struct InterruptBaseline {
    turn: u64,
    shutdown: u64,
}

fn interrupt_epoch() -> InterruptBaseline {
    InterruptBaseline {
        turn: CURRENT_SCOPE
            .with(|slot| slot.borrow().as_ref().map(|scope| scope.epoch()))
            .unwrap_or(0),
        shutdown: SHUTDOWN_EPOCH.load(std::sync::atomic::Ordering::SeqCst),
    }
}

/// How one pending exchange treats an interrupt that fires while it waits.
#[derive(Clone, Copy)]
struct InterruptPolicy {
    /// The turn epoch to report once a call denies it: an exchange already
    /// sent after it settles, a queued wait before sending; `None` ignores
    /// turn interrupts (the startup handshake), which lets `initialize`
    /// complete and leaves the interruption for the operation request that
    /// follows.
    turn: Option<u64>,
    /// The session shutdown epoch sampled before the wait. A change abandons
    /// every pending exchange promptly, whatever the turn policy.
    shutdown: u64,
    /// Whether a turn interrupt abandons this wait at once instead of holding
    /// the rejection until the exchange settles (the stop sequence's own
    /// shutdown request).
    abort_on_turn: bool,
}

impl InterruptPolicy {
    /// A turn interrupt holds its rejection on an exchange already sent
    /// until the exchange settles; a caller queued for a lock cancels before
    /// sending on its own turn interrupt (measured 2026-12-26, F644).
    fn hold(baseline: InterruptBaseline) -> Self {
        Self { turn: Some(baseline.turn), shutdown: baseline.shutdown, abort_on_turn: false }
    }

    /// Turn interrupts do not affect this exchange; the startup handshake
    /// still runs to its reply, its guard or a session shutdown.
    fn ignore_turn(baseline: InterruptBaseline) -> Self {
        Self { turn: None, shutdown: baseline.shutdown, abort_on_turn: false }
    }

    /// A stop sequence abandons its own wait promptly when either epoch moves,
    /// so a turn interrupt during a stop cannot hold the teardown for the
    /// shutdown timeout.
    fn abort(baseline: InterruptBaseline) -> Self {
        Self { turn: Some(baseline.turn), shutdown: baseline.shutdown, abort_on_turn: true }
    }

    fn shutting_down(self, current: InterruptBaseline) -> bool {
        current.shutdown != self.shutdown
    }

    fn interrupted(self, current: InterruptBaseline) -> bool {
        self.turn.is_some_and(|turn| current.turn != turn)
    }

    /// Whether this wait gives up at once on the epoch moving.
    fn abandons(self, current: InterruptBaseline) -> bool {
        self.shutting_down(current) || (self.abort_on_turn && self.interrupted(current))
    }
}

/// Marks one turn interrupted. The signal and control paths call this with
/// the aborting turn's scope because the blocked turn cannot observe the
/// interrupt itself. An exchange already sent holds the interrupt until its
/// reply, timeout or dispose and then reports the stored denial; a call
/// queued for a server or reply-queue lock cancels before sending on its own
/// turn interrupt or a session shutdown; a stop exchange aborts promptly; a
/// start or restart that fails after the interrupt reports it; a call that
/// starts afterwards with a fresh baseline is unaffected, and other turns'
/// waits never see it.
pub fn interrupt(scope: &InterruptScope) {
    scope.fire(Denial::DEFAULT);
}

/// Fires with the control request's reason: the reference maps `turn-abort`,
/// `background` and the default to three denial kinds and contents, and
/// suppresses the user line for its `turn-abort` family. Like [`interrupt`],
/// it marks the turn interrupted: an exchange already sent reports the
/// stored denial once it settles, a call queued for a lock cancels before
/// sending on its own turn interrupt or a session shutdown, a stop exchange
/// aborts promptly, a start or restart that fails after the interrupt
/// reports it, and a session shutdown abandons even an already-sent wait
/// promptly.
pub fn interrupt_with(scope: &InterruptScope, denial: Denial) {
    scope.fire(denial);
}

/// The denial the current thread's tree carries: the first fire's, or the
/// default user-rejected shape outside any fire.
pub fn current_denial() -> Denial {
    CURRENT_SCOPE
        .with(|slot| slot.borrow().as_ref().map_or(Denial::DEFAULT, |scope| scope.denial()))
}

/// Abandons every pending language-server wait promptly, including an
/// exchange already sent: the session is ending. A queued call cancels
/// before sending, and an already-sent exchange returns the interrupted
/// failure without waiting for its reply or guard.
pub fn interrupt_all() {
    SHUTDOWN_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// Whether the last top-level fire came from SIGINT (exit 0) or a control
/// interrupt (exit 1); the engine can abort first, so main reads it after.
static TOP_SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Records that the fire came from SIGINT rather than a control interrupt.
pub fn mark_top_signal() {
    TOP_SIGNALLED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Clears the SIGINT mark for a new top-level turn.
pub fn clear_top_signal() {
    TOP_SIGNALLED.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Whether the last top-level fire came from SIGINT.
pub fn top_signalled() -> bool {
    TOP_SIGNALLED.load(std::sync::atomic::Ordering::SeqCst)
}

/// The top-level turn in flight, for the SIGINT listener. The listener has no
/// turn context of its own, and SIGINT aborts the query on screen: the tree
/// scope registered here reaches that turn's subagents too.
static TOP_SCOPE: std::sync::Mutex<Option<std::sync::Arc<InterruptScope>>> =
    std::sync::Mutex::new(None);

/// Registers the top-level turn a SIGINT aborts.
pub fn set_top_scope(scope: std::sync::Arc<InterruptScope>) {
    let mut top = match TOP_SCOPE.lock() {
        Ok(top) => top,
        Err(poisoned) => poisoned.into_inner(),
    };
    *top = Some(scope);
}

/// Clears the registration a turn made, unless a newer turn has replaced it.
pub fn clear_top_scope(scope: &std::sync::Arc<InterruptScope>) {
    let mut top = match TOP_SCOPE.lock() {
        Ok(top) => top,
        Err(poisoned) => poisoned.into_inner(),
    };
    if top.as_ref().is_some_and(|current| std::sync::Arc::ptr_eq(current, scope)) {
        *top = None;
    }
}

/// Marks the top-level turn interrupted when SIGINT arrives: its already-sent
/// language-server exchanges report the stored denial once they settle (a
/// reply, a timeout or a dispose), and calls queued for a lock cancel before
/// sending.
pub fn interrupt_top() {
    let scope = match TOP_SCOPE.lock() {
        Ok(top) => top.as_ref().cloned(),
        Err(poisoned) => poisoned.into_inner().as_ref().cloned(),
    };
    if let Some(scope) = scope {
        // A signal is the default user-rejected shape with its line.
        scope.fire(Denial::DEFAULT);
    }
}

/// How often a pending request re-checks the dead flag while it waits.
const DEAD_CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// How often a wait queued behind another exchange re-checks its interrupt
/// policy while it polls for the lock.
const LOCK_WAIT_SLICE: Duration = Duration::from_millis(5);
/// `git check-ignore`'s timeout in the reference.
const GIT_IGNORE_TIMEOUT: Duration = Duration::from_secs(5);
/// How many paths one `git check-ignore` call receives.
const GIT_IGNORE_CHUNK: usize = 50;

/// Which config file declared a server: the shared user file or the
/// project's own. A name in one file is independent of a same-named server
/// in the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ConfigScope {
    User,
    Project,
}

/// The running-server registry key: the declaring scope plus the configured
/// name. The scope stays in the key so a user and a project file can both
/// define `rust` without sharing one process.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ServerKey {
    scope: ConfigScope,
    name: String,
}

/// One `lspServers` entry a filesystem config file declares.
#[derive(Clone, Debug, PartialEq)]
struct ServerConfig {
    scope: ConfigScope,
    name: String,
    command: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// Extension keys and language ids as the config writes them. Server
    /// selection lowercases both sides; the didOpen language id lookup reads
    /// the lowercased file extension against these keys case-sensitively.
    languages: Vec<(String, String)>,
    workspace_folder: Option<PathBuf>,
    initialization_options: Value,
    settings: Option<Value>,
    startup_timeout: Option<Duration>,
    shutdown_timeout: Option<Duration>,
    restart_on_crash: Option<bool>,
    max_restarts: Option<u64>,
}

impl ServerConfig {
    fn key(&self) -> ServerKey {
        ServerKey { scope: self.scope, name: self.name.clone() }
    }
}

/// The reference's `lsp.json` server schema (`jPt`), the files the loader
/// reads (`<config_dir>/lsp.json` and `<cwd>/.claude/lsp.json`): every value
/// is a strict server config - `command` non-empty and free of spaces unless
/// it is an absolute path, `extensionToLanguage` a non-empty string map,
/// known keys only. One invalid entry invalidates the whole file, so the
/// caller drops every server it declared (measured 2026-11-26: a valid
/// server beside an invalid one advertises nothing on the reference, as do
/// the strict-key, spaced-command and non-string-language cases).
pub(crate) fn validate_config_file(servers: &serde_json::Map<String, Value>) -> Result<(), String> {
    for (name, value) in servers {
        validate_server(name, value)?;
    }
    Ok(())
}

/// One entry of the server schema, as the zod object checks it; the `lsp.json`
/// loader validates every server in a file through it.
pub(crate) fn validate_server(name: &str, value: &Value) -> Result<(), String> {
    const KEYS: &[&str] = &[
        "command",
        "args",
        "extensionToLanguage",
        "transport",
        "env",
        "initializationOptions",
        "settings",
        "workspaceFolder",
        "startupTimeout",
        "shutdownTimeout",
        "restartOnCrash",
        "maxRestarts",
        "diagnostics",
    ];
    let Some(fields) = value.as_object() else {
        return Err(format!("server {name} is not an object"));
    };
    if let Some(unknown) = fields.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(format!("server {name} has an unknown key {unknown}"));
    }
    let Some(command) = fields.get("command").and_then(Value::as_str) else {
        return Err(format!("server {name} has no command"));
    };
    if command.is_empty() {
        return Err(format!("server {name} has an empty command"));
    }
    // "Command should not contain spaces. Use args array for arguments." An
    // absolute path may carry them.
    if command.contains(' ') && !command.starts_with('/') {
        return Err(format!("server {name} command contains a space; use the args array"));
    }
    // The reference's args schema is an array of non-empty strings
    // (z.array(min(1))); an empty argument invalidates the whole config
    // (measured 2026-12-25, F630).
    if let Some(args) = fields.get("args")
        && !args.as_array().is_some_and(|args| {
            args.iter().all(|arg| arg.as_str().is_some_and(|arg| !arg.is_empty()))
        })
    {
        return Err(format!("server {name} args is not an array of non-empty strings"));
    }
    let Some(languages) = fields.get("extensionToLanguage").and_then(Value::as_object) else {
        return Err(format!("server {name} has no extensionToLanguage"));
    };
    if languages.is_empty() {
        return Err(format!("server {name} has an empty extensionToLanguage"));
    }
    if languages.values().any(|language| !language.is_string()) {
        return Err(format!("server {name} has a non-string language id"));
    }
    // The reference's extension schema is a string of at least two UTF-16
    // units starting with `.` (min(2).refine(startsWith("."))), and one bad
    // key invalidates the whole server config (measured 2026-12-25, F625).
    for extension in languages.keys() {
        if extension.encode_utf16().count() < 2 || !extension.starts_with('.') {
            return Err(format!(
                "server {name} extensionToLanguage key {extension:?} must start with '.' and be at least 2 characters"
            ));
        }
    }
    if let Some(transport) = fields.get("transport")
        && !matches!(transport.as_str(), Some("stdio" | "socket"))
    {
        return Err(format!("server {name} has an unsupported transport"));
    }
    if let Some(env) = fields.get("env")
        && !env.as_object().is_some_and(|env| env.values().all(Value::is_string))
    {
        return Err(format!("server {name} env is not an object of strings"));
    }
    if let Some(folder) = fields.get("workspaceFolder")
        && !folder.is_string()
    {
        return Err(format!("server {name} workspaceFolder is not a string"));
    }
    for key in ["startupTimeout", "shutdownTimeout"] {
        if let Some(timeout) = fields.get(key)
            && timeout.as_u64().is_none_or(|timeout| timeout == 0)
        {
            return Err(format!("server {name} {key} is not a positive integer"));
        }
    }
    if let Some(restarts) = fields.get("maxRestarts")
        && restarts.as_u64().is_none()
    {
        return Err(format!("server {name} maxRestarts is not a non-negative integer"));
    }
    for key in ["restartOnCrash", "diagnostics"] {
        if let Some(flag) = fields.get(key)
            && !flag.is_boolean()
        {
            return Err(format!("server {name} {key} is not a boolean"));
        }
    }
    Ok(())
}

/// Whether the manager's registered set is non-empty: the reference
/// advertises the LSP tool once one server config registered, which is the
/// same validated list execution uses.
pub fn has_registered_servers(host: &dyn LspHost) -> bool {
    let registered = !server_configs(host).is_empty();
    record_registered_servers(host.cwd(), registered);
    registered
}

/// Whether the advertised LSP tool was registered for `cwd` at the last
/// advertisement read or applied reload. A reload compares this against a
/// fresh config read to report whether the tool list would change.
static REGISTERED_CONFIGS: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();

fn registered_configs() -> &'static Mutex<HashMap<PathBuf, bool>> {
    REGISTERED_CONFIGS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_registered_servers(cwd: &Path, registered: bool) {
    let mut map = registered_configs().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= 64 && !map.contains_key(cwd) {
        map.clear();
    }
    map.insert(cwd.to_path_buf(), registered);
}

/// The advertised-tool change a reload of the host's directory would make:
/// compares the server registration recorded for that directory against a
/// fresh read of both config files. `None` when the LSP tool's registration
/// is unchanged, otherwise `"adds"` (none registered before, one now) or
/// `"removes"` (one registered before, none now).
pub fn reload_config_change(host: &dyn LspHost) -> Option<&'static str> {
    let cwd = host.cwd();
    let before = registered_configs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(cwd)
        .copied();
    let after = !server_configs(host).is_empty();
    match (before, after) {
        (None | Some(false), true) => Some("adds"),
        (Some(true), false) => Some("removes"),
        _ => None,
    }
}

/// Records the config set an applied reload registers for the host's
/// directory.
pub fn record_reloaded_configs(host: &dyn LspHost) {
    let registered = !server_configs(host).is_empty();
    record_registered_servers(host.cwd(), registered);
}

/// A config file's cache identity: presence, length and modification time.
/// A write changes one of these, so the next lookup re-parses the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    present: bool,
    len: u64,
    modified: Option<(u64, u32)>,
}

fn file_stamp(path: &Path) -> FileStamp {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|since| (since.as_secs(), since.subsec_nanos()));
            FileStamp { present: true, len: metadata.len(), modified }
        }
        Err(_) => FileStamp { present: false, len: 0, modified: None },
    }
}

/// The parsed config list for one (config dir, cwd) pair, with the stamps
/// of the two files it came from.
struct ConfigCacheEntry {
    user: Option<FileStamp>,
    project: FileStamp,
    configs: Vec<ServerConfig>,
}

/// The two config files are parsed at most once per change: a single Write
/// asks whether a server handles the file and then which one, and the file
/// sync reads the configs again. Keyed by the config dir and cwd (which
/// decide the paths and expanded values), with each file's mtime and size so
/// an edited file re-parses on the next lookup.
type ConfigCacheKey = (Option<PathBuf>, PathBuf);
static CONFIG_CACHE: OnceLock<Mutex<HashMap<ConfigCacheKey, ConfigCacheEntry>>> = OnceLock::new();

fn config_cache() -> &'static Mutex<HashMap<ConfigCacheKey, ConfigCacheEntry>> {
    CONFIG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_server_configs(host: &dyn LspHost) -> Vec<ServerConfig> {
    let cwd = host.cwd();
    let config_dir = host.config_dir();
    let user_path = config_dir.as_ref().map(|dir| dir.join("lsp.json"));
    let project_path = cwd.join(".claude/lsp.json");
    let user_stamp = user_path.as_deref().map(file_stamp);
    let project_stamp = file_stamp(&project_path);
    let key = (config_dir.clone(), cwd.to_path_buf());
    {
        let cache = config_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache.get(&key)
            && entry.user == user_stamp
            && entry.project == project_stamp
        {
            return entry.configs.clone();
        }
    }
    let mut configs = Vec::new();
    if let Some(path) = &user_path {
        configs.extend(load_lsp_config_file(path, host, ConfigScope::User));
    }
    configs.extend(load_lsp_config_file(&project_path, host, ConfigScope::Project));
    let mut cache = config_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= 64 && !cache.contains_key(&key) {
        cache.clear();
    }
    cache.insert(
        key,
        ConfigCacheEntry { user: user_stamp, project: project_stamp, configs: configs.clone() },
    );
    configs
}

/// The servers from the filesystem config files: the user scope first, then
/// the project scope; an extension is handled by the first server that
/// declares it.
fn server_configs(host: &dyn LspHost) -> Vec<ServerConfig> {
    // Safe and simple modes skip LSP discovery (the reference's reduced
    // discovery gate): no config registers, so the tool is not advertised
    // and execution and file sync resolve no server.
    if host.discovery_reduced() {
        return Vec::new();
    }
    read_server_configs(host)
}

/// The servers in one `lsp.json` file, or none when the file is missing,
/// unreadable, malformed or fails the strict server schema. One bad file is
/// skipped without dropping the other scope's file.
fn load_lsp_config_file(path: &Path, host: &dyn LspHost, scope: ConfigScope) -> Vec<ServerConfig> {
    let cwd = host.cwd();
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Some(document) = host.parse_json(&text) else {
        return Vec::new();
    };
    let Some(servers) = document.as_object() else {
        return Vec::new();
    };
    if validate_config_file(servers).is_err() {
        return Vec::new();
    }
    let mut configs = Vec::new();
    for (name, value) in servers {
        let Some(command) = value.get("command").and_then(Value::as_str) else {
            continue;
        };
        let command = expand_lsp_env(command, host);
        let args = value
            .get("args")
            .and_then(Value::as_array)
            .map(|args| {
                args.iter().filter_map(Value::as_str).map(|arg| expand_lsp_env(arg, host)).collect()
            })
            .unwrap_or_default();
        let mut env: Vec<(String, String)> =
            vec![("CLAUDE_PROJECT_DIR".to_owned(), cwd.to_string_lossy().into_owned())];
        if let Some(configured) = value.get("env").and_then(Value::as_object) {
            for (key, entry) in configured {
                if let Some(text) = entry.as_str() {
                    env.push((key.clone(), expand_lsp_env(text, host)));
                }
            }
        }
        let languages: Vec<(String, String)> = value
            .get("extensionToLanguage")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(extension, language)| {
                        language.as_str().map(|language| (extension.clone(), language.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if languages.is_empty() {
            continue;
        }
        let workspace_folder = value
            .get("workspaceFolder")
            .and_then(Value::as_str)
            .map(|folder| PathBuf::from(expand_lsp_env(folder, host)));
        configs.push(ServerConfig {
            scope,
            name: name.clone(),
            command,
            args,
            env,
            languages,
            workspace_folder,
            initialization_options: value
                .get("initializationOptions")
                .map_or_else(|| json!({}), clone_deep),
            settings: value.get("settings").map(clone_deep),
            startup_timeout: value
                .get("startupTimeout")
                .and_then(Value::as_f64)
                .map(millis_from_f64),
            shutdown_timeout: value
                .get("shutdownTimeout")
                .and_then(Value::as_f64)
                .map(millis_from_f64),
            restart_on_crash: value.get("restartOnCrash").and_then(Value::as_bool),
            max_restarts: value.get("maxRestarts").and_then(Value::as_u64),
        });
    }
    configs
}

/// Expands a server field: `${CLAUDE_PROJECT_DIR}` for the session's
/// directory first, then the host's `${NAME}` environment pass.
/// `initializationOptions` and `settings` stay literal.
fn expand_lsp_env(text: &str, host: &dyn LspHost) -> String {
    let project_dir = host.cwd().to_string_lossy();
    let resolved = text.replace("${CLAUDE_PROJECT_DIR}", &project_dir);
    host.expand_env_vars(&resolved)
}

/// The reference's float millisecond timeout as a `Duration`: fractions
/// truncate toward zero and NaN or negatives become zero.
fn millis_from_f64(ms: f64) -> Duration {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the reference's timeout is an untrusted JSON float clamped at 0 and truncated toward zero"
    )]
    Duration::from_millis(ms.max(0.0) as u64)
}

/// A document read failure as the reference's Node `fs` reports it:
/// `<CODE>: <message>, open '<path>'` (measured 2026-11-20: an unreadable
/// file answers `EACCES: permission denied, open '<path>'`).
fn read_error(path: &Path, error: &std::io::Error) -> String {
    let (code, message) = match error.raw_os_error() {
        Some(libc::EACCES) => ("EACCES", "permission denied"),
        Some(libc::EPERM) => ("EPERM", "operation not permitted"),
        Some(libc::ENOENT) => ("ENOENT", "no such file or directory"),
        Some(libc::EISDIR) => ("EISDIR", "illegal operation on a directory"),
        Some(libc::ELOOP) => ("ELOOP", "too many symbolic links encountered"),
        Some(libc::ENAMETOOLONG) => ("ENAMETOOLONG", "name too long"),
        _ => return error.to_string(),
    };
    format!("{code}: {message}, open '{}'", path.display())
}

/// The reference's spawn failure sentences, measured 2026-12-25 (F629):
/// Bun's `Command failed with <code>: <command> <args>` line (args joined by
/// single spaces, unquoted) followed by its own posix_spawn sentence; an
/// ENOTDIR spawn (a workspaceFolder that is a file) surfaces the reference's
/// detached-handle TypeError instead.
fn spawn_failure(config: &ServerConfig, error: &std::io::Error) -> String {
    let command_line = if config.args.is_empty() {
        config.command.clone()
    } else {
        format!("{} {}", config.command, config.args.join(" "))
    };
    match error.raw_os_error() {
        Some(libc::ENOENT) => format!(
            "Command failed with ENOENT: {command_line}\nENOENT: no such file or directory, posix_spawn '{}'",
            config.command
        ),
        Some(libc::EACCES) => format!(
            "Command failed with EACCES: {command_line}\nEACCES: permission denied, posix_spawn '{}'",
            config.command
        ),
        Some(libc::ENOTDIR) => "undefined is not an object (evaluating 'this.#handle')".to_owned(),
        _ if error.kind() == std::io::ErrorKind::NotFound => format!(
            "Command failed with ENOENT: {command_line}\nENOENT: no such file or directory, posix_spawn '{}'",
            config.command
        ),
        _ => error.to_string(),
    }
}

fn extension_of(path: &Path) -> String {
    Path::new(path)
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

fn config_for(path: &Path, configs: &[ServerConfig]) -> Option<ServerConfig> {
    let extension = extension_of(path);
    configs
        .iter()
        .find(|config| config.languages.iter().any(|(ext, _)| ext.to_lowercase() == extension))
        .cloned()
}

fn language_for(config: &ServerConfig, path: &Path) -> String {
    let extension = extension_of(path);
    config
        .languages
        .iter()
        .find(|(ext, _)| *ext == extension)
        .map_or_else(|| "plaintext".to_owned(), |(_, language)| language.clone())
}

/// `pathToFileURL(resolve(path)).href` for the ordinary case: percent-encode
/// everything outside the URI path-safe set. A `%` in the path is encoded,
/// and spaces become `%20`; Node additionally leaves `!$&'()*+,;=:@` alone.
/// The caller passes an absolute path (the module resolves relative paths
/// against the host's working directory, never the launch directory).
pub fn file_uri(path: &Path) -> String {
    encode_file_uri(&path.to_string_lossy())
}

fn encode_file_uri(path: &str) -> String {
    let mut encoded = String::from("file://");
    for byte in path.bytes() {
        let safe = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'/'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            );
        if safe {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Node's `pathToFileURL(path).href` for a configured `workspaceFolder`:
/// resolve relative paths against `cwd`, fold `.`/`..` lexically, and keep a
/// trailing slash the raw spelling carried (`ws/` keeps its slash, `../outside`
/// normalizes to `file://<root>/outside`; measured 2026-12-25, F628).
fn node_path_to_file_url(raw: &Path, cwd: &Path) -> String {
    let raw_text = raw.to_string_lossy();
    let absolute = if raw.is_absolute() { raw.to_path_buf() } else { cwd.join(raw) };
    let mut resolved = normalise(&absolute).to_string_lossy().into_owned();
    if raw_text.ends_with('/') && !resolved.ends_with('/') {
        resolved.push('/');
    }
    encode_file_uri(&resolved)
}

/// Node's `path.basename` for the root path spelling: trailing slashes are
/// ignored, so `ws/` is `ws` and `/` is the empty string.
fn node_basename(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.rsplit_once('/').map_or_else(|| trimmed.to_owned(), |(_, name)| name.to_owned())
}

/// The initialize handshake's workspace fields: `rootPath` is the expanded
/// configured workspaceFolder spelling as written (or cwd when unset), while
/// `rootUri` and the workspace folder URI are `pathToFileURL` of it, and the
/// folder name is `path.basename` of `rootPath` (measured 2026-12-25, F628).
fn workspace_initialize_fields(
    cwd: &Path,
    workspace_folder: Option<&Path>,
) -> (String, String, String) {
    let root = workspace_folder.map_or_else(|| cwd.to_path_buf(), Path::to_path_buf);
    let root_path = root.to_string_lossy().into_owned();
    let root_uri = node_path_to_file_url(&root, cwd);
    let name = node_basename(&root_path);
    (root_path, root_uri, name)
}

/// `new URL(uri).pathname`'s file-path reading: strip the scheme, drop the
/// Windows drive leading slash, percent-decode.
fn uri_path(uri: &str) -> String {
    let mut path = uri.strip_prefix("file://").unwrap_or(uri).to_owned();
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        path.remove(0);
    }
    percent_decode(&path)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `path.relative(cwd, path)`: component_diff without touching the disk.
fn relative_path(cwd: &Path, path: &Path) -> PathBuf {
    use std::path::Component;
    let cwd_components: Vec<Component<'_>> = cwd.components().collect();
    let path_components: Vec<Component<'_>> = path.components().collect();
    let mut common = 0;
    while common < cwd_components.len()
        && common < path_components.len()
        && cwd_components[common] == path_components[common]
    {
        common += 1;
    }
    let mut out = PathBuf::new();
    for _ in common..cwd_components.len() {
        out.push("..");
    }
    for component in &path_components[common..] {
        out.push(component.as_os_str());
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// JavaScript truthiness for the values JSON carries.
fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// The truthy `uri` of a Location-like object; empty or missing URIs are
/// falsy in the reference's filters.
fn truthy_uri(value: &Value) -> Option<&str> {
    value.get("uri").and_then(Value::as_str).filter(|uri| !uri.is_empty())
}

/// The reference's `ti`: a URI as a display path, relative to `cwd` when
/// that is shorter and stays inside it; a falsy URI is `<unknown location>`.
fn display_uri(uri: &str, cwd: Option<&Path>) -> String {
    let mut path = uri_path(uri);
    if let Some(cwd) = cwd
        && let relative = relative_path(cwd, Path::new(&path))
    {
        let relative = relative.to_string_lossy().replace('\\', "/");
        if relative.len() < path.len() && !relative.starts_with("../../") {
            return relative;
        }
    }
    path = path.replace('\\', "/");
    path
}

fn display_optional_uri(uri: Option<&str>, cwd: Option<&Path>) -> String {
    match uri.filter(|uri| !uri.is_empty()) {
        Some(uri) => display_uri(uri, cwd),
        None => "<unknown location>".to_owned(),
    }
}

/// JavaScript `String(number)`: JSC parses every JSON number as an `f64`, so
/// integers past 2^53-1 round and print via ECMAScript Number::toString
/// (`1.0` prints `1`).
fn js_number_text(number: &serde_json::Number) -> String {
    number.as_f64().map_or_else(|| number.to_string(), js_float_string)
}

/// JavaScript's `String(value)` for the template and hover value cases:
/// strings verbatim, `null`, booleans, JS number text, arrays joined with
/// commas (null entries empty) and objects as `[object Object]`.
fn js_value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => js_number_text(number),
        Value::Array(items) => items
            .iter()
            .map(|item| if item.is_null() { String::new() } else { js_value_text(item) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// JavaScript template interpolation of a property: a missing key renders
/// `undefined`, a null `null`, arrays via `Array.prototype.join` and numbers
/// through ECMAScript `Number::toString`.
fn js_interpolate(value: &Value, key: &str) -> String {
    match value.get(key) {
        None => "undefined".to_owned(),
        Some(value) => js_value_text(value),
    }
}

/// JavaScript `value + 1` rendered as a string, for the reference's
/// `line + 1`/`character + 1` positions: a missing numeric is `undefined + 1`
/// = `NaN`; strings concatenate `1`, null becomes `1`, booleans numeric, and
/// objects/arrays stringify before concatenating. JSON numbers are `f64` in
/// JavaScript, so `+ 1` is a double addition that rounds at the safe range.
fn js_add_one(value: Option<&Value>) -> String {
    match value {
        None => "NaN".to_owned(),
        Some(Value::Null | Value::Bool(false)) => "1".to_owned(),
        Some(Value::Bool(true)) => "2".to_owned(),
        Some(Value::Number(number)) => js_float_string(number.as_f64().unwrap_or(f64::NAN) + 1.0),
        Some(Value::String(text)) => format!("{text}1"),
        Some(other) => format!("{}1", js_value_text(other)),
    }
}

/// The 1-based position the reference reads through `<prefix>.range.start`;
/// a missing range throws the JSC dereference TypeError the tool surfaces,
/// and an absent line or character renders `NaN` (`undefined + 1`).
fn range_start_values(holder: &Value, prefix: &str) -> Result<(String, String), String> {
    let Some(range) = holder.get("range") else {
        return Err(format!("undefined is not an object (evaluating '{prefix}.range.start')"));
    };
    if range.is_null() {
        return Err(format!("null is not an object (evaluating '{prefix}.range.start')"));
    }
    let Some(start) = range.get("start") else {
        return Err(format!("undefined is not an object (evaluating '{prefix}.range.start.line')"));
    };
    if start.is_null() {
        return Err(format!("null is not an object (evaluating '{prefix}.range.start.line')"));
    }
    Ok((js_add_one(start.get("line")), js_add_one(start.get("character"))))
}

/// One `fromRanges` entry as `<line>:<character>` (both 1-based, absent
/// components `NaN`), the reference's `D.start.line + 1` template.
fn range_place(range: &Value) -> String {
    let start = range.get("start");
    format!(
        "{}:{}",
        js_add_one(start.and_then(|start| start.get("line"))),
        js_add_one(start.and_then(|start| start.get("character")))
    )
}

/// The reference's `sa`: `<file>:line:character`, 1-based; a missing URI
/// renders `<unknown location>` and a missing range throws.
fn location_label(location: &Value, cwd: Option<&Path>) -> Result<String, String> {
    let uri = location.get("uri").and_then(Value::as_str);
    let label = display_optional_uri(uri, cwd);
    let (line, character) = range_start_values(location, "e")?;
    Ok(format!("{label}:{line}:{character}"))
}

/// A Location or a LocationLink as a Location. A LocationLink's range is
/// `targetSelectionRange || targetRange` (the reference's `wp`).
fn as_location(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    if object.contains_key("targetUri") {
        let mut location = Map::new();
        location.insert("uri".to_owned(), object.get("targetUri").cloned().unwrap_or(Value::Null));
        let selection = object.get("targetSelectionRange").filter(|range| js_truthy(Some(range)));
        if let Some(range) = selection.or_else(|| object.get("targetRange")) {
            location.insert("range".to_owned(), range.clone());
        }
        return Value::Object(location);
    }
    value.clone()
}

/// `aa`: the reference's Location or LocationLink conversion for a definition
/// result, which first evaluates `"targetUri" in e`. A primitive or null
/// entry throws the JSC TypeError instead of being coerced or filtered.
fn as_location_checked(value: &Value) -> Result<Value, String> {
    if !value.is_object() && !value.is_array() {
        return Err("e is not an Object. (evaluating '\"targetUri\"in e')".to_owned());
    }
    Ok(as_location(value))
}

fn locations(value: Option<&Value>) -> Vec<Value> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.iter().map(as_location).collect(),
        Some(single) => vec![as_location(single)],
    }
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 { word.to_owned() } else { format!("{word}s") }
}

fn kind_name(kind: i64) -> &'static str {
    match kind {
        1 => "File",
        2 => "Module",
        3 => "Namespace",
        4 => "Package",
        5 => "Class",
        6 => "Method",
        7 => "Property",
        8 => "Field",
        9 => "Constructor",
        10 => "Enum",
        11 => "Interface",
        12 => "Function",
        13 => "Variable",
        14 => "Constant",
        15 => "String",
        16 => "Number",
        17 => "Boolean",
        18 => "Array",
        19 => "Object",
        20 => "Key",
        21 => "Null",
        22 => "EnumMember",
        23 => "Struct",
        24 => "Event",
        25 => "Operator",
        26 => "TypeParameter",
        _ => "Unknown",
    }
}

/// Group locations or symbols by their display file, in first-seen order.
fn grouped<'a, T: 'a>(
    items: impl Iterator<Item = &'a T>,
    file: impl Fn(&'a T) -> String,
) -> Vec<(String, Vec<&'a T>)> {
    let mut groups: Vec<(String, Vec<&'a T>)> = Vec::new();
    for item in items {
        let file = file(item);
        match groups.iter_mut().find(|(existing, _)| *existing == file) {
            Some((_, entries)) => entries.push(item),
            None => groups.push((file, vec![item])),
        }
    }
    groups
}

fn distinct_uri_count<'a>(items: impl IntoIterator<Item = &'a Value>) -> usize {
    let mut uris: Vec<&str> = Vec::new();
    for item in items {
        if let Some(uri) = truthy_uri(item)
            && !uris.contains(&uri)
        {
            uris.push(uri);
        }
    }
    uris.len()
}

/// `formatGoToDefinitionResult` (`Zl`), shared with goToImplementation.
fn format_definition(value: Option<&Value>, cwd: Option<&Path>) -> Result<String, String> {
    const NONE: &str = "No definition found. This may occur if the cursor is not on a symbol, or if the definition is in an external library not indexed by the LSP server.";
    let Some(value) = value.filter(|value| js_truthy(Some(value))) else {
        return Ok(NONE.to_owned());
    };
    if let Value::Array(items) = value {
        let mapped: Vec<Value> = items.iter().map(as_location_checked).collect::<Result<_, _>>()?;
        let valid: Vec<&Value> = mapped.iter().filter(|item| truthy_uri(item).is_some()).collect();
        if valid.is_empty() {
            return Ok(NONE.to_owned());
        }
        if valid.len() == 1 {
            return Ok(format!("Defined in {}", location_label(valid[0], cwd)?));
        }
        let mut lines = Vec::with_capacity(valid.len());
        for location in &valid {
            lines.push(format!("  {}", location_label(location, cwd)?));
        }
        return Ok(format!("Found {} definitions:\n{}", valid.len(), lines.join("\n")));
    }
    let location = as_location_checked(value)?;
    Ok(format!("Defined in {}", location_label(&location, cwd)?))
}

/// `formatFindReferencesResult` (`Pp`). A non-array result fails the
/// reference's first `s.filter` call with that JSC TypeError.
fn format_references(value: Option<&Value>, cwd: Option<&Path>) -> Result<String, String> {
    const NONE: &str = "No references found. This may occur if the symbol has no usages, or if the LSP server has not fully indexed the workspace.";
    let Some(value) = value.filter(|value| js_truthy(Some(value))) else {
        return Ok(NONE.to_owned());
    };
    let Value::Array(items) = value else {
        return Err(
            "s.filter is not a function. (In 's.filter((h)=>!h||!h.uri)', 's.filter' is undefined)"
                .to_owned(),
        );
    };
    if items.is_empty() {
        return Ok(NONE.to_owned());
    }
    let valid: Vec<&Value> = items.iter().filter(|item| truthy_uri(item).is_some()).collect();
    if valid.is_empty() {
        return Ok(NONE.to_owned());
    }
    if valid.len() == 1 {
        return Ok(format!("Found 1 reference:\n  {}", location_label(valid[0], cwd)?));
    }
    let groups =
        grouped(valid.iter().copied(), |location| display_optional_uri(truthy_uri(location), cwd));
    let mut lines =
        vec![format!("Found {} references across {} files:", valid.len(), groups.len())];
    for (file, entries) in groups {
        lines.push(format!("\n{file}:"));
        for location in entries {
            let (line, character) = range_start_values(location, "v")?;
            lines.push(format!("  Line {line}:{character}"));
        }
    }
    Ok(lines.join("\n"))
}

/// The contents of a hover, rendered as text. The reference's `SS` returns
/// the object's `value` verbatim (undefined when the key is absent), throws
/// `"kind" in e` when contents are undefined or a non-container primitive,
/// and joins arrays with a blank line (measured 2026-12-25, F636/F638, and
/// the primitive contents sentence `5 is not an Object. ...`).
fn hover_text(contents: Option<&Value>) -> Result<Option<String>, String> {
    match contents {
        None => Err("undefined is not an Object. (evaluating '\"kind\"in e')".to_owned()),
        Some(Value::Null) => Err("null is not an Object. (evaluating '\"kind\"in e')".to_owned()),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(Value::Number(number)) => {
            Err(format!("{} is not an Object. (evaluating '\"kind\"in e')", js_number_text(number)))
        }
        Some(Value::Bool(flag)) => {
            Err(format!("{flag} is not an Object. (evaluating '\"kind\"in e')"))
        }
        Some(Value::Array(items)) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(text) => parts.push(text.clone()),
                    Value::Object(_) => {
                        parts.push(item.get("value").map_or_else(String::new, |value| {
                            if value.is_null() { String::new() } else { js_value_text(value) }
                        }));
                    }
                    Value::Null => {
                        return Err("null is not an object (evaluating 'n.value')".to_owned());
                    }
                    _ => parts.push(String::new()),
                }
            }
            Ok(Some(parts.join("\n\n")))
        }
        Some(Value::Object(object)) => match object.get("value") {
            None => Ok(None),
            Some(Value::Null) => Ok(Some("null".to_owned())),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(other) => Ok(Some(js_value_text(other))),
        },
    }
}

/// `formatHoverResult` (`Dp`); the hover formatter returns `undefined` when
/// an object contents has no `value`, which the tool renders as absent
/// result (measured 2026-12-25, F638).
fn format_hover(value: Option<&Value>, _cwd: Option<&Path>) -> Result<Option<String>, String> {
    const NONE: &str = "No hover information available. This may occur if the cursor is not on a symbol, or if the LSP server has not fully indexed the file.";
    let Some(value) = value.filter(|value| js_truthy(Some(value))) else {
        return Ok(Some(NONE.to_owned()));
    };
    let text = hover_text(value.get("contents"))?;
    if value.get("range").is_some_and(|range| js_truthy(Some(range))) {
        let (line, character) = range_start_values(value, "e")?;
        let text = text.unwrap_or_else(|| "undefined".to_owned());
        return Ok(Some(format!("Hover info at {line}:{character}:\n\n{text}")));
    }
    Ok(text)
}

/// `Wp`: the reference's count for a hierarchy where a null entry throws on
/// `r.children` instead of being skipped.
fn checked_symbol_count(symbols: &[Value]) -> Result<usize, String> {
    let mut count = symbols.len();
    for symbol in symbols {
        if symbol.is_null() {
            return Err("null is not an object (evaluating 'r.children')".to_owned());
        }
        if let Some(children) = symbol.get("children").filter(|children| js_truthy(Some(children)))
            && let Some(items) = children.as_array()
            && !items.is_empty()
        {
            count += checked_symbol_count(items)?;
        }
    }
    Ok(count)
}

fn symbol_lines(symbol: &Value, depth: usize, out: &mut Vec<String>) -> Result<(), String> {
    if symbol.is_null() {
        return Err("null is not an object (evaluating 'e.kind')".to_owned());
    }
    let indent = "  ".repeat(depth);
    let mut line = format!(
        "{indent}{} ({})",
        js_interpolate(symbol, "name"),
        kind_name(symbol.get("kind").and_then(Value::as_i64).unwrap_or(0))
    );
    if let Some(detail) =
        symbol.get("detail").and_then(Value::as_str).filter(|detail| !detail.is_empty())
    {
        line.push(' ');
        line.push_str(detail);
    }
    let (start, _) = range_start_values(symbol, "e")?;
    let _ = write!(line, " - Line {start}");
    out.push(line);
    if let Some(children) = symbol.get("children").and_then(Value::as_array) {
        for child in children {
            symbol_lines(child, depth + 1, out)?;
        }
    }
    Ok(())
}

/// `formatDocumentSymbolResult` (`Fp`); a SymbolInformation list renders as
/// the workspace-symbol form, while a truthy non-array result throws.
fn format_document_symbols(value: Option<&Value>, cwd: Option<&Path>) -> Result<String, String> {
    const NONE: &str = "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file.";
    let Some(value) = value.filter(|value| js_truthy(Some(value))) else {
        return Ok(NONE.to_owned());
    };
    let items: &[Value] = match value {
        Value::Array(items) => items.as_slice(),
        Value::Object(_) => return Err("{} is not iterable".to_owned()),
        Value::Number(_) => return Err("number is not iterable".to_owned()),
        Value::Bool(flag) => return Err(format!("{flag} is not iterable")),
        Value::String(_) => {
            return Err("s[0] is not an Object. (evaluating '\"range\"in s[0]')".to_owned());
        }
        Value::Null => return Ok(NONE.to_owned()),
    };
    if items.is_empty() {
        return Ok(NONE.to_owned());
    }
    if let Some(first) = items.first()
        && js_truthy(Some(first))
        && !first.is_object()
        && !first.is_array()
        && !first.is_null()
    {
        return Err("s[0] is not an Object. (evaluating '\"range\"in s[0]')".to_owned());
    }
    if items[0].as_object().is_some_and(|first| first.contains_key("location")) {
        return format_workspace_symbols(Some(value), cwd);
    }
    let mut lines = vec!["Document symbols:".to_owned()];
    for symbol in items {
        symbol_lines(symbol, 0, &mut lines)?;
    }
    Ok(lines.join("\n"))
}

/// The `documentSymbol` count expression `xS` evaluates before its
/// formatter: `s[0]`'s `"range" in` probe can throw on a primitive, and the
/// hierarchy count can throw on a null child.
fn document_symbol_precheck(value: Option<&Value>) -> Result<(usize, usize), String> {
    let Some(value) = value.filter(|value| js_truthy(Some(value))) else {
        return Ok((0, 0));
    };
    match value {
        Value::Array(items) => {
            let length = items.len();
            let mut count = length;
            if let Some(first) = items.first()
                && js_truthy(Some(first))
            {
                let has_range = match first {
                    Value::Object(object) => object.contains_key("range"),
                    Value::Array(_) | Value::Null => false,
                    _ => {
                        return Err(
                            "s[0] is not an Object. (evaluating '\"range\"in s[0]')".to_owned()
                        );
                    }
                };
                if has_range {
                    count = checked_symbol_count(items)?;
                }
            }
            Ok((count, usize::from(length > 0)))
        }
        Value::String(_) => {
            Err("s[0] is not an Object. (evaluating '\"range\"in s[0]')".to_owned())
        }
        Value::Number(_) => Err("number is not iterable".to_owned()),
        Value::Bool(flag) => Err(format!("{flag} is not iterable")),
        Value::Object(_) => Err("{} is not iterable".to_owned()),
        Value::Null => Ok((0, 0)),
    }
}

/// `formatWorkspaceSymbolResult` (`eu`).
fn format_workspace_symbols(value: Option<&Value>, cwd: Option<&Path>) -> Result<String, String> {
    const NONE: &str = "No symbols found in workspace. This may occur if the workspace is empty, or if the LSP server has not finished indexing the project.";
    let items: &[Value] = match value {
        Some(Value::Array(items)) => items.as_slice(),
        Some(other) if js_truthy(Some(other)) => {
            return Err(
                "s.filter is not a function. (In 's.filter((T)=>!T||!T.location||!T.location.uri)', 's.filter' is undefined)"
                    .to_owned(),
            );
        }
        _ => return Ok(NONE.to_owned()),
    };
    let found: Vec<&Value> =
        items.iter().filter(|item| item.get("location").and_then(truthy_uri).is_some()).collect();
    if found.is_empty() {
        return Ok(NONE.to_owned());
    }
    let mut lines =
        vec![format!("Found {} {} in workspace:", found.len(), plural(found.len(), "symbol"))];
    let groups = grouped(found.iter().copied(), |symbol| {
        display_optional_uri(symbol.get("location").and_then(truthy_uri), cwd)
    });
    for (file, entries) in groups {
        lines.push(format!("\n{file}:"));
        for symbol in entries {
            let Some(location) = symbol.get("location") else {
                continue;
            };
            let (line_no, _) = range_start_values(location, "v.location")?;
            let mut line = format!(
                "  {} ({}) - Line {line_no}",
                js_interpolate(symbol, "name"),
                kind_name(symbol.get("kind").and_then(Value::as_i64).unwrap_or(0))
            );
            if let Some(container) = symbol
                .get("containerName")
                .and_then(Value::as_str)
                .filter(|container| !container.is_empty())
            {
                let _ = write!(line, " in {container}");
            }
            lines.push(line);
        }
    }
    Ok(lines.join("\n"))
}

fn call_hierarchy_label(item: &Value, cwd: Option<&Path>) -> Result<String, String> {
    if item.is_null() {
        return Err("null is not an object (evaluating 'e.uri')".to_owned());
    }
    let name = js_interpolate(item, "name");
    let kind = kind_name(item.get("kind").and_then(Value::as_i64).unwrap_or(0));
    let Some(uri) = item.get("uri").and_then(Value::as_str).filter(|uri| !uri.is_empty()) else {
        return Ok(format!("{name} ({kind}) - <unknown location>"));
    };
    let (line, _) = range_start_values(item, "e")?;
    let mut label = format!("{name} ({kind}) - {}:{line}", display_uri(uri, cwd));
    if let Some(detail) =
        item.get("detail").and_then(Value::as_str).filter(|detail| !detail.is_empty())
    {
        let _ = write!(label, " [{detail}]");
    }
    Ok(label)
}

/// `formatCallHierarchyItemResult` (`Up`).
fn format_call_hierarchy(value: Option<&Value>, cwd: Option<&Path>) -> Result<String, String> {
    const NONE: &str = "No call hierarchy item found at this position";
    let Some(value) = value.filter(|value| js_truthy(Some(value))) else {
        return Ok(NONE.to_owned());
    };
    match value {
        Value::Array(items) => {
            if items.is_empty() {
                return Ok(NONE.to_owned());
            }
            if items.len() == 1 {
                return Ok(format!(
                    "Call hierarchy item: {}",
                    call_hierarchy_label(&items[0], cwd)?
                ));
            }
            let mut lines = vec![format!("Found {} call hierarchy items:", items.len())];
            for item in items {
                lines.push(format!("  {}", call_hierarchy_label(item, cwd)?));
            }
            Ok(lines.join("\n"))
        }
        Value::String(text) => {
            let length = text.encode_utf16().count();
            if length == 0 {
                return Ok(NONE.to_owned());
            }
            let label = "undefined (Unknown) - <unknown location>";
            if length == 1 {
                Ok(format!("Call hierarchy item: {label}"))
            } else {
                let mut lines = vec![format!("Found {length} call hierarchy items:")];
                for _ in text.chars() {
                    lines.push(format!("  {label}"));
                }
                Ok(lines.join("\n"))
            }
        }
        Value::Object(_) => Err("{} is not iterable".to_owned()),
        Value::Number(_) => Err("number is not iterable".to_owned()),
        Value::Bool(flag) => Err(format!("{flag} is not iterable")),
        Value::Null => Ok(NONE.to_owned()),
    }
}

fn from_ranges(item: &Value) -> String {
    item["fromRanges"]
        .as_array()
        .map(|ranges| ranges.iter().map(range_place).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

/// `formatIncomingCallsResult` (`Bp`).
fn format_incoming_calls(value: Option<&Value>, cwd: Option<&Path>) -> Result<String, String> {
    const NONE: &str = "No incoming calls found (nothing calls this function)";
    let Some(value) = value.filter(|value| js_truthy(Some(value))) else {
        return Ok(NONE.to_owned());
    };
    let items: &[Value] = match value {
        Value::Array(items) => items.as_slice(),
        Value::String(text) => {
            let length = text.encode_utf16().count();
            if length == 0 {
                return Ok(NONE.to_owned());
            }
            return Ok(format!("Found {length} incoming {}:", plural(length, "call")));
        }
        Value::Object(_) => return Err("{} is not iterable".to_owned()),
        Value::Number(_) => return Err("number is not iterable".to_owned()),
        Value::Bool(flag) => return Err(format!("{flag} is not iterable")),
        Value::Null => return Ok(NONE.to_owned()),
    };
    if items.iter().any(Value::is_null) {
        return Err("null is not an object (evaluating 'g.from')".to_owned());
    }
    if items.is_empty() {
        return Ok(NONE.to_owned());
    }
    let mut lines =
        vec![format!("Found {} incoming {}:", items.len(), plural(items.len(), "call"))];
    let calls: Vec<&Value> = items.iter().filter(|call| js_truthy(call.get("from"))).collect();
    let groups = grouped(calls.iter().copied(), |call| {
        display_optional_uri(
            call.get("from").and_then(|from| from.get("uri")).and_then(Value::as_str),
            cwd,
        )
    });
    for (file, entries) in groups {
        lines.push(format!("\n{file}:"));
        for call in entries {
            let Some(from) = call.get("from") else {
                continue;
            };
            let (line_no, _) = range_start_values(from, "h.from")?;
            let mut line = format!(
                "  {} ({}) - Line {line_no}",
                js_interpolate(from, "name"),
                kind_name(from.get("kind").and_then(Value::as_i64).unwrap_or(0))
            );
            if let Some(ranges) =
                call.get("fromRanges").and_then(Value::as_array).filter(|ranges| !ranges.is_empty())
            {
                let places: Vec<String> = ranges.iter().map(range_place).collect();
                let _ = write!(line, " [calls at: {}]", places.join(", "));
            }
            lines.push(line);
        }
    }
    Ok(lines.join("\n"))
}

/// `formatOutgoingCallsResult` (`Np`).
fn format_outgoing_calls(value: Option<&Value>, cwd: Option<&Path>) -> Result<String, String> {
    const NONE: &str = "No outgoing calls found (this function calls nothing)";
    let Some(value) = value.filter(|value| js_truthy(Some(value))) else {
        return Ok(NONE.to_owned());
    };
    let items: &[Value] = match value {
        Value::Array(items) => items.as_slice(),
        Value::String(text) => {
            let length = text.encode_utf16().count();
            if length == 0 {
                return Ok(NONE.to_owned());
            }
            return Ok(format!("Found {length} outgoing {}:", plural(length, "call")));
        }
        Value::Object(_) => return Err("{} is not iterable".to_owned()),
        Value::Number(_) => return Err("number is not iterable".to_owned()),
        Value::Bool(flag) => return Err(format!("{flag} is not iterable")),
        Value::Null => return Ok(NONE.to_owned()),
    };
    if items.iter().any(Value::is_null) {
        return Err("null is not an object (evaluating 'g.to')".to_owned());
    }
    if items.is_empty() {
        return Ok(NONE.to_owned());
    }
    let mut lines =
        vec![format!("Found {} outgoing {}:", items.len(), plural(items.len(), "call"))];
    let calls: Vec<&Value> = items.iter().filter(|call| js_truthy(call.get("to"))).collect();
    let groups = grouped(calls.iter().copied(), |call| {
        display_optional_uri(
            call.get("to").and_then(|to| to.get("uri")).and_then(Value::as_str),
            cwd,
        )
    });
    for (file, entries) in groups {
        lines.push(format!("\n{file}:"));
        for call in entries {
            let Some(to) = call.get("to") else {
                continue;
            };
            let (line_no, _) = range_start_values(to, "h.to")?;
            let mut line = format!(
                "  {} ({}) - Line {line_no}",
                js_interpolate(to, "name"),
                kind_name(to.get("kind").and_then(Value::as_i64).unwrap_or(0))
            );
            let places = from_ranges(call);
            if !places.is_empty() {
                let _ = write!(line, " [called from: {places}]");
            }
            lines.push(line);
        }
    }
    Ok(lines.join("\n"))
}

/// The formatting and counts `xS` returns: `text: None` is the reference
/// formatter's `undefined` result (hover contents without a value).
struct Formatted {
    text: Option<String>,
    result_count: Option<usize>,
    file_count: Option<usize>,
}

fn format_result(operation: &str, value: Option<&Value>, cwd: &Path) -> Result<Formatted, String> {
    let cwd = Some(cwd);
    match operation {
        "goToDefinition" | "goToImplementation" => {
            let mapped: Vec<Value> = match value {
                Some(Value::Array(items)) => {
                    items.iter().map(as_location_checked).collect::<Result<_, _>>()?
                }
                Some(single) if js_truthy(Some(single)) => vec![as_location_checked(single)?],
                _ => Vec::new(),
            };
            let text = format_definition(value, cwd)?;
            let valid: Vec<&Value> =
                mapped.iter().filter(|location| truthy_uri(location).is_some()).collect();
            Ok(Formatted {
                text: Some(text),
                result_count: Some(valid.len()),
                file_count: Some(distinct_uri_count(valid.iter().copied())),
            })
        }
        "findReferences" => {
            let text = format_references(value, cwd)?;
            let items: &[Value] = match value {
                Some(Value::Array(items)) => items.as_slice(),
                _ => &[],
            };
            let valid: Vec<&Value> =
                items.iter().filter(|location| truthy_uri(location).is_some()).collect();
            Ok(Formatted {
                text: Some(text),
                result_count: Some(valid.len()),
                file_count: Some(distinct_uri_count(valid.iter().copied())),
            })
        }
        "hover" => {
            let text = format_hover(value, cwd)?;
            let truthy = usize::from(js_truthy(value));
            Ok(Formatted { text, result_count: Some(truthy), file_count: Some(truthy) })
        }
        "documentSymbol" => {
            let (count, file_count) = document_symbol_precheck(value)?;
            let text = format_document_symbols(value, cwd)?;
            Ok(Formatted {
                text: Some(text),
                result_count: Some(count),
                file_count: Some(file_count),
            })
        }
        "workspaceSymbol" => {
            let items: &[Value] = match value {
                Some(Value::Array(items)) => items.as_slice(),
                Some(other) if js_truthy(Some(other)) => {
                    return Err(
                        "s.filter is not a function. (In 's.filter((T)=>!T||!T.location||!T.location.uri)', 's.filter' is undefined)"
                            .to_owned(),
                    );
                }
                _ => &[],
            };
            let text = format_workspace_symbols(value, cwd)?;
            let found: Vec<&Value> = items
                .iter()
                .filter(|item| item.get("location").and_then(truthy_uri).is_some())
                .collect();
            let locations: Vec<&Value> =
                found.iter().filter_map(|symbol| symbol.get("location")).collect();
            Ok(Formatted {
                text: Some(text),
                result_count: Some(found.len()),
                file_count: Some(distinct_uri_count(locations)),
            })
        }
        "prepareCallHierarchy" => {
            let text = format_call_hierarchy(value, cwd)?;
            let items: &[Value] = match value {
                Some(Value::Array(items)) => items.as_slice(),
                Some(other) if js_truthy(Some(other)) => {
                    return Err(
                        "s.map is not a function. (In 's.map((g)=>g.uri)', 's.map' is undefined)"
                            .to_owned(),
                    );
                }
                _ => &[],
            };
            let uris = items
                .iter()
                .filter_map(|item| item.get("uri").and_then(Value::as_str))
                .filter(|uri| !uri.is_empty());
            let mut files: Vec<&str> = Vec::new();
            for uri in uris {
                if !files.contains(&uri) {
                    files.push(uri);
                }
            }
            Ok(Formatted {
                text: Some(text),
                result_count: Some(items.len()),
                file_count: Some(files.len()),
            })
        }
        "incomingCalls" => {
            let text = format_incoming_calls(value, cwd)?;
            let items: &[Value] = match value {
                Some(Value::Array(items)) => items.as_slice(),
                Some(other) if js_truthy(Some(other)) => {
                    return Err(
                        "s.map is not a function. (In 's.map((g)=>g.from?.uri)', 's.map' is undefined)"
                            .to_owned(),
                    );
                }
                _ => &[],
            };
            let uris = items.iter().filter_map(|call| {
                call.get("from").and_then(|from| from.get("uri")).and_then(Value::as_str)
            });
            let mut files: Vec<&str> = Vec::new();
            for uri in uris {
                if !uri.is_empty() && !files.contains(&uri) {
                    files.push(uri);
                }
            }
            Ok(Formatted {
                text: Some(text),
                result_count: Some(items.len()),
                file_count: Some(files.len()),
            })
        }
        "outgoingCalls" => {
            let text = format_outgoing_calls(value, cwd)?;
            let items: &[Value] = match value {
                Some(Value::Array(items)) => items.as_slice(),
                Some(other) if js_truthy(Some(other)) => {
                    return Err(
                        "s.map is not a function. (In 's.map((g)=>g.to?.uri)', 's.map' is undefined)"
                            .to_owned(),
                    );
                }
                _ => &[],
            };
            let uris = items.iter().filter_map(|call| {
                call.get("to").and_then(|to| to.get("uri")).and_then(Value::as_str)
            });
            let mut files: Vec<&str> = Vec::new();
            for uri in uris {
                if !uri.is_empty() && !files.contains(&uri) {
                    files.push(uri);
                }
            }
            Ok(Formatted {
                text: Some(text),
                result_count: Some(items.len()),
                file_count: Some(files.len()),
            })
        }
        _ => Ok(Formatted { text: Some(String::new()), result_count: None, file_count: None }),
    }
}

/// The reference's `xS` outcome wrapped as the tool result: a formatter
/// throw answers `Error performing <operation>: <JS message>` with no
/// resultCount/fileCount; an undefined hover result answers the no-output
/// placeholder with the `result` key omitted.
fn formatted_outcome(operation: &str, value: &Value, cwd: &Path, file: &str) -> NativeOutcome {
    match format_result(operation, Some(value), cwd) {
        Ok(formatted) => {
            let counts = formatted.result_count.zip(formatted.file_count);
            match formatted.text {
                Some(text) => result(operation, text, file, counts),
                None => result_absent(operation, file, counts),
            }
        }
        Err(message) => {
            result(operation, format!("Error performing {operation}: {message}"), file, None)
        }
    }
}

/// The file paths a location-derived result refers to, for the git-ignore
/// filter: definition results as locations, workspace symbols as their
/// locations.
fn result_paths(operation: &str, value: &Value) -> Vec<Value> {
    match operation {
        "goToDefinition" | "goToImplementation" | "findReferences" => locations(Some(value)),
        "workspaceSymbol" => value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.get("location").and_then(truthy_uri).is_some())
                    .map(|item| item["location"].clone())
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// `$p`: drop locations whose file is under a git-ignored path. Returns the
/// number of dropped entries.
fn drop_git_ignored(locations: &mut Vec<Value>, cwd: &Path) -> usize {
    let mut paths: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for location in locations.iter() {
        let uri = location["uri"].as_str().unwrap_or_default();
        let path = uri_path(uri);
        if !path.is_empty() && seen.insert(path.clone()) {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return 0;
    }
    let mut ignored: Vec<String> = Vec::new();
    // Serial chunks of 50 with a 5 s timeout each is the reference's own
    // loop (`$p` in chunk-9yybzjm7.js), so the worst-case latency is its
    // own; running the calls concurrently would change nothing observable
    // but would move away from the measured shape.
    for chunk in paths.chunks(GIT_IGNORE_CHUNK) {
        let mut command = Command::new("git");
        command.arg("check-ignore").args(chunk).current_dir(cwd);
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::null());
        // A git that cannot run, answer or be read leaves the locations
        // unfiltered.
        let Ok(mut child) = command.spawn() else {
            return 0;
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return 0;
        };
        let reader = std::thread::spawn(move || {
            let mut buffer = String::new();
            let mut reader = BufReader::new(stdout);
            let _ = reader.read_to_string(&mut buffer);
            buffer
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
            if started.elapsed() >= GIT_IGNORE_TIMEOUT {
                let _ = child.kill();
                // Reap the killed child so it cannot linger as a zombie.
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let output = reader.join().unwrap_or_default();
        // Exit 1 is git's ordinary "none of these are ignored".
        if status.is_some_and(|status| status.success()) {
            for line in output.lines() {
                let line = line.trim();
                if !line.is_empty() {
                    ignored.push(line.to_owned());
                }
            }
        }
    }
    if ignored.is_empty() {
        return 0;
    }
    let before = locations.len();
    locations.retain(|location| {
        let path = uri_path(location["uri"].as_str().unwrap_or_default());
        path.is_empty() || !ignored.contains(&path)
    });
    before - locations.len()
}

/// One open document: the text the server was last told about. The
/// `didOpen`/`didChange` version counter lives in [`DOCUMENT_VERSIONS`] so it
/// survives a server restart.
struct Document {
    text: String,
}

/// Why opening a document did not complete: the file read or the server
/// notification failed.
#[derive(Debug)]
enum OpenDocumentError {
    Read(std::io::Error),
    Notify(String),
}

/// Per-server document versions that survive a server restart: the
/// reference's manager keeps the same URI's counter, so the restarted
/// server's `didOpen` carries the next version (measured 2026-11-19: a
/// crashed server's replacement opens at version 2).
#[derive(Default)]
struct VersionState {
    counts: HashMap<String, u64>,
    /// Least-recently-used order: every open and every edit refreshes its
    /// place, so a count that is still in use is never the one evicted.
    order: std::collections::VecDeque<String>,
}

static DOCUMENT_VERSIONS: OnceLock<Mutex<VersionState>> = OnceLock::new();

/// The counters survive restarts; past this many entries the least-recently
/// used one is dropped rather than the map growing without bound.
const DOCUMENT_VERSION_CAP: usize = 4096;

fn next_version(server: &str, uri: &str) -> u64 {
    let mut state = DOCUMENT_VERSIONS
        .get_or_init(|| Mutex::new(VersionState::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = format!("{server}\n{uri}");
    if let Some(index) = state.order.iter().position(|entry| entry == &key) {
        state.order.remove(index);
    }
    state.order.push_back(key.clone());
    while state.order.len() > DOCUMENT_VERSION_CAP {
        if let Some(oldest) = state.order.pop_front() {
            state.counts.remove(&oldest);
        }
    }
    let version = state.counts.entry(key).or_insert(0);
    *version += 1;
    *version
}

/// The manager's view of one server's lifecycle (`Dqt`'s `s`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServerState {
    Starting,
    Running,
    Error,
}

/// The exit watcher's classification of one server process.
struct CrashSignal {
    /// A non-zero exit or signal: the reference marks the client errored and
    /// disposes pending requests.
    crashed: std::sync::atomic::AtomicBool,
    /// The crash sentence the reference builds, e.g. `LSP server good crashed
    /// with exit code 1` (unquoted name, proven 2026-12-25).
    message: Mutex<Option<String>>,
    /// Exit code zero: the process stopped without a crash; the reference
    /// leaves pending requests unresolved.
    exited_zero: std::sync::atomic::AtomicBool,
    /// The watcher classified the process exit.
    classified: std::sync::atomic::AtomicBool,
    /// A deliberate stop is in progress, which suppresses crash handling.
    stopping: std::sync::atomic::AtomicBool,
    /// Stops the watcher and helper threads when the process is replaced.
    stop_monitor: std::sync::atomic::AtomicBool,
    /// The reader observed stdout EOF.
    stream_closed: std::sync::atomic::AtomicBool,
    /// Guards `wake` so a flag change and its notification cannot race a
    /// waiter between re-checking the flag and parking.
    gate: Mutex<()>,
    wake: Condvar,
}

impl Default for CrashSignal {
    fn default() -> Self {
        Self {
            crashed: std::sync::atomic::AtomicBool::new(false),
            message: Mutex::new(None),
            exited_zero: std::sync::atomic::AtomicBool::new(false),
            classified: std::sync::atomic::AtomicBool::new(false),
            stopping: std::sync::atomic::AtomicBool::new(false),
            stop_monitor: std::sync::atomic::AtomicBool::new(false),
            stream_closed: std::sync::atomic::AtomicBool::new(false),
            gate: Mutex::new(()),
            wake: Condvar::new(),
        }
    }
}

impl CrashSignal {
    /// Wakes every waiter parked on this signal's lifecycle state. Callers
    /// store their flag before calling, so a waiter released by this call
    /// always sees the new value.
    fn notify(&self) {
        let _guard = self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.wake.notify_all();
    }

    /// Waits until the exit watcher (or a protocol violation) has classified
    /// the process, bounded by `max` so a connection that died without a
    /// process exit cannot park the caller. Called without any server lock so
    /// a wait never blocks another server's callers.
    fn wait_until_classified(&self, dead: &std::sync::atomic::AtomicBool, max: Duration) {
        if !dead.load(std::sync::atomic::Ordering::SeqCst)
            || self.classified.load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let deadline = Instant::now() + max;
        let mut guard = self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while !self.classified.load(std::sync::atomic::Ordering::SeqCst) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            (guard, _) = self
                .wake
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Parks a reader that reached stdout EOF until the connection is
    /// disposed or the monitor is stopped, instead of polling those flags.
    fn wait_for_close(&self, dead: &std::sync::atomic::AtomicBool) {
        let mut guard = self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while !dead.load(std::sync::atomic::Ordering::SeqCst)
            && !self.stopping.load(std::sync::atomic::Ordering::SeqCst)
            && !self.stop_monitor.load(std::sync::atomic::Ordering::SeqCst)
        {
            guard = self.wake.wait(guard).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// A timed wait for the exit watcher: coarser than a busy poll and woken
    /// immediately when the monitor is stopped.
    fn wait_tick(&self, interval: Duration) {
        let guard = self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = self.wake.wait_timeout(guard, interval);
    }
}

/// A running language server. All writes to its stdin go through the writer
/// thread's channel, so a reader-thread reply and a request cannot interleave
/// mid-frame.
struct Server {
    child: std::sync::Arc<Mutex<Child>>,
    /// The process-group leader's pid while it is unreaped; zero once a stop
    /// has reaped it. A second stop must not signal a freed pid, whose group
    /// id may now name a stranger (the MCP group guard's rule).
    pid: u32,
    writer: std::sync::mpsc::Sender<Value>,
    /// The reply queue and id counter, behind its own lock. A request holds
    /// only this for its exchange, so a blocked request never freezes the
    /// document state or a teardown.
    requests: std::sync::Arc<Mutex<Requests>>,
    /// Set when the connection is disposed: a pending request reports the
    /// disposed connection.
    dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
    crash: std::sync::Arc<CrashSignal>,
    documents: HashMap<String, Document>,
    /// Document URIs in least-recently-used order, for the 50-document cap.
    order: std::collections::VecDeque<String>,
    config: ServerConfig,
    state: ServerState,
    /// Whether the connection completed its `initialize` handshake (`c` in
    /// the reference client): cleared on a clean close or exit code zero
    /// while the manager state stays `running`.
    initialized: bool,
    /// Crashes since the last successful start (`y`; reset to 0 on start).
    crashes: u64,
    /// Whether the exceeded-max-restarts error was reported (`w`).
    max_reported: bool,
    /// The last start/crash error (`g`).
    last_error: Option<String>,
    /// Whether this process's crash already moved into `crashes`.
    crash_recorded: bool,
}

/// The reply queue and the next request id, serialized by their own lock.
struct Requests {
    messages: Receiver<Value>,
    next_id: u64,
}

impl Requests {
    /// Sends one request and waits for its reply. The caller holds this
    /// state's lock for the whole exchange, which serializes requests on one
    /// server; the server's own lock is not held. A caller queued behind
    /// another exchange cancels before it sends its frame when its own turn
    /// is interrupted or the session shuts down; an exchange already sent
    /// holds a turn interrupt until it settles: `policy` decides whether the
    /// settled exchange reports it, or ignores it across the startup
    /// handshake; a session shutdown still abandons every pending exchange
    /// promptly. The exchange gets its own full `timeout` guard from the
    /// moment it holds the queue; a zero guard fails before a frame is sent.
    fn request(
        &mut self,
        name: &str,
        dead: &std::sync::atomic::AtomicBool,
        writer: &std::sync::mpsc::Sender<Value>,
        method: &str,
        params: Option<&Value>,
        timeout: Duration,
        policy: InterruptPolicy,
    ) -> Result<Value, RequestFailure> {
        let now = interrupt_epoch();
        if policy.abandons(now) {
            return Err(interrupted_request(name, method));
        }
        if timeout.is_zero() {
            let now = interrupt_epoch();
            if policy.shutting_down(now) || policy.interrupted(now) {
                return Err(interrupted_with(name, method, true, false));
            }
            return Err(timeout_error(name, method, timeout));
        }
        let deadline = Instant::now() + timeout;
        self.next_id += 1;
        let id = self.next_id;
        // The stop sequence's `shutdown` omits `params` entirely, like the
        // reference's frame (measured 2026-12-26, F645).
        let mut frame = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if let Some(params) = params {
            frame["params"] = params.clone();
        }
        if writer.send(frame).is_err() {
            let now = interrupt_epoch();
            if policy.shutting_down(now) || policy.interrupted(now) {
                return Err(interrupted_with(name, method, false, true));
            }
            return Err(stdin_closed(name));
        }
        loop {
            // A session shutdown or an aborting stop wait cannot reach the
            // turn select while a tool blocks its future, so the wait watches
            // its epoch itself.
            if policy.abandons(interrupt_epoch()) {
                return Err(interrupted_request(name, method));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let now = interrupt_epoch();
                if policy.shutting_down(now) || policy.interrupted(now) {
                    return Err(interrupted_with(name, method, true, false));
                }
                return Err(timeout_error(name, method, timeout));
            }
            // The dead flag is re-checked on a short tick, so a wedged
            // writer fails the pending request instead of parking on the
            // guard until the deadline.
            let slice = remaining.min(DEAD_CHECK_INTERVAL);
            match self.messages.recv_timeout(slice) {
                Ok(message) => {
                    if message.get("id").and_then(Value::as_u64) != Some(id) {
                        continue;
                    }
                    // A reply that lands after the interrupt must not win the
                    // race: the reference rejects the tool deterministically
                    // once the exchange settles (measured 2026-11-25, F644:
                    // the reply is awaited without a cancellation token, then
                    // the interrupt is reported).
                    let now = interrupt_epoch();
                    if policy.shutting_down(now) || policy.interrupted(now) {
                        return Err(interrupted_request(name, method));
                    }
                    if let Some(error) = message.get("error").filter(|error| !error.is_null()) {
                        // The reference's server wrapper reports a failed
                        // request with its method and server name, while the
                        // initialize path rethrows the bare JSON-RPC message.
                        let cause = error["message"]
                            .as_str()
                            .map_or_else(|| error.to_string(), str::to_owned);
                        return Err(RequestFailure {
                            message: format!(
                                "LSP request '{method}' failed for server '{name}': {cause}"
                            ),
                            timed_out: false,
                            dead: false,
                            interrupted: false,
                            kind: "user-rejected",
                            rpc_message: Some(cause),
                        });
                    }
                    return Ok(message.get("result").cloned().unwrap_or(Value::Null));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if dead.load(std::sync::atomic::Ordering::SeqCst) {
                        let now = interrupt_epoch();
                        if policy.shutting_down(now) || policy.interrupted(now) {
                            return Err(interrupted_with(name, method, false, true));
                        }
                        return Err(disposed(name, method));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let now = interrupt_epoch();
                    if policy.shutting_down(now) || policy.interrupted(now) {
                        return Err(interrupted_with(name, method, false, true));
                    }
                    return Err(disposed(name, method));
                }
            }
        }
    }
}

/// Takes a server's reply queue without waiting past the caller's own
/// interrupt or the caller's guard: a caller queued behind another exchange
/// polls in slices and aborts on its turn interrupt or a session shutdown
/// before it sends a frame. The queue wait is bounded separately from the
/// exchange's own guard, and its expiry is not a timeout of the server, so it
/// never evicts a healthy instance.
fn lock_requests<'a>(
    requests: &'a Mutex<Requests>,
    name: &str,
    method: &str,
    timeout: Duration,
    policy: InterruptPolicy,
) -> Result<std::sync::MutexGuard<'a, Requests>, RequestFailure> {
    let mut queued = false;
    let deadline = Instant::now() + timeout;
    loop {
        if queued {
            let now = interrupt_epoch();
            if policy.shutting_down(now) || policy.interrupted(now) {
                return Err(interrupted_request(name, method));
            }
            if deadline.saturating_duration_since(Instant::now()).is_zero() {
                return Err(queue_timeout_error(name, method, timeout));
            }
        }
        match requests.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                queued = true;
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    let now = interrupt_epoch();
                    if policy.shutting_down(now) || policy.interrupted(now) {
                        return Err(interrupted_request(name, method));
                    }
                    return Err(queue_timeout_error(name, method, timeout));
                }
                std::thread::sleep(remaining.min(LOCK_WAIT_SLICE));
            }
        }
    }
}

/// The synthetic result content an interrupted call carries, shared with the
/// engine's per-call abort check.
pub const INTERRUPT_SENTENCE: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you are doing and wait for the user to tell you how to proceed.";

/// The `turn-abort` reason's synthetic content (`vv` in the reference).
pub const TURN_ABORT_SENTENCE: &str = "[Tool call did not complete: the turn was ended to deliver the message that follows. Nothing refused it; re-run it if still needed.]";

/// The `background` reason's synthetic content (`W_` in the reference).
pub const BACKGROUND_SENTENCE: &str = "The user doesn't want to take this action right now. STOP what you are doing and wait for the user to tell you how to proceed.";

/// An interrupted exchange carries the reference's synthetic sentence: a
/// request queued behind another reports what one whose wait the interrupt cut
/// short reports, and the flag shapes the tool result at the seam.
fn interrupted_request(_name: &str, _method: &str) -> RequestFailure {
    let denial = current_denial();
    RequestFailure {
        message: denial.content.to_owned(),
        timed_out: false,
        dead: false,
        interrupted: true,
        kind: denial.kind,
        rpc_message: None,
    }
}

/// The interrupted denial carrying the exchange's own failure class, so an
/// interrupt that settles a timed-out or dead exchange still evicts the
/// server instead of hiding the fault behind the denial (F644).
fn interrupted_with(name: &str, method: &str, timed_out: bool, dead: bool) -> RequestFailure {
    let mut failure = interrupted_request(name, method);
    failure.timed_out = timed_out;
    failure.dead = dead;
    failure
}

/// The tool result a failure maps to when an interrupt cancelled the wait
/// before the exchange settled.
fn interrupted_outcome(failure: RequestFailure) -> NativeOutcome {
    NativeOutcome::Interrupted { message: failure.message, kind: failure.kind }
}

/// Whether a turn or session interrupt fired since `baseline` was read.
fn interrupt_fired_since(baseline: InterruptBaseline) -> bool {
    let now = interrupt_epoch();
    now.turn != baseline.turn || now.shutdown != baseline.shutdown
}

/// The outcome of a failed start or restart: an interrupt that fired since
/// the call's baseline denies the call once startup fails, rather than
/// surfacing the startup error as the result (F644).
fn failed_startup(
    turn_baseline: InterruptBaseline,
    operation: &str,
    raw_path: &str,
    error: &str,
) -> NativeOutcome {
    if interrupt_fired_since(turn_baseline) {
        return interrupted_outcome(interrupted_request("", operation));
    }
    result(operation, format!("Error performing {operation}: {error}"), raw_path, None)
}

/// vscode-jsonrpc's own sentence when the connection is gone under a pending
/// request (measured 2026-11-19).
fn disposed(name: &str, method: &str) -> RequestFailure {
    RequestFailure {
        message: format!(
            "LSP request '{method}' failed for server '{name}': Pending response rejected since connection got disposed"
        ),
        timed_out: false,
        dead: true,
        interrupted: false,
        kind: "user-rejected",
        rpc_message: None,
    }
}

/// Sending the frame found the writer channel closed: the server's stdin is
/// gone, so the connection is dead and still evicts the instance (F644).
fn stdin_closed(name: &str) -> RequestFailure {
    RequestFailure {
        message: format!("LSP server '{name}' stdin closed"),
        timed_out: false,
        dead: true,
        interrupted: false,
        kind: "user-rejected",
        rpc_message: None,
    }
}

/// A guard timeout names the server, the method and the guard that expired.
/// The server's stderr is never surfaced: the reference drops it entirely
/// (measured 2026-11-19).
fn timeout_error(name: &str, method: &str, timeout: Duration) -> RequestFailure {
    RequestFailure {
        message: format!(
            "LSP request '{method}' timed out for server '{name}' after {}s",
            timeout.as_secs()
        ),
        timed_out: true,
        dead: false,
        interrupted: false,
        kind: "user-rejected",
        rpc_message: None,
    }
}

/// The guard expired while the caller was still queued behind another
/// exchange: the server is healthy, so this is not a timeout that evicts it.
fn queue_timeout_error(name: &str, method: &str, timeout: Duration) -> RequestFailure {
    let mut failure = timeout_error(name, method, timeout);
    failure.timed_out = false;
    failure
}

/// A failed request: the sentence the tool result carries, whether the guard
/// expired, whether the connection is dead or disposed, and whether an
/// interrupt denies it - an exchange already sent once it settles, or a
/// queued wait or stop exchange promptly. A timeout or a dead connection
/// evicts the server even when an interrupt reports the denial; a plain
/// interrupt or a protocol error does not.
struct RequestFailure {
    message: String,
    timed_out: bool,
    /// The connection failed under the exchange (stdin closed, dead flag or
    /// disconnected reply channel), so the server must still be evicted when
    /// an interrupt reports the denial.
    dead: bool,
    interrupted: bool,
    /// The synthetic result's denial kind when an interrupt denies the
    /// call.
    kind: &'static str,
    /// The bare JSON-RPC error message when the server answered with an error
    /// object; the initialize path surfaces it without the request wrapper.
    rpc_message: Option<String>,
}

impl From<String> for RequestFailure {
    fn from(message: String) -> RequestFailure {
        RequestFailure {
            message,
            timed_out: false,
            dead: false,
            interrupted: false,
            kind: "user-rejected",
            rpc_message: None,
        }
    }
}

/// The reference evicts the oldest document past this many open ones.
const MAX_OPEN_DOCUMENTS: usize = 50;
/// The largest frame the client buffers (the reference's 32 MiB `qs`); a
/// declared length past it is a protocol violation, while a length under it
/// waits for its body (measured 2026-12-25, F640: a 20,000,000-byte header
/// during initialize lets the startup guard fire instead of disposing).
const MAX_MESSAGE_BYTES: usize = 33_554_432;
/// The total header-block bound before its terminating blank line (`$s`).
const MAX_HEADER_BYTES: usize = 65_536;
/// The reference's protocol-violation sentences (measured 2.1.280).
const NON_PROTOCOL_HEADER: &str = "LSP server sent non-protocol output in the header block \u{2014} its stdout is desynchronized from the base protocol (logs/banners on stdout instead of stderr?)";
const MISSING_CONTENT_LENGTH: &str = "LSP server sent a header block without a Content-Length \u{2014} its stdout is desynchronized from the base protocol (non-protocol output on stdout?)";
const NON_NUMERIC_CONTENT_LENGTH: &str = "LSP server sent a Content-Length that is not a number \u{2014} its stdout is desynchronized from the base protocol";
const MESSAGE_SIZE_LIMIT: &str =
    "LSP server declared a message larger than the size limit \u{2014} refusing to buffer it";
const HEADER_SIZE_LIMIT: &str = "LSP server exceeded the header size limit without a message header \u{2014} it is likely printing logs or other non-protocol output to stdout instead of stderr";

/// The per-process server registry, keyed by the declaring scope and the
/// configured server name. Each server carries its own lock, so a request on
/// one server never holds the registry lock or blocks another server.
struct Manager {
    servers: HashMap<ServerKey, std::sync::Arc<Mutex<Server>>>,
}

static MANAGER: OnceLock<Mutex<Manager>> = OnceLock::new();

fn manager() -> &'static Mutex<Manager> {
    MANAGER.get_or_init(|| Mutex::new(Manager { servers: HashMap::new() }))
}

/// One server a start, restart, eviction or stop is working on, counted so
/// an overlapping job finishing first cannot untrack one still running.
struct InFlight {
    server: std::sync::Arc<Mutex<Server>>,
    users: usize,
}

/// Servers a start, restart, eviction or stop is working on, so a teardown's
/// final sweep can join them and kill whatever is still alive.
static IN_FLIGHT: OnceLock<Mutex<Vec<InFlight>>> = OnceLock::new();

fn in_flight() -> &'static Mutex<Vec<InFlight>> {
    IN_FLIGHT.get_or_init(|| Mutex::new(Vec::new()))
}

fn track_in_flight(server: &std::sync::Arc<Mutex<Server>>) {
    let mut in_flight = in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(tracked) =
        in_flight.iter_mut().find(|tracked| std::sync::Arc::ptr_eq(&tracked.server, server))
    {
        tracked.users += 1;
    } else {
        in_flight.push(InFlight { server: server.clone(), users: 1 });
    }
}

fn untrack_in_flight(server: &std::sync::Arc<Mutex<Server>>) {
    let mut in_flight = in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(position) =
        in_flight.iter().position(|tracked| std::sync::Arc::ptr_eq(&tracked.server, server))
    {
        if in_flight[position].users <= 1 {
            in_flight.remove(position);
        } else {
            in_flight[position].users -= 1;
        }
    }
}

/// Tracks one start, restart, eviction or stop for the guard's lifetime, so
/// a teardown's final sweep joins it however the job ends.
struct InFlightGuard(std::sync::Arc<Mutex<Server>>);

impl InFlightGuard {
    fn new(server: &std::sync::Arc<Mutex<Server>>) -> Self {
        track_in_flight(server);
        Self(server.clone())
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        untrack_in_flight(&self.0);
    }
}

/// A started server that `acquire` has not registered yet. It stays tracked
/// in flight across the registration loop, and its drop shuts the child down
/// when the loop exits without handing the server to the registry, so a
/// cancelled registration wait cannot leak an unregistered process.
struct PendingStart {
    server: std::sync::Arc<Mutex<Server>>,
    _in_flight: InFlightGuard,
    armed: bool,
    /// Sampled before the start this pending server belongs to, so a
    /// discarded start's stop exchange aborts on the event that cancelled
    /// the caller instead of waiting out the shutdown timeout (F644).
    abort_baseline: InterruptBaseline,
}

impl PendingStart {
    /// Wraps a server whose in-flight guard is already held, so the guard
    /// `Server::start` acquired before its handshake is handed straight to
    /// the pending start with no untracked gap (F644).
    fn from_guard(
        server: std::sync::Arc<Mutex<Server>>,
        in_flight: InFlightGuard,
        abort_baseline: InterruptBaseline,
    ) -> Self {
        Self { server, _in_flight: in_flight, armed: true, abort_baseline }
    }

    /// Shuts the started child down for an exit that returns an error or
    /// another server, then disarms the drop.
    fn discard(&mut self) {
        lock_server(&self.server).shutdown_aborting(self.abort_baseline);
        self.armed = false;
    }

    /// Hands the server to the registry: the drop no longer shuts it down.
    fn into_registered(mut self) -> std::sync::Arc<Mutex<Server>> {
        self.armed = false;
        self.server.clone()
    }
}

impl Drop for PendingStart {
    fn drop(&mut self) {
        if self.armed {
            lock_server(&self.server).shutdown_aborting(self.abort_baseline);
            self.armed = false;
        }
    }
}

/// Stops one server and reaps it, tracked while the stop runs so a teardown
/// that cuts the worker short can still reach it.
fn stop_and_reap(server: &std::sync::Arc<Mutex<Server>>) {
    let _in_flight = InFlightGuard::new(server);
    lock_server(server).shutdown();
}

fn write_frame<W: Write>(writer: &mut W, message: &Value) -> std::io::Result<()> {
    let body = serde_json::to_string(message).map_err(std::io::Error::other)?;
    write!(writer, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    writer.flush()
}

/// Why a frame read stopped.
#[derive(Debug)]
enum FrameError {
    /// The stream ended without a protocol violation (EOF at any point in a
    /// frame): the connection closes, leaving pending requests unresolved as
    /// the reference's reader does (F641).
    Closed,
    /// The stream violated the base protocol (a malformed or disallowed
    /// header, a missing or non-numeric Content-Length, an oversized message
    /// or header block). The connection is disposed immediately with this
    /// sentence.
    Protocol(String),
    /// The frame was read but its body is not JSON or not an object. The
    /// declared length was consumed, so the stream is back in sync and the
    /// reader keeps going, as vscode-jsonrpc does.
    Malformed,
}

fn find_crlfcrlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

fn is_header_token_char(character: char) -> bool {
    character.is_ascii_alphanumeric()
        || matches!(
            character,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
        )
}

/// Parses one header line as the reference's `As` does: a token name, optional
/// horizontal whitespace, a colon, optional horizontal whitespace, and the
/// value. `None` is a line the base protocol does not allow.
fn parse_header_line(line: &str) -> Option<(String, String)> {
    if line.contains(['\r', '\n']) {
        return None;
    }
    let (raw_name, raw_value) = line.split_once(':')?;
    let name = raw_name.trim_end_matches([' ', '\t']);
    if name.is_empty() || !name.chars().all(is_header_token_char) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if lower != "content-length" && lower != "content-type" {
        return None;
    }
    let value = raw_value.trim_start_matches([' ', '\t']);
    Some((lower, value.to_owned()))
}

fn parse_header_block(block: &str) -> Result<usize, String> {
    let mut length: Option<String> = None;
    for line in block.split("\r\n") {
        let Some((name, value)) = parse_header_line(line) else {
            return Err(NON_PROTOCOL_HEADER.to_owned());
        };
        if name == "content-length" {
            length = Some(value.trim().to_owned());
        }
    }
    let Some(length) = length else {
        return Err(MISSING_CONTENT_LENGTH.to_owned());
    };
    if length.is_empty() || !length.chars().all(|character| character.is_ascii_digit()) {
        return Err(NON_NUMERIC_CONTENT_LENGTH.to_owned());
    }
    let Ok(length) = length.parse::<usize>() else {
        return Err(MESSAGE_SIZE_LIMIT.to_owned());
    };
    if length > MAX_MESSAGE_BYTES {
        return Err(MESSAGE_SIZE_LIMIT.to_owned());
    }
    Ok(length)
}

/// Reads one base-protocol frame: a header block terminated by `\r\n\r\n`,
/// at most 64 KiB, carrying only `Content-Length` and `Content-Type`, then
/// the declared body. Bytes past the body stay buffered for the next frame.
fn read_frame<R: BufRead>(reader: &mut R) -> Result<Value, FrameError> {
    let mut block: Vec<u8> = Vec::new();
    loop {
        let (consumed, terminated) = {
            let available = reader.fill_buf().map_err(|_| FrameError::Closed)?;
            if available.is_empty() {
                return Err(FrameError::Closed);
            }
            let old_len = block.len();
            block.extend_from_slice(available);
            let scan_start = old_len.saturating_sub(3);
            if let Some(offset) = find_crlfcrlf(&block[scan_start..]) {
                let position = scan_start + offset;
                let end = position + 4;
                block.truncate(position);
                (end - old_len, true)
            } else {
                (available.len(), false)
            }
        };
        reader.consume(consumed);
        if terminated {
            break;
        }
        if block.len() > MAX_HEADER_BYTES {
            return Err(FrameError::Protocol(HEADER_SIZE_LIMIT.to_owned()));
        }
    }
    let headers = String::from_utf8_lossy(&block);
    let length = parse_header_block(&headers).map_err(FrameError::Protocol)?;
    let mut body = vec![0u8; length];
    if reader.read_exact(&mut body).is_err() {
        return Err(FrameError::Closed);
    }
    let message: Value = serde_json::from_slice(&body).map_err(|_| FrameError::Malformed)?;
    if !message.is_object() {
        return Err(FrameError::Malformed);
    }
    Ok(message)
}

/// `workspace/configuration`'s per-item answer: the settings under a dotted
/// section, `null` when the path does not exist. The reference's `qWr`
/// returns `null` when settings are absent, returns the whole settings for an
/// undefined or empty section, and throws for a `null` or non-string section;
/// the thrown message is what vscode-jsonrpc reports as `-32603` (measured
/// 2026-12-25, F634).
fn configuration_section(
    settings: Option<&Value>,
    section: Option<&Value>,
) -> Result<Value, String> {
    let Some(settings) = settings.filter(|settings| !settings.is_null()) else {
        return Ok(Value::Null);
    };
    let Some(section) = section else {
        return Ok(settings.clone());
    };
    let Value::String(section) = section else {
        return Err(match section {
            Value::Null => "null is not an object (evaluating 'n.split')".to_owned(),
            _ => "n.split is not a function. (In 'n.split(\".\")', 'n.split' is undefined)"
                .to_owned(),
        });
    };
    if section.is_empty() {
        return Ok(settings.clone());
    }
    let mut current = settings;
    for part in section.split('.') {
        if current.is_null() {
            return Ok(Value::Null);
        }
        let Some(object) = current.as_object() else {
            return Ok(Value::Null);
        };
        match object.get(part) {
            Some(next) => current = next,
            None => return Ok(Value::Null),
        }
    }
    Ok(if current.is_null() { Value::Null } else { current.clone() })
}

/// The `workspace/configuration` reply frame. A malformed request errors with
/// `-32603` and the reference's `Request workspace/configuration failed with
/// message: <JS message>` (measured 2026-12-25, F634; present-and-null
/// `params`/`items` and a null item keep the distinct JSC messages).
fn configuration_reply(id: &Value, settings: Option<&Value>, params: Option<&Value>) -> Value {
    let outcome = (|| -> Result<Value, String> {
        let items: &[Value] = match params {
            Some(Value::Null) => {
                return Err("null is not an object (evaluating 'pt.items.map')".to_owned());
            }
            Some(Value::Object(map)) => match map.get("items") {
                None => {
                    return Err("undefined is not an object (evaluating 'pt.items.map')".to_owned());
                }
                Some(Value::Null) => {
                    return Err("null is not an object (evaluating 'pt.items.map')".to_owned());
                }
                Some(Value::Array(items)) => items.as_slice(),
                Some(_) => {
                    return Err(
                        "pt.items.map is not a function. (In 'pt.items.map((_t)=>_t.section??\"<root>\")', 'pt.items.map' is undefined)"
                            .to_owned(),
                    );
                }
            },
            None | Some(_) => {
                return Err("undefined is not an object (evaluating 'pt.items.map')".to_owned());
            }
        };
        let mut values = Vec::with_capacity(items.len());
        // The reference's diagnostic map reads `_t.section` over every item
        // before any `qWr` lookup runs, so a null entry wins over a malformed
        // section earlier in the array.
        if items.iter().any(Value::is_null) {
            return Err("null is not an object (evaluating '_t.section')".to_owned());
        }
        for item in items {
            let section = item.get("section");
            values.push(configuration_section(settings, section)?);
        }
        Ok(Value::Array(values))
    })();
    match outcome {
        Ok(values) => json!({"jsonrpc": "2.0", "id": id, "result": values}),
        Err(message) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32603,
                "message": format!("Request workspace/configuration failed with message: {message}"),
            },
        }),
    }
}

/// The server-frame queue's bound: a bounded channel backpressures a server
/// that streams responses nobody consumes (an idle session, or replies with
/// ids no requester waits for) instead of growing the process without limit.
/// The MCP client states the same rule at `MAX_MCP_EVENTS`.
const MAX_LSP_EVENTS: usize = 1024;

/// Send attempts and completions, so a test can prove the bound blocked the
/// reader rather than merely observing a drained queue (draining frees slots
/// and lets the reader finish, so a final count cannot see the bound).
#[cfg(test)]
static LSP_SENDS_ATTEMPTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static LSP_SENDS_COMPLETED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Starts the server's I/O threads. The writer thread owns stdin and is the
/// only writer, so request frames and reader-thread replies cannot interleave
/// mid-frame; the reader thread parses stdout, answers server-initiated
/// requests (the reference registers `workspace/configuration` and refuses
/// everything else with MethodNotFound), forwards responses to the requester
/// and drops notifications (diagnostics).
fn spawn_io(
    stdout: std::process::ChildStdout,
    stdin: ChildStdin,
    settings: Option<Value>,
    dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
    crash: std::sync::Arc<CrashSignal>,
    child: std::sync::Arc<Mutex<Child>>,
    pid: u32,
) -> (std::sync::mpsc::Sender<Value>, Receiver<Value>) {
    let (writer, writer_rx) = std::sync::mpsc::channel::<Value>();
    let mut stdin = stdin;
    let writer_dead = dead.clone();
    let writer_crash = crash.clone();
    std::thread::spawn(move || {
        for message in writer_rx {
            if write_frame(&mut stdin, &message).is_err() {
                // The connection is gone even if the server keeps stdout
                // open: mark it so the next request evicts the instance.
                writer_dead.store(true, std::sync::atomic::Ordering::SeqCst);
                writer_crash.notify();
                return;
            }
        }
    });
    let (sender, receiver) = std::sync::mpsc::sync_channel(MAX_LSP_EVENTS);
    let replies = writer.clone();
    let reader_dead = dead;
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_frame(&mut reader) {
                Ok(message) => {
                    if let Some(method) = message.get("method").and_then(Value::as_str) {
                        if let Some(id) = message.get("id").cloned() {
                            let reply = if method == "workspace/configuration" {
                                configuration_reply(&id, settings.as_ref(), message.get("params"))
                            } else {
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": {"code": -32601, "message": format!("Unhandled method {method}")},
                                })
                            };
                            if replies.send(reply).is_err() {
                                reader_dead.store(true, std::sync::atomic::Ordering::SeqCst);
                                crash.notify();
                                return;
                            }
                        }
                        // A notification (publishDiagnostics and friends) has
                        // no requester; nothing in the tool path consumes it.
                    } else {
                        #[cfg(test)]
                        LSP_SENDS_ATTEMPTED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let sent = sender.send(message).is_ok();
                        #[cfg(test)]
                        if sent {
                            LSP_SENDS_COMPLETED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        if !sent {
                            reader_dead.store(true, std::sync::atomic::Ordering::SeqCst);
                            crash.notify();
                            return;
                        }
                    }
                }
                // A malformed body is skipped; the stream is back in sync.
                Err(FrameError::Malformed) => {}
                Err(FrameError::Protocol(message)) => {
                    // The reference disposes the connection on a protocol
                    // violation at once: it kills the process, records the
                    // error state and crash count, and rejects pending
                    // requests with the disposed sentence while initialize
                    // surfaces the violation itself.
                    *crash.message.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(message);
                    crash.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
                    crash.stop_monitor.store(true, std::sync::atomic::Ordering::SeqCst);
                    crash.crashed.store(true, std::sync::atomic::Ordering::SeqCst);
                    crash.classified.store(true, std::sync::atomic::Ordering::SeqCst);
                    reader_dead.store(true, std::sync::atomic::Ordering::SeqCst);
                    crash.notify();
                    terminate_child(&child, pid);
                    return;
                }
                Err(FrameError::Closed) => {
                    // The reference's reader close leaves pending requests
                    // unresolved (an exit code 0 stop included); only a crash
                    // watcher, a protocol violation or a deliberate stop
                    // disposes the connection (measured 2026-12-25, F641).
                    // Park on the lifecycle signal rather than polling.
                    crash.stream_closed.store(true, std::sync::atomic::Ordering::SeqCst);
                    crash.notify();
                    crash.wait_for_close(&reader_dead);
                    return;
                }
            }
        }
    });
    (writer, receiver)
}

/// The shutdown request's timeout: the configured value (500 ms when absent),
/// held to the session's bounded teardown. A configured shutdown timeout cannot
/// keep the session open.
fn shutdown_timeout(configured: Option<Duration>) -> Duration {
    configured.unwrap_or(Duration::from_millis(500)).min(Duration::from_secs(5))
}

fn lock_child(child: &std::sync::Arc<Mutex<Child>>) -> std::sync::MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Kills a server's process group and reaps its leader, but only while the
/// leader is still unreaped: a watcher that already reaped it leaves `pid`
/// free to name a stranger's group. Callers hold the child lock across the
/// check and the signal so the watcher cannot reap in between.
fn terminate_child(child: &std::sync::Arc<Mutex<Child>>, pid: u32) {
    if pid == 0 {
        return;
    }
    let mut child = lock_child(child);
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    if let Ok(raw) = i32::try_from(pid)
        && let Some(pgid) = rustix::process::Pid::from_raw(raw)
    {
        let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn signal_name(signal: i32) -> String {
    let names = [
        (libc::SIGHUP, "SIGHUP"),
        (libc::SIGINT, "SIGINT"),
        (libc::SIGQUIT, "SIGQUIT"),
        (libc::SIGILL, "SIGILL"),
        (libc::SIGTRAP, "SIGTRAP"),
        (libc::SIGABRT, "SIGABRT"),
        (libc::SIGBUS, "SIGBUS"),
        (libc::SIGFPE, "SIGFPE"),
        (libc::SIGKILL, "SIGKILL"),
        (libc::SIGUSR1, "SIGUSR1"),
        (libc::SIGSEGV, "SIGSEGV"),
        (libc::SIGUSR2, "SIGUSR2"),
        (libc::SIGPIPE, "SIGPIPE"),
        (libc::SIGALRM, "SIGALRM"),
        (libc::SIGTERM, "SIGTERM"),
        (libc::SIGCHLD, "SIGCHLD"),
        (libc::SIGCONT, "SIGCONT"),
        (libc::SIGSTOP, "SIGSTOP"),
        (libc::SIGTSTP, "SIGTSTP"),
        (libc::SIGTTIN, "SIGTTIN"),
        (libc::SIGTTOU, "SIGTTOU"),
        (libc::SIGURG, "SIGURG"),
        (libc::SIGXCPU, "SIGXCPU"),
        (libc::SIGXFSZ, "SIGXFSZ"),
        (libc::SIGVTALRM, "SIGVTALRM"),
        (libc::SIGPROF, "SIGPROF"),
        (libc::SIGWINCH, "SIGWINCH"),
        (libc::SIGIO, "SIGIO"),
        (libc::SIGSYS, "SIGSYS"),
    ];
    for (number, name) in names {
        if signal == number {
            return name.to_owned();
        }
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
    ))]
    {
        if signal == libc::SIGEMT {
            return "SIGEMT".to_owned();
        }
        if signal == libc::SIGINFO {
            return "SIGINFO".to_owned();
        }
    }
    #[cfg(target_os = "linux")]
    {
        if signal == libc::SIGSTKFLT {
            return "SIGSTKFLT".to_owned();
        }
        if signal == libc::SIGPWR {
            return "SIGPWR".to_owned();
        }
    }
    signal.to_string()
}

/// Watches the server process's exit status. A non-zero exit or signal is a
/// crash (`LSP server <name> crashed with exit code <code>`) that disposes
/// pending requests; exit code zero leaves pending requests unresolved.
fn spawn_exit_watch(
    name: String,
    child: std::sync::Arc<Mutex<Child>>,
    dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
    crash: std::sync::Arc<CrashSignal>,
) {
    std::thread::spawn(move || {
        loop {
            if crash.stop_monitor.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let status = lock_child(&child).try_wait();
            match status {
                Ok(Some(status)) => {
                    if crash.stopping.load(std::sync::atomic::Ordering::SeqCst)
                        || crash.stop_monitor.load(std::sync::atomic::Ordering::SeqCst)
                    {
                        return;
                    }
                    if status.success() {
                        crash.exited_zero.store(true, std::sync::atomic::Ordering::SeqCst);
                    } else {
                        let detail = if let Some(code) = status.code() {
                            format!("exit code {code}")
                        } else if let Some(signal) = status.signal() {
                            format!("killed by signal {}", signal_name(signal))
                        } else {
                            "unknown status".to_owned()
                        };
                        let message = format!("LSP server {name} crashed with {detail}");
                        *crash.message.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(message);
                        crash.crashed.store(true, std::sync::atomic::Ordering::SeqCst);
                        dead.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    crash.classified.store(true, std::sync::atomic::Ordering::SeqCst);
                    crash.notify();
                    return;
                }
                Ok(None) => {}
                Err(_) => return,
            }
            crash.wait_tick(Duration::from_millis(25));
        }
    });
}

/// One spawned server process with its I/O threads and exit watcher, before
/// the initialize handshake runs.
struct SpawnedProcess {
    child: std::sync::Arc<Mutex<Child>>,
    pid: u32,
    writer: std::sync::mpsc::Sender<Value>,
    requests: std::sync::Arc<Mutex<Requests>>,
    dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
    crash: std::sync::Arc<CrashSignal>,
}

fn spawn_process(config: &ServerConfig, host: &dyn LspHost) -> Result<SpawnedProcess, String> {
    let cwd = host.cwd();
    let working = match config.workspace_folder.clone() {
        Some(folder) if folder.is_absolute() => folder,
        // A relative `workspaceFolder` resolves against the session's
        // working directory, matching the reference whose session cwd is
        // the process cwd.
        Some(folder) => cwd.join(folder),
        None => cwd.to_path_buf(),
    };
    // This spawn inherits the process environment and only overrides what
    // the published map and `config.env` carry; a `PATH` in either makes
    // std see the environment changed, so a bare command resolves against
    // the child's `PATH` first to keep it on the `posix_spawn` path.
    let published = host.child_env();
    let published_path = published
        .iter()
        .rev()
        .find(|(name, _)| name.as_str() == "PATH")
        .map(|(_, value)| value.clone());
    let configured_path = config
        .env
        .iter()
        .rev()
        .find(|(name, _)| name.as_str() == "PATH")
        .map(|(_, value)| std::ffi::OsString::from(value.as_str()));
    let program = match configured_path.or(published_path) {
        Some(path) => host
            .resolve_program(&config.command, Some(path.as_os_str()), Some(&working))
            .map_err(|error| spawn_failure(config, &error))?,
        None => std::path::PathBuf::from(&config.command),
    };
    let mut command = Command::new(&program);
    command.arg0(&config.command);
    command.args(&config.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Its own process group, so a stop kills the server's children too,
    // as the hooks runner's does.
    command.process_group(0);
    // The reference builds the language server's environment as
    // `env: {...Zs(), ...config.env}, extendEnv: false` (its LSP client's
    // start; measured 2026-12-09): the session's own map, never the `dNe`
    // scrub, so no name is removed. `CLAUDECODE` and
    // `CLAUDE_CODE_SESSION_ID` exist only on a `vxe` tool child and are
    // absent from the reference's server child; every other published
    // value models a reference process-env write and reaches it. The
    // configured env below still wins.
    for (name, value) in published {
        if name == "CLAUDECODE" || name == "CLAUDE_CODE_SESSION_ID" {
            continue;
        }
        command.env(name, value);
    }
    for (name, value) in &config.env {
        command.env(name, value);
    }
    command.current_dir(&working);
    let mut child = command.spawn().map_err(|error| spawn_failure(config, &error))?;
    // The server's stderr is discarded: the reference surfaces none of it
    // on either stream (measured 2026-11-19), and the drain still runs so
    // a chatty server cannot fill the pipe and block.
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
    }
    // A spawn whose pipes cannot be taken must not leave the child
    // running: stop and reap it before answering.
    let missing_stdio = || "LSP server process stdio not available".to_owned();
    let Some(stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(missing_stdio());
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(missing_stdio());
    };
    let pid = child.id();
    let dead = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let crash = std::sync::Arc::new(CrashSignal::default());
    let child = std::sync::Arc::new(Mutex::new(child));
    let (writer, messages) = spawn_io(
        stdout,
        stdin,
        config.settings.clone(),
        dead.clone(),
        crash.clone(),
        child.clone(),
        pid,
    );
    spawn_exit_watch(config.name.clone(), child.clone(), dead.clone(), crash.clone());
    Ok(SpawnedProcess {
        child,
        pid,
        writer,
        requests: std::sync::Arc::new(Mutex::new(Requests { messages, next_id: 0 })),
        dead,
        crash,
    })
}

impl Server {
    /// Whether this live server was started from exactly `config`; a
    /// same-name server whose launch fields changed is stale and replaced
    /// rather than reused.
    fn matches_config(&self, config: &ServerConfig) -> bool {
        self.config == *config
    }

    /// Folds the watcher's crash classification into the reference's crash
    /// state (`s=error`, `y++`, `g=crash message`) once per process, and
    /// consumes the clean-close lifecycle flags: a stdout EOF or an exit code
    /// zero clears `isInitialized` while the manager state stays `running`.
    fn sync_crash(&mut self) -> bool {
        if self.crash.crashed.load(std::sync::atomic::Ordering::SeqCst) {
            self.initialized = false;
            if !self.crash_recorded {
                self.crash_recorded = true;
                self.crashes += 1;
                self.state = ServerState::Error;
                self.last_error = self.crash_message();
                return true;
            }
            return false;
        }
        if self.state == ServerState::Running
            && (self.crash.exited_zero.load(std::sync::atomic::Ordering::SeqCst)
                || self.crash.stream_closed.load(std::sync::atomic::Ordering::SeqCst))
        {
            self.initialized = false;
        }
        false
    }

    fn crash_message(&self) -> Option<String> {
        self.crash.message.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Waits briefly for the exit watcher to classify a dead connection, so a
    /// crash that raced a disposed request still reports the crash state.
    fn wait_classified(&self, max: Duration) {
        self.crash.wait_until_classified(&self.dead, max);
    }

    /// The reference manager's `sendRequest` guard: the server must be
    /// running and initialized, otherwise it throws the state sentence
    /// (the last error is appended when one was recorded).
    fn healthy(&self) -> bool {
        self.state == ServerState::Running && self.initialized
    }

    fn cannot_send_sentence(&self) -> String {
        let state = match self.state {
            ServerState::Starting => "starting",
            ServerState::Running => "running",
            ServerState::Error => "error",
        };
        let mut message =
            format!("Cannot send request to LSP server '{}': server is {state}", self.config.name);
        if let Some(error) = &self.last_error {
            let _ = write!(message, ", last error: {error}");
        }
        message
    }

    fn start(
        config: &ServerConfig,
        host: &dyn LspHost,
        baseline: InterruptBaseline,
    ) -> Result<PendingStart, String> {
        let spawned = spawn_process(config, host)?;
        let server = std::sync::Arc::new(Mutex::new(Server {
            child: spawned.child,
            pid: spawned.pid,
            writer: spawned.writer,
            requests: spawned.requests,
            dead: spawned.dead,
            crash: spawned.crash,
            documents: HashMap::new(),
            order: std::collections::VecDeque::new(),
            config: config.clone(),
            state: ServerState::Starting,
            initialized: false,
            crashes: 0,
            max_reported: false,
            last_error: None,
            crash_recorded: false,
        }));
        // A starting server is not in the registry yet; track it so a
        // teardown joins its handshake and reaps the child, and carry the
        // same guard into the returned pending start so the handoff leaves
        // no untracked gap a shutdown snapshot could miss (F644).
        let in_flight = InFlightGuard::new(&server);
        let outcome = {
            let mut locked = lock_server(&server);
            // Every Err path from the handshake shuts the child down: a child
            // left running here would leak on every retry.
            if let Err(error) = locked.initialize(host, baseline) {
                locked.shutdown();
                locked.state = ServerState::Error;
                locked.initialized = false;
                if locked.last_error.is_none() {
                    locked.last_error = Some(error.clone());
                }
                Err(error)
            } else {
                Ok(())
            }
        };
        outcome.map(|()| PendingStart::from_guard(server, in_flight, baseline))
    }

    /// The reference's `start()`: returns immediately for a running server;
    /// otherwise applies `restartOnCrash` / `maxRestarts` to an errored
    /// server and starts a replacement process (measured 2026-12-25, F631).
    fn ensure_started(
        &mut self,
        host: &dyn LspHost,
        baseline: InterruptBaseline,
    ) -> Result<(), String> {
        self.sync_crash();
        match self.state {
            ServerState::Running | ServerState::Starting => return Ok(()),
            ServerState::Error => {}
        }
        if self.config.restart_on_crash == Some(false) && self.crashes > 0 {
            return Err(self.last_error.clone().unwrap_or_else(|| {
                format!("LSP server '{}' crashed (restartOnCrash is false)", self.config.name)
            }));
        }
        let max = self.config.max_restarts.unwrap_or(3);
        if self.crashes > max {
            if !self.max_reported {
                self.max_reported = true;
                let prefix = format!(
                    "LSP server '{}' exceeded max crash recovery attempts ({max})",
                    self.config.name
                );
                self.last_error = Some(match &self.last_error {
                    Some(previous) => format!("{prefix}; last crash: {previous}"),
                    None => prefix,
                });
            }
            return Err(self.last_error.clone().unwrap_or_default());
        }
        self.restart(host, baseline)?;
        if interrupt_epoch().shutdown != baseline.shutdown {
            self.shutdown();
            self.state = ServerState::Error;
            self.initialized = false;
            return Err(interrupted_request(&self.config.name, "initialize").message);
        }
        Ok(())
    }

    fn restart(&mut self, host: &dyn LspHost, baseline: InterruptBaseline) -> Result<(), String> {
        self.dispose_process();
        // The baseline came from before this start; a session shutdown that
        // landed since must not spawn a replacement the teardown cannot see.
        if interrupt_epoch().shutdown != baseline.shutdown {
            return Err(interrupted_request(&self.config.name, "initialize").message);
        }
        let spawned = match spawn_process(&self.config, host) {
            Ok(spawned) => spawned,
            Err(error) => {
                self.state = ServerState::Error;
                self.last_error = Some(error.clone());
                return Err(error);
            }
        };
        self.child = spawned.child;
        self.pid = spawned.pid;
        self.writer = spawned.writer;
        self.requests = spawned.requests;
        self.dead = spawned.dead;
        self.crash = spawned.crash;
        self.documents.clear();
        self.order.clear();
        self.state = ServerState::Starting;
        self.initialized = false;
        self.crash_recorded = false;
        self.initialize(host, baseline)
    }

    /// Releases the current process's resources before a replacement start.
    fn dispose_process(&mut self) {
        self.crash.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        self.crash.stop_monitor.store(true, std::sync::atomic::Ordering::SeqCst);
        self.crash.notify();
        if self.pid != 0 {
            terminate_child(&self.child, self.pid);
            self.pid = 0;
        }
        self.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn initialize(
        &mut self,
        host: &dyn LspHost,
        baseline: InterruptBaseline,
    ) -> Result<(), String> {
        let (root_path, root_uri, folder_name) =
            workspace_initialize_fields(host.cwd(), self.config.workspace_folder.as_deref());
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": {"name": "Forge"},
            "initializationOptions": self.config.initialization_options,
            "workspaceFolders": [{"uri": root_uri.clone(), "name": folder_name}],
            "rootPath": root_path,
            "rootUri": root_uri,
            "capabilities": {
                "workspace": {
                    "configuration": self.config.settings.is_some(),
                    "workspaceFolders": false
                },
                "textDocument": {
                    "synchronization": {"dynamicRegistration": false, "willSave": false, "willSaveWaitUntil": false, "didSave": true},
                    "publishDiagnostics": {"relatedInformation": true, "tagSupport": {"valueSet": [1, 2]}, "versionSupport": false, "codeDescriptionSupport": true, "dataSupport": false},
                    "hover": {"dynamicRegistration": false, "contentFormat": ["markdown", "plaintext"]},
                    "definition": {"dynamicRegistration": false, "linkSupport": true},
                    "references": {"dynamicRegistration": false},
                    "documentSymbol": {"dynamicRegistration": false, "hierarchicalDocumentSymbolSupport": true},
                    "callHierarchy": {"dynamicRegistration": false}
                },
                "general": {"positionEncodings": ["utf-16"]}
            }
        });
        let timeout = startup_guard(self.config.startup_timeout);
        // An interrupt while `initialize` is pending must not abandon or stop
        // a starting server: let the handshake complete, and the operation
        // request that follows reports the interruption once it settles
        // (measured 2026-12-26, F644). The shutdown epoch came from before the
        // spawn, so a session shutdown landing during startup aborts the
        // handshake promptly instead of being missed.
        let policy = InterruptPolicy::ignore_turn(baseline);
        if let Err(failure) = self.request_with_timeout("initialize", &params, timeout, policy) {
            self.wait_classified(Duration::from_millis(200));
            self.sync_crash();
            let message = if self.crash_recorded {
                self.crash_message().unwrap_or_else(|| failure.message.clone())
            } else {
                let message = if failure.timed_out {
                    format!(
                        "LSP server '{}' timed out after {}ms during initialization",
                        self.config.name,
                        timeout.as_millis()
                    )
                } else {
                    failure.rpc_message.clone().unwrap_or_else(|| failure.message.clone())
                };
                self.state = ServerState::Error;
                self.last_error = Some(message.clone());
                message
            };
            self.shutdown();
            return Err(message);
        }
        self.sync_crash();
        if self.crash_recorded {
            let message = self
                .crash_message()
                .unwrap_or_else(|| "LSP server crashed during startup".to_owned());
            self.shutdown();
            return Err(message);
        }
        self.notify_initialized()
    }

    /// The rest of the handshake after the initialize reply: the `initialized`
    /// notification must reach the server, and a failure leaves the server
    /// errored with the child stopped rather than starting.
    fn notify_initialized(&mut self) -> Result<(), String> {
        if let Err(error) = self.notify("initialized", &json!({})) {
            self.state = ServerState::Error;
            self.initialized = false;
            self.last_error = Some(error.clone());
            self.shutdown();
            return Err(error);
        }
        if let Some(settings) = &self.config.settings {
            // Measured 2026-11-20 in the extracted reference: the
            // didChangeConfiguration notify is fire-and-forget; its rejection
            // is ignored and startup continues. The next request reports the
            // dead transport itself. Reverted from the round-11 `?`, which
            // turned a dead notify into a startup abort.
            let _ = self.notify("workspace/didChangeConfiguration", &json!({"settings": settings}));
        }
        self.state = ServerState::Running;
        self.initialized = true;
        self.crashes = 0;
        self.max_reported = false;
        self.crash_recorded = false;
        Ok(())
    }

    fn request_with_timeout(
        &self,
        method: &str,
        params: &Value,
        timeout: Duration,
        policy: InterruptPolicy,
    ) -> Result<Value, RequestFailure> {
        let mut requests =
            lock_requests(&self.requests, &self.config.name, method, timeout, policy)?;
        requests.request(
            &self.config.name,
            &self.dead,
            &self.writer,
            method,
            Some(params),
            timeout,
            policy,
        )
    }

    fn notify(&mut self, method: &str, params: &Value) -> Result<(), String> {
        self.send_notification(method, Some(params))
    }

    /// Sends one notification; `params` is omitted when `None`, so the
    /// stop sequence's `exit` carries no member (measured 2026-12-26, F645).
    fn send_notification(&mut self, method: &str, params: Option<&Value>) -> Result<(), String> {
        let mut frame = json!({"jsonrpc": "2.0", "method": method});
        if let Some(params) = params {
            frame["params"] = params.clone();
        }
        self.writer
            .send(frame)
            .map_err(|_| format!("LSP server '{}' stdin closed", self.config.name))
    }

    fn is_file_open(&self, path: &Path) -> bool {
        self.documents.contains_key(&file_uri(path))
    }

    /// Opens the document for `path` when this server does not hold it yet.
    /// `pending` carries text already read before the server started; when it
    /// is absent (the server was restarted and dropped its open documents)
    /// the file is read here, so a post-restart `didOpen` carries the file's
    /// text rather than an empty string.
    fn ensure_document_open(
        &mut self,
        path: &Path,
        pending: Option<&str>,
    ) -> Result<(), OpenDocumentError> {
        if self.is_file_open(path) {
            return Ok(());
        }
        let owned;
        let text = if let Some(text) = pending {
            text
        } else {
            let bytes = std::fs::read(path).map_err(OpenDocumentError::Read)?;
            owned = String::from_utf8_lossy(&bytes).into_owned();
            &owned
        };
        self.open_file(path, text).map_err(OpenDocumentError::Notify)
    }

    /// Moves a document to the recent end of the eviction order.
    fn touch(&mut self, uri: &str) {
        self.order.retain(|existing| existing != uri);
        self.order.push_back(uri.to_owned());
    }

    fn open_file(&mut self, path: &Path, text: &str) -> Result<(), String> {
        let uri = file_uri(path);
        match self.documents.get_mut(&uri) {
            Some(document) if document.text == text => {
                self.touch(&uri);
                Ok(())
            }
            // A document whose disk text changed is refreshed with a
            // `didChange`, not left at its pre-edit text for the session.
            Some(document) => {
                text.clone_into(&mut document.text);
                let version = next_version(&self.config.name, &uri);
                self.notify(
                    "textDocument/didChange",
                    &json!({
                        "textDocument": {"uri": uri, "version": version},
                        "contentChanges": [{"text": text}],
                    }),
                )?;
                self.touch(&uri);
                Ok(())
            }
            None => {
                let language = language_for(&self.config, path);
                let version = next_version(&self.config.name, &uri);
                self.notify(
                    "textDocument/didOpen",
                    &json!({"textDocument": {"uri": uri, "languageId": language, "version": version, "text": text}}),
                )?;
                self.documents.insert(uri.clone(), Document { text: text.to_owned() });
                self.touch(&uri);
                // Past the cap, the oldest document is closed so the map
                // cannot grow with the session.
                while self.documents.len() > MAX_OPEN_DOCUMENTS {
                    let Some(oldest) = self.order.pop_front() else {
                        break;
                    };
                    if self.documents.remove(&oldest).is_some() {
                        let _ = self.notify(
                            "textDocument/didClose",
                            &json!({"textDocument": {"uri": oldest}}),
                        );
                    }
                }
                Ok(())
            }
        }
    }

    /// The reference's file-manager change path for a file write: an open
    /// document refreshes LRU order and always sends `didChange` (version + 1,
    /// full text, even when the text is unchanged) then `didSave`; an unopened
    /// document is opened with `didOpen` at version 1 and gets no `didSave`
    /// (measured 2026-12-25, F632/F633).
    fn change_file(&mut self, path: &Path, text: &str) -> Result<(), String> {
        let uri = file_uri(path);
        if !self.documents.contains_key(&uri) {
            return self.open_file(path, text);
        }
        self.touch(&uri);
        if let Some(document) = self.documents.get_mut(&uri) {
            text.clone_into(&mut document.text);
        }
        let version = next_version(&self.config.name, &uri);
        self.notify(
            "textDocument/didChange",
            &json!({
                "textDocument": {"uri": uri, "version": version},
                "contentChanges": [{"text": text}],
            }),
        )?;
        self.notify("textDocument/didSave", &json!({"textDocument": {"uri": uri}}))?;
        Ok(())
    }

    fn shutdown(&mut self) {
        let baseline = interrupt_epoch();
        self.shutdown_aborting(baseline);
    }

    /// The stop sequence, with `baseline` sampled before the event that
    /// cancelled its caller, so a graceful exchange still waiting on a wedged
    /// server aborts promptly instead of parking for the shutdown timeout.
    fn shutdown_aborting(&mut self, baseline: InterruptBaseline) {
        // A second stop after a completed one must not signal: the group's
        // leader was reaped, so its pid may already name a stranger. The
        // teardown drain can reach this after a worker's own stop was cut
        // short at its bound (the lock joins the worker's call first).
        if self.pid == 0 {
            return;
        }
        self.crash.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        self.crash.notify();
        let timeout = shutdown_timeout(self.config.shutdown_timeout);
        // A request in flight owns the reply queue. The graceful exchange is
        // skipped rather than queued behind it: a stop must never wait on a
        // request's guard, and the group is signalled and reaped either way.
        let waited = Instant::now() + DEAD_CHECK_INTERVAL;
        let mut requests = loop {
            if let Ok(requests) = self.requests.try_lock() {
                break Some(requests);
            }
            // A held or poisoned queue is left to the kill below; a stop
            // does not run the graceful exchange through a tainted one.
            if Instant::now() >= waited {
                break None;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        if let Some(requests) = requests.as_mut() {
            let _ = requests.request(
                &self.config.name,
                &self.dead,
                &self.writer,
                "shutdown",
                None,
                timeout,
                InterruptPolicy::abort(baseline),
            );
        }
        drop(requests);
        let _ = self.send_notification("exit", None);
        // The group is signalled only while the leader is still unreaped: the
        // watcher may already have reaped a crashed server, leaving `pid` to
        // name a stranger's group. The lock covers the try_wait and the
        // signal together, so the watcher cannot reap in between; the reap
        // follows and the pid drops to zero so no later call signals it. The
        // server's group is the spawn's own, so the sweep also takes a
        // backgrounded child; a group that is already gone makes the call a
        // no-op.
        terminate_child(&self.child, self.pid);
        self.pid = 0;
        self.crash.stop_monitor.store(true, std::sync::atomic::Ordering::SeqCst);
        self.crash.notify();
        self.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The LSP request for an operation: method and params, with the 1-based
/// input position converted to 0-based. An unknown operation has no request.
fn request_for(operation: &str, uri: &str, input: &Value) -> Option<(&'static str, Value)> {
    let position = json!({
        "line": input["line"].as_i64().unwrap_or(1).saturating_sub(1),
        "character": input["character"].as_i64().unwrap_or(1).saturating_sub(1),
    });
    let document = json!({"uri": uri});
    let request = match operation {
        "goToDefinition" => {
            ("textDocument/definition", json!({"textDocument": document, "position": position}))
        }
        "findReferences" => (
            "textDocument/references",
            json!({"textDocument": document, "position": position, "context": {"includeDeclaration": true}}),
        ),
        "hover" => ("textDocument/hover", json!({"textDocument": document, "position": position})),
        "documentSymbol" => ("textDocument/documentSymbol", json!({"textDocument": document})),
        "workspaceSymbol" => {
            ("workspace/symbol", json!({"query": input["query"].as_str().unwrap_or_default()}))
        }
        "goToImplementation" => {
            ("textDocument/implementation", json!({"textDocument": document, "position": position}))
        }
        "prepareCallHierarchy" | "incomingCalls" | "outgoingCalls" => (
            "textDocument/prepareCallHierarchy",
            json!({"textDocument": document, "position": position}),
        ),
        _ => return None,
    };
    Some(request)
}

/// The tool's success shape: a plain result object. A failed operation is
/// still a successful tool result in the reference.
fn result(
    operation: &str,
    text: String,
    file: &str,
    counts: Option<(usize, usize)>,
) -> NativeOutcome {
    let mut data = Map::new();
    data.insert("operation".to_owned(), json!(operation));
    data.insert("result".to_owned(), json!(text));
    data.insert("filePath".to_owned(), json!(file));
    if let Some((count, files)) = counts {
        data.insert("resultCount".to_owned(), json!(count));
        data.insert("fileCount".to_owned(), json!(files));
    }
    NativeOutcome::Answered(NativeResult::ok(text, Value::Object(data)))
}

/// A successful result whose `result` value is JavaScript `undefined`: the
/// reference's `JSON.stringify` omits the key and the tool_result content is
/// the no-output placeholder (measured 2026-12-25, F638).
fn result_absent(operation: &str, file: &str, counts: Option<(usize, usize)>) -> NativeOutcome {
    let mut data = Map::new();
    data.insert("operation".to_owned(), json!(operation));
    data.insert("filePath".to_owned(), json!(file));
    if let Some((count, files)) = counts {
        data.insert("resultCount".to_owned(), json!(count));
        data.insert("fileCount".to_owned(), json!(files));
    }
    NativeOutcome::Answered(NativeResult::ok("(LSP completed with no output)", Value::Object(data)))
}

/// A call that passed `validateInput`: the file's resolved paths, with the
/// spellings the connector's read gate checks.
pub struct Validated {
    /// The resolved (lexically normalised) `filePath`.
    pub lexical: PathBuf,
    /// The canonical path when it resolves, else `lexical`.
    pub check_path: PathBuf,
    /// The displayed path the read gate's refusal sentences name: the lexical
    /// resolved path, while the rule and symlink checks use `check_path`.
    pub shown_path: String,
    /// The file's size in bytes, from the validation stat.
    pub len: u64,
}

/// Wraps a validation message the way the reference's error block does.
fn wrap_tool_error(message: &str) -> String {
    format!("<tool_use_error>{message}</tool_use_error>")
}

/// The LSP tool's input schema: the nine-operation union, the file path, the
/// 1-based positive safe integers and the optional query; unknown keys are
/// refused. The messages and issue shapes are measured 2026-11-19 against
/// the reference (a bad operation reports the bare union issue array; a
/// fractional number reports `int`/`safeint`; a non-positive one is
/// `too_small`; one past the safe-integer bound is `too_big` on the `int`
/// origin; a non-object input is spread into an object first, so its
/// characters or elements become unrecognized keys).
pub fn validate_input(input: &Value) -> Option<NativeInvalid> {
    const OPERATIONS: [&str; 9] = [
        "goToDefinition",
        "findReferences",
        "hover",
        "documentSymbol",
        "workspaceSymbol",
        "goToImplementation",
        "prepareCallHierarchy",
        "incomingCalls",
        "outgoingCalls",
    ];
    /// Zod's safe-integer bound; the range is inclusive on both ends.
    const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
    // The tool input arrives as an object; any other JSON value is spread into
    // one first (a string's characters become indexed keys, an array's
    // elements indexes, null and numbers no keys), so the schema sees the
    // same shape for every input (measured 2026-11-19).
    let spread: Map<String, Value>;
    let fields: &Map<String, Value> = match input {
        Value::Object(fields) => fields,
        Value::String(text) => {
            // JavaScript spreads UTF-16 code units, so an astral character
            // becomes two keys (measured 2026-11-19).
            spread = text
                .encode_utf16()
                .enumerate()
                .map(|(index, unit)| {
                    let character = String::from_utf16(&[unit]).unwrap_or_default();
                    (index.to_string(), Value::String(character))
                })
                .collect();
            &spread
        }
        Value::Array(items) => {
            spread = items
                .iter()
                .enumerate()
                .map(|(index, value)| (index.to_string(), value.clone()))
                .collect();
            &spread
        }
        _ => {
            spread = Map::new();
            &spread
        }
    };
    let mut lines: Vec<String> = Vec::new();
    let mut details: Vec<Value> = Vec::new();
    // The reference's issue key order is `expected`, `format` (when present),
    // `code`, `path`, `message`.
    let type_issue = |field: &str, expected: &str, format: Option<&str>| match format {
        Some(format) => json!({
            "expected": expected,
            "format": format,
            "code": "invalid_type",
            "path": [field],
            "message": "Invalid input",
        }),
        None => json!({
            "expected": expected,
            "code": "invalid_type",
            "path": [field],
            "message": "Invalid input",
        }),
    };
    // The operation enum reports one `invalid_value` issue for a missing, a
    // wrong-typed or an unknown operation, and the other fields are still
    // checked (measured 2026-11-19: an invalid operation beside a missing
    // `line` reports both).
    if !matches!(
        fields.get("operation"),
        Some(Value::String(text)) if OPERATIONS.contains(&text.as_str())
    ) {
        details.push(json!({
            "code": "invalid_value",
            "values": OPERATIONS,
            "path": ["operation"],
            "message": "Invalid input",
        }));
    }
    if !matches!(fields.get("filePath"), Some(Value::String(_))) {
        lines.push(
            "The parameter `filePath` type is expected as `string` but provided as `unknown`"
                .to_owned(),
        );
        details.push(type_issue("filePath", "string", None));
    }
    // `line` and `character` are required positive integers. Zod reports an
    // absent value's base type as `number`, a fractional one as `int` with
    // the `safeint` format, and a non-positive one as `too_small`.
    for field in ["line", "character"] {
        if let Some(Value::Number(number)) = fields.get(field) {
            let value = number.as_f64().unwrap_or(0.0);
            if value.fract() != 0.0 {
                lines.push(format!(
                    "The parameter `{field}` type is expected as `int` but provided as `unknown`"
                ));
                details.push(type_issue(field, "int", Some("safeint")));
            } else if value.abs() > MAX_SAFE_INTEGER {
                // Zod's `.safe()` bound is inclusive and reports a range
                // issue on the int origin; a large negative value fails
                // both bounds, safe first then positive (measured).
                if value > 0.0 {
                    details.push(json!({
                        "code": "too_big",
                        "maximum": 9_007_199_254_740_991_i64,
                        "note": "Integers must be within the safe integer range.",
                        "origin": "int",
                        "inclusive": true,
                        "path": [field],
                        "message": "Invalid input",
                    }));
                } else {
                    details.push(json!({
                        "code": "too_small",
                        "minimum": -9_007_199_254_740_991_i64,
                        "note": "Integers must be within the safe integer range.",
                        "origin": "int",
                        "inclusive": true,
                        "path": [field],
                        "message": "Invalid input",
                    }));
                    details.push(json!({
                        "origin": "number",
                        "code": "too_small",
                        "minimum": 0,
                        "inclusive": false,
                        "path": [field],
                        "message": "Invalid input",
                    }));
                }
            } else if value <= 0.0 {
                details.push(json!({
                    "origin": "number",
                    "code": "too_small",
                    "minimum": 0,
                    "inclusive": false,
                    "path": [field],
                    "message": "Invalid input",
                }));
            }
        } else {
            lines.push(format!(
                "The parameter `{field}` type is expected as `number` but provided as `unknown`"
            ));
            details.push(type_issue(field, "number", None));
        }
    }
    if let Some(query) = fields.get("query")
        && !query.is_string()
    {
        lines.push(
            "The parameter `query` type is expected as `string` but provided as `unknown`"
                .to_owned(),
        );
        details.push(type_issue("query", "string", None));
    }
    let allowed = ["operation", "filePath", "line", "character", "query"];
    let unexpected: Vec<String> =
        fields.keys().filter(|key| !allowed.contains(&key.as_str())).cloned().collect();
    if !unexpected.is_empty() {
        // The unexpected-parameter lines lead the message while their issue
        // stays last in the array (measured on a spread non-object input).
        let mut ordered: Vec<String> = unexpected
            .iter()
            .map(|key| format!("An unexpected parameter `{key}` was provided"))
            .collect();
        ordered.append(&mut lines);
        lines = ordered;
        details.push(json!({
            "code": "unrecognized_keys",
            "keys": unexpected,
            "path": [],
            "message": "Invalid input",
        }));
    }
    if lines.is_empty() && details.is_empty() {
        return None;
    }
    Some(render_lsp_validation(&lines, details))
}

/// The shared `InputValidationError` rendering: a bare issue array when no
/// message line was produced, otherwise the tool's sentence over the lines.
fn render_lsp_validation(lines: &[String], details: Vec<Value>) -> NativeInvalid {
    let pretty =
        serde_json::to_string_pretty(&Value::Array(details)).unwrap_or_else(|_| "[]".to_owned());
    let tool_use_result = format!("InputValidationError: {pretty}");
    let content = if lines.is_empty() {
        format!("<tool_use_error>InputValidationError: {pretty}</tool_use_error>")
    } else {
        let plural = if lines.len() > 1 { "issues" } else { "issue" };
        format!(
            "<tool_use_error>InputValidationError: LSP failed due to the following {plural}:\n{}</tool_use_error>",
            lines.join("\n")
        )
    };
    NativeInvalid { content, tool_use_result }
}

/// `validateInput`: refuses a missing path, an unreadable one, or a
/// directory. A refusal renders as a wrapped tool error with the `Error: `
/// prefixed message as the event's `tool_use_result`. The connector runs its
/// read permission gate on the returned path spellings before [`execute`].
pub fn validate(input: &Value, host: &dyn LspHost) -> Result<Validated, NativeInvalid> {
    let raw_path = input["filePath"].as_str().unwrap_or_default();
    let lexical = resolve_path(raw_path, host.cwd());
    let invalid = |message: String| NativeInvalid {
        content: wrap_tool_error(&message),
        tool_use_result: format!("Error: {message}"),
    };
    let metadata = match std::fs::metadata(&lexical) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(invalid(format!("File does not exist: {raw_path}")));
        }
        Err(error) => {
            return Err(invalid(format!("Cannot access file: {raw_path}. {error}")));
        }
    };
    if !metadata.is_file() {
        return Err(invalid(format!("Path is not a file: {raw_path}")));
    }
    let canonical = lexical.canonicalize().ok();
    let check_path = canonical.unwrap_or_else(|| lexical.clone());
    // The reference's refusal first clause names the lexical resolved path
    // while the rule and symlink checks stay on the canonical identity
    // (measured 2026-12-25, F627).
    let shown_path = lexical.to_string_lossy().into_owned();
    Ok(Validated { lexical, check_path, shown_path, len: metadata.len() })
}

/// Runs one validated LSP call, after the connector's read permission gate
/// allowed it.
///
/// `execute` blocks across waits that each take up to the request guard: a
/// queued call waits up to one guard for the reply queue and each exchange
/// takes its own full guard, so the call can block for up to 2x
/// `REQUEST_GUARD` (queue wait plus one exchange), or 3x for the
/// two-exchange call-hierarchy operations, plus the startup handshake. The
/// connector must call it on the thread that installed the turn's interrupt
/// scope through [`with_scope`], never offloaded to another thread: the
/// scope is a thread-local. A panic in `run` restores the previous scope.
pub fn execute(input: &Value, validated: &Validated, host: &dyn LspHost) -> NativeOutcome {
    // Sample the turn's interrupt epoch before any wait (config reads, the
    // startup handshake, the document open): an interrupt during startup
    // lets the handshake finish, then the operation's own exchange reports
    // the interruption once it settles (measured 2026-12-26, F644). A
    // startup that fails after the interrupt reports the interruption too.
    let turn_baseline = interrupt_epoch();
    let policy = InterruptPolicy::hold(turn_baseline);
    let cwd = host.cwd();
    let operation = input["operation"].as_str().unwrap_or_default().to_owned();
    let raw_path = input["filePath"].as_str().unwrap_or_default();
    let lexical = validated.lexical.clone();
    let metadata_len = validated.len;
    let uri = file_uri(&lexical);
    // `validate_input` refuses an unknown operation before execution, so this
    // is defence in depth for a direct caller. The schema's enum closes the
    // nine operations, so the reference has no sentence for any other name;
    // this message is forge's own and cannot collide with a reference one.
    let Some((method, params)) = request_for(&operation, &uri, input) else {
        return NativeOutcome::Answered(NativeResult::failed(format!(
            "Unknown LSP operation: '{operation}'"
        )));
    };
    let oversize = |length: u64| {
        result(
            &operation,
            format!(
                "File too large for LSP analysis ({}MB exceeds 10MB limit)",
                length.div_ceil(1_000_000)
            ),
            raw_path,
            None,
        )
    };
    let configs = server_configs(host);
    let Some(config) = config_for(&lexical, &configs) else {
        // A not-open file is checked for size before the no-server answer.
        if metadata_len > MAX_FILE_SIZE {
            return oversize(metadata_len);
        }
        let extension = extension_of(&lexical);
        return result(
            &operation,
            format!("No LSP server available for file type: {extension}"),
            raw_path,
            None,
        );
    };
    // A not-open file is checked for size before the server starts, so an
    // oversized file never spawns one. The answer is decided before discovery
    // (the probe's NON_SERVER list), so no server frame is possible either
    // way. Without a live instance the document cannot be open.
    let existing = {
        let candidate = manager_guard().servers.get(&config.key()).cloned();
        match candidate {
            Some(server) => {
                let (dead, crash) = {
                    let locked = match lock_server_cancellable(&server, policy) {
                        Ok(locked) => locked,
                        Err(failure) => return interrupted_outcome(failure),
                    };
                    (locked.dead.clone(), locked.crash.clone())
                };
                crash.wait_until_classified(&dead, Duration::from_millis(200));
                let is_current = {
                    let mut locked = match lock_server_cancellable(&server, policy) {
                        Ok(locked) => locked,
                        Err(failure) => return interrupted_outcome(failure),
                    };
                    locked.sync_crash();
                    locked.matches_config(&config)
                };
                if is_current { Some(server) } else { None }
            }
            None => None,
        }
    };
    let already_open = match existing.as_ref() {
        Some(server) => {
            let server = match lock_server_cancellable(server, policy) {
                Ok(server) => server,
                Err(failure) => return interrupted_outcome(failure),
            };
            server.state == ServerState::Running && server.is_file_open(&lexical)
        }
        None => false,
    };
    if !already_open && metadata_len > MAX_FILE_SIZE {
        return oversize(metadata_len);
    }
    // The document's text is read before any server starts: the reference
    // answers an unreadable file with Node's own sentence (measured
    // 2026-11-20: `EACCES: permission denied, open '<path>'`). The answer is
    // decided before discovery (the probe's NON_SERVER list), so no server
    // frame is possible.
    let pending_text = if already_open {
        None
    } else {
        match std::fs::read(&lexical) {
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
            Err(error) => {
                return result(
                    &operation,
                    format!("Error performing {operation}: {}", read_error(&lexical, &error)),
                    raw_path,
                    None,
                );
            }
        }
    };
    // The server starts (and its `initialize` handshake runs) on first use,
    // outside the registry lock: the lock only publishes the instance, so a
    // slow handshake never blocks another server.
    let server_arc = match existing {
        Some(server) => {
            let started = {
                let _in_flight = InFlightGuard::new(&server);
                let mut locked = match lock_server_cancellable(&server, policy) {
                    Ok(locked) => locked,
                    Err(failure) => return interrupted_outcome(failure),
                };
                locked.ensure_started(host, turn_baseline)
            };
            match started {
                Ok(()) => server,
                Err(error) => {
                    return failed_startup(turn_baseline, &operation, raw_path, &error);
                }
            }
        }
        None => match acquire(&config, host, turn_baseline) {
            Ok(server) => server,
            Err(error) => return failed_startup(turn_baseline, &operation, raw_path, &error),
        },
    };
    let outcome = (|| -> Result<Value, RequestFailure> {
        // The document state is touched under the server's own lock; the
        // request then runs on the reply queue's lock alone, so a request
        // that blocks on a server reply freezes neither a file sync nor a
        // teardown.
        let (requests, dead, writer) = {
            let mut server = lock_server_cancellable(&server_arc, policy)?;
            server.sync_crash();
            if !server.healthy() {
                return Err(server.cannot_send_sentence().into());
            }
            // A file write whose sync was cancelled left an open document
            // with its pre-write text; refresh it from disk before answering
            // from the tracked copy (F644).
            flush_cancelled_sync(&mut server, &lexical, &uri).map_err(RequestFailure::from)?;
            if !server.is_file_open(&lexical) {
                // The size check gates a document the server would have to
                // read; an already-open document answers from its tracked
                // text, which the reference does too (measured 2026-11-19).
                if metadata_len > MAX_FILE_SIZE {
                    return Ok(json!({
                        "short": format!(
                            "File too large for LSP analysis ({}MB exceeds 10MB limit)",
                            metadata_len.div_ceil(1_000_000)
                        )
                    }));
                }
                match server.ensure_document_open(&lexical, pending_text.as_deref()) {
                    Ok(()) => {}
                    Err(OpenDocumentError::Read(error)) => {
                        return Ok(json!({
                            "short": format!(
                                "Error performing {operation}: {}",
                                read_error(&lexical, &error)
                            )
                        }));
                    }
                    Err(OpenDocumentError::Notify(error)) => return Err(error.into()),
                }
            }
            (server.requests.clone(), server.dead.clone(), server.writer.clone())
        };
        // Both call-hierarchy requests share one queue lock, so another
        // request cannot consume a reply between them. The turn baseline was
        // sampled before the startup wait; an interrupt holds an outstanding
        // exchange until its own reply settles, while a caller queued behind
        // another cancels before it sends. Each exchange takes its own full
        // guard once it holds the queue; the queue wait is bounded separately
        // and never evicts the server.
        let timeout = request_guard();
        let mut requests = lock_requests(&requests, &config.name, method, timeout, policy)?;
        let mut value = requests.request(
            &config.name,
            &dead,
            &writer,
            method,
            Some(&params),
            timeout,
            policy,
        )?;
        if operation == "incomingCalls" || operation == "outgoingCalls" {
            let items = value.as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                return Ok(json!({
                    "short": "No call hierarchy item found at this position",
                    "counts": [0, 0],
                }));
            }
            let method = if operation == "incomingCalls" {
                "callHierarchy/incomingCalls"
            } else {
                "callHierarchy/outgoingCalls"
            };
            value = requests.request(
                &config.name,
                &dead,
                &writer,
                method,
                Some(&json!({"item": items[0]})),
                timeout,
                policy,
            )?;
        }
        // The git-ignore filter can take seconds; the reply queue is free
        // while it runs.
        drop(requests);
        if matches!(
            operation.as_str(),
            "findReferences" | "goToDefinition" | "goToImplementation" | "workspaceSymbol"
        ) {
            let mut paths = result_paths(&operation, &value);
            if !paths.is_empty() {
                drop_git_ignored(&mut paths, cwd);
                let kept: Vec<String> = paths
                    .iter()
                    .map(|path| uri_path(path["uri"].as_str().unwrap_or_default()))
                    .collect();
                match operation.as_str() {
                    "workspaceSymbol" => {
                        if let Some(items) = value.as_array_mut() {
                            items.retain(|item| {
                                let Some(location) = item.get("location") else {
                                    return true;
                                };
                                truthy_uri(location).is_none_or(|uri| kept.contains(&uri_path(uri)))
                            });
                        }
                    }
                    _ => {
                        if let Some(items) = value.as_array_mut() {
                            items.retain(|item| {
                                let location = as_location(item);
                                truthy_uri(&location)
                                    .is_none_or(|uri| kept.contains(&uri_path(uri)))
                            });
                        } else if value.is_object() {
                            let location = as_location(&value);
                            if truthy_uri(&location)
                                .is_some_and(|uri| !kept.contains(&uri_path(uri)))
                            {
                                value = Value::Null;
                            }
                        }
                    }
                }
            }
        }
        Ok(value)
    })();
    let value = match outcome {
        Ok(value) => value,
        Err(failure) => {
            // An interrupt is not a server fault: the reference shapes it as a
            // synthetic error result at the tool-result seam. An already-sent
            // or queued exchange reports `interrupted` itself, except that a
            // guard expiry or dead connection still evicts the server before
            // the denial is returned: an interrupt must not hide the timeout
            // or dead process behind it (F644). Startup failures convert at
            // `failed_startup`.
            if failure.interrupted {
                if failure.timed_out || failure.dead {
                    evict_if_unusable(&config.key(), &server_arc, failure.timed_out, failure.dead);
                }
                return interrupted_outcome(failure);
            }
            let dead = {
                let (dead, crash) = {
                    let server = match lock_server_cancellable(&server_arc, policy) {
                        Ok(server) => server,
                        Err(cancel) => {
                            // The interrupt that cancels the recovery lock wait
                            // must not discard the settled failure's timeout or
                            // dead classification: evict before returning the
                            // denial (F644).
                            if failure.timed_out || failure.dead {
                                evict_if_unusable(
                                    &config.key(),
                                    &server_arc,
                                    failure.timed_out,
                                    failure.dead,
                                );
                            }
                            return interrupted_outcome(cancel);
                        }
                    };
                    (server.dead.clone(), server.crash.clone())
                };
                crash.wait_until_classified(&dead, Duration::from_millis(200));
                let mut server = match lock_server_cancellable(&server_arc, policy) {
                    Ok(server) => server,
                    Err(cancel) => {
                        if failure.timed_out || failure.dead {
                            evict_if_unusable(
                                &config.key(),
                                &server_arc,
                                failure.timed_out,
                                failure.dead,
                            );
                        }
                        return interrupted_outcome(cancel);
                    }
                };
                server.sync_crash();
                let crashed = server.crash.crashed.load(std::sync::atomic::Ordering::SeqCst);
                server.dead.load(std::sync::atomic::Ordering::SeqCst) && !crashed
            };
            let message =
                recover_failed_operation(&config.key(), &server_arc, dead, &operation, &failure);
            return result(&operation, message, raw_path, None);
        }
    };
    if let Some(short) = value.get("short").and_then(Value::as_str) {
        let counts = value.get("counts").and_then(Value::as_array).map(|counts| {
            (
                usize::try_from(counts.first().and_then(Value::as_u64).unwrap_or(0))
                    .unwrap_or(usize::MAX),
                usize::try_from(counts.get(1).and_then(Value::as_u64).unwrap_or(0))
                    .unwrap_or(usize::MAX),
            )
        });
        return result(&operation, short.to_owned(), raw_path, counts);
    }
    formatted_outcome(&operation, &value, cwd, raw_path)
}

/// The registry lock, tolerating a poisoned mutex (a panicked holder leaves
/// the map in a readable state).
fn manager_guard() -> std::sync::MutexGuard<'static, Manager> {
    manager().lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Serializes the tests that drive the process-wide manager against each
/// other: a `reload_plugins` sweep drains every registered server, so a test
/// holding one must not run beside a test that sweeps.
#[cfg(test)]
pub(crate) fn manager_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_server(server: &std::sync::Arc<Mutex<Server>>) -> std::sync::MutexGuard<'_, Server> {
    server.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Locks a server without waiting past the caller's own interrupt: a caller
/// queued behind another thread's start, restart or handshake polls in
/// slices and aborts on its turn interrupt or a session shutdown. An
/// uncontended lock returns without consulting the policy, so a settled
/// operation under an already-interrupted turn still reaches its exchange.
fn lock_server_cancellable(
    server: &std::sync::Arc<Mutex<Server>>,
    policy: InterruptPolicy,
) -> Result<std::sync::MutexGuard<'_, Server>, RequestFailure> {
    let mut queued = false;
    loop {
        if queued {
            let now = interrupt_epoch();
            if policy.shutting_down(now) || policy.interrupted(now) {
                return Err(interrupted_request("", ""));
            }
        }
        match server.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                return Ok(poisoned.into_inner());
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                queued = true;
                std::thread::sleep(LOCK_WAIT_SLICE);
            }
        }
    }
}

/// The scoped server, started when absent. An errored instance follows the
/// reference's `restartOnCrash` / `maxRestarts` policy (restart in place or
/// answer its crash/exceeded sentence); one whose launch config changed is
/// evicted and replaced; two callers that race both start, and the loser is
/// stopped and dropped in favour of the published one when it still matches
/// the config.
fn acquire(
    config: &ServerConfig,
    host: &dyn LspHost,
    baseline: InterruptBaseline,
) -> Result<std::sync::Arc<Mutex<Server>>, String> {
    let key = config.key();
    let policy = InterruptPolicy::hold(baseline);
    let existing = manager_guard().servers.get(&key).cloned();
    if let Some(existing) = existing {
        let _in_flight = InFlightGuard::new(&existing);
        let (dead, crash) = {
            let server = match lock_server_cancellable(&existing, policy) {
                Ok(server) => server,
                Err(failure) => return Err(failure.message),
            };
            (server.dead.clone(), server.crash.clone())
        };
        crash.wait_until_classified(&dead, Duration::from_millis(200));
        let outcome = {
            let mut server = match lock_server_cancellable(&existing, policy) {
                Ok(server) => server,
                Err(failure) => return Err(failure.message),
            };
            server.sync_crash();
            if server.matches_config(config) {
                server.ensure_started(host, baseline).map(|()| true)
            } else {
                Ok(false)
            }
        };
        match outcome {
            Ok(true) => return Ok(existing),
            Ok(false) => evict_server(&key, Some(&existing)),
            Err(error) => return Err(error),
        }
    }
    // The baseline came from before this start; a session shutdown that
    // landed since must not spawn a replacement the teardown cannot see.
    if interrupt_epoch().shutdown != baseline.shutdown {
        return Err(interrupted_request(&config.name, "initialize").message);
    }
    // Spawn and handshake outside the registry lock.
    let mut started = Server::start(config, host, baseline)?;
    if interrupt_epoch().shutdown != baseline.shutdown {
        started.discard();
        return Err(interrupted_request(&config.name, "initialize").message);
    }
    loop {
        let existing = manager_guard().servers.get(&key).cloned();
        if let Some(existing) = existing {
            let (dead, crash) = {
                let server = match lock_server_cancellable(&existing, policy) {
                    Ok(server) => server,
                    Err(failure) => return Err(failure.message),
                };
                (server.dead.clone(), server.crash.clone())
            };
            // Classify without any registry or server lock held: the
            // shared manager lock must never park behind a wait.
            crash.wait_until_classified(&dead, Duration::from_millis(200));
            let usable = {
                let mut server = match lock_server_cancellable(&existing, policy) {
                    Ok(server) => server,
                    Err(failure) => return Err(failure.message),
                };
                server.sync_crash();
                server.matches_config(config) && server.state == ServerState::Running
            };
            let mut manager = manager_guard();
            let still_current = manager
                .servers
                .get(&key)
                .is_some_and(|current| std::sync::Arc::ptr_eq(current, &existing));
            if !still_current {
                continue;
            }
            if usable {
                drop(manager);
                started.discard();
                return Ok(existing);
            }
            if interrupt_epoch().shutdown != baseline.shutdown {
                drop(manager);
                started.discard();
                return Err(interrupted_request(&config.name, "initialize").message);
            }
            let registered = started.into_registered();
            manager.servers.insert(key.clone(), registered.clone());
            drop(manager);
            stop_and_reap(&existing);
            return Ok(registered);
        }
        let mut manager = manager_guard();
        if manager.servers.contains_key(&key) {
            continue;
        }
        if interrupt_epoch().shutdown != baseline.shutdown {
            drop(manager);
            started.discard();
            return Err(interrupted_request(&config.name, "initialize").message);
        }
        let registered = started.into_registered();
        manager.servers.insert(key.clone(), registered.clone());
        drop(manager);
        return Ok(registered);
    }
}

/// Removes one server from the registry and stops it. `expected` limits the
/// removal to that exact instance, so a replaced server's eviction cannot
/// drop its successor.
fn evict_server(key: &ServerKey, expected: Option<&std::sync::Arc<Mutex<Server>>>) {
    let server = {
        let mut manager = manager_guard();
        let matches = manager.servers.get(key).is_some_and(|existing| {
            expected.is_none_or(|expected| std::sync::Arc::ptr_eq(existing, expected))
        });
        if matches { manager.servers.remove(key) } else { None }
    };
    if let Some(server) = server {
        stop_and_reap(&server);
    }
}

/// One failed operation's recovery: a timed-out or dead server is evicted
/// and stopped, so the next call starts a fresh one instead of parking on a
/// wedged or gone process, and the answer carries the reference's sentence.
fn recover_failed_operation(
    key: &ServerKey,
    server_arc: &std::sync::Arc<Mutex<Server>>,
    dead: bool,
    operation: &str,
    failure: &RequestFailure,
) -> String {
    evict_if_unusable(key, server_arc, failure.timed_out, dead);
    format!("Error performing {operation}: {}", failure.message)
}

/// Evicts a server whose request timed out or whose I/O is dead. The typed
/// failure's flag is what a timeout contributes: the registry is keyed by
/// the configured name, so a replaced instance is guarded by `expected`.
fn evict_if_unusable(
    key: &ServerKey,
    expected: &std::sync::Arc<Mutex<Server>>,
    timed_out: bool,
    dead: bool,
) {
    if timed_out || dead {
        evict_server(key, Some(expected));
    }
}

/// Whether a configured server handles this file's extension.
pub fn has_server_for(path: &Path, host: &dyn LspHost) -> bool {
    config_for(path, &server_configs(host)).is_some()
}

/// A file write follows the reference's manager path: the file's server is
/// started when none is running, an open document gets `didChange` (even for
/// an unchanged text) then `didSave`, and an unopened served file gets
/// `didOpen` at version 1 (measured 2026-12-25, F632/F633).
pub fn did_change(path: &Path, text: &str, host: &dyn LspHost) -> Result<(), String> {
    let baseline = interrupt_epoch();
    let policy = InterruptPolicy::hold(baseline);
    let Some(config) = config_for(path, &server_configs(host)) else {
        return Ok(());
    };
    let lexical = resolve_path(&path.to_string_lossy(), host.cwd());
    let uri = file_uri(&lexical);
    let server = match acquire(&config, host, baseline) {
        Ok(server) => server,
        Err(error) => {
            if interrupt_fired_since(baseline) {
                // A start or restart that fails after an interrupt reports
                // the interruption, matching `failed_startup` and the public
                // interrupt docs (F644). The write is unsent too, so mark
                // the document for the next holder to refresh from disk.
                mark_stale(&uri);
                return Err(interrupted_request(&config.name, "initialize").message);
            }
            return Err(error);
        }
    };
    change_server_document(&server, &lexical, text, policy)
}

/// File URIs whose write sync was cancelled before it reached the server:
/// the server still holds the document's pre-write text, so the next holder
/// refreshes it from disk before answering from the open document (F644).
static STALE_DOCUMENTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn stale_documents() -> &'static Mutex<HashSet<String>> {
    STALE_DOCUMENTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn mark_stale(uri: &str) {
    stale_documents()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(uri.to_owned());
}

fn clear_stale(uri: &str) {
    stale_documents().lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(uri);
}

/// Consumes the stale marker for `uri`, returning whether one was set.
fn take_stale(uri: &str) -> bool {
    stale_documents().lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(uri)
}

/// Refreshes an open document whose write sync a cancelled wait dropped:
/// the next holder re-reads the file so the server stops answering from the
/// pre-write text (F644). A file that can no longer be read leaves the
/// tracked text in place, as the reference does for an open document.
fn flush_cancelled_sync(server: &mut Server, lexical: &Path, uri: &str) -> Result<(), String> {
    if !take_stale(uri) || !server.is_file_open(lexical) {
        return Ok(());
    }
    let Ok(bytes) = std::fs::read(lexical) else {
        return Ok(());
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    server.open_file(lexical, &text)
}

/// Applies a file write to a server's documents under its own lock, without
/// waiting past the caller's turn interrupt or the session shutdown.
fn change_server_document(
    server: &std::sync::Arc<Mutex<Server>>,
    lexical: &Path,
    text: &str,
    policy: InterruptPolicy,
) -> Result<(), String> {
    let uri = file_uri(lexical);
    let mut server = match lock_server_cancellable(server, policy) {
        Ok(server) => server,
        Err(failure) => {
            // The wait was cancelled before the write reached the server;
            // the next holder must refresh the document from disk (F644).
            mark_stale(&uri);
            return Err(failure.message);
        }
    };
    server.change_file(lexical, text)?;
    clear_stale(&uri);
    Ok(())
}

/// A stop request for the tracked worker, with an optional acknowledgement
/// for a session teardown.
struct StopJob {
    done: Option<std::sync::mpsc::Sender<()>>,
    drain_only: bool,
    /// The servers this job stops; empty for the drain barrier.
    servers: Vec<std::sync::Arc<Mutex<Server>>>,
}

static STOP_TX: OnceLock<std::sync::mpsc::Sender<StopJob>> = OnceLock::new();

/// The one worker that runs the stop sequences, so a reload's sweep is
/// serialized with every other reload's and a session teardown can wait for
/// the queue to drain. A reload stops the servers it deregistered (the
/// reference stops them all, measured 2026-11-19) and the next LSP call
/// starts a fresh one. The worker runs without a turn scope, so a sweep's
/// stop exchanges are aborted only by the session shutdown epoch, never by a
/// turn interrupt.
fn stop_worker() -> &'static std::sync::mpsc::Sender<StopJob> {
    STOP_TX.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<StopJob>();
        std::thread::spawn(move || {
            for job in receiver {
                if !job.drain_only {
                    for server in &job.servers {
                        stop_and_reap(server);
                    }
                }
                if let Some(done) = job.done {
                    let _ = done.send(());
                }
            }
        });
        sender
    })
}

/// Deregisters every running server and queues its stop for a
/// `reload_plugins`. The deregistration is synchronous, so a server acquired
/// after the reload returns is not in the stopped set and cannot be swept;
/// the reply means "the servers that existed are stopped".
pub fn schedule_reload_sweep() {
    let servers: Vec<std::sync::Arc<Mutex<Server>>> = {
        let mut manager = manager_guard();
        manager.servers.drain().map(|(_, server)| server).collect()
    };
    if servers.is_empty() {
        return;
    }
    if let Err(rejected) = stop_worker().send(StopJob { done: None, drain_only: false, servers }) {
        // The worker thread is gone: stop them here rather than leak them,
        // since they are already out of the registry.
        for server in &rejected.0.servers {
            stop_and_reap(server);
        }
    }
}

/// Waits for every queued stop to finish before the session's own shutdown.
fn drain_stops() {
    let (done, wait) = std::sync::mpsc::channel();
    if stop_worker()
        .send(StopJob { done: Some(done), drain_only: true, servers: Vec::new() })
        .is_err()
    {
        return;
    }
    let _ = wait.recv_timeout(Duration::from_secs(5));
}

/// Stops the running servers one at a time: each is removed from the
/// registry before its stop begins, so a teardown cut short can at worst
/// leave the remaining servers in the registry (visible to `shutdown`), never
/// orphaned mid-sweep.
fn stop_all() {
    loop {
        let server = {
            let mut manager = manager_guard();
            let name = manager.servers.keys().next().cloned();
            name.and_then(|name| manager.servers.remove(&name))
        };
        let Some(server) = server else {
            break;
        };
        stop_and_reap(&server);
    }
}

/// Stops every running language server with the reference's `shutdown` and
/// `exit` sequence, so no child outlives the session. Queued reload stops are
/// drained first, so none runs after the final sweep.
pub fn shutdown() {
    // A background turn's blocked request must return rather than hold the
    // exit on its guard while the sweep runs: every scope is abandoned.
    interrupt_all();
    drain_stops();
    stop_all();
    // A stop the drain's 5 s bound cut short leaves the worker holding its
    // server, off the registry and invisible to the sweep above. Locking
    // each in-flight instance joins that stop (or runs it) and reaps the
    // child before the process exits.
    let pending: Vec<std::sync::Arc<Mutex<Server>>> = {
        let mut in_flight = in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        in_flight.drain(..).map(|tracked| tracked.server).collect()
    };
    for server in pending {
        lock_server(&server).shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mock host: a fixed working directory, an optional user config dir,
    /// a reduced-discovery flag, a simple `${NAME}` expansion and a
    /// `serde_json` config parse.
    struct MockHost {
        cwd: PathBuf,
        config_dir: Option<PathBuf>,
        discovery_reduced: bool,
        env: Vec<(String, OsString)>,
    }

    impl MockHost {
        fn new(cwd: &Path) -> Self {
            Self {
                cwd: cwd.to_path_buf(),
                config_dir: None,
                discovery_reduced: false,
                env: Vec::new(),
            }
        }

        fn with_config_dir(cwd: &Path, config_dir: &Path) -> Self {
            Self {
                cwd: cwd.to_path_buf(),
                config_dir: Some(config_dir.to_path_buf()),
                discovery_reduced: false,
                env: Vec::new(),
            }
        }

        fn with_discovery_reduced(mut self, reduced: bool) -> Self {
            self.discovery_reduced = reduced;
            self
        }
    }

    impl LspHost for MockHost {
        fn cwd(&self) -> &Path {
            &self.cwd
        }

        fn config_dir(&self) -> Option<PathBuf> {
            self.config_dir.clone()
        }

        fn discovery_reduced(&self) -> bool {
            self.discovery_reduced
        }

        fn expand_env_vars(&self, text: &str) -> String {
            // The mock expansion: `${NAME:-default}` then `${NAME}` from the
            // process environment, leaving an unset name's placeholder.
            let mut out = String::new();
            let mut rest = text;
            while let Some(at) = rest.find("${") {
                out.push_str(&rest[..at]);
                let Some(end) = rest[at..].find('}') else {
                    out.push_str(&rest[at..]);
                    rest = "";
                    break;
                };
                let token = &rest[at + 2..at + end];
                match token.split_once(":-") {
                    Some((name, default)) => match std::env::var(name) {
                        Ok(value) => out.push_str(&value),
                        Err(_) => out.push_str(default),
                    },
                    None => match std::env::var(token) {
                        Ok(value) => out.push_str(&value),
                        Err(_) => out.push_str(&rest[at..=at + end]),
                    },
                }
                rest = &rest[at + end + 1..];
            }
            out.push_str(rest);
            out
        }

        fn child_env(&self) -> Vec<(String, OsString)> {
            self.env.clone()
        }

        fn resolve_program(
            &self,
            command: &str,
            path: Option<&OsStr>,
            working: Option<&Path>,
        ) -> std::io::Result<PathBuf> {
            if command.contains('/') {
                return Ok(PathBuf::from(command));
            }
            let Some(path) = path else {
                return Ok(PathBuf::from(command));
            };
            for entry in path.as_encoded_bytes().split(|byte| *byte == b':') {
                let entry = String::from_utf8_lossy(entry);
                let candidate = if entry.is_empty() {
                    working.map_or_else(|| PathBuf::from(command), |dir| dir.join(command))
                } else {
                    Path::new(entry.as_ref()).join(command)
                };
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        }

        fn parse_json(&self, text: &str) -> Option<Value> {
            serde_json::from_str(text).ok()
        }
    }

    /// A host that pauses `execute` on its first `cwd()` call - right after
    /// the turn baseline is sampled - until the test releases it, so a test
    /// can interrupt deterministically between the baseline and the call.
    struct PausingHost {
        inner: MockHost,
        pause:
            std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    }

    impl PausingHost {
        fn new(cwd: &Path) -> (Self, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            (
                Self {
                    inner: MockHost::new(cwd),
                    pause: std::sync::Mutex::new(Some((entered_tx, release_rx))),
                },
                entered_rx,
                release_tx,
            )
        }
    }

    impl LspHost for PausingHost {
        fn cwd(&self) -> &Path {
            let pause = self.pause.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            if let Some((entered, release)) = pause {
                let _ = entered.send(());
                let _ = release.recv();
            }
            self.inner.cwd()
        }

        fn config_dir(&self) -> Option<PathBuf> {
            self.inner.config_dir()
        }

        fn discovery_reduced(&self) -> bool {
            self.inner.discovery_reduced()
        }

        fn expand_env_vars(&self, text: &str) -> String {
            self.inner.expand_env_vars(text)
        }

        fn child_env(&self) -> Vec<(String, OsString)> {
            self.inner.child_env()
        }

        fn resolve_program(
            &self,
            command: &str,
            path: Option<&OsStr>,
            working: Option<&Path>,
        ) -> std::io::Result<PathBuf> {
            self.inner.resolve_program(command, path, working)
        }

        fn parse_json(&self, text: &str) -> Option<Value> {
            self.inner.parse_json(text)
        }
    }

    /// The registry key of a project-scope test server.
    fn project_key(name: &str) -> ServerKey {
        ServerKey { scope: ConfigScope::Project, name: name.to_owned() }
    }

    /// The reference's `.lsp.json` schema: the measured invalid shapes each
    /// reject the whole file, and the valid shape passes. The measured cases
    /// are the ones `hp-lsp-advertisement-probe` drives live.
    #[test]
    fn an_lsp_config_file_is_validated_as_a_whole() {
        let check = |fields: serde_json::Value| {
            let mut map = serde_json::Map::new();
            map.insert("srv".to_owned(), fields);
            validate_config_file(&map)
        };
        let ok = |fields: serde_json::Value| check(fields).is_ok();
        // Every allowed field, in the shapes the schema accepts.
        assert!(ok(serde_json::json!({
            "command": "/usr/bin/env",
            "args": ["node"],
            "extensionToLanguage": {".rs": "rust"},
            "transport": "stdio",
            "env": {"A": "B"},
            "initializationOptions": {"x": 1},
            "settings": {"y": 2},
            "workspaceFolder": "/tmp",
            "startupTimeout": 100,
            "shutdownTimeout": 100,
            "restartOnCrash": true,
            "maxRestarts": 0,
            "diagnostics": false
        })));
        // Measured 2026-11-26: a valid server beside any of these advertises
        // nothing on the reference.
        for bad in [
            serde_json::json!({"args": [], "extensionToLanguage": {".rs": "rust"}}),
            serde_json::json!({"command": "", "extensionToLanguage": {".rs": "rust"}}),
            serde_json::json!({"command": "node fake.mjs", "extensionToLanguage": {".rs": "rust"}}),
            serde_json::json!({"command": "/bin/false", "extensionToLanguage": {}}),
            serde_json::json!({"command": "/bin/false", "extensionToLanguage": {".rs": 5}}),
            serde_json::json!({
                "command": "/bin/false",
                "extensionToLanguage": {".rs": "rust"},
                "unknown": 1
            }),
            serde_json::json!({
                "command": "/bin/false",
                "args": [1],
                "extensionToLanguage": {".rs": "rust"}
            }),
            // Measured 2026-12-25 (F630): an empty-string args element
            // invalidates the whole server config.
            serde_json::json!({
                "command": "/bin/false",
                "args": [""],
                "extensionToLanguage": {".rs": "rust"}
            }),
            serde_json::json!({
                "command": "/bin/false",
                "extensionToLanguage": {".rs": "rust"},
                "startupTimeout": 0
            }),
            serde_json::json!({
                "command": "/bin/false",
                "extensionToLanguage": {".rs": "rust"},
                "maxRestarts": -1
            }),
            serde_json::json!({
                "command": "/bin/false",
                "extensionToLanguage": {".rs": "rust"},
                "restartOnCrash": "yes"
            }),
            serde_json::json!({
                "command": "/bin/false",
                "extensionToLanguage": {".rs": "rust"},
                "transport": "http"
            }),
        ] {
            assert!(!ok(bad.clone()), "{bad} must be refused");
        }
        // A non-object entry is the same whole-file refusal.
        let mut map = serde_json::Map::new();
        map.insert("srv".to_owned(), serde_json::json!(5));
        assert!(validate_config_file(&map).is_err());
        // An absolute path may carry spaces; a relative one may not.
        assert!(ok(serde_json::json!({
            "command": "/Applications/My Server/bin/lsp",
            "extensionToLanguage": {".rs": "rust"}
        })));
        // Args carrying spaces or quotes are accepted and passed verbatim.
        assert!(ok(serde_json::json!({
            "command": "/bin/false",
            "args": ["a b", "c\"d"],
            "extensionToLanguage": {".rs": "rust"}
        })));
        // Measured 2026-12-25 (F625): extension keys must start with "." and
        // be at least two characters; a bad key invalidates the whole file.
        for key in [".rs", ".RS", "..", "..rs", ".r.s", ".rs "] {
            let mut languages = serde_json::Map::new();
            languages.insert(key.to_owned(), serde_json::json!("rust"));
            assert!(
                ok(serde_json::json!({
                    "command": "/bin/false",
                    "extensionToLanguage": languages
                })),
                "extension key {key:?} must be accepted"
            );
        }
        for key in ["rs", "", ".", " .rs", "\t.rs"] {
            let mut languages = serde_json::Map::new();
            languages.insert(key.to_owned(), serde_json::json!("rust"));
            assert!(
                !ok(serde_json::json!({
                    "command": "/bin/false",
                    "extensionToLanguage": languages
                })),
                "extension key {key:?} must be refused"
            );
        }
        // One invalid key invalidates the whole server config, beside a valid
        // server in the same file.
        let mut map = serde_json::Map::new();
        map.insert(
            "good".to_owned(),
            serde_json::json!({"command": "/bin/false", "extensionToLanguage": {".rs": "rust"}}),
        );
        map.insert(
            "bad".to_owned(),
            serde_json::json!({"command": "/bin/false", "extensionToLanguage": {"rs": "rust"}}),
        );
        assert!(validate_config_file(&map).is_err());
    }

    /// Measured 2026-12-25 (F626): server selection lowercases the configured
    /// extension, but the didOpen language id lookup reads the lowercased file
    /// extension against the configured keys exactly as written.
    #[test]
    fn an_lsp_language_id_looks_up_configured_keys_as_written() {
        let root = std::env::temp_dir().join(format!("hp-lsp-lang-case-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("fixture dir");
        let path = root.join("lsp.json");
        let config_for_map = |languages: Value| {
            std::fs::write(
                &path,
                json!({
                    "srv": {
                        "command": "/bin/false",
                        "extensionToLanguage": languages,
                    }
                })
                .to_string(),
            )
            .expect("config");
            let host = MockHost::new(&root);
            let configs = load_lsp_config_file(&path, &host, ConfigScope::Project);
            assert_eq!(configs.len(), 1);
            configs[0].clone()
        };
        let upper = config_for_map(json!({".RS": "rust"}));
        assert_eq!(upper.languages[0].0, ".RS", "the configured key keeps its case");
        assert!(config_for(Path::new("src/lib.rs"), std::slice::from_ref(&upper)).is_some());
        assert_eq!(language_for(&upper, Path::new("src/lib.rs")), "plaintext");
        assert_eq!(language_for(&upper, Path::new("src/LIB.RS")), "plaintext");
        let lower = config_for_map(json!({".rs": "rust"}));
        assert!(config_for(Path::new("src/LIB.RS"), std::slice::from_ref(&lower)).is_some());
        assert_eq!(language_for(&lower, Path::new("src/LIB.RS")), "rust");
        assert_eq!(language_for(&lower, Path::new("src/lib.rs")), "rust");
        let mixed = config_for_map(json!({".rs": "Rust"}));
        assert_eq!(language_for(&mixed, Path::new("src/lib.rs")), "Rust");
        std::fs::remove_dir_all(&root).ok();
    }

    /// The version counters are a bounded LRU: a document that keeps being
    /// touched keeps counting past the cap, and the untouched oldest entries
    /// are the ones dropped.
    #[test]
    fn the_document_versions_are_bounded_and_keep_recent_counts() {
        let server = format!("hp-lru-{}", uuid::Uuid::new_v4());
        let recent = format!("file:///{server}/recent.rs");
        let oldest = format!("file:///{server}/oldest.rs");
        assert_eq!(next_version(&server, &recent), 1);
        assert_eq!(next_version(&server, &oldest), 1);
        for index in 0..(DOCUMENT_VERSION_CAP + 16) {
            next_version(&server, &format!("file:///{server}/{index}.rs"));
            // Every edit refreshes the live document's place.
            next_version(&server, &recent);
        }
        assert_eq!(
            next_version(&server, &recent),
            DOCUMENT_VERSION_CAP as u64 + 18,
            "the refreshed document's count never goes backwards"
        );
        assert_eq!(next_version(&server, &oldest), 1, "the untouched oldest entry was evicted");
        let bounded = DOCUMENT_VERSIONS
            .get()
            .expect("the versions state")
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .counts
            .len();
        assert!(bounded <= DOCUMENT_VERSION_CAP, "the counter map stays bounded: {bounded}");
    }

    #[test]
    fn definition_results_follow_the_reference_formatters() {
        let cwd = Path::new("/work");
        let none = format_definition(None, Some(cwd)).expect("valid formatting");
        assert!(none.starts_with("No definition found. This may occur"));
        let single = json!({"uri": "file:///work/src/lib.rs", "range": {"start": {"line": 9, "character": 4}}});
        assert_eq!(
            format_definition(Some(&single), Some(cwd)).expect("valid formatting"),
            "Defined in src/lib.rs:10:5"
        );
        let many = json!([single, {"uri": "file:///work/b.rs", "range": {"start": {"line": 0, "character": 0}}}]);
        assert_eq!(
            format_definition(Some(&many), Some(cwd)).expect("valid formatting"),
            "Found 2 definitions:\n  src/lib.rs:10:5\n  b.rs:1:1"
        );
        // A LocationLink reports its target selection range.
        let link = json!({
            "targetUri": "file:///work/src/lib.rs",
            "targetRange": {"start": {"line": 1, "character": 1}},
            "targetSelectionRange": {"start": {"line": 3, "character": 7}},
        });
        assert_eq!(
            format_definition(Some(&link), Some(cwd)).expect("valid formatting"),
            "Defined in src/lib.rs:4:8"
        );
    }

    /// A guard expiry is a typed failure and evicts the server; a protocol
    /// error leaves it in place. Matching a sentence here is what let a
    /// timed-out server stay registered and park every later call.
    #[test]
    fn a_timed_out_request_is_evicted_and_a_protocol_error_is_not() {
        let _manager = manager_test_lock();
        let name = format!("hp-timeout-{}", uuid::Uuid::new_v4());
        let child = std::process::Command::new("true").spawn().expect("a helper process");
        let pid = child.id();
        let (writer, _writer_rx) = std::sync::mpsc::channel();
        let (replies, messages) = std::sync::mpsc::channel();
        let server = std::sync::Arc::new(Mutex::new(Server {
            child: std::sync::Arc::new(Mutex::new(child)),
            pid,
            writer,
            requests: std::sync::Arc::new(Mutex::new(Requests { messages, next_id: 0 })),
            dead: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            crash: std::sync::Arc::new(CrashSignal::default()),
            documents: HashMap::new(),
            order: std::collections::VecDeque::new(),
            config: ServerConfig {
                scope: ConfigScope::Project,
                name: name.clone(),
                command: "true".to_owned(),
                args: Vec::new(),
                env: Vec::new(),
                languages: Vec::new(),
                workspace_folder: None,
                initialization_options: Value::Null,
                settings: None,
                startup_timeout: None,
                shutdown_timeout: Some(Duration::from_millis(1)),
                restart_on_crash: None,
                max_restarts: None,
            },
            state: ServerState::Running,
            initialized: true,
            crashes: 0,
            max_reported: false,
            last_error: None,
            crash_recorded: false,
        }));
        manager_guard().servers.insert(project_key(&name), server.clone());
        let failure = lock_server(&server)
            .request_with_timeout(
                "textDocument/hover",
                &json!({}),
                Duration::from_millis(1),
                InterruptPolicy::hold(interrupt_epoch()),
            )
            .expect_err("no reply arrives");
        assert!(
            failure.timed_out,
            "a guard expiry is typed, not matched by sentence: {}",
            failure.message
        );
        evict_if_unusable(&project_key(&name), &server, failure.timed_out, false);
        assert!(
            !manager_guard().servers.contains_key(&project_key(&name)),
            "the timed-out server left the registry"
        );
        // A server answering with a JSON-RPC error is a protocol failure, not
        // a timeout, and stays registered.
        let name = format!("hp-protocol-{}", uuid::Uuid::new_v4());
        lock_server(&server).config.name.clone_from(&name);
        manager_guard().servers.insert(project_key(&name), server.clone());
        // The stop sequence's own request advanced the counter, so the next
        // id is read rather than assumed.
        let reply_id = lock_server(&server)
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next_id
            + 1;
        replies
            .send(json!({"jsonrpc": "2.0", "id": reply_id, "error": {"message": "boom"}}))
            .expect("the reply channel");
        let failure = lock_server(&server)
            .request_with_timeout(
                "textDocument/hover",
                &json!({}),
                Duration::from_millis(500),
                InterruptPolicy::hold(interrupt_epoch()),
            )
            .expect_err("the error reply fails the request");
        assert!(!failure.timed_out, "{}", failure.message);
        evict_if_unusable(&project_key(&name), &server, failure.timed_out, false);
        assert!(
            manager_guard().servers.contains_key(&project_key(&name)),
            "a protocol error does not evict"
        );
        manager_guard().servers.remove(&project_key(&name));
        stop_and_reap(&server);
    }

    /// A literal zero guard fails before any request frame is sent: a short
    /// positive timeout is never misread as zero after preemption (F644).
    #[test]
    fn a_zero_guard_fails_without_sending_a_request_frame() {
        let _manager = manager_test_lock();
        let name = format!("hp-zero-guard-{}", uuid::Uuid::new_v4());
        let (server, _replies, frames) = fake_server(&name);
        let failure = lock_server(&server)
            .request_with_timeout(
                "textDocument/hover",
                &json!({}),
                Duration::ZERO,
                InterruptPolicy::hold(interrupt_epoch()),
            )
            .expect_err("a zero guard fails the request");
        assert!(failure.timed_out, "{}", failure.message);
        assert!(
            matches!(frames.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "the zero guard sent a request frame"
        );
        // A positive short guard still sends its frame before timing out.
        let short = lock_server(&server)
            .request_with_timeout(
                "textDocument/hover",
                &json!({}),
                Duration::from_millis(1),
                InterruptPolicy::hold(interrupt_epoch()),
            )
            .expect_err("a 1 ms guard fails the request");
        assert!(short.timed_out, "{}", short.message);
        let frame = frames.try_recv().expect("a positive short guard sends its frame");
        assert_eq!(frame["method"], "textDocument/hover");
    }

    /// A model-supplied extreme position clamps at the request edge (`i64::MIN`
    /// minus one and `i64::MAX` plus one previously overflowed in debug
    /// builds), and an extreme server range renders the rounded f64 value.
    #[test]
    fn extreme_positions_round_through_double_without_overflowing() {
        let (_, params) =
            request_for("hover", "file:///x", &json!({"line": i64::MIN, "character": i64::MAX}))
                .expect("a request");
        assert_eq!(params["position"]["line"], i64::MIN);
        assert_eq!(params["position"]["character"], i64::MAX - 1);
        let location = json!({
            "uri": "file:///x",
            "range": {"start": {"line": i64::MAX, "character": i64::MAX}},
        });
        let label = location_label(&location, None).expect("valid location");
        assert!(label.ends_with(":9223372036854776000:9223372036854776000"), "{label}");
    }

    /// Every formatter that adds one to a server-supplied position routes the
    /// number through `f64` like JSC: an extreme range renders the rounded
    /// double value and never panics in an unchecked add.
    #[test]
    fn reference_lines_round_extreme_positions_at_both_ends() {
        let cwd = Path::new("/work");
        let references = json!([
            {"uri": "file:///work/a.rs", "range": {"start": {"line": i64::MAX, "character": i64::MAX}}},
            {"uri": "file:///work/a.rs", "range": {"start": {"line": i64::MIN, "character": i64::MIN}}},
        ]);
        assert_eq!(
            format_references(Some(&references), Some(cwd)).expect("valid formatting"),
            "Found 2 references across 1 files:\n\na.rs:\n  Line 9223372036854776000:9223372036854776000\n  Line -9223372036854776000:-9223372036854776000"
        );
    }

    #[test]
    fn hover_positions_round_extreme_positions_at_both_ends() {
        let cwd = Path::new("/work");
        let at = |line: i64, character: i64| json!({"contents": "x", "range": {"start": {"line": line, "character": character}}});
        assert_eq!(
            format_hover(Some(&at(i64::MAX, i64::MAX)), Some(cwd))
                .expect("valid formatting")
                .expect("hover text"),
            "Hover info at 9223372036854776000:9223372036854776000:\n\nx"
        );
        assert_eq!(
            format_hover(Some(&at(i64::MIN, i64::MIN)), Some(cwd))
                .expect("valid formatting")
                .expect("hover text"),
            "Hover info at -9223372036854776000:-9223372036854776000:\n\nx"
        );
    }

    #[test]
    fn document_symbol_lines_round_extreme_positions_at_both_ends() {
        let cwd = Path::new("/work");
        for (line, shown) in [(i64::MAX, "9223372036854776000"), (i64::MIN, "-9223372036854776000")]
        {
            let tree = json!([
                {"name": "run", "kind": 12, "range": {"start": {"line": line}}}
            ]);
            assert_eq!(
                format_document_symbols(Some(&tree), Some(cwd)).expect("valid formatting"),
                format!("Document symbols:\nrun (Function) - Line {shown}")
            );
        }
    }

    #[test]
    fn workspace_symbol_lines_round_extreme_positions_at_both_ends() {
        let cwd = Path::new("/work");
        for (line, shown) in [(i64::MAX, "9223372036854776000"), (i64::MIN, "-9223372036854776000")]
        {
            let symbols = json!([
                {"name": "run", "kind": 12, "location": {"uri": "file:///work/a.rs", "range": {"start": {"line": line}}}}
            ]);
            assert_eq!(
                format_workspace_symbols(Some(&symbols), Some(cwd)).expect("valid formatting"),
                format!("Found 1 symbol in workspace:\n\na.rs:\n  run (Function) - Line {shown}")
            );
        }
    }

    #[test]
    fn call_hierarchy_labels_round_extreme_positions_at_both_ends() {
        let cwd = Path::new("/work");
        for (line, shown) in [(i64::MAX, "9223372036854776000"), (i64::MIN, "-9223372036854776000")]
        {
            let item = json!({
                "name": "run",
                "kind": 12,
                "uri": "file:///work/a.rs",
                "range": {"start": {"line": line}},
            });
            assert_eq!(
                call_hierarchy_label(&item, Some(cwd)).expect("valid formatting"),
                format!("run (Function) - a.rs:{shown}")
            );
        }
    }

    #[test]
    fn call_hierarchy_ranges_round_extreme_positions_at_both_ends() {
        for (line, character, shown) in [
            (i64::MAX, i64::MAX, "9223372036854776000:9223372036854776000"),
            (i64::MIN, i64::MIN, "-9223372036854776000:-9223372036854776000"),
        ] {
            let item = json!({
                "fromRanges": [{"start": {"line": line, "character": character}}]
            });
            assert_eq!(from_ranges(&item), shown);
        }
    }

    #[test]
    fn incoming_call_lines_round_extreme_positions_at_both_ends() {
        let cwd = Path::new("/work");
        for (line, character, line_at, places) in [
            (i64::MAX, i64::MAX, "9223372036854776000", "9223372036854776000:9223372036854776000"),
            (
                i64::MIN,
                i64::MIN,
                "-9223372036854776000",
                "-9223372036854776000:-9223372036854776000",
            ),
        ] {
            let calls = json!([{
                "from": {
                    "name": "main",
                    "kind": 12,
                    "uri": "file:///work/main.rs",
                    "range": {"start": {"line": line}},
                },
                "fromRanges": [{"start": {"line": line, "character": character}}],
            }]);
            assert_eq!(
                format_incoming_calls(Some(&calls), Some(cwd)).expect("valid formatting"),
                format!(
                    "Found 1 incoming call:\n\nmain.rs:\n  main (Function) - Line {line_at} [calls at: {places}]"
                )
            );
        }
    }

    #[test]
    fn outgoing_call_lines_round_extreme_positions_at_both_ends() {
        let cwd = Path::new("/work");
        for (line, character, line_at, places) in [
            (i64::MAX, i64::MAX, "9223372036854776000", "9223372036854776000:9223372036854776000"),
            (
                i64::MIN,
                i64::MIN,
                "-9223372036854776000",
                "-9223372036854776000:-9223372036854776000",
            ),
        ] {
            let calls = json!([{
                "to": {
                    "name": "helper",
                    "kind": 12,
                    "uri": "file:///work/out.rs",
                    "range": {"start": {"line": line}},
                },
                "fromRanges": [{"start": {"line": line, "character": character}}],
            }]);
            assert_eq!(
                format_outgoing_calls(Some(&calls), Some(cwd)).expect("valid formatting"),
                format!(
                    "Found 1 outgoing call:\n\nout.rs:\n  helper (Function) - Line {line_at} [called from: {places}]"
                )
            );
        }
    }

    /// The reply queue is bounded like the MCP client's: unknown-id replies
    /// from an idle session backpressure the server instead of growing the
    /// process without limit. The flood writes more frames than the bound,
    /// so the unbounded channel this replaced would have queued them all.
    #[test]
    fn the_lsp_reply_queue_is_bounded() {
        // The send counters are process-global; every test that starts a
        // server shares this lock so a parallel run cannot skew them.
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-bound-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("dir");
        let script = root.join("flood.mjs");
        std::fs::write(
            &script,
            r#"const frames = 1029;
for (let i = 0; i < frames; i++) {
  const body = JSON.stringify({ jsonrpc: "2.0", id: 10000 + i, result: {} });
  process.stdout.write(`Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`);
}
setTimeout(() => {}, 10000);
"#,
        )
        .expect("script");
        let mut child = std::process::Command::new("node")
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("flood process");
        let stdout = child.stdout.take().expect("stdout");
        let stdin = child.stdin.take().expect("stdin");
        let pid = child.id();
        let child = std::sync::Arc::new(Mutex::new(child));
        LSP_SENDS_ATTEMPTED.store(0, std::sync::atomic::Ordering::SeqCst);
        LSP_SENDS_COMPLETED.store(0, std::sync::atomic::Ordering::SeqCst);
        let dead = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let crash = std::sync::Arc::new(CrashSignal::default());
        let (_writer, messages) = spawn_io(stdout, stdin, None, dead, crash, child.clone(), pid);
        // The reader drains the pipe and stops at the bound, blocking on the
        // next frame. A drained-queue count could not see the bound (draining
        // frees slots), so the counters prove the block. Poll to the blocked
        // state rather than sleeping a fixed window: a loaded machine can
        // take longer, and a longer window only delays a true failure.
        let bound_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while (LSP_SENDS_COMPLETED.load(std::sync::atomic::Ordering::SeqCst) < MAX_LSP_EVENTS
            || LSP_SENDS_ATTEMPTED.load(std::sync::atomic::Ordering::SeqCst) <= MAX_LSP_EVENTS)
            && std::time::Instant::now() < bound_deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            LSP_SENDS_COMPLETED.load(std::sync::atomic::Ordering::SeqCst),
            MAX_LSP_EVENTS,
            "the reader sent exactly the bound"
        );
        assert_eq!(
            LSP_SENDS_ATTEMPTED.load(std::sync::atomic::Ordering::SeqCst),
            MAX_LSP_EVENTS + 1,
            "the send past the bound is blocked"
        );
        // Consuming one message releases the blocked send.
        assert!(
            messages.recv_timeout(std::time::Duration::from_secs(2)).is_ok(),
            "the queued frames are readable"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while LSP_SENDS_COMPLETED.load(std::sync::atomic::Ordering::SeqCst) == MAX_LSP_EVENTS
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            LSP_SENDS_COMPLETED.load(std::sync::atomic::Ordering::SeqCst) > MAX_LSP_EVENTS,
            "a freed slot releases the blocked send"
        );
        {
            let mut child = lock_child(&child);
            let _ = child.kill();
            let _ = child.wait();
        }
        std::fs::remove_dir_all(root).ok();
    }

    /// A second stop after the reap is a no-op: it sends no shutdown or exit
    /// and never signals the freed pid's group (the teardown drain can reach
    /// it after a worker's stop was cut short at its bound).
    #[test]
    fn a_second_lsp_shutdown_is_a_no_op() {
        // The interrupt tests bump the process-global epoch; share their lock
        // so a stop's own request is never abandoned by one.
        let _manager = manager_test_lock();
        let child = std::process::Command::new("true").spawn().expect("a helper process");
        let pid = child.id();
        let (writer, writer_rx) = std::sync::mpsc::channel();
        let (_replies, messages) = std::sync::mpsc::channel();
        let mut server = Server {
            child: std::sync::Arc::new(Mutex::new(child)),
            pid,
            writer,
            requests: std::sync::Arc::new(Mutex::new(Requests { messages, next_id: 0 })),
            dead: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            crash: std::sync::Arc::new(CrashSignal::default()),
            documents: HashMap::new(),
            order: std::collections::VecDeque::new(),
            config: ServerConfig {
                scope: ConfigScope::Project,
                name: "hp-shutdown-twice".to_owned(),
                command: "true".to_owned(),
                args: Vec::new(),
                env: Vec::new(),
                languages: Vec::new(),
                workspace_folder: None,
                initialization_options: Value::Null,
                settings: None,
                startup_timeout: None,
                shutdown_timeout: Some(Duration::from_millis(1)),
                restart_on_crash: None,
                max_restarts: None,
            },
            state: ServerState::Running,
            initialized: true,
            crashes: 0,
            max_reported: false,
            last_error: None,
            crash_recorded: false,
        };
        server.shutdown();
        assert_eq!(server.pid, 0, "the first stop reaped the leader");
        let mut frames = Vec::new();
        while let Ok(frame) = writer_rx.try_recv() {
            frames.push(frame);
        }
        let methods: Vec<&str> =
            frames.iter().filter_map(|frame| frame["method"].as_str()).collect();
        assert_eq!(
            methods,
            vec!["shutdown", "exit"],
            "the first stop asks the server to shut down, then exits it"
        );
        server.shutdown();
        assert!(writer_rx.try_recv().is_err(), "the second stop sends nothing to the server");
        assert_eq!(server.pid, 0);
    }

    /// The reference's stop sequence omits the `params` member on both the
    /// `shutdown` request and the `exit` notification (measured 2026-12-26,
    /// F645); an explicit `"params": null` diverges.
    #[test]
    fn the_lsp_shutdown_and_exit_frames_omit_params() {
        let _manager = manager_test_lock();
        let name = format!("hp-lsp-stop-frames-{}", uuid::Uuid::new_v4());
        let (server, _replies, frames) = fake_server(&name);
        lock_server(&server).shutdown();
        let mut written = Vec::new();
        while let Ok(frame) = frames.try_recv() {
            written.push(frame);
        }
        let methods: Vec<&str> =
            written.iter().filter_map(|frame| frame["method"].as_str()).collect();
        assert_eq!(methods, vec!["shutdown", "exit"], "the stop frames: {written:?}");
        for frame in &written {
            assert!(frame.get("params").is_none(), "a stop frame carries params: {frame}");
        }
    }

    /// A server whose I/O is a pair of channels and whose child is `true`;
    /// the writer's receiver is returned so the caller can keep the writer
    /// alive (a dropped receiver fails the send before any timeout).
    fn fake_server(
        name: &str,
    ) -> (
        std::sync::Arc<Mutex<Server>>,
        std::sync::mpsc::Sender<Value>,
        std::sync::mpsc::Receiver<Value>,
    ) {
        let child = std::process::Command::new("true").spawn().expect("a helper process");
        let pid = child.id();
        let (writer, writer_rx) = std::sync::mpsc::channel();
        let (replies, messages) = std::sync::mpsc::channel();
        let server = std::sync::Arc::new(Mutex::new(Server {
            child: std::sync::Arc::new(Mutex::new(child)),
            pid,
            writer,
            requests: std::sync::Arc::new(Mutex::new(Requests { messages, next_id: 0 })),
            dead: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            crash: std::sync::Arc::new(CrashSignal::default()),
            documents: HashMap::new(),
            order: std::collections::VecDeque::new(),
            config: ServerConfig {
                scope: ConfigScope::Project,
                name: name.to_owned(),
                command: "true".to_owned(),
                args: Vec::new(),
                env: Vec::new(),
                languages: Vec::new(),
                workspace_folder: None,
                initialization_options: Value::Null,
                settings: None,
                startup_timeout: None,
                shutdown_timeout: Some(Duration::from_millis(1)),
                restart_on_crash: None,
                max_restarts: None,
            },
            state: ServerState::Running,
            initialized: true,
            crashes: 0,
            max_reported: false,
            last_error: None,
            crash_recorded: false,
        }));
        (server, replies, writer_rx)
    }

    /// Writes a project-scope `lsp.json` whose single `srv` server handles
    /// `.rs` files, so the real operation path reaches a channel-backed
    /// server.
    fn install_operation_config(root: &Path) {
        let dir = root.join(".claude");
        std::fs::create_dir_all(&dir).expect("config dir");
        std::fs::write(
            dir.join("lsp.json"),
            r#"{"srv":{"command":"true","extensionToLanguage":{".rs":"rust"}}}"#,
        )
        .expect("lsp config");
    }

    /// The project config `install_operation_config` writes, as the
    /// operation path resolves it for a `.rs` file.
    fn operation_config(root: &Path) -> ServerConfig {
        let host = MockHost::new(root);
        config_for(Path::new("x.rs"), &server_configs(&host)).expect("the fixture server config")
    }

    /// [`fake_server`] whose stored config is `config`, so the registry's
    /// identity check accepts it as that config's live server.
    fn fake_server_for(
        config: &ServerConfig,
    ) -> (
        std::sync::Arc<Mutex<Server>>,
        std::sync::mpsc::Sender<Value>,
        std::sync::mpsc::Receiver<Value>,
    ) {
        let (server, replies, frames) = fake_server(&config.name);
        lock_server(&server).config = config.clone();
        (server, replies, frames)
    }

    /// A minimal LSP server that records its own pid and every opened
    /// document's language id to the log path in its first argument, and
    /// answers initialize, hover and shutdown so a real operation completes.
    fn write_recording_lsp_script(dir: &Path) -> PathBuf {
        let script = dir.join("recording-lsp.mjs");
        std::fs::write(
            &script,
            r#"import fs from "node:fs";
const log = process.argv[2];
function record(entry) {
  fs.appendFileSync(log, JSON.stringify({ pid: process.pid, ...entry }) + "\n");
}
record({ event: "start" });
let buffer = Buffer.alloc(0);
function send(message) {
  const body = Buffer.from(JSON.stringify(message));
  process.stdout.write("Content-Length: " + body.length + "\r\n\r\n");
  process.stdout.write(body);
}
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  for (;;) {
    const at = buffer.indexOf("\r\n\r\n");
    if (at < 0) return;
    const length = /Content-Length: (\d+)/i.exec(buffer.subarray(0, at).toString());
    if (!length) return;
    const size = Number(length[1]);
    if (buffer.length < at + 4 + size) return;
    const message = JSON.parse(buffer.subarray(at + 4, at + 4 + size).toString());
    buffer = buffer.subarray(at + 4 + size);
    if (message.method === "initialize") {
      record({
        event: "initialize",
        rootUri: message.params.rootUri,
        rootPath: message.params.rootPath,
        workspaceFolders: message.params.workspaceFolders,
      });
      send({ jsonrpc: "2.0", id: message.id, result: { capabilities: {} } });
    } else if (message.method === "textDocument/didOpen") {
      record({ method: message.method, languageId: message.params.textDocument.languageId });
    } else if (message.method === "shutdown") {
      send({ jsonrpc: "2.0", id: message.id, result: null });
    } else if (message.method === "exit") {
      process.exit(0);
    } else if (message.id !== undefined) {
      send({ jsonrpc: "2.0", id: message.id, result: { contents: "ok" } });
    }
  }
});
"#,
        )
        .expect("recording LSP server");
        script
    }

    /// An executable wrapper that starts the recording server with one log.
    /// Changing which wrapper a config names changes the configured command.
    fn write_lsp_wrapper(path: &Path, script: &Path, log: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            path,
            format!("#!/bin/sh\nexec node \"{}\" \"{}\"\n", script.display(), log.display()),
        )
        .expect("wrapper script");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("executable wrapper");
    }

    fn read_json_log(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// Runs one call through validate then execute on `host`, the two steps
    /// the connector's gate sits between.
    fn run_operation(host: &dyn LspHost, input: &Value) -> NativeOutcome {
        match validate(input, host) {
            Ok(validated) => execute(input, &validated, host),
            Err(invalid) => NativeOutcome::Invalid(invalid),
        }
    }

    /// The text an outcome renders as a result: the answered blocks' text or
    /// the interrupt message.
    fn outcome_text(outcome: NativeOutcome) -> String {
        match outcome {
            NativeOutcome::Answered(result) => result.text(),
            NativeOutcome::Interrupted { message, .. } => message,
            other @ NativeOutcome::Invalid(_) => {
                panic!("the LSP answer is a successful result, got {other:?}")
            }
        }
    }

    /// Stops every server the registry holds, for tests that started real
    /// server processes and must not leak them into later tests.
    fn stop_registered_servers() {
        let servers: Vec<std::sync::Arc<Mutex<Server>>> = {
            let mut manager = manager_guard();
            manager.servers.drain().map(|(_, server)| server).collect()
        };
        for server in servers {
            stop_and_reap(&server);
        }
    }

    /// The real operation path evicts a server once a request times out: the
    /// guard is injected and `execute` drives a channel-backed server, so the
    /// call site itself is bound (replacing the recovery call with a bare
    /// `format!` leaves the registry entry behind and fails here).
    #[test]
    fn the_operation_path_evicts_a_timed_out_server() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-exec-timeout-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let host = MockHost::new(&root);
        let name = "srv".to_owned();
        let (server, _replies, _writer) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_millis(5))));
        let input = json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
        let validated = validate(&input, &host).expect("the file validates");
        let executed = execute(&input, &validated, &host);
        TEST_REQUEST_GUARD.with(|cell| cell.set(None));
        let NativeOutcome::Answered(result) = executed else {
            panic!("the LSP answer is a successful result, got {executed:?}");
        };
        let text = result.text();
        assert!(
            text.contains("Error performing hover: LSP request 'textDocument/hover' timed out"),
            "{text}"
        );
        assert!(
            !manager_guard().servers.contains_key(&project_key(&name)),
            "the timed-out server was evicted by the operation path"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The operation path from a real guard expiry to eviction: the recovery
    /// helper evicts a timed-out server and answers the reference's
    /// sentence. A mutation that stops consulting the typed flag leaves the
    /// server registered and fails here.
    #[test]
    fn a_real_timeout_drives_the_eviction_and_sentence() {
        let _manager = manager_test_lock();
        let name = format!("hp-recover-{}", uuid::Uuid::new_v4());
        let (server, _replies, _writer_rx) = fake_server(&name);
        manager_guard().servers.insert(project_key(&name), server.clone());
        let failure = lock_server(&server)
            .request_with_timeout(
                "textDocument/hover",
                &json!({}),
                Duration::from_millis(1),
                InterruptPolicy::hold(interrupt_epoch()),
            )
            .expect_err("no reply arrives");
        let message = recover_failed_operation(
            &project_key(&name),
            &server,
            false,
            "goToDefinition",
            &failure,
        );
        assert!(
            message.starts_with(
                "Error performing goToDefinition: LSP request 'textDocument/hover' timed out"
            ),
            "{message}"
        );
        assert!(
            !manager_guard().servers.contains_key(&project_key(&name)),
            "the timed-out server left the registry through the operation path"
        );
    }

    /// A settled operation failure that sees a turn interrupt is not turned
    /// into Interrupted: the interrupt conversion belongs to startup
    /// failures, so a dead server is still evicted and its own sentence is
    /// reported (F644).
    #[test]
    fn a_settled_failure_after_an_interrupt_still_recovers_and_evicts() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-boundary-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let name = "srv".to_owned();
        let config = operation_config(&root);
        let (server, _replies, _frames) = fake_server_for(&config);
        {
            let mut server = lock_server(&server);
            server.initialized = false;
            server.dead.store(true, std::sync::atomic::Ordering::SeqCst);
            server.crash.classified.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        manager_guard().servers.insert(project_key(&name), server.clone());
        let input = json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
        let validating = MockHost::new(&root);
        let validated = validate(&input, &validating).expect("the file validates");
        let (host, entered_rx, release_tx) = PausingHost::new(&root);
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_secs(2))));
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("execute sampled its baseline");
        interrupt(&scope);
        let _ = release_tx.send(());
        let outcome = call.join().expect("the call thread");
        let text = outcome_text(outcome);
        assert!(text.contains("Cannot send request to LSP server 'srv'"), "{text}");
        assert!(
            !manager_guard().servers.contains_key(&project_key(&name)),
            "the dead server was not evicted after the operation failure"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// An interrupt that lands on a pending hover holds the denial until the
    /// guard expires, and the expired guard's timeout classification still
    /// evicts the hung server before the interrupted outcome is returned
    /// (F644).
    #[test]
    fn an_interrupted_pending_request_evicts_the_server_when_the_guard_expires() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-interrupt-expire-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let name = "srv".to_owned();
        let (server, _replies, frames) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        let scope = InterruptScope::new();
        let call_root = root.clone();
        let turn_scope = scope.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_millis(150))));
            let host = MockHost::new(&call_root);
            let input =
                json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match frames.try_recv() {
                Ok(frame) if frame["method"] == "textDocument/hover" => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(Instant::now() < deadline, "the request was never written");
            std::thread::sleep(Duration::from_millis(5));
        }
        interrupt(&scope);
        let outcome = call.join().expect("the call thread");
        let NativeOutcome::Interrupted { message, .. } = outcome else {
            panic!("expected an interrupted outcome, got {outcome:?}");
        };
        assert!(message.contains("doesn't want to proceed"), "{message}");
        assert!(
            !manager_guard().servers.contains_key(&project_key(&name)),
            "the timed-out server stayed registered behind the interrupt"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// An interrupt on a pending hover whose connection died reports the
    /// interruption and still evicts the dead server from the registry
    /// (F644).
    #[test]
    fn an_interrupted_dead_server_is_evicted() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-interrupt-dead-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let name = "srv".to_owned();
        let (server, _replies, frames) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        let scope = InterruptScope::new();
        let call_root = root.clone();
        let turn_scope = scope.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_secs(2))));
            let host = MockHost::new(&call_root);
            let input =
                json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match frames.try_recv() {
                Ok(frame) if frame["method"] == "textDocument/hover" => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(Instant::now() < deadline, "the request was never written");
            std::thread::sleep(Duration::from_millis(5));
        }
        interrupt(&scope);
        std::thread::sleep(Duration::from_millis(20));
        lock_server(&server).dead.store(true, std::sync::atomic::Ordering::SeqCst);
        let outcome = call.join().expect("the call thread");
        let NativeOutcome::Interrupted { message, .. } = outcome else {
            panic!("expected an interrupted outcome, got {outcome:?}");
        };
        assert!(message.contains("doesn't want to proceed"), "{message}");
        assert!(
            !manager_guard().servers.contains_key(&project_key(&name)),
            "the dead server stayed registered behind the interrupt"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A turn interrupt that cancels the recovery wait on the server's lock
    /// still evicts the server when the settled operation failure had timed
    /// out (F644).
    #[test]
    fn an_interrupted_recovery_lock_wait_still_evicts_a_timed_out_server() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-recovery-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let name = "srv".to_owned();
        let (server, _replies, frames) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        let scope = InterruptScope::new();
        let call_root = root.clone();
        let turn_scope = scope.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_millis(200))));
            let host = MockHost::new(&call_root);
            let input =
                json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match frames.try_recv() {
                Ok(frame) if frame["method"] == "textDocument/hover" => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(Instant::now() < deadline, "the request was never written");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Hold the server lock from the moment the exchange is pending, so
        // the guard expires first and the recovery lock wait contends.
        let held = server.clone();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _guard = lock_server(&held);
            let _ = held_tx.send(());
            let _ = release_rx.recv();
        });
        held_rx.recv_timeout(Duration::from_secs(2)).expect("the server lock is held");
        // The request guard is 200 ms; 400 ms leaves the guard expired and
        // the recovery wait parked on the held lock before the interrupt.
        std::thread::sleep(Duration::from_millis(400));
        interrupt(&scope);
        // The recovery wait cancels within a slice and evicts the registry
        // entry before its stop blocks on the held server lock.
        let deadline = Instant::now() + Duration::from_secs(2);
        while manager_guard().servers.contains_key(&project_key(&name)) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let evicted = !manager_guard().servers.contains_key(&project_key(&name));
        let _ = release_tx.send(());
        holder.join().expect("the holder thread");
        let outcome = call.join().expect("the call thread");
        let NativeOutcome::Interrupted { message, .. } = outcome else {
            panic!("expected an interrupted outcome, got {outcome:?}");
        };
        assert!(message.contains("doesn't want to proceed"), "{message}");
        assert!(evicted, "the interrupted recovery wait skipped evicting the timed-out server");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A caller that times out waiting for the reply queue answers the guard
    /// sentence but does not evict the healthy server that held it (F644).
    #[test]
    fn a_queue_wait_timeout_does_not_evict_the_server() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-queue-timeout-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let host = MockHost::new(&root);
        let name = "srv".to_owned();
        let (server, _replies, frames) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        let requests = {
            let server = lock_server(&server);
            server.requests.clone()
        };
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _guard = requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = held_tx.send(());
            let _ = release_rx.recv();
        });
        held_rx.recv_timeout(Duration::from_secs(2)).expect("the queue is held");
        TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_millis(150))));
        let input = json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
        let validated = validate(&input, &host).expect("the file validates");
        let started = Instant::now();
        let outcome = execute(&input, &validated, &host);
        TEST_REQUEST_GUARD.with(|cell| cell.set(None));
        let elapsed = started.elapsed();
        let text = outcome_text(outcome);
        assert!(text.contains("timed out for server 'srv'"), "{text}");
        assert!(elapsed < Duration::from_secs(1), "the queued call waited {elapsed:?}");
        assert!(
            manager_guard().servers.contains_key(&project_key(&name)),
            "a queue-wait timeout evicted the healthy server"
        );
        let mut hover_sent = false;
        while let Ok(frame) = frames.try_recv() {
            if frame["method"] == "textDocument/hover" {
                hover_sent = true;
            }
        }
        assert!(!hover_sent, "the queue-wait timeout still sent its request frame");
        let _ = release_tx.send(());
        holder.join().expect("the holder thread");
        manager_guard().servers.remove(&project_key(&name));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Each call-hierarchy exchange gets its own full guard once it holds the
    /// reply queue, so a slow first exchange does not shorten the second to a
    /// timeout that evicts the healthy server (F644).
    #[test]
    fn a_call_hierarchy_second_exchange_gets_a_fresh_guard() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-hierarchy-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let name = "srv".to_owned();
        let (server, replies, frames) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        let call_root = root.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_millis(2000))));
            let host = MockHost::new(&call_root);
            let input = json!({"operation": "incomingCalls", "filePath": "x.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = execute(&input, &validated, &host);
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        let wait_frame = |method: &str| loop {
            match frames.recv_timeout(Duration::from_secs(5)) {
                Ok(frame) if frame["method"] == method => break frame,
                Ok(_) => {}
                Err(error) => panic!("the {method} frame never arrived: {error:?}"),
            }
        };
        let _open = wait_frame("textDocument/didOpen");
        let first = wait_frame("textDocument/prepareCallHierarchy");
        std::thread::sleep(Duration::from_millis(1100));
        replies
            .send(json!({"jsonrpc": "2.0", "id": first["id"], "result": [{"name": "f"}]}))
            .expect("the prepareCallHierarchy reply");
        let second = wait_frame("callHierarchy/incomingCalls");
        std::thread::sleep(Duration::from_millis(1000));
        let _ = replies.send(json!({"jsonrpc": "2.0", "id": second["id"], "result": []}));
        let outcome = call.join().expect("the call thread");
        let text = outcome_text(outcome);
        assert!(!text.contains("timed out"), "the second exchange timed out: {text}");
        assert!(
            manager_guard().servers.contains_key(&project_key(&name)),
            "the healthy server was evicted after the second exchange"
        );
        manager_guard().servers.remove(&project_key(&name));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Starts one real operation against a channel-backed server and waits
    /// until its request frame is written, so the caller knows the request is
    /// parked on the server's silent reply queue.
    fn start_parked_operation(
        scope: &std::sync::Arc<InterruptScope>,
        root: &Path,
        frames: &std::sync::mpsc::Receiver<Value>,
    ) -> std::thread::JoinHandle<NativeOutcome> {
        let call_root = root.to_path_buf();
        let turn_scope = scope.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_secs(2))));
            let host = MockHost::new(&call_root);
            let input =
                json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match frames.try_recv() {
                Ok(frame) if frame["method"] == "textDocument/hover" => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(Instant::now() < deadline, "the request was never written");
            std::thread::sleep(Duration::from_millis(5));
        }
        call
    }

    /// A file sync holds the server only briefly: a request parked on a
    /// silent server must not make a Write or Edit wait for its guard.
    #[test]
    fn a_file_sync_does_not_wait_on_a_pending_request() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-sync-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        let path = root.join("x.rs");
        std::fs::write(&path, "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let host = MockHost::new(&root);
        let name = "srv".to_owned();
        let (server, _replies, frames) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        let request = start_parked_operation(&InterruptScope::new(), &root, &frames);
        let started = Instant::now();
        did_change(&path, "fn main() { changed }\n", &host).expect("the document syncs");
        let elapsed = started.elapsed();
        // The parked request's guard is 2 s; 1.5 s still catches a sync that
        // waited it out, and leaves room for scheduling delay.
        assert!(
            elapsed < Duration::from_millis(1500),
            "the file sync waited on the pending request for {elapsed:?}"
        );
        // Release the parked request so the test can join it.
        lock_server(&server).dead.store(true, std::sync::atomic::Ordering::SeqCst);
        request.join().expect("the request thread");
        manager_guard().servers.remove(&project_key(&name));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A file sync cancelled while another call holds the server lock left
    /// the server's open document stale; the next operation refreshes it
    /// from disk before answering (F644).
    #[test]
    fn a_cancelled_file_sync_refreshes_the_document_before_the_next_operation() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-sync-stale-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        install_operation_config(&root);
        let host = MockHost::new(&root);
        let path = resolve_path("x.rs", host.cwd());
        std::fs::write(&path, "fn main() {}\n").expect("source file");
        let name = "srv".to_owned();
        let config = operation_config(&root);
        let (server, replies, frames) = fake_server_for(&config);
        lock_server(&server)
            .open_file(&path, "fn old() {}\n")
            .expect("the pre-write document opens");
        while frames.try_recv().is_ok() {}
        manager_guard().servers.insert(project_key(&name), server.clone());
        // Hold the server lock while the write sync waits; the turn interrupt
        // cancels the sync before it reaches the server.
        let held = server.clone();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _guard = lock_server(&held);
            let _ = held_tx.send(());
            let _ = release_rx.recv();
        });
        held_rx.recv_timeout(Duration::from_secs(2)).expect("the server lock is held");
        // The write already reached the disk; only the server sync is queued.
        std::fs::write(&path, "fn new() {}\n").expect("the file write");
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let call_root = root.clone();
        let sync = std::thread::spawn(move || {
            let host = MockHost::new(&call_root);
            with_scope(&turn_scope, || did_change(&path, "fn new() {}\n", &host))
        });
        std::thread::sleep(Duration::from_millis(150));
        interrupt(&scope);
        let failure =
            sync.join().expect("the sync thread").expect_err("the interrupt cancels the sync");
        assert!(failure.contains("doesn't want to proceed"), "{failure}");
        let _ = release_tx.send(());
        holder.join().expect("the holder thread");
        assert!(
            matches!(frames.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "the cancelled sync sent a notification"
        );
        // The next hover refreshes the open document from disk: the
        // didChange frame carries the written text before the hover request.
        replies
            .send(json!({"jsonrpc": "2.0", "id": 1, "result": {"contents": "ok"}}))
            .expect("the hover reply");
        let input = json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
        let validated = validate(&input, &host).expect("the file validates");
        let outcome = execute(&input, &validated, &host);
        let text = outcome_text(outcome);
        assert!(!text.contains("Error performing"), "{text}");
        let mut refreshed = false;
        let mut hovered = false;
        while let Ok(frame) = frames.try_recv() {
            match frame["method"].as_str() {
                Some("textDocument/didChange") => {
                    refreshed = true;
                    assert_eq!(frame["params"]["contentChanges"][0]["text"], "fn new() {}\n");
                }
                Some("textDocument/hover") => hovered = true,
                _ => {}
            }
        }
        assert!(refreshed, "the next operation used the stale open document");
        assert!(hovered, "the hover request was not sent after the refresh");
        manager_guard().servers.remove(&project_key(&name));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A file sync's wait on the server's own lock cancels promptly on the
    /// caller's turn interrupt instead of parking behind the holder, driven
    /// through `did_change`'s own baseline, acquire and policy hand-off
    /// (F644).
    #[test]
    fn a_file_sync_server_lock_wait_cancels_on_the_turn_interrupt() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-sync-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        install_operation_config(&root);
        let host = MockHost::new(&root);
        let name = "srv".to_owned();
        let config = operation_config(&root);
        let (server, _replies, frames) = fake_server_for(&config);
        manager_guard().servers.insert(project_key(&name), server.clone());
        let path = resolve_path("x.rs", host.cwd());
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let held = server.clone();
        let holder = std::thread::spawn(move || {
            let _guard = lock_server(&held);
            let _ = held_tx.send(());
            let _ = release_rx.recv();
        });
        held_rx.recv_timeout(Duration::from_secs(2)).expect("the server lock is held");
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let call_root = root.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let host = MockHost::new(&call_root);
            with_scope(&turn_scope, || {
                let _ = started_tx.send(());
                did_change(&path, "fn changed() {}\n", &host)
            })
        });
        started_rx.recv_timeout(Duration::from_secs(2)).expect("the sync started");
        std::thread::sleep(Duration::from_millis(150));
        let started = Instant::now();
        interrupt(&scope);
        let deadline = Instant::now() + Duration::from_millis(1500);
        while !waiter.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let finished = waiter.is_finished();
        let _ = release_tx.send(());
        holder.join().expect("the holder thread");
        let result = waiter.join().expect("the sync thread");
        assert!(finished, "the file sync's server-lock wait ignored the turn interrupt");
        let failure = result.expect_err("the turn interrupt refuses the queued file sync");
        assert!(failure.contains("doesn't want to proceed"), "{failure}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the queued file sync held {:?}",
            started.elapsed()
        );
        assert!(
            matches!(frames.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "the cancelled file sync sent a notification"
        );
        manager_guard().servers.remove(&project_key(&name));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Measured 2026-12-25 (F632/F633): a write to an open document always
    /// sends didChange (version + 1, full text, even unchanged text) then
    /// didSave; a write to an unopened served file sends didOpen at version 1
    /// with no didSave, and starts the server when none is running.
    #[test]
    fn a_file_write_syncs_open_and_unopened_documents() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-write-sync-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("x source");
        std::fs::write(root.join("other.rs"), "fn other() {}\n").expect("other source");
        std::fs::write(root.join("same.rs"), "fn same() {}\n").expect("same source");
        install_operation_config(&root);
        let host = MockHost::new(&root);
        let config = operation_config(&root);
        let (server, _replies, frames) = fake_server_for(&config);
        manager_guard().servers.insert(project_key("srv"), server.clone());
        let drain = |frames: &Receiver<Value>| {
            let mut sent = Vec::new();
            while let Ok(frame) = frames.try_recv() {
                sent.push(frame);
            }
            sent
        };
        let x = root.join("x.rs");
        did_change(&x, "fn written() {}\n", &host).expect("unopened write syncs");
        let sent = drain(&frames);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["method"], "textDocument/didOpen");
        assert_eq!(sent[0]["params"]["textDocument"]["version"], 1);
        assert_eq!(sent[0]["params"]["textDocument"]["text"], "fn written() {}\n");
        let uri = sent[0]["params"]["textDocument"]["uri"].clone();
        // A same-text write still sends didChange (version 2) then didSave.
        did_change(&x, "fn written() {}\n", &host).expect("unchanged write notifies");
        let sent = drain(&frames);
        let methods: Vec<&str> = sent.iter().filter_map(|frame| frame["method"].as_str()).collect();
        assert_eq!(methods, vec!["textDocument/didChange", "textDocument/didSave"], "{sent:?}");
        assert_eq!(sent[0]["params"]["textDocument"]["uri"], uri);
        assert_eq!(sent[0]["params"]["textDocument"]["version"], 2);
        assert_eq!(sent[0]["params"]["contentChanges"][0]["text"], "fn written() {}\n");
        // A changed write increments the version again.
        did_change(&x, "fn changed() {}\n", &host).expect("changed write syncs");
        let sent = drain(&frames);
        assert_eq!(sent[0]["method"], "textDocument/didChange");
        assert_eq!(sent[0]["params"]["textDocument"]["version"], 3);
        assert_eq!(sent[0]["params"]["contentChanges"][0]["text"], "fn changed() {}\n");
        assert_eq!(sent[1]["method"], "textDocument/didSave");
        // An unopened served file opens at version 1 with no didSave.
        let other = root.join("other.rs");
        did_change(&other, "fn other_written() {}\n", &host).expect("unopened file opens");
        let sent = drain(&frames);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["method"], "textDocument/didOpen");
        assert_eq!(sent[0]["params"]["textDocument"]["version"], 1);
        assert_eq!(sent[0]["params"]["textDocument"]["text"], "fn other_written() {}\n");
        // The same-text unopened write also opens at version 1.
        let same = root.join("same.rs");
        did_change(&same, "fn same() {}\n", &host).expect("same-text unopened write opens");
        let sent = drain(&frames);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["method"], "textDocument/didOpen");
        assert_eq!(sent[0]["params"]["textDocument"]["version"], 1);
        assert_eq!(sent[0]["params"]["textDocument"]["text"], "fn same() {}\n");
        manager_guard().servers.remove(&project_key("srv"));
        drop(frames);
        stop_and_reap(&server);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Measured 2026-12-25 (F633): a write to a served file starts the server
    /// when none is running and opens the document with the written text.
    #[test]
    fn a_file_write_starts_the_server_when_none_is_running() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-write-start-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let script = write_recording_lsp_script(&root);
        let log = root.join("server.log");
        std::fs::write(
            project.join(".claude/lsp.json"),
            json!({
                "srv": {
                    "command": "node",
                    "args": [script.to_string_lossy(), log.to_string_lossy()],
                    "extensionToLanguage": {".rs": "rust"},
                }
            })
            .to_string(),
        )
        .expect("lsp config");
        let source = project.join("x.rs");
        std::fs::write(&source, "fn main() {}\n").expect("source file");
        let host = MockHost::new(&project);
        did_change(&source, "fn written() {}\n", &host).expect("the write starts the server");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut entries = read_json_log(&log);
        while !entries.iter().any(|entry| entry["method"] == "textDocument/didOpen")
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
            entries = read_json_log(&log);
        }
        assert!(
            entries.iter().any(|entry| entry["event"] == "initialize"),
            "the server was initialized: {entries:?}"
        );
        let opened = entries
            .iter()
            .find(|entry| entry["method"] == "textDocument/didOpen")
            .expect("the written document opened");
        assert_eq!(opened["languageId"], "rust", "{opened}");
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    /// A file write whose server start fails after the turn interrupted
    /// reports the interruption, as the public interrupt docs state (F644).
    #[test]
    fn a_file_write_start_failing_after_an_interrupt_reports_the_interruption() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-write-interrupt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".claude")).expect("project config dir");
        let script = write_held_init_lsp_script(&root);
        let log = root.join("server.log");
        let release = root.join("release");
        std::fs::write(&log, "").expect("empty log");
        let server = json!({
            "command": "node",
            "args": [
                script.to_string_lossy(),
                log.to_string_lossy(),
                release.to_string_lossy(),
            ],
            "extensionToLanguage": {".rs": "rust"},
            "startupTimeout": 200,
            "shutdownTimeout": 100,
        });
        std::fs::write(root.join(".claude/lsp.json"), json!({"srv": server}).to_string())
            .expect("lsp config");
        let source = root.join("x.rs");
        std::fs::write(&source, "fn main() {}\n").expect("source file");
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let call_root = root.clone();
        let started = Instant::now();
        let call = std::thread::spawn(move || {
            let host = MockHost::new(&call_root);
            with_scope(&turn_scope, || did_change(&source, "fn written() {}\n", &host))
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&log).is_ok_and(|text| text.contains("\"initialize\"")) {
            assert!(Instant::now() < deadline, "the server was never spawned into initialize");
            std::thread::sleep(Duration::from_millis(5));
        }
        interrupt(&scope);
        let failure = call
            .join()
            .expect("the call thread")
            .expect_err("the startup fails after the interrupt");
        assert!(failure.contains("doesn't want to proceed"), "{failure}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the interrupted startup held {:?}",
            started.elapsed()
        );
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    /// A fake language server that logs each startup and exits its process on
    /// the first (or every) request after initialize, optionally answering a
    /// definition result instead.
    fn write_crash_lsp_script(dir: &Path) -> PathBuf {
        let script = dir.join("crash-lsp.mjs");
        std::fs::write(
            &script,
            r#"import fs from "node:fs";
const log = process.argv[2];
const mode = process.argv[3] ?? "normal";
fs.appendFileSync(log, JSON.stringify({ startup: true, pid: process.pid }) + "\n");
let crashed = false;
function send(message) {
  const body = Buffer.from(JSON.stringify(message));
  process.stdout.write("Content-Length: " + body.length + "\r\n\r\n");
  process.stdout.write(body);
}
function handle(message) {
  if (message.method === "initialize") {
    if (mode === "exit0-init") process.exit(0);
    return send({ jsonrpc: "2.0", id: message.id, result: { capabilities: { textDocumentSync: 1, definitionProvider: true } } });
  }
  if (message.method === "shutdown") {
    return send({ jsonrpc: "2.0", id: message.id, result: null });
  }
  if (message.method === "exit") {
    process.exit(0);
  }
  if (message.id !== undefined) {
    if (mode === "bad-frame") {
      process.stdout.write("banner output\r\n\r\n");
      return;
    }
    if (mode === "sigbus") process.kill(process.pid, "SIGBUS");
    if (mode === "exit0-request") process.exit(0);
    if (mode === "exit2") process.exit(2);
    if (mode === "exit-always") process.exit(1);
    if (mode === "exit-once" && !crashed) {
      crashed = true;
      process.exit(1);
    }
    if (message.method === "textDocument/definition") {
      const uri = message.params.textDocument.uri;
      send({ jsonrpc: "2.0", id: message.id, result: [{ uri, range: { start: { line: 0, character: 0 }, end: { line: 0, character: 1 } } }] });
      if (mode === "exit0-after") setTimeout(() => process.exit(0), 30);
      return;
    }
    return send({ jsonrpc: "2.0", id: message.id, result: null });
  }
}
let buffer = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  for (;;) {
    const headEnd = buffer.indexOf("\r\n\r\n");
    if (headEnd < 0) return;
    const head = buffer.subarray(0, headEnd).toString("latin1");
    const length = Number(head.match(/content-length:\s*(\d+)/i)?.[1] ?? 0);
    if (buffer.length < headEnd + 4 + length) return;
    const body = buffer.subarray(headEnd + 4, headEnd + 4 + length).toString("utf8");
    buffer = buffer.subarray(headEnd + 4 + length);
    handle(JSON.parse(body));
  }
});
"#,
        )
        .expect("crash LSP server script");
        script
    }

    fn startup_count(log: &Path) -> usize {
        read_json_log(log).iter().filter(|entry| entry["startup"] == true).count()
    }

    fn definition_text(outcome: NativeOutcome) -> String {
        match outcome {
            NativeOutcome::Answered(result) => result.text(),
            other => panic!("the LSP answer is a successful result, got {other:?}"),
        }
    }

    /// Measured 2026-12-25 (F631): restartOnCrash:false and maxRestarts
    /// govern an errored server; the crash and exceeded sentences name the
    /// server exactly as the reference does.
    #[test]
    fn crash_restart_policy_matches_the_reference() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-crash-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let script = write_crash_lsp_script(&root);
        std::fs::write(project.join("x.rs"), "fn main() {}\n").expect("source file");
        let run_case = |name: &str, fields: Value, mode: &str, calls: usize| {
            let log = root.join(format!("{name}.log"));
            let mut server = serde_json::Map::new();
            server.insert("command".to_owned(), json!("node"));
            server.insert(
                "args".to_owned(),
                json!([script.to_string_lossy(), log.to_string_lossy(), mode]),
            );
            server.insert("extensionToLanguage".to_owned(), json!({".rs": "rust"}));
            if let Some(fields) = fields.as_object() {
                for (key, value) in fields {
                    server.insert(key.clone(), value.clone());
                }
            }
            std::fs::write(
                project.join(".claude/lsp.json"),
                json!({"good": Value::Object(server)}).to_string(),
            )
            .expect("lsp config");
            let host = MockHost::new(&project);
            let input = json!({"operation": "goToDefinition", "filePath": "x.rs", "line": 1, "character": 1});
            let mut results = Vec::new();
            for _ in 0..calls {
                results.push(definition_text(run_operation(&host, &input)));
            }
            (results, startup_count(&log))
        };
        // restartOnCrash:false, crash-once, two calls: one startup, the
        // second call answers the crash sentence.
        let (results, startups) =
            run_case("restart-off", json!({"restartOnCrash": false}), "exit-once", 2);
        assert_eq!(startups, 1);
        assert!(
            results[0].contains(
                "Error performing goToDefinition: LSP request 'textDocument/definition' failed for server 'good': Pending response rejected since connection got disposed"
            ),
            "{}",
            results[0]
        );
        assert_eq!(
            results[1],
            "Error performing goToDefinition: LSP server good crashed with exit code 1"
        );
        // maxRestarts:0, crash-always, three calls: one startup, calls 2-3
        // answer the exceeded sentence with the last crash.
        let (results, startups) = run_case("max-zero", json!({"maxRestarts": 0}), "exit-always", 3);
        assert_eq!(startups, 1);
        let exceeded = "Error performing goToDefinition: LSP server 'good' exceeded max crash recovery attempts (0); last crash: LSP server good crashed with exit code 1";
        assert_eq!(results[1], exceeded);
        assert_eq!(results[2], exceeded);
        // Controls: default restart on exit-once (two startups; the new
        // process's first request crashes too, measured on the reference);
        // maxRestarts:1 restarts on each exit-always call.
        let (results, startups) = run_case("default-once", json!({}), "exit-once", 2);
        assert_eq!(startups, 2);
        assert!(results[1].contains("Pending response rejected"), "{}", results[1]);
        let (results, startups) = run_case("max-one", json!({"maxRestarts": 1}), "exit-always", 3);
        assert_eq!(startups, 3);
        assert!(results[2].contains("Pending response rejected"), "{}", results[2]);
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    fn write_init_failure_lsp_script(dir: &Path) -> PathBuf {
        let script = dir.join("init-fail-lsp.mjs");
        std::fs::write(
            &script,
            r#"import fs from "node:fs";
const log = process.argv[2];
const mode = process.argv[3];
fs.appendFileSync(log, JSON.stringify({ startup: true }) + "\n");
function send(message) {
  const body = Buffer.from(JSON.stringify(message));
  process.stdout.write("Content-Length: " + body.length + "\r\n\r\n");
  process.stdout.write(body);
}
function handle(message) {
  if (message.method === "initialize") {
    fs.appendFileSync(log, JSON.stringify({ method: "initialize" }) + "\n");
    if (mode === "garbage") {
      process.stdout.write("banner output\r\n\r\n");
      return;
    }
    if (mode === "init-error") {
      return send({ jsonrpc: "2.0", id: message.id, error: { code: -32601, message: "initboom" } });
    }
    if (mode === "init-exit1") process.exit(1);
    if (mode === "init-crash-delayed") {
      setTimeout(() => process.exit(1), 150);
      return;
    }
    if (mode === "init-silent") return;
    if (mode === "oversize") {
      process.stdout.write("Content-Length: 20000000\r\n\r\n");
      return;
    }
    return send({ jsonrpc: "2.0", id: message.id, result: { capabilities: {} } });
  }
  if (message.method === "shutdown") {
    return send({ jsonrpc: "2.0", id: message.id, result: null });
  }
  if (message.method === "exit") {
    process.exit(0);
  }
}
let buffer = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  for (;;) {
    const headEnd = buffer.indexOf("\r\n\r\n");
    if (headEnd < 0) return;
    const head = buffer.subarray(0, headEnd).toString("latin1");
    const length = Number(head.match(/content-length:\s*(\d+)/i)?.[1] ?? 0);
    if (buffer.length < headEnd + 4 + length) return;
    const body = buffer.subarray(headEnd + 4, headEnd + 4 + length).toString("utf8");
    buffer = buffer.subarray(headEnd + 4 + length);
    handle(JSON.parse(body));
  }
});
"#,
        )
        .expect("init-failure LSP server script");
        script
    }

    /// Measured 2026-12-25 (F640): initialize failures answer the bare
    /// JSON-RPC message or the crash sentence, an oversized Content-Length
    /// (<32 MiB) waits for its body so the startup guard fires, and the crash
    /// sentence names the server unquoted while the timeout quotes it.
    #[test]
    fn initialize_failure_sentences_match_the_reference() {
        assert_eq!(MAX_MESSAGE_BYTES, 33_554_432);
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-init-fail-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let script = write_init_failure_lsp_script(&root);
        std::fs::write(project.join("x.rs"), "fn main() {}\n").expect("source file");
        let run = |mode: &str, startup_timeout: Option<u64>| {
            let log = root.join(format!("{mode}.log"));
            let mut server = serde_json::Map::new();
            server.insert("command".to_owned(), json!("node"));
            server.insert(
                "args".to_owned(),
                json!([script.to_string_lossy(), log.to_string_lossy(), mode]),
            );
            server.insert("extensionToLanguage".to_owned(), json!({".rs": "rust"}));
            if let Some(timeout) = startup_timeout {
                server.insert("startupTimeout".to_owned(), json!(timeout));
            }
            std::fs::write(
                project.join(".claude/lsp.json"),
                json!({"good": Value::Object(server)}).to_string(),
            )
            .expect("lsp config");
            let host = MockHost::new(&project);
            definition_text(run_operation(
                &host,
                &json!({"operation": "goToDefinition", "filePath": "x.rs", "line": 1, "character": 1}),
            ))
        };
        assert_eq!(run("init-error", None), "Error performing goToDefinition: initboom");
        assert_eq!(
            run("init-exit1", None),
            "Error performing goToDefinition: LSP server good crashed with exit code 1"
        );
        let started = Instant::now();
        assert_eq!(
            run("garbage", Some(400)),
            format!("Error performing goToDefinition: {NON_PROTOCOL_HEADER}")
        );
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        let started = Instant::now();
        assert_eq!(
            run("oversize", Some(400)),
            "Error performing goToDefinition: LSP server 'good' timed out after 400ms during initialization"
        );
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    /// An interrupt during a startup that then fails (the server crashes or
    /// the startup guard expires) reports the interruption at the tool-result
    /// seam rather than the startup error (F644).
    #[test]
    fn an_interrupt_during_initialize_reports_interrupted_when_startup_fails() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-init-interrupt-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let script = write_init_failure_lsp_script(&root);
        std::fs::write(project.join("x.rs"), "fn main() {}\n").expect("source file");
        let run = |mode: &str, startup_timeout: Option<u64>| {
            let log = root.join(format!("{mode}.log"));
            let mut server = serde_json::Map::new();
            server.insert("command".to_owned(), json!("node"));
            server.insert(
                "args".to_owned(),
                json!([script.to_string_lossy(), log.to_string_lossy(), mode]),
            );
            server.insert("extensionToLanguage".to_owned(), json!({".rs": "rust"}));
            server.insert("shutdownTimeout".to_owned(), json!(100));
            if let Some(timeout) = startup_timeout {
                server.insert("startupTimeout".to_owned(), json!(timeout));
            }
            std::fs::write(
                project.join(".claude/lsp.json"),
                json!({"good": Value::Object(server)}).to_string(),
            )
            .expect("lsp config");
            let call_root = project.clone();
            let scope = InterruptScope::new();
            let turn_scope = scope.clone();
            let call_log = log.clone();
            let call = std::thread::spawn(move || {
                TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_secs(2))));
                let host = MockHost::new(&call_root);
                let input = json!({
                    "operation": "goToDefinition",
                    "filePath": "x.rs",
                    "line": 1,
                    "character": 1,
                });
                let validated = validate(&input, &host).expect("the file validates");
                let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
                TEST_REQUEST_GUARD.with(|cell| cell.set(None));
                executed
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !std::fs::read_to_string(&call_log)
                .is_ok_and(|text| text.contains("\"initialize\""))
            {
                assert!(Instant::now() < deadline, "the server was never sent initialize");
                std::thread::sleep(Duration::from_millis(5));
            }
            interrupt(&scope);
            call.join().expect("the call thread")
        };
        let crash = run("init-crash-delayed", Some(5_000));
        let NativeOutcome::Interrupted { message, .. } = crash else {
            panic!("expected an interrupted outcome on the startup crash, got {crash:?}");
        };
        assert!(message.contains("doesn't want to proceed"), "{message}");
        stop_registered_servers();
        let started = Instant::now();
        let timeout = run("init-silent", Some(200));
        let NativeOutcome::Interrupted { message, .. } = timeout else {
            panic!("expected an interrupted outcome on the startup timeout, got {timeout:?}");
        };
        assert!(message.contains("doesn't want to proceed"), "{message}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the interrupted startup timeout took {:?}",
            started.elapsed()
        );
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    /// Measured 2026-12-25 (F641): an exit code 0 stop leaves pending
    /// requests unresolved (no disposed failure) on the reference; a non-zero
    /// exit or signal disposes them. The initialize path inherits the same
    /// rule, so an exit-0 server is bounded only by the startup guard.
    #[test]
    fn exit_code_zero_leaves_pending_requests_unresolved() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-exit0-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("fixture dir");
        let script = write_crash_lsp_script(&root);
        let config = |name: &str, log: &Path, mode: &str| ServerConfig {
            scope: ConfigScope::Project,
            name: name.to_owned(),
            command: "node".to_owned(),
            args: vec![
                script.to_string_lossy().into_owned(),
                log.to_string_lossy().into_owned(),
                mode.to_owned(),
            ],
            env: Vec::new(),
            languages: vec![(".rs".to_owned(), "rust".to_owned())],
            workspace_folder: None,
            initialization_options: Value::Null,
            settings: None,
            startup_timeout: None,
            shutdown_timeout: Some(Duration::from_millis(50)),
            restart_on_crash: None,
            max_restarts: None,
        };
        let host = MockHost::new(&root);
        // Exit 0 on the definition request: the pending request waits for its
        // own timeout, not a disposed failure.
        let name = format!("hp-exit0-{}", uuid::Uuid::new_v4());
        let server_arc = Server::start(
            &config(&name, &root.join("exit0.log"), "exit0-request"),
            &host,
            interrupt_epoch(),
        )
        .expect("the server starts")
        .into_registered();
        let mut server = lock_server(&server_arc);
        let failure = server
            .request_with_timeout(
                "textDocument/definition",
                &json!({}),
                Duration::from_millis(200),
                InterruptPolicy::hold(interrupt_epoch()),
            )
            .expect_err("no reply arrives");
        assert!(failure.timed_out, "{}", failure.message);
        assert!(!failure.message.contains("disposed"), "{}", failure.message);
        assert!(
            server.crash.exited_zero.load(std::sync::atomic::Ordering::SeqCst),
            "the watcher classified exit code 0"
        );
        assert!(
            !server.dead.load(std::sync::atomic::Ordering::SeqCst),
            "exit code 0 does not dispose the connection"
        );
        server.shutdown();
        drop(server);

        // Exit code 2 on the request disposes it and records the crash.
        let name = format!("hp-exit2-{}", uuid::Uuid::new_v4());
        let server_arc = Server::start(
            &config(&name, &root.join("exit2.log"), "exit2"),
            &host,
            interrupt_epoch(),
        )
        .expect("the server starts")
        .into_registered();
        let mut server = lock_server(&server_arc);
        let failure = server
            .request_with_timeout(
                "textDocument/definition",
                &json!({}),
                Duration::from_millis(500),
                InterruptPolicy::hold(interrupt_epoch()),
            )
            .expect_err("the crash fails the request");
        assert!(!failure.timed_out, "{}", failure.message);
        assert!(
            failure.message.contains("Pending response rejected since connection got disposed"),
            "{}",
            failure.message
        );
        server.wait_classified(Duration::from_millis(200));
        server.sync_crash();
        assert_eq!(server.last_error, Some(format!("LSP server {name} crashed with exit code 2")));
        server.shutdown();
        drop(server);

        // Exit 0 during initialize: the startup guard fires with the timeout
        // sentence rather than a disposed failure.
        let name = format!("hp-exit0-init-{}", uuid::Uuid::new_v4());
        TEST_STARTUP_GUARD.with(|cell| cell.set(Some(Duration::from_millis(150))));
        let started = Instant::now();
        let failure = Server::start(
            &config(&name, &root.join("init.log"), "exit0-init"),
            &host,
            interrupt_epoch(),
        )
        .err()
        .expect("the initialize never answers");
        TEST_STARTUP_GUARD.with(|cell| cell.set(None));
        assert_eq!(
            failure,
            format!("LSP server '{name}' timed out after 150ms during initialization")
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the startup guard returned after {:?}",
            started.elapsed()
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A stop kills the process group without waiting for a pending request:
    /// the graceful exchange is skipped when the reply queue is held.
    #[test]
    fn a_stop_does_not_wait_on_a_pending_request() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-stop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        install_operation_config(&root);
        let name = "srv".to_owned();
        let (server, _replies, frames) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        let request = start_parked_operation(&InterruptScope::new(), &root, &frames);
        let started = Instant::now();
        stop_and_reap(&server);
        let elapsed = started.elapsed();
        // The parked request's guard is 2 s; 1.5 s still catches a stop that
        // waited it out, and leaves room for scheduling delay.
        assert!(
            elapsed < Duration::from_millis(1500),
            "the stop waited on the pending request for {elapsed:?}"
        );
        lock_server(&server).dead.store(true, std::sync::atomic::Ordering::SeqCst);
        request.join().expect("the request thread");
        manager_guard().servers.remove(&project_key(&name));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A turn interrupt during the stop's graceful shutdown exchange aborts
    /// that wait promptly instead of holding the teardown for the shutdown
    /// timeout; `exit` is still sent and the group is still signalled (F644).
    #[test]
    fn a_stop_exchange_aborts_promptly_on_a_turn_interrupt() {
        let _manager = manager_test_lock();
        let name = format!("hp-lsp-stop-interrupt-{}", uuid::Uuid::new_v4());
        let (server, _replies, frames) = fake_server(&name);
        lock_server(&server).config.shutdown_timeout = Some(Duration::from_secs(2));
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let stop_server = server.clone();
        let stop = std::thread::spawn(move || {
            with_scope(&turn_scope, || {
                lock_server(&stop_server).shutdown();
            });
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match frames.try_recv() {
                Ok(frame) if frame["method"] == "shutdown" => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(Instant::now() < deadline, "the stop never sent its shutdown request");
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = Instant::now();
        interrupt(&scope);
        stop.join().expect("the stop thread");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "the stop exchange held through a turn interrupt for {elapsed:?}"
        );
        let mut methods = Vec::new();
        while let Ok(frame) = frames.try_recv() {
            if let Some(method) = frame["method"].as_str() {
                methods.push(method.to_owned());
            }
        }
        assert_eq!(methods, vec!["exit"], "the stop sent its exit notification: {methods:?}");
    }

    /// An interrupt while a request is pending does not abandon its wait: the
    /// reference awaits the language-server request without a cancellation
    /// token, so the rejection is held until the exchange settles and the
    /// reply that arrives after the interrupt loses to the deterministic
    /// rejection (measured 2026-12-26, F644).
    #[test]
    fn an_interrupted_request_holds_until_its_reply_settles() {
        let _manager = manager_test_lock();
        let name = format!("hp-lsp-interrupt-{}", uuid::Uuid::new_v4());
        let (server, replies, frames) = fake_server(&name);
        let (requests, dead, writer) = {
            let server = lock_server(&server);
            (server.requests.clone(), server.dead.clone(), server.writer.clone())
        };
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let request_name = name.clone();
        let request = std::thread::spawn(move || {
            with_scope(&turn_scope, || {
                let interrupted = interrupt_epoch();
                let mut requests =
                    requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                requests
                    .request(
                        &request_name,
                        &dead,
                        &writer,
                        "textDocument/hover",
                        Some(&json!({})),
                        Duration::from_secs(2),
                        InterruptPolicy::hold(interrupted),
                    )
                    .map(|_| ())
            })
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match frames.try_recv() {
                Ok(frame) if frame["method"] == "textDocument/hover" => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(Instant::now() < deadline, "the request was never written");
            std::thread::sleep(Duration::from_millis(5));
        }
        interrupt(&scope);
        // The server stays silent through this window: an immediate abort
        // would already have returned the denial.
        std::thread::sleep(Duration::from_millis(250));
        assert!(!request.is_finished(), "the rejection was emitted before the reply arrived");
        replies
            .send(json!({"jsonrpc": "2.0", "id": 1, "result": {"contents": "ok"}}))
            .expect("the hover reply");
        let failure = request
            .join()
            .expect("the request thread")
            .expect_err("the interrupt denies the settled exchange");
        assert!(failure.interrupted, "{}", failure.message);
        assert!(!failure.timed_out, "{}", failure.message);
        assert!(failure.message.contains("doesn't want to proceed"), "{}", failure.message);
    }

    /// Writes a language server that logs each method and holds `initialize`
    /// until `release` exists, then answers hover so the call can settle.
    fn write_held_init_lsp_script(dir: &Path) -> PathBuf {
        let script = dir.join("held-init-lsp.mjs");
        std::fs::write(
            &script,
            r#"import fs from "node:fs";
const log = process.argv[2];
const release = process.argv[3];
fs.appendFileSync(log, JSON.stringify({ startup: true, pid: process.pid }) + "\n");
let buffer = Buffer.alloc(0);
let heldInit = null;
function send(message) {
  const body = Buffer.from(JSON.stringify(message));
  process.stdout.write("Content-Length: " + body.length + "\r\n\r\n");
  process.stdout.write(body);
}
function answerInitialization(message) {
  return send({ jsonrpc: "2.0", id: message.id, result: { capabilities: { textDocumentSync: 1, hoverProvider: true } } });
}
function handle(message) {
  fs.appendFileSync(log, JSON.stringify({ method: message.method }) + "\n");
  if (message.method === "initialize") {
    if (fs.existsSync(release)) return answerInitialization(message);
    heldInit = message;
    return;
  }
  if (message.method === "textDocument/hover") {
    return send({ jsonrpc: "2.0", id: message.id, result: { contents: { kind: "markdown", value: "hp-result" }, range: { start: { line: 0, character: 0 }, end: { line: 0, character: 2 } } } });
  }
  if (message.method === "shutdown") return send({ jsonrpc: "2.0", id: message.id, result: null });
  if (message.method === "exit") process.exit(0);
  if (message.id !== undefined) send({ jsonrpc: "2.0", id: message.id, result: null });
}
setInterval(() => {
  if (heldInit && fs.existsSync(release)) {
    const message = heldInit;
    heldInit = null;
    answerInitialization(message);
  }
}, 10).unref();
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  for (;;) {
    const headEnd = buffer.indexOf("\r\n\r\n");
    if (headEnd < 0) return;
    const head = buffer.subarray(0, headEnd).toString("latin1");
    const length = Number(head.match(/content-length:\s*(\d+)/i)?.[1] ?? 0);
    if (buffer.length < headEnd + 4 + length) return;
    const body = buffer.subarray(headEnd + 4, headEnd + 4 + length).toString("utf8");
    buffer = buffer.subarray(headEnd + 4 + length);
    handle(JSON.parse(body));
  }
});
"#,
        )
        .expect("held-init LSP server script");
        script
    }

    /// An interrupt during the startup handshake does not abandon or stop a
    /// starting server: the initialize exchange settles, the handshake
    /// finishes (`initialized`, `didOpen`), the operation request is sent and
    /// awaited, and only then does the call report the interruption
    /// (measured 2026-12-26, F644).
    #[test]
    fn an_interrupted_startup_lets_the_handshake_and_operation_settle() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-held-init-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".claude")).expect("project config dir");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        let script = write_held_init_lsp_script(&root);
        let log = root.join("server.log");
        let release = root.join("release");
        std::fs::write(&log, "").expect("empty log");
        let server = json!({
            "command": "node",
            "args": [
                script.to_string_lossy(),
                log.to_string_lossy(),
                release.to_string_lossy(),
            ],
            "extensionToLanguage": {".rs": "rust"},
        });
        std::fs::write(root.join(".claude/lsp.json"), json!({"srv": server}).to_string())
            .expect("lsp config");
        let call_root = root.clone();
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_secs(2))));
            let host = MockHost::new(&call_root);
            let input =
                json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&log).is_ok_and(|text| text.contains("\"initialize\"")) {
            assert!(Instant::now() < deadline, "the server was never initialized");
            std::thread::sleep(Duration::from_millis(5));
        }
        interrupt(&scope);
        std::thread::sleep(Duration::from_millis(250));
        assert!(!call.is_finished(), "the interrupt returned during the silent initialize");
        std::fs::write(&release, "go").expect("release the initialize reply");
        let outcome = call.join().expect("the call thread");
        let NativeOutcome::Interrupted { message, .. } = outcome else {
            panic!("expected an interrupted outcome, got {outcome:?}");
        };
        assert!(message.contains("doesn't want to proceed"), "{message}");
        let methods: Vec<String> = std::fs::read_to_string(&log)
            .expect("the server log")
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|entry| entry["method"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            methods,
            vec!["initialize", "initialized", "textDocument/didOpen", "textDocument/hover"],
            "the interrupted startup ran the whole handshake and operation"
        );
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    /// A session shutdown landing while a server is starting (spawned, its
    /// `initialize` pending and not yet registered) aborts the handshake,
    /// reaps the child, and leaves no server in the registry instead of
    /// waiting out the startup timeout (F644).
    #[test]
    fn a_shutdown_during_startup_reaps_the_server_without_registering_it() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-startup-shutdown-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".claude")).expect("project config dir");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        let script = write_held_init_lsp_script(&root);
        let log = root.join("server.log");
        let release = root.join("release");
        std::fs::write(&log, "").expect("empty log");
        let server = json!({
            "command": "node",
            "args": [
                script.to_string_lossy(),
                log.to_string_lossy(),
                release.to_string_lossy(),
            ],
            "extensionToLanguage": {".rs": "rust"},
            "startupTimeout": 10_000,
            "shutdownTimeout": 200,
        });
        std::fs::write(root.join(".claude/lsp.json"), json!({"srv": server}).to_string())
            .expect("lsp config");
        let before_in_flight =
            in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
        let call_root = root.clone();
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_secs(2))));
            let host = MockHost::new(&call_root);
            let input =
                json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&log).is_ok_and(|text| text.contains("\"initialize\"")) {
            assert!(Instant::now() < deadline, "the server was never spawned into initialize");
            std::thread::sleep(Duration::from_millis(5));
        }
        let pid = read_json_log(&log)
            .iter()
            .find_map(|entry| entry["pid"].as_u64())
            .expect("the held-init server logged its pid");
        assert_eq!(
            in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner).len(),
            before_in_flight + 1,
            "the starting server is tracked in flight while its handshake runs"
        );
        let alive = |pid: u64| {
            i32::try_from(pid).is_ok_and(|raw| {
                rustix::process::Pid::from_raw(raw)
                    .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
            })
        };
        assert!(alive(pid), "the starting server's child {pid} is alive before the shutdown");
        let started = Instant::now();
        shutdown();
        let shutdown_elapsed = started.elapsed();
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(pid), "the starting server's child {pid} survived the shutdown");
        // Let the held initialize answer: a teardown that missed the starting
        // server would register it and leave its child behind after this
        // reply.
        std::fs::write(&release, "go").expect("release the initialize reply");
        let outcome = call.join().expect("the call thread");
        let elapsed = started.elapsed();
        assert!(
            shutdown_elapsed < Duration::from_secs(2),
            "shutdown waited on the starting server for {shutdown_elapsed:?}: {outcome:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "the starting call waited for the startup guard after shutdown: {elapsed:?}"
        );
        assert!(
            !manager_guard().servers.contains_key(&project_key("srv")),
            "the starting server was registered after shutdown"
        );
        let methods: Vec<String> = std::fs::read_to_string(&log)
            .expect("the server log")
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|entry| entry["method"].as_str().map(str::to_owned))
            .collect();
        assert!(
            !methods.iter().any(|method| method == "textDocument/hover"),
            "the call ran an exchange after the shutdown: {methods:?}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// `Server::start` hands its in-flight tracking to the returned pending
    /// start with no gap: a `shutdown` landing right after the start returns
    /// joins and reaps the child before `shutdown` itself returns (F644).
    #[test]
    fn a_shutdown_after_a_started_return_reaps_the_handed_off_server() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-handoff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("fixture dir");
        let script = write_recording_lsp_script(&root);
        let log = root.join("server.log");
        let config = ServerConfig {
            scope: ConfigScope::Project,
            name: format!("hp-handoff-{}", uuid::Uuid::new_v4()),
            command: "node".to_owned(),
            args: vec![script.to_string_lossy().into_owned(), log.to_string_lossy().into_owned()],
            env: Vec::new(),
            languages: vec![(".rs".to_owned(), "rust".to_owned())],
            workspace_folder: None,
            initialization_options: Value::Null,
            settings: None,
            startup_timeout: Some(Duration::from_secs(5)),
            shutdown_timeout: Some(Duration::from_millis(200)),
            restart_on_crash: None,
            max_restarts: None,
        };
        let started = Server::start(&config, &MockHost::new(&root), interrupt_epoch())
            .expect("the recording server starts");
        let pid = read_json_log(&log)
            .iter()
            .find_map(|entry| entry["pid"].as_u64())
            .expect("the recording server logged its pid");
        assert!(
            in_flight()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|tracked| std::sync::Arc::ptr_eq(&tracked.server, &started.server)),
            "the returned pending start is tracked in flight across the handoff"
        );
        let alive = |pid: u64| {
            i32::try_from(pid).is_ok_and(|raw| {
                rustix::process::Pid::from_raw(raw)
                    .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
            })
        };
        assert!(alive(pid), "the started server's child {pid} is alive before the shutdown");
        shutdown();
        assert!(!alive(pid), "the started server's child {pid} survived the shutdown return");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A turn interrupt cancelling a started server's wait on an existing
    /// server's lock during `acquire`'s registration loop shuts the loser's
    /// child down, clears its in-flight tracking, and leaves the winner
    /// registered (F644).
    #[test]
    fn a_cancelled_registration_wait_shuts_the_started_server_down() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-register-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".claude")).expect("project config dir");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        let script = write_held_init_lsp_script(&root);
        let log = root.join("server.log");
        let release = root.join("release");
        std::fs::write(&log, "").expect("empty log");
        let server = json!({
            "command": "node",
            "args": [
                script.to_string_lossy(),
                log.to_string_lossy(),
                release.to_string_lossy(),
            ],
            "extensionToLanguage": {".rs": "rust"},
            "startupTimeout": 10_000,
            "shutdownTimeout": 200,
        });
        std::fs::write(root.join(".claude/lsp.json"), json!({"srv": server}).to_string())
            .expect("lsp config");
        let before_in_flight =
            in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
        let call_root = root.clone();
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let call = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_secs(2))));
            let host = MockHost::new(&call_root);
            let input =
                json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&log).is_ok_and(|text| text.contains("\"initialize\"")) {
            assert!(Instant::now() < deadline, "the loser never reached its initialize");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The winner registers an existing server while the loser is still
        // starting; holding that server's lock parks the loser in the
        // registration loop once its own start completes.
        let config = operation_config(&root);
        let (existing, _existing_replies, _existing_frames) = fake_server_for(&config);
        let held = existing.clone();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_holder_tx, release_holder_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _guard = lock_server(&held);
            let _ = held_tx.send(());
            let _ = release_holder_rx.recv();
        });
        held_rx.recv_timeout(Duration::from_secs(2)).expect("the winner's lock is held");
        manager_guard().servers.insert(project_key("srv"), existing.clone());
        std::fs::write(&release, "go").expect("release the initialize reply");
        // The started server's own lock is free once its handshake returns
        // and the registration loop parks it on the held existing server.
        let deadline = Instant::now() + Duration::from_secs(5);
        let started_pid = loop {
            let pid = {
                let in_flight_servers =
                    in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                in_flight_servers
                    .iter()
                    .find_map(|tracked| tracked.server.try_lock().ok().map(|server| server.pid))
            };
            if let Some(pid) = pid {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "the started server was never tracked while its registration waited"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_ne!(
            started_pid, 0,
            "the started server's child is live while its registration waits"
        );
        assert_eq!(
            in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner).len(),
            before_in_flight + 1,
            "the unregistered start is tracked in flight during its registration wait"
        );
        let alive = |pid: u32| {
            i32::try_from(pid).is_ok_and(|raw| {
                rustix::process::Pid::from_raw(raw)
                    .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
            })
        };
        assert!(alive(started_pid), "the started child {started_pid} is alive while queued");
        let started = Instant::now();
        interrupt(&scope);
        let outcome = call.join().expect("the loser call thread");
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(1), "the cancelled registration waited {elapsed:?}");
        let NativeOutcome::Interrupted { message, .. } = outcome else {
            panic!("expected an interrupted outcome, got {outcome:?}");
        };
        assert!(message.contains("doesn't want to proceed"), "{message}");
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive(started_pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(started_pid), "the cancelled start's child {started_pid} survived");
        assert_eq!(
            in_flight().lock().unwrap_or_else(std::sync::PoisonError::into_inner).len(),
            before_in_flight,
            "the cancelled start left its in-flight tracking behind"
        );
        let current = manager_guard().servers.get(&project_key("srv")).cloned();
        assert!(
            current.is_some_and(|current| std::sync::Arc::ptr_eq(&current, &existing)),
            "the winner stayed registered and the loser did not replace it"
        );
        let _ = release_holder_tx.send(());
        holder.join().expect("the holder thread");
        manager_guard().servers.remove(&project_key("srv"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// The control reasons store their denial kind, content and line gate on
    /// the scope, readable outside the dispatch seam.
    #[test]
    fn a_scope_carries_the_reasons_denial() {
        let scope = InterruptScope::new();
        assert_eq!(scope.denial().kind, "user-rejected");
        assert!(scope.denial().show_line);
        interrupt_with(
            &scope,
            Denial { kind: "interrupted", content: TURN_ABORT_SENTENCE, show_line: false },
        );
        assert_eq!(scope.denial().kind, "interrupted");
        assert_eq!(scope.denial().content, TURN_ABORT_SENTENCE);
        assert!(!scope.denial().show_line);
        // First abort wins: a later default fire keeps the mapped denial.
        interrupt(&scope);
        assert_eq!(scope.denial().kind, "interrupted");
        assert!(!scope.denial().show_line);
    }

    /// A blocked wait's failure carries the stored kind and content.
    #[test]
    fn an_interrupted_failure_carries_the_stored_denial() {
        let scope = InterruptScope::new();
        interrupt_with(
            &scope,
            Denial { kind: "cancelled", content: BACKGROUND_SENTENCE, show_line: true },
        );
        let failure = with_scope(&scope, || interrupted_request("srv", "textDocument/hover"));
        assert!(failure.interrupted);
        assert_eq!(failure.kind, "cancelled");
        assert_eq!(failure.message, BACKGROUND_SENTENCE);
    }

    /// A session shutdown abandons every pending wait, whatever its scope.
    #[test]
    fn a_shutdown_abandons_every_pending_wait() {
        let _manager = manager_test_lock();
        let name = format!("hp-lsp-shutdown-{}", uuid::Uuid::new_v4());
        let (server, _replies, frames) = fake_server(&name);
        let (requests, dead, writer) = {
            let server = lock_server(&server);
            (server.requests.clone(), server.dead.clone(), server.writer.clone())
        };
        let request_name = name.clone();
        let request = std::thread::spawn(move || {
            let interrupted = interrupt_epoch();
            let mut requests = requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            requests
                .request(
                    &request_name,
                    &dead,
                    &writer,
                    "textDocument/hover",
                    Some(&json!({})),
                    Duration::from_secs(5),
                    InterruptPolicy::hold(interrupted),
                )
                .map(|_| ())
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match frames.try_recv() {
                Ok(frame) if frame["method"] == "textDocument/hover" => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(Instant::now() < deadline, "the request was never written");
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = Instant::now();
        interrupt_all();
        let failure =
            request.join().expect("the request thread").expect_err("the shutdown fails the wait");
        assert!(failure.message.contains("doesn't want to proceed"), "{}", failure.message);
        // The request's guard is 5 s; 1.5 s still catches a shutdown that
        // waited it out, and leaves room for scheduling delay.
        assert!(started.elapsed() < Duration::from_millis(1500), "the wait outlived the shutdown");
    }

    /// An interrupt distinguishes an outstanding exchange from a request
    /// queued behind it: the already-outstanding holder stays until its own
    /// reply settles and then reports the interruption (measured 2026-12-26,
    /// F644), while the queued caller cancels promptly without sending a
    /// frame.
    #[test]
    fn an_interrupt_holds_a_request_queued_behind_another() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-queued-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("first file");
        std::fs::write(root.join("y.rs"), "fn main() {}\n").expect("second file");
        install_operation_config(&root);
        let name = "srv".to_owned();
        let (server, replies, frames) = fake_server_for(&operation_config(&root));
        manager_guard().servers.insert(project_key(&name), server.clone());
        // The first call holds the reply queue while it waits on the silent
        // server. Both turns run under the interrupt scope that is fired.
        let scope = InterruptScope::new();
        let holder = start_parked_operation(&scope, &root, &frames);
        let call_root = root.clone();
        let turn_scope = scope.clone();
        let waiter = std::thread::spawn(move || {
            TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_secs(2))));
            let host = MockHost::new(&call_root);
            let input =
                json!({"operation": "hover", "filePath": "y.rs", "line": 1, "character": 1});
            let validated = validate(&input, &host).expect("the file validates");
            let executed = with_scope(&turn_scope, || execute(&input, &validated, &host));
            TEST_REQUEST_GUARD.with(|cell| cell.set(None));
            executed
        });
        // The second call opens its own document before it queues on the
        // reply queue; that frame leaves only the lock wait. The short settle
        // then parks it behind the holder.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match frames.try_recv() {
                Ok(frame) if frame["method"] == "textDocument/didOpen" => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(Instant::now() < deadline, "the second document never opened");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(200));
        interrupt(&scope);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !waiter.is_finished() {
            assert!(Instant::now() < deadline, "the queued request did not cancel promptly");
            std::thread::sleep(Duration::from_millis(5));
        }
        let waiter = waiter.join().expect("the second call thread");
        let waiter_text = outcome_text(waiter);
        assert!(
            waiter_text.contains("doesn't want to proceed"),
            "the queued request did not report the interrupt: {waiter_text}"
        );
        assert!(
            matches!(frames.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "the queued request sent a frame after its interrupt"
        );
        std::thread::sleep(Duration::from_millis(250));
        assert!(!holder.is_finished(), "the pending request aborted before its reply");
        replies
            .send(json!({"jsonrpc": "2.0", "id": 1, "result": {"contents": {"kind": "markdown", "value": "x"}}}))
            .expect("the first hover reply");
        let holder = holder.join().expect("the first call thread");
        let holder_text = outcome_text(holder);
        assert!(holder_text.contains("doesn't want to proceed"), "{holder_text}");
        assert!(
            matches!(frames.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "the queued request sent a second frame"
        );
        manager_guard().servers.remove(&project_key(&name));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A fresh turn's caller queued behind another turn's outstanding
    /// exchange is cancelled by its own interrupt before it sends a frame,
    /// rather than holding the mutex until the holder's guard expires and
    /// then holding a second guard of its own (F644).
    #[test]
    fn a_fresh_turn_interrupt_cancels_a_queued_request_without_sending() {
        let _manager = manager_test_lock();
        let name = format!("hp-lsp-queued-fresh-{}", uuid::Uuid::new_v4());
        let (server, _replies, frames) = fake_server(&name);
        let requests = {
            let server = lock_server(&server);
            server.requests.clone()
        };
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let held_requests = requests.clone();
        let holder = std::thread::spawn(move || {
            let _guard = held_requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = held_tx.send(());
            let _ = release_rx.recv();
        });
        held_rx.recv_timeout(Duration::from_secs(2)).expect("the holder owns the queue");
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let server_arc = server.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            with_scope(&turn_scope, || {
                let policy = InterruptPolicy::hold(interrupt_epoch());
                let server = lock_server(&server_arc);
                let _ = started_tx.send(());
                server.request_with_timeout(
                    "textDocument/hover",
                    &json!({}),
                    Duration::from_secs(5),
                    policy,
                )
            })
        });
        started_rx.recv_timeout(Duration::from_secs(2)).expect("the waiter started");
        // Let the waiter settle on the held queue before interrupting it.
        std::thread::sleep(Duration::from_millis(150));
        let started = Instant::now();
        interrupt(&scope);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !waiter.is_finished() {
            assert!(Instant::now() < deadline, "the queued fresh-turn request did not cancel");
            std::thread::sleep(Duration::from_millis(5));
        }
        let failure = waiter.join().expect("the waiter thread").expect_err("the queued interrupt");
        assert!(failure.interrupted, "{}", failure.message);
        assert!(failure.message.contains("doesn't want to proceed"), "{}", failure.message);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "the queued interrupt waited {:?}",
            started.elapsed()
        );
        assert!(
            matches!(frames.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "the queued request sent its frame before cancelling"
        );
        let _ = release_tx.send(());
        holder.join().expect("the holder thread");
    }

    /// A turn interrupt cancels a caller queued on the server's own lock
    /// (another thread starting, restarting or handshaking it) instead of
    /// parking for the other thread's startup guard (F644).
    #[test]
    fn a_turn_interrupt_cancels_a_queued_server_lock_wait() {
        let _manager = manager_test_lock();
        let name = format!("hp-lsp-server-lock-{}", uuid::Uuid::new_v4());
        let (server, _replies, _frames) = fake_server(&name);
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let held_server = server.clone();
        let holder = std::thread::spawn(move || {
            let _guard = lock_server(&held_server);
            let _ = held_tx.send(());
            let _ = release_rx.recv();
        });
        held_rx.recv_timeout(Duration::from_secs(2)).expect("the holder owns the server lock");
        let scope = InterruptScope::new();
        let turn_scope = scope.clone();
        let server_arc = server.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            with_scope(&turn_scope, || {
                let policy = InterruptPolicy::hold(interrupt_epoch());
                let _ = started_tx.send(());
                lock_server_cancellable(&server_arc, policy).map(|_| ())
            })
        });
        started_rx.recv_timeout(Duration::from_secs(2)).expect("the waiter started");
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        interrupt(&scope);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !waiter.is_finished() {
            assert!(Instant::now() < deadline, "the queued server-lock wait did not cancel");
            std::thread::sleep(Duration::from_millis(5));
        }
        let failure = waiter.join().expect("the waiter thread").expect_err("the queued interrupt");
        assert!(failure.interrupted, "{}", failure.message);
        assert!(failure.message.contains("doesn't want to proceed"), "{}", failure.message);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "the queued server-lock wait held {:?}",
            started.elapsed()
        );
        let _ = release_tx.send(());
        holder.join().expect("the holder thread");
    }

    /// An interrupt marks the aborting turn tree's waits - the parent and the
    /// subagent that shares its scope - and leaves a wait outside the tree
    /// untouched, which is the reference's measured shape. Each marked wait
    /// reports the stored denial once its own exchange settles.
    #[test]
    fn an_interrupt_aborts_its_tree_and_no_other() {
        let _manager = manager_test_lock();
        let silent = |label: &str| {
            let name = format!("hp-lsp-scope-{label}-{}", uuid::Uuid::new_v4());
            let (server, replies, frames) = fake_server(&name);
            let parts = {
                let server = lock_server(&server);
                (server.requests.clone(), server.dead.clone(), server.writer.clone())
            };
            (name, parts, replies, frames)
        };
        let (name_a, (requests_a, dead_a, writer_a), replies_a, frames_a) = silent("a");
        let (name_b, (requests_b, dead_b, writer_b), replies_b, frames_b) = silent("b");
        let (name_c, (requests_c, dead_c, writer_c), replies_c, frames_c) = silent("c");
        let scope_a = InterruptScope::new();
        // A subagent shares its parent's tree scope; a different tree does
        // not.
        let scope_b = scope_a.clone();
        let scope_c = InterruptScope::new();
        let start = |scope: std::sync::Arc<InterruptScope>,
                     requests: std::sync::Arc<Mutex<Requests>>,
                     dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
                     writer: std::sync::mpsc::Sender<Value>,
                     name: String| {
            std::thread::spawn(move || {
                with_scope(&scope, || {
                    let interrupted = interrupt_epoch();
                    let mut requests =
                        requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    requests.request(
                        &name,
                        &dead,
                        &writer,
                        "textDocument/hover",
                        Some(&json!({})),
                        Duration::from_secs(5),
                        InterruptPolicy::hold(interrupted),
                    )
                })
            })
        };
        let a = start(scope_a.clone(), requests_a, dead_a, writer_a, name_a.clone());
        let b = start(scope_b, requests_b, dead_b, writer_b, name_b.clone());
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let thread_c_name = name_c.clone();
        let c = std::thread::spawn(move || {
            let result = start(scope_c, requests_c, dead_c, writer_c, thread_c_name)
                .join()
                .expect("the third call thread");
            let _ = done_tx.send(());
            result
        });
        for frames in [&frames_a, &frames_b, &frames_c] {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match frames.try_recv() {
                    Ok(frame) if frame["method"] == "textDocument/hover" => break,
                    Ok(_) => continue,
                    Err(_) => {}
                }
                assert!(Instant::now() < deadline, "a request was never written");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        interrupt(&scope_a);
        // The reference has no cancellation token: every wait holds through
        // the interrupt until its own exchange settles.
        std::thread::sleep(Duration::from_millis(250));
        assert!(!a.is_finished(), "the parent's wait aborted before its reply");
        assert!(!b.is_finished(), "the subagent's wait aborted before its reply");
        assert!(
            matches!(
                done_rx.recv_timeout(Duration::from_millis(100)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ),
            "a wait outside the turn tree returned on its interrupt"
        );
        replies_a
            .send(json!({"jsonrpc": "2.0", "id": 1, "result": {"contents": "ok"}}))
            .expect("the first reply");
        replies_b
            .send(json!({"jsonrpc": "2.0", "id": 1, "result": {"contents": "ok"}}))
            .expect("the second reply");
        let failure = a
            .join()
            .expect("the first call thread")
            .expect_err("the interrupt denies the settled wait");
        assert!(failure.interrupted, "{}", failure.message);
        assert!(failure.message.contains("doesn't want to proceed"), "{}", failure.message);
        // The subagent shares the parent's tree scope, so its settled wait is
        // denied with the same sentence.
        let sub = b
            .join()
            .expect("the second call thread")
            .expect_err("the subagent's wait is denied with the tree");
        assert!(sub.interrupted, "{}", sub.message);
        assert!(sub.message.contains("doesn't want to proceed"), "{}", sub.message);
        // The other tree's wait is outside the scope and answers its reply.
        replies_c
            .send(json!({"jsonrpc": "2.0", "id": 1, "result": {"contents": "ok"}}))
            .expect("the third reply");
        let answered = c.join().expect("the third call thread");
        if let Err(failure) = answered {
            panic!("the untouched tree's wait failed: {}", failure.message);
        }
        manager_guard().servers.remove(&project_key(&name_a));
        manager_guard().servers.remove(&project_key(&name_b));
        manager_guard().servers.remove(&project_key(&name_c));
    }

    /// The default startup guard is far below the request guard: a server
    /// that never answers `initialize` cannot hold a turn for minutes.
    #[test]
    fn the_startup_guard_is_bounded_below_the_request_guard() {
        assert_eq!(startup_guard(None), STARTUP_GUARD);
        assert!(
            startup_guard(None) < REQUEST_GUARD,
            "an unanswered initialize cannot use the request guard"
        );
        assert_eq!(
            startup_guard(Some(Duration::from_secs(5))),
            Duration::from_secs(5),
            "a configured startup timeout still wins"
        );
    }

    /// The configured startup timeout reaches the real `initialize`
    /// handshake: a server that never answers is abandoned at that bound.
    /// The fake exits on its own after a second, so a call site that falls
    /// back to the request guard unconditionally fails on the
    /// disposed-connection sentence within about a second instead of parking
    /// for minutes. The failure sentence pins the configured value at the
    /// call site; `a_default_startup_guard_is_used_at_the_call_site` covers
    /// the `startup_timeout: None` path, where `unwrap_or(REQUEST_GUARD)`
    /// would report the request guard.
    #[test]
    fn a_silent_initialize_is_bounded_by_the_configured_startup_timeout() {
        let _manager = manager_test_lock();
        let dir = std::env::temp_dir().join(format!("hp-lsp-startup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("fixture dir");
        let script = dir.join("silent-lsp.mjs");
        std::fs::write(
            &script,
            r"// Read frames and never answer `initialize`; exit on its own so a
// call site that skips the startup guard surfaces the disposed
// connection instead of a hang.
setTimeout(() => process.exit(0), 1000);
process.stdin.resume();
",
        )
        .expect("silent server");
        let name = format!("hp-startup-{}", uuid::Uuid::new_v4());
        let config = ServerConfig {
            scope: ConfigScope::Project,
            name: name.clone(),
            command: "node".to_owned(),
            args: vec![script.to_string_lossy().into_owned()],
            env: Vec::new(),
            languages: vec![(".rs".to_owned(), "rust".to_owned())],
            workspace_folder: None,
            initialization_options: Value::Null,
            settings: None,
            startup_timeout: Some(Duration::from_millis(50)),
            shutdown_timeout: Some(Duration::from_millis(200)),
            restart_on_crash: None,
            max_restarts: None,
        };
        let started = Instant::now();
        let failure = match Server::start(&config, &MockHost::new(&dir), interrupt_epoch()) {
            Ok(server) => {
                let server = server.into_registered();
                lock_server(&server).shutdown();
                panic!("a server that never answers initialize started anyway");
            }
            Err(failure) => failure,
        };
        let elapsed = started.elapsed();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(
            failure,
            format!("LSP server '{name}' timed out after 50ms during initialization"),
            "the initialize handshake is bounded by the configured startup timeout"
        );
        assert!(elapsed < Duration::from_secs(2), "the startup guard returned after {elapsed:?}");
    }

    /// The default startup guard (`startup_timeout: None`) is used at the
    /// call site: with the startup test guard at 50ms and the request test
    /// guard at 200ms, a call site using `unwrap_or(REQUEST_GUARD)` reports
    /// the request guard and fails the sentence assertion.
    #[test]
    fn a_default_startup_guard_is_used_at_the_call_site() {
        let _manager = manager_test_lock();
        let dir =
            std::env::temp_dir().join(format!("hp-lsp-default-startup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("fixture dir");
        let script = dir.join("silent-lsp.mjs");
        std::fs::write(
            &script,
            r"// Read frames and never answer `initialize`; exit on its own so a
// call site that skips the startup guard surfaces the disposed
// connection instead of a hang.
setTimeout(() => process.exit(0), 1000);
process.stdin.resume();
",
        )
        .expect("silent server");
        let name = format!("hp-default-startup-{}", uuid::Uuid::new_v4());
        let config = ServerConfig {
            scope: ConfigScope::Project,
            name: name.clone(),
            command: "node".to_owned(),
            args: vec![script.to_string_lossy().into_owned()],
            env: Vec::new(),
            languages: vec![(".rs".to_owned(), "rust".to_owned())],
            workspace_folder: None,
            initialization_options: Value::Null,
            settings: None,
            startup_timeout: None,
            shutdown_timeout: Some(Duration::from_millis(200)),
            restart_on_crash: None,
            max_restarts: None,
        };
        TEST_STARTUP_GUARD.with(|cell| cell.set(Some(Duration::from_millis(50))));
        TEST_REQUEST_GUARD.with(|cell| cell.set(Some(Duration::from_millis(200))));
        let started = Instant::now();
        let result = Server::start(&config, &MockHost::new(&dir), interrupt_epoch());
        let elapsed = started.elapsed();
        TEST_STARTUP_GUARD.with(|cell| cell.set(None));
        TEST_REQUEST_GUARD.with(|cell| cell.set(None));
        let failure = match result {
            Ok(server) => {
                let server = server.into_registered();
                lock_server(&server).shutdown();
                panic!("a server that never answers initialize started anyway");
            }
            Err(failure) => failure,
        };
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(
            failure,
            format!("LSP server '{name}' timed out after 50ms during initialization"),
            "the default startup guard is the call site's bound, not the request guard"
        );
        assert!(elapsed < Duration::from_secs(2), "the startup guard returned after {elapsed:?}");
    }

    /// A server that exits cleanly still leaves its process group swept: a
    /// grandchild spawned by the server is killed by `shutdown`, not left to
    /// launchd.
    #[test]
    fn a_clean_server_exit_still_kills_its_group() {
        // The send counters are process-global; share the lock so a parallel
        // run cannot skew `the_lsp_reply_queue_is_bounded`'s exact counts.
        let _manager = manager_test_lock();
        let dir = std::env::temp_dir().join(format!("hp-lsp-group-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("fixture dir");
        let script = dir.join("fake-lsp.mjs");
        let pid_file = dir.join("grandchild.pid");
        std::fs::write(
            &script,
            r#"import fs from "node:fs";
import { spawn } from "node:child_process";
const pidPath = process.argv[2];
const child = spawn("sleep", ["30"], { stdio: "ignore" });
fs.writeFileSync(pidPath, String(child.pid));
let buffer = Buffer.alloc(0);
function send(message) {
  const body = Buffer.from(JSON.stringify(message));
  process.stdout.write("Content-Length: " + body.length + "\r\n\r\n");
  process.stdout.write(body);
}
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  for (;;) {
    const at = buffer.indexOf("\r\n\r\n");
    if (at < 0) return;
    const length = /Content-Length: (\d+)/i.exec(buffer.slice(0, at).toString());
    if (!length) return;
    const size = parseInt(length[1], 10);
    if (buffer.length < at + 4 + size) return;
    const message = JSON.parse(buffer.slice(at + 4, at + 4 + size).toString());
    buffer = buffer.slice(at + 4 + size);
    if (message.method === "initialize") {
      send({ jsonrpc: "2.0", id: message.id, result: { capabilities: {} } });
    } else if (message.method === "shutdown") {
      send({ jsonrpc: "2.0", id: message.id, result: null });
    } else if (message.method === "exit") {
      process.exit(0);
    }
  }
});
"#,
        )
        .expect("fake server");
        let config = ServerConfig {
            scope: ConfigScope::Project,
            name: format!("hp-group-{}", uuid::Uuid::new_v4()),
            command: "node".to_owned(),
            args: vec![
                script.to_string_lossy().into_owned(),
                pid_file.to_string_lossy().into_owned(),
            ],
            env: Vec::new(),
            languages: vec![(".rs".to_owned(), "rust".to_owned())],
            workspace_folder: None,
            initialization_options: Value::Null,
            settings: None,
            startup_timeout: Some(Duration::from_secs(5)),
            shutdown_timeout: Some(Duration::from_millis(200)),
            restart_on_crash: None,
            max_restarts: None,
        };
        let server_arc = Server::start(&config, &MockHost::new(&dir), interrupt_epoch())
            .expect("the fake server starts")
            .into_registered();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pid_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("the fake recorded its grandchild")
            .trim()
            .parse()
            .expect("a pid");
        lock_server(&server_arc).shutdown();
        // A fixed sleep races the reparented grandchild's own reap; poll.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut alive = true;
        while alive && Instant::now() < deadline {
            alive = rustix::process::Pid::from_raw(pid)
                .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok());
            if alive {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        std::fs::remove_dir_all(&dir).ok();
        assert!(!alive, "the grandchild {pid} survived a clean server exit");
    }

    /// A reload's sweep deregisters the servers that existed when it ran; a
    /// server acquired after it is untouched (the ordering hole the sweep's
    /// synchronous deregistration closes).
    #[test]
    fn a_server_acquired_after_a_reload_sweep_survives() {
        let _manager = manager_test_lock();
        let old_name = format!("hp-sweep-old-{}", uuid::Uuid::new_v4());
        let (old, _old_replies, _old_writer) = fake_server(&old_name);
        manager_guard().servers.insert(project_key(&old_name), old.clone());
        schedule_reload_sweep();
        assert!(
            !manager_guard().servers.contains_key(&project_key(&old_name)),
            "the sweep deregistered the server it saw"
        );
        let new_name = format!("hp-sweep-new-{}", uuid::Uuid::new_v4());
        let (new, _new_replies, _new_writer) = fake_server(&new_name);
        manager_guard().servers.insert(project_key(&new_name), new.clone());
        // The stopped set is fixed at sweep time; let the worker finish.
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            manager_guard().servers.contains_key(&project_key(&new_name)),
            "the sweep killed a server acquired after it"
        );
        manager_guard().servers.remove(&project_key(&new_name));
        stop_and_reap(&new);
    }

    /// An `lsp.json` server's command, args, env values and workspaceFolder
    /// expand `${CLAUDE_PROJECT_DIR}` and `${NAME}`; `settings` and
    /// `initializationOptions` stay literal.
    #[test]
    fn lsp_configs_expand_the_measured_fields_only() {
        let root = std::env::temp_dir().join(format!("hp-lsp-expand-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("lsp.json");
        std::fs::write(
            &path,
            json!({
                "srv": {
                    "command": "${HOME}/bin/server",
                    "args": ["--cwd", "${CLAUDE_PROJECT_DIR}", "--fallback=${HP_NEVER_SET_VALUE:-dflt}"],
                    "env": {"FROM_ENV": "${HOME}"},
                    "extensionToLanguage": {".rs": "rust"},
                    "workspaceFolder": "${CLAUDE_PROJECT_DIR}/ws",
                    "settings": {"s": "${CLAUDE_PROJECT_DIR}"},
                    "initializationOptions": {"i": "${HOME}"},
                }
            })
            .to_string(),
        )
        .unwrap();
        let work = MockHost::new(Path::new("/work/project"));
        let configs = load_lsp_config_file(&path, &work, ConfigScope::Project);
        assert_eq!(configs.len(), 1);
        let config = &configs[0];
        let home = std::env::var("HOME").expect("the test environment has HOME");
        assert_eq!(config.name, "srv");
        assert_eq!(config.command, format!("{home}/bin/server"));
        assert_eq!(config.args, vec!["--cwd", "/work/project", "--fallback=dflt"]);
        assert!(config.env.contains(&("FROM_ENV".to_owned(), home)), "the ${{NAME}} form expands");
        assert!(
            config.env.contains(&("CLAUDE_PROJECT_DIR".to_owned(), "/work/project".to_owned()))
        );
        assert_eq!(config.workspace_folder.as_deref(), Some(Path::new("/work/project/ws")));
        assert_eq!(
            config.settings,
            Some(json!({"s": "${CLAUDE_PROJECT_DIR}"})),
            "settings are not expanded"
        );
        assert_eq!(
            config.initialization_options,
            json!({"i": "${HOME}"}),
            "initializationOptions are not expanded"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The project file is re-read on every lookup, so a changed file answers
    /// the next call; an invalid file in one scope does not drop the other.
    #[test]
    fn lsp_config_scopes_skip_invalid_files_and_reread() {
        let _manager = manager_test_lock();
        let base = std::env::temp_dir().join(format!("hp-lsp-scope-{}", uuid::Uuid::new_v4()));
        let user = base.join("user");
        let root = base.join("project");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let host = MockHost::with_config_dir(&root, &user);
        std::fs::write(user.join("lsp.json"), "{not json").unwrap();
        std::fs::write(
            root.join(".claude/lsp.json"),
            r#"{"proj":{"command":"project-server-a","extensionToLanguage":{".rs":"rust"}}}"#,
        )
        .unwrap();
        let first = server_configs(&host);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].name, "proj");
        assert_eq!(first[0].command, "project-server-a");
        // A valid user file leads the project file; the first server per
        // extension wins.
        std::fs::write(
            user.join("lsp.json"),
            r#"{"user":{"command":"user-server","extensionToLanguage":{".rs":"rust"}}}"#,
        )
        .unwrap();
        let ordered = server_configs(&host);
        let names: Vec<&str> = ordered.iter().map(|config| config.name.as_str()).collect();
        assert_eq!(names, vec!["user", "proj"]);
        let chosen = config_for(Path::new("x.rs"), &ordered).expect("a server handles .rs");
        assert_eq!(chosen.name, "user");
        // Rewriting the project file answers the next read: the cache is
        // keyed by each file's mtime and size, so the edited file misses.
        std::fs::write(
            root.join(".claude/lsp.json"),
            r#"{"proj":{"command":"project-server-replacement","extensionToLanguage":{".rs":"rust"}}}"#,
        )
        .unwrap();
        let reread = server_configs(&host);
        assert!(reread.iter().any(|config| {
            config.name == "proj" && config.command == "project-server-replacement"
        }));
        std::fs::remove_dir_all(&base).ok();
    }

    /// Measured 2026-12-25 (F634): malformed `workspace/configuration`
    /// requests error with `-32603` and the reference's JS messages
    /// while valid section shapes resolve as `qWr` does.
    #[test]
    fn workspace_configuration_requests_match_the_reference_answers_and_errors() {
        let reply = |settings: Option<Value>, params: Option<Value>| {
            configuration_reply(&json!(900), settings.as_ref(), params.as_ref())
        };
        let settings = json!({"section": {"a": 1}});
        let params = |items: Value| Some(json!({"items": items}));
        assert_eq!(
            reply(Some(settings.clone()), params(json!([{"section": "section"}]))),
            json!({"jsonrpc": "2.0", "id": 900, "result": [{"a": 1}]})
        );
        let dotted = json!({"a": {"b": {"c": 1}}});
        assert_eq!(
            reply(Some(dotted), params(json!([{"section": "a.b"}])))["result"],
            json!([{"c": 1}])
        );
        let deep = json!({"a": {"b": 1}});
        assert_eq!(
            reply(Some(deep), params(json!([{"section": "a.b.c"}])))["result"],
            json!([null])
        );
        let whole = json!({"a": 1});
        assert_eq!(
            reply(Some(whole.clone()), params(json!([{"section": ""}])))["result"],
            json!([{"a": 1}])
        );
        assert_eq!(reply(Some(whole.clone()), params(json!([{}])))["result"], json!([{"a": 1}]));
        let multi = json!({"a": {"b": 2}, "other": true});
        assert_eq!(
            reply(
                Some(multi),
                params(json!([{"section": "a"}, {"section": "missing"}, {"section": "a.b"}])),
            )["result"],
            json!([{"b": 2}, null, 2])
        );
        assert_eq!(reply(None, params(json!([{"section": "x"}])))["result"], json!([null]));
        assert_eq!(reply(Some(whole.clone()), params(json!([])))["result"], json!([]));
        assert_eq!(
            configuration_reply(
                &json!("cfg-str"),
                Some(&settings),
                Some(&json!({"items": [{"section": "section"}]})),
            ),
            json!({"jsonrpc": "2.0", "id": "cfg-str", "result": [{"a": 1}]})
        );
        assert_eq!(
            configuration_reply(
                &json!(0),
                Some(&settings),
                Some(&json!({"items": [{"section": "section"}]})),
            ),
            json!({"jsonrpc": "2.0", "id": 0, "result": [{"a": 1}]})
        );
        let error_message = |params: Option<Value>, settings: Option<Value>| {
            let reply = configuration_reply(&json!(900), settings.as_ref(), params.as_ref());
            assert_eq!(reply["error"]["code"], json!(-32603), "{reply}");
            reply["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .strip_prefix("Request workspace/configuration failed with message: ")
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(
            error_message(params(json!([{"section": null}])), Some(settings.clone())),
            "null is not an object (evaluating 'n.split')"
        );
        assert_eq!(
            error_message(params(json!([{"section": 5}])), Some(settings.clone())),
            "n.split is not a function. (In 'n.split(\".\")', 'n.split' is undefined)"
        );
        assert_eq!(
            error_message(Some(json!({})), Some(settings.clone())),
            "undefined is not an object (evaluating 'pt.items.map')"
        );
        assert_eq!(
            error_message(None, Some(settings.clone())),
            "undefined is not an object (evaluating 'pt.items.map')"
        );
        assert_eq!(
            error_message(Some(json!({"items": "x"})), Some(settings.clone())),
            "pt.items.map is not a function. (In 'pt.items.map((_t)=>_t.section??\"<root>\")', 'pt.items.map' is undefined)"
        );
        assert_eq!(
            error_message(Some(Value::Null), Some(settings.clone())),
            "null is not an object (evaluating 'pt.items.map')"
        );
        assert_eq!(
            error_message(Some(json!({"items": null})), Some(settings.clone())),
            "null is not an object (evaluating 'pt.items.map')"
        );
        assert_eq!(
            error_message(params(json!([null])), Some(settings.clone())),
            "null is not an object (evaluating '_t.section')"
        );
        assert_eq!(
            error_message(params(json!([{"section": "section"}, null])), Some(settings)),
            "null is not an object (evaluating '_t.section')"
        );
    }

    /// Measured 2026-12-25 (F629): spawn failure sentences carry the command
    /// and unquoted args on Bun's first line and its own posix_spawn sentence;
    /// a workspaceFolder that is a file answers the reference's detached-handle
    /// TypeError.
    #[test]
    fn spawn_failures_match_the_measured_sentences() {
        let config = |command: &str, args: &[&str]| ServerConfig {
            scope: ConfigScope::Project,
            name: "good".to_owned(),
            command: command.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: Vec::new(),
            languages: vec![(".rs".to_owned(), "rust".to_owned())],
            workspace_folder: None,
            initialization_options: Value::Null,
            settings: None,
            startup_timeout: None,
            shutdown_timeout: None,
            restart_on_crash: None,
            max_restarts: None,
        };
        let enoent = std::io::Error::from_raw_os_error(libc::ENOENT);
        let missing = config("/nonexistent/hp-lsp-missing-binary", &["--one", "--two"]);
        assert_eq!(
            spawn_failure(&missing, &enoent),
            "Command failed with ENOENT: /nonexistent/hp-lsp-missing-binary --one --two\nENOENT: no such file or directory, posix_spawn '/nonexistent/hp-lsp-missing-binary'"
        );
        let quoted = config("/nonexistent/hp-lsp-missing-binary", &["a b", "c\"d"]);
        assert_eq!(
            spawn_failure(&quoted, &enoent),
            "Command failed with ENOENT: /nonexistent/hp-lsp-missing-binary a b c\"d\nENOENT: no such file or directory, posix_spawn '/nonexistent/hp-lsp-missing-binary'"
        );
        assert_eq!(
            spawn_failure(&config("missing", &[]), &enoent),
            "Command failed with ENOENT: missing\nENOENT: no such file or directory, posix_spawn 'missing'"
        );
        let eacces = std::io::Error::from_raw_os_error(libc::EACCES);
        assert_eq!(
            spawn_failure(&config("noexec", &["--one"]), &eacces),
            "Command failed with EACCES: noexec --one\nEACCES: permission denied, posix_spawn 'noexec'"
        );
        let enotdir = std::io::Error::from_raw_os_error(libc::ENOTDIR);
        assert_eq!(
            spawn_failure(&config("node", &[]), &enotdir),
            "undefined is not an object (evaluating 'this.#handle')"
        );

        let root = std::env::temp_dir().join(format!("hp-lsp-spawn-fail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("fixture dir");
        let noexec = root.join("noexec");
        std::fs::write(&noexec, "#!/bin/sh\nexit 0\n").expect("noexec script");
        let mut non_exec = config(&noexec.to_string_lossy(), &["--one"]);
        non_exec.name = format!("hp-noexec-{}", uuid::Uuid::new_v4());
        let failure = Server::start(&non_exec, &MockHost::new(&root), interrupt_epoch())
            .err()
            .expect("a non-executable command fails to spawn");
        assert_eq!(
            failure,
            format!(
                "Command failed with EACCES: {} --one\nEACCES: permission denied, posix_spawn '{}'",
                noexec.to_string_lossy(),
                noexec.to_string_lossy()
            )
        );
        let source = root.join("src.rs");
        std::fs::write(&source, "fn main() {}\n").expect("file workspace folder");
        let mut file_folder = config("/bin/true", &[]);
        file_folder.name = format!("hp-enotdir-{}", uuid::Uuid::new_v4());
        file_folder.workspace_folder = Some(source.clone());
        let failure = Server::start(&file_folder, &MockHost::new(&root), interrupt_epoch())
            .err()
            .expect("a file workspaceFolder fails to spawn");
        assert_eq!(failure, "undefined is not an object (evaluating 'this.#handle')");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Measured 2026-12-25 (F627): the read gate's refusal names the lexical
    /// resolved path in its first clause while the rule/symlink identity stays
    /// canonical.
    #[test]
    fn validate_shown_path_is_the_lexical_path_through_a_symlink() {
        let root = std::env::temp_dir().join(format!("hp-lsp-shown-{}", uuid::Uuid::new_v4()));
        let cwd = root.join("cwd");
        let outside = root.join("outside");
        std::fs::create_dir_all(cwd.join("src")).expect("source dir");
        std::fs::create_dir_all(&outside).expect("outside dir");
        std::fs::write(outside.join("x.rs"), "fn outside() {}\n").expect("outside source");
        std::os::unix::fs::symlink(outside.join("x.rs"), cwd.join("src/extlink.rs"))
            .expect("outside symlink");
        let host = MockHost::new(&cwd);
        let input = json!({
            "operation": "goToDefinition",
            "filePath": "src/extlink.rs",
            "line": 1,
            "character": 1,
        });
        let validated = validate(&input, &host).expect("the symlink target validates");
        assert_eq!(
            validated.shown_path,
            validated.lexical.to_string_lossy(),
            "the refusal first clause names the lexical resolved path"
        );
        assert!(validated.shown_path.ends_with("src/extlink.rs"), "{}", validated.shown_path);
        assert!(
            validated.check_path.ends_with("outside/x.rs"),
            "the rule/symlink check stays canonical: {}",
            validated.check_path.display()
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Safe and simple modes skip LSP discovery: no configured server
    /// registers, the advertisement is off, and execution and sync resolve
    /// no server even with a valid project `lsp.json`.
    #[test]
    fn safe_and_simple_modes_skip_lsp_configs() {
        let _manager = manager_test_lock();
        let base = std::env::temp_dir().join(format!("hp-lsp-reduced-{}", uuid::Uuid::new_v4()));
        let user = base.join("user");
        let root = base.join("project");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let host = MockHost::with_config_dir(&root, &user);
        let reduced = MockHost::with_config_dir(&root, &user).with_discovery_reduced(true);
        std::fs::write(
            root.join(".claude/lsp.json"),
            r#"{"srv":{"command":"true","extensionToLanguage":{".rs":"rust"}}}"#,
        )
        .unwrap();
        std::fs::write(root.join("x.rs"), "fn main() {}\n").unwrap();
        // Control: outside the reduced modes the server registers.
        assert!(has_registered_servers(&host));
        assert!(!server_configs(&host).is_empty());
        assert!(
            server_configs(&reduced).is_empty(),
            "a reduced-discovery mode registers no LSP configs"
        );
        assert!(!has_registered_servers(&reduced));
        let input = json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
        let executed = run_operation(&reduced, &input);
        let text = outcome_text(executed);
        assert!(text.contains("No LSP server available for file type: .rs"), "{text}");
        assert!(did_change(&root.join("x.rs"), "changed\n", &reduced).is_ok());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn reference_results_group_by_file() {
        let cwd = Path::new("/work");
        let references = json!([
            {"uri": "file:///work/a.rs", "range": {"start": {"line": 0, "character": 2}}},
            {"uri": "file:///work/b.rs", "range": {"start": {"line": 4, "character": 0}}},
            {"uri": "file:///work/a.rs", "range": {"start": {"line": 7, "character": 1}}},
        ]);
        // The reference's group header carries its own leading newline, so a
        // blank line separates the count from the first file.
        assert_eq!(
            format_references(Some(&references), Some(cwd)).expect("valid formatting"),
            "Found 3 references across 2 files:\n\na.rs:\n  Line 1:3\n  Line 8:2\n\nb.rs:\n  Line 5:1"
        );
        assert_eq!(
            format_references(Some(&json!([])), Some(cwd)).expect("valid formatting"),
            "No references found. This may occur if the symbol has no usages, or if the LSP server has not fully indexed the workspace."
        );
    }

    #[test]
    fn symbol_results_carry_kinds_lines_and_counts() {
        let cwd = Path::new("/work");
        let tree = json!([
            {"name": "mod", "kind": 2, "range": {"start": {"line": 0}}, "children": [
                {"name": "run", "kind": 12, "detail": "() -> bool", "range": {"start": {"line": 2}}, "children": []}
            ]}
        ]);
        assert_eq!(
            format_document_symbols(Some(&tree), Some(cwd)).expect("valid formatting"),
            "Document symbols:\nmod (Module) - Line 1\n  run (Function) () -> bool - Line 3"
        );
        assert_eq!(checked_symbol_count(tree.as_array().unwrap()).expect("valid symbols"), 2);
        let workspace = json!([
            {"name": "run", "kind": 12, "containerName": "crate", "location": {"uri": "file:///work/a.rs", "range": {"start": {"line": 2}}}},
            {"name": "mod", "kind": 2, "location": {"uri": "file:///work/a.rs", "range": {"start": {"line": 0}}}}
        ]);
        assert_eq!(
            format_workspace_symbols(Some(&workspace), Some(cwd)).expect("valid formatting"),
            "Found 2 symbols in workspace:\n\na.rs:\n  run (Function) - Line 3 in crate\n  mod (Module) - Line 1"
        );
        assert_eq!(
            format_document_symbols(Some(&json!([])), Some(cwd)).expect("valid formatting"),
            "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file."
        );
    }

    #[test]
    fn hover_and_call_hierarchy_results_match() {
        let cwd = Path::new("/work");
        let hover = json!({"contents": {"kind": "markdown", "value": "`fn run()`"}, "range": {"start": {"line": 4, "character": 0}}});
        assert_eq!(
            format_hover(Some(&hover), Some(cwd)).expect("valid formatting").expect("hover text"),
            "Hover info at 5:1:\n\n`fn run()`"
        );
        let empty = format_call_hierarchy(Some(&json!([])), Some(cwd)).expect("valid formatting");
        assert_eq!(empty, "No call hierarchy item found at this position");
        let incoming = json!([
            {"from": {"name": "main", "kind": 12, "uri": "file:///work/main.rs", "range": {"start": {"line": 9}}}, "fromRanges": [{"start": {"line": 10, "character": 4}}]}
        ]);
        assert_eq!(
            format_incoming_calls(Some(&incoming), Some(cwd)).expect("valid formatting"),
            "Found 1 incoming call:\n\nmain.rs:\n  main (Function) - Line 10 [calls at: 11:5]"
        );
        let outgoing = json!([
            {"to": {"name": "helper", "kind": 12, "uri": "file:///work/out.rs", "range": {"start": {"line": 1}}}, "fromRanges": []}
        ]);
        assert_eq!(
            format_outgoing_calls(Some(&outgoing), Some(cwd)).expect("valid formatting"),
            "Found 1 outgoing call:\n\nout.rs:\n  helper (Function) - Line 2"
        );
    }

    fn answered_result(outcome: NativeOutcome) -> NativeResult {
        match outcome {
            NativeOutcome::Answered(result) => result,
            other => panic!("the LSP answer is a successful result, got {other:?}"),
        }
    }

    /// Measured 2026-12-25 (F636): malformed server result objects crash the
    /// reference formatter; the tool answers `Error performing <operation>:
    /// <JS TypeError>` and drops resultCount/fileCount.
    #[test]
    fn malformed_lsp_results_surface_the_reference_type_errors() {
        let cwd = Path::new("/work");
        let cases = [
            (
                "goToDefinition",
                json!({"uri": "file:///work/src/lib.rs"}),
                "Error performing goToDefinition: undefined is not an object (evaluating 'e.range.start')",
            ),
            (
                "findReferences",
                json!({"uri": "file:///work/src/lib.rs", "range": {"start": {"line": 0, "character": 0}}}),
                "Error performing findReferences: s.filter is not a function. (In 's.filter((h)=>!h||!h.uri)', 's.filter' is undefined)",
            ),
            (
                "findReferences",
                json!([{"uri": "file:///work/src/lib.rs"}]),
                "Error performing findReferences: undefined is not an object (evaluating 'e.range.start')",
            ),
            (
                "hover",
                json!({}),
                "Error performing hover: undefined is not an Object. (evaluating '\"kind\"in e')",
            ),
            (
                "incomingCalls",
                json!([{"from": {"name": "x", "kind": 12, "uri": "file:///work/src/lib.rs"}}]),
                "Error performing incomingCalls: undefined is not an object (evaluating 'h.from.range.start')",
            ),
            (
                "outgoingCalls",
                json!([{"to": {"name": "x", "kind": 12, "uri": "file:///work/src/lib.rs"}}]),
                "Error performing outgoingCalls: undefined is not an object (evaluating 'h.to.range.start')",
            ),
            (
                "documentSymbol",
                json!([{"name": "s", "kind": 12}]),
                "Error performing documentSymbol: undefined is not an object (evaluating 'e.range.start')",
            ),
            (
                "workspaceSymbol",
                json!([{"name": "s", "kind": 12, "location": {"uri": "file:///work/src/lib.rs"}}]),
                "Error performing workspaceSymbol: undefined is not an object (evaluating 'v.location.range.start')",
            ),
        ];
        for (operation, value, expected) in cases {
            let result = answered_result(formatted_outcome(operation, &value, cwd, "src/lib.rs"));
            assert_eq!(result.text(), expected, "{operation}: {value}");
            let data = result.tool_use_result.expect("a structured result");
            assert!(data.get("resultCount").is_none(), "{data}");
            assert!(data.get("fileCount").is_none(), "{data}");
        }
    }

    /// Measured 2026-12-25 (F637): a missing URI renders `<unknown location>`
    /// and is excluded from the counts; a missing symbol name renders
    /// `undefined`.
    #[test]
    fn missing_names_and_uris_render_as_undefined_and_unknown_location() {
        let cwd = Path::new("/work");
        let definition = answered_result(formatted_outcome(
            "goToDefinition",
            &json!({"range": {"start": {"line": 0, "character": 0}}}),
            cwd,
            "src/lib.rs",
        ));
        assert_eq!(definition.text(), "Defined in <unknown location>:1:1");
        let data = definition.tool_use_result.expect("a structured result");
        assert_eq!(data["resultCount"], json!(0), "{data}");
        assert_eq!(data["fileCount"], json!(0), "{data}");
        let symbol = answered_result(formatted_outcome(
            "workspaceSymbol",
            &json!([{
                "kind": 12,
                "location": {"uri": "file:///work/src/lib.rs", "range": {"start": {"line": 0, "character": 0}}}
            }]),
            cwd,
            "src/lib.rs",
        ));
        assert_eq!(
            symbol.text(),
            "Found 1 symbol in workspace:\n\nsrc/lib.rs:\n  undefined (Function) - Line 1"
        );
        let data = symbol.tool_use_result.expect("a structured result");
        assert_eq!(data["resultCount"], json!(1), "{data}");
        assert_eq!(data["fileCount"], json!(1), "{data}");
    }

    /// Measured 2026-12-25 (F638): hover contents `{kind:"markdown"}` has an
    /// undefined `value`; the tool_result is the no-output placeholder and
    /// tool_use_result omits `result` while keeping the counts.
    #[test]
    fn hover_contents_without_value_omits_result() {
        let result = answered_result(formatted_outcome(
            "hover",
            &json!({"contents": {"kind": "markdown"}}),
            Path::new("/work"),
            "src/lib.rs",
        ));
        assert_eq!(result.text(), "(LSP completed with no output)");
        let data = result.tool_use_result.expect("a structured result");
        assert!(data.get("result").is_none(), "{data}");
        assert_eq!(data["resultCount"], json!(1), "{data}");
        assert_eq!(data["fileCount"], json!(1), "{data}");
        assert_eq!(
            serde_json::to_string(&data).expect("serializes"),
            "{\"operation\":\"hover\",\"filePath\":\"src/lib.rs\",\"resultCount\":1,\"fileCount\":1}"
        );
    }

    /// Measured 2026-11-19: a non-object input is spread into an object
    /// before the schema sees it, and a number past the safe-integer bound is
    /// a range issue on the `int` origin rather than a type issue.
    #[test]
    fn the_lsp_schema_spreads_a_non_object_and_bounds_its_integers() {
        let invalid = validate_input(&json!("hello")).expect("a string is refused");
        assert!(
            invalid.content.starts_with(
                "<tool_use_error>InputValidationError: LSP failed due to the following issues:\nAn unexpected parameter `0` was provided\nAn unexpected parameter `1` was provided\n"
            ),
            "{}",
            invalid.content
        );
        assert!(
            invalid.content.contains(
                "The parameter `filePath` type is expected as `string` but provided as `unknown`"
            ),
            "{}",
            invalid.content
        );
        let issues: Value =
            serde_json::from_str(&invalid.tool_use_result["InputValidationError: ".len()..])
                .expect("the issue array parses");
        let codes: Vec<&str> = issues
            .as_array()
            .expect("issues")
            .iter()
            .map(|issue| issue["code"].as_str().expect("code"))
            .collect();
        assert_eq!(
            codes,
            ["invalid_value", "invalid_type", "invalid_type", "invalid_type", "unrecognized_keys"],
            "{issues}"
        );
        assert_eq!(issues[4]["keys"], json!(["0", "1", "2", "3", "4"]));
        // JavaScript spreads UTF-16 code units: an astral character is two
        // keys, not one.
        let astral = validate_input(&json!("\u{1F600}")).expect("an astral input is refused");
        let astral_issues: Value =
            serde_json::from_str(&astral.tool_use_result["InputValidationError: ".len()..])
                .expect("the issue array parses");
        let astral_keys =
            astral_issues.as_array().expect("issues").last().expect("an issue")["keys"].clone();
        assert_eq!(astral_keys, json!(["0", "1"]));
        let valid = |line: Value| {
            validate_input(
                &json!({"operation": "goToDefinition", "filePath": "a.rs", "line": line, "character": 1}),
            )
        };
        // The bound is inclusive; one past it is too big.
        assert!(valid(json!(9_007_199_254_740_991_u64)).is_none());
        let too_big = valid(json!(9_007_199_254_740_992_u64)).expect("one past the bound");
        assert!(
            too_big.tool_use_result.contains("\"code\": \"too_big\""),
            "{}",
            too_big.tool_use_result
        );
        assert!(
            too_big.tool_use_result.contains("\"maximum\": 9007199254740991"),
            "{}",
            too_big.tool_use_result
        );
        assert!(
            too_big.tool_use_result.contains("\"origin\": \"int\",\n    \"inclusive\": true"),
            "{}",
            too_big.tool_use_result
        );
        // A large negative value fails the safe bound and the positive bound,
        // in that order.
        let negative = valid(json!(-1e20)).expect("a huge negative");
        let issues: Value =
            serde_json::from_str(&negative.tool_use_result["InputValidationError: ".len()..])
                .expect("the issue array parses");
        let issues = issues.as_array().expect("issues");
        assert_eq!(issues.len(), 2, "{}", negative.tool_use_result);
        assert_eq!(issues[0]["minimum"], json!(-9_007_199_254_740_991_i64));
        assert_eq!(issues[0]["note"], json!("Integers must be within the safe integer range."));
        assert_eq!(issues[1]["minimum"], json!(0));
        assert_eq!(issues[1]["inclusive"], json!(false));
    }

    /// `with_scope` restores the previous scope on a normal return, on a
    /// nested call and when the closure panics: a panicking turn cannot
    /// leave a stale scope installed for the next dispatch on its thread.
    #[test]
    fn with_scope_restores_the_previous_scope_on_return_nesting_and_panic() {
        let outer = InterruptScope::new();
        outer.fire(Denial::DEFAULT);
        outer.fire(Denial::DEFAULT);
        let inner = InterruptScope::new();
        inner.fire(Denial::DEFAULT);
        assert_eq!(interrupt_epoch().turn, 0, "no scope outside with_scope");
        with_scope(&outer, || {
            assert_eq!(interrupt_epoch().turn, outer.epoch());
            with_scope(&inner, || {
                assert_eq!(interrupt_epoch().turn, inner.epoch());
            });
            assert_eq!(
                interrupt_epoch().turn,
                outer.epoch(),
                "leaving a nested scope restores the outer one"
            );
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_scope(&inner, || panic!("scope panic"));
            }));
            assert!(panicked.is_err(), "the closure panicked");
            assert_eq!(
                interrupt_epoch().turn,
                outer.epoch(),
                "a panic in the closure restores the previous scope"
            );
        });
        assert_eq!(interrupt_epoch().turn, 0, "leaving the outer scope restores none");
    }

    #[test]
    fn request_mapping_converts_to_zero_based_positions() {
        let input = json!({"line": 3, "character": 5, "query": "run"});
        let (method, params) =
            request_for("goToDefinition", "file:///w/a.rs", &input).expect("a request");
        assert_eq!(method, "textDocument/definition");
        assert_eq!(params["position"], json!({"line": 2, "character": 4}));
        let (method, params) =
            request_for("findReferences", "file:///w/a.rs", &input).expect("a request");
        assert_eq!(method, "textDocument/references");
        assert_eq!(params["context"], json!({"includeDeclaration": true}));
        let (method, params) =
            request_for("workspaceSymbol", "file:///w/a.rs", &input).expect("a request");
        assert_eq!(method, "workspace/symbol");
        assert_eq!(params, json!({"query": "run"}));
        let (method, _) =
            request_for("incomingCalls", "file:///w/a.rs", &input).expect("a request");
        assert_eq!(method, "textDocument/prepareCallHierarchy");
        let (method, params) =
            request_for("documentSymbol", "file:///w/a.rs", &input).expect("a request");
        assert_eq!(method, "textDocument/documentSymbol");
        assert_eq!(params["textDocument"]["uri"], "file:///w/a.rs");
    }

    /// An unknown operation is refused rather than falling back to a
    /// definition request: the schema refuses it first, and a direct caller
    /// of `execute` gets a failed result without starting a configured
    /// server.
    #[test]
    fn an_unknown_lsp_operation_is_refused() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-unknown-op-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".claude")).expect("project config dir");
        let script = write_recording_lsp_script(&root);
        let log = root.join("server.log");
        std::fs::write(
            root.join(".claude/lsp.json"),
            json!({
                "srv": {
                    "command": "node",
                    "args": [script.to_string_lossy(), log.to_string_lossy()],
                    "extensionToLanguage": {".rs": "rust"},
                }
            })
            .to_string(),
        )
        .expect("lsp config");
        std::fs::write(root.join("x.rs"), "fn main() {}\n").expect("source file");
        let host = MockHost::new(&root);
        let configs = server_configs(&host);
        assert_eq!(
            config_for(Path::new("x.rs"), &configs).map(|config| config.key()),
            Some(project_key("srv")),
            "the fixture config resolves a server for the file"
        );
        let input = json!({"operation": "explode", "filePath": "x.rs", "line": 1, "character": 1});
        let validated = validate(&input, &host).expect("the file validates");
        let executed = execute(&input, &validated, &host);
        let NativeOutcome::Answered(result) = executed else {
            panic!("an unknown operation answers a failed result, got {executed:?}");
        };
        assert!(result.is_error, "the unknown operation is a failed result");
        assert_eq!(result.tool_use_result, None);
        assert_eq!(result.text(), "Unknown LSP operation: 'explode'");
        assert_eq!(request_for("explode", "file:///x.rs", &json!({})), None);
        assert!(!manager_guard().servers.contains_key(&project_key("srv")));
        assert!(
            !log.exists(),
            "the unknown operation must not start the configured server: {:?}",
            read_json_log(&log)
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn file_uris_round_trip_and_encode_specials() {
        assert_eq!(file_uri(Path::new("/work/a b.rs")), "file:///work/a%20b.rs");
        assert_eq!(uri_path("file:///work/a%20b.rs"), "/work/a b.rs");
        assert_eq!(display_uri("file:///work/src/lib.rs", Some(Path::new("/work"))), "src/lib.rs");
        assert_eq!(display_uri("file:///other/lib.rs", Some(Path::new("/work"))), "/other/lib.rs");
        assert_eq!(
            location_label(
                &json!({"uri": "file:///work/src/lib.rs", "range": {"start": {"line": 0, "character": 0}}}),
                Some(Path::new("/work"))
            )
            .expect("valid location"),
            "src/lib.rs:1:1"
        );
    }

    /// The configured shutdown timeout is clamped to the session's bounded
    /// teardown; an absent value defaults to 500 ms.
    #[test]
    fn the_shutdown_timeout_is_clamped() {
        assert_eq!(shutdown_timeout(None), Duration::from_millis(500));
        assert_eq!(shutdown_timeout(Some(Duration::from_millis(200))), Duration::from_millis(200));
        assert_eq!(
            shutdown_timeout(Some(Duration::from_secs(60))),
            Duration::from_secs(5),
            "a configured timeout cannot hold the session open"
        );
    }

    /// A relative `workspaceFolder` resolves against the host's working
    /// directory (never `std::env::current_dir`), so the initialize handshake
    /// carries that join as `rootUri`/`rootPath`.
    #[test]
    fn a_relative_workspace_folder_resolves_against_the_host_cwd() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-relative-folder-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        std::fs::create_dir_all(project.join("ws")).expect("relative workspace folder");
        let script = write_recording_lsp_script(&root);
        let log = root.join("server.log");
        std::fs::write(
            project.join(".claude/lsp.json"),
            json!({
                "srv": {
                    "command": "node",
                    "args": [script.to_string_lossy(), log.to_string_lossy()],
                    "extensionToLanguage": {".rs": "rust"},
                    "workspaceFolder": "ws",
                }
            })
            .to_string(),
        )
        .expect("lsp config");
        std::fs::write(project.join("x.rs"), "fn main() {}\n").expect("rust source");
        let host = MockHost::new(&project);
        let outcome = run_operation(
            &host,
            &json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1}),
        );
        assert!(
            matches!(outcome, NativeOutcome::Answered(ref result) if !result.is_error),
            "{outcome:?}"
        );
        let entries = read_json_log(&log);
        let initialize = entries
            .iter()
            .find(|entry| entry["event"] == "initialize")
            .expect("the server recorded its initialize params");
        let workspace = project.join("ws");
        assert_eq!(initialize["rootUri"], file_uri(&workspace), "{initialize}");
        assert_eq!(initialize["rootPath"], "ws", "{initialize}");
        assert_eq!(initialize["workspaceFolders"][0]["uri"], file_uri(&workspace), "{initialize}");
        assert_eq!(initialize["workspaceFolders"][0]["name"], "ws", "{initialize}");
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    /// Measured 2026-12-25 (F628): `rootPath` is the expanded configured
    /// workspaceFolder string as written; `rootUri`/workspace folder URI are
    /// `pathToFileURL` of it (lexically normalized, trailing slash kept); the
    /// folder name is `path.basename`, empty for `/`.
    #[test]
    fn initialize_workspace_fields_follow_the_configured_spelling() {
        let cwd = Path::new("/root/cwd");
        let fields = |folder: Option<&str>| workspace_initialize_fields(cwd, folder.map(Path::new));
        assert_eq!(
            fields(Some("ws")),
            ("ws".to_owned(), "file:///root/cwd/ws".to_owned(), "ws".to_owned())
        );
        assert_eq!(
            fields(Some("../outside")),
            ("../outside".to_owned(), "file:///root/outside".to_owned(), "outside".to_owned())
        );
        assert_eq!(
            fields(Some("ws/")),
            ("ws/".to_owned(), "file:///root/cwd/ws/".to_owned(), "ws".to_owned())
        );
        assert_eq!(fields(Some("/")), ("/".to_owned(), "file:///".to_owned(), String::new()));
        assert_eq!(
            fields(Some("/root/ws")),
            ("/root/ws".to_owned(), "file:///root/ws".to_owned(), "ws".to_owned())
        );
        assert_eq!(
            fields(None),
            ("/root/cwd".to_owned(), "file:///root/cwd".to_owned(), "cwd".to_owned())
        );
    }

    /// The same configured name in the user and project files is two
    /// independent servers: each opens its own file with its own language id
    /// and no server is reused across the scopes.
    #[test]
    fn same_named_user_and_project_servers_stay_independent() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-scope-servers-{}", uuid::Uuid::new_v4()));
        let user = root.join("user");
        let project = root.join("project");
        std::fs::create_dir_all(&user).expect("user config dir");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let host = MockHost::with_config_dir(&project, &user);
        let script = write_recording_lsp_script(&root);
        let user_log = root.join("user.log");
        let project_log = root.join("project.log");
        std::fs::write(
            user.join("lsp.json"),
            json!({
                "rust": {
                    "command": "node",
                    "args": [script.to_string_lossy(), user_log.to_string_lossy()],
                    "extensionToLanguage": {".py": "python"},
                }
            })
            .to_string(),
        )
        .expect("user lsp config");
        std::fs::write(
            project.join(".claude/lsp.json"),
            json!({
                "rust": {
                    "command": "node",
                    "args": [script.to_string_lossy(), project_log.to_string_lossy()],
                    "extensionToLanguage": {".rs": "rust"},
                }
            })
            .to_string(),
        )
        .expect("project lsp config");
        std::fs::write(project.join("a.py"), "print('a')\n").expect("python source");
        std::fs::write(project.join("b.rs"), "fn main() {}\n").expect("rust source");
        let py = run_operation(
            &host,
            &json!({"operation": "hover", "filePath": "a.py", "line": 1, "character": 1}),
        );
        let rs = run_operation(
            &host,
            &json!({"operation": "hover", "filePath": "b.rs", "line": 1, "character": 1}),
        );
        assert!(matches!(py, NativeOutcome::Answered(ref result) if !result.is_error), "{py:?}");
        assert!(matches!(rs, NativeOutcome::Answered(ref result) if !result.is_error), "{rs:?}");
        let user_entries = read_json_log(&user_log);
        let project_entries = read_json_log(&project_log);
        let opened_language = |entries: &[Value]| {
            entries
                .iter()
                .find(|entry| entry["method"] == "textDocument/didOpen")
                .and_then(|entry| entry["languageId"].as_str())
                .map(str::to_owned)
        };
        assert_eq!(
            opened_language(&user_entries).as_deref(),
            Some("python"),
            "the user-scope server opened the Python file: {user_entries:?}"
        );
        assert_eq!(
            opened_language(&project_entries).as_deref(),
            Some("rust"),
            "the project-scope server opened the Rust file: {project_entries:?}"
        );
        let user_pid = user_entries.iter().find_map(|entry| entry["pid"].as_u64());
        let project_pid = project_entries.iter().find_map(|entry| entry["pid"].as_u64());
        assert!(user_pid.is_some() && project_pid.is_some(), "both servers recorded their pid");
        assert_ne!(user_pid, project_pid, "same-named scopes must run two server processes");
        {
            let manager = manager_guard();
            assert!(
                manager
                    .servers
                    .contains_key(&ServerKey { scope: ConfigScope::User, name: "rust".to_owned() }),
                "the user-scope server is registered under its scope"
            );
            assert!(
                manager.servers.contains_key(&project_key("rust")),
                "the project-scope server is registered under its scope"
            );
        }
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    /// Editing a server's configured command in place replaces the live
    /// server rather than reusing the process the previous config started.
    #[test]
    fn editing_a_config_command_replaces_the_live_server() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-config-replace-{}", uuid::Uuid::new_v4()));
        let user = root.join("user");
        let project = root.join("project");
        std::fs::create_dir_all(&user).expect("user config dir");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let host = MockHost::with_config_dir(&project, &user);
        let script = write_recording_lsp_script(&root);
        let first_log = root.join("first.log");
        let second_log = root.join("second.log");
        let first_wrapper = root.join("lsp-server-a");
        let second_wrapper = root.join("lsp-server-replacement-b");
        write_lsp_wrapper(&first_wrapper, &script, &first_log);
        write_lsp_wrapper(&second_wrapper, &script, &second_log);
        let write_config = |command: &Path| {
            std::fs::write(
                project.join(".claude/lsp.json"),
                json!({
                    "srv": {
                        "command": command.to_string_lossy(),
                        "extensionToLanguage": {".rs": "rust"},
                    }
                })
                .to_string(),
            )
            .expect("lsp config");
        };
        write_config(&first_wrapper);
        std::fs::write(project.join("x.rs"), "fn main() {}\n").expect("rust source");
        let input = json!({"operation": "hover", "filePath": "x.rs", "line": 1, "character": 1});
        let first = run_operation(&host, &input);
        assert!(
            matches!(first, NativeOutcome::Answered(ref result) if !result.is_error),
            "{first:?}"
        );
        let first_entries = read_json_log(&first_log);
        let first_pid = first_entries
            .iter()
            .find_map(|entry| entry["pid"].as_u64())
            .expect("the first server recorded its pid");
        assert!(
            first_entries.iter().any(|entry| entry["method"] == "textDocument/didOpen"),
            "the first server opened the file: {first_entries:?}"
        );
        write_config(&second_wrapper);
        let second = run_operation(&host, &input);
        assert!(
            matches!(second, NativeOutcome::Answered(ref result) if !result.is_error),
            "{second:?}"
        );
        let second_entries = read_json_log(&second_log);
        let second_pid = second_entries
            .iter()
            .find_map(|entry| entry["pid"].as_u64())
            .expect("the replaced server recorded its pid");
        assert!(
            second_entries.iter().any(|entry| entry["method"] == "textDocument/didOpen"),
            "the replacement server opened the file: {second_entries:?}"
        );
        assert_ne!(first_pid, second_pid, "the edited command must start a new server process");
        assert_eq!(
            read_json_log(&first_log)
                .iter()
                .filter(|entry| entry["method"] == "textDocument/didOpen")
                .count(),
            1,
            "the old server received no second open"
        );
        {
            let manager = manager_guard();
            let server = manager
                .servers
                .get(&project_key("srv"))
                .expect("the replacement is registered under the same key");
            assert_eq!(
                lock_server(server).config.command,
                second_wrapper.to_string_lossy(),
                "the registered server carries the edited command"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let alive = |pid: u64| {
            i32::try_from(pid).is_ok_and(|raw| {
                rustix::process::Pid::from_raw(raw)
                    .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
            })
        };
        while alive(first_pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(first_pid), "the replaced server was stopped");
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn lsp_frames_follow_the_reference_header_rules_and_split_clean_eof_from_violations() {
        let read = |bytes: &[u8]| {
            let mut reader = BufReader::new(std::io::Cursor::new(bytes.to_vec()));
            read_frame(&mut reader)
        };
        assert_eq!(read(b"Content-Length: 2\r\n\r\n{}").expect("valid frame"), json!({}));
        assert_eq!(
            read(b"content-length: 2\r\nContent-Type: application/json\r\n\r\n{}")
                .expect("lowercase length and Content-Type"),
            json!({})
        );
        // Bytes past the first body stay buffered for the next frame.
        let mut reader = BufReader::new(std::io::Cursor::new(
            b"Content-Length: 2\r\n\r\n{}Content-Length: 7\r\n\r\n{\"a\":1}".to_vec(),
        ));
        assert_eq!(read_frame(&mut reader).expect("first frame"), json!({}));
        assert_eq!(read_frame(&mut reader).expect("second frame"), json!({"a": 1}));
        // Clean stream end at any point of a frame leaves pending requests
        // unresolved rather than disposing the connection.
        assert!(matches!(read(b""), Err(FrameError::Closed)));
        assert!(matches!(read(b"Content-Length: 2\r\n"), Err(FrameError::Closed)));
        assert!(matches!(read(b"Content-Length: 5\r\n\r\n{}"), Err(FrameError::Closed)));
        assert!(matches!(read(b"Content-Length: 1\r\n\r\nx"), Err(FrameError::Malformed)));
        assert!(matches!(read(b"Content-Length: 2\r\n\r\n[]"), Err(FrameError::Malformed)));
        let violation = |bytes: &[u8]| match read(bytes) {
            Err(FrameError::Protocol(message)) => message,
            _ => panic!("expected a protocol violation"),
        };
        assert_eq!(violation(b"banner output\r\n\r\n"), NON_PROTOCOL_HEADER);
        assert_eq!(
            violation(b"Content-Type: text/plain\r\nX-Other: 1\r\n\r\n"),
            NON_PROTOCOL_HEADER
        );
        assert_eq!(violation(b"Content-Type: text/plain\r\n\r\n"), MISSING_CONTENT_LENGTH);
        assert_eq!(violation(b"Content-Length: nope\r\n\r\n"), NON_NUMERIC_CONTENT_LENGTH);
        assert_eq!(violation(b"Content-Length: -1\r\n\r\n"), NON_NUMERIC_CONTENT_LENGTH);
        assert_eq!(violation(b"Content-Length: 33554433\r\n\r\n"), MESSAGE_SIZE_LIMIT);
        assert_eq!(violation(&vec![b'A'; MAX_HEADER_BYTES + 1]), HEADER_SIZE_LIMIT);
        // The exact bound without a terminator waits for more bytes and then
        // sees a clean EOF.
        assert!(matches!(read(&vec![b'A'; MAX_HEADER_BYTES]), Err(FrameError::Closed)));
    }

    #[test]
    fn protocol_violations_dispose_pending_requests_and_follow_restart_policy() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-badframe-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let script = write_crash_lsp_script(&root);
        std::fs::write(project.join("x.rs"), "fn main() {}\n").expect("source file");
        let run_case = |name: &str, fields: Value, calls: usize| {
            let log = root.join(format!("{name}.log"));
            let mut server = serde_json::Map::new();
            server.insert("command".to_owned(), json!("node"));
            server.insert(
                "args".to_owned(),
                json!([script.to_string_lossy(), log.to_string_lossy(), "bad-frame"]),
            );
            server.insert("extensionToLanguage".to_owned(), json!({".rs": "rust"}));
            if let Some(fields) = fields.as_object() {
                for (key, value) in fields {
                    server.insert(key.clone(), value.clone());
                }
            }
            std::fs::write(
                project.join(".claude/lsp.json"),
                json!({"good": Value::Object(server)}).to_string(),
            )
            .expect("lsp config");
            let host = MockHost::new(&project);
            let input = json!({"operation": "goToDefinition", "filePath": "x.rs", "line": 1, "character": 1});
            let mut results = Vec::new();
            for _ in 0..calls {
                results.push(definition_text(run_operation(&host, &input)));
            }
            (results, startup_count(&log))
        };
        let (results, startups) = run_case("bad-restart-off", json!({"restartOnCrash": false}), 2);
        assert_eq!(startups, 1);
        assert_eq!(
            results[0],
            "Error performing goToDefinition: LSP request 'textDocument/definition' failed for server 'good': Pending response rejected since connection got disposed"
        );
        assert_eq!(results[1], format!("Error performing goToDefinition: {NON_PROTOCOL_HEADER}"));
        let (results, startups) = run_case("bad-default", json!({}), 2);
        assert_eq!(startups, 2);
        assert!(results[0].contains("Pending response rejected since connection got disposed"));
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn shutdown_does_not_signal_a_reaped_servers_recycled_group() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-stale-pid-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("fixture dir");
        let script = write_crash_lsp_script(&root);
        let log = root.join("stale.log");
        let config = ServerConfig {
            scope: ConfigScope::Project,
            name: format!("hp-stale-{}", uuid::Uuid::new_v4()),
            command: "node".to_owned(),
            args: vec![
                script.to_string_lossy().into_owned(),
                log.to_string_lossy().into_owned(),
                "exit-once".to_owned(),
            ],
            env: Vec::new(),
            languages: vec![(".rs".to_owned(), "rust".to_owned())],
            workspace_folder: None,
            initialization_options: Value::Null,
            settings: None,
            startup_timeout: Some(Duration::from_secs(5)),
            shutdown_timeout: Some(Duration::from_millis(20)),
            restart_on_crash: Some(false),
            max_restarts: None,
        };
        let server_arc = Server::start(&config, &MockHost::new(&root), interrupt_epoch())
            .expect("the crash server starts")
            .into_registered();
        let mut server = lock_server(&server_arc);
        let failure = server
            .request_with_timeout(
                "textDocument/definition",
                &json!({}),
                Duration::from_secs(2),
                InterruptPolicy::hold(interrupt_epoch()),
            )
            .expect_err("the crashing request fails");
        assert!(failure.message.contains("Pending response rejected"), "{}", failure.message);
        server.wait_classified(Duration::from_millis(200));
        server.sync_crash();
        assert!(
            matches!(lock_child(&server.child).try_wait(), Ok(Some(_))),
            "the exit watcher already reaped the crashed leader"
        );
        // A new process group leader stands in for the stranger group a
        // recycled pid would name; a shutdown that signals without checking
        // the reap kills it.
        let mut sentinel =
            Command::new("sleep").arg("30").process_group(0).spawn().expect("sentinel process");
        let sentinel_pid = sentinel.id();
        server.pid = sentinel_pid;
        server.shutdown();
        assert_eq!(server.pid, 0);
        assert!(
            sentinel.try_wait().expect("sentinel wait").is_none(),
            "shutdown signalled the stale pid's recycled process group"
        );
        let _ = sentinel.kill();
        let _ = sentinel.wait();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_failed_initialized_notify_errors_and_stops_the_child() {
        let _manager = manager_test_lock();
        let name = format!("hp-lsp-notify-{}", uuid::Uuid::new_v4());
        let (server, _replies, frames) = fake_server(&name);
        {
            let mut locked = lock_server(&server);
            let (writer, writer_rx) = std::sync::mpsc::channel();
            drop(writer_rx);
            locked.writer = writer;
            locked.state = ServerState::Running;
            locked.initialized = false;
            let error = locked.notify_initialized().expect_err("the closed stdin fails the notify");
            assert_eq!(error, format!("LSP server '{name}' stdin closed"));
            assert_eq!(locked.state, ServerState::Error);
            assert_eq!(locked.last_error, Some(error));
            assert!(!locked.initialized);
            assert_eq!(locked.pid, 0, "the failed handshake shut the child down");
        }
        drop(frames);
    }

    #[test]
    fn lsp_signal_names_use_the_platform_signal_numbers() {
        assert_eq!(signal_name(libc::SIGBUS), "SIGBUS");
        assert_eq!(signal_name(libc::SIGUSR1), "SIGUSR1");
        assert_eq!(signal_name(libc::SIGUSR2), "SIGUSR2");
        assert_eq!(signal_name(libc::SIGURG), "SIGURG");
        assert_eq!(signal_name(libc::SIGCHLD), "SIGCHLD");
        #[cfg(target_os = "macos")]
        assert_eq!(signal_name(libc::SIGEMT), "SIGEMT");
        assert_eq!(signal_name(999), "999");
    }

    #[test]
    fn a_signal_killed_child_is_named_on_the_host_platform() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-sigbus-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let script = write_crash_lsp_script(&root);
        std::fs::write(project.join("x.rs"), "fn main() {}\n").expect("source file");
        let log = root.join("sigbus.log");
        std::fs::write(
            project.join(".claude/lsp.json"),
            json!({
                "good": {
                    "command": "node",
                    "args": [script.to_string_lossy(), log.to_string_lossy(), "sigbus"],
                    "extensionToLanguage": {".rs": "rust"},
                    "restartOnCrash": false,
                }
            })
            .to_string(),
        )
        .expect("lsp config");
        let host = MockHost::new(&project);
        let input =
            json!({"operation": "goToDefinition", "filePath": "x.rs", "line": 1, "character": 1});
        let first = definition_text(run_operation(&host, &input));
        assert!(first.contains("Pending response rejected"), "{first}");
        let second = definition_text(run_operation(&host, &input));
        assert_eq!(
            second,
            "Error performing goToDefinition: LSP server good crashed with killed by signal SIGBUS"
        );
        assert_eq!(startup_count(&log), 1);
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }

    /// The `documentSymbol` count expression evaluates before its formatter
    /// and the result formatters throw on non-array shapes, as measured on
    /// 2.1.280; malformed definition entries throw at `"targetUri" in e`.
    #[test]
    fn non_array_and_primitive_lsp_results_surface_the_reference_type_errors() {
        let cwd = Path::new("/work");
        let loc = json!({"uri": "file:///work/src/lib.rs", "range": {"start": {"line": 0, "character": 0}}});
        let cases = [
            (
                "hover",
                json!({"contents": 5}),
                "Error performing hover: 5 is not an Object. (evaluating '\"kind\"in e')",
            ),
            (
                "hover",
                json!({"contents": true}),
                "Error performing hover: true is not an Object. (evaluating '\"kind\"in e')",
            ),
            (
                "documentSymbol",
                json!({"name": "s", "kind": 12, "range": {"start": {"line": 0, "character": 0}}}),
                "Error performing documentSymbol: {} is not iterable",
            ),
            (
                "documentSymbol",
                json!("abc"),
                "Error performing documentSymbol: s[0] is not an Object. (evaluating '\"range\"in s[0]')",
            ),
            ("documentSymbol", json!(5), "Error performing documentSymbol: number is not iterable"),
            (
                "documentSymbol",
                json!(true),
                "Error performing documentSymbol: true is not iterable",
            ),
            (
                "documentSymbol",
                json!([null]),
                "Error performing documentSymbol: null is not an object (evaluating 'e.kind')",
            ),
            (
                "documentSymbol",
                json!([5]),
                "Error performing documentSymbol: s[0] is not an Object. (evaluating '\"range\"in s[0]')",
            ),
            (
                "documentSymbol",
                json!([{"name": "a", "kind": 12, "range": {"start": {"line": 0, "character": 0}}}, null]),
                "Error performing documentSymbol: null is not an object (evaluating 'r.children')",
            ),
            (
                "workspaceSymbol",
                json!({"name": "s", "kind": 12, "location": loc}),
                "Error performing workspaceSymbol: s.filter is not a function. (In 's.filter((T)=>!T||!T.location||!T.location.uri)', 's.filter' is undefined)",
            ),
            (
                "workspaceSymbol",
                json!("abc"),
                "Error performing workspaceSymbol: s.filter is not a function. (In 's.filter((T)=>!T||!T.location||!T.location.uri)', 's.filter' is undefined)",
            ),
            (
                "prepareCallHierarchy",
                json!({"name": "s", "kind": 12, "uri": "file:///work/src/lib.rs", "range": {"start": {"line": 0, "character": 0}}}),
                "Error performing prepareCallHierarchy: {} is not iterable",
            ),
            (
                "prepareCallHierarchy",
                json!(5),
                "Error performing prepareCallHierarchy: number is not iterable",
            ),
            (
                "prepareCallHierarchy",
                json!("abc"),
                "Error performing prepareCallHierarchy: s.map is not a function. (In 's.map((g)=>g.uri)', 's.map' is undefined)",
            ),
            (
                "prepareCallHierarchy",
                json!([null]),
                "Error performing prepareCallHierarchy: null is not an object (evaluating 'e.uri')",
            ),
            (
                "incomingCalls",
                json!({"from": {"name": "s", "kind": 12, "uri": "file:///work/src/lib.rs", "range": {"start": {"line": 0, "character": 0}}}}),
                "Error performing incomingCalls: {} is not iterable",
            ),
            ("incomingCalls", json!(5), "Error performing incomingCalls: number is not iterable"),
            (
                "incomingCalls",
                json!("abc"),
                "Error performing incomingCalls: s.map is not a function. (In 's.map((g)=>g.from?.uri)', 's.map' is undefined)",
            ),
            (
                "incomingCalls",
                json!([null]),
                "Error performing incomingCalls: null is not an object (evaluating 'g.from')",
            ),
            (
                "outgoingCalls",
                json!({"to": {"name": "s", "kind": 12, "uri": "file:///work/src/lib.rs", "range": {"start": {"line": 0, "character": 0}}}}),
                "Error performing outgoingCalls: {} is not iterable",
            ),
            (
                "outgoingCalls",
                json!("abc"),
                "Error performing outgoingCalls: s.map is not a function. (In 's.map((g)=>g.to?.uri)', 's.map' is undefined)",
            ),
            (
                "outgoingCalls",
                json!([null]),
                "Error performing outgoingCalls: null is not an object (evaluating 'g.to')",
            ),
            (
                "goToDefinition",
                json!([null]),
                "Error performing goToDefinition: e is not an Object. (evaluating '\"targetUri\"in e')",
            ),
            (
                "goToDefinition",
                json!([5]),
                "Error performing goToDefinition: e is not an Object. (evaluating '\"targetUri\"in e')",
            ),
            (
                "goToDefinition",
                json!(["x"]),
                "Error performing goToDefinition: e is not an Object. (evaluating '\"targetUri\"in e')",
            ),
            (
                "goToDefinition",
                json!([true]),
                "Error performing goToDefinition: e is not an Object. (evaluating '\"targetUri\"in e')",
            ),
            (
                "goToDefinition",
                json!([loc, null]),
                "Error performing goToDefinition: e is not an Object. (evaluating '\"targetUri\"in e')",
            ),
            (
                "goToDefinition",
                json!(5),
                "Error performing goToDefinition: e is not an Object. (evaluating '\"targetUri\"in e')",
            ),
            (
                "goToDefinition",
                json!("abc"),
                "Error performing goToDefinition: e is not an Object. (evaluating '\"targetUri\"in e')",
            ),
            (
                "goToDefinition",
                json!(true),
                "Error performing goToDefinition: e is not an Object. (evaluating '\"targetUri\"in e')",
            ),
        ];
        for (operation, value, expected) in cases {
            let result = answered_result(formatted_outcome(operation, &value, cwd, "src/lib.rs"));
            assert_eq!(result.text(), expected, "{operation}: {value}");
            let data = result.tool_use_result.expect("a structured result");
            assert!(data.get("resultCount").is_none(), "{data}");
            assert!(data.get("fileCount").is_none(), "{data}");
        }
        let result = answered_result(formatted_outcome(
            "prepareCallHierarchy",
            &json!([5]),
            cwd,
            "src/lib.rs",
        ));
        assert_eq!(result.text(), "Call hierarchy item: undefined (Unknown) - <unknown location>");
        let data = result.tool_use_result.expect("a structured result");
        assert_eq!(data["resultCount"], json!(1));
        assert_eq!(data["fileCount"], json!(0));
    }

    /// Measured 2.1.280 coercion: absent positions render `NaN`
    /// (`undefined + 1`), arrays stringify through `Array.prototype.join`, and
    /// numbers through ECMAScript `Number::toString`.
    #[test]
    fn javascript_template_and_position_coercion_matches_the_reference() {
        let cwd = Path::new("/work");
        let hover = format_hover(
            Some(&json!({"contents": "x", "range": {"start": {"character": 3}}})),
            Some(cwd),
        )
        .expect("valid formatting")
        .expect("hover text");
        assert_eq!(hover, "Hover info at NaN:4:\n\nx");
        let symbols = format_document_symbols(
            Some(&json!([{"name": "s", "kind": 12, "range": {"start": {"character": 0}}}])),
            Some(cwd),
        )
        .expect("valid formatting");
        assert_eq!(symbols, "Document symbols:\ns (Function) - Line NaN");
        let incoming = format_incoming_calls(
            Some(&json!([{
                "from": {"name": "run", "kind": 12, "uri": "file:///work/other.rs", "range": {"start": {"line": 4, "character": 0}}},
                "fromRanges": [{"start": {"character": 2}}],
            }])),
            Some(cwd),
        )
        .expect("valid formatting");
        assert_eq!(
            incoming,
            "Found 1 incoming call:\n\nother.rs:\n  run (Function) - Line 5 [calls at: NaN:3]"
        );
        assert_eq!(from_ranges(&json!({"fromRanges": [{"start": {"character": 2}}]})), "NaN:3");
        let named = format_document_symbols(
            Some(&json!([{"name": ["a", "b"], "kind": 12, "range": {"start": {"line": 0, "character": 0}}}])),
            Some(cwd),
        )
        .expect("valid formatting");
        assert_eq!(named, "Document symbols:\na,b (Function) - Line 1");
        let numeric = format_document_symbols(
            Some(&json!([{"name": [1, 2], "kind": 12, "range": {"start": {"line": 0, "character": 0}}}])),
            Some(cwd),
        )
        .expect("valid formatting");
        assert_eq!(numeric, "Document symbols:\n1,2 (Function) - Line 1");
        let hover_number =
            format_hover(Some(&json!({"contents": {"kind": "markdown", "value": 1.0}})), Some(cwd))
                .expect("valid formatting")
                .expect("hover text");
        assert_eq!(hover_number, "1");
        let hover_array = format_hover(
            Some(&json!({"contents": ["a", {"kind": "markdown", "value": 1.0}, "c"]})),
            Some(cwd),
        )
        .expect("valid formatting")
        .expect("hover text");
        assert_eq!(hover_array, "a\n\n1\n\nc");
        // JSC parses every JSON number as an f64, so digits past 2^53-1 round
        // and `line + 1` is a double addition that can round back.
        let large_name = format_document_symbols(
            Some(&json!([{
                "name": 9_007_199_254_740_993_i64,
                "kind": 12,
                "range": {"start": {"line": 0, "character": 0}},
            }])),
            Some(cwd),
        )
        .expect("valid formatting");
        assert_eq!(large_name, "Document symbols:\n9007199254740992 (Function) - Line 1");
        let large_position = format_hover(
            Some(&json!({
                "contents": "x",
                "range": {"start": {"line": 9_007_199_254_740_992_i64, "character": 0}},
            })),
            Some(cwd),
        )
        .expect("valid formatting")
        .expect("hover text");
        assert_eq!(large_position, "Hover info at 9007199254740992:1:\n\nx");
        let huge_value = format_hover(
            Some(&json!({"contents": {"kind": "markdown", "value": u64::MAX}})),
            Some(cwd),
        )
        .expect("valid formatting")
        .expect("hover text");
        assert_eq!(huge_value, "18446744073709552000");
    }

    /// A post-restart open re-reads the file when the pre-start read was
    /// skipped because the document looked open before the restart.
    #[test]
    fn a_post_restart_open_reads_the_file_again() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-reread-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("cwd");
        let path = root.join("x.rs");
        std::fs::write(&path, "fn disk() {}\n").expect("source file");
        install_operation_config(&root);
        let (server, _replies, frames) = fake_server_for(&operation_config(&root));
        {
            let mut locked = lock_server(&server);
            locked.open_file(&path, "fn stale() {}\n").expect("the stale open");
            let stale: Vec<Value> = frames.try_iter().collect();
            assert_eq!(stale.len(), 1, "{stale:?}");
            // A restart clears the documents.
            locked.documents.clear();
            locked.order.clear();
            locked.ensure_document_open(&path, None).expect("reopens from disk");
        }
        let sent: Vec<Value> = frames.try_iter().collect();
        let reopens: Vec<&Value> =
            sent.iter().filter(|frame| frame["method"] == "textDocument/didOpen").collect();
        assert_eq!(reopens.len(), 1, "{sent:?}");
        assert_eq!(reopens[0]["params"]["textDocument"]["text"], "fn disk() {}\n");
        drop(frames);
        stop_and_reap(&server);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A single Location result into a git-ignored path is filtered like the
    /// array arm; a single non-ignored Location is kept.
    #[test]
    fn a_single_location_result_is_git_ignore_filtered() {
        let _manager = manager_test_lock();
        let root =
            std::env::temp_dir().join(format!("hp-lsp-single-ignore-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("ignored")).expect("ignored dir");
        std::fs::create_dir_all(root.join("src")).expect("src dir");
        std::fs::write(root.join(".gitignore"), "ignored/\n").expect("gitignore");
        std::fs::write(root.join("ignored/secret.rs"), "fn secret() {}\n").expect("ignored source");
        std::fs::write(root.join("src/lib.rs"), "fn main() {}\n").expect("source file");
        let git = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .status()
            .expect("git init");
        assert!(git.success(), "the fixture initialises a git repository");
        install_operation_config(&root);
        let host = MockHost::new(&root);
        let config = operation_config(&root);
        let (server, replies, frames) = fake_server_for(&config);
        manager_guard().servers.insert(project_key("srv"), server.clone());
        let input = json!({"operation": "goToDefinition", "filePath": "src/lib.rs", "line": 1, "character": 1});
        let validated = validate(&input, &host).expect("the file validates");
        let reply_id = || {
            lock_server(&server)
                .requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .next_id
                + 1
        };
        let range = json!({"start": {"line": 0, "character": 0}});
        let first_id = reply_id();
        replies
            .send(json!({
                "jsonrpc": "2.0",
                "id": first_id,
                "result": {"uri": file_uri(&root.join("ignored/secret.rs")), "range": range},
            }))
            .expect("the ignored reply");
        let ignored = answered_result(execute(&input, &validated, &host));
        assert_eq!(
            ignored.text(),
            "No definition found. This may occur if the cursor is not on a symbol, or if the definition is in an external library not indexed by the LSP server."
        );
        let data = ignored.tool_use_result.expect("a structured result");
        assert_eq!(data["resultCount"], json!(0), "{data}");
        assert_eq!(data["fileCount"], json!(0), "{data}");
        let second_id = reply_id();
        replies
            .send(json!({
                "jsonrpc": "2.0",
                "id": second_id,
                "result": {"uri": file_uri(&root.join("src/lib.rs")), "range": range},
            }))
            .expect("the kept reply");
        let kept = answered_result(execute(&input, &validated, &host));
        assert_eq!(kept.text(), "Defined in src/lib.rs:1:1");
        let data = kept.tool_use_result.expect("a structured result");
        assert_eq!(data["resultCount"], json!(1), "{data}");
        assert_eq!(data["fileCount"], json!(1), "{data}");
        manager_guard().servers.remove(&project_key("srv"));
        drop(frames);
        stop_and_reap(&server);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Measured 2.1.280: after an exit code 0 stop the reference clears
    /// `isInitialized` while the server stays registered and running, so the
    /// next call answers the state sentence without restarting or evicting.
    #[test]
    fn exit_zero_clears_initialized_and_the_next_call_answers_server_is_running() {
        let _manager = manager_test_lock();
        let root = std::env::temp_dir().join(format!("hp-lsp-exit0-next-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".claude")).expect("project config dir");
        let script = write_crash_lsp_script(&root);
        std::fs::write(project.join("x.rs"), "fn main() {}\n").expect("source file");
        let log = root.join("exit0-after.log");
        std::fs::write(
            project.join(".claude/lsp.json"),
            json!({
                "good": {
                    "command": "node",
                    "args": [script.to_string_lossy(), log.to_string_lossy(), "exit0-after"],
                    "extensionToLanguage": {".rs": "rust"},
                }
            })
            .to_string(),
        )
        .expect("lsp config");
        let host = MockHost::new(&project);
        let input =
            json!({"operation": "goToDefinition", "filePath": "x.rs", "line": 1, "character": 1});
        let first = definition_text(run_operation(&host, &input));
        assert!(first.starts_with("Defined in ") && first.ends_with("x.rs:1:1"), "{first}");
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let ready = {
                let manager = manager_guard();
                manager.servers.get(&project_key("good")).is_some_and(|server| {
                    let server = lock_server(server);
                    server.crash.exited_zero.load(std::sync::atomic::Ordering::SeqCst)
                        || server.crash.stream_closed.load(std::sync::atomic::Ordering::SeqCst)
                })
            };
            if ready {
                break;
            }
            assert!(Instant::now() < deadline, "the exit-0 stop was never observed");
            std::thread::sleep(Duration::from_millis(5));
        }
        let second = definition_text(run_operation(&host, &input));
        assert_eq!(
            second,
            "Error performing goToDefinition: Cannot send request to LSP server 'good': server is running"
        );
        assert_eq!(startup_count(&log), 1, "the exit-0 server was not restarted");
        assert!(
            manager_guard().servers.contains_key(&project_key("good")),
            "the exit-0 server stays registered"
        );
        stop_registered_servers();
        std::fs::remove_dir_all(&root).ok();
    }
}
