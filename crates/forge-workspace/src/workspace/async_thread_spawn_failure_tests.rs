use super::*;
use crate::threads::ThreadEntry;
use forge_agent::client::SpawnFailureKind;

fn fake_thread(label: &str, thread_key: &str, orchestrator_id: &str, is_git: bool) -> ThreadEntry {
    ThreadEntry {
        label: label.to_owned(),
        charter: "test".to_owned(),
        slot: SessionSlot::from_str_for_test(thread_key),
        session_id: None,
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status: forge_primitives::ThreadLiveness::Spawning,
        spawned_at: std::time::SystemTime::UNIX_EPOCH,
        spawned_by: SessionSlot::from_str_for_test(orchestrator_id),
        needs_tag: true,
        is_git_repo_at_spawn: is_git,
        cwd: None,
        diagnostic: None,
        kick: None,
    }
}

/// Seed the workspace pool with a stub Agent so the notice
/// dispatch's `pool.lock().contains_key(&orchestrator_key)`
/// orchestrator-resolution check passes. Mirrors the `install_fake_session_task`
/// helper used by the migration tests.
fn install_orchestrator_in_pool(workspace: &Arc<Workspace>, orchestrator_id: &str) -> SessionSlot {
    let key = SessionSlot::from_str_for_test(orchestrator_id);
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    workspace.pool.lock().insert(
        key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("test".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    key
}

/// Pins the lookup predicate the Connected catalog-mirror guard (in
/// session_task) depends on: thread_lookup_for_session keyed by the
/// thread's own id resolves a seeded thread(so its tag-less mirror
/// is skipped) and not an orchestrator/regular session. The guard's
/// end-to-end skip is exercised in production.
#[test]
fn thread_lookup_drives_catalog_mirror_skip() {
    let (workspace, _rx) = Workspace::testing_stub();
    let project_key = ProjectKey::new("proj-x");
    let thread_key = "thread-uuid";
    workspace.insert_live_thread(
        &project_key,
        fake_thread("reviewer", thread_key, "orchestrator-uuid", false),
    );
    assert!(
        workspace.thread_lookup_for_session(&SessionSlot::from_str_for_test(thread_key)).is_some(),
        "seeded thread must be detected so its tag-less catalog mirror is skipped"
    );
    assert!(
        workspace
            .thread_lookup_for_session(&SessionSlot::from_str_for_test("orchestrator-uuid"))
            .is_none(),
        "the orchestrator is not a live thread, so it is still mirrored into the catalog"
    );
}

/// #146: async worktree-creation failure → notice envelope
/// dispatched to the orchestrator's chat AND the ThreadEntry rolled
/// back. Verifies both effects in one go.
#[tokio::test]
async fn async_failure_with_worktree_classification_dispatches_notice_and_rolls_back() {
    let (workspace, mut update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();

    let project_key = ProjectKey::new("proj-x");
    let thread_key = "thread-uuid";
    let orchestrator_id = "orchestrator-uuid";
    workspace.insert_live_thread(
        &project_key,
        fake_thread("reviewer", thread_key, orchestrator_id, true),
    );
    let orchestrator_key = install_orchestrator_in_pool(&workspace, orchestrator_id);
    // The ConnectionFailed arm records the failure before this handler
    // runs, and the rollback deletes the row it would have drawn.
    let thread_slot = SessionSlot::from_str_for_test(thread_key);
    workspace.record_spawn_failure_for_test(&thread_slot, "the subprocess exited");

    let handled = workspace.handle_async_thread_spawn_failure(
        &thread_slot,
        "fatal: 'reviewer' is already used by worktree at /a/b/c",
        SpawnFailureKind::Unclassified,
    );
    assert!(handled, "async thread failure path must consume the failure");

    // Notice dispatched via Command::Prompt to the orchestrator's key.
    let dispatched = workspace.drain_test_dispatch_buffer();
    let prompts: Vec<&Command> = dispatched
        .iter()
        .filter(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. }))
        .collect();
    assert_eq!(prompts.len(), 1, "exactly one ThreadSpawnFailedNotice envelope");
    let Command::PromptUnder { key, text, source, .. } = prompts[0] else {
        panic!("the notice is dispatched as a PromptUnder, got {:?}", prompts[0]);
    };
    assert_eq!(*key, orchestrator_key, "notice targets the orchestrator session id");
    assert!(text.starts_with("[Thread 'reviewer' spawn failed"));
    assert!(text.contains("already used by worktree"));
    // **`Peer` is this notice's only row carrier.** `delivery_turn`
    // forges only the delivery-failure notice, so a `Forge` source
    // here would draw no row at all.
    assert_eq!(
        *source,
        PromptSource::Peer,
        "the notice rides the source whose row the session task draws",
    );
    // And the typed update a view keeps beside that row.
    let frames: Vec<SessionUpdate> = std::iter::from_fn(|| update_rx.try_recv().ok())
        .map(|frame| std::sync::Arc::unwrap_or_clone(frame.update))
        .collect();
    let echoed = frames.iter().any(|update| {
        matches!(
            update,
            SessionUpdate::PeerEnvelopeAppended { key, wrapped, .. }
                if key == &orchestrator_key
                    && matches!(wrapped.kind, WrappedKind::ThreadSpawnFailedNotice)
        )
    });
    assert!(echoed, "the notice reaches the chat as the update a view draws");
    // **The rollback is fleet news.** The worktree-classified branch
    // removes the row and must still tell every view the thread is gone:
    // `ThreadStatusChanged` is the only frame that moves their rows.
    assert!(
        frames.iter().any(|update| matches!(
            update,
            SessionUpdate::ThreadStatusChanged {
                project_key: key,
                action: crate::protocol::ThreadStatusAction::Removed,
                ..
            } if key == &project_key
        )),
        "the removed thread reaches the other views: {frames:?}",
    );

    // ThreadEntry rolled back: live_threads is empty.
    assert!(
        workspace.list_live_threads(&project_key).is_empty(),
        "ThreadEntry removed on async failure",
    );
    assert_eq!(
        workspace.spawn_failure(&thread_slot),
        None,
        "the failure record goes with the row the rollback deletes",
    );
}

/// #146 + #245 Layer C: async failure with a non-worktree-classified
/// message must NOT dispatch an orchestrator-notice; the entry transitions to
/// `ThreadLiveness::Failed` with the message as diagnostic, so the
/// user sees the failure surfaced on the row rather than the thread
/// silently vanishing.
#[tokio::test]
async fn async_failure_without_worktree_classification_transitions_to_failed() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();

    let project_key = ProjectKey::new("proj-x");
    let thread_key = "thread-uuid";
    let orchestrator_id = "orchestrator-uuid";
    workspace.insert_live_thread(
        &project_key,
        fake_thread("reviewer", thread_key, orchestrator_id, true),
    );
    install_orchestrator_in_pool(&workspace, orchestrator_id);

    let handled = workspace.handle_async_thread_spawn_failure(
        &SessionSlot::from_str_for_test(thread_key),
        "agent spawn failed: subprocess exited with code 2",
        SpawnFailureKind::Unclassified,
    );
    assert!(handled);

    let dispatched = workspace.drain_test_dispatch_buffer();
    let prompts: Vec<&Command> = dispatched
        .iter()
        .filter(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. }))
        .collect();
    assert!(prompts.is_empty(), "non-worktree classifier outcome must NOT dispatch a notice");
    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1, "non-worktree failure keeps the entry visible");
    assert!(
        matches!(entries[0].status, forge_primitives::ThreadLiveness::Failed),
        "non-worktree failure transitions to Failed; got {:?}",
        entries[0].status,
    );
    assert_eq!(
        entries[0].diagnostic.as_deref(),
        Some("agent spawn failed: subprocess exited with code 2"),
        "diagnostic captures the ConnectionFailed message",
    );
}

/// A Failed tombstone sharing the slot must not shadow the next spawn's
/// entry: the async failure transition moves the new entry (same slot),
/// not the tombstone, leaving one Failed entry and no orphan Spawning one.
#[tokio::test]
async fn async_failure_after_a_failed_tombstone_marks_the_new_entry() {
    let (workspace, _rx) = Workspace::testing_stub();
    let project_key = ProjectKey::new("proj-x");
    let mut tombstone = fake_thread("reviewer", "same-slot", "orchestrator-uuid", true);
    tombstone.status = forge_primitives::ThreadLiveness::Failed;
    tombstone.diagnostic = Some("first spawn failed".to_owned());
    workspace.insert_live_thread(&project_key, tombstone);
    let mut fresh = fake_thread("reviewer", "same-slot", "orchestrator-uuid", true);
    fresh.status = forge_primitives::ThreadLiveness::Spawning;
    workspace
        .insert_live_thread_if_label_absent(&project_key, fresh, None)
        .expect("a Failed entry does not hold the label");
    assert!(workspace.handle_async_thread_spawn_failure(
        &SessionSlot::from_str_for_test("same-slot"),
        "second spawn failed",
        SpawnFailureKind::Unclassified,
    ));
    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1, "one entry for the label");
    assert_eq!(entries[0].status, forge_primitives::ThreadLiveness::Failed);
    assert_eq!(entries[0].diagnostic.as_deref(), Some("second spawn failed"));
}

/// A Failed tombstone superseded by the next spawn comes back when that
/// spawn fails as a worktree-creation failure: the thread never existed,
/// so the previous Failed row stays visible as at base, with its original
/// diagnostic, and the orchestrator still gets the notice.
#[tokio::test]
async fn worktree_failure_restores_the_superseded_failed_tombstone() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let _dir = install_db(&workspace);
    workspace.enable_test_dispatch_intercept();
    workspace.seed_test_project("proj-x", "/tmp/worktree-failure-tombstone-proj");
    let project_key = workspace.project_key_for_name("proj-x").expect("seeded project");
    let orchestrator_key = install_orchestrator_in_pool(&workspace, "orchestrator-uuid");
    let mut tombstone = fake_thread("reviewer", "old-slot", "orchestrator-uuid", true);
    tombstone.status = forge_primitives::ThreadLiveness::Failed;
    tombstone.diagnostic = Some("first spawn failed".to_owned());
    workspace.insert_live_thread(&project_key, tombstone);
    seed_thread_row(&workspace, &project_key, "reviewer");
    let fresh = fake_thread("reviewer", "thread-uuid", "orchestrator-uuid", true);
    workspace
        .insert_live_thread_if_label_absent(&project_key, fresh, None)
        .expect("a Failed entry does not hold the label");
    let session_key = SessionSlot::from_str_for_test("thread-uuid");
    workspace.record_spawn_failure_for_test(&session_key, "the subprocess exited");

    assert!(workspace.handle_async_thread_spawn_failure(
        &session_key,
        "fatal: 'reviewer' is already used by worktree at /a",
        SpawnFailureKind::Unclassified,
    ));

    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1, "the previous Failed tombstone is back alone");
    assert_eq!(entries[0].status, forge_primitives::ThreadLiveness::Failed);
    assert_eq!(entries[0].diagnostic.as_deref(), Some("first spawn failed"));
    assert_eq!(
        entries[0].slot,
        SessionSlot::from_str_for_test("old-slot"),
        "the restored entry is the superseded tombstone, not the failed spawn's",
    );
    assert!(persisted_labels(&workspace, &project_key).is_empty(), "the row is deleted");
    let dispatched = workspace.drain_test_dispatch_buffer();
    let prompts: Vec<&Command> = dispatched
        .iter()
        .filter(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. }))
        .collect();
    assert_eq!(prompts.len(), 1, "exactly one ThreadSpawnFailedNotice envelope");
    let Command::PromptUnder { key, text, .. } = prompts[0] else {
        panic!("the notice is dispatched as a PromptUnder, got {:?}", prompts[0]);
    };
    assert_eq!(*key, orchestrator_key, "notice targets the orchestrator session");
    assert!(text.contains("already used by worktree"), "the notice names the failure: {text}");
}

/// #146: non-thread session_key (e.g. an orchestrator failure) returns
/// false and changes nothing - the caller's existing
/// ConnectionFailed flow proceeds unchanged.
#[tokio::test]
async fn async_failure_on_non_thread_session_is_no_op() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    let unknown = SessionSlot::from_str_for_test("not-a-thread");
    let handled = workspace.handle_async_thread_spawn_failure(
        &unknown,
        "some unrelated error",
        SpawnFailureKind::Unclassified,
    );
    assert!(!handled);
    assert!(workspace.drain_test_dispatch_buffer().is_empty());
}

/// #146: double-fire safety - a second ConnectionFailed for the
/// same thread(after the first call removed its ThreadEntry on
/// the WORKTREE-classified path) must be a no-op rather than
/// re-dispatching the notice.
///
/// The message used here MUST classify as worktree-creation
/// failure - that's the path that still removes the entry under
/// #245 Layer C. The non-worktree path transitions to Failed
/// instead of removing, so it wouldn't exercise the
/// double-fire-after-removal semantics this test is pinning.
/// `classify_thread_spawn_failure` validates the predicate
/// upfront so a future rewording that breaks the contract
/// surfaces here instead of as a confusing failure further down.
#[tokio::test]
async fn async_failure_double_fire_is_no_op() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();

    let project_key = ProjectKey::new("proj-x");
    let thread_key = "thread-uuid";
    let orchestrator_id = "orchestrator-uuid";
    workspace.insert_live_thread(
        &project_key,
        fake_thread("reviewer", thread_key, orchestrator_id, true),
    );
    install_orchestrator_in_pool(&workspace, orchestrator_id);

    let session_key = SessionSlot::from_str_for_test(thread_key);
    let worktree_msg = "fatal: 'reviewer' is already used by worktree at /a";
    // Pin the test's premise: this message must classify as
    // WorktreeCreationFailed so we exercise the remove-then-no-op
    // path. If a future change to the classifier breaks this
    // assumption, the test below would change shape (transition-
    // to-Failed isn't a no-op on re-fire).
    assert!(
        matches!(
            crate::mcp::threads::facade::classify_thread_spawn_failure(
                worktree_msg,
                true,
                SpawnFailureKind::Unclassified,
            ),
            crate::mcp::threads::facade::ThreadSpawnError::WorktreeCreationFailed { .. },
        ),
        "test fixture must classify as worktree failure to exercise the removal path",
    );

    assert!(workspace.handle_async_thread_spawn_failure(
        &session_key,
        worktree_msg,
        SpawnFailureKind::Unclassified
    ));
    let _ = workspace.drain_test_dispatch_buffer();

    // Second call: ThreadEntry already gone, returns false, no
    // new dispatch.
    assert!(!workspace.handle_async_thread_spawn_failure(
        &session_key,
        worktree_msg,
        SpawnFailureKind::Unclassified
    ));
    assert!(workspace.drain_test_dispatch_buffer().is_empty());
}

fn install_db(workspace: &Arc<Workspace>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    workspace.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("db"));
    dir
}

/// The labels with a persisted row in `project_key`. The store is
/// keyed by `(org, name, label)`, so the key has to resolve before
/// the rows can be read.
fn persisted_labels(workspace: &Arc<Workspace>, project_key: &ProjectKey) -> Vec<String> {
    let project = workspace.project_for_key(project_key).expect("seeded project");
    let guard = workspace.db.lock();
    crate::store::sessions::list_for_project(
        guard.as_ref().expect("db"),
        &project.org,
        &project.name,
    )
    .expect("list")
    .into_iter()
    .map(|w| w.label)
    .collect()
}

/// #2: a worktree-creation failure is a hard removal (the thread
/// never started), so it deletes the persisted dynamic-thread row -
/// otherwise the row zombie-re-spawns every restart despite a
/// visibly-failed spawn. Also mirrors the tag-rollback arm's
/// `release_session`: the pool entry + command sender must not leak
/// per failed fresh spawn.
#[tokio::test]
async fn worktree_failure_deletes_persisted_dynamic_thread_row() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let _dir = install_db(&workspace);
    workspace.enable_test_dispatch_intercept();

    workspace.seed_test_project("proj-x", "/tmp/worktree-failure-proj");
    let project_key = workspace.project_key_for_name("proj-x").expect("seeded project");
    let thread_key = "thread-uuid";
    let orchestrator_id = "orchestrator-uuid";
    seed_thread_row(&workspace, &project_key, "reviewer");
    workspace.insert_live_thread(
        &project_key,
        fake_thread("reviewer", thread_key, orchestrator_id, true),
    );
    install_orchestrator_in_pool(&workspace, orchestrator_id);

    let session_key = SessionSlot::from_str_for_test(thread_key);
    let (handle, _agent_rx) = Workspace::testing_stub_handle();
    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel::<Command>();
    workspace.pool.lock().insert(
        session_key.clone(),
        PooledAgent {
            handle: Arc::new(handle),
            account: AccountKey("test".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "pooled-session".to_owned(),
        },
    );
    workspace.command_senders.lock().insert(session_key.clone(), cmd_tx);

    let worktree_msg = "fatal: 'reviewer' is already used by worktree at /a";
    assert!(workspace.handle_async_thread_spawn_failure(
        &session_key,
        worktree_msg,
        SpawnFailureKind::Unclassified
    ));

    assert!(
        persisted_labels(&workspace, &project_key).is_empty(),
        "worktree-failure hard removal deletes the persisted row",
    );
    assert!(
        !workspace.pool.lock().contains_key(&session_key)
            && !workspace.command_senders.lock().contains_key(&session_key),
        "the failed spawn's session registrations are released",
    );
}

/// #2: a non-worktree failure transitions the thread to Failed
/// (visible) and KEEPS its row, so it re-spawns on the next restart
/// to recover or re-fail visibly.
#[tokio::test]
async fn transition_to_failed_keeps_persisted_dynamic_thread_row() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let _dir = install_db(&workspace);

    workspace.seed_test_project("proj-x", "/tmp/transition-failed-proj");
    let project_key = workspace.project_key_for_name("proj-x").expect("seeded project");
    let thread_key = "thread-uuid";
    seed_thread_row(&workspace, &project_key, "reviewer");
    // Non-git thread+ a generic message classifies as DispatchFailed,
    // driving the transition-to-Failed (visible) path.
    workspace.insert_live_thread(
        &project_key,
        fake_thread("reviewer", thread_key, "orchestrator-uuid", false),
    );

    let session_key = SessionSlot::from_str_for_test(thread_key);
    assert!(workspace.handle_async_thread_spawn_failure(
        &session_key,
        "subprocess exited with code 2",
        SpawnFailureKind::Unclassified,
    ));

    assert_eq!(
        persisted_labels(&workspace, &project_key),
        vec!["reviewer".to_owned()],
        "a Failed-but-visible thread keeps its row for re-spawn",
    );
}

/// #245 Layer C test gap 12 + 11: direct unit coverage for
/// [`transition_thread_to_failed`].
///
/// Covers:
/// - First call flips status + records diagnostic
/// - Second call with identical diagnostic is a no-op (no
///   extra event emission)
/// - Second call with a NEW diagnostic re-emits + records new
///   diagnostic
/// - needs_tag is cleared on transition
#[tokio::test]
async fn transition_thread_to_failed_idempotent_for_identical_diagnostic() {
    let (workspace, mut update_rx) = Workspace::testing_stub();
    let project_key = ProjectKey::new("proj-x");
    let thread_key = "thread-uuid";
    let session_key = SessionSlot::from_str_for_test(thread_key);
    // Threadstarts Spawning + needs_tag = true (mirrors
    // fresh-spawn state pre-Connected).
    let entry = fake_thread("reviewer", thread_key, "orchestrator", true);
    let spawn_nonce = entry.spawn_nonce;
    workspace.insert_live_thread(&project_key, entry);

    // First call: flips to Failed, records diagnostic, clears
    // needs_tag, emits ThreadStatusChanged.
    transition_thread_to_failed(
        &workspace,
        &project_key,
        &session_key,
        spawn_nonce,
        Some("spawn failed".to_owned()),
    );

    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].status, forge_primitives::ThreadLiveness::Failed);
    assert_eq!(entries[0].diagnostic.as_deref(), Some("spawn failed"));
    assert!(!entries[0].needs_tag, "needs_tag must be cleared on Failed transition");

    // Drain the first event so the next assertion is unambiguous.
    let _ = update_rx.try_recv().expect("first transition emitted event");

    // Second call with identical diagnostic: no-op, no new event.
    transition_thread_to_failed(
        &workspace,
        &project_key,
        &session_key,
        spawn_nonce,
        Some("spawn failed".to_owned()),
    );
    let second_event = update_rx.try_recv();
    assert!(
        second_event.is_err(),
        "identical diagnostic re-fire must NOT emit a new event; got {second_event:?}",
    );

    // Third call with NEW diagnostic: re-emits + records new text.
    transition_thread_to_failed(
        &workspace,
        &project_key,
        &session_key,
        spawn_nonce,
        Some("more specific reason".to_owned()),
    );
    let third_event = update_rx.try_recv();
    assert!(third_event.is_ok(), "fresh diagnostic must re-emit");
    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries[0].diagnostic.as_deref(), Some("more specific reason"));
}

/// **A failed entry's port is released for re-offer.** The transition
/// removes the slot's drainer, so its bucket expiry runs on every call -
/// a no-op transition included - and a block parked while the thread
/// spawned goes back to its sweep instead of pinning the slot (#3284).
#[test]
fn a_transition_to_failed_releases_the_slots_park() {
    let (workspace, _rx) = Workspace::testing_stub();
    let project_key = ProjectKey::new("proj-x");
    let session_key = SessionSlot::from_str_for_test("thread-uuid");
    let entry = fake_thread("reviewer", "thread-uuid", "orchestrator", false);
    let spawn_nonce = entry.spawn_nonce;
    workspace.insert_live_thread(&project_key, entry);
    let message = forge_primitives::slack::SlackMessage {
        workspace: "acme".to_owned(),
        conversation: "D1".to_owned(),
        conversation_label: "U9".to_owned(),
        ts: "100.000001".to_owned(),
        thread_ts: None,
        user: Some("U9".to_owned()),
        author: None,
        text: "parked while spawning".to_owned(),
        parent_user_id: None,
        latest_reply: None,
        edited: None,
        files: Vec::new(),
        deleted: false,
        reaction: None,
    };
    workspace.park_slack_for_test(&session_key, vec![message.clone()]);

    transition_thread_to_failed(
        &workspace,
        &project_key,
        &session_key,
        spawn_nonce,
        Some("died before connecting".to_owned()),
    );

    let (pending, held) = workspace.slack.slack_delivery_claim(
        session_key.project(),
        Some(session_key.label()),
        vec![message],
    );
    assert_eq!(pending.len(), 1, "the failed entry's park is released for re-offer");
    assert!(held.is_empty(), "and is not left in flight");
}

/// handle_async_thread_spawn_failure drops whatever was parked for the
/// thread whose spawn died, and the message in it is acknowledged back
/// to its sender: a spawn that never connected has no session left to
/// deliver it to, and nothing re-delivers it later.
#[tokio::test]
async fn async_thread_spawn_failure_acknowledges_the_parked_message() {
    use crate::peers::{MessageId, WrappedKind, WrappedPrompt};
    let (workspace, mut update_rx) = Workspace::testing_stub();
    let project_key = ProjectKey::new("proj-x");
    let thread_key = "builder-uuid";
    let session_key = SessionSlot::from_str_for_test(thread_key);
    workspace
        .insert_live_thread(&project_key, fake_thread("builder", thread_key, "orchestrator", true));
    workspace.enable_test_dispatch_intercept();

    let sender = SessionSlot::from_str_for_test("sender-proj");
    workspace.park_peer_prompt(
        &session_key,
        &sender,
        WrappedPrompt {
            id: MessageId::mint(),
            kind: WrappedKind::Message,
            sender_name: "forge".to_owned(),
            sender_org: "Default".to_owned(),
            body: "ready?".to_owned(),
        },
    );

    workspace.handle_async_thread_spawn_failure(
        &session_key,
        "resume failed: boom",
        SpawnFailureKind::Unclassified,
    );

    let mut echo = None;
    while let Ok(frame) = update_rx.try_recv() {
        if let SessionUpdate::PeerEnvelopeAppended { key, wrapped, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
        {
            echo = Some((key, wrapped));
        }
    }
    let (key, notice) = echo.expect("the parked message is acknowledged to its sender");
    assert_eq!(key, sender, "on the sender's slot");
    assert!(
        matches!(notice.kind, WrappedKind::DeliveryFailureNotice),
        "as a delivery failure, not a peer message"
    );
    assert!(
        workspace.take_parked_for_slot(&session_key).peer.is_empty(),
        "and the bucket is gone, so nothing re-delivers it"
    );
}

/// #245 Layer C test gap 11: a thread that flipped to Failed
/// then transitions back to Running (e.g. a successful resume
/// after the user fixed the underlying problem) must clear the
/// stale diagnostic field. Without this, the Projects pane
/// would render a healthy Running thread with a phantom
/// failure sub-row underneath.
#[tokio::test]
async fn transition_thread_to_running_clears_prior_failed_diagnostic() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    let project_key = ProjectKey::new("proj-x");
    let thread_key = "thread-uuid";
    let session_key = SessionSlot::from_str_for_test(thread_key);
    let entry = fake_thread("reviewer", thread_key, "orchestrator", true);
    let spawn_nonce = entry.spawn_nonce;
    workspace.insert_live_thread(&project_key, entry);

    // Flip to Failed with a diagnostic.
    transition_thread_to_failed(
        &workspace,
        &project_key,
        &session_key,
        spawn_nonce,
        Some("connection refused".to_owned()),
    );
    assert_eq!(
        workspace.list_live_threads(&project_key)[0].diagnostic.as_deref(),
        Some("connection refused"),
    );

    // Transition back to Running. Diagnostic must clear.
    transition_thread_to_running(
        &workspace,
        &project_key,
        &session_key,
        spawn_nonce,
        TagWriteResult::Succeeded,
    );
    let entry = &workspace.list_live_threads(&project_key)[0];
    assert_eq!(entry.status, forge_primitives::ThreadLiveness::Running);
    assert!(
        entry.diagnostic.is_none(),
        "diagnostic must clear when thread transitions back to Running; got {:?}",
        entry.diagnostic,
    );
}

/// #146: orchestrator-session-gone path - the thread was spawned by an
/// orchestrator session that has since been released (e.g. /new flow).
/// Notice dispatch is skipped (warn-logged) but the ThreadEntry
/// still rolls back.
#[tokio::test]
async fn async_failure_when_orchestrator_session_gone_drops_notice_but_rolls_back() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();

    let project_key = ProjectKey::new("proj-x");
    let thread_key = "thread-uuid";
    let orchestrator_id = "orchestrator-gone-uuid";
    workspace.insert_live_thread(
        &project_key,
        fake_thread("reviewer", thread_key, orchestrator_id, true),
    );
    // DELIBERATELY skip install_orchestrator_in_pool - orchestrator is "gone".

    let handled = workspace.handle_async_thread_spawn_failure(
        &SessionSlot::from_str_for_test(thread_key),
        "fatal: 'reviewer' is already used by worktree at /a",
        SpawnFailureKind::Unclassified,
    );
    assert!(handled, "still consumes the failure even when orchestrator is gone");

    let dispatched = workspace.drain_test_dispatch_buffer();
    let prompts: Vec<&Command> = dispatched
        .iter()
        .filter(|c| matches!(c, Command::Prompt { .. } | Command::PromptUnder { .. }))
        .collect();
    assert!(prompts.is_empty(), "no notice dispatched when orchestrator session is gone");
    assert!(
        workspace.list_live_threads(&project_key).is_empty(),
        "ThreadEntry still rolls back even when notice is dropped",
    );
}
