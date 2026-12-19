//! macOS delivery and click routing for ask notifications.
//!
//! **`NSUserNotificationCenter` (Foundation) delivers and routes clicks on
//! macOS**: its delegate receives a click both while the app runs and when
//! that click launched the process. The notification plugin's desktop path
//! leaves a macOS notification's `needs_response` false, so a body click was
//! never reported. Every raised notification carries the id its seat is
//! stored under; a delegate installed before the app runs queues the clicked
//! id, and a router thread delivers routes once the page's listener has
//! acknowledged it is attached (`client_notifications_ready`). A click stays
//! queued (or in flight) until the page acknowledges the route
//! (`client_notification_received`), and a listener that goes away requeues
//! its in-flight clicks. The deprecated API's delegate is kept because it
//! needs no separate `UNUserNotificationCenter` authorization flow and
//! already carries this app's delivered notifications.

#![allow(
    unsafe_code,
    deprecated,
    reason = "NSUserNotificationCenter is deprecated Foundation API, kept because its delegate \
              needs no separate UNUserNotificationCenter authorization and already carries this \
              app's delivered notifications; the object construction and delegate property are \
              the module's FFI surface"
)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, Mutex, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use forge_primitives::SessionSlot;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{ClassType, define_class, msg_send};
use objc2_foundation::{
    NSObject, NSObjectProtocol, NSString, NSUserNotification, NSUserNotificationCenter,
    NSUserNotificationCenterDelegate,
};
use tauri::{AppHandle, Emitter as _, Manager as _};

use super::{BOARD_EXTRA, NOTICE_EXTRA, NOTIFICATION_EVENT, Notice, title};
use crate::launch::{self, TapTarget};

/// Queued notification ids, in-flight ids and whether the page's listener is
/// attached. **One mutex** so a click can never fall between a readiness flip
/// and a queue drain, and an in-flight route is requeued atomically when the
/// listener goes away.
static STATE: Mutex<Routing> = Mutex::new(Routing::new());
/// Wakes the route worker when a click is queued or the listener attaches.
static WAKE: Condvar = Condvar::new();
/// Installs the delegate once per process.
static INSTALL: Once = Once::new();
/// Targets of the notifications this process raised, by id and raise time: a
/// warm click keeps its seat even when the file store could not be written.
static LIVE: OnceLock<Mutex<HashMap<i32, (TapTarget, Instant)>>> = OnceLock::new();

/// How long a live warm target outlives its notification; matches the file
/// store's keep window.
const LIVE_KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// What the page's listener and the click queue are doing together.
#[derive(Debug)]
struct Routing {
    ready: bool,
    /// Bumped on every page teardown; a ready acknowledgement from an older
    /// page is ignored.
    epoch: u64,
    queue: VecDeque<i32>,
    /// Ids drained to the page and not yet acknowledged by it.
    inflight: VecDeque<i32>,
}

impl Routing {
    const fn new() -> Self {
        Self { ready: false, epoch: 0, queue: VecDeque::new(), inflight: VecDeque::new() }
    }

    /// Queue one clicked notification; answers whether the route worker
    /// should be woken (the listener is attached).
    fn activate(&mut self, id: i32) -> bool {
        self.queue.push_back(id);
        self.ready
    }

    /// Record whether the page's listener is attached; answers whether the
    /// route worker should be woken for a queued click. A stale epoch from an
    /// older page is ignored.
    fn set_listening(&mut self, listening: bool, epoch: u64) -> bool {
        if epoch != self.epoch {
            return false;
        }
        if listening {
            self.ready = true;
            !self.queue.is_empty()
        } else {
            self.gone();
            false
        }
    }

    /// A page reload tore its listener down: bump the epoch, stop delivering,
    /// and put in-flight routes back at the head of the queue in order.
    fn listener_gone(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.gone();
    }

    fn gone(&mut self) {
        self.ready = false;
        if self.inflight.is_empty() {
            return;
        }
        let mut combined = std::mem::take(&mut self.inflight);
        combined.append(&mut self.queue);
        self.queue = combined;
    }

    /// Take the ids a ready listener can receive now, in order, marking them
    /// in flight until acknowledged.
    fn drain_ready(&mut self) -> Vec<i32> {
        if !self.ready {
            return Vec::new();
        }
        let ids: Vec<i32> = self.queue.drain(..).collect();
        self.inflight.extend(ids.iter().copied());
        ids
    }

    fn is_inflight(&self, id: i32) -> bool {
        self.inflight.contains(&id)
    }

    /// The page acknowledged one route; answer whether it was in flight.
    fn ack(&mut self, id: i32) -> bool {
        let Some(at) = self.inflight.iter().position(|held| *held == id) else {
            return false;
        };
        self.inflight.remove(at);
        true
    }

    /// Put an unacknowledged id back at the head of the queue; answers
    /// whether the route worker should be woken.
    fn requeue(&mut self, id: i32) -> bool {
        let Some(at) = self.inflight.iter().position(|held| *held == id) else {
            return false;
        };
        self.inflight.remove(at);
        self.queue.push_front(id);
        self.ready
    }

    /// Take the next queued id for the page's launch ask.
    fn next_queued(&mut self) -> Option<i32> {
        self.queue.pop_front()
    }
}

fn live() -> &'static Mutex<HashMap<i32, (TapTarget, Instant)>> {
    LIVE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop live warm targets older than the keep window.
fn prune_live(map: &mut HashMap<i32, (TapTarget, Instant)>, now: Instant) {
    map.retain(|_, (_, at)| now.saturating_duration_since(*at) <= LIVE_KEEP);
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "ForgeNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:didActivateNotification:))]
        fn did_activate(
            &self,
            center: &NSUserNotificationCenter,
            notification: &NSUserNotification,
        ) {
            activated(center, notification);
        }

        // **A wait is news even while the app is looked at**, the page rule's
        // own exception: NSUserNotificationCenter suppresses an active app's
        // notifications unless its delegate says to present them.
        #[unsafe(method(userNotificationCenter:shouldPresentNotification:))]
        fn should_present(
            &self,
            _center: &NSUserNotificationCenter,
            _notification: &NSUserNotification,
        ) -> bool {
            true
        }
    }
);

/// Install the click delegate on the notification center, once per process.
pub(crate) fn install_delegate() {
    INSTALL.call_once(|| {
        let center = NSUserNotificationCenter::defaultUserNotificationCenter();
        // SAFETY: `+new` returns an initialized +1 delegate; the center keeps
        // it unretained, so it is leaked for the process's life.
        let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::class(), new] };
        // SAFETY: the delegate object lives for the process's life.
        unsafe { center.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        std::mem::forget(delegate);
    });
}

/// Start the route worker for the app handle.
pub(crate) fn record_app(app: &AppHandle) {
    static ROUTER: Once = Once::new();
    let router_app = app.clone();
    ROUTER.call_once(move || {
        let spawned = std::thread::Builder::new()
            .name("forge-notify-route".into())
            .spawn(move || route_loop(&router_app));
        if let Err(why) = spawned {
            tauri_plugin_log::log::warn!("the notification route worker was not started: {why}");
        }
    });
}

/// The notification identifier a raised notification carries, and back.
fn identifier(id: i32) -> String {
    id.to_string()
}

fn parse_identifier(text: &str) -> Option<i32> {
    text.parse().ok()
}

/// The target one notice is stored under: the seat, and the board for a wait.
fn notice_target(seat: &SessionSlot, notice: &Notice) -> TapTarget {
    TapTarget { seat: seat.clone(), board: notice.board() }
}

/// Show one ask as a macOS notification under the id its target is stored by.
pub(crate) fn deliver(app: &AppHandle, seat: &SessionSlot, notice: &Notice) -> Result<(), String> {
    let target = notice_target(seat, notice);
    let id = launch::remember_target(app, &target);
    {
        let mut held = live().lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        prune_live(&mut held, now);
        held.insert(id, (target, now));
    }
    let title = title(seat);
    let body = notice.body();
    let identifier = identifier(id);
    let scheduled = app.run_on_main_thread(move || {
        install_delegate();
        let notification = NSUserNotification::new();
        notification.setTitle(Some(&NSString::from_str(&title)));
        notification.setInformativeText(Some(&NSString::from_str(&body)));
        notification.setIdentifier(Some(&NSString::from_str(&identifier)));
        let center = NSUserNotificationCenter::defaultUserNotificationCenter();
        center.deliverNotification(&notification);
    });
    if let Err(why) = scheduled {
        live().lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
        return Err(why.to_string());
    }
    Ok(())
}

/// The route a click opens, in the shape the page's `routeFrom` reads: the
/// seat's fields, with `board` true for a decision wait and the notification
/// id the page acknowledges.
fn route_payload(id: i32, target: &TapTarget) -> Option<serde_json::Value> {
    let Ok(mut seat) = serde_json::to_value(&target.seat) else {
        return None;
    };
    seat[BOARD_EXTRA] = serde_json::json!(target.board);
    seat[NOTICE_EXTRA] = serde_json::json!(id);
    Some(seat)
}

/// Queue one clicked notification; the route worker delivers it when the
/// page's listener is attached. **No file I/O on the delegate's main
/// thread**: its only work is parsing the identifier and taking the lock.
fn activated(center: &NSUserNotificationCenter, notification: &NSUserNotification) {
    let id = notification.identifier().and_then(|held| parse_identifier(&held.to_string()));
    center.removeDeliveredNotification(notification);
    let Some(id) = id else {
        return;
    };
    let wake = {
        let mut held = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        held.activate(id)
    };
    if wake {
        WAKE.notify_one();
    }
}

/// The page's current teardown epoch.
pub(crate) fn epoch() -> u64 {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).epoch
}

/// Record whether the page's notification listener is attached.
pub(crate) fn set_listening(listening: bool, epoch: u64) {
    let wake = {
        let mut held = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        held.set_listening(listening, epoch)
    };
    if wake {
        WAKE.notify_one();
    }
}

/// A page reload tore its listener down.
pub(crate) fn listener_gone() {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).listener_gone();
}

/// Whether the page's listener is currently acknowledged.
#[cfg(test)]
pub(crate) fn listening_for_test() -> bool {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).ready
}

/// The page confirmed it received a route; the stored target is spent once.
pub(crate) fn received(app: &AppHandle, id: i32) {
    let acked = STATE.lock().unwrap_or_else(PoisonError::into_inner).ack(id);
    if acked {
        let _ = take_target(app, id);
    }
}

/// Put an unacknowledged route back for a later listener.
fn requeue_id(id: i32) {
    let wake = STATE.lock().unwrap_or_else(PoisonError::into_inner).requeue(id);
    if wake {
        WAKE.notify_one();
    }
}

/// Look up a clicked id without consuming it.
fn look_target(app: &AppHandle, id: i32) -> Option<TapTarget> {
    if let Some((target, _)) =
        live().lock().unwrap_or_else(PoisonError::into_inner).get(&id).cloned()
    {
        return Some(target);
    }
    launch::peek_remembered(app, id)
}

/// Resolve one id to its target and consume it once from both stores.
fn take_target(app: &AppHandle, id: i32) -> Option<TapTarget> {
    let stored = launch::take_remembered(app, id);
    let held = live().lock().unwrap_or_else(PoisonError::into_inner).remove(&id).map(|(t, _)| t);
    stored.or(held)
}

/// Show and focus the main window on the main thread.
fn focus_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Bring the window forward and hand the route to the page.
fn show_and_route(app: &AppHandle, id: i32, target: &TapTarget) {
    let Some(payload) = route_payload(id, target) else {
        requeue_id(id);
        return;
    };
    let main = app.clone();
    let scheduled = app.run_on_main_thread(move || {
        focus_window(&main);
        if main.emit(NOTIFICATION_EVENT, payload).is_err() {
            requeue_id(id);
        }
    });
    if scheduled.is_err() {
        requeue_id(id);
    }
}

/// Bring the window forward for a click whose seat is gone.
fn show_without_route(app: &AppHandle) {
    let main = app.clone();
    let _ = app.run_on_main_thread(move || focus_window(&main));
}

/// Deliver queued clicks in order while the page's listener is attached.
fn route_loop(app: &AppHandle) -> ! {
    loop {
        let ids = {
            let mut held = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                let batch = held.drain_ready();
                if !batch.is_empty() {
                    break batch;
                }
                held = WAKE.wait(held).unwrap_or_else(PoisonError::into_inner);
            }
        };
        route_ids(
            ids,
            |id| {
                if !STATE.lock().unwrap_or_else(PoisonError::into_inner).is_inflight(id) {
                    return Step::Skip;
                }
                if let Some(target) = look_target(app, id) {
                    Step::Route(target)
                } else {
                    let acked = STATE.lock().unwrap_or_else(PoisonError::into_inner).ack(id);
                    if acked { Step::Focus } else { Step::Skip }
                }
            },
            |id, target| show_and_route(app, id, &target),
            || show_without_route(app),
        );
    }
}

/// What one drained id asks for.
enum Step {
    /// The target to send to the page.
    Route(TapTarget),
    /// The click named no stored seat: bring the window forward only.
    Focus,
    /// The listener went away and this id is back in the queue.
    Skip,
}

/// Route one batch of clicked ids: a stored target goes to the page, and a
/// click whose seat is gone still brings the window forward.
fn route_ids(
    ids: Vec<i32>,
    mut step: impl FnMut(i32) -> Step,
    mut route: impl FnMut(i32, TapTarget),
    mut focus: impl FnMut(),
) {
    for id in ids {
        match step(id) {
            Step::Route(target) => route(id, target),
            Step::Focus => focus(),
            Step::Skip => {}
        }
    }
}

/// The seat a click named before the page asked for it, taken once.
pub(crate) fn take_activated(app: &AppHandle) -> Option<TapTarget> {
    take_queued(&STATE, |id| take_target(app, id))
}

/// Take the first queued click with a stored target; ids with none are spent.
fn take_queued(
    state: &Mutex<Routing>,
    mut take: impl FnMut(i32) -> Option<TapTarget>,
) -> Option<TapTarget> {
    loop {
        let id = {
            let mut held = state.lock().unwrap_or_else(PoisonError::into_inner);
            held.next_queued()?
        };
        if let Some(target) = take(id) {
            return Some(target);
        }
    }
}

#[cfg(test)]
mod tests {
    use forge_primitives::PendingInteractionKind;

    use super::*;

    fn orchestrator() -> SessionSlot {
        SessionSlot::orchestrator("Busytools", "forge")
    }

    /// **A chat tap names its seat and no board**, and a decision wait's tap
    /// keeps the board flag the page routes on; the id travels for the ack.
    #[test]
    fn a_tap_payload_names_the_seat_and_the_board() {
        let ask = route_payload(42, &TapTarget { seat: orchestrator(), board: false })
            .expect("a payload");
        assert_eq!(ask["org"], "Busytools");
        assert_eq!(ask["project"], "forge");
        assert_eq!(ask["label"], "orchestrator");
        assert_eq!(ask["board"], false);
        assert_eq!(ask["notice_id"], 42);

        let wait =
            route_payload(7, &TapTarget { seat: orchestrator(), board: true }).expect("a payload");
        assert_eq!(wait["board"], true);
        assert_eq!(wait["notice_id"], 7);
    }

    /// **The stored target keeps the notice's board flag**: a wait must be
    /// remembered as opening the board, an ask as opening the seat.
    #[test]
    fn a_delivered_notice_remembers_its_board_flag() {
        let wait =
            notice_target(&orchestrator(), &Notice::Wait { words: "sign off".into(), more: 0 });
        assert!(wait.board, "a decision wait opens the board");
        assert_eq!(wait.seat, orchestrator());
        let ask = notice_target(&orchestrator(), &Notice::Ask(PendingInteractionKind::Question));
        assert!(!ask.board, "an ask opens the seat");
    }

    /// **The identifier the notification carries round-trips to the id its
    /// seat was stored under.**
    #[test]
    fn a_notifications_identifier_round_trips_to_its_seat_id() {
        assert_eq!(parse_identifier(&identifier(543_185_000)), Some(543_185_000));
        assert_eq!(parse_identifier("not-an-id"), None);
        assert_eq!(parse_identifier(""), None);
    }

    /// **A click before the listener is queued and drained in order when the
    /// listener attaches**, and a click while attached wakes at once; a
    /// listener that goes away leaves new clicks queued rather than dropped.
    #[test]
    fn clicks_queue_until_the_listener_attaches_and_drain_in_order() {
        let mut routing = Routing::new();
        assert!(!routing.activate(4), "nothing listening: queued, no wake");
        assert!(!routing.set_listening(false, 0), "still not listening");
        assert!(routing.drain_ready().is_empty(), "nothing drains before the listener attaches");
        assert!(routing.set_listening(true, 0), "attaching wakes for the queued click");
        assert_eq!(routing.drain_ready(), vec![4], "queued ids drain in order");
        assert!(routing.drain_ready().is_empty(), "and are taken once");
        assert!(routing.ack(4), "the page acknowledges the route");
        assert!(!routing.ack(4), "an acknowledgement is taken once");
        assert!(routing.activate(7), "a click while listening wakes at once");
        assert_eq!(routing.drain_ready(), vec![7]);
        routing.set_listening(false, 0);
        assert!(!routing.activate(9), "a click after the listener goes is queued again");
        assert_eq!(routing.drain_ready(), Vec::<i32>::new());
    }

    /// **A listener that goes away requeues its unacknowledged routes**, and
    /// a stale acknowledgement from the torn-down page's epoch is ignored.
    #[test]
    fn a_torn_down_page_requeues_inflight_clicks_and_its_stale_epoch_is_ignored() {
        let mut routing = Routing::new();
        routing.activate(4);
        routing.set_listening(true, 0);
        assert_eq!(routing.drain_ready(), vec![4]);
        assert!(routing.is_inflight(4));
        routing.listener_gone();
        assert!(!routing.is_inflight(4), "the in-flight route returned to the queue");
        assert!(!routing.set_listening(true, 0), "the old page's ready is stale");
        assert!(routing.set_listening(true, 1), "the new page's epoch is accepted");
        assert_eq!(routing.drain_ready(), vec![4], "the route is delivered again in order");
        assert!(routing.requeue(4), "an emit failure returns the route again");
        assert_eq!(routing.drain_ready(), vec![4]);
    }

    /// **A cold launch takes the first queued click with a stored target and
    /// skips an id with none**, so a dead id cannot wedge the next click.
    #[test]
    fn a_cold_launch_takes_the_first_known_target_and_skips_unknown_ids() {
        let state = Mutex::new(Routing::new());
        {
            let mut held = state.lock().expect("the routing state");
            held.activate(1);
            held.activate(2);
            held.activate(3);
        }
        let expected = TapTarget { seat: orchestrator(), board: true };
        let taken = take_queued(&state, |id| (id == 2).then(|| expected.clone()));
        assert_eq!(taken, Some(expected));
        assert_eq!(
            state.lock().expect("the routing state").queue.as_slices().0,
            [3],
            "1 was spent, 2 taken, 3 left",
        );
        assert_eq!(take_queued(&state, |_| None), None, "an unknown id drains to nothing");
        assert!(state.lock().expect("the routing state").queue.is_empty());
        assert_eq!(take_queued(&state, |_| None), None, "and the queue stays empty");
    }

    /// **A ready batch routes each stored target in order, skips one the
    /// listener requeued, and focuses the window for a click whose seat is
    /// gone**, so one dead click never swallows the next live one.
    #[test]
    fn a_ready_batch_routes_known_targets_in_order_and_focuses_for_unknown() {
        let mut routed = Vec::new();
        let mut focused = 0_u8;
        route_ids(
            vec![3, 4, 5, 6],
            |id| match id {
                3 => Step::Route(TapTarget { seat: orchestrator(), board: false }),
                4 => Step::Focus,
                5 => Step::Route(TapTarget { seat: orchestrator(), board: true }),
                _ => Step::Skip,
            },
            |id, target| routed.push((id, target.board)),
            || focused = focused.saturating_add(1),
        );
        assert_eq!(routed, vec![(3, false), (5, true)], "known targets route in order");
        assert_eq!(focused, 1, "a click with no stored seat still focuses the window");
    }

    /// **Live targets older than the keep window are pruned**, so a
    /// long-lived client does not accumulate unclicked notifications.
    #[test]
    fn live_targets_older_than_the_keep_window_are_pruned() {
        let now = Instant::now();
        let target = TapTarget { seat: orchestrator(), board: false };
        let mut map = HashMap::new();
        map.insert(1, (target.clone(), now));
        map.insert(
            2,
            (target, now.checked_sub(LIVE_KEEP + Duration::from_secs(1)).expect("a past instant")),
        );
        prune_live(&mut map, now);
        assert!(map.contains_key(&1), "a fresh live target is kept");
        assert!(!map.contains_key(&2), "an expired live target is dropped");
    }
}
