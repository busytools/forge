use super::tests::{install_db, thread_entry};
use super::*;
use crate::Workspace;
use crate::protocol::Command;
use crate::target::ProjectKey;

/// A project's orchestrator slot: the label is what marks the role, so a
/// project whose name looks thread-shaped is still an orchestrator.
fn orchestrator_slot(project_name: &str) -> crate::SessionSlot {
    crate::SessionSlot::orchestrator("TestOrg", project_name)
}

/// Seed `proj-x` with one persisted thread row and return the
/// tempdir backing the store, whose lifetime must outlive the test.
///
/// The project path is a real directory: a non-git thread runs in the
/// project root, so the wave checks that root is there before
/// re-spawning it.
fn seed_project_with_one_thread_row(workspace: &Arc<Workspace>, label: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    install_db(workspace, dir.path());
    let project_path = dir.path().join("proj-x");
    std::fs::create_dir_all(&project_path).expect("create the project dir");
    let project_path = project_path.to_string_lossy().into_owned();
    workspace.seed_test_project("proj-x", &project_path);
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(&project_path),
    ));
    workspace
        .record_thread_row(
            &project_key,
            label,
            &format!("{label}-test-id"),
            &format!("charter for {label}"),
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        )
        .expect("seed the thread row");
    dir
}

/// An orchestrator Connected for a project with a persisted thread triggers
/// one `Command::SpawnThread` per row.
#[test]
fn orchestrator_connected_with_a_thread_row_triggers_respawn() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let _db = seed_project_with_one_thread_row(&workspace, "implementer");
    workspace.enable_test_dispatch_intercept();

    on_connected_for_test(&workspace, &orchestrator_slot("proj-x"), "orchestrator-uuid");

    let dispatched = workspace.drain_test_dispatch_buffer();
    let spawns: Vec<&Command> =
        dispatched.iter().filter(|c| matches!(c, Command::SpawnThread { .. })).collect();
    assert_eq!(spawns.len(), 1, "one SpawnThread per stored thread");
}

/// **A closed orchestrator does not bring its threads back.** The boot wave
/// never spawns a closed orchestrator, so its Connected never runs; this pins
/// the same guarantee at the hook, so it does not rest on that alone.
#[test]
fn a_closed_orchestrator_does_not_respawn_its_threads() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let _db = seed_project_with_one_thread_row(&workspace, "implementer");
    workspace.enable_test_dispatch_intercept();
    let orchestrator = orchestrator_slot("proj-x");
    workspace.record_session_id(
        orchestrator.org(),
        orchestrator.project(),
        orchestrator.label(),
        "orchestrator-id",
    );
    workspace.record_seat_state(&orchestrator, crate::store::sessions::SeatState::Closed);

    on_connected_for_test(&workspace, &orchestrator, "orchestrator-uuid");

    let dispatched = workspace.drain_test_dispatch_buffer();
    assert!(
        !dispatched.iter().any(|command| matches!(command, Command::SpawnThread { .. })),
        "the stop stands: no thread comes back for a closed orchestrator",
    );
}

/// An orchestrator Connected for a project with no persisted threads is
/// a no-op because the empty thread set returns before the respawn guard
/// is claimed: nothing is dispatched and no respawn wave is started.
/// Deleting that early return in `respawn_threads_for_orchestrator`
/// claims the guard and queues the wave; a later Connected for the same
/// project then skips its respawn, which this test observes as zero
/// SpawnThread dispatches.
#[test]
fn orchestrator_connected_without_a_thread_row_does_nothing() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let dir = tempfile::tempdir().expect("tempdir");
    install_db(&workspace, dir.path());
    workspace.enable_test_dispatch_intercept();
    let project_path = dir.path().join("proj-y");
    std::fs::create_dir_all(&project_path).expect("create the project dir");
    let project_path = project_path.to_string_lossy().into_owned();
    workspace.seed_test_project("proj-y", &project_path);
    // Another project's persisted row keeps the store setup load-bearing:
    // the empty answer for proj-y has to come from the per-project scan.
    let other_path = dir.path().join("proj-other");
    std::fs::create_dir_all(&other_path).expect("create the other project dir");
    let other_path = other_path.to_string_lossy().into_owned();
    workspace.seed_test_project("proj-other", &other_path);
    let other_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(&other_path),
    ));
    workspace
        .record_thread_row(
            &other_key,
            "leftover",
            "leftover-id",
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        )
        .expect("seed another project's thread row");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    {
        // Enter the runtime without driving it, so any wave the hook
        // spawns stays queued and its in-flight guard stays claimed.
        let _entered = runtime.enter();
        on_connected_for_test(&workspace, &orchestrator_slot("proj-y"), "orchestrator-uuid");
        assert!(
            workspace.drain_test_dispatch_buffer().is_empty(),
            "an orchestrator Connected for a project with no persisted threads dispatches \
                 nothing",
        );

        // A row for proj-y makes the next Connected a real wave. It
        // dispatches only when the empty-set call left the guard free.
        let project_key = workspace.project_key_for_name("proj-y").expect("seeded project");
        workspace.seed_test_thread_row(&project_key, "late-row");
        on_connected_for_test(&workspace, &orchestrator_slot("proj-y"), "orchestrator-uuid");
    }
    runtime.block_on(async {
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
    });

    let dispatched = workspace.drain_test_dispatch_buffer();
    let spawns: Vec<&Command> = dispatched
        .iter()
        .filter(|command| matches!(command, Command::SpawnThread { .. }))
        .collect();
    assert_eq!(
        spawns.len(),
        1,
        "the empty-set Connected left the respawn guard free for the next wave: {dispatched:?}",
    );
}

/// A thread's Connected does NOT trigger the respawn hook - the
/// slot's label is what stops it.
///
/// The project's name is the one a key-shaped parse would have read
/// as a thread, so a reintroduced parse would classify the project
/// itself and the hook would have to be stopped by the label alone.
/// A persisted row is necessary for this to have teeth and is not
/// sufficient.
#[test]
fn thread_connected_does_not_trigger_respawn() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let dir = tempfile::tempdir().expect("tempdir");
    install_db(&workspace, dir.path());
    // A project named like the thread key shape the old parse read.
    let lookalike = "thread_wp_planner_abc";
    workspace.seed_test_project(lookalike, "/tmp/wp");
    let project_key =
        ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some("/tmp/wp")));
    workspace
        .record_thread_row(
            &project_key,
            "planner",
            "planner-test-id",
            "charter for planner",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        )
        .expect("seed the thread row");
    workspace.enable_test_dispatch_intercept();

    let thread = crate::SessionSlot::thread("TestOrg", lookalike, "planner");
    on_connected_for_test(&workspace, &thread, "thread-uuid");

    let dispatched = workspace.drain_test_dispatch_buffer();
    assert!(
        dispatched.iter().all(|c| !matches!(c, Command::SpawnThread { .. })),
        "a thread's own Connected does not respawn the team",
    );
}

/// Idempotency: a second Connected event for the same orchestrator must
/// not double-spawn. The first call inserts ThreadEntries into
/// `live_threads`; the second call's `list_live_threads(...).is_empty()`
/// gate trips and the trigger no-ops.
#[test]
fn second_orchestrator_connected_does_not_double_spawn() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let _db = seed_project_with_one_thread_row(&workspace, "implementer");
    workspace.enable_test_dispatch_intercept();

    let orchestrator = orchestrator_slot("proj-x");

    // First Connected: triggers the respawn (1 SpawnThread).
    on_connected_for_test(&workspace, &orchestrator, "orchestrator-uuid");
    let after_first = workspace.drain_test_dispatch_buffer();
    let first_spawns: usize =
        after_first.iter().filter(|c| matches!(c, Command::SpawnThread { .. })).count();
    assert_eq!(first_spawns, 1, "first Connected respawns the threads");

    // Simulate the threads having become live (the production
    // flow does this via `handle_spawn_thread`'s
    // `insert_live_thread`; the test intercept skipped that
    // path so we seed it manually for the idempotency gate).
    let project_key = workspace.project_key_for_name("proj-x").expect("seeded project");
    workspace.insert_live_thread(
        &project_key,
        crate::threads::ThreadEntry {
            charter: "test".into(),
            spawned_by: SessionSlot::from_str_for_test("orchestrator-uuid"),
            ..thread_entry(
                "implementer",
                &SessionSlot::from_str_for_test("thread-uuid"),
                forge_primitives::ThreadLiveness::Running,
            )
        },
    );

    // Second Connected: gate trips, no new SpawnThread.
    on_connected_for_test(&workspace, &orchestrator, "orchestrator-uuid");
    let after_second = workspace.drain_test_dispatch_buffer();
    let second_spawns: usize =
        after_second.iter().filter(|c| matches!(c, Command::SpawnThread { .. })).count();
    assert_eq!(second_spawns, 0, "second Connected must not double-spawn");
}

/// Helper: insert a live ad-hoc thread carrying `kick` under the
/// seeded project, returning its slot for `on_connected_for_test`.
#[cfg(test)]
fn seed_adhoc_thread_with_kick(
    workspace: &Arc<Workspace>,
    label: &str,
    kick: Option<String>,
) -> crate::SessionSlot {
    workspace.seed_test_project("forge", "/tmp/forge");
    let project_key = workspace
        .list_projects()
        .into_iter()
        .find(|v| v.name == "forge")
        .expect("seeded project present")
        .key;
    let slot = crate::SessionSlot::thread("TestOrg", "forge", label);
    workspace.insert_live_thread(
        &project_key,
        crate::threads::ThreadEntry {
            charter: "ad-hoc".into(),
            kick,
            ..thread_entry(label, &slot, forge_primitives::ThreadLiveness::Running)
        },
    );
    slot
}

/// A thread spawned with `agents__spawn(kick=...)` gets that kick
/// delivered as its first turn, verbatim, through the rate-limited
/// dispatcher.
#[tokio::test(start_paused = true)]
async fn thread_with_inline_kick_dispatches_it_as_first_turn() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.start_kick_dispatcher();
    let synth = seed_adhoc_thread_with_kick(
        &workspace,
        "scratch",
        Some("Begin: triage the failing test now.".into()),
    );

    on_connected_for_test(&workspace, &synth, "thread-uuid");
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;

    let dispatched = workspace.drain_test_dispatch_buffer();
    let prompts: Vec<&Command> = dispatched
        .iter()
        .filter(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. }))
        .collect();
    assert_eq!(prompts.len(), 1, "inline-kick thread gets exactly one kick");
    if let Command::Prompt { key, text, .. } | Command::PromptUnder { key, text, .. } = prompts[0] {
        assert_eq!(key, &synth, "kick targets the thread's own slot");
        assert_eq!(text, "Begin: triage the failing test now.", "inline kick delivered verbatim");
    }
}

/// A boot spawn that resumed an orchestrator hands the restart note to the
/// Connected hook, which kicks it once as the orchestrator's first turn. The
/// hook takes the note, so a reconnect repeats nothing; a thread slot
/// never takes an orchestrator's note.
#[tokio::test(start_paused = true)]
async fn an_orchestrator_restart_note_is_kicked_once_and_only_for_an_orchestrator() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.start_kick_dispatcher();
    let orchestrator = orchestrator_slot("proj-x");
    let mut domain = DomainSession::new(orchestrator.clone(), None);
    domain.pending_orchestrator_resume_note = Some("continue where you left off".to_owned());
    let domain = Mutex::new(domain);

    maybe_kick_orchestrator_on_connected(&workspace, &orchestrator, &domain);
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;

    let dispatched = workspace.drain_test_dispatch_buffer();
    let prompts: Vec<&Command> = dispatched
        .iter()
        .filter(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. }))
        .collect();
    assert_eq!(prompts.len(), 1, "a resumed orchestrator is kicked exactly once");
    if let Command::Prompt { key, text, .. } | Command::PromptUnder { key, text, .. } = prompts[0] {
        assert_eq!(key, &orchestrator, "the note targets the orchestrator's own slot");
        assert_eq!(text, "continue where you left off", "the note arrives verbatim");
    }

    maybe_kick_orchestrator_on_connected(&workspace, &orchestrator, &domain);
    let thread = crate::SessionSlot::from_str_for_test("w");
    let mut thread_domain = DomainSession::new(thread.clone(), None);
    thread_domain.pending_orchestrator_resume_note = Some("never delivered".to_owned());
    maybe_kick_orchestrator_on_connected(&workspace, &thread, &Mutex::new(thread_domain));
    // The dispatcher fires one kick per interval, so the clock has to
    // move before a second enqueue can reach the buffer: without the
    // advance, a hook that left the note in place would read as clean.
    tokio::time::advance(std::time::Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert!(
        workspace.drain_test_dispatch_buffer().is_empty(),
        "a reconnect after the note was taken and a thread slot deliver nothing",
    );
}

/// #695: the same inline kick with an underscore in the label as the
/// only variable. `thread_with_inline_kick_dispatches_it_as_first_turn`
/// above is the control - same fixture, same seed, plain label - which
/// is what makes a failure here mean the label rather than the harness.
#[tokio::test(start_paused = true)]
async fn thread_with_an_underscore_label_dispatches_its_kick() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.start_kick_dispatcher();
    let synth = seed_adhoc_thread_with_kick(
        &workspace,
        "code_review",
        Some("Begin: review the open diff.".into()),
    );

    on_connected_for_test(&workspace, &synth, "thread-uuid");
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;

    let dispatched = workspace.drain_test_dispatch_buffer();
    let prompts: Vec<&Command> = dispatched
        .iter()
        .filter(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. }))
        .collect();
    assert_eq!(prompts.len(), 1, "an underscore-labelled thread gets its kick");
    if let Command::Prompt { text, .. } | Command::PromptUnder { text, .. } = prompts[0] {
        assert_eq!(text, "Begin: review the open diff.", "the kick arrives verbatim");
    }
}

/// A live thread whose entry carries no kick gets none - it idles
/// until the orchestrator sends an agents__send_message.
#[tokio::test(start_paused = true)]
async fn thread_without_inline_kick_for_adhoc_label_does_not_kick() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.start_kick_dispatcher();
    let synth = seed_adhoc_thread_with_kick(&workspace, "scratch", None);

    on_connected_for_test(&workspace, &synth, "thread-uuid");
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;

    let dispatched = workspace.drain_test_dispatch_buffer();
    let prompts: Vec<&Command> = dispatched
        .iter()
        .filter(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. }))
        .collect();
    assert!(prompts.is_empty(), "a live entry carrying no kick gets none");
}

/// A label with no live `ThreadEntry` of its own gets no kick, even
/// when the project has a live thread holding one. The other entry
/// is what gives this teeth: with an empty project the lookup has
/// nothing to wrongly return. The drainer has to be running too -
/// without it a mis-delivered kick only reaches the queue, and the
/// dispatch buffer stays empty for the wrong reason.
#[tokio::test(start_paused = true)]
async fn thread_connected_for_an_unmatched_label_does_not_take_another_threads_kick() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.start_kick_dispatcher();
    // One live thread, carrying a kick, under a DIFFERENT label.
    seed_adhoc_thread_with_kick(&workspace, "other", Some("not yours".into()));
    // A label with no entry of its own, in the same project.
    let other_label = crate::SessionSlot::thread("TestOrg", "forge", "scratchpad");

    on_connected_for_test(&workspace, &other_label, "thread-uuid");
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;

    let dispatched = workspace.drain_test_dispatch_buffer();
    assert!(
        dispatched
            .iter()
            .all(|c| !matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. })),
        "a label with no entry of its own must not be handed another thread's kick",
    );
}
