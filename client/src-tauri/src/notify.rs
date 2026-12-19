//! Asks a person cannot see: one OS notification per arriving ask, and the
//! seat a click on it opens.
//!
//! **The page decides which asks to raise** (`client/src/notify.ts`), on
//! every client and through the platform seam; this half is the platform's
//! delivery. On Android the notification plugin carries the channel, the
//! runtime permission and the click; on macOS `NSUserNotificationCenter`
//! delivers and routes clicks through `macos.rs`, whose delegate and route
//! worker remember each seat in `launch.rs`'s store under the notification's
//! identifier and emit the page's `client://notification` route once the
//! page's listener is attached. The page reaches both through `client_notify`.
//!
//! **Every plugin call runs on one worker thread.** On Android and iOS each
//! notification call is a blocking `run_mobile_plugin` whose answer the main
//! thread has to pump, so calling one on the main thread deadlocks the
//! client; the app's own focus and life-cycle events arrive on that thread,
//! which is why they post a job here rather than calling the plugin.

use std::sync::OnceLock;
#[cfg(mobile)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use forge_primitives::{PendingInteractionKind, SessionSlot};
use serde_json::Value;
use tauri::{AppHandle, Emitter as _, Manager as _};
use tauri_plugin_notification::{ActionPerformed, NotificationExt, PermissionState};

#[cfg(target_os = "macos")]
mod macos;

/// Whether the app is in front, as the platform reports it.
///
/// **`window.is_focused()` is not that on Android**: tao's window answers
/// false there unconditionally, so the rule's "the seat on screen is not
/// news while it is looked at" could never hold on the phone. The app's own
/// resume and suspend events are the truth this side has.
#[cfg(mobile)]
static FOREGROUND: AtomicBool = AtomicBool::new(true);

/// Note whether the app came to the front or went behind.
#[cfg(mobile)]
pub(crate) fn set_foreground(foreground: bool) {
    FOREGROUND.store(foreground, Ordering::Relaxed);
}

/// Whether the app is in front, on a platform whose window cannot say.
#[cfg(target_os = "android")]
pub(crate) fn foreground() -> bool {
    FOREGROUND.load(Ordering::Relaxed)
}

/// The ask in the OS notification's own words.
///
/// **One arm per `PendingInteractionKind`**: a kind this build cannot name
/// is a row it cannot announce, so a new primitive variant is a compile
/// error here until it has words.
fn body(kind: PendingInteractionKind) -> &'static str {
    match kind {
        PendingInteractionKind::Question => "a question is waiting",
        PendingInteractionKind::Permission => "a permission prompt is waiting",
        PendingInteractionKind::SlackDraft => "a Slack draft is waiting",
        PendingInteractionKind::BrowserHandOff => "the browser hand-off is waiting",
        PendingInteractionKind::TerminalHandOff => "a terminal hand-off is waiting",
        PendingInteractionKind::DocumentHandOff => "a document hand-off is waiting",
        PendingInteractionKind::SettingsWrite => "a settings write is waiting",
        PendingInteractionKind::Vault => "a vault call is waiting",
    }
}

/// One notification the page asks the shell to deliver.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoticePayload {
    Ask { ask: PendingInteractionKind },
    Wait { words: String, more: usize },
}

impl NoticePayload {
    fn into_notice(self) -> Notice {
        match self {
            Self::Ask { ask } => Notice::Ask(ask),
            Self::Wait { words, more } => Notice::Wait { words, more },
        }
    }
}

/// Deliver one notification the page asked for.
///
/// **Sync on purpose**: the body only enqueues; the plugin work is the
/// notification thread's.
#[tauri::command]
#[allow(
    clippy::needless_pass_by_value,
    reason = "tauri's IPC macro hands every command argument by value; a reference is not a \
              CommandArg"
)]
pub fn client_notify(
    app: AppHandle,
    seat: SessionSlot,
    notice: NoticePayload,
) -> Result<(), String> {
    enqueue(&app, seat, notice.into_notice());
    Ok(())
}

/// The channel Android delivers these on.
#[cfg(not(target_os = "macos"))]
const CHANNEL: &str = "asks";
/// The page event a notification route travels on.
pub(crate) const NOTIFICATION_EVENT: &str = "client://notification";
/// Where the notification carries the seat its click opens.
const SEAT_EXTRA: &str = "seat";
/// Whether the click opens the board rather than the seat's chat.
const BOARD_EXTRA: &str = "board";
/// The notification id a macOS route carries for the page's acknowledgement.
#[cfg(target_os = "macos")]
const NOTICE_EXTRA: &str = "notice_id";
/// The action a click on the notification itself reports.
const TAP: &str = "tap";

/// What one notification says beyond the seat it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Notice {
    /// An ask holding a seat's turn.
    Ask(PendingInteractionKind),
    /// A decision wait on the board, with the asks the same read carried
    /// behind it.
    Wait { words: String, more: usize },
}

impl Notice {
    fn body(&self) -> String {
        match self {
            Self::Ask(kind) => body(*kind).to_owned(),
            Self::Wait { words, more } => {
                if *more == 0 {
                    words.clone()
                } else {
                    format!("{words} (and {more} more)")
                }
            }
        }
    }

    /// Whether a click opens the board: a decision wait lives there, where
    /// it can be answered, and its seat's page may not exist any more.
    fn board(&self) -> bool {
        matches!(self, Self::Wait { .. })
    }
}

/// One piece of work for the notification thread.
enum Job {
    /// One notice the page decided is news.
    Raise(SessionSlot, Notice),
    /// The person may have come back to the app: ask a held prompt, or show
    /// what waited for one.
    Review,
    /// A tap the app was already running for, by the notification it opened.
    #[cfg(target_os = "android")]
    Tap(i32),
}

/// The one notification thread, started by the first job.
static JOBS: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

/// The seat an action was performed on, `None` for one this app did not post.
fn seat_of(action: &ActionPerformed) -> Option<Value> {
    action.notification()?.extra().get(SEAT_EXTRA).cloned()
}

/// Whether the action's notification opens the board rather than the chat.
fn board_of(action: &ActionPerformed) -> bool {
    action
        .notification()
        .and_then(|notification| notification.extra().get(BOARD_EXTRA))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The title one seat's ask carries: `forge · project[ · label]`.
fn title(seat: &SessionSlot) -> String {
    if seat.label() == "orchestrator" {
        format!("forge \u{b7} {}", seat.project())
    } else {
        format!("forge \u{b7} {} \u{b7} {}", seat.project(), seat.label())
    }
}

/// What to do about one ask, given the permission and whether the person is
/// looking.
///
/// **A `Denied` reading is not a refusal.** Android derives the state from
/// `areNotificationsEnabled()`, which reads false until the runtime
/// permission is granted, so before the first request every ask sees
/// `Denied`; treating that as an answer would leave the permission
/// unreachable for the process's life. Only the request's own `Denied`
/// answer latches, and a background ask is held until the person looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Show,
    Ask,
    Hold,
    Nothing,
}

fn step(state: PermissionState, refused: bool, looking: bool) -> Step {
    if refused {
        return Step::Nothing;
    }
    match state {
        PermissionState::Granted => Step::Show,
        PermissionState::Denied
        | PermissionState::Prompt
        | PermissionState::PromptWithRationale
            if looking =>
        {
            Step::Ask
        }
        PermissionState::Denied
        | PermissionState::Prompt
        | PermissionState::PromptWithRationale => Step::Hold,
    }
}

/// Whether a permission prompt can reach the person right now. **Only
/// Android has an unasked state**, so everywhere else the reading is already
/// `Granted` and this never decides anything.
fn looking() -> bool {
    #[cfg(target_os = "android")]
    {
        foreground()
    }
    #[cfg(not(target_os = "android"))]
    {
        true
    }
}

/// The platform's notification surface, as the worker uses it.
///
/// **A seam for the test, not a second implementation**: `Shell` is what
/// ships, and the fake in this module's tests is the only other type.
trait Platform {
    /// Whether a permission prompt can reach the person right now.
    fn looking(&self) -> bool;
    fn permission(&self) -> PermissionState;
    fn request(&self) -> Result<PermissionState, String>;
    fn show(&self, seat: &SessionSlot, notice: &Notice) -> Result<(), String>;
    /// Open the seat a tap names while the app is already running.
    #[cfg(target_os = "android")]
    fn tap(&self, id: i32);
}

/// The shell's own notification surface.
struct Shell {
    app: AppHandle,
}

impl Platform for Shell {
    fn looking(&self) -> bool {
        looking()
    }

    fn permission(&self) -> PermissionState {
        self.app.notification().permission_state().unwrap_or(PermissionState::Granted)
    }

    fn request(&self) -> Result<PermissionState, String> {
        self.app.notification().request_permission().map_err(|why| why.to_string())
    }

    #[cfg(target_os = "android")]
    fn tap(&self, id: i32) {
        open_tap(&self.app, id);
    }

    fn show(&self, seat: &SessionSlot, notice: &Notice) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            macos::deliver(&self.app, seat, notice)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let held = serde_json::to_value(seat).map_err(|why| why.to_string())?;
            let builder = self
                .app
                .notification()
                .builder()
                .title(title(seat))
                .body(notice.body())
                .channel_id(CHANNEL)
                .extra(SEAT_EXTRA, held)
                .extra(BOARD_EXTRA, serde_json::json!(notice.board()));
            // **A tap that launches the app names its seat by the id the launch
            // intent carries**, and the plugin's own id is one the shell never
            // sees, so the notification is raised under an id it is remembered by.
            // The join below is Android-only, so no desktop test reaches it; it
            // passes `board()`'s answer through, and `board()` is pinned directly.
            #[cfg(target_os = "android")]
            let builder = builder.id(crate::launch::remember(&self.app, seat, notice.board()));
            builder.show().map_err(|why| why.to_string())
        }
    }
}

/// The thread's own state: what was refused, and the asks waiting on a
/// permission that has not been answered.
struct Worker<P: Platform> {
    platform: P,
    /// Set only by an explicit denial to a request this thread made.
    refused: bool,
    /// Notices that would have been shown but for the permission.
    pending: Vec<(SessionSlot, Notice)>,
    /// Whether anything has been shown yet.
    showed: bool,
}

impl<P: Platform> Worker<P> {
    fn run(&mut self, job: Job) {
        match job {
            Job::Raise(seat, notice) => self.raise(seat, notice),
            Job::Review => self.review(),
            #[cfg(target_os = "android")]
            Job::Tap(id) => self.platform.tap(id),
        }
    }

    fn raise(&mut self, seat: SessionSlot, notice: Notice) {
        if self.refused {
            return;
        }
        let state = self.platform.permission();
        match step(state, self.refused, self.platform.looking()) {
            Step::Show => self.show(&seat, &notice),
            Step::Ask => {
                self.hold(seat, notice);
                self.ask();
            }
            Step::Hold => self.hold(seat, notice),
            Step::Nothing => {}
        }
    }

    /// The person may be back: drain what waited, or ask now that a prompt
    /// can reach them.
    fn review(&mut self) {
        if self.pending.is_empty() || self.refused {
            return;
        }
        let state = self.platform.permission();
        if state == PermissionState::Granted {
            self.drain();
        } else if self.platform.looking() {
            self.ask();
        }
    }

    /// Remember one notice until the permission can carry it. The same seat
    /// and notice while one waits is the same one.
    fn hold(&mut self, seat: SessionSlot, notice: Notice) {
        if self.pending.iter().any(|(held, held_notice)| held == &seat && *held_notice == notice) {
            return;
        }
        self.pending.push((seat, notice));
    }

    /// Ask for the permission, and act only on the answer.
    fn ask(&mut self) {
        match self.platform.request() {
            Ok(PermissionState::Granted) => self.drain(),
            // **The person answered no**: nothing more is asked this run.
            Ok(PermissionState::Denied) => {
                self.refused = true;
                self.pending.clear();
            }
            // A prompt that settled on nothing is no answer, so nothing
            // latches and the next review may ask again.
            Ok(_) => {}
            Err(why) => {
                tauri_plugin_log::log::warn!("the notification permission was not asked: {why}");
            }
        }
    }

    /// Show everything a granted permission was holding.
    fn drain(&mut self) {
        for (seat, notice) in std::mem::take(&mut self.pending) {
            self.show(&seat, &notice);
        }
    }

    fn show(&mut self, seat: &SessionSlot, notice: &Notice) {
        if let Err(why) = self.platform.show(seat, notice) {
            // **A notification is not worth a silent failure**: the log names
            // the seat so a missing banner is answerable after the fact.
            tauri_plugin_log::log::warn!(
                "a notification for {} could not be raised: {why}",
                seat.display(),
            );
            return;
        }
        if !self.showed {
            self.showed = true;
            // **The first show is what raises the OS prompt on macOS**, and
            // the system drops that notification while it asks. The line
            // names it so a missing first notification reads as the prompt it
            // is.
            tauri_plugin_log::log::info!(
                "the first notification was shown; the OS prompt it raises can drop it",
            );
        }
    }
}

/// Register the Android channel and the plugin's click handler, for the
/// non-macOS delivery path; macOS installs its delegate in `macos.rs` before
/// the app runs.
///
/// **A registration that fails does not stop the client**: a channel or a
/// listener this platform refuses costs notifications, which is not worth a
/// client that will not boot.
fn register(app: &AppHandle) {
    let notifications = app.notification();
    #[cfg(target_os = "android")]
    {
        let channel = tauri_plugin_notification::Channel::builder(CHANNEL, "Asks")
            .description("an agent waiting on you")
            .build();
        if let Err(why) = notifications.create_channel(channel) {
            tauri_plugin_log::log::warn!("the asks notification channel was not created: {why}");
        }
    }
    let handle = app.clone();
    let registered = notifications.on_action(move |action| {
        if action.action_id() != TAP {
            return;
        }
        let Some(mut seat) = seat_of(action) else {
            return;
        };
        if let Some(window) = handle.get_webview_window("main") {
            let _ = window.show();
            let _ = window.set_focus();
        }
        // The page owns the route, so the seat and where it opens cross as the
        // event's own payload rather than being opened here.
        seat[BOARD_EXTRA] = serde_json::json!(board_of(action));
        let _ = handle.emit(NOTIFICATION_EVENT, seat);
    });
    if let Err(why) = registered {
        tauri_plugin_log::log::warn!("the notification click listener was not registered: {why}");
    }
}

/// A tap the app was already running for, by the notification it opened.
///
/// **The plugin's action carries no seat on Android** - the notification
/// object is never serialised into it - so the seat is opened from the id the
/// tap's intent carries, the same store the page asks after a cold start. The
/// entry is left where it is: a cold start reports the same tap through both
/// doors, and the page's ask must still find it.
#[cfg(target_os = "android")]
fn open_tap(app: &AppHandle, id: i32) {
    let Some(target) = crate::launch::seat(app, id) else {
        return;
    };
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
    let Ok(mut seat) = serde_json::to_value(&target.seat) else {
        return;
    };
    seat[BOARD_EXTRA] = serde_json::json!(target.board);
    let _ = app.emit(NOTIFICATION_EVENT, seat);
}

/// Hand a tap the app was already running for to the notification thread.
#[cfg(target_os = "android")]
pub(crate) fn warm_tap(app: &AppHandle, id: i32) {
    let _ = jobs(app).send(Job::Tap(id));
}

/// The notification thread's sender, started on the first call.
fn jobs(app: &AppHandle) -> &'static mpsc::Sender<Job> {
    JOBS.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        let app = app.clone();
        let spawned =
            std::thread::Builder::new().name("forge-notify".to_owned()).spawn(move || {
                // **The registration comes first**: a raise cannot outrun the
                // channel it needs, because both are this one thread's queue.
                register(&app);
                let mut worker = Worker {
                    platform: Shell { app },
                    refused: false,
                    pending: Vec::new(),
                    showed: false,
                };
                for job in rx {
                    worker.run(job);
                }
            });
        if let Err(why) = spawned {
            // No thread means no notifications; the client itself is fine.
            tauri_plugin_log::log::warn!("the notification thread was not started: {why}");
        }
        tx
    })
}

/// Start the notification thread, which registers the channel and the click
/// before its first raise; on macOS it also starts the route worker.
pub fn init(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    macos::record_app(app);
    let _ = jobs(app);
}

/// Mint a fresh notification epoch for one subscription; its ready, teardown
/// and acknowledgements carry it, so a newer subscription supersedes an older
/// listener's ready, teardown and acknowledgement and a stale page's epoch is
/// rejected. Minting supersedes the previous listener atomically: it disarms
/// the listener and requeues its in-flight routes.
#[tauri::command]
pub fn client_notifications_epoch() -> u64 {
    #[cfg(target_os = "macos")]
    {
        macos::epoch()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// The page's notification listener was attached or torn down; macOS holds
/// queued clicks until it is attached and drains them when it is.
#[tauri::command]
pub fn client_notifications_ready(listening: bool, epoch: u64) {
    #[cfg(target_os = "macos")]
    macos::set_listening(listening, epoch);
    #[cfg(not(target_os = "macos"))]
    let _ = (listening, epoch);
}

/// The page received one routed notification at its teardown epoch; a stale
/// epoch is ignored and its stored target is spent once.
///
/// **`async`, though the body is sync**: a sync command runs on the main
/// thread, and the acknowledgement does file IO and takes the routing lock.
#[tauri::command(async)]
#[allow(
    clippy::needless_pass_by_value,
    reason = "tauri's IPC macro hands every command argument by value; a reference is not a \
              CommandArg"
)]
pub fn client_notification_received(app: AppHandle, id: i32, epoch: u64) {
    #[cfg(target_os = "macos")]
    macos::received(&app, id, epoch);
    #[cfg(not(target_os = "macos"))]
    let _ = (app, id, epoch);
}

/// Install the macOS notification delegate before the app runs, so a click
/// that launched this process still reaches it.
#[cfg(target_os = "macos")]
pub(crate) fn install_delegate() {
    macos::install_delegate();
    macos::install_launch_observer();
}

/// The webview content process terminated; clicks queue until the new page's
/// listener attaches.
#[cfg(target_os = "macos")]
pub(crate) fn listener_gone() {
    macos::listener_gone();
}

/// Whether the page's listener is currently acknowledged, for tests.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn listening_for_test() -> bool {
    macos::listening_for_test()
}

/// The seat a macOS notification click named before the page asked for it.
#[cfg(target_os = "macos")]
pub(crate) fn take_activated(app: &AppHandle) -> Option<crate::launch::TapTarget> {
    macos::take_activated(app)
}

/// Hand one notice to the notification thread, starting it on first use.
fn enqueue(app: &AppHandle, seat: SessionSlot, notice: Notice) {
    enqueue_on(jobs(app), seat, notice);
}

/// The one queueing path `client_notify` takes, split out so a test can read
/// the job without starting the worker.
fn enqueue_on(jobs: &mpsc::Sender<Job>, seat: SessionSlot, notice: Notice) {
    let _ = jobs.send(Job::Raise(seat, notice));
}

/// The person's attention moved: a held ask may be shown now.
pub fn review(app: &AppHandle) {
    let _ = jobs(app).send(Job::Review);
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    use super::*;

    /// **An unasked permission reads `Denied` on Android**, and the request
    /// is the only thing that can tell it from a refusal - so it must ask.
    #[test]
    fn an_unasked_denial_is_a_request_not_a_silence() {
        assert_eq!(step(PermissionState::Denied, false, true), Step::Ask);
    }

    /// **A refusal the person actually gave is silence**, and is never asked
    /// again this run.
    #[test]
    fn a_refused_permission_is_silence() {
        assert_eq!(step(PermissionState::Denied, true, true), Step::Nothing);
    }

    /// **A background ask is held, not prompted**: Android cannot show the
    /// dialog behind another app, and an answer from there was nobody's.
    #[test]
    fn a_background_ask_waits_for_the_person() {
        assert_eq!(step(PermissionState::Denied, false, false), Step::Hold);
        assert_eq!(step(PermissionState::Prompt, false, false), Step::Hold);
    }

    /// A granted permission shows the ask wherever the person is.
    #[test]
    fn a_granted_permission_shows_the_ask() {
        assert_eq!(step(PermissionState::Granted, false, false), Step::Show);
        assert_eq!(step(PermissionState::Granted, true, true), Step::Nothing);
    }

    /// The plugin, scripted: what the permission reads, what each request
    /// answers, and what was shown.
    struct Fake {
        state: Cell<PermissionState>,
        answers: RefCell<VecDeque<Result<PermissionState, String>>>,
        requests: Cell<usize>,
        looking: Cell<bool>,
        shown: RefCell<Vec<(SessionSlot, Notice)>>,
    }

    impl Fake {
        fn new(
            state: PermissionState,
            answers: Vec<Result<PermissionState, String>>,
            looking: bool,
        ) -> Self {
            Self {
                state: Cell::new(state),
                answers: RefCell::new(answers.into()),
                requests: Cell::new(0),
                looking: Cell::new(looking),
                shown: RefCell::new(Vec::new()),
            }
        }
    }

    impl Platform for Rc<Fake> {
        fn looking(&self) -> bool {
            self.looking.get()
        }

        fn permission(&self) -> PermissionState {
            self.state.get()
        }

        fn request(&self) -> Result<PermissionState, String> {
            self.requests.set(self.requests.get() + 1);
            let answer = self.answers.borrow_mut().pop_front().expect("a scripted answer");
            if let Ok(state) = &answer {
                self.state.set(*state);
            }
            answer
        }

        fn show(&self, seat: &SessionSlot, notice: &Notice) -> Result<(), String> {
            self.shown.borrow_mut().push((seat.clone(), notice.clone()));
            Ok(())
        }
    }

    /// A worker over one scripted platform.
    fn worker(fake: &Rc<Fake>) -> Worker<Rc<Fake>> {
        Worker { platform: Rc::clone(fake), refused: false, pending: Vec::new(), showed: false }
    }

    fn orchestrator() -> SessionSlot {
        SessionSlot::orchestrator("Busytools", "forge")
    }

    /// **An unanswered request latches nothing**: a platform that settled on
    /// no answer is not a refusal, so the next ask is put to the person
    /// again.
    #[test]
    fn an_unanswered_request_is_asked_again() {
        let fake = Rc::new(Fake::new(
            PermissionState::Denied,
            vec![Ok(PermissionState::Prompt), Ok(PermissionState::Prompt)],
            true,
        ));
        let mut worker = worker(&fake);
        worker.run(Job::Raise(orchestrator(), Notice::Ask(PendingInteractionKind::Question)));
        worker.run(Job::Raise(orchestrator(), Notice::Ask(PendingInteractionKind::Permission)));
        assert_eq!(fake.requests.get(), 2, "no answer is not a refusal");
        assert!(fake.shown.borrow().is_empty(), "and nothing was shown without an answer");
    }

    /// **A denial is an answer**: it latches silently, is never asked again
    /// this run, and shows nothing.
    #[test]
    fn a_denial_latches_silently() {
        let fake =
            Rc::new(Fake::new(PermissionState::Denied, vec![Ok(PermissionState::Denied)], true));
        let mut worker = worker(&fake);
        worker.run(Job::Raise(orchestrator(), Notice::Ask(PendingInteractionKind::Question)));
        worker.run(Job::Raise(orchestrator(), Notice::Ask(PendingInteractionKind::Permission)));
        assert_eq!(fake.requests.get(), 1, "a refusal is not asked again");
        assert!(fake.shown.borrow().is_empty(), "and a refusal shows nothing");
    }

    /// **A background ask is held, and shown when the person is back**: no
    /// prompt can reach them behind another app, so the ask waits rather than
    /// being dropped or prompted into nobody's hands.
    #[test]
    fn a_background_ask_is_held_until_the_person_is_back() {
        let fake =
            Rc::new(Fake::new(PermissionState::Denied, vec![Ok(PermissionState::Granted)], false));
        let mut worker = worker(&fake);
        worker
            .run(Job::Raise(orchestrator(), Notice::Ask(PendingInteractionKind::DocumentHandOff)));
        assert_eq!(fake.requests.get(), 0, "no prompt behind another app");
        assert!(fake.shown.borrow().is_empty(), "and nothing shown yet");

        fake.looking.set(true);
        worker.run(Job::Review);
        assert_eq!(fake.requests.get(), 1, "the person is back, so the ask is put to them");
        let shown = fake.shown.borrow();
        assert_eq!(shown.len(), 1, "the held ask is shown once");
        assert_eq!(
            shown[0],
            (orchestrator(), Notice::Ask(PendingInteractionKind::DocumentHandOff))
        );
    }

    /// A granted permission shows the ask at once, with no request.
    #[test]
    fn a_granted_permission_shows_without_asking() {
        let fake = Rc::new(Fake::new(PermissionState::Granted, Vec::new(), true));
        let mut worker = worker(&fake);
        worker.run(Job::Raise(orchestrator(), Notice::Ask(PendingInteractionKind::Question)));
        assert_eq!(fake.requests.get(), 0, "nothing to ask for");
        let shown = fake.shown.borrow();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0], (orchestrator(), Notice::Ask(PendingInteractionKind::Question)));
    }

    /// **A wait's notification carries the ask's own words**, and a batch
    /// says how many more are behind the one it names.
    #[test]
    fn a_wait_notification_names_its_words_and_the_rest() {
        let one = Notice::Wait { words: "sign this off".to_owned(), more: 0 };
        assert_eq!(one.body(), "sign this off");
        let batch = Notice::Wait { words: "sign this off".to_owned(), more: 2 };
        assert_eq!(batch.body(), "sign this off (and 2 more)");
    }

    /// **The flag a click routes on is the notice's own**: a decision wait
    /// opens the board where it can be answered, and an ask opens its seat's
    /// chat. Either flip misroutes every notification of the other kind.
    #[test]
    fn a_wait_opens_the_board_and_an_ask_opens_its_seat() {
        assert!(Notice::Wait { words: "pick one".to_owned(), more: 0 }.board());
        assert!(!Notice::Ask(PendingInteractionKind::Question).board());
    }

    /// **A click reaches the seat the notification was posted for.** The
    /// plugin hands the extra back on the action; a renamed key is a click
    /// that focuses the window and opens nothing.
    #[test]
    fn a_click_carries_the_seat_the_notification_was_posted_for() {
        let action: ActionPerformed = serde_json::from_value(serde_json::json!({
            "actionId": "tap",
            "notification": {
                "id": 4,
                "extra": {
                    "seat": { "org": "Busytools", "project": "forge", "label": "orchestrator" }
                }
            }
        }))
        .expect("an action the plugin can send");
        assert_eq!(
            seat_of(&action),
            Some(serde_json::json!({
                "org": "Busytools", "project": "forge", "label": "orchestrator"
            })),
            "the seat rides the notification's own extra",
        );
    }

    /// **A wait's notification says where its click opens**: the board flag
    /// rides the same extra, so the page can route a wait to its board and an
    /// ask to its seat.
    #[test]
    fn a_click_reads_whether_it_opens_the_board() {
        let wait: ActionPerformed = serde_json::from_value(serde_json::json!({
            "actionId": "tap",
            "notification": {
                "id": 4,
                "extra": {
                    "seat": { "org": "Busytools", "project": "forge", "label": "orchestrator" },
                    "board": true,
                }
            }
        }))
        .expect("an action the plugin can send");
        assert!(board_of(&wait), "a wait's click opens the board");
        let ask: ActionPerformed = serde_json::from_value(serde_json::json!({
            "actionId": "tap",
            "notification": {
                "id": 5,
                "extra": {
                    "seat": { "org": "Busytools", "project": "forge", "label": "orchestrator" },
                    "board": false,
                }
            }
        }))
        .expect("an action the plugin can send");
        assert!(!board_of(&ask), "an ask's click opens the seat");
    }

    /// An action on a notification this app did not post opens nothing.
    #[test]
    fn an_action_without_a_seat_is_nobody_s() {
        let action: ActionPerformed =
            serde_json::from_value(serde_json::json!({ "actionId": "tap" }))
                .expect("an action with no notification is still an action");
        assert_eq!(seat_of(&action), None);
    }

    /// **The command's payload becomes a job the worker raises**:
    /// `client_notify` feeds the one queueing path `enqueue_on`, and the
    /// page's wire words deserialize to the same `Notice`.
    #[test]
    fn a_client_notify_command_enqueues_the_same_job_a_bridge_raise_did() {
        fn raise_of(rx: &mpsc::Receiver<Job>) -> (SessionSlot, Notice) {
            match rx.recv().expect("a job is queued") {
                Job::Raise(seat, notice) => (seat, notice),
                #[cfg(target_os = "android")]
                Job::Tap(_) => panic!("a notification payload must enqueue a raise"),
                Job::Review => panic!("a notification payload must enqueue a raise"),
            }
        }

        let (tx, rx) = mpsc::channel();
        let ask: NoticePayload =
            serde_json::from_value(serde_json::json!({ "kind": "ask", "ask": "browser_hand_off" }))
                .expect("the page's ask payload parses");
        enqueue_on(&tx, orchestrator(), ask.into_notice());
        let (seat, notice) = raise_of(&rx);
        assert_eq!(seat, orchestrator());
        assert_eq!(notice, Notice::Ask(PendingInteractionKind::BrowserHandOff));

        let (tx, rx) = mpsc::channel();
        let wait: NoticePayload = serde_json::from_value(serde_json::json!({
            "kind": "wait",
            "words": "sign this off",
            "more": 2,
        }))
        .expect("the page's wait payload parses");
        enqueue_on(&tx, orchestrator(), wait.into_notice());
        let (seat, notice) = raise_of(&rx);
        assert_eq!(seat, orchestrator());
        assert_eq!(notice, Notice::Wait { words: "sign this off".to_owned(), more: 2 });
    }

    /// **Every ask kind crosses on its wire spelling**: a renamed variant or
    /// missing `snake_case` leaves the page's payload unreadable.
    #[test]
    fn every_ask_kind_deserializes_from_its_wire_spelling() {
        let cases = [
            ("question", PendingInteractionKind::Question),
            ("permission", PendingInteractionKind::Permission),
            ("slack_draft", PendingInteractionKind::SlackDraft),
            ("browser_hand_off", PendingInteractionKind::BrowserHandOff),
            ("terminal_hand_off", PendingInteractionKind::TerminalHandOff),
            ("document_hand_off", PendingInteractionKind::DocumentHandOff),
            ("settings_write", PendingInteractionKind::SettingsWrite),
            ("vault", PendingInteractionKind::Vault),
        ];
        for (spelling, kind) in cases {
            let parsed: PendingInteractionKind =
                serde_json::from_value(serde_json::json!(spelling)).expect("a wire spelling");
            assert_eq!(parsed, kind, "{spelling}");
        }
    }

    /// **The acknowledgement command stays `async`**: a sync Tauri command
    /// runs on the main thread, and `client_notification_received` does file
    /// IO and takes the routing lock, so it must not run there.
    #[test]
    fn the_notification_ack_command_runs_async() {
        let source = include_str!("notify.rs");
        let at = source
            .find("pub fn client_notification_received")
            .expect("the notification acknowledgement command exists");
        let before = &source[..at];
        let start = before
            .rfind("#[tauri::command")
            .expect("the acknowledgement command carries a tauri command attribute");
        let attribute = before[start..].lines().next().unwrap_or_default().trim();
        assert_eq!(
            attribute, "#[tauri::command(async)]",
            "client_notification_received does file IO and must not run on the main thread",
        );
    }

    /// The title names the seat the way a page title does: an orchestrator is
    /// the project, a thread is `project · label`.
    #[test]
    fn the_title_names_the_seat() {
        assert_eq!(title(&SessionSlot::orchestrator("Busytools", "forge")), "forge \u{b7} forge");
        assert_eq!(
            title(&SessionSlot::thread("Busytools", "forge", "w1")),
            "forge \u{b7} forge \u{b7} w1",
        );
    }
}
