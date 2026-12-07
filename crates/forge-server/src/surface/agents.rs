//! `agents()`: every project's orchestrator and threads as one row type.

use std::collections::HashMap;
use std::ops::Range;
use std::time::SystemTime;

use forge_primitives::{SessionLifecycleState, SessionSlot, ThreadLiveness};
use forge_workspace::{ProjectKey, Workspace};

use crate::surface::ViewSurface;

/// One agent as a view reads it. An orchestrator and a thread are the same row:
/// which project spawned it, and what nests under what, are the view's
/// business rather than the row's.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct AgentRow {
    pub slot: SessionSlot,
    /// The thread's own label, or `"orchestrator"` for a project's own agent.
    pub label: String,
    pub lifecycle: SessionLifecycleState,
    /// Which heal attempt is next while the seat is `Restarting`; `None`
    /// for every other lifecycle.
    pub heal_attempt: Option<u32>,
    /// How many restarts a heal may make, so the row can say "1 of 3"
    /// without the client holding a policy of its own.
    pub heal_attempts: Option<u32>,
    pub has_background_work: bool,
    pub pending: Option<PendingKind>,
    /// How many prompts the session is holding. Zero when it holds none,
    /// and more than one when a prompt waits behind another.
    pub pending_depth: usize,
    /// How many asks have ever arrived for the seat. **The ask's identity**:
    /// a client announces a new one by its number, so an ask replacing
    /// another at the same depth is news and an answer that shrinks the
    /// batch is not.
    pub pending_seq: u64,
    pub last_activity: Option<SystemTime>,
    /// Why this session failed, from the core's own record: a thread's
    /// spawn diagnostic, or the failure the slot's last connection left
    /// behind. `None` for a session that has not failed.
    pub reason: Option<String>,
    /// When this session's newest turn ended in failure, which the rail
    /// marks until the reader opens the seat. `None` when nothing failed,
    /// when the reader cancelled that turn, or when a newer turn has since
    /// been committed.
    pub failed_turn: Option<SystemTime>,
    /// Whether a session on this seat ended and no reader has been shown it
    /// since. The row's failure is the durable trace of a crash nobody
    /// watched, and this is what tells a seat that never came up (which
    /// stays parked with its reason) from one that should be started again.
    pub died: bool,
    /// The seat's own tree, home-shortened, when the thread runs somewhere
    /// other than its project's directory. `None` for an orchestrator, for a thread
    /// in its project's tree, and for one this cannot place - so a row
    /// drawn with one can name the tree beside its project's siblings.
    pub tree: Option<String>,
    /// The non-default engine the seat's last launch resolved, from the same
    /// record the session header states it from: `cli`, and `None` for the
    /// built-in `forge` engine or while the seat holds no launch record.
    /// **Never the project's configured engine** - the rail draws its chip
    /// from this value alone, so a seat nothing has started cannot read as
    /// running one.
    pub engine: Option<forge_workspace::Engine>,
}

/// `path` with the home directory written as `~`, the way a project's
/// `display_path` is authored: the seat's tree should read as the same
/// kind of name its project's rows do, not as a machine path.
fn short_path(path: &std::path::Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.to_string_lossy());
    }
    path.to_string_lossy().into_owned()
}

/// What a session is waiting on a person for. The core's own kind rather
/// than a second enum of the same two arms, so the row and the read cannot
/// drift apart.
pub use forge_workspace::PendingInteractionKind as PendingKind;

/// Every project's agents, in the order `list_projects` returned the
/// projects.
pub struct Agents {
    rows: Vec<AgentRow>,
    /// Where each project's rows sit in `rows`, so `for_project` answers
    /// with a slice rather than a walk of the fleet.
    spans: HashMap<ProjectKey, Range<usize>>,
}

impl Agents {
    pub(super) fn collect(workspace: &Workspace) -> Self {
        let labels = workspace.thread_labels_by_project();
        let live = workspace.live_thread_states_by_project();
        let mut rows = Vec::new();
        let mut spans = HashMap::new();

        for project in workspace.list_projects() {
            let orchestrator = SessionSlot::orchestrator(&project.org, &project.name);
            // A project with no session behind it is the home's Start row
            // rather than an agent, so it contributes no rows at all - but a
            // row is still owed while a failure stands, and while a death no
            // reader has been shown stands. **The death is its own gate**:
            // the recovering connect clears the failure by design, so a seat
            // revived under a standing death would otherwise lose its row
            // between the revival and the next show, and the show after that
            // would draw the old death on a session that never died.
            if workspace.domain_session_for(&orchestrator).is_none()
                && workspace.spawn_failure(&orchestrator).is_none()
                && !workspace.death_stands(&orchestrator)
            {
                continue;
            }
            let start = rows.len();
            rows.push(row_for(workspace, orchestrator, "orchestrator".to_owned(), None, None));
            for label in labels.get(&project.key).into_iter().flatten() {
                let slot = SessionSlot::thread(&project.org, &project.name, label);
                let state = live
                    .get(&project.key)
                    .and_then(|states| states.iter().find(|s| &s.label == label));
                rows.push(row_for(
                    workspace,
                    slot,
                    label.clone(),
                    state.map(|state| state.status),
                    state.and_then(|state| state.diagnostic.clone()),
                ));
            }
            spans.insert(project.key.clone(), start..rows.len());
        }

        Self { rows, spans }
    }

    /// The rows for `key`, orchestrator first, empty for a project that
    /// contributed none.
    pub fn for_project(&self, key: &ProjectKey) -> &[AgentRow] {
        // `rows` is contiguous per project because `collect` builds it one
        // project at a time, so the span is the whole answer.
        self.spans.get(key).map_or(&[], |span| &self.rows[span.clone()])
    }

    /// Every row, across every project.
    pub fn all(&self) -> &[AgentRow] {
        &self.rows
    }
}

/// One row, with the two liveness states the slot derivation cannot see:
/// a thread that has not connected yet, and one whose spawn failed.
fn row_for(
    workspace: &Workspace,
    slot: SessionSlot,
    label: String,
    status: Option<ThreadLiveness>,
    reason: Option<String>,
) -> AgentRow {
    let lifecycle = match status {
        Some(ThreadLiveness::Spawning) => SessionLifecycleState::Spawning,
        Some(ThreadLiveness::Failed) => SessionLifecycleState::Failed,
        Some(ThreadLiveness::Restarting) => SessionLifecycleState::Restarting,
        Some(ThreadLiveness::Running) | None => workspace.session_activity(&slot),
    };
    let heal = workspace.heal_progress(&slot);
    // One ledger walk for the row's two needs-you facts.
    let (pending, pending_depth) = workspace.pending_interaction_summary(&slot);
    AgentRow {
        heal_attempt: heal.map(|progress| progress.attempt),
        heal_attempts: heal.and_then(|_| workspace.heal_attempts()),
        has_background_work: workspace.has_background_work(&slot),
        last_activity: workspace.session_last_activity(&slot),
        failed_turn: workspace.session_failed_turn(&slot),
        died: workspace.death_stands(&slot),
        pending,
        pending_depth,
        pending_seq: workspace.pending_request_seq(&slot),
        // A thread's own spawn diagnostic is the more specific record, so
        // it wins; an orchestrator has only the slot's, which is why the fallback
        // is here rather than at the call sites. **A standing death is the
        // last of the three**: the recovering connect clears the failure
        // (the lifecycle has to tell the truth about now), and the reason
        // the seat died still has to reach the row that carries `died`.
        reason: reason
            .or_else(|| workspace.spawn_failure(&slot))
            .or_else(|| workspace.death_reason(&slot)),
        tree: workspace.thread_tree_for_session(&slot).map(|root| short_path(&root)),
        engine: workspace.configured_engine(&slot),
        lifecycle,
        label,
        slot,
    }
}

impl ViewSurface {
    /// Every project's agents: its orchestrator, then its threads.
    pub fn agents(&self) -> Agents {
        Agents::collect(&self.workspace)
    }

    /// When `slot`'s newest turn ended in failure, or `None` when nothing
    /// failed or a newer turn has since been committed.
    ///
    /// The same fact a row carries, read for one seat: showing the seat
    /// spends that mark, and whether there was one to spend decides whether
    /// the home needs re-encoding for the connection that attached.
    pub fn failed_turn(&self, slot: &SessionSlot) -> Option<SystemTime> {
        self.workspace.session_failed_turn(slot)
    }

    /// A client has `slot` on screen, which is this view saying the seat was
    /// shown: a death the reader had not been shown is spent with it - the
    /// mark and its reason leave the row - so a crash nobody watched is the
    /// durable trace until someone looks. Answers whether anything was
    /// spent, which is the connection's cue to re-encode the home it holds.
    ///
    /// **Called when the connection's showing and its subscription meet**,
    /// from whichever half lands second. Both clients subscribe first on a
    /// resume, but the route effect that sends `Showing` races the page's
    /// mount, so a showing alone is remembered rather than spent until the
    /// seat is actually watched.
    ///
    /// Called after the seat's own snapshot was encoded, deliberately: the
    /// read that spends the mark is the read that shows it.
    pub fn seat_shown(&self, slot: &SessionSlot) -> bool {
        self.workspace.spend_death(slot)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::SystemTime;

    use forge_primitives::{SessionLifecycleState, SessionSlot, ThreadLiveness};

    use crate::surface::ViewSurface;
    use crate::surface::agents::{PendingKind, short_path};

    /// **Every kind's wire spelling is pinned.** A typo in a serde rename
    /// compiles and ships a value no client narrows: the page falls back to
    /// `permission` words and the shell drops that seat's row, so the roster
    /// row's `pending` is drawn wrongly or not at all.
    #[test]
    fn every_pending_kind_serializes_to_its_wire_spelling() {
        for (kind, spelling) in [
            (PendingKind::Question, "question"),
            (PendingKind::Permission, "permission"),
            (PendingKind::SlackDraft, "slack_draft"),
            (PendingKind::BrowserHandOff, "browser_hand_off"),
            (PendingKind::TerminalHandOff, "terminal_hand_off"),
            (PendingKind::DocumentHandOff, "document_hand_off"),
            (PendingKind::SettingsWrite, "settings_write"),
            (PendingKind::Vault, "vault"),
        ] {
            assert_eq!(
                serde_json::to_value(kind).expect("a kind serializes"),
                serde_json::Value::String(spelling.to_owned()),
                "{kind:?}",
            );
        }
    }

    /// The row set the home draws: a project's orchestrator first, then its
    /// threads in the persisted-label order. Catches a collect that heads
    /// the list with the threads, that reads labels from the live registry
    /// rather than the persisted rows, or that drops the orchestrator row because
    /// no `ThreadEntry` describes it.
    #[test]
    fn agents_rows_a_projects_orchestrator_first_then_its_threads() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();

        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.register_domain_session(orchestrator.clone(), None);
        workspace.seed_test_thread_row(&project, "probe-a");
        workspace.register_domain_session(SessionSlot::thread("TestOrg", "forge", "probe-a"), None);

        let agents = surface.agents();
        let rows = agents.for_project(&project);

        assert_eq!(rows.len(), 2, "the orchestrator and the one thread label the registry holds");
        assert_eq!(rows[0].slot, orchestrator, "the orchestrator's row comes first");
        assert_eq!(
            rows[0].label, "orchestrator",
            "the orchestrator's row is labelled for what it is"
        );
        assert_eq!(rows[1].label, "probe-a", "then each thread under its own label");
        assert_eq!(rows[1].slot, SessionSlot::thread("TestOrg", "forge", "probe-a"));
        assert_eq!(agents.all().len(), 2, "all() carries every row for_project answers");
    }

    /// **The row carries the non-default engine its own launch resolved**,
    /// the same value the session header states - and never the project's
    /// configured engine. The built-in `forge` engine is not carried, so a
    /// seat on it names none exactly as a seat nothing has launched on
    /// does; the rail draws no chip for either.
    #[test]
    fn a_seat_row_carries_the_engine_its_own_launch_resolved() {
        use forge_workspace::Engine;

        let (workspace, dir) = crate::surface::testing::workspace();
        let root = dir.path().join("engine-proj");
        std::fs::create_dir_all(&root).expect("the project's tree");
        workspace.seed_test_project_with_engine(
            "engine-proj",
            &root.to_string_lossy(),
            Engine::Cli,
        );
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("engine-proj").expect("seeded project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "engine-proj");
        let cli = SessionSlot::thread("TestOrg", "engine-proj", "cli-hand");
        let unlaunched = SessionSlot::thread("TestOrg", "engine-proj", "never-ran");

        workspace.register_domain_session(orchestrator.clone(), None).lock().configured_engine =
            None;
        workspace.seed_test_thread_row(&project, "cli-hand");
        workspace.register_domain_session(cli.clone(), None).lock().configured_engine =
            Some(Engine::Cli);
        workspace.seed_test_thread_row(&project, "never-ran");

        let agents = surface.agents();
        let rows = agents.for_project(&project);
        let engine_of = |slot: &SessionSlot| {
            rows.iter()
                .find(|row| &row.slot == slot)
                .unwrap_or_else(|| panic!("no row for {}", slot.display()))
                .engine
        };

        assert_eq!(
            engine_of(&orchestrator),
            None,
            "the orchestrator runs the built-in port it launched on, which the row does not carry",
        );
        assert_eq!(
            engine_of(&cli),
            Some(Engine::Cli),
            "a row states its own launch's engine, not its project's",
        );
        assert_eq!(
            engine_of(&unlaunched),
            None,
            "a seat nothing has launched on names no engine, though its project configures the CLI",
        );
    }

    /// A project nobody has started is drawn by the home as a dormant row
    /// with a Start rather than as an agent, so it contributes no rows
    /// here. Catches a collect that emits an orchestrator row for a slot with no
    /// session behind it.
    #[test]
    fn a_project_with_no_live_session_contributes_no_rows() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();

        workspace.seed_test_thread_row(&project, "probe-a");

        let agents = surface.agents();

        assert!(
            agents.for_project(&project).is_empty(),
            "a dormant project is the home's Start row, not an agent row",
        );
        assert!(agents.all().is_empty(), "and it contributes nothing to the fleet count");
    }

    /// A thread row carries the thread's own live state rather than the
    /// slot derivation's: a spawn that has not connected reads `Spawning`
    /// and a dead one reads `Failed`, where `session_activity` alone would
    /// call both `Idle` or `Sleeping` and hide them behind a calm mark.
    #[test]
    fn a_thread_row_carries_its_liveness_over_the_slot_derivation() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);

        let spawning = SessionSlot::thread("TestOrg", "forge", "probe-spawn");
        let failed = SessionSlot::thread("TestOrg", "forge", "probe-failed");
        workspace.seed_test_thread_row(&project, "probe-spawn");
        workspace.seed_test_thread_row(&project, "probe-failed");
        workspace.insert_live_thread(&project, thread_row("probe-spawn", ThreadLiveness::Spawning));
        workspace.insert_live_thread(&project, thread_row("probe-failed", ThreadLiveness::Failed));

        let agents = surface.agents();
        let rows = agents.for_project(&project);
        let lifecycle_of = |slot: &SessionSlot| {
            rows.iter()
                .find(|row| &row.slot == slot)
                .map(|row| row.lifecycle)
                .expect("the thread has a row")
        };

        assert_eq!(
            lifecycle_of(&spawning),
            SessionLifecycleState::Spawning,
            "a thread that has not connected is starting, not idle",
        );
        assert_eq!(
            lifecycle_of(&failed),
            SessionLifecycleState::Failed,
            "a dead spawn is failed, and is kept only so the reason can be read",
        );
    }

    /// A seat between heal attempts draws `Restarting` with its attempt and
    /// cap, and an orchestrator's row - which has no thread entry - carries the same
    /// state from the workspace. Catches a row builder that maps the liveness
    /// but drops the fields, and an orchestrator path that reads the slot derivation
    /// without the heal state.
    #[test]
    fn a_restarting_row_carries_its_attempt() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.register_domain_session(orchestrator.clone(), None);
        let thread = SessionSlot::thread("TestOrg", "forge", "probe-heal");
        workspace.seed_test_thread_row(&project, "probe-heal");
        workspace
            .insert_live_thread(&project, thread_row("probe-heal", ThreadLiveness::Restarting));
        let next_at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_790_000_000);
        workspace.set_heal_progress(&thread, 1, next_at);
        workspace.set_heal_progress(&orchestrator, 2, next_at);

        let agents = surface.agents();
        let rows = agents.for_project(&project);
        let thread_row = rows.iter().find(|row| row.slot == thread).expect("the thread's row");
        assert_eq!(
            thread_row.lifecycle,
            SessionLifecycleState::Restarting,
            "a seat between attempts is restarting, not failed or asleep",
        );
        assert_eq!(thread_row.heal_attempt, Some(1), "the attempt the row names");

        let orchestrator_row =
            rows.iter().find(|row| row.slot == orchestrator).expect("the orchestrator's row");
        assert_eq!(
            orchestrator_row.lifecycle,
            SessionLifecycleState::Restarting,
            "an orchestrator has no thread entry, so its row reads the heal state from the workspace",
        );
        assert_eq!(orchestrator_row.heal_attempt, Some(2));
    }

    /// A thread label with no live registry entry still gets a row, and
    /// the row reads asleep: the despawned thread's row is shown until it
    /// is despawned, so it must not be silently absent.
    #[test]
    fn a_persisted_thread_label_with_no_live_entry_reads_asleep() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);
        workspace.seed_test_thread_row(&project, "probe-gone");

        let agents = surface.agents();
        let rows = agents.for_project(&project);

        let row = rows
            .iter()
            .find(|row| row.label == "probe-gone")
            .expect("the persisted label still has a row");
        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Sleeping,
            "no session behind it is asleep, whichever liveness the registry last held",
        );
    }

    /// The ask reaches the row, which is what lets a needs-you row name
    /// what it is waiting on instead of only marking it. Catches a row
    /// wired to `None`, and one answering another session's pending set.
    #[test]
    fn a_row_carries_what_its_session_is_waiting_on() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);

        let asked = SessionSlot::thread("TestOrg", "forge", "probe-asked");
        let quiet = SessionSlot::thread("TestOrg", "forge", "probe-quiet");
        workspace.seed_test_thread_row(&project, "probe-asked");
        workspace.seed_test_thread_row(&project, "probe-quiet");
        workspace.seed_test_pending_interaction(&asked, PendingKind::Question);

        let agents = surface.agents();
        let rows = agents.for_project(&project);
        let row_of = |slot: &SessionSlot| {
            rows.iter().find(|row| &row.slot == slot).expect("the session has a row")
        };

        assert_eq!(
            row_of(&asked).pending,
            Some(PendingKind::Question),
            "the row names the question its session is held on",
        );
        assert_eq!(
            row_of(&asked).pending_depth,
            1,
            "and counts what the session is held on, not only names it",
        );
        assert_eq!(
            row_of(&quiet).pending,
            None,
            "a session holding nothing says so rather than borrowing its neighbour's ask",
        );
        assert_eq!(
            row_of(&quiet).pending_depth,
            0,
            "and a quiet session's depth is zero rather than another session's count",
        );
    }

    /// A failed row says why. The reason is the core's own record of the
    /// failure, carried through the projection a render path reads rather
    /// than re-fetched by the view. Catches a row that drops it, and one
    /// that answers a live thread with another session's reason.
    #[test]
    fn a_row_carries_the_reason_the_core_recorded() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);
        workspace.seed_test_thread_row(&project, "probe-dead");
        workspace.seed_test_thread_row(&project, "probe-live");

        let mut dead = thread_row("probe-dead", ThreadLiveness::Failed);
        dead.diagnostic = Some("OAuth token expired; run /login to retry".to_owned());
        workspace.insert_live_thread(&project, dead);
        workspace.insert_live_thread(&project, thread_row("probe-live", ThreadLiveness::Running));

        let agents = surface.agents();
        let rows = agents.for_project(&project);
        let reason_of = |label: &str| {
            rows.iter().find(|row| row.label == label).expect("the row exists").reason.clone()
        };

        assert_eq!(
            reason_of("probe-dead").as_deref(),
            Some("OAuth token expired; run /login to retry"),
            "a failed row carries the reason the core recorded",
        );
        assert_eq!(reason_of("probe-live"), None, "a live thread has no failure to explain");
        assert_eq!(
            reason_of("orchestrator"),
            None,
            "an orchestrator that has not failed carries none, the same as a live thread",
        );
    }

    /// The failed-turn fact reaches the row, which is what the rail's
    /// failure mark draws from. Catches a row that drops it, and one that
    /// stamps a seat whose newest turn never failed.
    #[test]
    fn a_row_carries_the_failed_turn_the_core_recorded() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);

        let failed = SessionSlot::thread("TestOrg", "forge", "probe-failed-turn");
        let quiet = SessionSlot::thread("TestOrg", "forge", "probe-quiet-turn");
        workspace.seed_test_thread_row(&project, "probe-failed-turn");
        workspace.seed_test_thread_row(&project, "probe-quiet-turn");
        workspace.register_domain_session(failed.clone(), None);
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        workspace.record_failed_turn_for_test(&failed, at);

        let agents = surface.agents();
        let rows = agents.for_project(&project);
        let failed_of = |slot: &SessionSlot| {
            rows.iter().find(|row| &row.slot == slot).expect("the row exists").failed_turn
        };

        assert_eq!(failed_of(&failed), Some(at), "the row carries the failed turn's instant");
        assert_eq!(failed_of(&quiet), None, "a seat that never failed carries none");
    }

    /// The row names the tree a thread runs in when an orchestrator pointed it at
    /// one of its own, and names nothing for a thread in its project's own
    /// directory - where the project's name already says it.
    #[test]
    fn a_row_names_the_tree_a_thread_was_pointed_at() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        // A project with no session behind it contributes no rows at all,
        // so the orchestrator has to be up for the threads' rows to be drawn.
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);
        // The thread's own tree, with the worktree a spawn would have
        // forked there - the row's `where` names the tree, and the row is
        // only offered when that tree's worktree is there.
        let tree = tempfile::tempdir().expect("thread tree");
        let root = std::fs::canonicalize(tree.path()).expect("canonical tree");
        std::fs::create_dir_all(root.join(".claude").join("worktrees").join("probe-moved"))
            .expect("thread worktree");
        let entry = |label: &str, slot: &SessionSlot, cwd: Option<std::path::PathBuf>| {
            forge_workspace::ThreadEntry {
                label: label.to_owned(),
                charter: "c".to_owned(),
                slot: slot.clone(),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
                needs_tag: false,
                is_git_repo_at_spawn: true,
                cwd,
                diagnostic: None,
                kick: None,
            }
        };
        let moved = SessionSlot::thread("TestOrg", "forge", "probe-moved");
        workspace.insert_live_thread(&project, entry("probe-moved", &moved, Some(root.clone())));
        workspace.seed_test_thread_row_at(&project, "probe-moved", &root.to_string_lossy(), true);
        let at_home = SessionSlot::thread("TestOrg", "forge", "probe-at-home");
        workspace.insert_live_thread(&project, entry("probe-at-home", &at_home, None));
        workspace.seed_test_thread_row(&project, "probe-at-home");

        let agents = surface.agents();
        let tree_of = |slot: &SessionSlot| {
            agents
                .for_project(&project)
                .iter()
                .find(|row| &row.slot == slot)
                .expect("the row exists")
                .tree
                .clone()
        };

        assert_eq!(
            tree_of(&moved).as_deref(),
            Some(root.to_string_lossy().as_ref()),
            "the thread's own tree is named",
        );
        assert_eq!(
            tree_of(&at_home),
            None,
            "a thread in its project's own directory names no tree of its own",
        );
    }

    /// The home directory is written as `~` the way a project's
    /// `display_path` is authored, and a path that does not start under it
    /// is left alone.
    #[test]
    fn a_named_tree_is_shortened_at_the_home() {
        let home = dirs::home_dir().expect("home dir");
        assert_eq!(short_path(&home.join("Projects").join("nazar")), "~/Projects/nazar");
        assert_eq!(short_path(std::path::Path::new("/opt/trees/nazar")), "/opt/trees/nazar");
    }

    /// A session whose subprocess died keeps its row after the failure
    /// released the session: this is what the fleet's left panel draws the
    /// failed mark from when an agent dies. Catches a collect that drops the
    /// row because no domain session is left behind - the shape the fleet
    /// showed nothing for.
    #[test]
    fn an_orchestrator_whose_session_died_keeps_a_failed_row() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.record_spawn_failure_for_test(
            &orchestrator,
            "the claude subprocess closed its output stream",
        );

        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .first()
            .expect("a crashed seat still has a row, with no domain session behind it");

        assert_eq!(row.slot, orchestrator, "the row is the seat that died");
        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Failed,
            "a dead session reads failed rather than absent",
        );
        assert_eq!(
            row.reason.as_deref(),
            Some("the claude subprocess closed its output stream"),
            "and the row carries why",
        );
    }

    /// **A recovered seat reads the truth about now, with the death riding
    /// as its own trace.** The recovering connect clears the failure - the
    /// lifecycle is about the seat as it stands, and a live, working
    /// project drawn failed is the same lie the issue was filed against,
    /// mirrored - so what carries the death until a reader is shown the
    /// seat is `died` plus the reason it left. Showing the seat takes both.
    #[test]
    fn a_recovered_seat_reads_live_and_still_carries_its_death() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.register_domain_session(orchestrator.clone(), None);
        workspace.record_death_for_test(
            &orchestrator,
            "dead-occupant",
            "the claude subprocess closed its output stream",
        );

        let agents = surface.agents();
        let row = agents.for_project(&project).first().expect("the recovered seat has its row");

        assert_ne!(
            row.lifecycle,
            SessionLifecycleState::Failed,
            "a recovered seat reading Failed is the lie, mirrored",
        );
        assert!(row.died, "and the death nobody was shown still rides");
        assert_eq!(
            row.reason.as_deref(),
            Some("the claude subprocess closed its output stream"),
            "with the reason it left, which the cleared failure no longer carries",
        );

        // Shown: the trace goes, the row stays.
        assert!(surface.seat_shown(&orchestrator), "the show takes the trace");
        let agents = surface.agents();
        let row = agents.for_project(&project).first().expect("the row is still there");
        assert!(!row.died, "the spent death is off the row");
        assert_eq!(row.reason, None, "and its reason with it");
    }

    /// And a seat that crashed and is still DOWN reads Failed with its
    /// reason: that is the truth about a seat nothing brought back. Catches
    /// a row that reports a live state for a seat no session is behind.
    #[test]
    fn a_seat_that_crashed_and_is_still_down_reads_failed() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.record_spawn_failure_for_test(
            &orchestrator,
            "the claude subprocess closed its output stream",
        );
        workspace.record_death_for_test(
            &orchestrator,
            "dead-occupant",
            "the claude subprocess closed its output stream",
        );

        let agents = surface.agents();
        let row = agents.for_project(&project).first().expect("the crashed seat has its row");

        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Failed,
            "a seat nothing brought back reads failed",
        );
        assert!(row.died, "and the death it has not been shown rides");
        assert_eq!(
            row.reason.as_deref(),
            Some("the claude subprocess closed its output stream"),
            "with the reason it died with",
        );
    }

    /// **A death keeps the row on its own.** With no session behind it and
    /// no failure standing - the recovering connect clears the failure by
    /// design, and a release takes the domain - the row is owed for the
    /// death itself; skipped, the mark would vanish between the revival and
    /// the next show and come back stale on a session that never died.
    #[test]
    fn a_seat_with_no_session_and_a_standing_death_keeps_its_row() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        // No domain session (the release took it) and no failure (the
        // recovering connect cleared it): the death alone.
        workspace.record_death_for_test(
            &orchestrator,
            "dead-occupant",
            "the claude subprocess closed its output stream",
        );

        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .first()
            .expect("a standing death keeps the row with nothing else behind it");

        assert!(row.died, "the death is on the row");
        assert_eq!(
            row.reason.as_deref(),
            Some("the claude subprocess closed its output stream"),
            "with the reason it left",
        );
        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Sleeping,
            "and the lifecycle reads the seat that is not there",
        );
    }

    /// An orchestrator's failed spawn reaches its row, which is what the slot's own
    /// failure record is for: the failure releases the session, so a row
    /// reading only the lifecycle would call the slot dormant.
    #[test]
    fn an_orchestrator_carries_the_reason_its_spawn_failed() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.register_domain_session(orchestrator.clone(), None);
        workspace.record_spawn_failure_for_test(&orchestrator, "the subprocess exited");

        let agents = surface.agents();
        let row = agents.for_project(&project).first().expect("the orchestrator's row");

        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Failed,
            "a spawn that failed is failed rather than idle",
        );
        assert_eq!(row.reason.as_deref(), Some("the subprocess exited"), "and the row carries why");
    }

    /// **Closing a failed seat dismisses its failure.** The failure record is
    /// what parks the row in the needs-you group, and the close is the reader
    /// saying they have seen it: the trace goes with the close so the seat
    /// starts clean next time. Catches a close that releases the session and
    /// leaves the failure holding the row red.
    #[test]
    fn closing_a_failed_orchestrator_dismisses_its_spawn_failure() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.record_spawn_failure_for_test(&orchestrator, "the account was rate limited");

        let agents = surface.agents();
        assert_eq!(
            agents.for_project(&project).first().map(|row| row.lifecycle),
            Some(SessionLifecycleState::Failed),
            "the failed spawn is the row the close has to dismiss",
        );

        workspace
            .dispatch(forge_workspace::Command::CloseSession { session_key: orchestrator.clone() })
            .expect("a close on a failed orchestrator is dispatched");

        assert_eq!(
            workspace.session_activity(&orchestrator),
            SessionLifecycleState::Sleeping,
            "the dismissed seat reads asleep rather than failed",
        );
        let agents = surface.agents();
        assert!(
            agents.for_project(&project).is_empty(),
            "and it contributes no row: no session, no failure, no death",
        );
    }

    /// A thread whose spawn failed before an entry outlived it is still on the
    /// roster through its persisted row, and the close has only a failure
    /// trace to dismiss. The row stays - it is what lets the label start
    /// again - and reads asleep rather than failed.
    #[test]
    fn closing_a_stranded_failed_thread_dismisses_its_failure_and_keeps_its_row() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let slot = SessionSlot::thread("TestOrg", "forge", "reviewer");
        // A project with no orchestrator behind it contributes no rows at all, so the
        // project keeps an orchestrator here for its thread row to be on the roster.
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);
        workspace.seed_test_thread_row(&project, "reviewer");
        workspace.record_spawn_failure_for_test(&slot, "the account was rate limited");

        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .iter()
            .find(|row| row.slot == slot)
            .expect("the failed thread has a row");
        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Failed,
            "which is the one the close dismisses",
        );

        workspace
            .dispatch(forge_workspace::Command::CloseThread {
                project_key: project.clone(),
                label: "reviewer".to_owned(),
            })
            .expect("a close on a failed thread is dispatched");

        assert_eq!(workspace.spawn_failure(&slot), None, "the failure trace is dismissed");
        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .iter()
            .find(|row| row.slot == slot)
            .expect("the persisted row stays, so the label can be started again");
        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Sleeping,
            "and it reads asleep rather than failed",
        );
    }

    /// A failed thread whose entry survived as a tombstone draws its failure
    /// from the entry rather than the slot record, so the close has to take
    /// the entry too. The persisted row stays for the same reason.
    #[test]
    fn closing_a_failed_thread_with_a_tombstone_entry_keeps_its_row() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let slot = SessionSlot::thread("TestOrg", "forge", "reviewer");
        // The project needs an orchestrator behind it for its thread rows to be drawn.
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);
        workspace.seed_test_thread_row(&project, "reviewer");
        workspace.insert_live_thread(&project, thread_row("reviewer", ThreadLiveness::Failed));

        workspace
            .dispatch(forge_workspace::Command::CloseThread {
                project_key: project.clone(),
                label: "reviewer".to_owned(),
            })
            .expect("a close on a failed thread is dispatched");

        assert!(workspace.list_live_threads(&project).is_empty(), "the tombstone entry goes");
        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .iter()
            .find(|row| row.slot == slot)
            .expect("the persisted row stays, so the label can be started again");
        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Sleeping,
            "and it reads asleep rather than failed",
        );
    }

    /// **A thread that ran and then died carries BOTH traces**, and the close
    /// is the reader acting on the row: the death is spent with the failure,
    /// or the row keeps drawing `session ended` and stays in needs-you with
    /// nothing left to dismiss it.
    #[test]
    fn closing_a_crashed_thread_spends_its_death_and_keeps_its_row() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let slot = SessionSlot::thread("TestOrg", "forge", "reviewer");
        workspace.register_domain_session(SessionSlot::orchestrator("TestOrg", "forge"), None);
        workspace.seed_test_thread_row(&project, "reviewer");
        workspace.insert_live_thread(&project, thread_row("reviewer", ThreadLiveness::Failed));
        workspace.record_spawn_failure_for_test(&slot, "the subprocess exited");
        workspace.record_death_for_test(
            &slot,
            "dead-occupant",
            "the claude subprocess closed its output stream",
        );

        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .iter()
            .find(|row| row.slot == slot)
            .expect("the crashed thread has a row");
        assert!(row.died, "the death is on the row before the close");
        assert_eq!(row.lifecycle, SessionLifecycleState::Failed, "beside the failed lifecycle");

        workspace
            .dispatch(forge_workspace::Command::CloseThread {
                project_key: project.clone(),
                label: "reviewer".to_owned(),
            })
            .expect("a close on a crashed thread is dispatched");

        assert!(
            !workspace.death_stands(&slot),
            "the close is the reader acting on the row, so the death goes with it",
        );
        assert_eq!(workspace.spawn_failure(&slot), None, "and the failure record with it");
        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .iter()
            .find(|row| row.slot == slot)
            .expect("the persisted row stays, so the label can be started again");
        assert!(!row.died, "the row no longer carries the death");
        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Sleeping,
            "and it reads asleep rather than failed",
        );
    }

    /// The orchestrator's close takes the same two traces: an orchestrator that connected and
    /// then died is a crash the reader answered, so its row goes rather than
    /// staying red with nothing left to dismiss it.
    #[test]
    fn closing_a_crashed_orchestrator_spends_its_death() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.record_spawn_failure_for_test(&orchestrator, "the subprocess exited");
        workspace.record_death_for_test(
            &orchestrator,
            "dead-occupant",
            "the claude subprocess closed its output stream",
        );

        let agents = surface.agents();
        let row = agents.for_project(&project).first().expect("the crashed orchestrator has a row");
        assert!(row.died, "the death is on the row before the close");

        workspace
            .dispatch(forge_workspace::Command::CloseSession { session_key: orchestrator.clone() })
            .expect("a close on a crashed orchestrator is dispatched");

        assert!(!workspace.death_stands(&orchestrator), "the close spends the death");
        let agents = surface.agents();
        assert!(
            agents.for_project(&project).is_empty(),
            "and the row goes: no session, no failure, no death",
        );
    }

    /// **An orchestrator's close takes its whole project's failure set**, including a
    /// stranded thread's record: one whose live entry was already gone when
    /// its failure was recorded has nothing else to clear it, and the next
    /// orchestrator start would draw that thread failed.
    #[test]
    fn closing_an_orchestrator_dismisses_its_stranded_threads_failure() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        let thread = SessionSlot::thread("TestOrg", "forge", "reviewer");
        workspace.register_domain_session(orchestrator.clone(), None);
        workspace.seed_test_thread_row(&project, "reviewer");
        workspace.record_spawn_failure_for_test(&thread, "the account was rate limited");

        workspace
            .dispatch(forge_workspace::Command::CloseSession { session_key: orchestrator.clone() })
            .expect("a close on the orchestrator is dispatched");

        assert_eq!(
            workspace.spawn_failure(&thread),
            None,
            "the orchestrator's close takes the project's failure set with it",
        );
        assert_eq!(
            workspace.thread_labels_by_project().get(&project).cloned().unwrap_or_default(),
            vec!["reviewer".to_owned()],
            "and the thread's row stays, so the seat can be started again",
        );
        let agents = surface.agents();
        assert!(
            agents.for_project(&project).is_empty(),
            "a project with no orchestrator behind it contributes no rows at all",
        );
    }

    /// **An orchestrator's close takes a crashed thread's death too.** The failure
    /// record alone is not the whole trace: a thread that ran and died draws
    /// from `death_stands`, so the next orchestrator would bring back a red row that
    /// no close could dismiss. Closing the orchestrator and starting it again is the
    /// state a reader meets after the close.
    #[test]
    fn closing_an_orchestrator_spends_its_crashed_threads_death() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let project =
            surface.roster().project_named("forge").expect("configured project").key.clone();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        let thread = SessionSlot::thread("TestOrg", "forge", "reviewer");
        workspace.register_domain_session(orchestrator.clone(), None);
        workspace.seed_test_thread_row(&project, "reviewer");
        workspace.record_spawn_failure_for_test(&thread, "the subprocess exited");
        workspace.record_death_for_test(
            &thread,
            "dead-occupant",
            "the claude subprocess closed its output stream",
        );

        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .iter()
            .find(|row| row.slot == thread)
            .expect("the crashed thread has a row");
        assert!(row.died, "the death is on the row before the close");

        workspace
            .dispatch(forge_workspace::Command::CloseSession { session_key: orchestrator.clone() })
            .expect("a close on the orchestrator is dispatched");

        // The next orchestrator is the state a reader meets after the close: the
        // project's rows draw again, and the thread's must not bring its
        // tombstone back.
        workspace.register_domain_session(orchestrator, None);

        assert!(
            !workspace.death_stands(&thread),
            "the orchestrator's close spent the thread's death"
        );
        let agents = surface.agents();
        let row = agents
            .for_project(&project)
            .iter()
            .find(|row| row.slot == thread)
            .expect("the persisted thread row draws again under the restarted orchestrator");
        assert!(!row.died, "the row no longer draws a death");
        assert_eq!(
            row.lifecycle,
            SessionLifecycleState::Sleeping,
            "and it reads asleep rather than failed",
        );
    }

    fn thread_row(label: &str, status: ThreadLiveness) -> forge_workspace::ThreadEntry {
        forge_workspace::ThreadEntry {
            label: label.to_owned(),
            charter: format!("charter for {label}"),
            slot: SessionSlot::thread("TestOrg", "forge", label),
            session_id: None,
            status,
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }
}
