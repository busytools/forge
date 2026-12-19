//! macOS delivery and click routing for ask notifications.
//!
//! **`NSUserNotificationCenter` (Foundation) delivers and routes clicks on
//! macOS**: its delegate receives a click while the app runs, and a click
//! that launched the process arrives in the finish-launching notification's
//! `userInfo` (`NSApplicationLaunchUserNotificationKey`), which an observer
//! registered before the app runs queues. The notification plugin's desktop
//! path leaves a macOS notification's `needs_response` false, so a body click
//! was never reported. Every raised notification carries the id its seat is
//! stored under; the delegate and observer queue the clicked id, and a router
//! thread delivers routes once the page's listener has acknowledged it is
//! attached (`client_notifications_ready`). A click stays queued (or in
//! flight) until the page acknowledges the route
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
use objc2::{ClassType, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplicationDidFinishLaunchingNotification, NSApplicationLaunchUserNotificationKey,
};
use objc2_foundation::{
    NSDictionary, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol, NSString,
    NSUserNotification, NSUserNotificationCenter, NSUserNotificationCenterDelegate,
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
/// Registers the finish-launching observer once per process.
static LAUNCH_OBSERVER: Once = Once::new();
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
    /// Minted on every subscription read and bumped on a content-process
    /// crash; minting supersedes the previous listener atomically, disarming
    /// it and requeueing its in-flight routes, so a ready, teardown or
    /// acknowledgement from an older listener is ignored.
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

    /// Mint a fresh epoch for a new listener subscription; every read is a
    /// new epoch so a newer subscription supersedes an older listener's
    /// ready, teardown and acknowledgement. Minting supersedes the previous
    /// listener atomically: it disarms it and requeues its in-flight routes
    /// in order, whether or not the old listener's teardown has arrived.
    fn mint_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        self.gone();
        self.epoch
    }

    /// Record whether the page's listener is attached; answers whether the
    /// route worker should be woken for a queued click. A stale epoch from an
    /// older listener is ignored; a teardown at the current epoch stops
    /// delivery and requeues in-flight routes without bumping the epoch (the
    /// next subscription's read mints its own and supersedes the listener
    /// atomically, and a same-epoch stale ack is harmless because `gone`
    /// moved the id out of `inflight`).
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

    /// The webview content process terminated: bump the epoch so the old
    /// page's ready and acknowledgements are stale, stop delivering, and put
    /// in-flight routes back at the head of the queue in order.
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

/// Remember one live warm target, pruning expired entries as it goes.
fn remember_live(id: i32, target: TapTarget, now: Instant) {
    let mut held = live().lock().unwrap_or_else(PoisonError::into_inner);
    prune_live(&mut held, now);
    held.insert(id, (target, now));
}

/// Forget one live warm target.
fn forget_live(id: i32) {
    live().lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
}

/// Remember one live warm target and schedule its notification; a schedule
/// that fails forgets the entry so a dead notification leaves no target.
fn deliver_live(
    id: i32,
    target: TapTarget,
    now: Instant,
    schedule: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    remember_live(id, target, now);
    if let Err(why) = schedule() {
        forget_live(id);
        return Err(why);
    }
    Ok(())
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

// Observes the app's launch: a click on a notification while forge is not
// running does not reach the notification center's delegate, so the clicked
// notification arrives in `NSApplicationDidFinishLaunchingNotification`'s
// userInfo instead.
define_class!(
    #[unsafe(super(NSObject))]
    #[name = "ForgeLaunchObserver"]
    struct LaunchObserver;

    unsafe impl NSObjectProtocol for LaunchObserver {}

    impl LaunchObserver {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, notification: &NSNotification) {
            launch_clicked(notification);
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

/// Observe the finish-launching notification once per process, so a click
/// that launched forge is queued like a click on a running forge.
pub(crate) fn install_launch_observer() {
    LAUNCH_OBSERVER.call_once(|| {
        // SAFETY: `+new` returns an initialized +1 observer; the center keeps
        // it unretained, so it is leaked for the process's life.
        let observer: Retained<LaunchObserver> = unsafe { msg_send![LaunchObserver::class(), new] };
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: the observer lives for the process's life and implements the
        // selector it is registered under.
        unsafe {
            center.addObserver_selector_name_object(
                &observer,
                sel!(applicationDidFinishLaunching:),
                Some(NSApplicationDidFinishLaunchingNotification),
                None,
            );
        }
        std::mem::forget(observer);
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
    let title = title(seat);
    let body = notice.body();
    let identifier = identifier(id);
    deliver_live(id, target, Instant::now(), || {
        app.run_on_main_thread(move || {
            install_delegate();
            let notification = NSUserNotification::new();
            notification.setTitle(Some(&NSString::from_str(&title)));
            notification.setInformativeText(Some(&NSString::from_str(&body)));
            notification.setIdentifier(Some(&NSString::from_str(&identifier)));
            let center = NSUserNotificationCenter::defaultUserNotificationCenter();
            center.deliverNotification(&notification);
        })
        .map_err(|why| why.to_string())
    })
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

/// Queue one clicked notification id and wake the route worker when the
/// listener is attached; answers whether it woke.
fn queue_click(id: i32) -> bool {
    let wake = {
        let mut held = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        held.activate(id)
    };
    if wake {
        WAKE.notify_one();
    }
    wake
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
    let _ = queue_click(id);
}

/// The notification a finish-launching userInfo names: the id its seat is
/// stored under and the notification itself, when the app was launched by a
/// notification click.
fn launch_notification<K>(
    info: &NSDictionary<K, objc2::runtime::AnyObject>,
) -> Option<(i32, Retained<NSUserNotification>)>
where
    K: objc2::Message + ?Sized,
{
    // SAFETY: the launch key is an AppKit constant valid for the process.
    let key = unsafe { NSApplicationLaunchUserNotificationKey };
    // SAFETY: `objectForKey:` answers the value stored under the launch key.
    let held: Option<Retained<objc2::runtime::AnyObject>> =
        unsafe { msg_send![info, objectForKey: key] };
    let launched = held?.downcast::<NSUserNotification>().ok()?;
    let id = parse_identifier(&launched.identifier()?.to_string())?;
    Some((id, launched))
}

/// The process's notification center, when it has one: a test binary with no
/// app behind it answers none, and the launch click is still queued.
fn default_center() -> Option<Retained<NSUserNotificationCenter>> {
    // SAFETY: `defaultUserNotificationCenter` answers the process's center.
    unsafe { msg_send![NSUserNotificationCenter::class(), defaultUserNotificationCenter] }
}

/// A click that launched this process arrives in the finish-launching
/// notification's userInfo rather than through the center's delegate.
fn launch_clicked(notification: &NSNotification) {
    let Some(info) = notification.userInfo() else {
        return;
    };
    let Some((id, launched)) = launch_notification(&info) else {
        return;
    };
    if let Some(center) = default_center() {
        center.removeDeliveredNotification(&launched);
    }
    let _ = queue_click(id);
}

/// Mint a fresh epoch for one subscription: each subscription reads its own,
/// so a newer subscription supersedes an older listener's ready, teardown and
/// acknowledgement, and a stale page's epoch is rejected. Minting supersedes
/// the previous listener atomically: it disarms the listener and requeues its
/// in-flight routes.
pub(crate) fn epoch() -> u64 {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).mint_epoch()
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

/// The webview content process terminated; clicks queue until the new page's
/// listener attaches.
pub(crate) fn listener_gone() {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).listener_gone();
}

/// Whether the page's listener is currently acknowledged.
#[cfg(test)]
pub(crate) fn listening_for_test() -> bool {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).ready
}

/// The page confirmed it received a route at `epoch`; a stale epoch is
/// ignored, and the stored target is spent once.
pub(crate) fn received(app: &AppHandle, id: i32, epoch: u64) {
    let _ = ack_route(&STATE, id, epoch, || {
        let _ = take_target(app, id);
    });
}

/// Fence one page acknowledgement by its teardown epoch; the target is
/// consumed outside the routing lock only when the id was still in flight.
fn ack_route(state: &Mutex<Routing>, id: i32, epoch: u64, take: impl FnOnce()) -> bool {
    let acked = {
        let mut held = state.lock().unwrap_or_else(PoisonError::into_inner);
        epoch == held.epoch && held.ack(id)
    };
    if !acked {
        return false;
    }
    take();
    true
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

/// Schedule one route on the main thread, requeueing the id when the payload
/// could not be built or the schedule failed; answers whether it scheduled.
fn schedule_route(
    id: i32,
    payload: Option<serde_json::Value>,
    schedule: impl FnOnce(serde_json::Value) -> Result<(), String>,
    requeue: &mut impl FnMut(i32),
) -> bool {
    let Some(payload) = payload else {
        requeue(id);
        return false;
    };
    if schedule(payload).is_err() {
        requeue(id);
        return false;
    }
    true
}

/// Emit one route to the page, focusing the window whether or not the emit
/// lands; a failed emit requeues the id.
fn emit_route(
    id: i32,
    payload: serde_json::Value,
    focus: impl FnOnce(),
    emit: impl FnOnce(serde_json::Value) -> Result<(), String>,
    requeue: &mut impl FnMut(i32),
) -> bool {
    focus();
    if emit(payload).is_err() {
        requeue(id);
        return false;
    }
    true
}

/// Build one route's payload from the stored target and schedule it,
/// requeueing the id when the payload cannot be built or the schedule fails.
fn hand_route(
    id: i32,
    target: &TapTarget,
    schedule: impl FnOnce(serde_json::Value) -> Result<(), String>,
    requeue: &mut impl FnMut(i32),
) -> bool {
    schedule_route(id, route_payload(id, target), schedule, requeue)
}

/// Bring the window forward and hand the route to the page.
fn show_and_route(app: &AppHandle, id: i32, target: &TapTarget) {
    let mut requeue = requeue_id;
    let _ = hand_route(
        id,
        target,
        |payload| {
            let main = app.clone();
            app.run_on_main_thread(move || {
                let mut requeue = requeue_id;
                emit_route(
                    id,
                    payload,
                    || focus_window(&main),
                    |payload| main.emit(NOTIFICATION_EVENT, payload).map_err(|why| why.to_string()),
                    &mut requeue,
                );
            })
            .map_err(|why| why.to_string())
        },
        &mut requeue,
    );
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
            |id| step_for(&STATE, id, |id| look_target(app, id)),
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

/// What one drained id asks for, without holding the routing lock across the
/// target lookup's file I/O: check inflight under the lock, drop it for the
/// lookup, then lock once more to confirm the listener is still attached and
/// acknowledge a missing target.
fn step_for(state: &Mutex<Routing>, id: i32, look: impl FnOnce(i32) -> Option<TapTarget>) -> Step {
    let inflight = state.lock().unwrap_or_else(PoisonError::into_inner).is_inflight(id);
    if !inflight {
        return Step::Skip;
    }
    let found = look(id);
    let mut held = state.lock().unwrap_or_else(PoisonError::into_inner);
    if !held.is_inflight(id) {
        return Step::Skip;
    }
    match found {
        Some(target) => Step::Route(target),
        None => {
            if held.ack(id) {
                Step::Focus
            } else {
                Step::Skip
            }
        }
    }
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

    /// **A click that launched the app is read from the finish-launching
    /// notification's userInfo under the launch key**, so a cold launch
    /// queues the same id a warm click's delegate callback queues.
    #[test]
    fn a_launch_notification_names_the_clicked_ids_seat() {
        let launched = NSUserNotification::new();
        launched.setIdentifier(Some(&NSString::from_str("42")));
        // SAFETY: the launch key is an AppKit constant valid for the process.
        let key = unsafe { NSApplicationLaunchUserNotificationKey };
        let launched_any: &objc2::runtime::AnyObject = &launched;
        let info = NSDictionary::from_slices(&[key], &[launched_any]);
        let (id, found) = launch_notification(&info).expect("the launch key names a notification");
        assert_eq!(id, 42, "the identifier round-trips to the stored id");
        assert_eq!(
            found.identifier().map(|held| held.to_string()).as_deref(),
            Some("42"),
            "and the notification itself comes back for removal",
        );
    }

    /// **A finish-launching notification without the launch key, or whose
    /// value is not a notification with a numeric identifier, names no
    /// click**, so an ordinary launch queues nothing.
    #[test]
    fn a_launch_notification_without_a_clicked_id_names_nothing() {
        let empty: Retained<NSDictionary<NSString, objc2::runtime::AnyObject>> =
            NSDictionary::from_slices(&[] as &[&NSString], &[] as &[&objc2::runtime::AnyObject]);
        assert!(launch_notification(&empty).is_none(), "no launch key, no click");

        // SAFETY: the launch key is an AppKit constant valid for the process.
        let key = unsafe { NSApplicationLaunchUserNotificationKey };
        let text = NSString::from_str("not a notification");
        let wrong: &objc2::runtime::AnyObject = &text;
        let not_a_notification = NSDictionary::from_slices(&[key], &[wrong]);
        assert!(
            launch_notification(&not_a_notification).is_none(),
            "a value that is not a notification names no click",
        );

        let unnumbered = NSUserNotification::new();
        unnumbered.setIdentifier(Some(&NSString::from_str("not-an-id")));
        let unnumbered_any: &objc2::runtime::AnyObject = &unnumbered;
        let bad = NSDictionary::from_slices(&[key], &[unnumbered_any]);
        assert!(launch_notification(&bad).is_none(), "a non-numeric id names no click");

        let bare = NSUserNotification::new();
        let bare_any: &objc2::runtime::AnyObject = &bare;
        let no_id = NSDictionary::from_slices(&[key], &[bare_any]);
        assert!(launch_notification(&no_id).is_none(), "no identifier names no click");
    }

    /// **Posting the finish-launching notification queues the click its
    /// launch key carries**, so a cold launch's click reaches the page; a
    /// launch without the key queues nothing.
    #[test]
    fn a_finish_launching_notification_queues_its_clicked_id() {
        *STATE.lock().expect("the routing state") = Routing::new();
        install_launch_observer();
        install_launch_observer();
        let center = NSNotificationCenter::defaultCenter();

        // SAFETY: the notification name is an AppKit constant valid for the
        // process, and the posts carry owned objects.
        unsafe {
            center.postNotificationName_object(NSApplicationDidFinishLaunchingNotification, None);
        }
        assert!(
            STATE.lock().expect("the routing state").queue.is_empty(),
            "a plain launch queues nothing",
        );
        let empty: Retained<NSDictionary> = NSDictionary::new();
        unsafe {
            center.postNotificationName_object_userInfo(
                NSApplicationDidFinishLaunchingNotification,
                None,
                Some(&empty),
            );
        }
        assert!(
            STATE.lock().expect("the routing state").queue.is_empty(),
            "a launch with an empty userInfo queues nothing",
        );

        let launched = NSUserNotification::new();
        launched.setIdentifier(Some(&NSString::from_str("42")));
        // SAFETY: the launch key is an AppKit constant valid for the process.
        let key = unsafe { NSApplicationLaunchUserNotificationKey };
        let launched_any: &objc2::runtime::AnyObject = &launched;
        let info: Retained<NSDictionary> = unsafe {
            NSDictionary::dictionaryWithObject_forKey(launched_any, ProtocolObject::from_ref(key))
        };
        // SAFETY: the notification name is an AppKit constant valid for the
        // process, and the post carries owned objects.
        unsafe {
            center.postNotificationName_object_userInfo(
                NSApplicationDidFinishLaunchingNotification,
                None,
                Some(&info),
            );
        }
        let queued: Vec<i32> =
            STATE.lock().expect("the routing state").queue.iter().copied().collect();
        assert_eq!(queued, vec![42], "one launch notification queues its id once");
        *STATE.lock().expect("the routing state") = Routing::new();
    }

    /// **A click before the listener is queued and drained in order when the
    /// listener attaches**, and a click while attached wakes at once; a
    /// listener that goes away leaves new clicks queued rather than dropped.
    #[test]
    fn clicks_queue_until_the_listener_attaches_and_drain_in_order() {
        let mut routing = Routing::new();
        assert!(!routing.activate(4), "nothing listening: queued, no wake");
        assert!(!routing.set_listening(false, 0), "still not listening");
        assert_eq!(routing.epoch, 0, "a teardown does not advance the epoch");
        assert!(routing.drain_ready().is_empty(), "nothing drains before the listener attaches");
        assert!(routing.set_listening(true, 0), "attaching wakes for the queued click");
        assert_eq!(routing.drain_ready(), vec![4], "queued ids drain in order");
        assert!(routing.drain_ready().is_empty(), "and are taken once");
        assert!(routing.ack(4), "the page acknowledges the route");
        assert!(!routing.ack(4), "an acknowledgement is taken once");
        assert!(routing.activate(7), "a click while listening wakes at once");
        assert_eq!(routing.drain_ready(), vec![7]);
        routing.set_listening(false, 0);
        assert_eq!(routing.epoch, 0, "the page's teardown does not advance the epoch");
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
        routing.listener_gone();
        assert!(!routing.is_inflight(4), "the in-flight route returned to the queue");
        assert!(!routing.set_listening(true, 0), "the old page's ready is stale");
        assert!(routing.set_listening(true, 1), "the new page's epoch is accepted");
        assert_eq!(routing.drain_ready(), vec![4], "the route is delivered again in order");
        assert!(routing.requeue(4), "an emit failure returns the route again");
        assert_eq!(routing.drain_ready(), vec![4]);
    }

    /// **A page's own teardown requeues its in-flight routes and marks the
    /// listener not ready**, and the next subscription's minted epoch
    /// supersedes it, so the torn-down listener's ready is ignored and the
    /// new epoch's ready drains the requeued route.
    #[test]
    fn a_page_teardown_requeues_inflight_clicks_and_a_new_subscription_mints_the_epoch() {
        let mut routing = Routing::new();
        routing.activate(4);
        assert!(routing.set_listening(true, 0));
        assert_eq!(routing.drain_ready(), vec![4]);
        assert!(!routing.set_listening(false, 0), "a teardown is not a wake");
        assert_eq!(routing.epoch, 0, "a teardown does not advance the epoch");
        assert!(!routing.ready, "the listener is no longer attached");
        assert!(!routing.is_inflight(4), "the in-flight route returned to the queue");
        assert_eq!(routing.mint_epoch(), 1, "the next subscription mints a new epoch");
        assert!(!routing.set_listening(true, 0), "a ready from the torn-down epoch is stale");
        assert!(!routing.set_listening(false, 0), "a stale teardown changes nothing");
        assert_eq!(routing.epoch, 1, "and does not mint another epoch");
        assert!(routing.set_listening(true, 1), "the new page's epoch is accepted");
        assert_eq!(routing.drain_ready(), vec![4], "the requeued route is delivered again");
    }

    /// **Minting a new epoch atomically supersedes the armed listener**:
    /// disarms it and moves its in-flight routes back to the head of the
    /// queue, so the old listener's late teardown changes nothing and the new
    /// listener drains them; minting an idle routing is harmless.
    #[test]
    fn a_new_subscription_disarms_the_armed_listener_and_requeues_its_inflight_clicks() {
        let mut routing = Routing::new();
        routing.activate(8);
        let first = routing.mint_epoch();
        assert!(routing.set_listening(true, first));
        assert_eq!(routing.drain_ready(), vec![8], "the first listener drains the click");
        let second = routing.mint_epoch();
        assert_eq!(second, first + 1, "the resubscription mints the next epoch");
        assert!(!routing.ready, "the new subscription disarmed the old listener");
        assert!(!routing.is_inflight(8), "its in-flight route returned to the queue");
        assert_eq!(routing.queue.front(), Some(&8), "at the head, awaiting the new listener");
        assert!(!routing.set_listening(false, first), "the stale teardown is ignored");
        assert!(!routing.ready, "and the listener stays disarmed");
        assert_eq!(routing.queue.front(), Some(&8), "while the route stays queued");
        assert!(routing.set_listening(true, second), "the new listener wakes for it");
        assert_eq!(routing.drain_ready(), vec![8], "and drains the requeued click");

        let mut idle = Routing::new();
        idle.activate(3);
        idle.mint_epoch();
        assert!(!idle.ready, "minting an idle routing leaves it disarmed");
        assert!(idle.drain_ready().is_empty(), "and nothing drains");
        assert_eq!(idle.queue.front(), Some(&3), "while the queued click waits");
    }

    /// **A resubscription mints its own epoch without a teardown bumping
    /// it**, so neither a teardown before the second read nor a late teardown
    /// from listener 1 after listener 2 is armed can strand its ready; the
    /// superseded listener's teardown and acknowledgement are ignored and the
    /// new epoch's consumes the target once.
    #[test]
    fn a_resubscription_mints_a_fresh_epoch_and_the_old_epoch_ack_is_ignored() {
        *STATE.lock().expect("the routing state") = Routing::new();
        let first = epoch();
        assert_eq!(first, 1, "the first subscription mints epoch 1");
        set_listening(true, first);
        {
            let mut held = STATE.lock().expect("the routing state");
            held.activate(8);
            assert_eq!(held.drain_ready(), vec![8], "the route drains to listener 1");
        }
        set_listening(false, first);
        assert!(!listening_for_test(), "listener 1's teardown marks the listener not ready");
        {
            let held = STATE.lock().expect("the routing state");
            assert!(!held.is_inflight(8), "listener 1's teardown requeued the route");
            assert!(held.queue.contains(&8), "and the route waits for the next listener");
        }
        let second = epoch();
        assert_eq!(second, 2, "the second subscription mints epoch 2");
        set_listening(true, second);
        {
            let mut held = STATE.lock().expect("the routing state");
            assert_eq!(held.drain_ready(), vec![8], "listener 2 drains the same id");
        }
        {
            let mut held = STATE.lock().expect("the routing state");
            assert!(!held.set_listening(false, first), "listener 1's late teardown is stale");
        }
        assert!(listening_for_test(), "listener 2 stays armed after the late teardown");
        {
            let held = STATE.lock().expect("the routing state");
            assert!(held.is_inflight(8), "listener 2's route stays in flight");
            assert!(held.queue.is_empty(), "and the late teardown requeues nothing");
        }
        let mut taken = 0_u8;
        assert!(
            !ack_route(&STATE, 8, first, || {
                assert!(STATE.try_lock().is_ok(), "the routing lock is released before take");
                taken += 1;
            }),
            "listener 1's ack is ignored",
        );
        assert_eq!(taken, 0, "a stale ack does not consume the target");
        assert!(
            STATE.lock().expect("the routing state").is_inflight(8),
            "listener 2's route stays in flight",
        );
        assert!(
            ack_route(&STATE, 8, second, || {
                assert!(STATE.try_lock().is_ok(), "the routing lock is released before take");
                taken += 1;
            }),
            "listener 2's ack is accepted",
        );
        assert_eq!(taken, 1, "the target is consumed once");
        assert!(!STATE.lock().expect("the routing state").is_inflight(8), "and only once");
        assert!(
            !ack_route(&STATE, 8, second, || {
                assert!(STATE.try_lock().is_ok(), "the routing lock is released before take");
                taken += 1;
            }),
            "a repeat of it is refused",
        );
        assert_eq!(taken, 1, "and consumes nothing more");
        *STATE.lock().expect("the routing state") = Routing::new();
    }

    /// **`gone` keeps every in-flight id ahead of the queued ids, in order**,
    /// so a teardown never reorders a batch or leaves a queued click in front
    /// of one already delivered.
    #[test]
    fn a_teardown_requeues_inflight_ids_ahead_of_queued_ids_in_order() {
        let mut routing = Routing::new();
        routing.activate(1);
        routing.activate(2);
        assert!(routing.set_listening(true, 0));
        assert_eq!(routing.drain_ready(), vec![1, 2]);
        assert!(routing.activate(3), "a click while listening queues");
        routing.listener_gone();
        assert!(routing.set_listening(true, 1), "the new page wakes for the queued clicks");
        assert_eq!(routing.drain_ready(), vec![1, 2, 3]);
    }

    /// **An acknowledgement from a torn-down page's epoch is ignored**, and
    /// does not consume the target the new page is still owed.
    #[test]
    fn a_stale_epoch_ack_is_ignored_and_does_not_consume_the_target() {
        let state = Mutex::new(Routing::new());
        {
            let mut held = state.lock().expect("the routing state");
            held.activate(5);
            assert!(held.set_listening(true, 0));
            assert_eq!(held.drain_ready(), vec![5]);
            held.listener_gone();
            assert!(held.set_listening(true, 1));
            assert_eq!(held.drain_ready(), vec![5], "the new page drains the same id");
        }
        let mut taken = 0_u8;
        assert!(
            !ack_route(&state, 5, 0, || {
                assert!(state.try_lock().is_ok(), "the routing lock is released before take");
                taken += 1;
            }),
            "the old epoch's ack is ignored",
        );
        assert_eq!(taken, 0, "a stale ack does not consume the target");
        assert!(
            state.lock().expect("the routing state").is_inflight(5),
            "the new page's route stays in flight",
        );
    }

    /// **An acknowledgement at the current epoch consumes the target once**,
    /// and a repeat of it is refused.
    #[test]
    fn an_ack_at_the_current_epoch_consumes_the_target_once() {
        let state = Mutex::new(Routing::new());
        {
            let mut held = state.lock().expect("the routing state");
            held.activate(6);
            assert!(held.set_listening(true, 0));
            assert_eq!(held.drain_ready(), vec![6]);
        }
        let mut taken = 0_u8;
        assert!(
            ack_route(&state, 6, 0, || {
                assert!(state.try_lock().is_ok(), "the routing lock is released before take");
                taken += 1;
            }),
            "the current epoch acks the route",
        );
        assert_eq!(taken, 1, "the target is consumed once");
        assert!(!state.lock().expect("the routing state").is_inflight(6), "and only once");
        assert!(
            !ack_route(&state, 6, 0, || {
                assert!(state.try_lock().is_ok(), "the routing lock is released before take");
                taken += 1;
            }),
            "a second ack is refused",
        );
        assert_eq!(taken, 1, "and consumes nothing more");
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

    fn inflight_state(id: i32) -> Mutex<Routing> {
        let state = Mutex::new(Routing::new());
        {
            let mut held = state.lock().expect("the routing state");
            held.activate(id);
            assert!(held.set_listening(true, 0));
            assert_eq!(held.drain_ready(), vec![id]);
        }
        state
    }

    /// **A route step checks in-flight under the lock, drops it for the
    /// target lookup, and decides route, focus or skip from what it finds**:
    /// a routed id stays in flight until the page acknowledges it, a missing
    /// target acks and only focuses, and an id not in flight is skipped
    /// without a lookup.
    #[test]
    fn a_route_step_routes_inflight_ids_acks_a_missing_target_and_skips_the_rest() {
        let state = Mutex::new(Routing::new());
        let target = TapTarget { seat: orchestrator(), board: true };

        let mut looked = false;
        let step = step_for(&state, 1, |_| {
            looked = true;
            Some(target.clone())
        });
        assert!(matches!(step, Step::Skip), "an id not in flight is skipped");
        assert!(!looked, "and its target is never looked up");

        {
            let mut held = state.lock().expect("the routing state");
            held.activate(2);
            assert!(held.set_listening(true, 0));
            assert_eq!(held.drain_ready(), vec![2]);
        }
        let step = step_for(&state, 2, |id| {
            assert_eq!(id, 2);
            assert!(state.try_lock().is_ok(), "the routing lock is not held across the lookup");
            assert!(
                state.lock().expect("the routing state").is_inflight(2),
                "the id stays in flight during the lookup",
            );
            Some(target.clone())
        });
        match step {
            Step::Route(found) => assert_eq!(found, target),
            _ => panic!("an in-flight id with a stored target routes"),
        }
        assert!(
            state.lock().expect("the routing state").is_inflight(2),
            "a routed id stays in flight until the page acknowledges it",
        );

        let step = step_for(&state, 2, |_| None);
        assert!(matches!(step, Step::Focus), "an in-flight id with no target focuses");
        assert!(
            !state.lock().expect("the routing state").is_inflight(2),
            "a focus acknowledged the id",
        );
    }

    /// **A listener teardown during the target lookup skips the id** rather
    /// than routing, acknowledging or focusing a route that is no longer in
    /// flight, whether or not the lookup found a target.
    #[test]
    fn a_route_step_skips_when_the_listener_leaves_during_the_lookup() {
        let target = TapTarget { seat: orchestrator(), board: false };
        let state = inflight_state(3);
        let step = step_for(&state, 3, |_| {
            let mut held =
                state.try_lock().expect("the routing lock is not held across the lookup");
            held.listener_gone();
            Some(target)
        });
        assert!(matches!(step, Step::Skip), "a found target is skipped after the teardown");
        {
            let held = state.lock().expect("the routing state");
            assert!(!held.is_inflight(3), "the teardown took it out of flight");
            assert!(held.queue.contains(&3), "and it waits for the next listener");
        }

        let state = inflight_state(4);
        let step = step_for(&state, 4, |_| {
            state
                .try_lock()
                .expect("the routing lock is not held across the lookup")
                .listener_gone();
            None
        });
        assert!(matches!(step, Step::Skip), "a missing target is skipped after the teardown");
        let held = state.lock().expect("the routing state");
        assert!(!held.is_inflight(4), "the teardown took it out of flight");
        assert!(held.queue.contains(&4), "and it waits for the next listener");
    }

    /// **A route whose payload cannot be built or whose schedule fails is
    /// requeued**, so a click survives a payload or main-thread failure.
    #[test]
    fn a_schedule_failure_requeues_the_route() {
        let payload = serde_json::json!({ "notice_id": 7 });

        let mut requeued = Vec::new();
        let mut seen = None;
        let scheduled = {
            let mut requeue = |id: i32| requeued.push(id);
            schedule_route(
                7,
                Some(payload.clone()),
                |passed| {
                    seen = Some(passed);
                    Err("the main thread is gone".to_owned())
                },
                &mut requeue,
            )
        };
        assert!(!scheduled, "a failed schedule did not schedule");
        assert_eq!(
            seen,
            Some(payload.clone()),
            "the schedule closure receives the payload passed in",
        );
        assert_eq!(requeued, vec![7], "a failed schedule requeues the id");

        let mut requeued = Vec::new();
        let mut invoked = false;
        let built = {
            let mut requeue = |id: i32| requeued.push(id);
            schedule_route(
                8,
                None,
                |_| {
                    invoked = true;
                    Ok(())
                },
                &mut requeue,
            )
        };
        assert!(!built, "a route with no payload does not schedule");
        assert!(!invoked, "a missing payload never invokes the schedule closure");
        assert_eq!(requeued, vec![8], "a missing payload requeues the id");

        let mut requeued = Vec::new();
        let mut scheduled_payload = None;
        let scheduled = {
            let mut requeue = |id: i32| requeued.push(id);
            schedule_route(
                9,
                Some(payload.clone()),
                |passed| {
                    scheduled_payload = Some(passed);
                    Ok(())
                },
                &mut requeue,
            )
        };
        assert!(scheduled, "a scheduled route answers true");
        assert_eq!(
            scheduled_payload,
            Some(payload),
            "the successful schedule receives the payload passed in",
        );
        assert!(requeued.is_empty(), "a scheduled route requeues nothing");
    }

    /// **A failed emit still focuses the window and requeues the route once**,
    /// while a successful emit focuses once and requeues nothing; both
    /// receive the payload passed in.
    #[test]
    fn an_emit_failure_focuses_once_and_requeues_the_route() {
        let payload = serde_json::json!({ "notice_id": 4 });

        let mut focused = 0_u8;
        let mut requeued = Vec::new();
        let mut emitted_payload = None;
        let emitted = {
            let mut requeue = |id: i32| requeued.push(id);
            emit_route(
                4,
                payload.clone(),
                || focused += 1,
                |passed| {
                    emitted_payload = Some(passed);
                    Err("the page is gone".to_owned())
                },
                &mut requeue,
            )
        };
        assert!(!emitted, "a failed emit answers false");
        assert_eq!(
            emitted_payload,
            Some(payload.clone()),
            "the failed emit receives the payload passed in",
        );
        assert_eq!(focused, 1, "the window is focused even when the emit fails");
        assert_eq!(requeued, vec![4], "the failed emit requeues the id once");

        let mut focused = 0_u8;
        let mut requeued = Vec::new();
        let mut emitted_payload = None;
        let emitted = {
            let mut requeue = |id: i32| requeued.push(id);
            emit_route(
                5,
                payload.clone(),
                || focused += 1,
                |passed| {
                    emitted_payload = Some(passed);
                    Ok(())
                },
                &mut requeue,
            )
        };
        assert!(emitted, "a successful emit answers true");
        assert_eq!(
            emitted_payload,
            Some(payload),
            "the successful emit receives the payload passed in",
        );
        assert_eq!(focused, 1, "the window is focused once");
        assert!(requeued.is_empty(), "a successful emit requeues nothing");
    }

    /// **The payload built from the stored target reaches the emit** through
    /// `hand_route` for an ask and a wait alike: the seat fields, the board
    /// flag and the notice id all arrive, the window is focused once, and a
    /// successful emit requeues nothing.
    #[test]
    fn a_handed_route_emits_the_payload_built_from_the_target() {
        for board in [true, false] {
            let id = 11;
            let target = TapTarget { seat: orchestrator(), board };
            let expected = route_payload(id, &target).expect("a payload");
            assert_eq!(expected["org"], "Busytools");
            assert_eq!(expected["project"], "forge");
            assert_eq!(expected["label"], "orchestrator");
            assert_eq!(expected["board"], board);
            assert_eq!(expected["notice_id"], id);

            let mut focused = 0_u8;
            let mut emitted = None;
            let mut emit_requeued = Vec::new();
            let mut requeued = Vec::new();
            let handed = {
                let mut requeue = |id: i32| requeued.push(id);
                hand_route(
                    id,
                    &target,
                    |payload| {
                        let mut requeue = |id: i32| emit_requeued.push(id);
                        let routed = emit_route(
                            id,
                            payload,
                            || focused += 1,
                            |passed| {
                                emitted = Some(passed);
                                Ok(())
                            },
                            &mut requeue,
                        );
                        assert!(routed, "the emitted route succeeded");
                        Ok(())
                    },
                    &mut requeue,
                )
            };
            assert!(handed, "the route scheduled");
            assert_eq!(
                emitted,
                Some(expected),
                "the emit receives the payload built from the target",
            );
            assert_eq!(focused, 1, "the window is focused once");
            assert!(requeued.is_empty(), "a successful hand requeues nothing");
            assert!(emit_requeued.is_empty(), "a successful emit requeues nothing");
        }
    }

    /// **A failed emit through `hand_route` still focuses the window and
    /// requeues the route once**, receiving the payload built from the target.
    #[test]
    fn a_handed_route_requeues_once_when_the_emit_fails() {
        let id = 12;
        let target = TapTarget { seat: orchestrator(), board: false };
        let expected = route_payload(id, &target).expect("a payload");

        let mut focused = 0_u8;
        let mut emitted = None;
        let mut emit_requeued = Vec::new();
        let mut requeued = Vec::new();
        let handed = {
            let mut requeue = |id: i32| requeued.push(id);
            hand_route(
                id,
                &target,
                |payload| {
                    let mut requeue = |id: i32| emit_requeued.push(id);
                    let routed = emit_route(
                        id,
                        payload,
                        || focused += 1,
                        |passed| {
                            emitted = Some(passed);
                            Err("the page is gone".to_owned())
                        },
                        &mut requeue,
                    );
                    assert!(!routed, "the failed emit answered false");
                    Ok(())
                },
                &mut requeue,
            )
        };
        assert!(handed, "the schedule itself answered true");
        assert_eq!(
            emitted,
            Some(expected),
            "the failed emit still receives the payload built from the target",
        );
        assert_eq!(focused, 1, "the window is focused even when the emit fails");
        assert_eq!(emit_requeued, vec![id], "the failed emit requeues the id once");
        assert!(requeued.is_empty(), "the schedule did not fail, so hand_route requeues nothing");
    }

    /// **A delivery whose notification could not be scheduled forgets its
    /// live target**, so a dead notification leaves nothing to click.
    #[test]
    fn a_failed_delivery_forgets_its_live_target() {
        let id = 990_001;
        let target = TapTarget { seat: orchestrator(), board: true };
        let error = deliver_live(id, target, Instant::now(), || Err("no main thread".to_owned()))
            .expect_err("a failed schedule answers the error");
        assert_eq!(error, "no main thread");
        assert!(
            !live().lock().expect("the live map").contains_key(&id),
            "the failed delivery left no live target",
        );
    }

    /// **A scheduled delivery keeps its live target and prunes expired ones**,
    /// so a long-lived client accumulates no unclicked notifications.
    #[test]
    fn a_scheduled_delivery_keeps_its_target_and_prunes_older_ones() {
        let stale = 990_002;
        let id = 990_003;
        let target = TapTarget { seat: orchestrator(), board: true };
        let now = Instant::now();
        let expired = now.checked_sub(LIVE_KEEP + Duration::from_secs(1)).expect("a past instant");
        remember_live(stale, target.clone(), expired);
        let delivered = deliver_live(id, target, now, || Ok(()));
        assert!(delivered.is_ok(), "a scheduled delivery succeeds");
        {
            let held = live().lock().expect("the live map");
            assert!(held.contains_key(&id), "the scheduled delivery's target is kept");
            assert!(!held.contains_key(&stale), "an expired target is pruned");
        }
        forget_live(id);
        forget_live(stale);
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
