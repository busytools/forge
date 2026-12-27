//! The native `worktree` tool family: `EnterWorktree` and `ExitWorktree`,
//! which move the session's process-wide working directory into a git
//! worktree and back.
//!
//! What the host supplies comes through [`WorktreeHost`]: the session's
//! working directory and its installed live cell, the session id, the
//! subagent flag and its own cwd cell, the permission predicates, the active
//! worktree state, the hook-prepared step, the directory and transcript
//! moves, and the `worktree-state` row publish. The module also carries the
//! pure git worktree engine in the `git` child module: creating and reusing
//! a worktree, the session liveness lock, the `.worktreeinclude` copy and
//! the agent worktree that is removed only when unchanged. It re-exports
//! the engine pieces the connector's launch and agent-isolation paths call
//! ([`create`], [`create_agent_worktree`], [`AgentWorktree`], [`repo_root`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::native::NativeInvalid;

mod git;

pub use git::{AgentWorktree, create, create_agent_worktree, repo_root};

/// An active `EnterWorktree` session.
#[derive(Clone, Debug)]
pub struct WorktreeState {
    /// The directory the session started in, which exit restores to.
    pub original_cwd: PathBuf,
    /// The worktree directory the session is working in.
    pub worktree_path: PathBuf,
    /// The worktree's branch, when it has one.
    pub worktree_branch: Option<String>,
    /// The worktree's HEAD when it was created, for the unmerged-commit
    /// count.
    pub original_head: Option<String>,
    /// The session entered a pre-existing worktree via `path`, so it is not
    /// the owner and may not remove it.
    pub entered_existing: bool,
    /// A `WorktreeCreate` hook created the worktree, so removal goes through
    /// the `WorktreeRemove` hook instead of `git worktree remove`.
    pub hook_based: bool,
}

/// What one async hook step hands to the synchronous tool body.
#[derive(Clone, Debug, PartialEq)]
pub enum WorktreePrepared {
    /// A `WorktreeCreate` hook's path for a new worktree.
    Create {
        /// The path the hook's output named.
        path: PathBuf,
    },
    /// The `WorktreeRemove` hook's verdict for `ExitWorktree`'s remove.
    Remove(WorktreeRemoval),
}

/// The `WorktreeRemove` hook's verdict for an `ExitWorktree` removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeRemoval {
    /// The hook reported the worktree removed.
    Removed,
    /// No `WorktreeRemove` hook is configured, so git removes the tree.
    NotConfigured,
    /// The hook failed and the worktree is still there.
    Failed,
}

/// The outcome one worktree tool call returns.
#[allow(
    clippy::large_enum_variant,
    reason = "the seam carries the port's PermissionAsk shape unboxed so the connector maps it one to one"
)]
#[derive(Debug, Clone, PartialEq)]
pub enum WorktreeOutcome {
    /// The tool answered: the result content message and the structured
    /// `tool_use_result`.
    Ok {
        /// The rendered result content.
        message: String,
        /// The structured `tool_use_result`.
        tool_use_result: Value,
    },
    /// The tool returned an error result: the message as the reference
    /// renders it.
    Failed {
        /// The rendered result content.
        message: String,
    },
    /// The input failed the tool's own validation before execution.
    Invalid(NativeInvalid),
    /// The permission layer refused the call.
    Denied {
        /// The denial message.
        message: String,
        /// The decision reason, when the refusal carries one.
        reason: Option<(&'static str, String)>,
        /// The event's `tool_result_meta.non_execution_kind`.
        non_execution_kind: &'static str,
    },
    /// The mode would refuse the call, and a prompt surface exists: the
    /// connector asks the client with this frame.
    NeedsPermission(WorktreePermissionAsk),
}

/// A faithful carrier of the port's `PermissionAsk`; the connector fills it
/// and maps it back one to one.
#[derive(Debug, Clone, PartialEq)]
pub struct WorktreePermissionAsk {
    /// The tool name the ask names.
    pub tool_name: String,
    /// The request's input: the resolved `path` in place of the model's
    /// spelling.
    pub input: Value,
    /// The ask decision's own message, when the gate has the reference's
    /// sentence for it.
    pub message: Option<String>,
    /// The reference omits the description on an interactive ask.
    pub description: Option<String>,
    /// The suggested permission rules.
    pub suggestions: Vec<Value>,
    /// The request omits the `permission_suggestions` field entirely.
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

/// What the moved worktree tools need from their host: everything
/// session-shaped or connector-owned they no longer read themselves.
/// Implemented by the connector.
pub trait WorktreeHost: Send + Sync {
    /// The session's working directory: the base a model-supplied `path`
    /// resolves against.
    fn cwd(&self) -> &Path;

    /// The session's live working directory, the port's
    /// `current_cwd(context.cwd)`: the installed cell when present, else
    /// `cwd`.
    fn current_cwd(&self) -> PathBuf;

    /// The session id the `worktree-state` rows carry.
    fn session_id(&self) -> &str;

    /// Whether the call runs in a subagent (`context.monitor.subagent`),
    /// whose entry is agent-local and whose exit publishes no row.
    fn is_subagent(&self) -> bool;

    /// Whether the call was already granted (a `can_use_tool` answer, a
    /// `PermissionRequest` hook allow, or the legacy allow prompt) or the
    /// session runs in bypass-permissions mode.
    fn permission_granted(&self) -> bool;

    /// Whether a prompt surface exists for the permission ask.
    fn permission_ask(&self) -> bool;

    /// The subagent's own working-directory cell, which a subagent's
    /// `EnterWorktree({path})` moves instead of the parent session's
    /// process-wide cwd.
    fn agent_cwd(&self) -> Option<Arc<Mutex<PathBuf>>>;

    /// The active `EnterWorktree` session, when one is active.
    fn state(&self) -> Option<WorktreeState>;

    /// Replaces the active `EnterWorktree` session.
    fn set_state(&self, state: Option<WorktreeState>);

    /// Takes the hook step prepared for this call, when a hook prepared one.
    fn take_prepared(&self) -> Option<WorktreePrepared>;

    /// Moves the session's working directory.
    fn set_cwd(&self, path: &Path);

    /// Moves the project slot that owns the session's transcript.
    fn set_transcript_cwd(&self, path: &Path);

    /// Records a transition: the `worktree-state` row for `session_id` and
    /// the directory the transition moved the session to (the port's
    /// `set_session_worktree`).
    fn publish_worktree(&self, session_id: &str, row: Value, relocate_to: Option<PathBuf>);
}

/// The reference's no-active-session sentence: `ExitWorktree`'s pre-hook
/// refusal and its error result when no `EnterWorktree` session is active.
pub const NO_SESSION: &str = "No-op: there is no active EnterWorktree session to exit. This tool only operates on worktrees created by EnterWorktree in the current session \u{2014} it will not touch worktrees created manually or in a previous session. No filesystem changes were made.";
