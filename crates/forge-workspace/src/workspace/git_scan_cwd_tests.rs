use super::*;
use crate::threads::ThreadEntry;
use forge_primitives::ThreadLiveness;
use forge_primitives::document::DocumentHandOffEnding;
use std::time::SystemTime;

fn thread_entry(label: &str, session_key: &SessionSlot, is_git: bool) -> ThreadEntry {
    ThreadEntry {
        label: label.into(),
        charter: "test charter".into(),
        slot: session_key.clone(),
        session_id: None,
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status: ThreadLiveness::Running,
        spawned_at: SystemTime::UNIX_EPOCH,
        spawned_by: SessionSlot::from_str_for_test("orchestrator-uuid"),
        needs_tag: false,
        is_git_repo_at_spawn: is_git,
        cwd: None,
        diagnostic: None,
        kick: None,
    }
}

/// Seed a project + a thread for it. Returns the project_root
/// path the project_key derives from, and the thread's session
/// key for the caller to drive `git_scan_cwd_for_session`.
fn seed_project_and_thread(
    ws: &Arc<Workspace>,
    project_name: &str,
    project_root: &str,
    thread_label: &str,
    thread_session: &str,
    is_git: bool,
) -> (std::path::PathBuf, SessionSlot) {
    ws.seed_test_project(project_name, project_root);
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(project_root),
    ));
    let session_key = SessionSlot::from_str_for_test(thread_session);
    ws.insert_live_thread(&project_key, thread_entry(thread_label, &session_key, is_git));
    (std::path::PathBuf::from(project_root), session_key)
}

#[test]
fn git_scan_cwd_resolves_worktree_when_cwd_raw_is_project_root() {
    // Fresh-spawn path: `cwd_raw` is the project root (the value
    // claude sends in `AgentEvent::Connected.cwd` before it
    // chdirs into the worktree). The function must compose
    // `<project_root>/.claude/worktrees/<label>` for git threads.
    let (ws, _rx) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "forge",
        "/tmp/test-forge-fresh",
        "implementer",
        "thread-uuid-fresh",
        true,
    );
    let resolved = ws.git_scan_cwd_for_session(&session_key, &project_root);
    assert_eq!(
        resolved,
        project_root.join(".claude/worktrees").join("implementer"),
        "fresh-spawn cwd_raw must resolve to the worktree path"
    );
}

#[test]
fn git_scan_cwd_resolves_worktree_when_cwd_raw_is_already_worktree_path() {
    // Resumed-thread path: `cwd_raw` is already
    // `<project_root>/.claude/worktrees/<label>` because the
    // catalog row was written after claude chdir'd. Old behavior
    // composed `thread_tag_dir(cwd_raw, label, true)` and doubled
    // the suffix - new behavior anchors on the project_key, so
    // both inputs converge on the same final path.
    let (ws, _rx) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "forge",
        "/tmp/test-forge-resume",
        "implementer",
        "thread-uuid-resume",
        true,
    );
    let already_worktree = project_root.join(".claude/worktrees").join("implementer");
    let resolved = ws.git_scan_cwd_for_session(&session_key, &already_worktree);
    assert_eq!(resolved, already_worktree, "resume cwd_raw must NOT double the worktree suffix");
}

#[test]
fn git_scan_cwd_returns_cwd_unchanged_for_orchestrator_session() {
    // Non-thread sessions take the fall-through branch and the
    // raw cwd survives unchanged. No `live_threads` entry exists
    // for the orchestrator.
    let (ws, _rx) = Workspace::testing_stub();
    ws.seed_test_project("forge", "/tmp/test-forge-orchestrator");
    let orchestrator_key = SessionSlot::from_str_for_test("orchestrator-uuid");
    let orchestrator_cwd = std::path::PathBuf::from("/tmp/test-forge-orchestrator");
    let resolved = ws.git_scan_cwd_for_session(&orchestrator_key, &orchestrator_cwd);
    assert_eq!(resolved, orchestrator_cwd, "orchestrator sessions must get cwd_raw unchanged");
}

#[test]
fn git_scan_cwd_returns_cwd_unchanged_for_non_git_thread() {
    // Non-git threads don't have a worktree fork; they run in
    // the project root itself. Returning cwd_raw unchanged
    // matches the pre-fix behavior for this case.
    let (ws, _rx) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "forge",
        "/tmp/test-forge-nongit",
        "researcher",
        "thread-uuid-nongit",
        false,
    );
    let resolved = ws.git_scan_cwd_for_session(&session_key, &project_root);
    assert_eq!(resolved, project_root, "non-git thread must use cwd_raw unchanged");
}

// ---------------------------------------------------------------
// #245 Layer B: resume_cwd_for_slot falls back to the owning
// thread's project_root when the catalog has no recorded cwd.
// Without this, claude --resume inherits the forge binary's
// process cwd and derives the JSONL location against the wrong
// git root (the bug documented in #245).
// ---------------------------------------------------------------

#[test]
fn resume_cwd_for_slot_returns_worktree_for_git_thread_with_no_catalog_cwd() {
    // Git-repo thread(the data-modules babysitter / librarian
    // case from #245). Layer B composes the thread's worktree
    // path so claude resolves the JSONL on the first try -
    // passing just the project root would make claude look under
    // the wrong sanitised dir and surface "No conversation
    // found".
    let (ws, _rx) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "data-modules",
        "/tmp/test-data-modules",
        "babysitter",
        "thread-uuid-hub",
        true,
    );
    let resolved = ws.resume_cwd_for_slot(&session_key);
    assert_eq!(
        resolved,
        project_root.join(".claude/worktrees/babysitter").to_string_lossy(),
        "git-repo thread resume cwd must compose the worktree path via thread_tag_dir",
    );
}

#[test]
fn resume_cwd_for_slot_returns_project_root_for_non_git_thread() {
    // Non-git project: thread_tag_dir leaves the path as the
    // project root, so the fallback returns the root verbatim.
    let (ws, _rx) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "non-git-proj",
        "/tmp/test-non-git",
        "implementer",
        "thread-uuid-non-git",
        false,
    );
    let resolved = ws.resume_cwd_for_slot(&session_key);
    assert_eq!(
        resolved,
        project_root.to_string_lossy(),
        "non-git thread resume cwd must equal the project root (no worktree subdir)",
    );
}

#[test]
fn resume_cwd_for_slot_returns_empty_for_unknown_session() {
    // Non-thread, non-catalog session - the function returns
    // empty string and lets the bridge surface ConnectionFailed
    // (current behaviour for genuinely-orphan sessions).
    let (ws, _rx) = Workspace::testing_stub();
    let unknown = SessionSlot::from_str_for_test("not-a-known-session");
    assert_eq!(ws.resume_cwd_for_slot(&unknown), "");
}

#[test]
fn cwd_for_session_resolves_a_git_thread_with_no_catalog_row() {
    // The catalog holds no thread rows at all (the boot scan hides
    // thread-tagged sessions; the Connected handler skips the
    // mirror for threads), so every thread resolves through the
    // registry - not just a resume.
    let (ws, _rx) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "gateway-backend",
        "/tmp/test-gateway-cwd",
        "pyth-review-fixes",
        "thread-uuid-cwd",
        true,
    );
    assert_eq!(
        ws.cwd_for_session(&session_key).as_deref(),
        project_root.join(".claude/worktrees/pyth-review-fixes").to_str(),
    );
}

/// A thread the spawn pointed at another tree reads back to THAT
/// tree, not the project's: the seat's cwd, the resume cwd and the
/// git scan all compose from the root the spawn resolved. Composing
/// from the project path instead would put the thread's branch, its
/// files and its resumed JSONL under a directory the thread never
/// ran in.
#[test]
fn a_cwd_threads_read_backs_compose_its_own_tree() {
    let (ws, _rx) = Workspace::testing_stub();
    let (_project_root, session_key) = seed_project_and_thread(
        &ws,
        "playground",
        "/tmp/test-playground",
        "nazar-hand",
        "thread-uuid-nazar",
        true,
    );
    let project_key = ws.project_key_for_name("playground").expect("seeded project");
    let root = std::path::PathBuf::from("/tmp/test-nazar");
    let mut entry = thread_entry("nazar-hand", &session_key, true);
    entry.cwd = Some(root.clone());
    ws.remove_latest_thread(&project_key, "nazar-hand");
    ws.insert_live_thread(&project_key, entry);
    let tree = root.join(".claude/worktrees/nazar-hand");

    assert_eq!(
        ws.cwd_for_session(&session_key).as_deref(),
        tree.to_str(),
        "the seat's tree is the thread's own, not the project's",
    );
    assert_eq!(
        ws.git_scan_cwd_for_session(&session_key, std::path::Path::new("/tmp/test-playground")),
        tree,
        "the branch and file counts read the thread's tree",
    );
    assert_eq!(
        ws.resume_cwd_for_slot(&session_key),
        tree.to_string_lossy(),
        "and a resume lands where the JSONL lives",
    );

    // A non-git tree is its own directory, no worktree composed.
    let plain_root = std::path::PathBuf::from("/tmp/test-plain");
    let mut plain = thread_entry("nazar-hand", &session_key, false);
    plain.cwd = Some(plain_root.clone());
    ws.remove_latest_thread(&project_key, "nazar-hand");
    ws.insert_live_thread(&project_key, plain);
    assert_eq!(
        ws.cwd_for_session(&session_key).as_deref(),
        plain_root.to_str(),
        "a non-git thread's own directory is the tree itself",
    );
}

/// The launchpad asks about the ROW's tree, not the project's: a
/// thread pointed at another directory is offered on whether that
/// directory's worktree is there. The project's own worktree stands
/// in this fixture, so a launchpad reading the project path would
/// offer a row the boot wave would skip.
#[test]
fn the_launchpad_asks_about_the_rows_own_tree() {
    let (workspace, _rx) = Workspace::testing_stub();
    let db_dir = tempfile::tempdir().expect("db dir");
    workspace.install_db_for_test(
        crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
    );
    let repo = tempfile::tempdir().expect("git project dir");
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .expect("spawn git");
    assert!(status.success(), "git init");
    workspace.seed_test_project("proj-x", repo.path().to_str().expect("utf8 repo path"));
    let proj_x = workspace.project_key_for_name("proj-x").expect("seeded project");
    // The project's own worktree stands, so the project path answers
    // "there is one" for anything that asks it.
    std::fs::create_dir_all(repo.path().join(".claude").join("worktrees").join("at-home"))
        .expect("create the project worktree");

    let gone = tempfile::tempdir().expect("thread tree dir");
    let gone_root = std::fs::canonicalize(gone.path()).expect("canonical");
    workspace.seed_test_thread_row_at(&proj_x, "moved", &gone_root.to_string_lossy(), true);
    workspace.seed_test_thread_row_at(
        &proj_x,
        "at-home",
        repo.path().to_str().expect("utf8 repo path"),
        true,
    );

    let offered = workspace.thread_labels_by_project();
    let labels = offered.get(&proj_x).cloned().unwrap_or_default();
    assert!(
        !labels.contains(&"moved".to_owned()),
        "a thread whose own tree has no worktree must not be offered, however the project \
             looks; offered {labels:?}",
    );
    assert!(
        labels.contains(&"at-home".to_owned()),
        "and the project's own thread is still offered; offered {labels:?}",
    );
}

/// A hand-off reads the document out of the seat's OWN tree, asks the
/// seat's clients to open it with the resolved path, and **parks until
/// the reader answers** - the finish is what releases the call, and the
/// answer carries what it filed.
#[tokio::test]
async fn a_document_hand_off_parks_on_the_ask_and_answers_with_the_ending() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_str().expect("utf8").to_owned();
    let (ws, mut updates) = Workspace::testing_stub();
    let (project_root, session_key) =
        seed_project_and_thread(&ws, "forge", &root, "implementer", "thread-uuid-hand-off", true);
    let cwd = project_root.join(".claude/worktrees/implementer");
    std::fs::create_dir_all(cwd.join("docs")).expect("the worktree");
    std::fs::write(cwd.join("docs/readme.md"), b"# hi\n").expect("the document");
    // The read answers the CANONICAL path (the `/var` -> `/private/var`
    // case on this machine), which is what a viewer deep-links by.
    let expected = cwd.canonicalize().expect("canonical").join("docs/readme.md");

    let handed = {
        let ws = Arc::clone(&ws);
        let seat = session_key.clone();
        tokio::spawn(async move {
            ws.hand_off_document(&seat, "docs/readme.md", true, "approve the readme").await
        })
    };
    // The ask crosses, carrying the id the answer will name.
    let ask = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match updates.recv().await.map(|frame| std::sync::Arc::unwrap_or_clone(frame.update)) {
                Some(SessionUpdate::DocumentHandOffPending {
                    id,
                    path,
                    reviewable,
                    reason,
                    ..
                }) => {
                    break (id, path, reviewable, reason);
                }
                Some(_) => {}
                None => panic!("the stream ended before the ask"),
            }
        }
    })
    .await
    .expect("the ask reaches the seat's stream");
    assert_eq!(ask.1, expected.to_string_lossy(), "with the resolved path - the address");
    assert!(ask.2, "and the flag the hand-off passed");
    assert_eq!(ask.3, "approve the readme", "and the session's own reason");

    assert!(ws.resolve_document_hand_off(
        ask.0,
        &session_key,
        DocumentHandOffEnding::Approve { review_id: Some("r-1".to_owned()), note: None },
    ));

    let (resolved, ending) = handed.await.expect("the task joins").expect("the hand-off lands");
    assert_eq!(resolved, expected.to_string_lossy(), "answered with the resolved path");
    assert_eq!(
        ending,
        DocumentHandOffEnding::Approve { review_id: Some("r-1".to_owned()), note: None }
    );
    assert!(
        std::iter::from_fn(|| updates.try_recv().ok()).any(|frame| matches!(
            &*frame.update,
            SessionUpdate::DocumentHandOffResolved { id, .. } if *id == ask.0
        )),
        "and the resolution crosses, so a view that did not answer closes its ask",
    );
}

/// A refused read raises nothing, parks on nothing, and answers the
/// read's own sentence.
#[tokio::test]
async fn a_refused_document_hand_off_raises_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_str().expect("utf8").to_owned();
    let (ws, mut updates) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "forge",
        &root,
        "implementer",
        "thread-uuid-hand-off-refused",
        true,
    );
    let cwd = project_root.join(".claude/worktrees/implementer");
    std::fs::create_dir_all(&cwd).expect("the worktree");

    let refused = ws
        .hand_off_document(&session_key, "gone.md", false, "read gone.md")
        .await
        .expect_err("nothing to read");

    assert!(refused.contains("no document at"), "{refused}");
    assert!(
        std::iter::from_fn(|| updates.try_recv().ok())
            .all(|frame| !matches!(&*frame.update, SessionUpdate::DocumentHandOffPending { .. })),
        "a refusal is not a hand-off",
    );
}

/// **A hand-off parks with no client attached and waits for one.** No
/// connection count decides it: the ask is held, the seat's
/// `pending_asks` read carries it to a client that attaches later, and
/// that client's answer releases the call. No clock ends it either.
#[tokio::test(start_paused = true)]
async fn a_hand_off_waits_for_a_client_to_attach() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_str().expect("utf8").to_owned();
    let (ws, _updates) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "forge",
        &root,
        "implementer",
        "thread-uuid-hand-off-gate",
        true,
    );
    let cwd = project_root.join(".claude/worktrees/implementer");
    std::fs::create_dir_all(cwd.join("docs")).expect("the worktree");
    std::fs::write(cwd.join("docs/readme.md"), b"# hi\n").expect("the document");

    let handed = {
        let ws = Arc::clone(&ws);
        let seat = session_key.clone();
        tokio::spawn(async move {
            ws.hand_off_document(&seat, "docs/readme.md", false, "read the readme").await
        })
    };
    let ask = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(id) = ws.pending_asks(&session_key).iter().find_map(|waiting| match waiting
            {
                crate::protocol::PendingAsk::DocumentHandOff(held) => Some(held.id),
                _ => None,
            }) {
                break id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the ask is raised with no client attached");
    assert!(
        ws.pending_asks(&session_key).iter().any(|waiting| matches!(
            waiting,
            crate::protocol::PendingAsk::DocumentHandOff(held) if held.id == ask
        )),
        "a client that attaches later reads the ask from the seat",
    );

    tokio::time::advance(std::time::Duration::from_secs(24 * 60 * 60)).await;
    assert!(!handed.is_finished(), "a hand-off waits for the reader, not a clock");
    assert!(
        ws.pending_asks(&session_key).iter().any(|waiting| matches!(
            waiting,
            crate::protocol::PendingAsk::DocumentHandOff(held) if held.id == ask
        )),
        "and the ask is still parked after a day",
    );
    ws.resolve_document_hand_off(
        ask,
        &session_key,
        DocumentHandOffEnding::Approve { review_id: None, note: None },
    );
    handed.await.expect("the task joins").expect("and the park releases");
}

/// **A document deleted between the hand-off and a later open of its
/// stable address refuses as missing - and its threads still read, with
/// their captured lines.** The store was never about the file: deleting
/// the document cannot touch what was written against it, which is what
/// keeps a thread reachable from the review record after the file it
/// reviewed is gone.
#[tokio::test]
async fn a_deleted_document_refuses_and_its_threads_still_read() {
    use forge_primitives::review::{
        ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_str().expect("utf8").to_owned();
    let (ws, _updates) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
    ws.install_db_for_test(crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"));
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "forge",
        &root,
        "implementer",
        "thread-uuid-hand-off-deleted",
        true,
    );
    let cwd = project_root.join(".claude/worktrees/implementer");
    std::fs::create_dir_all(cwd.join("docs")).expect("the worktree");
    let document = cwd.join("docs/plan.md");
    std::fs::write(&document, b"# plan\n").expect("the document");
    let resolved = cwd.canonicalize().expect("canonical").join("docs/plan.md");
    let scope = forge_primitives::review::doc_scope_ref(&resolved.to_string_lossy());
    assert!(
        ws.upsert_review_thread(
            "forge",
            &scope,
            ReviewThread {
                id: "d1".to_owned(),
                anchor: ReviewAnchor {
                    path: resolved.to_string_lossy().into_owned(),
                    side: ReviewSide::New,
                    line: 1,
                    content_hash: 7,
                    context: vec!["# plan".to_owned()],
                    base_ref: scope.clone(),
                    html: None,
                },
                comments: vec![ReviewComment {
                    author: ReviewAuthor::User,
                    text: "one line, please".to_owned(),
                    at: String::new(),
                    review_id: None,
                }],
                status: ReviewStatus::Open,
                created_at: String::new(),
                updated_at: String::new(),
                commit: None,
            },
        ),
        "the thread was stored",
    );

    std::fs::remove_file(&document).expect("the deletion");

    let refused = ws
        .hand_off_document(&session_key, "docs/plan.md", false, "read the plan")
        .await
        .expect_err("the stable address now refuses");
    assert!(refused.contains("no document at"), "and says what it met: {refused}");

    let threads = ws.load_review_threads("forge", &scope).expect("the scope still reads");
    assert_eq!(threads.len(), 1, "the deletion cannot touch the document's threads");
    assert_eq!(
        threads[0].anchor.context,
        vec!["# plan".to_owned()],
        "with their captured lines kept",
    );
}

/// The project-root arm answers ORCHESTRATORS ONLY. `seed_project_and_thread`
/// cannot show this: its slot names no loaded project, so
/// `project_for_slot` misses and BOTH arms fall through to the
/// registry's answer - which is how the shadowing regression passed
/// every existing cwd test. The slot has to name a loaded project for
/// the two arms to disagree, and the wrong one here sends a git
/// thread's resume to the project root while its JSONL sits under
/// the worktree (#245 Layer B).
#[test]
fn a_thread_slot_does_not_resolve_to_its_project_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
    let view = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("fixture project");
    let slot = SessionSlot::thread(&view.org, &view.name, "implementer");
    ws.insert_live_thread(&view.key, thread_entry("implementer", &slot, true));

    let resolved = ws.cwd_for_session(&slot);
    let expected = view.path.join(".claude/worktrees/implementer");
    assert_eq!(
        resolved.as_deref(),
        expected.to_str(),
        "the registry composes the worktree; the project root must not shadow it",
    );
}

/// The other arm of the same lookup, pinned next to it so the pair
/// says what the split is: an orchestrator's cwd IS its project root, read
/// from the slot rather than from the catalog, because the catalog is
/// keyed by the id the CLI adopted and `/new` replaces that.
#[test]
fn a_orchestrator_slot_resolves_to_its_project_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
    let view = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("fixture project");

    let resolved = ws.cwd_for_session(&SessionSlot::orchestrator(&view.org, &view.name));
    assert_eq!(resolved.as_deref(), view.path.to_str(), "an orchestrator runs in its project root");
}

#[test]
fn cwd_for_session_is_none_when_the_threads_project_is_not_loaded() {
    // The contradiction the WARN names: the registry knows the
    // thread's project_key and label, but no loaded project
    // matches that key, so no path can be composed. Unreachable
    // while forge.toml and `live_threads` agree.
    let (ws, _rx) = Workspace::testing_stub();
    let session_key = SessionSlot::from_str_for_test("thread-uuid-orphan");
    ws.insert_live_thread(
        &ProjectKey::new("stale-key".to_owned()),
        thread_entry("implementer", &session_key, true),
    );
    assert!(ws.cwd_for_session(&session_key).is_none());
}

/// The cwd read is not a catalog read any more: a slot that names
/// no declared project resolves through the thread registry, and a
/// catalog row for the same session carrying a different cwd is not
/// consulted at all. Seeding BOTH with different paths is what makes
/// the two rules distinguishable - under the old catalog-first
/// precedence the row's path was the one that won.
#[test]
fn resume_cwd_for_slot_ignores_a_catalog_row_carrying_another_cwd() {
    let (ws, _rx) = Workspace::testing_stub();
    let session_id = "shared-session-uuid";
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "precedence-proj",
        "/tmp/test-precedence",
        "implementer",
        session_id,
        true,
    );
    // A catalog row for the same session, pointing somewhere else:
    // it is not a cwd source for this lookup.
    ws.record_connected_session("/tmp/test-precedence-catalog-cwd", session_id, None);
    let resolved = ws.resume_cwd_for_slot(&session_key);
    assert_eq!(
        resolved,
        project_root.join(".claude/worktrees/implementer").to_string_lossy(),
        "the thread registry decides the cwd; the catalog row is not read",
    );
}

/// Read/pick consistency: the cwd `resume_cwd_for_slot` hands
/// `claude --resume` for a git thread encodes to the SAME storage
/// key `build_resume_map_from_sessions` scopes candidates to (both
/// go through `project_key_for_directory(thread_tag_dir(...))`), so
/// a picked session always lives in the dir the resume read looks
/// under - the pick and the read can't diverge the way the head-read
/// cwd allowed.
#[test]
fn git_thread_resume_cwd_encodes_to_scoped_storage_key() {
    let (ws, _rx) = Workspace::testing_stub();
    let (project_root, session_key) = seed_project_and_thread(
        &ws,
        "playground",
        "/tmp/test-playground-consistency",
        "gpt-tutor",
        "thread-uuid-consistency",
        true,
    );
    let read_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        &ws.resume_cwd_for_slot(&session_key),
    ));
    let scoped_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        crate::threads::thread_tag_dir(&project_root, "gpt-tutor", true).to_string_lossy().as_ref(),
    ));
    assert_eq!(
        read_key, scoped_key,
        "resume read dir and resume-map scope key must be the same storage folder",
    );
}

// ---------------------------------------------------------------
// The selection walk and `session_chip_for`. Build a real
// workspace from the local `make_workspace_dir_246` helper (single
// account "Stargate", single project "forge") + manually drive the
// loading state via account_pool().set_*().
// ---------------------------------------------------------------

fn make_workspace_dir_246() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    dir
}

/// Two accounts serving one project's model, in pin order.
fn make_two_account_workspace_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["First", "Second"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[
            ("First", "t", &["claude-sonnet-5"], "anthropic", None),
            ("Second", "t", &["claude-sonnet-5"], "anthropic", None),
        ],
    );
    dir
}

/// A project model fills the engine's subagent model slot:
/// CLAUDE_CODE_SUBAGENT_MODEL carries it and is the only model-slot
/// variable stamped; the four other model-slot variables
/// (ANTHROPIC_DEFAULT_HAIKU_MODEL, ANTHROPIC_DEFAULT_OPUS_MODEL,
/// ANTHROPIC_DEFAULT_SONNET_MODEL and ANTHROPIC_SMALL_FAST_MODEL) are
/// absent. The model table sets no parameter, so none of the six
/// model-parameter knobs is stamped either.
#[tokio::test]
async fn a_project_model_fills_only_the_subagent_model_slot() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let workspace =
        std::sync::Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_gateway_ready(true);
    workspace.seed_test_ready_account("Stargate");
    let handle = workspace
        .get_agent_handle(
            SessionTarget::Default,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("spawn");
    let env = handle.env();
    assert_eq!(
        env.get("CLAUDE_CODE_SUBAGENT_MODEL").map(String::as_str),
        Some("claude-sonnet-5"),
        "the subagent model slot carries the project model",
    );
    for var in [
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert_eq!(env.get(var), None, "{var} is absent from the spawn env");
    }
    for var in [
        "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
        "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
        "CLAUDE_CODE_EFFORT_LEVEL",
        "MAX_THINKING_TOKENS",
        "CLAUDE_CODE_DISABLE_THINKING",
    ] {
        assert_eq!(env.get(var), None, "{var} is absent when the model table sets no parameter");
    }
}

/// A spawn whose target resolves to no configured project is
/// refused, naming the session and both ways out. It used to spawn
/// unregistered, carrying the account's real credential and a
/// direct base URL - a session the gateway could not see, rotate or
/// cool, and one whose dir forge.toml does not describe.
#[tokio::test]
async fn a_spawn_resolving_to_no_project_is_refused_by_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.seed_test_gateway_ready(true);
    workspace.seed_test_ready_account("Stargate");
    let target = SessionTarget::Session(SessionSlot::from_str_for_test("orphan-uuid"));
    let error = workspace
        .get_agent_handle(
            target,
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .err()
        .expect("a session mapping to no project must not spawn");

    let message = format!("{error}");
    assert!(
        message.contains("orphan-uuid"),
        "the refusal names the session, so the row is identifiable: {message}",
    );
    assert!(message.contains("Add that project"), "and names the way forward: {message}");
    assert!(
        workspace.pool.lock().is_empty(),
        "nothing is pooled, so no unregistered child is running",
    );
}

/// `project_would_bind` is what a project row's accounts refusal
/// reads, so an always-false regression would refuse every project
/// and nothing else would fail.
#[tokio::test]
async fn project_would_bind_tracks_the_walk() {
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let project = workspace.list_projects().into_iter().next().expect("one project");

    assert!(
        !workspace.project_would_bind(&project.key),
        "an account still resolving is nothing the walk can pick",
    );

    workspace.seed_test_ready_account("Stargate");
    assert!(
        workspace.project_would_bind(&project.key),
        "a ready account declaring the project's model is what a spawn lands on",
    );

    workspace.seed_test_account_state("Stargate", forge_gateway::LoadingState::Bailed);
    assert!(
        workspace.project_would_bind(&project.key),
        "a bailed account is still picked when nothing else declares the model, \
             so the row stays clickable",
    );

    // Agent-cooling, which is the one settled state the walk refuses:
    // it is what draws a project row's refusal on a project that does
    // declare a model.
    workspace.seed_test_ready_account("Stargate");
    let an_hour_out = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_secs()
        + 3600;
    workspace.gateway.report_probe_limit(&AccountKey("Stargate".to_owned()), Some(an_hour_out));
    assert!(
        !workspace.project_would_bind(&project.key),
        "every declaring account cooling is nothing to spawn on, so the row blocks",
    );
}

/// The spawn's notice: an account the walk had to take while
/// saturated or bailed comes back named, one with room does not, so
/// the tool result carries a notice exactly when there is something
/// to warn about.
#[tokio::test]
async fn a_degraded_account_is_named_and_an_account_with_room_is_not() {
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let key = AccountKey("Stargate".to_owned());

    workspace.account_pool().set_usage(&key, usage_at(100.0));
    assert_eq!(
        workspace.degraded_account_name("Stargate").as_deref(),
        Some("Stargate"),
        "a saturated account is named, so the spawn warns the thread may throttle",
    );

    workspace.account_pool().set_usage(&key, usage_at(10.0));
    assert_eq!(
        workspace.degraded_account_name("Stargate"),
        None,
        "an account with room is not named, so the result carries no notice",
    );

    workspace.account_pool().set_loading(&key, forge_gateway::LoadingState::Bailed);
    assert_eq!(
        workspace.degraded_account_name("Stargate").as_deref(),
        Some("Stargate"),
        "a bailed account is named too",
    );
}

/// Two accounts and a project that declares no model, which is the
/// fixture for `apply_project_model`'s absent-model case.
fn make_workspace_dir_orchestrator_and_thread() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Alpha", "Beta"],
        "",
        &[("forge", "~/Projects/forge", None)],
        &[
            ("Alpha", "t", &["claude-sonnet-5"], "anthropic", None),
            ("Beta", "t", &["claude-sonnet-5"], "anthropic", None),
        ],
    );
    dir
}

/// The probe-glue edge: record_usage_success with any window at
/// the cap reports the gateway, which rotates every session bound
/// to that account. A probe under the cap reports nothing.
#[tokio::test]
async fn record_usage_success_reports_probe_exhaustion_to_the_gateway() {
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let pool = workspace.account_pool();
    pool.set_usage(&AccountKey("Stargate".to_owned()), usage_at(10.0));
    workspace.gateway.bindings.bind("Org", "forge", "s1", AccountKey("Stargate".to_owned()));
    workspace.record_usage_success(&AccountKey("Stargate".to_owned()), usage_at(100.0));
    assert!(
        workspace.gateway.bindings.binding_for("Org", "forge", "s1").is_none(),
        "a probe verdict at the cap rotates the bound session",
    );

    workspace.gateway.bindings.bind("Org", "forge", "s2", AccountKey("Stargate".to_owned()));
    workspace.record_usage_success(&AccountKey("Stargate".to_owned()), usage_at(10.0));
    assert!(
        workspace.gateway.bindings.binding_for("Org", "forge", "s2").is_some(),
        "a probe under the cap rotates nothing",
    );
}

/// A write to the pool is announced.
///
/// The home's account card is a snapshot field with no stream of its own:
/// the per-account loading state, the settled flag and the listener's
/// readiness all move without any seat's news, so a page that read them
/// once drew `0 ready, probing` for the life of the connection while the
/// pool had been ready for minutes. Nothing else in the stream says the
/// pool moved, so the announcement is the only way a subscriber hears it.
#[tokio::test]
async fn a_probe_that_writes_the_pool_announces_it() {
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let mut updates = workspace.subscribe_answerer();
    // The boot backlog, so what the assertion reads is this call's news
    // rather than something emitted before it.
    while updates.try_recv().is_ok() {}

    workspace.record_usage_success(&AccountKey("Stargate".to_owned()), usage_at(10.0));

    let frame = std::iter::from_fn(|| updates.try_recv().ok())
        .find(|frame| matches!(&*frame.update, SessionUpdate::AccountsChanged { .. }))
        .expect("a probe that wrote the pool announced nothing");
    let SessionUpdate::AccountsChanged { accounts } = std::sync::Arc::unwrap_or_clone(frame.update)
    else {
        unreachable!("the predicate above selected this variant")
    };
    // The frame and the snapshot's field are one builder, so a client that
    // folds it draws what a client that reads the home draws.
    assert_eq!(
        accounts,
        workspace.account_pool_view(),
        "the announcement carried a different pool than the snapshot states",
    );
    assert_eq!(accounts.loading.len(), 1, "the pool's configured account is in the frame");
    assert_eq!(accounts.loading[0].display_name, "Stargate");
    assert!(
        accounts.usage[0].snapshot.is_some(),
        "the usage row carries the snapshot the poll wrote",
    );
}

/// The pool pairs each account's loading row with its own usage row.
///
/// Two accounts with different figures: a builder keyed off the wrong
/// name would hand one account the other's usage, and the band card and
/// the rail chip would draw the wrong account's numbers.
#[tokio::test]
async fn the_pool_view_pairs_each_account_with_its_own_usage() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["A", "B"],
        "",
        &[("forge", "~/Projects/forge", Some("claude-sonnet-5"))],
        &[
            ("A", "t", &["claude-sonnet-5"], "anthropic", None),
            ("B", "t", &["claude-sonnet-5"], "anthropic", None),
        ],
    );
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

    workspace.record_usage_success(&AccountKey("A".to_owned()), usage_at(10.0));
    workspace.record_usage_success(&AccountKey("B".to_owned()), usage_at(20.0));

    let pool = workspace.account_pool_view();
    let loading: Vec<&str> = pool.loading.iter().map(|row| row.display_name.as_str()).collect();
    assert_eq!(loading, ["A", "B"], "the loading rows keep declaration order");
    let usage: Vec<(&str, Option<f64>)> = pool
        .usage
        .iter()
        .map(|row| {
            (
                row.display_name.as_str(),
                row.snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.five_hour.as_ref())
                    .map(|window| window.utilization),
            )
        })
        .collect();
    assert_eq!(
        usage,
        [("A", Some(10.0)), ("B", Some(20.0))],
        "each account carries its own snapshot",
    );
}

/// A poll announces the pool only when something a client draws moved:
/// its usage, its loading state, or a cleared probe failure. **`fetched_at`
/// moves on every probe**, so a comparison against the whole snapshot
/// makes every poll news: six idle accounts then send six pool frames a
/// minute for figures nobody changed.
///
/// - "moved": what is news is the pool's loading state or its usage, and a
///   probe that moved either still announces.
/// - "settled": the pool can hold a snapshot while an account is still
///   `Loading` - the cache seeds usage before anything settles the state -
///   and a poll that is what moves it to `Ready` changes nothing else.
///   Without the loading clause the card keeps `0 ready, probing` until
///   something else moves.
/// - "cleared": the loading row carries the last probe failure and its
///   hold-down, and a clean probe clears both. With the usage identical
///   that is the only change in the pool, so a comparison that looks at
///   the figures alone drops the read and leaves a client drawing a
///   failure the pool no longer holds.
#[tokio::test]
async fn a_probe_announces_only_a_pool_that_moved() {
    fn announced(updates: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>) -> usize {
        std::iter::from_fn(|| updates.try_recv().ok())
            .filter(|frame| matches!(&*frame.update, SessionUpdate::AccountsChanged { .. }))
            .count()
    }

    fn moved(
        workspace: &Workspace,
        key: &AccountKey,
        updates: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
    ) {
        let first = usage_at(10.0);
        workspace.record_usage_success(key, first.clone());
        assert_eq!(announced(updates), 1, "moved: the loading transition is news");

        let mut later = first.clone();
        later.fetched_at = first.fetched_at + std::time::Duration::from_secs(60);
        workspace.record_usage_success(key, later);
        assert_eq!(announced(updates), 0, "moved: an unchanged pool is no news");

        workspace.record_usage_success(key, usage_at(11.0));
        assert_eq!(announced(updates), 1, "moved: a window that moved is news");
    }

    fn settled(
        workspace: &Workspace,
        key: &AccountKey,
        updates: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
    ) {
        let cached = usage_at(10.0);
        workspace.accounts.set_usage(key, cached.clone());
        workspace.accounts.set_loading(key, forge_gateway::LoadingState::Loading);

        let mut same = cached;
        same.fetched_at += std::time::Duration::from_secs(60);
        workspace.record_usage_success(key, same);

        assert_eq!(announced(updates), 1, "settled: the Loading -> Ready move was not announced");
    }

    fn cleared(
        workspace: &Workspace,
        key: &AccountKey,
        updates: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
    ) {
        let held = usage_at(10.0);
        workspace.accounts.set_usage(key, held.clone());
        workspace.accounts.set_last_error(
            key,
            forge_gateway::UsageFetchStatus::RateLimited,
            Some(std::time::Duration::from_secs(120)),
        );

        let mut same = held;
        same.fetched_at += std::time::Duration::from_secs(60);
        workspace.record_usage_success(key, same);

        assert_eq!(announced(updates), 1, "cleared: the cleared probe failure was not announced");
    }

    type Case = fn(&Workspace, &AccountKey, &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>);
    for case in [moved as Case, settled, cleared] {
        let dir = make_workspace_dir_246();
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        let mut updates = workspace.subscribe_answerer();
        while updates.try_recv().is_ok() {}
        let key = AccountKey("Stargate".to_owned());
        case(&workspace, &key, &mut updates);
    }
}

/// An org whose primaries cannot serve the project's model and whose
/// fallback can: the walk reaches the fallback because the primaries
/// declare nothing it serves.
fn make_workspace_dir_fallback_only_model() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Personal"],
        "fallback_accounts = [\"OpenRouter-TM\"]\n",
        &[("forge", "~/Projects/forge", Some("deepseek-v4.1-flash"))],
        &[
            ("Personal", "t", &["claude-opus-5"], "anthropic", None),
            (
                "OpenRouter-TM",
                "t",
                &["deepseek-v4.1-flash"],
                "openrouter",
                Some("https://openrouter.ai/api"),
            ),
        ],
    );
    dir
}

/// Two primaries where only the second serves the project's model.
fn make_workspace_dir_model_split() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Personal", "OpenRouter-TM"],
        "",
        &[("forge", "~/Projects/forge", Some("deepseek-v4.1-flash"))],
        &[
            ("Personal", "t", &["claude-opus-5"], "anthropic", None),
            (
                "OpenRouter-TM",
                "t",
                &["deepseek-v4.1-flash"],
                "openrouter",
                Some("https://openrouter.ai/api"),
            ),
        ],
    );
    dir
}

/// The project's model is served only by a fallback account: the walk
/// reaches it, so the session lands on the declaring account rather
/// than on a primary that cannot serve it.
#[tokio::test]
async fn a_model_declaring_project_spawns_on_the_fallback_that_serves_it() {
    let dir = make_workspace_dir_fallback_only_model();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let pool = workspace.account_pool();
    pool.set_usage(&AccountKey("Personal".to_owned()), usage_at(10.0));
    pool.set_usage(&AccountKey("OpenRouter-TM".to_owned()), usage_at(10.0));
    let handle = workspace
        .get_agent_handle(
            SessionTarget::Named("forge".to_owned()),
            SessionLaunchSettings::default(),
            &crate::protocol::SpawnRole::Orchestrator,
        )
        .expect("the declaring fallback serves the spawn");
    assert_eq!(
        handle.display_name().as_deref(),
        Some("OpenRouter-TM"),
        "the spawn lands on the account that declares the project's model",
    );
}

/// The spawn pins the project's canonical model into the launch
/// settings - which is how the session's model reaches the CLI - and
/// a project that declares no model leaves the caller's pin alone.
#[test]
fn the_project_model_is_pinned_into_the_launch_settings() {
    let dir = make_workspace_dir_model_split();
    let config = crate::config::load_from_dir(dir.path()).expect("load");
    let project = config.projects.iter().find(|p| p.name == "forge").expect("forge project");
    let mut settings = SessionLaunchSettings {
        settings: Some(serde_json::json!({"effortLevel": "max", "model": "opus"})),
        ..SessionLaunchSettings::default()
    };
    apply_project_model(Some(project), &mut settings);
    let document = settings.settings.expect("document");
    assert_eq!(
        document["model"],
        serde_json::json!("deepseek-v4.1-flash"),
        "the canonical model replaces the caller's pin",
    );
    assert_eq!(
        document["effortLevel"],
        serde_json::json!("max"),
        "the other settings keys survive the pin",
    );

    let bare_dir = make_workspace_dir_orchestrator_and_thread();
    let bare_config = crate::config::load_from_dir(bare_dir.path()).expect("load");
    let mut bare_settings = SessionLaunchSettings {
        settings: Some(serde_json::json!({"model": "opus"})),
        ..SessionLaunchSettings::default()
    };
    apply_project_model(bare_config.projects.first(), &mut bare_settings);
    assert_eq!(
        bare_settings.settings.expect("document")["model"],
        serde_json::json!("opus"),
        "a project that declares no model leaves the caller's pin alone",
    );
}

/// The refusal is a stated requirement: it names the project, the
/// model, the org and the accounts considered.
#[test]
fn the_refusal_names_the_project_model_org_and_accounts_considered() {
    let error = WorkspaceError::NoAccountServesProjectModel {
        project: "example-project".to_owned(),
        org: "Busytools".to_owned(),
        model: "glm-5.3-flash".to_owned(),
        accounts: "Acme, Work".to_owned(),
    };
    let message = error.to_string();
    for needle in ["example-project", "glm-5.3-flash", "Busytools", "Acme, Work"] {
        assert!(message.contains(needle), "the refusal must name {needle}: {message}");
    }
}

fn usage_at(utilization: f64) -> forge_primitives::usage::UsageSnapshot {
    forge_primitives::usage::UsageSnapshot {
        source: forge_primitives::usage::UsageSourceKind::Oauth,
        fetched_at: std::time::SystemTime::UNIX_EPOCH,
        five_hour: Some(forge_primitives::usage::UsageWindow {
            utilization,
            resets_at: Some(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)),
            reset_description: None,
            status: None,
        }),
        seven_day: None,
        seven_day_opus: None,
        seven_day_sonnet: None,
        extra_usage: None,
        spend: None,
        balance: None,
    }
}

#[tokio::test]
async fn a_chip_needs_an_account_the_walk_can_find() {
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(workspace.config_arc().projects[0].path.to_string_lossy().as_ref()),
    ));
    assert!(
        workspace.session_chip_for(&project_key).is_none(),
        "nothing is Ready yet, so the walk finds no account to chip with",
    );
}

#[tokio::test]
async fn session_chip_for_normal_branch_for_ready_account() {
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.account_pool().set_usage(
        &AccountKey("Stargate".to_owned()),
        forge_primitives::usage::UsageSnapshot {
            source: forge_primitives::usage::UsageSourceKind::Oauth,
            fetched_at: std::time::SystemTime::UNIX_EPOCH,
            // 5h window not at cap -> Normal branch.
            five_hour: Some(forge_primitives::usage::UsageWindow {
                utilization: 30.0,
                resets_at: Some(
                    std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
                ),
                reset_description: None,
                status: None,
            }),
            seven_day: None,
            seven_day_opus: None,
            seven_day_sonnet: None,
            extra_usage: None,
            spend: None,
            balance: None,
        },
    );
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(workspace.config_arc().projects[0].path.to_string_lossy().as_ref()),
    ));
    let chip = workspace.session_chip_for(&project_key).expect("chip");
    assert_eq!(chip.state, SessionChipState::Normal);
    assert_eq!(chip.account_name, "Stargate");
}

#[tokio::test]
async fn session_chip_for_at_cap_branch() {
    let window = |utilization: f64, secs: u64| {
        Some(forge_primitives::usage::UsageWindow {
            utilization,
            resets_at: Some(std::time::SystemTime::now() + std::time::Duration::from_secs(secs)),
            reset_description: None,
            status: None,
        })
    };
    for (label, five_hour, seven_day) in [
        ("5h window at 100% with future resets_at -> AtCap branch", window(100.0, 3600), None),
        (
            "weekly 7-day cap alone, 5h window clear: saturation is any-window, not 5h-only",
            None,
            window(100.0, 86_400),
        ),
    ] {
        let dir = make_workspace_dir_246();
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        workspace.account_pool().set_usage(
            &AccountKey("Stargate".to_owned()),
            forge_primitives::usage::UsageSnapshot {
                source: forge_primitives::usage::UsageSourceKind::Oauth,
                fetched_at: std::time::SystemTime::UNIX_EPOCH,
                five_hour,
                seven_day,
                seven_day_opus: None,
                seven_day_sonnet: None,
                extra_usage: None,
                spend: None,
                balance: None,
            },
        );
        let project_key =
            ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some(
                workspace.config_arc().projects[0].path.to_string_lossy().as_ref(),
            )));
        let chip = workspace.session_chip_for(&project_key).expect("chip");
        assert_eq!(chip.state, SessionChipState::AtCap, "{label}");
    }
}

/// **A chip resolves while the walk refuses.** A cooling account is the
/// one a spawn would land on once its window lifts, so the read names
/// it and says it is rate-limited; the walk and the spawn refusal are
/// untouched.
#[tokio::test]
async fn session_chip_for_names_the_cooling_account() {
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let key = AccountKey("Stargate".to_owned());
    workspace.account_pool().set_usage(&key, usage_at(100.0));
    let reset_at = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("the test clock is past the epoch")
        .as_secs()
        + 3600;
    workspace.gateway.report_probe_limit(&key, Some(reset_at));

    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(workspace.config.read().projects[0].path.to_string_lossy().as_ref()),
    ));
    let chip = workspace
        .session_chip_for(&project_key)
        .expect("the read names the account a spawn would land on");
    assert_eq!(chip.account_name, "Stargate");
    assert_eq!(chip.state, SessionChipState::RateLimited);

    assert!(
        matches!(
            workspace.gateway.select_for("Default", "claude-sonnet-5"),
            Err(forge_gateway::SelectFailure::BudgetExhausted { .. }),
        ),
        "the read surface must not have made the cooling account selectable",
    );
}

/// **With two cooling accounts the chip follows the thaw, not pin
/// order.** The first spawn after the cooldowns lift lands on the
/// account whose reset is soonest, so that is the one whose windows and
/// reset the footer must state.
#[tokio::test]
async fn session_chip_for_names_the_cooling_account_that_thaws_first() {
    let dir = make_two_account_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let first = AccountKey("First".to_owned());
    let second = AccountKey("Second".to_owned());
    workspace.account_pool().set_usage(&first, usage_at(42.0));
    workspace.account_pool().set_usage(&second, usage_at(100.0));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("the test clock is past the epoch")
        .as_secs();
    workspace.gateway.report_probe_limit(&first, Some(now + 2 * 3600));
    workspace.gateway.report_probe_limit(&second, Some(now + 10 * 60));

    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(workspace.config.read().projects[0].path.to_string_lossy().as_ref()),
    ));
    let chip = workspace
        .session_chip_for(&project_key)
        .expect("the read names the account a spawn would land on");
    assert_eq!(
        chip.account_name, "Second",
        "the chip named the first-pinned account instead of the one that thaws first",
    );
    assert_eq!(chip.state, SessionChipState::RateLimited);
}

#[tokio::test]
async fn session_chip_for_bailed_branch() {
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    // Snapshot first, then bail: the walk reads the loading state,
    // so a chip needs the account first made pickable.
    workspace.account_pool().set_usage(
        &AccountKey("Stargate".to_owned()),
        forge_primitives::usage::UsageSnapshot {
            source: forge_primitives::usage::UsageSourceKind::Oauth,
            fetched_at: std::time::SystemTime::UNIX_EPOCH,
            five_hour: None,
            seven_day: None,
            seven_day_opus: None,
            seven_day_sonnet: None,
            extra_usage: None,
            spend: None,
            balance: None,
        },
    );
    // Now flip to Bailed on an auth failure - the red class.
    workspace
        .account_pool()
        .set_loading(&AccountKey("Stargate".to_owned()), forge_gateway::LoadingState::Bailed);
    workspace.account_pool().set_last_error(
        &AccountKey("Stargate".to_owned()),
        forge_gateway::UsageFetchStatus::Unauthorized,
        None,
    );
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(workspace.config_arc().projects[0].path.to_string_lossy().as_ref()),
    ));
    let chip = workspace.session_chip_for(&project_key).expect("chip");
    assert_eq!(chip.state, SessionChipState::Bailed);
}

#[tokio::test]
async fn session_chip_for_degraded_branch() {
    // A Bailed account with no auth class recorded - the
    // shape-drift settle, or a rate limit - is the warning-yellow
    // Degraded chip, the same split the account rows render.
    let dir = make_workspace_dir_246();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    workspace.account_pool().set_usage(
        &AccountKey("Stargate".to_owned()),
        forge_primitives::usage::UsageSnapshot {
            source: forge_primitives::usage::UsageSourceKind::Oauth,
            fetched_at: std::time::SystemTime::UNIX_EPOCH,
            five_hour: None,
            seven_day: None,
            seven_day_opus: None,
            seven_day_sonnet: None,
            extra_usage: None,
            spend: None,
            balance: None,
        },
    );
    workspace
        .account_pool()
        .set_loading(&AccountKey("Stargate".to_owned()), forge_gateway::LoadingState::Bailed);
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(workspace.config_arc().projects[0].path.to_string_lossy().as_ref()),
    ));
    let chip = workspace.session_chip_for(&project_key).expect("chip");
    assert_eq!(chip.state, SessionChipState::Degraded);
}

/// One transcript under the storage key of `run_dir`, tagged for `label`
/// when there is one, with its mtime pinned to `secs` so the newest-first
/// order is a fact rather than the clock's granularity.
fn write_picker_transcript(
    cfg: &tempfile::TempDir,
    run_dir: &std::path::Path,
    id: &str,
    label: Option<&str>,
    secs: u64,
) {
    let run_dir = run_dir.to_string_lossy().replace('\\', "/");
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(&run_dir));
    let dir = forge_sdk::projects_dir_for(cfg.path()).join(key);
    std::fs::create_dir_all(&dir).expect("transcript dir");
    let tag = label
        .map(|label| format!("{{\"type\":\"tag\",\"tag\":\"forge:thread:{label}\"}}\n"))
        .unwrap_or_default();
    let body = format!(
        "{{\"type\":\"user\",\"cwd\":\"{run_dir}\",\"message\":{{\"content\":\"session {id}\"}}}}\n{tag}"
    );
    let path = dir.join(format!("{id}.jsonl"));
    std::fs::write(&path, body).expect("write transcript");
    let file = std::fs::File::options().write(true).open(&path).expect("open the transcript");
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .expect("pin the transcript's mtime");
}

/// A thread's list is only what its own label ran, and only in the
/// directory its resume runs in: another thread's transcript and an
/// untagged one in the same worktree are both out.
#[tokio::test]
async fn resume_sessions_of_a_thread_are_only_its_own_labels() {
    let project = tempfile::tempdir().expect("project dir");
    let cfg = tempfile::tempdir().expect("cfg dir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(cfg.path().to_owned());
    let root = project.path().to_string_lossy().replace('\\', "/");
    ws.seed_test_project("demo", &root);
    let seat = SessionSlot::thread("TestOrg", "demo", "alpha");
    let project_key =
        ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some(&root)));
    ws.insert_live_thread(&project_key, thread_entry("alpha", &seat, true));
    let worktree = project.path().join(".claude/worktrees/alpha");
    std::fs::create_dir_all(&worktree).expect("worktree dir");
    write_picker_transcript(&cfg, &worktree, "alpha-new", Some("alpha"), 1_700_000_200);
    write_picker_transcript(&cfg, &worktree, "alpha-old", Some("alpha"), 1_700_000_100);
    write_picker_transcript(&cfg, &worktree, "beta", Some("beta"), 1_700_000_300);
    write_picker_transcript(&cfg, &worktree, "untagged", None, 1_700_000_400);
    // The same label's run from another tree, which `--resume` from this
    // seat's directory cannot find at all.
    let elsewhere = project.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("another tree");
    write_picker_transcript(&cfg, &elsewhere, "elsewhere", Some("alpha"), 1_700_000_500);

    let found = ws.resumable_sessions(&seat).await;

    assert_eq!(
        found.iter().map(|info| info.session_id.as_str()).collect::<Vec<_>>(),
        ["alpha-new", "alpha-old"],
        "its own label's runs in its own directory, newest first, and nothing else",
    );
}

/// A loaded project literal for the documents-root tests.
fn loaded_project_with_roots(
    org: &str,
    name: &str,
    path: &std::path::Path,
    document_roots: Vec<PathBuf>,
) -> crate::config::LoadedProject {
    let spelled = path.to_string_lossy();
    let project_key = forge_userdata::catalog::scan::project_key_for_directory(Some(&spelled));
    crate::config::LoadedProject {
        name: name.to_owned(),
        path: path.to_path_buf(),
        project_key,
        connector: None,
        display_path: path.to_string_lossy().into_owned(),
        org: org.to_owned(),
        accounts: Vec::new(),
        fallback_accounts: Vec::new(),
        model: None,
        env: std::collections::HashMap::new(),
        env_file: None,
        max_threads: None,
        permission_mode: forge_primitives::permission::PermissionMode::Auto,
        document_roots,
        handoff: None,
        browser_profile: forge_primitives::browser::ProfileKey::of(org, "default")
            .expect("a profile key"),
        slack_workspace: None,
        engine: forge_agent::client::EngineSetting::built_in(),
    }
}

/// A stub workspace over `cfg_path` carrying exactly these projects.
fn ws_with_loaded_projects(
    cfg_path: &std::path::Path,
    projects: Vec<crate::config::LoadedProject>,
) -> Arc<Workspace> {
    let mut config = crate::config::LoadedConfig::empty_for_test();
    config.projects = projects;
    let (ws, _rx) =
        Workspace::testing_stub_with_config(cfg_path.to_owned(), config).expect("the stub builds");
    ws
}

/// The expected derived documents root for a project path.
fn expected_documents_root(cfg_path: &std::path::Path, project_path: &std::path::Path) -> PathBuf {
    let spelled = project_path.to_string_lossy();
    let key = forge_userdata::catalog::scan::project_key_for_directory(Some(spelled.as_ref()));
    forge_sdk::projects_dir_for(cfg_path).join(key).join("documents")
}

/// A config whose one project is spelled through a symlinked parent
/// directory, with its own directory absent until the caller creates
/// it. Returns the tempdir, the config directory, the spelled project
/// path, and the loaded config.
fn load_project_under_a_symlinked_parent_absent_at_load()
-> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf, crate::config::LoadedConfig) {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical base");
    let real_parent = base.join("real-parent");
    let alias_parent = base.join("alias-parent");
    std::fs::create_dir_all(&real_parent).expect("real parent");
    std::os::unix::fs::symlink(&real_parent, &alias_parent).expect("symlinked parent");
    let project_path = alias_parent.join("new-project");
    let cfg = base.join("cfg");
    let project_path_str = project_path.display().to_string();
    write_forge_toml(
        &cfg,
        "TestOrg",
        &["acct-a"],
        "",
        &[("new-project", &project_path_str, Some("claude-sonnet-5"))],
        &[("acct-a", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    let config = crate::config::load_from_dir(&cfg).expect("config loads");
    (dir, cfg, project_path, config)
}

/// A project whose parent directory is a symlink and whose own directory
/// does not exist yet at load still caches the key the canonical path
/// gets once the directory appears, so the derived documents root joins
/// the key live catalog derivations see. The key is computed from the
/// longest existing ancestor plus the missing tail.
#[test]
fn document_access_derives_the_canonical_root_when_the_project_dir_appears_after_load() {
    let (_dir, cfg, project_path, config) = load_project_under_a_symlinked_parent_absent_at_load();
    let loaded = config.projects[0].clone();

    std::fs::create_dir_all(&project_path).expect("project dir appears");
    let canonical = project_path.canonicalize().expect("canonical project");
    let live_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        canonical.to_string_lossy().as_ref(),
    ));
    assert_eq!(
        loaded.project_key, live_key,
        "the cached key is the canonical key the directory resolves to once it exists",
    );
    let ws = ws_with_loaded_projects(&cfg, vec![loaded]);
    let slot = SessionSlot::orchestrator("TestOrg", "new-project");
    assert_eq!(
        ws.documents_root_for_session(&slot),
        Some(expected_documents_root(&cfg, &canonical)),
        "the derived documents root uses that same canonical key",
    );
}

/// `project_for_key_in` matches a project by the key cached on the
/// loaded config rather than re-deriving it from the path, so a lookup
/// while the directory is still absent resolves the same key the
/// documents root carries and touches no filesystem.
#[test]
fn project_for_key_in_resolves_a_project_by_its_cached_key() {
    let (_dir, cfg, project_path, config) = load_project_under_a_symlinked_parent_absent_at_load();
    let loaded = config.projects[0].clone();
    let cached = ProjectKey::new(loaded.project_key.clone());
    let lexical = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(Some(
        project_path.to_string_lossy().as_ref(),
    )));
    assert_ne!(
        cached, lexical,
        "the fixture separates the cached key from the uncanonicalized spelling",
    );
    let ws = ws_with_loaded_projects(&cfg, vec![loaded]);
    assert_eq!(
        ws.project_for_key(&cached).map(|project| project.name),
        Some("new-project".to_owned()),
        "the cached key resolves the project",
    );
    assert_eq!(
        ws.project_for_key(&lexical).map(|project| project.name),
        None,
        "a key that is not the cached one resolves nothing",
    );
}

/// The live catalog key's canonicalization walk is a filesystem call:
/// on a multi-threaded runtime worker it takes the MultiThread
/// `block_in_place` branch, and from the blocking pool (whose thread
/// also reports `MultiThread`) it takes the same branch inline. Both
/// paths resolve the same key `project_key_for_project_path` derives,
/// and the unmatched-cwd fallback resolves `project_key_for_directory`
/// the same way, with no panic, and `list_projects` exercises that
/// resolution over the loaded config. Each assertion checks the branch
/// was taken on the thread that ran the work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_project_key_resolves_on_a_worker_and_the_blocking_pool_without_panicking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let absent_tail = project_path.join("not-yet");
    let unmatched_path = dir.path().join("unmatched");
    std::fs::create_dir_all(&unmatched_path).expect("unmatched dir");
    let cfg = dir.path().join("cfg");
    let ws = ws_with_loaded_projects(
        &cfg,
        vec![loaded_project_with_roots("TestOrg", "live", &project_path, Vec::new())],
    );
    let cwd = project_path.to_string_lossy().into_owned();
    let unmatched_cwd = unmatched_path.to_string_lossy().into_owned();
    let expected = crate::config::project_key_for_project_path(&project_path);
    let absent_expected = crate::config::project_key_for_project_path(&absent_tail);
    let unmatched_expected =
        forge_userdata::catalog::scan::project_key_for_directory(Some(unmatched_cwd.as_str()));

    // On a runtime worker.
    let worker_ws = Arc::clone(&ws);
    let worker_path = project_path.clone();
    let worker_absent = absent_tail.clone();
    let worker_cwd = cwd.clone();
    let worker_unmatched_cwd = unmatched_cwd.clone();
    let worker_expected = expected.clone();
    let worker_absent_expected = absent_expected.clone();
    let worker_unmatched_expected = unmatched_expected.clone();
    tokio::spawn(async move {
        let before = off_runtime_worker_block_in_place_count();
        assert_eq!(Workspace::live_project_key_for_path(&worker_path), worker_expected);
        assert_eq!(
            off_runtime_worker_block_in_place_count(),
            before + 1,
            "live_project_key_for_path took the block_in_place branch on the worker thread",
        );

        let before = off_runtime_worker_block_in_place_count();
        assert_eq!(Workspace::live_project_key_for_path(&worker_absent), worker_absent_expected,);
        assert_eq!(
            off_runtime_worker_block_in_place_count(),
            before + 1,
            "the absent-tail key took the block_in_place branch on the worker thread",
        );

        let before = off_runtime_worker_block_in_place_count();
        assert_eq!(worker_ws.catalog_key_for_cwd(&worker_cwd), worker_expected);
        assert_eq!(
            off_runtime_worker_block_in_place_count(),
            before + 1,
            "catalog_key_for_cwd took the block_in_place branch on the worker thread",
        );

        let before = off_runtime_worker_block_in_place_count();
        assert_eq!(
            worker_ws.catalog_key_for_cwd(&worker_unmatched_cwd),
            worker_unmatched_expected,
            "the unmatched-cwd fallback resolves on the worker without panicking",
        );
        assert_eq!(
            off_runtime_worker_block_in_place_count(),
            before + 1,
            "catalog_key_for_cwd's unmatched fallback took the block_in_place branch on the \
                 worker thread",
        );

        let before = off_runtime_worker_block_in_place_count();
        assert!(
            worker_ws.list_projects().iter().any(|view| view.name == "live"),
            "list_projects resolves the live key on the worker",
        );
        assert!(
            off_runtime_worker_block_in_place_count() > before,
            "list_projects resolves its live keys through the block_in_place branch on the \
                 worker thread",
        );
    })
    .await
    .expect("the worker resolution completes without panicking");

    // Inside `spawn_blocking`, whose thread also reports `MultiThread`.
    let blocking_ws = Arc::clone(&ws);
    let blocking_path = project_path.clone();
    let blocking_absent = absent_tail.clone();
    let blocking_cwd = cwd.clone();
    tokio::task::spawn_blocking(move || {
        let before = off_runtime_worker_block_in_place_count();
        assert_eq!(Workspace::live_project_key_for_path(&blocking_path), expected);
        assert_eq!(
            off_runtime_worker_block_in_place_count(),
            before + 1,
            "live_project_key_for_path took the block_in_place branch on the blocking-pool \
                 thread",
        );

        let before = off_runtime_worker_block_in_place_count();
        assert_eq!(Workspace::live_project_key_for_path(&blocking_absent), absent_expected);
        assert_eq!(
            off_runtime_worker_block_in_place_count(),
            before + 1,
            "the absent-tail key took the block_in_place branch on the blocking-pool thread",
        );

        let before = off_runtime_worker_block_in_place_count();
        assert_eq!(blocking_ws.catalog_key_for_cwd(&blocking_cwd), expected);
        assert_eq!(
            off_runtime_worker_block_in_place_count(),
            before + 1,
            "catalog_key_for_cwd took the block_in_place branch on the blocking-pool thread",
        );

        let before = off_runtime_worker_block_in_place_count();
        assert_eq!(
            blocking_ws.catalog_key_for_cwd(&unmatched_cwd),
            unmatched_expected,
            "the unmatched-cwd fallback resolves from the blocking pool without panicking",
        );
        assert_eq!(
            off_runtime_worker_block_in_place_count(),
            before + 1,
            "catalog_key_for_cwd's unmatched fallback took the block_in_place branch on the \
                 blocking-pool thread",
        );

        let before = off_runtime_worker_block_in_place_count();
        assert!(
            blocking_ws.list_projects().iter().any(|view| view.name == "live"),
            "list_projects resolves the live key from the blocking pool",
        );
        assert!(
            off_runtime_worker_block_in_place_count() > before,
            "list_projects resolves its live keys through the block_in_place branch on the \
                 blocking-pool thread",
        );
    })
    .await
    .expect("the blocking-pool resolution completes without panicking");
}

/// A current-thread runtime has no other worker to yield to, so
/// `off_runtime_worker` runs the walk inline and the thread-local
/// `block_in_place` branch counter does not move. This is the control for the
/// multi-thread assertions above: removing the `block_in_place` branch
/// fails them, and the counter still starts and stays put here.
#[tokio::test]
async fn live_project_key_resolves_inline_on_a_current_thread_runtime() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let unmatched_path = dir.path().join("unmatched");
    std::fs::create_dir_all(&unmatched_path).expect("unmatched dir");
    let cfg = dir.path().join("cfg");
    let ws = ws_with_loaded_projects(
        &cfg,
        vec![loaded_project_with_roots("TestOrg", "inline", &project_path, Vec::new())],
    );
    let cwd = project_path.to_string_lossy().into_owned();
    let unmatched_cwd = unmatched_path.to_string_lossy().into_owned();
    let expected = crate::config::project_key_for_project_path(&project_path);
    let unmatched_expected =
        forge_userdata::catalog::scan::project_key_for_directory(Some(unmatched_cwd.as_str()));

    let before = off_runtime_worker_block_in_place_count();
    assert_eq!(Workspace::live_project_key_for_path(&project_path), expected);
    assert_eq!(ws.catalog_key_for_cwd(&cwd), expected);
    assert_eq!(ws.catalog_key_for_cwd(&unmatched_cwd), unmatched_expected);
    assert_eq!(
        off_runtime_worker_block_in_place_count(),
        before,
        "a current-thread runtime resolves the live key inline with no block_in_place branch",
    );
}

/// The derived root is `<config_dir>/projects/<key>/documents`, keyed on
/// the loaded project's own path: two projects under different paths get
/// different roots, and a thread slot resolves through its project.
#[test]
fn documents_root_for_session_derives_from_the_projects_own_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = dir.path().join("cfg");
    let alpha = dir.path().join("alpha");
    let beta = dir.path().join("beta");
    std::fs::create_dir_all(&alpha).expect("alpha dir");
    std::fs::create_dir_all(&beta).expect("beta dir");
    let ws = ws_with_loaded_projects(
        &cfg,
        vec![
            loaded_project_with_roots("TestOrg", "alpha", &alpha, Vec::new()),
            loaded_project_with_roots("TestOrg", "beta", &beta, Vec::new()),
        ],
    );
    let alpha_slot = SessionSlot::orchestrator("TestOrg", "alpha");
    let beta_slot = SessionSlot::orchestrator("TestOrg", "beta");
    let alpha_root = ws.documents_root_for_session(&alpha_slot).expect("alpha root");
    let beta_root = ws.documents_root_for_session(&beta_slot).expect("beta root");

    assert_eq!(
        alpha_root,
        expected_documents_root(&cfg, &alpha),
        "derived under the config dir's projects/<key>/documents",
    );
    assert_eq!(beta_root, expected_documents_root(&cfg, &beta));
    assert_ne!(alpha_root, beta_root, "two projects get two roots");
    assert_eq!(
        ws.documents_root_for_session(&SessionSlot::thread("TestOrg", "alpha", "impl")),
        Some(alpha_root),
        "a thread slot resolves through its loaded project",
    );
    assert_eq!(
        ws.documents_root_for_session(&SessionSlot::orchestrator("TestOrg", "ghost")),
        None,
        "a slot naming no loaded project has no derived root",
    );
}

/// One config snapshot resolves a seat's cwd, its project's configured
/// roots and its derived documents root together: an orchestrator's cwd
/// is its project path, a slot naming no loaded project resolves nothing,
/// and a thread slot of a loaded project derives its root with no cwd
/// until the registry holds the thread.
#[test]
fn document_snapshot_pairs_configured_roots_with_the_derived_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let cfg = dir.path().join("cfg");
    let extra = dir.path().join("shared");
    let ws = ws_with_loaded_projects(
        &cfg,
        vec![loaded_project_with_roots("TestOrg", "snap", &project_path, vec![extra.clone()])],
    );
    let slot = SessionSlot::orchestrator("TestOrg", "snap");

    assert_eq!(
        ws.document_access_for_session(&slot),
        DocumentAccess {
            cwd: Some(project_path.clone()),
            document_roots: vec![extra.clone()],
            documents_root: Some(expected_documents_root(&cfg, &project_path)),
        },
        "cwd, configured roots and the derived root come from one snapshot",
    );
    assert_eq!(
        ws.document_access_for_session(&SessionSlot::orchestrator("TestOrg", "ghost")),
        DocumentAccess { cwd: None, document_roots: Vec::new(), documents_root: None },
        "a slot naming no loaded project resolves nothing",
    );

    let thread = SessionSlot::thread("TestOrg", "snap", "impl");
    assert_eq!(
        ws.document_access_for_session(&thread),
        DocumentAccess {
            cwd: None,
            document_roots: vec![extra],
            documents_root: Some(expected_documents_root(&cfg, &project_path)),
        },
        "a thread slot of a loaded project has the derived root and no cwd without a registry row",
    );
    let spelled = project_path.to_string_lossy();
    let project_key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
        Some(spelled.as_ref()),
    ));
    ws.insert_live_thread(&project_key, thread_entry("impl", &thread, false));
    assert_eq!(
        ws.document_access_for_session(&thread).cwd,
        Some(project_path),
        "and the registry row supplies its cwd from the same snapshot",
    );
}

/// `document_roots_for_session` carries the derived root for a project
/// declaring no roots, and appends it once when a configured entry
/// already names the same path.
#[test]
fn document_roots_for_session_dedupes_the_derived_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");

    let fresh_cfg = dir.path().join("cfg-fresh");
    let fresh = ws_with_loaded_projects(
        &fresh_cfg,
        vec![loaded_project_with_roots("TestOrg", "fresh", &project_path, Vec::new())],
    );
    let fresh_slot = SessionSlot::orchestrator("TestOrg", "fresh");
    assert_eq!(
        fresh.document_roots_for_session(&fresh_slot),
        vec![expected_documents_root(&fresh_cfg, &project_path)],
        "a project declaring no roots still resolves documents",
    );

    let rooted_cfg = dir.path().join("cfg-rooted");
    let derived = expected_documents_root(&rooted_cfg, &project_path);
    let extra = dir.path().join("shared");
    let rooted = ws_with_loaded_projects(
        &rooted_cfg,
        vec![loaded_project_with_roots(
            "TestOrg",
            "rooted",
            &project_path,
            vec![extra.clone(), derived.clone()],
        )],
    );
    let rooted_slot = SessionSlot::orchestrator("TestOrg", "rooted");
    assert_eq!(
        rooted.document_roots_for_session(&rooted_slot),
        vec![extra, derived],
        "configured roots keep their order and the derived root appears once",
    );
}

/// A relative config dir yields no derived documents root anywhere: the
/// accessor returns `None`, the access snapshot carries none, the
/// admitted roots stay empty, and the launch stamps clear rather than
/// carrying a relative path. An absolute config dir keeps its derived
/// root unchanged.
#[test]
fn a_relative_config_dir_yields_no_derived_documents_root_or_launch_stamp() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    // A relative config dir that cannot be created, so the stub's
    // `ensure_forge_data_dir` never touches the launch directory.
    let relative_cfg = PathBuf::from("relative\0config");
    assert!(!relative_cfg.is_absolute());
    let project = loaded_project_with_roots("TestOrg", "rel", &project_path, Vec::new());
    let ws = ws_with_loaded_projects(&relative_cfg, vec![project.clone()]);
    let slot = SessionSlot::orchestrator("TestOrg", "rel");

    assert_eq!(
        ws.documents_root_for_session(&slot),
        None,
        "a relative config dir yields no derived documents root",
    );
    assert_eq!(
        ws.document_access_for_session(&slot).documents_root,
        None,
        "and the access snapshot carries none",
    );
    assert!(ws.document_roots_for_session(&slot).is_empty(), "so no derived root is admitted");
    assert_eq!(
        ws.launch_documents_root_for(Some(&project)),
        None,
        "and the launch stamp carries no relative path",
    );
    let thread = SessionSlot::thread("TestOrg", "rel", "impl");
    let mut settings = SessionLaunchSettings {
        documents_root: Some("/stale/documents".to_owned()),
        ..SessionLaunchSettings::default()
    };
    let (owner, _owner_rx) = Workspace::testing_stub_handle();
    let owner = Arc::new(owner);
    let _ = ws.stamp_respawn_overrides(&thread, "new-id", &owner, &mut settings);
    assert_eq!(
        settings.documents_root, None,
        "a respawn clears a stale stamp instead of carrying a relative root",
    );

    // The control: an absolute config dir still derives and stamps the
    // same root it always did.
    let absolute_cfg = dir.path().join("cfg");
    let absolute_project = loaded_project_with_roots("TestOrg", "abs", &project_path, Vec::new());
    let absolute = ws_with_loaded_projects(&absolute_cfg, vec![absolute_project.clone()]);
    let absolute_slot = SessionSlot::orchestrator("TestOrg", "abs");
    let root = absolute.documents_root_for_session(&absolute_slot).expect("derived root");
    assert_eq!(root, expected_documents_root(&absolute_cfg, &project_path));
    assert_eq!(
        absolute.launch_documents_root_for(Some(&absolute_project)).as_deref(),
        root.to_str(),
        "an absolute config dir keeps its derived launch stamp",
    );
}

/// A seat's stamped documents root is remembered from its launch and
/// stays the root document access admits after a dangling symlink
/// target appears mid-session: the session prompt still names the
/// stamped root, so the access snapshot and
/// `documents_root_for_session` return it and a file under it resolves
/// through the same read the hand-off uses. An unstamped seat falls
/// back to the live derived key.
#[tokio::test]
async fn a_stamped_documents_root_stays_admitted_after_a_dangling_target_appears() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical base");
    let target = base.join("target-proj");
    let link = base.join("link-proj");
    symlink(&target, &link).expect("dangling symlink");
    assert!(!target.exists(), "the target directory is absent at load");
    let toml = format!(
        r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]
[[orgs.projects]]
name = "proj"
path = "{}"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        link.display()
    );
    std::fs::write(forge_toml_path(dir.path()), toml).expect("write forge.toml");
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let slot = SessionSlot::orchestrator("Default", "proj");
    let (owner, _owner_rx) = Workspace::testing_stub_handle();
    let owner = Arc::new(owner);
    workspace.pool.lock().insert(
        slot.clone(),
        PooledAgent {
            handle: Arc::clone(&owner),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "stamped-id".to_owned(),
        },
    );

    let mut launch_settings = SessionLaunchSettings::default();
    workspace
        .stamp_respawn_overrides(&slot, "stamped-id", &owner, &mut launch_settings)
        .expect("the matching owner's stamp remembers the documents root");
    let stamped_root = launch_settings
        .documents_root
        .as_deref()
        .map(PathBuf::from)
        .expect("the launch carries a documents root before the target appears");

    std::fs::create_dir_all(&target).expect("the symlink target appears");
    let live_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
        target.to_string_lossy().as_ref(),
    ));
    let live_root = forge_sdk::projects_dir_for(dir.path()).join(live_key).join("documents");
    assert_ne!(
        stamped_root, live_root,
        "the fixture separates the stamped root from the live derived root",
    );

    let access = workspace.document_access_for_session(&slot);
    assert_eq!(
        access.documents_root,
        Some(stamped_root.clone()),
        "document_access_for_session returns the stamped root after the target appears",
    );
    assert_eq!(
        workspace.documents_root_for_session(&slot),
        Some(stamped_root.clone()),
        "documents_root_for_session returns the stamped root too",
    );
    assert!(
        access.admitted_roots().contains(&stamped_root),
        "the stamped root is admitted: {:?}",
        access.admitted_roots(),
    );

    let unstamped = SessionSlot::thread("Default", "proj", "unstamped");
    let unstamped_access = workspace.document_access_for_session(&unstamped);
    assert_eq!(
        unstamped_access.documents_root,
        Some(live_root.clone()),
        "an unstamped seat falls back to the live derived root",
    );
    assert_eq!(
        workspace.documents_root_for_session(&unstamped),
        Some(live_root.clone()),
        "and documents_root_for_session derives live for it",
    );
    assert!(
        unstamped_access.admitted_roots().contains(&live_root),
        "the live root is admitted for the unstamped seat",
    );

    let document = "stamped-root-note.md";
    std::fs::create_dir_all(&stamped_root).expect("stamped documents root");
    std::fs::write(stamped_root.join(document), b"# stamped\n").expect("stamped document");
    let cwd = access.cwd.clone().expect("the orchestrator's project cwd");
    let read = crate::env::documents::read_with_documents_root(
        &cwd,
        &access.admitted_roots(),
        access.documents_root.as_deref(),
        document,
        true,
        workspace.document_max_bytes(),
    )
    .expect("a file under the stamped root resolves through the hand-off read");
    assert_eq!(
        read.bytes.as_slice(),
        b"# stamped\n".as_slice(),
        "and reads the stamped root's file",
    );
    assert_eq!(
        read.path,
        stamped_root.canonicalize().expect("canonical stamped root").join(document),
        "resolving from the stamped root, not the live derived one",
    );
}

/// **A failed respawn dispatch leaves the previous occupant's remembered
/// root intact.** The stamp writes its new root and returns the receipt;
/// rolling that receipt back after a failed dispatch restores the value
/// the stamp replaced.
#[test]
fn a_failed_respawn_stamp_restores_the_previous_documents_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let cfg = dir.path().join("cfg");
    let ws = ws_with_loaded_projects(
        &cfg,
        vec![loaded_project_with_roots("TestOrg", "respawn", &project_path, Vec::new())],
    );
    let slot = SessionSlot::orchestrator("TestOrg", "respawn");
    let (owner, _owner_rx) = Workspace::testing_stub_handle();
    let owner = Arc::new(owner);
    ws.pool.lock().insert(
        slot.clone(),
        PooledAgent {
            handle: Arc::clone(&owner),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: None,
            session_id: "old-id".to_owned(),
        },
    );
    ws.remember_documents_root(&slot, Some("/old-occupant/documents"));
    let previous = PathBuf::from("/old-occupant/documents");
    assert_eq!(ws.remembered_documents_root(&slot), Some(previous.clone()));

    let mut settings = SessionLaunchSettings::default();
    let write = ws
        .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
        .expect("the matching owner's stamp returns the remembered-root receipt");
    let stamped = expected_documents_root(&cfg, &project_path);
    assert_eq!(
        settings.documents_root.as_deref(),
        stamped.to_str(),
        "the stamp still names the new root in the launch settings",
    );
    assert_eq!(
        ws.remembered_documents_root(&slot),
        Some(stamped),
        "and records it while the dispatch is in flight",
    );

    ws.rollback_documents_root(write);
    assert_eq!(
        ws.remembered_documents_root(&slot),
        Some(previous),
        "a failed dispatch puts the old occupant's remembered root back",
    );
}

/// **A failed respawn dispatch through the test fallback leaves the
/// previous occupant's remembered root intact.** The fallback stamps the
/// new root before handing the command to the pooled handle; a closed
/// handle channel fails the dispatch, and the rollback restores the root
/// the stamp replaced.
#[test]
fn a_failed_respawn_dispatch_fallback_rolls_back_the_remembered_documents_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let cfg = dir.path().join("cfg");
    let ws = ws_with_loaded_projects(
        &cfg,
        vec![loaded_project_with_roots("TestOrg", "respawn", &project_path, Vec::new())],
    );
    let slot = SessionSlot::orchestrator("TestOrg", "respawn");
    let (owner, owner_rx) = Workspace::testing_stub_handle();
    drop(owner_rx);
    let owner = Arc::new(owner);
    ws.pool.lock().insert(
        slot.clone(),
        PooledAgent {
            handle: Arc::clone(&owner),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: Some(forge_gateway::binding::Registration {
                org: "TestOrg".to_owned(),
                project: "respawn".to_owned(),
                session: "old-id".to_owned(),
                account: AccountKey("Acct".to_owned()),
                provider: forge_primitives::account::Provider::Anthropic,
            }),
            session_id: "old-id".to_owned(),
        },
    );
    let domain = ws.register_domain_session(slot.clone(), Some(Arc::clone(&owner)));
    domain.lock().session_id = Some(forge_primitives::SessionId::new("old-id"));
    let stamped = expected_documents_root(&cfg, &project_path);
    assert_eq!(
        ws.documents_root_for_session(&slot),
        Some(stamped.clone()),
        "the loaded project resolves the derived root the stamp will write",
    );
    let previous = PathBuf::from("/old-occupant/documents");
    assert_ne!(stamped, previous, "the fixture separates the stamp's new root from it");
    ws.remember_documents_root(&slot, Some("/old-occupant/documents"));
    assert_eq!(ws.remembered_documents_root(&slot), Some(previous.clone()), "the control");

    let writes_before = stamp_respawn_overrides_write_count();
    let refused = ws.dispatch(crate::protocol::Command::ResumeSession {
        key: slot.clone(),
        session_id: "new-id".to_owned(),
        cwd: project_path.to_string_lossy().into_owned(),
        launch_settings: SessionLaunchSettings::default(),
    });
    let error = refused.expect_err("the closed handle channel fails the dispatch");
    assert!(
        matches!(
            &error,
            crate::protocol::DispatchError::SessionClosed(seen) if seen == &slot
        ),
        "the fallback reports the closed command channel: {error:?}",
    );
    assert_eq!(
        stamp_respawn_overrides_write_count(),
        writes_before + 1,
        "the failing dispatch stamped the new root before rolling it back",
    );
    assert_eq!(
        ws.remembered_documents_root(&slot),
        Some(previous),
        "a failed dispatch restores the old occupant's remembered root",
    );
}

/// A superseded task's respawn stamp cannot touch a successor's seat:
/// the owner-handle fence returns `None` before the remembered root,
/// the pool entry's id and registration, the gateway env overrides or
/// the seat's configured engine are written, while the launch settings
/// still carry the engine and documents-root stamp. A slot with no pool
/// entry writes no remembered root either.
#[test]
fn a_stale_respawn_stamp_cannot_overwrite_a_successors_root_or_registration() {
    use forge_agent::client::Engine;

    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let cfg = dir.path().join("cfg");
    let mut project = loaded_project_with_roots("TestOrg", "fenced", &project_path, Vec::new());
    project.model = Some("claude-sonnet-5".to_owned());
    let ws = ws_with_loaded_projects(&cfg, vec![project]);
    let slot = SessionSlot::orchestrator("TestOrg", "fenced");
    let (successor, _successor_rx) = Workspace::testing_stub_handle();
    let successor = Arc::new(successor);
    let (stale, _stale_rx) = Workspace::testing_stub_handle();
    let stale = Arc::new(stale);
    ws.pool.lock().insert(
        slot.clone(),
        PooledAgent {
            handle: Arc::clone(&successor),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: Some(forge_gateway::binding::Registration {
                org: "TestOrg".to_owned(),
                project: "fenced".to_owned(),
                session: "successor-id".to_owned(),
                account: AccountKey("Acct".to_owned()),
                provider: forge_primitives::account::Provider::Anthropic,
            }),
            session_id: "successor-id".to_owned(),
        },
    );
    ws.gateway.bindings.bind("TestOrg", "fenced", "successor-id", AccountKey("Acct".to_owned()));
    ws.remember_documents_root(&slot, Some("/successor/documents"));
    let successor_root = Some(PathBuf::from("/successor/documents"));
    assert_eq!(
        ws.remembered_documents_root(&slot),
        successor_root,
        "the control: the successor's root is remembered",
    );
    let domain = ws.register_domain_session(slot.clone(), None);
    domain.lock().configured_engine = Some(Engine::Cli);
    assert_eq!(
        domain.lock().configured_engine,
        Some(Engine::Cli),
        "the control: the successor's configured engine is recorded",
    );

    let mut settings = SessionLaunchSettings {
        settings: Some(serde_json::json!({"model": "caller-pin"})),
        ..SessionLaunchSettings::default()
    };
    let write = ws.stamp_respawn_overrides(&slot, "stale-id", &stale, &mut settings);
    assert!(write.is_none(), "a stale owner gets no remembered-root receipt");
    assert_eq!(
        settings
            .settings
            .as_ref()
            .and_then(|settings| settings.get("model"))
            .and_then(serde_json::Value::as_str),
        Some("caller-pin"),
        "the stale stamp leaves the caller's pinned model alone",
    );
    assert_eq!(
        ws.remembered_documents_root(&slot),
        successor_root,
        "the successor's remembered documents root survives the stale stamp",
    );
    assert_eq!(
        settings.engine.as_ref().map(|setting| setting.engine),
        Some(Engine::Forge),
        "the stale stamp resolves the built-in engine, so the record fence is load-bearing",
    );
    assert_eq!(
        domain.lock().configured_engine,
        Some(Engine::Cli),
        "the successor's configured engine survives the stale stamp",
    );
    {
        let pool = ws.pool.lock();
        let entry = pool.get(&slot).expect("the successor's pool entry survives");
        assert_eq!(
            entry.session_id, "successor-id",
            "the successor's pooled session id is unchanged",
        );
        assert_eq!(
            entry.registration.as_ref().map(|registration| registration.session.as_str()),
            Some("successor-id"),
            "the successor's registration is unchanged",
        );
    }
    let stamped = expected_documents_root(&cfg, &project_path);
    assert_eq!(
        settings.documents_root.as_deref(),
        stamped.to_str(),
        "the launch settings still carry the stamp even when the seat was superseded",
    );
    assert!(
        settings.env_overrides.is_empty(),
        "a stale owner returns before gateway env overrides are stamped: {:?}",
        settings.env_overrides,
    );
    assert_eq!(
        ws.gateway.bindings.binding_for("TestOrg", "fenced", "successor-id"),
        Some(AccountKey("Acct".to_owned())),
        "the successor's bound gateway session survives the stale stamp",
    );
    assert_eq!(
        ws.gateway.bindings.binding_for("TestOrg", "fenced", "stale-id"),
        None,
        "the stale stamp binds no session id",
    );

    let unpooled = SessionSlot::orchestrator("TestOrg", "unpooled");
    let mut unpooled_settings = SessionLaunchSettings::default();
    assert!(
        ws.stamp_respawn_overrides(&unpooled, "unpooled-id", &stale, &mut unpooled_settings)
            .is_none(),
        "a released seat gets no remembered-root receipt",
    );
    assert_eq!(
        ws.remembered_documents_root(&unpooled),
        None,
        "and leaves no remembered documents root behind",
    );
    assert!(
        !ws.session_documents_roots.lock().contains_key(&unpooled),
        "not even an empty remembered-root entry",
    );
}

/// The matching owner's respawn stamp remembers the new documents root
/// and moves the pool entry's session id and registration with it.
#[test]
fn the_matching_owners_respawn_stamp_remembers_the_root_and_updates_the_pool() {
    use forge_agent::client::{Engine, EngineScope, EngineSetting};

    let dir = tempfile::tempdir().expect("tempdir");
    let project_path = dir.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let cfg = dir.path().join("cfg");
    let mut project = loaded_project_with_roots("TestOrg", "owner", &project_path, Vec::new());
    project.engine = EngineSetting {
        engine: Engine::Cli,
        scope: EngineScope::Project { org: "TestOrg".to_owned(), project: "owner".to_owned() },
    };
    project.model = Some("claude-sonnet-5".to_owned());
    let ws = ws_with_loaded_projects(&cfg, vec![project]);
    let slot = SessionSlot::orchestrator("TestOrg", "owner");
    let (owner, _owner_rx) = Workspace::testing_stub_handle();
    let owner = Arc::new(owner);
    ws.pool.lock().insert(
        slot.clone(),
        PooledAgent {
            handle: Arc::clone(&owner),
            account: AccountKey("Acct".to_owned()),
            permission_mode: None,
            registration: Some(forge_gateway::binding::Registration {
                org: "TestOrg".to_owned(),
                project: "owner".to_owned(),
                session: "old-id".to_owned(),
                account: AccountKey("Acct".to_owned()),
                provider: forge_primitives::account::Provider::Anthropic,
            }),
            session_id: "old-id".to_owned(),
        },
    );
    ws.remember_documents_root(&slot, Some("/old/documents"));
    let domain = ws.register_domain_session(slot.clone(), None);
    assert_eq!(
        domain.lock().configured_engine,
        None,
        "the control: no engine is recorded before the stamp",
    );

    let mut settings = SessionLaunchSettings {
        settings: Some(serde_json::json!({"model": "caller-pin"})),
        ..SessionLaunchSettings::default()
    };
    let write = ws
        .stamp_respawn_overrides(&slot, "new-id", &owner, &mut settings)
        .expect("the matching owner's stamp returns the remembered-root receipt");
    assert_eq!(
        settings
            .settings
            .as_ref()
            .and_then(|settings| settings.get("model"))
            .and_then(serde_json::Value::as_str),
        Some("claude-sonnet-5"),
        "the live owner's stamp pins the project's model over the caller's pin",
    );
    let stamped = expected_documents_root(&cfg, &project_path);
    assert_eq!(
        ws.remembered_documents_root(&slot),
        Some(stamped),
        "the matching owner's stamp remembers the new derived root",
    );
    assert_eq!(
        domain.lock().configured_engine,
        Some(Engine::Cli),
        "the matching owner's stamp moves the seat's configured engine",
    );
    {
        let pool = ws.pool.lock();
        let entry = pool.get(&slot).expect("the pool entry survives");
        assert_eq!(
            entry.session_id, "new-id",
            "the pooled session id moves to the respawned occupant",
        );
        assert_eq!(
            entry.registration.as_ref().map(|registration| registration.session.as_str()),
            Some("new-id"),
            "and the registration follows the occupant",
        );
    }

    ws.rollback_documents_root(write);
    let listener_base = format!("http://127.0.0.1:{}", ws.gateway_port());
    assert_eq!(
        settings.env_overrides.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some(format!("{listener_base}/TestOrg/owner/new-id").as_str()),
        "the matching owner's stamp layers the gateway env overrides for the new id",
    );
    assert_eq!(
        ws.remembered_documents_root(&slot),
        Some(PathBuf::from("/old/documents")),
        "the receipt rolls the previous root back",
    );
}

/// **An earlier attempt's rollback cannot erase a later committed root.**
/// Each remembered-root write takes a fresh attempt token, so replaying a
/// race loser's rollback after the winner committed leaves the winner's
/// root intact.
#[test]
fn a_stale_documents_root_rollback_leaves_a_later_committed_write_intact() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
    let slot = SessionSlot::orchestrator("TestOrg", "race");
    let loser = ws.remember_documents_root(&slot, Some("/loser/documents"));
    ws.remember_documents_root(&slot, Some("/winner/documents"));

    ws.rollback_documents_root(loser);
    assert_eq!(
        ws.remembered_documents_root(&slot),
        Some(PathBuf::from("/winner/documents")),
        "the loser's rollback leaves the winner's committed root",
    );
}

/// A relative derived documents root names no root: `admitted_roots`
/// leaves it out the way the read treats it as absent, so a read can
/// never compare it against the process launch directory; a relative
/// configured entry is dropped the same way. An absolute derived root is
/// appended as before.
#[test]
fn admitted_roots_omits_a_relative_documents_root() {
    let configured = PathBuf::from("/configured/root");
    let relative = DocumentAccess {
        cwd: None,
        document_roots: vec![configured.clone()],
        documents_root: Some(PathBuf::from("relative/documents")),
    };
    assert_eq!(
        relative.admitted_roots(),
        vec![configured.clone()],
        "a relative derived root is treated as absent",
    );
    let mixed = DocumentAccess {
        cwd: None,
        document_roots: vec![PathBuf::from("relative/root"), configured.clone()],
        documents_root: Some(PathBuf::from("/config/projects/key/documents")),
    };
    assert_eq!(
        mixed.admitted_roots(),
        vec![configured.clone(), PathBuf::from("/config/projects/key/documents")],
        "a relative configured entry is dropped and the absolute derived root appended",
    );
    let absolute = DocumentAccess {
        cwd: None,
        document_roots: vec![configured.clone()],
        documents_root: Some(PathBuf::from("/config/projects/key/documents")),
    };
    assert_eq!(
        absolute.admitted_roots(),
        vec![configured, PathBuf::from("/config/projects/key/documents")],
        "an absolute derived root is appended as before",
    );
}
