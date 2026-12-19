//! A look-only driver for the built bundle.
//!
//! **The agent that tests this machine has neither Accessibility nor Screen
//! Recording**, so it cannot click this app's window or capture it from
//! outside. Built with the `look-driver` feature and handed a socket path in
//! `FORGE_LOOK_SOCKET`, the app drives itself for a look: its window's full
//! screen state, JavaScript in its own page, the windows it owns (a picker's
//! panel included), and a screenshot of its own window - an app may capture
//! its own windows without Screen Recording. Production bundles never
//! compile this module.

#![allow(
    unsafe_code,
    clippy::ref_as_ptr,
    clippy::ptr_cast_constness,
    clippy::cast_precision_loss,
    reason = "AppKit and CoreGraphics are its window and its pixels, so the pointers and pixel \
              widths are the C API's own"
)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};

use objc2::AnyThread as _;
use serde_json::{Value, json};
use tauri::Manager as _;

/// Run the driver when the feature is built.
///
/// **The socket path is the env's, or the look rig's fixed one.** A bundle
/// launched through LaunchServices (`open`) carries no environment of its
/// own, and that launch is the one that runs in the person's GUI session -
/// where a file panel can actually open. The shipping bundle never builds
/// this feature.
pub fn init(app: &tauri::AppHandle) {
    let path =
        std::env::var("FORGE_LOOK_SOCKET").unwrap_or_else(|_| "/tmp/forge-look.sock".to_owned());
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(why) => {
            tauri_plugin_log::log::warn!("the look driver's socket failed ({path}): {why}");
            return;
        }
    };
    let app = app.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let app = app.clone();
            std::thread::spawn(move || serve(&app, stream));
        }
    });
    tauri_plugin_log::log::info!("the look driver listens on {path}");
}

fn serve(app: &tauri::AppHandle, stream: UnixStream) {
    let Ok(read) = stream.try_clone() else { return };
    let mut write = stream;
    for line in BufReader::new(read).lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else { continue };
        let reply = answer(app, &request);
        if writeln!(write, "{reply}").is_err() {
            break;
        }
        let _ = write.flush();
    }
}

fn answer(app: &tauri::AppHandle, request: &Value) -> Value {
    let Some(window) = app.get_webview_window("main") else {
        return json!({ "error": "the client has no main window" });
    };
    match request["cmd"].as_str().unwrap_or_default() {
        "fullscreen" => {
            let on = request["on"].as_bool().unwrap_or(false);
            match window.set_fullscreen(on) {
                Ok(()) => json!({ "ok": true }),
                Err(why) => json!({ "error": why.to_string() }),
            }
        }
        // **The windowed alternative to full screen**: AppKit's zoom, which
        // is what the green button's option-click and a title-bar
        // double-click do without leaving the desktop.
        "zoom" => {
            let Ok(pointer) = window.ns_window() else {
                return json!({ "error": "the window has no NSWindow" });
            };
            let address = pointer as usize;
            on_main(app, move || {
                let Some(_main) = objc2::MainThreadMarker::new() else {
                    return json!({ "error": "not the main thread" });
                };
                // SAFETY: the pointer is the main window's NSWindow, read on
                // the main thread while the window lives.
                let window = unsafe { &*(address as *const objc2_app_kit::NSWindow) };
                window.zoom(None);
                json!({ "ok": true })
            })
        }
        "size" => {
            let width = request["w"].as_f64().unwrap_or(1440.0);
            let height = request["h"].as_f64().unwrap_or(900.0);
            match window.set_size(tauri::LogicalSize::new(width, height)) {
                Ok(()) => json!({ "ok": true }),
                Err(why) => json!({ "error": why.to_string() }),
            }
        }
        // **The green button's own transition**, not Tauri's: AppKit's
        // `toggleFullScreen:` moves the window to its own Space, which is the
        // path the person takes and the one the bar report is about.
        "native-fullscreen" => {
            let Ok(pointer) = window.ns_window() else {
                return json!({ "error": "the window has no NSWindow" });
            };
            let address = pointer as usize;
            on_main(app, move || {
                let Some(_main) = objc2::MainThreadMarker::new() else {
                    return json!({ "error": "not the main thread" });
                };
                // SAFETY: the pointer is the main window's NSWindow, read on
                // the main thread while the window lives.
                let window = unsafe { &*(address as *const objc2_app_kit::NSWindow) };
                window.toggleFullScreen(None);
                json!({ "ok": true })
            })
        }
        "eval" => {
            let js = request["js"].as_str().unwrap_or_default();
            eval_js(app, js)
        }
        "key" => {
            let address = window.ns_window().ok().map(|pointer| pointer as usize);
            synthesize_key(app, address, request)
        }
        "pick" => {
            let id = request["id"].as_u64().unwrap_or(0);
            let paths: Vec<tauri_plugin_fs::FilePath> = request["paths"]
                .as_array()
                .map(|paths| {
                    paths
                        .iter()
                        .filter_map(Value::as_str)
                        .map(std::path::PathBuf::from)
                        .map(tauri_plugin_fs::FilePath::Path)
                        .collect()
                })
                .unwrap_or_default();
            match crate::native::resolve_picker(app, id, paths) {
                Ok(()) => json!({ "ok": true }),
                Err(why) => json!({ "error": why }),
            }
        }
        "cancel-picker" => on_main(app, || {
            use objc2::rc::Retained;
            use objc2_app_kit::{NSApplication, NSSavePanel};

            let Some(mtm) = objc2::MainThreadMarker::new() else {
                return json!({ "error": "not the main thread" });
            };
            let application = NSApplication::sharedApplication(mtm);
            let mut cancelled = 0;
            for window in &application.windows() {
                let class = window.class().name().to_string_lossy().into_owned();
                if !(class.contains("OpenPanel") || class.contains("SavePanel")) {
                    continue;
                }
                // SAFETY: the window's own class is a panel's, and cancel is
                // its dismiss action.
                unsafe {
                    let panel = &*(Retained::as_ptr(&window).cast::<NSSavePanel>());
                    panel.cancel(None);
                }
                cancelled += 1;
            }
            json!({ "ok": true, "cancelled": cancelled })
        }),
        "windows" => on_main(app, windows),
        "shot" => {
            let path = request["path"].as_str().unwrap_or("/tmp/look.png");
            shot_window(app, path)
        }
        "quit" => {
            app.exit(0);
            json!({ "ok": true })
        }
        other => json!({ "error": format!("no command named {other}") }),
    }
}

/// Run one AppKit read or write on the main thread and carry its answer back.
fn on_main(app: &tauri::AppHandle, work: impl FnOnce() -> Value + Send + 'static) -> Value {
    let (tx, rx) = std::sync::mpsc::channel();
    if app
        .run_on_main_thread(move || {
            let _ = tx.send(work());
        })
        .is_err()
    {
        return json!({ "error": "the main thread would not take the work" });
    }
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| json!({ "error": "the main thread did not answer" }))
}

/// Whether a key request makes a key press or a bare modifier's change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyKind {
    Key,
    Flags,
}

/// One synthesized key event, as the look driver's `key` command names it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct KeyRequest {
    keycode: u16,
    chars: String,
    flags: objc2_app_kit::NSEventModifierFlags,
    down: bool,
    kind: KeyKind,
}

/// The modifier flags a request's `flags` array names.
fn parse_modifiers(value: Option<&Value>) -> Result<objc2_app_kit::NSEventModifierFlags, String> {
    use objc2_app_kit::NSEventModifierFlags as Flags;

    let Some(value) = value else {
        return Ok(Flags::empty());
    };
    if value.is_null() {
        return Ok(Flags::empty());
    }
    let Some(names) = value.as_array() else {
        return Err("flags must be an array of modifier names".to_owned());
    };
    let mut flags = Flags::empty();
    for name in names {
        let Some(name) = name.as_str() else {
            return Err("a modifier flag must be a string".to_owned());
        };
        let flag = match name {
            "cmd" => Flags::Command,
            "shift" => Flags::Shift,
            "alt" => Flags::Option,
            "ctrl" => Flags::Control,
            other => return Err(format!("unknown modifier flag: {other}")),
        };
        flags |= flag;
    }
    Ok(flags)
}

/// Read one `key` command's fields.
///
/// **A `flags` event states its modifier state in `flags`**: `down` selects
/// key-down or key-up for a key event and is not read for a flags change,
/// which passes the request's characters and keycode through.
fn key_request(request: &Value) -> Result<KeyRequest, String> {
    let Some(keycode) = request.get("keycode").and_then(Value::as_u64) else {
        return Err("key needs a numeric keycode".to_owned());
    };
    let Ok(keycode) = u16::try_from(keycode) else {
        return Err(format!("keycode {keycode} is outside the 16-bit key code range"));
    };
    let chars = match request.get("chars") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(chars)) => chars.clone(),
        Some(_) => return Err("chars must be a string".to_owned()),
    };
    let flags = parse_modifiers(request.get("flags"))?;
    let down = match request.get("down") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(down)) => *down,
        Some(_) => return Err("down must be a boolean".to_owned()),
    };
    let kind = match request.get("type") {
        None | Some(Value::Null) => KeyKind::Key,
        Some(Value::String(kind)) if kind == "key" => KeyKind::Key,
        Some(Value::String(kind)) if kind == "flags" => KeyKind::Flags,
        Some(Value::String(other)) => return Err(format!("unknown key type: {other}")),
        Some(_) => return Err("type must be a string".to_owned()),
    };
    Ok(KeyRequest { keycode, chars, flags, down, kind })
}

/// Build one key event and hand it to AppKit's event dispatch.
///
/// **This is the path a physical keypress takes, without Accessibility**: the
/// event carries the main window's number (or the key window's when it has
/// none) and goes through `sendEvent:`, so the menu's key equivalents and the
/// webview's DOM both see it.
fn synthesize_key(app: &tauri::AppHandle, window_address: Option<usize>, request: &Value) -> Value {
    let key = match key_request(request) {
        Ok(key) => key,
        Err(why) => return json!({ "error": why }),
    };
    on_main(app, move || dispatch_key(&key, window_address))
}

fn dispatch_key(key: &KeyRequest, window_address: Option<usize>) -> Value {
    use objc2_app_kit::{NSApplication, NSEvent, NSEventType, NSWindow};
    use objc2_foundation::{NSPoint, NSProcessInfo, NSString};

    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return json!({ "error": "not the main thread" });
    };
    let application = NSApplication::sharedApplication(mtm);
    let window_number = window_address.map_or_else(
        || {
            application
                .keyWindow()
                .or_else(|| application.mainWindow())
                .map_or(0, |window| window.windowNumber())
        },
        |address| {
            // SAFETY: the address is the main window's NSWindow, read on the
            // main thread while the window lives.
            unsafe { (*(address as *const NSWindow)).windowNumber() }
        },
    );
    let kind = match key.kind {
        KeyKind::Flags => NSEventType::FlagsChanged,
        KeyKind::Key if key.down => NSEventType::KeyDown,
        KeyKind::Key => NSEventType::KeyUp,
    };
    let characters = NSString::from_str(&key.chars);
    let timestamp = NSProcessInfo::processInfo().systemUptime();
    let Some(event) =
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            NSPoint::ZERO,
            key.flags,
            timestamp,
            window_number,
            None,
            &characters,
            &characters,
            false,
            key.keycode,
        )
    else {
        return json!({ "error": "the key event could not be built" });
    };
    application.sendEvent(&event);
    json!({ "ok": true })
}

/// Every window this app owns, with the panel a picker raises among them.
fn windows() -> Value {
    use objc2_app_kit::NSApplication;

    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return json!({ "error": "not the main thread" });
    };
    let app = NSApplication::sharedApplication(mtm);
    let mut rows = Vec::new();
    for window in &app.windows() {
        let frame = window.frame();
        rows.push(json!({
            "class": window.class().name().to_string_lossy(),
            "title": window.title().to_string(),
            "visible": window.isVisible(),
            "frame": [frame.origin.x, frame.origin.y, frame.size.width, frame.size.height],
        }));
    }
    json!({ "windows": rows })
}

/// Run one expression in the app's own page and answer what it returned.
///
/// **A page written for the look returns `JSON.stringify(value)`**: the
/// completion carries objects as opaque pointers, so the page does the
/// encoding that crosses back.
fn eval_js(app: &tauri::AppHandle, js: &str) -> Value {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSError, NSString};
    use objc2_web_kit::WKWebView;

    let Some(window) = app.get_webview_window("main") else {
        return json!({ "error": "the client has no main window" });
    };
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    let source = js.to_owned();
    if let Err(why) = window.with_webview(move |platform| {
        // SAFETY: the platform webview is a WKWebView on macOS, and this
        // closure runs on the main thread.
        unsafe {
            let webview = &*(platform.inner().cast::<WKWebView>());
            let done = tx.clone();
            let block = block2::RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
                let answer = if !error.is_null() {
                    json!({ "error": (*error).localizedDescription().to_string() })
                } else if value.is_null() {
                    Value::Null
                } else {
                    js_value(&*value)
                };
                let _ = done.send(answer);
            });
            webview
                .evaluateJavaScript_completionHandler(&NSString::from_str(&source), Some(&block));
        }
    }) {
        return json!({ "error": format!("the webview cannot be reached: {why}") });
    }
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| json!({ "error": "the page did not answer within ten seconds" }))
}

/// One JavaScript result as JSON, narrowed by its Objective-C type.
///
/// **The completion handler hands over an `AnyObject`, never a string.** A
/// number, a boolean and NSNull each arrive as their own class, and casting
/// a number to `NSString` aborted the process in `UTF8String` (SIGABRT,
/// 2026-10-24). A string keeps the old route: JSON text answers as JSON, any
/// other string as itself. A class this does not know is printed by name
/// rather than guessed at.
fn js_value(value: &objc2::runtime::AnyObject) -> Value {
    use objc2_foundation::{NSNumber, NSString};
    use std::ffi::CStr;

    if let Some(text) = value.downcast_ref::<NSString>() {
        let text = text.to_string();
        return serde_json::from_str(&text).unwrap_or(Value::String(text));
    }
    if let Some(number) = value.downcast_ref::<NSNumber>() {
        // SAFETY: `objCType` returns a NUL-terminated type encoding that
        // lives as long as the number.
        let encoded = unsafe { CStr::from_ptr(number.objCType().as_ptr()) };
        // **A boolean is an NSNumber too.** `c` and `B` are a C and a C++
        // bool's encodings; a JS number is `d` or an integer type.
        if matches!(encoded.to_bytes(), b"c" | b"B") {
            return Value::Bool(number.boolValue());
        }
        let number = number.doubleValue();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "an integral double inside the JS safe-integer range"
        )]
        if number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0 {
            return Value::from(number as i64);
        }
        return serde_json::Number::from_f64(number).map_or(Value::Null, Value::Number);
    }
    Value::String(format!("<{}>", value.class().name().to_string_lossy()))
}

/// One screenshot of this app's own window, written as PNG.
///
/// **CoreGraphics will not capture even our own window without Screen
/// Recording** (it answers a black image), so the picture is the app's own:
/// WebKit's snapshot of its page.
fn shot_window(app: &tauri::AppHandle, path: &str) -> Value {
    use objc2_app_kit::NSImage;
    use objc2_foundation::NSError;
    use objc2_web_kit::WKWebView;

    let Some(window) = app.get_webview_window("main") else {
        return json!({ "error": "the client has no main window" });
    };
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    let path = path.to_owned();
    if let Err(why) = window.with_webview(move |platform| {
        // SAFETY: the platform webview is a WKWebView on macOS, and this
        // closure runs on the main thread.
        unsafe {
            let webview = &*(platform.inner().cast::<WKWebView>());
            let done = tx.clone();
            let path = path.clone();
            let block = block2::RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
                let answer = if image.is_null() {
                    let why = if error.is_null() {
                        "WebKit returned no snapshot".to_owned()
                    } else {
                        (*error).localizedDescription().to_string()
                    };
                    json!({ "error": why })
                } else {
                    compose(&*image, &path)
                };
                let _ = done.send(answer);
            });
            webview.takeSnapshotWithConfiguration_completionHandler(None, &block);
        }
    }) {
        return json!({ "error": format!("the webview cannot be reached: {why}") });
    }
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| json!({ "error": "the snapshot did not arrive within ten seconds" }))
}

/// Draw the page's snapshot into a PNG.
fn compose(webview_image: &objc2_app_kit::NSImage, path: &str) -> Value {
    use objc2::rc::Retained;
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
    use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSString};

    let Some(_main) = objc2::MainThreadMarker::new() else {
        return json!({ "error": "not the main thread" });
    };
    let size = webview_image.size();
    // **The snapshot is the page, not the window.** In a titled window the
    // page viewport is shorter than the content view, and drawing the
    // snapshot at the window's size stretched it - which hid a picture that
    // really did cover the bar.
    // SAFETY: the snapshot is live for this call, and the canvas is drawn and
    // encoded on this thread before it is released.
    let Some(snapshot) =
        (unsafe { Retained::retain(webview_image as *const NSImage as *mut NSImage) })
    else {
        return json!({ "error": "the page's snapshot could not be kept" });
    };
    let drawing = block2::RcBlock::new(move |_rect: NSRect| -> objc2::runtime::Bool {
        snapshot.drawInRect(NSRect::new(NSPoint::ZERO, size));
        objc2::runtime::Bool::YES
    });
    let canvas = NSImage::imageWithSize_flipped_drawingHandler(size, false, &drawing);
    let Some(tiff) = canvas.TIFFRepresentation() else {
        return json!({ "error": "the canvas made no image data" });
    };
    let Some(rep) = NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &tiff) else {
        return json!({ "error": "the canvas did not read back as a bitmap" });
    };
    // SAFETY: the rep is a live bitmap and PNG is one of its own types.
    let png = unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    };
    let Some(png) = png else {
        return json!({ "error": "the picture did not encode as PNG" });
    };
    if !png.writeToFile_atomically(&NSString::from_str(path), true) {
        return json!({ "error": format!("the PNG did not write to {path}") });
    }
    json!({ "ok": true, "path": path })
}

#[cfg(test)]
mod tests {
    use super::{KeyKind, KeyRequest, js_value, key_request};
    use objc2::runtime::AnyObject;
    use objc2_app_kit::NSEventModifierFlags;
    use objc2_foundation::{NSNumber, NSString};

    /// **A JS number is a number, not a string.** The completion handler
    /// hands over an `NSNumber`, and formatting one as an `NSString` aborted
    /// the app in `UTF8String` (SIGABRT, 2026-10-24); each type keeps itself.
    #[test]
    fn a_number_bool_and_string_keep_their_types() {
        let number = NSNumber::numberWithDouble(42.0);
        let number: &AnyObject = &number;
        assert_eq!(js_value(number), serde_json::json!(42));
        let boolean = NSNumber::numberWithBool(true);
        let boolean: &AnyObject = &boolean;
        assert_eq!(js_value(boolean), serde_json::json!(true));
        let text = NSString::from_str("hi");
        let text: &AnyObject = &text;
        assert_eq!(js_value(text), serde_json::json!("hi"));
    }

    #[test]
    fn a_key_request_reads_its_fields_and_modifier_flags() {
        let request = serde_json::json!({
            "cmd": "key",
            "keycode": 55,
            "chars": "a",
            "flags": ["cmd", "shift", "alt", "ctrl"],
            "down": false,
        });
        assert_eq!(
            key_request(&request).ok(),
            Some(KeyRequest {
                keycode: 55,
                chars: "a".to_owned(),
                flags: NSEventModifierFlags::Command
                    | NSEventModifierFlags::Shift
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Control,
                down: false,
                kind: KeyKind::Key,
            })
        );
    }

    #[test]
    fn a_key_request_defaults_the_optional_fields_and_refuses_bad_ones() {
        let minimal = key_request(&serde_json::json!({ "keycode": 55 }));
        assert_eq!(
            minimal.map(|key| (key.chars, key.down, key.flags, key.kind)).ok(),
            Some((String::new(), true, NSEventModifierFlags::empty(), KeyKind::Key))
        );
        let flags =
            key_request(&serde_json::json!({ "keycode": 55, "type": "flags", "flags": [] }));
        assert_eq!(flags.map(|key| key.kind).ok(), Some(KeyKind::Flags));
        assert!(key_request(&serde_json::json!({})).is_err(), "a keycode is required");
        assert!(
            key_request(&serde_json::json!({ "keycode": 55, "flags": ["hyper"] })).is_err(),
            "an unknown modifier is refused"
        );
        assert!(
            key_request(&serde_json::json!({ "keycode": 55, "type": "mouse" })).is_err(),
            "an unknown type is refused"
        );
        assert!(key_request(&serde_json::json!({ "keycode": 70000 })).is_err());
    }
}
