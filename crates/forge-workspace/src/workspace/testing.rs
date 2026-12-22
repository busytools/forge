//! Test-only constructors, seed helpers and dispatch interception for
//! `Workspace`, so tests here and cross-crate tests can drive a workspace
//! without a real subprocess.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::config::LoadedConfig;
use crate::protocol::SessionUpdate;
use crate::target::{ProjectKey, SessionSlot};
use crate::update_fanout::{SeatUpdate, SubscriberRole, UpdateFanout};
use crate::workspace::{KickRequest, PendingInteractionKind, PooledAgent, Workspace};
use forge_gateway::AccountKey;
use forge_primitives::SessionId;

/// The terminal PATH a test-seeded project starts with: a private per-process
/// directory (mode 0700) holding only the external command terminal tests
/// type (`sleep`) and no `sudo`, so a default-seeded terminal never resolves
/// the host's real sudo. Production never substitutes a PATH: this is only
/// the test seeding's own env, used when the project declares none.
pub(crate) fn test_terminal_path() -> String {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = std::env::temp_dir().join(format!("forge-test-terminal-path-{}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    let _ = builder.create(&dir);
    // A stale directory from an earlier run with the same pid could carry a
    // wider mode, so the mode is set even when the directory already existed.
    if let Ok(metadata) = std::fs::metadata(&dir) {
        let mut perms = metadata.permissions();
        perms.set_mode(0o700);
        let _ = std::fs::set_permissions(&dir, perms);
    }
    let link = dir.join("sleep");
    if !link.exists() {
        let source = ["/bin/sleep", "/usr/bin/sleep"].into_iter().find(|candidate| {
            std::fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        });
        if let Some(source) = source {
            let _ = std::os::unix::fs::symlink(source, &link);
        }
    }
    dir.display().to_string()
}

/// The env a test-seeded project starts with: a private no-sudo PATH when it
/// declares none.
fn seeded_project_env(mut env: HashMap<String, String>) -> HashMap<String, String> {
    if !env.contains_key("PATH") {
        env.insert("PATH".to_owned(), test_terminal_path());
    }
    env
}

/// Drive a seat's frame window down, so a fixture reaches the transcript
/// fallback without emitting a window's worth of frames. The window is
/// otherwise the constant it ships as, and the module this sits in is the
/// gate that keeps it out of production.
pub fn set_seat_ring_cap(workspace: &Workspace, cap: usize) {
    workspace.update_tx.set_ring_cap(cap);
}

/// The tool id a parked test prompt answers to, so a test addresses the one
/// it seeded rather than a key it has to know how the fixture built.
#[cfg(any(test, feature = "testing"))]
pub const TEST_TOOL_ID: &str = "test-tool";

/// The path a seeded document hand-off parks at. The registration IS the
/// state a seeder produces - nothing reads the file - so the fixture names
/// one rather than touching disk.
#[cfg(any(test, feature = "testing"))]
const TEST_DOCUMENT_PATH: &str = "/proj/docs/test.md";

/// A permission prompt for a fixture to park on a seat: the smallest one a
/// dock can draw, carrying the id [`TEST_TOOL_ID`] answers to. A fixture is
/// the only place a prompt is invented, so it says what it invents.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn test_permission(
    tx: tokio::sync::oneshot::Sender<forge_primitives::PermissionOutcome>,
) -> crate::protocol::PendingInteractionSlot {
    use forge_primitives::permission_interaction::{
        PermissionAction, PermissionOption, PermissionOptionKind,
    };

    let request = forge_primitives::PermissionRequest {
        tool_call: test_tool_call("Bash", forge_primitives::ToolKind::Execute, Some("ls")),
        options: vec![PermissionOption {
            option_id: "allow_once".to_owned(),
            name: "Allow once".to_owned(),
            kind: PermissionOptionKind::Allow,
            action: PermissionAction::Allow,
        }],
        display: None,
    };
    crate::protocol::PendingInteractionSlot::Permission { tx, request: Box::new(request) }
}

/// The tool call a fixture's prompt is about.
#[cfg(any(test, feature = "testing"))]
fn test_tool_call(
    title: &str,
    kind: forge_primitives::ToolKind,
    command: Option<&str>,
) -> forge_primitives::ToolCall {
    forge_primitives::ToolCall {
        tool_call_id: TEST_TOOL_ID.to_owned(),
        title: title.to_owned(),
        kind,
        status: forge_primitives::ToolCallStatus::Pending,
        content: Vec::new(),
        raw_input: command.map(|command| serde_json::json!({ "command": command })),
        raw_output: None,
        locations: Vec::new(),
        meta: None,
    }
}

/// The same, for a question.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn test_question(
    tx: tokio::sync::oneshot::Sender<forge_primitives::QuestionOutcome>,
) -> crate::protocol::PendingInteractionSlot {
    use forge_primitives::question::{QuestionOption, QuestionPrompt};

    let request = forge_primitives::QuestionRequest {
        tool_call: test_tool_call("AskUserQuestion", forge_primitives::ToolKind::Think, None),
        prompt: QuestionPrompt {
            question: "Which environment?".to_owned(),
            header: "Environments".to_owned(),
            multi_select: false,
            options: vec![QuestionOption {
                option_id: "staging".to_owned(),
                label: "Staging".to_owned(),
                description: None,
                preview: None,
            }],
        },
        question_index: 0,
        total_questions: 1,
    };
    crate::protocol::PendingInteractionSlot::Question { tx, request: Box::new(request) }
}

/// [`test_permission`] or [`test_question`] with a receiver nobody keeps.
///
/// `None` for every other kind: each parks in a registry of the workspace's
/// own rather than in the session's pending set, and the seeders below
/// register it there instead - so a test that wants the HELD state gets the
/// real one.
#[cfg(any(test, feature = "testing"))]
fn test_prompt(kind: PendingInteractionKind) -> Option<crate::protocol::PendingInteractionSlot> {
    match kind {
        PendingInteractionKind::Permission => {
            let (tx, _rx) = tokio::sync::oneshot::channel();
            Some(test_permission(tx))
        }
        PendingInteractionKind::Question => {
            let (tx, _rx) = tokio::sync::oneshot::channel();
            Some(test_question(tx))
        }
        PendingInteractionKind::SlackDraft
        | PendingInteractionKind::BrowserHandOff
        | PendingInteractionKind::TerminalHandOff
        | PendingInteractionKind::DocumentHandOff
        | PendingInteractionKind::SettingsWrite
        | PendingInteractionKind::Vault => None,
    }
}

#[cfg(any(test, feature = "testing"))]
impl Workspace {
    /// Mark a session as having completed its Connected handshake by
    /// stamping `session_id` on its `DomainSession` (registering one if
    /// absent). Delivery paths gate dispatch-vs-buffer on this, so tests
    /// that assert a live thread/orchestrator receives a prompt need it set -
    /// in production every Running session has it stamped by `Connected`.
    #[cfg(test)]
    pub(crate) fn mark_session_connected_for_test(&self, key: &SessionSlot, session_id: &str) {
        let domain = self
            .domain_session_for(key)
            .unwrap_or_else(|| self.register_domain_session(key.clone(), None));
        domain.lock().session_id = Some(forge_primitives::SessionId::new(session_id));
    }

    /// Construct a stub `AgentHandle` plus the matching
    /// `Receiver<forge_primitives::AgentCommand>` that drains every command
    /// dispatched to it. Tests use this to wire a stub connection
    /// without spinning up a real subprocess; the bridge underneath is
    /// `forge_agent::Agent::testing_stub` - same shape as before, now
    /// reachable from a view via `forge_workspace::Workspace::*`
    /// so a view crate needs no direct `forge-agent` dep.
    ///
    /// The returned `Receiver` carries `forge_primitives::AgentCommand`
    /// because that's what the bridge's dispatcher accepts; this is
    /// distinct from [`crate::protocol::Command`] (the workspace's
    /// outer envelope) that wraps these primitives under a
    /// `SessionSlot`.
    pub fn testing_stub_handle()
    -> (forge_agent::AgentHandle, mpsc::UnboundedReceiver<forge_primitives::AgentCommand>) {
        forge_agent::Agent::testing_stub()
    }

    /// Record a slot's failed spawn, as the connection-failure path does
    /// before it releases the session. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn record_spawn_failure_for_test(&self, slot: &SessionSlot, message: &str) {
        self.record_spawn_failure(slot, message);
    }

    /// Stamp a slot's failed-turn record the way an errored `Result`
    /// does, so a cross-crate test can read the row the surface builds.
    /// Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn record_failed_turn_for_test(&self, slot: &SessionSlot, at: std::time::SystemTime) {
        if let Some(domain) = self.domain_session_for(slot) {
            domain.lock().failed_turn_at = Some(at);
        }
    }

    /// Record a slot's death alone - the state a recovering connect leaves:
    /// the failure cleared, the death riding with the reason it left. Add
    /// [`Self::record_spawn_failure_for_test`] for the crashed-and-still-
    /// down shape, where no connect has cleared anything. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn record_death_for_test(&self, slot: &SessionSlot, occupant: &str, message: &str) {
        self.record_death(slot, SessionId::new(occupant), message);
    }

    /// Push one update onto the fan-out, so a test can watch a view react
    /// to the core without driving a session. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn emit_for_test(&self, update: SessionUpdate) {
        let _ = self.update_tx.send(update);
    }

    /// Park a Slack draft on `key` as a blocked Slack tool call would. The
    /// receiver is dropped on purpose: the tool call is the test's to
    /// simulate, and the note's own path is covered where a handler awaits
    /// it. Test-only.
    pub fn park_slack_draft_for_test(
        &self,
        key: &SessionSlot,
        draft: forge_primitives::slack::SlackDraft,
    ) {
        let _ = self.slack.register_slack_draft(key, draft);
    }

    /// [`Self::emit_for_test`], reporting whether a subscriber was there to
    /// take it.
    ///
    /// A dead subscriber is dropped from the registry on the next send, so
    /// the answer is `false` once nothing is listening - which is how a test
    /// tells a subscription still attached from one that went with its
    /// socket.
    pub fn emit_for_test_reported(&self, update: SessionUpdate) -> bool {
        self.update_tx.send(update)
    }

    /// How many subscribers are attached right now. Test-only: a test that
    /// watches a subscription arrive and leave reads this rather than asking
    /// whether an emit landed, which a permanently attached listener answers
    /// for everything.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_subscriber_count(&self) -> usize {
        self.update_tx.count()
    }

    /// How many subscribers could answer a prompt right now. Test-only: the
    /// role decides whether a browser or terminal hand-off may raise, and a
    /// test that watches a client declare it has nothing else to read.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_answering_count(&self) -> usize {
        self.update_tx.answering_count()
    }

    /// Whether the usage poller is registered and running. Test-only: the
    /// poller's first tick is a minute out and its pass reaches the network,
    /// so a cross-crate boot test reads the registry rather than watching it
    /// poll.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_usage_poller_started(&self) -> bool {
        self.supervisor.snapshot().iter().any(|member| {
            member.name == "usage_poller"
                && matches!(&member.state, forge_supervise::MemberState::Running { .. })
        })
    }

    /// Whether the dictate prewarm's start has run. Test-only: the start
    /// reaches the network for models this fixture has none of, so a
    /// cross-crate boot test reads the guard rather than watching it fetch.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_dictate_preflight_started(&self) -> bool {
        self.dictate_preflight_started.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether the voice prewarm's start has run. Test-only: the start
    /// loads multi-gigabyte weights this fixture has none of, so a
    /// cross-crate boot test reads the guard rather than watching it load.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_voice_prewarm_started(&self) -> bool {
        self.voice_prewarm_started.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Register a fresh testing-stub agent against `key`'s
    /// `DomainSession`. Returns the matching
    /// `forge_primitives::AgentCommand` receiver so tests can assert on
    /// the commands the workspace routes through it (the same shape
    /// as `testing_stub_handle()`, but with the handle installed in
    /// one step so a view's test code doesn't have to touch
    /// `AgentHandle` directly).
    ///
    /// Auto-creates a `DomainSession` for `key` when none is
    /// registered yet; otherwise overwrites the existing
    /// `DomainSession.conn` slot.
    pub fn install_testing_stub(
        &self,
        key: &SessionSlot,
    ) -> mpsc::UnboundedReceiver<forge_primitives::AgentCommand> {
        let (handle, rx) = forge_agent::Agent::testing_stub();
        let arc = Arc::new(handle);
        let domain = self
            .domain_session_for(key)
            .unwrap_or_else(|| self.register_domain_session(key.clone(), None));
        domain.lock().conn = Some(arc);
        rx
    }

    /// Put a prompt in a seat's queue exactly as a dispatch leaves it: the row
    /// a client attaching mid-queue reads, with no dispatch to drive.
    pub fn seed_queued_prompt(
        &self,
        key: &SessionSlot,
        uuid: &str,
        source: crate::protocol::PromptSource,
        text: &str,
    ) {
        let domain = self
            .domain_session_for(key)
            .unwrap_or_else(|| self.register_domain_session(key.clone(), None));
        domain.lock().record_queued_prompt(uuid, source, text, Vec::new());
    }

    /// Construct an empty `Workspace` for use in unit tests. Skips
    /// the on-disk `forge.toml` load + catalog scan that
    /// [`Workspace::new`] performs; the returned workspace carries an
    /// empty project list and an empty pool. Tests register a domain
    /// session via [`Self::register_domain_session`] before
    /// exercising any code path that needs one.
    ///
    /// Returns the workspace alongside the `SeatUpdate` receiver
    /// this constructor subscribed. The workspace's `subscribe()` slot
    /// is `None`, so a later `subscribe()` mints a stream of its own
    /// rather than handing back this one.
    pub fn testing_stub() -> (Arc<Self>, mpsc::UnboundedReceiver<SeatUpdate>) {
        Self::testing_stub_with_config_dir(PathBuf::from("/tmp/forge-testing-stub"))
    }

    /// Like `testing_stub` but with a caller-supplied `config_dir` so
    /// tests that probe disk-side APIs (catalog scan, JSONL reads)
    /// can point the stub at a tempdir of their own.
    pub fn testing_stub_with_config_dir(
        config_dir: PathBuf,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<SeatUpdate>) {
        // `empty_for_test` carries no `[[slack]]` entries, so there is
        // nothing here for `from_config` to check.
        Self::testing_stub_with_slack(
            config_dir,
            LoadedConfig::empty_for_test(),
            Arc::new(forge_tools::slack::SlackWorkspaces::default()),
            None,
        )
    }

    /// Like `testing_stub_with_config_dir` but injects a caller-built
    /// `LoadedConfig` so tests can drive the project-resolution paths
    /// (`project_for_target` / `default_project`) that read the live
    /// config's `projects`, which the `test_extra_projects` overlay
    /// does not populate. Build the config via
    /// `crate::config::load_from_dir` on a tempdir `forge.toml` fixture;
    /// `db` stays `None`, so nothing touches the real machine store.
    ///
    /// Clients come from the injected config through
    /// `SlackWorkspaces::from_config`, the only thing that checks a
    /// `[[slack]]` entry; `load_from_dir` parses the section straight
    /// through. An entry `from_config` refuses is returned as its bare
    /// error rather than degrading to a workspace with no clients, the
    /// way `new` refuses to boot on the same error. A malformed fixture
    /// has to fail where the test that built it can see it.
    ///
    /// `#[cfg(test)]` because `LoadedConfig` is crate-private and only
    /// this crate's own test modules call it; the feature build, which
    /// exists for the cross-crate constructors above, has no use for it.
    #[cfg(test)]
    pub(crate) fn testing_stub_with_config(
        config_dir: PathBuf,
        config: LoadedConfig,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<SeatUpdate>), String> {
        let slack = forge_tools::slack::SlackWorkspaces::from_config(
            &config.slack,
            &reqwest::Client::new(),
        )?;
        let systemone = crate::systemone::client_for(
            config.systemone.as_ref(),
            &crate::config::forge_data_dir(&config_dir).join("forge.toml"),
        )
        .map_err(|error| error.to_string())?
        .map(Arc::new);
        Ok(Self::testing_stub_with_slack(config_dir, config, Arc::new(slack), systemone))
    }

    /// A `testing_stub` whose terminal runs `shell`, so terminal tests do not
    /// follow the developer's `$SHELL`. Test-only.
    #[cfg(test)]
    pub(crate) fn testing_stub_with_terminal_shell(
        shell: &str,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<SeatUpdate>) {
        let mut config = LoadedConfig::empty_for_test();
        config.terminal.shell = shell.to_owned();
        Self::testing_stub_with_slack(
            PathBuf::from("/tmp/forge-testing-stub-terminal-shell"),
            config,
            Arc::new(forge_tools::slack::SlackWorkspaces::default()),
            None,
        )
    }

    /// `Self::testing_stub_with_config` with the Slack clients supplied
    /// by the caller, so a test can drive a real facade against a double
    /// rather than a live workspace.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn testing_stub_with_slack(
        config_dir: PathBuf,
        mut config: LoadedConfig,
        slack: Arc<forge_tools::slack::SlackWorkspaces>,
        systemone: Option<Arc<forge_system_one::SystemOneClient>>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<SeatUpdate>) {
        // Mirror the boot-time `ensure_forge_data_dir`: stub-based tests
        // that exercise the cron / state stores expect `forge/` present.
        let _ = crate::config::ensure_forge_data_dir(&config_dir);
        // An unset tts or dictate models_dir on a stub config defaults inside
        // the stub's own app-support base, so a stub workspace leaves the
        // machine's cache alone; explicit values stay as given. Stub
        // workspaces only: `new_for_test` is intentionally untouched and an
        // unset models_dir there still resolves to the platform cache
        // (`dirs::cache_dir()/forge-tts`, `dirs::cache_dir()/forge-dictate`).
        let app_support_base = config_dir.join("app-support");
        if config.tts.models_dir.is_none() {
            config.tts.models_dir =
                Some(app_support_base.join("tts-models").to_string_lossy().into_owned());
        }
        if config.dictate.models_dir.is_none() {
            config.dictate.models_dir =
                Some(app_support_base.join("dictate-models").to_string_lossy().into_owned());
        }
        let update_tx = UpdateFanout::default();
        // A stub's caller stands in for the frontend, so it answers.
        let update_rx = update_tx.subscribe(SubscriberRole::Answering);
        let (kick_dispatcher_tx, kick_dispatcher_rx) = mpsc::unbounded_channel::<KickRequest>();
        let config_dictate = config.dictate.clone();
        let accounts = std::sync::Arc::new(forge_gateway::AccountPool::empty_for_test());
        // A stub workspace never binds the listener, so nothing forwards
        // through this client; the leg's own construction is covered by the
        // gateway's tests.
        let gateway = std::sync::Arc::new(forge_gateway::forward::Gateway::new(
            std::sync::Arc::clone(&accounts),
            reqwest::Client::new(),
        ));
        // `new_for_test`'s convention: the stub's whole app-support base
        // sits under the test's own config dir.
        let app_support = Some(app_support_base);
        let pending_seq: Arc<Mutex<HashMap<SessionSlot, u64>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let vault_ports = Arc::new(crate::vault_host::VaultPorts::new(
            update_tx.clone(),
            Arc::clone(&pending_seq),
        ));
        let vault: Arc<parking_lot::RwLock<Option<Arc<forge_tools::vault::VaultSession>>>> =
            Arc::new(parking_lot::RwLock::new(None));
        let sink: Arc<dyn forge_primitives::AskSink> = vault_ports.clone();
        let emit: Arc<dyn forge_tools::vault::VaultEmit> = vault_ports.clone();
        let vault_asks =
            Arc::new(forge_tools::vault::VaultAsks::new(Arc::clone(&vault), emit, sink));
        let browser_handoffs = Arc::new(Mutex::new(HashMap::new()));
        let terminal_handoffs = Arc::new(Mutex::new(crate::terminal::TerminalHandOffs::default()));
        let document_handoffs =
            Arc::new(parking_lot::Mutex::new(crate::documents::DocumentHandOffRegistry::default()));
        let settings_writes = Arc::new(Mutex::new(HashMap::new()));
        let db: Arc<Mutex<Option<crate::store::Db>>> = Arc::new(Mutex::new(None));
        let (cron, cron_ports) =
            crate::crons::build(Vec::new(), false, Arc::clone(&db), update_tx.clone());
        let (slack, slack_ports) = crate::slack::build(
            slack,
            config.slack.clone(),
            Vec::new(),
            false,
            Arc::clone(&db),
            update_tx.clone(),
            Arc::clone(&pending_seq),
        );
        let ask_sources: Vec<Arc<dyn forge_primitives::AskSource>> = crate::ask_sources::registered(
            &slack,
            &browser_handoffs,
            &terminal_handoffs,
            &document_handoffs,
            &vault_asks,
            &settings_writes,
        );
        let (settings, _settings_rx) = tokio::sync::watch::channel(None);
        let workspace = Self {
            config_dir,
            config: parking_lot::RwLock::new(Arc::new(config)),
            // The stub accepts every artifact: a test that is about the
            // gate installs its own verifier with
            // `install_evidence_verifier`.
            evidence_verifier: parking_lot::RwLock::new(Arc::new(AcceptingEvidence)),
            settings,
            settings_write: parking_lot::Mutex::new(()),
            reload_generation: std::sync::atomic::AtomicU64::new(0),
            reload_gate: std::sync::Mutex::new(()),
            reload_serial: Mutex::new(()),
            reload_pause: Mutex::new(None),
            chase_interleave: Mutex::new(None),
            move_interleave: Mutex::new(None),
            sweep_clock: Mutex::new(std::collections::VecDeque::new()),
            #[cfg(test)]
            task_row_clones: std::sync::atomic::AtomicUsize::new(0),
            wall_clock: Mutex::new(None),
            systemone: parking_lot::RwLock::new(systemone),
            voice: std::sync::OnceLock::new(),
            catalog: Arc::new(Mutex::new(HashMap::new())),
            app_support,
            app_support_error: None,
            pool: Mutex::new(HashMap::new()),
            // A stub reaches no network either: the refill has nothing to
            // fetch.
            pricing_fetcher: crate::workspace::default_pricing_fetcher(),
            #[cfg(any(test, feature = "testing"))]
            test_spawn_handle: Mutex::new(None),
            test_spawn_server: Mutex::new(None),
            accounts,
            gateway,
            // A stub workspace pretends the listener is bound: the
            // tests driving it never open a socket, and the boot gate
            // must read open for spawns to proceed.
            gateway_ready: std::sync::atomic::AtomicBool::new(true),
            gateway_port: crate::config::DEFAULT_GATEWAY_PORT,
            gateway_url: Mutex::new(Some(format!(
                "http://127.0.0.1:{}",
                crate::config::DEFAULT_GATEWAY_PORT
            ))),
            gateway_bind_error: Mutex::new(None),
            dictate: Arc::new(crate::dictate::Dictate::new(&config_dictate)),
            browser_host: std::sync::OnceLock::new(),
            live_seats_lock: std::sync::Mutex::new(()),
            live_seats_generation: std::sync::atomic::AtomicU64::new(0),
            live_seats_gate: Mutex::new(None),
            document_handoffs,
            session_documents_roots: parking_lot::Mutex::new(HashMap::new()),
            dictate_catalogue: Mutex::new(crate::catalogue::CatalogueState::default()),
            dictate_install: Mutex::new(crate::install::InstallState::default()),
            dictate_activate: Mutex::new(crate::install::ActivateState::default()),
            dictate_bench: Mutex::new(crate::bench::BenchState::default()),
            dictate_bench_cancel: std::sync::atomic::AtomicBool::new(false),
            speaking_bench: Mutex::new(crate::bench::SpeakingBenchState::default()),
            speaking_bench_cancel: std::sync::atomic::AtomicBool::new(false),
            bench_claim: std::sync::atomic::AtomicBool::new(false),
            read_aloud_error: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_catalogue_source: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_cleanup_source: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_hub: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_catalogue_dir: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_read_aloud_dir: Mutex::new(None),
            update_tx,
            command_senders: Mutex::new(HashMap::new()),
            session_teardowns: Mutex::new(HashMap::new()),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
            live_threads: Mutex::new(HashMap::new()),
            #[cfg(any(test, feature = "testing"))]
            slack_park_gate: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            slack_edit_settle_gate: Mutex::new(None),
            drive_clocks: Mutex::new(HashMap::new()),
            worktree_claims: std::sync::Arc::new(parking_lot::Mutex::new(HashMap::new())),
            despawn_cleanups: Mutex::new(HashSet::new()),
            spawn_failures: Mutex::new(HashMap::new()),
            failed_pre_connect_attempts: Mutex::new(HashSet::new()),
            fresh_thread_starts: Mutex::new(HashMap::new()),
            deaths: Mutex::new(HashMap::new()),
            heal_progress: Mutex::new(HashMap::new()),
            healing: std::sync::OnceLock::new(),
            held_work_seats: crate::work::HeldSeats::default(),
            domain_handles: Mutex::new(HashMap::new()),
            release_probe: Mutex::new(None),
            sweep_probe: Mutex::new(None),
            vault_clear_probe: Mutex::new(None),
            death_clear_probe: Mutex::new(None),
            spawn_lookup_probe: Mutex::new(None),
            spawn_rebuild_probe: Mutex::new(None),
            session_drop_probe: Mutex::new(None),
            pre_connect_release_probe: Mutex::new(None),
            progress: Arc::new(crate::progress::ProgressWatch::new()),
            review_origin: Mutex::new(HashMap::new()),
            review_activity: Mutex::new(HashMap::new()),
            supervisor: Arc::new(forge_supervise::Supervisor::new()),
            dictate_preflight_started: std::sync::atomic::AtomicBool::new(false),
            voice_prewarm_started: std::sync::atomic::AtomicBool::new(false),
            voice_prewarm_dispatched: std::sync::atomic::AtomicBool::new(false),
            kick_dispatcher_tx,
            kick_dispatcher_rx_slot: Mutex::new(Some(kick_dispatcher_rx)),
            _single_instance_lock: None,
            cron,
            cron_ports,
            tasks: Mutex::new(Vec::new()),
            tasks_load_failed: std::sync::atomic::AtomicBool::new(false),
            parked_by_slot: Mutex::new(HashMap::new()),
            pending_handoffs: Mutex::new(HashMap::new()),
            windows: Mutex::new(HashMap::new()),
            swap_epochs: std::sync::atomic::AtomicU64::new(0),
            gotify_subs: Mutex::new(Vec::new()),
            db,
            catalog_loaded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            catalog_scan_started: std::sync::atomic::AtomicBool::new(false),
            service_status: Arc::new(Mutex::new(None)),
            service_status_probe_started: std::sync::atomic::AtomicBool::new(false),
            gotify_connected: Mutex::new(false),
            gotify_app_index: Mutex::new(HashMap::new()),
            gotify_subsystem: Mutex::new(None),
            slack,
            slack_ports,
            browser_handoffs,
            terminals: Mutex::new(HashMap::new()),
            terminal_close_epochs: Mutex::new(HashMap::new()),
            terminal_gates: Arc::new(Mutex::new(HashMap::new())),
            terminal_handoffs,
            next_terminal_id: std::sync::atomic::AtomicU16::new(1),
            settings_writes,
            vault,
            vault_asks,
            vault_ports,
            ask_sources,
            pending_seq,
            respawn_in_flight: Mutex::new(std::collections::HashSet::new()),
            command_intercept: Mutex::new(None),
            test_extra_projects: Mutex::new(Vec::new()),
            test_user_preferences: Mutex::new(None),
            test_claude_pid: Mutex::new(HashMap::new()),
            test_scan_gate: Mutex::new(None),
        };
        let workspace = Arc::new(workspace);
        workspace.bind_slack();
        workspace.bind_cron();
        (workspace, update_rx)
    }

    /// Hold the CLI's per-user preferences document, so a cross-crate test
    /// reads an ignore preference without the machine's own
    /// `$HOME/.claude.json`. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_user_preferences(&self, preferences: serde_json::Value) {
        *self.test_user_preferences.lock() = Some(preferences);
    }

    /// Give a fixture seat a live `claude` pid, so its held loop walks a real
    /// process tree with no CLI behind it. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_claude_pid(&self, key: &SessionSlot, pid: u32) {
        self.test_claude_pid.lock().insert(key.clone(), pid);
    }

    /// Hold every stale read at `gate` until the fixture adds permits, so a
    /// test can say what a hold answers while its scans are still in flight.
    /// Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_scan_gate(&self, gate: Arc<tokio::sync::Semaphore>) {
        *self.test_scan_gate.lock() = Some(gate);
    }

    /// Stand a stub Hub in for the network, so a speaking install runs
    /// against the fixture's own bytes. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_test_hub_for_test(&self, hub: Arc<dyn crate::hub::HubPort>) {
        *self.test_hub.lock() = Some(hub);
    }

    /// Report the seat's tree moved, as the file watch's own mark does, so a
    /// cross-crate test drives the watch's pass instead of waiting on the OS
    /// daemon's delivery, which has no budget to derive a wait from.
    /// Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn note_tree_moved_for_test(&self, key: &SessionSlot) {
        self.held_work_seats.mark_tree_moved(key);
    }

    /// The mark a held seat's watch raises at the end of every pass, so a test
    /// waits for a pass rather than for a clock. `None` for a seat held by
    /// nobody. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn watch_pass_done_for_test(&self, key: &SessionSlot) -> Option<Arc<tokio::sync::Notify>> {
        self.held_work_seats.pass_done(key)
    }

    /// Hold the next [`Self::live_seats`] capture between its mint and its
    /// reads: the returned receiver fires once it is held, and a message on
    /// the returned sender releases it. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn pause_next_live_seats_capture(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        *self.live_seats_gate.lock() = Some((reached_tx, resume_rx));
        (reached_rx, resume_tx)
    }

    /// Hold the next reload inside its serialized body: the returned
    /// receiver fires once it is held, and a message on the returned sender
    /// releases it. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn pause_next_reload(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        *self.reload_pause.lock() = Some((reached_tx, resume_rx));
        (reached_rx, resume_tx)
    }

    /// Hold this capture where a test armed [`Self::pause_next_live_seats_capture`].
    /// Test-only: a production capture never meets a gate.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn pass_live_seats_gate(&self) {
        let gate = self.live_seats_gate.lock().take();
        if let Some((reached, resume)) = gate {
            let _ = reached.send(());
            let _ = resume.recv();
        }
    }
}

/// Test-mode command interception. Feature-gated and `pub` for the same
/// reason the seeds below are: a view's tests reach for these to
/// assert what boot WOULD have spawned, without starting a subprocess.
#[cfg(any(test, feature = "testing"))]
impl Workspace {
    /// Enable test-mode app-level command interception. After this
    /// call, every `Command` routed through the app-level branch of
    /// `dispatch` is buffered in lieu of running the spawn handler;
    /// drain via `drain_test_dispatch_buffer`. No-op if already
    /// enabled. Test-only - tests use this to assert what would
    /// have been dispatched without spinning up real subprocesses.
    pub fn enable_test_dispatch_intercept(&self) {
        let mut intercept = self.command_intercept.lock();
        if intercept.is_none() {
            *intercept = Some(Vec::new());
        }
    }

    /// Turn the test intercept off, so a test can drive a route that must
    /// fail. `nudge_task_for` and friends arm it by default.
    pub fn disable_test_dispatch_intercept(&self) {
        *self.command_intercept.lock() = None;
    }

    /// Whether the rotation announcer is registered and running, so a test
    /// pins that the boot call actually reaches the one watcher.
    pub fn test_rotation_announcer_started(&self) -> bool {
        self.supervisor.snapshot().iter().any(|member| {
            member.name == "rotation_announcer"
                && matches!(&member.state, forge_supervise::MemberState::Running { .. })
        })
    }

    /// Drain every app-level `Command` captured since the last call.
    /// Returns empty when no intercept was enabled or no commands
    /// were dispatched. Test-only.
    pub fn drain_test_dispatch_buffer(&self) -> Vec<crate::protocol::Command> {
        let mut intercept = self.command_intercept.lock();
        match intercept.as_mut() {
            Some(buffer) => std::mem::take(buffer),
            None => Vec::new(),
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl Workspace {
    /// Plant a session row in the seat state a boot test derives from, so
    /// the wave can be driven without running a real spawn first. Test-only.
    pub fn seed_seat_state_for_test(
        &self,
        org: &str,
        project: &str,
        label: &str,
        state: crate::store::sessions::SeatState,
    ) -> anyhow::Result<()> {
        let store = self.db.lock();
        let db = store.as_ref().ok_or_else(|| anyhow::anyhow!("the fixture has no store"))?;
        let record = crate::store::sessions::SessionRecord {
            org: org.to_owned(),
            project: project.to_owned(),
            label: label.to_owned(),
            session_id: Some(format!("{label}-id")),
            charter: None,
            kick: None,
            resume_kick: None,
            interactive: None,
            seat_state: Some(state),
            is_git_repo: None,
            mcp_families: None,
            cwd: None,
            engine: None,
        };
        crate::store::sessions::put(db, &record)
    }

    /// Park a terminal hand-off on `slot` as a blocked `terminal__hand_off`
    /// call would, so a transport test can type through the hand-off's door.
    /// Test-only.
    pub fn park_terminal_hand_off(
        &self,
        slot: &SessionSlot,
        terminal: u16,
    ) -> Result<String, String> {
        self.register_terminal_hand_off(slot, terminal, "a transport test parks this")
            .map(|(id, _answer)| id.to_string())
    }

    /// Answer a parked terminal hand-off with Done, as the dock's button
    /// would. Test-only.
    pub fn answer_terminal_hand_off(self: &Arc<Self>, id: &str, slot: &SessionSlot) {
        let Ok(id) = uuid::Uuid::parse_str(id) else { return };
        let _ = self.resolve_terminal_hand_off(
            id,
            slot,
            forge_primitives::terminal::TerminalHandOffAnswer {
                ending: forge_primitives::browser::HandOffEnding::Done,
                source: forge_primitives::browser::HandOffSource::Unstated,
                client: None,
            },
        );
    }

    /// Append a synthetic project to the test overlay searched first
    /// by `find_project_view_by_name`. Used by respawn tests
    /// to drive the Connected-hook thread-spawn trigger without
    /// writing a real `forge.toml`. Test-only.
    pub fn seed_test_project(&self, name: &str, path: &str) {
        self.seed_test_project_inner(
            name,
            path,
            std::collections::HashMap::new(),
            None,
            None,
            forge_agent::client::EngineSetting::built_in(),
        );
    }

    /// [`Workspace::seed_test_project`] with a project env, so a terminal
    /// test can put a fake `sudo` and a temp HOME on the seat. Test-only.
    pub fn seed_test_project_with_env(
        &self,
        name: &str,
        path: &str,
        env: std::collections::HashMap<String, String>,
    ) {
        self.seed_test_project_inner(
            name,
            path,
            env,
            None,
            None,
            forge_agent::client::EngineSetting::built_in(),
        );
    }

    /// [`Workspace::seed_test_project`] with an outward connector, so the
    /// gate's connector half has a project that opted in. Test-only.
    pub fn seed_test_project_with_connector(
        &self,
        name: &str,
        path: &str,
        connector: crate::config::ConnectorKind,
    ) {
        self.test_extra_projects.lock().push(crate::config::LoadedProject {
            name: name.to_owned(),
            path: std::path::PathBuf::from(path),
            project_key: forge_userdata::catalog::scan::project_key_for_directory(Some(path)),
            connector: Some(connector),
            display_path: path.to_owned(),
            org: "TestOrg".to_owned(),
            accounts: vec!["acct-a".to_owned()],
            fallback_accounts: Vec::new(),
            model: None,
            env: seeded_project_env(std::collections::HashMap::new()),
            env_file: None,
            max_threads: None,
            permission_mode: forge_primitives::permission::PermissionMode::Auto,
            document_roots: Vec::new(),
            handoff: None,
            browser_profile: forge_primitives::browser::ProfileKey::from_parts_for_test(
                "TestOrg", "default",
            ),
            slack_workspace: None,
            engine: forge_agent::client::EngineSetting::built_in(),
        });
    }

    /// [`Workspace::seed_test_project`] with an engine, so a test can drive
    /// the spawn paths a `forge` key changes. Test-only.
    pub fn seed_test_project_with_engine(
        &self,
        name: &str,
        path: &str,
        engine: forge_agent::client::Engine,
    ) {
        self.seed_test_project_inner(
            name,
            path,
            std::collections::HashMap::new(),
            None,
            None,
            forge_agent::client::EngineSetting {
                engine,
                scope: forge_agent::client::EngineScope::Project {
                    org: "TestOrg".to_owned(),
                    project: name.to_owned(),
                },
            },
        );
    }

    /// [`Workspace::seed_test_project`] with a Slack binding, so a facade
    /// test can drive the slot-to-workspace resolution. Test-only.
    pub fn seed_test_project_with_slack_workspace(&self, name: &str, path: &str, workspace: &str) {
        self.seed_test_project_inner(
            name,
            path,
            std::collections::HashMap::new(),
            None,
            Some(workspace),
            forge_agent::client::EngineSetting::built_in(),
        );
    }

    /// [`Workspace::seed_test_project`] with the project's
    /// `max_threads` override, so facade tests can
    /// exercise the override arm of the capacity read. Test-only.
    pub fn seed_test_project_with_max_threads(&self, name: &str, path: &str, max_threads: usize) {
        self.seed_test_project_inner(
            name,
            path,
            std::collections::HashMap::new(),
            Some(max_threads),
            None,
            forge_agent::client::EngineSetting::built_in(),
        );
    }

    fn seed_test_project_inner(
        &self,
        name: &str,
        path: &str,
        env: std::collections::HashMap<String, String>,
        max_threads: Option<usize>,
        slack_workspace: Option<&str>,
        engine: forge_agent::client::EngineSetting,
    ) {
        self.test_extra_projects.lock().push(crate::config::LoadedProject {
            name: name.to_owned(),
            path: std::path::PathBuf::from(path),
            project_key: forge_userdata::catalog::scan::project_key_for_directory(Some(path)),
            connector: None,
            display_path: path.to_owned(),
            org: "TestOrg".to_owned(),
            accounts: vec!["acct-a".to_owned()],
            fallback_accounts: Vec::new(),
            model: None,
            env: seeded_project_env(env),
            env_file: None,
            max_threads,
            permission_mode: forge_primitives::permission::PermissionMode::Auto,
            document_roots: Vec::new(),
            handoff: None,
            browser_profile: forge_primitives::browser::ProfileKey::from_parts_for_test(
                "TestOrg", "default",
            ),
            slack_workspace: slack_workspace.map(str::to_owned),
            engine,
        });
    }

    #[cfg(any(test, feature = "testing"))]
    /// Stand in a stub handle for the next cold spawn, so a test can read
    /// the launch settings the spawn hands its child. Consumed by that
    /// spawn: a test that asserts on one installs one.
    pub fn install_test_spawn_handle(&self, handle: forge_agent::AgentHandle) {
        *self.test_spawn_handle.lock() = Some(handle);
    }

    /// The installed stand-in, taken so one spawn cannot use it twice.
    pub(crate) fn take_test_spawn_handle(&self) -> Option<forge_agent::AgentHandle> {
        self.test_spawn_handle.lock().take()
    }

    /// The `forge` MCP server the last spawn composed, so a test can drive a
    /// tool through the spawn's OWN wiring rather than a copy of it.
    pub fn test_spawn_server(&self) -> Option<forge_sdk::mcp::server::McpServer> {
        self.test_spawn_server.lock().clone()
    }

    /// Set the gateway listener's ready flag. Test-only.
    pub fn seed_test_gateway_ready(&self, ready: bool) {
        self.gateway_ready.store(ready, std::sync::atomic::Ordering::Release);
    }

    /// Set the Gotify stream's connection flag, so a cross-crate test can
    /// give the two connectors' liveness flags different values. Two
    /// false-valued bools read as agreement, which lets a read wired to
    /// the wrong connector pass unnoticed. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_gotify_connected(&self, connected: bool) {
        *self.gotify_connected.lock() = connected;
    }

    /// Mark `account` Ready, so a cross-crate test can render chip-bearing
    /// rows without driving the real account loader. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_ready_account(&self, account: &str) {
        self.accounts
            .set_loading(&AccountKey(account.to_owned()), forge_gateway::LoadingState::Ready);
    }

    /// Drive `account` to `state` directly, so a cross-crate test can
    /// render a mid-flight or bailed preflight screen without the real
    /// loader. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_account_state(&self, account: &str, state: forge_gateway::LoadingState) {
        self.accounts.set_loading(&AccountKey(account.to_owned()), state);
    }

    /// Arm dictation with an engine over `models_dir`: its weights are
    /// absent, so a take registers, meters and resolves without a model.
    /// The caller holds the directory for as long as the engine is
    /// wanted. Test-only.
    ///
    /// **The read-aloud set moves here too**, because its own resolution
    /// falls back to the machine's app-support dir whatever config dir a
    /// fixture gave the workspace: a test that kept a recording would write
    /// into the real one and the next run would read it back.
    #[cfg(any(test, feature = "testing"))]
    pub fn install_test_dictate_engine(
        &self,
        models_dir: &std::path::Path,
    ) -> Result<(), forge_dictate::Error> {
        let engine = forge_dictate::Engine::new(
            forge_dictate::ConfigBuilder::new().models_dir(models_dir).normalizer(None).build(),
        )?;
        *self.dictate.state.engine.lock() = Some(engine);
        *self.test_read_aloud_dir.lock() = Some(models_dir.join("dictate-read-aloud"));
        Ok(())
    }

    /// A hold on the next submitted dictation take's answer, so a transport
    /// test can drop a connection while the transcript is still running and
    /// then hand it the words the take would have produced. One hold answers
    /// one take. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn install_test_dictate_answers(
        &self,
    ) -> Result<std::sync::mpsc::Receiver<std::sync::mpsc::Sender<String>>, String> {
        let engine = self.dictate.state.engine.lock().clone();
        engine
            .map(|engine| engine.install_test_answers())
            .ok_or_else(|| "no dictate engine is installed".to_owned())
    }

    /// Mark `key` live the way a started session is - a command sender
    /// with nothing behind it - so a liveness gate reads true without a
    /// CLI. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn mark_test_session_live(&self, key: &SessionSlot) {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        // Held for the process's length: a dropped receiver reads as a
        // session that has gone, which is the very state this marks the
        // absence of.
        Box::leak(Box::new(receiver));
        self.command_senders.lock().insert(key.clone(), sender);
    }

    /// A `testing_stub` whose `[dictate] enabled` is true, so a
    /// cross-crate test exercises the key handler's enabled path
    /// without a model download. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn testing_stub_with_dictate_enabled() -> (Arc<Self>, mpsc::UnboundedReceiver<SeatUpdate>) {
        let mut config = LoadedConfig::empty_for_test();
        config.dictate.enabled = true;
        Self::testing_stub_with_slack(
            PathBuf::from("/tmp/forge-testing-stub-dictate"),
            config,
            Arc::new(forge_tools::slack::SlackWorkspaces::default()),
            None,
        )
    }

    /// Pool `key` as a live session and bind `account` to it, so a
    /// cross-crate test can render the account panel against a real
    /// binding without spawning a CLI. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_bound_session(&self, key: &SessionSlot, account: &str) {
        let (handle, _rx) = forge_agent::Agent::testing_stub();
        let account = AccountKey(account.to_owned());
        let session_id = "test-bound-session".to_owned();
        self.pool.lock().insert(
            key.clone(),
            PooledAgent {
                handle: Arc::new(handle),
                account: account.clone(),
                permission_mode: None,
                registration: Some(forge_gateway::binding::Registration {
                    org: key.org().to_owned(),
                    project: key.project().to_owned(),
                    session: session_id.clone(),
                    account: account.clone(),
                    provider: forge_primitives::account::Provider::Anthropic,
                }),
                session_id: session_id.clone(),
            },
        );
        self.gateway.bindings.bind(key.org(), key.project(), &session_id, account);
    }

    /// Pool `key` under `session_id`, so a cross-crate test can read the
    /// transcript that id names. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_running_session_id(&self, key: &SessionSlot, session_id: &str) {
        let (handle, _rx) = forge_agent::Agent::testing_stub();
        self.pool.lock().insert(
            key.clone(),
            PooledAgent {
                handle: Arc::new(handle),
                account: AccountKey("TestAccount".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: session_id.to_owned(),
            },
        );
    }

    /// Record `session_id` as the store's row for `key` with nothing live
    /// behind it: the seat a wake resumes, whose transcript is the last
    /// session it ran. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_stored_session_id(&self, key: &SessionSlot, session_id: &str) {
        self.record_session_id(key.org(), key.project(), key.label(), session_id);
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_usage(&self, account: &str, snapshot: forge_primitives::usage::UsageSnapshot) {
        self.accounts.set_usage(&AccountKey(account.to_owned()), snapshot);
    }

    /// Advertise `commands` and `agents` for `slot`, registering its
    /// domain if it has none, so a cross-crate test can read what the
    /// CLI's init frame would have left behind without driving the wire.
    /// Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_advertised_catalogues(
        &self,
        slot: &SessionSlot,
        commands: Vec<forge_primitives::AvailableCommand>,
        agents: Vec<forge_primitives::AvailableAgent>,
    ) {
        let domain = self
            .domain_session_for(slot)
            .unwrap_or_else(|| self.register_domain_session(slot.clone(), None));
        let mut domain = domain.lock();
        domain.available_commands = commands;
        domain.available_agents = agents;
    }

    /// Record `prompts` as this seat's delivered rows, registering its domain
    /// if it has none, so a cross-crate test can read the re-key a served
    /// page carries (#3073). Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_delivered_prompts(&self, slot: &SessionSlot, prompts: &[(&str, &str)]) {
        let domain = self
            .domain_session_for(slot)
            .unwrap_or_else(|| self.register_domain_session(slot.clone(), None));
        let mut domain = domain.lock();
        for (uuid, text) in prompts {
            domain.record_delivered_prompt(uuid, text);
        }
    }

    /// Park one ask of `kind` on `slot`, so a test can read the state a held
    /// turn produces without driving the wire. A prompt's domain is
    /// registered when it has none; a registry ask parks in its own registry
    /// and needs no domain. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_pending_interaction(&self, slot: &SessionSlot, kind: PendingInteractionKind) {
        self.seed_test_asks(slot, kind, 1);
    }

    /// Park `count` unanswered asks of `kind` on `slot` under distinct ids,
    /// the way a session holding a queue of them reads. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_prompt_queue(
        &self,
        slot: &SessionSlot,
        kind: PendingInteractionKind,
        count: usize,
    ) {
        self.seed_test_asks(slot, kind, count);
    }

    /// Park `count` asks of `kind` in the place that kind really lives - the
    /// session's pending set for a prompt, its own registry for everything
    /// else - so the fixture is the state, not a stand-in. A registry ask is
    /// inserted directly: the hand-offs and the draft carry a sender whose
    /// receiver nobody kept, and the settings and vault asks, whose sender is
    /// optional, carry `None`. Each parked ask then takes its number, the way
    /// every production registration does, so a seeded ask reads the identity
    /// the app would give it. It is the parking that makes the seat need a
    /// person, and no test answers a seeded ask through its own oneshot.
    #[cfg(any(test, feature = "testing"))]
    fn seed_test_asks(&self, slot: &SessionSlot, kind: PendingInteractionKind, count: usize) {
        use forge_primitives::browser::HandOffEnding;
        match kind {
            PendingInteractionKind::Question | PendingInteractionKind::Permission => {
                let domain = self
                    .domain_session_for(slot)
                    .unwrap_or_else(|| self.register_domain_session(slot.clone(), None));
                {
                    let mut domain = domain.lock();
                    for index in 0..count {
                        if let Some(prompt) = test_prompt(kind) {
                            domain
                                .pending_interactions
                                .insert(format!("test-tool-{index}"), prompt);
                        }
                    }
                }
                for _ in 0..count {
                    self.note_ask(slot);
                }
            }
            PendingInteractionKind::DocumentHandOff => {
                // The registration parks the ask and takes its number.
                for _ in 0..count {
                    let _ = self.register_document_hand_off(
                        slot,
                        TEST_DOCUMENT_PATH,
                        true,
                        "read the test document",
                    );
                }
            }
            PendingInteractionKind::SlackDraft => {
                for _ in 0..count {
                    let draft = forge_primitives::slack::SlackDraft {
                        id: uuid::Uuid::new_v4(),
                        workspace: "test".to_owned(),
                        conversation: "C-test".to_owned(),
                        conversation_label: "test".to_owned(),
                        thread_ts: None,
                        text: "test".to_owned(),
                        operation: forge_primitives::slack::SlackDraftOperation::Post,
                        thread: None,
                        tagged: Vec::new(),
                    };
                    self.slack.seed_draft(slot, draft);
                    self.note_ask(slot);
                }
            }
            PendingInteractionKind::BrowserHandOff => {
                for _ in 0..count {
                    let (sender, _receiver) = tokio::sync::oneshot::channel::<HandOffEnding>();
                    let handoff = forge_primitives::browser::HandOff {
                        id: uuid::Uuid::new_v4(),
                        reason: "test".to_owned(),
                        tab: 1,
                        target: "test-target".to_owned(),
                    };
                    self.browser_handoffs
                        .lock()
                        .insert(handoff.id, (slot.clone(), handoff, sender));
                    self.note_ask(slot);
                }
            }
            PendingInteractionKind::TerminalHandOff => {
                for _ in 0..count {
                    let (sender, _receiver) = tokio::sync::oneshot::channel::<HandOffEnding>();
                    let handoff = forge_primitives::terminal::TerminalHandOff {
                        id: uuid::Uuid::new_v4(),
                        reason: "test".to_owned(),
                        terminal: 1,
                    };
                    self.terminal_handoffs.lock().insert(
                        handoff.id,
                        crate::workspace::ParkedTerminalHandOff {
                            owner: slot.clone(),
                            handoff,
                            sender,
                            seat_path: None,
                        },
                    );
                    self.note_ask(slot);
                }
            }
            PendingInteractionKind::SettingsWrite => {
                for _ in 0..count {
                    let ask = forge_primitives::settings::SettingsWriteAsk {
                        id: uuid::Uuid::new_v4(),
                        edits: vec![forge_primitives::settings::SettingsWriteChange {
                            key: "sessions.heal_attempts".to_owned(),
                            current: serde_json::json!(2),
                            proposed: serde_json::json!(4),
                            unset: false,
                        }],
                    };
                    self.settings_writes.lock().insert(ask.id, (slot.clone(), ask, None));
                    self.note_ask(slot);
                }
            }
            PendingInteractionKind::Vault => {
                for _ in 0..count {
                    let draft = forge_primitives::vault::VaultDraft::new(
                        forge_primitives::vault::VaultTool::Search,
                        "test",
                    );
                    self.vault_asks.seed(slot, draft);
                    self.note_ask(slot);
                }
            }
        }
    }

    /// Persist a dynamic-thread row directly, bypassing `agents__spawn`.
    /// Cross-crate test access to the otherwise `pub(crate)` store write
    /// so a view can render launchpad thread rows against a seeded row.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_thread_row(&self, project_key: &ProjectKey, label: &str) {
        let _ = self.record_thread_row(
            project_key,
            label,
            &format!("{label}-test-id"),
            &format!("charter for {label}"),
            None,
            None,
            false,
            // Non-git: the seeded row nests under its project in the
            // launchpad without needing a worktree on disk.
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        );
    }

    /// [`Self::seed_test_thread_row`] with the thread pointed at its own
    /// tree, the way a spawn with `cwd` records it.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_thread_row_at(
        &self,
        project_key: &ProjectKey,
        label: &str,
        cwd: &str,
        is_git_repo: bool,
    ) {
        let _ = self.record_thread_row(
            project_key,
            label,
            &format!("{label}-test-id"),
            &format!("charter for {label}"),
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo, cwd: Some(cwd.to_owned()) },
            None,
            None,
        );
    }

    /// [`Self::seed_test_thread_row`] for a thread that was spawned in a
    /// git repo, so its tree is the worktree under the project rather than
    /// the project root. The flag is what [`crate::Workspace::cwd_for_session`]
    /// composes the directory from, so a fixture that seeds the row without
    /// it hands the test the project's own tree.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_git_thread_row(&self, project_key: &ProjectKey, label: &str) {
        let _ = self.record_thread_row(
            project_key,
            label,
            &format!("{label}-test-id"),
            &format!("charter for {label}"),
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: true, cwd: None },
            None,
            None,
        );
    }

    /// Attach a store to the stub. Every other testing constructor leaves
    /// `db` as `None` so nothing touches the real machine store; this one
    /// opens the caller's own redb, for the tests that read persisted rows
    /// (the thread-seat set, the launchpad's labels). Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn attach_store_for_test(&self, db: crate::store::Db) {
        *self.db.lock() = Some(db);
    }

    /// Write a session row for `slot` carrying `charter`, bypassing a
    /// spawn. A test that drives `/new` needs the store to already hold
    /// the thread's mission, which is what the re-delivery reads; the
    /// `interactive` flag is what its respawn reads to decide whether the
    /// thread may put a question to its user.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_session_charter(&self, slot: &SessionSlot, charter: &str, interactive: bool) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        let _ = crate::store::sessions::put(
            db,
            &crate::store::sessions::SessionRecord {
                org: slot.org().to_owned(),
                project: slot.project().to_owned(),
                label: slot.label().to_owned(),
                session_id: None,
                charter: Some(charter.to_owned()),
                kick: None,
                resume_kick: None,
                interactive: Some(interactive),
                seat_state: None,
                is_git_repo: None,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
        );
    }
}

/// The testing stub's evidence check: every claim verifies, so a test that
/// is not about the gate needs no repository behind it.
pub(crate) struct AcceptingEvidence;

impl crate::env::evidence::EvidenceVerifier for AcceptingEvidence {
    fn verify(
        &self,
        _repo: &std::path::Path,
        _commit: Option<&str>,
        _path: Option<&str>,
    ) -> Result<(), String> {
        Ok(())
    }
}

impl Workspace {
    /// Install the verifier the evidence gate asks on a move to completed.
    pub fn install_evidence_verifier(
        &self,
        verifier: Arc<dyn crate::env::evidence::EvidenceVerifier>,
    ) {
        *self.evidence_verifier.write() = verifier;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_primitives::slack::SlackConfig;

    /// A `[[slack]]` fixture `from_config` refuses: the entry names a
    /// workspace but carries no token.
    fn config_with_a_tokenless_slack_entry() -> LoadedConfig {
        let mut config = LoadedConfig::empty_for_test();
        config.slack = vec![SlackConfig {
            workspace: "acme".to_owned(),
            token: String::new(),
            app_token: None,
            poll_seconds: 30,
            dm_poll_seconds: 150,
            thread_idle_days: 14,
            stale_after_hours: 24,
        }];
        config
    }

    /// A fixture `from_config` refuses must not come back as a workspace
    /// whose Slack surface is quietly empty: a test written against it
    /// would pass while exercising nothing.
    #[test]
    fn a_tokenless_slack_fixture_does_not_build_a_stub() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = Workspace::testing_stub_with_config(
            dir.path().to_path_buf(),
            config_with_a_tokenless_slack_entry(),
        )
        .err()
        .expect("a tokenless [[slack]] fixture must fail rather than yield an empty client set");
        assert!(
            error.contains("has an empty token"),
            "the error names the malformed fixture, got: {error}",
        );
    }

    /// The boot leg: a configured `[systemone]` section must reach the
    /// workspace as a client, and an absent one must leave the tools
    /// unregistered.
    #[test]
    fn a_configured_systemone_section_builds_a_client() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = LoadedConfig::empty_for_test();
        config.systemone = Some(forge_system_one::SystemOneConfig {
            base_url: "https://api.typesafe.ai".to_owned(),
            api_key: None,
            model: "jev-latest".to_owned(),
            timeout_ms: 30_000,
        });
        let (workspace, _rx) =
            Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("a valid systemone section builds");
        assert!(
            workspace.systemone.read().is_some(),
            "a configured section must reach the workspace"
        );
    }

    #[test]
    fn an_absent_systemone_section_leaves_no_client() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _rx) = Workspace::testing_stub_with_config(
            dir.path().to_path_buf(),
            LoadedConfig::empty_for_test(),
        )
        .expect("an empty config builds");
        assert!(workspace.systemone.read().is_none(), "an absent section must not build a client");
    }

    /// An unset tts or dictate models_dir on a stub config resolves under the
    /// stub's own app-support base, never the platform-cache paths
    /// `dirs::cache_dir()/forge-tts` and `dirs::cache_dir()/forge-dictate`;
    /// explicit values stay as given. The roles are enabled in both the unset
    /// and explicit cases.
    #[test]
    fn a_testing_stub_keeps_model_dirs_inside_its_app_support_base() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.dictate.enabled = true;
        let (workspace, _rx) =
            Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("a stub builds");
        let tts = workspace.config_arc().tts.models_dir();
        let dictate = workspace.dictate_models_dir();
        assert_eq!(
            tts,
            Some(dir.path().join("app-support").join("tts-models")),
            "the unset tts models dir sits under the stub's app-support base"
        );
        assert_eq!(
            dictate,
            Some(dir.path().join("app-support").join("dictate-models")),
            "the unset dictate models dir sits under the stub's app-support base"
        );

        let explicit = tempfile::tempdir().expect("tempdir");
        let mut config = LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.dictate.enabled = true;
        config.tts.models_dir = Some(explicit.path().join("tts").to_string_lossy().into_owned());
        config.dictate.models_dir =
            Some(explicit.path().join("dictate").to_string_lossy().into_owned());
        let (workspace, _rx) =
            Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("a stub builds");
        assert_eq!(
            workspace.config_arc().tts.models_dir(),
            Some(explicit.path().join("tts")),
            "an explicit tts models dir is preserved"
        );
        assert_eq!(
            workspace.dictate_models_dir(),
            Some(explicit.path().join("dictate")),
            "an explicit dictate models dir is preserved"
        );
    }
}
