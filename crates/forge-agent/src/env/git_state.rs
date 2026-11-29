//! The working tree as a handoff brief reads it: the branch, `HEAD` and how
//! much of the tree is uncommitted.
//!
//! Three cheap git commands rather than the diff scanner, which walks every
//! changed file and may ask GitHub about a pull request - a brief is written
//! in the moment a session swaps and cannot wait on either. The dirty paths
//! themselves are not printed: the brief carries the count, and `git status`
//! lists them.

use std::path::Path;
use std::time::Duration;

use forge_primitives::HandoffGitState;

use super::git_command;

/// Each command's own budget. A wedged git costs the brief that fact and no
/// more; the swap is already under way when this runs.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// One git command's answer.
enum Probe {
    /// It ran and exited zero: its output, possibly empty.
    Out(String),
    /// It ran and exited non-zero: git's own stderr.
    Refused(String),
    /// It could not run at all: missing, killed, timed out. **Not an
    /// answer**, so the brief says "not read" rather than inventing one.
    Unread,
}

/// Read the facts. Only git's own "not a git repository" refusal is the
/// non-repository fact the brief states; every other answer belongs to a
/// repository the probe could not read, which is "not read".
pub async fn probe(cwd: &Path) -> HandoffGitState {
    let branch = run(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).await;
    let head = run(cwd, &["rev-parse", "--short", "HEAD"]).await;
    let branch = match branch {
        Probe::Out(out) => Some(out.trim().to_owned()).filter(|branch| !branch.is_empty()),
        // **Only this refusal is the non-repository fact.** A commit-less
        // repo, a safe.directory refusal or any other refusal is a
        // repository the probe could not read, and the brief must not call
        // it "not a git repository".
        Probe::Refused(stderr) if stderr.contains("not a git repository") => {
            return HandoffGitState::default();
        }
        Probe::Refused(_) | Probe::Unread => {
            return HandoffGitState {
                branch_unreadable: true,
                dirty_unreadable: true,
                ..HandoffGitState::default()
            };
        }
    };
    let (dirty_total, dirty_unreadable) = match run(cwd, &["status", "--porcelain"]).await {
        Probe::Out(out) => (u32::try_from(count_lines(&out)).unwrap_or(u32::MAX), false),
        Probe::Refused(_) | Probe::Unread => (0, true),
    };
    HandoffGitState {
        branch,
        head: match head {
            Probe::Out(out) => Some(out.trim().to_owned()).filter(|head| !head.is_empty()),
            Probe::Refused(_) | Probe::Unread => None,
        },
        dirty_total,
        dirty_unreadable,
        ..HandoffGitState::default()
    }
}

/// One git command, with the probe's own budget.
async fn run(cwd: &Path, args: &[&str]) -> Probe {
    let mut command = git_command::tokio_git_command(cwd);
    command.arg("-C").arg(cwd).args(args).kill_on_drop(true);
    // **A stable refusal message.** The one refusal the brief may state is
    // recognised by its words, so the probe asks for git's own C locale
    // rather than a machine's translation.
    command.env("LC_ALL", "C");
    let ran = tokio::time::timeout(PROBE_TIMEOUT, command.output()).await;
    let Ok(Ok(output)) = ran else {
        return Probe::Unread;
    };
    if !output.status.success() {
        return Probe::Refused(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Probe::Out(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// How many rows `git status --porcelain` printed.
fn count_lines(output: &str) -> usize {
    output.lines().filter(|line| !line.trim().is_empty()).count()
}

#[cfg(test)]
mod tests {
    use super::{count_lines, probe};

    /// The count is the status rows, not the blank lines around them.
    #[test]
    fn the_count_is_the_status_rows_not_the_blank_lines() {
        assert_eq!(count_lines(""), 0, "an empty status is no paths");
        assert_eq!(count_lines("a\n\n  \nb\n"), 2, "blank and whitespace rows are not paths");
        assert_eq!(count_lines("a\nb\nc\n"), 3, "every row is one path");
    }

    /// **A git that cannot run is not an answer.** Driven through the probe
    /// and the same seam the diff tests use, so regressing the Unread arm to
    /// the non-repository default fails here rather than only in a renderer
    /// fixture that builds the state by hand.
    #[tokio::test(flavor = "current_thread")]
    async fn a_git_that_cannot_run_is_unread_not_an_answer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("no-such-git");
        crate::env::git_command::point_git_at(dir.path(), &missing);
        let state = probe(dir.path()).await;
        crate::env::git_command::clear_git_point(dir.path());

        assert!(
            state.branch_unreadable,
            "a git that cannot run is unread, not a repository answer",
        );
        assert!(state.dirty_unreadable, "and the tree is unread with it");
    }

    /// **A commit-less repository is a repository the probe could not read.**
    /// git refuses `HEAD` before the first commit, and that refusal is not
    /// "not a git repository".
    #[tokio::test(flavor = "current_thread")]
    async fn a_commit_less_repository_is_unread_not_a_non_repository() {
        let dir = tempfile::tempdir().expect("tempdir");
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["init", "-q"])
            .status()
            .expect("git runs");
        assert!(status.success(), "the fixture repository is initialised");

        let state = probe(dir.path()).await;

        assert!(
            state.branch_unreadable,
            "a repository with no commits has no branch to read, and must not read as no repository",
        );
    }

    /// A directory git answers as outside a repository keeps that fact: the
    /// one refusal the brief may state.
    #[tokio::test(flavor = "current_thread")]
    async fn a_plain_directory_is_the_non_repository_fact() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = probe(dir.path()).await;
        assert!(!state.branch_unreadable, "git answered: not a repository");
        assert!(!state.dirty_unreadable);
    }
}
