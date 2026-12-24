//! Cover for `start_kick_dispatcher` plus `enqueue_kick` (#259).
//!
//! Tests observe via `command_intercept` (`enable_test_dispatch_intercept`
//! plus `drain_test_dispatch_buffer`); the drainer calls
//! `Workspace::dispatch_forged_prompt` for each `KickRequest`, which the
//! intercept buffer captures verbatim and whose prompt frame the update
//! stream carries.
//!
//! Time is paused (`start_paused = true`) so the drainer's
//! `tokio::time::sleep(KICK_DISPATCH_INTERVAL)` advances only when
//! the test explicitly advances the clock. Without that, the
//! drainer would race the assertions in real time.
use super::*;
use crate::protocol::Command;

/// A drained kick draws the words it sends the thread.
///
/// They reach the model on stdin and the CLI does not echo them, so the
/// frame is the only thing a view can draw them from - and reverting the
/// drainer to the delivery path leaves every dispatch-side test in here
/// green, which is why this one asserts the frame.
#[tokio::test(start_paused = true)]
async fn a_drained_kick_draws_its_words() {
    let (workspace, mut update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.start_kick_dispatcher();

    let key = sk("draws");
    workspace.enqueue_kick(KickRequest { slot: key.clone(), prompt_body: "get on with it".into() });
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;

    let mut echoed = None;
    while let Ok(frame) = update_rx.try_recv() {
        if let crate::protocol::SessionUpdate::ChatAppended { key: addressed, msg, .. } =
            std::sync::Arc::unwrap_or_clone(frame.update)
            && addressed == key
        {
            echoed = Some(msg);
        }
    }
    let frame = echoed;
    let Some(Message::User { message, .. }) = frame else {
        panic!("a drained kick draws the words the thread received")
    };
    assert!(
        matches!(
            message.content.first(),
            Some(forge_primitives::ContentBlock::Text { text, .. }) if text == "get on with it"
        ),
        "the frame carries the kick's prose: {message:?}",
    );
}

/// Helper: a session key for kick tests.
fn sk(name: &str) -> SessionSlot {
    SessionSlot::from_str_for_test(format!("kick-test-{name}"))
}

/// Helper: assert the intercept buffer's Prompt commands match
/// `expected` SessionSlots in order. Filters out any non-Prompt
/// commands the dispatch path might queue.
fn assert_dispatched_kick_keys(
    workspace: &Arc<Workspace>,
    expected: &[SessionSlot],
    context: &str,
) {
    let dispatched = workspace.drain_test_dispatch_buffer();
    let keys: Vec<SessionSlot> = dispatched
        .into_iter()
        .filter_map(|c| match c {
            Command::Prompt { key, .. } | Command::PromptUnder { key, .. } => Some(key),
            _ => None,
        })
        .collect();
    assert_eq!(keys, expected.to_vec(), "{context}: dispatched keys mismatch");
}

/// First-kick latency is zero (drainer pulls immediately), and
/// the SECOND kick waits `KICK_DISPATCH_INTERVAL` before firing.
/// Pinning the stagger interval prevents a regression where the
/// drainer sleeps before its first send (which would be a
/// straightforward off-by-one bug given the loop's structure).
/// First-kick latency is zero (drainer pulls immediately), and each
/// later kick waits `KICK_DISPATCH_INTERVAL` before firing. Multi-thread
/// burst: 7 simultaneous enqueues produce exactly one dispatch per
/// interval, all 7 dispatched after 6 advances. Mirrors the issue's
/// reproduction shape (forge boot with 5+ team threads).
#[tokio::test(start_paused = true)]
async fn dispatcher_staggers_seven_simultaneous_kicks_one_per_interval() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.start_kick_dispatcher();

    let keys: Vec<SessionSlot> = (0..7).map(|i| sk(&format!("thread-{i}"))).collect();
    for key in &keys {
        workspace.enqueue_kick(KickRequest {
            slot: key.clone(),
            prompt_body: format!("kick {}", key.display()),
        });
    }

    // First kick fires before any sleep.
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_dispatched_kick_keys(&workspace, &keys[0..1], "boot tick");

    // Six more intervals → six more kicks → all 7 dispatched.
    for i in 1..7 {
        tokio::time::advance(KICK_DISPATCH_INTERVAL).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert_dispatched_kick_keys(
            &workspace,
            &keys[i..=i],
            &format!("after interval advance {i}"),
        );
    }
}

/// A kick enqueued before the dispatcher starts waits in the channel
/// and is delivered once `start_kick_dispatcher` takes the receiver.
#[tokio::test(start_paused = true)]
async fn a_kick_enqueued_before_the_dispatcher_starts_is_delivered_once_it_does() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    let key = sk("queued");
    workspace.enqueue_kick(KickRequest { slot: key.clone(), prompt_body: "queued".into() });
    workspace.start_kick_dispatcher();
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_dispatched_kick_keys(
        &workspace,
        std::slice::from_ref(&key),
        "the queued kick is delivered after the dispatcher starts",
    );
}

/// `start_kick_dispatcher` is idempotent: a second call after the
/// receiver has been taken finds the slot empty and no-ops, so two
/// queued kicks still stagger one per interval and no second drainer
/// consumes the second before the interval passes.
#[tokio::test(start_paused = true)]
async fn a_second_start_kick_dispatcher_does_not_duplicate_deliveries() {
    let (workspace, _update_rx) = Workspace::testing_stub();
    workspace.enable_test_dispatch_intercept();
    workspace.start_kick_dispatcher();
    workspace.start_kick_dispatcher();

    let first = sk("first");
    let second = sk("second");
    for key in [&first, &second] {
        workspace.enqueue_kick(KickRequest {
            slot: key.clone(),
            prompt_body: format!("kick {}", key.display()),
        });
    }
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_dispatched_kick_keys(
        &workspace,
        std::slice::from_ref(&first),
        "only the first kick dispatches before the stagger interval",
    );

    tokio::time::advance(KICK_DISPATCH_INTERVAL).await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_dispatched_kick_keys(
        &workspace,
        std::slice::from_ref(&second),
        "the second kick dispatches after the stagger interval",
    );

    tokio::time::advance(KICK_DISPATCH_INTERVAL).await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_dispatched_kick_keys(&workspace, &[], "no duplicate delivery after the interval");
}
