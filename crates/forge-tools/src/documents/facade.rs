//! The narrow surface the document tool calls: one verb, the host's own
//! read-and-raise. The production impl lives in the workspace's `mcp_host`
//! and the mock below lets the tool tests drive a hand-off instead of a
//! live workspace.
//!
//! Mirrors the browser family's facade: the `Tool` impl holds an
//! `Arc<dyn DocumentFacade>` so its tests drive a `MockDocumentFacade`
//! instead of a live workspace.

#[cfg(any(test, feature = "testing"))]
use std::sync::Arc;

use async_trait::async_trait;
use forge_primitives::SessionSlot;
use forge_primitives::document::DocumentHandOffEnding;

/// The hand-off, as one tool call sees it.
#[async_trait]
pub trait DocumentFacade: Send + Sync {
    /// Read the document out of `seat`'s own tree or its project's
    /// `document_roots`, ask the clients drawing that seat to open it, and
    /// **park until the reader answers** - answering with the resolved
    /// path and the ending the park released on. `reason` is what the
    /// session needs done, in its own words, carried on the ask the card
    /// draws.
    ///
    /// A refused read raises nothing and parks on nothing; with no client
    /// attached the ask simply waits for one.
    async fn hand_off(
        &self,
        seat: &SessionSlot,
        path: &str,
        reviewable: bool,
        reason: &str,
    ) -> Result<(String, DocumentHandOffEnding), String>;
}

/// Mock for the tool's unit tests: captures what a call carried and answers
/// with a preloaded outcome.
#[cfg(any(test, feature = "testing"))]
pub struct MockDocumentFacade {
    /// Captured `(path, reviewable, reason)` calls.
    pub calls: parking_lot::Mutex<Vec<(String, bool, String)>>,
    /// The seat each call was made for, so a caller sending the wrong one is
    /// a failed assertion rather than a silent mismatch.
    pub seats: parking_lot::Mutex<Vec<SessionSlot>>,
    /// The outcome every call answers with.
    pub answer: parking_lot::Mutex<Result<(String, DocumentHandOffEnding), String>>,
}

#[cfg(any(test, feature = "testing"))]
impl MockDocumentFacade {
    pub fn new() -> Self {
        Self {
            calls: parking_lot::Mutex::new(Vec::new()),
            seats: parking_lot::Mutex::new(Vec::new()),
            answer: parking_lot::Mutex::new(Ok((
                "/proj/docs/readme.md".to_owned(),
                DocumentHandOffEnding::Approve { review_id: None, note: None },
            ))),
        }
    }

    pub fn into_arc(self) -> Arc<dyn DocumentFacade> {
        Arc::new(self)
    }
}

#[cfg(any(test, feature = "testing"))]
impl Default for MockDocumentFacade {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "testing"))]
#[async_trait]
impl DocumentFacade for MockDocumentFacade {
    async fn hand_off(
        &self,
        seat: &SessionSlot,
        path: &str,
        reviewable: bool,
        reason: &str,
    ) -> Result<(String, DocumentHandOffEnding), String> {
        self.seats.lock().push(seat.clone());
        self.calls.lock().push((path.to_owned(), reviewable, reason.to_owned()));
        self.answer.lock().clone()
    }
}
