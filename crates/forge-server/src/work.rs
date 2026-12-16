//! The working tree the HOME's rows read, behind a cache: no render path
//! shells out.
//!
//! The session page's own row is not here. That one is
//! [`forge_workspace::work`]'s: the scan runs for a seat somebody is showing,
//! and the row is pushed rather than read. This cache is the fleet's - every
//! project and agent row reads a branch and a change count as it renders -
//! and a row is not worth a `git` subprocess per render.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::git_diff;
use forge_primitives::SessionSlot;

// The row a view draws, and the gate that qualifies it, live where the
// session page's scan does: one shape for both readers, and one place the
// shape is decided.
pub use forge_workspace::work::{Gate, WorkState, git_work_view, work_from_scan};

/// How long a read answers for. Everything inside the window is served
/// from the cache, which is what keeps a page render off a subprocess.
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// Test-only counters for a home record's per-slot work reads: how many
/// `snapshot` calls ran at once and how many cold reads reached git.
#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
struct WorkProbe {
    in_flight: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
    reads: std::sync::atomic::AtomicUsize,
}

/// Counts one `snapshot` as in flight until dropped, however it ends.
#[cfg(any(test, feature = "testing"))]
struct InFlight<'a>(&'a WorkProbe);

#[cfg(any(test, feature = "testing"))]
impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A test's hold on one slot's cold work read: the read says it has parked,
/// then waits to be let go. Test-only.
#[cfg(any(test, feature = "testing"))]
pub struct SlotHold {
    /// Signalled once the read has parked. A notify with nobody waiting keeps
    /// its permit, so the test may start waiting after the read arrives.
    pub entered: tokio::sync::Notify,
    /// Taken by the read once the test lets it go.
    pub release: tokio::sync::Semaphore,
}

#[cfg(any(test, feature = "testing"))]
impl Default for SlotHold {
    fn default() -> Self {
        Self { entered: tokio::sync::Notify::new(), release: tokio::sync::Semaphore::new(0) }
    }
}

/// Each session's working tree, so a caller reads a value instead of
/// spawning `git` per row per render.
pub struct WorkCache {
    entries: Mutex<HashMap<SessionSlot, Entry>>,
    #[cfg(any(test, feature = "testing"))]
    probe: WorkProbe,
    /// A test's armed hold on one slot's next cold read, one-shot and keyed
    /// by the slot it was armed for.
    #[cfg(any(test, feature = "testing"))]
    slot_hold: Mutex<Option<(SessionSlot, Arc<SlotHold>)>>,
}

struct Entry {
    cwd: PathBuf,
    /// The last read, `None` until the first one lands.
    state: Option<WorkState>,
    read_at: Instant,
    /// Held across a refresh so two callers for one slot do not both probe
    /// the same tree.
    refreshing: Arc<tokio::sync::Mutex<()>>,
}

impl Entry {
    fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_owned(),
            state: None,
            read_at: Instant::now(),
            refreshing: Arc::default(),
        }
    }

    /// The cached read, when it was taken of this same directory and is
    /// still inside the window.
    fn answers_for(&self, cwd: &Path) -> Option<&WorkState> {
        if self.cwd == cwd && self.read_at.elapsed() < REFRESH_INTERVAL {
            self.state.as_ref()
        } else {
            None
        }
    }
}

impl Default for WorkCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkCache {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            #[cfg(any(test, feature = "testing"))]
            probe: WorkProbe::default(),
            #[cfg(any(test, feature = "testing"))]
            slot_hold: Mutex::new(None),
        }
    }

    /// `cwd` as an agent's working tree, at most `REFRESH_INTERVAL` old.
    /// A read outside the window goes to git; one inside answers from the
    /// cache. A moved cwd - a `/new`, a worktree - is a different tree and
    /// is read afresh.
    pub async fn snapshot(&self, slot: &SessionSlot, cwd: &Path) -> WorkState {
        #[cfg(any(test, feature = "testing"))]
        let _probe = self.probe_enter();
        let refreshing = {
            let mut entries = self.entries();
            Arc::clone(&entries.entry(slot.clone()).or_insert_with(|| Entry::new(cwd)).refreshing)
        };
        // One refresh per slot: a second caller waits here, then finds the
        // read the first one has already stored.
        let _refreshing = refreshing.lock().await;
        {
            let entries = self.entries();
            if let Some(state) = entries.get(slot).and_then(|entry| entry.answers_for(cwd)) {
                return state.clone();
            }
        }
        #[cfg(any(test, feature = "testing"))]
        self.pass_the_slot_hold(slot).await;
        let state = read(cwd).await;
        #[cfg(any(test, feature = "testing"))]
        self.probe_read_done();
        let mut entries = self.entries();
        let entry = entries.entry(slot.clone()).or_insert_with(|| Entry::new(cwd));
        cwd.clone_into(&mut entry.cwd);
        entry.state = Some(state.clone());
        entry.read_at = Instant::now();
        state
    }

    /// A panicking task must not take the cache with it: the map holds no
    /// invariant a panic can break.
    fn entries(&self) -> MutexGuard<'_, HashMap<SessionSlot, Entry>> {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(any(test, feature = "testing"))]
impl WorkCache {
    fn probe_enter(&self) -> InFlight<'_> {
        let now = self
            .probe
            .in_flight
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1);
        self.probe.peak.fetch_max(now, std::sync::atomic::Ordering::Relaxed);
        InFlight(&self.probe)
    }

    fn probe_read_done(&self) {
        self.probe.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Clear the measured counters before a read. `in_flight` is owned by the
    /// enter/drop pairs, so a reset leaves it alone: zeroing it would make a
    /// live `InFlight` drop underflow.
    pub fn reset_work_probe(&self) {
        self.probe.peak.store(0, std::sync::atomic::Ordering::Relaxed);
        self.probe.reads.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// The peak concurrent `snapshot` calls and the cold `read(cwd)` calls
    /// completed since the reset.
    pub fn work_probe(&self) -> (usize, usize) {
        (
            self.probe.peak.load(std::sync::atomic::Ordering::Relaxed),
            self.probe.reads.load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Arm a one-shot hold on the next cold read of `slot`. Test-only.
    pub fn hold_the_slot(&self, slot: &SessionSlot, hold: Arc<SlotHold>) {
        *self.slot_hold.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((slot.clone(), hold));
    }

    /// Park at a test's slot hold when one was armed for `slot`: one-shot, on
    /// the cache-miss path only, so a fresh cache hit passes through.
    pub async fn pass_the_slot_hold(&self, slot: &SessionSlot) {
        let hold = {
            let mut held = self.slot_hold.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match held.as_ref() {
                Some((armed, _)) if armed == slot => held.take().map(|(_, hold)| hold),
                _ => None,
            }
        };
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }
}

/// One read of `cwd`. The count decides whether the directory is a
/// repository at all: outside one both fields are `None` rather than an
/// error or a stale branch, and the gate carries which of the two cases it
/// was so the row can say so.
async fn read(cwd: &Path) -> WorkState {
    let (branch, changed) =
        tokio::join!(git_diff::current_branch(cwd), git_diff::changed_file_count(cwd));
    match changed {
        Ok(changed) => {
            WorkState { branch: branch.ok().flatten(), changed: Some(changed), gate: Gate::InRepo }
        }
        Err(gate) => {
            // Git calls a missing directory "not a repository", so the
            // path itself decides between the two: the row can say a
            // worktree is gone, and it cannot say a project is not a
            // repository without looking.
            let gate = if cwd.exists() { gate.into() } else { Gate::Gone };
            WorkState { branch: None, changed: None, gate }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use forge_primitives::SessionSlot;

    use crate::work::{Gate, WorkCache};

    fn slot() -> SessionSlot {
        SessionSlot::orchestrator("TestOrg", "forge")
    }

    /// Spawn git the way the product does, scrub included. The product's
    /// constructor is `env::git_command::command`, which removes the
    /// ambient repo-location variables before every spawn; a fixture that
    /// skips that answers about a foreign repository when the suite runs
    /// under a git hook, which is the bug the scrub exists for.
    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A repo with one commit on `main`. `git init -b` needs git 2.28 and
    /// CI runs 2.25, so HEAD is pointed by `symbolic-ref` instead.
    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-q"]);
        git(dir.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git(dir.path(), &["config", "user.email", "t@e.com"]);
        git(dir.path(), &["config", "user.name", "T"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("tracked.txt"), "one\n").expect("write");
        git(dir.path(), &["add", "tracked.txt"]);
        git(dir.path(), &["commit", "-qm", "init"]);
        dir
    }

    /// A directory that is not a repository answers with nothing at all,
    /// never an error and never a stale branch, and says which of the two
    /// it was: `dotfiles` and a despawned thread's worktree both land here,
    /// and the row renders an empty `where` plus the line that says why.
    #[tokio::test]
    async fn a_directory_outside_a_repository_answers_with_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = WorkCache::new();

        let state = cache.snapshot(&slot(), dir.path()).await;

        assert_eq!(state.branch, None, "a directory outside a repo has no branch");
        assert_eq!(state.changed, None, "and no changed-file count");
        assert_eq!(
            state.gate,
            Gate::NotARepository,
            "and the gate says it is the project rather than the scanner",
        );
    }

    /// A path that is not there at all is its own case, not "not a
    /// repository": git reports both the same way, and only the path can
    /// tell them apart. A despawned thread's worktree is the usual one.
    #[tokio::test]
    async fn a_path_that_is_gone_is_not_a_repository_that_is_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gone = dir.path().join("worktree-that-was-despawned");
        let cache = WorkCache::new();

        let state = cache.snapshot(&slot(), &gone).await;

        assert_eq!(
            state.gate,
            Gate::Gone,
            "a missing path is gone, not a directory without a repository",
        );

        // And a directory that IS there with no repository is the other
        // case, so the two cannot be the same arm.
        let state = cache.snapshot(&slot(), dir.path()).await;
        assert_eq!(state.gate, Gate::NotARepository);
    }

    /// A path git cannot answer about at all is the scanner's failure,
    /// not the project's. A file in place of a directory is the cheapest
    /// one to make: the repo-existence probe looks for `.git` under it,
    /// finds a path that cannot hold one, and cannot rule a checkout out.
    #[tokio::test]
    async fn a_path_git_cannot_answer_about_is_the_scanners_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, "x\n").expect("write");
        let cache = WorkCache::new();

        let state = cache.snapshot(&slot(), &file).await;

        assert_eq!(
            state.gate,
            Gate::ScannerFailed,
            "git would not run there, which is forge's problem rather than the project's",
        );
    }

    /// A repository answers its branch and how much has moved in it.
    #[tokio::test]
    async fn a_repository_answers_its_branch_and_its_changed_files() {
        let dir = repo();
        std::fs::write(dir.path().join("tracked.txt"), "two\n").expect("modify");
        std::fs::write(dir.path().join("untracked.txt"), "new\n").expect("add");
        let cache = WorkCache::new();

        let state = cache.snapshot(&slot(), dir.path()).await;

        assert_eq!(state.branch.as_deref(), Some("main"), "the row shows the branch it is on");
        assert_eq!(
            state.changed,
            Some(2),
            "the count is the one modification plus the one untracked file",
        );
    }

    /// The second read inside the window is served from the cache rather
    /// than re-probed, which is what keeps a page render off the
    /// subprocess. The file is changed between the two reads, so a cache
    /// that re-read every time would report the new count.
    #[tokio::test]
    async fn a_second_read_inside_the_window_is_served_from_the_cache() {
        let dir = repo();
        let cache = WorkCache::new();

        let first = cache.snapshot(&slot(), dir.path()).await;
        assert_eq!(first.changed, Some(0), "precondition: the tree starts clean");

        std::fs::write(dir.path().join("untracked.txt"), "new\n").expect("add");
        let second = cache.snapshot(&slot(), dir.path()).await;

        assert_eq!(
            second.changed,
            Some(0),
            "a read inside the refresh window answers what the cache holds",
        );
    }
}
