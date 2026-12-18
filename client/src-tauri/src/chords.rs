//! The macOS key monitor that keeps the app menu from eating the page
//! canvas's takeover chords.
//!
//! **The page canvas receives the keyboard in WKWebView, but Tauri's default
//! menu claims Cmd+W and the Edit menu's Cmd+A/X/C/V/Z as key equivalents
//! before the DOM sees them.** While the page field holds the keyboard, a
//! local event monitor claims exactly the command chords the takeover owns
//! and forwards them to the page as `client://browser-chord`; every other
//! event - and every one while the bar, the chat or the takeover itself does
//! not hold the page keyboard - passes through unchanged, so the app menu
//! behaves as it always does.

#![allow(
    unsafe_code,
    clippy::ref_as_ptr,
    clippy::fn_params_excessive_bools,
    reason = "AppKit's local event monitor and pasteboard are C APIs, so the FFI calls and their \
              pointers are the module's whole job, and the route reads AppKit's four modifier \
              flags directly"
)]

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2_app_kit::{
    NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSPasteboard, NSPasteboardTypeString,
};
use serde::Serialize;
use tauri::{Emitter as _, Listener as _};

/// The page's event naming a chord the shell forwarded. Kept in step with
/// `client/src/platform/tauri.ts`.
const CHORD_EVENT: &str = "client://browser-chord";
/// The page's event saying whether the takeover's page canvas holds the
/// keyboard. Kept in step with `client/src/platform/tauri.ts`.
const KEYBOARD_EVENT: &str = "client://browser-keyboard";

/// Whether the page canvas currently holds the keyboard, as last reported by
/// the page. The monitor runs on the main thread and the page's event lands
/// on Tauri's event thread, so the flag is the only shared state.
static PAGE_KEYBOARD: AtomicBool = AtomicBool::new(false);

/// The takeover's command chords, as the monitor names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chord {
    /// Cmd+W lowers the takeover.
    Lower,
    /// Cmd+[ moves the page's own history back.
    Back,
    /// Cmd+] moves the page's own history forward.
    Forward,
    /// One of the editing letters the remote page receives.
    Editing(&'static str),
}

impl Chord {
    /// The chord's name in the page's `client://browser-chord` payload.
    fn name(self) -> &'static str {
        match self {
            Self::Lower => "w",
            Self::Back => "[",
            Self::Forward => "]",
            Self::Editing(name) => name,
        }
    }

    /// Whether the chord is Cmd+V, whose payload carries the pasteboard text.
    fn is_paste(self) -> bool {
        matches!(self, Self::Editing("v"))
    }
}

/// What a key press does when the page canvas has the keyboard.
///
/// **Only EXACTLY Command is the takeover's.** Cmd+Shift+W, Cmd+Option+W and
/// Cmd+Control+W belong to the app, as they do outside the takeover, and so
/// does every key not named here. The character is lower-cased because the
/// menu matches characters rather than physical keys.
fn route(
    character: char,
    command: bool,
    shift: bool,
    option: bool,
    control: bool,
    active: bool,
) -> Option<Chord> {
    if !active || !command || shift || option || control {
        return None;
    }
    match character.to_ascii_lowercase() {
        'w' => Some(Chord::Lower),
        '[' => Some(Chord::Back),
        ']' => Some(Chord::Forward),
        'a' => Some(Chord::Editing("a")),
        'x' => Some(Chord::Editing("x")),
        'c' => Some(Chord::Editing("c")),
        'v' => Some(Chord::Editing("v")),
        'z' => Some(Chord::Editing("z")),
        _ => None,
    }
}

/// The payload the page receives for a forwarded chord.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct ChordEvent {
    chord: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

/// Install the page's keyboard-state listener and the local key monitor.
pub(crate) fn install(app: &tauri::AppHandle) {
    let _ = app.listen_any(KEYBOARD_EVENT, |event| {
        let active = serde_json::from_str::<serde_json::Value>(event.payload())
            .ok()
            .and_then(|payload| payload.get("active").and_then(serde_json::Value::as_bool))
            .unwrap_or(false);
        PAGE_KEYBOARD.store(active, Ordering::Relaxed);
    });
    let forward = app.clone();
    let block = block2::RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        let pass = event.as_ptr();
        // SAFETY: AppKit hands the monitor a live event for the duration of
        // the call, and this block returns before that call returns.
        let event_ref = unsafe { event.as_ref() };
        if !PAGE_KEYBOARD.load(Ordering::Relaxed) || event_ref.r#type() != NSEventType::KeyDown {
            return pass;
        }
        let Some(characters) = event_ref.charactersIgnoringModifiers() else {
            return pass;
        };
        let Some(character) = characters.to_string().chars().next() else {
            return pass;
        };
        let flags = event_ref.modifierFlags();
        let Some(chord) = route(
            character,
            flags.contains(NSEventModifierFlags::Command),
            flags.contains(NSEventModifierFlags::Shift),
            flags.contains(NSEventModifierFlags::Option),
            flags.contains(NSEventModifierFlags::Control),
            true,
        ) else {
            return pass;
        };
        let text = if chord.is_paste() { pasteboard_text() } else { None };
        let payload = ChordEvent { chord: chord.name(), text };
        if let Err(why) = forward.emit(CHORD_EVENT, payload) {
            tauri_plugin_log::log::warn!(
                "a browser chord could not reach the page (event_name \
                 client_browser_chord_undelivered, {}): {why}",
                chord.name()
            );
        }
        std::ptr::null_mut()
    });
    // SAFETY: the setup runs on the main thread, the mask is AppKit's own
    // key-down mask, and the monitor copies the block it is registered with.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &block)
    };
    if let Some(monitor) = monitor {
        // **The monitor lives as long as the app**, so its token is kept
        // rather than dropped: releasing the token removes the monitor.
        std::mem::forget(monitor);
    } else {
        tauri_plugin_log::log::warn!(
            "the browser chord monitor was refused (event_name client_browser_chord_monitor_refused)"
        );
    }
}

/// The general pasteboard's text, for a Cmd+V the shell claimed.
fn pasteboard_text() -> Option<String> {
    let pasteboard = NSPasteboard::generalPasteboard();
    // SAFETY: the pasteboard type is a static string AppKit owns.
    let text = unsafe { pasteboard.stringForType(NSPasteboardTypeString) }?;
    let text = text.to_string();
    if text.is_empty() { None } else { Some(text) }
}

#[cfg(test)]
mod tests {
    use super::{CHORD_EVENT, Chord, ChordEvent, KEYBOARD_EVENT, route};

    /// **Only EXACTLY Command is the takeover's**, and only the eight chords
    /// the page claims; matching is on the character rather than the key.
    #[test]
    fn only_exact_command_chords_are_claimed() {
        assert_eq!(route('w', true, false, false, false, true), Some(Chord::Lower));
        assert_eq!(route('[', true, false, false, false, true), Some(Chord::Back));
        assert_eq!(route(']', true, false, false, false, true), Some(Chord::Forward));
        assert_eq!(route('a', true, false, false, false, true), Some(Chord::Editing("a")));
        assert_eq!(route('x', true, false, false, false, true), Some(Chord::Editing("x")));
        assert_eq!(route('c', true, false, false, false, true), Some(Chord::Editing("c")));
        assert_eq!(route('v', true, false, false, false, true), Some(Chord::Editing("v")));
        assert_eq!(route('z', true, false, false, false, true), Some(Chord::Editing("z")));
        assert_eq!(
            route('W', true, false, false, false, true),
            Some(Chord::Lower),
            "an upper-case character from the keyboard still names its chord"
        );
    }

    /// **The menu's chords are untouched outside the page keyboard**: an
    /// inactive page, an extra modifier, no Command and any other key all
    /// pass straight through to AppKit.
    #[test]
    fn a_chord_outside_the_takeover_is_left_to_the_app() {
        assert_eq!(
            route('w', true, false, false, false, false),
            None,
            "the page canvas does not hold the keyboard"
        );
        assert_eq!(route('w', false, false, false, false, true), None, "no Command");
        assert_eq!(route('w', true, true, false, false, true), None, "Cmd+Shift+W");
        assert_eq!(route('w', true, false, true, false, true), None, "Cmd+Option+W");
        assert_eq!(route('w', true, false, false, true, true), None, "Cmd+Control+W");
        assert_eq!(route('b', true, false, false, false, true), None, "Cmd+B is the app's");
        assert_eq!(route(' ', true, false, false, false, true), None);
    }

    #[test]
    fn the_payload_names_the_chord_and_only_paste_carries_text() {
        assert_eq!(
            serde_json::to_value(ChordEvent { chord: Chord::Lower.name(), text: None }).ok(),
            Some(serde_json::json!({ "chord": "w" }))
        );
        assert_eq!(
            serde_json::to_value(ChordEvent {
                chord: Chord::Editing("v").name(),
                text: Some("hi".to_owned())
            })
            .ok(),
            Some(serde_json::json!({ "chord": "v", "text": "hi" }))
        );
    }

    /// **Both sides of the language boundary spell these literals**, so a
    /// rename on either side alone would leave the hook forwarding into the
    /// void with every test green; the page's source is read back here.
    #[test]
    fn the_page_listens_for_the_same_event_names() {
        let page = include_str!("../../src/platform/tauri.ts");
        for name in [CHORD_EVENT, KEYBOARD_EVENT] {
            assert!(page.contains(name), "the page does not name {name}");
        }
    }
}
