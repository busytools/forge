//! OS-level process introspection for the Inspector pane's
//! PROCESSES section.
//!
//! Walks the descendant tree of the spawned `claude` binary at the
//! operating-system level via the `sysinfo` crate, returning a
//! sorted snapshot of "interesting" descendants: shells, compilers,
//! task runners, monitors - anything claude's tool flow spawned
//! that's still alive at scan time.
//!
//! Why not key off the wire alone? The wire's `task_started` /
//! `task_updated` pair covers `Bash` with `run_in_background:true`, a
//! foreground call that outlives a beat, and the `Monitor` tool's
//! streaming watcher, but it doesn't surface:
//! - A foreground Bash that ends within a beat, which leaves no frame.
//! - Grandchild processes the spawned shell forks off (e.g. a
//!   `cargo build` that fans out into `rustc` workers).
//! - Anything that detaches from claude's tool registry but stays
//!   in the process tree.
//!
//! macOS and Linux are first-class, via `sysinfo`. Windows falls back
//! to an empty snapshot: shell-process names (`cmd.exe` /
//! `powershell.exe`) need a recogniser nobody has asked for yet.
//!
//! The snapshot is consumed by `forge-workspace`'s seat walk (thin
//! mediator), which passes the session's live background commands
//! through so the scan can adopt matching OS processes by cmdline
//! lookup (a backgrounded `local_bash` sits outside claude's tree).

use std::time::{Duration, SystemTime};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// How old a snapshot may be before another walk replaces it.
///
/// One constant for every walker: the workspace's loop walks every seat a
/// view is holding, so a cadence held separately by each would let the
/// walkers add up to a busier machine than either intended.
pub const SCAN_STALENESS: Duration = Duration::from_secs(1);

/// Snapshot of `claude`'s descendant processes at one point in time.
/// Always succeeds - failures (sysinfo errors, process gone) collapse
/// to an empty `processes` vec.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProcessSnapshot {
    /// Sorted descendants of the supplied `claude_pid`. Sort order:
    /// memory descending - most resource-hungry processes first so
    /// a top-N display surfaces the interesting ones.
    pub processes: Vec<ProcessEntry>,
    /// When the scan ran. The walk compares against this to decide
    /// whether to take a fresh scan.
    pub scanned_at: SystemTime,
}

/// One descendant process the scanner found alive. Field shape is
/// driven by what a view's process row builder needs (PID + cmdline +
/// memory for the metadata line) + the cmdline-matching needed for
/// wire-tracked overlay (`process_cmdline_matches_tool_input`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessEntry {
    /// OS process identifier.
    pub pid: u32,
    /// Parent process identifier - `claude_pid` for direct children,
    /// some other descendant for grandchildren.
    pub parent_pid: u32,
    /// Process name as the OS reports it (e.g. `"zsh"`, `"cargo"`,
    /// `"rustc"`). Used as the row headline when no wire-tracked
    /// task overlay matches.
    pub name: String,
    /// Full cmdline joined with spaces (e.g.
    /// `"cargo nextest run --no-fail-fast"`). Used for the row's
    /// detail line and for fuzzy match against `ToolCall.raw_input.command`.
    pub command: String,
    /// Resident memory in bytes. Rendered abbreviated (`234M`,
    /// `1.2G`) on the row's metadata line.
    pub memory_bytes: u64,
}

/// Walk `claude_pid`'s descendant tree plus any command-matched
/// backgrounded `local_bash` and build a sorted snapshot. Always
/// returns successfully - sysinfo failures, missing processes, or empty
/// trees all collapse to an empty snapshot with a fresh `scanned_at`.
///
/// `extra_commands` are the session's live backgrounded `local_bash`
/// commands: such a bash is `setsid`-detached (or orphaned to init when
/// its session's claude exits) so it sits outside claude's tree, and
/// adopting the command-matched wrapper plus its subtree gives it a real
/// RAM + process-tree row instead of a memory-less synthetic one.
///
/// Filters applied to every candidate: skip the scanner's own pid,
/// zombies/dead (in the table but no live work), and the one-shot `ps` /
/// `sysinfo` self-probes that would themselves match the walk window.
pub fn scan(claude_pid: u32, extra_commands: &[String]) -> ProcessSnapshot {
    // `System::new()` is cheap; refreshing processes is the expensive
    // bit. Limit the refresh to memory + cmdline only (skip CPU sampling
    // which needs two spaced refreshes, disk I/O we don't render, etc.).
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory().with_cmd(sysinfo::UpdateKind::Always),
    );

    let self_pid = sysinfo::get_current_pid().ok();
    let candidates = live_candidates(&system, self_pid);
    let mut processes = select_snapshot(candidates, claude_pid, extra_commands);

    // Sort by memory descending so the rendered top-N surfaces the
    // heaviest workers first. Stable secondary key by PID keeps
    // ordering deterministic for tests + same-memory ties.
    processes.sort_by(|a, b| b.memory_bytes.cmp(&a.memory_bytes).then_with(|| a.pid.cmp(&b.pid)));

    ProcessSnapshot { processes, scanned_at: SystemTime::now() }
}

/// Build a `ProcessEntry` for every live, interesting process in the
/// table, dropping the scanner's own pid, zombies/dead, and the one-shot
/// `ps` / `sysinfo` self-probes.
fn live_candidates(system: &System, self_pid: Option<Pid>) -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    for (pid, proc) in system.processes() {
        if self_pid == Some(*pid) {
            continue;
        }
        if matches!(proc.status(), sysinfo::ProcessStatus::Zombie | sysinfo::ProcessStatus::Dead) {
            continue;
        }
        let name = proc.name().to_string_lossy().to_string();
        if name == "ps" || name == "sysinfo" {
            continue;
        }
        let command = proc
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        out.push(ProcessEntry {
            pid: pid.as_u32(),
            parent_pid: proc.parent().map_or(0, Pid::as_u32),
            name,
            command,
            memory_bytes: proc.memory(),
        });
    }
    out
}

/// Select the processes that belong in the snapshot: the descendants of
/// `claude_pid`, plus any candidate whose cmdline matches one of
/// `extra_commands` together with ITS descendants (a backgrounded
/// `local_bash` living outside claude's tree). Pure over `candidates` so
/// the adoption logic is unit-testable without a live process table.
fn select_snapshot(
    candidates: Vec<ProcessEntry>,
    claude_pid: u32,
    extra_commands: &[String],
) -> Vec<ProcessEntry> {
    // sysinfo has no "children of X" query - index parent -> children
    // once, then walk.
    let mut children_of: std::collections::HashMap<u32, Vec<u32>> =
        std::collections::HashMap::new();
    for entry in &candidates {
        children_of.entry(entry.parent_pid).or_default().push(entry.pid);
    }

    let mut included: std::collections::HashSet<u32> = std::collections::HashSet::new();
    // claude's descendants (claude itself is never a row).
    include_subtree(&children_of, claude_pid, &mut included);

    // Adopt command-matched processes outside claude's tree + their
    // subtrees. Collect the roots under the immutable borrow first, then
    // walk each - the root itself joins the snapshot, unlike claude.
    if !extra_commands.is_empty() {
        let matched_roots: Vec<u32> = candidates
            .iter()
            .filter(|entry| !included.contains(&entry.pid))
            // Only a genuine claude bash wrapper is an adoptable backgrounded
            // local_bash; gating on a successful unwrap keeps a foreign process
            // that merely substring-matches the wire command out of the snapshot.
            .filter(|entry| extract_inner_command(&entry.command).is_some())
            .filter(|entry| {
                extra_commands
                    .iter()
                    .any(|cmd| process_cmdline_matches_tool_input(&entry.command, cmd))
            })
            .map(|entry| entry.pid)
            .collect();
        for root in matched_roots {
            if included.insert(root) {
                include_subtree(&children_of, root, &mut included);
            }
        }
    }

    candidates.into_iter().filter(|entry| included.contains(&entry.pid)).collect()
}

/// Insert every descendant of `root` (not `root` itself) into
/// `included`, walking the `parent -> children` index.
fn include_subtree(
    children_of: &std::collections::HashMap<u32, Vec<u32>>,
    root: u32,
    included: &mut std::collections::HashSet<u32>,
) {
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        let Some(children) = children_of.get(&pid) else { continue };
        for &child in children {
            if included.insert(child) {
                stack.push(child);
            }
        }
    }
}

/// Unwrap a shell-wrapper cmdline to the user command inside it.
/// Recognizes the shape claude wraps Bash tool calls in (captured via
/// `ps -axww`): `/bin/zsh -c source <snapshot> ... && eval '<CMD>' <
/// /dev/null && pwd -P >| /tmp/claude-<hash>-cwd`. The inner command is
/// single-quoted between `eval '` and `' < /dev/null`. Returns `None`
/// when `cmdline` is not a recognized wrapper (non-shell processes pass
/// through unchanged at the call site).
pub fn extract_inner_command(cmdline: &str) -> Option<String> {
    let after_eval = cmdline.split_once("eval '")?.1;
    // Terminate at the OUTERMOST `' < /dev/null` (the eval close-quote) so a
    // command that itself contains that redirect doesn't cut off early.
    let inner = after_eval.rsplit_once("' < /dev/null")?.0;
    // The wrapper re-escapes each `'` as the POSIX sequence `'"'"'`; reverse it
    // so a single-quote command still matches its wire `raw_input.command`.
    Some(inner.trim().replace(r#"'"'"'"#, "'"))
}

/// Strip the executable's directory from a cmdline headline so the row
/// reads `cargo nextest run`, not `/opt/homebrew/bin/cargo nextest run`.
/// Only the FIRST token (the executable) is basenamed; args are kept
/// verbatim (they carry the distinguishing detail). A first token with
/// no `/` (e.g. a `postgres: walwriter` process title) is unchanged.
pub fn basename_exe(cmdline: &str) -> String {
    let cmdline = cmdline.trim();
    match cmdline.split_once(char::is_whitespace) {
        Some((exe, rest)) => {
            let base = exe.rsplit('/').next().unwrap_or(exe);
            format!("{base} {rest}")
        }
        None => cmdline.rsplit('/').next().unwrap_or(cmdline).to_owned(),
    }
}

/// Collapse every run of ASCII whitespace (spaces, tabs, newlines) to a
/// single space and trim the ends. `sysinfo`'s `proc.cmd()` joins argv
/// with single spaces, so a multi-line / multi-space wire command never
/// matches the captured cmdline byte-for-byte; normalizing both sides
/// first makes the substring check robust.
fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// True when `process_cmd` plausibly matches the shell command
/// captured in a wire-tracked tool's `raw_input.command`. Used by
/// a view's process row builder (path A+) to overlay wire-tracked
/// task descriptions onto OS-detected processes when both refer to
/// the same work.
///
/// Unwraps the shell wrapper first (so the comparison is against the
/// user command, not the `/bin/zsh -c ... eval '...'` chrome), then matches
/// on a whitespace-normalized substring basis.
///
/// Empty `tool_command` returns `false` (no useful match possible).
pub fn process_cmdline_matches_tool_input(process_cmd: &str, tool_command: &str) -> bool {
    let needle = cmdline_needle(tool_command);
    if needle.is_empty() {
        return false;
    }
    cmdline_haystack(process_cmd).contains(&needle)
}

/// The normalized command text a wire-tracked tool call is matched on.
/// `normalize_ws` already trims, so a whitespace-only command yields the
/// empty string and the caller can treat that as "no needle".
pub fn cmdline_needle(tool_command: &str) -> String {
    normalize_ws(tool_command)
}

/// The normalized cmdline text a process is matched on: the unwrapped
/// inner command for a shell wrapper, else the cmdline itself.
pub fn cmdline_haystack(process_cmd: &str) -> String {
    let inner = extract_inner_command(process_cmd).unwrap_or_else(|| process_cmd.to_owned());
    normalize_ws(&inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_tool_command_never_matches() {
        assert!(!process_cmdline_matches_tool_input("any process cmd", ""));
        assert!(!process_cmdline_matches_tool_input("any process cmd", "   "));
    }

    /// Ground-truth wrapper captured via `ps -axww` on this machine
    /// (a backgrounded Bash tool call). Differs from the idealized
    /// `-c -l source ~/.zshrc` shape: no `-l`, a `source <snapshot>
    /// 2>/dev/null || true` clause, a `setopt ... || true` clause, and a
    /// trailing `&& pwd -P >| /tmp/claude-<hash>-cwd` after the
    /// `< /dev/null` redirect. The inner command is single-quoted
    /// between `eval '` and `' < /dev/null`.
    const REAL_WRAPPER: &str = "/bin/zsh -c source /Users/x/.claude/shell-snapshots/snapshot-zsh-1.sh 2>/dev/null || true && setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL 2>/dev/null || true && eval 'gh run watch 123 --exit-status' < /dev/null && pwd -P >| /tmp/claude-ab12-cwd";

    /// Ground-truth wrapper captured via `ps -axww` for a backgrounded Bash
    /// whose command contains single-quotes: the wrapper re-escapes each `'`
    /// inside the eval'd command as the POSIX sequence `'"'"'` (close-quote,
    /// a double-quoted quote, reopen-quote), and the wire `raw_input.command`
    /// was `echo 'sq-marker'; sleep 40`.
    const SINGLE_QUOTE_WRAPPER: &str = r#"/bin/zsh -c source /Users/x/.claude/shell-snapshots/snapshot-zsh-1.sh 2>/dev/null || true && setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL 2>/dev/null || true && eval 'echo '"'"'sq-marker'"'"'; sleep 40' < /dev/null && pwd -P >| /tmp/claude-ab12-cwd"#;

    fn entry(pid: u32, parent_pid: u32, command: &str) -> ProcessEntry {
        ProcessEntry {
            pid,
            parent_pid,
            name: "bash".to_owned(),
            command: command.to_owned(),
            memory_bytes: 1024,
        }
    }

    fn selected_pids(entries: &[ProcessEntry]) -> std::collections::BTreeSet<u32> {
        entries.iter().map(|entry| entry.pid).collect()
    }

    #[test]
    fn select_snapshot_keeps_claude_descendants_drops_siblings() {
        // claude=100; child 200 -> grandchild 300; unrelated sibling 400 under init.
        let candidates =
            vec![entry(200, 100, "cargo build"), entry(300, 200, "rustc"), entry(400, 1, "sshd")];
        assert_eq!(
            selected_pids(&select_snapshot(candidates, 100, &[])),
            [200, 300].into_iter().collect()
        );
    }

    #[test]
    fn select_snapshot_without_commands_drops_detached_bash() {
        // Reproduce-first: a backgrounded bash setsid-detached under init
        // (parent 1, not a claude descendant). With no extra_commands the
        // scan misses it entirely - the memory-less synthetic-row bug.
        let candidates = vec![entry(200, 100, "cargo build"), entry(500, 1, REAL_WRAPPER)];
        assert_eq!(
            selected_pids(&select_snapshot(candidates, 100, &[])),
            [200].into_iter().collect()
        );
    }

    #[test]
    fn select_snapshot_adopts_command_matched_detached_bash_and_subtree() {
        // Same detached bash, now with its wire command in extra_commands:
        // it AND the child it spawned join the snapshot as adopted roots;
        // the unrelated init-child stays out.
        let candidates = vec![
            entry(200, 100, "cargo build"),
            entry(500, 1, REAL_WRAPPER),
            entry(600, 500, "gh api repos/foo"),
            entry(700, 1, "sshd"),
        ];
        let extra = vec!["gh run watch 123 --exit-status".to_owned()];
        assert_eq!(
            selected_pids(&select_snapshot(candidates, 100, &extra)),
            [200, 500, 600].into_iter().collect()
        );
    }

    #[test]
    fn select_snapshot_command_match_inside_claude_tree_not_doubled() {
        // A matched bash that IS a claude descendant appears exactly once.
        let candidates = vec![entry(500, 100, REAL_WRAPPER)];
        let extra = vec!["gh run watch 123 --exit-status".to_owned()];
        let selected = select_snapshot(candidates, 100, &extra);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].pid, 500);
    }

    #[test]
    fn select_snapshot_does_not_adopt_foreign_non_wrapper_match() {
        // A foreign process whose raw cmdline substring-matches the wire
        // command but is NOT a claude bash wrapper (nothing to unwrap) must
        // not be adopted, even though the substring matches.
        let candidates = vec![
            entry(200, 100, "cargo build"),
            entry(500, 1, "gh run watch 123 --exit-status --repo busytools/forge"),
        ];
        let extra = vec!["gh run watch 123 --exit-status".to_owned()];
        assert_eq!(
            selected_pids(&select_snapshot(candidates, 100, &extra)),
            [200].into_iter().collect()
        );
    }

    #[test]
    fn extract_inner_command_unwraps_real_wrapper() {
        assert_eq!(
            extract_inner_command(REAL_WRAPPER).as_deref(),
            Some("gh run watch 123 --exit-status")
        );
        // A plain non-wrapper cmdline passes through as None so the
        // caller keeps the original.
        assert_eq!(extract_inner_command("rustc --crate-name forge_tui"), None);
        assert_eq!(extract_inner_command("node balance-transfer.mjs"), None);
    }

    #[test]
    fn substring_match_holds_for_wrapped_shell_invocation() {
        // The user-typed command resolves out of the real wrapper.
        let tool_command = "gh run watch 123 --exit-status";
        assert!(process_cmdline_matches_tool_input(REAL_WRAPPER, tool_command));
    }

    #[test]
    fn wrapped_multiline_command_matches_after_normalize() {
        // The failure the idealized fixture hid: `proc.cmd()` joins argv
        // with single spaces, so a multi-line / multi-space wire command
        // is not a raw substring of the captured cmdline. Normalizing
        // whitespace on both sides (after unwrapping) makes it match.
        let tool_command = "gh run watch 123\n  --exit-status";
        assert!(process_cmdline_matches_tool_input(REAL_WRAPPER, tool_command));
    }

    #[test]
    fn the_split_predicate_matches_the_recorded_pre_change_behaviour() {
        // Expected column captured from process_cmdline_matches_tool_input
        // before the split. Literal on purpose: asserting the helpers compose
        // to the predicate they are defined from would be one expression
        // against itself.
        let cases: [(&str, &str, bool); 10] = [
            // The real wrapper unwraps to the eval'd command.
            (REAL_WRAPPER, "gh run watch 123 --exit-status", true),
            // Same wrapper, a command it does not carry.
            (REAL_WRAPPER, "gh run watch 999", false),
            // A bare non-wrapper cmdline matches itself.
            ("rustc --crate-name forge_tui", "rustc --crate-name forge_tui", true),
            // Whitespace-collapsed on both sides.
            ("cargo  nextest\n run", "cargo nextest run", true),
            ("cargo nextest run", "cargo\nnextest\nrun", true),
            // A needle longer than the haystack never matches.
            ("cargo nextest", "cargo nextest run", false),
            // A wrapper the unwrap recognises for a different shape.
            ("/bin/zsh -c -l source x && eval 'echo hi'", "echo hi", true),
            // The `'"'"'` single-quote escape the wrapper applies.
            (SINGLE_QUOTE_WRAPPER, "echo 'sq-marker'; sleep 40", true),
            // Empty and whitespace-only commands match nothing.
            ("anything", "", false),
            ("anything", "   ", false),
        ];
        for (process_cmd, tool_command, expected) in cases {
            let haystack = cmdline_haystack(process_cmd);
            let needle = cmdline_needle(tool_command);
            assert_eq!(
                !needle.is_empty() && haystack.contains(&needle),
                expected,
                "haystack {haystack:?} / needle {needle:?} for {process_cmd:?} \
                 vs {tool_command:?}",
            );
            assert_eq!(
                process_cmdline_matches_tool_input(process_cmd, tool_command),
                expected,
                "the one-shot predicate drifted from the recorded behaviour for \
                 {process_cmd:?} vs {tool_command:?}",
            );
        }
    }

    #[test]
    fn a_whitespace_only_command_has_no_needle() {
        // The empty guard now lives in the needle, so a needle of "" must never
        // be treated as a match. Both values are literals, not a round trip
        // through the implementation.
        assert_eq!(cmdline_needle("   \n\t "), "");
        assert_eq!(cmdline_needle(""), "");
        assert_eq!(cmdline_needle("cargo  nextest\n run"), "cargo nextest run");
        assert_eq!(cmdline_haystack("cargo  nextest\n run"), "cargo nextest run");
    }

    #[test]
    fn extract_inner_command_unescapes_shell_single_quotes() {
        // The `'"'"'` escape the wrapper applies to each single-quote must be
        // reversed so the recovered command reads verbatim.
        assert_eq!(
            extract_inner_command(SINGLE_QUOTE_WRAPPER).as_deref(),
            Some("echo 'sq-marker'; sleep 40")
        );
    }

    #[test]
    fn extract_inner_command_terminates_at_outermost_redirect() {
        // A command that itself contains `' < /dev/null` must not terminate the
        // unwrap early: the real terminator is the OUTERMOST occurrence (the
        // eval close-quote), so unwrapping splits on the last one.
        let wrapper = format!(
            "/bin/zsh -c source /x/snap.sh 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| /tmp/claude-x-cwd",
            r#"echo '"'"'hi'"'"' < /dev/null"#
        );
        assert_eq!(extract_inner_command(&wrapper).as_deref(), Some("echo 'hi' < /dev/null"));
    }

    #[test]
    fn single_quote_command_matches_its_wrapper() {
        // Without the un-escape the `'"'"'`-vs-`'` mismatch breaks the
        // substring match, so the OS process never correlates to its wire
        // tool call (renders as a raw unmatched row + a synthetic duplicate).
        assert!(process_cmdline_matches_tool_input(
            SINGLE_QUOTE_WRAPPER,
            "echo 'sq-marker'; sleep 40"
        ));
    }

    #[test]
    fn exact_match_holds() {
        assert!(process_cmdline_matches_tool_input(
            "cargo build --release",
            "cargo build --release"
        ));
    }

    #[test]
    fn unrelated_command_does_not_match() {
        assert!(!process_cmdline_matches_tool_input(
            "rustc --crate-name forge_tui",
            "cargo nextest run"
        ));
    }

    #[test]
    fn partial_word_does_not_match_false_positive() {
        // Defensive: "cargo" alone shouldn't match a row that just
        // happens to contain "cargo" - but our substring rule says
        // it does. Documented here as a known limitation; the
        // alternative, a token-level match, is a lot more code for a
        // narrow gain.
        assert!(process_cmdline_matches_tool_input("/usr/bin/cargo build", "cargo"));
    }

    #[test]
    fn basename_exe_strips_exe_dir_keeps_args() {
        assert_eq!(basename_exe("/opt/homebrew/bin/cargo nextest run"), "cargo nextest run");
        assert_eq!(
            basename_exe("/Users/x/.rustup/toolchains/nightly/bin/rustc --crate-name forge_tui"),
            "rustc --crate-name forge_tui"
        );
        // A bare test binary with no args is just its basename.
        assert_eq!(
            basename_exe("/Users/x/proj/target/debug/deps/some_test-9ab1"),
            "some_test-9ab1"
        );
        // First token with no `/` (a process title) is returned unchanged.
        assert_eq!(basename_exe("postgres: walwriter"), "postgres: walwriter");
        // Already-bare command is unchanged.
        assert_eq!(basename_exe("cargo build"), "cargo build");
        // Edges don't panic.
        assert_eq!(basename_exe(""), "");
        let _ = basename_exe("/");
    }

    #[test]
    fn scan_returns_empty_snapshot_for_missing_pid() {
        // PID 0 is the kernel scheduler on Linux / never has children
        // on macOS - walk should yield zero descendants. Confirms
        // `scan` is total even for nonsense input.
        let snapshot = scan(0, &[]);
        // Don't assert empty - PID 0 has children on Linux (kthreadd).
        // What we DO assert: scanned_at is recent + no panic.
        let age = SystemTime::now().duration_since(snapshot.scanned_at).map_or(0, |d| d.as_secs());
        assert!(age <= 5, "scanned_at must be recent");
    }

    #[test]
    fn scan_for_self_pid_runs_without_panic() {
        // Walking the test runner's own PID should yield a snapshot
        // (possibly empty if no children exist). Mainly testing
        // that the scan path doesn't trip over its own foot when
        // self_pid filter applies.
        let me = std::process::id();
        let _ = scan(me, &[]);
    }
}
