use super::*;
use std::fs;
use tempfile::tempdir;

/// Build the on-disk `<config_dir>/projects/<sanitized_cwd>/`
/// directory `tag_session` expects and return the path the JSONL
/// would land at. Caller decides when to actually create the file.
fn jsonl_path_for(
    config_dir: &std::path::Path,
    cwd: &std::path::Path,
    session_id: &str,
) -> std::path::PathBuf {
    let sanitized =
        forge_userdata::catalog::scan::project_key_for_directory(Some(&cwd.to_string_lossy()));
    let project_dir = forge_sdk::projects_dir_for(config_dir).join(&sanitized);
    fs::create_dir_all(&project_dir).expect("project dir");
    project_dir.join(format!("{session_id}.jsonl"))
}

/// Init a repo at `root` and add the thread's worktree at
/// `<root>/.claude/worktrees/<label>`, so the connected-time worktree
/// check reads a tree git can reuse. The caller names the worktree path
/// itself, as the spawn does.
fn init_thread_worktree(root: &std::path::Path, label: &str) {
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed in {root:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "commit.gpgsign", "false"]);
    fs::write(root.join("README.md"), "seed").expect("write seed");
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
    let worktree = root.join(".claude").join("worktrees").join(label);
    fs::create_dir_all(worktree.parent().expect("worktrees dir")).expect("mkdir worktrees");
    let branch = format!("worktree-{label}");
    let path = worktree.to_string_lossy().into_owned();
    git(&["worktree", "add", "-q", "-b", &branch, &path]);
}

/// JSONL exists from the start: tag_session_with_retry succeeds on
/// the first attempt and appends a tag row.
#[tokio::test]
async fn succeeds_immediately_when_jsonl_exists() {
    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    let session_id = "550e8400-e29b-41d4-a716-446655440001";
    let path = jsonl_path_for(cfg.path(), cwd.path(), session_id);
    fs::write(&path, "").expect("seed jsonl");

    let result = tag_session_with_retry(
        cfg.path(),
        session_id,
        "forge:thread:smoke",
        "Default/forge",
        &cwd.path().to_string_lossy(),
        5,
        Duration::from_millis(10),
    )
    .await;
    assert!(result.is_ok(), "tag should succeed: {result:?}");
    let body = fs::read_to_string(&path).expect("read");
    assert!(body.contains("\"tag\":\"forge:thread:smoke\""), "tag row appended: {body:?}");
}

/// JSONL appears after a few attempts: retry loop wins. Spawns the
/// retry, sleeps long enough for it to hit `NotFound` once or twice,
/// then creates the file and observes a successful tag.
#[tokio::test]
async fn retries_until_jsonl_appears() {
    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    let session_id = "550e8400-e29b-41d4-a716-446655440002";
    let path = jsonl_path_for(cfg.path(), cwd.path(), session_id);
    // File doesn't exist yet; create it after a brief delay.
    let path_clone = path.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        fs::write(&path_clone, "").expect("create jsonl");
    });

    let result = tag_session_with_retry(
        cfg.path(),
        session_id,
        "forge:thread:smoke",
        "Default/forge",
        &cwd.path().to_string_lossy(),
        30,
        Duration::from_millis(50),
    )
    .await;
    assert!(result.is_ok(), "retry should win: {result:?}");
    let body = fs::read_to_string(&path).expect("read");
    assert!(body.contains("\"tag\":\"forge:thread:smoke\""), "tag row appended: {body:?}");
}

/// JSONL never appears: retry exhausts and surfaces NotFound.
#[tokio::test]
async fn gives_up_after_max_attempts() {
    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    let session_id = "550e8400-e29b-41d4-a716-446655440003";
    let _path = jsonl_path_for(cfg.path(), cwd.path(), session_id);
    // Don't create the JSONL.

    let result = tag_session_with_retry(
        cfg.path(),
        session_id,
        "forge:thread:smoke",
        "Default/forge",
        &cwd.path().to_string_lossy(),
        3,
        Duration::from_millis(10),
    )
    .await;
    match result {
        Err(forge_sdk::Error::Io(io_err)) => {
            assert_eq!(io_err.kind(), std::io::ErrorKind::NotFound);
        }
        other => panic!("expected Io(NotFound), got {other:?}"),
    }
}

/// Invalid UUID is a non-NotFound error: must propagate immediately
/// without retrying.
#[tokio::test]
async fn invalid_uuid_propagates_without_retry() {
    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    let start = std::time::Instant::now();
    let result = tag_session_with_retry(
        cfg.path(),
        "not-a-valid-uuid",
        "forge:thread:smoke",
        "Default/forge",
        &cwd.path().to_string_lossy(),
        30,
        Duration::from_millis(500),
    )
    .await;
    let elapsed = start.elapsed();
    assert!(matches!(result, Err(forge_sdk::Error::MessageParse { .. })));
    // Should NOT have slept through 30 * 500ms = 15s of retries.
    assert!(elapsed < Duration::from_secs(1), "non-NotFound errors must skip retry: {elapsed:?}");
}

/// A `Spawning` thread entry keyed by the slot its spawn names -
/// the triple the tag path looks the entry up by. The slot does not
/// move across `/new`, so a re-keyed thread keeps the one it was
/// spawned under.
fn fake_spawning_entry(
    label: &str,
    session_key: &SessionSlot,
    needs_tag: bool,
) -> crate::threads::ThreadEntry {
    crate::threads::ThreadEntry {
        label: label.into(),
        charter: "test".into(),
        slot: session_key.clone(),
        session_id: None,
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status: forge_primitives::ThreadLiveness::Spawning,
        spawned_at: std::time::SystemTime::UNIX_EPOCH,
        spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
        needs_tag,
        is_git_repo_at_spawn: false,
        cwd: None,
        diagnostic: None,
        kick: None,
    }
}

/// `apply_thread_tag_or_rollback_with_config_dir`: when the JSONL
/// never appears, the retry exhausts with NotFound, but the thread
/// stays in `live_threads` (NO rollback), transitions to Running,
/// and `needs_tag` remains true so the opportunistic retry on the
/// first turn can try again. A single `StatusChanged` event fires.
///
/// The durable row stays too, and it is the store that makes that
/// assertion mean something: the thread is live and Running, so a
/// delete reaching this arm would drop the only handle on a thread
/// nothing has rolled back.
#[tokio::test]
async fn notfound_keeps_thread_with_needs_tag_flag() {
    let (workspace, mut rx) = Workspace::testing_stub();
    workspace.seed_test_project("forge", "/tmp/notfound-tag-keeps");
    let db_dir = tempdir().expect("db tempdir");
    workspace.install_db_for_test(
        crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
    );
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some("/tmp/notfound-tag-keeps"),
    ));
    let session_id = "550e8400-e29b-41d4-a716-446655440010";
    let session_key = SessionSlot::thread("TestOrg", "forge", "idle");
    let entry = fake_spawning_entry("idle", &session_key, true);
    let spawn_nonce = entry.spawn_nonce;
    workspace.insert_live_thread(&project_key, entry);
    workspace
        .record_thread_row(
            &project_key,
            "idle",
            session_id,
            "charter",
            Some("kick"),
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        )
        .expect("seed the row this arm must keep");

    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    // Do NOT create the JSONL: tag_session will see NotFound every
    // attempt and the retry will exhaust.
    let _path = jsonl_path_for(cfg.path(), cwd.path(), session_id);

    // A tight retry budget keeps the detached task fast without
    // bypassing the wrapper: this test verifies the wrapper's
    // classification + transition logic, so it must go through the
    // spawn the production path uses.
    let retry_budget = ThreadTagRetryBudget { max_attempts: 3, delay: Duration::from_millis(10) };
    workspace.apply_thread_tag_or_rollback_with_budget(
        &session_key,
        session_id,
        spawn_nonce,
        &project_key,
        "idle",
        cwd.path(),
        ThreadTagFacts { needs_tag: true, minted_row: true },
        cfg.path(),
        retry_budget,
        None,
    );

    // The detached task sleeps once per attempt - after the last one
    // too - before it can classify the exhaustion, so the wait
    // derives from the budget handed to it above plus a stall
    // allowance a loaded machine cannot eat.
    let task_budget = retry_budget.delay * retry_budget.max_attempts;
    let status_changed = tokio::time::timeout(task_budget * 10 + Duration::from_secs(5), async {
        loop {
            match rx.recv().await.map(|frame| std::sync::Arc::unwrap_or_clone(frame.update)) {
                Some(SessionUpdate::ThreadStatusChanged { action, status, .. }) => {
                    if matches!(action, crate::protocol::ThreadStatusAction::StatusChanged) {
                        return Some(status);
                    }
                    if matches!(action, crate::protocol::ThreadStatusAction::Removed) {
                        return None;
                    }
                }
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await
    .expect("timed out waiting for StatusChanged");

    let status = status_changed.expect("expected StatusChanged, not Removed (rollback)");
    assert_eq!(status.label, "idle");
    assert!(matches!(status.status, forge_primitives::ThreadLiveness::Running));

    // Threadentry should remain in live_threads with needs_tag=true.
    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1, "thread must NOT have been rolled back");
    assert_eq!(entries[0].label, "idle");
    assert!(entries[0].needs_tag, "needs_tag stays true so opportunistic retry can fire");
    assert!(matches!(entries[0].status, forge_primitives::ThreadLiveness::Running));
    assert!(
        !workspace.thread_rows_for_project(&project_key).is_empty(),
        "the durable row stays: nothing was rolled back, and the row is what re-spawns this \
             thread after a restart",
    );
}

/// Drive the connect-time worktree check for a thread whose session is
/// pooled behind the row, and answer the row's status, its reason, and
/// whether the pool, sender and domain were released with the failure.
fn connect_worktree_check(
    cwd: &std::path::Path,
) -> (forge_primitives::ThreadLiveness, Option<String>, bool) {
    let (workspace, _updates) = Workspace::testing_stub();
    workspace.seed_test_project("proj-x", "/tmp/proj-x");
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some("/tmp/proj-x"),
    ));
    let session_key = SessionSlot::thread("TestOrg", "proj-x", "builder");
    workspace.insert_live_thread(
        &project_key,
        crate::threads::ThreadEntry {
            label: "builder".to_owned(),
            charter: "charter".to_owned(),
            slot: session_key.clone(),
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: forge_primitives::ThreadLiveness::Spawning,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("TestOrg", "proj-x"),
            needs_tag: true,
            is_git_repo_at_spawn: true,
            cwd: Some(cwd.to_path_buf()),
            diagnostic: None,
            kick: None,
        },
    );
    // The session the row is about, so the release the failure owes can
    // be seen: a Failed row must leave none behind.
    let (handle, _commands) = Workspace::testing_stub_handle();
    let handle = Arc::new(handle);
    workspace.pool.lock().insert(
        session_key.clone(),
        crate::workspace::PooledAgent {
            handle: Arc::clone(&handle),
            account: forge_gateway::AccountKey("acct-a".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "builder-session".to_owned(),
        },
    );
    let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    workspace.command_senders.lock().insert(session_key.clone(), cmd_tx);
    workspace.register_domain_session(session_key.clone(), Some(Arc::clone(&handle)));

    let failed = workspace.fail_thread_without_worktree(&session_key);
    assert!(failed, "the connect check refuses a git thread without a usable worktree");
    let entry = workspace
        .list_live_threads(&project_key)
        .into_iter()
        .find(|entry| entry.label == "builder")
        .expect("the entry stays as the visible failure");
    let released = !workspace.session_is_pooled(&session_key)
        && !workspace.command_senders.lock().contains_key(&session_key)
        && !workspace.domain_handles.lock().contains_key(&session_key);
    (entry.status, entry.diagnostic, released)
}

/// A thread whose worktree went missing between its creation and its
/// first connect reads Failed with the reason, not Running, and the
/// session behind it is released (#1593).
#[test]
fn a_thread_whose_worktree_is_gone_by_connect_reads_failed() {
    let cwd = tempdir().expect("cwd");
    let (status, diagnostic, released) = connect_worktree_check(cwd.path());

    assert_eq!(
        status,
        forge_primitives::ThreadLiveness::Failed,
        "a thread with no worktree must not read live",
    );
    let diagnostic = diagnostic.expect("the row carries the reason");
    assert!(
        diagnostic.contains("worktree") && diagnostic.contains("gone"),
        "the reason names what went missing: {diagnostic}",
    );
    assert!(released, "a Failed row leaves no pooled session behind");
}

/// The same check for a tree that is there but is not a git worktree git
/// can reuse: the branch the tag-write also reads, and the reason says
/// so rather than that the directory is gone (#1593).
#[test]
fn a_thread_whose_worktree_is_not_a_git_worktree_reads_failed() {
    let cwd = tempdir().expect("cwd");
    let worktree = cwd.path().join(".claude/worktrees/builder");
    fs::create_dir_all(&worktree).expect("the worktree dir stands");
    let (status, diagnostic, released) = connect_worktree_check(cwd.path());

    assert_eq!(status, forge_primitives::ThreadLiveness::Failed);
    let diagnostic = diagnostic.expect("the row carries the reason");
    assert!(
        diagnostic.contains("not a git worktree"),
        "the reason names the unusable tree: {diagnostic}",
    );
    assert!(released, "a Failed row leaves no pooled session behind");
}

/// **A failed thread stays in the persisted-row listing.** The agents
/// surface draws its thread rows from these labels; a gone worktree
/// fails the start probe, and dropping the row there would hide both
/// the failure and its reason (#1593).
#[test]
fn a_failed_thread_with_a_gone_worktree_stays_in_the_listing() {
    let (workspace, _updates) = Workspace::testing_stub();
    let root = tempdir().expect("root");
    let path = root.path().to_string_lossy().into_owned();
    workspace.seed_test_project("proj-x", &path);
    let project_key =
        ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some(&path)));
    let db_dir = tempdir().expect("db tempdir");
    workspace.install_db_for_test(
        crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
    );
    workspace
        .record_thread_row(
            &project_key,
            "builder",
            "builder-session",
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: true, cwd: None },
            None,
            None,
        )
        .expect("seed the thread's row");
    let session_key = SessionSlot::thread("TestOrg", "proj-x", "builder");
    workspace.insert_live_thread(
        &project_key,
        crate::threads::ThreadEntry {
            label: "builder".to_owned(),
            charter: "charter".to_owned(),
            slot: session_key.clone(),
            session_id: Some(forge_primitives::SessionId::new("builder-session")),
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: forge_primitives::ThreadLiveness::Spawning,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("TestOrg", "proj-x"),
            needs_tag: true,
            is_git_repo_at_spawn: true,
            cwd: Some(root.path().to_path_buf()),
            diagnostic: None,
            kick: None,
        },
    );

    assert!(workspace.fail_thread_without_worktree(&session_key));
    assert!(
        workspace
            .thread_labels_by_project()
            .get(&project_key)
            .is_some_and(|labels| labels.iter().any(|label| label == "builder")),
        "the failed row stays listed, so its reason is drawable",
    );
}

/// Drive a non-NotFound tag failure over a seeded row and live thread,
/// and return the row that survived it. `needs_tag` and `minted_row`
/// are the two facts the rollback decides the row on; the malformed
/// session id is the failure, since no amount of waiting puts a JSONL
/// on disk that makes that write succeed.
async fn non_notfound_rollback_leftover_row(
    needs_tag: bool,
    minted_row: bool,
) -> Option<crate::store::sessions::SessionRecord> {
    let (workspace, mut rx) = Workspace::testing_stub();
    workspace.seed_test_project("proj-x", "/tmp/proj-x");
    let db_dir = tempdir().expect("db tempdir");
    workspace.install_db_for_test(
        crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
    );
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some("/tmp/proj-x"),
    ));
    let session_key = SessionSlot::thread("TestOrg", "proj-x", "crashed");
    let mut entry = fake_spawning_entry("crashed", &session_key, needs_tag);
    entry.session_id = Some(forge_primitives::SessionId::new("not-a-uuid"));
    let spawn_nonce = entry.spawn_nonce;
    workspace.insert_live_thread(&project_key, entry);
    workspace
        .record_thread_row(
            &project_key,
            "crashed",
            "crashed-uuid",
            "charter",
            Some("kick"),
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        )
        .expect("seed the row the rollback judges");

    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    workspace.apply_thread_tag_or_rollback_with_config_dir(
        &session_key,
        "not-a-uuid",
        spawn_nonce,
        &project_key,
        "crashed",
        &cwd.path().to_string_lossy(),
        false,
        ThreadTagFacts { needs_tag, minted_row },
        cfg.path(),
        None,
    );

    loop {
        let frame = rx.recv().await.expect("the rollback emits an update");
        if let SessionUpdate::ThreadStatusChanged { action, status, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
            && action == crate::protocol::ThreadStatusAction::Removed
        {
            assert_eq!(status.label, "crashed", "the rolled-back thread is the one removed");
            break;
        }
    }
    assert!(
        workspace.list_live_threads(&project_key).is_empty(),
        "the rollback removes the live entry whatever becomes of the row",
    );

    let db = workspace.db.lock();
    crate::store::sessions::get(db.as_ref().expect("db"), "TestOrg", "proj-x", "crashed")
        .expect("read the row the rollback left")
}

/// The non-NotFound rollback discards a spawn that minted its own row,
/// so the row goes with it: left behind, it is a row with no live
/// thread- which `agents__despawn` cannot clear - and the next boot
/// re-spawns the thread this arm just rolled back (#1142).
#[tokio::test]
async fn a_non_notfound_tag_failure_rolls_back_the_row_with_the_thread() {
    assert!(
        non_notfound_rollback_leftover_row(true, true).await.is_none(),
        "a spawn that wrote the row takes it with it",
    );
}

/// A resume and a boot re-spawn are handed a row that pre-existed and
/// holds the thread's charter, kick and the id being resumed. Taking
/// it away loses a thread that only failed to write a JSONL tag, and
/// leaves nothing to resume it from.
#[tokio::test]
async fn a_non_notfound_tag_failure_keeps_a_row_this_spawn_did_not_mint() {
    assert_eq!(
        non_notfound_rollback_leftover_row(true, false).await.and_then(|row| row.charter),
        Some("charter".to_owned()),
        "a row this spawn did not write is not this spawn's to delete",
    );
}

/// The arm also fires on every `/new` re-tag, over a row whose thread
/// has already been tagged on disk. That row belongs to the thread,
/// not to the connection that failed to re-tag it.
#[tokio::test]
async fn a_non_notfound_tag_failure_keeps_a_row_the_thread_already_holds() {
    assert_eq!(
        non_notfound_rollback_leftover_row(false, true).await.and_then(|row| row.charter),
        Some("charter".to_owned()),
        "a thread already tagged on disk keeps its row when a later tag write fails",
    );
}

/// A non-NotFound tag failure over a spawn that superseded a `Failed`
/// tombstone restores the tombstone: the thread never established itself,
/// so the registry reads as it did before the spawn, with the tombstone's
/// own diagnostic and the spawn's entry gone.
#[tokio::test]
async fn a_non_notfound_tag_failure_restores_the_superseded_failed_tombstone() {
    let (workspace, mut rx) = Workspace::testing_stub();
    workspace.seed_test_project("forge", "/tmp/tag-rollback-tombstone");
    let project_key = workspace.project_key_for_name("forge").expect("seeded project");
    let session_key = SessionSlot::thread("TestOrg", "forge", "crashed");
    let mut failed = fake_spawning_entry("crashed", &session_key, false);
    failed.status = forge_primitives::ThreadLiveness::Failed;
    failed.diagnostic = Some("earlier spawn failed".to_owned());
    failed.session_id = Some(forge_primitives::SessionId::new("earlier-session"));
    workspace.insert_live_thread(&project_key, failed);
    let mut fresh = fake_spawning_entry("crashed", &session_key, true);
    fresh.session_id = Some(forge_primitives::SessionId::new("not-a-uuid"));
    let spawn_nonce = fresh.spawn_nonce;
    workspace
        .insert_live_thread_if_label_absent(&project_key, fresh, None)
        .expect("the Failed tombstone does not hold the label");

    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    workspace.apply_thread_tag_or_rollback_with_config_dir(
        &session_key,
        "not-a-uuid",
        spawn_nonce,
        &project_key,
        "crashed",
        &cwd.path().to_string_lossy(),
        false,
        ThreadTagFacts { needs_tag: true, minted_row: false },
        cfg.path(),
        None,
    );

    loop {
        let frame = rx.recv().await.expect("the rollback emits an update");
        if let SessionUpdate::ThreadStatusChanged { action, status, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
            && action == crate::protocol::ThreadStatusAction::Removed
        {
            assert_eq!(status.label, "crashed", "the rolled-back thread is the one removed");
            break;
        }
    }
    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1, "the superseded Failed tombstone is back alone");
    assert_eq!(entries[0].status, forge_primitives::ThreadLiveness::Failed);
    assert_eq!(entries[0].diagnostic.as_deref(), Some("earlier spawn failed"));
    assert_eq!(
        entries[0].session_id.as_ref().map(forge_primitives::SessionId::as_str),
        Some("earlier-session"),
        "the restored entry is the superseded tombstone, not the failed spawn's",
    );
    assert!(
        workspace.take_superseded_tombstones(&session_key, spawn_nonce).is_empty(),
        "the rollback takes the recorded tombstone once",
    );
}

/// The tag-write rollback releases only the captured spawn's pooled
/// session: when a newer occupant's session is pooled at the slot, the
/// rollback leaves that pooled entry alone.
#[tokio::test]
async fn a_tag_rollback_leaves_a_newer_occupants_pooled_session_alone() {
    let (workspace, mut rx) = Workspace::testing_stub();
    workspace.seed_test_project("forge", "/tmp/tag-rollback-newer-pooled");
    let project_key = workspace.project_key_for_name("forge").expect("seeded project");
    let slot = SessionSlot::thread("TestOrg", "forge", "crashed");
    let mut fresh = fake_spawning_entry("crashed", &slot, true);
    fresh.session_id = Some(forge_primitives::SessionId::new("not-a-uuid"));
    let spawn_nonce = fresh.spawn_nonce;
    workspace.insert_live_thread(&project_key, fresh);

    let (old_handle, _old_commands) = Workspace::testing_stub_handle();
    let old_handle = Arc::new(old_handle);
    let (newer_handle, _newer_commands) = Workspace::testing_stub_handle();
    workspace.pool.lock().insert(
        slot.clone(),
        crate::workspace::PooledAgent {
            handle: Arc::new(newer_handle),
            account: forge_gateway::AccountKey("Stargate".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "newer-occupant-session".to_owned(),
        },
    );
    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    workspace.apply_thread_tag_or_rollback_with_config_dir(
        &slot,
        "not-a-uuid",
        spawn_nonce,
        &project_key,
        "crashed",
        &cwd.path().to_string_lossy(),
        false,
        ThreadTagFacts { needs_tag: true, minted_row: false },
        cfg.path(),
        Some(old_handle),
    );

    loop {
        let frame = rx.recv().await.expect("the rollback emits an update");
        if let SessionUpdate::ThreadStatusChanged { action, status, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
            && action == crate::protocol::ThreadStatusAction::Removed
        {
            assert_eq!(status.label, "crashed", "the rolled-back spawn is the one removed");
            break;
        }
    }
    {
        let pooled = workspace.pool.lock();
        let entry = pooled.get(&slot).expect("the newer occupant's pooled session is not released");
        assert_eq!(entry.session_id, "newer-occupant-session");
    }
    assert!(
        workspace.list_live_threads(&project_key).is_empty(),
        "the rolled-back spawn's own entry is gone",
    );
}

/// `apply_thread_tag_or_rollback_with_config_dir`: when the JSONL
/// exists from the start, the retry succeeds on the first attempt,
/// the thread transitions to Running, and `needs_tag` is cleared.
#[tokio::test]
async fn jsonl_present_clears_needs_tag() {
    let (workspace, mut rx) = Workspace::testing_stub();
    // The tag row names its project, so the fixture needs one
    // configured.
    workspace.seed_test_project("forge", "/tmp/forge");
    let project_key = workspace.project_key_for_name("forge").expect("seeded project");
    let session_id = "550e8400-e29b-41d4-a716-446655440011";
    let session_key = SessionSlot::thread("TestOrg", "forge", "prompt-driven");
    let entry = fake_spawning_entry("prompt-driven", &session_key, true);
    let spawn_nonce = entry.spawn_nonce;
    workspace.insert_live_thread(&project_key, entry);

    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    let path = jsonl_path_for(cfg.path(), cwd.path(), session_id);
    fs::write(&path, "").expect("seed jsonl");

    workspace.apply_thread_tag_or_rollback_with_config_dir(
        &session_key,
        session_id,
        spawn_nonce,
        &project_key,
        "prompt-driven",
        &cwd.path().to_string_lossy(),
        false,
        ThreadTagFacts { needs_tag: true, minted_row: true },
        cfg.path(),
        None,
    );

    // Wait for the StatusChanged emit.
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = rx.recv().await {
            if let SessionUpdate::ThreadStatusChanged { action, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && matches!(action, crate::protocol::ThreadStatusAction::StatusChanged)
            {
                break;
            }
        }
    })
    .await
    .expect("StatusChanged emit within budget");

    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].needs_tag, "needs_tag cleared on successful tag-write");
    assert!(matches!(entries[0].status, forge_primitives::ThreadLiveness::Running));
    let body = fs::read_to_string(&path).expect("read jsonl");
    assert!(body.contains("\"tag\":\"forge:thread:prompt-driven\""));
}

/// `retry_thread_tag_opportunistic_with_config_dir` on a thread
/// whose `needs_tag` is true: when the JSONL is present, the
/// retry succeeds, the flag is cleared, and a single
/// `StatusChanged` event fires.
#[tokio::test]
async fn opportunistic_retry_clears_flag_when_jsonl_appears() {
    let (workspace, mut rx) = Workspace::testing_stub();
    // The tag row names its project, so the fixture needs one
    // configured.
    workspace.seed_test_project("forge", "/tmp/forge");
    let project_key = workspace.project_key_for_name("forge").expect("seeded project");
    let session_id = "550e8400-e29b-41d4-a716-446655440012";
    let session_key = SessionSlot::thread("TestOrg", "forge", "idle");
    // Pre-state: thread is Running but needs_tag=true (it landed
    // here via the deferred-NotFound branch earlier).
    let mut entry = fake_spawning_entry("idle", &session_key, true);
    entry.status = forge_primitives::ThreadLiveness::Running;
    workspace.insert_live_thread(&project_key, entry);

    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    let path = jsonl_path_for(cfg.path(), cwd.path(), session_id);
    fs::write(&path, "").expect("seed jsonl (claude has now written one)");

    workspace.retry_thread_tag_opportunistic_with_config_dir(
        &project_key,
        &session_key,
        session_id,
        "idle",
        &cwd.path().to_string_lossy(),
        false,
        cfg.path(),
    );

    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = rx.recv().await {
            if let SessionUpdate::ThreadStatusChanged { action, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && matches!(action, crate::protocol::ThreadStatusAction::StatusChanged)
            {
                break;
            }
        }
    })
    .await
    .expect("StatusChanged within budget");

    let entries = workspace.list_live_threads(&project_key);
    assert!(!entries[0].needs_tag, "needs_tag cleared on opportunistic retry success");
    let body = fs::read_to_string(&path).expect("read jsonl");
    assert!(body.contains("\"tag\":\"forge:thread:idle\""));
}

/// #166 regression: when a thread session hits /new, the new
/// session_id needs its own tag row written to its JSONL.
/// `session_task::translate_event` now calls
/// `apply_thread_tag_or_rollback` on EVERY Connected (not just
/// the first), so the post-/new JSONL gets tagged in lockstep
/// with the entry's session_key migration. Without this, the
/// post-/new transcript carries no `forge:thread` tag, so the boot
/// scan lists it as one of the project's own sessions.
///
/// Workspace-level test: simulate the /new flow by calling the
/// tagger twice, swapping the ThreadEntry's occupant between calls.
/// Verify both session_ids' JSONLs land with the tag. The slot does
/// not move across `/new` - only the occupant the entry carries
/// does - so both Connecteds name the one slot.
#[tokio::test]
async fn thread_tag_re_applied_after_new_session_rekey() {
    let (workspace, mut rx) = Workspace::testing_stub();
    // The tag row names its project, so the fixture needs one
    // configured.
    workspace.seed_test_project("forge", "/tmp/forge");
    let project_key = workspace.project_key_for_name("forge").expect("seeded project");

    // Two distinct session_ids: first Connected, then post-/new.
    let session_id_1 = "550e8400-e29b-41d4-a716-446655440021";
    let session_id_2 = "550e8400-e29b-41d4-a716-446655440022";
    let key_1 = SessionSlot::thread("TestOrg", "forge", "reviewer");

    // Seed the ThreadEntry at the slot the thread was spawned
    // under, which `/new` leaves alone.
    let entry = fake_spawning_entry("reviewer", &key_1, true);
    let spawn_nonce = entry.spawn_nonce;
    workspace.insert_live_thread(&project_key, entry);

    let cfg = tempdir().expect("cfg");
    let cwd = tempdir().expect("cwd");
    let path_1 = jsonl_path_for(cfg.path(), cwd.path(), session_id_1);
    fs::write(&path_1, "").expect("seed first jsonl");

    // First Connected: tag the first session's JSONL.
    workspace.apply_thread_tag_or_rollback_with_config_dir(
        &key_1,
        session_id_1,
        spawn_nonce,
        &project_key,
        "reviewer",
        &cwd.path().to_string_lossy(),
        false,
        ThreadTagFacts { needs_tag: true, minted_row: true },
        cfg.path(),
        None,
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = rx.recv().await {
            if let SessionUpdate::ThreadStatusChanged { action, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && matches!(action, crate::protocol::ThreadStatusAction::StatusChanged)
            {
                break;
            }
        }
    })
    .await
    .expect("first StatusChanged within budget");
    let body_1 = fs::read_to_string(&path_1).expect("read first jsonl");
    assert!(
        body_1.contains("\"tag\":\"forge:thread:reviewer\""),
        "first Connected tags the first session's JSONL",
    );

    // Simulate `/new`: the slot does not move, only the occupant
    // the registry entry carries does.
    {
        let mut threads = workspace.live_threads.lock();
        for entry in threads.values_mut().flatten() {
            if entry.slot == key_1 {
                entry.session_id = Some(forge_primitives::SessionId::new(session_id_2));
            }
        }
    }

    // Seed the second session's JSONL as if claude wrote it on
    // the first turn after /new.
    let path_2 = jsonl_path_for(cfg.path(), cwd.path(), session_id_2);
    fs::write(&path_2, "").expect("seed second jsonl");

    // Second Connected (the /new flow). Without #166's fix the
    // tagger was never called; with the fix it fires
    // unconditionally on every Connected.
    workspace.apply_thread_tag_or_rollback_with_config_dir(
        &key_1,
        session_id_2,
        spawn_nonce,
        &project_key,
        "reviewer",
        &cwd.path().to_string_lossy(),
        false,
        ThreadTagFacts { needs_tag: true, minted_row: true },
        cfg.path(),
        None,
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = rx.recv().await {
            if let SessionUpdate::ThreadStatusChanged { action, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && matches!(action, crate::protocol::ThreadStatusAction::StatusChanged)
            {
                break;
            }
        }
    })
    .await
    .expect("second StatusChanged within budget");

    let body_2 = fs::read_to_string(&path_2).expect("read second jsonl");
    assert!(
        body_2.contains("\"tag\":\"forge:thread:reviewer\""),
        "second Connected (post-/new) tags the new session's JSONL",
    );

    // The first JSONL keeps its tag - re-tagging writes to the
    // new file, not the old one. This guards against accidental
    // first-JSONL overwrite during the re-tag flow.
    let body_1_after = fs::read_to_string(&path_1).expect("read first jsonl");
    assert!(
        body_1_after.contains("\"tag\":\"forge:thread:reviewer\""),
        "first session's tag survives the /new re-tag flow",
    );
}

/// #184 regression: when a thread is spawned inside a git repo,
/// claude's `--worktree <label>` forks the subprocess into
/// `<repo>/.claude/worktrees/<label>/` and writes the session
/// JSONL under THAT sanitised path, not the repo root. The
/// tag-write path must follow the JSONL there.
///
/// Before the fix, `apply_thread_tag_or_rollback_with_config_dir`
/// passed the repo root to `tag_session_with_retry`, the lookup
/// missed (different sanitised key), all 30 retries hit NotFound,
/// and `needs_tag` stayed true forever. On forge restart the
/// catalog scan found zero tagged thread JSONLs and every thread
/// spawned fresh.
///
/// Test breaks the existing fixture's "write path = lookup path"
/// coupling: cwd argument is the repo root, but the JSONL is
/// seeded at the worktree path's sanitised key.
#[tokio::test]
async fn git_repo_thread_tag_lands_under_worktree_path() {
    let (workspace, mut rx) = Workspace::testing_stub();
    // The tag row names its project, so the fixture needs one
    // configured.
    workspace.seed_test_project("repo", "/tmp/repo");
    let project_key = workspace.project_key_for_name("repo").expect("seeded project");
    let session_id = "550e8400-e29b-41d4-a716-446655440099";
    let session_key = SessionSlot::thread("TestOrg", "repo", "debugger");

    // is_git_repo_at_spawn=true is the production shape that
    // triggers claude's --worktree fork.
    let mut entry = fake_spawning_entry("debugger", &session_key, true);
    entry.is_git_repo_at_spawn = true;
    let spawn_nonce = entry.spawn_nonce;
    workspace.insert_live_thread(&project_key, entry);

    let cfg = tempdir().expect("cfg");
    let repo_root = tempdir().expect("repo");
    init_thread_worktree(repo_root.path(), "debugger");
    // JSONL lives at the WORKTREE path (matches claude's behaviour
    // under --worktree): <repo>/.claude/worktrees/<label>/.
    let worktree_path = repo_root.path().join(".claude/worktrees/debugger");
    let path = jsonl_path_for(cfg.path(), &worktree_path, session_id);
    fs::write(&path, "").expect("seed jsonl at worktree path");

    // Caller passes the repo root (NOT the worktree path), matching
    // how forge sources the cwd from the project view. The wrapper
    // must compute the worktree-derived cwd internally when
    // is_git_repo_at_spawn is true.
    workspace.apply_thread_tag_or_rollback_with_config_dir(
        &session_key,
        session_id,
        spawn_nonce,
        &project_key,
        "debugger",
        &repo_root.path().to_string_lossy(),
        true,
        ThreadTagFacts { needs_tag: true, minted_row: true },
        cfg.path(),
        None,
    );

    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = rx.recv().await {
            if let SessionUpdate::ThreadStatusChanged { action, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && matches!(action, crate::protocol::ThreadStatusAction::StatusChanged)
            {
                break;
            }
        }
    })
    .await
    .expect("StatusChanged within budget");

    let entries = workspace.list_live_threads(&project_key);
    assert_eq!(entries.len(), 1, "thread stays in live_threads after successful tag");
    assert!(
        !entries[0].needs_tag,
        "needs_tag cleared, tag-write found the JSONL at the worktree path"
    );
    let body = fs::read_to_string(&path).expect("read jsonl at worktree path");
    assert!(
        body.contains("\"tag\":\"forge:thread:debugger\""),
        "tag row appended at the worktree-derived JSONL: {body:?}"
    );
}

/// #184 regression for the opportunistic-retry path: the
/// first-turn retry from `handle_deliver_thread_prompt` also
/// needs to address the worktree-derived JSONL for git-repo
/// threads. Sibling to `git_repo_thread_tag_lands_under_worktree_path`
/// Same setup as the apply path, different entry point.
#[tokio::test]
async fn git_repo_thread_opportunistic_retry_uses_worktree_path() {
    let (workspace, mut rx) = Workspace::testing_stub();
    // The tag row names its project, so the fixture needs one
    // configured.
    workspace.seed_test_project("repo", "/tmp/repo");
    let project_key = workspace.project_key_for_name("repo").expect("seeded project");
    let session_id = "550e8400-e29b-41d4-a716-446655440100";
    let session_key = SessionSlot::thread("TestOrg", "repo", "debugger");

    // Pre-state: thread is Running (the apply_* path already ran
    // and exhausted into DeferredNotFound). is_git_repo_at_spawn=true.
    let mut entry = fake_spawning_entry("debugger", &session_key, true);
    entry.status = forge_primitives::ThreadLiveness::Running;
    entry.is_git_repo_at_spawn = true;
    workspace.insert_live_thread(&project_key, entry);

    let cfg = tempdir().expect("cfg");
    let repo_root = tempdir().expect("repo");
    let worktree_path = repo_root.path().join(".claude/worktrees/debugger");
    let path = jsonl_path_for(cfg.path(), &worktree_path, session_id);
    fs::write(&path, "").expect("seed jsonl at worktree path (claude has now written)");

    workspace.retry_thread_tag_opportunistic_with_config_dir(
        &project_key,
        &session_key,
        session_id,
        "debugger",
        &repo_root.path().to_string_lossy(),
        true,
        cfg.path(),
    );

    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = rx.recv().await {
            if let SessionUpdate::ThreadStatusChanged { action, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && matches!(action, crate::protocol::ThreadStatusAction::StatusChanged)
            {
                break;
            }
        }
    })
    .await
    .expect("StatusChanged within budget");

    let entries = workspace.list_live_threads(&project_key);
    assert!(
        !entries[0].needs_tag,
        "opportunistic retry found the worktree-path JSONL; needs_tag cleared"
    );
    let body = fs::read_to_string(&path).expect("read jsonl at worktree path");
    assert!(
        body.contains("\"tag\":\"forge:thread:debugger\""),
        "tag row appended at worktree path: {body:?}"
    );
}
