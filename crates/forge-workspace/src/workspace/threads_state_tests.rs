use super::*;
use crate::threads::ThreadEntry;
use forge_primitives::ThreadLiveness;
use std::time::SystemTime;

fn fake_entry(label: &str, key: &str) -> ThreadEntry {
    ThreadEntry {
        label: label.into(),
        charter: "test charter".into(),
        slot: SessionSlot::from_str_for_test(key),
        session_id: None,
        spawn_nonce: crate::threads::test_spawn_nonce(),
        status: ThreadLiveness::Running,
        spawned_at: SystemTime::UNIX_EPOCH,
        spawned_by: SessionSlot::from_str_for_test("orchestrator-uuid"),
        needs_tag: false,
        is_git_repo_at_spawn: false,
        cwd: None,
        diagnostic: None,
        kick: None,
    }
}

#[test]
fn live_threads_starts_empty() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    assert!(ws.list_live_threads(&project).is_empty());
}

/// A store that is not open is not "no rows": the collision guard
/// refuses on the unknown rather than admitting another project's
/// path.
#[test]
fn a_collision_refuses_when_a_projects_rows_cannot_be_read() {
    let (ws, _rx) = Workspace::testing_stub();
    ws.seed_test_project("proj-a", "/tmp/proj-a-unreadable");
    ws.seed_test_project("proj-b", "/tmp/proj-b-unreadable");
    let own = ws.project_key_for_name("proj-a").expect("proj-a");

    let collision = ws.worktree_collision(
        std::path::Path::new("/tmp/proj-b-unreadable/.claude/worktrees/shared"),
        &own,
        "shared",
        WorktreeOp::Spawn,
    );

    let reason = collision.expect("an unreadable store refuses the path");
    assert!(
        reason.contains("could not read the thread rows"),
        "the refusal names the unknown it is refusing on: {reason}",
    );
}

/// The claim on a composed path is repository-wide and atomic: one
/// owner at a time, re-entrant only for the same project and label.
#[test]
fn a_worktree_claim_admits_one_owner_across_projects() {
    let (ws, _rx) = Workspace::testing_stub();
    let path = std::path::Path::new("/tmp/claimed-worktree");
    let proj_a = ProjectKey::new("proj-a");
    let proj_b = ProjectKey::new("proj-b");

    let first =
        ws.claim_worktree(path, &proj_a, "shared", WorktreeOp::Spawn).expect("the first claim");
    let reentrant = ws
        .claim_worktree(path, &proj_a, "shared", WorktreeOp::Spawn)
        .expect("the same owner may claim twice: a resume's ensure and the core's insert");
    let refused = ws
        .claim_worktree(path, &proj_b, "shared", WorktreeOp::Spawn)
        .expect_err("another project cannot claim the same path");
    assert!(refused.contains("thread 'shared'"), "the refusal names the holder: {refused}");
    assert!(refused.contains("proj-a"), "and its project: {refused}");
    let despawn = ws
        .claim_worktree(path, &proj_a, "shared", WorktreeOp::Despawn)
        .expect_err("the same owner and label under another operation cannot enter");
    assert!(
        despawn.contains("is in use by the thread 'shared'"),
        "the refusal says the spawn holds it: {despawn}",
    );

    drop(reentrant);
    ws.claim_worktree(path, &proj_b, "shared", WorktreeOp::Spawn)
        .expect_err("the first claim is still held");
    drop(first);
    ws.claim_worktree(path, &proj_b, "shared", WorktreeOp::Spawn)
        .expect("free once every claim is released");
}

/// A re-entrant Spawn claim (the owner has two in flight) still holds the
/// path against others: a rollback deciding whether its minted tree is its
/// own must not discard a worktree another spawn holds.
#[test]
fn a_reentrant_spawn_claim_still_holds_the_worktree_elsewhere() {
    let (ws, _rx) = Workspace::testing_stub();
    let path = std::path::Path::new("/tmp/reentrant-claimed-worktree");
    let proj = ProjectKey::new("proj-a");
    let first =
        ws.claim_worktree(path, &proj, "shared", WorktreeOp::Spawn).expect("the first claim");
    let second = ws
        .claim_worktree(path, &proj, "shared", WorktreeOp::Spawn)
        .expect("the same owner may claim twice");
    assert!(
        ws.worktree_held_elsewhere(path, &proj, "shared").is_some(),
        "a second in-flight spawn of the same label still holds the path"
    );
    drop(second);
    assert!(
        ws.worktree_held_elsewhere(path, &proj, "shared").is_none(),
        "the single remaining claim is the caller's own"
    );
    drop(first);
}

/// A refused spawn's rollback turns its claim into the discard claim
/// before deciding: the path stays closed to a re-entrant spawn of the
/// same owner and label until the guard drops, and the caller's own
/// discard claim is not held elsewhere.
#[test]
fn a_discard_claim_refuses_a_reentrant_spawn_until_it_drops() {
    let (ws, _rx) = Workspace::testing_stub();
    let path = std::path::Path::new("/tmp/discard-claimed-worktree");
    let proj = ProjectKey::new("proj-a");
    let guard =
        ws.claim_worktree(path, &proj, "shared", WorktreeOp::Spawn).expect("the spawn claim");
    assert!(
        ws.begin_worktree_discard(Some(&guard), &proj, "shared"),
        "the sole spawn claim turns into the discard claim"
    );
    assert!(
        ws.worktree_held_elsewhere(path, &proj, "shared").is_none(),
        "the caller's own discard claim is not held elsewhere"
    );
    let refused = ws
        .claim_worktree(path, &proj, "shared", WorktreeOp::Spawn)
        .expect_err("a re-entrant spawn of the same label cannot enter the discard");
    assert!(refused.contains("shared"), "the refusal names the holder: {refused}");
    drop(guard);
    ws.claim_worktree(path, &proj, "shared", WorktreeOp::Spawn)
        .expect("free once the discard guard drops");
}

#[test]
fn insert_then_list_returns_entry() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    ws.insert_live_thread(&project, fake_entry("reviewer", "abc"));
    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].label, "reviewer");
}

#[test]
fn remove_latest_by_label_picks_most_recent_duplicate() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    ws.insert_live_thread(&project, fake_entry("dup", "old"));
    ws.insert_live_thread(&project, fake_entry("dup", "new"));
    let removed = ws.remove_latest_thread(&project, "dup");
    assert_eq!(removed.unwrap().slot.label(), "new");
    assert_eq!(ws.list_live_threads(&project).len(), 1);
}

#[test]
fn remove_returns_none_when_missing() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    assert!(ws.remove_latest_thread(&project, "missing").is_none());
}

/// The atomic guard rejects a second insert for a live label (holding
/// the lock across the check + push closes the concurrent-dispatch
/// TOCTOU) and hands back the existing thread.
#[test]
fn insert_if_label_absent_rejects_duplicate_label() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    assert!(
        ws.insert_live_thread_if_label_absent(&project, fake_entry("reviewer", "first"), None)
            .is_ok(),
        "the first insert for a label wins",
    );
    let existing = ws
        .insert_live_thread_if_label_absent(&project, fake_entry("reviewer", "second"), None)
        .expect_err("a second live thread for the same label is rejected");
    let existing = match existing {
        LiveThreadRefusal::LabelLive(session_key) => session_key,
        LiveThreadRefusal::CleanupPending => panic!("no despawn cleanup is in flight"),
        LiveThreadRefusal::AtCap { .. } => panic!("no cap was supplied"),
    };
    assert_eq!(existing.label(), "first", "the live holder is returned");
    assert_eq!(ws.list_live_threads(&project).len(), 1, "no duplicate is inserted");
}

/// A `Failed` entry does not hold its label - the atomic guard lets
/// its label be re-spawned (parity with `live_thread_with_label`) and
/// supersedes the tombstone, so one entry remains and the by-slot reads
/// reach the new one instead of the Failed tombstone.
#[test]
fn insert_if_label_absent_allows_reinsert_over_failed() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let mut failed = fake_entry("reviewer", "dead");
    failed.status = ThreadLiveness::Failed;
    ws.insert_live_thread(&project, failed);
    let superseded = ws
        .insert_live_thread_if_label_absent(&project, fake_entry("reviewer", "fresh"), None)
        .expect("a Failed entry does not block a re-spawn of its label");
    assert_eq!(superseded.len(), 1, "the superseded tombstone is handed back for restore");
    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the Failed tombstone went with the spawn that superseded it");
    assert_eq!(
        entries[0].slot,
        SessionSlot::from_str_for_test("fresh"),
        "the spawn's own entry is what remains",
    );
}

/// **A spawn supersedes a heal's tombstone rather than sitting beside
/// it.** A same-label spawn is admitted because a `Restarting` entry is
/// not live while the cap still counts it; leaving the tombstone would
/// count the slot twice, and the heal's timer aborts on the live label,
/// so it would hold a cap slot for the rest of the run.
#[test]
fn insert_if_label_absent_supersedes_a_restarting_tombstone() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let mut tombstone = fake_entry("reviewer", "w1");
    tombstone.status = ThreadLiveness::Restarting;
    ws.insert_live_thread(&project, tombstone);

    ws.insert_live_thread_if_label_absent(&project, fake_entry("reviewer", "w1"), None)
        .expect("a Restarting tombstone does not hold the label");

    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the tombstone went with the spawn that superseded it");
    assert_eq!(entries[0].status, ThreadLiveness::Running, "the spawn's own entry is what remains");
    assert_eq!(ws.count_live_threads(&project), 1, "and the cap counts the slot once");
}

/// The Failed tombstone a spawn superseded is recorded under the spawn's
/// slot: a later rollback takes it once, and a terminal transition drops
/// it so it cannot be restored under a live thread.
#[test]
fn a_superseded_tombstone_is_taken_once_and_cleared_by_terminal_transitions() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let mut failed = fake_entry("reviewer", "dead");
    failed.status = ThreadLiveness::Failed;
    failed.diagnostic = Some("first spawn failed".to_owned());
    ws.insert_live_thread(&project, failed);
    let mut fresh = fake_entry("reviewer", "fresh");
    fresh.session_id = Some(forge_primitives::SessionId::new("fresh-session"));
    let slot = fresh.slot.clone();
    let spawn_nonce = fresh.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, fresh, None).expect("admitted");
    let taken = ws.take_superseded_tombstones(&slot, spawn_nonce);
    assert_eq!(
        taken.len(),
        1,
        "the superseded Failed tombstone is recorded under the spawn's slot and stable identity"
    );
    assert_eq!(taken[0].status, ThreadLiveness::Failed);
    assert_eq!(taken[0].diagnostic.as_deref(), Some("first spawn failed"));
    assert!(
        ws.take_superseded_tombstones(&slot, spawn_nonce).is_empty(),
        "the record is taken once"
    );

    for to_running in [true, false] {
        let (ws, _rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        let mut failed = fake_entry("reviewer", "dead");
        failed.status = ThreadLiveness::Failed;
        ws.insert_live_thread(&project, failed);
        let mut fresh = fake_entry("reviewer", "fresh");
        fresh.session_id = Some(forge_primitives::SessionId::new("fresh-session"));
        let slot = fresh.slot.clone();
        let spawn_nonce = fresh.spawn_nonce;
        ws.insert_live_thread_if_label_absent(&project, fresh, None).expect("admitted");
        if to_running {
            transition_thread_to_running(
                &ws,
                &project,
                &slot,
                spawn_nonce,
                TagWriteResult::Succeeded,
            );
        } else {
            transition_thread_to_failed(&ws, &project, &slot, Some("second failed".to_owned()));
        }
        assert!(
            ws.take_superseded_tombstones(&slot, spawn_nonce).is_empty(),
            "a terminal transition clears the recorded superseded tombstone",
        );
    }
}

/// A rewrite of `entry.session_id`, as `note_thread_session_id` does when
/// the CLI adopts another id at `Connected` or a `/clear` replaces the
/// occupant, leaves the tombstone record, the transition and the rollback
/// bound to the spawn that admitted the entry.
#[test]
fn a_session_id_rewrite_keeps_the_record_and_rollback_bound_to_the_spawn() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let mut failed = fake_entry("reviewer", "dead");
    failed.status = ThreadLiveness::Failed;
    failed.diagnostic = Some("first spawn failed".to_owned());
    failed.session_id = Some(forge_primitives::SessionId::new("dead-session"));
    ws.insert_live_thread(&project, failed);
    let mut fresh = fake_entry("reviewer", "fresh");
    fresh.session_id = Some(forge_primitives::SessionId::new("fresh-session"));
    let slot = fresh.slot.clone();
    let spawn_nonce = fresh.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, fresh, None).expect("admitted");
    // The CLI adopts another id after the spawn admitted the entry.
    for entry in ws.live_threads.lock().values_mut().flatten() {
        if entry.slot == slot {
            entry.session_id = Some(forge_primitives::SessionId::new("adopted-session"));
        }
    }
    transition_thread_to_running(&ws, &project, &slot, spawn_nonce, TagWriteResult::Succeeded);
    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the entry survives the rewrite and transition");
    assert_eq!(entries[0].status, ThreadLiveness::Running);
    assert_eq!(
        entries[0].session_id.as_ref().map(forge_primitives::SessionId::as_str),
        Some("adopted-session"),
    );
    assert!(
        ws.take_superseded_tombstones(&slot, spawn_nonce).is_empty(),
        "the transition clears the record under the spawn's stable identity",
    );

    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let mut failed = fake_entry("reviewer", "dead");
    failed.status = ThreadLiveness::Failed;
    failed.diagnostic = Some("first spawn failed".to_owned());
    failed.session_id = Some(forge_primitives::SessionId::new("dead-session"));
    ws.insert_live_thread(&project, failed);
    let mut fresh = fake_entry("reviewer", "fresh");
    fresh.session_id = Some(forge_primitives::SessionId::new("fresh-session"));
    let slot = fresh.slot.clone();
    let spawn_nonce = fresh.spawn_nonce;
    let superseded =
        ws.insert_live_thread_if_label_absent(&project, fresh, None).expect("admitted");
    for entry in ws.live_threads.lock().values_mut().flatten() {
        if entry.slot == slot {
            entry.session_id = Some(forge_primitives::SessionId::new("adopted-session"));
        }
    }
    let removed = ws
        .roll_back_spawn(&project, "reviewer", &slot, spawn_nonce, superseded)
        .expect("the spawn is still identified after the id rewrite");
    assert_eq!(removed.slot, slot);
    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the Failed tombstone is restored once");
    assert_eq!(entries[0].status, ThreadLiveness::Failed);
    assert_eq!(entries[0].diagnostic.as_deref(), Some("first spawn failed"));
    assert_eq!(
        entries[0].session_id.as_ref().map(forge_primitives::SessionId::as_str),
        Some("dead-session"),
        "the restored tombstone is the one the spawn superseded",
    );
    assert!(
        ws.take_superseded_tombstones(&slot, spawn_nonce).is_empty(),
        "the rollback took the record once",
    );
}

/// A refused spawn's rollback removes the exact entry it admitted and
/// restores the Failed tombstone it superseded; when a close removed the
/// entry in between, it does nothing and no tombstone comes back.
#[test]
fn a_spawn_rollback_identifies_its_entry_and_skips_a_closed_label() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let mut failed = fake_entry("reviewer", "dead");
    failed.status = ThreadLiveness::Failed;
    failed.diagnostic = Some("first spawn failed".to_owned());
    ws.insert_live_thread(&project, failed);
    let mut fresh = fake_entry("reviewer", "fresh");
    fresh.session_id = Some(forge_primitives::SessionId::new("fresh-session"));
    let slot = fresh.slot.clone();
    let spawn_nonce = fresh.spawn_nonce;
    let superseded =
        ws.insert_live_thread_if_label_absent(&project, fresh, None).expect("admitted");
    let removed = ws
        .roll_back_spawn(&project, "reviewer", &slot, spawn_nonce, superseded)
        .expect("the admitted entry is rolled back");
    assert_eq!(removed.slot, slot, "the removed entry is the admitted one");
    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the Failed tombstone is restored once");
    assert_eq!(entries[0].status, ThreadLiveness::Failed);
    assert_eq!(entries[0].diagnostic.as_deref(), Some("first spawn failed"));

    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let mut failed = fake_entry("reviewer", "dead");
    failed.status = ThreadLiveness::Failed;
    ws.insert_live_thread(&project, failed);
    let mut fresh = fake_entry("reviewer", "fresh");
    fresh.session_id = Some(forge_primitives::SessionId::new("fresh-session"));
    let slot = fresh.slot.clone();
    let spawn_nonce = fresh.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, fresh, None).expect("admitted");
    let closed =
        ws.remove_latest_thread(&project, "reviewer").expect("the close removed the entry");
    assert_eq!(closed.slot, slot);
    assert!(
        ws.roll_back_spawn(&project, "reviewer", &slot, spawn_nonce, Vec::new()).is_none(),
        "an entry that is already gone is not rolled back"
    );
    assert!(ws.list_live_threads(&project).is_empty(), "and no tombstone is restored");
}

/// A stale rollback names its own spawn identity: when the slot's Failed
/// tombstone was superseded by a newer spawn of the same label, rolling
/// back the earlier occupant removes nothing, leaves the newer entry
/// standing and leaves the newer spawn's record for its own rollback.
#[test]
fn a_rollback_for_an_earlier_occupant_leaves_the_newer_entry() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let slot = SessionSlot::from_str_for_test("reviewer");
    let mut earlier = fake_entry("reviewer", "reviewer");
    earlier.status = ThreadLiveness::Failed;
    earlier.session_id = Some(forge_primitives::SessionId::new("old-session"));
    earlier.diagnostic = Some("earlier spawn failed".to_owned());
    let earlier_nonce = earlier.spawn_nonce;
    ws.insert_live_thread(&project, earlier);
    let mut fresh = fake_entry("reviewer", "reviewer");
    fresh.session_id = Some(forge_primitives::SessionId::new("fresh-session"));
    let fresh_nonce = fresh.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, fresh, None).expect("admitted");

    assert!(
        ws.roll_back_spawn(&project, "reviewer", &slot, earlier_nonce, Vec::new()).is_none(),
        "the stale rollback for the earlier occupant removes no entry",
    );
    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the newer entry stands alone");
    assert_eq!(
        entries[0].session_id.as_ref().map(forge_primitives::SessionId::as_str),
        Some("fresh-session"),
    );
    assert_eq!(
        ws.take_superseded_tombstones(&slot, fresh_nonce).len(),
        1,
        "the newer spawn's recorded tombstone stays for its own rollback",
    );
    assert!(
        ws.take_superseded_tombstones(&slot, earlier_nonce).is_empty(),
        "the stale rollback took no record",
    );
}

#[test]
fn drain_for_project_clears_and_returns_all() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    ws.insert_live_thread(&project, fake_entry("a", "k1"));
    ws.insert_live_thread(&project, fake_entry("b", "k2"));
    let drained = ws.drain_live_threads(&project);
    assert_eq!(drained.len(), 2);
    assert!(ws.list_live_threads(&project).is_empty());
}
