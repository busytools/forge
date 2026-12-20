use std::io::Write;
use std::path::PathBuf;
#[cfg(desktop)]
use std::time::Duration;

#[cfg(desktop)]
use tauri_plugin_updater::UpdaterExt;

/// Bound on each update request - the check and the download alike. A stalled
/// connection otherwise holds the header's "updating..." for the session.
#[cfg(desktop)]
const UPDATE_TIMEOUT: Duration = Duration::from_secs(60);

/// The page's wake route: the shell says the screen is back, and the page
/// takes the microphone hold up from its own pick. Kept in step with
/// `MIC_AWAKE` in `client/src/platform/mic-tauri.ts`.
///
/// macOS only, with the screen watcher that raises it: no other platform
/// reads the screen, so no other one has a wake to announce.
#[cfg(target_os = "macos")]
const MIC_AWAKE: &str = "client://mic-awake";

/// The stages that finish an update tap, named by the platform that needs
/// them. The client's line draws its words per stage, so this is a fact
/// rather than copy: the desktop restarts into the swapped bundle, the phone
/// opens the release page whose APK the person installs by hand.
#[cfg(desktop)]
const STAGE_RESTART: &str = "restart";
#[cfg(target_os = "android")]
const STAGE_BROWSER: &str = "browser";

#[cfg(desktop)]
fn updater(app: &tauri::AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    app.updater_builder().timeout(UPDATE_TIMEOUT).build().map_err(|err| err.to_string())
}

// `path` and `state` on the handle are the Manager trait's; one import serves
// every target, the phone included.
use tauri::Manager as _;

pub mod biometric;
#[cfg(target_os = "macos")]
mod chords;
mod launch;
mod log_bridge;
#[cfg(test)]
mod log_capture;
#[cfg(all(target_os = "macos", feature = "look-driver"))]
mod look;
pub mod mic;
#[cfg(target_os = "android")]
pub mod micstate;
mod native;
pub mod notify;
pub mod perf;
mod share;

/// The webview's commands: the OS-native capabilities behind the page's
/// platform seam. Thin by design - each is a door to the machine, and the
/// logic lives in the module it names.
mod commands {
    #![allow(
        clippy::needless_pass_by_value,
        reason = "tauri's IPC macro hands every command argument by value; a reference is not a \
                  CommandArg"
    )]

    use std::sync::Arc;

    use forge_primitives::SessionSlot;
    use serde_json::Value;
    use tauri::Emitter as _;
    use tauri::Manager as _;

    /// Build the microphone and picker state, and start the screen watcher.
    pub fn init(app: &tauri::AppHandle) {
        let waking = app.clone();
        let sink = Arc::new(move |bytes: Vec<u8>| {
            let _ = waking.emit("client://mic", bytes);
        });
        let mic = Arc::new(crate::mic::Mic::new(sink));
        app.manage(Arc::clone(&mic));
        app.manage(Arc::new(crate::native::Picker::new()));
        // **The hold follows the screen**, which only the shell can see: a
        // locked screen delivers no audio, so the capture is let go there and
        // the page takes it up again on this wake.
        #[cfg(target_os = "macos")]
        {
            let awake = app.clone();
            crate::mic::screen::watch(mic, move || {
                let _ = awake.emit(crate::MIC_AWAKE, ());
            });
        }
    }

    /// Keep this machine's microphone open for the picked input, so a press
    /// records from the press rather than opening a device under it.
    ///
    /// The page names the input to hold - at client start, and again when
    /// the pick changes - and the device stays open, and its indicator lit,
    /// while the client is on screen and unlocked. It is let go when the
    /// screen locks or the page hides, and this command answers `null` there
    /// rather than opening a device a take could never be fed from. A take
    /// consumes the held stream without closing it, so the hold outlives
    /// every take.
    ///
    /// A hold that will not open is answered rather than drawn: the caller
    /// carries on, and a press then opens the device itself exactly as it
    /// did before there was a hold. The open blocks on hardware, so it runs
    /// off the main thread like the take's.
    ///
    /// The hold also says which page load it comes from, which is how a
    /// reload mid-take is caught: a take left recording by a page that is
    /// gone can be ended by nothing else, so a hold from another page ends it
    /// rather than being answered by it. And it states whether the page is on
    /// screen, which the shell applies before it reads the hold - one call is
    /// one reading of both.
    #[tauri::command]
    pub async fn client_mic_hold(
        mic: tauri::State<'_, Arc<crate::mic::Mic>>,
        device: Option<String>,
        page: String,
        hidden: bool,
    ) -> Result<Value, String> {
        let mic = Arc::clone(mic.inner());
        let logged = device.clone();
        let answered = crate::mic::guarded("the hold", logged, move || {
            // **The page's visibility rides the hold**, so the flag and the
            // hold are one reading: a hold can never land between the page
            // hiding and the shell learning it.
            mic.set_hidden(hidden);
            mic.hold(device, &page)
                .map(|held| held.map_or(Value::Null, |held| crate::mic::device_json(&held)))
        })
        .await?;
        if let Err(why) = &answered {
            // A hold that will not open is not the reader's to act on at the
            // moment it happens - the press still opens the device itself -
            // but the log says why the warming is off.
            tauri_plugin_log::log::warn!("the microphone hold did not open: {why}");
        }
        answered
    }

    /// Tell the shell whether the page is on screen.
    ///
    /// **The hold does not exist behind a hidden page**: a minimized or
    /// occluded window feeds no take, and a capture kept for it is one the
    /// next staleness check reopens. The page reports a hide here, and a hold
    /// taken while visible states its own reading, so a page that loaded
    /// hidden does not hold either.
    #[tauri::command(async)]
    pub fn client_mic_hidden(mic: tauri::State<'_, Arc<crate::mic::Mic>>, hidden: bool) {
        let mic = Arc::clone(mic.inner());
        mic.set_hidden(hidden);
    }

    /// Open this machine's microphone for a take, and answer with the input
    /// it opened.
    ///
    /// The held capture serves the take when it is the one asked for, so
    /// this usually answers without touching the device at all; a device
    /// that is not held is opened here, which blocks on hardware and so runs
    /// off the main thread. The input comes back in the panel's own
    /// `{ id, label }` shape, which is what it names the system default by -
    /// asking for no device resolves to that default here, and nothing the
    /// page holds knows which one it was.
    ///
    /// The frames arrive as `client://mic` events while the take runs, and
    /// only then: a held stream's audio belongs to no take and is dropped.
    ///
    /// A press says which page load it comes from the way a hold does, so the
    /// first press after a reload ends the take the discarded page left
    /// rather than being refused by it, and it carries the take's own token,
    /// which the page minted as it opened the mic and is what the take's
    /// drain and stop name. It also carries the seat the take serves, so the
    /// press's log line names the session whose work it is.
    ///
    /// **The open is bounded** (`crate::mic::OPEN_LIMIT`): a device layer that
    /// answers neither way is reported on the take's line rather than leaving
    /// the page waiting with nothing drawn.
    #[tauri::command]
    pub async fn client_mic_start(
        mic: tauri::State<'_, Arc<crate::mic::Mic>>,
        device: Option<String>,
        page: String,
        take: String,
        session: Option<SessionSlot>,
    ) -> Result<Value, String> {
        start_mic_take(Arc::clone(mic.inner()), device, page, take, session).await
    }

    /// The start command's body, outside the IPC macro so a test can drive
    /// its forwarding without Tauri's command state.
    pub(crate) async fn start_mic_take(
        mic: Arc<crate::mic::Mic>,
        device: Option<String>,
        page: String,
        take: String,
        session: Option<SessionSlot>,
    ) -> Result<Value, String> {
        mic.start_within(device, &page, &take, session, crate::mic::OPEN_LIMIT)
            .await
            .map(|held| crate::mic::device_json(&held))
    }

    /// End the take: the audio still in flight lands, the last partial frame
    /// goes to the page, and the device stays open and warm for the next
    /// press.
    ///
    /// The caller sends its stop after this answers - the server finalises
    /// the take on that stop, so a frame that follows it would have no take
    /// to land in. It names the take's own token, so a drain still in flight
    /// from a take that has ended - a discarded page's, or the page's own
    /// last take - ends nothing.
    #[tauri::command]
    pub async fn client_mic_drain(
        mic: tauri::State<'_, Arc<crate::mic::Mic>>,
        take: String,
    ) -> Result<(), String> {
        let mic = Arc::clone(mic.inner());
        mic.drain(&take).await;
        Ok(())
    }

    /// End the take at once: an abandoned take throws its audio away, so
    /// nothing waits for the pipeline to land. The device stays open and
    /// warm for the next press, and the take is named for the same reason
    /// the drain names it: one in flight from a take that has ended ends
    /// nothing.
    #[tauri::command]
    pub fn client_mic_stop(mic: tauri::State<'_, Arc<crate::mic::Mic>>, take: String) {
        mic.stop(&take);
    }

    /// The inputs this machine can record from, for the panel's pick: the
    /// ids are the ones the capture resolves, which the browser's own
    /// device list does not know.
    #[tauri::command]
    pub async fn client_mic_devices() -> Result<Vec<Value>, String> {
        crate::mic::guarded("the device listing", None, || {
            forge_capture::devices()
                .map(|all| all.iter().map(crate::mic::device_json).collect::<Vec<Value>>())
                .map_err(|error| error.to_string())
        })
        .await?
    }

    /// Restart into the installed update.
    #[tauri::command]
    pub fn restart_app(app: tauri::AppHandle) {
        app.restart()
    }
}

/// The client logger's default directives, as data: `Info` for the crate, and
/// `debug` for the targets whose demoted lines must stay readable (rule 20) -
/// the client's half of the server's own directive table.
const LOG_BASELINE: tauri_plugin_log::log::LevelFilter = tauri_plugin_log::log::LevelFilter::Info;
const DEBUG_LEVEL: tauri_plugin_log::log::LevelFilter = tauri_plugin_log::log::LevelFilter::Debug;

/// The targets kept at [`DEBUG_LEVEL`]: the mic's press line and the
/// biometric gate's answers are a session's own work rather than forge's, and
/// they are what a slow open and a gesture that could not land are answered
/// from. On macOS a refusal the person can act on is raised to `Info` at the
/// keychain's own status line, so the demotion here never hides one; the
/// phone's gate logs no status line, so there it stays `debug`, which this
/// target keeps readable.
pub(crate) const DEBUG_TARGETS: &[&str] = &[mic::LOG_TARGET, biometric::LOG_TARGET];

/// The highest level any target is kept at. The logger's own facade filter
/// must allow at least this much, or it drops a record [`keeps`] would keep -
/// which with a `debug` target means every `debug!` body in the client now
/// evaluates, a formatting call apiece for the ones the filter then drops.
pub(crate) const LOG_MAX: tauri_plugin_log::log::LevelFilter = max_level(LOG_BASELINE, DEBUG_LEVEL);

const fn max_level(
    a: tauri_plugin_log::log::LevelFilter,
    b: tauri_plugin_log::log::LevelFilter,
) -> tauri_plugin_log::log::LevelFilter {
    if a as u8 >= b as u8 { a } else { b }
}

/// Whether the client's logger keeps a record: [`LOG_BASELINE`] for the crate,
/// [`DEBUG_LEVEL`] for a target [`DEBUG_TARGETS`] names or a module under one.
///
/// **The one policy both loggers read**: the shipped logger filters on it, and
/// the tests' capture keeps by it, so a test cannot model a filter the app
/// does not ship.
pub(crate) fn keeps(level: tauri_plugin_log::log::Level, target: &str) -> bool {
    level <= limit_for(target)
}

/// The level `target` is kept at: the most specific [`DEBUG_TARGETS`] entry
/// naming it or a parent module of it, the baseline otherwise.
fn limit_for(target: &str) -> tauri_plugin_log::log::LevelFilter {
    let mut named = target;
    loop {
        if DEBUG_TARGETS.contains(&named) {
            return DEBUG_LEVEL;
        }
        match named.rfind("::") {
            Some(at) => named = &named[..at],
            None => return LOG_BASELINE,
        }
    }
}

/// The client's logger under those directives.
fn client_logger() -> tauri_plugin_log::Builder {
    tauri_plugin_log::Builder::new()
        .level(LOG_MAX)
        .filter(|record| keeps(record.level(), record.target()))
}

/// The mobile entry point discards `run`'s status, so a failed start ends the
/// process directly: the desktop's exit code becomes an explicit exit here,
/// which is what this half always did.
#[cfg(mobile)]
mod mobile_failure {
    #![allow(
        clippy::exit,
        reason = "the mobile entry point has no caller to hand a status to; a failed start must \
                  not leave a windowless process running"
    )]

    /// End the process the way the desktop's exit code does.
    pub fn exit() -> ! {
        std::process::exit(1)
    }
}

/// Handle a WKWebView content-process termination: clear the page's keyboard
/// claim, then reload the webview.
///
/// **Supplying the builder's termination hook replaces Tauri's default
/// handler**, which reloads the webview after a content-process crash. The
/// reload is put back here so a crashed page recovers instead of leaving a
/// blank window, and both endings leave a line with an `event_name`: a
/// reloaded webview is `info`, a failed reload is `warn` with the error.
#[cfg(target_os = "macos")]
fn on_web_content_process_terminate_with(label: &str, reload: impl FnOnce() -> Result<(), String>) {
    crate::chords::reset_keyboard();
    crate::notify::listener_gone();
    match reload() {
        Ok(()) => tauri_plugin_log::log::info!(
            "the webview content process terminated and the webview was reloaded (event_name \
             client_webview_terminated_reloaded, webview {label})"
        ),
        Err(why) => tauri_plugin_log::log::warn!(
            "the webview content process terminated and the webview could not be reloaded \
             (event_name client_webview_reload_failed, webview {label}): {why}"
        ),
    }
}

/// The app, as a library: the Android target links it as a native library, and
/// the desktop binary in `main.rs` runs the same builder.
///
/// The return is the process status a start failure carries, which `main.rs`
/// turns into its [`std::process::ExitCode`]. It is a `u8` rather than the
/// `ExitCode` itself because the mobile entry point discards the value, and an
/// `ExitCode` there would be an unused `#[must_use]`; a failed start on mobile
/// exits through [`mobile_failure::exit`] instead.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() -> u8 {
    // **The macOS notification delegate and the finish-launching observer are
    // installed before the app runs**: the delegate receives clicks while
    // forge runs, and the observer reads the notification that launched a
    // cold one.
    #[cfg(target_os = "macos")]
    notify::install_delegate();
    let context = tauri::generate_context!();
    let log_file = log_file(&context.config().identifier);

    let builder = tauri::Builder::default().plugin(client_logger().build());

    // **A WKWebView content-process crash does not destroy the window or exit
    // the app**, so neither run-event reset fires: the page that reported the
    // keyboard is gone, and a stale claim would keep the monitor claiming the
    // app's chords with nothing listening. Supplying this hook replaces
    // Tauri's default reload, so the hook reloads the webview itself.
    #[cfg(target_os = "macos")]
    let builder = builder.on_web_content_process_terminate(|webview| {
        on_web_content_process_terminate_with(webview.label(), || {
            webview.reload().map_err(|err| err.to_string())
        });
    });

    // The updater plugin stops at the desktop; the phone's fetch, download,
    // signer check and installer handoff live in its own Kotlin plugin. Both
    // platforms answer the same commands, so the client's update line is one
    // surface either way.
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            check_update,
            install_update,
            commands::restart_app,
            commands::client_mic_hold,
            commands::client_mic_start,
            commands::client_mic_drain,
            commands::client_mic_stop,
            commands::client_mic_hidden,
            commands::client_mic_devices,
            client_mic_state,
            client_tap_seat,
            client_browser_chords,
            biometric::biometric_availability,
            biometric::biometric_release,
            biometric::biometric_remove,
            share::client_share_take,
            share::client_share_ready,
            share::client_share_ack,
            notify::client_notify,
            notify::client_notifications_epoch,
            notify::client_notifications_ready,
            notify::client_notification_received,
            native::client_pick_files,
            native::client_save_download,
            native::client_share_read,
            perf::client_perf
        ]);
    // iOS lands here too, and it registers nothing: the update commands are
    // the Kotlin plugin's, which is Android's own. Android passes through
    // this arm and then REPLACES the handler below.
    #[cfg(not(desktop))]
    let builder = builder;

    // **`invoke_handler` REPLACES the handler, it does not add to it** - so
    // the Android arm carries every command the desktop arm does.
    #[cfg(target_os = "android")]
    let builder = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(android::init())
        .plugin(android::init_file_names())
        .plugin(share::init())
        .plugin(micstate::init())
        .plugin(biometric::android::init())
        .plugin(launch::init())
        .invoke_handler(tauri::generate_handler![
            check_update,
            install_update,
            commands::restart_app,
            commands::client_mic_hold,
            commands::client_mic_start,
            commands::client_mic_drain,
            commands::client_mic_stop,
            commands::client_mic_hidden,
            commands::client_mic_devices,
            client_mic_state,
            client_tap_seat,
            client_browser_chords,
            biometric::biometric_availability,
            biometric::biometric_release,
            biometric::biometric_remove,
            share::client_share_take,
            share::client_share_ready,
            share::client_share_ack,
            notify::client_notify,
            notify::client_notifications_epoch,
            notify::client_notifications_ready,
            notify::client_notification_received,
            native::client_pick_files,
            native::client_save_download,
            native::client_share_read,
            perf::client_perf
        ]);

    let run = builder
        .setup(|app| {
            // The facade is up by now, so the capture crate's tracing events
            // have somewhere to land from the first command onward.
            log_bridge::install();
            tauri_plugin_log::log::info!("forge client started");
            #[cfg(not(desktop))]
            let _ = &app;
            // The microphone, the picker and the screen watcher.
            commands::init(app.handle());
            // The asks a person cannot see: the channel and the click that
            // opens the seat a notification was posted for. **The plugin's
            // calls run on their own thread** - a mobile one blocks until
            // the main thread pumps, and this closure is that thread.
            #[cfg(any(desktop, target_os = "android"))]
            notify::init(app.handle());
            // **A built bundle can be driven for a look from this machine's
            // agent**, which has neither Accessibility nor Screen Recording:
            // the driver is the app's own door to those (feature-gated; the
            // shipping bundle never compiles it).
            #[cfg(all(target_os = "macos", feature = "look-driver"))]
            look::init(app.handle());
            // **The page canvas's command chords replace the app menu's
            // key equivalents only while it holds the keyboard**: the
            // monitor watches the page's focus and forwards only its eight
            // chords, leaving every other menu shortcut alone.
            #[cfg(target_os = "macos")]
            chords::install(app.handle());
            Ok(())
        })
        .build(context);

    let app = match run {
        Ok(app) => app,
        Err(err) => {
            let line = format!("forge client failed to start: {err}");
            record(log_file.as_deref(), &line);
            eprintln!("{line}");
            #[cfg(mobile)]
            mobile_failure::exit();
            #[cfg(desktop)]
            return 1;
        }
    };

    app.run(|handle, event| {
        // **A destroyed window or an exiting app takes the page keyboard with
        // it**: no page is left to report that it released the chords, and a
        // stale flag would keep the monitor claiming them with nothing
        // listening. A dead web content process is the same loss while the
        // window and the app stay alive, and arrives through the builder's
        // termination hook instead.
        #[cfg(target_os = "macos")]
        if releases_page_keyboard(&event) {
            crate::chords::reset_keyboard();
        }
        // The held microphone goes with the client too, so the indicator is
        // out the moment the window is; a crash and a SIGKILL release it the
        // way the OS releases any process's device.
        if matches!(&event, tauri::RunEvent::Exit) {
            if let Some(mic) = handle.try_state::<std::sync::Arc<crate::mic::Mic>>() {
                mic.release();
            }
            return;
        }
        // **The window-event seam for attention.** A focus or life-cycle
        // change is the moment a held notification may be shown, and a
        // mobile resume is the person coming back, which `attention` reads
        // the same way - the page's return probe needs to hear it too.
        if let tauri::RunEvent::WindowEvent { event, .. } = &event {
            if let Some(foreground) = attention(event) {
                #[cfg(mobile)]
                crate::notify::set_foreground(foreground);
                #[cfg(not(mobile))]
                let _ = foreground;
                crate::notify::review(handle);
            }
            // **A mobile resume is the person coming back**, and the page
            // hears it here: tao's Android window never reports focus, so a
            // page left to a focus event would never probe after a lock.
            #[cfg(mobile)]
            if returned(event) {
                use tauri::Emitter as _;
                let _ = handle.emit("client://foreground", ());
            }
        }
    });
    0
}

/// Whether this event is a mobile resume: the person coming back, which the
/// page hears as `client://foreground`.
///
/// **`attention` maps it too** - a resume is looking again - but the
/// notification review and the page's return probe are different readers of
/// the same event.
#[cfg(mobile)]
fn returned(event: &tauri::WindowEvent) -> bool {
    matches!(event, tauri::WindowEvent::Resumed)
}

/// The foreground state a window event states, or `None` when it says
/// nothing about the person's attention.
///
/// **A suspended mobile window stands in for a lost focus** (tao's Android
/// window never reports one), and a resume is the person coming back.
fn attention(event: &tauri::WindowEvent) -> Option<bool> {
    match event {
        tauri::WindowEvent::Focused(focused) => Some(*focused),
        #[cfg(mobile)]
        tauri::WindowEvent::Suspended => Some(false),
        #[cfg(mobile)]
        tauri::WindowEvent::Resumed => Some(true),
        _ => None,
    }
}

/// Whether a run event says the page that reported the keyboard is gone: the
/// app is exiting or its window was destroyed. A WKWebView content-process
/// crash is neither - the window and the app survive it - so the builder's
/// `on_web_content_process_terminate` hook clears the flag on its own.
#[cfg(target_os = "macos")]
fn releases_page_keyboard(event: &tauri::RunEvent) -> bool {
    match event {
        tauri::RunEvent::Exit => true,
        tauri::RunEvent::WindowEvent { event, .. } => destroyed_window(event),
        _ => false,
    }
}

/// Whether a window event says its window was destroyed.
#[cfg(target_os = "macos")]
fn destroyed_window(event: &tauri::WindowEvent) -> bool {
    matches!(event, tauri::WindowEvent::Destroyed)
}

/// What this platform is doing to the microphone right now, or `None` where
/// it reports nothing of the kind - the desktop and the browser both draw the
/// row's line without a cause.
#[cfg(desktop)]
#[tauri::command]
async fn client_mic_state() -> Result<Option<crate::mic::MicState>, String> {
    Ok(None)
}

/// [`client_mic_state`], answered by the phone's own readers.
#[cfg(target_os = "android")]
#[tauri::command]
async fn client_mic_state(app: tauri::AppHandle) -> Result<Option<crate::mic::MicState>, String> {
    let Some(reader) = app.try_state::<std::sync::Arc<crate::micstate::Reader>>() else {
        // The row's line still draws without a cause, so this is the log's
        // business rather than the page's.
        tauri_plugin_log::log::warn!("the microphone's state readers are not up");
        return Ok(None);
    };
    match reader.state().await {
        Ok(state) => Ok(Some(state)),
        Err(why) => {
            tauri_plugin_log::log::warn!("the microphone's state could not be read: {why}");
            Ok(None)
        }
    }
}

/// The seat a notification tap launched the client on, asked once by the page
/// that comes up. Every other launch, on every platform, answers `None`.
#[tauri::command]
async fn client_tap_seat(app: tauri::AppHandle) -> Option<crate::launch::TapTarget> {
    crate::launch::take(&app).await
}

/// Whether the shell's key monitor is installed and claims the three host
/// chords before the page's DOM sees them. Only the macOS shell carries a
/// monitor; every other build answers `false`.
#[tauri::command]
fn client_browser_chords() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::chords::installed()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// The version an update check found, or `None` when this build is current.
#[cfg(desktop)]
#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<Option<String>, String> {
    match updater(&app)?.check().await {
        Ok(found) => Ok(found.map(|update| update.version)),
        Err(err) => Err(err.to_string()),
    }
}

/// Download and install the found update, answering with the stage that
/// finishes it: the desktop swaps the bundle under a running app, so the
/// restart is the reader's next step and an install never takes the window
/// out from under them.
#[cfg(desktop)]
#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<String, String> {
    let mut update = updater(&app)?
        .check()
        .await
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "no update is available".to_string())?;
    // A found update carries no timeout of its own - `check` builds it with
    // `timeout: None` and the download only bounds itself when this is set -
    // so the bound is put back on before the download runs.
    update.timeout = Some(UPDATE_TIMEOUT);
    update.download_and_install(|_, _| {}, || {}).await.map_err(|err| {
        tauri_plugin_log::log::warn!("the client update failed to install: {err}");
        err.to_string()
    })?;
    Ok(STAGE_RESTART.to_string())
}

/// The plugin name each Android class is registered under - one name per class,
/// because tauri keys the Android plugin map by the builder's name and two
/// classes under one name would replace each other's commands.
#[cfg(any(test, target_os = "android"))]
const ANDROID_UPDATE_PLUGIN: &str = "androidupdate";
#[cfg(any(test, target_os = "android"))]
const ANDROID_FILE_NAME_PLUGIN: &str = "androidfilenames";
#[cfg(any(test, target_os = "android"))]
const ANDROID_SHARE_PLUGIN: &str = "androidshare";

/// The names the app manifest strips from the notification plugin's own
/// manifest. A `tools:node="remove"` naming a component the plugin no longer
/// declares is a silent no-op, and the boot and wake-lock machinery this cut
/// clears would come back with it, so both sides are checked against the
/// locked crate.
#[cfg(test)]
mod plugin_manifest_removals {
    use std::fs;
    use std::path::{Path, PathBuf};

    const STRIPPED: [&str; 5] = [
        "app.tauri.notification.TimedNotificationPublisher",
        "app.tauri.notification.NotificationDismissReceiver",
        "app.tauri.notification.LocalNotificationRestoreReceiver",
        "android.permission.RECEIVE_BOOT_COMPLETED",
        "android.permission.WAKE_LOCK",
    ];

    #[test]
    fn every_stripped_name_is_declared_by_the_locked_plugin_and_removed_here() {
        let plugin = plugin_manifest();
        let app = read("gen/android/app/src/main/AndroidManifest.xml");
        for name in STRIPPED {
            // The element the name rides, not a window around the text: the
            // removal attribute has to sit in this element and no other.
            let element = app
                .split('<')
                .find(|chunk| chunk.contains(name))
                .unwrap_or_else(|| panic!("the app manifest no longer names {name}"));
            assert!(
                element.contains("tools:node=\"remove\""),
                "the app manifest names {name} without tools:node=\"remove\", so nothing is \
                 stripped",
            );
            assert!(
                plugin.contains(name),
                "the notification plugin no longer declares {name}, so its removal is a \
                 silent no-op",
            );
        }
    }

    fn read(relative: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
        fs::read_to_string(&path)
            .unwrap_or_else(|why| panic!("{} could not be read: {why}", path.display()))
    }

    /// The locked plugin's Android manifest, from the registry copy this
    /// crate's own build already unpacked.
    fn plugin_manifest() -> String {
        let version = locked_version();
        let home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))
            .expect("a cargo home to find the unpacked plugin in");
        let sources = home.join("registry").join("src");
        let entries = fs::read_dir(&sources)
            .unwrap_or_else(|why| panic!("{} could not be read: {why}", sources.display()));
        for entry in entries {
            let entry = entry.expect("a registry entry");
            let manifest = entry
                .path()
                .join(format!("tauri-plugin-notification-{version}"))
                .join("android/src/main/AndroidManifest.xml");
            if manifest.is_file() {
                return fs::read_to_string(&manifest).unwrap_or_else(|why| {
                    panic!("{} could not be read: {why}", manifest.display())
                });
            }
        }
        panic!(
            "tauri-plugin-notification-{version} is not unpacked under {}, so the stripped \
             names cannot be checked against it",
            sources.display(),
        );
    }

    /// The version `Cargo.lock` pins, so a plugin bump moves the path with it.
    fn locked_version() -> String {
        let text = read("Cargo.lock");
        let mut named = false;
        for line in text.lines().map(str::trim) {
            if line == "[[package]]" {
                named = false;
            } else if line == "name = \"tauri-plugin-notification\"" {
                named = true;
            } else if named && line.starts_with("version = ") {
                return line.trim_start_matches("version = ").trim_matches('"').to_owned();
            }
        }
        panic!("tauri-plugin-notification is not pinned in the shell's Cargo.lock")
    }
}

/// The phone's half of the updater, as a Kotlin plugin the commands below
/// bridge to. Everything the update does on Android is Android's own: the
/// manifest fetch and the browser intent the offer opens.
#[cfg(target_os = "android")]
mod android {
    use std::sync::Mutex;

    use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
    use tauri::{Manager, Runtime};

    /// The Kotlin handle, and the release the last check offered. The hand-off
    /// works from the remembered one rather than asking again: the line the
    /// reader tapped names that version, and a check between the two would
    /// open a release the line never named.
    pub struct Updater<R: Runtime>(pub PluginHandle<R>, pub Mutex<Option<Found>>);

    /// The Kotlin handle for a picked content URI's document name.
    pub struct FileName<R: Runtime>(pub PluginHandle<R>);

    #[derive(serde::Serialize)]
    pub struct UriArgs {
        pub uri: String,
    }

    #[derive(serde::Serialize)]
    pub struct CheckArgs {
        pub version: String,
        pub endpoint: String,
    }

    /// The offered release: its version, and the page that offers it.
    #[derive(Clone, serde::Deserialize)]
    pub struct Found {
        pub version: String,
        pub url: String,
    }

    #[derive(serde::Serialize)]
    pub struct OpenArgs {
        pub url: String,
    }

    pub fn init<R: Runtime>() -> TauriPlugin<R> {
        Builder::new(super::ANDROID_UPDATE_PLUGIN)
            .setup(|app, api| {
                let handle = api.register_android_plugin("dev.vedhavyas.forge", "UpdatePlugin")?;
                app.manage(Updater(handle, Mutex::new(None)));
                Ok(())
            })
            .build()
    }

    /// The name lookup's plugin, under its own name for the reason
    /// [`super::ANDROID_FILE_NAME_PLUGIN`] carries.
    pub fn init_file_names<R: Runtime>() -> TauriPlugin<R> {
        Builder::new(super::ANDROID_FILE_NAME_PLUGIN)
            .setup(|app, api| {
                let names = api.register_android_plugin("dev.vedhavyas.forge", "FileNamePlugin")?;
                app.manage(FileName(names));
                Ok(())
            })
            .build()
    }
}

/// The endpoint both platforms read, from the one place it is written.
#[cfg(target_os = "android")]
fn update_endpoint(app: &tauri::AppHandle) -> Result<String, String> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|updater| updater.get("endpoints"))
        .and_then(|endpoints| endpoints.as_array())
        .and_then(|endpoints| endpoints.first())
        .and_then(|endpoint| endpoint.as_str())
        .map(str::to_owned)
        .ok_or_else(|| "no updater endpoint is configured".to_string())
}

#[cfg(target_os = "android")]
async fn android_check(app: &tauri::AppHandle) -> Result<Option<android::Found>, String> {
    let handle = app.state::<android::Updater<tauri::Wry>>();
    let args = android::CheckArgs {
        version: app.package_info().version.to_string(),
        endpoint: update_endpoint(app)?,
    };
    handle.0.run_mobile_plugin_async("check", args).await.map_err(|err| err.to_string())
}

/// The version an update check found, or `None` when this build is current.
/// What it found is remembered for the hand-off that tapping the line makes.
#[cfg(target_os = "android")]
#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let found = android_check(&app).await?;
    if let Ok(mut remembered) = app.state::<android::Updater<tauri::Wry>>().1.lock() {
        *remembered = found.clone();
    }
    Ok(found.map(|found| found.version))
}

/// Open the remembered release's page in the phone's browser, answering with
/// the stage that finishes the tap. The app installs nothing itself: a
/// sideloaded APK is the person's own to install from that page.
#[cfg(target_os = "android")]
#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<String, String> {
    let handle = app.state::<android::Updater<tauri::Wry>>();
    let found = handle
        .1
        .lock()
        .ok()
        .and_then(|remembered| remembered.clone())
        .ok_or_else(|| "no update is available".to_string())?;
    handle
        .0
        .run_mobile_plugin_async::<()>("open", android::OpenArgs { url: found.url })
        .await
        .map_err(|err| err.to_string())?;
    Ok(STAGE_BROWSER.to_string())
}

/// Where the log plugin's file target lands, named from the product rather than
/// the crate. Recomputes `tauri::path::PathResolver::app_log_dir` for macOS,
/// because the failure path below has no handle to ask.
fn log_file(identifier: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Logs").join(identifier).join("forge.log"))
}

/// The line a failed start leaves.
///
/// This arm is reachable only from a build failure, which happens at or before
/// the log plugin's own setup - so the logger is not up, and a bundle launched
/// from Finder hands stderr to nobody. It is the one place a line has to be
/// written by hand.
fn record(log_file: Option<&std::path::Path>, line: &str) {
    if let Some(path) = log_file {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use super::MIC_AWAKE;
    use super::{ANDROID_FILE_NAME_PLUGIN, ANDROID_SHARE_PLUGIN, ANDROID_UPDATE_PLUGIN, attention};

    /// **The wake route is one string on two sides**, and only the page test
    /// can see the other one: this pins the shell's own value, and
    /// `mic-shell.test.ts` pins the page listening on the same literal.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_wake_route_is_the_pages_own_literal() {
        assert_eq!(MIC_AWAKE, "client://mic-awake");
    }

    /// The command names a page's `invoke('...')` calls name, read straight
    /// from the TypeScript source: the quoted first argument, behind any
    /// generic argument list.
    fn invoked_names(source: &str) -> std::collections::BTreeSet<&str> {
        let mut names = std::collections::BTreeSet::new();
        let mut cursor = 0;
        while let Some(offset) = source[cursor..].find("invoke") {
            let start = cursor + offset;
            cursor = start + "invoke".len();
            if source[..start]
                .chars()
                .next_back()
                .is_some_and(|before| before.is_alphanumeric() || before == '_' || before == '.')
            {
                continue;
            }
            let rest = source[cursor..].trim_start();
            let rest = match rest.strip_prefix('<') {
                Some(generic) => {
                    let mut depth = 1_usize;
                    let mut end = None;
                    for (index, ch) in generic.char_indices() {
                        match ch {
                            '<' => depth += 1,
                            '>' => {
                                depth -= 1;
                                if depth == 0 {
                                    end = Some(index + ch.len_utf8());
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    let Some(end) = end else { continue };
                    &generic[end..]
                }
                None => rest,
            };
            let Some(call) = rest.trim_start().strip_prefix('(') else { continue };
            let call = call.trim_start();
            let quote = match call.as_bytes().first() {
                Some(b'\'') => '\'',
                Some(b'"') => '"',
                _ => continue,
            };
            let body = &call[1..];
            let Some(end) = body.find(quote) else { continue };
            names.insert(&body[..end]);
        }
        names
    }

    /// **Every shipped handler list registers exactly the commands the page
    /// invokes.** The two handler lists are read back from this source and
    /// the page's `invoke('...')` names are parsed out of the two platform
    /// files: a command renamed on one side alone, a deleted command
    /// dropped from one list, or a transport command that never returned
    /// fails here rather than at runtime.
    #[test]
    fn the_shipped_handler_lists_register_the_thin_command_set() {
        use std::collections::BTreeSet;

        let source = include_str!("lib.rs");
        let invoked: BTreeSet<&str> = invoked_names(include_str!("../../src/platform/tauri.ts"))
            .union(&invoked_names(include_str!("../../src/platform/mic-tauri.ts")))
            .copied()
            .collect();
        // Composed so this test's own source is not one of the matches.
        let needle = concat!(".invoke_handler(", "tauri::generate_handler![");
        let gone = [
            "client_connect",
            "client_state",
            "client_subscribe",
            "client_unsubscribe",
            "client_refresh",
            "client_probe",
            "client_showing",
            "client_vault_enrolment_claim",
            "client_relist",
            "client_declare",
            "client_release",
            "client_more",
            "client_seat_range",
            "client_dispatch",
            "client_frame",
            "client_read_document",
            "client_file_content",
            "client_commit_diff",
            "client_heartbeat",
            "client_close",
            "client_browser_view",
            "client_browser_view_page",
            "client_browser_tabs",
            "client_browser_control",
            "client_browser_nav",
            "client_browser_resize",
            "client_browser_input",
            "client_terminal_view",
            "client_terminal_detach",
            "client_terminal_resize",
            "client_terminal_pause",
            "client_terminal_control",
            "client_terminal_input",
            "browser_surface_rect",
            "browser_surface_focus",
            "browser_takeover",
            "browser_kept_frame",
            "client_share_upload",
        ];
        let mut lists = 0;
        for rest in source.split(needle).skip(1) {
            let body = rest.split(']').next().unwrap_or_default();
            let mut registered = BTreeSet::new();
            for entry in body.split(',') {
                let entry = entry.trim();
                if entry.is_empty() {
                    continue;
                }
                let name = entry.rsplit("::").next().unwrap_or(entry);
                registered.insert(name);
            }
            assert_eq!(
                registered, invoked,
                "a shipped handler list does not register exactly the commands the page invokes",
            );
            for name in gone {
                assert!(
                    !registered.contains(name),
                    "a transport command is still registered: {name}",
                );
            }
            lists += 1;
        }
        assert_eq!(lists, 2, "expected the desktop and Android handler lists");
    }

    /// **The page-name extractor reads the platform's call shapes**, and a
    /// one-sided rename makes the page set and the handler set differ - the
    /// equality the handler pin rests on.
    #[test]
    fn the_invoke_extractor_reads_command_names_and_catches_a_rename() {
        use std::collections::BTreeSet;

        let source = "\
            let invoke_label = 'not a call';\n\
            await invoke('client_notify', { seat });\n\
            const body = await invoke<Promise<Array<string>>>('client_pick_files', { id });\n\
            tauri.invoke('client_object_call');\n\
        ";
        let names = invoked_names(source);
        assert_eq!(
            names,
            BTreeSet::from(["client_notify", "client_pick_files"]),
            "only the page's own invoke calls are command names",
        );
        let renamed: BTreeSet<&str> = ["client_notify", "client_pick_file"].into_iter().collect();
        assert_ne!(names, renamed, "a one-sided rename does not compare equal");
    }

    /// **An exiting app and a destroyed window release the page keyboard**,
    /// and no other run event does: a WKWebView content-process crash arrives
    /// through the builder's termination hook rather than a run event.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_exit_or_destroyed_window_releases_the_page_keyboard() {
        use super::{destroyed_window, releases_page_keyboard};

        assert!(releases_page_keyboard(&tauri::RunEvent::Exit));
        assert!(!releases_page_keyboard(&tauri::RunEvent::Ready));
        assert!(!releases_page_keyboard(&tauri::RunEvent::MainEventsCleared));
        assert!(destroyed_window(&tauri::WindowEvent::Destroyed));
        assert!(!destroyed_window(&tauri::WindowEvent::Focused(true)));
    }

    /// **A terminated webview content process reloads the webview and says
    /// so**: supplying the builder's hook replaces Tauri's default reload, so
    /// a successful reload leaves an `info` line naming the webview.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_successful_webview_reload_is_logged() {
        use tauri_plugin_log::log::Level;

        use super::on_web_content_process_terminate_with;

        let _held = crate::log_capture::capture();
        let reloaded = std::cell::Cell::new(false);
        on_web_content_process_terminate_with("main", || {
            reloaded.set(true);
            Ok(())
        });
        assert!(reloaded.get(), "the termination hook runs the reload");
        let lines = crate::log_capture::records();
        let line = lines
            .iter()
            .find(|line| line.message.contains("event_name client_webview_terminated_reloaded"))
            .expect("a successful reload leaves a line");
        assert_eq!(line.level, Level::Info, "a successful reload is not a warning");
        assert!(
            line.message.contains("webview main"),
            "the line names the webview it reloaded: {line:?}"
        );
    }

    /// **A content-process termination clears notification listener
    /// readiness**, so the reloaded page must subscribe for a fresh epoch
    /// and acknowledge its listener with it before a queued click drains,
    /// and a ready with the old epoch is ignored.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_webview_termination_clears_notification_readiness() {
        use super::on_web_content_process_terminate_with;

        let epoch = crate::notify::client_notifications_epoch();
        crate::notify::client_notifications_ready(true, epoch);
        assert!(crate::notify::listening_for_test(), "the listener acknowledged");
        on_web_content_process_terminate_with("main", || Ok(()));
        assert!(!crate::notify::listening_for_test(), "the reload needs a fresh ack");
        let after = crate::notify::client_notifications_epoch();
        assert_ne!(after, epoch, "a later subscription reads a fresh epoch after termination");
        crate::notify::client_notifications_ready(true, epoch);
        assert!(!crate::notify::listening_for_test(), "a ready with the old epoch is ignored");
        crate::notify::client_notifications_ready(true, after);
        assert!(crate::notify::listening_for_test(), "a ready with the new epoch is accepted");
        crate::notify::client_notifications_ready(false, after);
    }

    /// **A reload that fails leaves a `warn` line carrying the error**, so a
    /// blank window is diagnosable from `forge.log` instead of silent.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_webview_reload_is_logged_with_the_error() {
        use tauri_plugin_log::log::Level;

        use super::on_web_content_process_terminate_with;

        let _held = crate::log_capture::capture();
        on_web_content_process_terminate_with("main", || Err("the view is gone".to_owned()));
        let lines = crate::log_capture::records();
        let line = lines
            .iter()
            .find(|line| line.message.contains("event_name client_webview_reload_failed"))
            .expect("a failed reload leaves a line");
        assert_eq!(line.level, Level::Warn, "a failed reload claims a problem");
        assert!(
            line.message.contains("the view is gone"),
            "the line carries the reload error: {line:?}"
        );
    }

    /// **The `client_browser_chords` command answers the monitor's installed
    /// flag**: a refused or absent monitor reads `false` and an accepted one
    /// reads `true`, so the page never advertises host chords the shell's DOM
    /// still expects.
    #[cfg(target_os = "macos")]
    #[test]
    fn client_browser_chords_answers_the_installed_flag() {
        use super::client_browser_chords;

        crate::chords::record_installed(false);
        assert_eq!(
            client_browser_chords(),
            crate::chords::installed(),
            "the command answers the flag the shell records when no monitor is installed"
        );
        assert!(!client_browser_chords(), "a refused or absent monitor is not installed");

        crate::chords::record_installed(true);
        assert_eq!(
            client_browser_chords(),
            crate::chords::installed(),
            "the command answers the flag the shell records when the monitor is installed"
        );
        assert!(client_browser_chords(), "an accepted monitor is installed");

        crate::chords::record_installed(false);
    }

    /// **A blur is the moment the rule must look again**, and no frame
    /// carries it. A gain of focus asks the same review; an event that says
    /// nothing about attention leaves the rule alone.
    #[test]
    fn a_focus_change_moves_the_attention_rule() {
        assert_eq!(attention(&tauri::WindowEvent::Focused(false)), Some(false));
        assert_eq!(attention(&tauri::WindowEvent::Focused(true)), Some(true));
        assert_eq!(attention(&tauri::WindowEvent::Destroyed), None);
    }

    /// **The one policy the shipped logger and the tests' capture share.** A
    /// named target keeps `debug` and a module under it does too, since a
    /// file that moves into a subdirectory is the same module's own line; an
    /// unnamed target stops at `Info`, which is what keeps `forge.log`
    /// readable.
    #[test]
    fn the_default_directives_keep_debug_for_their_own_targets() {
        use super::{DEBUG_TARGETS, biometric, keeps};
        use tauri_plugin_log::log::Level;

        for target in DEBUG_TARGETS {
            assert!(keeps(Level::Debug, target), "a named target keeps `debug`: {target}");
            assert!(
                keeps(Level::Debug, &format!("{target}::submodule")),
                "a module under a named target keeps `debug` too: {target}",
            );
            assert!(keeps(Level::Info, target), "and `Info` is kept as well: {target}");
        }
        // **Pinned by name**: the loop above reads whatever the const holds,
        // so dropping an entry would leave it green while `forge.log` lost
        // that subsystem's lines.
        assert!(
            DEBUG_TARGETS.contains(&biometric::LOG_TARGET),
            "the gate's answers are kept: dropping its entry blinds forge.log to a refused unlock",
        );
        assert!(
            keeps(Level::Debug, "forge_client::biometric::macos"),
            "the keychain's own module keeps `debug` through the named target",
        );
        assert!(
            !keeps(Level::Debug, "forge_client::native"),
            "an unnamed target stops at `Info`: debug is dropped",
        );
        assert!(keeps(Level::Warn, "forge_client::native"), "a warning always crosses");
        assert!(keeps(Level::Info, "forge_client::native"), "so does `Info`");
    }

    /// Two Android classes under one plugin name replace each other's commands:
    /// tauri keys the Android plugin map by the builder's name, which is why
    /// the update check dispatched into the file-name plugin and failed.
    #[test]
    fn every_android_plugin_class_keeps_a_name_of_its_own() {
        let names = [ANDROID_UPDATE_PLUGIN, ANDROID_FILE_NAME_PLUGIN, ANDROID_SHARE_PLUGIN];
        for (at, name) in names.iter().enumerate() {
            assert!(
                !names[at + 1..].contains(name),
                "two Android plugin classes share the tauri plugin name {name}",
            );
        }
    }

    /// **The shipped logger, built.** The tests' capture keeps by [`keeps`] on
    /// its own, so nothing above reached `client_logger`: swapping its level
    /// or dropping its filter left every test green while `forge.log` lost the
    /// press line. This builds the dispatch the app installs, through the same
    /// `split` -> `acquire_logger` -> `into_dispatch` path.
    #[test]
    fn the_shipped_logger_keeps_the_press_line_and_drops_its_neighbours() {
        use tauri::test::{mock_builder, mock_context, noop_assets};
        use tauri_plugin_log::log::{Level, Log as _, Metadata};
        use tauri_plugin_log::{Target, TargetKind};

        use super::{LOG_MAX, biometric, client_logger, mic};

        fn metadata(level: Level, target: &str) -> Metadata<'_> {
            let mut builder = Metadata::builder();
            builder.level(level).target(target).build()
        }

        let app = mock_builder().build(mock_context(noop_assets())).expect("a mock app builds");
        // **The plugin's default target is the OS log directory**, which for
        // this mock is `~/Library/Logs/test.log`: a gate run would litter the
        // home directory. A scratch folder keeps a file target exercised -
        // the shape the shipped logger writes through - while leaving
        // nothing outside the test.
        let log_dir = tempfile::tempdir().expect("a scratch log dir");
        let (_plugin, max, logger) = client_logger()
            .clear_targets()
            .target(Target::new(TargetKind::Folder {
                path: log_dir.path().to_path_buf(),
                file_name: Some("test".to_owned()),
            }))
            .split(app.handle())
            .expect("the logger builds");
        assert_eq!(max, LOG_MAX, "the facade allows what the filter keeps");
        assert!(
            logger.enabled(&metadata(Level::Debug, mic::LOG_TARGET)),
            "the press line is kept at `debug`",
        );
        assert!(
            logger.enabled(&metadata(Level::Debug, biometric::LOG_TARGET)),
            "the gate's answers are kept at `debug`",
        );
        assert!(
            logger.enabled(&metadata(Level::Debug, "forge_client::biometric::macos")),
            "and the keychain's own module with them",
        );
        assert!(
            !logger.enabled(&metadata(Level::Debug, "forge_client::native")),
            "an unnamed target's debug line is dropped",
        );
        assert!(
            logger.enabled(&metadata(Level::Info, "forge_client::native")),
            "and the baseline is still written",
        );
    }
}
