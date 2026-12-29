//! The per-seat voice service: listeners, the sentence queue, and synthesis.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use forge_primitives::{Message, SessionSlot};
use forge_tts::{Chunk, Engine, SpeakRequest};
use tokio::sync::{mpsc, oneshot};
use tracing::Instrument;

/// What one utterance renders with, from the `[tts]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceSettings {
    pub enabled: bool,
    pub max_utterance_seconds: u64,
    /// The global voice; absent uses the engine's default.
    pub voice: Option<String>,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self { enabled: true, max_utterance_seconds: 120, voice: None }
    }
}

/// Why a `say` did not reach the sink.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SayError {
    /// No client has voice on for this seat, so there is nowhere to play.
    #[error("no listener")]
    NoListener,
    /// The engine could not load or render; the chat is unaffected.
    #[error("voice engine failed: {0}")]
    Engine(String),
    /// The text is past `[tts] max_utterance_seconds`.
    #[error("{0}")]
    TooLong(String),
    /// The queue is gone, or the render stopped before its first audio.
    #[error("the voice engine is not ready")]
    NotReady,
    /// `[tts] enabled` is false, so nothing may synthesise.
    #[error("speech is off")]
    Disabled,
}

/// Where a rendered clip goes.
pub trait AudioSink: Send + Sync {
    fn push(&self, seat: &SessionSlot, chunk: Chunk);
}

/// How a listener note reaches the seat's session.
pub trait NoteDispatch: Send + Sync {
    fn note(&self, seat: &SessionSlot, text: &str);
}

/// The note the first client's turn-on puts into the seat.
pub const LISTENING_NOTE: &str = "The user is listening to this seat.\n\nSpeak what they should hear as you would say it in a live conversation: send each message's substance through voice__say as well as writing it in the chat, keeping the spoken form simpler and shorter so it lands by ear. A reply that is only written is one they will not hear. When the stop note arrives, you may stop speaking.";

/// What the session is told when the last client leaves.
pub const NOT_LISTENING_NOTE: &str =
    "The user has stopped listening to this seat.\n\nYou may stop speaking.";

/// The envelope a note rides, so a view draws it as information rather than
/// as the reader's own turn.
fn note_envelope(text: &str) -> String {
    format!("[Voice]\n\n{text}")
}

type Loader = Arc<dyn Fn() -> Result<Arc<dyn Engine>, String> + Send + Sync>;

/// The per-seat voice service. One render queue per seat, so a second `say`
/// waits behind the first, and one engine for the whole process, loaded at
/// boot and kept for the process's life; a failed warm is retried by the
/// first `say`.
#[derive(Clone)]
pub struct VoiceService {
    loader: Loader,
    engine: Arc<tokio::sync::Mutex<Option<Arc<dyn Engine>>>>,
    settings: VoiceSettings,
    sink: Arc<dyn AudioSink>,
    notes: Arc<dyn NoteDispatch>,
    seats: Arc<Mutex<HashMap<SessionSlot, Seat>>>,
}

struct Seat {
    listeners: BTreeSet<u64>,
    queue: mpsc::UnboundedSender<Job>,
    /// The listener count the render task reads, so it stops between
    /// sentences the moment the last one leaves rather than draining a
    /// queue nobody will hear.
    live: Arc<AtomicUsize>,
    /// The session has been told the user is listening and not yet told they
    /// stopped. A pause keeps it true, so a seat switch does not toggle the
    /// agent; an explicit off clears it.
    noted: bool,
}

struct Job {
    text: String,
    voice: Option<String>,
    engine: Arc<dyn Engine>,
    first: oneshot::Sender<Result<(), SayError>>,
}

impl VoiceService {
    pub fn new(
        loader: Loader,
        settings: VoiceSettings,
        sink: Arc<dyn AudioSink>,
        notes: Arc<dyn NoteDispatch>,
    ) -> Self {
        Self {
            loader,
            engine: Arc::new(tokio::sync::Mutex::new(None)),
            settings,
            sink,
            notes,
            seats: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Queue one utterance for `seat`. Answers once the first audio is
    /// rendered, so a named engine failure reaches the caller rather than
    /// disappearing into a playback queue.
    pub async fn say(&self, seat: &SessionSlot, text: String) -> Result<(), SayError> {
        if !self.settings.enabled {
            return Err(SayError::Disabled);
        }
        // Refuse before the load, so a seat nobody hears never pays it.
        self.listening_queue(seat)?;
        forge_tts::within_bound(&text, self.settings.max_utterance_seconds)
            .map_err(|error| SayError::TooLong(error.to_string()))?;

        let engine = self.engine().await?;
        // The listener can leave while the engine loads; ask again so the
        // say answers the empty seat rather than blaming the engine.
        let queue = self.listening_queue(seat)?;
        let (first, outcome) = oneshot::channel();
        let voice = self.settings.voice.clone();
        queue.send(Job { text, voice, engine, first }).map_err(|_| SayError::NotReady)?;
        outcome.await.map_err(|_| SayError::NotReady)?
    }

    /// The queue of a seat that still has a listener. A `say` reads it again
    /// after a load, because the seat can empty while the engine loads.
    fn listening_queue(&self, seat: &SessionSlot) -> Result<mpsc::UnboundedSender<Job>, SayError> {
        let seats = self.seats.lock().map_err(|_| SayError::NotReady)?;
        match seats.get(seat) {
            Some(state) if !state.listeners.is_empty() => Ok(state.queue.clone()),
            _ => Err(SayError::NoListener),
        }
    }

    /// Turn one client's voice on or off for `seat`. The session is told on
    /// the first client in, and on the last client out only when the reader
    /// turned it off themselves: a move to another seat pauses the seat
    /// without toggling the agent.
    pub fn set_listening(&self, seat: &SessionSlot, client: u64, on: bool, explicit: bool) {
        let note = {
            let Ok(mut seats) = self.seats.lock() else {
                return;
            };
            if on {
                if let Some(state) = seats.get_mut(seat) {
                    let first = state.listeners.is_empty();
                    state.listeners.insert(client);
                    if first {
                        // The previous queue task stopped when the last
                        // listener left; a return gets a fresh one.
                        let live = Arc::new(AtomicUsize::new(1));
                        state.queue = self.spawn_queue(seat, Arc::clone(&live));
                        state.live = live;
                    } else {
                        state.live.fetch_add(1, Ordering::SeqCst);
                    }
                    if first && !state.noted {
                        state.noted = true;
                        Some(LISTENING_NOTE)
                    } else {
                        None
                    }
                } else {
                    let live = Arc::new(AtomicUsize::new(1));
                    let queue = self.spawn_queue(seat, Arc::clone(&live));
                    seats.insert(
                        seat.clone(),
                        Seat { listeners: BTreeSet::from([client]), queue, live, noted: true },
                    );
                    Some(LISTENING_NOTE)
                }
            } else {
                let Some(state) = seats.get_mut(seat) else {
                    return;
                };
                if !state.listeners.remove(&client) {
                    return;
                }
                if state.listeners.is_empty() {
                    state.live.store(0, Ordering::SeqCst);
                    if explicit {
                        state.noted = false;
                        seats.remove(seat);
                        Some(NOT_LISTENING_NOTE)
                    } else {
                        // A pause: the seat keeps its note, so a return does
                        // not tell the agent it came back.
                        None
                    }
                } else {
                    state.live.fetch_sub(1, Ordering::SeqCst);
                    None
                }
            }
        };
        if let Some(text) = note {
            self.notes.note(seat, text);
        }
    }

    pub fn listeners(&self, seat: &SessionSlot) -> usize {
        self.seats
            .lock()
            .ok()
            .and_then(|seats| seats.get(seat).map(|state| state.listeners.len()))
            .unwrap_or(0)
    }

    /// A connection has gone: take it off every seat it was listening to,
    /// and answer the seats whose count changed. A socket that dies says no
    /// goodbye, so this teardown is what lowers the count.
    pub fn release(&self, client: u64) -> Vec<SessionSlot> {
        let (changed, emptied) = {
            let Ok(mut seats) = self.seats.lock() else {
                return Vec::new();
            };
            let mut changed = Vec::new();
            let mut emptied = Vec::new();
            for (seat, state) in seats.iter_mut() {
                if !state.listeners.remove(&client) {
                    continue;
                }
                changed.push(seat.clone());
                if state.listeners.is_empty() {
                    state.live.store(0, Ordering::SeqCst);
                    emptied.push(seat.clone());
                } else {
                    state.live.fetch_sub(1, Ordering::SeqCst);
                }
            }
            for seat in &emptied {
                seats.remove(seat);
            }
            (changed, emptied)
        };
        for seat in &emptied {
            self.notes.note(seat, NOT_LISTENING_NOTE);
        }
        changed
    }

    /// Whether `[tts] enabled` is set. A disabled service still advertises
    /// `voice__say` and refuses every `say` with `speech is off`.
    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }

    /// The seat's occupant changed under a listening client: tell the new
    /// session it is heard, because the note fires on the listener set's
    /// transitions and a `/new` or `/resume` leaves that set alone.
    pub fn occupant_changed(&self, seat: &SessionSlot) {
        let listening = self
            .seats
            .lock()
            .ok()
            .and_then(|seats| seats.get(seat).map(|state| !state.listeners.is_empty()))
            .unwrap_or(false);
        if listening {
            self.notes.note(seat, LISTENING_NOTE);
        }
    }

    /// Load the engine ahead of the first `say`. A failed load leaves the
    /// slot empty, so the first `say` retries it.
    pub(crate) async fn warm(&self) -> Result<(), SayError> {
        self.engine().await.map(|_held| ())
    }

    /// The engine, loading it on the first caller. The mutex is held across
    /// the load, so a second `say` waits for it instead of racing it.
    async fn engine(&self) -> Result<Arc<dyn Engine>, SayError> {
        let mut slot = self.engine.lock().await;
        if let Some(engine) = slot.as_ref() {
            return Ok(Arc::clone(engine));
        }
        let loader = Arc::clone(&self.loader);
        let result = tokio::task::spawn_blocking(move || loader())
            .await
            .map_err(|error| SayError::Engine(error.to_string()))?;
        let engine = result.map_err(SayError::Engine)?;
        *slot = Some(Arc::clone(&engine));
        Ok(engine)
    }

    /// The seat's render loop. It stops the moment the last listener leaves,
    /// so a queued utterance is not rendered into a seat nobody hears.
    fn spawn_queue(
        &self,
        seat: &SessionSlot,
        live: Arc<AtomicUsize>,
    ) -> mpsc::UnboundedSender<Job> {
        let (queue, mut jobs) = mpsc::unbounded_channel::<Job>();
        let sink = Arc::clone(&self.sink);
        let seat = seat.clone();
        tokio::spawn(async move {
            let mut seq = 0_u32;
            while live.load(Ordering::SeqCst) > 0 {
                let Some(job) = jobs.recv().await else {
                    break;
                };
                if live.load(Ordering::SeqCst) == 0 {
                    break;
                }
                seq = render(job, &seat, sink.as_ref(), &live, seq).await;
            }
        });
        queue
    }
}

impl crate::Workspace {
    /// The voice service, built on first use - the boot prewarm is the first
    /// caller when `[tts]` is on. Its sink and note dispatch hold a
    /// `Weak<Workspace>`, which is why this waits for an `Arc<Self>` rather
    /// than being built with the rest of the value.
    pub(crate) fn voice_service(self: &Arc<Self>) -> Arc<VoiceService> {
        self.voice
            .get_or_init(|| {
                let weak = Arc::downgrade(self);
                let loader: Loader = Arc::new(move || {
                    let workspace =
                        weak.upgrade().ok_or_else(|| "the workspace is gone".to_owned())?;
                    workspace.load_speaking_engine()
                });
                Arc::new(self.build_voice_service(loader))
            })
            .clone()
    }

    /// Load the speaking engine for the active variant.
    ///
    /// The configured voice is checked against the installed set before the
    /// model loads, so a bad id is refused by name at warm rather than
    /// silently replaced by the engine's own single-voice fallback.
    fn load_speaking_engine(&self) -> Result<Arc<dyn Engine>, String> {
        let files = self
            .speaking_files()
            .ok_or_else(|| "the speaking model is not installed; it installs at boot".to_owned())?;
        let installed = files.installed_voices().map_err(|error| error.to_string())?;
        forge_tts::select_voice(self.config_arc().tts.voice.as_deref(), &installed)
            .map_err(|error| error.to_string())?;
        let engine = forge_tts::KokoroTts::load(&files).map_err(|error| error.to_string())?;
        Ok(Arc::new(engine) as Arc<dyn Engine>)
    }

    /// Install the active speaking model when it is missing, then load the
    /// engine beside boot, so the first `say` pays neither the download nor
    /// the load. One task per forge run, spawned rather than awaited; a
    /// failed install or load leaves the slot empty, which the first `say`
    /// fills.
    ///
    /// The slot is only ever filled, never emptied: a loaded engine is never
    /// taken away, and a `say` that arrives while this load is still running
    /// waits on the same lock rather than answering [`SayError::NotReady`].
    pub fn start_voice_prewarm(self: &Arc<Self>) {
        // The wave-asked signal, kept before the gate: it is what a test
        // reads on a fixture with `[tts]` off. The dispatch has its own
        // guard, which only stops a second load of the same engine.
        self.voice_prewarm_started.store(true, Ordering::Release);
        let settings = self.config_arc().tts.clone();
        if !settings.enabled {
            return;
        }
        if self.voice_prewarm_dispatched.swap(true, Ordering::AcqRel) {
            return;
        }
        let files = self.speaking_files();
        // The active variant is missing when its install record is absent or
        // the files the engine reads are gone: the record is the install's
        // memory, but the model and its voice styles are what the engine
        // loads. Boot installs it, exactly as dictate's preflight fetches its
        // own, then warms it. An install already running owns the model, so
        // the boot leaves it to the first say.
        let variant = match files.as_ref() {
            Some(files) if files.present() => None,
            _ => Some(self.speaking_variant().0.variant.to_owned()),
        };
        let model = files
            .as_ref()
            .map_or_else(|| "unresolved".to_owned(), |files| files.model.display().to_string());
        let dir = settings
            .models_dir()
            .map_or_else(|| "unresolved".to_owned(), |dir| dir.display().to_string());
        let service = self.voice_service();
        let started = std::time::Instant::now();
        let span = tracing::info_span!("voice_prewarm");
        tracing::info!(
            event_name = "voice_prewarm_starting",
            models_dir = %dir,
            model = %model,
            "loading the speaking engine"
        );
        let this = Arc::clone(self);
        tokio::spawn(
            async move {
                let mut model = model;
                if let Some(variant) = variant {
                    match this.begin_install(&variant) {
                        Ok(()) => {
                            tracing::info!(
                                event_name = "voice_prewarm_install_starting",
                                variant = %variant,
                                "the active speaking model is missing; installing it at boot"
                            );
                            Arc::clone(&this).run_install(variant.clone()).await;
                            let install = this.dictate_install.lock().clone();
                            this.push_models();
                            if let crate::install::InstallState::Failed { file, reason } = install {
                                tracing::warn!(
                                    event_name = "voice_prewarm_install_failed",
                                    variant = %variant,
                                    %file,
                                    %reason,
                                    "the speaking model install failed at boot"
                                );
                                // A failed install leaves the slot empty:
                                // warming now would warn a second time for the
                                // same failure.
                                return;
                            }
                            // Re-read the path the install landed: the value
                            // captured before it read "unresolved" on a fresh
                            // boot.
                            if let Some(files) = this.speaking_files() {
                                model = files.model.display().to_string();
                            }
                        }
                        Err(crate::DispatchError::Installing) => {
                            tracing::info!(
                                event_name = "voice_prewarm_install_in_flight",
                                variant = %variant,
                                "an install is already running; the prewarm leaves it to the first say"
                            );
                            // The in-flight install owns the model; the slot
                            // stays empty so the first say fills it once the
                            // install lands.
                            return;
                        }
                        Err(crate::DispatchError::VoiceOff { .. }) => {
                            // The role was switched off between the gate and
                            // the spawn; there is nothing to install.
                            return;
                        }
                        Err(error) => {
                            tracing::warn!(
                                event_name = "voice_prewarm_install_refused",
                                variant = %variant,
                                failure = %error,
                                "the boot could not start the speaking model install"
                            );
                            return;
                        }
                    }
                }
                match service.warm().await {
                    Ok(()) => tracing::info!(
                        event_name = "voice_prewarm_ready",
                        elapsed_ms = started.elapsed().as_millis(),
                        model = %model,
                        "the speaking engine is resident; a say pays no load"
                    ),
                    Err(error) => tracing::warn!(
                        event_name = "voice_prewarm_failed",
                        model = %model,
                        failure = %error,
                        "the speaking engine did not load; the first say will retry"
                    ),
                }
            }
            .instrument(span),
        );
    }

    /// Whether speech is on, as the running system answers it: the built
    /// service's own flag when it exists, else the config that would build
    /// one. A save marked restart cannot move one side without the other.
    pub(crate) fn voice_enabled(&self) -> bool {
        self.voice.get().map_or_else(|| self.config_arc().tts.enabled, |service| service.enabled())
    }

    /// The clients with voice on for `seat`. Zero before the service has
    /// been built, which is the truth: nobody could have toggled it yet.
    pub fn voice_listeners(&self, seat: &SessionSlot) -> usize {
        self.voice.get().map_or(0, |service| service.listeners(seat))
    }

    /// The seat's occupant changed under a listening client: tell the new
    /// session it is heard. A no-op before the service exists, because
    /// nobody could have toggled voice on.
    pub fn voice_occupant_changed(&self, seat: &SessionSlot) {
        if let Some(service) = self.voice.get() {
            service.occupant_changed(seat);
        }
    }

    /// A connection has left: take it off every seat it was listening to and
    /// tell each seat's subscribers the count it left behind.
    pub fn voice_release(&self, client: u64) -> Vec<SessionSlot> {
        let Some(service) = self.voice.get() else {
            return Vec::new();
        };
        let changed = service.release(client);
        for seat in &changed {
            let listeners = u32::try_from(service.listeners(seat)).unwrap_or(u32::MAX);
            let _ = self
                .update_sender()
                .send(crate::SessionUpdate::VoiceModeState { key: seat.clone(), listeners });
        }
        changed
    }

    /// Put an already-built engine behind the service, so a test can drive a
    /// render without loading a model.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn install_voice_engine_for_test(self: &Arc<Self>, engine: Arc<dyn Engine>) {
        self.install_voice_engine_loader_for_test(move || Ok(Arc::clone(&engine)));
    }

    /// Put a custom loader behind the service, so a test can pin when the
    /// load runs against the install's own state.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn install_voice_engine_loader_for_test(
        self: &Arc<Self>,
        load: impl Fn() -> Result<Arc<dyn Engine>, String> + Send + Sync + 'static,
    ) {
        let loader: Loader = Arc::new(load);
        let _ = self.voice.set(Arc::new(self.build_voice_service(loader)));
    }

    /// Speak one utterance the way `voice__say` does, so a cross-crate test
    /// can drive a render without an agent calling the tool.
    #[cfg(any(test, feature = "test-helpers"))]
    pub async fn voice_say_for_test(
        self: &Arc<Self>,
        seat: &SessionSlot,
        text: String,
    ) -> Result<(), SayError> {
        self.voice_service().say(seat, text).await
    }

    fn build_voice_service(self: &Arc<Self>, loader: Loader) -> VoiceService {
        let config = self.config_arc();
        let settings = VoiceSettings {
            enabled: config.tts.enabled,
            max_utterance_seconds: config.tts.max_utterance_seconds,
            voice: config.tts.voice.clone(),
        };
        VoiceService::new(
            loader,
            settings,
            Arc::new(WorkspaceSink { workspace: Arc::downgrade(self) }),
            Arc::new(WorkspaceNotes { workspace: Arc::downgrade(self) }),
        )
    }
}

/// The sink a real workspace hands the service: every rendered clip crosses
/// the update stream to the clients subscribed to the seat.
struct WorkspaceSink {
    workspace: std::sync::Weak<crate::Workspace>,
}

impl AudioSink for WorkspaceSink {
    fn push(&self, seat: &SessionSlot, chunk: Chunk) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        // A seat that has ended has no one to speak to, even if a stale
        // listener remains.
        if workspace.domain_session_for(seat).is_none() {
            return;
        }
        let _ = workspace.update_sender().send(crate::SessionUpdate::VoiceAudio {
            key: seat.clone(),
            seq: chunk.seq,
            sample_rate: chunk.sample_rate,
            pcm: chunk.pcm,
        });
    }
}

/// The note dispatch a real workspace hands the service: the listener note
/// enters the seat as a forge prompt, drawn as its own row.
struct WorkspaceNotes {
    workspace: std::sync::Weak<crate::Workspace>,
}

impl NoteDispatch for WorkspaceNotes {
    fn note(&self, seat: &SessionSlot, text: &str) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let uuid = forge_sdk::request_id::next_prompt_id();
        let prose = note_envelope(text);
        if let Err(error) = workspace.dispatch_workspace_prompt_under(
            seat,
            prose.clone(),
            crate::PromptSource::Forge,
            &uuid,
        ) {
            tracing::warn!(
                event_name = "voice_note_not_delivered",
                seat = %seat.display(),
                %error,
                "the listener note did not reach the seat; the agent will not know it is heard"
            );
            return;
        }
        // The CLI does not echo a prompt, so this display row is what the
        // reader's page draws: the same forged turn a delivery carries.
        let mut row = Message::display_only_user(prose, uuid);
        row.stamp_if_absent(&crate::install::rfc3339_now());
        let _ = workspace.update_sender().send(crate::SessionUpdate::ChatAppended {
            key: seat.clone(),
            msg: row,
            source: Some(crate::PromptSource::Forge),
        });
    }
}

async fn render(
    job: Job,
    seat: &SessionSlot,
    sink: &dyn AudioSink,
    live: &AtomicUsize,
    mut seq: u32,
) -> u32 {
    let Job { text, voice, engine, first } = job;
    let mut first = Some(first);
    for sentence in forge_tts::sentences(&text) {
        if live.load(Ordering::SeqCst) == 0 {
            return seq;
        }
        let mut chunks = engine.speak(SpeakRequest { text: sentence, voice: voice.clone() });
        while let Some(result) = chunks.recv().await {
            if live.load(Ordering::SeqCst) == 0 {
                return seq;
            }
            match result {
                Ok(chunk) => {
                    if let Some(sender) = first.take() {
                        let _ = sender.send(Ok(()));
                    }
                    sink.push(seat, Chunk { seq, ..chunk });
                    seq = seq.wrapping_add(1);
                }
                Err(error) => {
                    tracing::warn!(
                        event_name = "voice_render_failed",
                        slot = %seat.display(),
                        %error,
                        "a sentence did not render; the rest of the utterance is dropped"
                    );
                    if let Some(sender) = first.take() {
                        let _ = sender.send(Err(SayError::Engine(error.to_string())));
                    }
                    return seq;
                }
            }
        }
    }
    if let Some(sender) = first {
        let _ = sender.send(Ok(()));
    }
    seq
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use forge_primitives::SessionSlot;
    use forge_tts::{Chunk, Engine, Error, SpeakRequest};
    use tokio::sync::mpsc;

    use super::{
        AudioSink, LISTENING_NOTE, NOT_LISTENING_NOTE, NoteDispatch, SayError, VoiceService,
        VoiceSettings, note_envelope,
    };

    fn seat() -> SessionSlot {
        SessionSlot::new("Org", "project", "orchestrator")
    }

    struct RecordingSink {
        chunks: Mutex<Vec<(SessionSlot, Chunk)>>,
    }

    impl AudioSink for RecordingSink {
        fn push(&self, seat: &SessionSlot, chunk: Chunk) {
            self.chunks.lock().expect("unpoisoned").push((seat.clone(), chunk));
        }
    }

    struct RecordingNotes {
        said: Mutex<Vec<String>>,
    }

    impl NoteDispatch for RecordingNotes {
        fn note(&self, _seat: &SessionSlot, text: &str) {
            self.said.lock().expect("unpoisoned").push(text.to_owned());
        }
    }

    /// Records each request and answers one chunk, so a sink's order is the
    /// engine's order. The voice each request named is recorded too, so a test
    /// can say which press was rendered.
    struct StubEngine {
        requests: Arc<Mutex<Vec<String>>>,
        voices: Arc<Mutex<Vec<Option<String>>>>,
        gate: Option<Arc<tokio::sync::Semaphore>>,
    }

    impl StubEngine {
        fn new(requests: Arc<Mutex<Vec<String>>>) -> Self {
            Self { requests, voices: Arc::new(Mutex::new(Vec::new())), gate: None }
        }
    }

    impl Engine for StubEngine {
        fn speak(&self, request: SpeakRequest) -> mpsc::Receiver<Result<Chunk, Error>> {
            self.requests.lock().expect("unpoisoned").push(request.text);
            self.voices.lock().expect("unpoisoned").push(request.voice);
            let (sender, receiver) = mpsc::channel(2);
            let permit = self.gate.as_ref().map(|gate| gate.clone().acquire_owned());
            tokio::spawn(async move {
                if let Some(permit) = permit {
                    drop(permit.await);
                }
                let _ = sender
                    .send(Ok(Chunk { seq: 0, sample_rate: 24_000, pcm: vec![1, 2, 3] }))
                    .await;
            });
            receiver
        }
    }

    struct Fixture {
        service: VoiceService,
        sink: Arc<RecordingSink>,
        notes: Arc<RecordingNotes>,
        requests: Arc<Mutex<Vec<String>>>,
        loads: Arc<AtomicUsize>,
    }

    fn service_with(engine: impl Fn() -> StubEngine + Send + Sync + 'static) -> Fixture {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) });
        let notes = Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) });
        let loads = Arc::new(AtomicUsize::new(0));
        let factory = Arc::new(engine);
        let loader = {
            let factory = Arc::clone(&factory);
            let requests = Arc::clone(&requests);
            let loads = Arc::clone(&loads);
            move || {
                loads.fetch_add(1, Ordering::SeqCst);
                let mut engine = factory();
                engine.requests = Arc::clone(&requests);
                Ok(Arc::new(engine) as Arc<dyn Engine>)
            }
        };
        Fixture {
            service: VoiceService::new(
                Arc::new(loader),
                VoiceSettings::default(),
                Arc::clone(&sink) as Arc<dyn AudioSink>,
                Arc::clone(&notes) as Arc<dyn NoteDispatch>,
            ),
            sink,
            notes,
            requests,
            loads,
        }
    }

    async fn wait_for(chunks: &Arc<RecordingSink>, expected: usize) {
        for _ in 0..200 {
            if chunks.chunks.lock().expect("unpoisoned").len() >= expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the sink saw fewer than {expected} chunks");
    }

    #[tokio::test]
    async fn a_say_with_no_listener_is_refused_without_touching_the_engine() {
        let fixture = service_with(|| StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        let outcome = fixture.service.say(&seat(), "Hello.".to_owned()).await;
        assert_eq!(outcome, Err(SayError::NoListener));
        assert!(fixture.requests.lock().expect("unpoisoned").is_empty(), "the engine is untouched");
        assert_eq!(fixture.loads.load(Ordering::SeqCst), 0, "the 2.3 GB model is never loaded");
    }

    #[tokio::test]
    async fn a_disabled_service_refuses_a_say() {
        let fixture = service_with(|| StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        let service = VoiceService::new(
            Arc::new(|| Err("no model loads in this test".to_owned())),
            VoiceSettings { enabled: false, ..VoiceSettings::default() },
            Arc::clone(&fixture.sink) as Arc<dyn AudioSink>,
            Arc::clone(&fixture.notes) as Arc<dyn NoteDispatch>,
        );
        service.set_listening(&seat(), 1, true, false);
        assert_eq!(service.say(&seat(), "Hello.".to_owned()).await, Err(SayError::Disabled));
    }

    #[tokio::test]
    async fn a_chunk_error_reaches_the_caller() {
        struct Failing;
        impl Engine for Failing {
            fn speak(&self, _request: SpeakRequest) -> mpsc::Receiver<Result<Chunk, Error>> {
                let (sender, receiver) = mpsc::channel(1);
                tokio::spawn(async move {
                    let _ = sender.send(Err(Error::Render("the render died".to_owned()))).await;
                });
                receiver
            }
        }
        let sink = Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) });
        let notes = Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) });
        let service = VoiceService::new(
            Arc::new(|| Ok(Arc::new(Failing) as Arc<dyn Engine>)),
            VoiceSettings::default(),
            Arc::clone(&sink) as Arc<dyn AudioSink>,
            Arc::clone(&notes) as Arc<dyn NoteDispatch>,
        );
        service.set_listening(&seat(), 1, true, false);
        let outcome = service.say(&seat(), "Hello.".to_owned()).await;
        assert!(
            matches!(&outcome, Err(SayError::Engine(reason)) if reason.contains("the render died")),
            "the caller hears the engine's own failure, got: {outcome:?}",
        );
    }

    #[tokio::test]
    async fn the_queue_stops_when_the_last_listener_leaves() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) });
        let notes = Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) });
        let engine = {
            let mut engine = StubEngine::new(Arc::clone(&requests));
            engine.gate = Some(Arc::clone(&gate));
            Arc::new(engine) as Arc<dyn Engine>
        };
        let service = VoiceService::new(
            Arc::new(move || Ok(Arc::clone(&engine))),
            VoiceSettings::default(),
            Arc::clone(&sink) as Arc<dyn AudioSink>,
            Arc::clone(&notes) as Arc<dyn NoteDispatch>,
        );
        service.set_listening(&seat(), 1, true, false);
        let first = tokio::spawn({
            let service = service.clone();
            async move { service.say(&seat(), "One.".to_owned()).await }
        });
        let second = tokio::spawn({
            let service = service.clone();
            async move { service.say(&seat(), "Two.".to_owned()).await }
        });
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(requests.lock().expect("unpoisoned").clone(), vec!["One.".to_owned()]);

        // The last listener leaves while the first render is held: the
        // queued utterance must not render into a seat nobody hears.
        service.set_listening(&seat(), 1, false, false);
        gate.add_permits(2);
        let _ = first.await.expect("joined");
        let _ = second.await.expect("joined");
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            requests.lock().expect("unpoisoned").clone(),
            vec!["One.".to_owned()],
            "the queued utterance never starts",
        );
        assert!(sink.chunks.lock().expect("unpoisoned").is_empty(), "nothing reaches the sink");
    }

    #[tokio::test]
    async fn an_occupant_change_tells_the_new_session_it_is_heard() {
        let fixture = service_with(|| StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        fixture.service.set_listening(&seat(), 1, true, false);
        fixture.service.occupant_changed(&seat());
        assert_eq!(
            fixture.notes.said.lock().expect("unpoisoned").clone(),
            vec![LISTENING_NOTE.to_owned(), LISTENING_NOTE.to_owned()],
            "the new occupant is told again",
        );
    }

    #[tokio::test]
    async fn two_sentences_reach_the_sink_in_order() {
        let fixture = service_with(|| StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        fixture.service.set_listening(&seat(), 1, true, false);
        fixture.service.say(&seat(), "One. Two.".to_owned()).await.expect("queued");
        wait_for(&fixture.sink, 2).await;
        let requests = fixture.requests.lock().expect("unpoisoned").clone();
        assert_eq!(requests, vec!["One.".to_owned(), "Two.".to_owned()]);
        let seqs: Vec<u32> = fixture
            .sink
            .chunks
            .lock()
            .expect("unpoisoned")
            .iter()
            .map(|(_, chunk)| chunk.seq)
            .collect();
        assert_eq!(seqs, vec![0, 1], "the sink hears the sentences in render order");
    }

    #[tokio::test]
    async fn an_utterance_past_the_bound_is_refused_by_name() {
        let fixture = service_with(|| StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        fixture.service.set_listening(&seat(), 1, true, false);
        let long = "word ".repeat(2_000);
        let outcome = fixture.service.say(&seat(), long).await;
        assert!(
            matches!(outcome, Err(SayError::TooLong(message)) if message.contains("max_utterance_seconds"))
        );
    }

    #[tokio::test]
    async fn the_listener_note_is_injected_once_for_the_first_client_and_withdrawn_for_the_last() {
        let fixture = service_with(|| StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        let said = |fixture: &Fixture| fixture.notes.said.lock().expect("unpoisoned").clone();

        fixture.service.set_listening(&seat(), 1, true, false);
        assert_eq!(said(&fixture), vec![LISTENING_NOTE.to_owned()]);
        fixture.service.set_listening(&seat(), 2, true, false);
        assert_eq!(
            said(&fixture),
            vec![LISTENING_NOTE.to_owned()],
            "the second client says nothing"
        );
        fixture.service.set_listening(&seat(), 1, false, false);
        assert_eq!(said(&fixture).len(), 1, "one client is still listening");
        fixture.service.set_listening(&seat(), 2, false, true);
        assert_eq!(said(&fixture), vec![LISTENING_NOTE.to_owned(), NOT_LISTENING_NOTE.to_owned()],);
        assert_eq!(fixture.service.listeners(&seat()), 0);
    }

    #[test]
    fn a_note_rides_the_envelope_a_view_draws_as_information() {
        assert_eq!(
            note_envelope(LISTENING_NOTE),
            format!("[Voice]\n\n{LISTENING_NOTE}"),
            "the note is information for the reader and a message for the agent",
        );
        assert_eq!(
            note_envelope(NOT_LISTENING_NOTE),
            format!("[Voice]\n\n{NOT_LISTENING_NOTE}"),
            "the withdrawal rides the same envelope",
        );
    }

    #[test]
    fn the_listening_note_carries_the_conversational_register() {
        assert!(
            LISTENING_NOTE
                .contains("Speak what they should hear as you would say it in a live conversation"),
            "the note names the register",
        );
        assert!(
            LISTENING_NOTE.contains("send each message's substance through voice__say"),
            "the note names the tool that makes it heard",
        );
        assert!(
            LISTENING_NOTE
                .contains("keeping the spoken form simpler and shorter so it lands by ear"),
            "the spoken form is shorter than the page",
        );
        assert!(
            LISTENING_NOTE.contains("A reply that is only written is one they will not hear"),
            "a written-only reply is not heard",
        );
        assert!(
            LISTENING_NOTE.contains("When the stop note arrives, you may stop speaking."),
            "the note releases the agent when listening stops",
        );
    }

    #[test]
    fn the_stop_note_keeps_its_title_and_releases_the_agent() {
        assert_eq!(
            NOT_LISTENING_NOTE,
            "The user has stopped listening to this seat.\n\nYou may stop speaking.",
            "the reader's row is titled by its first line and the agent is released",
        );
    }

    /// The boot prewarm's failure is not terminal: it leaves the slot empty,
    /// and the first `say` loads again.
    #[tokio::test]
    async fn a_failed_warm_is_retried_by_the_first_say() {
        let loads = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let service = VoiceService::new(
            {
                let loads = Arc::clone(&loads);
                let requests = Arc::clone(&requests);
                Arc::new(move || {
                    if loads.fetch_add(1, Ordering::SeqCst) == 0 {
                        return Err("the first load failed".to_owned());
                    }
                    Ok(Arc::new(StubEngine::new(Arc::clone(&requests))) as Arc<dyn Engine>)
                })
            },
            VoiceSettings::default(),
            Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) }),
            Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) }),
        );

        let warm = service.warm().await;
        assert!(
            matches!(&warm, Err(SayError::Engine(reason)) if reason.contains("the first load failed")),
            "the prewarm's own failure names the load, got: {warm:?}",
        );

        service.set_listening(&seat(), 1, true, false);
        assert_eq!(
            service.say(&seat(), "Hello.".to_owned()).await,
            Ok(()),
            "the first say retries the failed load",
        );
        assert_eq!(
            loads.load(Ordering::SeqCst),
            2,
            "the load ran twice: the failed warm, then the say",
        );
    }

    #[tokio::test]
    async fn a_paused_last_listener_says_nothing() {
        let fixture = service_with(|| StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        let said = |fixture: &Fixture| fixture.notes.said.lock().expect("unpoisoned").clone();

        fixture.service.set_listening(&seat(), 1, true, false);
        assert_eq!(said(&fixture), vec![LISTENING_NOTE.to_owned()]);

        // A seat change is a pause, not a goodbye: the last listener leaves
        // without an explicit off, so the agent is not told the user stopped.
        fixture.service.set_listening(&seat(), 1, false, false);
        assert_eq!(said(&fixture), vec![LISTENING_NOTE.to_owned()], "a pause fires no note");
        assert_eq!(fixture.service.listeners(&seat()), 0);

        // The note survives the pause, so a return does not tell the agent
        // it came back.
        fixture.service.set_listening(&seat(), 1, true, false);
        assert_eq!(
            said(&fixture),
            vec![LISTENING_NOTE.to_owned()],
            "a return after a pause says nothing",
        );
    }

    #[tokio::test]
    async fn a_dropped_connection_leaves_every_seat_it_listened_to() {
        let fixture = service_with(|| StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        let first = seat();
        let second = SessionSlot::new("Org", "project", "thread");
        fixture.service.set_listening(&first, 1, true, false);
        fixture.service.set_listening(&first, 2, true, false);
        fixture.service.set_listening(&second, 2, true, false);

        // A socket dies without a goodbye: the core's teardown is the only
        // thing that can take its listener off, and it must leave every seat
        // the connection was on, not just the first one it finds.
        let changed = fixture.service.release(2);
        assert_eq!(changed.len(), 2, "both seats' counts moved");
        assert!(changed.contains(&first) && changed.contains(&second), "got: {changed:?}");
        assert_eq!(fixture.service.listeners(&first), 1);
        assert_eq!(fixture.service.listeners(&second), 0);
        assert_eq!(
            fixture.notes.said.lock().expect("unpoisoned").len(),
            3,
            "two listening notes and one withdrawal: the first seat still has a listener",
        );
        assert_eq!(
            fixture.notes.said.lock().expect("unpoisoned").last().map(String::as_str),
            Some(NOT_LISTENING_NOTE),
        );

        fixture.service.release(1);
        assert_eq!(fixture.service.listeners(&first), 0);
        assert_eq!(
            fixture.notes.said.lock().expect("unpoisoned").last().map(String::as_str),
            Some(NOT_LISTENING_NOTE),
        );
        assert!(fixture.service.release(1).is_empty(), "a second release changes nothing");
    }

    #[tokio::test]
    async fn a_second_say_queues_behind_the_first() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) });
        let notes = Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) });
        let engine = {
            let mut engine = StubEngine::new(Arc::clone(&requests));
            engine.gate = Some(Arc::clone(&gate));
            Arc::new(engine) as Arc<dyn Engine>
        };
        let service = VoiceService::new(
            Arc::new(move || Ok(Arc::clone(&engine))),
            VoiceSettings::default(),
            Arc::clone(&sink) as Arc<dyn AudioSink>,
            Arc::clone(&notes) as Arc<dyn NoteDispatch>,
        );
        service.set_listening(&seat(), 1, true, false);

        let first = tokio::spawn({
            let service = service.clone();
            async move { service.say(&seat(), "One.".to_owned()).await }
        });
        let second = tokio::spawn({
            let service = service.clone();
            async move { service.say(&seat(), "Two.".to_owned()).await }
        });
        // Let both reach the seat's queue while the first render is held.
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            requests.lock().expect("unpoisoned").clone(),
            vec!["One.".to_owned()],
            "the second utterance has not started while the first renders",
        );

        gate.add_permits(2);
        first.await.expect("joined").expect("queued");
        second.await.expect("joined").expect("queued");
        wait_for(&sink, 2).await;
        assert_eq!(
            requests.lock().expect("unpoisoned").clone(),
            vec!["One.".to_owned(), "Two.".to_owned()],
        );
    }

    /// The engine is one instance for the process's life: the last listener
    /// leaving stops the queue, not the engine. The clock is advanced past
    /// the old idle window, which is the change that would take it.
    #[tokio::test(start_paused = true)]
    async fn the_engine_stays_loaded_after_the_last_listener_leaves() {
        struct Dropped(Arc<AtomicUsize>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        struct WarmEngine {
            _dropped: Dropped,
        }
        impl Engine for WarmEngine {
            fn speak(&self, _request: SpeakRequest) -> mpsc::Receiver<Result<Chunk, Error>> {
                let (sender, receiver) = mpsc::channel(1);
                tokio::spawn(async move {
                    let _ =
                        sender.send(Ok(Chunk { seq: 0, sample_rate: 24_000, pcm: vec![1] })).await;
                });
                receiver
            }
        }

        let loads = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let service = VoiceService::new(
            {
                let loads = Arc::clone(&loads);
                let drops = Arc::clone(&drops);
                Arc::new(move || {
                    loads.fetch_add(1, Ordering::SeqCst);
                    Ok(Arc::new(WarmEngine { _dropped: Dropped(Arc::clone(&drops)) })
                        as Arc<dyn Engine>)
                })
            },
            VoiceSettings::default(),
            Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) }),
            Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) }),
        );
        service.set_listening(&seat(), 1, true, false);
        service.say(&seat(), "One.".to_owned()).await.expect("rendered");
        assert_eq!(loads.load(Ordering::SeqCst), 1, "premise: the engine loaded");

        service.set_listening(&seat(), 1, false, true);
        // Let a release task reach its sleep before the clock jumps, or it
        // registers its deadline after the jump and the mutation survives.
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(10 * 60)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(drops.load(Ordering::SeqCst), 0, "the engine outlives the last listener");
        assert!(
            service.engine.lock().await.is_some(),
            "the parked engine stays in the slot after the seat empties",
        );

        service.set_listening(&seat(), 1, true, false);
        service.say(&seat(), "Two.".to_owned()).await.expect("rendered");
        assert_eq!(loads.load(Ordering::SeqCst), 1, "the next say reuses the parked engine");
    }

    /// A Hub stand-in for the boot prewarm: the revision, the listing and
    /// the download, answered without the network. The install's own digest
    /// check runs in the real client, so a stub's download writes its bytes
    /// and skips the check; the listing carries the compiled variant's own
    /// model, which is what the release check compares.
    struct StubHub {
        revision: Result<String, String>,
        blobs: Result<Vec<crate::hub::HubBlob>, String>,
        downloads: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::hub::HubPort for StubHub {
        async fn revision(&self, _repo: &str) -> Result<String, String> {
            self.revision.clone()
        }

        async fn blobs(
            &self,
            _repo: &str,
            _revision: &str,
        ) -> Result<Vec<crate::hub::HubBlob>, String> {
            self.blobs.clone()
        }

        async fn download(
            &self,
            _repo: &str,
            _revision: &str,
            blob: &crate::hub::HubBlob,
            dest: &std::path::Path,
            on_bytes: &mut (dyn FnMut(u64) + Send),
        ) -> Result<(), String> {
            self.downloads.lock().expect("unpoisoned").push(blob.path.clone());
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            std::fs::write(dest, b"stub").map_err(|error| error.to_string())?;
            on_bytes(4);
            Ok(())
        }
    }

    /// A Hub stand-in that answers a variant's release and blobs, so the
    /// boot's install lands and the prewarm can warm.
    fn hub_with_valid_blobs(variant: &crate::tts::SpeakingVariant) -> Arc<StubHub> {
        Arc::new(StubHub {
            revision: Ok("test-revision".to_owned()),
            blobs: Ok(vec![
                crate::hub::HubBlob {
                    path: variant.path.to_owned(),
                    size: variant.size,
                    sha256: Some(variant.sha256.to_owned()),
                },
                crate::hub::HubBlob {
                    path: "voices/af_heart.bin".to_owned(),
                    size: 4,
                    sha256: Some("stub".to_owned()),
                },
            ]),
            downloads: Mutex::new(Vec::new()),
        })
    }

    /// A Hub stand-in that answers the pinned variant's release and blobs, so
    /// the boot's install lands and the prewarm can warm.
    fn prewarm_hub_with_valid_blobs() -> Arc<StubHub> {
        hub_with_valid_blobs(&crate::tts::SpeakingVariant::pinned())
    }

    fn prewarm_workspace(
        tts_enabled: bool,
    ) -> (
        Arc<crate::Workspace>,
        tempfile::TempDir,
        tokio::sync::mpsc::UnboundedReceiver<crate::SeatUpdate>,
    ) {
        prewarm_workspace_with_hub(
            tts_enabled,
            &Arc::new(StubHub {
                revision: Err("the stub Hub is down".to_owned()),
                blobs: Err("the stub Hub is down".to_owned()),
                downloads: Mutex::new(Vec::new()),
            }),
        )
    }

    fn prewarm_workspace_with_hub(
        tts_enabled: bool,
        hub: &Arc<StubHub>,
    ) -> (
        Arc<crate::Workspace>,
        tempfile::TempDir,
        tokio::sync::mpsc::UnboundedReceiver<crate::SeatUpdate>,
    ) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = tts_enabled;
        // A stub Hub, so the prewarm's install never reaches the network and
        // never writes into the live cache. The stub's answer is the caller's;
        // the down stub is the failure the boot must survive, and the success
        // is the boot's own install.
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        let (workspace, updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        workspace.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("the store opens"),
        );
        workspace.set_test_hub_for_test(Arc::clone(hub) as Arc<dyn crate::hub::HubPort>);
        workspace.install_voice_engine_for_test(Arc::new(StubEngine::new(Arc::new(Mutex::new(
            Vec::new(),
        )))));
        (workspace, dir, updates)
    }

    /// The boot prewarm loads with `[tts]` on: the stub engine reaches the
    /// slot. Deleting the dispatch or its spawn leaves this red, which the
    /// wave-asked guard alone cannot see.
    #[tokio::test]
    async fn the_boot_prewarm_loads_the_engine_when_tts_is_on() {
        // A valid Hub, so the boot's install lands and the warm follows it;
        // the down stub would fail the install and skip the warm.
        let hub = prewarm_hub_with_valid_blobs();
        let (workspace, _dir, _updates) = prewarm_workspace_with_hub(true, &hub);
        workspace.start_voice_prewarm();
        assert!(workspace.test_voice_prewarm_started(), "the wave asked for it");

        let service = workspace.voice_service();
        for _ in 0..200 {
            if service.engine.lock().await.is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the boot prewarm did not load the engine");
    }

    /// **The boot installs the active speaking model when it is missing, and
    /// warms the engine after it.** A boot with `[tts] enabled` and no
    /// installed variant asks the Hub for the set, lands it through the same
    /// path an install runs, and only then loads the engine. Removing
    /// the boot install branch leaves this red on the Hub's own download
    /// count.
    #[tokio::test]
    async fn the_boot_installs_a_missing_active_model_and_warms_after_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        let (workspace, mut updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        workspace.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("the store opens"),
        );
        let variant = crate::tts::SpeakingVariant::pinned();
        let hub = prewarm_hub_with_valid_blobs();
        workspace.set_test_hub_for_test(Arc::clone(&hub) as Arc<dyn crate::hub::HubPort>);
        let loads = Arc::new(AtomicUsize::new(0));
        let workspace_for_loader = Arc::clone(&workspace);
        let loads_for_loader = Arc::clone(&loads);
        let engine = Arc::new(StubEngine::new(Arc::new(Mutex::new(Vec::new()))));
        workspace.install_voice_engine_loader_for_test(move || {
            // Every load attempt counts, including one that runs before the
            // install lands. The count sits above the guard so a
            // warm-before-install mutation is visible: it would fail here and
            // then run again after the install, leaving two.
            loads_for_loader.fetch_add(1, Ordering::SeqCst);
            if workspace_for_loader.speaking_files().is_none() {
                return Err("the speaking model is not installed yet".to_owned());
            }
            Ok(Arc::clone(&engine) as Arc<dyn Engine>)
        });

        workspace.start_voice_prewarm();
        assert!(workspace.test_voice_prewarm_started(), "the wave asked for it");

        let service = workspace.voice_service();
        for _ in 0..400 {
            if service.engine.lock().await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(service.engine.lock().await.is_some(), "the prewarm warmed the engine");
        assert_eq!(loads.load(Ordering::SeqCst), 1, "the loader ran once, after the install");
        assert!(
            !hub.downloads.lock().expect("unpoisoned").is_empty(),
            "the boot started the install against the Hub"
        );
        // Every progress frame names the variant's model file, never a voice
        // style: the speaking row matches the download's file against the
        // model, so a voice leg naming its own file would leave the row
        // "waiting" for the rest of the set.
        let mut named = 0;
        let mut moved = 0;
        while let Ok(update) = updates.try_recv() {
            if let crate::SessionUpdate::DictateModelsChanged { models } =
                std::sync::Arc::unwrap_or_clone(update.update)
            {
                for row in &models.in_use {
                    if row.role == crate::dictate::DictateRole::Speaking
                        && let crate::dictate::DictateModelState::Downloading { downloaded, .. } =
                            &row.state
                    {
                        assert_eq!(row.file, variant.file, "a progress frame named a voice file");
                        named += 1;
                        if *downloaded > 0 {
                            moved += 1;
                        }
                    }
                }
            }
        }
        assert!(named > 0, "no install progress frame was pushed");
        assert!(moved > 0, "no install progress frame reported bytes moved");
        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert_eq!(row.state, crate::dictate::DictateModelState::Ready);
        assert!(workspace.speaking_files().is_some(), "the installed model resolves");
    }

    /// **A speaking install the store cannot record is rolled back.** With
    /// no store open, the files the install wrote are removed and the state
    /// lands on `Failed` naming the model file, so nothing is left behind as
    /// an unrecorded model and the row names the step that stopped.
    #[tokio::test]
    async fn the_speaking_install_rolls_back_when_no_store_records_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let models_dir = dir.path().join("models");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(models_dir.to_string_lossy().into_owned());
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = crate::tts::SpeakingVariant::pinned();
        let hub = prewarm_hub_with_valid_blobs();
        workspace.set_test_hub_for_test(Arc::clone(&hub) as Arc<dyn crate::hub::HubPort>);
        workspace.begin_install(variant.variant).expect("the prelude accepts the install");

        Arc::clone(&workspace).run_install(variant.variant.to_owned()).await;

        assert!(
            !hub.downloads.lock().expect("unpoisoned").is_empty(),
            "premise: the install downloaded the set before recording it"
        );
        assert_eq!(
            *workspace.dictate_install.lock(),
            crate::install::InstallState::Failed {
                file: variant.file.to_owned(),
                reason: "the download could not be recorded".to_owned(),
            },
            "the unrecorded install names its file and the step that stopped"
        );
        assert!(
            !models_dir.join(variant.file).exists(),
            "the model file the failed install wrote was not removed"
        );
        assert!(
            !models_dir.join("voices").join("af_heart.bin").exists(),
            "the voice style the failed install wrote was not removed"
        );
    }

    /// **The boot's install tells the models read.** The install runs off
    /// the boot thread, so without the push the models read keeps drawing
    /// "waiting" until something else happens to refresh it. Deleting the
    /// boot's `push_models` leaves this red.
    #[tokio::test]
    async fn the_boot_install_pushes_the_models_read() {
        let hub = prewarm_hub_with_valid_blobs();
        let (workspace, _dir, mut updates) = prewarm_workspace_with_hub(true, &hub);
        workspace.start_voice_prewarm();

        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match updates
                    .recv()
                    .await
                    .map(|frame| std::sync::Arc::unwrap_or_clone(frame.update))
                {
                    Some(crate::SessionUpdate::DictateModelsChanged { models }) => {
                        let running = models.in_use.iter().any(|row| {
                            row.role == crate::dictate::DictateRole::Speaking
                                && matches!(
                                    row.state,
                                    crate::dictate::DictateModelState::Downloading { .. }
                                )
                        });
                        if !running {
                            break;
                        }
                    }
                    Some(_) => {}
                    None => panic!("the subscription must stay attached"),
                }
            }
        })
        .await
        .expect("the boot's install must push a settled models read");
    }

    /// **An installed variant is not installed again.** The prewarm's
    /// `speaking_files` resolves, so the boot loads the engine and never asks
    /// the Hub for a revision. A boot that installed unconditionally would
    /// download the model on every start.
    #[tokio::test]
    async fn the_boot_does_not_install_when_the_active_variant_is_installed() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = crate::tts::SpeakingVariant::pinned();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store opens");
        crate::store::speaking_models::record_installed(
            &db,
            &crate::tts::SpeakingInstall {
                variant: variant.variant.to_owned(),
                revision: "test-revision".to_owned(),
                model: variant.file.to_owned(),
                model_size: variant.size,
                model_sha256: variant.sha256.to_owned(),
                voices: Vec::new(),
                at: "2026-11-11T00:00:00Z".to_owned(),
            },
        )
        .expect("the record lands");
        // The record alone is not "installed": the files the engine loads are
        // what it reads, so the boot trigger checks them too. Write the model
        // and the voice directory so this test witnesses the skip, not the
        // eviction path.
        let model = dir.path().join("models").join(variant.file);
        std::fs::create_dir_all(model.parent().expect("the model dir"))
            .expect("the model dir builds");
        std::fs::write(&model, b"stub").expect("the model file lands");
        std::fs::create_dir_all(dir.path().join("models").join("voices"))
            .expect("the voice dir builds");
        workspace.install_db_for_test(db);
        // The valid blob set the other install tests use: an unconditional
        // install would actually download from it, so `downloads.is_empty()`
        // below is a real witness.
        let hub = prewarm_hub_with_valid_blobs();
        workspace.set_test_hub_for_test(Arc::clone(&hub) as Arc<dyn crate::hub::HubPort>);
        workspace.install_voice_engine_for_test(Arc::new(StubEngine::new(Arc::new(Mutex::new(
            Vec::new(),
        )))));

        workspace.start_voice_prewarm();
        let service = workspace.voice_service();
        for _ in 0..400 {
            if service.engine.lock().await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(service.engine.lock().await.is_some(), "the prewarm warmed the engine");
        assert!(
            hub.downloads.lock().expect("unpoisoned").is_empty(),
            "an installed variant was downloaded again at boot"
        );
        assert!(
            matches!(*workspace.dictate_install.lock(), crate::install::InstallState::Idle),
            "the boot started an install for an installed variant"
        );
    }

    /// **A record without its file is not installed.** The record is the
    /// install's memory, but the model file is what the engine reads; an
    /// evicted file means the boot must fetch it again, exactly as dictate's
    /// preflight does. The trigger checks the files, so a record-present boot
    /// still reaches the Hub.
    #[tokio::test]
    async fn the_boot_installs_when_the_record_is_present_but_the_file_is_gone() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = crate::tts::SpeakingVariant::pinned();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store opens");
        crate::store::speaking_models::record_installed(
            &db,
            &crate::tts::SpeakingInstall {
                variant: variant.variant.to_owned(),
                revision: "test-revision".to_owned(),
                model: variant.file.to_owned(),
                model_size: variant.size,
                model_sha256: variant.sha256.to_owned(),
                voices: Vec::new(),
                at: "2026-11-11T00:00:00Z".to_owned(),
            },
        )
        .expect("the record lands");
        // The record is present and the model file is not: the eviction the
        // boot must repair.
        workspace.install_db_for_test(db);
        let hub = prewarm_hub_with_valid_blobs();
        workspace.set_test_hub_for_test(Arc::clone(&hub) as Arc<dyn crate::hub::HubPort>);
        workspace.install_voice_engine_for_test(Arc::new(StubEngine::new(Arc::new(Mutex::new(
            Vec::new(),
        )))));

        workspace.start_voice_prewarm();
        // The install lands and the row turns Ready: a download that started
        // and never finished would still leave the model unusable.
        for _ in 0..400 {
            let ready = workspace
                .voices()
                .snapshot
                .models
                .first()
                .is_some_and(|row| row.state == crate::dictate::DictateModelState::Ready);
            if ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            !hub.downloads.lock().expect("unpoisoned").is_empty(),
            "the boot did not repair the evicted model file"
        );
        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert_eq!(
            row.state,
            crate::dictate::DictateModelState::Ready,
            "the repaired install did not read ready"
        );
        assert!(view.active.installed, "the repaired variant reads installed");
    }

    /// **A record whose voice styles are gone is not installed.** The engine
    /// needs the style files as well as the model, so an evicted `voices/`
    /// reaches the Hub at boot rather than leaving a warm that fails inside
    /// the engine on every start.
    #[tokio::test]
    async fn the_boot_installs_when_the_voice_styles_are_gone() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        let variant = crate::tts::SpeakingVariant::pinned();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store opens");
        crate::store::speaking_models::record_installed(
            &db,
            &crate::tts::SpeakingInstall {
                variant: variant.variant.to_owned(),
                revision: "test-revision".to_owned(),
                model: variant.file.to_owned(),
                model_size: variant.size,
                model_sha256: variant.sha256.to_owned(),
                voices: Vec::new(),
                at: "2026-11-11T00:00:00Z".to_owned(),
            },
        )
        .expect("the record lands");
        // The record and the model file are present; the voice directory is
        // the eviction the boot must repair.
        let model = dir.path().join("models").join(variant.file);
        std::fs::create_dir_all(model.parent().expect("the model dir"))
            .expect("the model dir builds");
        std::fs::write(&model, b"stub").expect("the model file lands");
        workspace.install_db_for_test(db);
        let hub = prewarm_hub_with_valid_blobs();
        workspace.set_test_hub_for_test(Arc::clone(&hub) as Arc<dyn crate::hub::HubPort>);
        workspace.install_voice_engine_for_test(Arc::new(StubEngine::new(Arc::new(Mutex::new(
            Vec::new(),
        )))));

        workspace.start_voice_prewarm();
        for _ in 0..400 {
            if !hub.downloads.lock().expect("unpoisoned").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            !hub.downloads.lock().expect("unpoisoned").is_empty(),
            "the boot did not repair the evicted voice styles"
        );
    }

    /// **`[tts]` off does neither.** A boot with the role switched off starts
    /// no install and loads no engine: the wave-asked signal is set and the
    /// prewarm's own gate returns before the spawn, so a role nobody turned
    /// on never fetches a multi-gigabyte model.
    #[tokio::test]
    async fn the_boot_does_neither_when_tts_is_off() {
        let hub = Arc::new(StubHub {
            revision: Ok("test-revision".to_owned()),
            blobs: Ok(Vec::new()),
            downloads: Mutex::new(Vec::new()),
        });
        let (workspace, _dir, _updates) = prewarm_workspace_with_hub(false, &hub);
        workspace.start_voice_prewarm();
        assert!(workspace.test_voice_prewarm_started(), "the wave asked for it");

        let service = workspace.voice_service();
        for _ in 0..40 {
            assert!(
                service.engine.lock().await.is_none(),
                "the prewarm loaded the engine with [tts] off"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            hub.downloads.lock().expect("unpoisoned").is_empty(),
            "the boot reached the Hub with [tts] off"
        );
    }

    /// **An install already running at boot is left alone.** The prewarm's
    /// `begin_install` answers `Installing`, which the boot must not treat as
    /// a failure: the in-flight install owns the model, and the slot stays
    /// empty for the first say.
    #[tokio::test]
    async fn the_boot_leaves_an_install_already_running_alone() {
        let hub = Arc::new(StubHub {
            revision: Ok("test-revision".to_owned()),
            blobs: Ok(Vec::new()),
            downloads: Mutex::new(Vec::new()),
        });
        let (workspace, _dir, _updates) = prewarm_workspace_with_hub(true, &hub);
        let in_flight = crate::install::InstallState::Downloading {
            file: "model_quantized.onnx".to_owned(),
            got: 1,
            total: 2,
        };
        *workspace.dictate_install.lock() = in_flight.clone();

        workspace.start_voice_prewarm();
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(
            *workspace.dictate_install.lock(),
            in_flight,
            "the boot left the in-flight install alone"
        );
        assert!(
            hub.downloads.lock().expect("unpoisoned").is_empty(),
            "the boot started a second install over the in-flight one"
        );
        assert!(
            workspace.voice_service().engine.lock().await.is_none(),
            "the prewarm left the slot empty for the first say"
        );
    }

    /// **A failed install is warned and left visible.** The boot does not
    /// block on it and does not panic: the state lands on
    /// `InstallState::Failed`, which the speaking row's state maps, and the
    /// models read is pushed with that failure so a subscriber sees it
    /// without another refresh.
    #[tokio::test]
    async fn the_boot_leaves_a_failed_install_visible() {
        let (workspace, _dir, mut updates) = prewarm_workspace(true);
        workspace.start_voice_prewarm();
        for _ in 0..400 {
            if matches!(
                *workspace.dictate_install.lock(),
                crate::install::InstallState::Failed { .. }
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            matches!(
                *workspace.dictate_install.lock(),
                crate::install::InstallState::Failed { .. }
            ),
            "a failed install did not leave InstallState::Failed for the row to draw"
        );
        // A failed install must not warm: the slot stays empty. Deleting the
        // early return lets the stub loader fill it and reddens this.
        assert!(
            workspace.voice_service().engine.lock().await.is_none(),
            "a failed install still warmed the engine"
        );
        // The row must draw the failure, not "waiting": the models read's
        // in-use row carries this state.
        let view = workspace.voices();
        let row = view.snapshot.models.first().expect("the speaking row is drawn");
        assert!(
            matches!(row.state, crate::dictate::DictateModelState::Failed(_)),
            "the row drew the failed install as {:?}",
            row.state
        );
        let in_use = workspace.dictate_models().in_use;
        assert!(
            in_use.iter().any(|model| {
                model.role == crate::dictate::DictateRole::Speaking
                    && matches!(model.state, crate::dictate::DictateModelState::Failed(_))
            }),
            "the in-use copy carried the failed install"
        );
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match updates
                    .recv()
                    .await
                    .map(|frame| std::sync::Arc::unwrap_or_clone(frame.update))
                {
                    Some(crate::SessionUpdate::DictateModelsChanged { models }) => {
                        let failed = models.in_use.iter().any(|model| {
                            model.role == crate::dictate::DictateRole::Speaking
                                && matches!(
                                    model.state,
                                    crate::dictate::DictateModelState::Failed(_)
                                )
                        });
                        if failed {
                            break;
                        }
                    }
                    Some(_) => {}
                    None => panic!("the subscription must stay attached"),
                }
            }
        })
        .await
        .expect("the failed boot install must push the models read with its failure");
    }

    /// **The configured variant is the one boot installs.** A name in
    /// `[tts] speaking_model` beats the compiled pin, so the Hub is asked for
    /// that variant's model rather than the pinned one.
    #[tokio::test]
    async fn the_boot_installs_the_configured_variant() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.tts.enabled = true;
        config.tts.models_dir = Some(dir.path().join("models").to_string_lossy().into_owned());
        config.tts.speaking_model = Some("kokoro-82m-fp16".to_owned());
        let (workspace, _updates) =
            crate::Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub builds");
        workspace.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("the store opens"),
        );
        let variant = crate::tts::SpeakingVariant::named("kokoro-82m-fp16")
            .expect("the fp16 variant is known");
        let hub = hub_with_valid_blobs(&variant);
        workspace.set_test_hub_for_test(Arc::clone(&hub) as Arc<dyn crate::hub::HubPort>);
        workspace.install_voice_engine_for_test(Arc::new(StubEngine::new(Arc::new(Mutex::new(
            Vec::new(),
        )))));

        workspace.start_voice_prewarm();
        let service = workspace.voice_service();
        for _ in 0..400 {
            if service.engine.lock().await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(service.engine.lock().await.is_some(), "the prewarm warmed the engine");
        let downloads = hub.downloads.lock().expect("unpoisoned");
        assert_eq!(
            downloads.first().map(String::as_str),
            Some(variant.path),
            "the boot installed the configured variant, not the pin"
        );
        assert!(
            workspace.speaking_install("kokoro-82m-fp16").is_some(),
            "the configured variant landed"
        );
    }

    /// The dispatch guard is not the wave-asked signal: a first call with
    /// `[tts]` off spends only the signal, and a second call still loads.
    #[tokio::test]
    async fn a_prewarm_call_after_tts_turns_on_dispatches() {
        // A valid Hub, so the second call's boot install lands and the warm
        // follows it; the down stub would fail the install and skip the warm.
        let hub = prewarm_hub_with_valid_blobs();
        let (workspace, dir, _updates) = prewarm_workspace_with_hub(false, &hub);
        workspace.start_voice_prewarm();
        assert!(workspace.test_voice_prewarm_started(), "the wave asked");
        assert!(
            workspace.voice_service().engine.lock().await.is_none(),
            "nothing loads while the section is off",
        );

        // Carry the running workspace's tts settings into the replacement
        // config: `empty_for_test` would drop `prewarm_workspace_with_hub`'s
        // temp models_dir, and the boot install would resolve the platform
        // cache, where `StubHub` overwrites the files with `b"stub"`. The
        // file assertions below prove the install landed under `dir/models`.
        let mut enabled = crate::config::LoadedConfig::empty_for_test();
        enabled.tts = workspace.config_arc().tts.clone();
        enabled.tts.enabled = true;
        *workspace.config.write() = Arc::new(enabled);

        workspace.start_voice_prewarm();
        let service = workspace.voice_service();
        for _ in 0..200 {
            if service.engine.lock().await.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(service.engine.lock().await.is_some(), "the second call did not dispatch the load");
        let models = dir.path().join("models");
        let variant = crate::tts::SpeakingVariant::pinned();
        assert_eq!(
            workspace.config_arc().tts.models_dir(),
            Some(models.clone()),
            "the replacement config's models_dir should resolve to the fixture dir/models"
        );
        let model_file = models.join(variant.file);
        assert!(
            model_file.is_file(),
            "dir/models/{} was not installed at {}",
            variant.file,
            model_file.display()
        );
        let voice_file = format!("voices/{}.bin", forge_tts::DEFAULT_VOICE);
        let voice_path = models.join(&voice_file);
        assert!(
            voice_path.is_file(),
            "dir/models/{} was not installed at {}",
            voice_file,
            voice_path.display()
        );
    }

    /// A listener can leave while the engine loads: the say answers the
    /// empty seat rather than a `NotReady` that blames the engine.
    #[tokio::test]
    async fn a_say_whose_listener_leaves_during_the_load_answers_no_listener() {
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let hold = Arc::new(Mutex::new(hold));
        let loads = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let service = VoiceService::new(
            {
                let hold = Arc::clone(&hold);
                let loads = Arc::clone(&loads);
                let requests = Arc::clone(&requests);
                Arc::new(move || {
                    loads.fetch_add(1, Ordering::SeqCst);
                    let _ = hold.lock().expect("unpoisoned").recv();
                    Ok(Arc::new(StubEngine::new(Arc::clone(&requests))) as Arc<dyn Engine>)
                })
            },
            VoiceSettings::default(),
            Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) }),
            Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) }),
        );
        service.set_listening(&seat(), 1, true, false);
        let say = tokio::spawn({
            let service = service.clone();
            async move { service.say(&seat(), "Hello.".to_owned()).await }
        });
        for _ in 0..200 {
            if loads.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(loads.load(Ordering::SeqCst), 1, "premise: the say is mid-load");

        service.set_listening(&seat(), 1, false, true);
        release.send(()).expect("the loader is waiting");
        assert_eq!(
            say.await.expect("joined"),
            Err(SayError::NoListener),
            "the seat emptied, so the say answers the seat, not the engine",
        );
    }

    /// A `say` that lands while the boot prewarm is still loading waits for
    /// that load: the engine is never released underneath a say, and a load
    /// in flight is not answered as `NotReady`.
    #[tokio::test]
    async fn a_say_waits_for_the_prewarm_instead_of_answering_not_ready() {
        // A dropped sender releases the load, so a failing assertion unwinds
        // instead of leaving the blocking loader parked for ever.
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let hold = Arc::new(Mutex::new(hold));
        let loads = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let service = VoiceService::new(
            {
                let hold = Arc::clone(&hold);
                let loads = Arc::clone(&loads);
                let requests = Arc::clone(&requests);
                Arc::new(move || {
                    loads.fetch_add(1, Ordering::SeqCst);
                    let _ = hold.lock().expect("unpoisoned").recv();
                    Ok(Arc::new(StubEngine::new(Arc::clone(&requests))) as Arc<dyn Engine>)
                })
            },
            VoiceSettings::default(),
            Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) }),
            Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) }),
        );
        service.set_listening(&seat(), 1, true, false);
        let warm = tokio::spawn({
            let service = service.clone();
            async move { service.warm().await }
        });
        for _ in 0..200 {
            if loads.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(loads.load(Ordering::SeqCst), 1, "premise: the prewarm is mid-load");

        let say = tokio::spawn({
            let service = service.clone();
            async move { service.say(&seat(), "Hello.".to_owned()).await }
        });
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(!say.is_finished(), "premise: the say is waiting on the load, not answered");

        release.send(()).expect("the loader is waiting");
        warm.await.expect("joined").expect("warmed");
        assert_eq!(
            say.await.expect("joined"),
            Ok(()),
            "the say waits for the prewarm instead of answering NotReady",
        );
        assert_eq!(loads.load(Ordering::SeqCst), 1, "one load served both");
    }

    #[tokio::test]
    async fn says_that_arrive_during_the_load_queue_behind_it() {
        let loads = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::new(RecordingSink { chunks: Mutex::new(Vec::new()) });
        let notes = Arc::new(RecordingNotes { said: Mutex::new(Vec::new()) });
        let service = VoiceService::new(
            {
                let loads = Arc::clone(&loads);
                let requests = Arc::clone(&requests);
                Arc::new(move || {
                    loads.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(50));
                    Ok(Arc::new(StubEngine::new(Arc::clone(&requests))) as Arc<dyn Engine>)
                })
            },
            VoiceSettings::default(),
            Arc::clone(&sink) as Arc<dyn AudioSink>,
            Arc::clone(&notes) as Arc<dyn NoteDispatch>,
        );
        let seat = seat();
        service.set_listening(&seat, 1, true, false);

        let (first, second) = tokio::join!(
            service.say(&seat, "One.".to_owned()),
            service.say(&seat, "Two.".to_owned())
        );
        assert_eq!(first, Ok(()));
        assert_eq!(second, Ok(()));
        assert_eq!(loads.load(Ordering::SeqCst), 1, "the second say waits for the load");
        wait_for(&sink, 2).await;
    }
}
