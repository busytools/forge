//! Unit tests for the tools-list-changed refetch pacer and its supervisor:
//! coalescing, in-flight pending runs, the 1 s/30 s backoff, the idle reset,
//! and cancelled/superseded entries.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::config::{DeferredToolsOwner, McpHost};
use crate::tools::{
    DEFERRED_TOOLS_CHANGED_MAX, TOOLS_LIST_CHANGED_REFETCH_DELAY, ToolsChanged, ToolsChangedNotice,
    ToolsListChangedPacer, run_tools_changed_pacer,
};

fn notice(server: &str) -> ToolsChangedNotice {
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let tools = ToolsChanged::new(sender);
    ToolsChangedNotice { server: server.to_owned(), gate: tools.gate(), owner: None }
}

fn notice_for(server: &str, gate: Arc<crate::tools::ToolsChangedGate>) -> ToolsChangedNotice {
    ToolsChangedNotice { server: server.to_owned(), gate, owner: None }
}

#[tokio::test(start_paused = true)]
async fn notify_runs_when_idle_and_coalesces_while_a_refetch_is_in_flight() {
    let mut pacer = ToolsListChangedPacer::new();
    assert!(pacer.is_idle());
    let start = tokio::time::Instant::now();
    assert_eq!(pacer.notify(start, notice("first")).map(|n| n.server), Some("first".to_owned()));
    assert!(!pacer.is_idle());
    assert_eq!(pacer.next_deadline(), None);
    assert!(pacer.notify(start, notice("second")).is_none());
    assert!(pacer.notify(start, notice("third")).is_none());
    assert_eq!(pacer.next_deadline(), None, "a coalesced notice does not arm a timer");

    pacer.settled(start + Duration::from_millis(100));
    assert_eq!(
        pacer.next_deadline(),
        Some(start + Duration::from_millis(100) + TOOLS_LIST_CHANGED_REFETCH_DELAY),
        "the pending run arms one delay after the settle"
    );
    let fired = pacer.timer_fired().expect("the pending run fires at the armed deadline");
    assert_eq!(fired.server, "third", "the latest cause wins");
    assert!(pacer.notify(start + Duration::from_millis(1100), notice("fourth")).is_none());
    assert_eq!(pacer.next_deadline(), None);
}

#[tokio::test(start_paused = true)]
async fn settled_delay_doubles_from_one_second_and_caps_at_thirty() {
    let mut pacer = ToolsListChangedPacer::new();
    let mut now = tokio::time::Instant::now();
    assert!(pacer.notify(now, notice("run-0")).is_some());
    for (round, seconds) in [1_u64, 2, 4, 8, 16, 30, 30].into_iter().enumerate() {
        assert!(
            pacer.notify(now, notice(&format!("pending-{round}"))).is_none(),
            "a run in flight coalesces the next notice"
        );
        pacer.settled(now);
        assert_eq!(
            pacer.next_deadline(),
            Some(now + Duration::from_secs(seconds)),
            "round {round} arms after {seconds}s"
        );
        now += Duration::from_secs(seconds);
        let fired = pacer.timer_fired().expect("the pending run fires");
        assert_eq!(fired.server, format!("pending-{round}"));
    }
}

#[tokio::test(start_paused = true)]
async fn settling_with_nothing_pending_resets_the_delay_and_idle_flag() {
    let mut pacer = ToolsListChangedPacer::new();
    let first = tokio::time::Instant::now();
    assert!(pacer.notify(first, notice("first")).is_some());
    assert!(pacer.notify(first, notice("pending")).is_none());
    pacer.settled(first);
    let second = first + Duration::from_secs(1);
    assert!(pacer.next_deadline().is_some());
    assert!(pacer.timer_fired().is_some());
    pacer.settled(second);
    assert!(pacer.is_idle());
    assert_eq!(pacer.next_deadline(), None);
    let after_reset = second + Duration::from_secs(1);
    assert_eq!(
        pacer.notify(after_reset, notice("after-reset")).map(|n| n.server),
        Some("after-reset".to_owned()),
        "the reset delay is back to one second, not the doubled 2 s"
    );
}

#[tokio::test(start_paused = true)]
async fn cancel_drops_the_pending_run_and_resets_the_delay() {
    let mut pacer = ToolsListChangedPacer::new();
    let start = tokio::time::Instant::now();
    assert!(pacer.notify(start, notice("first")).is_some());
    assert!(pacer.notify(start, notice("pending")).is_none());
    pacer.settled(start);
    assert!(pacer.next_deadline().is_some());
    pacer.cancel();
    assert!(pacer.is_idle());
    assert_eq!(pacer.next_deadline(), None);
    assert!(pacer.timer_fired().is_none(), "a cancelled run never fires");
    let after_cancel = start + Duration::from_secs(1);
    assert!(pacer.notify(after_cancel, notice("after-cancel")).is_some());
}

#[tokio::test(start_paused = true)]
async fn the_supervisor_ignores_a_superseded_connections_late_notice() {
    let (requests_tx, requests_rx) = tokio::sync::mpsc::unbounded_channel();
    let (settled_tx, settled_rx) = tokio::sync::mpsc::unbounded_channel();
    let runs: Arc<Mutex<Vec<(u64, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&runs);
    let superseded_gate: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
    let superseded_for = Arc::clone(&superseded_gate);
    let task = tokio::spawn(run_tools_changed_pacer(
        requests_rx,
        settled_rx,
        move |connection, notice| {
            recorded.lock().expect("runs").push((connection, notice.server));
        },
        move |_server, gate| {
            superseded_for
                .lock()
                .expect("superseded")
                .as_ref()
                .is_some_and(|id| *id == gate.connection)
        },
        |_server| true,
    ));
    let first = ToolsChanged::new(requests_tx.clone());
    let second = ToolsChanged::new(requests_tx.clone());
    let first_gate = first.gate();
    let second_gate = second.gate();
    let second_connection = second_gate.connection;
    requests_tx.send(notice_for("srv", Arc::clone(&first_gate))).expect("first notice");
    tokio::task::yield_now().await;
    requests_tx.send(notice_for("srv", Arc::clone(&second_gate))).expect("second notice");
    tokio::task::yield_now().await;
    assert_eq!(
        runs.lock().expect("runs").iter().map(|(_, server)| server.as_str()).collect::<Vec<_>>(),
        vec!["srv", "srv"]
    );
    *superseded_gate.lock().expect("superseded") = Some(second_connection);
    requests_tx.send(notice_for("srv", first_gate)).expect("current notice");
    tokio::task::yield_now().await;
    assert_eq!(
        runs.lock().expect("runs").len(),
        2,
        "the current connection runs again only once settled"
    );
    requests_tx.send(notice_for("srv", second_gate)).expect("late superseded notice");
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(31)).await;
    assert_eq!(
        runs.lock().expect("runs").len(),
        2,
        "a superseded connection's late notice never runs"
    );
    let _ = settled_tx.send((second_connection, true));
    tokio::task::yield_now().await;
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn the_supervisor_cancels_a_superseded_entrys_armed_pending_run() {
    let (requests_tx, requests_rx) = tokio::sync::mpsc::unbounded_channel();
    let (settled_tx, settled_rx) = tokio::sync::mpsc::unbounded_channel();
    let runs: Arc<Mutex<Vec<(u64, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&runs);
    let superseded_gate: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
    let superseded_for = Arc::clone(&superseded_gate);
    let task = tokio::spawn(run_tools_changed_pacer(
        requests_rx,
        settled_rx,
        move |connection, notice| {
            recorded.lock().expect("runs").push((connection, notice.server));
        },
        move |_server, gate| {
            superseded_for
                .lock()
                .expect("superseded")
                .as_ref()
                .is_some_and(|id| *id == gate.connection)
        },
        |_server| true,
    ));
    let current = ToolsChanged::new(requests_tx.clone());
    let old = ToolsChanged::new(requests_tx.clone());
    let current_gate = current.gate();
    let old_gate = old.gate();
    let old_connection = old_gate.connection;
    *superseded_gate.lock().expect("superseded") = Some(old_connection);
    requests_tx.send(notice_for("srv", Arc::clone(&old_gate))).expect("old notice");
    tokio::task::yield_now().await;
    requests_tx.send(notice_for("srv", Arc::clone(&old_gate))).expect("coalesced notice");
    tokio::task::yield_now().await;
    assert_eq!(runs.lock().expect("runs").len(), 1, "the old connection runs once");
    let _ = settled_tx.send((old_connection, true));
    tokio::task::yield_now().await;
    requests_tx.send(notice_for("srv", current_gate)).expect("current notice");
    tokio::task::yield_now().await;
    assert_eq!(runs.lock().expect("runs").len(), 2, "the current connection runs and supersedes");
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        runs.lock().expect("runs").len(),
        2,
        "the superseded entry's armed pending run is cancelled"
    );
    let _ = settled_tx.send((old_connection, true));
    tokio::task::yield_now().await;
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn the_supervisor_prunes_idle_entries_for_removed_servers() {
    let (requests_tx, requests_rx) = tokio::sync::mpsc::unbounded_channel();
    let (settled_tx, settled_rx) = tokio::sync::mpsc::unbounded_channel();
    let runs: Arc<Mutex<Vec<(u64, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&runs);
    let alive: Arc<Mutex<std::collections::HashSet<String>>> =
        Arc::new(Mutex::new(["steady".to_owned(), "gone".to_owned()].into_iter().collect()));
    let alive_for = Arc::clone(&alive);
    let task = tokio::spawn(run_tools_changed_pacer(
        requests_rx,
        settled_rx,
        move |connection, notice| {
            recorded.lock().expect("runs").push((connection, notice.server));
        },
        |_server, _gate| false,
        move |server| alive_for.lock().expect("alive").contains(server),
    ));
    let steady = ToolsChanged::new(requests_tx.clone());
    let gone = ToolsChanged::new(requests_tx.clone());
    let steady_gate = steady.gate();
    let gone_gate = gone.gate();
    let steady_connection = steady_gate.connection;
    let gone_connection = gone_gate.connection;
    requests_tx.send(notice_for("steady", Arc::clone(&steady_gate))).expect("steady notice");
    tokio::task::yield_now().await;
    requests_tx.send(notice_for("gone", Arc::clone(&gone_gate))).expect("gone notice");
    tokio::task::yield_now().await;
    assert_eq!(runs.lock().expect("runs").len(), 2, "both connections run once");
    settled_tx.send((steady_connection, true)).expect("steady settled");
    tokio::task::yield_now().await;
    settled_tx.send((gone_connection, true)).expect("gone settled");
    tokio::task::yield_now().await;
    alive.lock().expect("alive").remove("gone");
    requests_tx
        .send(notice_for("steady", Arc::clone(&steady_gate)))
        .expect("steady notice re-arms the delay");
    tokio::task::yield_now().await;
    assert_eq!(
        runs.lock().expect("runs").len(),
        2,
        "the live connection's last settle still delays its next run"
    );
    alive.lock().expect("alive").insert("gone".to_owned());
    requests_tx.send(notice_for("gone", Arc::clone(&gone_gate))).expect("gone notice after re-add");
    tokio::task::yield_now().await;
    {
        let recorded_runs = runs.lock().expect("runs");
        assert_eq!(
            recorded_runs.len(),
            3,
            "the pruned removed-server entry starts fresh and runs immediately"
        );
        assert_eq!(recorded_runs[2].1, "gone");
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    let recorded_runs = runs.lock().expect("runs");
    assert_eq!(recorded_runs.len(), 4, "the live server's armed entry still fires");
    assert_eq!(recorded_runs[3].1, "steady");
    task.abort();
}

#[tokio::test]
async fn deferred_tools_changed_queue_is_bounded_and_releases_the_matching_owner() {
    let test = super::TestHost::new();
    let mut host = McpHost::with_tools_for_test(test.host(), "srv", Vec::new());
    let (notice_tx, mut notice_rx) = tokio::sync::mpsc::unbounded_channel();
    host.tools_changed = Some(notice_tx.clone());
    let tools =
        ToolsChanged::new(notice_tx).with_deferred(Arc::clone(&host.deferred_tools_changed));
    tools.advertise(&json!({"tools": {"listChanged": true}}));
    let coalesced = DeferredToolsOwner::next();
    for _ in 0..3 {
        tools.notify_deferred("srv", Some(coalesced));
    }
    assert_eq!(
        host.deferred_tools_changed.lock().expect("queue").len(),
        1,
        "the latest notice per connection and owner coalesces"
    );
    for _ in 0..(DEFERRED_TOOLS_CHANGED_MAX * 3) {
        let owner = DeferredToolsOwner::next();
        tools.notify_deferred("srv", Some(owner));
    }
    assert_eq!(
        host.deferred_tools_changed.lock().expect("queue").len(),
        DEFERRED_TOOLS_CHANGED_MAX,
        "unreleased owners cannot grow the queue past the bound"
    );
    let target = DeferredToolsOwner::next();
    tools.notify_deferred("srv", Some(target));
    host.release_deferred_tools_changed(target);
    let forwarded = notice_rx.try_recv().expect("the matching owner's notice forwards");
    assert_eq!(forwarded.server, "srv");
    assert_eq!(forwarded.owner, Some(target));
    assert!(notice_rx.try_recv().is_err(), "other owners' notices stay deferred");
}

#[tokio::test]
async fn deferred_tools_changed_release_matches_owner_none_and_its_own_owner() {
    let test = super::TestHost::new();
    let mut host = McpHost::with_tools_for_test(test.host(), "srv", Vec::new());
    let (notice_tx, mut notice_rx) = tokio::sync::mpsc::unbounded_channel();
    host.tools_changed = Some(notice_tx.clone());
    let tools =
        ToolsChanged::new(notice_tx).with_deferred(Arc::clone(&host.deferred_tools_changed));
    tools.advertise(&json!({"tools": {"listChanged": true}}));
    let mine = DeferredToolsOwner::next();
    let other = DeferredToolsOwner::next();
    tools.notify_deferred("srv", Some(other));
    tools.notify_deferred("srv", None);
    tools.notify_deferred("srv", Some(mine));
    host.release_deferred_tools_changed(mine);
    let first = notice_rx.try_recv().expect("an owner-none notice matches every release");
    assert_eq!(first.owner, None);
    let second = notice_rx.try_recv().expect("the releasing owner's notice forwards");
    assert_eq!(second.owner, Some(mine));
    assert!(notice_rx.try_recv().is_err());
    assert_eq!(
        host.deferred_tools_changed.lock().expect("queue").len(),
        1,
        "another turn's notice stays queued"
    );
    host.release_deferred_tools_changed(other);
    let third = notice_rx.try_recv().expect("the other owner's notice forwards on its own release");
    assert_eq!(third.owner, Some(other));
}

#[tokio::test]
async fn release_deferred_tools_changed_drops_notices_for_a_removed_server() {
    let test = super::TestHost::new();
    let mut host = McpHost::with_tools_for_test(test.host(), "srv", Vec::new());
    let (notice_tx, mut notice_rx) = tokio::sync::mpsc::unbounded_channel();
    host.tools_changed = Some(notice_tx.clone());
    let tools =
        ToolsChanged::new(notice_tx).with_deferred(Arc::clone(&host.deferred_tools_changed));
    tools.advertise(&json!({"tools": {"listChanged": true}}));
    let owner = DeferredToolsOwner::next();
    tools.notify_deferred("srv", Some(owner));
    host.write_servers().clear();
    host.release_deferred_tools_changed(owner);
    assert!(notice_rx.try_recv().is_err(), "a removed server's notice is dropped");
    assert_eq!(host.deferred_tools_changed.lock().expect("queue").len(), 0);
}
