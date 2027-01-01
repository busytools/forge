//! Test support and ported unit tests for the external MCP client.
//!
//! [`TestHost`] implements all eight host seam traits over shared in-memory
//! state, so a test can build a [`Host`] and tweak any seam afterwards. The
//! helpers below also carry the mock stdio server writer and the in-process
//! HTTP/SSE stubs the transport tests drive.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::host::{
    AskCanceller, BoxFuture, ChildEnvHost, ControlAnswer, ControlBridgeHost, ControlChannel,
    HookEvent, HookHost, HookRunOutcome, Host, HttpHost, PendingAsk, SessionHost, SettingsHost,
    SettingsView, SkillsHost, StderrHost, TrustState, TunnelStatus,
};

mod call_tests;
mod client_tests;
mod config_tests;
mod control_it;
mod control_tests;
mod elicitation_it;
mod elicitation_tests;
mod elicitation_withdraw_it;
mod host_seam_it;
mod http_cancel_it;
mod it_support;
mod lifecycle_tests;
mod list_tests;
mod modern_it;
mod pacer_tests;
mod remote_it;
mod schema_tests;
mod skills_tests;
mod staged_it;
mod staged_tests;
mod stdio_it;
mod transport_tests;
mod ws_dial_tests;

// ---------------------------------------------------------------------------
// Temporary directories
// ---------------------------------------------------------------------------

/// A fresh temporary directory removed when dropped.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique directory under the system temp dir labelled `label`.
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    /// The directory path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Joins a relative path under the directory.
    pub fn join(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.path.join(relative)
    }

    /// Writes `contents` to a file under the directory, creating parents.
    pub fn write(&self, relative: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> PathBuf {
        let target = self.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(&target, contents).expect("write temp file");
        target
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// TestHost
// ---------------------------------------------------------------------------

/// Shared state behind a [`TestHost`]. Every builder mutates the shared state
/// and returns a clone, so a [`Host`] built before a tweak still observes it.
struct TestHostState {
    env: HashMap<String, String>,
    env_os: HashMap<String, OsString>,
    flags: HashMap<String, bool>,
    feature_gates: HashMap<String, bool>,
    growth_book: HashMap<String, Value>,
    feature_arrays: HashMap<String, Vec<String>>,
    source_enabled: HashMap<String, bool>,
    project_settings_enabled: bool,
    cli_setting_sources: Option<String>,
    project_config_root: Option<PathBuf>,
    disabled_servers: Vec<String>,
    disabled_for: HashMap<PathBuf, Vec<String>>,
    project_approved: bool,
    project_approved_for: HashMap<PathBuf, bool>,
    trust: TrustState,
    trust_for: HashMap<PathBuf, TrustState>,
    global_config_override: Option<PathBuf>,
    global_config_map: HashMap<PathBuf, PathBuf>,
    settings_value: Value,
    load_settings_script: VecDeque<Result<Value, String>>,
    load_settings_always_error: Option<String>,
    config_texts: HashMap<PathBuf, String>,
    process_env: Vec<(String, String)>,
    child_env: Vec<(String, OsString)>,
    child_only_markers: HashSet<String>,
    inherited_path: Option<OsString>,
    extra_ca_certs: Vec<Vec<u8>>,
    proxy_status: TunnelStatus,
    proxy_for: HashMap<String, TunnelStatus>,
    parse_error_text: Option<String>,
    control_channel: Option<Arc<dyn ControlChannel>>,
    control_content: Option<Value>,
    hook_events: HashSet<HookEvent>,
    hook_callbacks: HashSet<HookEvent>,
    hook_outcomes: HashMap<HookEvent, Vec<HookRunOutcome>>,
    hook_gates: HashMap<HookEvent, tokio::sync::oneshot::Receiver<()>>,
    hook_runs: Vec<HookRun>,
    installed_session_cwd: Option<PathBuf>,
    tool_results_dir: Option<PathBuf>,
    no_tool_results_dir: bool,
    shell_prefix: Option<String>,
    temp_root: PathBuf,
    frontmatter_overrides: HashMap<String, Value>,
    skill_overrides: HashMap<String, SkillOverride>,
    stderr_lines: Vec<String>,
    stderr_panics: bool,
}

#[derive(Clone, Default)]
enum SkillAnswer {
    #[default]
    Unset,
    Set(Option<String>),
}

#[derive(Default)]
struct SkillOverride {
    declared_description: SkillAnswer,
    derived_description: Option<String>,
    typed_when_to_use: SkillAnswer,
    user_hidden: Option<bool>,
    frontmatter_bools: HashMap<String, bool>,
}

fn default_state() -> TestHostState {
    TestHostState {
        env: HashMap::new(),
        env_os: HashMap::new(),
        flags: HashMap::new(),
        feature_gates: HashMap::new(),
        growth_book: HashMap::new(),
        feature_arrays: HashMap::new(),
        source_enabled: HashMap::new(),
        project_settings_enabled: true,
        cli_setting_sources: None,
        project_config_root: None,
        disabled_servers: Vec::new(),
        disabled_for: HashMap::new(),
        project_approved: true,
        project_approved_for: HashMap::new(),
        trust: TrustState::Trusted,
        trust_for: HashMap::new(),
        global_config_override: None,
        global_config_map: HashMap::new(),
        settings_value: json!({}),
        load_settings_script: VecDeque::new(),
        load_settings_always_error: None,
        config_texts: HashMap::new(),
        process_env: Vec::new(),
        child_env: Vec::new(),
        child_only_markers: HashSet::new(),
        inherited_path: None,
        extra_ca_certs: Vec::new(),
        proxy_status: TunnelStatus::Unavailable,
        proxy_for: HashMap::new(),
        parse_error_text: None,
        control_channel: None,
        control_content: None,
        hook_events: HashSet::new(),
        hook_callbacks: HashSet::new(),
        hook_outcomes: HashMap::new(),
        hook_gates: HashMap::new(),
        hook_runs: Vec::new(),
        installed_session_cwd: None,
        tool_results_dir: None,
        no_tool_results_dir: false,
        shell_prefix: None,
        temp_root: std::env::temp_dir(),
        frontmatter_overrides: HashMap::new(),
        skill_overrides: HashMap::new(),
        stderr_lines: Vec::new(),
        stderr_panics: false,
    }
}

/// A test host implementing every host seam trait over shared in-memory
/// state. All builder methods take `&self` and return a clone sharing the same
/// state, so `TestHost::new().env("A", "b").host()` and later tweaks on the
/// original handle both affect the composed [`Host`].
#[derive(Clone)]
pub struct TestHost {
    inner: Arc<Mutex<TestHostState>>,
}

impl Default for TestHost {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(
    dead_code,
    reason = "test host builders are shared with the integration tests slice and not all are used by the unit tests"
)]
impl TestHost {
    /// A host with the test defaults: settings sources enabled, trust
    /// trusted, project approval granted, an empty settings document and the
    /// system temp dir as the session temp root.
    pub fn new() -> Self {
        Self { inner: Arc::new(Mutex::new(default_state())) }
    }

    /// A [`Host`] composed from the default test host.
    pub fn test_host() -> Host {
        Self::new().host()
    }

    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Composes the eight seams into one [`Host`], all sharing this state.
    pub fn host(&self) -> Host {
        Host::new(
            Arc::new(TestSettings(Arc::clone(&self.inner))),
            Arc::new(TestChildEnv(Arc::clone(&self.inner))),
            Arc::new(TestHttp(Arc::clone(&self.inner))),
            Arc::new(TestControl(Arc::clone(&self.inner))),
            Arc::new(TestHooks(Arc::clone(&self.inner))),
            Arc::new(TestSession(Arc::clone(&self.inner))),
            Arc::new(TestSkills(Arc::clone(&self.inner))),
            Arc::new(TestStderr(Arc::clone(&self.inner))),
        )
    }

    /// The stderr lines written through this host so far, in call order.
    pub fn stderr_lines(&self) -> Vec<String> {
        self.state().stderr_lines.clone()
    }

    /// Makes the host's stderr sink panic, to drive a panic inside a
    /// spawned exchange task.
    pub fn stderr_panics(&self, panics: bool) -> Self {
        self.state().stderr_panics = panics;
        self.clone()
    }

    // --- settings builders ---

    pub fn env(&self, name: &str, value: &str) -> Self {
        self.state().env.insert(name.to_owned(), value.to_owned());
        self.clone()
    }

    pub fn env_os(&self, name: &str, value: impl Into<OsString>) -> Self {
        self.state().env_os.insert(name.to_owned(), value.into());
        self.clone()
    }

    pub fn unset_env(&self, name: &str) -> Self {
        let mut state = self.state();
        state.env.remove(name);
        state.env_os.remove(name);
        self.clone()
    }

    pub fn flag(&self, name: &str, value: bool) -> Self {
        self.state().flags.insert(name.to_owned(), value);
        self.clone()
    }

    pub fn feature(&self, name: &str, value: bool) -> Self {
        self.state().feature_gates.insert(name.to_owned(), value);
        self.clone()
    }

    pub fn growth(&self, name: &str, value: Value) -> Self {
        self.state().growth_book.insert(name.to_owned(), value);
        self.clone()
    }

    pub fn feature_array<I, S>(&self, name: &str, values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.state()
            .feature_arrays
            .insert(name.to_owned(), values.into_iter().map(Into::into).collect());
        self.clone()
    }

    pub fn disabled<I, S>(&self, servers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.state().disabled_servers = servers.into_iter().map(Into::into).collect();
        self.clone()
    }

    pub fn disabled_for<I, S>(&self, cwd: &Path, servers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.state()
            .disabled_for
            .insert(cwd.to_path_buf(), servers.into_iter().map(Into::into).collect());
        self.clone()
    }

    pub fn project_approved(&self, approved: bool) -> Self {
        self.state().project_approved = approved;
        self.clone()
    }

    pub fn project_approved_for(&self, cwd: &Path, approved: bool) -> Self {
        self.state().project_approved_for.insert(cwd.to_path_buf(), approved);
        self.clone()
    }

    pub fn trust(&self, trust: TrustState) -> Self {
        self.state().trust = trust;
        self.clone()
    }

    pub fn trust_for(&self, cwd: &Path, trust: TrustState) -> Self {
        self.state().trust_for.insert(cwd.to_path_buf(), trust);
        self.clone()
    }

    pub fn user_source(&self, enabled: bool) -> Self {
        self.state().source_enabled.insert("userSettings".to_owned(), enabled);
        self.clone()
    }

    pub fn project_source(&self, enabled: bool) -> Self {
        let mut state = self.state();
        state.project_settings_enabled = enabled;
        state.source_enabled.insert("projectSettings".to_owned(), enabled);
        drop(state);
        self.clone()
    }

    pub fn source_enabled(&self, name: &str, enabled: bool) -> Self {
        self.state().source_enabled.insert(name.to_owned(), enabled);
        self.clone()
    }

    pub fn settings_value(&self, value: Value) -> Self {
        self.state().settings_value = value;
        self.clone()
    }

    /// Scripts one `load_settings` call to fail; later calls fall back to the
    /// configured settings value.
    pub fn load_settings_error(&self, message: &str) -> Self {
        self.state().load_settings_script.push_back(Err(message.to_owned()));
        self.clone()
    }

    /// Scripts one `load_settings` call to succeed with `value`.
    pub fn load_settings_value(&self, value: Value) -> Self {
        self.state().load_settings_script.push_back(Ok(value));
        self.clone()
    }

    /// Makes every `load_settings` call fail with `message`.
    pub fn fail_load_settings(&self, message: &str) -> Self {
        self.state().load_settings_always_error = Some(message.to_owned());
        self.clone()
    }

    pub fn project_config_root(&self, path: &Path) -> Self {
        self.state().project_config_root = Some(path.to_path_buf());
        self.clone()
    }

    pub fn global_config(&self, dir: &Path, path: &Path) -> Self {
        self.state().global_config_map.insert(dir.to_path_buf(), path.to_path_buf());
        self.clone()
    }

    pub fn global_config_path(&self, path: &Path) -> Self {
        self.state().global_config_override = Some(path.to_path_buf());
        self.clone()
    }

    pub fn cli_sources(&self, sources: Option<&str>) -> Self {
        self.state().cli_setting_sources = sources.map(str::to_owned);
        self.clone()
    }

    /// Serves `text` from `read_config_text(path)` instead of the filesystem.
    pub fn config_text(&self, path: &Path, text: &str) -> Self {
        self.state().config_texts.insert(path.to_path_buf(), text.to_owned());
        self.clone()
    }

    // --- child env builders ---

    pub fn process_env(&self, name: &str, value: &str) -> Self {
        self.state().process_env.push((name.to_owned(), value.to_owned()));
        self.clone()
    }

    pub fn process_env_pairs(&self, pairs: Vec<(String, String)>) -> Self {
        self.state().process_env.extend(pairs);
        self.clone()
    }

    pub fn child_env(&self, name: &str, value: impl Into<OsString>) -> Self {
        self.state().child_env.push((name.to_owned(), value.into()));
        self.clone()
    }

    pub fn child_marker(&self, name: &str) -> Self {
        self.state().child_only_markers.insert(name.to_owned());
        self.clone()
    }

    pub fn inherited_path(&self, path: impl Into<OsString>) -> Self {
        self.state().inherited_path = Some(path.into());
        self.clone()
    }

    // --- http builders ---

    pub fn extra_ca_cert(&self, der: Vec<u8>) -> Self {
        self.state().extra_ca_certs.push(der);
        self.clone()
    }

    pub fn proxy_status(&self, status: TunnelStatus) -> Self {
        self.state().proxy_status = status;
        self.clone()
    }

    pub fn proxy_for(&self, url: &str, status: TunnelStatus) -> Self {
        self.state().proxy_for.insert(url.to_owned(), status);
        self.clone()
    }

    pub fn parse_error_text(&self, text: &str) -> Self {
        self.state().parse_error_text = Some(text.to_owned());
        self.clone()
    }

    // --- control builders ---

    pub fn control_channel(&self, channel: Arc<dyn ControlChannel>) -> Self {
        self.state().control_channel = Some(channel);
        self.clone()
    }

    pub fn recording_control(&self, channel: RecordingControlChannel) -> Self {
        self.state().control_channel = Some(Arc::new(channel));
        self.clone()
    }

    pub fn control_content(&self, content: Option<Value>) -> Self {
        self.state().control_content = content;
        self.clone()
    }

    // --- hooks builders ---

    pub fn hook_event(&self, event: HookEvent, outcomes: Vec<HookRunOutcome>) -> Self {
        let mut state = self.state();
        state.hook_events.insert(event);
        state.hook_outcomes.insert(event, outcomes);
        drop(state);
        self.clone()
    }

    pub fn hook_outcomes(&self, event: HookEvent, outcomes: Vec<HookRunOutcome>) -> Self {
        self.hook_event(event, outcomes)
    }

    /// Registers `event`'s outcomes behind a gate: the event's hook run parks
    /// until the returned sender fires, and the receiver is consumed by the
    /// first run of that event.
    pub fn hook_event_gated(
        &self,
        event: HookEvent,
        outcomes: Vec<HookRunOutcome>,
    ) -> (Self, tokio::sync::oneshot::Sender<()>) {
        let (gate, gate_rx) = tokio::sync::oneshot::channel();
        let mut state = self.state();
        state.hook_events.insert(event);
        state.hook_outcomes.insert(event, outcomes);
        state.hook_gates.insert(event, gate_rx);
        drop(state);
        (self.clone(), gate)
    }

    pub fn hook_callback(&self, event: HookEvent) -> Self {
        self.state().hook_callbacks.insert(event);
        self.clone()
    }

    /// The hook runs recorded so far, in call order.
    pub fn hook_runs(&self) -> Vec<HookRun> {
        self.state().hook_runs.clone()
    }

    // --- session builders ---

    pub fn installed_cwd(&self, path: &Path) -> Self {
        self.state().installed_session_cwd = Some(path.to_path_buf());
        self.clone()
    }

    pub fn no_installed_cwd(&self) -> Self {
        self.state().installed_session_cwd = None;
        self.clone()
    }

    pub fn tool_results_dir(&self, path: &Path) -> Self {
        let mut state = self.state();
        state.tool_results_dir = Some(path.to_path_buf());
        state.no_tool_results_dir = false;
        drop(state);
        self.clone()
    }

    pub fn no_tool_results_dir(&self) -> Self {
        self.state().no_tool_results_dir = true;
        self.clone()
    }

    pub fn shell_prefix(&self, prefix: &str) -> Self {
        self.state().shell_prefix = Some(prefix.to_owned());
        self.clone()
    }

    pub fn temp_root(&self, path: &Path) -> Self {
        self.state().temp_root = path.to_path_buf();
        self.clone()
    }

    // --- skills builders ---

    pub fn frontmatter_document(&self, content: &str, document: Value) -> Self {
        self.state().frontmatter_overrides.insert(content.to_owned(), document);
        self.clone()
    }

    pub fn skill_declared_description(&self, content: &str, answer: Option<&str>) -> Self {
        self.state().skill_overrides.entry(content.to_owned()).or_default().declared_description =
            SkillAnswer::Set(answer.map(str::to_owned));
        self.clone()
    }

    pub fn skill_derived_description(&self, content: &str, answer: &str) -> Self {
        self.state().skill_overrides.entry(content.to_owned()).or_default().derived_description =
            Some(answer.to_owned());
        self.clone()
    }

    pub fn skill_typed_when_to_use(&self, content: &str, answer: Option<&str>) -> Self {
        self.state().skill_overrides.entry(content.to_owned()).or_default().typed_when_to_use =
            SkillAnswer::Set(answer.map(str::to_owned));
        self.clone()
    }

    pub fn skill_user_hidden(&self, content: &str, hidden: bool) -> Self {
        self.state().skill_overrides.entry(content.to_owned()).or_default().user_hidden =
            Some(hidden);
        self.clone()
    }

    pub fn skill_frontmatter_bool(&self, content: &str, key: &str, value: bool) -> Self {
        self.state()
            .skill_overrides
            .entry(content.to_owned())
            .or_default()
            .frontmatter_bools
            .insert(key.to_owned(), value);
        self.clone()
    }
}

/// One connected server row for tests that need specific tools or statuses
/// without a transport. Its transport is an empty stdio entry and its
/// capabilities are empty.
pub fn test_server(
    name: &str,
    source: &'static str,
    status: crate::transport::ConnectionStatus,
    tools: Vec<Value>,
) -> crate::transport::McpServer {
    crate::transport::McpServer {
        name: name.to_owned(),
        source,
        status,
        tools,
        commands: Vec::new(),
        resource_rows: None,
        instructions: None,
        resources: false,
        transport: crate::transport::Transport::Stdio {
            command: String::new(),
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
        },
        client: None,
        error: None,
        error_code: None,
        server_info: None,
        dynamic_config: None,
        equality_config: None,
        display_name: None,
        icon_url: None,
        config_type: None,
        capabilities: json!({}),
        protocol_version: None,
    }
}

// ---------------------------------------------------------------------------
// Seam implementations
// ---------------------------------------------------------------------------

struct TestSettings(Arc<Mutex<TestHostState>>);

impl TestSettings {
    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct TestSettingsView(Value);

impl SettingsView for TestSettingsView {
    fn get(&self, key: &str) -> Option<Value> {
        self.0.get(key).cloned()
    }
}

impl SettingsHost for TestSettings {
    fn env_value(&self, name: &str) -> Option<String> {
        self.state().env.get(name).cloned()
    }

    fn env_flag(&self, name: &str) -> bool {
        let state = self.state();
        if let Some(flag) = state.flags.get(name) {
            return *flag;
        }
        state.env.get(name).is_some_and(|value| {
            let trimmed = value.trim();
            !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
        })
    }

    fn effective_env_os(&self, name: &str) -> Option<OsString> {
        let state = self.state();
        state.env_os.get(name).cloned().or_else(|| state.env.get(name).map(OsString::from))
    }

    fn feature_gate(&self, name: &str, default: bool) -> bool {
        self.state().feature_gates.get(name).copied().unwrap_or(default)
    }

    fn cached_growth_book_value(&self, name: &str) -> Option<Value> {
        self.state().growth_book.get(name).cloned()
    }

    fn cached_feature_array(&self, name: &str) -> Option<Vec<String>> {
        self.state().feature_arrays.get(name).cloned()
    }

    fn source_enabled(&self, name: &str) -> bool {
        self.state().source_enabled.get(name).copied().unwrap_or(true)
    }

    fn project_settings_enabled(&self) -> bool {
        self.state().project_settings_enabled
    }

    fn cli_setting_sources(&self) -> Option<String> {
        self.state().cli_setting_sources.clone()
    }

    fn project_config_root(&self, cwd: &Path) -> PathBuf {
        self.state().project_config_root.clone().unwrap_or_else(|| cwd.to_path_buf())
    }

    fn disabled_mcp_servers(&self, cwd: &Path) -> Vec<String> {
        let state = self.state();
        state.disabled_for.get(cwd).cloned().unwrap_or_else(|| state.disabled_servers.clone())
    }

    fn project_mcp_servers_approved(&self, cwd: &Path) -> bool {
        let state = self.state();
        state.project_approved_for.get(cwd).copied().unwrap_or(state.project_approved)
    }

    fn persisted_trust_state(&self, cwd: &Path, _config_dir: &Path) -> TrustState {
        let state = self.state();
        state.trust_for.get(cwd).cloned().unwrap_or_else(|| state.trust.clone())
    }

    fn global_config_in(&self, config_dir: &Path) -> PathBuf {
        let state = self.state();
        state
            .global_config_map
            .get(config_dir)
            .cloned()
            .or_else(|| state.global_config_override.clone())
            .unwrap_or_else(|| config_dir.join(".claude.json"))
    }

    fn load_settings(
        &self,
        _cwd: &Path,
        _flag: Option<&str>,
        _sources: Option<&str>,
    ) -> Result<Box<dyn SettingsView>, String> {
        let mut state = self.state();
        if let Some(error) = &state.load_settings_always_error {
            return Err(error.clone());
        }
        if let Some(scripted) = state.load_settings_script.pop_front() {
            return scripted
                .map(|value| Box::new(TestSettingsView(value)) as Box<dyn SettingsView>);
        }
        Ok(Box::new(TestSettingsView(state.settings_value.clone())))
    }

    fn read_config_text(&self, path: &Path) -> std::io::Result<String> {
        if let Some(text) = self.state().config_texts.get(path).cloned() {
            return Ok(strip_config_bom(&text));
        }
        let bytes = std::fs::read(path)?;
        Ok(strip_config_bom(&String::from_utf8_lossy(&bytes)))
    }

    fn parse_config_document(&self, text: &str) -> Option<Value> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        // The host contract accepts deeply nested config documents with no
        // small cap, so parse on a scoped thread with a generous stack
        // instead of the crate's 512-level wire-parse cap.
        std::thread::scope(|scope| {
            let handle = std::thread::Builder::new()
                .stack_size(128 * 1024 * 1024)
                .spawn_scoped(scope, || parse_uncapped_json(text))
                .ok()?;
            handle.join().ok()?
        })
    }
}

/// Strips one leading UTF-8 BOM from a config text.
fn strip_config_bom(text: &str) -> String {
    text.strip_prefix('\u{feff}').unwrap_or(text).to_owned()
}

/// Parses one complete JSON document with serde_json's recursion limit
/// disabled (test-only host config parse).
fn parse_uncapped_json(text: &str) -> Option<Value> {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let mut stream = deserializer.into_iter::<Value>();
    let value = stream.next()?.ok()?;
    match stream.next() {
        None => Some(value),
        Some(_) => None,
    }
}

struct TestChildEnv(Arc<Mutex<TestHostState>>);

impl TestChildEnv {
    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ChildEnvHost for TestChildEnv {
    fn process_env_pairs(&self) -> Vec<(String, String)> {
        self.state().process_env.clone()
    }

    fn child_env_entries(&self) -> Vec<(String, OsString)> {
        self.state().child_env.clone()
    }

    fn child_only_marker(&self, name: &str) -> bool {
        self.state().child_only_markers.contains(name)
    }

    fn inherited_path(&self) -> Option<OsString> {
        self.state().inherited_path.clone()
    }

    fn resolve_program(
        &self,
        program: &str,
        path: Option<&std::ffi::OsStr>,
        _cwd: Option<&Path>,
    ) -> std::io::Result<PathBuf> {
        if program.contains('/') || Path::new(program).is_absolute() {
            return Ok(PathBuf::from(program));
        }
        if let Some(path) = path {
            for directory in std::env::split_paths(path) {
                let candidate = directory.join(program);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        Ok(PathBuf::from(program))
    }

    fn apply_inherited_env<'a>(
        &'a self,
        command: &'a mut tokio::process::Command,
    ) -> BoxFuture<'a, ()> {
        let state = self.state();
        let entries: Vec<(String, OsString)> = state
            .process_env
            .iter()
            .map(|(name, value)| (name.clone(), OsString::from(value)))
            .chain(state.child_env.iter().cloned())
            .collect();
        drop(state);
        Box::pin(async move {
            for (name, value) in entries {
                command.env(name, value);
            }
        })
    }
}

struct TestHttp(Arc<Mutex<TestHostState>>);

impl TestHttp {
    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl HttpHost for TestHttp {
    fn extra_ca_certs(&self, _url: &str) -> Vec<Vec<u8>> {
        self.state().extra_ca_certs.clone()
    }

    fn probe_proxy<'a>(&'a self, url: &'a str) -> BoxFuture<'a, TunnelStatus> {
        let status = {
            let state = self.state();
            state.proxy_for.get(url).copied().unwrap_or(state.proxy_status)
        };
        Box::pin(async move { status })
    }

    fn json_parse_error(&self, body: &str, error: &serde_json::Error) -> String {
        if let Some(text) = self.state().parse_error_text.clone() {
            return text;
        }
        format!("{body}: {error}")
    }
}

struct TestControl(Arc<Mutex<TestHostState>>);

impl TestControl {
    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ControlBridgeHost for TestControl {
    fn control_channel(&self) -> Option<Arc<dyn ControlChannel>> {
        self.state().control_channel.clone()
    }

    fn map_control_content<'a>(
        &'a self,
        _server: &'a str,
        _tool: &'a str,
        _result: &'a Value,
    ) -> BoxFuture<'a, Option<Value>> {
        let mapped = self.state().control_content.clone();
        Box::pin(async move { mapped })
    }
}

/// One recorded hook run.
#[derive(Clone, Debug)]
pub struct HookRun {
    pub event: HookEvent,
    pub input: Value,
}

struct TestHooks(Arc<Mutex<TestHostState>>);

impl TestHooks {
    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl HookHost for TestHooks {
    fn has_event(&self, event: HookEvent) -> bool {
        self.state().hook_events.contains(&event)
    }

    fn has_callback(&self, event: HookEvent) -> bool {
        self.state().hook_callbacks.contains(&event)
    }

    fn run_event<'a>(
        &'a self,
        event: HookEvent,
        _value: &'a str,
        input: &'a Value,
        _cwd: &'a Path,
        _cancel: Option<&'a crate::host::HookCancel>,
    ) -> BoxFuture<'a, Vec<HookRunOutcome>> {
        let (outcomes, gate) = {
            let mut state = self.state();
            state.hook_runs.push(HookRun { event, input: input.clone() });
            let outcomes = state.hook_outcomes.get(&event).cloned().unwrap_or_default();
            let gate = state.hook_gates.remove(&event);
            (outcomes, gate)
        };
        Box::pin(async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            outcomes
        })
    }
}

struct TestSession(Arc<Mutex<TestHostState>>);

impl TestSession {
    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SessionHost for TestSession {
    fn installed_session_cwd(&self) -> Option<PathBuf> {
        self.state().installed_session_cwd.clone()
    }

    fn tool_results_dir(&self, _cwd: &Path, _session_id: &str) -> Option<PathBuf> {
        let state = self.state();
        if state.no_tool_results_dir {
            return None;
        }
        Some(state.tool_results_dir.clone().unwrap_or_else(|| state.temp_root.join("tool-results")))
    }

    fn shell_prefix(&self) -> Option<String> {
        self.state().shell_prefix.clone()
    }

    fn temp_root(&self) -> PathBuf {
        self.state().temp_root.clone()
    }
}

struct TestSkills(Arc<Mutex<TestHostState>>);

impl TestSkills {
    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn override_for(&self, content: &str) -> Option<SkillOverrideSnapshot> {
        self.state().skill_overrides.get(content).map(SkillOverride::snapshot)
    }
}

impl SkillOverride {
    fn snapshot(&self) -> SkillOverrideSnapshot {
        SkillOverrideSnapshot {
            declared_description: self.declared_description.clone(),
            derived_description: self.derived_description.clone(),
            typed_when_to_use: self.typed_when_to_use.clone(),
            user_hidden: self.user_hidden,
            frontmatter_bools: self.frontmatter_bools.clone(),
        }
    }
}

struct SkillOverrideSnapshot {
    declared_description: SkillAnswer,
    derived_description: Option<String>,
    typed_when_to_use: SkillAnswer,
    user_hidden: Option<bool>,
    frontmatter_bools: HashMap<String, bool>,
}

impl SkillsHost for TestSkills {
    fn parse_frontmatter(&self, text: &str) -> Option<Value> {
        if let Some(document) = self.state().frontmatter_overrides.get(text).cloned() {
            return Some(document);
        }
        parse_frontmatter_simple(text)
    }

    fn frontmatter_string(&self, document: &Value, key: &str) -> Option<String> {
        document.get(key).map(crate::support::js_value_text)
    }

    fn declared_description(&self, content: &str) -> Option<String> {
        if let Some(SkillAnswer::Set(overridden)) =
            self.override_for(content).map(|overrides| overrides.declared_description)
        {
            return overridden;
        }
        let document = parse_frontmatter_simple(content)?;
        match document.get("description") {
            Some(Value::String(_) | Value::Bool(_) | Value::Number(_)) => {
                let text = crate::support::js_value_text(document.get("description")?);
                let trimmed = crate::support::js_trim(&text);
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            _ => None,
        }
    }

    fn derived_description(&self, markdown: &str, fallback: &str) -> String {
        if let Some(overridden) = self.override_for(markdown).and_then(|o| o.derived_description) {
            return overridden;
        }
        for line in markdown.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let candidate = heading_text(line).unwrap_or(line);
            if candidate.encode_utf16().count() > 100 {
                let mut out = String::new();
                let mut units = 0usize;
                for character in candidate.chars() {
                    let size = character.len_utf16();
                    if units + size > 97 {
                        break;
                    }
                    units += size;
                    out.push(character);
                }
                out.push_str("...");
                return out;
            }
            return candidate.to_owned();
        }
        fallback.to_owned()
    }

    fn typed_when_to_use(&self, content: &str) -> Option<String> {
        if let Some(SkillAnswer::Set(overridden)) =
            self.override_for(content).map(|overrides| overrides.typed_when_to_use)
        {
            return overridden;
        }
        let document = parse_frontmatter_simple(content)?;
        let value = document.get("when_to_use").or_else(|| document.get("when-to-use"))?;
        let rendered = match value {
            Value::Null => return None,
            Value::String(text) => text.clone(),
            Value::Array(_) | Value::Bool(_) | Value::Number(_) => {
                crate::support::js_value_text(value)
            }
            Value::Object(_) => "[object Object]".to_owned(),
        };
        (!rendered.is_empty()).then_some(rendered)
    }

    fn user_hidden(&self, content: &str) -> bool {
        if let Some(overridden) = self.override_for(content).and_then(|o| o.user_hidden) {
            return overridden;
        }
        let Some(document) = parse_frontmatter_simple(content) else {
            return false;
        };
        document.get("user-invocable").is_some_and(|value| yaml_bool_value(value) != Some(true))
    }

    fn frontmatter_bool(&self, content: &str, key: &str) -> bool {
        if let Some(overridden) = self
            .override_for(content)
            .and_then(|overrides| overrides.frontmatter_bools.get(key).copied())
        {
            return overridden;
        }
        let Some(document) = parse_frontmatter_simple(content) else {
            return false;
        };
        document.get(key).and_then(yaml_bool_value) == Some(true)
    }
}

struct TestStderr(Arc<Mutex<TestHostState>>);

impl TestStderr {
    fn state(&self) -> MutexGuard<'_, TestHostState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl StderrHost for TestStderr {
    fn write_stderr(&self, line: &str) {
        assert!(!self.state().stderr_panics, "test stderr sink panic");
        self.state().stderr_lines.push(line.to_owned());
    }
}

// ---------------------------------------------------------------------------
// Minimal frontmatter parser for the skills seam
// ---------------------------------------------------------------------------

fn parse_frontmatter_simple(text: &str) -> Option<Value> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut map = Map::new();
    let mut pending_list: Option<String> = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            return Some(Value::Object(map));
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(item) = trimmed.strip_prefix("- ")
            && let Some(key) = pending_list.clone()
        {
            let entry = map.entry(key).or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(items) = entry {
                items.push(parse_scalar(item.trim()));
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            pending_list = None;
            continue;
        };
        let key = key.trim().to_owned();
        let raw = value.trim();
        if raw.is_empty() {
            map.insert(key.clone(), Value::Null);
            pending_list = Some(key);
            continue;
        }
        pending_list = None;
        map.insert(key, parse_scalar(raw));
    }
    None
}

fn parse_scalar(raw: &str) -> Value {
    if raw.len() >= 2 {
        let bytes = raw.as_bytes();
        if (bytes[0] == b'"' && bytes[raw.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[raw.len() - 1] == b'\'')
        {
            return Value::String(raw[1..raw.len() - 1].to_owned());
        }
    }
    if let Some(inner) = raw.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        let items = inner
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(parse_scalar)
            .collect();
        return Value::Array(items);
    }
    match raw.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => return Value::Bool(true),
        "false" | "no" | "off" => return Value::Bool(false),
        "null" | "~" => return Value::Null,
        _ => {}
    }
    if let Ok(number) = raw.parse::<i64>() {
        return json!(number);
    }
    Value::String(raw.to_owned())
}

fn yaml_bool_value(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => {
            let value = number.as_f64()?;
            if value.to_bits() == 1.0_f64.to_bits() {
                Some(true)
            } else if value.abs().to_bits() == 0.0_f64.to_bits() {
                Some(false)
            } else {
                None
            }
        }
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Some(true),
            "false" | "no" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn heading_text(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|character| *character == '#').count();
    if hashes == 0 {
        return None;
    }
    let rest = &line[hashes..];
    let content = rest.trim_start();
    (content.len() != rest.len() && !content.is_empty()).then_some(content)
}

// ---------------------------------------------------------------------------
// Recording control channel
// ---------------------------------------------------------------------------

/// How a scripted [`RecordingControlChannel`] ask behaves.
#[allow(dead_code, reason = "the Pending variant is scripted by the integration tests slice")]
#[derive(Clone, Debug, PartialEq)]
pub enum ScriptedAsk {
    /// Resolve immediately with this answer.
    Answer(ControlAnswer),
    /// Resolve as a closed channel: `wait_answer` returns `false`, `answer`
    /// returns `None`.
    NoAnswer,
    /// Stay pending until the ask is cancelled.
    Pending,
}

#[derive(Default)]
struct RecordingControlState {
    emitted: Vec<Value>,
    requests: Vec<Value>,
    asks: Vec<Value>,
    request_replies: VecDeque<Result<Value, String>>,
    ask_replies: VecDeque<ScriptedAsk>,
    emit_accepted: Option<bool>,
    next_ask_id: usize,
    cancelled_asks: Vec<usize>,
    pending_asks: Vec<Arc<AskShared>>,
    cancel_gate: Option<CancelGate>,
    ask_waiting: bool,
}

/// A gate that holds a [`RecordingControlChannel`] ask canceller inside
/// `cancel` until the test releases it, so a test can assert a reply waits
/// for the host withdrawal to finish.
#[derive(Clone)]
pub struct CancelGate {
    inner: Arc<CancelGateInner>,
}

struct CancelGateInner {
    state: Mutex<CancelGateState>,
    released: std::sync::Condvar,
    entered: tokio::sync::Notify,
}

struct CancelGateState {
    released: bool,
    calls: usize,
}

impl CancelGate {
    fn new() -> Self {
        Self {
            inner: Arc::new(CancelGateInner {
                state: Mutex::new(CancelGateState { released: false, calls: 0 }),
                released: std::sync::Condvar::new(),
                entered: tokio::sync::Notify::new(),
            }),
        }
    }

    /// Waits until a canceller call entered the gate.
    pub async fn wait_entered(&self) {
        self.inner.entered.notified().await;
    }

    /// Lets the held canceller call finish.
    pub fn release(&self) {
        let mut state = self.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.released = true;
        self.inner.released.notify_all();
    }

    /// How many canceller calls entered the gate.
    pub fn calls(&self) -> usize {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner).calls
    }

    fn block(&self) {
        let mut state = self.inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.calls += 1;
        self.inner.entered.notify_one();
        while !state.released {
            state = self.inner.released.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// A [`ControlChannel`] test double: records every emitted event, request and
/// ask, answers requests from a scripted queue, and hands `ask`/`start_ask`
/// calls a scripted [`ControlAnswer`] (or a closed/pending ask).
///
/// Scripting methods take `&self` and return a clone sharing the state:
/// ```ignore
/// let channel = RecordingControlChannel::new()
///     .with_ask_answer(control_success(json!({"action": "accept"})));
/// let test = TestHost::new().recording_control(channel.clone());
/// // after the code under test:
/// assert_eq!(channel.asks().len(), 1);
/// ```
#[derive(Clone, Default)]
pub struct RecordingControlChannel {
    inner: Arc<Mutex<RecordingControlState>>,
}

#[allow(
    dead_code,
    reason = "recording control channel helpers are shared with the integration tests slice"
)]
impl RecordingControlChannel {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, RecordingControlState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues one reply for `request`.
    pub fn push_request_reply(&self, reply: Result<Value, String>) {
        self.state().request_replies.push_back(reply);
    }

    /// Queues one reply for `request` and returns the channel for chaining.
    pub fn with_request_reply(&self, reply: Result<Value, String>) -> Self {
        self.push_request_reply(reply);
        self.clone()
    }

    /// Queues one `ask`/`start_ask` outcome.
    pub fn push_ask_reply(&self, reply: Option<ControlAnswer>) {
        self.state().ask_replies.push_back(match reply {
            Some(answer) => ScriptedAsk::Answer(answer),
            None => ScriptedAsk::NoAnswer,
        });
    }

    /// Queues an immediate answer for the next `ask`/`start_ask`.
    pub fn with_ask_answer(&self, answer: ControlAnswer) -> Self {
        self.state().ask_replies.push_back(ScriptedAsk::Answer(answer));
        self.clone()
    }

    /// Queues a closed-channel outcome (`None`) for the next `ask`/`start_ask`.
    pub fn with_ask_no_answer(&self) -> Self {
        self.state().ask_replies.push_back(ScriptedAsk::NoAnswer);
        self.clone()
    }

    /// Queues a pending ask for the next `start_ask`.
    pub fn with_ask_pending(&self) -> Self {
        self.state().ask_replies.push_back(ScriptedAsk::Pending);
        self.clone()
    }

    /// Installs a [`CancelGate`] that holds every later ask canceller inside
    /// `cancel` until the test releases it.
    pub fn with_cancel_gate(&self) -> CancelGate {
        let gate = CancelGate::new();
        self.state().cancel_gate = Some(gate.clone());
        gate
    }

    /// Whether a pending ask has been polled by its handler (`answer_waiting`
    /// runs only after the handler attached its abort latches).
    pub fn waiting_on_ask(&self) -> bool {
        self.state().ask_waiting
    }

    /// Sets whether `emit` reports acceptance (default `true`).
    pub fn with_emit_accepted(&self, accepted: bool) -> Self {
        self.state().emit_accepted = Some(accepted);
        self.clone()
    }

    /// The emitted rows so far.
    pub fn emitted(&self) -> Vec<Value> {
        self.state().emitted.clone()
    }

    /// The requests sent through `request`.
    pub fn requests(&self) -> Vec<Value> {
        self.state().requests.clone()
    }

    /// The requests sent through `ask` and `start_ask`.
    pub fn asks(&self) -> Vec<Value> {
        self.state().asks.clone()
    }

    /// The ids of asks whose canceller fired.
    pub fn cancelled_asks(&self) -> Vec<usize> {
        self.state().cancelled_asks.clone()
    }

    /// How many ask cancellers fired.
    pub fn cancel_count(&self) -> usize {
        self.state().cancelled_asks.len()
    }

    /// Answers the first pending ask (`start_ask` with a `Pending` script);
    /// an ask that already resolved is left untouched.
    pub fn answer_pending(&self, answer: ControlAnswer) {
        let shared = {
            let mut state = self.state();
            if state.pending_asks.is_empty() {
                return;
            }
            state.pending_asks.remove(0)
        };
        let _ = shared.tx.send_if_modified(|status| {
            if matches!(status, AskStatus::Pending) {
                *status = AskStatus::Answered(Some(answer));
                true
            } else {
                false
            }
        });
    }
}

#[derive(Clone)]
enum AskStatus {
    Pending,
    Answered(Option<ControlAnswer>),
    Cancelled,
}

struct AskShared {
    tx: tokio::sync::watch::Sender<AskStatus>,
    rx: tokio::sync::watch::Receiver<AskStatus>,
}

struct RecordingPendingAsk {
    id: usize,
    shared: Arc<AskShared>,
    channel: Arc<Mutex<RecordingControlState>>,
}

struct RecordingCanceller {
    id: usize,
    shared: Arc<AskShared>,
    channel: Arc<Mutex<RecordingControlState>>,
}

impl AskCanceller for RecordingCanceller {
    fn cancel(&self) {
        let gate = self.channel.lock().unwrap_or_else(PoisonError::into_inner).cancel_gate.clone();
        if let Some(gate) = gate {
            gate.block();
        }
        let changed = self.shared.tx.send_if_modified(|status| {
            if matches!(status, AskStatus::Pending) {
                *status = AskStatus::Cancelled;
                true
            } else {
                false
            }
        });
        if changed {
            let mut state = self.channel.lock().unwrap_or_else(PoisonError::into_inner);
            state.cancelled_asks.push(self.id);
        }
    }
}

impl PendingAsk for RecordingPendingAsk {
    fn answer_waiting(&mut self) -> bool {
        self.channel.lock().unwrap_or_else(PoisonError::into_inner).ask_waiting = true;
        matches!(&*self.shared.rx.borrow(), AskStatus::Answered(Some(_)))
    }

    fn canceller(&self) -> Arc<dyn AskCanceller> {
        Arc::new(RecordingCanceller {
            id: self.id,
            shared: Arc::clone(&self.shared),
            channel: Arc::clone(&self.channel),
        })
    }

    fn wait_answer(&mut self) -> BoxFuture<'_, bool> {
        let mut rx = self.shared.rx.clone();
        Box::pin(async move {
            loop {
                {
                    let status = rx.borrow().clone();
                    match status {
                        AskStatus::Answered(Some(_)) => return true,
                        AskStatus::Answered(None) | AskStatus::Cancelled => return false,
                        AskStatus::Pending => {}
                    }
                }
                if rx.changed().await.is_err() {
                    return false;
                }
            }
        })
    }

    fn cancel(&mut self) {
        let canceller = RecordingCanceller {
            id: self.id,
            shared: Arc::clone(&self.shared),
            channel: Arc::clone(&self.channel),
        };
        canceller.cancel();
    }

    fn answer(self: Box<Self>) -> BoxFuture<'static, Option<ControlAnswer>> {
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            match &*shared.rx.borrow() {
                AskStatus::Answered(Some(answer)) => Some(answer.clone()),
                AskStatus::Pending | AskStatus::Answered(None) | AskStatus::Cancelled => None,
            }
        })
    }
}

impl ControlChannel for RecordingControlChannel {
    fn emit(&self, event: &Value) -> bool {
        let mut state = self.state();
        state.emitted.push(event.clone());
        state.emit_accepted.unwrap_or(true)
    }

    fn request(&self, request: Value) -> BoxFuture<'_, Result<Value, String>> {
        let reply = {
            let mut state = self.state();
            state.requests.push(request);
            state.request_replies.pop_front().unwrap_or_else(|| {
                Err("RecordingControlChannel: no scripted request reply".to_owned())
            })
        };
        Box::pin(async move { reply })
    }

    fn ask(&self, request: Value) -> BoxFuture<'_, Option<ControlAnswer>> {
        let answer = {
            let mut state = self.state();
            state.asks.push(request);
            match state.ask_replies.pop_front() {
                Some(ScriptedAsk::Answer(answer)) => Some(answer),
                Some(ScriptedAsk::NoAnswer | ScriptedAsk::Pending) | None => None,
            }
        };
        Box::pin(async move { answer })
    }

    fn start_ask(&self, request: Value) -> Option<Box<dyn PendingAsk>> {
        let (id, script) = {
            let mut state = self.state();
            state.asks.push(request);
            state.next_ask_id += 1;
            let id = state.next_ask_id;
            (id, state.ask_replies.pop_front())
        };
        let script = script?;
        let pending = matches!(script, ScriptedAsk::Pending);
        let initial = match script {
            ScriptedAsk::Answer(answer) => AskStatus::Answered(Some(answer)),
            ScriptedAsk::NoAnswer => AskStatus::Answered(None),
            ScriptedAsk::Pending => AskStatus::Pending,
        };
        let (tx, rx) = tokio::sync::watch::channel(initial);
        let shared = Arc::new(AskShared { tx, rx });
        if pending {
            self.state().pending_asks.push(Arc::clone(&shared));
        }
        Some(Box::new(RecordingPendingAsk { id, shared, channel: Arc::clone(&self.inner) }))
    }
}

/// A successful [`ControlAnswer`] carrying `response`.
pub fn control_success(response: Value) -> ControlAnswer {
    ControlAnswer {
        request_id: Some("req-1".to_owned()),
        subtype: "success".to_owned(),
        response: Some(response),
        error: None,
    }
}

/// An error [`ControlAnswer`] carrying `error`.
pub fn control_error(error: &str) -> ControlAnswer {
    ControlAnswer {
        request_id: Some("req-1".to_owned()),
        subtype: "error".to_owned(),
        response: None,
        error: Some(error.to_owned()),
    }
}

/// A hook run outcome answering an elicitation with `action` and `content`.
pub fn hook_run_elicitation(action: &str, content: Option<Value>) -> HookRunOutcome {
    HookRunOutcome {
        exit_code: Some(0),
        blocking_error: false,
        elicitation_response: Some((action.to_owned(), content)),
    }
}

// ---------------------------------------------------------------------------
// Mock stdio server fixtures
// ---------------------------------------------------------------------------

/// Writes a python3 MCP server script under `dir` (mode 0644) and returns its
/// path. The filename carries a hash of the script, so different scripts in
/// one directory do not overwrite each other.
pub fn write_python_server(dir: &Path, script: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create server dir");
    let digest = crate::control::staged::content_sha256(script.as_bytes());
    let path = dir.join(format!("mock_mcp_server_{}.py", &digest[..16]));
    std::fs::write(&path, script).expect("write python server script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
    }
    path
}

/// The python3 executable the stdio fixtures spawn: `python3` found on `PATH`,
/// else `/usr/bin/python3`. A machine without either fails the test with a
/// named message rather than an opaque spawn error.
pub fn python_program() -> String {
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join("python3");
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    let fallback = Path::new("/usr/bin/python3");
    if fallback.is_file() {
        return fallback.to_string_lossy().into_owned();
    }
    panic!(
        "forge-mcp stdio fixtures require python3, but no python3 executable was found on PATH or at /usr/bin/python3"
    );
}

/// The command and args pair that runs a python server script:
/// `(python_program(), ["-u", path])`.
pub fn python_server_command(script: &Path) -> (String, Vec<String>) {
    (python_program(), vec!["-u".to_owned(), script.to_string_lossy().into_owned()])
}

// ---------------------------------------------------------------------------
// In-process HTTP and SSE test servers
// ---------------------------------------------------------------------------

/// Reads one HTTP request (head plus any declared body) from `socket`.
async fn read_http_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut buffer = vec![0_u8; 8192];
    let mut request: Vec<u8> = Vec::new();
    let head_end = loop {
        let read = socket.read(&mut buffer).await.unwrap_or(0);
        if read == 0 {
            break None;
        }
        request.extend_from_slice(&buffer[..read]);
        if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break Some(position + 4);
        }
    };
    let Some(head_end) = head_end else {
        return String::from_utf8_lossy(&request).into_owned();
    };
    let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while request.len() < head_end + content_length {
        let read = socket.read(&mut buffer).await.unwrap_or(0);
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
    }
    String::from_utf8_lossy(&request).into_owned()
}

async fn write_http_response(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) {
    let reason = if status == 200 { "OK" } else { "Status" };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(body.as_bytes()).await;
    let _ = socket.shutdown().await;
}

/// Builds one SSE frame from an optional event name and a data payload. Each
/// line of `data` is emitted as its own `data:` line.
pub fn sse_frame(event: Option<&str>, data: &str) -> String {
    let mut frame = String::new();
    if let Some(event) = event {
        frame.push_str("event: ");
        frame.push_str(event);
        frame.push('\n');
    }
    for line in data.split('\n') {
        frame.push_str("data: ");
        frame.push_str(line);
        frame.push('\n');
    }
    frame.push('\n');
    frame
}

fn ensure_sse_frame(frame: String) -> String {
    if frame.ends_with("\n\n") || frame.ends_with("\r\n\r\n") {
        frame
    } else if frame.ends_with('\n') {
        format!("{frame}\n")
    } else {
        format!("{frame}\n\n")
    }
}

/// Starts an in-process HTTP responder on an ephemeral local port. Each
/// accepted connection's request text (head plus any declared body) is passed
/// to `handler`, whose returned chunks are written verbatim as the body of an
/// HTTP 200 `text/event-stream` response before the connection closes.
/// Connections are handled concurrently, and the listener loops until the
/// returned task is aborted.
pub async fn spawn_http_responder(
    handler: impl Fn(&str) -> Vec<String> + Send + Sync + 'static,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind http responder");
    let address = listener.local_addr().expect("http responder address");
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let request = read_http_request(&mut socket).await;
                let body: String = handler(&request).concat();
                write_http_response(&mut socket, 200, "text/event-stream", &body).await;
            });
        }
    });
    (address, task)
}

/// Starts an in-process SSE server: accepts one connection, reads its request
/// and answers an HTTP 200 `text/event-stream` response whose body is
/// `frames` written in order. Each frame is written as given when it already
/// ends with a blank line, else one is appended so a bare `data: ...` string
/// still frames. The connection closes after the body; use
/// [`spawn_http_responder`] for a handler-driven or multi-connection server.
pub async fn spawn_sse_server(frames: Vec<String>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let body = frames.into_iter().map(ensure_sse_frame).collect::<Vec<_>>();
    let handler = move |_request: &str| body.clone();
    spawn_http_responder(handler).await
}

/// Starts an in-process JSON responder on an ephemeral local port. Each
/// request is answered with `handler`'s status and body as an HTTP JSON
/// response; connections are handled concurrently.
pub async fn spawn_json_responder(
    handler: impl Fn(&str) -> (u16, String) + Send + Sync + 'static,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind json responder");
    let address = listener.local_addr().expect("json responder address");
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let request = read_http_request(&mut socket).await;
                let (status, body) = handler(&request);
                write_http_response(&mut socket, status, "application/json", &body).await;
            });
        }
    });
    (address, task)
}

/// Starts an in-process JSON server answering every request with `status` and
/// `body`.
pub async fn spawn_json_server(
    status: u16,
    body: String,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let handler = move |_request: &str| (status, body.clone());
    spawn_json_responder(handler).await
}

// ---------------------------------------------------------------------------
// Scripted list sources for the pagination walks
// ---------------------------------------------------------------------------

/// A scripted [`crate::list::ListSource`] recording each request and every
/// `tools/list` walk handed to `note_tools_listed`.
pub struct ScriptedListSource {
    pub pages: VecDeque<Result<Value, crate::transport::schema::ListPageFailure>>,
    pub requests: Vec<(String, Option<String>)>,
    pub era: bool,
    pub noted_tools: Vec<Vec<Value>>,
}

impl ScriptedListSource {
    pub fn new(pages: Vec<Result<Value, crate::transport::schema::ListPageFailure>>) -> Self {
        Self { pages: pages.into(), requests: Vec::new(), era: false, noted_tools: Vec::new() }
    }

    pub fn modern(mut self, era: bool) -> Self {
        self.era = era;
        self
    }
}

impl crate::list::ListSource for ScriptedListSource {
    async fn list_page(
        &mut self,
        method: &str,
        cursor: Option<&str>,
        _deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, crate::transport::schema::ListPageFailure> {
        tokio::task::yield_now().await;
        self.requests.push((method.to_owned(), cursor.map(str::to_owned)));
        self.pages.pop_front().unwrap_or_else(|| Ok(json!({"result": {"tools": []}})))
    }

    fn modern_era(&self) -> bool {
        self.era
    }

    fn note_tools_listed(&mut self, tools: &[Value]) {
        self.noted_tools.push(tools.to_vec());
    }
}

/// A scripted [`crate::list::ResourceListSource`] for the shared resources
/// listing loop's retry and page-cap tests.
pub struct ScriptedResourceSource {
    pub responses: VecDeque<Result<Value, crate::list::ListFailureKind>>,
    pub requests: Vec<Option<String>>,
    pub era: bool,
}

impl ScriptedResourceSource {
    pub fn new(responses: Vec<Result<Value, crate::list::ListFailureKind>>) -> Self {
        Self { responses: responses.into(), requests: Vec::new(), era: false }
    }

    pub fn modern(mut self, era: bool) -> Self {
        self.era = era;
        self
    }
}

impl crate::list::ResourceListSource for ScriptedResourceSource {
    async fn resource_list_page(
        &mut self,
        cursor: Option<&str>,
        _deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, crate::list::ListFailureKind> {
        tokio::task::yield_now().await;
        self.requests.push(cursor.map(str::to_owned));
        self.responses.pop_front().unwrap_or(Err(crate::list::ListFailureKind::Transport))
    }

    fn modern_era(&self) -> bool {
        self.era
    }
}
