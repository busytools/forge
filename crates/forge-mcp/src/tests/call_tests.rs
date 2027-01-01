//! Ported unit tests for `call.rs`: the tool-call watchdog, the staged stop
//! latch, cancellation plumbing and the timeout/idle behavior.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::call::{
    CallActivity, ConnectionActivity, SILENCED_CANCEL_REASON, StagedStop, StagedStopSignal,
    TIMEOUT_CANCEL_REASON, abort_cancel_reason, abort_wake, cancelled_message, run_mcp_tool_call,
    sleep_until_deadline, staged_stop_error,
};
use crate::client::CancelHandle;
use crate::config::RemoteAuth;
use crate::host::{AbortHandle, AbortReason};
use crate::transport::Transport;
use crate::transport::stdio::ToolCallError;

use super::TestHost;

fn http_transport() -> Transport {
    Transport::Http {
        url: "http://127.0.0.1:1/mcp".to_owned(),
        headers: std::collections::BTreeMap::new(),
        headers_helper: None,
    }
}

#[test]
fn abort_reasons_render_the_reference_cancel_strings() {
    assert_eq!(abort_cancel_reason(AbortReason::Cancelled), "AbortError: remote-cancel");
    assert_eq!(
        abort_cancel_reason(AbortReason::Silenced),
        "AbortError: The operation was aborted."
    );
    assert_eq!(SILENCED_CANCEL_REASON, "AbortError: The operation was aborted.");
    assert_eq!(TIMEOUT_CANCEL_REASON, "SdkError: Request timed out");
    assert_eq!(cancelled_message("srv"), "mcp_call cancelled by client: srv");
}

#[test]
fn staged_stop_error_answers_timeout_and_cancelled_sentences() {
    let timeout = staged_stop_error(StagedStop::Timeout, "srv");
    assert!(timeout.timeout);
    assert!(!timeout.aborted);
    let cancelled = staged_stop_error(StagedStop::Abort(AbortReason::Cancelled), "srv");
    assert!(cancelled.aborted);
    assert_eq!(cancelled.message, cancelled_message("srv"));
    let silenced = staged_stop_error(StagedStop::Abort(AbortReason::Silenced), "srv");
    assert_eq!(silenced.message, cancelled_message("srv"));
}

#[test]
fn recording_a_stop_fires_the_hook_cancel() {
    let stop = StagedStopSignal::new(None, None);
    let cancel = stop.cancel();
    assert!(!cancel.is_fired());
    stop.record_abort(AbortReason::Cancelled);
    assert!(cancel.is_fired());
    assert_eq!(stop.current(), Some(StagedStop::Abort(AbortReason::Cancelled)));

    let timeout = StagedStopSignal::new(None, None);
    let timeout_cancel = timeout.cancel();
    timeout.record_timeout();
    assert!(timeout_cancel.is_fired());
    assert_eq!(timeout.current(), Some(StagedStop::Timeout));
}

#[tokio::test(start_paused = true)]
async fn a_staged_abort_wins_over_a_later_deadline() {
    let (setter, abort) = AbortHandle::pair();
    let stop = StagedStopSignal::new(
        Some(abort),
        Some(tokio::time::Instant::now() + Duration::from_millis(20)),
    );
    setter.cancel();
    assert_eq!(stop.stopped().await, StagedStop::Abort(AbortReason::Cancelled));
    tokio::time::sleep(Duration::from_millis(30)).await;
    stop.record_timeout();
    assert_eq!(stop.current(), Some(StagedStop::Abort(AbortReason::Cancelled)));
    assert_eq!(stop.poll_stop(), Some(StagedStop::Abort(AbortReason::Cancelled)));
}

#[tokio::test(start_paused = true)]
async fn a_staged_timeout_stays_after_a_later_cancel() {
    let (setter, abort) = AbortHandle::pair();
    let stop = StagedStopSignal::new(
        Some(abort),
        Some(tokio::time::Instant::now() + Duration::from_millis(20)),
    );
    assert_eq!(stop.stopped().await, StagedStop::Timeout);
    setter.cancel();
    assert_eq!(stop.poll_stop(), Some(StagedStop::Timeout));
    assert_eq!(stop.stopped().await, StagedStop::Timeout);
}

#[tokio::test]
async fn a_staged_timer_observes_an_abort_already_set_as_abort() {
    let (setter, abort) = AbortHandle::pair();
    setter.cancel();
    let stop = StagedStopSignal::new(Some(abort), Some(tokio::time::Instant::now()));
    stop.record_timeout();
    assert_eq!(stop.current(), Some(StagedStop::Abort(AbortReason::Cancelled)));
}

#[tokio::test]
async fn a_staged_stop_wakes_a_waiting_caller_on_abort() {
    let (setter, abort) = AbortHandle::pair();
    let stop = StagedStopSignal::new(Some(abort), None);
    let waiting = stop.clone();
    let waiter = tokio::spawn(async move { waiting.stopped().await });
    tokio::task::yield_now().await;
    setter.cancel();
    assert_eq!(
        waiter.await.expect("the waiter settles"),
        StagedStop::Abort(AbortReason::Cancelled)
    );
}

#[tokio::test]
async fn a_recorded_timeout_is_returned_after_a_later_abort() {
    let (setter, abort) = AbortHandle::pair();
    let stop = StagedStopSignal::new(Some(abort), None);
    stop.record_timeout();
    setter.cancel();
    assert_eq!(stop.stopped().await, StagedStop::Timeout);
    assert_eq!(stop.poll_stop(), Some(StagedStop::Timeout));
    assert_eq!(stop.current(), Some(StagedStop::Timeout));
}

#[test]
fn latch_abort_returns_the_first_latched_stop() {
    let timed_out = StagedStopSignal::new(None, None);
    timed_out.record_timeout();
    assert_eq!(timed_out.latch_abort(AbortReason::Cancelled), StagedStop::Timeout);
    let empty = StagedStopSignal::new(None, None);
    assert_eq!(
        empty.latch_abort(AbortReason::Cancelled),
        StagedStop::Abort(AbortReason::Cancelled)
    );
    let silenced = StagedStopSignal::new(None, None);
    silenced.record_abort(AbortReason::Silenced);
    assert_eq!(
        silenced.latch_abort(AbortReason::Cancelled),
        StagedStop::Abort(AbortReason::Silenced)
    );
}

#[tokio::test]
async fn a_parked_waiter_woken_by_the_latch_and_an_abort_returns_the_latch() {
    let (setter, abort) = AbortHandle::pair();
    let stop = StagedStopSignal::new(Some(abort), None);
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let waiters: Vec<_> = (0..8)
        .map(|_| {
            let waiting = stop.clone();
            let started = started_tx.clone();
            tokio::spawn(async move {
                let _ = started.send(());
                waiting.stopped().await
            })
        })
        .collect();
    drop(started_tx);
    for _ in 0..8 {
        started_rx.recv().await.expect("a waiter parks");
    }
    stop.record_timeout();
    setter.cancel();
    for waiter in waiters {
        assert_eq!(waiter.await.expect("the waiter settles"), StagedStop::Timeout);
    }
    assert_eq!(stop.poll_stop(), Some(StagedStop::Timeout));
}

#[tokio::test]
async fn a_parked_waiter_returns_a_latched_silence_over_a_later_cancel() {
    let (setter, abort) = AbortHandle::pair();
    let stop = StagedStopSignal::new(Some(abort), None);
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let waiters: Vec<_> = (0..8)
        .map(|_| {
            let waiting = stop.clone();
            let started = started_tx.clone();
            tokio::spawn(async move {
                let _ = started.send(());
                waiting.stopped().await
            })
        })
        .collect();
    drop(started_tx);
    for _ in 0..8 {
        started_rx.recv().await.expect("a waiter parks");
    }
    stop.record_abort(AbortReason::Silenced);
    setter.cancel();
    for waiter in waiters {
        assert_eq!(
            waiter.await.expect("the waiter settles"),
            StagedStop::Abort(AbortReason::Silenced)
        );
    }
    assert_eq!(stop.poll_stop(), Some(StagedStop::Abort(AbortReason::Silenced)));
}

#[tokio::test(start_paused = true)]
async fn abort_wake_and_sleep_until_deadline_follow_the_contract() {
    let (setter, abort) = AbortHandle::pair();
    setter.cancel();
    assert_eq!(abort_wake(Some(&abort)).await, AbortReason::Cancelled);
    let pending = tokio::time::timeout(Duration::from_millis(10), abort_wake(None)).await;
    assert!(pending.is_err(), "no abort handle stays pending");
    let pending_sleep =
        tokio::time::timeout(Duration::from_millis(10), sleep_until_deadline(None)).await;
    assert!(pending_sleep.is_err(), "no deadline stays pending");
    let now = tokio::time::Instant::now();
    sleep_until_deadline(Some(now)).await;
    assert!(tokio::time::Instant::now() >= now);
}

#[test]
fn a_progress_notification_touches_only_its_own_calls_activity() {
    let connection = Arc::new(ConnectionActivity::default());
    let first = CallActivity::new(Arc::clone(&connection));
    let second = CallActivity::new(Arc::clone(&connection));
    let old = tokio::time::Instant::now() - Duration::from_secs(30);
    first.touch_at(old);
    second.touch_at(old);
    let guard = connection.watch("7", Arc::clone(&first));
    connection.progress(&json!({"progressToken": 7, "progress": 1}));
    assert!(first.last() > old, "the token's call counts the progress");
    assert_eq!(second.last(), old, "another call's baseline is untouched");
    drop(guard);
    first.touch_at(old);
    connection.progress(&json!({"progressToken": 7, "progress": 2}));
    assert_eq!(first.last(), old, "a settled call's token no longer touches it");
}

#[tokio::test]
async fn closing_a_connection_aborts_tracked_tasks_and_refuses_later_ones() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    async fn wait_for(flag: &AtomicBool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !flag.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(flag.load(Ordering::SeqCst), "the tracked task was not aborted");
    }

    let connection = Arc::new(ConnectionActivity::default());
    let early = Arc::new(AtomicBool::new(false));
    let early_guard = SetOnDrop(Arc::clone(&early));
    let early_handle = tokio::spawn(async move {
        let _guard = early_guard;
        std::future::pending::<()>().await;
    });
    connection.track_task(early_handle);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!early.load(Ordering::SeqCst), "the tracked task parks before close");

    connection.close();
    assert!(connection.is_closed());
    wait_for(&early).await;

    let late = Arc::new(AtomicBool::new(false));
    let late_guard = SetOnDrop(Arc::clone(&late));
    let late_handle = tokio::spawn(async move {
        let _guard = late_guard;
        std::future::pending::<()>().await;
    });
    connection.track_task(late_handle);
    wait_for(&late).await;
}

#[test]
fn a_closed_activity_answers_an_aborted_server_request_claim() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::host::AskCanceller;

    struct CountingCanceller(Arc<AtomicUsize>);
    impl AskCanceller for CountingCanceller {
        fn cancel(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let activity = Arc::new(ConnectionActivity::default());
    activity.close();
    let claim = activity.begin_server_request("900");
    assert!(claim.is_aborted(), "a claim on a closed activity is already aborted");
    let fires = Arc::new(AtomicUsize::new(0));
    claim.entry().attach(Arc::new(CountingCanceller(Arc::clone(&fires))));
    assert_eq!(fires.load(Ordering::SeqCst), 1, "attaching to the aborted claim cancels at once");
    assert_eq!(activity.pending_server_requests(), 0, "the closed activity registers no claim");
}

#[test]
fn the_newer_claim_keeps_its_latch_when_an_older_same_key_claim_drops() {
    let activity = Arc::new(ConnectionActivity::default());
    let older = activity.begin_server_request("900");
    let newer = activity.begin_server_request("900");
    drop(older);
    assert_eq!(
        activity.pending_server_requests(),
        1,
        "the newer claim stays registered when the older claim drops"
    );
    activity.cancel_server_request("900");
    assert!(newer.is_aborted(), "cancelling the key aborts the newer claim");
    drop(newer);

    let older = activity.begin_server_request("900");
    let newer = activity.begin_server_request("900");
    drop(newer);
    assert_eq!(
        activity.pending_server_requests(),
        0,
        "the newer claim's own entry is released when it drops"
    );
    assert!(!older.is_aborted(), "dropping the newer claim leaves the older claim un-aborted");
    activity.cancel_server_request("900");
    assert!(!older.is_aborted(), "the shadowed older claim is no longer registered under the key");
}

#[test]
fn numeric_and_string_request_ids_key_server_request_latches_separately() {
    use crate::transport::stdio::response_key;

    let numeric = response_key(&json!(900));
    let string = response_key(&json!("900"));
    assert_ne!(numeric, string, "numeric and string request ids key differently");

    let activity = Arc::new(ConnectionActivity::default());
    let claim = activity.begin_server_request(&numeric);
    activity.cancel_server_request(&string);
    assert!(!claim.is_aborted(), "cancelling the string id leaves the numeric claim live");
    activity.cancel_server_request(&numeric);
    assert!(claim.is_aborted(), "cancelling the numeric id aborts its claim");
}

#[test]
fn a_cancel_notification_without_a_request_id_is_ignored() {
    use crate::elicitation::cancel_server_request_notification;

    let activity = Arc::new(ConnectionActivity::default());
    let claim = activity.begin_server_request("900");
    cancel_server_request_notification(&activity, &json!({}));
    assert!(!claim.is_aborted(), "a cancel notification without a requestId aborts nothing");
    cancel_server_request_notification(&activity, &json!({"requestId": null}));
    assert!(!claim.is_aborted(), "a null requestId aborts nothing");
}

#[test]
fn call_activity_tracks_request_state() {
    let connection = Arc::new(ConnectionActivity::default());
    let activity = CallActivity::new(Arc::clone(&connection));
    assert_eq!(activity.request_id(), None);
    activity.set_request_id(9);
    assert_eq!(activity.request_id(), Some(9));
    activity.set_cancel_handle(CancelHandle::new(|_id, _reason, _deadline| async { Ok(()) }));
    assert!(activity.take_cancel_handle().is_some());
    assert!(activity.take_cancel_handle().is_none());
    activity.set_deadline(tokio::time::Instant::now());
    assert!(activity.deadline().is_some());
    activity.clear_call();
    assert_eq!(activity.request_id(), None);
    assert!(activity.deadline().is_some(), "clear_call keeps the deadline");
    let owner = crate::config::DeferredToolsOwner::next();
    activity.set_notice_owner(owner);
    assert_eq!(activity.notice_owner(), Some(owner));
    assert_eq!(connection.pending_elicitations(), 0);
    connection.begin_elicitation();
    assert_eq!(connection.pending_elicitations(), 1);
    connection.end_elicitation();
    assert_eq!(connection.pending_elicitations(), 0);
    assert!(connection.last_elicitation_closed().is_some());
}

#[tokio::test(start_paused = true)]
async fn run_mcp_tool_call_times_out_with_the_reference_sentence() {
    let test = TestHost::new();
    let host = test.host();
    let transport = http_transport();
    let connection = Arc::new(ConnectionActivity::default());
    let silent = std::future::pending::<Result<Value, ToolCallError>>();
    let result = run_mcp_tool_call(
        &host,
        "srv",
        "slow",
        &transport,
        Some(1000.0),
        CallActivity::new(Arc::clone(&connection)),
        None,
        silent,
    )
    .await
    .map_err(ToolCallError::into_message);
    assert_eq!(result, Err("MCP server \"srv\" tool \"slow\" timed out after 1s".to_owned()));
    let answered = run_mcp_tool_call(
        &host,
        "srv",
        "slow",
        &transport,
        Some(1000.0),
        CallActivity::new(connection),
        None,
        async { Ok(json!({"content": []})) },
    )
    .await
    .map_err(ToolCallError::into_message);
    assert_eq!(answered, Ok(json!({"content": []})));
}

#[tokio::test]
async fn run_mcp_tool_call_does_not_start_a_call_for_an_already_aborted_request() {
    let test = TestHost::new();
    let host = test.host();
    let transport = http_transport();
    let connection = Arc::new(ConnectionActivity::default());
    let activity = CallActivity::new(Arc::clone(&connection));
    let (sent_tx, mut sent_rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
    activity.set_request_id(7);
    activity.set_cancel_handle(CancelHandle::new(move |id, _reason, _deadline| async move {
        let _ = sent_tx.send(id);
        Ok(())
    }));
    let (setter, abort) = AbortHandle::pair();
    setter.cancel();
    let polled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let polled_in_call = Arc::clone(&polled);
    let outcome = run_mcp_tool_call(
        &host,
        "srv",
        "tool",
        &transport,
        Some(1000.0),
        Arc::clone(&activity),
        Some(abort),
        async move {
            polled_in_call.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(json!({"content": []}))
        },
    )
    .await;
    assert!(outcome.as_ref().is_err_and(|error| error.aborted));
    assert_eq!(
        outcome.map_err(ToolCallError::into_message),
        Err("mcp_call cancelled by client: srv".to_owned())
    );
    assert!(!polled.load(std::sync::atomic::Ordering::SeqCst));
    assert!(sent_rx.try_recv().is_err());
}

#[tokio::test]
async fn run_mcp_tool_call_finishes_a_result_ready_with_a_same_poll_abort() {
    let test = TestHost::new();
    let host = test.host();
    let transport = http_transport();
    let connection = Arc::new(ConnectionActivity::default());
    let activity = CallActivity::new(Arc::clone(&connection));
    let (sent_tx, mut sent_rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
    activity.set_request_id(7);
    activity.set_cancel_handle(CancelHandle::new(move |id, _reason, _deadline| async move {
        let _ = sent_tx.send(id);
        Ok(())
    }));
    let (setter, abort) = AbortHandle::pair();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let (result_tx, result_rx) = tokio::sync::oneshot::channel::<()>();
    let call = async move {
        let _ = started_tx.send(());
        let _ = result_rx.await;
        Ok(json!({"content": []}))
    };
    let activity_in_call = Arc::clone(&activity);
    let host_in_call = host.clone();
    let task = tokio::spawn(async move {
        run_mcp_tool_call(
            &host_in_call,
            "srv",
            "tool",
            &transport,
            Some(1000.0),
            activity_in_call,
            Some(abort),
            call,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), started_rx)
        .await
        .expect("the call future is polled once")
        .expect("the started signal arrives");
    setter.cancel();
    result_tx.send(()).expect("the result is sent");
    let outcome = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the call settles")
        .expect("the call task completes")
        .map_err(ToolCallError::into_message);
    assert_eq!(outcome, Ok(json!({"content": []})));
    assert_eq!(activity.request_id(), None, "the finished round clears its request id");
    assert!(sent_rx.try_recv().is_err(), "the finished call sends no cancellation");
}

#[tokio::test]
async fn a_settled_tool_call_clears_its_request_id_and_cancel_handle() {
    let test = TestHost::new();
    let host = test.host();
    let transport = http_transport();
    let connection = Arc::new(ConnectionActivity::default());
    let activity = CallActivity::new(Arc::clone(&connection));
    let (sent_tx, mut sent_rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
    let register = |activity: &Arc<CallActivity>,
                    sent: &tokio::sync::mpsc::UnboundedSender<u64>| {
        let sent = sent.clone();
        activity.set_request_id(7);
        activity.set_cancel_handle(CancelHandle::new(move |id, _reason, _deadline| async move {
            let _ = sent.send(id);
            Ok(())
        }));
    };
    register(&activity, &sent_tx);
    let answered = run_mcp_tool_call(
        &host,
        "srv",
        "tool",
        &transport,
        Some(1000.0),
        Arc::clone(&activity),
        None,
        async { Ok(json!({"content": []})) },
    )
    .await;
    assert!(answered.is_ok(), "the call answers");
    assert_eq!(activity.request_id(), None, "the settled round clears its request id");
    assert!(activity.take_cancel_handle().is_none(), "the settled round drops its cancel handle");
    assert!(sent_rx.try_recv().is_err(), "nothing was cancelled");

    let (setter, abort) = AbortHandle::pair();
    register(&activity, &sent_tx);
    let activity_in_call = Arc::clone(&activity);
    let host_in_call = host.clone();
    let task = tokio::spawn(async move {
        run_mcp_tool_call(
            &host_in_call,
            "srv",
            "tool",
            &transport,
            Some(1000.0),
            activity_in_call,
            Some(abort),
            std::future::pending::<Result<Value, ToolCallError>>(),
        )
        .await
    });
    tokio::task::yield_now().await;
    setter.cancel();
    let aborted = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("the in-flight call settles")
        .expect("the call task completes")
        .map_err(ToolCallError::into_message);
    assert_eq!(aborted, Err("mcp_call cancelled by client: srv".to_owned()));
    let cancelled = tokio::time::timeout(Duration::from_secs(2), sent_rx.recv())
        .await
        .expect("the in-flight call's notification runs")
        .expect("the cancel handle fires");
    assert_eq!(cancelled, 7, "the cancellation names the in-flight id");
}

#[test]
fn remote_auth_defaults_are_available() {
    let auth = RemoteAuth::default();
    assert_eq!(auth.last_status(), None);
    assert!(!auth.probe_timed_out());
    assert!(!auth.probe_failed());
    auth.record_response(reqwest::StatusCode::from_u16(401).expect("status"));
    assert_eq!(auth.last_status(), Some(401));
    auth.reset_response();
    assert_eq!(auth.last_status(), None);
}
