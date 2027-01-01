//! The host seam: everything the external MCP client needs from the program
//! embedding it arrives through these traits, composed as [`Host`].
//!
//! `forge-mcp` owns the MCP client and nothing that a session runtime owns:
//! settings and feature gates, the child environment, HTTP trust, the control
//! channel, hooks, session paths, skills frontmatter and the stderr sink are
//! all reached through the traits below. The host implements them once and
//! passes a [`Host`] into the client.

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tokio::sync::watch;

/// The future shape every host method returns.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The hook event a host runs for.
pub use forge_primitives::hooks::HookKind as HookEvent;
/// The session's permission mode.
pub use forge_primitives::permission::PermissionMode as Mode;
/// One parsed permission rule.
pub use forge_primitives::permissions::AllowRule;

/// Why an in-flight client control request was aborted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortReason {
    /// A `control_cancel_request` named the request: the reference answers
    /// the cancelled sentence.
    Cancelled,
    /// The host's control channel closed or a duplicate request id replaced
    /// this request: the answer is suppressed.
    Silenced,
}

/// The two independent latches one in-flight request's abort watch carries: a
/// cancel names the request (first-write-wins, so a later silence never
/// clears it), while a silenced abort (the host's control channel closed or a
/// duplicate request id) only suppresses the answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AbortState {
    cancelled: bool,
    silenced: bool,
}

impl AbortState {
    /// The abort reason once a latch is set: a cancel outranks a silence.
    fn reason(self) -> Option<AbortReason> {
        if self.cancelled {
            Some(AbortReason::Cancelled)
        } else if self.silenced {
            Some(AbortReason::Silenced)
        } else {
            None
        }
    }

    fn set_cancelled(&mut self) -> bool {
        if self.cancelled {
            false
        } else {
            self.cancelled = true;
            true
        }
    }

    fn set_silenced(&mut self) -> bool {
        if self.silenced {
            false
        } else {
            self.silenced = true;
            true
        }
    }
}

/// A shareable handle to one in-flight client control request's abort state.
/// The handle holds the sender too, so the watch channel stays open for as
/// long as the handle lives.
#[derive(Clone)]
pub struct AbortHandle {
    /// Held so the watch channel outlives every clone of the handle; the
    /// receiver clone inside [`Self::aborted`] then never sees a closed
    /// channel.
    _tx: Arc<watch::Sender<AbortState>>,
    rx: watch::Receiver<AbortState>,
}

impl AbortHandle {
    /// Creates a linked handle and setter: the setter flips the shared state
    /// and the handle observes it.
    pub fn pair() -> (AbortSetter, AbortHandle) {
        let (sender, receiver) = watch::channel(AbortState::default());
        let sender = Arc::new(sender);
        let handle = AbortHandle { _tx: Arc::clone(&sender), rx: receiver };
        (AbortSetter { tx: sender }, handle)
    }

    /// The abort reason once one is set: a cancel outranks a silence.
    pub fn reason(&self) -> Option<AbortReason> {
        self.rx.borrow().reason()
    }

    /// Whether the request was aborted for any reason.
    pub fn is_aborted(&self) -> bool {
        let state = *self.rx.borrow();
        state.cancelled || state.silenced
    }

    /// Whether the abort suppresses the request's answer (the host's control
    /// channel closed or a duplicate request id replaced it), independent of
    /// any cancel.
    pub fn is_silenced(&self) -> bool {
        self.rx.borrow().silenced
    }

    /// Resolves with the abort reason once one is set.
    pub async fn aborted(&self) -> AbortReason {
        let mut receiver = self.rx.clone();
        loop {
            if let Some(reason) = receiver.borrow().reason() {
                return reason;
            }
            if receiver.changed().await.is_err() {
                // The handle holds its sender, so the channel cannot close
                // while this future runs; report a silenced abort rather than
                // hanging if it ever does.
                return AbortReason::Silenced;
            }
        }
    }

    /// Resolves once the silence latch is set (the host's control channel
    /// closed or a duplicate request id); a cancel does not clear it.
    pub async fn silenced(&self) {
        let mut receiver = self.rx.clone();
        loop {
            if receiver.borrow().silenced {
                return;
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }
}

/// The writing half of an [`AbortHandle`] pair.
#[derive(Clone)]
pub struct AbortSetter {
    tx: Arc<watch::Sender<AbortState>>,
}

impl AbortSetter {
    /// Names the request cancelled; first write wins, so a later silence
    /// never clears it.
    pub fn cancel(&self) {
        let _ = self.tx.send_if_modified(AbortState::set_cancelled);
    }

    /// Suppresses the request's answer; a cancel already set stays.
    pub fn silence(&self) {
        let _ = self.tx.send_if_modified(AbortState::set_silenced);
    }
}

/// One control-channel answer, unwrapped from the wire envelope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlAnswer {
    /// The request the answer belongs to.
    pub request_id: Option<String>,
    /// `success` or `error`; any other value resolves as an empty success.
    pub subtype: String,
    /// `response.response` for a success.
    pub response: Option<Value>,
    /// `response.error` for a failure.
    pub error: Option<String>,
}

/// Withdraws a started ask when the ask is cancelled.
pub trait AskCanceller: Send + Sync {
    /// Cancels the pending ask if no answer resolved it yet. Repeated calls
    /// are allowed and must be no-ops once the ask was resolved or already
    /// cancelled: the host canceller is idempotent.
    fn cancel(&self);
}

/// One started control-channel ask the client is waiting on.
pub trait PendingAsk: Send {
    /// Whether the answer already arrived.
    fn answer_waiting(&mut self) -> bool;
    /// The handle that withdraws this ask.
    fn canceller(&self) -> Arc<dyn AskCanceller>;
    /// Resolves `true` when the answer arrives (or the ask drains), `false`
    /// when it was cancelled or closed.
    fn wait_answer(&mut self) -> BoxFuture<'_, bool>;
    /// Cancels the ask now if it is still pending. Repeated calls are allowed
    /// and must be no-ops once the ask was resolved or already cancelled (the
    /// host canceller is idempotent).
    fn cancel(&mut self);
    /// Resolves the settled [`ControlAnswer`], or `None` when the ask was
    /// closed or cancelled.
    fn answer(self: Box<Self>) -> BoxFuture<'static, Option<ControlAnswer>>;
}

/// The client's view of the control bridge: emit events and send control
/// requests into the live session.
pub trait ControlChannel: Send + Sync {
    /// Emits an event frame; `false` when the channel is closed.
    fn emit(&self, event: &Value) -> bool;
    /// Sends a control request and waits for its answer: the unwrapped
    /// response value, or the error message.
    fn request(&self, request: Value) -> BoxFuture<'_, Result<Value, String>>;
    /// Sends a control request and returns its [`ControlAnswer`], `None`
    /// when the channel closed without one.
    fn ask(&self, request: Value) -> BoxFuture<'_, Option<ControlAnswer>>;
    /// Starts an ask and returns its pending handle while it can still be
    /// answered; `None` when the channel is closed.
    fn start_ask(&self, request: Value) -> Option<Box<dyn PendingAsk>>;
}

/// What the client needs from the live session's control bridge.
pub trait ControlBridgeHost: Send + Sync {
    /// The live session's control channel, when one exists.
    fn control_channel(&self) -> Option<Arc<dyn ControlChannel>>;
    /// Maps a staged control call's result into the model-facing content
    /// block (the reference's `mcp_control_content`): the host resolves the
    /// live session's cwd, session id, model and API client; `None` when the
    /// host cannot map it.
    fn map_control_content<'a>(
        &'a self,
        server: &'a str,
        tool: &'a str,
        result: &'a Value,
    ) -> BoxFuture<'a, Option<Value>>;
}

/// One hook run's outcome, projected from the host's hook engine.
#[derive(Clone, Debug)]
pub struct HookRunOutcome {
    /// The command hook's exit code; `None` for a callback or a backgrounded
    /// run.
    pub exit_code: Option<i32>,
    /// Whether the run produced a blocking error.
    pub blocking_error: bool,
    /// The elicitation response (`("success" | "error", response)`).
    pub elicitation_response: Option<(String, Option<Value>)>,
}

/// A cloneable request-scoped cancellation signal shared across the
/// `Elicitation` and `ElicitationResult` events and retries of one request.
/// Firing it kills every attached running command hook's process group and
/// lets the event return without waiting on any hook that has not completed
/// yet; a plain backgrounded hook detaches and is left running.
#[derive(Clone)]
pub struct HookCancel {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
    /// The process groups of the command hooks registered while the signal
    /// was live: `fire` kills them synchronously, so a hook's child cannot
    /// outlive the response even when the task driving it has not been
    /// polled since the signal fired.
    pids: Arc<Mutex<Vec<i32>>>,
}

impl HookCancel {
    /// A fresh signal that has not fired.
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self { tx: Arc::new(tx), rx, pids: Arc::new(Mutex::new(Vec::new())) }
    }

    /// Fires the signal: publishes the watch value before killing every
    /// registered process group, so a hook's driver that sees its pipes close
    /// records the run cancelled; the registry lock stays held across both so
    /// a concurrent `register_pid` cannot miss the fired watch. Callable more
    /// than once with the same effect.
    pub fn fire(&self) {
        let pids = match self.pids.lock() {
            Ok(pids) => pids,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.tx.send_replace(true);
        for pid in pids.iter() {
            kill_process_group(*pid);
        }
    }

    /// Registers a running command hook's process group so a later signal
    /// kills it synchronously; an already fired signal kills it at once. A
    /// zero or negative pid names no process group and is ignored.
    pub fn register_pid(&self, pid: i32) {
        if pid <= 0 {
            return;
        }
        let mut pids = match self.pids.lock() {
            Ok(pids) => pids,
            Err(poisoned) => poisoned.into_inner(),
        };
        if *self.rx.borrow() {
            kill_process_group(pid);
            return;
        }
        pids.push(pid);
    }

    /// Detaches a command hook's process group from the registry only while
    /// the signal has not fired, atomically with the check: a hook that
    /// backgrounds itself gets `false` once the cancel has fired, so the run
    /// stays attached and the cancelled path classifies it.
    pub fn detach_pid(&self, pid: i32) -> bool {
        let mut pids = match self.pids.lock() {
            Ok(pids) => pids,
            Err(poisoned) => poisoned.into_inner(),
        };
        if *self.rx.borrow() {
            return false;
        }
        pids.retain(|registered| *registered != pid);
        true
    }

    /// Whether the signal has already fired.
    pub fn is_fired(&self) -> bool {
        *self.rx.borrow()
    }

    /// Resolves once the signal has fired.
    pub async fn fired(&self) {
        let mut receiver = self.rx.clone();
        loop {
            if *receiver.borrow() {
                return;
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }
}

impl Default for HookCancel {
    fn default() -> Self {
        Self::new()
    }
}

/// Kills the process group led by `pid`: the reference kills the hook's whole
/// process group (`kill(-pid, SIGKILL)`). A non-positive pid is ignored
/// before `Pid::from_raw`, whose debug assertion rejects negatives and whose
/// release value would otherwise negate back to a positive pid.
fn kill_process_group(pid: i32) {
    if pid <= 0 {
        return;
    }
    let Some(pgrp) = rustix::process::Pid::from_raw(pid) else {
        return;
    };
    let _ = rustix::process::kill_process_group(pgrp, rustix::process::Signal::KILL);
}

/// The `Elicitation` hook input.
pub struct ElicitationHook<'a> {
    pub session_id: &'a str,
    pub transcript_path: &'a str,
    pub cwd: &'a Path,
    pub prompt_id: Option<&'a str>,
    pub permission_mode: Option<&'a str>,
    pub server_name: &'a str,
    pub message: &'a str,
    pub mode: &'a str,
    pub url: Option<&'a str>,
    pub elicitation_id: Option<&'a str>,
    pub requested_schema: Option<&'a Value>,
}

/// The measured session base every hook input starts with. `prompt_id`,
/// `permission_mode` and `effort` appear only for the events that carry them.
fn base_input(
    input: &mut Map<String, Value>,
    session_id: &str,
    transcript_path: &str,
    cwd: &Path,
    prompt_id: Option<&str>,
    permission_mode: Option<&str>,
    effort: Option<&str>,
) {
    input.insert("session_id".to_owned(), json!(session_id));
    input.insert("transcript_path".to_owned(), json!(transcript_path));
    input.insert("cwd".to_owned(), json!(cwd.to_string_lossy().into_owned()));
    if let Some(prompt_id) = prompt_id {
        input.insert("prompt_id".to_owned(), json!(prompt_id));
    }
    if let Some(permission_mode) = permission_mode {
        input.insert("permission_mode".to_owned(), json!(permission_mode));
    }
    if let Some(effort) = effort {
        input.insert("effort".to_owned(), json!({"level": effort}));
    }
}

/// The `Elicitation` hook input payload.
#[allow(
    clippy::needless_pass_by_value,
    reason = "the hook descriptor is a small value struct passed by value"
)]
pub fn elicitation_input(hook: ElicitationHook<'_>) -> Value {
    let mut input = Map::new();
    base_input(
        &mut input,
        hook.session_id,
        hook.transcript_path,
        hook.cwd,
        hook.prompt_id,
        hook.permission_mode,
        None,
    );
    input.insert("hook_event_name".to_owned(), json!("Elicitation"));
    input.insert("mcp_server_name".to_owned(), json!(hook.server_name));
    input.insert("message".to_owned(), json!(hook.message));
    input.insert("mode".to_owned(), json!(hook.mode));
    if let Some(url) = hook.url {
        input.insert("url".to_owned(), json!(url));
    }
    if let Some(id) = hook.elicitation_id {
        input.insert("elicitation_id".to_owned(), json!(id));
    }
    if let Some(requested_schema) = hook.requested_schema {
        input.insert("requested_schema".to_owned(), requested_schema.clone());
    }
    Value::Object(input)
}

/// The `ElicitationResult` hook input.
pub struct ElicitationResultHook<'a> {
    pub session_id: &'a str,
    pub transcript_path: &'a str,
    pub cwd: &'a Path,
    pub prompt_id: Option<&'a str>,
    pub permission_mode: Option<&'a str>,
    pub server_name: &'a str,
    pub elicitation_id: Option<&'a str>,
    pub mode: &'a str,
    pub action: &'a str,
    pub content: Option<&'a Value>,
}

/// The `ElicitationResult` hook input payload.
#[allow(
    clippy::needless_pass_by_value,
    reason = "the hook descriptor is a small value struct passed by value"
)]
pub fn elicitation_result_input(hook: ElicitationResultHook<'_>) -> Value {
    let mut input = Map::new();
    base_input(
        &mut input,
        hook.session_id,
        hook.transcript_path,
        hook.cwd,
        hook.prompt_id,
        hook.permission_mode,
        None,
    );
    input.insert("hook_event_name".to_owned(), json!("ElicitationResult"));
    input.insert("mcp_server_name".to_owned(), json!(hook.server_name));
    if let Some(id) = hook.elicitation_id {
        input.insert("elicitation_id".to_owned(), json!(id));
    }
    input.insert("mode".to_owned(), json!(hook.mode));
    input.insert("action".to_owned(), json!(hook.action));
    if let Some(content) = hook.content {
        input.insert("content".to_owned(), content.clone());
    }
    Value::Object(input)
}

/// The host's hook engine, as the client sees it.
pub trait HookHost: Send + Sync {
    /// Whether any hook is configured for `event`.
    fn has_event(&self, event: HookEvent) -> bool;
    /// Whether a callback hook is registered for `event`.
    fn has_callback(&self, event: HookEvent) -> bool;
    /// Runs every hook for `event`, in completion order.
    ///
    /// `value` is the matcher subject the host's hook matcher filters on (the
    /// MCP server name for the elicitation events). `cancel` is the
    /// per-request abort signal the run must watch (`None` when the run has
    /// no request scope). The returned outcomes are one per hook run, each
    /// carrying the command's exit code when there was one, whether the run
    /// was a blocking error, and any elicitation response it produced.
    fn run_event<'a>(
        &'a self,
        event: HookEvent,
        value: &'a str,
        input: &'a Value,
        cwd: &'a Path,
        cancel: Option<&'a HookCancel>,
    ) -> BoxFuture<'a, Vec<HookRunOutcome>>;
}

/// The session the transcript and plan belong to.
#[derive(Clone, Debug, Default)]
pub struct LiveSession {
    /// The claude session id.
    pub id: String,
    /// The transcript path the session writes.
    pub transcript_path: String,
    /// The plan file path, when a plan mode session holds one.
    pub plan_file: Option<String>,
}

impl LiveSession {
    /// A live session with the given id and transcript path.
    pub fn new(id: impl Into<String>, transcript_path: impl Into<String>) -> Self {
        Self { id: id.into(), transcript_path: transcript_path.into(), plan_file: None }
    }
}

/// The shared live session, swapped on `/clear` and a cwd move.
pub type LiveSessionCell = Arc<std::sync::Mutex<LiveSession>>;

/// The host's session paths.
pub trait SessionHost: Send + Sync {
    /// The installed session's cwd, when one is installed; `None` before any
    /// session is installed.
    fn installed_session_cwd(&self) -> Option<PathBuf>;
    /// The directory a session writes persisted tool results under, when the
    /// host has one for `cwd` and `session_id`.
    fn tool_results_dir(&self, cwd: &Path, session_id: &str) -> Option<PathBuf>;
    /// The shell prefix command line a stdio server spawn runs through, when
    /// the host configures one; `None` spawns the program directly.
    fn shell_prefix(&self) -> Option<String>;
    /// The temp root staged tool calls write their files under.
    fn temp_root(&self) -> PathBuf;
}

/// What the host knows about a workspace's persisted trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustState {
    /// The workspace is trusted.
    Trusted,
    /// The workspace is untrusted.
    Untrusted,
    /// The trust record could not be read.
    Unreadable(String),
}

/// A read-only view over the loaded settings document.
pub trait SettingsView: Send + Sync {
    /// The value at top-level `key`, when the document sets it.
    fn get(&self, key: &str) -> Option<Value>;
}

/// The host's settings and environment reads, including the GrowthBook
/// feature-gate cache.
///
/// A GrowthBook feature gate payload is the cached value the settings host
/// keeps for a gate name: `feature_gate(name, default)` reads the boolean
/// gate value, `cached_growth_book_value` the cached JSON value, and
/// `cached_feature_array` a cached string array.
pub trait SettingsHost: Send + Sync {
    /// The environment variable `name` as a string, when set.
    fn env_value(&self, name: &str) -> Option<String>;
    /// The environment variable `name` read as a boolean: unset, empty, `0`
    /// or `false` is false, anything else true.
    fn env_flag(&self, name: &str) -> bool;
    /// The environment variable `name` as an OS string, lossily decoded
    /// where the host takes the bytes from a non-UTF-8 value.
    fn effective_env_os(&self, name: &str) -> Option<OsString>;
    /// The GrowthBook boolean gate `name`, or `default` when the cache holds
    /// no value for it.
    fn feature_gate(&self, name: &str, default: bool) -> bool;
    /// The cached GrowthBook JSON payload for `name`, when the cache holds
    /// one.
    fn cached_growth_book_value(&self, name: &str) -> Option<Value>;
    /// The cached GrowthBook string array for `name`, when the cache holds
    /// one.
    fn cached_feature_array(&self, name: &str) -> Option<Vec<String>>;
    /// Whether the settings source named `name` (for example `userSettings`)
    /// is enabled.
    fn source_enabled(&self, name: &str) -> bool;
    /// Whether the project settings source is enabled.
    fn project_settings_enabled(&self) -> bool;
    /// The `--setting-sources` CLI value (a comma-separated source list),
    /// when the caller passed one.
    fn cli_setting_sources(&self) -> Option<String>;
    /// The directory project settings lookup starts from for `cwd`: the
    /// configured project config root when the host has one, else `cwd`.
    fn project_config_root(&self, cwd: &Path) -> PathBuf;
    /// The MCP server names disabled for `cwd` by settings
    /// (`disabledMcpjsonServers`); empty when none.
    fn disabled_mcp_servers(&self, cwd: &Path) -> Vec<String>;
    /// Whether the workspace at `cwd` has approved its `.mcp.json` servers.
    fn project_mcp_servers_approved(&self, cwd: &Path) -> bool;
    /// The persisted trust record for `cwd` in `config_dir`.
    fn persisted_trust_state(&self, cwd: &Path, config_dir: &Path) -> TrustState;
    /// The path of the global config document inside `config_dir` (the
    /// user's `.claude.json`).
    fn global_config_in(&self, config_dir: &Path) -> PathBuf;
    /// Loads the merged settings document for `cwd`: `flag` is the
    /// `--settings` document or file path when passed, `sources` the
    /// `--setting-sources` comma-separated list when passed. An error is the
    /// loader's message.
    fn load_settings(
        &self,
        cwd: &Path,
        flag: Option<&str>,
        sources: Option<&str>,
    ) -> Result<Box<dyn SettingsView>, String>;
    /// Reads `path`'s text, decoding lossily (invalid UTF-8 becomes U+FFFD)
    /// with one leading byte-order mark stripped, or its I/O error.
    fn read_config_text(&self, path: &Path) -> std::io::Result<String>;
    /// Parses a config document's text into a JSON value, `None` when the
    /// text does not parse. Accepts deeply nested documents with no small
    /// depth cap: this crate's 512-level wire-parse cap does not apply to a
    /// host-returned config document, matching the reference's lenient deep
    /// parse.
    fn parse_config_document(&self, text: &str) -> Option<Value>;
}

/// The host's child-environment seam.
pub trait ChildEnvHost: Send + Sync {
    /// The current process environment as name/value string pairs.
    fn process_env_pairs(&self) -> Vec<(String, String)>;
    /// Extra environment entries the host adds to every spawned stdio child.
    fn child_env_entries(&self) -> Vec<(String, OsString)>;
    /// Whether `name` marks a child-only variable the host injects (the
    /// headers helper's environment drops child-only markers).
    fn child_only_marker(&self, name: &str) -> bool;
    /// The `PATH` a stdio child inherits, when the host has one.
    fn inherited_path(&self) -> Option<OsString>;
    /// Resolves `program` to an executable path, searching `path` (else the
    /// inherited path) and resolving relative to `cwd` when given; a program
    /// containing `/` is taken as written.
    fn resolve_program(
        &self,
        program: &str,
        path: Option<&OsStr>,
        cwd: Option<&Path>,
    ) -> std::io::Result<PathBuf>;
    /// Applies the host's inherited environment to a spawn command.
    fn apply_inherited_env<'a>(
        &'a self,
        command: &'a mut tokio::process::Command,
    ) -> BoxFuture<'a, ()>;
}

/// The proxy preflight result for a remote server URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelStatus {
    /// The proxy tunnel opened.
    Open,
    /// The proxy answered a non-200 (other than 407).
    Refused(u16),
    /// The proxy requires authentication.
    AuthRequired(u16),
    /// No usable probe answer.
    Unavailable,
}

/// The host's HTTP trust seam.
pub trait HttpHost: Send + Sync {
    /// DER certificates from `NODE_EXTRA_CA_CERTS` / `SSL_CERT_FILE`; the
    /// host warns once.
    fn extra_ca_certs(&self, url: &str) -> Vec<Vec<u8>>;
    /// The proxy tunnel preflight for `url`.
    fn probe_proxy<'a>(&'a self, url: &'a str) -> BoxFuture<'a, TunnelStatus>;
    /// The reference's parse-error sentence for a response body.
    fn json_parse_error(&self, body: &str, error: &serde_json::Error) -> String;
}

/// The host's skills frontmatter helpers.
pub trait SkillsHost: Send + Sync {
    /// Parses a skill document's `---` YAML frontmatter into a JSON object,
    /// `None` when the document has no leading frontmatter block.
    fn parse_frontmatter(&self, text: &str) -> Option<Value>;
    /// The string at `key` in a frontmatter document, rendered for display;
    /// `None` when absent or null.
    fn frontmatter_string(&self, document: &Value, key: &str) -> Option<String>;
    /// The frontmatter's declared description, when it sets a non-empty one.
    fn declared_description(&self, content: &str) -> Option<String>;
    /// The description derived from the markdown's first heading or line
    /// (truncated to the reference's bound), else `fallback`.
    fn derived_description(&self, markdown: &str, fallback: &str) -> String;
    /// The frontmatter's `when_to_use` text, when non-empty.
    fn typed_when_to_use(&self, content: &str) -> Option<String>;
    /// Whether the frontmatter's `user-invocable: false` hides the skill
    /// from the user-facing list.
    fn user_hidden(&self, content: &str) -> bool;
    /// Whether the frontmatter boolean `key` is true.
    fn frontmatter_bool(&self, content: &str, key: &str) -> bool;
}

/// The host's stderr sink: it carries the reference's raw stderr sentences
/// and this crate's own stderr lines (the settings-load failure, the dropped
/// over-deep JSON payload report and the JSON parser-unavailable report).
/// This crate writes stderr through it; a forge host routes them to tracing.
pub trait StderrHost: Send + Sync {
    /// Writes one stderr line, without a trailing newline of its own.
    fn write_stderr(&self, line: &str);
}

/// The composed host the external MCP client drives.
#[derive(Clone)]
pub struct Host {
    settings: Arc<dyn SettingsHost>,
    child_env: Arc<dyn ChildEnvHost>,
    http: Arc<dyn HttpHost>,
    control: Arc<dyn ControlBridgeHost>,
    hooks: Arc<dyn HookHost>,
    session: Arc<dyn SessionHost>,
    skills: Arc<dyn SkillsHost>,
    stderr: Arc<dyn StderrHost>,
    /// The per-host elicitation state (hook context, held completions and
    /// workspace roots), so one process serving many sessions does not mix
    /// them.
    elicitation: Arc<crate::elicitation::ElicitationState>,
}

impl Host {
    /// Composes the eight seams into one host and creates its private
    /// elicitation state.
    pub fn new(
        settings: Arc<dyn SettingsHost>,
        child_env: Arc<dyn ChildEnvHost>,
        http: Arc<dyn HttpHost>,
        control: Arc<dyn ControlBridgeHost>,
        hooks: Arc<dyn HookHost>,
        session: Arc<dyn SessionHost>,
        skills: Arc<dyn SkillsHost>,
        stderr: Arc<dyn StderrHost>,
    ) -> Self {
        Self {
            settings,
            child_env,
            http,
            control,
            hooks,
            session,
            skills,
            stderr,
            elicitation: Arc::new(crate::elicitation::ElicitationState::default()),
        }
    }

    pub fn settings(&self) -> &dyn SettingsHost {
        self.settings.as_ref()
    }

    pub fn child_env(&self) -> &dyn ChildEnvHost {
        self.child_env.as_ref()
    }

    pub fn http(&self) -> &dyn HttpHost {
        self.http.as_ref()
    }

    pub fn control(&self) -> &dyn ControlBridgeHost {
        self.control.as_ref()
    }

    pub fn hooks(&self) -> &dyn HookHost {
        self.hooks.as_ref()
    }

    pub fn session(&self) -> &dyn SessionHost {
        self.session.as_ref()
    }

    pub fn skills(&self) -> &dyn SkillsHost {
        self.skills.as_ref()
    }

    pub fn stderr(&self) -> &Arc<dyn StderrHost> {
        &self.stderr
    }

    pub(crate) fn elicitation_state(&self) -> &Arc<crate::elicitation::ElicitationState> {
        &self.elicitation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reaps a spawned test child on drop so a panicking assertion cannot
    /// leave it running for the rest of its sleep.
    struct ChildGuard(std::process::Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn hook_cancel_ignores_zero_and_negative_pids() {
        let mut child = ChildGuard(
            std::process::Command::new("/bin/sleep").arg("30").spawn().expect("spawn sleep"),
        );
        let pid = i32::try_from(child.0.id()).expect("the child pid fits an i32");
        let cancel = HookCancel::new();
        cancel.register_pid(0);
        cancel.register_pid(-1);
        cancel.register_pid(-pid);
        cancel.fire();
        assert!(cancel.is_fired());
        assert!(
            child.0.try_wait().expect("wait the child").is_none(),
            "a non-positive pid registers no process group to signal"
        );
        // A late registration after the signal fired is ignored the same way.
        cancel.register_pid(0);
        cancel.register_pid(-pid);
        assert!(child.0.try_wait().expect("wait the child").is_none());
    }

    #[tokio::test]
    async fn abort_pair_cancel_outranks_silence() {
        let (setter, handle) = AbortHandle::pair();
        assert_eq!(handle.reason(), None);
        assert!(!handle.is_aborted());
        setter.silence();
        assert!(handle.is_silenced());
        assert_eq!(handle.reason(), Some(AbortReason::Silenced));
        setter.cancel();
        assert_eq!(handle.reason(), Some(AbortReason::Cancelled));
        assert!(handle.is_aborted());
        assert_eq!(handle.aborted().await, AbortReason::Cancelled);
        handle.silenced().await;
    }

    #[tokio::test]
    async fn abort_pair_silence_resolves_aborted_and_silenced() {
        let (setter, handle) = AbortHandle::pair();
        let waiter = handle.clone();
        let task = tokio::spawn(async move { waiter.aborted().await });
        setter.silence();
        assert_eq!(task.await.expect("task"), AbortReason::Silenced);
        handle.silenced().await;
        assert!(handle.is_silenced());
        assert!(handle.is_aborted());
    }

    #[tokio::test]
    async fn hook_cancel_fires_and_kills_a_registered_process_group() {
        use std::os::unix::process::CommandExt as _;

        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn sleep");
        let pid = i32::try_from(child.id()).expect("pid fits i32");
        let cancel = HookCancel::new();
        cancel.register_pid(pid);
        assert!(!cancel.is_fired());
        cancel.fire();
        assert!(cancel.is_fired());
        assert!(!cancel.detach_pid(pid), "a fired signal stays attached");
        let reaped = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if let Ok(Some(_)) = child.try_wait() {
                    return true;
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        })
        .await
        .expect("join");
        assert!(reaped, "the fired signal kills the registered process group");
    }

    #[test]
    fn elicitation_inputs_carry_the_common_base_and_event_fields() {
        let cwd = Path::new("/work");
        let schema = json!({"type": "object"});
        let input = elicitation_input(ElicitationHook {
            session_id: "s1",
            transcript_path: "/t.jsonl",
            cwd,
            prompt_id: Some("p1"),
            permission_mode: Some("default"),
            server_name: "srv",
            message: "answer",
            mode: "form",
            url: Some("https://example.com"),
            elicitation_id: Some("e1"),
            requested_schema: Some(&schema),
        });
        assert_eq!(input["session_id"], "s1");
        assert_eq!(input["cwd"], "/work");
        assert_eq!(input["prompt_id"], "p1");
        assert_eq!(input["permission_mode"], "default");
        assert_eq!(input["hook_event_name"], "Elicitation");
        assert_eq!(input["mcp_server_name"], "srv");
        assert_eq!(input["url"], "https://example.com");
        assert_eq!(input["elicitation_id"], "e1");
        assert_eq!(input["requested_schema"], schema);
        let result = elicitation_result_input(ElicitationResultHook {
            session_id: "s1",
            transcript_path: "/t.jsonl",
            cwd,
            prompt_id: None,
            permission_mode: None,
            server_name: "srv",
            elicitation_id: Some("e1"),
            mode: "form",
            action: "accept",
            content: Some(&json!({"a": 1})),
        });
        assert_eq!(result["hook_event_name"], "ElicitationResult");
        assert_eq!(result["action"], "accept");
        assert_eq!(result["content"], json!({"a": 1}));
        assert!(result.get("prompt_id").is_none());
    }
}
