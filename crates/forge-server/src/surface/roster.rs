//! `roster()`: the projects and their sessions, plus the per-project
//! lists the Projects pane draws.

use std::path::PathBuf;
use std::sync::Arc;

use forge_primitives::CronEntry;
use forge_primitives::SessionSlot;
use forge_workspace::{ProjectKey, ProjectView, SessionChipInfo, Workspace};

/// The projects and the per-project lists a view draws them from.
pub struct Roster {
    workspace: Arc<Workspace>,
    /// Every project in `forge.toml`, each carrying its catalog
    /// sessions; the same list [`Workspace::list_projects`] returns.
    pub projects: Vec<ProjectView>,
}

impl Roster {
    pub(super) fn collect(workspace: Arc<Workspace>) -> Self {
        let projects = workspace.list_projects();
        Self { workspace, projects }
    }

    /// The account chip `project` renders beside its row, or `None`
    /// when no account would serve it.
    pub fn chip_for(&self, project: &ProjectKey) -> Option<SessionChipInfo> {
        self.workspace.session_chip_for(project)
    }

    /// Whether a spawn in `project` would find an account.
    pub fn would_bind(&self, project: &ProjectKey) -> bool {
        self.workspace.project_would_bind(project)
    }

    /// The directory `slot`'s agent works in: its project's root, or the
    /// worktree a git thread was forked into.
    ///
    /// **A session that has not started still resolves.** An orchestrator's directory
    /// comes from the project's own declaration, so a declared-but-unstarted
    /// project answers its root; `None` is a slot naming no loaded project at
    /// all, which for a thread means no registry row either.
    pub fn cwd_for(&self, slot: &SessionSlot) -> Option<PathBuf> {
        self.workspace.cwd_for_session(slot).map(PathBuf::from)
    }

    /// The document roots `slot`'s project resolves against: its configured
    /// `document_roots` entries in `forge.toml`, `~`-expanded and absolute at
    /// load (the loader refuses a relative entry), plus the seat's documents
    /// root: the remembered launch root when present, else the live derived
    /// root when absolute and not already listed. The cwd and configured
    /// roots come from one config snapshot, and a remembered root is
    /// returned even when no loaded project resolves. Non-absolute entries
    /// are filtered out, matching the read's admission rule; the list is
    /// empty only when the slot names no loaded project and holds no
    /// remembered root, or when the project declares no roots, has no
    /// remembered root, and the config dir is relative so the derived root
    /// is not absolute.
    pub fn document_roots_for(&self, slot: &SessionSlot) -> Vec<PathBuf> {
        self.workspace.document_roots_for_session(slot)
    }

    /// The durable cron rows declared under the project named
    /// `project`.
    pub fn crons_for_project(&self, project: &str) -> Vec<CronEntry> {
        self.workspace.crons_for_project(project)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use forge_primitives::{CronEntry, CronId, CronKind, SessionSlot};
    use forge_workspace::Workspace;

    use crate::surface::ViewSurface;

    fn stub_workspace() -> Arc<Workspace> {
        let (workspace, _updates) = Workspace::testing_stub();
        workspace
    }

    /// The key of the project named `name`, read off the workspace's own
    /// project list.
    fn project_key(workspace: &Workspace, name: &str) -> forge_workspace::ProjectKey {
        workspace
            .list_projects()
            .into_iter()
            .find(|project| project.name == name)
            .expect("seeded project")
            .key
    }

    fn workspace_with_a_bound_project() -> (tempfile::TempDir, Arc<Workspace>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge_dir = dir.path().join("forge");
        std::fs::create_dir_all(&forge_dir).expect("forge dir");
        std::fs::write(
            forge_dir.join("forge.toml"),
            r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        let workspace =
            Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        (dir, workspace)
    }

    fn sample_cron(id: &str, project: &str) -> CronEntry {
        CronEntry {
            id: CronId::from(id),
            project_name: project.to_owned(),
            kind: CronKind::Recurring("0 9 * * *".to_owned()),
            prompt: "stand-up".to_owned(),
            description: None,
            created_at: std::time::SystemTime::UNIX_EPOCH,
            last_fire: None,
            next_fire: std::time::SystemTime::UNIX_EPOCH,
            team_role: None,
            wake: true,
        }
    }

    /// Catches a roster that stops taking its project list from
    /// `list_projects` (filtering it, reordering it, or serving a
    /// stale walk).
    #[test]
    fn roster_carries_the_projects_list_projects_returns() {
        let workspace = stub_workspace();
        workspace.seed_test_project("forge", "/tmp/forge-roster-a");
        workspace.seed_test_project("other", "/tmp/forge-roster-a/other");

        let roster = ViewSurface::new(Arc::clone(&workspace)).roster();
        let direct = workspace.list_projects();

        let verb: Vec<&str> = roster.projects.iter().map(|p| p.name.as_str()).collect();
        let expected: Vec<&str> = direct.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(verb, expected, "the roster must carry the projects list_projects returns");
        for project in &roster.projects {
            let same =
                direct.iter().find(|p| p.name == project.name).expect("every roster project");
            assert_eq!(project.path, same.path, "the roster must carry the project's own path");
            assert_eq!(
                project.sessions.len(),
                same.sessions.len(),
                "the roster must carry every catalog session row"
            );
        }
    }

    /// Catches a `chip_for` or `would_bind` that stops forwarding to the
    /// walk, or that answers from a snapshot taken when the roster was
    /// collected rather than from the core as it is now.
    ///
    /// The account is seeded after the roster is collected, so an
    /// eagerly-filled roster fails the first assertion.
    #[test]
    fn roster_chip_and_binding_forward_the_walk() {
        let (_dir, workspace) = workspace_with_a_bound_project();
        let roster = ViewSurface::new(Arc::clone(&workspace)).roster();
        let project = project_key(&workspace, "forge");

        workspace.seed_test_ready_account("Stargate");

        assert!(
            roster.would_bind(&project),
            "a ready account declaring the project's model is what a spawn lands on"
        );
        assert_eq!(
            roster.would_bind(&project),
            workspace.project_would_bind(&project),
            "the binding answer must be the workspace's own"
        );
        assert_eq!(
            roster.chip_for(&project).map(|chip| chip.account_name),
            workspace.session_chip_for(&project).map(|chip| chip.account_name),
            "the chip must be the workspace's own answer"
        );
        assert_eq!(
            roster.chip_for(&project).map(|chip| chip.account_name),
            Some("Stargate".to_owned()),
            "the chip must name the account the walk would pick"
        );
    }

    /// Catches a cwd read that reimplements the resolution rather than
    /// forwarding it, and one that answers the project root for a git
    /// thread whose tree is a worktree.
    #[test]
    fn cwd_for_resolves_a_threads_worktree_under_its_project() {
        let workspace = stub_workspace();
        workspace.seed_test_project("forge", "/tmp/forge-roster-cwd");
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let roster = surface.roster();
        let project = project_key(&workspace, "forge");

        assert_eq!(
            roster.cwd_for(&SessionSlot::from_str_for_test("forge-nobody")),
            None,
            "a slot with no session and no thread row has no working tree",
        );

        workspace.insert_live_thread(
            &project,
            forge_workspace::ThreadEntry {
                label: "probe-cwd".to_owned(),
                charter: "charter".to_owned(),
                slot: SessionSlot::thread("TestOrg", "forge", "probe-cwd"),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
                needs_tag: false,
                is_git_repo_at_spawn: true,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );

        assert_eq!(
            roster.cwd_for(&SessionSlot::thread("TestOrg", "forge", "probe-cwd")),
            Some(PathBuf::from("/tmp/forge-roster-cwd/.claude/worktrees/probe-cwd")),
            "a git thread's tree is its worktree, so the row's branch is its own",
        );
    }

    /// Catches cron rows that come from anywhere but the project's own
    /// store slice.
    #[test]
    fn roster_rows_come_from_the_project_stores_as_the_workspace_reports_them() {
        let workspace = stub_workspace();
        workspace.seed_test_project("forge", "/tmp/forge-roster-b");
        workspace.seed_test_cron(sample_cron("c-1", "forge"));

        let roster = ViewSurface::new(Arc::clone(&workspace)).roster();

        assert_eq!(
            roster.crons_for_project("forge"),
            workspace.crons_for_project("forge"),
            "the roster's cron rows must be the project's own"
        );
        assert_eq!(roster.crons_for_project("forge").len(), 1, "the seeded cron must be listed");

        let project = project_key(&workspace, "forge");
        assert_eq!(
            roster.chip_for(&project),
            workspace.session_chip_for(&project),
            "the chip must be the workspace's own answer"
        );
        assert_eq!(
            roster.would_bind(&project),
            workspace.project_would_bind(&project),
            "the binding answer must be the workspace's own"
        );
    }
}
