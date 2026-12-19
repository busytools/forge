//! macOS delivery and click routing for ask notifications.
//!
//! **`NSUserNotificationCenter` is used directly** because its delegate is
//! the only macOS path that reports a click both while the app runs and on
//! the launch that click makes. The notification plugin's desktop path never
//! waits for a body click on macOS (`notify-rust` leaves `needs_response`
//! false), so a tap was never routed, and a cold launch had no seat to open.
//! This module installs its own delegate before the app runs, remembers each
//! raised notification's seat under its identifier, and either emits the
//! page's route or leaves the seat for the page's launch ask.

#![allow(
    unsafe_code,
    deprecated,
    reason = "NSUserNotificationCenter is deprecated AppKit API but is the only one whose \
              delegate reports a click that launched the process; the object construction \
              and the delegate property are the module's FFI surface"
)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, OnceLock, PoisonError};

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

/// The app handle the delegate routes a warm click through; `None` until the
/// app's setup hook has run.
static APP: OnceLock<AppHandle> = OnceLock::new();
/// Whether the page has mounted and its notification listener is installable.
static PAGE_READY: AtomicBool = AtomicBool::new(false);
/// Notification ids activated before the page could receive them: a cold
/// launch's click, or one that landed during startup.
static COLD: Mutex<VecDeque<i32>> = Mutex::new(VecDeque::new());
/// Installs the delegate once per process.
static INSTALL: Once = Once::new();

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

/// Remember the app handle so a click after startup routes at once.
pub(crate) fn record_app(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

/// Note that the page's notification listener is being attached.
pub(crate) fn page_ready() {
    PAGE_READY.store(true, Ordering::Release);
}

/// Show one ask as a macOS notification under the id its seat is stored by.
pub(crate) fn deliver(app: &AppHandle, seat: &SessionSlot, notice: &Notice) -> Result<(), String> {
    let id = launch::remember(app, seat, notice.board());
    let title = title(seat);
    let body = notice.body();
    let app = app.clone();
    app.run_on_main_thread(move || {
        install_delegate();
        let notification = NSUserNotification::new();
        notification.setTitle(Some(&NSString::from_str(&title)));
        notification.setInformativeText(Some(&NSString::from_str(&body)));
        notification.setIdentifier(Some(&NSString::from_str(&id.to_string())));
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

/// Hand a warm click to the page, or leave it for the page's launch ask when
/// the page has not mounted yet.
fn activated(center: &NSUserNotificationCenter, notification: &NSUserNotification) {
    center.removeDeliveredNotification(notification);
    let Some(id) = notification.identifier().and_then(|held| held.to_string().parse::<i32>().ok())
    else {
        return;
    };
    let Some(app) = APP.get() else {
        COLD.lock().unwrap_or_else(PoisonError::into_inner).push_back(id);
        return;
    };
    if !PAGE_READY.load(Ordering::Acquire) {
        COLD.lock().unwrap_or_else(PoisonError::into_inner).push_back(id);
        return;
    }
    let Some(target) = launch::take_remembered(app, id) else {
        return;
    };
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
    if let Some(payload) = route_payload(&target) {
        let _ = app.emit("client://notification", payload);
    }
}

/// The next seat a click named before the page asked for it, taken once.
pub(crate) fn take_activated(app: &AppHandle) -> Option<TapTarget> {
    drain_cold(&COLD, |id| launch::take_remembered(app, id))
}

/// Take the first queued click whose seat is still in the store; ids with no
/// stored seat are spent and skipped.
fn drain_cold(
    queue: &Mutex<VecDeque<i32>>,
    mut take: impl FnMut(i32) -> Option<TapTarget>,
) -> Option<TapTarget> {
    loop {
        let id = {
            let mut held = queue.lock().unwrap_or_else(PoisonError::into_inner);
            held.pop_front()?
        };
        if let Some(target) = take(id) {
            return Some(target);
        }
    }
}

#[cfg(test)]
mod tests {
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

    /// **A cold click is taken in order and an id with no stored seat is
    /// spent**: a click that names nothing must not wedge the next one, and
    /// the answer consumes its entry once.
    #[test]
    fn cold_activations_are_taken_in_order_and_unknown_ids_are_skipped() {
        let queue = Mutex::new(VecDeque::from([4, 5, 6]));
        let expected = TapTarget { seat: orchestrator(), board: true };
        let taken = drain_cold(&queue, |id| (id == 5).then(|| expected.clone()));
        assert_eq!(taken, Some(expected));
        assert_eq!(queue.lock().expect("the queue").as_slices().0, [6], "4 was spent, 5 taken");
        assert_eq!(drain_cold(&queue, |_| None), None, "an unknown id drains to nothing");
    }
}
