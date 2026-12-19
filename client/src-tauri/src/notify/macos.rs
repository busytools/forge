//! macOS delivery and click routing for ask notifications.
//!
//! **`NSUserNotificationCenter` (Foundation) delivers and routes clicks on
//! macOS**: its delegate receives a click both while the app runs and when
//! that click launched the process. The notification plugin's desktop path
//! leaves a macOS notification's `needs_response` false, so a body click was
//! never reported. Every raised notification carries the id its seat is
//! stored under; a delegate installed before the app runs queues the clicked
//! id, and a router thread delivers routes once the page's listener has
//! acknowledged it is attached (`client_notifications_ready`). The
//! deprecated API's delegate is kept because it needs no separate
//! `UNUserNotificationCenter` authorization flow and already carries this
//! app's delivered notifications.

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

use forge_primitives::SessionSlot;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{ClassType, define_class, msg_send};
use objc2_foundation::{
    NSObject, NSObjectProtocol, NSString, NSUserNotification, NSUserNotificationCenter,
    NSUserNotificationCenterDelegate,
};
use tauri::{AppHandle, Emitter as _, Manager as _};

use super::{BOARD_EXTRA, Notice, title};
use crate::launch::{self, TapTarget};

/// Queued notification ids and whether the page's listener is attached.
static STATE: Mutex<Routing> = Mutex::new(Routing::new());
/// Wakes the route worker when a click is queued or the listener attaches.
static WAKE: Condvar = Condvar::new();
/// Installs the delegate once per process.
static INSTALL: Once = Once::new();
/// Targets of the notifications this process raised, by id: a warm click
/// keeps its seat even when the file store could not be written.
static LIVE: OnceLock<Mutex<HashMap<i32, TapTarget>>> = OnceLock::new();

/// What the page's listener and the click queue are doing together. **One
/// mutex** so a click that arrives while the page starts can never fall
/// between a readiness flip and a queue drain.
#[derive(Debug)]
struct Routing {
    ready: bool,
    queue: VecDeque<i32>,
}

impl Routing {
    const fn new() -> Self {
        Self { ready: false, queue: VecDeque::new() }
    }

    /// Queue one clicked notification; answers whether the route worker
    /// should be woken (the listener is attached).
    fn activate(&mut self, id: i32) -> bool {
        self.queue.push_back(id);
        self.ready
    }

    /// Record whether the page's listener is attached; answers whether the
    /// route worker should be woken for a queued click.
    fn set_listening(&mut self, listening: bool) -> bool {
        self.ready = listening;
        listening && !self.queue.is_empty()
    }

    /// Take the ids a ready listener can receive now, in order.
    fn drain_ready(&mut self) -> Vec<i32> {
        if self.ready { self.queue.drain(..).collect() } else { Vec::new() }
    }

    /// Take the next queued id for the page's launch ask.
    fn next_queued(&mut self) -> Option<i32> {
        self.queue.pop_front()
    }
}

fn live() -> &'static Mutex<HashMap<i32, TapTarget>> {
    LIVE.get_or_init(|| Mutex::new(HashMap::new()))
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
    live().lock().unwrap_or_else(PoisonError::into_inner).insert(id, target);
    let title = title(seat);
    let body = notice.body();
    let identifier = identifier(id);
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
}

/// The route a click opens, in the shape the page's `routeFrom` reads: the
/// seat's fields, with `board` true for a decision wait.
fn route_payload(target: &TapTarget) -> Option<serde_json::Value> {
    let Ok(mut seat) = serde_json::to_value(&target.seat) else {
        return None;
    };
    seat[BOARD_EXTRA] = serde_json::json!(target.board);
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

/// Record whether the page's notification listener is attached.
pub(crate) fn set_listening(listening: bool) {
    let wake = {
        let mut held = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        held.set_listening(listening)
    };
    if wake {
        WAKE.notify_one();
    }
}

/// Resolve one id to its target and consume it once from both stores.
fn take_target(app: &AppHandle, id: i32) -> Option<TapTarget> {
    let stored = launch::take_remembered(app, id);
    let held = live().lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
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
fn show_and_route(app: &AppHandle, target: &TapTarget) {
    let Some(payload) = route_payload(target) else {
        return;
    };
    let main = app.clone();
    let _ = app.run_on_main_thread(move || {
        focus_window(&main);
        let _ = main.emit("client://notification", payload);
    });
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
        for id in ids {
            match take_target(app, id) {
                Some(target) => show_and_route(app, &target),
                None => show_without_route(app),
            }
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
    /// keeps the board flag the page routes on.
    #[test]
    fn a_tap_payload_names_the_seat_and_the_board() {
        let ask =
            route_payload(&TapTarget { seat: orchestrator(), board: false }).expect("a payload");
        assert_eq!(ask["org"], "Busytools");
        assert_eq!(ask["project"], "forge");
        assert_eq!(ask["label"], "orchestrator");
        assert_eq!(ask["board"], false);

        let wait =
            route_payload(&TapTarget { seat: orchestrator(), board: true }).expect("a payload");
        assert_eq!(wait["board"], true);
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
        assert!(!routing.set_listening(false), "still not listening");
        assert!(routing.drain_ready().is_empty(), "nothing drains before the listener attaches");
        assert!(routing.set_listening(true), "attaching wakes for the queued click");
        assert_eq!(routing.drain_ready(), vec![4], "queued ids drain in order");
        assert!(routing.drain_ready().is_empty(), "and are taken once");
        assert!(routing.activate(7), "a click while listening wakes at once");
        assert_eq!(routing.drain_ready(), vec![7]);
        routing.set_listening(false);
        assert!(!routing.activate(9), "a click after the listener goes is queued again");
        assert_eq!(routing.drain_ready(), Vec::<i32>::new());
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
    }
}
