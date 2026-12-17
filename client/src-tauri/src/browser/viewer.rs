//! The desktop viewer: the state a surface holds, and the frame route that
//! draws it.
//!
//! One surface at a time, and the server's browser outlives it: lowering the
//! takeover detaches the picture, not the page. A frame for a tab this page
//! is not looking at is dropped - the server relays only what this
//! connection attached to, so a mismatch is a frame from before an attach.

#![allow(
    clippy::needless_pass_by_value,
    reason = "tauri's IPC macro hands every command argument by value; a reference is not a \
              CommandArg"
)]

use std::sync::{Arc, Mutex};

use super::cef::surface::KeyboardHolder;
use super::{Rect, Viewport};

/// The pane a holder string names, or `None` for one this shell does not
/// have. **A swapped pair here moves the keyboard to the wrong pane with
/// every other test green**, which is why it is its own function.
fn pane_of(holder: &str) -> Option<KeyboardHolder> {
    match holder {
        "bar" => Some(KeyboardHolder::Bar),
        "page" => Some(KeyboardHolder::Page),
        _ => None,
    }
}

/// What the viewer knows about the surface the person has open.
struct State {
    /// The profile id the page attached to, from the server's `browser_view`.
    id: Option<u16>,
    /// The tab the page attached to: the other half of the frame filter.
    tab: Option<u16>,
    /// The page area, as the page last reported it.
    rect: Option<Rect>,
    /// The page's own viewport, reported beside the area: the inset the
    /// window's chrome takes from the webview the picture is laid in.
    viewport: Option<Viewport>,
    /// Whether the takeover is up: the overlay is laid while it is.
    shown: bool,
    /// The newest frame, kept so a re-lay (a resize, a re-show) can draw
    /// before the next one arrives.
    frame: Option<Arc<super::cef::surface::Frame>>,
    /// The sequence of the kept frame, so an older frame from a racing
    /// producer does not overwrite it.
    frame_seq: Option<u32>,
    /// The bridge attach generation this viewer belongs to, or `None` when
    /// no attach has named it. A lower pinned to an older token leaves a
    /// newer attach's viewer alone.
    token: Option<u64>,
    /// Whether a claimed attach's push has not yet named its pair. The old
    /// pair stays on screen while this is set, so a pair-named failure
    /// refuses to lower it until the push names the new pair.
    pair_pending: bool,
    /// Bumped whenever an attach, show or lower moves what the viewer holds,
    /// so a frame decoding across one can tell its snapshot is stale.
    generation: u64,
}

/// What a relayed frame's first check found.
enum FrameStart {
    /// Its tab is this viewer's; decode outside the lock and commit with
    /// this generation ticket.
    Decode(u64),
    /// Another tab's page.
    Other,
}

/// What a relayed frame's commit decided.
enum FrameCommit {
    /// Stored as the viewer's newest frame; `draw` is whether the overlay is up.
    Stored { draw: bool },
    /// An attach, show or lower moved the viewer while the frame decoded.
    Stale,
    /// The tab is not this viewer's.
    Other,
    /// A frame older than the one already kept.
    Older,
}

impl State {
    fn fresh() -> Self {
        Self {
            id: None,
            tab: None,
            rect: None,
            viewport: None,
            shown: false,
            frame: None,
            frame_seq: None,
            token: None,
            pair_pending: false,
            generation: 0,
        }
    }

    /// Clear the viewed picture and its attach token.
    fn clear(&mut self) {
        self.shown = false;
        self.id = None;
        self.tab = None;
        self.frame = None;
        self.frame_seq = None;
        self.token = None;
        self.pair_pending = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Clear only when no newer attach owns the viewer: an earlier refusal's
    /// lower must not take down a later attach that installed after it.
    fn clear_if_token(&mut self, token: u64) -> bool {
        if newer_than(self.token, token) {
            return false;
        }
        self.clear();
        true
    }

    /// Clear only when no newer attach owns the viewer and the failure does
    /// not name a different known pair: another tab's failure never lowers
    /// the page now up. A failure naming no identity, or arriving before a
    /// pair was named, is not filtered by the pair check, but it still
    /// obeys the token pin: a lower pinned to a generation older than a
    /// pending claim is refused. A pair-named failure while a claim is
    /// pending also refuses: the viewer still holds the old pair until the
    /// push names the new one.
    fn clear_for_failure(&mut self, id: Option<u16>, tab: Option<u16>, token: u64) -> bool {
        if newer_than(self.token, token) {
            return false;
        }
        if self.pair_pending && id.is_some() && tab.is_some() {
            return false;
        }
        if !super::names_viewed(id, tab, self.id.zip(self.tab)) {
            return false;
        }
        self.clear();
        true
    }

    /// Name the viewed pair under the bridge attach generation `token`. A
    /// push repeating the pair still moves the generation: a frame from the
    /// previous attach must not commit over it. A new token starts a new
    /// frame sequence, so a same-pair reattach after a server restart drops
    /// the old high sequence rather than discarding the new server's frames;
    /// so does the push of a claimed attach, whose pending window may have
    /// committed an old-pair frame into the kept sequence.
    fn attach(&mut self, id: u16, tab: u16, token: u64) {
        if self.token != Some(token) || self.pair_pending {
            self.frame_seq = None;
        }
        self.pair_pending = false;
        self.token = Some(token);
        self.generation = self.generation.wrapping_add(1);
        if self.id != Some(id) || self.tab != Some(tab) {
            self.id = Some(id);
            self.tab = Some(tab);
            self.frame = None;
            self.frame_seq = None;
        }
    }

    /// Stamp the token of an attach already claimed, before its push names
    /// the pair. The pair, kept frame and visibility stay as they are until
    /// the push lands, so a stale lower pinned to an older token refuses; the
    /// token only advances, the pending pair marks pair-named failures as
    /// refused until the push lands, and the new attach starts a fresh frame
    /// sequence so a frame decoding across the claim cannot reinstate the old
    /// one.
    fn claim_token(&mut self, token: u64) {
        if newer_than(self.token, token) {
            return;
        }
        if self.token != Some(token) {
            self.frame_seq = None;
            self.generation = self.generation.wrapping_add(1);
            self.pair_pending = true;
        }
        self.token = Some(token);
    }

    /// Take a first frame's pair as this viewer's.
    fn adopt(&mut self, profile: u16, tab: u16) {
        self.id = Some(profile);
        self.tab = Some(tab);
        self.frame = None;
        self.frame_seq = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Show or lower the overlay, moving the generation so a frame decoding
    /// across the change is dropped at commit.
    fn set_shown(&mut self, on: bool) {
        self.shown = on;
        self.generation = self.generation.wrapping_add(1);
    }

    /// The first half of a relayed frame: check its tab under the lock and
    /// take the generation ticket the commit re-checks. **The first picture
    /// may beat the attach's own push**, so an unnamed viewer adopts it.
    fn begin_frame(&mut self, profile: u16, tab: u16) -> FrameStart {
        match belongs(self.id, self.tab, profile, tab) {
            Belonging::Adopt => self.adopt(profile, tab),
            Belonging::Mine => {}
            Belonging::Other => return FrameStart::Other,
        }
        FrameStart::Decode(self.generation)
    }

    /// The second half of a relayed frame, after the pixels decoded outside
    /// the lock: store it only while the viewer still belongs to the
    /// generation the frame started in and the frame is not older than the
    /// one kept. An untouched `Adopt` is allowed only because the generation
    /// still matches the state the frame started in; a lower that cleared
    /// the viewer moved the generation and drops the frame.
    fn commit_frame(
        &mut self,
        ticket: u64,
        profile: u16,
        tab: u16,
        seq: u32,
        frame: Arc<super::cef::surface::Frame>,
    ) -> FrameCommit {
        if self.generation != ticket {
            return FrameCommit::Stale;
        }
        match belongs(self.id, self.tab, profile, tab) {
            Belonging::Mine => {}
            Belonging::Adopt => self.adopt(profile, tab),
            Belonging::Other => return FrameCommit::Other,
        }
        if self.frame_seq.is_some_and(|kept| seq_before(seq, kept)) {
            return FrameCommit::Older;
        }
        self.frame = Some(frame);
        self.frame_seq = Some(seq);
        FrameCommit::Stored { draw: self.shown }
    }
}

/// Whether `held` is an attach token strictly newer than `token` (the
/// generations wrap at the width of a `u64`).
fn newer_than(held: Option<u64>, token: u64) -> bool {
    held.is_some_and(|held| {
        let ahead = held.wrapping_sub(token);
        ahead != 0 && ahead < (1 << 63)
    })
}

/// Whether `seq` is strictly behind `kept` in the frame sequence.
fn seq_before(seq: u32, kept: u32) -> bool {
    let behind = kept.wrapping_sub(seq);
    behind != 0 && behind < (1 << 31)
}

/// The desktop's browser viewer, managed by the app.
pub struct Viewer {
    /// **Serializes the overlay lays and lowers, not the viewer's state.**
    /// A main-thread `surface::attach` can take a layout's time; holding the
    /// viewer-state lock across it stalled every socket task that lowered or
    /// attached the viewer, so the state lock is never held across a surface
    /// call and this lock puts the surface calls themselves in order.
    surface: Mutex<()>,
    state: Mutex<State>,
    app: tauri::AppHandle,
}

impl Viewer {
    pub fn new(app: tauri::AppHandle) -> Arc<Self> {
        Arc::new(Self { surface: Mutex::new(()), state: Mutex::new(State::fresh()), app })
    }

    /// The server named the tab this page is viewing: frames for that
    /// `(profile, tab)` are this surface's, and any other's are not. A new
    /// tab drops the old picture rather than showing another page.
    pub fn attached(&self, id: u16, tab: u16, token: u64) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.attach(id, tab, token);
    }

    /// A new attach claimed the bridge generation `token`, before its
    /// `browser_view` push named the pair: advance the viewer's token so a
    /// stale lower from an older attach already sees the newer owner and
    /// refuses even while the viewer still holds the old pair.
    pub fn attach_claimed(&self, token: u64) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.claim_token(token);
    }

    /// Whether a sound packet belongs to the tab this viewer shows. A packet
    /// may beat the attach's own frame, as a frame does, so the first one is
    /// adopted rather than dropped into silence.
    pub fn holds(&self, profile: u16, tab: u16) -> bool {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match belongs(state.id, state.tab, profile, tab) {
            Belonging::Adopt => {
                state.adopt(profile, tab);
                true
            }
            Belonging::Mine => true,
            Belonging::Other => false,
        }
    }

    /// The viewed profile's browser stopped: the picture goes with it, and
    /// the page draws its own failure sentence.
    pub fn lost(&self) {
        let _surface = self.surface.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.clear();
        }
        super::cef::surface::detach(&self.app);
    }

    /// A lower pinned to the attach generation `token`: **a later attach's
    /// viewer is never cleared by an earlier refusal**. The check and the
    /// clear sit under the viewer-state lock, so no attach can install
    /// between them.
    pub fn lost_if(&self, token: u64) {
        let _surface = self.surface.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let cleared = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.clear_if_token(token)
        };
        if cleared {
            super::cef::surface::detach(&self.app);
        }
    }

    /// A lower pinned to a failure's identity and attach generation: lower
    /// only when no newer attach owns the viewer and the failure does not
    /// name a different known pair. A pair-named failure while a claim is
    /// pending refuses: the viewer still holds the old pair until the push
    /// names the new one. A failure naming no identity, or arriving before a
    /// pair was named, is not filtered by the pair check, but it still obeys
    /// the token pin: a lower pinned to a generation older than a pending
    /// claim is refused.
    pub fn lost_for(&self, id: Option<u16>, tab: Option<u16>, token: u64) {
        let _surface = self.surface.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let cleared = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.clear_for_failure(id, tab, token)
        };
        if cleared {
            super::cef::surface::detach(&self.app);
        }
    }

    /// The page reports its page area and viewport: lay the overlay there,
    /// or move it.
    fn set_rect(&self, rect: Rect, viewport: Viewport) {
        let rect = rect.sane();
        let viewport = viewport.sane();
        let _surface = self.surface.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let lay = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.rect = Some(rect);
            state.viewport = Some(viewport);
            state.shown.then(|| state.frame.clone())
        };
        if let Some(frame) = lay {
            super::cef::surface::attach(&self.app, rect, viewport);
            if let Some(frame) = frame {
                super::cef::surface::draw(&self.app, &frame);
            }
        }
    }

    /// Show or lower the takeover's picture.
    ///
    /// **A show may land before the page reports its page area**: the rect's
    /// own report lays the overlay then, so an open is not a race with the
    /// page's first layout.
    pub fn show(&self, on: bool) {
        let _surface = self.surface.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let lay = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.set_shown(on);
            if on {
                let rect = state.rect;
                let viewport = state.viewport;
                let frame = state.frame.clone();
                rect.zip(viewport).map(|(rect, viewport)| (rect, viewport, frame))
            } else {
                None
            }
        };
        if on {
            if let Some((rect, viewport, frame)) = lay {
                super::cef::surface::attach(&self.app, rect, viewport);
                if let Some(frame) = frame {
                    super::cef::surface::draw(&self.app, &frame);
                }
            }
        } else {
            super::cef::surface::detach(&self.app);
        }
    }

    /// **The keyboard goes to the page or to the bar's document**, whichever
    /// the page asked for: the overlay's view holds it for the picture, and
    /// the webview it was attached with holds the bar's.
    pub fn focus(&self, holder: &str) {
        match pane_of(holder) {
            Some(KeyboardHolder::Bar) => super::cef::surface::focus_bar(&self.app),
            Some(KeyboardHolder::Page) => super::cef::surface::focus_page(&self.app),
            None => tauri_plugin_log::log::warn!(
                "the page asked for a keyboard holder this shell does not have ({holder}) \
                 (event_name client_keyboard_unknown_holder)"
            ),
        }
    }

    /// One relayed frame, as the socket carried it: the host's own frame
    /// wire - profile id, tab, sequence, view size, format, key flag and the
    /// page's viewport, then the encoded pixels.
    pub fn on_frame(&self, bytes: &[u8]) {
        let Some(frame) = super::split_frame(bytes) else {
            // **A frame this viewer cannot read is said**, not dropped with
            // no trace: the socket hands over every binary frame it takes,
            // and a missing one is otherwise a dark page with no line.
            short_frame(bytes.len());
            return;
        };
        let (profile, tab, seq, width, height) =
            (frame.profile, frame.tab, frame.seq, frame.width, frame.height);
        let page = (u32::from(frame.page_width), u32::from(frame.page_height));
        let payload = frame.encoded;
        let ticket = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match state.begin_frame(profile, tab) {
                FrameStart::Decode(ticket) => ticket,
                FrameStart::Other => {
                    other_tab_frame(state.id, state.tab, profile, tab);
                    return;
                }
            }
        };
        // **The decode runs outside the viewer-state lock.** A WebP decode is
        // this type's longest hold, and a lower (`browser::lost_if`) takes
        // the same lock, so decoding under it would stall the lower's caller
        // and the surface layouts waiting behind it.
        let Some(frame) = super::cef::surface::decode(
            profile,
            tab,
            payload,
            u32::from(width),
            u32::from(height),
            page,
        ) else {
            undecodable_frame(profile, tab, width, height, payload.len());
            return;
        };
        let frame = Arc::new(frame);
        let draw = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // **An attach, show or lower that landed while the frame decoded
            // owns the viewer now**: its generation moved, so this frame is
            // from before it and is dropped rather than stored or drawn over
            // it (and a cleared viewer is never re-adopted).
            let commitment = state.commit_frame(ticket, profile, tab, seq, Arc::clone(&frame));
            match commitment {
                FrameCommit::Stored { draw } => draw,
                FrameCommit::Stale => {
                    stale_frame(profile, tab, seq);
                    return;
                }
                FrameCommit::Older => {
                    older_frame(profile, tab, seq);
                    return;
                }
                FrameCommit::Other => {
                    other_tab_frame(state.id, state.tab, profile, tab);
                    return;
                }
            }
        };
        if draw {
            super::cef::surface::draw(&self.app, &frame);
        }
    }
}

/// Say a relayed frame for a tab this viewer is not showing.
fn other_tab_frame(viewing: Option<u16>, viewed_tab: Option<u16>, profile: u16, tab: u16) {
    tauri_plugin_log::log::debug!(
        "a frame for another tab was dropped (event_name client_browser_frame_other_tab, \
         profile {profile}, tab {tab}, viewing {viewing:?}/{viewed_tab:?})"
    );
}

/// Say a relayed frame whose viewer moved while it decoded.
fn stale_frame(profile: u16, tab: u16, seq: u32) {
    tauri_plugin_log::log::debug!(
        "a relayed frame from a superseded viewer generation was dropped (event_name \
         client_browser_frame_stale, profile {profile}, tab {tab}, seq {seq})"
    );
}

/// Say a relayed frame older than the one the viewer already kept.
fn older_frame(profile: u16, tab: u16, seq: u32) {
    tauri_plugin_log::log::debug!(
        "a relayed frame older than the kept one was dropped (event_name \
         client_browser_frame_older, profile {profile}, tab {tab}, seq {seq})"
    );
}

/// Say a relayed frame that did not fit its own header.
///
/// **Info, not debug**: this module is not one of the default directives'
/// named targets, so a debug line here would never reach `forge.log`.
fn short_frame(bytes: usize) {
    tauri_plugin_log::log::info!(
        "a relayed frame did not fit its header (event_name client_browser_frame_undecodable, \
         {bytes} bytes)"
    );
}

/// What a relayed frame's ids say about the tab this viewer attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Belonging {
    /// No attach has named a tab yet, so this frame is taken as its own.
    Adopt,
    /// The tab this viewer is showing.
    Mine,
    /// Another tab's page.
    Other,
}

/// Whether a frame is the attached tab's, another's, or the first one.
fn belongs(id: Option<u16>, tab: Option<u16>, profile: u16, frame_tab: u16) -> Belonging {
    match (id, tab) {
        (Some(id), Some(tab)) if id == profile && tab == frame_tab => Belonging::Mine,
        (Some(_), Some(_)) => Belonging::Other,
        _ => Belonging::Adopt,
    }
}

/// Say a frame whose pixels did not decode, naming the tab it belonged to.
fn undecodable_frame(profile: u16, tab: u16, width: u16, height: u16, bytes: usize) {
    tauri_plugin_log::log::info!(
        "a relayed frame did not decode (event_name client_browser_frame_undecodable, \
         profile {profile}, tab {tab}, {width}x{height}, {bytes} bytes)"
    );
}

/// The page's page area, as the takeover's layout reports it.
#[tauri::command]
pub fn browser_surface_rect(viewer: tauri::State<'_, Arc<Viewer>>, rect: Rect, viewport: Viewport) {
    viewer.set_rect(rect, viewport);
}

/// Hand the keyboard to the pane the page names: `bar` or `page`.
#[tauri::command]
pub fn browser_surface_focus(viewer: tauri::State<'_, Arc<Viewer>>, holder: String) {
    viewer.focus(&holder);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::browser::cef::surface::Frame;

    use super::{Belonging, FrameCommit, FrameStart, KeyboardHolder, State, belongs, pane_of};

    fn empty_frame(profile: u16, tab: u16) -> Arc<Frame> {
        Arc::new(Frame {
            profile,
            tab,
            width: 1,
            height: 1,
            page_width: 1,
            page_height: 1,
            pixels: vec![0; 4],
            alpha: true,
        })
    }

    /// **A lower during a frame's decode drops the frame and leaves the
    /// viewer cleared.** The pixels decode outside the lock, so a lower can
    /// land between the tab check and the store; the generation ticket makes
    /// the commit notice, and a cleared viewer is not re-adopted as a "first"
    /// frame.
    #[test]
    fn a_frame_decoding_across_a_lower_is_dropped() {
        // The first frame adopts an unnamed viewer, then a lower clears it
        // while the pixels decode.
        let mut state = State::fresh();
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the first frame is adopted"),
        };
        assert_eq!((state.id, state.tab), (Some(5), Some(2)));
        state.clear();
        let outcome = state.commit_frame(ticket, 5, 2, 1, empty_frame(5, 2));
        assert!(matches!(outcome, FrameCommit::Stale), "a stale frame was stored");
        assert_eq!(
            (state.id, state.tab),
            (None, None),
            "the stale frame re-adopted the lowered viewer"
        );
        assert!(state.frame.is_none(), "the stale frame was kept after the lower");

        // An attached viewer's frame is just as stale when a show or lower
        // moves the generation while it decodes.
        state.attach(5, 2, 7);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        state.set_shown(false);
        let outcome = state.commit_frame(ticket, 5, 2, 1, empty_frame(5, 2));
        assert!(matches!(outcome, FrameCommit::Stale), "a show mid-decode kept the frame");
        assert!(state.frame.is_none());
    }

    /// **A frame decoding across a claim is dropped.** The claim advances the
    /// generation, so a frame of the old picture that finished decoding while
    /// the new attach was claimed cannot reinstate itself.
    #[test]
    fn a_frame_decoding_across_a_claim_is_dropped() {
        let mut state = State::fresh();
        state.attach(5, 2, 3);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        state.claim_token(4);
        let outcome = state.commit_frame(ticket, 5, 2, 1, empty_frame(5, 2));
        assert!(
            matches!(outcome, FrameCommit::Stale),
            "a frame decoding across a claim was stored"
        );
        assert!(state.frame.is_none(), "the stale frame updated the claimed viewer's picture");
    }

    /// **A frame older than the one already kept does not replace it.**
    /// Concurrent producers can deliver two frames whose decodes finish out
    /// of sequence; the kept picture only moves forward.
    #[test]
    fn an_older_frame_does_not_replace_the_kept_frame() {
        let mut state = State::fresh();
        state.attach(5, 2, 7);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let stored = state.commit_frame(ticket, 5, 2, 5, empty_frame(5, 2));
        assert!(matches!(stored, FrameCommit::Stored { draw: false }), "the newer frame stores");
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let outcome = state.commit_frame(ticket, 5, 2, 4, empty_frame(5, 2));
        assert!(matches!(outcome, FrameCommit::Older), "an older frame replaced the kept one");
        assert_eq!(state.frame_seq, Some(5), "the kept sequence moved backwards");
    }

    /// **A new attach token resets the kept frame sequence.** A same-pair
    /// reattach after the server restarts starts its frame numbers over, so
    /// the old high sequence must not drop the new server's first frames;
    /// a repeated push for the same attach keeps the sequence guard.
    #[test]
    fn a_new_attach_token_resets_the_kept_frame_sequence() {
        let mut state = State::fresh();
        state.attach(5, 2, 7);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let stored = state.commit_frame(ticket, 5, 2, 500, empty_frame(5, 2));
        assert!(matches!(stored, FrameCommit::Stored { draw: false }), "the high frame stores");
        assert_eq!(state.frame_seq, Some(500), "the high sequence is kept");

        state.attach(5, 2, 7);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let outcome = state.commit_frame(ticket, 5, 2, 1, empty_frame(5, 2));
        assert!(
            matches!(outcome, FrameCommit::Older),
            "a repeated push for the same attach reset the kept sequence",
        );
        assert_eq!(state.frame_seq, Some(500), "the repeated push moved the kept sequence");

        state.attach(5, 2, 8);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let outcome = state.commit_frame(ticket, 5, 2, 1, empty_frame(5, 2));
        assert!(
            matches!(outcome, FrameCommit::Stored { draw: false }),
            "a new attach token kept the old sequence and dropped frame 1",
        );
        assert_eq!(state.frame_seq, Some(1), "frame 1 is the new attach's kept sequence");
    }

    /// **A claimed attach stamps the viewer's token before its push lands.**
    /// A stale lower whose guard check passed before the claim runs off the
    /// bridge guard: the viewer already holds the newer token, so the lower
    /// refuses even while the pair and kept frame are still the old
    /// attach's, or while no pair has been named yet.
    #[test]
    fn a_claimed_attach_stamps_its_token_before_the_push() {
        let mut state = State::fresh();
        state.attach(5, 2, 3);
        state.frame = Some(empty_frame(5, 2));
        state.frame_seq = Some(4);
        state.shown = true;

        state.claim_token(4);
        assert_eq!(state.token, Some(4), "the claim advances the viewer's attach token");
        assert_eq!((state.id, state.tab), (Some(5), Some(2)), "the claim keeps the old pair");
        assert!(state.frame.is_some(), "the claim keeps the kept frame");
        assert!(state.shown, "the claim keeps the takeover up");
        assert!(!state.clear_if_token(3), "a stale lower cleared a claimed attach before its push");
        assert_eq!(
            (state.id, state.tab, state.token, state.shown),
            (Some(5), Some(2), Some(4), true),
            "the refused stale lower moved the viewer",
        );
        assert!(state.frame.is_some(), "the refused stale lower dropped the kept frame");

        // The claim also guards an attach that has not named a pair yet.
        let mut unpaired = State::fresh();
        unpaired.claim_token(4);
        assert_eq!(unpaired.token, Some(4), "the claim stamps a token with no pair");
        unpaired.claim_token(3);
        assert_eq!(unpaired.token, Some(4), "an older claim moved the token back");
        assert!(!unpaired.clear_if_token(3), "a stale lower cleared a claimed attach with no pair");
        assert!(unpaired.clear_if_token(4), "the attach's own lower still clears it");
        assert_eq!(unpaired.token, None, "the attach's own lower cleared the viewer");
    }

    /// **A claim resets the frame sequence for the new attach.** The attach
    /// push carries the token the claim already stamped, so a same-pair
    /// reattach that keeps the old high sequence would still drop the new
    /// server's frame 1.
    #[test]
    fn a_claimed_attach_resets_the_kept_frame_sequence() {
        let mut state = State::fresh();
        state.attach(5, 2, 3);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let stored = state.commit_frame(ticket, 5, 2, 500, empty_frame(5, 2));
        assert!(matches!(stored, FrameCommit::Stored { draw: false }), "the high frame stores");

        state.claim_token(4);
        state.attach(5, 2, 4);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let outcome = state.commit_frame(ticket, 5, 2, 1, empty_frame(5, 2));
        assert!(
            matches!(outcome, FrameCommit::Stored { draw: false }),
            "a claimed same-pair reattach kept the old sequence and dropped frame 1",
        );
    }

    /// **A failure processed after a new claim leaves the claimed attach
    /// alone.** The pump and the attach command run concurrently: a
    /// `browser_surface_failed` naming the pair the viewer still shows, read
    /// after the next attach claimed its token, must not clear that claim.
    /// An identity-less failure still lowers when its lower is pinned to the
    /// claim's own token; pinned to an older installed generation it is
    /// refused by the token check.
    #[test]
    fn a_failure_after_a_new_claim_leaves_the_claimed_attach_alone() {
        let mut state = State::fresh();
        state.attach(5, 2, 3);
        state.shown = true;
        state.claim_token(4);
        assert!(
            !state.clear_for_failure(Some(5), Some(2), 4),
            "a failure naming the old pair cleared the claimed attach",
        );
        assert!(state.shown, "the claimed attach's overlay was lowered");
        assert_eq!(
            (state.id, state.tab, state.token),
            (Some(5), Some(2), Some(4)),
            "the refused failure moved the claimed viewer",
        );

        // The push names the pair, and the pair's own failure lowers it.
        state.attach(5, 2, 4);
        assert!(
            state.clear_for_failure(Some(5), Some(2), 4),
            "the named pair's own failure did not lower after its push",
        );
        assert!(!state.shown, "the named pair's own failure left the overlay up");

        // An identity-less failure is not filtered by the pair check while
        // the pair is pending, and with the claim's own token pin it lowers.
        let mut state = State::fresh();
        state.attach(5, 2, 3);
        state.shown = true;
        state.claim_token(4);
        assert!(
            state.clear_for_failure(None, None, 4),
            "an identity-less failure did not lower a claimed viewer",
        );
        assert!(!state.shown, "the identity-less failure left the claimed overlay up");
    }

    /// **A stale lower pinned to the kept pair's generation leaves a claimed
    /// attach alone.** The viewer keeps the old pair and token across a
    /// connect or lower, then the claim stamps its token with the pair
    /// pending: a failure pinned to the installed pair's generation refuses
    /// both ways, while the claim's own refusal and an identity-less failure
    /// pinned to the claim's own token still lower. An identity-less failure
    /// pinned to the older installed generation is refused by the token
    /// check.
    #[test]
    fn a_stale_lower_pinned_to_the_kept_pair_generation_leaves_the_claim_alone() {
        let mut state = State::fresh();
        state.attach(5, 2, 3);
        state.shown = true;
        state.claim_token(4);
        assert!(
            !state.clear_if_token(3),
            "a stale lower pinned to the kept pair cleared the claim"
        );
        assert!(
            !state.clear_for_failure(Some(5), Some(2), 3),
            "a stale failure pinned to the kept pair cleared the claim",
        );
        assert!(
            !state.clear_for_failure(None, None, 3),
            "an identity-less failure pinned to the kept pair cleared the claim",
        );
        assert_eq!(
            (state.id, state.tab, state.token, state.shown),
            (Some(5), Some(2), Some(4), true),
            "a stale lower moved the claimed viewer",
        );
        assert!(state.clear_if_token(4), "the claimed attach's own refusal did not lower it");

        let mut unpaired = State::fresh();
        unpaired.attach(5, 2, 3);
        unpaired.shown = true;
        unpaired.claim_token(4);
        assert!(
            unpaired.clear_for_failure(None, None, 4),
            "an identity-less failure did not lower a claimed viewer",
        );
        assert!(!unpaired.shown, "the identity-less failure left the claimed overlay up");
    }

    /// **An identity-less failure pinned to the installed pair's generation
    /// leaves a pending claim's viewer alone.** After a connect or lower the
    /// viewer still holds the old pair and token, and the next claim stamps
    /// its token while the push has not named the new pair: a failure
    /// naming no identity pins its lower to the installed pair's generation,
    /// which the token check refuses, so the claimed viewer survives.
    #[test]
    fn an_identityless_failure_pinned_to_the_installed_pairs_generation_leaves_the_claim_alone() {
        let mut state = State::fresh();
        state.attach(5, 2, 3);
        state.shown = true;
        state.claim_token(5);
        assert!(
            !state.clear_for_failure(None, None, 3),
            "an identity-less failure pinned to the installed pair cleared the claim",
        );
        assert_eq!(
            (state.id, state.tab, state.token, state.shown),
            (Some(5), Some(2), Some(5), true),
            "the refused identity-less failure moved the claimed viewer",
        );
        assert!(
            state.clear_for_failure(None, None, 5),
            "the claimed attach's own identity-less failure did not lower it",
        );
        assert!(!state.shown, "the claimed attach's identity-less failure left the overlay up");
    }

    /// **A claimed attach resets the frame sequence when its push lands.** An
    /// old-pair frame committed during the claim-to-push window must not
    /// poison the new attach's sequence: the push clears the pending pair and
    /// starts the new attach's frame numbers from the first one.
    #[test]
    fn claimed_attach_resets_the_frame_sequence_when_its_push_lands() {
        let mut state = State::fresh();
        state.attach(5, 2, 3);
        state.claim_token(4);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let stored = state.commit_frame(ticket, 5, 2, 7, empty_frame(5, 2));
        assert!(matches!(stored, FrameCommit::Stored { draw: false }), "the old-pair frame stores");
        assert_eq!(state.frame_seq, Some(7), "the old-pair frame set the kept sequence");

        state.attach(5, 2, 4);
        let ticket = match state.begin_frame(5, 2) {
            FrameStart::Decode(ticket) => ticket,
            FrameStart::Other => panic!("the viewed tab decodes"),
        };
        let outcome = state.commit_frame(ticket, 5, 2, 1, empty_frame(5, 2));
        assert!(
            matches!(outcome, FrameCommit::Stored { draw: false }),
            "the claimed attach's push kept the old sequence and dropped frame 1",
        );
        assert_eq!(state.frame_seq, Some(1), "frame 1 is the claimed attach's kept sequence");
    }

    /// **A failure's lower leaves another tab's viewer and a newer attach's
    /// alone.** The message carries the failed tab's identity, and the
    /// viewer's own token pins it against a later attach that installed
    /// after the failure was read.
    #[test]
    fn a_failure_lower_leaves_another_tab_and_a_newer_attach_alone() {
        let mut state = State::fresh();
        state.attach(5, 2, 4);
        assert!(
            !state.clear_for_failure(Some(5), Some(3), 4),
            "another tab's failure lowered the viewer",
        );
        assert!(
            !state.clear_for_failure(Some(5), Some(2), 3),
            "a stale attach's failure lowered a newer attach's viewer",
        );
        assert_eq!((state.id, state.tab, state.token), (Some(5), Some(2), Some(4)));
        assert!(
            state.clear_for_failure(Some(5), Some(2), 4),
            "the viewed tab's own failure lowers its viewer",
        );
        assert_eq!((state.id, state.tab, state.token), (None, None, None));

        state.attach(5, 2, 5);
        assert!(
            state.clear_for_failure(None, None, 5),
            "a failure with no identity belongs to the surface that asked",
        );
        assert!(state.id.is_none());
    }

    /// **An earlier refusal's lower never clears a later attach's viewer.**
    /// The bridge releases its guard before lowering, so the pin lives in the
    /// viewer's own state: a viewer whose token is newer than the refusal's
    /// belongs to an attach that started after it.
    #[test]
    fn a_stale_lower_leaves_a_newer_attachs_viewer_alone() {
        let mut state = State::fresh();
        state.token = Some(4);
        state.id = Some(5);
        state.tab = Some(2);
        assert!(!state.clear_if_token(3), "an older refusal cleared a newer attach's viewer");
        assert_eq!((state.id, state.tab, state.token), (Some(5), Some(2), Some(4)));

        assert!(state.clear_if_token(4), "the attach's own refusal lowers its viewer");
        assert_eq!((state.id, state.tab, state.token), (None, None, None));

        state.token = Some(5);
        state.id = Some(5);
        state.tab = Some(2);
        assert!(!state.clear_if_token(4), "a stale refusal cleared an attach that landed after it");
        assert_eq!((state.id, state.tab, state.token), (Some(5), Some(2), Some(5)));
    }

    /// **The two holder strings name the panes they say.** The page sends
    /// `bar` for the webview and `page` for the picture, and a swapped pair
    /// would move the keyboard to the wrong one with every other test green.
    #[test]
    fn the_holder_strings_name_the_panes_they_say() {
        assert_eq!(pane_of("bar"), Some(KeyboardHolder::Bar), "bar is the webview");
        assert_eq!(pane_of("page"), Some(KeyboardHolder::Page), "page is the picture");
        assert_eq!(pane_of("Bar"), None, "the wire is lower case, and a typo moves nothing");
        assert_eq!(pane_of(""), None);
    }

    /// **A frame for another tab never paints, and the first picture is
    /// adopted.** The desktop overlay draws one tab at a time, so a frame
    /// that names another tab is another page's picture; the first frame
    /// may beat the attach's own frame, and dropping it left a still page
    /// dark for ever.
    #[test]
    fn a_frame_belongs_to_the_tab_that_attached() {
        assert_eq!(belongs(Some(5), Some(2), 5, 2), Belonging::Mine, "the viewed tab's frame");
        assert_eq!(belongs(Some(5), Some(2), 5, 3), Belonging::Other, "another tab's frame");
        assert_eq!(belongs(Some(5), Some(2), 6, 2), Belonging::Other, "another profile's frame");
        assert_eq!(belongs(None, None, 5, 2), Belonging::Adopt, "the first frame is the tab's");
        assert_eq!(belongs(Some(5), None, 5, 2), Belonging::Adopt, "a half-named viewer adopts");
    }

    /// **A frame the desktop viewer cannot read is said at a level the
    /// client keeps** - a short header and a decode failure alike. Both were
    /// at `debug`, which the directives' `Info` baseline never writes to
    /// `forge.log`.
    #[test]
    fn an_unreadable_relayed_frame_is_said_at_info() {
        let _held = crate::log_capture::capture();
        super::short_frame(7);
        super::undecodable_frame(3, 4, 800, 600, 42);
        let lines = crate::log_capture::lines();
        assert!(
            lines.iter().any(|line| {
                line.contains("client_browser_frame_undecodable") && line.contains("7 bytes")
            }),
            "the short header is named: {lines:?}",
        );
        assert!(
            lines.iter().any(|line| {
                line.contains("client_browser_frame_undecodable")
                    && line.contains("profile 3")
                    && line.contains("tab 4")
                    && line.contains("800x600")
                    && line.contains("42 bytes")
            }),
            "the decode failure names the profile and its size: {lines:?}",
        );
    }
}
