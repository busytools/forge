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
    /// It ran and exited non-zero: git's own answer, such as "not a
    /// repository".
    Refused,
    /// It could not run at all: missing, killed, timed out. **Not an
    /// answer**, so the brief says "not read" rather than inventing one.
    Unread,
}

/// Read the facts. A directory that is not a repository answers with the
/// branch command refused, which the brief states rather than inventing a
/// branch for.
pub async fn probe(cwd: &Path) -> HandoffGitState {
    let branch = run(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).await;
    let head = run(cwd, &["rev-parse", "--short", "HEAD"]).await;
    let branch = match branch {
        Probe::Out(out) => Some(out.trim().to_owned()).filter(|branch| !branch.is_empty()),
        // **git answered.** Outside a repository (or before the first commit)
        // there is no branch to name, and that is a fact the brief states.
        Probe::Refused => return HandoffGitState::default(),
        Probe::Unread => {
            return HandoffGitState {
                branch_unreadable: true,
                dirty_unreadable: true,
                ..HandoffGitState::default()
            };
        }
    };
    let (dirty_total, dirty_unreadable) = match run(cwd, &["status", "--porcelain"]).await {
        Probe::Out(out) => (u32::try_from(count_lines(&out)).unwrap_or(u32::MAX), false),
        Probe::Refused | Probe::Unread => (0, true),
    };
    HandoffGitState {
        branch,
        head: match head {
            Probe::Out(out) => Some(out.trim().to_owned()).filter(|head| !head.is_empty()),
            Probe::Refused | Probe::Unread => None,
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
    let ran = tokio::time::timeout(PROBE_TIMEOUT, command.output()).await;
    let Ok(Ok(output)) = ran else {
        return Probe::Unread;
    };
    if !output.status.success() {
        return Probe::Refused;
    }
    Probe::Out(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// How many rows `git status --porcelain` printed.
fn count_lines(output: &str) -> usize {
    output.lines().filter(|line| !line.trim().is_empty()).count()
}

#[cfg(test)]
mod tests {
    use super::count_lines;

    /// The count is the status rows, not the blank lines around them.
    #[test]
    fn the_count_is_the_status_rows_not_the_blank_lines() {
        assert_eq!(count_lines(""), 0, "an empty status is no paths");
        assert_eq!(count_lines("a\n\n  \nb\n"), 2, "blank and whitespace rows are not paths");
        assert_eq!(count_lines("a\nb\nc\n"), 3, "every row is one path");
    }
}
