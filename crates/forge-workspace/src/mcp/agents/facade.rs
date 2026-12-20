//! The seam between the merged `agents__*` family and the two engines
//! it drives. Every verb that takes a target resolves it here, so the
//! routing rule lives in one place rather than at each call site.

use std::sync::Arc;

use crate::SessionSlot;
use crate::mcp::agents::target::{AgentTarget, ORCHESTRATOR_LABEL};
use crate::mcp::peers::facade::{DeliverError, WorkspaceFacade};
use crate::mcp::threads::facade::{
    ThreadDeliverError, ThreadFacade, ThreadOrchestratorDeliverError,
};
use crate::peers::WrappedPrompt;

/// The two engines, both held: a target inside the caller's project is
/// served by the threads engine and one outside it by the peers
/// engine. Keeping both is what makes this a dispatcher rather than a
/// third implementation.
pub struct AgentDispatcher {
    peers: Arc<dyn WorkspaceFacade>,
    threads: Arc<dyn ThreadFacade>,
}

impl AgentDispatcher {
    pub fn new(peers: Arc<dyn WorkspaceFacade>, threads: Arc<dyn ThreadFacade>) -> Self {
        Self { peers, threads }
    }

    /// The cross-project engine, for listing configured projects and
    /// reading the caller's own identity.
    pub fn peers(&self) -> &Arc<dyn WorkspaceFacade> {
        &self.peers
    }

    /// The in-project engine, for the caller's own threads and every
    /// thread lifecycle verb.
    pub fn threads(&self) -> &Arc<dyn ThreadFacade> {
        &self.threads
    }

    /// Hand `wrapped` to `target`'s seat. The engine's own answer is
    /// whether the message was accepted, not whether it was read, so a
    /// success says nothing more than that.
    ///
    /// Three of the four paths are the ones the two families already
    /// had, unchanged. The fourth is the reach the merge adds: a
    /// thread address in another project, which the peers engine
    /// cannot serve because it resolves a project to that project's
    /// own agent.
    pub async fn deliver(
        &self,
        caller: &SessionSlot,
        target: &AgentTarget,
        wrapped: WrappedPrompt,
    ) -> Result<(), String> {
        let own_project = target.org() == caller.org() && target.project() == caller.project();
        if own_project {
            return self.deliver_within_own_project(caller, target, wrapped).await;
        }
        if target.label() == ORCHESTRATOR_LABEL {
            return match self.peers.deliver_peer_prompt(caller, target.project(), wrapped) {
                Ok(()) => Ok(()),
                Err(DeliverError::UnknownTarget { .. }) => Err(format!(
                    "project '{}' is no longer reachable; call agents__list with \
                     `all_projects: true` to see who you can reach.",
                    target.project(),
                )),
                Err(DeliverError::DispatchFailed { message }) => Err(format!(
                    "project '{}' did not take the message ({message}). Nothing was delivered, \
                     so do not wait on an answer from it.",
                    target.project(),
                )),
            };
        }
        match self
            .threads
            .deliver_thread_prompt_to_project(
                caller,
                target.org(),
                target.project(),
                target.label(),
                wrapped,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(err) => Err(thread_deliver_message(target, &err)),
        }
    }

    async fn deliver_within_own_project(
        &self,
        caller: &SessionSlot,
        target: &AgentTarget,
        wrapped: WrappedPrompt,
    ) -> Result<(), String> {
        if target.label() == ORCHESTRATOR_LABEL {
            return match self.threads.deliver_prompt_to_orchestrator(caller, wrapped).await {
                Ok(_) => Ok(()),
                Err(err) => Err(orchestrator_deliver_message(&err)),
            };
        }
        match self.threads.deliver_thread_prompt(caller, target.label(), wrapped).await {
            Ok(_) => Ok(()),
            Err(err) => Err(thread_deliver_message(target, &err)),
        }
    }
}

fn thread_deliver_message(target: &AgentTarget, err: &ThreadDeliverError) -> String {
    match err {
        ThreadDeliverError::UnknownLabel { project_key, label } => format!(
            "thread '{label}' is not available (no live thread by that label in '{project_key}', \
             the project you addressed as '{}'/'{}'). Call agents__list with `all_projects: \
             true` for the live threads.",
            target.org(),
            target.project(),
        ),
        ThreadDeliverError::NotLive { project_key, label } => format!(
            "thread '{label}' in '{project_key}' is not live - its row is kept because it \
             crashed or was closed, so the message did not land. Nothing was delivered; \
             respawn the label (agents__spawn with resume_session) if you need it back.",
        ),
        ThreadDeliverError::DispatchFailed { message } => format!(
            "thread '{}' did not take the message ({message}). Nothing was delivered, so do not \
             wait on an answer from it; check agents__list with `all_projects: true` and send \
             again if the label is still there.",
            target.label(),
        ),
    }
}

/// `label` naming a project's own agent is thread-only addressing: an
/// orchestrator has no orchestrator above it to talk back to.
fn orchestrator_deliver_message(err: &ThreadOrchestratorDeliverError) -> String {
    match err {
        ThreadOrchestratorDeliverError::UnknownCaller => {
            "could not resolve caller to a known session (forge bug)".to_owned()
        }
        ThreadOrchestratorDeliverError::OrchestratorCallerHasNoOrchestrator => {
            "the label 'orchestrator' addresses your own project's agent, which is thread-only: this \
             session IS that agent, so it has nothing above it. Address another project by its \
             org and project name instead."
                .to_owned()
        }
        ThreadOrchestratorDeliverError::OrchestratorGone => {
            "your orchestrator is not available (its session closed since this thread was spawned)."
                .to_owned()
        }
        ThreadOrchestratorDeliverError::DispatchFailed { message } => format!(
            "your orchestrator's session did not take the message ({message}). Nothing was delivered, so \
             do not wait on an answer; send again if the orchestrator is still up."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectKey;
    use crate::mcp::peers::facade::MockWorkspaceFacade;
    use crate::mcp::threads::facade::{CallerProject, MockThreadFacade};
    use crate::peers::{MessageId, PeerLiveness, PeerStatus, WrappedKind};
    use forge_primitives::{ThreadLiveness, ThreadStatus};

    /// Two projects: the caller's own (`acme`/`core`) and another
    /// (`other`/`proj`). The other project has an orchestrator and one thread.
    fn host() -> (Arc<MockWorkspaceFacade>, Arc<MockThreadFacade>, AgentDispatcher) {
        let peers = Arc::new(MockWorkspaceFacade::new());
        peers.peers.lock().extend([configured("acme", "core"), configured("other", "proj")]);
        let threads = Arc::new(MockThreadFacade::new());
        // `core` is the caller's project key; `proj` names the other
        // project, which the project-keyed delivery resolves by name.
        threads.threads.lock().insert("core".to_owned(), vec![thread("acme", "core", "w1")]);
        threads.threads.lock().insert("proj".to_owned(), vec![thread("other", "proj", "w1")]);
        let dispatcher = AgentDispatcher::new(
            Arc::clone(&peers) as Arc<dyn WorkspaceFacade>,
            Arc::clone(&threads) as Arc<dyn ThreadFacade>,
        );
        (peers, threads, dispatcher)
    }

    #[tokio::test]
    async fn a_project_name_the_caller_shares_with_another_org_is_not_its_own_project() {
        // `core` exists under both orgs here, which the config loader would
        // refuse - it is the pair the dispatcher compares, and this is
        // that comparison on its own rather than a state forge can reach.
        let (peers, _threads, dispatcher) = host();
        let caller = SessionSlot::orchestrator("acme", "core");
        dispatcher
            .deliver(&caller, &target("other", "core", None), message())
            .await
            .expect("core is configured under other");
        assert_eq!(peers.deliver_calls.lock().len(), 1, "the peers engine carried it");
    }

    fn configured(org: &str, name: &str) -> PeerStatus {
        PeerStatus {
            name: name.to_owned(),
            org: org.to_owned(),
            path: std::path::PathBuf::from(format!("/tmp/{name}")),
            status: PeerLiveness::Running,
            spawned_at: None,
        }
    }

    fn thread(org: &str, project: &str, label: &str) -> ThreadStatus {
        ThreadStatus {
            label: label.to_owned(),
            charter: format!("{label}'s charter"),
            status: ThreadLiveness::Running,
            session_id: format!("{label}-session"),
            slot: SessionSlot::thread(org, project, label),
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator(org, project),
            diagnostic: None,
            heal_attempt: None,
            heal_next_at: None,
            activity: None,
        }
    }

    fn target(org: &str, project: &str, label: Option<&str>) -> AgentTarget {
        AgentTarget::parse(&configured_projects(), org, project, label).expect("configured project")
    }

    /// `core` exists twice, under two orgs, so a target that resolves by
    /// project name alone is distinguishable from one that needs its org.
    fn configured_projects() -> Vec<PeerStatus> {
        vec![configured("acme", "core"), configured("other", "proj"), configured("other", "core")]
    }

    fn message() -> WrappedPrompt {
        WrappedPrompt {
            id: MessageId::mint(),
            kind: WrappedKind::Message,
            sender_name: "orchestrator".to_owned(),
            sender_org: "Personal".to_owned(),
            body: "hi".to_owned(),
        }
    }

    fn caller_in_own_project(threads: &MockThreadFacade) -> SessionSlot {
        let slot = SessionSlot::orchestrator("acme", "core");
        threads.callers.lock().insert(
            slot.clone(),
            CallerProject { project_key: ProjectKey::new("core"), is_orchestrator: true },
        );
        slot
    }

    #[tokio::test]
    async fn a_thread_in_the_callers_own_project_goes_through_the_threads_engine() {
        let (peers, threads, dispatcher) = host();
        let caller = caller_in_own_project(&threads);
        dispatcher
            .deliver(&caller, &target("acme", "core", Some("w1")), message())
            .await
            .expect("w1 is live in the caller's project");

        assert_eq!(threads.deliver_calls.lock().len(), 1, "the threads engine carried it");
        assert!(peers.deliver_calls.lock().is_empty(), "the peers engine was not used");
    }

    #[tokio::test]
    async fn another_projects_agent_goes_through_the_peers_engine() {
        let (peers, threads, dispatcher) = host();
        let caller = caller_in_own_project(&threads);
        dispatcher
            .deliver(&caller, &target("other", "proj", None), message())
            .await
            .expect("proj is a configured project");

        assert_eq!(peers.deliver_calls.lock().len(), 1, "the peers engine carried it");
        assert!(threads.deliver_calls.lock().is_empty(), "the threads engine was not used");
    }

    #[tokio::test]
    async fn a_named_thread_in_another_project_goes_through_the_threads_engine() {
        // The reach the merge adds: a slot, not a project orchestrator, may be
        // the target from anywhere.
        let (peers, threads, dispatcher) = host();
        let caller = caller_in_own_project(&threads);
        dispatcher
            .deliver(&caller, &target("other", "proj", Some("w1")), message())
            .await
            .expect("w1 is live in proj");

        let calls = threads.deliver_to_project_calls.lock();
        assert_eq!(calls.len(), 1, "the threads engine carried it, keyed to the target project");
        assert_eq!(calls[0].caller, caller, "addressed from the calling slot");
        assert_eq!(calls[0].org, "other", "addressed by the target's org");
        assert_eq!(calls[0].project, "proj", "addressed by the target's project");
        assert_eq!(calls[0].label, "w1", "addressed by the target's label");
        assert!(peers.deliver_calls.lock().is_empty(), "the peers engine was not used");
    }

    #[tokio::test]
    async fn a_label_that_is_not_live_is_refused_rather_than_dropped() {
        let (_peers, threads, dispatcher) = host();
        let caller = caller_in_own_project(&threads);
        let err = dispatcher
            .deliver(&caller, &target("other", "proj", Some("ghost")), message())
            .await
            .expect_err("no live thread by that label");
        assert!(err.contains("ghost"), "the refusal names the label: {err}");
    }

    /// **A refused delivery tells the caller nothing was delivered.** The
    /// handler's refusal is not an ambiguous failure; waiting on an answer
    /// from a project that never took the message is exactly the overclaim
    /// (#2342).
    #[tokio::test]
    async fn a_refused_delivery_says_nothing_was_delivered() {
        let (peers, threads, dispatcher) = host();
        let caller = caller_in_own_project(&threads);
        *peers.force_deliver_error.lock() = Some(DeliverError::DispatchFailed {
            message: "the target's running session did not take the message (closed)".to_owned(),
        });
        let err = dispatcher
            .deliver(&caller, &target("other", "proj", None), message())
            .await
            .expect_err("the handler refused the delivery");
        assert!(
            err.contains("Nothing was delivered, so do not wait on an answer from it."),
            "the caller-facing sentence says the message went nowhere: {err}",
        );
    }
}
