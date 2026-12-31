//! Shared "who's calling, and what's their project context?" helper
//! consumed by both the cross-project and the in-project facades.
//!
//! Before this helper the two facades each carried their own walk over
//! `list_projects()` and disagreed: one required the caller to be the
//! project's orchestrator session, the other walked both `live_threads` and
//! the catalog. The stricter walk was the buggy one (#298 Cause 1) -
//! a thread could not resolve its own identity. This helper
//! consolidates the lookup so both facades see the same answer.

use std::path::PathBuf;

use crate::SessionSlot;
use crate::target::ProjectKey;
use crate::views::ProjectView;
use crate::workspace::Workspace;

/// Resolved context for an incoming host-tool caller.
#[derive(Debug)]
pub(crate) struct CallerContext {
    /// The project the caller belongs to.
    pub project_key: ProjectKey,
    /// Human-readable project metadata mirrored from [`ProjectView`].
    pub project_name: String,
    pub project_org: String,
    pub project_path: PathBuf,
    /// The project's orchestrator slot. Always known: a project's orchestrator is named
    /// by the triple its spawn stated, not by whichever catalog row
    /// currently happens to look like one.
    pub orchestrator: SessionSlot,
    /// Whether an agent is pooled for that orchestrator slot right now.
    pub orchestrator_running: bool,
    /// True when `caller` itself IS the project's orchestrator session.
    pub is_orchestrator: bool,
    /// The caller's thread label when its slot names a thread, else `None`
    /// (the orchestrator slot). Derived from the slot itself, not the live
    /// thread registry, so a resumed thread keeps its identity before the
    /// registry knows it. Stamps + scopes a caller's crons.
    pub thread_label: Option<String>,
}

/// Resolve a caller's project context: the project the caller's slot
/// names, when `list_projects` still declares it. A caller whose slot
/// names no declared project resolves to nothing (a project dropped
/// from `forge.toml` since the session spawned).
pub(crate) fn caller_context(ws: &Workspace, caller: &SessionSlot) -> Option<CallerContext> {
    ws.list_projects().into_iter().find_map(|view| caller_context_in_view(ws, &view, caller))
}

/// Per-view resolution. File-private so the test mod can exercise it
/// against hand-constructed [`ProjectView`]s without going through
/// the catalog-driven [`Workspace::list_projects`] path.
///
/// The thread label comes from the caller's slot (the slot's label for a
/// thread slot, `None` for the orchestrator slot) and does not depend on
/// the live thread registry: a resumed thread whose registry entry is
/// absent still resolves its own identity.
fn caller_context_in_view(
    ws: &Workspace,
    view: &ProjectView,
    caller: &SessionSlot,
) -> Option<CallerContext> {
    if caller.org() != view.org || caller.project() != view.name {
        return None;
    }
    let thread_label = (!caller.is_orchestrator()).then(|| caller.label().to_owned());
    let is_orchestrator = caller.is_orchestrator();
    let orchestrator = SessionSlot::orchestrator(&view.org, &view.name);
    let orchestrator_running = ws.session_is_pooled(&orchestrator);
    Some(CallerContext {
        project_key: view.key.clone(),
        project_name: view.name.clone(),
        project_org: view.org.clone(),
        project_path: view.path.clone(),
        orchestrator,
        orchestrator_running,
        is_orchestrator,
        thread_label,
    })
}

/// Resolve a caller to `(project_name, team_role, durable)`. `team_role`
/// is the thread's role label from the caller's slot (`None` targets the
/// orchestrator); `durable` is true for the orchestrator or a thread with a
/// persisted row in the session store, false for a thread without one.
///
/// **A connector subscription's owner is one concept**, whichever family asks
/// (Gotify today, Slack beside it), so the shape lives here rather than in
/// either family's facade.
pub(crate) fn resolve_identity(
    ws: &Workspace,
    caller: &SessionSlot,
) -> Option<(String, Option<String>, bool)> {
    let cx = caller_context(ws, caller)?;
    let thread_label = cx.thread_label.clone();
    let dynamic_labels: Vec<String> =
        ws.thread_rows_for_project(&cx.project_key).into_iter().map(|w| w.label).collect();
    let (team_role, durable) = durable_identity(thread_label.as_deref(), &dynamic_labels);
    Some((cx.project_name, team_role, durable))
}

/// `(team_role, durable)` for a caller's thread label (`None` = the
/// orchestrator). An orchestrator is always durable and targets itself. A
/// thread is durable when its label holds a persisted row in the session
/// store, since that row is what brings it back.
fn durable_identity(
    thread_label: Option<&str>,
    dynamic_labels: &[String],
) -> (Option<String>, bool) {
    match thread_label {
        None => (None, true),
        Some(label) => {
            let durable = dynamic_labels.iter().any(|t| t == label);
            (Some(label.to_owned()), durable)
        }
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn thread_is_durable_when_persisted() {
        for (thread_label, dynamic, expected, why) in [
            (
                Some("scratch"),
                vec!["scratch".to_owned()],
                (Some("scratch".to_owned()), true),
                "a persisted thread row makes the label durable",
            ),
            (
                None,
                Vec::new(),
                (None, true),
                "the orchestrator is always durable and targets itself",
            ),
            (
                Some("scratch"),
                vec!["reviewer".to_owned()],
                (Some("scratch".to_owned()), false),
                "no row means nothing re-spawns the label, so its subscription is \
                 in-memory only rather than written to redb for an absent owner",
            ),
        ] {
            assert_eq!(durable_identity(thread_label, &dynamic), expected, "{why}");
        }
    }
}

#[cfg(all(test, feature = "test-helpers"))]
mod tests {
    use super::*;
    use crate::ThreadEntry;
    use forge_primitives::ThreadLiveness;
    use std::time::SystemTime;

    fn thread_entry(slot: SessionSlot) -> ThreadEntry {
        ThreadEntry {
            label: "reviewer".into(),
            charter: "review the diff".into(),
            slot,
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: ThreadLiveness::Running,
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("me", "myproj"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    fn fixture() -> (std::sync::Arc<Workspace>, ProjectView, SessionSlot, SessionSlot) {
        let (ws, _rx) = Workspace::testing_stub();
        let key = ProjectKey::new("myproj".to_owned());
        let orchestrator = SessionSlot::orchestrator("me", "myproj");
        let thread = SessionSlot::thread("me", "myproj", "reviewer");
        let view = ProjectView::new_for_test_with_org(
            key.clone(),
            "myproj",
            "/tmp/myproj",
            "me",
            Vec::new(),
            Vec::new(),
            vec![],
        );
        ws.insert_live_thread(&key, thread_entry(thread.clone()));
        (ws, view, orchestrator, thread)
    }

    #[test]
    fn caller_context_resolves_thread_as_non_orchestrator() {
        let (ws, view, orchestrator, thread) = fixture();
        let cx = caller_context_in_view(&ws, &view, &thread)
            .expect("thread caller resolves to its project");
        assert_eq!(cx.project_name, "myproj");
        assert_eq!(cx.project_org, "me");
        assert_eq!(cx.project_key.as_str(), "myproj");
        assert!(!cx.is_orchestrator, "thread is not the orchestrator");
        assert_eq!(cx.thread_label.as_deref(), Some("reviewer"), "a live thread carries its label");
        assert_eq!(
            cx.orchestrator, orchestrator,
            "the project's orchestrator slot is named by the triple"
        );
        assert!(!cx.orchestrator_running, "no orchestrator is pooled in this fixture");
    }

    /// A resumed thread's slot carries its own label even when the in-memory
    /// registry has not re-registered it yet (a restart drops the registry;
    /// the slot survives). A non-orchestrator slot IS a thread identity.
    #[test]
    fn caller_context_resolves_a_thread_slot_without_a_live_entry() {
        let (ws, _rx) = Workspace::testing_stub();
        let key = ProjectKey::new("myproj".to_owned());
        let view = ProjectView::new_for_test_with_org(
            key.clone(),
            "myproj",
            "/tmp/myproj",
            "me",
            Vec::new(),
            Vec::new(),
            vec![],
        );
        let thread = SessionSlot::thread("me", "myproj", "reviewer");
        assert!(ws.list_live_threads(&key).is_empty(), "precondition: no live entry for the slot");

        let cx = caller_context_in_view(&ws, &view, &thread)
            .expect("a thread slot resolves to its project without a live entry");
        assert_eq!(cx.project_name, "myproj");
        assert!(!cx.is_orchestrator, "a thread slot is not the orchestrator");
        assert_eq!(
            cx.thread_label.as_deref(),
            Some("reviewer"),
            "the label comes from the slot, not the live registry",
        );
    }

    #[test]
    fn caller_context_resolves_orchestrator_as_orchestrator() {
        let (ws, view, orchestrator, _) = fixture();
        let cx = caller_context_in_view(&ws, &view, &orchestrator)
            .expect("orchestrator caller resolves to its project");
        assert!(cx.is_orchestrator, "orchestrator caller flagged as orchestrator");
        assert_eq!(cx.thread_label, None, "an orchestrator has no thread label");
        assert_eq!(cx.orchestrator, orchestrator);
    }

    /// A caller whose slot names another project (or none) is not a
    /// member of this one, so it resolves to nothing.
    #[test]
    fn caller_context_returns_none_for_an_unrelated_caller() {
        let (ws, view, _, _) = fixture();
        let elsewhere = SessionSlot::thread("someone-else", "otherproj", "reviewer");
        assert!(
            caller_context_in_view(&ws, &view, &elsewhere).is_none(),
            "a caller under another project must return None",
        );
    }

    /// The orchestrator is named by the project's own triple, so the answer does
    /// not depend on which catalog rows happen to be on disk: a project
    /// with no orchestrator transcript still has an orchestrator slot.
    #[test]
    fn caller_context_names_the_orchestrator_slot_with_no_catalog_rows() {
        let (ws, _rx) = Workspace::testing_stub();
        let key = ProjectKey::new("myproj".to_owned());
        let thread = SessionSlot::thread("me", "myproj", "reviewer");
        ws.insert_live_thread(&key, thread_entry(thread.clone()));
        let view = ProjectView::new_for_test_with_org(
            key,
            "myproj",
            "/tmp/myproj",
            "me",
            Vec::new(),
            Vec::new(),
            vec![],
        );

        let cx = caller_context_in_view(&ws, &view, &thread).expect("thread resolves");
        assert_eq!(cx.orchestrator, SessionSlot::orchestrator("me", "myproj"));
    }

    /// A thread slot resolves its own label and durability from the slot
    /// and the session store, with no live entry in the thread registry.
    #[test]
    fn resolve_identity_reads_a_thread_label_from_the_slot_without_a_live_entry() {
        let (ws, _rx) = Workspace::testing_stub();
        let dir = tempfile::tempdir().expect("tempdir");
        ws.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        ws.seed_test_project("myproj", "/tmp/caller-context-slot-label");
        let view_key = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "myproj")
            .map(|v| v.key)
            .expect("seeded project view");
        let caller = SessionSlot::thread("TestOrg", "myproj", "reviewer");
        assert!(
            ws.list_live_threads(&view_key).is_empty(),
            "precondition: no live entry for the slot"
        );

        assert_eq!(
            resolve_identity(&ws, &caller),
            Some(("myproj".to_owned(), Some("reviewer".to_owned()), false)),
            "with no persisted row the slot label still resolves, in-memory only",
        );

        ws.seed_test_thread_row(&view_key, "reviewer");
        assert_eq!(
            resolve_identity(&ws, &caller),
            Some(("myproj".to_owned(), Some("reviewer".to_owned()), true)),
            "once a thread row is persisted the slot label resolves durable",
        );
        assert_eq!(
            resolve_identity(&ws, &SessionSlot::orchestrator("TestOrg", "myproj")),
            Some(("myproj".to_owned(), None, true)),
            "the orchestrator slot still resolves as durable and owner-less",
        );
    }
}
