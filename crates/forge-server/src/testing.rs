//! View fixtures for a sibling crate's tests.
//!
//! A `ViewSurface` only ever comes off an `Arc<Workspace>`, and the
//! constructors that build one without a real machine are behind
//! `forge-workspace`'s own test features. A crate testing a view would
//! otherwise have to name that crate in its manifest to get one; this
//! module is the way round, kept behind its own `testing` feature so a
//! production build never sees it.
//!
//! Every constructor here hands back its failure rather than panicking, so
//! a caller that wants a panic is the one that asks for it.

use std::path::Path;
use std::sync::Arc;

use forge_primitives::SessionSlot;
use forge_primitives::tasks::{Task, TaskStatus};
use forge_primitives::{CronEntry, CronId, CronKind};
use forge_workspace::{ProjectKey, Workspace};
use tokio::sync::mpsc;

use crate::SessionUpdate;
use crate::surface::{PendingKind, ViewSurface};
use crate::transport::TransportState;

/// What a fixture hands back when it cannot build what was asked for.
pub type FixtureError = Box<dyn std::error::Error + Send + Sync>;

/// The facts a session holds that no update stream carries, for a view's
/// fixture to seed. Every field is what the session reports: leaving one
/// out is a session that has not reported it.
#[derive(Default)]
pub struct ViewFacts {
    pub session_id: Option<forge_primitives::SessionId>,
    pub model: Option<forge_primitives::CurrentModel>,
    /// The effort a hook observed, which a session reports only once it
    /// has used a tool.
    pub observed_effort: Option<forge_primitives::EffortLevel>,
    /// The effort the launch stamped, which stands until a hook reports.
    pub configured_effort: Option<forge_primitives::EffortLevel>,
    pub permission_mode: Option<forge_primitives::PermissionMode>,
    pub context: Option<forge_workspace::ContextUsage>,
    pub mcp: Option<forge_workspace::McpServers>,
    pub process_snapshot: Option<forge_workspace::env::processes::ProcessSnapshot>,
    /// The CLI's background registry, as `background_tasks_changed` would
    /// have left it.
    pub background_tasks: Vec<forge_workspace::BackgroundTask>,
    /// The announced holds the registry does not name - a long foreground
    /// call the CLI is tracking - which no wire in a fixture can produce.
    pub live_tasks: Vec<forge_workspace::BackgroundTask>,
    pub monitors: Vec<forge_primitives::MonitorRecord>,
    /// The instances the session task's fold has folded. Seeded by hand
    /// because the list a record reads is the one the session task pushes,
    /// and a fixture has no task to push it.
    pub cards: Vec<forge_primitives::runtime::SubagentCard>,
}

/// A view surface over a stub workspace, plus the seeding a test needs to
/// put a roster in front of it.
pub struct Fleet {
    surface: Arc<ViewSurface>,
    workspace: Arc<Workspace>,
    /// Where the workspace's store and the CLI's transcripts live, which a
    /// transcript fixture has to write into.
    config_dir: std::path::PathBuf,
    /// Declared last, so the directory goes after the store this fixture opened
    /// under it has closed - unless a surface is cloned into something that
    /// outlives the fleet, which unlinks the file while it is still open.
    owned_dir: Option<tempfile::TempDir>,
}

/// The session id a seeded transcript belongs to. One per fleet is enough:
/// a test that needs two reads two slots against their own files.
const SEEDED_SESSION: &str = "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45";

impl Fleet {
    /// A fleet over a config directory of its own, removed with the fleet.
    pub fn new(orgs: &[(&str, &[&str])]) -> Result<Self, FixtureError> {
        let dir = tempfile::tempdir()?;
        let mut fleet = Self::in_dir(dir.path(), orgs)?;
        fleet.owned_dir = Some(dir);
        Ok(fleet)
    }

    /// A fleet whose `forge.toml` declares one project per name under each
    /// `(org, projects)` entry, in the order given. `config_dir` has to
    /// outlive the fleet - the workspace's store lives under it, and each
    /// project's path is a directory of its own under it.
    ///
    /// **The project directories are not created.** A fixture that makes one
    /// itself moves the key `project_key` answers, because that derivation
    /// canonicalises a path that now resolves - and everything the fixture
    /// registered before it appeared is registered under a key nothing looks
    /// up again. Read `project_key` before creating one.
    pub fn in_dir(config_dir: &Path, orgs: &[(&str, &[&str])]) -> Result<Self, FixtureError> {
        Self::in_dir_with_server(config_dir, orgs, "")
    }

    /// [`Self::in_dir`] with a `[server]` block of the caller's own, for a
    /// test that pins what a key DOES rather than that it parses.
    pub fn in_dir_with_server(
        config_dir: &Path,
        orgs: &[(&str, &[&str])],
        server: &str,
    ) -> Result<Self, FixtureError> {
        Self::in_dir_with_server_and_env(config_dir, orgs, server, &[])
    }

    /// [`Self::in_dir_with_server`] with each project's own
    /// `[orgs.projects.env]`, which is the identity a scan's `git` and `gh`
    /// children carry - a fixture that pins a lookup needs its own `PATH`.
    pub fn in_dir_with_server_and_env(
        config_dir: &Path,
        orgs: &[(&str, &[&str])],
        server: &str,
        env: &[(&str, &str)],
    ) -> Result<Self, FixtureError> {
        let forge = config_dir.join("forge");
        std::fs::create_dir_all(&forge)?;
        std::fs::write(forge.join("forge.toml"), config(config_dir, orgs, server, env, false))?;
        Self::open(config_dir)
    }

    /// A fleet with `[tts] enabled`, for a test that drives the voice
    /// service: the fixture's own section stays off so no other test
    /// synthesises.
    pub fn new_with_tts(orgs: &[(&str, &[&str])]) -> Result<Self, FixtureError> {
        let dir = tempfile::tempdir()?;
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge)?;
        std::fs::write(forge.join("forge.toml"), config(dir.path(), orgs, "", &[], true))?;
        let mut fleet = Self::open(dir.path())?;
        fleet.owned_dir = Some(dir);
        Ok(fleet)
    }

    fn open(config_dir: &Path) -> Result<Self, FixtureError> {
        // `new_for_test` opens the store under `config_dir`'s own
        // app-support base, so a fixture gets a durable layer without
        // opening a second handle on the same file.
        let workspace = Arc::new(Workspace::new_for_test(config_dir.to_owned())?);
        // The settings frame the socket pushes on attach carries a build;
        // the fixture names a stand-in so every connection is handed one.
        workspace.set_settings_version("test-build");
        // An empty document, so no fixture reads the machine's own
        // `$HOME/.claude.json` for a preference.
        workspace.seed_test_user_preferences(serde_json::json!({}));
        Ok(Self {
            surface: Arc::new(ViewSurface::new(Arc::clone(&workspace))),
            workspace,
            config_dir: config_dir.to_owned(),
            owned_dir: None,
        })
    }

    /// The surface, which keeps the workspace alive on its own.
    pub fn surface(&self) -> Arc<ViewSurface> {
        Arc::clone(&self.surface)
    }

    /// The workspace under the fixture, for a test that has to build
    /// something FROM it - the transport a binary builds, above all, whose
    /// browser relay has to be this workspace's own.
    pub fn workspace(&self) -> Arc<Workspace> {
        Arc::clone(&self.workspace)
    }

    /// Arm dictation for `key`: an engine over a temp models directory
    /// whose weights are absent, and the seat marked live, so a test can
    /// drive a take without hardware, a model or a CLI. The returned
    /// directory has to outlive the engine.
    pub fn arm_dictation(&self, key: &SessionSlot) -> Result<tempfile::TempDir, FixtureError> {
        let dir = tempfile::tempdir()?;
        self.workspace.install_test_dictate_engine(dir.path())?;
        self.workspace.mark_test_session_live(key);
        Ok(dir)
    }

    /// Push one update onto the core's stream, so a test can watch a view
    /// react to it without driving a whole session.
    pub fn emit(&self, update: SessionUpdate) {
        self.workspace.emit_for_test(update);
    }

    /// Give a project a task, so a fixture can read one back rather than
    /// answering with an empty list a reader cannot tell from a missing field.
    pub fn seed_task(&self, task: forge_primitives::tasks::Task) {
        self.workspace.seed_test_task(task);
    }

    /// [`Self::emit`], reporting whether a subscriber was there to take it.
    ///
    /// `false` once nothing is listening, which is how a test tells a
    /// subscription still attached from one that went with its socket.
    pub fn emit_and_report(&self, update: SessionUpdate) -> bool {
        self.workspace.emit_for_test_reported(update)
    }

    /// Park a Slack draft on `key` as a blocked Slack call would, so a
    /// transport test can answer it from the socket without a session agent
    /// driving the tool. The draft's own id is the one to answer.
    pub fn park_slack_draft(&self, key: &SessionSlot, draft: forge_primitives::slack::SlackDraft) {
        self.workspace.park_slack_draft_for_test(key, draft);
    }

    /// How many subscribers are attached right now, the transport's own fold
    /// included. A test that watches a socket's subscription arrive and leave
    /// reads this rather than asking whether an emit landed: the fold makes
    /// every emit land, whether or not a client is there.
    pub fn subscriber_count(&self) -> usize {
        self.workspace.test_subscriber_count()
    }

    /// How many subscribers could answer a prompt right now. The role decides
    /// whether a browser or terminal hand-off may raise rather than being
    /// refused, and nothing on the wire reports it - so a test that watches a
    /// client declare `answering` reads this.
    pub fn answering_count(&self) -> usize {
        self.workspace.test_answering_count()
    }

    /// Hold a claude version snapshot, so a view test renders a version
    /// line without a real `claude --version` and npm probe.
    pub fn set_cli_version(&self, installed: Option<&str>, latest: Option<&str>) {
        self.workspace.seed_test_cli_version(installed, latest);
    }

    /// Hold the core's last fatal, as the boot spawn's failure records it, so
    /// a test can read the home's encoding without a dying spawn.
    pub fn set_fatal_error(&self, error: forge_primitives::error::AppError) {
        self.workspace.seed_test_fatal_error(error);
    }

    /// Hold the CLI's per-user preferences document, so a view test reads a
    /// preference of its own rather than the machine's.
    pub fn set_user_preferences(&self, preferences: serde_json::Value) {
        self.workspace.seed_test_user_preferences(preferences);
    }

    /// Give `project` a live orchestrator session, registering the domain a spawn
    /// would.
    pub fn start(&self, org: &str, project: &str) -> Result<(), FixtureError> {
        self.workspace.register_domain_session(SessionSlot::orchestrator(org, project), None);
        Ok(())
    }

    /// Put `label` under `project` as a thread that has run before: a
    /// persisted row, so it is offered, plus a live entry, so it is not
    /// asleep.
    pub fn add_worker(&self, org: &str, project: &str, label: &str) -> Result<(), FixtureError> {
        let key = self.project_key(project)?;
        self.workspace.seed_test_thread_row(&key, label);
        self.workspace.insert_live_thread(
            &key,
            forge_workspace::ThreadEntry {
                label: label.to_owned(),
                charter: format!("charter for {label}"),
                slot: SessionSlot::thread(org, project, label),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator(org, project),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
        self.workspace.register_domain_session(SessionSlot::thread(org, project, label), None);
        Ok(())
    }

    /// A thread label with no live registry entry: the row a despawned thread
    /// leaves behind, which is drawn until the label is despawned.
    ///
    /// The project's directory has to exist for the label to be offered at
    /// all - `worker_row_can_start` asks whether the tree it would start in
    /// is there.
    pub fn add_despawned_worker(&self, project: &str, label: &str) -> Result<(), FixtureError> {
        let key = self.project_key(project)?;
        self.workspace.seed_test_thread_row(&key, label);
        Ok(())
    }

    /// [`Self::add_worker`] for a thread spawned in a git repo, whose tree
    /// is the worktree under the project rather than the project root.
    ///
    /// The two reads differ, which is the whole point: a fixture that puts
    /// every thread in the project's own tree cannot tell a per-seat read
    /// from a per-project one.
    pub fn add_git_worker(
        &self,
        org: &str,
        project: &str,
        label: &str,
    ) -> Result<(), FixtureError> {
        let key = self.project_key(project)?;
        self.workspace.seed_test_git_thread_row(&key, label);
        self.workspace.insert_live_thread(
            &key,
            forge_workspace::ThreadEntry {
                label: label.to_owned(),
                charter: format!("charter for {label}"),
                slot: SessionSlot::thread(org, project, label),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator(org, project),
                needs_tag: false,
                is_git_repo_at_spawn: true,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
        self.workspace.register_domain_session(SessionSlot::thread(org, project, label), None);
        Ok(())
    }

    /// Write a session's transcript, where the CLI would have left it, and
    /// register `slot` as the session that owns it. `rows` are the JSONL
    /// lines themselves, so a fixture writes the wire shapes it means.
    pub fn seed_transcript(
        &self,
        org: &str,
        project: &str,
        label: &str,
        rows: &[&str],
    ) -> Result<(), FixtureError> {
        let slot = self.write_transcript(org, project, label, rows)?;
        self.workspace.seed_test_running_session_id(&slot, SEEDED_SESSION);
        Ok(())
    }

    /// [`Self::seed_transcript`] for a seat nothing is running behind: the id
    /// lives in the store's own row - which is what a wake resumes, and the
    /// other place a transcript read is looked up by - and no live entry
    /// names it.
    pub fn seed_asleep_transcript(
        &self,
        org: &str,
        project: &str,
        label: &str,
        rows: &[&str],
    ) -> Result<(), FixtureError> {
        let slot = self.write_transcript(org, project, label, rows)?;
        self.workspace.seed_test_stored_session_id(&slot, SEEDED_SESSION);
        Ok(())
    }

    /// The row file at the path the CLI would have written it to, with the
    /// seat resolved; which of the two id sources names it is the caller's.
    fn write_transcript(
        &self,
        org: &str,
        project: &str,
        label: &str,
        rows: &[&str],
    ) -> Result<SessionSlot, FixtureError> {
        let slot = if label == "orchestrator" {
            SessionSlot::orchestrator(org, project)
        } else {
            SessionSlot::thread(org, project, label)
        };
        let cwd = self
            .workspace
            .cwd_for_session(&slot)
            .ok_or_else(|| format!("{project} holds no session for {label}"))?;
        let key = forge_workspace::userdata::catalog::scan::project_key_for_directory(Some(&cwd));
        let dir = self.config_dir.join("projects").join(key);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{SEEDED_SESSION}.jsonl")), rows.join("\n"))?;
        Ok(slot)
    }

    /// Hold the seat's conversation on `state`, read from the transcript a
    /// fixture just seeded.
    ///
    /// **This is the window a `Connected` carries**, put there by hand: a
    /// fixture that wants a seat to answer with a conversation the transport
    /// is HANDED holds it this way, rather than leaning on the transport's
    /// own read of the file - which is a sleeping seat's path, and firing it
    /// here would make every held-window test pass through the other source.
    /// So it reads the transcript RAW - the shape a `Connected` carries and a
    /// resume answers with - and lets the conversation convert it. Not
    /// through `ViewSurface::conversation`, which converts the task notices
    /// on the way out: a fixture built on the converted shape would exercise
    /// something production never seeds from, so a defect in the seed's own
    /// conversion could not be seen here.
    pub fn hold_conversation(
        &self,
        state: &TransportState,
        org: &str,
        project: &str,
        label: &str,
    ) -> Result<(), FixtureError> {
        let slot = if label == "orchestrator" {
            SessionSlot::orchestrator(org, project)
        } else {
            SessionSlot::thread(org, project, label)
        };
        let cwd = self
            .workspace
            .cwd_for_session(&slot)
            .ok_or_else(|| format!("{project} holds no session for {label}"))?;
        let mut read = forge_workspace::session_history(
            self.workspace.config_dir(),
            &self
                .workspace
                .running_session_id_for(&slot)
                .ok_or_else(|| format!("{project} holds no running session for {label}"))?,
            &cwd,
        );
        // The transcript read the transport seeds from carries each fired
        // prompt's block, as `ViewSurface::conversation` serves it.
        self.workspace.attach_cron_blocks(&slot, &mut read.messages);
        state.conversations.insert(
            &slot,
            crate::transport::conversation::Conversation::new(
                read.messages,
                read.compaction_count,
                0,
            ),
        );
        Ok(())
    }

    /// Give `slot` a live agent, which is what makes a view treat the seat as
    /// running rather than as one nothing is behind. A stub: nothing answers
    /// the commands it is sent, and a caller that holds the receiver it hands
    /// back reads what was asked.
    pub fn install_agent(
        &self,
        org: &str,
        project: &str,
        label: &str,
    ) -> mpsc::UnboundedReceiver<forge_primitives::AgentCommand> {
        let slot = if label == "orchestrator" {
            SessionSlot::orchestrator(org, project)
        } else {
            SessionSlot::thread(org, project, label)
        };
        self.workspace.install_testing_stub(&slot)
    }

    /// Park a terminal hand-off on `slot` as a blocked `terminal__hand_off`
    /// call would, so a socket test can type through the hand-off's door.
    pub fn park_terminal_hand_off(
        &self,
        slot: &SessionSlot,
        terminal: u16,
    ) -> Result<String, String> {
        self.workspace.park_terminal_hand_off(slot, terminal)
    }

    /// Answer that parked hand-off with Done, as the dock's button would.
    pub fn answer_terminal_hand_off(&self, id: &str, slot: &SessionSlot) {
        self.workspace.answer_terminal_hand_off(id, slot);
    }

    /// Put a prompt in a seat's queue exactly as a dispatch leaves it: the row
    /// a client attaching mid-queue reads, with no dispatch to drive.
    pub fn seed_queued_prompt(
        &self,
        slot: &SessionSlot,
        uuid: &str,
        source: forge_workspace::protocol::PromptSource,
        text: &str,
    ) {
        self.workspace.seed_queued_prompt(slot, uuid, source, text);
    }

    /// Catch every command the core is dispatched, so a test can assert
    /// what a view asked for without driving a session.
    pub fn intercept_dispatch(&self) {
        self.workspace.enable_test_dispatch_intercept();
    }

    /// The commands caught since the last call.
    pub fn dispatched(&self) -> Vec<forge_workspace::Command> {
        self.workspace.drain_test_dispatch_buffer()
    }

    /// Give `slot` the core's own record of a spawn that failed, as the
    /// connection-failure path leaves one.
    pub fn fail_spawn(&self, org: &str, project: &str, label: &str, reason: &str) {
        let slot = if label == "orchestrator" {
            SessionSlot::orchestrator(org, project)
        } else {
            SessionSlot::thread(org, project, label)
        };
        self.workspace.record_spawn_failure_for_test(&slot, reason);
    }

    /// Hold `slot` on a pending interaction, the way a session that has
    /// asked a person for something reads.
    pub fn seed_test_pending_interaction(&self, slot: &SessionSlot, kind: PendingKind) {
        self.workspace.seed_test_pending_interaction(slot, kind);
    }

    /// Let go of everything parked on `slot`, which is the half of answering
    /// that is the core's.
    pub fn clear_test_pending(&self, slot: &SessionSlot) {
        self.workspace.clear_test_pending(slot);
    }

    /// Hold `slot` waiting to be let in, the way a session that cannot
    /// authenticate reads.
    pub fn await_login(&self, slot: &SessionSlot) {
        self.workspace.seed_test_awaiting_login(slot);
    }

    /// Put `label` under `project` as a thread whose spawn has not
    /// connected yet, so its row reads as starting rather than asleep.
    pub fn add_starting_worker(
        &self,
        org: &str,
        project: &str,
        label: &str,
    ) -> Result<(), FixtureError> {
        let key = self.project_key(project)?;
        self.workspace.seed_test_thread_row(&key, label);
        self.workspace.insert_live_thread(
            &key,
            forge_workspace::ThreadEntry {
                label: label.to_owned(),
                charter: format!("charter for {label}"),
                slot: SessionSlot::thread(org, project, label),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Spawning,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator(org, project),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
        self.workspace.register_domain_session(SessionSlot::thread(org, project, label), None);
        Ok(())
    }

    /// Hold `slot` on a queue of `count` unanswered prompts, so a view
    /// test can render a depth a session holding several reads.
    pub fn seed_test_prompt_queue(&self, slot: &SessionSlot, kind: PendingKind, count: usize) {
        self.workspace.seed_test_prompt_queue(slot, kind, count);
    }

    /// Advertise `commands` and `agents` for `slot`, the way the CLI's
    /// init frame leaves them: what the composer's `/` and `&` triggers
    /// read.
    pub fn advertise(
        &self,
        slot: &SessionSlot,
        commands: Vec<forge_primitives::AvailableCommand>,
        agents: Vec<forge_primitives::AvailableAgent>,
    ) {
        self.workspace.seed_test_advertised_catalogues(slot, commands, agents);
    }

    /// Declare a task under `project`, held by the session labelled
    /// `owner`, with `artifact` as what it produced.
    pub fn add_task(
        &self,
        org: &str,
        project: &str,
        subject: &str,
        owner: &str,
        artifact: Option<&str>,
    ) -> Result<(), FixtureError> {
        self.workspace.seed_test_task(Task {
            id: subject.into(),
            project_name: project.to_owned(),
            subject: subject.to_owned(),
            active_form: None,
            detail: None,
            status: TaskStatus::InProgress,
            kind: forge_primitives::tasks::TaskKind::Finite,
            owner: Some(SessionSlot::thread(org, project, owner)),
            parent: None,
            waiting_on: None,
            request: None,
            estimate: None,
            cadence: None,
            rank: None,
            verify: None,
            attested: None,
            reserved: None,
            links: artifact
                .map(|target| forge_primitives::tasks::TaskLink {
                    kind: forge_primitives::tasks::LinkKind::for_target(target),
                    label: None,
                    target: target.to_owned(),
                    state: None,
                    last_check: None,
                    added_at: std::time::SystemTime::UNIX_EPOCH,
                })
                .into_iter()
                .collect(),
            evidence: None,
            version: 0,
            archived_at: None,
            // A seeded row is a row someone just wrote: stamped now, so the
            // board's no-movement mark reads it as in play rather than as a
            // row nobody has touched since the epoch.
            created_at: std::time::SystemTime::now(),
            updated_at: std::time::SystemTime::now(),
        });
        Ok(())
    }

    /// Declare a durable cron under `project`, firing a day out so a view
    /// renders it as a schedule rather than as an overdue one.
    pub fn add_cron(&self, project: &str, prompt: &str) -> Result<(), FixtureError> {
        self.workspace.seed_test_cron(CronEntry {
            id: CronId::from(prompt),
            project_name: project.to_owned(),
            kind: CronKind::Recurring("0 9 * * *".to_owned()),
            prompt: prompt.to_owned(),
            description: None,
            created_at: std::time::SystemTime::UNIX_EPOCH,
            last_fire: None,
            next_fire: std::time::SystemTime::now() + std::time::Duration::from_secs(86_400),
            team_role: None,
            wake: true,
        });
        Ok(())
    }

    /// Record a transcript row for `project`, as a session that ran and
    /// ended would leave behind: a project whose session is gone but whose
    /// history is not.
    pub fn record_session(&self, project: &str, session_id: &str) -> Result<(), FixtureError> {
        let path = self.project_view(project)?.path.to_string_lossy().into_owned();
        self.workspace.record_connected_session(&path, session_id, None);
        Ok(())
    }

    /// Hold `facts` on `slot`'s session, as the events that carry them
    /// would: the header's four, the MCP snapshot, the process walk, the
    /// monitor set and the sub-agent attribution.
    ///
    /// A field left out is a fact the session has not reported, which is
    /// its own state rather than an empty one.
    pub fn seed_view_facts(&self, slot: &SessionSlot, facts: ViewFacts) {
        let domain = self
            .workspace
            .domain_session_for(slot)
            .unwrap_or_else(|| self.workspace.register_domain_session(slot.clone(), None));
        let mut held = domain.lock();
        held.session_id = facts.session_id;
        held.current_model = facts.model;
        held.observed_effort = facts.observed_effort;
        if let Some(effort) = facts.configured_effort {
            held.configured_effort = effort;
        }
        held.observed_permission_mode = facts.permission_mode;
        held.context_usage = facts.context;
        held.mcp_servers = facts.mcp;
        held.process_snapshot = facts.process_snapshot;
        held.background_tasks = facts.background_tasks;
        held.seed_live_tasks(facts.live_tasks);
        held.monitors = facts.monitors;
        held.cards_snapshot = facts.cards;
    }

    fn project_view(&self, project: &str) -> Result<forge_workspace::ProjectView, FixtureError> {
        self.workspace
            .list_projects()
            .into_iter()
            .find(|view| view.name == project)
            .ok_or_else(|| format!("{project} is not a project this fleet declared").into())
    }

    /// The registry key for `project`.
    ///
    /// **The key is derived from the project's PATH, and the derivation
    /// canonicalises it**, so the same project answers a different key before
    /// and after its directory exists. `in_dir` writes the config without
    /// creating the project directories, so a fixture that creates one itself
    /// gets a key that moves under it: anything registered before it appeared
    /// is registered under a key nothing looks up again, and the failure is
    /// silent - an empty thread list rather than an error.
    fn project_key(&self, project: &str) -> Result<ProjectKey, FixtureError> {
        self.project_view(project).map(|view| view.key)
    }
}

/// The `forge.toml` a fleet is built from: one `[[orgs]]` per entry, each
/// project under its own directory so two projects never share a path.
fn config(
    config_dir: &Path,
    orgs: &[(&str, &[&str])],
    server: &str,
    env: &[(&str, &str)],
    tts_enabled: bool,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    if !server.is_empty() {
        sections.push(server.to_owned());
    }
    for (org, projects) in orgs {
        sections.push(format!("[[orgs]]\nname = \"{org}\"\naccounts = [\"Acct\"]\n\n"));
        for project in *projects {
            let path = config_dir.join(project);
            sections.push(format!(
                "[[orgs.projects]]\nname = \"{project}\"\npath = \"{}\"\n",
                path.display()
            ));
            if !env.is_empty() {
                sections.push("[orgs.projects.env]\n".to_owned());
                for (key, value) in env {
                    sections.push(format!("{key} = {value:?}\n"));
                }
            }
            sections.push('\n'.to_string());
        }
    }
    sections.push(
        "[[accounts]]\ndisplay_name = \"Acct\"\ntoken = \"t\"\nmodels = [\"claude-sonnet-5\"]\nprovider = \"anthropic\"\n"
            .to_owned(),
    );
    // Dictation on, so the composer draws the control that starts a take:
    // an install with it off has no way in at all. The styling is NOT the
    // crate's default, so a greeting that carried the default instead of the
    // config's value fails the test that reads it back.
    sections.push(format!(
        "[dictate]\nenabled = true\nmodels_dir = \"{}\"\nstyling = \"formal\"\n",
        config_dir.join("models").display()
    ));
    // The speaking role's own directory, so a fixture pins a path under the
    // fixture rather than this machine's cache dir. The section stays off
    // unless a test asks for it: nothing else in a fleet test synthesises.
    sections.push(format!(
        "[tts]\nenabled = {tts_enabled}\nmodels_dir = \"{}\"\n",
        config_dir.join("models").display()
    ));
    sections.concat()
}

#[cfg(test)]
mod tests {
    use super::Fleet;

    /// A fixture's directory goes with the fixture.
    ///
    /// Asserted across three, because one that abandons only its first
    /// directory would pass with one.
    #[test]
    fn a_fixtures_directory_is_removed_with_the_fixture() {
        let paths: Vec<std::path::PathBuf> = (0..3)
            .map(|_| {
                let fleet = Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
                let path = fleet.config_dir.clone();
                assert!(
                    path.exists(),
                    "the directory is there while the fixture is: {}",
                    path.display(),
                );
                path
            })
            .collect();

        for path in paths {
            assert!(
                !path.exists(),
                "and is removed with it, not abandoned under the temp dir: {}",
                path.display(),
            );
        }
    }
}
