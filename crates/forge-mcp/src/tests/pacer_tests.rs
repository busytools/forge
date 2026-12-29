//! Unit tests for the tools-list-changed refetch pacer and its supervisor:
//! coalescing, in-flight pending runs, the 1 s/30 s backoff, the idle reset,
//! and cancelled/superseded entries.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::tools::{
    TOOLS_LIST_CHANGED_REFETCH_DELAY, ToolsChanged, ToolsChangedNotice, ToolsListChangedPacer,
    run_tools_changed_pacer,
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
