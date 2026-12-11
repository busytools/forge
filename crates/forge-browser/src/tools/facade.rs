//! The narrow surface the browser tools call: one call, sent to the server's
//! browser fleet.
//!
//! The provider holds an [`BrowserFacade`], so its tests drive a
//! `MockBrowserFacade` instead of a live fleet.

use async_trait::async_trait;
use forge_primitives::SessionSlot;
use forge_primitives::browser::{BrowserPart, HandOffEnding};
use serde_json::Value;

#[cfg(any(test, feature = "testing"))]
use std::sync::Arc;

/// The error a browser tool answers with when the workspace has no fleet.
pub const NO_BROWSER_HOST: &str = "this server has no browser host installed";

/// The fleet, as one tool call sees it.
#[async_trait]
pub trait BrowserFacade: Send + Sync {
    /// Run one browser tool through the server's fleet, answering with the
    /// parts it returned or the reason the call failed.
    async fn call(
        &self,
        seat: &SessionSlot,
        tool: &str,
        args: Value,
    ) -> Result<Vec<BrowserPart>, String>;

    /// Ask the person at a client to act in one of the seat's browser tabs,
    /// and wait for their word. `tab` is the page id the tool listed; the
    /// fleet resolves it to the tab it raises.
    ///
    /// **No timeout.** The ask dock's own timelines say a held prompt sits for
    /// hours, and the session is meant to wait as long as it takes; the one
    /// refusal that does not wait is a stream nobody can answer on, which
    /// fails closed rather than parking the session on a prompt no view can
    /// draw.
    async fn hand_off(
        &self,
        seat: &SessionSlot,
        reason: &str,
        tab: &str,
    ) -> Result<HandOffEnding, String>;
}

/// Mock for the tools' unit tests: captures what a call carried and answers
/// with a preloaded outcome.
#[cfg(any(test, feature = "testing"))]
pub struct MockBrowserFacade {
    /// Captured `(tool, args)` calls.
    pub calls: parking_lot::Mutex<Vec<(String, Value)>>,
    /// The seat each call was made for, so a caller sending the wrong one is a
    /// failed assertion rather than a silent mismatch.
    pub seats: parking_lot::Mutex<Vec<SessionSlot>>,
    /// The outcome every call answers with.
    pub answer: parking_lot::Mutex<Result<Vec<BrowserPart>, String>>,
    /// What `hand_off` answers with, and what it was asked.
    pub hand_off_answer: parking_lot::Mutex<Result<HandOffEnding, String>>,
    /// Each hand-off's `(reason, page id)`.
    pub hand_offs: parking_lot::Mutex<Vec<(String, String)>>,
}

#[cfg(any(test, feature = "testing"))]
impl MockBrowserFacade {
    pub fn new() -> Self {
        Self {
            calls: parking_lot::Mutex::new(Vec::new()),
            seats: parking_lot::Mutex::new(Vec::new()),
            answer: parking_lot::Mutex::new(Ok(vec![BrowserPart::Text {
                text: "done".to_owned(),
            }])),
            hand_off_answer: parking_lot::Mutex::new(Ok(HandOffEnding::Done)),
            hand_offs: parking_lot::Mutex::new(Vec::new()),
        }
    }

    pub fn into_arc(self) -> Arc<dyn BrowserFacade> {
        Arc::new(self)
    }
}

#[cfg(any(test, feature = "testing"))]
impl Default for MockBrowserFacade {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "testing"))]
#[async_trait]
impl BrowserFacade for MockBrowserFacade {
    async fn call(
        &self,
        seat: &SessionSlot,
        tool: &str,
        args: Value,
    ) -> Result<Vec<BrowserPart>, String> {
        self.seats.lock().push(seat.clone());
        self.calls.lock().push((tool.to_owned(), args));
        self.answer.lock().clone()
    }

    async fn hand_off(
        &self,
        seat: &SessionSlot,
        reason: &str,
        tab: &str,
    ) -> Result<HandOffEnding, String> {
        self.seats.lock().push(seat.clone());
        self.hand_offs.lock().push((reason.to_owned(), tab.to_owned()));
        self.hand_off_answer.lock().clone()
    }
}
