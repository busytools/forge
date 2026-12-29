//! The workspace side of the browser family: the production facade the tools
//! call, over the server's browser fleet, and the hand-off that parks on the
//! person.

use std::sync::Arc;

use async_trait::async_trait;
use forge_browser::tools::facade::{BrowserFacade, NO_BROWSER_HOST};
use forge_primitives::SessionSlot;
use forge_primitives::browser::{BrowserPart, HandOffAnswer, HandOffEnding, HandOffSource};
use serde_json::Value;

use crate::workspace::Workspace;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::testing::StubHost;
    use serde_json::json;
    use tokio::sync::mpsc;

    fn seat() -> SessionSlot {
        SessionSlot::from_str_for_test("caller")
    }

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

    /// A listener is present and every utterance queues: the build test
    /// needs the family enabled, not an engine.
    struct SilentSink;
    impl crate::voice::AudioSink for SilentSink {
        fn push(&self, _seat: &SessionSlot, _chunk: forge_tts::Chunk) {}
    }

    struct SilentNotes;
    impl crate::voice::NoteDispatch for SilentNotes {
        fn note(&self, _seat: &SessionSlot, _text: &str) {}
    }

    fn silent_voice() -> Arc<crate::voice::VoiceService> {
        Arc::new(crate::voice::VoiceService::new(
            Arc::new(|| Err("no model loads in this test".to_owned())),
            crate::voice::VoiceSettings::default(),
            Arc::new(SilentSink),
            Arc::new(SilentNotes),
        ))
    }

    /// **The whole seam, from a tool call to the fleet the server installs.**
    /// A tool driven through the built server is answered by the host
    /// installed on the workspace, so a facade reading a fleet of its own
    /// fails here rather than shipping as every browser tool answering the
    /// no-host refusal while a fleet runs beside it.
    #[tokio::test]
    async fn a_tool_driven_through_the_server_reaches_the_installed_host() {
        use crate::mcp::gotify::facade::MockGotifyFacade;
        use crate::mcp::peers::facade::MockWorkspaceFacade;
        use crate::mcp::review::facade::MockReviewFacade;
        use crate::mcp::tasks::facade::MockTasksFacade;
        use crate::mcp::threads::facade::MockThreadFacade;
        use crate::mcp_host::documents::ProdDocumentFacade;
        use crate::mcp_host::settings::ProdSettingsFacade;
        use forge_terminal::tools::facade::MockTerminalFacade;
        use forge_tools::cron::CronTools;
        use forge_tools::cron::facade::MockCronFacade;
        use forge_tools::slack::SlackTools;
        use forge_tools::slack::facade::MockSlackFacade;

        let (workspace, _updates) = crate::workspace::Workspace::testing_stub();
        let (calls, mut heard) = mpsc::unbounded_channel();
        workspace
            .install_browser_host(std::sync::Arc::new(crate::browser::testing::StubHost { calls }));

        let catalogue = crate::mcp::build_forge_catalogue(
            crate::mcp::ForgeServerFacades {
                workspace: MockWorkspaceFacade::new().into_arc(),
                threads: MockThreadFacade::new().into_arc(),
                // The exact composition the spawn uses.
                browser: ProdBrowserFacade::from_workspace(&workspace),
                terminal: MockTerminalFacade::new().into_arc(),
                documents: ProdDocumentFacade::from_workspace(&workspace),
                review: MockReviewFacade::new().into_arc(),
                cron: Arc::new(CronTools::new(MockCronFacade::new().into_arc(), seat())),
                gotify: MockGotifyFacade::new().into_arc(),
                slack: Arc::new(SlackTools::new(MockSlackFacade::new().into_arc(), seat())),
                settings: ProdSettingsFacade::from_arc(&workspace),
                vault: None,
                tasks: MockTasksFacade::new().into_arc(),
                systemone: None,
                voice: silent_voice(),
            },
            &seat(),
            crate::protocol::SessionKind::Thread,
        );

        let reply =
            forge_sdk::host_tools::HostToolProvider::call(&*catalogue, "browser_close", json!({}))
                .await;

        let heard = heard.try_recv().expect(
            "the call reached the installed host rather than the tool answering without one",
        );
        assert_eq!(heard.0, "browser_close", "and names the tool that was called");
        assert!(!reply.is_error, "the tool answered: {reply:?}");
        let answer: String = reply
            .content
            .iter()
            .map(|block| match block {
                forge_sdk::host_tools::HostToolContentBlock::Text { text } => text.as_str(),
                forge_sdk::host_tools::HostToolContentBlock::Image { .. } => "",
            })
            .collect();
        assert!(
            answer.contains("clicked"),
            "the tool's answer is the host's parts, so the call reached it: {answer}",
        );
        assert!(!answer.contains("no browser-capable client"), "{answer}");
    }
}
