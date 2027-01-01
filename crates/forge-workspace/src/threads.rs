//! Threads host-native tool shared types. `ThreadStatus` is re-exported from
//! `forge-primitives`; this module owns the workspace-internal
//! `ThreadEntry`, which adds the spawn scratch (`needs_tag`,
//! `is_git_repo_at_spawn`, `cwd`, `kick`) the wire shape omits.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use forge_primitives::{ThreadLiveness, ThreadStatus};

use crate::SessionSlot;

/// Cwd a thread's tag-write should land at. For git-repo threads,
/// claude's `--worktree <label>` flag forks the subprocess into
/// `<base>/.claude/worktrees/<label>/` and writes the session JSONL under
/// THAT sanitised path, not the tree's root. The tag-write must follow.
///
/// `root` is the tree the thread's spawn resolved: its own when the spawn
/// pointed it somewhere other than the project's directory, else the
/// project's `forge.toml` path (`forge-workspace::list_projects().path`).
/// `label` is the thread's charter label; `is_git_repo_at_spawn` is the
/// cached flag on `ThreadEntry`. Non-git threads run in that root
/// unmodified.
///
/// The base is the CLI's canonical root, not `root` itself:
/// [`forge_env::worktree::worktree_base`] resolves a project that
/// is a linked worktree to the main checkout, which is where the CLI
/// creates the thread's worktree (#2460).
pub fn thread_tag_dir(root: &Path, label: &str, is_git_repo_at_spawn: bool) -> PathBuf {
    if !is_git_repo_at_spawn {
        return root.to_path_buf();
    }
    forge_env::worktree::worktree_base(root).join(".claude/worktrees").join(label)
}

/// Whether a persisted thread row can still start a session. The boot
/// wave asks this before re-spawning the row and the launchpad asks it
/// before offering one, so the two cannot disagree about which threads
/// are still real.
///
/// A resume starts in [`thread_tag_dir`] on the row's own git flag, so a
/// worktree that is gone leaves it nowhere to start. Inferring that flag
/// from the project's filesystem instead would put the two on different
/// directories: a `.git` entry git itself refuses, or a repo initialised
/// after the thread was spawned, is enough to separate them. A fresh
/// spawn (`resuming` false) answers `true` unconditionally: it passes
/// `--worktree` and refuses the spawn outright when git reports the
/// worktree cannot be created there, so there is nothing here to pre-empt.
///
/// Under `--new` the wave passes `resuming` false for every row and
/// re-spawns them all fresh, which is why the flag is a parameter rather
/// than read off the row here: the two sites can differ on that one axis,
/// and the launchpad offers the row because a fresh spawn starts - unless
/// the worktree cannot be created where it would run, which refuses that
/// spawn and leaves the row failed with the reason.
///
/// `is_git_repo` is `None` on a row written before the field existed. That
/// answers "yes, it can start": the spawn probes and records the flag, and
/// a row whose directory forge cannot compose is never hidden on a guess.
/// The launchpad calls this per row per frame: the first call per root
/// resolves the canonical base once (memoised), and every later call is a
/// stat.
pub fn thread_row_can_start(
    project_root: &Path,
    label: &str,
    is_git_repo: Option<bool>,
    resuming: bool,
) -> bool {
    if !resuming {
        return true;
    }
    match is_git_repo {
        None => true,
        Some(flag) => thread_tag_dir(project_root, label, flag).is_dir(),
    }
}

/// Resolve a spawn's `cwd` argument to the absolute path it names: `~`
/// expands to home the way every other forge path expands it, and
/// anything that is not absolute after that is refused rather than
/// resolved against forge's own launch directory, which hard rule 14
/// forbids anything to depend on.
pub(crate) fn resolve_spawn_cwd(raw: &str) -> Result<PathBuf, String> {
    let named = raw.trim();
    if named.is_empty() {
        return Err("cwd must be a non-empty path".to_owned());
    }
    let expanded = crate::config::expand_home(named);
    if !expanded.is_absolute() {
        return Err(format!(
            "cwd must be an absolute path or start with ~ (got '{named}'), so the thread's \
             tree does not depend on the directory forge happens to run in"
        ));
    }
    Ok(expanded)
}

/// The tree a spawned thread runs in, and - when the spawn stated one -
/// whether that tree is a git repo: the project's own path when the spawn
/// states no `cwd` (today's behaviour, unchanged), else the stated path
/// resolved to its repo root, so the record, every read-back and the
/// claude CLI's `--worktree` fork all name the same directory.
///
/// The gitness is `None` for a spawn that states no tree: that answer
/// comes from the thread's row or a probe of the project the caller
/// already has, and probing here would pay a filesystem walk for a value
/// the caller discards.
pub(crate) fn thread_root_and_git(
    project_root: &Path,
    spawn_cwd: Option<&str>,
) -> Result<(PathBuf, Option<bool>), String> {
    let Some(raw) = spawn_cwd else {
        return Ok((project_root.to_path_buf(), None));
    };
    let named = resolve_spawn_cwd(raw)?;
    let root = forge_env::worktree::worker_root(&named)?;
    let is_git = forge_env::worktree::is_git_repo(&root);
    Ok((root, Some(is_git)))
}

/// The tree a thread's row records, as one value: whether that tree is a
/// git repo - which is what forks a worktree under it - and the root
/// itself when the spawn pointed the thread somewhere other than the
/// project's own path. The two travel together because every reader
/// composes one directory out of both, and two adjacent fields of the
/// same shape invite a silent transposition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadTree {
    pub is_git_repo: bool,
    pub cwd: Option<String>,
}

/// One live thread's liveness, without the spawn args. A render path
/// reads only these three fields, and cloning a `ThreadEntry` to get
/// them copies the thread's whole charter.
#[derive(Debug, Clone)]
pub struct LiveThreadState {
    pub label: String,
    pub status: ThreadLiveness,
    pub slot: SessionSlot,
    /// Why a `Failed` spawn died, carried through so a row can say it
    /// without cloning the whole entry.
    pub diagnostic: Option<String>,
}

/// In-memory entry stored in `Workspace.live_threads[project_key]`.
/// `ThreadStatus` is the snapshot `ThreadStatusChanged` carries, which
/// `agents__list` projects to its row; `slot` is the routing handle, which
/// the wire shape carries too.
///
/// `needs_tag` is workspace-internal scratch state (not part of the
/// wire shape) that tracks whether the on-disk `forge:thread:<label>`
/// tag has been appended to the session's JSONL yet. claude CLI
/// writes the JSONL lazily on the first user turn, so an idle-spawned
/// thread has no JSONL at `Connected`. The tag-write is retried
/// opportunistically when the first `DeliverThreadPrompt` arrives.
#[derive(Debug, Clone)]
pub struct ThreadEntry {
    pub label: String,
    pub charter: String,
    /// The slot this thread fills, which is what addresses it.
    pub slot: SessionSlot,
    /// The session id the thread runs under: the one minted and recorded
    /// at spawn (or the one resumed), refreshed if the CLI ever adopts
    /// another. `None` before the spawn's id is known.
    pub session_id: Option<forge_primitives::SessionId>,
    /// Stable identity of the spawn that admitted this entry. A spawn's
    /// session id can be rewritten when the CLI adopts another on
    /// `Connected` or a `/clear` replaces the occupant, so the tombstone
    /// record and the rollback and transition lookups key on this nonce
    /// instead - a stale task for an earlier spawn can never match a later
    /// occupant. Workspace-internal, never part of the wire shape.
    pub spawn_nonce: u64,
    pub status: ThreadLiveness,
    pub spawned_at: SystemTime,
    /// The slot of the session that spawned this thread - its project's
    /// orchestrator.
    pub spawned_by: SessionSlot,
    pub needs_tag: bool,
    /// Cached at spawn time: was the project's path a git repo?
    /// Drives the Inspector pane's WORKTREE section render and
    /// the "in worktree" status-string suffix. `true` means the
    /// thread was spawned with `--worktree=<label>` and is operating
    /// in claude's auto-created `<base>/.claude/worktrees/<label>/`;
    /// `false` means non-git-repo project (no worktree, plain cwd).
    pub is_git_repo_at_spawn: bool,
    /// Cached at spawn time: the tree this thread runs in when the spawn
    /// pointed it somewhere other than the project's own path. Every
    /// read-back composes the thread's directory from it - the entry
    /// holds it so a seat read does not go to the store per frame, the
    /// way the gitness above is held.
    pub cwd: Option<std::path::PathBuf>,
    /// Human-readable failure reason when `status == Failed` (set by
    /// `transition_thread_to_failed` on `Connected`-never-arrived
    /// outcomes). `None` otherwise. The Projects pane renders this
    /// as a DIM sub-row beneath the thread label so the failure
    /// cause is visible without having to switch into the thread's
    /// chat view.
    pub diagnostic: Option<String>,
    /// First-turn message, delivered as the thread's first user turn on
    /// Connected (see `maybe_kick_thread_on_connected`). `None` for a
    /// kick-less spawn, where the thread idles until the orchestrator sends an
    /// `agents__send_message`.
    pub kick: Option<String>,
}

/// A process-unique spawn nonce for a test `ThreadEntry`, so two entries a
/// test inserts for one slot never collide on their spawn identity.
///
/// The fixture range starts at `1 << 62`, well above the real spawn
/// counter `Workspace::next_spawn_nonce` (which starts at 1), so a fixture
/// entry can never share a nonce with an admitted spawn on the same slot.
#[cfg(any(test, feature = "testing"))]
pub fn test_spawn_nonce() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 62);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl ThreadEntry {
    /// Live in the label-gate sense: a subprocess holds the label, so a
    /// spawn for it is a duplicate. A `Restarting` entry is excluded - the
    /// heal's own resume takes the label, and a seat with no subprocess is
    /// not holding one. The cap count is [`Self::holds_slot`]'s, not this:
    /// it includes a `Restarting` entry.
    pub(crate) fn is_live(&self) -> bool {
        matches!(self.status, ThreadLiveness::Spawning | ThreadLiveness::Running)
    }

    /// Holding a cap slot: the cap count includes a `Restarting` entry,
    /// which still spends the user's thread budget until its heal gives
    /// up, so the cap does not free a slot the heal's own resume is about
    /// to take.
    fn holds_slot(&self) -> bool {
        matches!(
            self.status,
            ThreadLiveness::Spawning | ThreadLiveness::Running | ThreadLiveness::Restarting
        )
    }

    /// Project the workspace-internal entry to the wire shape.
    /// `session_id` is the thread's claude-issued session UUID.
    ///
    /// `activity` is left `None`: deriving it needs the entry's
    /// `DomainSession`, which this method has no handle on. Every
    /// caller is a `SessionUpdate::ThreadStatusChanged` emission whose
    /// consumers read `status` alone, with one exception -
    /// `Workspace::thread_status_snapshot` builds on this via
    /// struct-update syntax and overwrites `activity` with the derived
    /// value, which is the snapshot `agents__list` projects its rows from.
    pub fn to_status(&self) -> ThreadStatus {
        ThreadStatus {
            label: self.label.clone(),
            charter: self.charter.clone(),
            status: self.status,
            session_id: self
                .session_id
                .as_ref()
                .map_or_else(String::new, |id| id.as_str().to_owned()),
            slot: self.slot.clone(),
            spawned_at: self.spawned_at,
            spawned_by: self.spawned_by.clone(),
            diagnostic: self.diagnostic.clone(),
            heal_attempt: None,
            heal_next_at: None,
            activity: None,
        }
    }
}

/// The first thread holding `label` in the label-gate sense, if any. The
/// one-live-thread-per-label guard: a `Spawning`/`Running` thread already
/// holds the label so another spawn for it is a duplicate, while a
/// `Failed` entry is ignored (its label may be re-spawned) and a
/// `Restarting` one too - the heal's own resume is the spawn that takes
/// that label. Enforced at the shared `handle_spawn_thread` core so no
/// dispatch source can double-insert a label.
pub(crate) fn live_thread_with_label<'a>(
    entries: &'a [ThreadEntry],
    label: &str,
) -> Option<&'a ThreadEntry> {
    entries.iter().find(|w| w.label == label && w.is_live())
}

/// Threads that count against the cap: the live (`Spawning` or `Running`)
/// entries plus any `Restarting` entry - a seat between heal attempts is
/// not free until the heal gives up. The cap check and the
/// `agents__capacity` read both go through here, so the reported number
/// cannot drift from the enforced one.
pub(crate) fn live_thread_count(entries: &[ThreadEntry]) -> usize {
    entries.iter().filter(|w| w.holds_slot()).count()
}

#[cfg(test)]
mod is_git_repo_at_spawn_tests {
    use super::*;
    use crate::SessionSlot;
    use std::time::SystemTime;

    fn fake_entry(is_git: bool) -> ThreadEntry {
        ThreadEntry {
            label: "reviewer".into(),
            charter: "review the diff".into(),
            slot: SessionSlot::from_str_for_test("uuid-1"),
            session_id: None,
            spawn_nonce: test_spawn_nonce(),
            status: ThreadLiveness::Running,
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::from_str_for_test("orchestrator-uuid"),
            needs_tag: false,
            is_git_repo_at_spawn: is_git,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    /// **A seat between heal attempts frees the label but not its cap
    /// slot.** The label gate must let the heal's own resume through, while
    /// the cap still counts a seat the user's budget is holding until the
    /// heal gives up.
    #[test]
    fn a_restarting_thread_frees_the_label_but_holds_its_cap_slot() {
        let mut entry = fake_entry(false);
        entry.status = ThreadLiveness::Restarting;

        assert!(
            live_thread_with_label(std::slice::from_ref(&entry), "reviewer").is_none(),
            "the heal's resume must be allowed to take the label",
        );
        assert_eq!(live_thread_count(std::slice::from_ref(&entry)), 1, "the cap still counts it");
    }
}

#[cfg(test)]
mod thread_tag_dir_tests {
    use super::*;
    use tempfile::tempdir;

    fn run_git(dir: &Path, args: &[&str]) {
        let status =
            std::process::Command::new("git").arg("-C").arg(dir).args(args).status().expect("git");
        assert!(status.success(), "git {args:?} in {}", dir.display());
    }

    /// A project that is a linked worktree composes its threads' tag
    /// directory under the MAIN checkout; a non-git thread runs in its
    /// tree itself.
    #[test]
    fn thread_tag_dir_composes_the_cli_location() {
        let holder = tempdir().expect("holder");
        let main = holder.path().join("main");
        std::fs::create_dir_all(&main).expect("main dir");
        run_git(&main, &["init", "-q"]);
        run_git(&main, &["config", "user.email", "t@example.com"]);
        run_git(&main, &["config", "user.name", "Test"]);
        run_git(&main, &["config", "commit.gpgsign", "false"]);
        std::fs::write(main.join("README.md"), "seed").expect("write seed");
        run_git(&main, &["add", "."]);
        run_git(&main, &["commit", "-q", "-m", "init"]);
        let main = std::fs::canonicalize(&main).expect("canonical main");
        let linked = holder.path().join("linked");
        run_git(&main, &["worktree", "add", "-q", "-b", "linked", linked.to_str().expect("utf8")]);

        assert_eq!(
            thread_tag_dir(&linked, "old", true),
            main.join(".claude").join("worktrees").join("old"),
            "a linked-worktree project composes under the main checkout",
        );
        assert_eq!(
            thread_tag_dir(&linked, "old", false),
            linked,
            "a non-git thread runs in the tree itself",
        );
    }
}

#[cfg(test)]
mod spawn_cwd_tests {
    use super::*;
    use tempfile::tempdir;

    /// `git init` is the whole fixture: the two questions these helpers
    /// ask (`--git-dir`, `--show-toplevel`) both answer in an empty repo.
    fn init_repo(dir: &Path) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["init", "-q"])
            .status()
            .expect("git runs");
        assert!(status.success(), "git init succeeds");
    }

    #[test]
    fn resolve_spawn_cwd_expands_a_tilde_path() {
        let home = dirs::home_dir().expect("home dir");

        let resolved = resolve_spawn_cwd("~/Projects/nazar").expect("a tilde path resolves");

        assert_eq!(
            resolved,
            home.join("Projects/nazar"),
            "~ expands to home, the way every \
            other forge path expands it"
        );
    }

    #[test]
    fn resolve_spawn_cwd_takes_an_absolute_path_unchanged() {
        let resolved = resolve_spawn_cwd("/tmp/some-tree").expect("an absolute path resolves");

        assert_eq!(resolved, PathBuf::from("/tmp/some-tree"));
    }

    /// A bare relative path would resolve against forge's own launch
    /// directory, which hard rule 14 forbids anything to depend on - so it
    /// is refused rather than placed. The refusal also keeps the word
    /// "worktree" out of it: the spawn failure classifier routes any
    /// message containing that word to a worktree-creation failure, which
    /// a bad argument is not.
    #[test]
    fn resolve_spawn_cwd_refuses_a_bare_relative_path() {
        let error = resolve_spawn_cwd("Projects/nazar").expect_err("relative is refused");

        assert!(error.contains("absolute"), "the refusal says what form is wanted: {error}");
        assert!(!error.contains("worktree"), "and never the classifier's word: {error}");
    }

    #[test]
    fn resolve_spawn_cwd_refuses_an_empty_or_blank_argument() {
        for raw in ["", "   "] {
            let error = resolve_spawn_cwd(raw).expect_err("blank is refused");
            assert!(
                error.contains("non-empty"),
                "the refusal says what is wrong with a blank path: {error}",
            );
        }
    }

    /// D9: a spawn that states no tree keeps today's behaviour exactly -
    /// the project's own path, and no gitness answer: that one comes from
    /// the thread's row or the caller's own probe.
    #[test]
    fn thread_root_and_git_without_a_cwd_keeps_the_project_root() {
        let dir = tempdir().expect("tempdir");

        let (root, is_git) = thread_root_and_git(dir.path(), None).expect("resolves");

        assert_eq!(root, dir.path(), "no cwd leaves the project root where it was");
        assert_eq!(is_git, None, "and this helper answers no gitness for it");
    }

    /// D5: a subdirectory of a repo resolves to the repo root at spawn, so
    /// the record and the worktree fork agree with where the claude CLI
    /// actually forks.
    #[test]
    fn thread_root_and_git_resolves_a_repo_subdirectory_to_the_root() {
        let repo = tempdir().expect("repo dir");
        init_repo(repo.path());
        let nested = repo.path().join("crates/deep");
        std::fs::create_dir_all(&nested).expect("nested dir");

        let (root, is_git) =
            thread_root_and_git(Path::new("/nonexistent-project"), Some(&nested.to_string_lossy()))
                .expect("resolves");

        assert_eq!(
            root,
            std::fs::canonicalize(repo.path()).expect("canonical repo"),
            "the stated subdirectory resolves to the repo root, not itself",
        );
        assert_eq!(
            is_git,
            Some(true),
            "and the tree is read as a git repo, which is what forks a worktree",
        );
    }

    #[test]
    fn thread_root_and_git_refuses_a_stated_path_that_is_not_there() {
        let error = thread_root_and_git(Path::new("/tmp"), Some("/nonexistent/nope"))
            .expect_err("a path that is not there is refused");

        assert!(error.contains("/nonexistent/nope"), "the refusal names the path: {error}");
        assert!(!error.contains("worktree"), "and never the classifier's word: {error}");
    }
}
