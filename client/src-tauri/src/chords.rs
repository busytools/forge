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
//!
//! **App-owned panels and alerts keep their chords**: the monitor claims a
//! key only when the event and the application's key window are the main
//! webview window with no sheet attached, so the file picker, the save panel
//! and the download refusal alert keep Cmd+A/X/C/V/Z/W for themselves.
//!
//! **The page keyboard flag is cleared when the window is destroyed, the web
//! content process dies or the app exits**, because a webview that is gone
//! can no longer report that it released the keyboard.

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

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSPasteboard,
    NSPasteboardTypeString, NSWindow,
};
use serde::Serialize;
use tauri::{Emitter as _, Listener as _, Manager as _};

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

/// Whether the local key monitor is installed, as the shell's setup found it.
/// `false` until AppKit accepts the monitor, and `false` on a refused monitor,
/// so the page never advertises host chords the shell's DOM still expects.
static CHORDS_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Whether the shell's chord monitor is installed.
pub(crate) fn installed() -> bool {
    CHORDS_INSTALLED.load(Ordering::Relaxed)
}

/// Record whether the local key monitor was installed.
pub(crate) fn record_installed(installed: bool) {
    CHORDS_INSTALLED.store(installed, Ordering::Relaxed);
}

/// The outcome of installing the local key monitor, as the page's
/// `client_browser_chords` read reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallOutcome {
    /// AppKit accepted the local key monitor.
    Installed,
    /// The main webview window was not known during setup, so nothing was
    /// installed.
    NoMainWindow,
    /// AppKit refused the local key monitor.
    Refused,
}

impl InstallOutcome {
    /// Whether the monitor is installed for the page to claim.
    fn installed(self) -> bool {
        matches!(self, Self::Installed)
    }
}

/// Record an install outcome as the page's `client_browser_chords` flag.
fn record_outcome(outcome: InstallOutcome) {
    record_installed(outcome.installed());
}

/// Clear the page-keyboard flag when its window, its web content process or
/// the app goes away.
///
/// **A dead page can no longer release the monitor**: after the webview is
/// destroyed, its content process crashes or the app exits the page's own
/// `false` never arrives, and a stale `true` would keep claiming the app's
/// chords with nothing listening. The shell calls this from its run-event
/// handler and from the builder's web-content-process termination hook.
pub(crate) fn reset_keyboard() {
    PAGE_KEYBOARD.store(false, Ordering::Relaxed);
}

/// Whether the page's keyboard-state payload says the page canvas holds the
/// keyboard. A payload that cannot be read defaults to `false`, so the monitor
/// never claims the chords on a message it could not understand.
fn parse_keyboard(payload: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|payload| payload.get("active").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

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

/// Whether the monitor claims a key event for the page canvas.
///
/// **Only a key press on the main webview window itself, with no app-owned
/// sheet or panel attached, belongs to the page.** A picker, a save panel or
/// an alert is another key window or a sheet on the main one; its chords stay
/// with that dialog, so Cmd+V pastes into it rather than into the remote page.
fn claims(window_is_main: bool, has_sheet: bool, page_keyboard: bool) -> bool {
    page_keyboard && window_is_main && !has_sheet
}

/// The main webview window's AppKit window number, read during setup.
///
/// **Setup runs on the main thread** and Tauri creates the configured windows
/// just before it, so the window and its `NSWindow` are live here.
fn main_window_number(app: &tauri::AppHandle) -> Option<isize> {
    let window = app.get_webview_window("main")?;
    let pointer = window.ns_window().ok()?;
    let _main = MainThreadMarker::new()?;
    // SAFETY: the pointer is the main window's NSWindow, read on the main
    // thread during setup while the window lives.
    let window: &NSWindow = unsafe { &*pointer.cast::<NSWindow>() };
    Some(window.windowNumber())
}

/// Whether AppKit's key window is the main webview window, and whether a sheet
/// is attached to it.
///
/// **No key window is not the main window**: a deactivated app or another
/// application's frontmost window hands the keys to nobody here.
fn key_window_state(main_window: isize) -> (bool, bool) {
    let Some(main_thread) = MainThreadMarker::new() else {
        return (false, false);
    };
    let Some(key) = NSApplication::sharedApplication(main_thread).keyWindow() else {
        return (false, false);
    };
    (key.windowNumber() == main_window, key.attachedSheet().is_some())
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
    let Some(main_window) = main_window_number(app) else {
        record_outcome(InstallOutcome::NoMainWindow);
        tauri_plugin_log::log::warn!(
            "the browser chord monitor was not installed because the main webview window is \
             unknown (event_name client_browser_chord_monitor_no_main_window)"
        );
        return;
    };
    let _ = app.listen_any(KEYBOARD_EVENT, |event| {
        PAGE_KEYBOARD.store(parse_keyboard(event.payload()), Ordering::Relaxed);
    });
    let forward = app.clone();
    let block = block2::RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        let pass = event.as_ptr();
        // SAFETY: AppKit hands the monitor a live event for the duration of
        // the call, and this block returns before that call returns.
        let event_ref = unsafe { event.as_ref() };
        let page_keyboard = PAGE_KEYBOARD.load(Ordering::Relaxed);
        if !page_keyboard || event_ref.r#type() != NSEventType::KeyDown {
            return pass;
        }
        // **The key belongs to the page only on the main webview window**:
        // a picker, save panel or alert is its own window or a sheet on the
        // main one, and the app menu's chords stay with it there.
        let (key_is_main, has_sheet) = key_window_state(main_window);
        let window_is_main = key_is_main && event_ref.windowNumber() == main_window;
        if !claims(window_is_main, has_sheet, page_keyboard) {
            return pass;
        }
        let Some(characters) = event_ref.charactersIgnoringModifiers() else {
            return pass;
        };
        let Some(character) = ns_string_text(&characters).and_then(|text| text.chars().next())
        else {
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
        record_outcome(InstallOutcome::Installed);
    } else {
        record_outcome(InstallOutcome::Refused);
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
    let text = ns_string_text(&text)?;
    if text.is_empty() { None } else { Some(text) }
}

/// An AppKit string's text, decoded without assuming valid UTF-8.
///
/// Returns `None` when AppKit cannot render the string as UTF-8 at all; an
/// invalid byte sequence inside it becomes replacement characters rather than
/// panicking through `NSString`'s `Display`.
fn ns_string_text(string: &objc2_foundation::NSString) -> Option<String> {
    let pointer = string.UTF8String();
    if pointer.is_null() {
        return None;
    }
    // SAFETY: `UTF8String` answers a NUL-terminated C string owned by the
    // string for as long as it lives, and it was checked non-null above.
    let bytes = unsafe { std::ffi::CStr::from_ptr(pointer) }.to_bytes();
    Some(lossy_text(bytes))
}

/// Decode bytes as UTF-8, replacing invalid sequences instead of failing.
fn lossy_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::{
        CHORD_EVENT, Chord, ChordEvent, InstallOutcome, KEYBOARD_EVENT, PAGE_KEYBOARD, claims,
        lossy_text, parse_keyboard, reset_keyboard, route,
    };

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

    /// **Only a key event on the main webview window with no sheet attached
    /// and the page holding the keyboard is claimed.** A file picker, a save
    /// panel or a refusal alert is its own key window or a sheet on the main
    /// one, and keeps its own chords - Cmd+V pastes into that dialog rather
    /// than into the remote page.
    #[test]
    fn a_panel_or_sheet_keeps_its_own_chords() {
        assert!(
            claims(true, false, true),
            "the main window's keys while the page canvas holds the keyboard are the page's"
        );
        assert!(
            !claims(false, false, true),
            "a panel, alert, another window or no key window is not the main webview window"
        );
        assert!(!claims(true, true, true), "a sheet on the main window keeps its own chords");
        assert!(!claims(true, false, false), "the page canvas does not hold the keyboard");
        assert!(!claims(false, true, true), "a sheet on another window is never the page's");
    }

    /// **A destroyed window or an exiting app clears the page flag**: after
    /// the webview is gone no page can report `false`, so a stale `true` would
    /// keep claiming the app's chords with nothing listening.
    #[test]
    fn resetting_the_keyboard_releases_the_monitor() {
        PAGE_KEYBOARD.store(true, Ordering::Relaxed);
        assert!(claims(true, false, PAGE_KEYBOARD.load(Ordering::Relaxed)));
        reset_keyboard();
        assert!(!PAGE_KEYBOARD.load(Ordering::Relaxed), "the reset clears the page keyboard");
        assert!(!claims(true, false, PAGE_KEYBOARD.load(Ordering::Relaxed)));
    }

    /// **The content-process termination hook clears the page keyboard before
    /// it reloads the webview**: the crashed page can no longer release the
    /// monitor, and the reload must start from a released claim.
    #[test]
    fn the_terminate_hook_clears_the_keyboard_before_reloading() {
        let _held = crate::log_capture::capture();
        PAGE_KEYBOARD.store(true, Ordering::Relaxed);
        let mut keyboard_active_at_reload = true;
        crate::on_web_content_process_terminate_with("main", || {
            keyboard_active_at_reload = PAGE_KEYBOARD.load(Ordering::Relaxed);
            Ok(())
        });
        assert!(!keyboard_active_at_reload, "the page keyboard is cleared before the reload runs");
        assert!(!PAGE_KEYBOARD.load(Ordering::Relaxed), "and stays cleared afterwards");
    }

    /// **The installed flag reports the monitor's installation, not an
    /// intention**: only an accepted monitor reads installed, and a setup
    /// with no main window or a refused monitor reports not installed.
    #[test]
    fn the_installed_flag_reports_the_monitors_outcome() {
        assert!(InstallOutcome::Installed.installed(), "an accepted monitor is installed");
        assert!(
            !InstallOutcome::NoMainWindow.installed(),
            "a setup with no main window is not installed"
        );
        assert!(!InstallOutcome::Refused.installed(), "a refused monitor is not installed");
    }

    /// **An invalid UTF-8 string never panics the monitor**: the pasteboard
    /// and a key event carry whatever another app or a buggy input method put
    /// there - unpaired surrogates included - so the bytes are decoded
    /// lossily rather than through `NSString`'s `Display`, which panics in
    /// debug and is undefined behaviour in release on invalid UTF-8.
    #[test]
    fn invalid_utf8_in_a_shell_string_is_replaced_not_panicked() {
        assert_eq!(lossy_text(b"hello"), "hello");
        assert_eq!(lossy_text(&[b'a', 0xff, b'b']), "a\u{fffd}b");
        assert_eq!(
            lossy_text(&[0xed, 0xa0, 0x80]),
            "\u{fffd}\u{fffd}\u{fffd}",
            "the UTF-8 bytes of an unpaired surrogate become replacement characters"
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

    /// The chord entries of `client/src/browser/chords.ts`, parsed from its
    /// source. `None` unless exactly one `CHORDS` declaration is found and
    /// every entry is a one-character string literal.
    fn chords_in(source: &str) -> Option<Vec<char>> {
        const MARKER: &str = "const CHORDS: readonly string[] = [";
        let mut parts = source.split(MARKER);
        parts.next()?;
        let rest = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let (body, _) = rest.split_once("];")?;
        let mut chords = Vec::new();
        for entry in body.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let quoted = entry.strip_prefix('\'')?.strip_suffix('\'')?;
            let mut chars = quoted.chars();
            let chord = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            chords.push(chord);
        }
        Some(chords)
    }

    /// **The page's chord model and the shell's monitor claim the same set**:
    /// a chord added to one side alone would be forwarded into nothing or
    /// claimed while the page is unaware of it.
    #[test]
    fn the_shell_and_the_page_claim_the_same_chords() {
        use std::collections::BTreeSet;

        let source = include_str!("../../src/browser/chords.ts");
        assert_eq!(
            source.matches("const CHORDS: readonly string[] = [").count(),
            1,
            "the denominator: exactly one CHORDS declaration is present to parse",
        );
        let chords = chords_in(source).expect("the CHORDS array parses");
        assert_eq!(chords.len(), 8, "the denominator: all eight entries were parsed");
        let page: BTreeSet<char> = chords.into_iter().collect();
        let shell: BTreeSet<char> = (0..=0x10_FFFF)
            .filter_map(char::from_u32)
            .filter(|&character| route(character, true, false, false, false, true).is_some())
            .map(|character| character.to_ascii_lowercase())
            .collect();
        assert_eq!(
            page, shell,
            "the exact set the page lists and the chars the shell's route claims",
        );
        assert_eq!(
            route('q', true, false, false, false, true),
            None,
            "a character outside the set is not claimed",
        );
    }

    /// **The keyboard payload reads the `active` key and defaults off**: a
    /// garbage frame leaves the monitor claiming nothing, and the page's emit
    /// names the same key the shell parses.
    #[test]
    fn the_keyboard_payload_parses_and_the_page_emits_its_key() {
        assert!(parse_keyboard(r#"{"active":true}"#));
        assert!(!parse_keyboard(r#"{"active":false}"#));
        assert!(!parse_keyboard("not json"), "garbage turns the page keyboard off");
        assert!(!parse_keyboard("{}"), "a payload without the key is off");
        assert!(!parse_keyboard(r#"{"active":"yes"}"#), "a non-boolean is off");

        let page = include_str!("../../src/platform/tauri.ts");
        let emit = page
            .split("emit('client://browser-keyboard'")
            .nth(1)
            .expect("the page emits the keyboard event");
        let payload = emit.split(')').next().unwrap_or_default();
        assert!(
            payload.contains("active"),
            "the page's emit payload names the `active` key the shell parses: {payload}"
        );
    }

    /// **The chord parser cannot silently parse nothing**: a missing,
    /// duplicated or malformed declaration is refused rather than reading as
    /// an empty set.
    #[test]
    fn the_chord_parser_refuses_a_missing_or_ambiguous_declaration() {
        assert_eq!(chords_in("const OTHER = [];"), None, "a missing declaration");
        assert_eq!(
            chords_in(
                "const CHORDS: readonly string[] = ['a'];\n\
                 const CHORDS: readonly string[] = ['b'];"
            ),
            None,
            "two declarations are ambiguous",
        );
        assert_eq!(
            chords_in("const CHORDS: readonly string[] = ['a', 'bc'];"),
            None,
            "a multi-character entry does not parse"
        );
    }
}
