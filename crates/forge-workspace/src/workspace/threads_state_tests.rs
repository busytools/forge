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
    let second = ws
        .claim_worktree(path, &proj, "shared", WorktreeOp::Spawn)
        .expect("the same owner may claim twice");
    assert!(
        !ws.begin_worktree_discard(Some(&guard), &proj, "shared"),
        "a claim held twice is not the caller's to discard"
    );
    assert!(
        ws.worktree_held_elsewhere(path, &proj, "shared").is_some(),
        "the re-entrant spawn of the same label still holds the path elsewhere"
    );
    drop(second);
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

/// A discard claim's refusal reads as the transient state it is: the
/// worktree is being removed until the rollback finishes, so callers get
/// a retry message rather than a permanent in-use conflict.
#[test]
fn a_discard_claim_refusal_reads_as_transient() {
    let (ws, _rx) = Workspace::testing_stub();
    let path = std::path::Path::new("/tmp/transient-discard-worktree");
    let proj = ProjectKey::new("proj-a");
    let guard =
        ws.claim_worktree(path, &proj, "shared", WorktreeOp::Spawn).expect("the spawn claim");
    assert!(ws.begin_worktree_discard(Some(&guard), &proj, "shared"));

    let refused = ws
        .claim_worktree(path, &proj, "shared", WorktreeOp::Spawn)
        .expect_err("a re-entrant spawn cannot enter the discard");
    assert!(refused.is_transient(), "the discard refusal is the transient state: {refused}");
    assert!(
        refused.contains("is being removed after a refused spawn"),
        "the message says what is happening: {refused}",
    );
    assert!(
        refused.contains("retry once the rollback finishes"),
        "and that the state clears on its own: {refused}",
    );
    let collision = ws
        .worktree_collision(path, &proj, "shared", WorktreeOp::Spawn)
        .expect("the discard claim is a collision for the spawn");
    assert!(collision.is_transient(), "the collision carries the same transient state");
    drop(guard);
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

/// **A superseded `Restarting` prior loses its own tombstone record too.**
/// The record was keyed by the prior spawn's identity, and the prior can
/// never have it restored once a fresh spawn replaced it, so the insert
/// that retires the entry retires its record in the same lock.
#[test]
fn insert_if_label_absent_retires_the_restarting_priors_tombstone_record() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let slot = SessionSlot::from_str_for_test("reviewer");
    let mut failed = fake_entry("reviewer", "reviewer");
    failed.status = ThreadLiveness::Failed;
    failed.diagnostic = Some("earlier failure".to_owned());
    ws.insert_live_thread(&project, failed);
    // The prior spawn supersedes the Failed tombstone, so it carries a
    // record of its own; the heal then marks it Restarting.
    let mut prior = fake_entry("reviewer", "reviewer");
    prior.status = ThreadLiveness::Failed;
    prior.session_id = Some(forge_primitives::SessionId::new("prior-session"));
    let prior_nonce = prior.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, prior, None)
        .expect("the prior spawn is admitted over the Failed tombstone");
    let _ = ws.mark_thread_restarting(&project, &slot);
    assert!(
        ws.superseded_tombstones.lock().contains_key(&(slot.clone(), prior_nonce)),
        "precondition: the Restarting prior carries a tombstone record",
    );

    ws.insert_live_thread_if_label_absent(&project, fake_entry("reviewer", "reviewer"), None)
        .expect("a Restarting entry does not hold the label");

    assert!(
        !ws.superseded_tombstones.lock().contains_key(&(slot.clone(), prior_nonce)),
        "the superseded Restarting prior's record is retired with it",
    );
    assert_eq!(ws.list_live_threads(&project).len(), 1, "only the fresh spawn stands");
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
            transition_thread_to_failed(
                &ws,
                &project,
                &slot,
                spawn_nonce,
                Some("second failed".to_owned()),
            );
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

/// A later spawn of the same slot with its own superseded Failed tombstone:
/// the early spawn's entry is removed and its record retired, then the
/// later spawn is admitted over a fresh Failed tombstone with the same
/// label. Returns the workspace, project, slot and both spawn identities.
fn two_spawns_of_one_slot() -> (Arc<Workspace>, ProjectKey, SessionSlot, u64, u64) {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let slot = SessionSlot::from_str_for_test("reviewer");
    let mut early_tombstone = fake_entry("reviewer", "reviewer");
    early_tombstone.status = ThreadLiveness::Failed;
    early_tombstone.diagnostic = Some("old failure".to_owned());
    ws.insert_live_thread(&project, early_tombstone);
    let mut early = fake_entry("reviewer", "reviewer");
    early.session_id = Some(forge_primitives::SessionId::new("early-session"));
    early.status = ThreadLiveness::Spawning;
    let early_nonce = early.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, early, None)
        .expect("the early spawn is admitted");
    let removed = ws
        .take_live_thread_by_identity(&project, "reviewer", &slot, early_nonce)
        .expect("the early spawn's exact entry is removed");
    assert_eq!(removed.spawn_nonce, early_nonce);
    assert!(
        ws.take_superseded_tombstones(&slot, early_nonce).is_empty(),
        "removing the exact entry retires its tombstone record in the same lock",
    );
    let mut later_tombstone = fake_entry("reviewer", "reviewer");
    later_tombstone.status = ThreadLiveness::Failed;
    later_tombstone.diagnostic = Some("later failure".to_owned());
    ws.insert_live_thread(&project, later_tombstone);
    let mut later = fake_entry("reviewer", "reviewer");
    later.session_id = Some(forge_primitives::SessionId::new("later-session"));
    later.status = ThreadLiveness::Spawning;
    let later_nonce = later.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, later, None)
        .expect("the later spawn is admitted");
    (ws, project, slot, early_nonce, later_nonce)
}

/// A stale Running transition for an earlier spawn leaves the later
/// occupant of the slot and its superseded-tombstone record untouched: the
/// transition matches slot AND spawn identity, so a tag task that outlived
/// its spawn cannot flip the occupant that replaced it or take its record.
#[test]
fn a_stale_running_transition_leaves_the_later_occupant_and_its_record() {
    let (ws, project, slot, early_nonce, later_nonce) = two_spawns_of_one_slot();

    transition_thread_to_running(&ws, &project, &slot, early_nonce, TagWriteResult::Succeeded);

    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the later occupant stands alone");
    assert_eq!(entries[0].spawn_nonce, later_nonce);
    assert_eq!(
        entries[0].status,
        ThreadLiveness::Spawning,
        "the stale transition does not flip the later occupant",
    );
    assert_eq!(
        ws.take_superseded_tombstones(&slot, later_nonce).len(),
        1,
        "the stale transition does not clear the later spawn's record",
    );
    assert!(
        ws.take_superseded_tombstones(&slot, early_nonce).is_empty(),
        "the earlier spawn's record was retired with its entry",
    );
}

/// A stale Failed transition for an earlier spawn leaves the later
/// occupant and its record untouched, with no diagnostic painted on the
/// occupant that replaced it.
#[test]
fn a_stale_failed_transition_leaves_the_later_occupant_and_its_record() {
    let (ws, project, slot, early_nonce, later_nonce) = two_spawns_of_one_slot();

    transition_thread_to_failed(
        &ws,
        &project,
        &slot,
        early_nonce,
        Some("stale failure".to_owned()),
    );

    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the later occupant stands alone");
    assert_eq!(entries[0].spawn_nonce, later_nonce);
    assert_eq!(
        entries[0].status,
        ThreadLiveness::Spawning,
        "the stale transition does not repaint the later occupant Failed",
    );
    assert!(entries[0].diagnostic.is_none(), "and paints no diagnostic on it");
    assert_eq!(
        ws.take_superseded_tombstones(&slot, later_nonce).len(),
        1,
        "the stale transition does not clear the later spawn's record",
    );
}

/// Two spawns of one slot that ran under the same session id cannot share
/// a tombstone record: the record is keyed by spawn identity, so a clear
/// for the earlier spawn leaves the later spawn's record alone - the ABA a
/// session-id key allowed once the guard was released.
#[test]
fn a_clear_for_an_earlier_spawn_under_the_same_session_id_keeps_the_later_record() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let slot = SessionSlot::from_str_for_test("reviewer");
    let mut dead = fake_entry("reviewer", "reviewer");
    dead.status = ThreadLiveness::Failed;
    dead.session_id = Some(forge_primitives::SessionId::new("shared-session"));
    ws.insert_live_thread(&project, dead);
    let mut early = fake_entry("reviewer", "reviewer");
    early.session_id = Some(forge_primitives::SessionId::new("shared-session"));
    early.status = ThreadLiveness::Spawning;
    let early_nonce = early.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, early, None)
        .expect("the early spawn is admitted");
    transition_thread_to_running(&ws, &project, &slot, early_nonce, TagWriteResult::Succeeded);
    assert!(
        ws.take_superseded_tombstones(&slot, early_nonce).is_empty(),
        "the transition clears the early spawn's record",
    );
    let removed = ws
        .take_live_thread_by_identity(&project, "reviewer", &slot, early_nonce)
        .expect("the early spawn's exact entry is removed");
    assert_eq!(removed.spawn_nonce, early_nonce);

    let mut dead_later = fake_entry("reviewer", "reviewer");
    dead_later.status = ThreadLiveness::Failed;
    dead_later.session_id = Some(forge_primitives::SessionId::new("shared-session"));
    ws.insert_live_thread(&project, dead_later);
    let mut later = fake_entry("reviewer", "reviewer");
    later.session_id = Some(forge_primitives::SessionId::new("shared-session"));
    later.status = ThreadLiveness::Spawning;
    let later_nonce = later.spawn_nonce;
    ws.insert_live_thread_if_label_absent(&project, later, None)
        .expect("the later spawn is admitted");

    transition_thread_to_running(&ws, &project, &slot, early_nonce, TagWriteResult::Succeeded);

    let entries = ws.list_live_threads(&project);
    assert_eq!(entries.len(), 1, "the later occupant stands alone");
    assert_eq!(entries[0].spawn_nonce, later_nonce);
    assert_eq!(entries[0].status, ThreadLiveness::Spawning);
    assert_eq!(
        ws.take_superseded_tombstones(&slot, later_nonce).len(),
        1,
        "the later spawn's record survives a clear keyed by the earlier spawn - even under the \
         same session id",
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
    assert!(
        ws.take_superseded_tombstones(&slot, spawn_nonce).is_empty(),
        "the skipped rollback still took the spawn's record, so nothing is left to restore",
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

/// The despawn's re-read catches a label whose occupant changed after the
/// peek: an entry admitted where the snapshot had none, a later spawn on
/// the slot, and an entry that became live where the snapshot was not are
/// all changes, while the same entry reads unchanged.
#[test]
fn label_occupant_change_is_detected_under_the_registry_lock() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    assert!(
        !ws.label_occupant_changed(&project, "reviewer", None),
        "nothing to nothing is unchanged",
    );
    let first = fake_entry("reviewer", "reviewer");
    ws.insert_live_thread(&project, first.clone());
    assert!(
        ws.label_occupant_changed(&project, "reviewer", None),
        "an entry admitted after the peek changed the occupant",
    );
    assert!(
        !ws.label_occupant_changed(&project, "reviewer", Some(&first)),
        "the same entry is the peeked occupant",
    );

    ws.remove_latest_thread(&project, "reviewer");
    let second = fake_entry("reviewer", "reviewer");
    ws.insert_live_thread(&project, second);
    assert!(
        ws.label_occupant_changed(&project, "reviewer", Some(&first)),
        "a later spawn on the slot is a different identity",
    );

    ws.remove_latest_thread(&project, "reviewer");
    let mut failed = fake_entry("reviewer", "reviewer");
    failed.status = ThreadLiveness::Failed;
    ws.insert_live_thread(&project, failed.clone());
    let mut live_same = failed.clone();
    live_same.status = ThreadLiveness::Running;
    ws.remove_latest_thread(&project, "reviewer");
    ws.insert_live_thread(&project, live_same);
    assert!(
        ws.label_occupant_changed(&project, "reviewer", Some(&failed)),
        "live where the snapshot was not is a changed occupant",
    );
}

/// Removing by identity takes the exact peeked occupant, not the
/// latest-by-label entry a later spawn appended on the same slot.
#[test]
fn a_take_by_identity_removes_only_the_named_occupant() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    let older = fake_entry("reviewer", "reviewer");
    let newer = fake_entry("reviewer", "reviewer");
    ws.insert_live_thread(&project, older.clone());
    ws.insert_live_thread(&project, newer.clone());

    let removed = ws
        .take_live_thread_by_identity(&project, "reviewer", &older.slot, older.spawn_nonce)
        .expect("the named entry is removed");
    assert_eq!(removed.spawn_nonce, older.spawn_nonce, "the peeked occupant is the one taken");
    let remaining = ws.list_live_threads(&project);
    assert_eq!(remaining.len(), 1, "the later occupant is left standing");
    assert_eq!(remaining[0].spawn_nonce, newer.spawn_nonce);
    assert!(
        ws.take_live_thread_by_identity(&project, "reviewer", &older.slot, older.spawn_nonce)
            .is_none(),
        "the same identity is gone once",
    );
}

/// A cascade drain retires the swallowed spawns' tombstone records in the
/// same critical section that drains the entries.
#[test]
fn a_drain_retires_the_drained_spawns_tombstone_record() {
    let (ws, _rx) = Workspace::testing_stub();
    let project = ProjectKey::new("forge");
    ws.insert_live_thread(&project, fake_entry("first", "first"));
    let mut dead = fake_entry("second", "second");
    dead.status = ThreadLiveness::Failed;
    ws.insert_live_thread(&project, dead);
    let mut fresh = fake_entry("second", "second");
    fresh.status = ThreadLiveness::Spawning;
    let slot = fresh.slot.clone();
    let spawn_nonce = fresh.spawn_nonce;
    let superseded = ws
        .insert_live_thread_if_label_absent(&project, fresh, None)
        .expect("admitted over the Failed tombstone");
    assert_eq!(superseded.len(), 1, "precondition: the spawn superseded a Failed tombstone");

    let drained = ws.drain_live_threads(&project);

    assert_eq!(drained.len(), 2, "both entries are drained");
    assert!(
        ws.take_superseded_tombstones(&slot, spawn_nonce).is_empty(),
        "the drain retired the spawn's tombstone record",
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
