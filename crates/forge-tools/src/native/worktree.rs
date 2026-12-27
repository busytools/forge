//! The native `worktree` tool family: `EnterWorktree` and `ExitWorktree`,
//! which move the session's process-wide working directory into a git
//! worktree and back.
//!
//! What the host supplies comes through [`WorktreeHost`]: the session's
//! working directory and its installed live cell, the session id, the
//! subagent flag and its own cwd cell, the permission predicates, the active
//! worktree state, the hook-prepared step, the directory and transcript
//! moves, and the `worktree-state` row publish. The module carries the tool
//! advertisements ([`enter_tool`], [`exit_tool`]), the schema validation
//! ([`validate`]), the subagent refusal ([`subagent_refusal`]), and the entry
//! and exit bodies ([`enter`], [`exit`]) with their outcomes
//! ([`WorktreeOutcome`], [`WorktreePermissionAsk`]). The module also carries
//! the pure git worktree engine in the `git` child module: creating and
//! reusing a worktree, the session liveness lock, the `.worktreeinclude` copy
//! and the agent worktree that is removed only when unchanged. It re-exports
//! the engine pieces the connector's launch, agent-isolation and
//! `WorktreeCreate` hook paths call ([`create`], [`create_agent_worktree`],
//! [`AgentWorktree`], [`repo_root`], [`random_name`], [`validate_name`]).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};

use crate::native::paths::resolve_path;
use crate::native::{NativeInvalid, NativeTool, wrap_tool_error};

mod git;

pub use git::{
    AgentWorktree, create, create_agent_worktree, random_name, repo_root, validate_name,
};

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
///
/// One host instance serves one session and callers serialize its calls: the
/// tools read `state()` and write it back through separate host calls
/// (`publish_worktree`, `set_state`, `set_cwd`, `set_transcript_cwd`), so
/// concurrent `enter`/`exit` on one host would interleave; the port keeps
/// `EnterWorktree`/`ExitWorktree` on its serial path (`parallel_round_kind`).
pub trait WorktreeHost: Send + Sync {
    /// The port's `ToolContext::cwd`: for a subagent, the agent's own cell
    /// (the locked `agent_cwd` when present, else the live cwd); the main
    /// session's cwd otherwise. It is the base a model-supplied `path`
    /// resolves against in `enter_for_agent` and the directory
    /// `subagent_refusal` reads to choose its refusal tail (whether it lies
    /// strictly inside the repository root).
    fn cwd(&self) -> &Path;

    /// The session's live working directory, the port's
    /// `current_cwd(context.cwd)`: the installed cell when present, else
    /// `cwd`. The main `enter` resolves a model-supplied `path` against
    /// this.
    fn current_cwd(&self) -> PathBuf;

    /// The session id the `worktree-state` rows carry.
    fn session_id(&self) -> &str;

    /// Whether the call runs in a subagent (`context.monitor.subagent`),
    /// whose entry is agent-local and whose exit publishes no row.
    fn is_subagent(&self) -> bool;

    /// Whether the call was already granted (a `can_use_tool` answer, a
    /// `PermissionRequest` hook allow, or the legacy allow prompt) or the
    /// session runs in bypass-permissions mode. The exact port gate is
    /// `context.granted || context.mode == Mode::BypassPermissions`: a
    /// PreToolUse hook allow, the auto-mode classifier approval and an allow
    /// rule are separate `ToolContext` fields the port's worktree gate
    /// ignores and are not folded in here, so the reference's mandatory
    /// `safetyCheck` ask still runs for an allow rule.
    fn permission_granted(&self) -> bool;

    /// Whether a prompt surface exists for the permission ask.
    fn permission_ask(&self) -> bool;

    /// The subagent's own working-directory cell (the port's
    /// `context.monitor.agent_cwd`), which a subagent's
    /// `EnterWorktree({path})` moves instead of the parent session's
    /// process-wide cwd. `None` skips the move while the call still
    /// succeeds, the port's `if let Some(cell)` no-op.
    fn agent_cwd(&self) -> Option<Arc<Mutex<PathBuf>>>;

    /// The active `EnterWorktree` session, when one is active.
    fn state(&self) -> Option<WorktreeState>;

    /// Replaces the active `EnterWorktree` session.
    fn set_state(&self, state: Option<WorktreeState>);

    /// Takes the hook step prepared for this call, when a hook prepared one.
    /// One prepared step per process: the connector clears the slot at the
    /// start of every hook run (the port's `run_hook` calls
    /// `let _ = take_prepared();`), a non-subagent `enter` or `exit`
    /// consumes it once, and the connector never awaits between preparing
    /// and consuming it.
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

const ALREADY: &str = "Already in a worktree session. Pass `path` to switch into another existing worktree, or use ExitWorktree to leave this one before creating a new worktree.";
const OUTSIDE_REPO: &str = "Cannot create a worktree: not in a git repository and no WorktreeCreate hooks are configured. Configure WorktreeCreate/WorktreeRemove hooks in settings.json to use worktree isolation with other VCS systems.";

/// The `EnterWorktree` tool's advertisement: its captured name, description
/// and input schema.
pub fn enter_tool() -> NativeTool {
    NativeTool {
        name: "EnterWorktree".to_owned(),
        description: "Use this tool ONLY when explicitly instructed to work in a worktree \u{2014} either by the user directly, or by project instructions (CLAUDE.md / memory). This tool creates an isolated git worktree and switches the current session into it.\n\n## When to Use\n\n- The user explicitly says \"worktree\" (e.g., \"start a worktree\", \"work in a worktree\", \"create a worktree\", \"use a worktree\")\n- CLAUDE.md or memory instructions direct you to work in a worktree for the current task\n\n## When NOT to Use\n\n- The user asks to create a branch, switch branches, or work on a different branch \u{2014} use git commands instead\n- The user asks to fix a bug or work on a feature \u{2014} use normal git workflow unless worktrees are explicitly requested by the user or project instructions\n- Never use this tool unless \"worktree\" is explicitly mentioned by the user or in CLAUDE.md / memory instructions\n\n## Requirements\n\n- Must be in a git repository, OR have WorktreeCreate/WorktreeRemove hooks configured in settings.json\n- Must not already be in a worktree session when creating a new worktree (`name`); switching into another existing worktree via `path` is allowed\n\n## Behavior\n\n- In a git repository: creates a new git worktree inside `.claude/worktrees/` on a new branch. The base ref is governed by the `worktree.baseRef` setting: `fresh` (default) branches from origin/<default-branch>; `head` branches from your current local HEAD\n- Outside a git repository: delegates to WorktreeCreate/WorktreeRemove hooks for VCS-agnostic isolation\n- Switches the session's working directory to the new worktree\n- Use ExitWorktree to leave the worktree mid-session (keep or remove). On session exit, if still in the worktree, the user will be prompted to keep or remove it\n\n## Entering an existing worktree\n\nPass `path` instead of `name` to switch the session into a worktree that already exists (e.g., one you just created with `git worktree add`). On first entry from the launch directory, the path must appear in `git worktree list` for the repository that owns it \u{2014} the current repository or, in a multi-repo workspace, a repository nested inside it; paths registered by neither are rejected. ExitWorktree will not remove a worktree entered this way; use `action: \"keep\"` to return to the original directory.\n\nSwitching with `path` also works when the session is already in a worktree (the previous worktree is left on disk, untouched, and only the new one is tracked for exit-time cleanup), and from agents whose working directory was pinned at launch (subagent isolation or explicit cwd). In both cases the target must be a worktree under `.claude/worktrees/` of the same repository, and from a pinned agent the switch only affects this agent, not the parent session. After a further switch, previously-visited worktrees are no longer writable \u{2014} re-issue EnterWorktree with `path` to return to one.\n\n## Parameters\n\n- `name` (optional): A name for a new worktree. If neither `name` nor `path` is provided, a random name is generated.\n- `path` (optional): Path to an existing worktree to enter instead of creating one \u{2014} of the current repository, or (on first entry from the launch directory) of a repository nested inside it. Mutually exclusive with `name`.\n".to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "name": {
                    "description": "Optional name for a new worktree. Each \"/\"-separated segment may contain only letters, digits, dots, underscores, and dashes; max 64 chars total. A random name is generated if not provided. Mutually exclusive with `path`.",
                    "type": "string"
                },
                "path": {
                    "description": "Path to an existing worktree to switch into instead of creating a new one. Must appear in `git worktree list` for the current repo \u{2014} or, on first entry from the launch directory, for a repo nested inside it (multi-repo workspace). Mutually exclusive with `name`.",
                    "type": "string"
                }
            },
            "additionalProperties": false
        }),
    }
}

/// The `ExitWorktree` tool's advertisement: its captured name, description
/// and input schema.
pub fn exit_tool() -> NativeTool {
    NativeTool {
        name: "ExitWorktree".to_owned(),
        description: "Exit a worktree session created by EnterWorktree and return the session to the original working directory.\n\n## Scope\n\nThis tool ONLY operates on worktrees created by EnterWorktree in this session. It will NOT touch:\n- Worktrees you created manually with `git worktree add`\n- Worktrees from a previous session (even if created by EnterWorktree then)\n- The directory you're in if EnterWorktree was never called\n\nIf called outside an EnterWorktree session, the tool is a **no-op**: it reports that no worktree session is active and takes no action. Filesystem state is unchanged.\n\n## When to Use\n\n- The user explicitly asks to \"exit the worktree\", \"leave the worktree\", \"go back\", or otherwise end the worktree session\n- Do NOT call this proactively \u{2014} only when the user asks\n\n## Parameters\n\n- `action` (required): `\"keep\"` or `\"remove\"`\n  - `\"keep\"` \u{2014} leave the worktree directory and branch intact on disk. Use this if the user wants to come back to the work later, or if there are changes to preserve.\n  - `\"remove\"` \u{2014} delete the worktree directory and its branch. Use this for a clean exit when the work is done or abandoned.\n- `discard_changes` (optional, default false): only meaningful with `action: \"remove\"`. If the worktree has uncommitted files or commits not on the original branch, the tool will REFUSE to remove it unless this is set to `true`. If the tool returns an error listing changes, confirm with the user before re-invoking with `discard_changes: true`.\n\n## Behavior\n\n- Restores the session's working directory to where it was before EnterWorktree\n- Clears CWD-dependent caches (system prompt sections, memory files, plans directory) so the session state reflects the original directory\n- If a tmux session was attached to the worktree: killed on `remove`, left running on `keep` (its name is returned so the user can reattach)\n- Once exited, EnterWorktree can be called again to create a fresh worktree\n".to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "action": {
                    "description": "\"keep\" leaves the worktree and branch on disk; \"remove\" deletes both.",
                    "type": "string",
                    "enum": ["keep", "remove"]
                },
                "discard_changes": {
                    "description": "Required true when action is \"remove\" and the worktree has uncommitted files or unmerged commits. The tool will refuse and list them otherwise.",
                    "type": "boolean"
                }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
    }
}

/// The schema rejection for a worktree call.
pub fn validate(name: &str, input: &Value) -> Option<NativeInvalid> {
    let fields = input.as_object()?;
    let mut lines: Vec<String> = Vec::new();
    let mut issues: Vec<Value> = Vec::new();
    match name {
        "EnterWorktree" => {
            for field in ["name", "path"] {
                if let Some(value) = fields.get(field)
                    && !value.is_string()
                {
                    lines.push(format!(
                        "The parameter `{field}` type is expected as `string` but provided as `unknown`"
                    ));
                    issues.push(json!({
                        "expected": "string",
                        "code": "invalid_type",
                        "path": [field],
                        "message": "Invalid input",
                    }));
                }
            }
            if let Some(worktree_name) = fields.get("name").and_then(Value::as_str)
                && let Err(message) = git::validate_name(worktree_name)
            {
                issues.push(json!({
                    "code": "custom",
                    "message": message,
                    "path": ["name"],
                }));
            }
            if fields.get("name").is_some() && fields.get("path").is_some() {
                issues.push(json!({
                    "code": "custom",
                    "message": "Provide at most one of `name` or `path`, not both.",
                    "path": ["path"],
                }));
            }
            unexpected(fields, &["name", "path"], &mut lines, &mut issues);
        }
        "ExitWorktree" => {
            match fields.get("action") {
                Some(Value::String(action)) if action == "keep" || action == "remove" => {}
                // The enum schema reports `invalid_value` for a missing
                // action as it does for a wrong value, with no formatted line.
                _ => issues.push(json!({
                    "code": "invalid_value",
                    "values": ["keep", "remove"],
                    "path": ["action"],
                    "message": "Invalid input",
                })),
            }
            if let Some(discard) = fields.get("discard_changes")
                && !discard.is_boolean()
            {
                lines.push(
                    "The parameter `discard_changes` type is expected as `boolean` but provided as `unknown`"
                        .to_owned(),
                );
                issues.push(json!({
                    "expected": "boolean",
                    "code": "invalid_type",
                    "path": ["discard_changes"],
                    "message": "Invalid input",
                }));
            }
            unexpected(fields, &["action", "discard_changes"], &mut lines, &mut issues);
        }
        _ => return None,
    }
    if issues.is_empty() {
        return None;
    }
    let pretty = serde_json::to_string_pretty(&Value::Array(issues)).unwrap_or_default();
    let tool_use_result = format!("InputValidationError: {pretty}");
    let content = if lines.is_empty() {
        format!("<tool_use_error>InputValidationError: {pretty}</tool_use_error>")
    } else {
        let plural = if lines.len() > 1 { "issues" } else { "issue" };
        format!(
            "<tool_use_error>InputValidationError: {name} failed due to the following {plural}:\n{}</tool_use_error>",
            lines.join("\n")
        )
    };
    Some(NativeInvalid { content, tool_use_result })
}

fn unexpected(
    fields: &serde_json::Map<String, Value>,
    allowed: &[&str],
    lines: &mut Vec<String>,
    issues: &mut Vec<Value>,
) {
    let unexpected: Vec<String> =
        fields.keys().filter(|key| !allowed.contains(&key.as_str())).cloned().collect();
    if unexpected.is_empty() {
        return;
    }
    for key in &unexpected {
        lines.push(format!("An unexpected parameter `{key}` was provided"));
    }
    issues.push(json!({
        "code": "unrecognized_keys",
        "keys": unexpected,
        "path": [],
        "message": "Invalid input",
    }));
}

/// The reference's `validateInput` refusal for a worktree call in a subagent
/// (`mDe()`): a create is refused, an exit is refused outright, and a path
/// entry passes validation (its `VSn` constraints run in `enter_for_agent`).
pub fn subagent_refusal(name: &str, input: &Value, cwd: &Path) -> Option<String> {
    match name {
        "ExitWorktree" => Some(
            "ExitWorktree cannot be called from a subagent with a cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's process-wide working directory. This agent is already isolated; use Bash with `cd` for directory changes within it.".to_owned(),
        ),
        "EnterWorktree"
            if input
                .get("path")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty) =>
        {
            Some(subagent_create_message(cwd))
        }
        _ => None,
    }
}

/// The create refusal's sentence. The reference's `mDe()` validateInput picks
/// the managed-path tail when the subagent's cwd is strictly inside the
/// repository root (`r.startsWith(s + sep)`), not when it is under
/// `.claude/worktrees`.
fn subagent_create_message(cwd: &Path) -> String {
    let inside = common_root(cwd).is_some_and(|root| {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        cwd != root && cwd.starts_with(&root)
    });
    let tail = if inside {
        "To switch this agent into an existing worktree managed by Forge (under .claude/worktrees/ of this repository), call EnterWorktree with `path`. To work in any other directory, spawn an Agent with `cwd` set to it."
    } else {
        "To work in a different directory (including a worktree), spawn an Agent with `cwd` set to it."
    };
    format!(
        "EnterWorktree cannot create a worktree from a subagent with a cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's process-wide working directory. {tail}"
    )
}

/// A subagent's `EnterWorktree`: only a path entry into an existing worktree
/// is allowed, and it moves the agent's own directory cell, never the
/// parent's process-wide cwd.
fn enter_for_agent(requested_path: Option<&str>, host: &dyn WorktreeHost) -> WorktreeOutcome {
    let Some(raw) = requested_path else {
        return WorktreeOutcome::Failed {
            message: wrap_tool_error(&subagent_create_message(host.cwd())),
        };
    };
    let current = host.cwd().to_path_buf();
    let target = resolve_path(raw, &current);
    let Some(root) = common_root(&current) else {
        return WorktreeOutcome::Failed {
            message: wrap_tool_error(
                "Cannot enter an existing worktree: the current directory is not in a git repository.",
            ),
        };
    };
    let root_real = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let cwd_real = std::fs::canonicalize(&current).unwrap_or_else(|_| current.clone());
    let target_real = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
    // `VSn`'s order: the main working tree, the current directory, the cwd's
    // place in the repository, then the managed location.
    if target_real == root_real {
        return WorktreeOutcome::Failed {
            message: wrap_tool_error(&format!(
                "Cannot enter worktree: {raw} is the main working tree, not a linked worktree."
            )),
        };
    }
    if target_real == cwd_real {
        return WorktreeOutcome::Failed {
            message: wrap_tool_error(&format!(
                "Cannot enter worktree: {raw} is the current working directory."
            )),
        };
    }
    if cwd_real == root_real || !cwd_real.starts_with(&root_real) {
        let message = if cwd_real == root_real {
            format!(
                "Cannot enter worktree: the current working directory {} is the repository root, not an isolated worktree \u{2014} switching is only available to sessions whose working directory is inside a worktree of this repository.",
                current.display()
            )
        } else {
            format!(
                "Cannot enter worktree: the current working directory {} is not inside the repository at {}.",
                current.display(),
                root.display()
            )
        };
        return WorktreeOutcome::Failed { message: wrap_tool_error(&message) };
    }
    let target = match validate_existing_worktree(&target, true) {
        Ok(target) => target,
        Err(message) => {
            return WorktreeOutcome::Failed { message: wrap_tool_error(&message) };
        }
    };
    // `ATr`: only the agent's own store moves. A poisoned cell still holds the
    // path; recover it rather than claiming a move that did not happen.
    if let Some(cell) = &host.agent_cwd() {
        let mut cwd = cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (*cwd).clone_from(&target);
    }
    let branch = git(&target, &["symbolic-ref", "--short", "HEAD"]);
    let branch_part =
        branch.as_ref().map(|branch| format!(" on branch {branch}")).unwrap_or_default();
    let message = format!(
        "Entered worktree at {}{branch_part}. This agent's working directory and write access now point at the worktree; the previous directory was left untouched.",
        target.display()
    );
    let mut tool_use_result = serde_json::Map::new();
    tool_use_result.insert("worktreePath".to_owned(), json!(target.to_string_lossy()));
    if let Some(branch) = &branch {
        tool_use_result.insert("worktreeBranch".to_owned(), json!(branch));
    }
    tool_use_result.insert("message".to_owned(), json!(message));
    WorktreeOutcome::Ok { message, tool_use_result: Value::Object(tool_use_result) }
}

/// The worktree-state row an entry publishes, per the reference's two
/// builders: the existing-path row (`dQn`, no launch fields) and the create
/// row (`Mht` through `LR`, launch branch and head).
enum RowKind {
    Existing {
        name: Option<String>,
        branch: Option<String>,
    },
    Created {
        name: String,
        branch: String,
        original_branch: String,
        entered_existing: bool,
    },
    /// A hook-created worktree: the reference's row names the hook path and
    /// the requested name, and marks `hookBased` (measured 2026-11-26).
    Hook {
        name: String,
    },
}

/// `EnterWorktree`.
pub fn enter(input: &Value, host: &dyn WorktreeHost) -> WorktreeOutcome {
    // JS truthiness: an empty `path` is no path (a create).
    let requested_path = input.get("path").and_then(Value::as_str).filter(|path| !path.is_empty());
    // The reference's `mDe()` branch: a subagent's entry is agent-local.
    if host.is_subagent() {
        return enter_for_agent(requested_path, host);
    }
    let prepared = match host.take_prepared() {
        Some(WorktreePrepared::Create { path }) => Some(path),
        _ => None,
    };
    let active = host.state();
    if active.is_some() && requested_path.is_none() {
        return WorktreeOutcome::Failed { message: wrap_tool_error(ALREADY) };
    }
    let current = host.current_cwd();
    // A switch into another existing worktree keeps the session's original
    // directory: the reference carries the existing state's `originalCwd`
    // forward (`dQn`), so exiting the new worktree returns to where the
    // session started, not to the worktree it came from.
    let original_cwd =
        active.as_ref().map_or_else(|| current.clone(), |state| state.original_cwd.clone());
    let (worktree_path, worktree_branch, message, entered_existing, hook_based, row_kind) =
        if let Some(raw) = requested_path {
            let target = resolve_path(raw, &current);
            // The reference's `checkPermissions` runs before the call: a
            // model-supplied path outside the repository's
            // `.claude/worktrees/` asks before `validate_existing_worktree`,
            // even for a missing directory or a non-git path. Only a call
            // already answered (or bypass mode) skips the ask; an allow rule
            // does not.
            let managed = managed_worktree(&target, &current);
            let allowed = host.permission_granted();
            if !managed && !allowed {
                let ask = relocation_ask(&target);
                if host.permission_ask() {
                    // The request carries the reference's `updatedInput`: the
                    // resolved path `s` in place of the model's spelling.
                    let mut updated = input.clone();
                    if let Value::Object(fields) = &mut updated {
                        fields.insert("path".to_owned(), json!(target.to_string_lossy()));
                    }
                    return WorktreeOutcome::NeedsPermission(WorktreePermissionAsk {
                        tool_name: "EnterWorktree".to_owned(),
                        input: updated,
                        message: Some(ask.question),
                        description: None,
                        suggestions: Vec::new(),
                        omit_suggestions: true,
                        reason: Some(("safetyCheck", ask.reason)),
                        blocked_path: None,
                        requires_user_interaction: true,
                        suppress_always_allow_rule: false,
                        matched_ask_rule: None,
                    });
                }
                return WorktreeOutcome::Denied {
                    message: ask.question,
                    reason: Some(("safetyCheck", ask.reason)),
                    non_execution_kind: "user-rejected",
                };
            }
            let target = match validate_existing_worktree(&target, active.is_some()) {
                Ok(target) => target,
                Err(message) => {
                    return WorktreeOutcome::Failed { message: wrap_tool_error(&message) };
                }
            };
            let branch = git(&target, &["symbolic-ref", "--short", "HEAD"]);
            let branch_part =
                branch.as_ref().map(|branch| format!(" on branch {branch}")).unwrap_or_default();
            let name = target.file_name().map(|name| name.to_string_lossy().into_owned());
            (
                target.clone(),
                branch.clone(),
                format!(
                    "Entered worktree at {}{branch_part}. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                    target.display()
                ),
                true,
                false,
                RowKind::Existing { name, branch },
            )
        } else if let Some(path) = prepared {
            // A `WorktreeCreate` hook made the worktree: no git branch, and the
            // removal goes back through its paired hook.
            (
                path.clone(),
                None,
                format!(
                    "Created worktree at {}. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                    path.display()
                ),
                false,
                true,
                RowKind::Hook {
                    name: input.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(),
                },
            )
        } else {
            let Some(_repo) = git::repo_root(&current) else {
                return WorktreeOutcome::Failed { message: OUTSIDE_REPO.to_owned() };
            };
            let name = input
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map_or_else(git::random_name, str::to_owned);
            let (path, entered_existing) = match git::create_local(&current, &name) {
                Ok(created) => created,
                Err(error) => {
                    return WorktreeOutcome::Failed {
                        message: format!("Failed to create worktree: {error}"),
                    };
                }
            };
            let branch =
                path.file_name().map(|leaf| format!("worktree-{}", leaf.to_string_lossy()));
            let branch_part =
                branch.as_ref().map(|branch| format!(" on branch {branch}")).unwrap_or_default();
            // The launch branch the row records, read before the create's move.
            let original_branch =
                git(&current, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
            let row_branch = branch.clone().unwrap_or_default();
            (
                path.clone(),
                branch,
                format!(
                    "Created worktree at {}{branch_part}. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                    path.display()
                ),
                entered_existing,
                false,
                RowKind::Created { name, branch: row_branch, original_branch, entered_existing },
            )
        };
    let original_head = git(&worktree_path, &["rev-parse", "HEAD"]);
    // The reference updates `currentSessionWorktree` and writes the row at the
    // transition (`LR`); the engine carries it into the round's exchange,
    // which writes it between the assistant's tool_use row and the tool
    // result. A subagent publishes no row.
    if !host.is_subagent() {
        let row = match row_kind {
            RowKind::Existing { name, branch } => {
                let mut row = serde_json::Map::new();
                row.insert("originalCwd".to_owned(), json!(original_cwd.to_string_lossy()));
                row.insert("preEnterOriginalCwd".to_owned(), json!(original_cwd.to_string_lossy()));
                row.insert("worktreePath".to_owned(), json!(worktree_path.to_string_lossy()));
                if let Some(name) = name {
                    row.insert("worktreeName".to_owned(), json!(name));
                }
                if let Some(branch) = branch {
                    row.insert("worktreeBranch".to_owned(), json!(branch));
                }
                row.insert("sessionId".to_owned(), json!(host.session_id()));
                row.insert("enteredExisting".to_owned(), json!(true));
                Some(Value::Object(row))
            }
            RowKind::Created { name, branch, original_branch, entered_existing } => {
                let mut row = serde_json::Map::new();
                row.insert("originalCwd".to_owned(), json!(original_cwd.to_string_lossy()));
                row.insert("preEnterOriginalCwd".to_owned(), json!(original_cwd.to_string_lossy()));
                row.insert("worktreePath".to_owned(), json!(worktree_path.to_string_lossy()));
                row.insert("worktreeName".to_owned(), json!(name));
                row.insert("worktreeBranch".to_owned(), json!(branch));
                row.insert("originalBranch".to_owned(), json!(original_branch));
                row.insert(
                    "originalHeadCommit".to_owned(),
                    json!(original_head.clone().unwrap_or_default()),
                );
                row.insert("sessionId".to_owned(), json!(host.session_id()));
                if entered_existing {
                    row.insert("enteredExisting".to_owned(), json!(true));
                }
                Some(Value::Object(row))
            }
            RowKind::Hook { name } => {
                let mut row = serde_json::Map::new();
                row.insert("originalCwd".to_owned(), json!(original_cwd.to_string_lossy()));
                row.insert("preEnterOriginalCwd".to_owned(), json!(original_cwd.to_string_lossy()));
                row.insert("worktreePath".to_owned(), json!(worktree_path.to_string_lossy()));
                row.insert("worktreeName".to_owned(), json!(name));
                row.insert("sessionId".to_owned(), json!(host.session_id()));
                row.insert("hookBased".to_owned(), json!(true));
                Some(Value::Object(row))
            }
        };
        if let Some(row) = row {
            // The reference's `w1e` relocates the transcript to the worktree's
            // project slot and stamps its `relocated` row before `LR` writes
            // the transition row.
            host.publish_worktree(host.session_id(), row, Some(worktree_path.clone()));
        }
    }
    host.set_state(Some(WorktreeState {
        original_cwd,
        worktree_path: worktree_path.clone(),
        worktree_branch: worktree_branch.clone(),
        original_head,
        entered_existing,
        hook_based,
    }));
    host.set_cwd(&worktree_path);
    host.set_transcript_cwd(&worktree_path);
    let mut tool_use_result = serde_json::Map::new();
    tool_use_result.insert("worktreePath".to_owned(), json!(worktree_path.to_string_lossy()));
    if let Some(branch) = &worktree_branch {
        tool_use_result.insert("worktreeBranch".to_owned(), json!(branch));
    }
    tool_use_result.insert("message".to_owned(), json!(message));
    WorktreeOutcome::Ok { message, tool_use_result: Value::Object(tool_use_result) }
}

/// The worktree's changed-file and unmerged-commit counts. `None` is the
/// reference's `Zp` failure: the state could not be verified, so removal
/// without `discard_changes` is refused.
fn changes(state: &WorktreeState) -> Option<(u64, u64)> {
    let files = git(&state.worktree_path, &["status", "--porcelain"])
        .map(|text| text.lines().filter(|line| !line.trim().is_empty()).count() as u64)?;
    let commits = match &state.original_head {
        Some(head) => {
            git(&state.worktree_path, &["rev-list", "--count", &format!("{head}..HEAD")])?
                .parse()
                .ok()?
        }
        None => 0,
    };
    Some((files, commits))
}

/// `ef`'s restore target: the original directory, or - when it no longer
/// exists - the worktree, then the home directory, then the temp directory.
/// The bools are "the original is missing" and "the fallback is the worktree
/// itself".
fn restore_target(original: &Path, worktree: &Path) -> (PathBuf, bool, bool) {
    if original.exists() {
        return (original.to_path_buf(), false, false);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let temp =
        std::env::var_os("CLAUDE_CODE_TMPDIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    for candidate in [Some(worktree.to_path_buf()), home, Some(temp)].into_iter().flatten() {
        if candidate.exists() {
            let fell_back_to_worktree = candidate == worktree;
            return (candidate, true, fell_back_to_worktree);
        }
    }
    (worktree.to_path_buf(), true, true)
}

/// `iu`: the closing sentence, naming the missing original and the fallback.
/// Landing back in the worktree itself needs no restart advice.
fn back_in_sentence(
    original: &Path,
    restored: &Path,
    missing: bool,
    fell_back_to_worktree: bool,
) -> String {
    if !missing {
        return format!("Session is now back in {}.", restored.display());
    }
    let sentence = format!(
        "The original directory {} no longer exists, so the session is now in {}.",
        original.display(),
        restored.display()
    );
    if fell_back_to_worktree {
        sentence
    } else {
        format!("{sentence} Consider restarting Forge from an existing directory.")
    }
}

fn plural(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The repository's main working tree, even from inside one of its
/// worktrees: `--show-toplevel` names the worktree itself, while the common
/// git directory's parent is the main checkout.
fn common_root(cwd: &Path) -> Option<PathBuf> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() {
        return None;
    }
    let path = PathBuf::from(&text);
    let absolute = if path.is_absolute() { path } else { cwd.join(path) };
    let resolved = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    resolved.parent().map(Path::to_path_buf).or(Some(resolved))
}

/// Whether a worktree path lives under the repository's
/// `.claude/worktrees/`: the only paths the reference enters without asking.
/// Both the target and the worktrees directory must resolve, and the
/// directory must be its own real path (no symlink redirect).
fn managed_worktree(target: &Path, cwd: &Path) -> bool {
    let Some(repo) = common_root(cwd) else {
        return false;
    };
    let root = repo.join(".claude").join("worktrees");
    let (Ok(resolved_target), Ok(resolved_root)) =
        (std::fs::canonicalize(target), std::fs::canonicalize(&root))
    else {
        return false;
    };
    resolved_root == root && resolved_target.starts_with(&resolved_root)
}

/// The reference's `EnterWorktree` `checkPermissions` for a `path` outside
/// `.claude/worktrees/`: the question sentence and its `safetyCheck` reason.
struct RelocationAsk {
    question: String,
    reason: String,
}

fn relocation_ask(target: &Path) -> RelocationAsk {
    use unicode_normalization::UnicodeNormalization;
    let resolved = target.to_string_lossy().into_owned();
    let shown = sanitize_display(&resolved);
    let real = std::fs::canonicalize(target).ok().map(|path| path.to_string_lossy().into_owned());
    let sanitized_real = real.as_deref().map(sanitize_display);
    let sanitized = shown != resolved
        || real
            .as_deref()
            .zip(sanitized_real.as_deref())
            .is_some_and(|(raw_real, clean)| raw_real != clean);
    let marker = if sanitized { " (path sanitized for display)" } else { "" };
    // The resolves-to clause appears only when the target exists and its real
    // path differs from the shown path after NFC normalization.
    let resolution_clause = match sanitized_real.as_deref() {
        Some(real_shown) if !real_shown.nfc().eq(shown.nfc()) => {
            format!(" (resolves to \"{real_shown}\")")
        }
        _ => String::new(),
    };
    RelocationAsk {
        question: format!(
            "Enter the worktree at \"{shown}\"{resolution_clause}{marker}? This moves the session's working directory and write access there, and loads project configuration (CLAUDE.md, settings) from that location."
        ),
        reason: format!(
            "permission-root relocation to \"{shown}\"{resolution_clause}{marker} \u{2014} a model-supplied worktree outside .claude/worktrees/"
        ),
    }
}

/// `Yp`: control, format, private-use, unassigned and separator characters
/// become U+FFFD; the ASCII space stays.
fn sanitize_control(text: &str) -> String {
    static CONTROL: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let pattern = CONTROL.get_or_init(|| {
        regex::Regex::new(
            r"[\p{Cc}\p{Cf}\p{Cn}\p{Co}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}\u{2800}]|\p{Zs}",
        )
        .ok()
    });
    let Some(pattern) = pattern else {
        return text.to_owned();
    };
    pattern
        .replace_all(
            text,
            |captures: &regex::Captures| {
                if &captures[0] == " " { " ".to_owned() } else { "\u{FFFD}".to_owned() }
            },
        )
        .into_owned()
}

/// The reference's display sanitizer `g`: `Yp` then the quote-like set.
fn sanitize_display(text: &str) -> String {
    static QUOTES: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let pattern = QUOTES.get_or_init(|| {
        regex::Regex::new(
            r#"["\u{201C}\u{201D}\u{201F}\u{2033}\u{2036}\u{FF02}\u{301D}\u{301E}\u{301F}\u{02BA}\u{02EE}\u{02DD}\u{05F4}]"#,
        )
        .ok()
    });
    let control = sanitize_control(text);
    match pattern {
        Some(pattern) => pattern.replace_all(&control, "\u{FFFD}").into_owned(),
        None => control,
    }
}

/// `ExitWorktree`.
pub fn exit(input: &Value, host: &dyn WorktreeHost) -> WorktreeOutcome {
    if host.is_subagent()
        && let Some(message) = subagent_refusal("ExitWorktree", input, host.cwd())
    {
        return WorktreeOutcome::Failed { message: wrap_tool_error(&message) };
    }
    let prepared = match host.take_prepared() {
        Some(WorktreePrepared::Remove(removal)) => Some(removal),
        _ => None,
    };
    let Some(active) = host.state() else {
        return WorktreeOutcome::Failed { message: wrap_tool_error(NO_SESSION) };
    };
    let action = input["action"].as_str().unwrap_or_default();
    let discard = input["discard_changes"].as_bool() == Some(true);
    // A worktree the session entered via `path` (or resumed into) is not the
    // session's to remove.
    if action == "remove" && active.entered_existing {
        let message = format!(
            "This session is not the owner of the worktree at {} \u{2014} it either entered a pre-existing worktree via EnterWorktree({{path}}) or resumed into a checkout whose liveness lock another running Forge session still holds \u{2014} so this tool will not remove it. Use action: \"keep\" to return to {}. If no other session is using it, remove it yourself with `git worktree remove`; while a live session's lock is present, git will refuse and name the owner.",
            active.worktree_path.display(),
            active.original_cwd.display()
        );
        return WorktreeOutcome::Failed { message: wrap_tool_error(&message) };
    }
    let change = changes(&active);
    if action == "remove" && !discard && change.is_none() {
        let message = format!(
            "Could not verify worktree state at {}. Refusing to remove without explicit confirmation. Re-invoke with discard_changes: true to proceed \u{2014} or use action: \"keep\" to preserve the worktree.",
            active.worktree_path.display()
        );
        return WorktreeOutcome::Failed { message: wrap_tool_error(&message) };
    }
    let (files, commits) = change.unwrap_or((0, 0));
    let branch = active.worktree_branch.clone();
    let branch_part =
        branch.as_ref().map(|branch| format!(" on branch {branch}")).unwrap_or_default();
    let cwd = active.original_cwd.display().to_string();
    let (restored, missing, fell_back_to_worktree) =
        restore_target(&active.original_cwd, &active.worktree_path);
    let back_in = back_in_sentence(&active.original_cwd, &restored, missing, fell_back_to_worktree);
    if action == "keep" {
        let message = format!(
            "Exited worktree. Your work is preserved at {}{branch_part}. {back_in}",
            active.worktree_path.display()
        );
        host.set_state(None);
        // The exit's row carries `worktreeSession: null`, repeated at every
        // close (the reference's `LR(null, ...)`). A subagent publishes none.
        // The restore moves the transcript back before the row, as the
        // reference's `w1e` does.
        if !host.is_subagent() {
            host.publish_worktree(host.session_id(), Value::Null, Some(restored.clone()));
        }
        host.set_cwd(&restored);
        host.set_transcript_cwd(&restored);
        let mut tool_use_result = serde_json::Map::new();
        tool_use_result.insert("action".to_owned(), json!("keep"));
        tool_use_result.insert("originalCwd".to_owned(), json!(cwd));
        tool_use_result
            .insert("worktreePath".to_owned(), json!(active.worktree_path.to_string_lossy()));
        if let Some(branch) = &branch {
            tool_use_result.insert("worktreeBranch".to_owned(), json!(branch));
        }
        tool_use_result.insert("message".to_owned(), json!(message));
        return WorktreeOutcome::Ok { message, tool_use_result: Value::Object(tool_use_result) };
    }
    if (files > 0 || commits > 0) && !discard {
        let mut parts: Vec<String> = Vec::new();
        if files > 0 {
            parts.push(plural(files, "uncommitted file", "uncommitted files"));
        }
        if commits > 0 {
            parts.push(format!(
                "{} on {}",
                plural(commits, "commit", "commits"),
                branch.as_deref().unwrap_or("the worktree branch")
            ));
        }
        let message = format!(
            "Worktree has {}. Removing will discard this work permanently. Confirm with the user, then re-invoke with discard_changes: true \u{2014} or use action: \"keep\" to preserve the worktree.",
            parts.join(" and ")
        );
        return WorktreeOutcome::Failed { message: wrap_tool_error(&message) };
    }
    let removed = match prepared {
        // The paired `WorktreeRemove` hook owns a hook-based worktree; its
        // success counts even when the directory is left behind.
        Some(WorktreeRemoval::Removed) => true,
        Some(WorktreeRemoval::Failed) => false,
        // No hook (or no hook-based worktree): git removes it. A created
        // worktree carries the reference's liveness lock, which must be
        // released first; the path argument is separate so a path with
        // spaces survives.
        Some(WorktreeRemoval::NotConfigured) | None => {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&active.original_cwd)
                .args(["worktree", "unlock"])
                .arg(&active.worktree_path)
                .output();
            Command::new("git")
                .arg("-C")
                .arg(&active.original_cwd)
                .args(["worktree", "remove", "--force"])
                .arg(&active.worktree_path)
                .output()
                .is_ok_and(|output| output.status.success())
        }
    };
    if removed && let Some(branch) = &branch {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&active.original_cwd)
            .args(["branch", "-D", branch])
            .output();
    }
    let mut discarded: Vec<String> = Vec::new();
    if removed {
        if commits > 0 {
            discarded.push(plural(commits, "commit", "commits"));
        }
        if files > 0 {
            discarded.push(plural(files, "uncommitted file", "uncommitted files"));
        }
    }
    let discarded_part = if discarded.is_empty() {
        String::new()
    } else {
        format!(" Discarded {}.", discarded.join(" and "))
    };
    let message = if removed {
        format!(
            "Exited and removed worktree at {}.{discarded_part} {back_in}",
            active.worktree_path.display()
        )
    } else {
        format!(
            "Exited worktree but could not remove it \u{2014} kept at {}. {back_in}",
            active.worktree_path.display()
        )
    };
    host.set_state(None);
    // Removing clears the session's worktree row even when the removal
    // failed: the reference's single restore path always writes `null`. A
    // subagent publishes none.
    if !host.is_subagent() {
        host.publish_worktree(host.session_id(), Value::Null, Some(restored.clone()));
    }
    host.set_cwd(&restored);
    host.set_transcript_cwd(&restored);
    let mut tool_use_result = serde_json::Map::new();
    tool_use_result.insert("action".to_owned(), json!("remove"));
    tool_use_result.insert("originalCwd".to_owned(), json!(cwd));
    tool_use_result
        .insert("worktreePath".to_owned(), json!(active.worktree_path.to_string_lossy()));
    if let Some(branch) = &branch {
        tool_use_result.insert("worktreeBranch".to_owned(), json!(branch));
    }
    tool_use_result.insert("discardedFiles".to_owned(), json!(if removed { files } else { 0 }));
    tool_use_result.insert("discardedCommits".to_owned(), json!(if removed { commits } else { 0 }));
    tool_use_result.insert("message".to_owned(), json!(message));
    WorktreeOutcome::Ok { message, tool_use_result: Value::Object(tool_use_result) }
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(cwd).args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// `VSn`'s checks for `EnterWorktree({path})`: the target must be a
/// registered worktree of its repository, not prunable, and not locked by
/// another session. A switch from inside a worktree is limited to the
/// repository's `.claude/worktrees/` location.
fn validate_existing_worktree(path: &Path, managed_only: bool) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|_| format!("Cannot enter worktree: {} is not a git worktree.", path.display()))?;
    let toplevel = git(&canonical, &["rev-parse", "--show-toplevel"]).ok_or_else(|| {
        format!("Cannot enter worktree: {} is not a git worktree.", path.display())
    })?;
    let toplevel = PathBuf::from(toplevel);
    let common = git(&canonical, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .or_else(|| git(&canonical, &["rev-parse", "--git-common-dir"]));
    let repo = common.as_deref().map_or_else(
        || canonical.clone(),
        |dir| {
            let dir = PathBuf::from(dir);
            let dir = if dir.is_absolute() { dir } else { canonical.join(dir) };
            dir.parent().map_or_else(|| canonical.clone(), Path::to_path_buf)
        },
    );
    if managed_only {
        let managed = repo.join(".claude").join("worktrees");
        if !canonical.starts_with(&managed) {
            return Err(format!(
                "Cannot enter worktree: {} is not under {}. Switching from this session is limited to worktrees managed by Forge (created under .claude/worktrees/ of this repository).",
                path.display(),
                managed.display()
            ));
        }
    }
    let not_registered = || {
        format!(
            "Cannot enter worktree: {} is not a registered worktree of {}. Run 'git -C {} worktree list' to see registered worktrees.",
            path.display(),
            repo.display(),
            repo.display()
        )
    };
    let list = git(&repo, &["worktree", "list", "--porcelain"]).ok_or_else(not_registered)?;
    let mut record = None;
    for block in list.split("\n\n") {
        let Some(entry) = block.lines().find_map(|line| line.strip_prefix("worktree ")) else {
            continue;
        };
        let entry = std::fs::canonicalize(entry).unwrap_or_else(|_| PathBuf::from(entry));
        if entry == canonical {
            record = Some(block.to_owned());
            break;
        }
    }
    let Some(record) = record else {
        return Err(not_registered());
    };
    if record.lines().any(|line| line.trim() == "prunable") {
        return Err(format!(
            "Cannot enter worktree: {} is marked prunable by git (its directory or administrative files are missing or broken).",
            path.display()
        ));
    }
    if let Some(reason) = record.lines().find_map(|line| line.strip_prefix("locked")) {
        let reason = reason.trim();
        // A Claude lock naming this process or a dead process is not another
        // session; a non-Claude lock is still refused.
        if claude_lock_is_foreign(reason) {
            return Err(format!(
                "Cannot enter worktree: {} belongs to another running Forge session (locked: {}). Wait for that session to finish or choose a different worktree.",
                path.display(),
                if reason.is_empty() { "no reason given" } else { reason }
            ));
        }
    }
    Ok(toplevel)
}

/// The reference's lock test (`kE`/`Kct`/`wke`): a lock belongs to another
/// session only when it names a different, live process. A non-Claude lock is
/// foreign too.
fn claude_lock_is_foreign(reason: &str) -> bool {
    let Some(pid) = regex::Regex::new(
        r"^claude (?:agent|session) .{1,255} \(pid (\d{1,10})(?: start .{1,255})?\)$",
    )
    .ok()
    .and_then(|regex| {
        regex
            .captures(reason)
            .and_then(|captures| captures.get(1))
            .and_then(|pid| pid.as_str().parse::<i32>().ok())
    }) else {
        return true;
    };
    if u32::try_from(pid).ok() == Some(std::process::id()) {
        return false;
    }
    process_alive(pid)
}

/// The reference's `kill(pid, 0)` test: success or EPERM means the process
/// exists, and only ESRCH is dead. The engine's own `process_alive` reads
/// EPERM as dead for its lock-classification caller; this tool's lock check
/// treats it as alive, so the two stay separate.
fn process_alive(pid: i32) -> bool {
    if pid == 0 {
        // `kill(0, 0)` probes this process's own group, which exists.
        return true;
    }
    if pid < 0 {
        return false;
    }
    rustix::process::Pid::from_raw(pid).is_some_and(|pid| match rustix::process::test_kill_process(
        pid,
    ) {
        Ok(()) => true,
        Err(error) => error == rustix::io::Errno::PERM,
    })
}

#[cfg(test)]
mod tests;
