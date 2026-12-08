//! The narrow surface the browser tools call: one call, sent to the server's
//! browser fleet.
//!
//! Mirrors [`crate::mcp::review::facade`]: the `Tool` impls hold an
//! `Arc<dyn BrowserFacade>` so their tests drive a `MockBrowserFacade`
//! instead of a live fleet.

use std::sync::Arc;

use async_trait::async_trait;
use forge_primitives::SessionSlot;
use forge_primitives::browser::{BrowserPart, HandOffAnswer, HandOffEnding, HandOffSource};
use serde_json::Value;

use crate::browser::NO_BROWSER_HOST;
use crate::workspace::Workspace;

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

/// Production impl: the server's fleet, and the workspace itself for the one
/// tool that parks on the person rather than on the browser.
pub struct ProdBrowserFacade {
    workspace: std::sync::Weak<Workspace>,
}

impl ProdBrowserFacade {
    pub fn from_workspace(workspace: &Arc<Workspace>) -> Arc<dyn BrowserFacade> {
        Arc::new(Self { workspace: Arc::downgrade(workspace) })
    }
}

#[async_trait]
impl BrowserFacade for ProdBrowserFacade {
    async fn call(
        &self,
        seat: &SessionSlot,
        tool: &str,
        args: Value,
    ) -> Result<Vec<BrowserPart>, String> {
        // **Read at call time**: the fleet is installed onto the workspace
        // after boot wiring, and a facade holding the port from construction
        // would answer every call from the state before it.
        match self.workspace.upgrade().and_then(|workspace| workspace.browser_host()) {
            Some(host) => host.call(seat, tool, args).await,
            None => Err(NO_BROWSER_HOST.to_owned()),
        }
    }

    async fn hand_off(
        &self,
        seat: &SessionSlot,
        reason: &str,
        tab: &str,
    ) -> Result<HandOffEnding, String> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Err("the workspace went away before the hand-off was staged".to_owned());
        };
        let (id, answer) = workspace.register_browser_hand_off(seat, reason, tab).await?;
        let guard =
            ResolveHandOffOnDrop { workspace: Arc::clone(&workspace), id, caller: seat.clone() };
        let ending = answer.await.map_err(|_| {
            // The fail-closed read: the stream could not take the update, so
            // no view can show the dock - and holding the session on a prompt
            // nobody can answer would park it forever.
            "no attached client can show the browser hand-off".to_owned()
        })?;
        drop(guard);
        Ok(ending)
    }
}

/// Resolves a parked hand-off when the awaiting handler goes - a session that
/// died mid-wait, never a decision. A resolve that already happened makes the
/// drop a no-op, which is why the approved path can just let it fall.
struct ResolveHandOffOnDrop {
    workspace: Arc<Workspace>,
    id: uuid::Uuid,
    caller: SessionSlot,
}

impl Drop for ResolveHandOffOnDrop {
    fn drop(&mut self) {
        self.workspace.resolve_browser_hand_off(
            self.id,
            &self.caller,
            HandOffAnswer {
                ending: HandOffEnding::Abandoned,
                source: HandOffSource::Abandoned,
                client: None,
            },
        );
    }
}

/// Mock for the tools' unit tests: captures what a call carried and answers
/// with a preloaded outcome.
#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::testing::StubHost;
    use tokio::sync::mpsc;

    /// The production facade is the server's fleet: one call out, the host's
    /// answer back, with the tool and args it was called with.
    #[tokio::test]
    async fn the_production_facade_sends_the_call_to_the_installed_host() {
        let (workspace, _rx) = Workspace::testing_stub();
        let (calls, mut heard) = mpsc::unbounded_channel();
        workspace.install_browser_host(Arc::new(StubHost { calls }));
        let facade = ProdBrowserFacade::from_workspace(&workspace);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        let answer =
            facade.call(&seat, "browser_click", serde_json::json!({ "target": "e5" })).await;

        assert_eq!(
            heard.try_recv(),
            Ok(("browser_click".to_owned(), serde_json::json!({ "target": "e5" }))),
            "the host is told which tool, with its arguments verbatim",
        );
        assert_eq!(answer, Ok(vec![BrowserPart::Text { text: "clicked".to_owned() }]));
    }

    /// **The waiter going away is its own ending.** A session that dies (or a
    /// handler dropped mid-wait) must clear the registry and tell the views
    /// which ending took the hand-off, rather than leaving a dock up for a
    /// prompt no answer can reach.
    #[tokio::test]
    async fn a_hand_off_waiter_that_dies_is_reported_as_abandoned() {
        let (workspace, mut rx) = Workspace::testing_stub();
        let (calls, _heard) = mpsc::unbounded_channel();
        workspace.install_browser_host(Arc::new(StubHost { calls }));
        let facade = ProdBrowserFacade::from_workspace(&workspace);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            let seat = seat.clone();
            async move { facade.hand_off(&seat, "solve the CAPTCHA", "T2").await }
        });
        // The hand-off lands in the registry, which is what the blocked call
        // just did.
        for _ in 0..200 {
            if workspace.browser_handoffs.lock().keys().next().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            workspace.browser_handoffs.lock().keys().next().is_some(),
            "the blocked call parked a hand-off",
        );

        task.abort();
        let _ = task.await;

        let mut resolved = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            if let crate::protocol::SessionUpdate::BrowserHandOffResolved { answer, .. } =
                &*frame.update
            {
                resolved.push(answer.ending);
            }
        }
        assert_eq!(
            resolved,
            vec![HandOffEnding::Abandoned],
            "a dropped waiter clears the registry and says which ending took the hand-off",
        );
        assert!(workspace.browser_handoffs.lock().is_empty(), "and leaves nothing registered");
    }

    /// With no fleet on the workspace, the facade answers the named refusal
    /// rather than inventing one of its own.
    #[tokio::test]
    async fn a_workspace_with_no_host_refuses_by_name() {
        let (workspace, _rx) = Workspace::testing_stub();
        let facade = ProdBrowserFacade::from_workspace(&workspace);
        let refused = facade
            .call(
                &SessionSlot::orchestrator("TestOrg", "proj"),
                "browser_close",
                serde_json::json!({}),
            )
            .await;
        assert_eq!(refused, Err(crate::browser::NO_BROWSER_HOST.to_owned()));
    }

    /// **A hand-off on a tab that is not the session's never reaches a
    /// person.** The fleet's refusal is the tool call's, and no ask is
    /// parked or drawn.
    #[tokio::test]
    async fn a_hand_off_on_an_unknown_tab_is_refused_by_name() {
        let (workspace, mut rx) = Workspace::testing_stub();
        let (calls, _heard) = mpsc::unbounded_channel();
        workspace.install_browser_host(Arc::new(StubHost { calls }));
        let facade = ProdBrowserFacade::from_workspace(&workspace);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        let refused = facade.hand_off(&seat, "look at this", "gone").await;

        assert_eq!(refused, Err("no tab has the page id 'gone'".to_owned()));
        assert!(workspace.browser_handoffs.lock().is_empty(), "nothing is parked");
        assert!(rx.try_recv().is_err(), "and no view is told to draw a dock");
    }
}
