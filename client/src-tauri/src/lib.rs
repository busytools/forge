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
/// `MIC_AWAKE` in `client/src/composer/mic-shell.ts`.
///
/// macOS only, with the screen watcher that raises it: no other platform
/// reads the screen, so no other one has a wake to announce.
#[cfg(target_os = "macos")]
const MIC_AWAKE: &str = "client://mic-awake";

/// The stages that finish an update tap, named by the platform that needs
/// them. The client's line draws its words per stage, so this is a fact rather
/// than copy: the desktop restarts into the swapped bundle, the phone opens the
/// release page whose APK the person installs by hand.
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

mod asks;
pub mod biometric;
pub mod bridge;
pub mod browser;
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
pub mod records;
mod share;
pub mod socket;
pub mod terminal;

/// The webview's commands: the page reaches the socket and the records
/// through these, and hears their moves as `client://*` events. Thin by
/// design - the logic is `bridge.rs`'s, and its tests are there.
mod commands {
    #![allow(
        clippy::needless_pass_by_value,
        reason = "tauri's IPC macro hands every command argument by value; a reference is not a \
                  CommandArg"
    )]

    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::Value;
    use tauri::Emitter as _;
    use tauri::Manager as _;

    use crate::bridge::{Bridge, ClientEvent, Emitted, RefreshOutcome};

    /// The `client://framed` payload: the frame facts the page's perf log
    /// reads, with the kind the frame carried (row 193d9eac).
    ///
    /// **Factored so a test can hold the key names**: the page reads `kind`
    /// through a default, so a rename here would silently revert every
    /// desktop framed record to `snapshot` and no other test would notice.
    pub(crate) fn framed_payload(
        subject: Value,
        bytes: usize,
        parse_ms: f64,
        kind: String,
    ) -> Value {
        serde_json::json!({
            "subject": subject,
            "bytes": bytes,
            "parse_ms": parse_ms,
            "kind": kind,
        })
    }

    /// One queued event's fate at the pump: dropped when a newer connection
    /// has moved the fence since the event was emitted, delivered otherwise.
    /// **A parked ring hand-over carries no epoch and is always delivered**:
    /// the ring outlives the connection and its frames cannot all be rebuilt
    /// from a record - page-only frames and patches among them.
    pub(crate) fn deliverable(tagged: Emitted, fence: &AtomicU64) -> Option<ClientEvent> {
        match tagged.epoch {
            None => Some(tagged.event),
            Some(epoch) => (epoch == fence.load(Ordering::Acquire)).then_some(tagged.event),
        }
    }

    /// Push the bridge's events to the page under their own names.
    pub fn pump(
        app: tauri::AppHandle,
        mut rx: tokio::sync::mpsc::UnboundedReceiver<Emitted>,
        fence: Arc<AtomicU64>,
    ) {
        tauri::async_runtime::spawn(async move {
            while let Some(tagged) = rx.recv().await {
                let Some(event) = deliverable(tagged, &fence) else { continue };
                let _ = match event {
                    ClientEvent::Connection => app.emit("client://connection", ()),
                    ClientEvent::Alive => app.emit("client://alive", ()),
                    ClientEvent::Progress => app.emit("client://progress", ()),
                    ClientEvent::Inbound(message) => app.emit("client://inbound", message),
                    ClientEvent::Framed { subject, bytes, parse_ms, kind } => {
                        app.emit("client://framed", framed_payload(subject, bytes, parse_ms, kind))
                    }
                    ClientEvent::Written { key, declared, waited_ms } => app.emit(
                        "client://written",
                        serde_json::json!({ "key": key, "declared": declared, "waited_ms": waited_ms }),
                    ),
                    ClientEvent::Ask { seat, ask, kind } => app.emit(
                        "client://ask",
                        serde_json::json!({ "seat": seat, "ask": ask, "kind": kind }),
                    ),
                    ClientEvent::AskLost { seat, ask, kind } => app.emit(
                        "client://ask_lost",
                        serde_json::json!({ "seat": seat, "ask": ask, "kind": kind }),
                    ),
                    ClientEvent::Refused { key, why, ask } => {
                        let mut payload = serde_json::json!({ "key": key, "why": why });
                        if let Some(ask) = ask
                            && let Some(object) = payload.as_object_mut()
                        {
                            object.insert("ask".to_owned(), serde_json::json!(ask));
                        }
                        app.emit("client://refused", payload)
                    }
                    ClientEvent::Shell { event, payload } => app.emit(event, payload),
                    ClientEvent::Mic(bytes) => app.emit("client://mic", bytes),
                };
            }
        });
    }

    /// Build the bridge, manage it, and start its pump. Both arms call this.
    pub fn init(app: &tauri::AppHandle) {
        let (events, rx) = tokio::sync::mpsc::unbounded_channel();
        let bridge = Bridge::new_fenced(Some(app.clone()), events);
        let fence = bridge.epoch_fence();
        app.manage(Arc::clone(&bridge));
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
        // **The viewer is the desktop's**, and so is the native layer it
        // draws into: the phone paints the same frames in its page instead.
        #[cfg(target_os = "macos")]
        app.manage(crate::browser::Viewer::new(app.clone()));
        pump(app.clone(), rx, fence);
    }

    /// Dial the server. **`async`, though the body is sync**: a sync command
    /// runs on the main thread, where no tokio reactor is running and the
    /// tasks the connection spawns would panic at birth. Under `async` the
    /// body runs on the runtime instead.
    #[tauri::command(async)]
    pub fn client_connect(bridge: tauri::State<'_, Arc<Bridge>>, url: String) -> u64 {
        bridge.connect(url)
    }

    #[tauri::command]
    pub fn client_state(bridge: tauri::State<'_, Arc<Bridge>>) -> Value {
        bridge.state()
    }

    /// Watch one subject, as one page reader more.
    ///
    /// **`instance` is the id `client_connect` answered with**, and an ask
    /// that names any other connection belongs to a page instance the bridge
    /// has already replaced - counting it would raise a reader that page
    /// will never give back. [`Bridge::connect`] spends the departed
    /// instance's readers, and [`Bridge::subscribe_if`] drops the late ask in
    /// the same lock that would have counted it.
    #[tauri::command]
    pub fn client_subscribe(
        bridge: tauri::State<'_, Arc<Bridge>>,
        what: Value,
        answering: bool,
        review: bool,
        instance: u64,
    ) {
        if !bridge.subscribe_if(instance, what, answering, review) {
            tauri_plugin_log::log::debug!(
                "client_subscribe_stale (event_name client_subscribe_stale, instance {instance})"
            );
        }
    }

    /// Give one reader's subscription back, stamped as on
    /// [`client_subscribe`]: a replaced page's late unsubscribe must not
    /// decrement a reader the live page holds for the same subject.
    #[tauri::command]
    pub fn client_unsubscribe(bridge: tauri::State<'_, Arc<Bridge>>, what: Value, instance: u64) {
        if !bridge.unsubscribe_if(instance, &what) {
            tauri_plugin_log::log::debug!(
                "client_unsubscribe_stale (event_name client_unsubscribe_stale, instance {instance})"
            );
        }
    }

    /// Run one stamped refresh, log the cause it was dropped for, and answer
    /// the page's bool: `true` only when the ask went on the wire. The stale
    /// instance and the absent socket are a session's own connection work
    /// and log at `debug` on the bridge target, which keeps them readable in
    /// `forge.log`; an unkeyable subject is a malformed shape to fix and
    /// logs at `warn` with its bounded description and `instance`.
    pub(crate) fn refresh_and_log(
        bridge: &Bridge,
        what: &Value,
        review: Option<bool>,
        instance: Option<u64>,
    ) -> bool {
        match bridge.refresh_if(instance, what, review) {
            RefreshOutcome::Sent => true,
            RefreshOutcome::StaleInstance => {
                tauri_plugin_log::log::debug!(
                    target: crate::bridge::LOG_TARGET,
                    "client_refresh_stale (event_name client_refresh_stale, instance {instance:?})"
                );
                false
            }
            RefreshOutcome::EmptyKey => {
                tauri_plugin_log::log::warn!(
                    target: crate::bridge::LOG_TARGET,
                    "a refresh for a subject with no key was dropped (event_name \
                     bridge_refresh_empty_key, subject {}, instance {instance:?}): no ask can be \
                     keyed or answered",
                    crate::bridge::subject_summary(what),
                );
                false
            }
            RefreshOutcome::NoSocket => {
                tauri_plugin_log::log::debug!(
                    target: crate::bridge::LOG_TARGET,
                    "client_refresh_no_socket (event_name client_refresh_no_socket, instance \
                     {instance:?})"
                );
                false
            }
        }
    }

    /// **Stamped like the other asks** (`instance` is `null` for a page
    /// that has not dialled yet): a refresh is not only a whole read - it
    /// re-subscribes on the live socket and leaves a held entry the socket
    /// re-asks on every retry - so a replaced page's late refresh is
    /// dropped rather than laid on the live connection.
    ///
    /// Answers whether the refresh ask went on the wire: `true` only when it
    /// was sent, `false` when the instance is stale, the subject has no key,
    /// or no socket is open. A `false` stops the page re-arming its read
    /// bound, and each cause is logged under its own event name with
    /// `instance`.
    #[tauri::command]
    pub fn client_refresh(
        bridge: tauri::State<'_, Arc<Bridge>>,
        what: Value,
        review: Option<bool>,
        instance: Option<u64>,
    ) -> bool {
        refresh_and_log(bridge.inner().as_ref(), &what, review, instance)
    }

    /// Probe the link now: the page's half of a return from the background,
    /// where its timers slept through a spell the shell's socket lived in.
    #[tauri::command]
    pub fn client_probe(bridge: tauri::State<'_, Arc<Bridge>>) {
        bridge.probe();
    }

    /// Change a subject's held declaration without asking the server for
    /// anything: the page's own scope, said before a reconnect re-asks it.
    ///
    /// **Stamped like the other asks**: a declaration flips the held scope
    /// a reconnect reads back, so a replaced review page's late clear must
    /// not downgrade the live page's review read. `null` is a page before
    /// its dial answered, taken as stated.
    #[tauri::command]
    pub fn client_declare(
        bridge: tauri::State<'_, Arc<Bridge>>,
        what: Value,
        review: bool,
        instance: Option<u64>,
    ) {
        if !bridge.declare_if(instance, what, review) {
            tauri_plugin_log::log::debug!(
                "client_declare_stale (event_name client_declare_stale, instance {instance:?})"
            );
        }
    }

    /// Give a subject back entirely: every reader and every server entry,
    /// stamped as on [`client_subscribe`] - a release removes the watch
    /// outright, so a replaced page's late release must not take the live
    /// page's subscription with it.
    #[tauri::command]
    pub fn client_release(bridge: tauri::State<'_, Arc<Bridge>>, what: Value, instance: u64) {
        if !bridge.release_if(instance, &what) {
            tauri_plugin_log::log::debug!(
                "client_release_stale (event_name client_release_stale, instance {instance})"
            );
        }
    }

    /// Which seat the page has on screen; null for none.
    ///
    /// **Sync on purpose**: two rapid invokes must land in order, and the
    /// body only enqueues - the plugin work is the notify thread's.
    #[tauri::command]
    pub fn client_showing(bridge: tauri::State<'_, Arc<Bridge>>, seat: Option<Value>) {
        bridge.showing(seat);
    }

    /// **A connection claims the enrolment it holds**, so a rotated refresh
    /// token reaches it and no other. **The page re-sends the claim on every
    /// reconnect** - the shell's socket drops one taken while the link is
    /// down - and the core checks the row before trusting it.
    #[tauri::command]
    pub fn client_vault_enrolment_claim(
        bridge: tauri::State<'_, Arc<Bridge>>,
        enrolment: String,
        purpose: String,
    ) {
        bridge.vault_enrolment_claim(enrolment, purpose);
    }

    /// Ask again for a subject the page still holds, adding no reader: the
    /// page's half of a resume after a drop.
    ///
    /// **`instance` is the page's live connection id**, as on
    /// [`client_subscribe`]: a relist from a replaced page instance asks for
    /// a subject nothing on the new page holds, and [`Bridge::relist_if`]
    /// drops it in the same lock that would have applied it.
    #[tauri::command]
    pub fn client_relist(
        bridge: tauri::State<'_, Arc<Bridge>>,
        what: Value,
        answering: bool,
        review: bool,
        instance: u64,
    ) {
        if !bridge.relist_if(instance, what, answering, review) {
            tauri_plugin_log::log::debug!(
                "client_relist_stale (event_name client_relist_stale, instance {instance})"
            );
        }
    }

    /// Older turns of a conversation; false means no socket is open and no
    /// page is coming. The default width is the page's own `MORE_TURNS`.
    #[tauri::command]
    pub fn client_more(
        bridge: tauri::State<'_, Arc<Bridge>>,
        conversation: Value,
        before: Option<String>,
        turns: Option<u64>,
    ) -> bool {
        bridge.more(&conversation, before, turns.unwrap_or(20))
    }

    /// One repair ask: the frames a seat's stream emitted between two numbers.
    /// False means no socket is open and no answer is coming, which costs
    /// nothing - the reconnect's snapshot is the whole record.
    #[tauri::command]
    pub fn client_seat_range(
        bridge: tauri::State<'_, Arc<Bridge>>,
        slot: Value,
        epoch: Option<String>,
        from: u64,
        to: u64,
    ) -> bool {
        bridge.seat_range(&slot, epoch, from, to)
    }

    #[tauri::command]
    pub async fn client_dispatch(
        bridge: tauri::State<'_, Arc<Bridge>>,
        command: Value,
        reply: bool,
    ) -> Result<Option<Value>, String> {
        let bridge = Arc::clone(bridge.inner());
        bridge.dispatch(command, reply).await
    }

    #[tauri::command]
    pub fn client_frame(bridge: tauri::State<'_, Arc<Bridge>>, bytes: Vec<u8>) -> bool {
        bridge.frame(bytes)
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
    /// drain and stop name.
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
    ) -> Result<Value, String> {
        let mic = Arc::clone(mic.inner());
        mic.start_within(device, &page, &take, crate::mic::OPEN_LIMIT)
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

    /// One commit's own diff; false means no socket is open and no answer is
    /// coming.
    #[tauri::command]
    pub fn client_commit_diff(
        bridge: tauri::State<'_, Arc<Bridge>>,
        session: Value,
        sha: String,
    ) -> bool {
        bridge.commit_diff(&session, &sha)
    }

    /// One file's whole content at a revision; false means no socket is open
    /// and no answer is coming. The answer is a `file_content` frame, read
    /// from the page's own frame stream.
    #[tauri::command]
    pub fn client_file_content(
        bridge: tauri::State<'_, Arc<Bridge>>,
        session: Value,
        path: String,
        sha: Option<String>,
    ) -> bool {
        bridge.file_content(&session, path, sha)
    }

    /// One document read; false means no socket is open and no answer is
    /// coming. The answer is a `document_read` frame or an error, read from
    /// the page's own frame stream.
    #[tauri::command]
    pub fn client_read_document(
        bridge: tauri::State<'_, Arc<Bridge>>,
        session: Value,
        path: String,
        reviewable: bool,
    ) -> bool {
        bridge.read_document(&session, path, reviewable)
    }

    /// Attach this connection to a seat's browser tab as a viewer, answering
    /// the profile and tab it attached: a raise that named no tab is the
    /// asking seat's current one, and the page lowers that pair on Done.
    #[tauri::command]
    pub async fn client_browser_view(
        bridge: tauri::State<'_, Arc<Bridge>>,
        seat: Value,
        tab: Option<u16>,
    ) -> Result<Value, String> {
        bridge.browser_view(seat, tab).await
    }

    /// Open the page a parked hand-off named, answering the profile and tab
    /// it attached.
    #[tauri::command]
    pub async fn client_browser_view_page(
        bridge: tauri::State<'_, Arc<Bridge>>,
        seat: Value,
        target: String,
    ) -> Result<Value, String> {
        bridge.browser_view_page(seat, target).await
    }

    /// The tabs of this seat's profile, for the strip and the bar. Subscribing
    /// the connection means every later change is pushed as a `browser_tabs`
    /// event.
    #[tauri::command]
    pub async fn client_browser_tabs(
        bridge: tauri::State<'_, Arc<Bridge>>,
        seat: Value,
    ) -> Result<Value, String> {
        bridge.browser_tabs(seat).await
    }

    /// Take the controller role, or give it back.
    #[tauri::command]
    pub fn client_browser_control(bridge: tauri::State<'_, Arc<Bridge>>, take: bool) {
        bridge.browser_control(take);
    }

    /// Move through the viewed page's history.
    #[tauri::command]
    pub fn client_browser_nav(bridge: tauri::State<'_, Arc<Bridge>>, back: bool) {
        bridge.browser_nav(back);
    }

    /// The controller's surface changed size: device pixels and the ratio.
    #[tauri::command]
    pub fn client_browser_resize(
        bridge: tauri::State<'_, Arc<Bridge>>,
        width: u32,
        height: u32,
        scale: f64,
    ) {
        bridge.browser_resize(width, height, scale);
    }

    /// One input event from the controlling viewer.
    #[tauri::command]
    pub fn client_browser_input(
        bridge: tauri::State<'_, Arc<Bridge>>,
        event: forge_primitives::browser::BrowserInputEvent,
    ) {
        bridge.browser_input(event);
    }

    /// Attach this connection to a seat's terminal as a viewer, answering the
    /// terminal it attached.
    #[tauri::command]
    pub async fn client_terminal_view(
        bridge: tauri::State<'_, Arc<Bridge>>,
        seat: Value,
        id: Option<u16>,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<Value, String> {
        bridge.terminal_view(seat, id, cols, rows).await
    }

    /// Stop viewing the attached terminal.
    #[tauri::command]
    pub fn client_terminal_detach(bridge: tauri::State<'_, Arc<Bridge>>) {
        bridge.terminal_detach();
    }

    /// The attached surface changed size, in columns and rows.
    #[tauri::command]
    pub fn client_terminal_resize(
        bridge: tauri::State<'_, Arc<Bridge>>,
        seat: Value,
        id: u16,
        cols: u16,
        rows: u16,
    ) {
        bridge.terminal_resize(seat, id, cols, rows);
    }

    /// Stop or resume the byte stream.
    #[tauri::command]
    pub fn client_terminal_pause(bridge: tauri::State<'_, Arc<Bridge>>, paused: bool) {
        bridge.terminal_pause(paused);
    }

    /// Take the person's control of the attached terminal, or give it back.
    #[tauri::command]
    pub fn client_terminal_control(
        bridge: tauri::State<'_, Arc<Bridge>>,
        seat: Value,
        id: u16,
        take: bool,
    ) {
        bridge.terminal_control(seat, id, take);
    }

    /// One client input frame: the keystrokes, as bytes.
    #[tauri::command]
    pub fn client_terminal_input(bridge: tauri::State<'_, Arc<Bridge>>, id: u16, bytes: Vec<u8>) {
        bridge.terminal_input(id, bytes);
    }

    /// The page's pulse: whether it is drawing.
    ///
    /// **The value is the page's own reading**, and it is `Option` because a
    /// page older than the flag sends none: absent reads as visible, which
    /// is the behaviour every build had before it. A return reads nothing
    /// here - the beat only finds the page visible again, and the reconcile
    /// hands back what the park held.
    #[tauri::command]
    pub fn client_heartbeat(bridge: tauri::State<'_, Arc<Bridge>>, visible: Option<bool>) {
        bridge.heartbeat(visible);
    }

    /// End one connection for good; no retry follows.
    ///
    /// `id` is the connection `client_connect` answered with, so a page
    /// connection the bridge has already replaced cannot shut the live one.
    #[tauri::command]
    pub fn client_close(bridge: tauri::State<'_, Arc<Bridge>>, id: u64) {
        bridge.close(id);
    }

    /// Restart into the installed update.
    #[cfg(desktop)]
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
/// from. The bridge's target keeps its debug-level parked-page diagnostics
/// readable - anchor emission, the released ask, and a refused catch-up read -
/// so what a parked page was anchored to or told stays answerable from
/// `forge.log`; the parked ring's overflow warning is a `warn` at the baseline
/// level and does not need this target. On macOS a refusal the person can
/// act on is raised to `Info` at the keychain's own status line, so the
/// demotion here never hides one; the phone's gate logs no status line, so
/// there it stays `debug`, which this target keeps readable.
pub(crate) const DEBUG_TARGETS: &[&str] =
    &[mic::LOG_TARGET, biometric::LOG_TARGET, bridge::LOG_TARGET];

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
    let context = tauri::generate_context!();
    let log_file = log_file(&context.config().identifier);

    let builder = tauri::Builder::default().plugin(client_logger().build());

    // The updater plugin stops at the desktop; the phone's fetch, download,
    // signer check and installer handoff live in its own Kotlin plugin. Both
    // platforms answer the same commands, so the client's update line is one
    // surface either way. The viewer's commands exist on both: the desktop's
    // draw a native overlay, the phone's draw nothing and its page paints
    // the frames on a canvas.
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        // **A native resize settles the webview's frame after the page has
        // measured it**, and full screen's exit is the case that leaves the
        // overlay over the bar. The page is asked for one fresh measure once
        // the window's own resize has settled.
        .on_window_event(|window, event| {
            if matches!(
                event,
                tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. }
            ) {
                browser::remeasure_soon(window.app_handle());
            }
        })
        .invoke_handler(tauri::generate_handler![
            browser::viewer::browser_surface_rect,
            browser::viewer::browser_surface_focus,
            browser::browser_takeover,
            browser::browser_kept_frame,
            commands::client_browser_view,
            commands::client_browser_view_page,
            commands::client_browser_tabs,
            commands::client_browser_control,
            commands::client_browser_nav,
            commands::client_browser_resize,
            commands::client_browser_input,
            commands::client_terminal_view,
            commands::client_terminal_detach,
            commands::client_terminal_resize,
            commands::client_terminal_pause,
            commands::client_terminal_control,
            commands::client_terminal_input,
            check_update,
            install_update,
            commands::restart_app,
            commands::client_connect,
            commands::client_state,
            commands::client_subscribe,
            commands::client_unsubscribe,
            commands::client_refresh,
            commands::client_probe,
            commands::client_showing,
            commands::client_vault_enrolment_claim,
            commands::client_relist,
            commands::client_declare,
            commands::client_release,
            commands::client_more,
            commands::client_seat_range,
            commands::client_dispatch,
            commands::client_frame,
            commands::client_mic_hold,
            commands::client_mic_start,
            commands::client_mic_drain,
            commands::client_mic_stop,
            commands::client_mic_hidden,
            commands::client_mic_devices,
            client_mic_state,
            client_tap_seat,
            commands::client_read_document,
            commands::client_file_content,
            commands::client_commit_diff,
            commands::client_heartbeat,
            commands::client_close,
            biometric::biometric_availability,
            biometric::biometric_release,
            biometric::biometric_remove,
            share::client_share_take,
            share::client_share_ready,
            share::client_share_ack,
            notify::client_notify,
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
    // the Android arm carries every command the desktop arm does, the
    // viewer's included (its stubs draw nothing: the phone's page paints the
    // frames itself).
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
            browser::viewer::browser_surface_rect,
            browser::viewer::browser_surface_focus,
            browser::browser_takeover,
            browser::browser_kept_frame,
            commands::client_browser_view,
            commands::client_browser_view_page,
            commands::client_browser_tabs,
            commands::client_browser_control,
            commands::client_browser_nav,
            commands::client_browser_resize,
            commands::client_browser_input,
            commands::client_terminal_view,
            commands::client_terminal_detach,
            commands::client_terminal_resize,
            commands::client_terminal_pause,
            commands::client_terminal_control,
            commands::client_terminal_input,
            check_update,
            install_update,
            commands::client_connect,
            commands::client_state,
            commands::client_subscribe,
            commands::client_unsubscribe,
            commands::client_refresh,
            commands::client_probe,
            commands::client_showing,
            commands::client_vault_enrolment_claim,
            commands::client_relist,
            commands::client_declare,
            commands::client_release,
            commands::client_more,
            commands::client_seat_range,
            commands::client_dispatch,
            commands::client_frame,
            commands::client_mic_hold,
            commands::client_mic_start,
            commands::client_mic_drain,
            commands::client_mic_stop,
            commands::client_mic_hidden,
            commands::client_mic_devices,
            client_mic_state,
            client_tap_seat,
            commands::client_read_document,
            commands::client_file_content,
            commands::client_commit_diff,
            commands::client_heartbeat,
            commands::client_close,
            biometric::biometric_availability,
            biometric::biometric_release,
            biometric::biometric_remove,
            share::client_share_take,
            share::client_share_ready,
            share::client_share_ack,
            notify::client_notify,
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
            // The bridge, the viewer and the pump: the socket lives here, and
            // its events are the only way the server reaches the page.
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
        // The held microphone goes with the client too, so the indicator is
        // out the moment the window is; a crash and a SIGKILL release it the
        // way the OS releases any process's device.
        if matches!(&event, tauri::RunEvent::Exit) {
            if let Some(mic) = handle.try_state::<std::sync::Arc<crate::mic::Mic>>() {
                mic.release();
            }
            return;
        }
        // **One window-event seam for both readers of attention.** The ask
        // rule turns on whether the person is looking; the page's return
        // probe turns on a mobile resume, which `attention` already reads
        // the same way - it just needs to hear it too.
        if let tauri::RunEvent::WindowEvent { event, .. } = &event {
            if let Some(foreground) = attention(event) {
                #[cfg(mobile)]
                crate::notify::set_foreground(foreground);
                review_asks(handle, foreground);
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
/// **`attention` maps it too** - a resume is looking again - but the ask rule
/// and the page's return probe are different readers of the same event.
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

/// Re-read the asked state for the notification rule, where a focus or a
/// life-cycle change says the person's gaze moved.
fn review_asks(handle: &tauri::AppHandle, looking: bool) {
    if let Some(bridge) = handle.try_state::<std::sync::Arc<crate::bridge::Bridge>>() {
        bridge.review_asks(looking);
    }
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
    use super::{
        ANDROID_FILE_NAME_PLUGIN, ANDROID_SHARE_PLUGIN, ANDROID_UPDATE_PLUGIN, attention,
        commands::framed_payload,
    };

    /// **The wake route is one string on two sides**, and only the page test
    /// can see the other one: this pins the shell's own value, and
    /// `mic-shell.test.ts` pins the page listening on the same literal.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_wake_route_is_the_pages_own_literal() {
        assert_eq!(MIC_AWAKE, "client://mic-awake");
    }

    /// **An event a replaced connection queued never reaches the page.** A
    /// tag older than the live epoch is dropped at the pump; the live
    /// connection's own events still cross; and a parked ring hand-over, which
    /// carries no epoch, crosses even after the fence has moved.
    #[test]
    fn a_queued_event_from_a_superseded_connection_is_dropped() {
        use std::sync::atomic::{AtomicU64, Ordering};

        use super::bridge::{ClientEvent, Emitted};
        use super::commands::deliverable;

        let fence = AtomicU64::new(7);
        let stale = Emitted {
            epoch: Some(6),
            event: ClientEvent::Inbound(serde_json::json!({ "kind": "snapshot" })),
        };
        assert!(
            deliverable(stale, &fence).is_none(),
            "an event from a replaced connection was delivered",
        );
        let live =
            Emitted { epoch: Some(fence.load(Ordering::Acquire)), event: ClientEvent::Alive };
        assert!(
            matches!(deliverable(live, &fence), Some(ClientEvent::Alive)),
            "the live connection's event was dropped",
        );
        let parked = Emitted {
            epoch: None,
            event: ClientEvent::Inbound(serde_json::json!({ "kind": "update" })),
        };
        assert!(
            matches!(deliverable(parked, &fence), Some(ClientEvent::Inbound(_))),
            "a parked ring hand-over was dropped after the fence moved",
        );
    }

    /// **The framed payload names every field the page reads.** The page's
    /// `FramedPayload` reads `subject`, `bytes`, `parse_ms` and `kind`; the
    /// last degrades to `snapshot` when absent, so a rename on this side
    /// would silently restore the row's exact defect (row 193d9eac).
    #[test]
    fn the_framed_payload_names_every_field_the_page_reads() {
        let payload = framed_payload(
            serde_json::json!({ "session": { "org": "o", "project": "p", "label": "l" } }),
            1_310_000,
            7.5,
            "page".to_owned(),
        );
        for key in ["subject", "bytes", "parse_ms", "kind"] {
            assert!(payload.get(key).is_some(), "the page reads `{key}`");
        }
        assert_eq!(payload["kind"], "page", "and the kind crosses as itself");
    }

    /// **Every shipped handler list registers the page's own commands.** The
    /// command-door test registers `client_subscribe` itself, so a command
    /// dropped from the desktop or the Android list left every test green
    /// while the real app answers "Command client_subscribe not found" on
    /// every page subscribe. The two lists are read back from this source:
    /// each must carry the command.
    #[test]
    fn the_shipped_handler_lists_register_client_subscribe() {
        let source = include_str!("lib.rs");
        // Composed so this test's own source is not one of the matches.
        let needle = concat!(".invoke_handler(", "tauri::generate_handler![");
        let mut lists = 0;
        for rest in source.split(needle).skip(1) {
            let body = rest.split(']').next().unwrap_or_default();
            assert!(
                body.contains("commands::client_subscribe"),
                "a shipped handler list omits client_subscribe",
            );
            lists += 1;
        }
        assert_eq!(lists, 2, "expected the desktop and Android handler lists");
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
            !keeps(Level::Debug, "forge_client::socket"),
            "an unnamed target stops at `Info`: debug is dropped",
        );
        assert!(keeps(Level::Warn, "forge_client::socket"), "a warning always crosses");
        assert!(keeps(Level::Info, "forge_client::socket"), "so does `Info`");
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

        use super::{LOG_MAX, biometric, bridge, client_logger, mic};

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
            logger.enabled(&metadata(Level::Debug, bridge::LOG_TARGET)),
            "the bridge's parked-page diagnostics are kept at `debug`",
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
            !logger.enabled(&metadata(Level::Debug, "forge_client::socket")),
            "an unnamed target's debug line is dropped",
        );
        assert!(
            logger.enabled(&metadata(Level::Info, "forge_client::socket")),
            "and the baseline is still written",
        );
    }
}
