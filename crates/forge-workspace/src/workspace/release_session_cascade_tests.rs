use super::*;
use crate::threads::ThreadEntry;
use forge_primitives::ThreadLiveness;
use std::time::SystemTime;
use tempfile::tempdir;

/// The `forge` project's orchestrator slot, the slot the fixtures in this
/// module release to trigger the cascade.
fn orchestrator_slot() -> SessionSlot {
    SessionSlot::orchestrator("Default", "forge")
}

fn fake_entry(label: &str) -> ThreadEntry {
    ThreadEntry {
        label: label.into(),
        charter: "test charter".into(),
        slot: SessionSlot::thread("Default", "forge", label),
        session_id: None,
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status: ThreadLiveness::Running,
        spawned_at: SystemTime::UNIX_EPOCH,
        spawned_by: orchestrator_slot(),
        needs_tag: false,
        is_git_repo_at_spawn: false,
        cwd: None,
        diagnostic: None,
        kick: None,
    }
}

fn make_workspace_dir() -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    write_forge_toml(
        dir.path(),
        "Default",
        &["Stargate"],
        "",
        &[("forge", "~/Projects/forge", None)],
        &[("Stargate", "t", &["claude-sonnet-5"], "anthropic", None)],
    );
    dir
}

/// `release_session_with_cascade` cascades thread termination when
/// the released session is a project's orchestrator: its slot carries the
/// orchestrator label and names a declared project. Threads' JSONLs persist
/// on disk (we don't delete them); only the in-memory live_threads
/// entries + the running session subprocesses are torn down.
#[tokio::test]
async fn release_session_on_orchestrator_cascades_threads() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let mut rx = workspace.subscribe_answerer();
    let (calls, mut heard) = tokio::sync::mpsc::unbounded_channel();
    workspace
        .install_browser_host(std::sync::Arc::new(crate::browser::testing::StubHost { calls }));

    let project = workspace.list_projects().into_iter().next().expect("forge project");
    let project_key = project.key.clone();
    let orchestrator_key = orchestrator_slot();

    // Insert two threads under the project.
    workspace.insert_live_thread(&project_key, fake_entry("r1"));
    workspace.insert_live_thread(&project_key, fake_entry("r2"));
    assert_eq!(workspace.list_live_threads(&project_key).len(), 2);

    // Release the orchestrator. Cascade fires before the orchestrator release
    // itself; threads' live_threads entries are gone afterward.
    workspace.release_session_with_cascade(&orchestrator_key);
    assert!(workspace.list_live_threads(&project_key).is_empty(), "threads must be cascade-closed");
    // **Every closed seat is ended and takes its tabs with it**, the
    // cascaded threads' included: the fleet hears the session-ended fact
    // for the orchestrator and each thread, and a replacement for each. **The
    // order is part of the contract**: a seat's end is told before its
    // replacement is asked for.
    let mut calls: Vec<(String, serde_json::Value)> = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Some((what, args))) = tokio::time::timeout(left, heard.recv()).await else {
            break;
        };
        match what.as_str() {
            "replace_seat" | "session_ended" => calls.push((what, args)),
            other => panic!("unexpected fleet call {other}"),
        }
        let count = |name: &str| calls.iter().filter(|(what, _)| what == name).count();
        if count("replace_seat") >= 3 && count("session_ended") >= 3 {
            break;
        }
    }
    let named = |name: &str| -> Vec<serde_json::Value> {
        calls.iter().filter(|(what, _)| what == name).map(|(_, args)| args.clone()).collect()
    };
    let replaced = named("replace_seat");
    let ended = named("session_ended");
    assert_eq!(replaced.len(), 3, "every closed seat is replaced: {replaced:?}");
    assert_eq!(ended.len(), 3, "and every one is ended: {ended:?}");
    assert!(
        replaced.contains(&serde_json::json!(orchestrator_key)),
        "the orchestrator's seat is replaced: {replaced:?}",
    );
    assert!(
        ended.contains(&serde_json::json!(orchestrator_key)),
        "the orchestrator's end is told, not inferred: {ended:?}",
    );
    for (at, (what, seat)) in calls.iter().enumerate() {
        if what != "session_ended" {
            continue;
        }
        let replaced_at =
            calls.iter().position(|(other, args)| other == "replace_seat" && args == seat);
        assert!(
            replaced_at.is_some_and(|replaced_at| replaced_at > at),
            "seat {seat} is ended before its replacement is asked for",
        );
    }

    // Drain the channel and confirm we saw a Removed
    // ThreadStatusChanged for each thread.
    let mut removed_count = 0;
    while let Ok(frame) = rx.try_recv() {
        if let SessionUpdate::ThreadStatusChanged { action, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
            && action == crate::protocol::ThreadStatusAction::Removed
        {
            removed_count += 1;
        }
    }
    assert_eq!(removed_count, 2, "two Removed events fire for the two threads");
}

/// **The release is announced before anything is torn down** (#1930).
/// A viewer marks the seat from this frame, so it has to be out ahead of
/// the cascade: announced after, an orchestrator's row would keep reading as
/// working for exactly the seconds the teardown takes - and a close made
/// from another view has no other frame at all.
#[tokio::test]
async fn a_release_is_announced_before_the_cascade_runs() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let mut rx = workspace.subscribe_answerer();

    let project = workspace.list_projects().into_iter().next().expect("forge project");
    let project_key = project.key.clone();
    let orchestrator_key = orchestrator_slot();
    workspace.insert_live_thread(&project_key, fake_entry("r1"));

    workspace.release_session_with_cascade(&orchestrator_key);

    let announced: Vec<SessionUpdate> = std::iter::from_fn(|| rx.try_recv().ok())
        .map(|frame| std::sync::Arc::unwrap_or_clone(frame.update))
        .collect();
    let first = announced.first().expect("the release announces something");
    assert!(
        matches!(first, SessionUpdate::Releasing { key } if key == &orchestrator_key),
        "the orchestrator's release is the first thing announced: {first:?}",
    );
    assert!(
        announced.iter().any(|update| matches!(
            update,
            SessionUpdate::ThreadStatusChanged { action, .. }
                if *action == crate::protocol::ThreadStatusAction::Removed
        )),
        "and the cascade's own removal follows it: {announced:?}",
    );
}

/// **The cascade clears the cached vault approvals of every seat it
/// ends**: the orchestrator's own, each live thread's, and each stranded
/// thread row's - and leaves other seats' entries alone.
#[tokio::test]
async fn release_session_with_cascade_clears_its_threads_cached_approvals() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
    let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
    workspace.test_install_vault_session(Arc::clone(&session));
    let project = workspace.list_projects().into_iter().next().expect("forge project");
    let project_key = project.key.clone();
    let orchestrator = orchestrator_slot();
    let live = SessionSlot::thread("Default", "forge", "live");
    let stranded = SessionSlot::thread("Default", "forge", "stranded");
    let other = SessionSlot::thread("Default", "forge", "bystander");
    session.test_seed_item_approval(&orchestrator, "item-1", None, "rev-1");
    session.test_seed_item_approval(&live, "item-2", None, "rev-2");
    session.test_seed_item_approval(&stranded, "item-3", None, "rev-3");
    session.test_seed_item_approval(&other, "item-4", None, "rev-4");
    workspace.insert_live_thread(&project_key, fake_entry("live"));
    workspace.seed_test_thread_row(&project_key, "stranded");

    workspace.release_session_with_cascade(&orchestrator);

    assert!(
        !session.test_has_seat_approvals(&orchestrator),
        "the orchestrator's own cached approvals are cleared",
    );
    assert!(
        !session.test_has_seat_approvals(&live),
        "the live thread's cached approvals are cleared",
    );
    assert!(
        !session.test_has_seat_approvals(&stranded),
        "the stranded row's cached approvals are cleared",
    );
    assert!(
        session.test_has_seat_approvals(&other),
        "a seat the cascade did not end keeps its cached approvals",
    );
}

/// `release_session_with_cascade` on a non-orchestrator (or unknown) session
/// is a plain release with NO cascade. Confirms the cascade is gated on
/// "session is an orchestrator of some project."
#[tokio::test]
async fn release_session_on_non_orchestrator_does_not_cascade() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

    let project_key = workspace.list_projects().into_iter().next().expect("forge").key;
    workspace.insert_live_thread(&project_key, fake_entry("r1"));

    // A thread of the very project the orchestrator slot above names: it
    // resolves, so only the label keeps the cascade off.
    let unknown = SessionSlot::thread("Default", "forge", "r1");
    workspace.release_session_with_cascade(&unknown);
    assert_eq!(
        workspace.list_live_threads(&project_key).len(),
        1,
        "non-orchestrator release must not cascade"
    );
}

/// The cascade is gated on the slot's own label, not on where the
/// session sits in the catalog. A thread whose Connected landed it
/// at `catalog[0]` is still a thread, so closing it must not drain
/// its peers; the orchestrator's slot, released with the same catalog order,
/// still cascades.
#[tokio::test]
async fn release_session_cascades_when_thread_sits_at_catalog_head() {
    let dir = make_workspace_dir();
    let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

    let project = workspace.list_projects().into_iter().next().expect("forge project");
    let project_key = project.key.clone();
    let project_path = project.path.to_string_lossy().into_owned();

    // Seed the orchestrator FIRST, then the thread. record_connected_session
    // inserts at index 0, so after both calls catalog[0] is the
    // thread and catalog[1] is the orchestrator.
    let orchestrator_key = orchestrator_slot();
    let thread_key = SessionSlot::thread("Default", "forge", "reviewer");
    workspace.record_connected_session(&project_path, &orchestrator_key.display(), None);
    workspace.record_connected_session(&project_path, &thread_key.display(), None);
    workspace.insert_live_thread(&project_key, fake_entry("reviewer"));

    // Sanity: catalog head is the thread, not the orchestrator.
    let projects_now = workspace.list_projects();
    let first_session = &projects_now[0].sessions[0].session;
    assert_eq!(
        first_session.as_str(),
        thread_key.display(),
        "catalog[0] must be the thread for the discrimination to bite"
    );

    // Closing the THREAD: its slot carries the thread's label, so
    // nothing reads it as its orchestrator however the registry is ordered.
    workspace.release_session_with_cascade(&thread_key);
    assert_eq!(
        workspace.list_live_threads(&project_key).len(),
        1,
        "a thread's slot is never mistaken for its orchestrator, whatever the catalog order"
    );

    // Release the ORCHESTRATOR, with the catalog still ordering the thread
    // first: the label is what cascades.
    workspace.release_session_with_cascade(&orchestrator_key);

    assert!(
        workspace.list_live_threads(&project_key).is_empty(),
        "orchestrator release must cascade even when a thread sits at catalog[0]"
    );
}
