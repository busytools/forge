//! Narrow workspace-state surface the threads MCP Tool impls
//! consume. Trait + mock for unit-testing the Tool impls without
//! spinning up a real Workspace. Mirrors `crate::mcp::peers::facade`.
//!
//! The production impl is `ProdThreadFacade` (below).

use std::sync::{Arc, Weak};

use forge_agent::client::SpawnFailureKind;
use forge_primitives::ThreadStatus;

use crate::SessionSlot;
use crate::peers::WrappedPrompt;
use crate::protocol::{Command, SessionChoice, ThreadSpawnReply};
use crate::workspace::{ResumeTarget, Workspace};

/// A delivery's own answer, and it has one shape: the prompt was accepted
/// (handed to the target's session queue, held for a successor's swap, or
/// parked for its connect). A prompt that reached no session is an error
/// instead, so "accepted" is the whole of what this claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadTargetStatus {
    Delivered,
}

/// Error from `deliver_thread_prompt`. A prompt not yet taken is not one:
/// a thread that never finishes connecting leaves a parked message that
/// `Workspace::expire_parked_for_slot` acknowledges back to its sender.
#[derive(Debug, PartialEq, Eq)]
pub enum ThreadDeliverError {
    /// No thread by `label` in `project_key` at all.
    UnknownLabel { project_key: String, label: String },
    /// The label's row exists but is not live - it crashed or was closed,
    /// and the row is kept so the label can be respawned. Distinct from
    /// [`Self::UnknownLabel`], which claims the label was never there.
    NotLive { project_key: String, label: String },
    /// The delivery did not happen: the handler found nothing that could
    /// take the prompt, the workspace channel failed, or the handler
    /// dropped its reply, so whether anything took the message is
    /// unknown. Distinct from [`Self::UnknownLabel`], which claims there
    /// is no live match.
    DispatchFailed { message: String },
}

/// Error from `deliver_prompt_to_orchestrator`. The caller wants to send a
/// prompt back to its orchestrator via the reserved `"orchestrator"` addressing
/// keyword.
#[derive(Debug, PartialEq, Eq)]
pub enum ThreadOrchestratorDeliverError {
    /// Caller resolves to no known session (defensive - should not
    /// happen with a valid caller slot).
    UnknownCaller,
    /// Caller is a project orchestrator - orchestrators have no orchestrator to talk back
    /// to. The `"orchestrator"` keyword is thread-only.
    OrchestratorCallerHasNoOrchestrator,
    /// Thread's recorded orchestrator session no longer resolves to a session
    /// in the pool (orchestrator session ended). The thread can't reach its
    /// orchestrator anymore.
    OrchestratorGone,
    /// The delivery did not happen (see
    /// [`ThreadDeliverError::DispatchFailed`]).
    DispatchFailed { message: String },
}

/// The label reserved for a project's own agent. A caller addresses it
/// as the `label` of an `agents__send_message` target;
/// `agents__spawn` rejects the label so no live thread can shadow the
/// keyword.
pub use forge_primitives::ORCHESTRATOR_LABEL;

/// Synchronous error from `spawn_thread`. All gating happens before
/// the workspace dispatch is even issued.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadSpawnError {
    /// Caller is a thread, not a project orchestrator. v1 is orchestrator-only.
    NotOrchestratorCaller,
    /// `label` is empty after trim.
    EmptyLabel,
    /// `label` collides with the reserved `"orchestrator"` keyword
    /// (threads MCP uses it as an addressing target for the thread's
    /// own orchestrator - see [`ORCHESTRATOR_LABEL`]).
    ReservedLabel,
    /// `label` carries the `orchestrator-legacy-` prefix the reserved-label
    /// migration mints for a renamed pre-cut thread. `record_thread_row`
    /// upserts by label, so a second thread under it would overwrite the
    /// migrated seat's durable row.
    LegacyLabel { label: String },
    /// `label` carries a slash. claude rewrites one before deriving its
    /// worktree path and branch, so forge's own composition from the raw
    /// label names a directory and a branch claude never uses (#1603).
    LabelWithPathSeparator,
    /// `charter` is empty after trim.
    EmptyCharter,
    /// Caller's session key resolves to no known project (defensive;
    /// the tools closure-bind a real key at spawn time, so this
    /// should never fire in practice).
    UnknownCallerProject,
    /// The spawn did not complete. A pre-dispatch refusal on a transient
    /// state (a refused spawn's worktree rollback still running) lands
    /// here, as does a workspace error after dispatch (e.g. tag-write
    /// failed). Forwarded as-is to the LLM.
    DispatchFailed { message: String },
    /// The thread's git worktree is missing or unusable, so nothing was
    /// spawned: claude could not create `--worktree <label>` (its reason
    /// passed through verbatim), or the composed path belongs to another
    /// project's checkout or thread and was refused before anything
    /// could touch it.
    WorktreeCreationFailed { reason: String },
    /// `resume_session` was set and the label's prior session could not
    /// be looked up: the transcript directory, a transcript in it, or the
    /// row is unreadable, so the lookup could not answer. Nothing was
    /// spawned. A label with no prior session is not this - that one falls
    /// back to a fresh session and reports it - and a row naming a session
    /// with no transcript on disk is `NothingToResume`.
    ResumeLookupFailed { label: String, message: String },
    /// `resume_session` was set and the label's row names a session with no
    /// transcript on disk: the thread died before connecting, or never ran a
    /// turn. Nothing was spawned; the caller is told the fresh-spawn
    /// route. `transcript_path` is the file the check looked for, when the
    /// session id names one.
    NothingToResume { label: String, session_id: String, transcript_path: Option<String> },
}

/// Synchronous error from `update_thread`. Gating (orchestrator-only, non-empty
/// label, at least one supplied field) happens in the tool before the
/// call, so these are the outcomes only the store can decide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadUpdateError {
    /// Caller's session key resolves to no known project (defensive).
    UnknownCallerProject,
    /// No persisted dynamic-thread row for `label` in the caller's
    /// project. Update never creates one.
    NoSuchThread { label: String, project_key: String },
    /// The store read or write failed, or the store isn't open.
    StoreFailed { message: String },
}

/// Synchronous outcome of `despawn_thread` - the success-shaped half
/// of a `Command::DespawnThread`. Gating + dispatch errors are the
/// `Err` arm of the result; these two variants are what the
/// `agents__despawn` Tool renders as `status: "despawned" | "blocked"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DespawnOutcome {
    /// Thread torn down. `worktree_cleanup_warning` is `Some` when the
    /// post-teardown `git worktree remove` failed (the thread is still
    /// gone; only the worktree directory lingers).
    /// `branch_cleanup_warning` is `Some` when the `worktree-<label>`
    /// branch was left in place because it holds commits reachable from
    /// no other ref, or the check failed.
    Despawned { worktree_cleanup_warning: Option<String>, branch_cleanup_warning: Option<String> },
    /// Despawn refused: the worktree is dirty (uncommitted/untracked or
    /// unpushed) and `force` was not set. `reason` names what is dirty;
    /// the thread stays live.
    Blocked { reason: String },
}

/// Synchronous error from `despawn_thread`. Gating (orchestrator-only,
/// non-empty label) happens before dispatch; `UnknownLabel` is
/// surfaced from the handler's `NotFound`, and `DispatchFailed` from
/// its `Failed`.
#[derive(Debug, PartialEq, Eq)]
pub enum ThreadDespawnError {
    /// Caller is a thread, not a project orchestrator. Despawn is orchestrator-only.
    NotOrchestratorCaller,
    /// `label` is empty after trim.
    EmptyLabel,
    /// Caller's session key resolves to no known project (defensive).
    UnknownCallerProject,
    /// No live thread matched `label` in the caller's project.
    UnknownLabel { label: String, project_key: String },
    /// The despawn did not happen. The workspace channel failed, the
    /// handler dropped the reply, or the store could not be read or
    /// written, so whether a thread's row exists is unknown; or the handler
    /// refused it before any teardown - the thread's worktree collides with
    /// another project's tree or a project's own checkout, another
    /// project's thread rows are unreadable, a refused spawn's rollback
    /// claim holds it, or another operation already holds the worktree
    /// claim - leaving the row untouched. Distinct from
    /// [`Self::UnknownLabel`], which claims there is none.
    DispatchFailed { message: String },
}

/// Heuristic mapping from a raw spawn-error message, the typed `kind` and
/// the thread's `is_git_repo_at_spawn` flag to a typed [`ThreadSpawnError`].
///
/// Routing rules:
///
/// - A typed named spawn failure kind (anything but
///   `SpawnFailureKind::Unclassified`) is the truth and routes to
///   [`ThreadSpawnError::DispatchFailed`] before any message heuristic
///   runs.
/// - Forge's own fixed refusal phrases are checked next, before the
///   worktree heuristic, and stay [`ThreadSpawnError::DispatchFailed`]
///   whatever they interpolate: the cap, cleanup, live-label,
///   known-project, removed-account and no-project refusals, and the
///   transient discard-claim refusal (a refused spawn's worktree rollback
///   still running). Their fixed phrases are the part no interpolated
///   path, label or project name can split, so a name spelling "worktree"
///   cannot turn them into a worktree-creation failure.
/// - The message mentions "worktree" verbatim, OR matches a known
///   worktree-creation failure pattern ("failed to resolve base branch",
///   "already used by worktree") AND the thread was actually spawned
///   in a git repo (so `--worktree=<label>` was on the argv) →
///   [`ThreadSpawnError::WorktreeCreationFailed`]. The original message
///   is forwarded verbatim as `reason`.
/// - Everything else → [`ThreadSpawnError::DispatchFailed`].
///
/// The `is_git_repo_at_spawn` guard exists because a thread spawned in
/// a non-git-repo project (no `--worktree` on the argv) could not have
/// produced a worktree-creation failure. A "worktree" word arriving for
/// such a thread is suspicious - some other layer of the spawn pipe -
/// and falls through to [`ThreadSpawnError::DispatchFailed`] so the
/// LLM sees the raw message rather than a misclassified variant.
///
/// Matching is case-insensitive. The reason string passed back keeps
/// the original casing for verbatim LLM display.
///
/// ## Bridge-prefix contract (#245 Layer C blocker 2)
///
/// Async spawn failures arrive here pre-wrapped by the bridge in
/// `forge_agent::forge_sdk_bridge`:
///
/// - `"forge-sdk session spawn failed: {err}"`
/// - `"forge-sdk session resume failed: {err}"`
/// - `"forge-sdk session spawn failed after resume fallback (resume err: {a}; new err: {b})"`
///
/// The wrapper prefixes themselves carry no discriminator, but the
/// wrapped error can: `Error::CwdNotFound` and `Error::CwdInaccessible`
/// render the path they could not enter, and for a thread that path runs
/// through `.claude/worktrees/<label>`. That word is the worktree
/// heuristic's own key, so a message-only classifier reads a resume with
/// nowhere to start as a worktree that could not be CREATED, deletes the
/// thread's row, and tells the orchestrator something untrue. `kind`
/// carries the SDK's own variant for exactly that case; the substring
/// search below is what answers for everything the bridge could not name.
pub fn classify_thread_spawn_failure(
    message: &str,
    is_git_repo_at_spawn: bool,
    kind: SpawnFailureKind,
) -> ThreadSpawnError {
    // A named variant is the truth and the message is only how it
    // renders; searching the render cannot overrule it.
    if !matches!(kind, SpawnFailureKind::Unclassified) {
        return ThreadSpawnError::DispatchFailed { message: message.to_owned() };
    }
    // The cap refusal embeds the project key, which derives from a
    // directory path, so it can carry "worktree" without being a
    // worktree failure.
    if message.contains("thread limit reached") {
        return ThreadSpawnError::DispatchFailed { message: message.to_owned() };
    }
    // The cleanup refusal is forge's own sentence, so it is recognised by
    // its own closing phrase - the part no label interpolated into the
    // sentence can split - and whatever that label happens to spell cannot
    // turn it into a worktree-creation failure.
    if message.contains("is still cleaning up; retry once it finishes") {
        return ThreadSpawnError::DispatchFailed { message: message.to_owned() };
    }
    // The transient discard-claim refusal is forge's own sentence and
    // embeds the worktree path and the holder's label and project, any of
    // which may spell "worktree", so it is recognised by the fixed tail no
    // interpolation can split.
    if message.contains("retry once the rollback finishes") {
        return ThreadSpawnError::DispatchFailed { message: message.to_owned() };
    }
    // The live-label refusal is forge's own sentence and carries the label
    // and the holder's slot, either of which may spell "worktree", so it is
    // recognised by the phrase no label can split.
    if message.contains("is already live (session ") {
        return ThreadSpawnError::DispatchFailed { message: message.to_owned() };
    }
    // The known-project refusal is forge's own sentence and carries a
    // project's name - whatever that project is called, "worktree"
    // included - so it is recognised by the phrase no name can split.
    if message.contains("which forge.toml declares") {
        return ThreadSpawnError::DispatchFailed { message: message.to_owned() };
    }
    // The account-removed refusal is forge's own sentence and carries the
    // slot and account names, either of which may spell "worktree", so it
    // is recognised by the phrase no name can split.
    if message.contains("configuration no longer declares") {
        return ThreadSpawnError::DispatchFailed { message: message.to_owned() };
    }
    // The no-project refusal is forge's own sentence and carries the slot
    // name, which may spell "worktree", so it is recognised by the phrase
    // no name can split.
    if message.contains("resolves to no project") {
        return ThreadSpawnError::DispatchFailed { message: message.to_owned() };
    }
    let lower = message.to_lowercase();
    let mentions_worktree = lower.contains("worktree");
    let resembles_branch_resolve = lower.contains("failed to resolve base branch");
    let resembles_already_exists = lower.contains("already used by worktree");
    if (mentions_worktree || resembles_branch_resolve || resembles_already_exists)
        && is_git_repo_at_spawn
    {
        return ThreadSpawnError::WorktreeCreationFailed { reason: message.to_owned() };
    }
    ThreadSpawnError::DispatchFailed { message: message.to_owned() }
}

/// Caller's project + orchestrator-or-not flag. Returned by
/// [`ThreadFacade::caller_project`].
#[derive(Debug, Clone)]
pub struct CallerProject {
    pub project_key: crate::ProjectKey,
    pub is_orchestrator: bool,
}

/// Whether a project's thread cap came from its
/// `[[orgs.projects]]` `max_threads` override or the built-in default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadCapSource {
    ProjectMaxThreads,
    Default,
}

/// Point-in-time thread-capacity read for the caller's project: the
/// cap the spawn path enforces, how many threads are live under it,
/// and where the cap came from. Produced by
/// [`ThreadFacade::capacity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadCapacity {
    pub project: String,
    pub cap: usize,
    pub live: usize,
    pub cap_source: ThreadCapSource,
}

/// The narrow workspace-state surface threads MCP Tool impls
/// depend on.
///
/// `spawn_thread` is async because the production impl awaits a
/// oneshot receiver wired into `Command::SpawnThread`. The remaining
/// methods are synchronous (one mutex acquire over in-memory state).
#[async_trait::async_trait]
pub trait ThreadFacade: Send + Sync {
    /// Resolve the caller's project key + orchestrator/thread flag.
    /// Returns `None` when `caller` matches no known session.
    fn caller_project(&self, caller: &SessionSlot) -> Option<CallerProject>;

    /// Dispatch a `Command::SpawnThread` and await its synchronous
    /// reply. Gating (orchestrator-only, non-empty label, non-empty charter)
    /// happens before dispatch. `resume_kick` is persisted rather than
    /// delivered now; it replaces the generic restart note when this
    /// thread resumes after a forge restart or a heal after a death while
    /// it was working (a turn in flight, a prompt queued for the CLI, or
    /// background work). A thread that was idle resumes with nothing
    /// delivered. `interactive` keeps the built-in
    /// `AskUserQuestion` tool, which every other thread is denied.
    /// `resume_session` resumes the label's most recent prior session
    /// instead of starting fresh. A label with no prior session resolves
    /// to `ResumeTarget::None`, which starts a fresh session and says so
    /// in the reply's [`SessionChoice`]; a row naming a session with no
    /// transcript on disk returns `ThreadSpawnError::NothingToResume`; a
    /// lookup that could not answer returns
    /// `ThreadSpawnError::ResumeLookupFailed`. A live thread already
    /// holding the label is refused as already live (`DispatchFailed`)
    /// before the transcript check, so its stored no-transcript row never
    /// turns that refusal into `NothingToResume`. `spawn_thread_for_heal`
    /// skips the no-transcript refusal.
    ///
    /// `cwd` names the tree the thread should run in when it is not the
    /// project's own - an absolute or `~`-prefixed path, resolved to its
    /// repo root. `None` keeps the project's path for a fresh spawn, and
    /// adopts the row's recorded tree for a resume that states none.
    ///
    /// `engine` is the spawn's own engine choice, already parsed from the
    /// tool's value. It outranks the project's `engine` and the org's for
    /// this thread, and the spawn records it so a resume, heal or restart
    /// comes back on the same binary. `None` falls through: a resume
    /// adopts the thread's recorded engine, and a thread whose row names
    /// none lets the config's key answer as before.
    async fn spawn_thread(
        &self,
        caller: &SessionSlot,
        label: String,
        charter: String,
        kick: Option<String>,
        resume_kick: Option<String>,
        interactive: bool,
        resume_session: bool,
        mcp_families: Option<Vec<String>>,
        cwd: Option<String>,
        engine: Option<forge_agent::client::Engine>,
    ) -> Result<ThreadSpawnReply, ThreadSpawnError>;

    /// The heal's resume: the same spawn with the transcript check off, so
    /// a dead seat comes back exactly as it did before that check existed -
    /// its retry loop receives the engine's missing-transcript failure as
    /// before. Ordinary spawns use [`Self::spawn_thread`]. The default
    /// forwards to [`Self::spawn_thread`]; `ProdThreadFacade` overrides it
    /// to skip the check.
    async fn spawn_thread_for_heal(
        &self,
        caller: &SessionSlot,
        label: String,
        charter: String,
        kick: Option<String>,
        resume_kick: Option<String>,
        interactive: bool,
        resume_session: bool,
        mcp_families: Option<Vec<String>>,
        cwd: Option<String>,
        engine: Option<forge_agent::client::Engine>,
    ) -> Result<ThreadSpawnReply, ThreadSpawnError> {
        self.spawn_thread(
            caller,
            label,
            charter,
            kick,
            resume_kick,
            interactive,
            resume_session,
            mcp_families,
            cwd,
            engine,
        )
        .await
    }

    /// Merge the supplied fields onto the stored dynamic-thread row for
    /// `label` in the caller's project, leaving a `None` field at its
    /// stored value. Errors with `NoSuchThread` when no row exists:
    /// update revises an existing thread, it never creates one. Takes
    /// effect on that thread's next respawn, since a session's system
    /// prompt and tool list are fixed when the session spawns.
    /// `mcp_families` follows the same contract: `None` leaves the
    /// stored selection alone, `Some(names)` replaces it - canonicalised
    /// by the tool - and `Some(empty)` resets it to every family.
    fn update_thread(
        &self,
        caller: &SessionSlot,
        label: &str,
        charter: Option<String>,
        kick: Option<String>,
        resume_kick: Option<String>,
        mcp_families: Option<Vec<String>>,
    ) -> Result<(), ThreadUpdateError>;

    /// Dispatch a `Command::DespawnThread` and await its result.
    /// Gating (orchestrator-only, non-empty label) happens before dispatch.
    /// `force` removes a dirty worktree; without it a dirty worktree
    /// blocks the despawn (`DespawnOutcome::Blocked`).
    async fn despawn_thread(
        &self,
        caller: &SessionSlot,
        label: &str,
        force: bool,
    ) -> Result<DespawnOutcome, ThreadDespawnError>;

    /// Snapshot of every thread in the caller's project. Returns an
    /// empty Vec when the caller resolves to no project.
    fn list_threads(&self, caller: &SessionSlot) -> Vec<ThreadStatus>;

    /// Snapshot of every project's threads: the real workspace walks
    /// `list_projects` in config order, the mock sorts its project keys.
    fn list_all_threads(&self) -> Vec<ThreadStatus>;

    /// The caller's project thread capacity: the cap the spawn path
    /// enforces (`max_threads` in the project's `[[orgs.projects]]`
    /// entry, else `DEFAULT_MAX_THREADS_PER_PROJECT`) paired with the
    /// live count.
    /// A plain data read - the same one the spawn path's cap check
    /// performs. Returns `None` when the caller resolves to no
    /// project.
    fn capacity(&self, caller: &SessionSlot) -> Option<ThreadCapacity>;

    /// Dispatch a thread-bound wrapped prompt. `Delivered` means the
    /// prompt was accepted - handed to the target's session queue, held for a
    /// successor's swap, or parked for its connect - which is the whole claim
    /// the sender's ack makes; anything that reached no session is an error.
    /// `UnknownLabel` when no live thread matches.
    async fn deliver_thread_prompt(
        &self,
        caller: &SessionSlot,
        target_label: &str,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadDeliverError>;

    /// Dispatch a thread-bound wrapped prompt to a project named by
    /// its `(org, project)` pair rather than the caller's own. The
    /// caller lives in another project, so the target cannot be
    /// resolved from it. Mirrors `deliver_thread_prompt` otherwise:
    /// an unknown label is an error and a sleeping target is not
    /// auto-spawned.
    async fn deliver_thread_prompt_to_project(
        &self,
        caller: &SessionSlot,
        org: &str,
        project: &str,
        target_label: &str,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadDeliverError>;

    /// Dispatch a wrapped prompt from a thread back to its orchestrator.
    /// Caller MUST be a thread. The target orchestrator is resolved from the
    /// caller's `ThreadEntry::spawned_by_session_id`. Same
    /// wire-shape contract as `deliver_thread_prompt`: `Delivered`
    /// means the orchestrator's session accepted it, and one the session could
    /// not take is an error.
    async fn deliver_prompt_to_orchestrator(
        &self,
        caller: &SessionSlot,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadOrchestratorDeliverError>;
}

/// The refusal for a label that cannot take a delivery: `None` when a live
/// thread matches, else the error naming which absence this is - a label
/// that is not in the project's pool at all, or a row kept because the
/// thread crashed. The two read very differently to the sender: one says
/// "check the label", the other "respawn it".
fn refused_delivery(
    threads: &[crate::threads::ThreadEntry],
    project_key: &str,
    label: &str,
) -> Option<ThreadDeliverError> {
    if crate::threads::live_thread_with_label(threads, label).is_some() {
        return None;
    }
    if threads.iter().any(|w| w.label == label) {
        return Some(ThreadDeliverError::NotLive {
            project_key: project_key.to_owned(),
            label: label.to_owned(),
        });
    }
    Some(ThreadDeliverError::UnknownLabel {
        project_key: project_key.to_owned(),
        label: label.to_owned(),
    })
}

/// Await a delivery's acceptance answer, mapping it to the caller's
/// ack. The handler answers `Ok(())` once the prompt was accepted and
/// `Err(reason)` when nothing could take it, so this is the one place
/// the ack is decided.
async fn await_delivery(
    rx: tokio::sync::oneshot::Receiver<Result<(), String>>,
) -> Result<ThreadTargetStatus, ThreadDeliverError> {
    match rx.await {
        Ok(Ok(())) => Ok(ThreadTargetStatus::Delivered),
        Ok(Err(message)) => Err(ThreadDeliverError::DispatchFailed { message }),
        Err(_) => Err(ThreadDeliverError::DispatchFailed {
            message: "the delivery handler dropped its reply".to_owned(),
        }),
    }
}

impl ThreadSpawnError {
    /// The sentence a caller reads. Shared with the spawn handler, which the
    /// command bus and the socket reach without the tool's own validation,
    /// so both seams refuse a label with the same words.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotOrchestratorCaller => {
                "agents__spawn is orchestrator-only; this session is a thread. Threads cannot \
                 spawn other threads in v1."
                    .to_owned()
            }
            Self::EmptyLabel => "label must be non-empty after trim".to_owned(),
            Self::ReservedLabel => format!(
                "label '{ORCHESTRATOR_LABEL}' is reserved - agents__send_message uses it as \
                 the addressing keyword for the caller's project's own agent. Pick a different label."
            ),
            Self::LegacyLabel { label } => format!(
                "label '{label}' carries the reserved 'orchestrator-legacy-' prefix that a \
                 store migration mints for a renamed pre-cut thread. Pick a different label."
            ),
            Self::LabelWithPathSeparator => {
                "label must not contain a slash ('/'): claude rewrites it in the worktree name, \
                 so forge's path and branch would point somewhere it never creates. Pick a label \
                 without one."
                    .to_owned()
            }
            Self::EmptyCharter => "charter must be non-empty after trim".to_owned(),
            Self::UnknownCallerProject => {
                "could not resolve caller to a known project (forge bug)".to_owned()
            }
            Self::DispatchFailed { message } => format!("thread spawn failed: {message}"),
            Self::WorktreeCreationFailed { reason } => {
                format!("worktree creation failed: {reason}")
            }
            Self::ResumeLookupFailed { label, message } => format!(
                "could not look up a prior session for '{label}': {message}. Nothing was spawned, \
                 because a failed lookup is not the same answer as no prior session; retry, or \
                 spawn without resume_session to start fresh"
            ),
            Self::NothingToResume { label, session_id, transcript_path } => match transcript_path {
                Some(path) => format!(
                    "nothing to resume for '{label}': the session {session_id} named by the \
                     label's row has no transcript at {path}, so there is nothing to continue; \
                     spawn without resume_session to start a fresh session under this label, \
                     restating cwd and engine: agents__list does not show a thread's cwd or \
                     engine, so take both from the handoff note the session that handed you \
                     this work wrote, if any, otherwise from the spawn request that created \
                     the thread"
                ),
                None => format!(
                    "nothing to resume for '{label}': the session {session_id} named by the \
                     label's row has no transcript on disk, so there is nothing to continue; \
                     spawn without resume_session to start a fresh session under this label, \
                     restating cwd and engine: agents__list does not show a thread's cwd or \
                     engine, so take both from the handoff note the session that handed you \
                     this work wrote, if any, otherwise from the spawn request that created \
                     the thread"
                ),
            },
        }
    }
}

/// The label rules a spawn must pass wherever it enters: empty, the
/// reserved `orchestrator`, the `orchestrator-legacy-` prefix the
/// reserved-label migration mints for a colliding pre-cut thread, and a
/// slash. Shared by the tool's validation and the spawn handler so the
/// MCP tool, the command bus and the socket cannot disagree about which
/// labels mint a thread.
pub(crate) fn validate_thread_label(label: &str) -> Result<(), ThreadSpawnError> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err(ThreadSpawnError::EmptyLabel);
    }
    if trimmed == ORCHESTRATOR_LABEL {
        return Err(ThreadSpawnError::ReservedLabel);
    }
    // A spawn may not name a label the migration minted: `record_thread_row`
    // upserts by label, so a second thread under it would overwrite the
    // migrated seat's durable row. The refusal names the attempted label
    // rather than the seat, because neither the prefix nor the label is the
    // seat's own name.
    if trimmed.starts_with(crate::store::reserved_label::LEGACY_PREFIX) {
        return Err(ThreadSpawnError::LegacyLabel { label: trimmed.to_owned() });
    }
    if label.contains('/') {
        return Err(ThreadSpawnError::LabelWithPathSeparator);
    }
    Ok(())
}

/// Validation chain shared by the production and mock `spawn_thread`
/// impls so tests exercise the real rules rather than a hand-copied
/// duplicate. `is_orchestrator` is the resolved caller role.
pub(super) fn validate_thread_spawn(
    is_orchestrator: bool,
    label: &str,
    charter: &str,
) -> Result<(), ThreadSpawnError> {
    if !is_orchestrator {
        return Err(ThreadSpawnError::NotOrchestratorCaller);
    }
    validate_thread_label(label)?;
    if charter.trim().is_empty() {
        return Err(ThreadSpawnError::EmptyCharter);
    }
    Ok(())
}

/// Undo the worktree a refused spawn's `ensure_worker_worktree` step
/// created, so a refusal strands neither worktree nor branch. `ensured`
/// is `None` when this spawn never touched a worktree.
///
/// The exclusion is the Discard claim state, not a lock held across the
/// removal: this spawn's own claim turns into the discard claim first,
/// under `worktree_claims`, and that state refuses a re-entrant spawn of
/// the same owner and label until the guard drops, so no spawn can be
/// admitted in between and lose the tree it ensured. The claims mutex is
/// released before the removal runs. A concurrent spawn anywhere in the
/// repository that won this tree holds it now - a claim, or a live seat,
/// in ANY project - so the rollback leaves it alone.
fn discard_refused_worktree(
    ws: &Workspace,
    project_key: &crate::target::ProjectKey,
    repo: &std::path::Path,
    label: &str,
    ensured: Option<(std::path::PathBuf, forge_env::worktree::WorktreeEnsure)>,
    claim: Option<&crate::workspace::WorktreeClaimGuard>,
) {
    let Some((worktree, outcome)) = ensured else { return };
    if !ws.begin_worktree_discard(claim, project_key, label) {
        tracing::debug!(
            target: "forge_workspace::mcp::threads",
            event_name = "spawn_refused_worktree_held_by_claim",
            project = %project_key.as_str(),
            %label,
            worktree = %worktree.display(),
            "a refused spawn's worktree is held by another claim; the rollback leaves it",
        );
        return;
    }
    if let Some(holder) = ws.worktree_held_elsewhere(&worktree, project_key, label) {
        tracing::debug!(
            target: "forge_workspace::mcp::threads",
            %label,
            worktree = %worktree.display(),
            %holder,
            "a refused spawn's worktree is held by another seat; the rollback leaves it",
        );
        return;
    }
    if let Some(warning) =
        forge_env::worktree::discard_worker_worktree(repo, label, &worktree, outcome)
    {
        tracing::warn!(
            target: "forge_workspace::mcp::threads",
            %label,
            worktree = %worktree.display(),
            %warning,
            "a refused spawn's fresh worktree stayed behind"
        );
    }
}

/// Production impl. Holds a `Weak<Workspace>` so construction doesn't
/// close a strong cycle through the Workspace -> bridge -> MCP ->
/// Tool -> facade -> Workspace path. Every method starts with
/// `upgrade()` and short-circuits when the workspace has been
/// dropped (only possible during shutdown).
pub struct ProdThreadFacade {
    workspace: Weak<Workspace>,
}

impl ProdThreadFacade {
    pub fn from_arc(workspace: &Arc<Workspace>) -> Arc<dyn ThreadFacade> {
        Arc::new(Self { workspace: Arc::downgrade(workspace) })
    }

    // The spawn seam's column list is pinned by the trait, and the heal's
    // flag only selects the no-transcript refusal; bundling the arguments
    // would sweep every call site without changing what a column means.
    #[allow(clippy::too_many_arguments)]
    async fn spawn_thread_inner(
        &self,
        caller: &SessionSlot,
        label: String,
        charter: String,
        kick: Option<String>,
        resume_kick: Option<String>,
        interactive: bool,
        resume_session: bool,
        mcp_families: Option<Vec<String>>,
        cwd: Option<String>,
        engine: Option<forge_agent::client::Engine>,
        check_transcript: bool,
    ) -> Result<ThreadSpawnReply, ThreadSpawnError> {
        let cp = self.caller_project(caller).ok_or(ThreadSpawnError::UnknownCallerProject)?;
        validate_thread_spawn(cp.is_orchestrator, &label, &charter)?;
        let ws = self.workspace.upgrade().ok_or_else(|| ThreadSpawnError::DispatchFailed {
            message: "workspace dropped".into(),
        })?;
        // A label whose despawn cleanup is still running is refused here,
        // before anything mints a worktree: that cleanup is deleting the
        // directory a resume would re-create, and re-attaching its branch
        // would leave the despawn reporting a branch it could not reap - a
        // failure this spawn made. The spawn handler reads the same mark;
        // this half is what keeps a refused spawn from minting anything.
        if ws.despawn_cleanup_pending(&cp.project_key, &label) {
            return Err(ThreadSpawnError::DispatchFailed {
                message:
                    "this label's previous despawn is still cleaning up; retry once it finishes"
                        .to_owned(),
            });
        }
        // The project view's path answers the is_git_repo probe the
        // failure classifier reads (the ThreadEntry is gone by the time
        // we see a spawn error).
        let Some(view) = ws.list_projects().into_iter().find(|v| v.key == cp.project_key) else {
            return Err(ThreadSpawnError::UnknownCallerProject);
        };
        // D7's fallback: a resume that states no tree resumes the one the
        // row records, so the session lands back where its JSONL lives.
        // A fresh spawn stating none keeps the project's own path (D9).
        // The row is read once here: its tree is both that fallback and
        // what a stated tree is judged against below.
        let row = if resume_session {
            ws.stored_thread_row(&cp.project_key, &label).unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::mcp::threads",
                    event_name = "thread_row_cwd_unreadable",
                    project = %cp.project_key.as_str(),
                    label = %label,
                    %error,
                    "reading the thread's recorded tree failed; resuming in the project \
                     path, which may be a different directory than the row names",
                );
                None
            })
        } else {
            None
        };
        let stated = cwd
            .as_deref()
            .map(str::to_owned)
            .or_else(|| row.as_ref().and_then(|row| row.cwd.clone()));
        // The tree this spawn runs the thread in: the stated path resolved
        // to its repo root, else the project's own path. Resolving here is
        // what makes the ensure, the run directory and the record agree -
        // they all compose from `root` below.
        let (root, stated_is_git) =
            crate::threads::thread_root_and_git(&view.path, stated.as_deref())
                .map_err(|message| ThreadSpawnError::DispatchFailed { message })?;
        // D3 again, before anything is ensured: the handler refuses this
        // as the shared core, but it runs after this half has already
        // recreated a worktree - and a refused spawn must not write into
        // a declared project's tree even transiently.
        if stated.is_some()
            && let Some(known) = ws.project_name_for_resolved_path(&root.to_string_lossy())
        {
            return Err(ThreadSpawnError::DispatchFailed {
                message: crate::spawn::known_project_refusal(&known, &view.name),
            });
        }
        // A resume that states a DIFFERENT tree than the row's cannot
        // carry the history: claude finds a conversation by the project
        // key derived from the directory it runs in, so a moved resume
        // dies "No conversation found". The thread's history is keyed to
        // its tree, so moving means despawn and a fresh spawn.
        if resume_session && let (Some(_), Some(row)) = (cwd.as_deref(), row.as_ref()) {
            let history =
                row.cwd.as_deref().map_or_else(|| view.path.clone(), std::path::PathBuf::from);
            let history = std::fs::canonicalize(&history).unwrap_or(history);
            if root != history {
                return Err(ThreadSpawnError::DispatchFailed {
                    message: format!(
                        "this resume states a different tree ('{}') than the one this \
                         thread's history lives in ('{}'); a conversation is found by the \
                         directory it ran in, so a thread moves trees only by being \
                         despawned and spawned fresh",
                        root.display(),
                        history.display(),
                    ),
                });
            }
        }
        // A row that already exists answers for gitness, exactly as it
        // does in `handle_spawn_thread`, so the worktree ensured below is
        // the one the spawn will actually run in. Probing here instead
        // would diverge on a project whose repo-ness changed since the
        // thread was spawned: the ensure would create a worktree nothing
        // uses and nothing cleans up, or skip one the resume needs. A
        // stated tree answers for itself: the row's gitness belongs to the
        // directory the row names.
        let is_git_repo_at_spawn = if let Some(stated_is_git) = stated_is_git {
            stated_is_git
        } else {
            ws.recorded_thread_is_git_repo(&cp.project_key, &label)
                .unwrap_or_else(|error| {
                    tracing::warn!(
                        target: "forge_workspace::mcp::threads",
                        event_name = "thread_row_gitness_unreadable",
                        project = %cp.project_key.as_str(),
                        label = %label,
                        %error,
                        "reading the thread's recorded gitness failed; probing the project path, \
                         which may ensure a different worktree than the row names",
                    );
                    None
                })
                .unwrap_or_else(|| forge_env::worktree::is_git_repo(&view.path))
        };
        // The one-live-thread-per-label guard lives in the shared
        // `handle_spawn_thread` core, so a boot re-spawn is deduped
        // against this one; a duplicate MCP spawn surfaces from there as
        // a dispatch error.
        //
        // The worktree is recreated before the spawn: a despawn removes
        // it, and `--worktree <label>` needs it to exist so the resumed
        // session lands back in the directory it first ran in. What
        // ensure did is kept so a refusal can undo exactly that work -
        // and, on the fallback below, so the fresh session inherits it.
        let mut ensured = None;
        // The checkout the thread's worktree belongs to: the CLI's
        // canonical root, which is the main checkout when the project is
        // itself a linked worktree (#2460). Every worktree operation here
        // - the ensure, the leftover clear under it, and a refusal's
        // discard - aims at it, not at the project path.
        let base = forge_env::worktree::worktree_base(&root);
        // Held until this function returns, after the core has inserted
        // the thread or refused it.
        let mut worktree_claim: Option<crate::workspace::WorktreeClaimGuard> = None;
        let (resume_existing, session_choice) = if resume_session {
            // The directory the label's sessions ran in: its worktree, or
            // the project root for a thread spawned without one. The
            // ensure, the tag write and the lookup below all take it from
            // `thread_tag_dir`, so they cannot disagree about where a
            // thread lives.
            let run_dir = crate::threads::thread_tag_dir(&root, &label, is_git_repo_at_spawn);
            if is_git_repo_at_spawn {
                // Claim the path before the ensure or the transcript
                // lookup can touch it, and hold it through the dispatch:
                // the claim is the atomic half of the collision check, so
                // a concurrent spawn in another project cannot pass
                // between the check and this spawn's insert.
                let claim = ws
                    .claim_worktree(
                        &run_dir,
                        &cp.project_key,
                        &label,
                        crate::workspace::WorktreeOp::Spawn,
                    )
                    .map_err(|refusal| {
                        if refusal.is_transient() {
                            ThreadSpawnError::DispatchFailed { message: refusal.to_string() }
                        } else {
                            ThreadSpawnError::WorktreeCreationFailed {
                                reason: format!(
                                    "this thread's worktree cannot be shared: {refusal}"
                                ),
                            }
                        }
                    })?;
                // Refuse before the ensure or the transcript lookup can
                // touch a tree that belongs to another project (#2460):
                // the base is repository-global, so the label alone does
                // not identify this project's worktree. The ensure is not
                // read-only - it clears a deregistered leftover and
                // rewrites a stale link - and the lookup would read that
                // project's conversation.
                if let Some(collision) = ws.worktree_collision(
                    &run_dir,
                    &cp.project_key,
                    &label,
                    crate::workspace::WorktreeOp::Spawn,
                ) {
                    return Err(if collision.is_transient() {
                        ThreadSpawnError::DispatchFailed { message: collision.to_string() }
                    } else {
                        ThreadSpawnError::WorktreeCreationFailed {
                            reason: format!("this thread's worktree cannot be shared: {collision}"),
                        }
                    });
                }
                // Released when this function returns, after the core has
                // inserted the thread or refused it.
                worktree_claim = Some(claim);
                match forge_env::worktree::ensure_worker_worktree(&base, &label, &run_dir) {
                    Ok(outcome) => ensured = Some((run_dir.clone(), outcome)),
                    Err(err) => {
                        return Err(ThreadSpawnError::WorktreeCreationFailed {
                            reason: err.to_string(),
                        });
                    }
                }
            }
            // A live label is refused by the shared core's label guard, as
            // it always was: skip the transcript check when one holds the
            // label, so a running thread that has not written its
            // transcript yet cannot turn the refusal into "nothing to
            // resume".
            let label_live = crate::threads::live_thread_with_label(
                &ws.list_live_threads(&cp.project_key),
                &label,
            )
            .is_some();
            match ws.resolve_thread_resume_session(
                &view.org,
                &view.name,
                &run_dir,
                &label,
                check_transcript && !label_live,
            ) {
                Ok(ResumeTarget::Found { session_id, restamp }) => {
                    if restamp {
                        // A pre-upgrade tag row carries no project; stamp
                        // it now, before the spawn, so the migration
                        // window is this one adoption and not every
                        // project's to reuse.
                        if let Err(error) = ws.stamp_adopted_thread_transcript(
                            &cp.project_key,
                            &label,
                            &session_id,
                            &run_dir,
                        ) {
                            // Like every other failure after the ensure:
                            // undo the worktree it minted.
                            discard_refused_worktree(
                                &ws,
                                &cp.project_key,
                                &base,
                                &label,
                                ensured.take(),
                                worktree_claim.as_ref(),
                            );
                            return Err(ThreadSpawnError::DispatchFailed {
                                message: format!(
                                    "stamping the adopted transcript's project failed: {error}"
                                ),
                            });
                        }
                    }
                    (Some(session_id), SessionChoice::Resumed)
                }
                // Best effort: a label with nothing to resume starts a
                // new session and the reply says so. The worktree the
                // ensure minted stays - it is where the new session runs.
                Ok(ResumeTarget::None) => (None, SessionChoice::FreshWithoutPrior),
                // The row names a session that never wrote a transcript:
                // there is nothing on disk to continue, and passing the id
                // to `--resume` only dies "No conversation found". Refuse
                // the orchestrator's spawn and name the fresh route.
                Ok(ResumeTarget::NoTranscript { session_id, transcript_path }) => {
                    let transcript_path = transcript_path.map(|path| path.display().to_string());
                    tracing::debug!(
                        target: "forge_workspace::mcp::threads",
                        event_name = "thread_resume_no_transcript",
                        project = %cp.project_key.as_str(),
                        label = %label,
                        session_id = %session_id,
                        transcript_path = transcript_path.as_deref().unwrap_or("none"),
                        "the label's row names a session with no transcript on disk; refusing \
                         the resume",
                    );
                    discard_refused_worktree(
                        &ws,
                        &cp.project_key,
                        &base,
                        &label,
                        ensured.take(),
                        worktree_claim.as_ref(),
                    );
                    return Err(ThreadSpawnError::NothingToResume {
                        label,
                        session_id,
                        transcript_path,
                    });
                }
                // A lookup that failed is not an absence. Starting fresh
                // on it would answer a question the lookup never
                // answered, leaving the caller holding context it does
                // not have.
                Err(error) => {
                    discard_refused_worktree(
                        &ws,
                        &cp.project_key,
                        &base,
                        &label,
                        ensured.take(),
                        worktree_claim.as_ref(),
                    );
                    return Err(ThreadSpawnError::ResumeLookupFailed {
                        label,
                        message: error.to_string(),
                    });
                }
            }
        } else {
            (None, SessionChoice::Fresh)
        };

        // The thread's row is written by the spawn handler itself, from
        // the same arguments, so there is nothing to persist here - and
        // one write path covers the boot re-spawn too.
        let spawn_label = label.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let cmd = Command::SpawnThread {
            project_key: cp.project_key.clone(),
            label,
            charter,
            spawned_by: caller.clone(),
            // Fresh unless the caller asked to resume; the resume
            // resolution above fills in the real session id.
            resume_existing,
            kick,
            resume_kick,
            interactive,
            mcp_families,
            // The resolved root, which the handler records on the row: a
            // spawn that stated no tree records none, so the row keeps
            // meaning the project's own path.
            cwd: stated.as_ref().map(|_| root.to_string_lossy().into_owned()),
            // A `resume_session` whose transcript lookup found nothing
            // still starts a fresh session, and the handler's resume-like
            // row read does not cover it - it arrives as a fresh spawn. The
            // row is still there, so the engine it records is still owed:
            // state it here, or the fresh occupant silently drops it.
            engine: engine.or_else(|| row.as_ref().and_then(|row| row.engine)),
            from_boot_respawn: false,
            return_to: Some(tx),
        };
        if let Err(err) = ws.dispatch(cmd) {
            discard_refused_worktree(
                &ws,
                &cp.project_key,
                &base,
                &spawn_label,
                ensured.take(),
                worktree_claim.as_ref(),
            );
            return Err(ThreadSpawnError::DispatchFailed {
                message: format!("dispatch failed: {err:?}"),
            });
        }
        match rx.await {
            Ok(Ok(mut reply)) => {
                reply.session_choice = session_choice;
                if let Some(warning) = reply.durability_warning.take() {
                    tracing::error!(
                        target: "forge_workspace::mcp::threads",
                        project = %cp.project_key.as_str(),
                        label = %spawn_label,
                        warning = %warning,
                        "the thread's row could not be recorded; it will not survive a forge restart",
                    );
                    reply.durability_warning = Some(warning);
                }
                Ok(reply)
            }
            Ok(Err(message)) => {
                discard_refused_worktree(
                    &ws,
                    &cp.project_key,
                    &base,
                    &spawn_label,
                    ensured.take(),
                    worktree_claim.as_ref(),
                );
                // The sync path's reply is a string the spawn handler
                // built, not an SDK error, so there is no variant to
                // name and the heuristics answer.
                Err(classify_thread_spawn_failure(
                    &message,
                    is_git_repo_at_spawn,
                    SpawnFailureKind::Unclassified,
                ))
            }
            // No rollback here: a dropped reply means the command may
            // still run, and the spawn it would do needs the worktree.
            Err(_) => Err(ThreadSpawnError::DispatchFailed {
                message: "spawn handler dropped reply channel".into(),
            }),
        }
    }
}

#[async_trait::async_trait]
impl ThreadFacade for ProdThreadFacade {
    fn caller_project(&self, caller: &SessionSlot) -> Option<CallerProject> {
        let ws = self.workspace.upgrade()?;
        let cx = crate::mcp::caller_context::caller_context(&ws, caller)?;
        Some(CallerProject { project_key: cx.project_key, is_orchestrator: cx.is_orchestrator })
    }

    async fn spawn_thread(
        &self,
        caller: &SessionSlot,
        label: String,
        charter: String,
        kick: Option<String>,
        resume_kick: Option<String>,
        interactive: bool,
        resume_session: bool,
        mcp_families: Option<Vec<String>>,
        cwd: Option<String>,
        engine: Option<forge_agent::client::Engine>,
    ) -> Result<ThreadSpawnReply, ThreadSpawnError> {
        self.spawn_thread_inner(
            caller,
            label,
            charter,
            kick,
            resume_kick,
            interactive,
            resume_session,
            mcp_families,
            cwd,
            engine,
            true,
        )
        .await
    }

    async fn spawn_thread_for_heal(
        &self,
        caller: &SessionSlot,
        label: String,
        charter: String,
        kick: Option<String>,
        resume_kick: Option<String>,
        interactive: bool,
        resume_session: bool,
        mcp_families: Option<Vec<String>>,
        cwd: Option<String>,
        engine: Option<forge_agent::client::Engine>,
    ) -> Result<ThreadSpawnReply, ThreadSpawnError> {
        self.spawn_thread_inner(
            caller,
            label,
            charter,
            kick,
            resume_kick,
            interactive,
            resume_session,
            mcp_families,
            cwd,
            engine,
            false,
        )
        .await
    }

    fn update_thread(
        &self,
        caller: &SessionSlot,
        label: &str,
        charter: Option<String>,
        kick: Option<String>,
        resume_kick: Option<String>,
        mcp_families: Option<Vec<String>>,
    ) -> Result<(), ThreadUpdateError> {
        let cp = self.caller_project(caller).ok_or(ThreadUpdateError::UnknownCallerProject)?;
        let ws = self.workspace.upgrade().ok_or_else(|| ThreadUpdateError::StoreFailed {
            message: "workspace dropped".into(),
        })?;
        match ws.update_thread_row(&cp.project_key, label, charter, kick, resume_kick, mcp_families)
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(ThreadUpdateError::NoSuchThread {
                label: label.to_owned(),
                project_key: cp.project_key.as_str().to_owned(),
            }),
            Err(err) => Err(ThreadUpdateError::StoreFailed { message: err.to_string() }),
        }
    }

    async fn despawn_thread(
        &self,
        caller: &SessionSlot,
        label: &str,
        force: bool,
    ) -> Result<DespawnOutcome, ThreadDespawnError> {
        let cp = self.caller_project(caller).ok_or(ThreadDespawnError::UnknownCallerProject)?;
        if !cp.is_orchestrator {
            return Err(ThreadDespawnError::NotOrchestratorCaller);
        }
        if label.trim().is_empty() {
            return Err(ThreadDespawnError::EmptyLabel);
        }
        let ws = self.workspace.upgrade().ok_or_else(|| ThreadDespawnError::DispatchFailed {
            message: "workspace dropped".into(),
        })?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let cmd = Command::DespawnThread {
            project_key: cp.project_key.clone(),
            label: label.to_owned(),
            force,
            respond: Some(tx),
        };
        if let Err(err) = ws.dispatch(cmd) {
            return Err(ThreadDespawnError::DispatchFailed {
                message: format!("dispatch failed: {err:?}"),
            });
        }
        match rx.await {
            Ok(crate::protocol::DespawnResult::Despawned {
                worktree_cleanup_warning,
                branch_cleanup_warning,
            }) => {
                Ok(DespawnOutcome::Despawned { worktree_cleanup_warning, branch_cleanup_warning })
            }
            Ok(crate::protocol::DespawnResult::Blocked { reason }) => {
                Ok(DespawnOutcome::Blocked { reason })
            }
            Ok(crate::protocol::DespawnResult::NotFound) => Err(ThreadDespawnError::UnknownLabel {
                label: label.to_owned(),
                project_key: cp.project_key.as_str().to_owned(),
            }),
            Ok(crate::protocol::DespawnResult::Failed { reason }) => {
                Err(ThreadDespawnError::DispatchFailed { message: reason })
            }
            Err(_) => Err(ThreadDespawnError::DispatchFailed {
                message: "despawn handler dropped reply channel".into(),
            }),
        }
    }

    fn list_threads(&self, caller: &SessionSlot) -> Vec<ThreadStatus> {
        let Some(cp) = self.caller_project(caller) else {
            return Vec::new();
        };
        let Some(ws) = self.workspace.upgrade() else {
            return Vec::new();
        };
        ws.list_live_threads(&cp.project_key)
            .iter()
            .map(|entry| ws.thread_status_snapshot(entry))
            .collect()
    }

    fn list_all_threads(&self) -> Vec<ThreadStatus> {
        let Some(ws) = self.workspace.upgrade() else {
            return Vec::new();
        };
        let mut all = Vec::new();
        for project in ws.list_projects() {
            for entry in ws.list_live_threads(&project.key) {
                all.push(ws.thread_status_snapshot(&entry));
            }
        }
        all
    }

    fn capacity(&self, caller: &SessionSlot) -> Option<ThreadCapacity> {
        let cp = self.caller_project(caller)?;
        let ws = self.workspace.upgrade()?;
        let (cap, cap_source) = ws
            .project_for_key(&cp.project_key)
            .and_then(|project| {
                project.max_threads.map(|cap| (cap, ThreadCapSource::ProjectMaxThreads))
            })
            .unwrap_or((crate::config::DEFAULT_MAX_THREADS_PER_PROJECT, ThreadCapSource::Default));
        Some(ThreadCapacity {
            project: cp.project_key.as_str().to_owned(),
            cap,
            live: ws.count_live_threads(&cp.project_key),
            cap_source,
        })
    }

    async fn deliver_thread_prompt(
        &self,
        caller: &SessionSlot,
        target_label: &str,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadDeliverError> {
        let cp = self.caller_project(caller).ok_or_else(|| ThreadDeliverError::UnknownLabel {
            project_key: "<unknown>".into(),
            label: target_label.into(),
        })?;
        let Some(ws) = self.workspace.upgrade() else {
            return Err(ThreadDeliverError::UnknownLabel {
                project_key: cp.project_key.as_str().into(),
                label: target_label.into(),
            });
        };
        // A crashed thread keeps its row (Failed) so the label stays
        // respawnable; that row is not addressable, and the refusal says so
        // rather than acking a prompt no session can take.
        if let Some(refusal) = refused_delivery(
            &ws.list_live_threads(&cp.project_key),
            cp.project_key.as_str(),
            target_label,
        ) {
            return Err(refusal);
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if let Err(err) = ws.dispatch(Command::DeliverThreadPrompt {
            caller: caller.clone(),
            project_key: cp.project_key,
            target_label: target_label.into(),
            wrapped,
            respond: Some(tx),
        }) {
            return Err(ThreadDeliverError::DispatchFailed {
                message: format!("dispatch failed: {err:?}"),
            });
        }
        await_delivery(rx).await
    }

    async fn deliver_thread_prompt_to_project(
        &self,
        caller: &SessionSlot,
        org: &str,
        project: &str,
        target_label: &str,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadDeliverError> {
        let unknown = || ThreadDeliverError::UnknownLabel {
            project_key: project.into(),
            label: target_label.into(),
        };
        let Some(ws) = self.workspace.upgrade() else {
            return Err(unknown());
        };
        let Some(view) = ws.list_projects().into_iter().find(|v| v.org == org && v.name == project)
        else {
            return Err(unknown());
        };
        if let Some(refusal) =
            refused_delivery(&ws.list_live_threads(&view.key), project, target_label)
        {
            return Err(refusal);
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if let Err(err) = ws.dispatch(Command::DeliverThreadPrompt {
            caller: caller.clone(),
            project_key: view.key,
            target_label: target_label.into(),
            wrapped,
            respond: Some(tx),
        }) {
            return Err(ThreadDeliverError::DispatchFailed {
                message: format!("dispatch failed: {err:?}"),
            });
        }
        await_delivery(rx).await
    }

    async fn deliver_prompt_to_orchestrator(
        &self,
        caller: &SessionSlot,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadOrchestratorDeliverError> {
        let Some(ws) = self.workspace.upgrade() else {
            return Err(ThreadOrchestratorDeliverError::UnknownCaller);
        };
        // Resolve the caller's project + current orchestrator via the shared
        // helper. The previous impl read `entry.spawned_by_session_id`
        // (set once at spawn time, never rewritten on orchestrator-resume) -
        // tells routed to the dead pre-resume session id and were
        // silently dropped. #298 Cause 2.
        let Some(cx) = crate::mcp::caller_context::caller_context(&ws, caller) else {
            return Err(ThreadOrchestratorDeliverError::UnknownCaller);
        };
        if cx.is_orchestrator {
            return Err(ThreadOrchestratorDeliverError::OrchestratorCallerHasNoOrchestrator);
        }
        let target_orchestrator_key = cx.orchestrator.clone();
        // Defensive: confirm the orchestrator's session is still in the pool
        // before dispatching. If it closed since the thread was
        // spawned, surface a clear error so the thread LLM can adapt.
        if !cx.orchestrator_running {
            return Err(ThreadOrchestratorDeliverError::OrchestratorGone);
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        if let Err(err) = ws.dispatch(Command::DeliverThreadPromptToOrchestrator {
            caller: caller.clone(),
            target_orchestrator_key,
            wrapped,
            respond: Some(tx),
        }) {
            return Err(ThreadOrchestratorDeliverError::DispatchFailed {
                message: format!("dispatch failed: {err:?}"),
            });
        }
        match rx.await {
            Ok(Ok(())) => Ok(ThreadTargetStatus::Delivered),
            Ok(Err(message)) => Err(ThreadOrchestratorDeliverError::DispatchFailed { message }),
            Err(_) => Err(ThreadOrchestratorDeliverError::DispatchFailed {
                message: "the delivery handler dropped its reply".to_owned(),
            }),
        }
    }
}

/// A captured `MockThreadFacade::spawn_thread` call:
/// `(caller, label, resolved charter, kick, resume_kick, interactive,
/// resume_session, mcp_families, cwd, engine)`.
#[cfg(test)]
type RecordedSpawnCall = (
    SessionSlot,
    String,
    String,
    Option<String>,
    Option<String>,
    bool,
    bool,
    Option<Vec<String>>,
    Option<String>,
    Option<forge_agent::client::Engine>,
);

/// A captured `MockThreadFacade::update_thread` call:
/// `(caller, label, charter, kick, resume_kick)`.
#[cfg(test)]
type RecordedUpdateCall =
    (SessionSlot, String, Option<String>, Option<String>, Option<String>, Option<Vec<String>>);

/// One captured `deliver_thread_prompt_to_project` call: the address it
/// was given, and the prompt it carried.
#[cfg(test)]
#[derive(Debug)]
pub struct RecordedProjectDelivery {
    pub caller: SessionSlot,
    pub org: String,
    pub project: String,
    pub label: String,
    pub wrapped: WrappedPrompt,
}

/// Mock for unit-testing the four Tool impls. Captures every
/// dispatched call into a Vec so tests can assert "tool X
/// dispatched spawn with these args" without spinning up a real
/// Workspace.
#[cfg(test)]
#[derive(Default)]
pub struct MockThreadFacade {
    /// Pre-loaded caller -> project mapping. Tests insert entries
    /// before invoking the tool.
    pub callers: parking_lot::Mutex<std::collections::HashMap<SessionSlot, CallerProject>>,
    /// Pre-loaded `live_threads` snapshot per project_key string.
    /// `list_threads` and `deliver_thread_prompt` both read from
    /// this.
    pub threads: parking_lot::Mutex<std::collections::HashMap<String, Vec<ThreadStatus>>>,
    /// Captured `spawn_thread` calls.
    pub spawn_calls: parking_lot::Mutex<Vec<RecordedSpawnCall>>,
    /// Pre-loaded reply for `spawn_thread`. When `None`, the mock
    /// returns `DispatchFailed { message: "no preloaded reply" }`.
    pub spawn_reply: parking_lot::Mutex<Option<Result<ThreadSpawnReply, ThreadSpawnError>>>,
    /// Captured `update_thread` calls.
    pub update_calls: parking_lot::Mutex<Vec<RecordedUpdateCall>>,
    /// Pre-loaded result for `update_thread`. When `None`, the mock
    /// reports success, so a test that cares only about the args passed
    /// through does not have to set it.
    pub update_result: parking_lot::Mutex<Option<Result<(), ThreadUpdateError>>>,
    /// Captured `deliver_thread_prompt` calls.
    pub deliver_calls: parking_lot::Mutex<Vec<(SessionSlot, String, WrappedPrompt)>>,
    /// Captured `deliver_thread_prompt_to_project` calls.
    pub deliver_to_project_calls: parking_lot::Mutex<Vec<RecordedProjectDelivery>>,
    /// Captured `despawn_thread` calls: (caller, label, force).
    pub despawn_calls: parking_lot::Mutex<Vec<(SessionSlot, String, bool)>>,
    /// Pre-loaded outcome for `despawn_thread` on a known label. When
    /// `None`, the mock reports `Despawned` with neither warning set.
    pub despawn_outcome: parking_lot::Mutex<Option<DespawnOutcome>>,
    /// Pre-loaded reply for `capacity`. When `None`, the mock derives
    /// it from the threads map: default cap, live count from the
    /// caller's project's entries.
    pub capacity_reply: parking_lot::Mutex<Option<ThreadCapacity>>,
}

#[cfg(test)]
impl MockThreadFacade {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn into_arc(self) -> std::sync::Arc<dyn ThreadFacade> {
        std::sync::Arc::new(self)
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl ThreadFacade for MockThreadFacade {
    fn caller_project(&self, caller: &SessionSlot) -> Option<CallerProject> {
        self.callers.lock().get(caller).cloned()
    }

    async fn spawn_thread(
        &self,
        caller: &SessionSlot,
        label: String,
        charter: String,
        kick: Option<String>,
        resume_kick: Option<String>,
        interactive: bool,
        resume_session: bool,
        mcp_families: Option<Vec<String>>,
        cwd: Option<String>,
        engine: Option<forge_agent::client::Engine>,
    ) -> Result<ThreadSpawnReply, ThreadSpawnError> {
        let cp = self.caller_project(caller).ok_or(ThreadSpawnError::UnknownCallerProject)?;
        validate_thread_spawn(cp.is_orchestrator, &label, &charter)?;
        self.spawn_calls.lock().push((
            caller.clone(),
            label,
            charter,
            kick,
            resume_kick,
            interactive,
            resume_session,
            mcp_families,
            cwd,
            engine,
        ));
        self.spawn_reply.lock().clone().unwrap_or(Err(ThreadSpawnError::DispatchFailed {
            message: "no preloaded reply".into(),
        }))
    }

    fn update_thread(
        &self,
        caller: &SessionSlot,
        label: &str,
        charter: Option<String>,
        kick: Option<String>,
        resume_kick: Option<String>,
        mcp_families: Option<Vec<String>>,
    ) -> Result<(), ThreadUpdateError> {
        self.caller_project(caller).ok_or(ThreadUpdateError::UnknownCallerProject)?;
        self.update_calls.lock().push((
            caller.clone(),
            label.to_owned(),
            charter,
            kick,
            resume_kick,
            mcp_families,
        ));
        self.update_result.lock().clone().unwrap_or(Ok(()))
    }

    async fn despawn_thread(
        &self,
        caller: &SessionSlot,
        label: &str,
        force: bool,
    ) -> Result<DespawnOutcome, ThreadDespawnError> {
        let cp = self.caller_project(caller).ok_or(ThreadDespawnError::UnknownCallerProject)?;
        if !cp.is_orchestrator {
            return Err(ThreadDespawnError::NotOrchestratorCaller);
        }
        if label.trim().is_empty() {
            return Err(ThreadDespawnError::EmptyLabel);
        }
        let known = self
            .threads
            .lock()
            .get(cp.project_key.as_str())
            .is_some_and(|ws| ws.iter().any(|w| w.label == label));
        if !known {
            return Err(ThreadDespawnError::UnknownLabel {
                label: label.to_owned(),
                project_key: cp.project_key.as_str().to_owned(),
            });
        }
        self.despawn_calls.lock().push((caller.clone(), label.to_owned(), force));
        Ok(self.despawn_outcome.lock().clone().unwrap_or(DespawnOutcome::Despawned {
            worktree_cleanup_warning: None,
            branch_cleanup_warning: None,
        }))
    }

    fn list_threads(&self, caller: &SessionSlot) -> Vec<ThreadStatus> {
        let Some(cp) = self.caller_project(caller) else {
            return Vec::new();
        };
        self.threads.lock().get(cp.project_key.as_str()).cloned().unwrap_or_default()
    }

    fn list_all_threads(&self) -> Vec<ThreadStatus> {
        let threads = self.threads.lock();
        let mut projects: Vec<(&String, &Vec<ThreadStatus>)> = threads.iter().collect();
        projects.sort_by(|left, right| left.0.cmp(right.0));
        projects.into_iter().flat_map(|(_, list)| list).cloned().collect()
    }

    fn capacity(&self, caller: &SessionSlot) -> Option<ThreadCapacity> {
        let cp = self.caller_project(caller)?;
        Some(self.capacity_reply.lock().clone().unwrap_or(ThreadCapacity {
            project: cp.project_key.as_str().to_owned(),
            cap: crate::config::DEFAULT_MAX_THREADS_PER_PROJECT,
            live: self.threads.lock().get(cp.project_key.as_str()).map_or(0, Vec::len),
            cap_source: ThreadCapSource::Default,
        }))
    }

    async fn deliver_thread_prompt(
        &self,
        caller: &SessionSlot,
        target_label: &str,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadDeliverError> {
        let cp = self.caller_project(caller).ok_or_else(|| ThreadDeliverError::UnknownLabel {
            project_key: "<unknown>".into(),
            label: target_label.into(),
        })?;
        let known = self
            .threads
            .lock()
            .get(cp.project_key.as_str())
            .is_some_and(|ws| ws.iter().any(|w| w.label == target_label));
        if !known {
            return Err(ThreadDeliverError::UnknownLabel {
                project_key: cp.project_key.as_str().into(),
                label: target_label.into(),
            });
        }
        self.deliver_calls.lock().push((caller.clone(), target_label.into(), wrapped));
        Ok(ThreadTargetStatus::Delivered)
    }

    async fn deliver_thread_prompt_to_project(
        &self,
        caller: &SessionSlot,
        org: &str,
        project: &str,
        target_label: &str,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadDeliverError> {
        let unknown = || ThreadDeliverError::UnknownLabel {
            project_key: project.into(),
            label: target_label.into(),
        };
        let known = self
            .threads
            .lock()
            .get(project)
            .is_some_and(|ws| ws.iter().any(|w| w.label == target_label));
        if !known {
            return Err(unknown());
        }
        self.deliver_to_project_calls.lock().push(RecordedProjectDelivery {
            caller: caller.clone(),
            org: org.into(),
            project: project.into(),
            label: target_label.into(),
            wrapped,
        });
        Ok(ThreadTargetStatus::Delivered)
    }

    async fn deliver_prompt_to_orchestrator(
        &self,
        caller: &SessionSlot,
        wrapped: WrappedPrompt,
    ) -> Result<ThreadTargetStatus, ThreadOrchestratorDeliverError> {
        let cp =
            self.caller_project(caller).ok_or(ThreadOrchestratorDeliverError::UnknownCaller)?;
        if cp.is_orchestrator {
            return Err(ThreadOrchestratorDeliverError::OrchestratorCallerHasNoOrchestrator);
        }
        // Mock surfaces a synthetic spawned_by lookup via the
        // preloaded threads map (entries carry spawned_by via
        // ThreadStatus). The Tool tests preload that field; the
        // failure modes (OrchestratorGone, UnknownCaller) are still
        // reachable when the test omits the entry.
        let orchestrator_slot = self
            .threads
            .lock()
            .get(cp.project_key.as_str())
            .and_then(|ws| ws.iter().find(|w| w.slot == *caller))
            .map(|w| w.spawned_by.clone());
        let Some(orchestrator_slot) = orchestrator_slot else {
            return Err(ThreadOrchestratorDeliverError::UnknownCaller);
        };
        // Mock has no pool to consult; treat an unset `spawned_by` as
        // "orchestrator gone" so tests can exercise that path explicitly.
        if orchestrator_slot.label().is_empty() {
            return Err(ThreadOrchestratorDeliverError::OrchestratorGone);
        }
        // Record under the synthetic label `<orchestrator>` so tests can
        // assert "the orchestrator-bound delivery happened" without colliding
        // with a real thread label.
        self.deliver_calls.lock().push((caller.clone(), "<orchestrator>".to_owned(), wrapped));
        Ok(ThreadTargetStatus::Delivered)
    }
}

#[cfg(test)]
mod mock_tests {
    use super::*;

    #[test]
    fn validate_thread_spawn_enforces_orchestrator_and_nonempty_fields() {
        // Prod + mock spawn_thread both route through this, so the rules
        // are covered against the shipping code, not a copy.
        assert!(matches!(
            validate_thread_spawn(false, "reviewer", "c"),
            Err(ThreadSpawnError::NotOrchestratorCaller)
        ));
        assert!(matches!(
            validate_thread_spawn(true, "   ", "c"),
            Err(ThreadSpawnError::EmptyLabel)
        ));
        assert!(matches!(
            validate_thread_spawn(true, ORCHESTRATOR_LABEL, "c"),
            Err(ThreadSpawnError::ReservedLabel)
        ));
        // The migration mints `orchestrator-legacy-<n>`; a spawn under the
        // prefix would upsert over the migrated seat's durable row.
        assert!(matches!(
            validate_thread_spawn(true, "orchestrator-legacy-1", "c"),
            Err(ThreadSpawnError::LegacyLabel { .. })
        ));
        let refused = validate_thread_spawn(true, "orchestrator-legacy-1", "c")
            .expect_err("the prefix is refused")
            .message();
        assert!(
            refused.contains("orchestrator-legacy-1"),
            "the refusal names the attempted label: {refused}"
        );
        // claude rewrites a slash before deriving the worktree's path and
        // branch, so a label carrying one names a directory and a branch
        // forge would never find (#1603).
        assert!(matches!(
            validate_thread_spawn(true, "a/b", "c"),
            Err(ThreadSpawnError::LabelWithPathSeparator)
        ));
        assert!(matches!(
            validate_thread_spawn(true, "reviewer", "   "),
            Err(ThreadSpawnError::EmptyCharter)
        ));
        assert!(validate_thread_spawn(true, "reviewer", "c").is_ok());
    }

    #[test]
    fn dedup_finds_non_failed_label_ignores_failed() {
        use crate::threads::ThreadEntry;
        use forge_primitives::ThreadLiveness;
        use std::time::SystemTime;
        let entry = |label: &str, status: ThreadLiveness| ThreadEntry {
            label: label.to_owned(),
            charter: "c".into(),
            slot: SessionSlot::from_str_for_test("w-uuid"),
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status,
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::from_str_for_test("orchestrator"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        };
        // Running / Spawning threads hold the label -> dedup blocks re-spawn.
        let running = vec![entry("implementer", ThreadLiveness::Running)];
        assert!(crate::threads::live_thread_with_label(&running, "implementer").is_some());
        let spawning = vec![entry("implementer", ThreadLiveness::Spawning)];
        assert!(crate::threads::live_thread_with_label(&spawning, "implementer").is_some());
        // A Failed entry is ignored -> its label can be re-spawned.
        let failed = vec![entry("implementer", ThreadLiveness::Failed)];
        assert!(crate::threads::live_thread_with_label(&failed, "implementer").is_none());
        // No matching label.
        assert!(crate::threads::live_thread_with_label(&running, "tester").is_none());
    }
}

/// The `agents__list` read path derives `ThreadStatus::activity` through
/// the same snapshot the spawn reply and the heal's status update use,
/// so it needs pinning here rather than only on the projection it calls -
/// reverting this one `map` to `ThreadEntry::to_status` makes the list's
/// field inert.
#[cfg(test)]
mod prod_list_threads_tests {
    use super::*;
    use forge_primitives::{SessionLifecycleState, ThreadLiveness};

    #[test]
    fn list_threads_populates_activity() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/forge");
        let project = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project present")
            .key;

        // The caller IS the thread, which is enough for
        // `caller_context` to resolve it into the project.
        let caller = SessionSlot::thread("TestOrg", "forge", "implementer");
        ws.insert_live_thread(
            &project,
            crate::threads::ThreadEntry {
                label: "implementer".into(),
                charter: "test charter".into(),
                slot: caller.clone(),
                session_id: None,
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status: ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
        let domain = ws.register_domain_session(caller.clone(), None);

        let facade = ProdThreadFacade::from_arc(&ws);
        let listed = facade.list_threads(&caller);
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].activity,
            Some(SessionLifecycleState::Idle),
            "agents__list must report the derived activity, not leave it unset",
        );

        domain.lock().turn_pending = true;
        assert_eq!(
            facade.list_threads(&caller)[0].activity,
            Some(SessionLifecycleState::Running),
            "and it must be re-derived per call, not cached at spawn",
        );
    }

    /// The real walk pairs `list_projects` with the `live_threads` map, so
    /// this pins that both projects' entries reach the listing. A split
    /// project-key derivation would otherwise show an empty listing while
    /// every mock-backed handler test stays green.
    #[test]
    fn list_all_threads_walks_every_project() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/forge");
        ws.seed_test_project("other", "/tmp/other");
        let projects = ws.list_projects();
        let key_for = |name: &str| {
            projects
                .iter()
                .find(|view| view.name == name)
                .expect("seeded project present")
                .key
                .clone()
        };
        let entry =
            |project_name: &str, label: &str, status: ThreadLiveness| crate::threads::ThreadEntry {
                label: label.into(),
                charter: "test charter".into(),
                slot: SessionSlot::thread("TestOrg", project_name, label),
                session_id: None,
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator("TestOrg", project_name),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            };
        ws.insert_live_thread(
            &key_for("forge"),
            entry("forge", "implementer", ThreadLiveness::Running),
        );
        ws.insert_live_thread(
            &key_for("other"),
            entry("other", "reviewer", ThreadLiveness::Running),
        );
        // A failed thread keeps its row; the real listing must keep it too.
        ws.insert_live_thread(&key_for("forge"), entry("forge", "crashed", ThreadLiveness::Failed));

        let implementer = SessionSlot::thread("TestOrg", "forge", "implementer");
        let domain = ws.register_domain_session(implementer, None);

        let facade = ProdThreadFacade::from_arc(&ws);
        let listed = facade.list_all_threads();
        let pairs: Vec<(String, String)> = listed
            .iter()
            .map(|thread| (thread.slot.project().to_owned(), thread.label.clone()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("forge".to_owned(), "implementer".to_owned()),
                ("forge".to_owned(), "crashed".to_owned()),
                ("other".to_owned(), "reviewer".to_owned()),
            ],
            "every project's threads, in config order",
        );
        assert_eq!(
            listed[0].activity,
            Some(SessionLifecycleState::Idle),
            "the listing carries the derived activity, not the bare status",
        );
        domain.lock().turn_pending = true;
        assert_eq!(
            facade.list_all_threads()[0].activity,
            Some(SessionLifecycleState::Running),
            "and it is re-derived per call, not cached at spawn",
        );
    }
}

#[cfg(test)]
mod deliver_tests {
    use super::*;
    use crate::peers::{MessageId, WrappedKind};
    use crate::threads::ThreadEntry;
    use forge_primitives::ThreadLiveness;
    use std::time::SystemTime;

    fn entry(label: &str, status: ThreadLiveness, session_id: Option<&str>) -> ThreadEntry {
        ThreadEntry {
            label: label.to_owned(),
            charter: "test charter".into(),
            slot: SessionSlot::thread("TestOrg", "forge", label),
            session_id: session_id.map(forge_primitives::SessionId::new),
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status,
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    fn message() -> WrappedPrompt {
        WrappedPrompt {
            id: MessageId::mint(),
            kind: WrappedKind::Message,
            sender_name: "forge".to_owned(),
            sender_org: "Busytools".to_owned(),
            body: "status?".to_owned(),
        }
    }

    /// A live thread whose seat has no session behind it: the prompt reaches
    /// nothing, so the ack must say so. This is the overclaim the issue names -
    /// `Delivered` for a delivery that never left forge. The entry is
    /// Running with a session id, so the delivery is not parked or held: it
    /// goes to the session dispatch, which finds no session task.
    #[tokio::test]
    async fn a_prompt_the_session_cannot_take_is_not_acked_as_delivered() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/forge");
        let project = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project present")
            .key;
        let slot = SessionSlot::thread("TestOrg", "forge", "implementer");
        ws.insert_live_thread(
            &project,
            entry("implementer", ThreadLiveness::Running, Some("live")),
        );
        // A connected domain and no session task: the seat looks reachable
        // and nothing can receive the prompt.
        ws.mark_session_connected_for_test(&slot, "live");

        let facade = ProdThreadFacade::from_arc(&ws);
        let caller = SessionSlot::orchestrator("TestOrg", "forge");
        let res = facade.deliver_thread_prompt(&caller, "implementer", message()).await;
        assert!(
            matches!(res, Err(ThreadDeliverError::DispatchFailed { .. })),
            "a prompt no session took must not be acked as delivered; got {res:?}",
        );
    }

    /// A crashed thread keeps its row (Failed) so its label can be respawned
    /// and the crash reason stays visible. Addressing that row is addressing
    /// a seat with no session: the prompt can never reach a live thread, so
    /// the ack must refuse it rather than say "sent" - and the refusal names
    /// the dead row, not a label that was never there.
    #[tokio::test]
    async fn a_failed_thread_label_is_refused_as_not_live() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/forge");
        let project = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project present")
            .key;
        ws.insert_live_thread(&project, entry("implementer", ThreadLiveness::Failed, Some("dead")));

        let facade = ProdThreadFacade::from_arc(&ws);
        let caller = SessionSlot::orchestrator("TestOrg", "forge");
        let res = facade.deliver_thread_prompt(&caller, "implementer", message()).await;
        assert!(
            matches!(res, Err(ThreadDeliverError::NotLive { .. })),
            "a Failed thread is not a live thread; the delivery must refuse it rather \
             than ack it as sent, and say the row is dead; got {res:?}",
        );

        // The control: a label with no entry at all is the other refusal, so
        // the two absences cannot collapse into one message.
        let ghost = facade.deliver_thread_prompt(&caller, "ghost", message()).await;
        assert!(
            matches!(ghost, Err(ThreadDeliverError::UnknownLabel { .. })),
            "a label with no row at all is UnknownLabel, not NotLive; got {ghost:?}",
        );
    }
}

#[cfg(test)]
mod capacity_tests {
    use super::*;
    use forge_primitives::ThreadLiveness;

    /// The slot the `forge` project's spawn names for `label`.
    fn thread_slot(label: &str) -> SessionSlot {
        SessionSlot::thread("TestOrg", "forge", label)
    }

    fn entry(label: &str) -> crate::threads::ThreadEntry {
        crate::threads::ThreadEntry {
            label: label.to_owned(),
            charter: "test charter".into(),
            slot: thread_slot(label),
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: ThreadLiveness::Running,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    fn project_key_of(ws: &Workspace, name: &str) -> crate::ProjectKey {
        ws.list_projects().into_iter().find(|v| v.name == name).expect("seeded project present").key
    }

    #[test]
    fn capacity_reports_project_override_when_set() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project_with_max_threads("forge", "/tmp/forge", 1);
        let project = project_key_of(&ws, "forge");
        let caller = thread_slot("implementer");
        ws.insert_live_thread(&project, entry("implementer"));

        let facade = ProdThreadFacade::from_arc(&ws);
        let capacity = facade.capacity(&caller).expect("live thread resolves to its project");
        assert_eq!(capacity.project, project.as_str());
        assert_eq!(capacity.cap, 1);
        assert_eq!(capacity.cap_source, ThreadCapSource::ProjectMaxThreads);
        assert_eq!(capacity.live, 1);
    }

    #[test]
    fn capacity_falls_back_to_default_without_override() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/forge");
        let project = project_key_of(&ws, "forge");
        let caller = thread_slot("implementer");
        ws.insert_live_thread(&project, entry("implementer"));
        ws.insert_live_thread(&project, entry("reviewer"));

        let facade = ProdThreadFacade::from_arc(&ws);
        let capacity = facade.capacity(&caller).expect("live thread resolves to its project");
        assert_eq!(capacity.cap, crate::config::DEFAULT_MAX_THREADS_PER_PROJECT);
        assert_eq!(capacity.cap_source, ThreadCapSource::Default);
        assert_eq!(capacity.live, 2, "live count matches the project's thread count");
    }

    #[test]
    fn capacity_none_for_unknown_caller() {
        let (ws, _rx) = Workspace::testing_stub();
        let facade = ProdThreadFacade::from_arc(&ws);
        assert!(facade.capacity(&SessionSlot::from_str_for_test("ghost")).is_none());
    }

    #[test]
    fn capacity_excludes_failed_threads_from_live_count() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project_with_max_threads("forge", "/tmp/forge", 2);
        let project = project_key_of(&ws, "forge");
        let caller = thread_slot("running");
        ws.insert_live_thread(&project, entry("running"));
        let mut failed = entry("failed");
        failed.status = ThreadLiveness::Failed;
        ws.insert_live_thread(&project, failed);

        let facade = ProdThreadFacade::from_arc(&ws);
        let capacity = facade.capacity(&caller).expect("live thread resolves to its project");
        assert_eq!(
            capacity.live, 1,
            "a Failed entry stays in the map but must not count against the cap"
        );
    }

    #[test]
    fn capacity_zero_live_threads_after_failure() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/forge");
        let project = project_key_of(&ws, "forge");
        let caller = thread_slot("only");
        let mut failed = entry("only");
        failed.status = ThreadLiveness::Failed;
        ws.insert_live_thread(&project, failed);

        let facade = ProdThreadFacade::from_arc(&ws);
        let capacity = facade.capacity(&caller).expect("a Failed entry still resolves the project");
        assert_eq!(capacity.live, 0);
        assert_eq!(capacity.cap, crate::config::DEFAULT_MAX_THREADS_PER_PROJECT);
    }
}

#[cfg(test)]
mod worktree_creation_failed_tests {
    use super::*;

    // ---------------------------------------------------------------
    // classify_thread_spawn_failure: heuristic mapping from claude's
    // raw error text + the ThreadEntry's is_git_repo_at_spawn flag
    // into either WorktreeCreationFailed (when the message implicates
    // the --worktree machinery AND the thread was actually spawned in
    // a git repo) or DispatchFailed (everything else). The classifier
    // is pure so it's unit-testable without spinning up a workspace.
    // ---------------------------------------------------------------

    #[test]
    fn classify_routes_worktree_word_to_worktree_creation_failed_when_git() {
        // claude's worktree failures usually mention the word
        // "worktree" verbatim (e.g. "Error creating worktree: ...").
        let err = classify_thread_spawn_failure(
            "Error creating worktree: something went wrong",
            true,
            SpawnFailureKind::Unclassified,
        );
        let ThreadSpawnError::WorktreeCreationFailed { reason } = err else {
            panic!("expected WorktreeCreationFailed; got {err:?}");
        };
        assert!(reason.contains("worktree"));
    }

    #[test]
    fn classify_routes_base_branch_resolve_to_worktree_creation_failed_when_git() {
        // The empty-repo (unborn HEAD) case from spike 0.3: claude
        // refuses with "Failed to resolve base branch \"HEAD\": git
        // rev-parse failed". The word "worktree" does not appear, so
        // the classifier matches on the resolve-base-branch substring
        // instead.
        let err = classify_thread_spawn_failure(
            "Failed to resolve base branch \"HEAD\": git rev-parse failed",
            true,
            SpawnFailureKind::Unclassified,
        );
        assert!(
            matches!(err, ThreadSpawnError::WorktreeCreationFailed { .. }),
            "expected WorktreeCreationFailed; got {err:?}",
        );
    }

    #[test]
    fn classify_routes_already_used_to_worktree_creation_failed_when_git() {
        // "fatal: '<label>' is already used by worktree at <path>" -
        // the conflicting-branch case (label collision with an
        // existing worktree).
        let err = classify_thread_spawn_failure(
            "fatal: 'reviewer' is already used by worktree at /a/b/c",
            true,
            SpawnFailureKind::Unclassified,
        );
        assert!(
            matches!(err, ThreadSpawnError::WorktreeCreationFailed { .. }),
            "expected WorktreeCreationFailed; got {err:?}",
        );
    }

    #[test]
    fn classify_falls_through_to_dispatch_failed_for_unrelated_messages() {
        // A generic spawn-side error that has nothing to do with
        // worktrees should stay DispatchFailed so the LLM gets the
        // raw text verbatim, not a misclassified worktree variant.
        let err = classify_thread_spawn_failure(
            "agent spawn failed: subprocess exited with code 2",
            true,
            SpawnFailureKind::Unclassified,
        );
        let ThreadSpawnError::DispatchFailed { message } = err else {
            panic!("expected DispatchFailed; got {err:?}");
        };
        assert!(message.contains("subprocess exited"));
    }

    #[test]
    fn classify_with_worktree_word_but_non_git_repo_falls_through() {
        // Defensive: a worktree-mentioning message arriving for a
        // thread that was NEVER spawned with --worktree (non-git
        // project, is_git_repo_at_spawn=false) is suspicious - the
        // claude binary couldn't have emitted a worktree-creation
        // error since it wasn't asked to create one. Fall through to
        // DispatchFailed rather than mislabel it.
        let err = classify_thread_spawn_failure(
            "Error creating worktree: something went wrong",
            false,
            SpawnFailureKind::Unclassified,
        );
        assert!(
            matches!(err, ThreadSpawnError::DispatchFailed { .. }),
            "expected DispatchFailed; got {err:?}",
        );
    }

    /// `Error::CwdNotFound` renders the path it could not enter, and for
    /// a thread that path runs through `.claude/worktrees/<label>` - the
    /// one word the worktree heuristic keys on. Reading that as a
    /// worktree-creation failure deletes the thread's row and tells the
    /// orchestrator its worktree could not be created, which is the opposite of
    /// what happened and of what this change promises.
    ///
    /// The second half is the control: the identical message unclassified
    /// still routes to the worktree variant, so the first assertion is
    /// reading the named kind and not a message that stopped matching.
    #[test]
    fn classify_reads_a_named_variant_over_a_worktrees_path_in_the_message() {
        let message = "forge-sdk session resume failed: claude subprocess working directory \
                       `/repo/.claude/worktrees/reviewer` does not exist";
        let named =
            classify_thread_spawn_failure(message, true, SpawnFailureKind::WorkingDirMissing);
        assert!(
            matches!(named, ThreadSpawnError::DispatchFailed { .. }),
            "a named missing-working-directory failure is not a worktree-creation \
             failure, however its path renders; got {named:?}",
        );

        let inaccessible = "forge-sdk session resume failed: claude subprocess working directory \
                            `/repo/.claude/worktrees/reviewer` cannot be entered: Permission denied";
        let named =
            classify_thread_spawn_failure(inaccessible, true, SpawnFailureKind::WorkingDirMissing);
        assert!(
            matches!(named, ThreadSpawnError::DispatchFailed { .. }),
            "a directory that exists but cannot be entered is the same class, not a \
             worktree-creation failure; got {named:?}",
        );

        let unclassified =
            classify_thread_spawn_failure(message, true, SpawnFailureKind::Unclassified);
        assert!(
            matches!(unclassified, ThreadSpawnError::WorktreeCreationFailed { .. }),
            "control: the same message with no named variant must still route on the \
             heuristic; got {unclassified:?}",
        );
    }

    #[test]
    fn classify_is_case_insensitive_on_match_terms() {
        // Be lenient about casing - claude has shipped messages with
        // varying capitalization across CLI versions. Match on the
        // lowercased message body.
        let err = classify_thread_spawn_failure(
            "WORKTREE creation failed",
            true,
            SpawnFailureKind::Unclassified,
        );
        assert!(
            matches!(err, ThreadSpawnError::WorktreeCreationFailed { .. }),
            "expected case-insensitive match to WorktreeCreationFailed; got {err:?}",
        );
    }

    #[test]
    fn classify_preserves_original_casing_in_reason() {
        // The classifier may lowercase for matching but the reason
        // string handed back to the LLM should preserve the original
        // casing - the LLM sees claude's verbatim error text.
        let original = "Error creating Worktree: nope";
        let err = classify_thread_spawn_failure(original, true, SpawnFailureKind::Unclassified);
        let ThreadSpawnError::WorktreeCreationFailed { reason } = err else {
            panic!("expected WorktreeCreationFailed; got {err:?}");
        };
        assert_eq!(reason, original);
    }

    #[test]
    fn the_cap_refusal_stays_a_dispatch_failure() {
        let message = crate::spawn::thread_limit_reached_message("my-worktree-proj", 2, 2);
        assert_eq!(
            classify_thread_spawn_failure(&message, true, SpawnFailureKind::Unclassified),
            ThreadSpawnError::DispatchFailed { message },
            "the cap refusal stays DispatchFailed even when the project key carries 'worktree'",
        );
    }

    /// The known-project refusal is recognised by its own phrase too, and
    /// that guard is what keeps it a dispatch failure: the sentence
    /// interpolates a project NAME, and a project may be called anything -
    /// `worktree-lab` here - which the classifier would otherwise route to
    /// a worktree-creation failure the spawn never suffered.
    #[test]
    fn the_known_project_refusal_stays_a_dispatch_failure_whatever_the_project_is_called() {
        let message = crate::spawn::known_project_refusal("worktree-lab", "forge");
        assert_eq!(
            classify_thread_spawn_failure(&message, true, SpawnFailureKind::Unclassified),
            ThreadSpawnError::DispatchFailed { message: message.clone() },
            "the known-project refusal stays DispatchFailed however its project reads",
        );

        // The other arm too: a spawn from the project named that way.
        let own = crate::spawn::known_project_refusal("worktree-lab", "worktree-lab");
        assert_eq!(
            classify_thread_spawn_failure(&own, true, SpawnFailureKind::Unclassified),
            ThreadSpawnError::DispatchFailed { message: own.clone() },
            "and the same for a project whose own name carries the word",
        );
    }

    /// The account-removed refusal is recognised by its own phrase too, so
    /// a slot or account name spelling "worktree" cannot route it to a
    /// worktree-creation failure the spawn never suffered.
    #[test]
    fn the_account_removed_refusal_stays_a_dispatch_failure_whatever_the_names_spell() {
        let message = crate::WorkspaceError::SpawnAccountRemoved {
            slot: "worktree-fix".to_owned(),
            account: "worktree-account".to_owned(),
        }
        .to_string();
        assert_eq!(
            classify_thread_spawn_failure(&message, true, SpawnFailureKind::Unclassified),
            ThreadSpawnError::DispatchFailed { message: message.clone() },
            "the account-removed refusal stays DispatchFailed however its names read",
        );
    }

    /// The no-project refusal is recognised by its own phrase too, so a
    /// slot spelling "worktree" cannot route it to a worktree-creation
    /// failure the spawn never suffered.
    #[test]
    fn the_no_project_refusal_stays_a_dispatch_failure_whatever_the_slot_spells() {
        let message =
            crate::WorkspaceError::SpawnResolvesToNoProject { slot: "worktree-fix".to_owned() }
                .to_string();
        assert_eq!(
            classify_thread_spawn_failure(&message, true, SpawnFailureKind::Unclassified),
            ThreadSpawnError::DispatchFailed { message: message.clone() },
            "the no-project refusal stays DispatchFailed however its slot reads",
        );
    }

    /// The despawn-cleanup refusal is recognised by its own phrase, so a
    /// label the sentence might come to carry ("worktree-fix" here, the
    /// shape the LabelLive refusal already has) cannot route it to a
    /// worktree-creation failure it did not suffer.
    #[test]
    fn the_cleanup_refusal_stays_a_dispatch_failure_whatever_the_label_spells() {
        let message =
            "the previous despawn of 'worktree-fix' is still cleaning up; retry once it finishes";
        assert_eq!(
            classify_thread_spawn_failure(message, true, SpawnFailureKind::Unclassified),
            ThreadSpawnError::DispatchFailed { message: message.to_owned() },
            "the cleanup refusal stays DispatchFailed however its label reads",
        );
    }

    /// The transient discard-claim refusal is forge's own sentence too,
    /// and it embeds the worktree path, the holder's label and its
    /// project name, any of which may spell "worktree" - so it stays a
    /// dispatch failure rather than a worktree-creation failure.
    #[test]
    fn the_transient_discard_claim_refusal_stays_a_dispatch_failure() {
        let message = "the worktree '/tmp/main/.claude/worktrees/worktree-fix' is being \
                       removed after a refused spawn of the thread 'worktree-fix' of project \
                       'worktree-lab'; retry once the rollback finishes";
        assert_eq!(
            classify_thread_spawn_failure(message, true, SpawnFailureKind::Unclassified),
            ThreadSpawnError::DispatchFailed { message: message.to_owned() },
            "the transient discard-claim refusal stays DispatchFailed even for a git thread",
        );
    }

    /// The live-label refusal is recognised by its own phrase too, so a
    /// label spelling "worktree" cannot route it to a worktree-creation
    /// failure the spawn never suffered.
    #[test]
    fn the_live_label_refusal_stays_a_dispatch_failure_whatever_the_label_spells() {
        let message = "a thread labeled 'worktree-fix' is already live (session \
                       TestOrg/forge/worktree-fix); message it with agents__send_message or \
                       close it first (one live thread per label)";
        assert_eq!(
            classify_thread_spawn_failure(message, true, SpawnFailureKind::Unclassified),
            ThreadSpawnError::DispatchFailed { message: message.to_owned() },
            "the live-label refusal stays DispatchFailed however its label reads",
        );
    }
}

#[cfg(test)]
mod discard_tests {
    use super::*;
    use std::sync::Arc;

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let status =
            std::process::Command::new("git").arg("-C").arg(dir).args(args).status().expect("git");
        assert!(status.success(), "git {args:?} in {}", dir.display());
    }

    /// A main checkout with proj-a and proj-b linked worktrees declared,
    /// plus an account.
    fn linked_projects() -> (Arc<Workspace>, std::path::PathBuf, Vec<tempfile::TempDir>) {
        let repo = tempfile::tempdir().expect("repo");
        let main = repo.path().join("main");
        std::fs::create_dir_all(&main).expect("main dir");
        run_git(&main, &["init", "-q"]);
        run_git(&main, &["config", "user.email", "t@example.com"]);
        run_git(&main, &["config", "user.name", "Test"]);
        run_git(&main, &["config", "commit.gpgsign", "false"]);
        std::fs::write(main.join("README.md"), "seed").expect("write seed");
        run_git(&main, &["add", "."]);
        run_git(&main, &["commit", "-q", "-m", "init"]);
        let main = std::fs::canonicalize(&main).expect("canonical main");
        let holder = tempfile::tempdir().expect("holder");
        let linked_a = holder.path().join("proj-a");
        let linked_b = holder.path().join("proj-b");
        run_git(
            &main,
            &["worktree", "add", "-q", "-b", "proj-a", linked_a.to_str().expect("utf8")],
        );
        run_git(
            &main,
            &["worktree", "add", "-q", "-b", "proj-b", linked_b.to_str().expect("utf8")],
        );
        let cfg = tempfile::tempdir().expect("cfg");
        let forge_dir = cfg.path().join("forge");
        std::fs::create_dir_all(&forge_dir).expect("forge dir");
        std::fs::write(
            forge_dir.join("forge.toml"),
            format!(
                "[[orgs]]\nname = \"Default\"\naccounts = [\"a\"]\n\
                 [[orgs.projects]]\nname = \"proj-a\"\npath = \"{}\"\n\
                 [[orgs.projects]]\nname = \"proj-b\"\npath = \"{}\"\n\
                 [[accounts]]\ndisplay_name = \"a\"\ntoken = \"t\"\n\
                 models = [\"claude-sonnet-5\"]\nprovider = \"anthropic\"\n",
                linked_a.display(),
                linked_b.display()
            ),
        )
        .expect("write forge.toml");
        let ws = Arc::new(Workspace::new_for_test(cfg.path().to_owned()).expect("boot"));
        (ws, main, vec![repo, holder, cfg])
    }

    fn key_of(ws: &Arc<Workspace>, name: &str) -> crate::ProjectKey {
        ws.list_projects().into_iter().find(|v| v.name == name).expect("project").key
    }

    fn winner_entry(project: &str, label: &str) -> crate::threads::ThreadEntry {
        crate::threads::ThreadEntry {
            label: label.to_owned(),
            charter: "test".to_owned(),
            slot: SessionSlot::thread("Default", project, label),
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: forge_primitives::ThreadLiveness::Running,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("Default", project),
            needs_tag: false,
            is_git_repo_at_spawn: true,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    fn shared_worktree(main: &std::path::Path) -> std::path::PathBuf {
        let shared = main.join(".claude").join("worktrees").join("shared");
        std::fs::create_dir_all(shared.parent().expect("worktrees root")).expect("mkdir");
        run_git(
            main,
            &["worktree", "add", "-q", "-b", "worktree-shared", shared.to_str().expect("utf8")],
        );
        shared
    }

    fn branch_stands(main: &std::path::Path) -> bool {
        let branches = std::process::Command::new("git")
            .args(["branch", "--list", "worktree-shared"])
            .current_dir(main)
            .output()
            .expect("git branch");
        !String::from_utf8_lossy(&branches.stdout).trim().is_empty()
    }

    /// A rollback never discards a tree another project's live thread
    /// holds: a scan of the refused caller's own project misses the
    /// cross-project winner and deletes its tree and branch.
    #[test]
    fn a_rollback_keeps_a_tree_another_project_holds() {
        let (ws, main, _keep) = linked_projects();
        let shared = shared_worktree(&main);
        ws.insert_live_thread(&key_of(&ws, "proj-a"), winner_entry("proj-a", "shared"));
        let claim = ws
            .claim_worktree(
                &shared,
                &key_of(&ws, "proj-b"),
                "shared",
                crate::workspace::WorktreeOp::Spawn,
            )
            .expect("the losing spawn's claim");

        discard_refused_worktree(
            &ws,
            &key_of(&ws, "proj-b"),
            &main,
            "shared",
            Some((shared.clone(), forge_env::worktree::WorktreeEnsure::CreatedWithNewBranch)),
            Some(&claim),
        );

        assert!(shared.exists(), "another project's live thread's tree must survive the rollback");
        assert!(branch_stands(&main), "and its branch is not reaped");
    }

    /// Two resumes of one label: the loser mints the tree, the winner takes
    /// the registry under the same project and label, and the loser's
    /// rollback must leave the winner's tree and branch alone. The sibling
    /// test's holder is another project; this is the same-project winner
    /// the skip exists for (a non-git holder's tree is the project root and
    /// never matches).
    #[test]
    fn a_losing_resume_leaves_the_winners_worktree_alone() {
        let (ws, main, _keep) = linked_projects();
        let shared = shared_worktree(&main);
        ws.insert_live_thread(&key_of(&ws, "proj-a"), winner_entry("proj-a", "shared"));
        let claim = ws
            .claim_worktree(
                &shared,
                &key_of(&ws, "proj-a"),
                "shared",
                crate::workspace::WorktreeOp::Spawn,
            )
            .expect("the losing spawn's claim");

        discard_refused_worktree(
            &ws,
            &key_of(&ws, "proj-a"),
            &main,
            "shared",
            Some((shared.clone(), forge_env::worktree::WorktreeEnsure::CreatedWithNewBranch)),
            Some(&claim),
        );

        assert!(shared.exists(), "the winner's tree survives the losing resume's rollback");
        assert!(branch_stands(&main), "and the branch the loser minted is not reaped");
    }
}
