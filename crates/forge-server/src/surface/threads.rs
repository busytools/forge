//! `threads()`: the live threads, per project.

use std::sync::Arc;

use forge_primitives::SessionSlot;
use forge_workspace::{ProjectKey, ThreadEntry, Workspace};

/// The live threads a view draws under their projects.
pub struct Threads {
    workspace: Arc<Workspace>,
}

/// One live thread as a view reads it, named rather than a tuple.
pub struct ThreadRef {
    /// The project the thread belongs to.
    pub project: ProjectKey,
    /// The thread's label, which is also its slot's label.
    pub label: String,
    /// Whether the project's path was a git repo at spawn, and so
    /// whether the thread runs in a worktree.
    pub is_git_repo_at_spawn: bool,
    /// Whether the thread's on-disk tag write has yet to land.
    pub needs_tag: bool,
}

impl Threads {
    pub(super) fn collect(workspace: Arc<Workspace>) -> Self {
        Self { workspace }
    }

    /// The live threads registered under `project`, empty when it has
    /// none.
    pub fn for_project(&self, project: &ProjectKey) -> Vec<ThreadEntry> {
        self.workspace.list_live_threads(project)
    }

    /// `slot`'s thread registration, or `None` when the slot is not a
    /// live thread - a project orchestrator, or a closed thread.
    pub fn lookup(&self, slot: &SessionSlot) -> Option<ThreadRef> {
        self.workspace.thread_lookup_for_session(slot).map(
            |(project, label, is_git_repo_at_spawn, needs_tag, _)| ThreadRef {
                project,
                label,
                is_git_repo_at_spawn,
                needs_tag,
            },
        )
    }

    /// Every live thread's slot, across every project.
    pub fn all_keys(&self) -> Vec<SessionSlot> {
        self.workspace.all_live_thread_session_keys()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use forge_primitives::{SessionSlot, ThreadLiveness};
    use forge_workspace::{ThreadEntry, Workspace};

    use crate::surface::ViewSurface;

    fn stub_workspace() -> Arc<Workspace> {
        let (workspace, _updates) = Workspace::testing_stub();
        workspace
    }

    fn thread_row(project: &str, label: &str) -> ThreadEntry {
        ThreadEntry {
            label: label.to_owned(),
            charter: format!("charter for {label}"),
            slot: SessionSlot::thread("TestOrg", project, label),
            session_id: None,
            status: ThreadLiveness::Running,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("TestOrg", project),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    /// Catches thread rows that come from anywhere but the registry:
    /// a per-project list that leaks across projects, a lookup that
    /// answers for an orchestrator, or a key set missing a live thread.
    #[test]
    fn thread_reads_agree_with_the_workspace() {
        let workspace = stub_workspace();
        workspace.seed_test_project("forge", "/tmp/forge-threads");
        workspace.seed_test_project("other", "/tmp/forge-threads-other");
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let roster = surface.roster();
        let project = roster.project_named("forge").expect("seeded project").key.clone();
        let elsewhere = roster.project_named("other").expect("seeded project").key.clone();
        workspace.insert_live_thread(&project, thread_row("forge", "probe-a"));

        let threads = surface.threads();

        assert_eq!(
            threads.for_project(&project).len(),
            workspace.list_live_threads(&project).len(),
            "for_project must return the project's own live threads"
        );
        assert_eq!(
            threads.for_project(&project).first().map(|w| w.label.clone()),
            Some("probe-a".to_owned()),
            "the seeded thread must be the row for_project returns"
        );
        assert!(
            threads.for_project(&elsewhere).is_empty(),
            "a project with no threads must list none"
        );

        let seeded = workspace.list_live_threads(&project).first().cloned().expect("seeded row");
        let lookup = threads.lookup(&seeded.slot).expect("a live thread is found by its slot");
        assert_eq!(lookup.label, seeded.label, "lookup must answer with the thread's own label");
        assert_eq!(lookup.project, project, "lookup must answer with the thread's own project");
        assert!(
            threads.lookup(&SessionSlot::orchestrator("TestOrg", "forge")).is_none(),
            "an orchestrator slot must not resolve as a thread"
        );
        assert_eq!(
            threads.all_keys(),
            workspace.all_live_thread_session_keys(),
            "all_keys must be the registry's own key set"
        );
        assert!(
            threads.all_keys().contains(&seeded.slot),
            "all_keys must carry the seeded thread's slot"
        );
    }
}
