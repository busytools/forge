//! The Bash command-analysis seam and tool body: the pure shell
//! command-analysis modules, the host port the connector's Bash permission
//! gate implements, and the Bash tool body behind [`BashHost`].
//!
//! `parser` carries the extracted Bash parser (the lexer, the word parser
//! and the statement parser); `ast` carries the analyzer's AST walk that
//! classifies a command; `guard` carries the static removal guard's text
//! and parse half; `permissions` carries the command-target path policy and
//! the removal policy. The parser, AST classifier and removal guard are
//! host-free and called directly by the connector. `tool` carries the Bash
//! tool body moved from the claude-headless port - shell selection and
//! snapshots, the foreground spawn and capture, output shaping and
//! persistence, the git-operation detection and the entrypoints - which
//! reads everything session-shaped through [`BashHost`]. `edit_diff` carries
//! the `bashEditDiff` engine moved from the port: the enablement gates and
//! the shadow-repository snapshot with its diff shape behind
//! [`BashEditDiffHost`], with [`reference_read_only_command`], the wrapper
//! and timeout helpers it is built from, and the analyzer helpers the
//! connector's Cmr pass shares ([`edit_contains_placeholder`],
//! [`edit_owe`], [`edit_lat`], [`EDIT_DIFF_FIND_VALUE_FLAGS`]) exposed at
//! the module root for the connector's Bash permission analyzer. The
//! settings read, canonicalised temp root and child git resolution arrive
//! through [`BashEditDiffHost`]. The port's permission engine and gate,
//! sandbox, shell-task registry, the Bash child's process spawn and child
//! environment, and hooks stay connector-side, so only the path-gate
//! answers arrive through [`BashPermissionsHost`], the rest through
//! [`BashHost`], and the edit-diff host values through
//! [`BashEditDiffHost`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use forge_primitives::permission::PermissionMode;
use forge_primitives::permissions::{AllowRule, DecisionReason};
use serde_json::Value;

mod ast;
mod edit_diff;
mod guard;
mod parser;
mod permissions;
mod tool;

pub use ast::{
    CMDSUB_OUTPUT, Complexity, SimpleCommand, TRACKED_VAR, awk_program_flag, awk_program_refusal,
    classify, gap_has_newline, has_compound_statement, has_glob, has_subshell,
    is_standalone_assignment, quote_word, spot, try_classify,
};
pub use edit_diff::{
    EDIT_DIFF_FIND_VALUE_FLAGS, begin_edit_diff, edit_contains_placeholder, edit_lat, edit_owe,
    reference_read_only_command, simple_command_is_cd, simple_command_is_git, stdbuf_prefix_end,
    strip_wrapper_argv, timeout_duration, timeout_prefix_end,
};
pub use guard::{
    GuardAsk, assignment_allowed, removal_guard, removal_guard_for_command, split_guard_commands,
    try_split_guard_commands, variable_removal_guard,
};
pub use parser::{Node, Parser, ParserUnavailable};
pub use permissions::{
    COMMAND_DIRECTIONS, PathAsk, PathPolicy, PolicyContext, PolicyNode, ReadBlockWalk,
    cd_resolved_path, command_verb, em_path_decision, env_prefix_unsafe, home_dir, mask_shell_text,
    per_command_policy, read_block_walk, read_paths_for_command, rule_behavior, sed_reads_only,
    sed_script_is_read_only, shell_word_boundary, split_shell_parts, suggestion_directory,
};
pub use tool::{
    CommandPart, GitOperation, KILL_BACKSTOP, KILLED_EXIT_CODE, ShellInvocation,
    detect_git_operation, execute, execute_prompt_shell, first_word, has_directory_change,
    is_write_command, run_skill_block, screen_cwd_read_back, select_shell, shape_output,
    shell_exit_code, shell_invocation, split_commands, system_event,
};

/// The file-tool operation the path gate sees (port `GateOperation`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathOperation {
    /// A read of the path.
    Read,
    /// A write to an existing path.
    Write,
    /// A write that creates the path.
    Create,
}

/// The path-rule sets for one tool behavior (port `PathRules`).
#[derive(Clone, Debug, Default)]
pub struct PathRules {
    /// Rules admitting the path.
    pub allow: Vec<AllowRule>,
    /// Rules denying the path.
    pub deny: Vec<AllowRule>,
    /// Rules asking for approval on the path.
    pub ask: Vec<AllowRule>,
}

/// The path gate's answer for one path (port `PathDecision`, 1:1).
#[derive(Clone, Debug, PartialEq)]
pub struct PathDecision {
    /// Whether the gate admitted the path.
    pub allowed: bool,
    /// Why the gate answered as it did.
    pub reason: DecisionReason,
    /// Whether the path lies under the working directories, when the gate
    /// determines it.
    pub is_in_working_dir: Option<bool>,
    /// The path the gate resolved the raw spelling to.
    pub resolved_path: PathBuf,
}

/// What the moved command-analysis modules need from the connector's
/// permission engine.
pub trait BashPermissionsHost: Send + Sync {
    /// The session working directory the gate anchors at (port
    /// `GateContext.cwd`).
    fn cwd(&self) -> &Path;
    /// Port `GateContext.additional_working_directories`.
    fn additional_working_directories(&self) -> &[PathBuf];
    /// Port `GateContext.block_reads_outside_working_directories`.
    fn block_reads_outside_working_directories(&self) -> bool;
    /// Port `em_decision(raw, operation, gate, rules)` over the connector's
    /// gate and the passed rules.
    fn em_decision(&self, raw: &str, operation: PathOperation, rules: &PathRules) -> PathDecision;
    /// Port `matching_path_rules(rules, tool, path, cwd, all_spellings)` with
    /// the host's cwd.
    fn matching_path_rules(
        &self,
        rules: &[AllowRule],
        tool: &str,
        path: &Path,
        all_spellings: bool,
    ) -> Vec<AllowRule>;
    /// Port `permission_gate::READ_BLOCK_SENTENCE`.
    fn read_block_sentence(&self) -> &'static str;
}

/// The outcome one Bash tool call returns: the port's `Executed` variants
/// the Bash path produces, 1:1.
#[allow(
    clippy::large_enum_variant,
    reason = "the seam carries the port's PermissionAsk shape unboxed so the connector maps it one to one"
)]
#[derive(Debug, Clone, PartialEq)]
pub enum BashOutcome {
    /// A successful result: the tool_result block and the structured
    /// `tool_use_result` the event and the transcript record, plus the file
    /// lines the call added and removed for the session's cost state.
    Ok {
        /// The tool_result block.
        block: Value,
        /// The structured `tool_use_result`.
        tool_use_result: Value,
        /// Lines the call added, for the connector's turn accounting.
        lines_added: u64,
        /// Lines the call removed, for the connector's turn accounting.
        lines_removed: u64,
    },
    /// The tool returned an error result: the message is the content as the
    /// reference renders it.
    Failed {
        /// The rendered result content.
        message: String,
    },
    /// The permission layer refused the call.
    Denied {
        /// The denial message.
        message: String,
        /// The decision reason, when the refusal carries one.
        reason: Option<(&'static str, String)>,
        /// The event's `tool_result_meta.non_execution_kind`.
        non_execution_kind: &'static str,
    },
    /// Auto mode cannot allow this call from its rules alone; the classifier
    /// must review it before it runs.
    NeedsClassifier,
    /// The mode would refuse this call, and a prompt surface exists: the
    /// connector asks the client with this frame.
    NeedsPermission(BashPermissionAsk),
    /// A skill or typed command's shell block failed. The reference throws
    /// this from `tAr`, before any tool result exists.
    PromptShellFailed(BashPromptShellFailure),
}

/// A faithful carrier of the port's `PermissionAsk` for the Bash gate; the
/// connector fills it and maps it back one to one.
#[derive(Debug, Clone, PartialEq)]
pub struct BashPermissionAsk {
    /// The tool name the ask names: `Bash`, or `Monitor` for a Monitor
    /// command through the shared gate.
    pub tool_name: String,
    /// The request's input: alias-coerced, with file paths resolved.
    pub input: Value,
    /// The ask decision's own message, when the gate has the reference's
    /// sentence for it.
    pub message: Option<String>,
    /// The reference omits the description on an interactive ask.
    pub description: Option<String>,
    /// The suggested permission rules.
    pub suggestions: Vec<Value>,
    /// The request omits the `permission_suggestions` field entirely instead
    /// of sending `[]`.
    pub omit_suggestions: bool,
    /// The ask's decision reason.
    pub reason: Option<(&'static str, String)>,
    /// The blocked path, when the ask carries one.
    pub blocked_path: Option<String>,
    /// Interactive tools ask through the permission channel.
    pub requires_user_interaction: bool,
    /// The ask must not offer a persistent "don't ask again" rule.
    pub suppress_always_allow_rule: bool,
    /// An ask rule that forced the prompt.
    pub matched_ask_rule: Option<Value>,
}

/// What a prompt shell block's failure carries, in the reference's `tAr`
/// shapes (the port's `PromptShellFailure`).
#[derive(Debug, Clone, PartialEq)]
pub enum BashPromptShellFailure {
    /// The block ran and exited non-zero (or timed out). `stdout` and
    /// `stderr` are the shell's separate captures; the reference's `aNt`
    /// trims each and joins them, stderr behind a `[stderr]` marker. The Bash
    /// tool's failure path passes the command's merged output as `stderr`
    /// with `stdout` empty, which is what the measured rows show.
    Shell {
        /// The block's stdout capture.
        stdout: String,
        /// The block's stderr capture.
        stderr: String,
    },
    /// The block never ran: no shell, a sandbox line that could not be
    /// built, or a spawn the reference sees before the shell exists. The
    /// reference throws `[Error]\n{message}`.
    Unstarted {
        /// The message `[Error]\n{message}` carries.
        message: String,
    },
}

impl BashPromptShellFailure {
    /// The sentence `tAr` throws, which the typed-command row and the Skill
    /// tool both carry verbatim (the port's
    /// `PromptShellFailure::sentence`).
    pub fn sentence(&self, pattern: &str) -> String {
        match self {
            BashPromptShellFailure::Shell { stdout, stderr } => format!(
                "Shell command failed for pattern \"{pattern}\": {}",
                join_shell_output(stdout, stderr)
            ),
            BashPromptShellFailure::Unstarted { message } => format!("[Error]\n{message}"),
        }
    }
}

/// `aNt`: each stream trimmed, stdout first, stderr behind `[stderr]\n`, both
/// joined by a newline. An empty stream contributes nothing.
fn join_shell_output(stdout: &str, stderr: &str) -> String {
    let stdout = stdout.trim();
    let stderr = stderr.trim();
    match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.to_owned(),
        (true, false) => format!("[stderr]\n{stderr}"),
        (false, false) => format!("{stdout}\n[stderr]\n{stderr}"),
    }
}

/// What the connector's sandbox does with a serialized command (port
/// `Sandboxed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BashSandboxed {
    /// The sandbox is off for this call: the script runs as written.
    Off,
    /// The wrapper line the command runs under (`/bin/sh -c <line>`).
    Wrapped(String),
    /// The wrapper could not initialize; the message is the tool failure.
    Failed(String),
}

/// A foreground command that left the shell in a different directory (the
/// port's `CwdChange`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwdChange {
    /// The directory the command started in.
    pub old_cwd: PathBuf,
    /// The directory the shell reported as its final directory.
    pub new_cwd: PathBuf,
    /// The directory the `CwdChanged` hooks see: the new one when the
    /// session moves with it, the old one when the move is reset.
    pub base_cwd: PathBuf,
}

/// The inputs of one foreground command's spawn (the port's `ForegroundRun`
/// command build and child-environment block).
pub struct BashForegroundSpawn<'a> {
    /// The shell path the command runs in.
    pub shell: &'a Path,
    /// The `-c` script the shell runs when `sandboxed` is unset; when
    /// `sandboxed` is set, the host runs that wrapper line instead.
    pub script: &'a str,
    /// The sandbox wrapper line, when the sandbox wrapped the command.
    pub sandboxed: Option<&'a str>,
    /// The directory the child starts in.
    pub cwd: &'a Path,
    /// The shell runs as a login shell (`-l`).
    pub login: bool,
    /// The session id the child carries as `CLAUDE_CODE_SESSION_ID`.
    pub session_id: &'a str,
    /// Whether this child is a skill prompt block rather than a tool call.
    pub prompt_shell: bool,
    /// Whether this spawn creates the shell snapshot: its environment is the
    /// reference's snapshot-creation map (`{SHELL, GIT_EDITOR, CLAUDECODE}`
    /// plus the Zs-filtered process environment (`child_env::apply_shell_snapshot`
    /// builds it), or only the three markers under `CLAUDE_CODE_DONT_INHERIT_ENV`).
    pub shell_snapshot: bool,
    /// The call carries a foreground task spec (`ForegroundRun::task` is
    /// `Some`), which takes the Bash child environment like a prompt shell.
    pub has_task: bool,
    /// The dispatching turn's effective effort, as `CLAUDE_EFFORT`. The
    /// reference carries it as a spawn argument from the calling turn
    /// (`vxe`'s `effortLevel`); a concurrent subagent's own turn must not
    /// reach a sibling's child.
    pub effort: Option<&'a str>,
}

/// The inputs of one background spawn (the port's `BackgroundRequest`).
pub struct BashBackgroundRequest<'a> {
    /// The selected shell.
    pub shell: &'a Path,
    /// The `-c` script.
    pub script: &'a str,
    /// The sandbox wrapper line, when the sandbox wrapped the command.
    pub sandboxed: Option<&'a str>,
    /// The task description.
    pub description: &'a str,
    /// The command as typed.
    pub raw_command: &'a str,
    /// The session working directory.
    pub cwd: &'a Path,
    /// The session id.
    pub session_id: &'a str,
    /// The tool call id.
    pub tool_use_id: &'a str,
    /// Whether the main agent launched it.
    pub is_main_agent: bool,
    /// The shell runs as a login shell.
    pub login: bool,
    /// The dispatching turn's effective effort.
    pub effort: Option<&'a str>,
}

/// A converted foreground task's registry row, handed to
/// [`BashHost::register_converted_task_row`] before the task's
/// `background_tasks_changed` and `task_started` frames are pushed so the
/// host's [`BashHost::live_tasks`] sees the real row. The host owns the row's
/// `killed` and completion flags; [`BashHost::start_converted_task`] pairs
/// the monitor with this row.
pub struct BashConvertedTaskRow {
    /// The task id the converted command reports under.
    pub id: String,
    /// The session the task belongs to.
    pub session_id: String,
    /// The tool call that launched the command.
    pub tool_use_id: String,
    /// The task description.
    pub description: String,
    /// The command as typed.
    pub command: String,
    /// The task's output file (the pipe keeps appending there).
    pub output_file: PathBuf,
    /// The shell's cwd report file, removed when the monitor sees the child
    /// exit.
    pub cwd_file: PathBuf,
    /// Whether the main agent launched it.
    pub is_main_agent: bool,
}

/// A converted foreground task's monitor start, handed to
/// [`BashHost::start_converted_task`] after its registry row
/// ([`BashConvertedTaskRow`]) is inserted (the port's `BackgroundedTask` and
/// the inputs `move_to_background` hands the `spawn_backgrounded_monitor`
/// thread).
pub struct BashConvertedTask {
    /// The task id the converted command reports under.
    pub id: String,
    /// The session the task belongs to.
    pub session_id: String,
    /// The tool call that launched the command.
    pub tool_use_id: String,
    /// The task description.
    pub description: String,
    /// The command as typed.
    pub command: String,
    /// The task's output file (the pipe keeps appending there).
    pub output_file: PathBuf,
    /// The shell's cwd report file, removed when the monitor sees the child
    /// exit.
    pub cwd_file: PathBuf,
    /// Whether the main agent launched it.
    pub is_main_agent: bool,
    /// Whether the call registered a sandbox proxy command that the monitor
    /// unregisters at the child's exit (the port's `BackgroundedTask::proxy`).
    /// The connector unregisters the proxy it captured at registration for
    /// this `tool_use_id` (the same handle [`BashHost::unregister_proxy`]
    /// takes) rather than re-resolving the session's proxy.
    pub proxy_registered: bool,
    /// The still-running child.
    pub child: Child,
    /// The pipe reader's done flag.
    pub reader_done: Arc<AtomicBool>,
}

/// The completion handle a converted task's monitor signals: the caller
/// briefly waits on it when the child already exited inside the settle
/// window, so the monitor's completion frames land before the tool result.
#[derive(Clone)]
pub struct MonitorDone {
    state: Arc<(Mutex<bool>, Condvar)>,
}

impl MonitorDone {
    /// A fresh, unmarked handle.
    pub fn new() -> Self {
        Self { state: Arc::new((Mutex::new(false), Condvar::new())) }
    }

    /// Marks the monitor done and wakes every waiter.
    pub fn mark_done(&self) {
        if let Ok(mut done) = self.state.0.lock() {
            *done = true;
            self.state.1.notify_all();
        }
    }

    /// Whether the monitor has marked the handle done.
    pub fn is_done(&self) -> bool {
        self.state.0.lock().is_ok_and(|done| *done)
    }

    /// Waits up to `timeout` for the monitor to mark the handle done,
    /// returning whether it did. Spurious wakeups keep waiting until the
    /// deadline; a poisoned lock returns false rather than blocking.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let Ok(mut done) = self.state.0.lock() else {
            return false;
        };
        if *done {
            return true;
        }
        let Some(deadline) = Instant::now().checked_add(timeout) else {
            // A timeout that overflows the clock is an unbounded wait.
            loop {
                done = match self.state.1.wait(done) {
                    Ok(guard) => guard,
                    Err(_) => return false,
                };
                if *done {
                    return true;
                }
            }
        };
        loop {
            if *done {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            match self.state.1.wait_timeout(done, remaining) {
                Ok((guard, result)) => {
                    done = guard;
                    if *done {
                        return true;
                    }
                    if result.timed_out() {
                        return false;
                    }
                }
                Err(_) => return false,
            }
        }
    }
}

impl Default for MonitorDone {
    fn default() -> Self {
        Self::new()
    }
}

/// The connector's `bashEditDiff` snapshot handle: the port's
/// `BashEditDiffStart`.
///
/// The connector's guard must clean up on drop: `execute_with` drops the
/// guard without calling [`BashEditDiffGuard::finish`] when the foreground
/// spawn fails, when the command fails (a non-zero exit, a prompt-shell
/// failure or an interrupt) or times out, and when the command moves to the
/// background - any early return before `finish`. The port's
/// `BashEditDiffStart` removes its shadow directory in `Drop` when a shadow
/// is active.
pub trait BashEditDiffGuard {
    /// Port `BashEditDiffStart::finish`: the `bashEditDiff` object the
    /// result attaches, or `None` when the gate kept the snapshot off.
    fn finish(self: Box<Self>) -> Option<Value>;
}

/// The `bashEditDiffEnabled` settings read the edit-diff engine consumes
/// (port `settings::load(cwd, None, None)`): the first of the policy, flag
/// and user source values for the key, and whether the merged setting is
/// explicitly `false`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BashEditDiffSetting {
    /// Port `source_values()`'s first `bashEditDiffEnabled` value in
    /// `Source::Policy`, `Source::Flag`, `Source::User` order.
    pub first: Option<Value>,
    /// Port `settings.get("bashEditDiffEnabled").and_then(Value::as_bool)
    /// == Some(false)` over the merged settings.
    pub merged_false: bool,
}

/// What the moved `bashEditDiff` engine ([`begin_edit_diff`]) needs from the
/// connector: the session identity and permission mode, the environment and
/// settings reads, the launch directory, the canonicalised temp root and the
/// shadow git child's environment.
pub trait BashEditDiffHost: Send + Sync {
    /// Port `ToolContext::cwd`.
    fn cwd(&self) -> &Path;

    /// Port `ToolContext::session_id`.
    fn session_id(&self) -> &str;

    /// Port `ToolContext::mode` (the connector's `crate::permissions::Mode`,
    /// an alias of [`PermissionMode`]).
    fn mode(&self) -> PermissionMode;

    /// Port `settings::env_value`: the published child environment value
    /// first, then `std::env::var`, `None` when unset.
    fn env_value(&self, name: &str) -> Option<String>;

    /// Port `settings::load(cwd, None, None)`'s `bashEditDiffEnabled` read:
    /// the first value among the policy, flag and user sources, and whether
    /// the merged setting is `false`.
    fn bash_edit_diff_setting(&self, cwd: &Path) -> BashEditDiffSetting;

    /// Port `tools::launch_session_cwd(fallback)`.
    fn launch_session_cwd(&self, fallback: &Path) -> PathBuf;

    /// Port `sandbox::temp_root_path(sandbox::process_env)`: the
    /// canonicalised temp root the edit-diff root sits under, resolved
    /// through the port's `sandbox::process_env` (`settings::effective_env`).
    /// Distinct from [`BashHost::temp_root`], which keeps the non-canonical
    /// spelling.
    fn temp_root_path(&self) -> PathBuf;

    /// Port `std::env::vars_os()`: the snapshot the shadow git child's
    /// environment is built from (the engine filters `blocked_git_env`).
    /// The environment is read during shadow setup, not per git call.
    fn process_env_pairs(&self) -> Vec<(OsString, OsString)>;

    /// Port `child_env::env_path(env)` +
    /// `child_env::resolve_program("git", path.as_deref(), Some(cwd)).ok()`:
    /// the resolved git program for a child environment and working
    /// directory.
    fn resolve_git(&self, env: &[(OsString, OsString)], cwd: &Path) -> Option<PathBuf>;
}

/// What the moved Bash tool body needs from the connector: every
/// session-shaped or connector-owned value the port's `ToolContext`, settings
/// reads, shell-task registry, sandbox proxy, child environment and the
/// edit-diff snapshot held. Implemented by the connector.
pub trait BashHost: Send + Sync {
    /// Port `ToolContext::cwd`.
    fn cwd(&self) -> &Path;

    /// Port `ToolContext::session_id`.
    fn session_id(&self) -> &str;

    /// Port `ToolContext::is_main_agent`.
    fn is_main_agent(&self) -> bool;

    /// Port `settings::env_value`: the published child environment value
    /// first, then `std::env::var`, `None` when unset.
    fn env_value(&self, name: &str) -> Option<String>;

    /// Port `settings::env_value_os`.
    fn env_value_os(&self, name: &str) -> Option<OsString>;

    /// Port `settings::env_flag` (the reference's `de_bool` over the raw
    /// value).
    fn env_flag(&self, name: &str) -> bool;

    /// Port `settings::config_dir`.
    fn config_dir(&self) -> Option<PathBuf>;

    /// Port `prompts::launch_entrypoint`.
    fn launch_entrypoint(&self) -> String;

    /// The home directory the port's shell-snapshot script reads
    /// (`std::env::var_os("HOME")`), `None` when unset.
    fn home_dir(&self) -> Option<PathBuf>;

    /// Port `hW()`: `BASH_DEFAULT_TIMEOUT_MS` when it parses to a positive
    /// number, else 120000.
    fn default_timeout_ms(&self) -> f64;

    /// Port `RD()`: `BASH_MAX_TIMEOUT_MS` when it parses to a positive
    /// number, else 600000, never below [`Self::default_timeout_ms`].
    fn max_timeout_ms(&self) -> f64;

    /// Port `tasks_dir(cwd, session_id)`:
    /// `<CLAUDE_CODE_TMPDIR or /tmp>/claude-<uid>/<slug>/<session>/tasks`.
    /// The temp root is canonicalised, so the reference prints the task
    /// directory with its resolved spelling (`/private/tmp/...` for
    /// `/tmp/...`) while the child's `TMPDIR` stays as typed.
    fn tasks_dir(&self, cwd: &Path, session_id: &str) -> PathBuf;

    /// Port `tool_results_dir(cwd, session_id)`:
    /// `<config>/projects/<slug>/<session>/tool-results`.
    fn tool_results_dir(&self, cwd: &Path, session_id: &str) -> Option<PathBuf>;

    /// Port `result_persist::bash_read_window(cwd)`: the Bash tool's own
    /// read-back window in bytes.
    fn read_window(&self, cwd: &Path) -> usize;

    /// Port `stale_read_hint(command, context, started)`: the stale-read
    /// hint for the files a write-like command changed after they were read.
    fn stale_read_hint(&self, command: &str, started: SystemTime) -> Option<String>;

    /// Port `sandbox::temp_root(sandbox::process_env)`.
    fn temp_root(&self) -> PathBuf;

    /// Port `sandbox::shell_prefix()` (`CLAUDE_CODE_SHELL_PREFIX`).
    fn shell_prefix(&self) -> Option<String>;

    /// Port `child_env::session_environment(session_id)`: the
    /// `CLAUDE_ENV_FILE` plus session-env hook script text every Bash-family
    /// exec command carries.
    fn session_environment(&self, session_id: &str) -> Option<String>;

    /// Port `hooks::shell_quote(value)`: an empty value as `''`, a plain
    /// word bare, and anything else single-quoted with embedded quotes
    /// closed and reopened.
    fn shell_quote(&self, value: &str) -> String;

    /// Port `interrupt::requested()`.
    fn interrupted(&self) -> bool;

    /// Port the reference foreground shell task's backgrounded state
    /// (`sde.background()`): whether the `background_tasks` control moved
    /// the foreground call this host serves to the background. The worker
    /// polls it once per 10 ms loop iteration for the whole foreground run,
    /// and once after the child exits for the trailing-frame gates, so it
    /// must return promptly, read only this call's state, and not block on
    /// I/O or a lock another path holds. Once true, the worker ignores its
    /// deadline and waits for the child's own exit, and the trailing tool
    /// heartbeat and git-operation frames are suppressed. A host that never
    /// backgrounds a foreground call answers false.
    fn foreground_backgrounded(&self) -> bool;

    /// Port `record_cwd_change(change)`: hands the read-back to the async
    /// tool wrapper, which fires `CwdChanged`.
    fn record_cwd_change(&self, change: CwdChange);

    /// Port `read_back_cwd(file, context)`: reads the shell's final
    /// directory back and decides whether the session moves with it.
    fn read_back_cwd(&self, file: &Path) -> Option<CwdChange>;

    /// Port `tools::launch_session_cwd(context.cwd)`.
    fn launch_session_cwd(&self) -> PathBuf;

    /// Port `tools::set_live_session_cwd(path)`.
    fn set_live_session_cwd(&self, path: &Path);

    /// Port `maintain_project_working_dir()`
    /// (`CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR`).
    fn maintain_project_working_dir(&self) -> bool;

    /// Port `marked::is_network_path`.
    fn is_network_path(&self, path: &str) -> bool;

    /// Port `marked::is_device_path`.
    fn is_device_path(&self, path: &str) -> bool;

    /// Port `register_snapshot_cleanup(path)`: registers the shell-snapshot
    /// file for removal at process exit (the port's `libc::atexit` guard;
    /// this crate forbids `unsafe`).
    fn register_snapshot_cleanup(&self, path: &Path);

    /// Port `js_json::encode_units`: a UTF-16 code-unit slice as the JSON
    /// layer stores it, valid scalar values as UTF-8 and each unpaired unit
    /// as its per-process marker text that the port's JSON writer turns back
    /// into a `\udXXX` escape.
    fn encode_units(&self, units: &[u16]) -> String;

    /// Port `permission_gate(command, input, context)`.
    fn permission_gate(&self, command: &str, input: &Value) -> Option<BashOutcome>;

    /// Port `permission_gate_prompt_shell(command, input, context)`.
    fn permission_gate_prompt_shell(&self, command: &str, input: &Value) -> Option<BashOutcome>;

    /// Port `sandbox_override_decision(command, input, context)`.
    fn sandbox_override_decision(&self, command: &str, input: &Value) -> Option<BashOutcome>;

    /// Port `sandboxed_script(script, input, context, shell, tool_use_id)`.
    fn sandboxed_script(
        &self,
        script: &str,
        input: &Value,
        shell: &Path,
        tool_use_id: &str,
    ) -> BashSandboxed;

    /// Port `take_allowed_domains(tool_use_id, command)`: the classifier's
    /// approved hosts for this call, when one left them for this command.
    fn take_allowed_domains(&self, tool_use_id: &str, command: &str) -> Option<Vec<String>>;

    /// Port `session_proxy(context)`'s `proxy.register_command(tool_use_id,
    /// &hosts)`: registers the hosts for the call on the session's proxy and
    /// reports whether a session proxy exists (the port's `Some(proxy)`). The
    /// connector captures the `Arc<Proxy>` it used for this call at
    /// registration and keeps that handle for [`Self::unregister_proxy`].
    fn register_proxy(&self, tool_use_id: &str, hosts: &[String]) -> bool;

    /// Port `proxy.unregister_command(tool_use_id)` (`PV`): unregisters the
    /// proxy the connector captured when [`Self::register_proxy`] registered
    /// this call, using that same captured handle for the same
    /// `tool_use_id` (matching [`BashConvertedTask::proxy_registered`]).
    /// Re-resolving the session proxy is not required and could deregister a
    /// proxy whose state changed since registration. A call whose
    /// registration answered false has nothing to unregister.
    fn unregister_proxy(&self, tool_use_id: &str);

    /// Port `sandbox::proxy::violation_block(tool_use_id)`: the
    /// `<sandbox_violations>` block the call's denials append to its result.
    fn violation_block(&self, tool_use_id: &str) -> String;

    /// Port `run_foreground`'s command build and spawn: `/bin/sh -c <line>`
    /// under `sandboxed`, `shell -c -l <script>` when `login`, else
    /// `shell -c <script>`. The child environment is the reference's Bash
    /// tool environment (`pnr`): the published values on top of the
    /// inherited environment, the selected shell path as `SHELL`, the agent
    /// markers (`vxe`), `GIT_EDITOR`, and the parent's executable path
    /// (`getEnvironmentOverrides`) - `child_env::apply_shell_snapshot` for a
    /// `shell_snapshot` spawn, `apply_bash_child_env` for a `prompt_shell`
    /// or `has_task` spawn, and nothing extra otherwise. The child runs with
    /// `current_dir(cwd)`, null stdin, `stdout` on `write_fd` and `stderr` on
    /// `write_clone` (both ends of one pipe), and `process_group(0)`. The
    /// connector drops its `Command` before returning, so the pipe's write
    /// end closes and the reader sees EOF.
    fn spawn_foreground(
        &self,
        spawn: BashForegroundSpawn<'_>,
        write_fd: std::os::fd::OwnedFd,
        write_clone: std::os::fd::OwnedFd,
    ) -> Result<Child, String>;

    /// Port `spawn_background(BackgroundRequest)`: starts the task, returns
    /// its id, or the failure message.
    fn start_background(&self, request: BashBackgroundRequest<'_>) -> Result<String, String>;

    /// Port `task_id()`: the task id a launched or converted command reports
    /// under.
    fn new_task_id(&self) -> String;

    /// Port `push_event(session_id, event)`.
    fn push_event(&self, session_id: &str, event: Value);

    /// Port `push_post_event(session_id, event)`.
    fn push_post_event(&self, session_id: &str, event: Value);

    /// Port `emit_foreground_task_frame(session_id, event)`: delivers a
    /// foreground task frame when it happens - through the control bridge's
    /// `emit` when a bridge is attached and `emit` returns true, otherwise
    /// through `push_event`.
    fn emit_foreground_task_frame(&self, session_id: &str, event: Value);

    /// Port `live_tasks(session_id)`: the session's registry rows only. The
    /// host returns the registry as it stands: after
    /// [`Self::register_converted_task_row`] the converted task's row is
    /// present, and after [`Self::abandon_converted_task`] it is gone.
    fn live_tasks(&self, session_id: &str) -> Value;

    /// Port `move_to_background`'s registry row insert: inserts the
    /// converted task's registry row with `next_order()` before the
    /// `background_tasks_changed` and `task_started` frames are pushed, so
    /// [`Self::live_tasks`] sees the real row. The host owns the row's
    /// `killed` flag (which the connector's TaskStop path sets) and its
    /// completion state; [`Self::start_converted_task`] pairs the monitor
    /// with this row, and [`Self::abandon_converted_task`] drops it when the
    /// settle loop fails before a monitor starts.
    fn register_converted_task_row(&self, task: BashConvertedTaskRow);

    /// Removes the registered converted-task row when the settle loop fails
    /// before [`Self::start_converted_task`] runs: the host owns the
    /// registry, and no monitor will run for this task, so nothing else will
    /// remove the row.
    fn abandon_converted_task(&self, task_id: &str);

    /// Port `spawn_backgrounded_monitor`: starts the monitor for the row
    /// [`Self::register_converted_task_row`] inserted. The monitor waits the
    /// child and the pipe's reader, appends the task marker, emits the
    /// completion, unregisters the proxy registration when `proxy_registered`,
    /// removes `cwd_file`, and marks the returned [`MonitorDone`]. The
    /// monitor reads the registered row's `killed` flag and reports
    /// [`KILLED_EXIT_CODE`] when it is set, so a TaskStop that lands during
    /// the settle window before the monitor starts is honoured.
    fn start_converted_task(&self, task: BashConvertedTask) -> MonitorDone;

    /// Port `OUTSTANDING_COMPLETIONS.fetch_add(1, Ordering::SeqCst)`.
    fn outstanding_completions_add(&self);

    /// Port `BashEditDiffStart::begin(context, command, prompt_shell)`:
    /// the connector's edit-diff handshake. The connector answers it by
    /// calling [`begin_edit_diff`] over its [`BashEditDiffHost`], which runs
    /// the moved engine against the host.
    fn begin_edit_diff(&self, command: &str, prompt_shell: bool) -> Box<dyn BashEditDiffGuard>;
}
