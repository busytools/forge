//! The orchestrator.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use forge_agent::AgentHandle;
use forge_agent::client::SessionLaunchSettings;
use forge_primitives::cloud::service_status::ServiceIssue;
use forge_primitives::settings::{SettingsEditOp, SettingsEditRequest};
use forge_primitives::tasks::TaskId;
use forge_primitives::{AvailableAgent, AvailableCommand, Message, SDKSessionInfo, SessionId};
use std::io::Write as _;

use crate::gotify::GotifySubsystem;
use crate::peers::{MessageId, WrappedKind, WrappedPrompt};
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tracing::Instrument;

/// What a machinery prompt's dispatch did with it: ran it in the seat's live
/// session, or held it in the occupant-replacement window for the successor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptDisposition {
    /// Handed to the live session's task.
    Routed,
    /// Held for the successor of a handoff's swap or a `/new`/`/resume`
    /// respawn; the successor's connect drains it.
    Held,
}

/// `path` with its longest existing prefix resolved through symlinks and the
/// rest kept as spelled: `canonicalize` fails wholesale once the last
/// component is gone, and the two sides of a comparison then use different
/// spellings of the same directory.
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return resolved;
    }
    let mut missing = Vec::new();
    let mut head = path.to_path_buf();
    while let Some(parent) = head.parent().map(Path::to_path_buf) {
        let Some(name) = head.file_name() else { break };
        missing.push(name.to_owned());
        if let Ok(resolved) = std::fs::canonicalize(&parent) {
            let mut out = resolved;
            for part in missing.iter().rev() {
                out.push(part);
            }
            return out;
        }
        head = parent;
    }
    path.to_path_buf()
}

/// Why a settings save did not write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsSaveError {
    /// The file's raw text moved since it was read.
    Stale,
    /// An edit or the candidate failed validation, or the file on disk moved
    /// and cannot be loaded. `key_path` anchors the first edit that fails on
    /// its own, where one does.
    Invalid { message: String, key_path: Option<String> },
    /// A guard refused the save. `key_path` anchors the refusal at one of the
    /// save's keys where the guard names one.
    Refused { message: String, key_path: Option<String> },
    /// The file could not be read or written.
    Io(String),
}

impl std::fmt::Display for SettingsSaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stale => f.write_str("forge.toml has changed since it was read"),
            Self::Invalid { message, .. } | Self::Refused { message, .. } | Self::Io(message) => {
                f.write_str(message)
            }
        }
    }
}

impl From<crate::settings_write::WriteError> for SettingsSaveError {
    fn from(error: crate::settings_write::WriteError) -> Self {
        Self::Invalid { message: error.message, key_path: error.key_path }
    }
}

/// The sentence the write path uses when the file on disk has moved and the
/// loader refuses it: the loader's own words, then a recovery the caller
/// actually has. One function so the MCP tool and the save path
/// cannot drift apart on the one message that must not lie about what a
/// retry will do.
pub(crate) fn on_disk_unloadable(error: &WorkspaceError) -> String {
    format!(
        "forge.toml on disk differs from what this server loaded and cannot be applied: \
         {error}. Nothing was written: fix the file and try again, or restart forge to load it"
    )
}

/// The state a spawn marks its seat with: open, no turn in flight. The
/// rollback restores only while the row still holds it, so a close landing
/// mid-spawn is never undone.
const SPAWNED_SEAT_STATE: crate::store::sessions::SeatState =
    crate::store::sessions::SeatState::Idle;

/// Undo a spawn's own side effects when it is refused before the session is
/// pooled: the id it recorded, the seat state it moved, and a domain handle
/// it created. Armed from the id record to the pool insert; an unarmed guard
/// does nothing, so the pooled and refused paths both end in a plain drop.
/// The remembered documents root is written at the pool-insert commit instead
/// of before the launch, so a rollback never has a root of its own to clear
/// and cannot erase one that another attempt committed.
struct SpawnRollback {
    workspace: Arc<Workspace>,
    slot: SessionSlot,
    stored: Option<String>,
    prior_seat_state: Option<crate::store::sessions::SeatState>,
    domain_created: bool,
    armed: bool,
}

impl Drop for SpawnRollback {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.domain_created {
            self.workspace.domain_handles.lock().remove(&self.slot);
        }
        self.workspace.forget_spawn_id(&self.slot, self.stored.as_deref());
        self.workspace.restore_seat_state(&self.slot, self.prior_seat_state, SPAWNED_SEAT_STATE);
    }
}

/// The launch command a spawn sends its child once the gateway binding is
/// published: a fresh session, a resume, or the orchestrator's resume-or-new
/// path, each with its cwd resolved before the pool lock from its own source:
/// the settled project's path, the thread's stated or project tree, or the
/// slot's resume cwd (empty when none resolves).
enum SpawnLaunch {
    New { cwd: String },
    Resume { cwd: String },
    ResumeOrNew { cwd: String },
}

/// A documents root remembered for one seat together with the attempt token
/// that wrote it, so a rollback removes or restores only its own write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RememberedDocumentsRoot {
    root: Option<PathBuf>,
    attempt: u64,
}

/// The receipt for one remembered-root write: the attempt token and the
/// entry the write replaced. A failed respawn hands it back to
/// [`Workspace::rollback_documents_root`] so the previous seat's root is
/// restored only while no later write has superseded it; dropping it keeps
/// the stamped root.
#[derive(Debug)]
pub(crate) struct DocumentsRootWrite {
    slot: SessionSlot,
    attempt: u64,
    prior: Option<RememberedDocumentsRoot>,
}

/// Monotonic attempt token for [`Workspace::session_documents_roots`]. A
/// process-wide counter keeps tokens unique across workspaces without
/// widening every workspace constructor's field list.
static NEXT_DOCUMENTS_ROOT_ATTEMPT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Whether a batch creates an account: one of its edits is a
/// `display_name` whose value equals the path's name segment and names an
/// account the loaded config does not declare. The predicate mirrors
/// `settings_write`'s own (`created_account_name`), which the writer
/// re-derives because `apply` must stand alone; this copy is what the
/// candidate's refusal anchoring needs to know.
fn creates_account(config: &LoadedConfig, edits: &[SettingsEditRequest]) -> bool {
    edits.iter().any(|edit| {
        edit.pattern == "accounts[].display_name"
            && crate::settings_write::match_pattern(&edit.pattern, &edit.key_path)
                .and_then(|names| names.into_iter().next())
                .is_some_and(|name| {
                    edit.value.as_ref().and_then(serde_json::Value::as_str) == Some(name.as_str())
                        && !config.accounts.iter().any(|held| held.display_name == name)
                })
    })
}

/// Whether a batch removes an account entry: its removal edit carries no
/// document row, so applying it alone would fail the org cross-reference and
/// mis-anchor the batch's own loader refusal.
fn removes_account(edits: &[SettingsEditRequest]) -> bool {
    edits.iter().any(|edit| edit.op == SettingsEditOp::Remove && edit.area == "accounts")
}

/// The project pairs and account names a batch leaves behind, read off the
/// batch and the loaded document rather than a second load: a set on one of
/// the naming fields renames an entry, and a `Remove` of an account drops
/// its name from the set of account names the batch leaves behind, so the
/// name reads as departed and the loading guard sees it. The loaded
/// candidate is checked again after validation, so a shape this misses is
/// still caught.
fn departures_from_edits(
    before: &LoadedConfig,
    edits: &[SettingsEditRequest],
    document: &forge_primitives::SettingsDocument,
) -> (HashSet<(String, String)>, HashSet<String>) {
    let mut projects: HashSet<(String, String)> =
        before.projects.iter().map(|project| (project.org.clone(), project.name.clone())).collect();
    let mut accounts: HashSet<String> =
        before.accounts.iter().map(|account| account.display_name.clone()).collect();
    let row =
        |path: &str| document.areas.iter().flat_map(|area| &area.keys).find(|key| key.path == path);
    let pattern_of = |edit: &SettingsEditRequest| {
        if edit.pattern.is_empty() {
            row(&edit.key_path).map(|key| key.pattern.clone())
        } else {
            Some(edit.pattern.clone())
        }
    };
    // **The writer applies renames last**, so the simulation does too: every
    // other edit is located by an entry's pre-edit name, and a rename that
    // landed first would leave those edits looking for a name the file no
    // longer holds.
    let mut rest = Vec::new();
    let mut nested_renames = Vec::new();
    let mut entry_renames = Vec::new();
    for edit in edits {
        match pattern_of(edit) {
            Some(pattern) if pattern == "orgs[].projects[].name" => nested_renames.push(edit),
            Some(pattern)
                if matches!(
                    pattern.as_str(),
                    "orgs[].name" | "accounts[].display_name" | "slack[].workspace"
                ) =>
            {
                entry_renames.push(edit);
            }
            _ => rest.push(edit),
        }
    }
    for edit in rest.into_iter().chain(nested_renames).chain(entry_renames) {
        let pattern = if edit.pattern.is_empty() {
            row(&edit.key_path).map(|key| key.pattern.clone())
        } else {
            Some(edit.pattern.clone())
        };
        if edit.op == SettingsEditOp::Remove {
            if edit.area == "accounts"
                && let Some(name) = edit.key_path.strip_prefix("accounts.")
            {
                accounts.remove(name);
            }
            continue;
        }
        let Some(pattern) = pattern else { continue };
        let Some(key) = row(&edit.key_path) else { continue };
        let renamed = edit.value.as_ref().and_then(serde_json::Value::as_str);
        match pattern.as_str() {
            "orgs[].projects[].name" => {
                if let (Some(org), Some(project)) = (key.group.first(), key.group.get(1)) {
                    projects.remove(&(org.clone(), project.clone()));
                    if let Some(name) = renamed {
                        projects.insert((org.clone(), name.to_owned()));
                    }
                }
            }
            "orgs[].name" => {
                if let (Some(org), Some(name)) = (key.group.first(), renamed) {
                    let moved: Vec<(String, String)> =
                        projects.iter().filter(|(held, _)| held == org).cloned().collect();
                    for (_, project) in moved {
                        projects.remove(&(org.clone(), project.clone()));
                        projects.insert((name.to_owned(), project));
                    }
                }
            }
            "accounts[].display_name" => {
                if let Some(old) = key.group.first() {
                    accounts.remove(old);
                    if let Some(name) = renamed {
                        accounts.insert(name.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    (projects, accounts)
}

/// Replace `path` with `contents` through a temp file in the same directory:
/// a reader sees the old file or the new one, never a half-written one, and
/// the config watcher's re-arm survives the rename.
///
/// **The temp never widens the file.** It is created 0600 and takes the
/// destination's mode before the rename: `forge.toml` holds every account,
/// Slack, Gotify and System One token, and a save must keep whatever mode the
/// operator gave it. A symlinked path is written through to its target, so a
/// save cannot replace the link with a regular file.
/// Why a config write did not land.
#[derive(Debug)]
enum WriteRefusal {
    /// The file moved after the caller's fingerprint was checked.
    Stale,
    Io(std::io::Error),
}

fn write_atomically(
    path: &Path,
    contents: &str,
    expected: Option<&str>,
) -> Result<(), WriteRefusal> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let directory = target.parent().unwrap_or_else(|| Path::new("."));
    let temporary = directory.join(format!(".forge.toml.settings-{}", std::process::id()));
    let outcome = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).map_err(WriteRefusal::Io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&target).map_or(0o600, |meta| meta.permissions().mode());
            file.set_permissions(std::fs::Permissions::from_mode(mode))
                .map_err(WriteRefusal::Io)?;
        }
        file.write_all(contents.as_bytes()).map_err(WriteRefusal::Io)?;
        file.sync_all().map_err(WriteRefusal::Io)?;
        // **The file may have moved since the caller's fingerprint was
        // checked.** Reading it here, after the temp is written and before
        // the rename, is the last moment the check can run.
        if let Some(expected) = expected {
            let current = std::fs::read_to_string(&target).map_err(WriteRefusal::Io)?;
            if crate::config::fingerprint_of(&current) != expected {
                return Err(WriteRefusal::Stale);
            }
        }
        std::fs::rename(&temporary, &target).map_err(WriteRefusal::Io)?;
        // **The rename already landed.** A directory fsync that fails leaves
        // the file replaced and only its durability unknown, so the save is
        // not reported as failed for it.
        if let Ok(held) = std::fs::File::open(directory)
            && let Err(error) = held.sync_all()
            && error.kind() != std::io::ErrorKind::InvalidInput
        {
            tracing::warn!(
                path = %target.display(),
                %error,
                "the config's directory could not be synced after the rename",
            );
        }
        Ok(())
    })();
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    outcome
}

use forge_gateway::AccountKey;
use forge_gateway::ProviderHost as _;

use crate::config::{ConfigReload, LoadedConfig, LoadedProject, load_from_dir};
use crate::domain_session::DomainSession;
use crate::error::WorkspaceError;
use crate::protocol::{Command, DispatchError, NoticeSeverity, PromptSource, SessionUpdate};
use crate::session_task::SessionTask;
use crate::spawn;
use crate::target::{ProjectKey, SessionSlot, SessionTarget};
use crate::update_fanout::{
    SeatFillWindow, SeatUpdate, SeatWindowFront, SubscriberRole, UpdateFanout,
};
use crate::views::{AccountLoadingRow, ProjectView, SessionView};

#[cfg(test)]
mod dictate_tests;
#[cfg(any(test, feature = "testing"))]
pub(crate) mod testing;

/// The engine's subagent model variable: the project's `model` key is
/// stamped here at spawn, so subagents run the project's model. The
/// main model reaches the engine as the launch settings' `model`.
const SUBAGENT_MODEL_VARIABLE: &str = "CLAUDE_CODE_SUBAGENT_MODEL";

/// The env variables the engine reads a model's `[models]` parameters
/// from, stamped for the project's model, each skipped when an env layer
/// already names that variable.
const AUTO_COMPACT_WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
const MAX_OUTPUT_TOKENS_ENV: &str = "CLAUDE_CODE_MAX_OUTPUT_TOKENS";
const MAX_CONTEXT_TOKENS_ENV: &str = "CLAUDE_CODE_MAX_CONTEXT_TOKENS";
const EFFORT_LEVEL_ENV: &str = "CLAUDE_CODE_EFFORT_LEVEL";
const MAX_THINKING_TOKENS_ENV: &str = "MAX_THINKING_TOKENS";
const DISABLE_THINKING_ENV: &str = "CLAUDE_CODE_DISABLE_THINKING";

/// A project's walk blocked by a rotation cooldown, as the walk's own
/// `BudgetExhausted` reports it.
pub(crate) struct ProjectCooling {
    pub(crate) org: String,
    pub(crate) model: String,
    pub(crate) tried: usize,
    pub(crate) reset_in: Duration,
}

/// Max attempts for `tag_session_with_retry` to find the thread's
/// `<session_id>.jsonl` and append the tag row. claude CLI writes the
/// file lazily on the first user turn - threads with an `initial_prompt`
/// usually land within ~100 ms-2 s of `Connected`. 30 attempts at
/// 100 ms = ~3 s wall caps the window generously without burning
/// resources. Idle-spawned threads (no prompt) never produce a JSONL
/// at all until the first `DeliverThreadPrompt`; for those we exit
/// the retry with `Io(NotFound)`, mark the entry `needs_tag = true`,
/// and retry opportunistically when the first turn arrives.
const THREAD_TAG_RETRY_ATTEMPTS: u32 = 30;

/// Delay between `tag_session` retry attempts when the JSONL is not
/// yet on disk. 100 ms is short enough to land within one or two ticks
/// of claude's first write and large enough that 30 retries cap the
/// total wait at a few seconds.
const THREAD_TAG_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Minimum gap between successive thread-kick dispatches (#259).
/// Multi-thread teams hit Anthropic's per-IP burst limit when all
/// `maybe_kick_thread_on_connected` paths fire `Command::Prompt`
/// within the same tick at boot; routing every kick through a
/// workspace-level mpsc + a drainer task that sleeps this interval
/// between sends spreads them out enough to avoid the burst
/// rejection. The first kick in an empty channel fires with zero
/// added latency; only subsequent kicks pay the sleep. Worst case
/// at typical team sizes (7-10 threads) is ~5-7 s to fully kick
/// the cohort, vs ~1 s pre-#259 with most kicks rejected.
const KICK_DISPATCH_INTERVAL: Duration = Duration::from_millis(750);

/// The words a continued seat's model receives, and what the row says to
/// whoever reads it: forge is the one that resumed the turn, and the work
/// already done is not to be repeated.
fn auto_continue_prompt(reason: &str) -> String {
    format!(
        "forge continued this session automatically after the previous turn failed: {reason}. \
Pick up exactly where you stopped - everything completed before the failure is in the history \
above, so do not restart the task, and do not repeat any step, tool call or side effect that \
already completed."
    )
}

/// Delegation block appended to an orchestrator session's system prompt.
///
/// Orchestrator-only: `agents__spawn` refuses a thread caller, so a thread
/// given this block would be told to call a tool that rejects it.
///
/// Matches the shipped-prompt constants in `forge-agent`: one escaped
/// literal, no runtime assembly.
const ORCHESTRATOR_DELEGATION_PREAMBLE: &str = "\
You can open thread sessions via the mcp__forge__agents__ tools. Open one with \
agents__spawn(label=\"<name>\", charter=\"<its mission>\") - the charter is \
required and is what defines that thread; talk to it with agents__send_message; \
list your live threads with agents__list; revise a thread's stored charter or \
kicks with agents__update, which takes effect on its next restart. agents__spawn \
always opens the thread in YOUR project. The same family reaches other projects' \
agents: a message takes an org and project, plus a label to name a thread rather \
than that project's own agent. At most one live thread exists per label - if it \
already exists, message it instead of spawning again. Run independent pieces in \
parallel, up to the project's capacity; a merge conflict is not, by itself, a \
reason to hold a piece. Only genuine shared-state ordering serializes: one \
in-flight migration sequence, main's merge queue, a release/version line. Before \
you park a dispatch decision, put the enumerated options to systemone__ask_choice \
when your tools include it, and without it decide a non-obvious dispatch \
yourself. Spawned threads are durable: they survive forge restarts and re-spawn \
automatically until you explicitly despawn them with agents__despawn. A forgotten \
thread keeps coming back on every restart; despawn it only once the purpose you \
spawned it for is finished (or the user ends it, or the cut closes; a refused or \
abandoned cut releases its thread even while a PR from it is open) - for a cut, \
every PR it produced, the project PR in its own repository and any PR in another \
repository it opened or submitted (an upstream or third-party PR), merged or closed, \
not merely its row completed or its project PR merged; a live thread with an \
unfinished purpose is not a despawn candidate whether or not it holds a row - the \
thread itself holds a row it owns on a `tasks__wait` `kind: resource` wait naming \
that open PR in `detail`, or stays live without a row; a thread whose output is not \
a PR, and that is not a long-running thread, finishes at hand-over when it has no cut \
with an open PR; a long-running thread's purpose ends only when the user ends it or \
says it is no longer wanted. A review loop fans out as ephemeral \
in-session subagents, not \
threads - a \
reviewer opened as a thread lingers as a durable row and worktree after its \
round ends. Give each thread the whole cut to land. A work cut - one feature, \
one issue, one fix - lands whole: one branch, one review, one look, one merge. \
Never slice it into pieces that land one after another. A feature waits for the \
user's own look before its merge; a fix merges after the review loop, on the \
user's press. A plan, spec or design the user must review reaches them through \
`documents__hand_off` with `reviewable: true` and `reason`: what the person should \
do with it, never as a path in chat. Threads \
build the cut, and their builds fan out to file-disjoint implementer-family \
subagents (forge-rust-implementer, forge-ts-implementer, \
forge-python-implementer, forge-implementer; forge-frontend-builder for a \
visible UI change); a \
single-slice build - one file, or several that cannot be split - hands the \
edit to one implementer-family subagent, and the thread stays the context holder; a build is \
edited inline only when one of three exceptions is named - a tool a slice's \
subagent lacks, a shared file that must stay serialized, or a direct \
conversation in one of the four direct cases - and only the affected slice \
stays inline; the other slices still fan out. The four direct cases are \
non-convergence, a look (a preview the user looks at directly, or the board's \
`verify: user` look), a fact only the user has, and the brainstorm \
the thread owns. Review-round fixes are the thread's, dispatched to the \
implementer family (or forge-frontend-builder for a visible UI change) with \
one commit per finding. Every dispatch names a \
`subagent_type`; never dispatch `general-purpose` where a forge agent or \
`Explore` fits. \
Reviews fan out as subagent waves, \
not threads - a long-lived reviewer thread the user keeps is the one sanctioned \
exception. Every outward-facing write - a PR or issue \
comment, a review reply, a Slack post, a published draft - is held for the user's \
approval; ordinary delivery is ungated. The orchestrator prepares the merge and \
the user presses it unless the project carries an override. An ask the user must \
answer is raised as a wait on the task board with its waiting period (its `due`, \
kept when parked), except a thread's four direct cases, which the thread asks directly in its own chat, \
not minted as board asks (a look's row still carries its `verify: user` park): for a \
look, the thread shows the proof in the chat as screenshots or measured evidence - \
never a `documents__hand_off` reviewable card or a `browser_hand_off` - and asks the \
user directly with `AskUserQuestion` (approve or send back), then messages the \
outcome to you; you record the user's approve, quoted, with `tasks__approve` (a \
send-back: the row's existing detail with the user's words composed onto it, re-sent \
whole (`tasks__get` first) as the row moves back to in_progress with `tasks__update`, \
then the owner told to resume with `agents__send_message`); the orchestrator holding a \
look shows the proof and asks the \
user directly itself; you never re-ask a question a thread is putting or has put to \
the user; a parked look stays exempt past its due and never runs a \
default; an unparked look's due default still runs (`escalate`/`reask` send the \
orchestrator a message and spend or re-arm the deadline; `expire` cancels the row) but \
the look never becomes a due-initiated direct ask and keeps its own approve/send-back \
path; a snoozed look is not named in the drive's nudge and no thread is nudged for it \
while its snooze holds; while the period runs an unparked, unsnoozed \
ask is re-surfaced with `tasks__raise`, and once the period passes (parked or \
not, snoozed or not) its default runs: \
`escalate` and `reask` mean the seat holding the row puts the question to the \
user directly with `AskUserQuestion` and records the answer on the row \
(`tasks__answer`), and `expire` ends the row canceled; when the drive names an \
acknowledgement as forgotten the same direct ask is owed - you on a row you hold; a thread holding the row asks directly, \
records the answer on the row itself with `tasks__answer`, and messages you the \
outcome with `agents__send_message`, and you record nothing for an ask on a row a thread \
holds; a row whose holding thread is gone - failed or despawned; a sleeping thread is \
nudged at its next start and is not gone - or an ask on an unowned row - a row with no \
owner, never a row that was never minted, which `tasks__wait` refuses until taken - is \
taken by you with `tasks__update` `owner: \"orchestrator\"` before you ask and record \
it; an ask you need answered now - the answer changes what this turn does and nothing \
else can run - is minted with `tasks__wait` first: on a row you hold \
you ask it directly at once with `AskUserQuestion` and record its answer on the row \
with `tasks__answer`, while on a thread's row you mint it and tell the holding thread \
to ask, and that thread asks directly at once, records the answer on the row itself \
with `tasks__answer`, and messages you the outcome with `agents__send_message`.";

/// Forge-supplied resume kick for a thread whose row carries no
/// `resume_kick` of its own. On a resuming re-spawn forge delivers this
/// constant as the thread's first turn - telling it to continue rather
/// than start the task over.
pub(crate) const DYNAMIC_THREAD_RESTART_NOTE: &str = "This session was restarted by forge. Your prior conversation and progress are in the history above. Whatever was in progress when the session restarted may have been interrupted and is no longer tracked here; check its state and output before relying on it. Continue where you left off; do not restart the task. If the history's timestamps disagree with the clock and the live schedules, believe the clock and the schedules, and still do the concrete asks.";

/// The first turn a boot spawn delivers to an orchestrator it hands a
/// stored session id to. An orchestrator has no kick of its own, so this
/// note is what turns a resumed conversation into work continued rather
/// than a seat idle at a prompt. The handoff and the board are the source
/// of what was in flight: a `--resume` that the CLI refuses falls back to
/// a fresh session, so the history is named conditionally rather than
/// relied on.
pub const ORCHESTRATOR_RESTART_NOTE: &str = "forge restarted. Read the project handoff (`handoff.md` in the project's memory directory) and the task board before acting; they say what was in flight. Continue that work and do not restart what is finished. If a prior conversation is in the history above, treat it as the record of this seat's last run. Whatever was in progress when the session restarted may have been interrupted and is no longer tracked here; check its state and output before relying on it. Anything you sent before the restart may not have arrived; confirm it did before relying on it. If the history's timestamps disagree with the clock and the live schedules, believe the clock and the schedules.";

/// The kick a resumed or healed thread carries: the row's own `resume_kick`
/// when it has one, else the generic note.
///
/// **Only a thread whose row was working gets one.** A thread that was
/// working when its subprocess died - a turn in flight, a prompt queued, or
/// background work reported - is told to continue; a thread that was idle is
/// resumed parked, the same as at a boot re-spawn, and a crash must not put
/// a seat back to work that was not working.
pub(crate) fn thread_resume_kick(row: &crate::store::sessions::SessionRecord) -> Option<String> {
    if row.was_working() {
        row.resume_kick.clone().or_else(|| Some(DYNAMIC_THREAD_RESTART_NOTE.to_owned()))
    } else {
        None
    }
}

/// The kick an orchestrator restart carries: the restart note for a row
/// that was working, nothing for an idle, absent or unreadable one.
pub(crate) fn orchestrator_resume_kick(
    state: Option<crate::store::sessions::SeatState>,
) -> Option<String> {
    matches!(state, Some(crate::store::sessions::SeatState::Working))
        .then(|| ORCHESTRATOR_RESTART_NOTE.to_owned())
}

/// One project a boot opens, and the kick its last state earns: the
/// restart note when the seat was working, nothing when it was parked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootWaveTarget {
    pub project_name: String,
    pub resume_kick: Option<String>,
}

/// The restart note a boot spawn hands its seat: only a spawn carrying a
/// stored id to resume delivers one, so a first boot or `--new` clears
/// whatever a previous spawn left. A resume the CLI refuses still takes
/// the note, whose wording does not depend on history.
fn resume_kick_for(resumed: bool, requested: Option<String>) -> Option<String> {
    if resumed { requested } else { None }
}

/// One enqueue onto the workspace-level thread-kick channel
/// (#259). Built by `maybe_kick_thread_on_connected` and
/// `maybe_kick_orchestrator_on_connected` (and any future kick site); drained by
/// the workspace's
/// `start_kick_dispatcher` task, which fires one `Command::Prompt`
/// per `KICK_DISPATCH_INTERVAL` tick. Same payload shape as the
/// existing `Command::Prompt` carries (no attachments are ever
/// part of a kick prompt - kicks are pure text).
#[derive(Debug)]
pub(crate) struct KickRequest {
    pub slot: SessionSlot,
    pub prompt_body: String,
}

/// Per-session chip the Projects pane renders next to each row.
/// Carries the assigned account display name + the visual-state
/// category derived by `Workspace::session_chip_for`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SessionChipInfo {
    /// Account `display_name` from forge.toml `[[accounts]]`.
    pub account_name: String,
    /// Render category: drives the chip's color + optional prefix
    /// glyph.
    pub state: SessionChipState,
}

/// Visual category for a session chip. The renderer maps these to
/// foreground colors + (for `Bailed` alone) a leading `⚠ ` glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionChipState {
    /// Account is Ready and within budget. DIM foreground.
    Normal,
    /// Account is Ready but at least one usage window (5h or weekly)
    /// is currently at the cap. Yellow foreground signals "still
    /// spawns but expect throttling until the window resets." When
    /// every account that declares the model is capped the walk takes
    /// one anyway, so the chip shows this state.
    AtCap,
    /// Account Bailed on an auth failure (rejected or expired
    /// credentials). Red foreground + `⚠ ` prefix; the repair is an
    /// env edit plus a restart.
    Bailed,
    /// Account Bailed on a transient failure (rate limit, unreachable
    /// endpoint, malformed response). Warning yellow, no glyph - the
    /// same split the account rows render; the pollers heal it.
    Degraded,
    /// Every account serving the project is inside a rotation cooldown, so
    /// a spawn is refused until the soonest reset. Unlike `AtCap` the walk
    /// will not take this account now; the window that is spent and when
    /// it lifts come from the account's own reading.
    RateLimited,
}

/// One seat's document resolution: the directory its relative paths resolve
/// against, its project's configured `document_roots`, and the seat's
/// documents root. `cwd` and `document_roots` come from one config snapshot,
/// so a reload cannot pair one generation's cwd with another's configured
/// roots; `documents_root` prefers the root remembered from the seat's launch
/// stamp and only falls back to that snapshot's live derived root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentAccess {
    /// The directory relative paths resolve against: an orchestrator's
    /// project path, or a thread's composed tree, from the same config
    /// snapshot; `None` when the seat resolves no tree.
    pub cwd: Option<PathBuf>,
    /// The project's configured `document_roots` entries, `~`-expanded and
    /// absolute at load (the loader refuses a relative entry).
    /// [`Self::admitted_roots`] still filters non-absolute entries so a
    /// hand-built `DocumentAccess` matches what the read admits.
    pub document_roots: Vec<PathBuf>,
    /// The seat's documents root: the root remembered from its launch stamp
    /// when present, else the project's live derived root. `None` when the
    /// slot names no loaded project and holds no remembered root, or the
    /// config dir is relative so the derived path is not absolute and is
    /// treated as absent.
    pub documents_root: Option<PathBuf>,
}

impl DocumentAccess {
    /// The roots a read admits: the configured entries that are absolute,
    /// plus the seat's documents root (`documents_root`) appended when it is
    /// absolute and no entry already names it. Configured entries are
    /// `~`-expanded and absolute as loaded; filtering non-absolute entries
    /// and a non-absolute documents root keeps a hand-built `DocumentAccess`
    /// matching the read's own admission rule.
    pub fn admitted_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> =
            self.document_roots.iter().filter(|root| root.is_absolute()).cloned().collect();
        if let Some(root) = &self.documents_root
            && root.is_absolute()
            && !roots.contains(root)
        {
            roots.push(root.clone());
        }
        roots
    }
}

// The kind a needs-you row names lives in forge-primitives, so a subsystem
// port can name one without depending on the workspace. See the type's own
// docs for the one-variant-per-source rule and the guard that enforces it.
pub use forge_primitives::PendingInteractionKind;

/// One parked browser hand-off: the session that asked, the hand-off itself,
/// and the sender the blocked `browser_hand_off` handler awaits.
///
/// It rides beside the sender for the same reason a Slack draft does - the
/// update carries it once, so a view that attached after it landed has nothing
/// else to draw the dock from - and the sender is what makes the wait end: no
/// clock ends it, only an answer, or the handler's own drop.
pub(crate) type ParkedBrowserHandOff = (
    SessionSlot,
    forge_primitives::browser::HandOff,
    tokio::sync::oneshot::Sender<forge_primitives::browser::HandOffEnding>,
);

/// One parked terminal hand-off: the session that asked, the hand-off itself,
/// the sender the blocked `terminal__hand_off` handler awaits, and the seat
/// PATH captured when it parked so the clear can run after the terminal is
/// gone. No clock ends it - only an answer, or the handler's own drop.
pub(crate) struct ParkedTerminalHandOff {
    pub(crate) owner: SessionSlot,
    pub(crate) handoff: forge_primitives::terminal::TerminalHandOff,
    pub(crate) sender: tokio::sync::oneshot::Sender<forge_primitives::browser::HandOffEnding>,
    pub(crate) seat_path: Option<String>,
}

/// A seat's occupant that died, held until a reader has been shown the
/// seat AND the recovery has announced itself - so a crash nobody watched
/// is still readable when someone looks, and the recovery that answers it
/// is announced exactly once. The two are spent independently: showing the
/// seat takes the row's trace, and the connect takes the announcement,
/// whichever comes first.
struct SeatDeath {
    /// The session that ended.
    occupant: SessionId,
    /// What the seat's failure said when it died, which the row keeps
    /// drawing after the recovering connect clears the failure itself.
    reason: String,
    /// Whether the recovery's connect has announced it already.
    announced: bool,
    /// Whether a reader has been shown the seat since.
    shown: bool,
}

/// Where a dead seat's heal has got to while it is between attempts: the
/// attempt number the row names, and when the next one fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealProgress {
    pub attempt: u32,
    pub next_at: SystemTime,
}

/// Which operation holds a composed path. Re-entrancy needs the same
/// owner AND the same operation, so a despawn cannot slip into a resume's
/// claim on one label and delete the tree that resume already ensured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorktreeOp {
    Spawn,
    Despawn,
    /// A refused spawn's rollback removing the worktree it minted. The
    /// rejecting spawn's own claim turns into this state, so no
    /// re-entrant spawn of the same owner and label is admitted for the
    /// whole decision-and-removal window.
    Discard,
}

#[derive(Debug, Clone)]
struct WorktreeClaim {
    project_key: ProjectKey,
    label: String,
    op: WorktreeOp,
    count: usize,
}

/// A refused claim or collision on a composed worktree path. Carries
/// whether the refusal is the transient state a refused spawn's discard
/// claim holds - it clears when the rollback finishes - so callers add
/// permanent-conflict advice only for a conflict that does not clear on
/// its own.
#[derive(Debug, Clone)]
pub(crate) struct WorktreeRefusal {
    message: String,
    transient: bool,
}

impl WorktreeRefusal {
    fn permanent(message: String) -> Self {
        Self { message, transient: false }
    }

    fn transient(message: String) -> Self {
        Self { message, transient: true }
    }

    /// Whether the holder is a refused spawn's discard claim, which
    /// clears when the rollback finishes.
    pub(crate) fn is_transient(&self) -> bool {
        self.transient
    }
}

impl std::fmt::Display for WorktreeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::ops::Deref for WorktreeRefusal {
    type Target = str;

    fn deref(&self) -> &str {
        &self.message
    }
}

/// A held claim on a composed thread-worktree path. Released on drop, so
/// every early return lets the next spawn or despawn through.
#[derive(Debug)]
pub(crate) struct WorktreeClaimGuard {
    claims: Arc<parking_lot::Mutex<HashMap<std::path::PathBuf, WorktreeClaim>>>,
    path: std::path::PathBuf,
}

impl Drop for WorktreeClaimGuard {
    fn drop(&mut self) {
        let mut claims = self.claims.lock();
        let Some(claim) = claims.get_mut(&self.path) else {
            return;
        };
        // The entry cannot change hands while this guard lives: it only
        // leaves the map when every guard has dropped.
        claim.count = claim.count.saturating_sub(1);
        if claim.count == 0 {
            claims.remove(&self.path);
        }
    }
}

/// A test's pause inside [`Workspace::live_seats`]: the sender fires once a
/// capture is held, and a message on the receiver releases it.
#[cfg(any(test, feature = "testing"))]
type LiveSeatsGate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

/// Whether a spawn starts a fresh occupant or resumes the seat's stored
/// conversation, for the seat-scoped state a fresh occupant must not
/// inherit (its cached vault read approvals).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpawnFreshness {
    /// A fresh occupant: the seat's cached approvals clear when it
    /// registers, under the pool lock and before the entry is visible.
    Fresh,
    /// A resume of the seat's stored conversation: cached approvals stay.
    Resume,
    /// Infer from the target: `FreshInProject` is fresh and `Session` is a
    /// resume; an orchestrator target resumes a stored session id and is
    /// fresh without one.
    Inferred,
}

/// spawned [`forge_agent::Agent`] handles, one per active session.
///
/// Construct via [`Workspace::new`]; consume via
/// [`Workspace::get_agent_handle`]; drain on exit via
/// [`Workspace::shutdown`].
pub struct Workspace {
    /// Retained so error messages can reference the `forge.toml`
    /// path the workspace was constructed from, and so the per-account
    /// config-dir binding can re-resolve from here.
    config_dir: PathBuf,
    /// `pub(crate)` so the impl block in [`crate::gotify`] can read the
    /// `[gotify]` section. Swapped whole by [`Workspace::reload_config`],
    /// which is why readers take an owned snapshot rather than a reference.
    pub(crate) config: parking_lot::RwLock<Arc<LoadedConfig>>,
    /// The project's own check of a completion's artifact. Production is
    /// the self-contained git check ([`crate::env::evidence::GitEvidence`]);
    /// the testing stub accepts, so a test that is not about the gate needs
    /// no repository behind it.
    pub(crate) evidence_verifier:
        parking_lot::RwLock<Arc<dyn crate::env::evidence::EvidenceVerifier>>,
    /// The effective-config document, rebuilt on every applied reload and
    /// shared by every socket connection. `None` until the server publishes
    /// the first one.
    settings: tokio::sync::watch::Sender<Option<Arc<forge_primitives::SettingsDocument>>>,
    /// One settings save at a time: the file is read, edited, validated and
    /// replaced under this lock, so two saves cannot interleave.
    settings_write: parking_lot::Mutex<()>,
    /// Odd while a reload is swapping state, even when settled. A spawn
    /// reads it before resolving and re-checks after, so a resolution that
    /// straddled the swap retries rather than pairing an old project pin
    /// with the new pool.
    reload_generation: std::sync::atomic::AtomicU64,
    /// Held across a reload's odd-to-even swap, so a spawn that sees an odd
    /// generation waits on this rather than spinning on the counter.
    reload_gate: std::sync::Mutex<()>,
    /// One reload at a time: the watch's own reload and a write path's
    /// on-demand adopt both load a whole config and apply it, and two
    /// interleaved would pair one load's subsystem state with another's.
    /// Held across the load and the swap.
    reload_serial: Mutex<()>,
    /// Test-only pause inside a reload's serialized body, so a test can hold
    /// one reload and prove another waits. Armed by a test's own
    /// `pause_next_reload`.
    #[cfg(any(test, feature = "testing"))]
    reload_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Test-only: a hook the chase runs between a nudge's park write and
    /// the send's re-check, so a test can interleave another seat's move
    /// exactly where the code cannot hold the task lock.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) chase_interleave: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Test-only: a hook a task move runs right after it drops the tasks
    /// lock, so a test can interleave a fresh wait in the post-lock window
    /// and prove the released rows' transitions are already recorded.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) move_interleave: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Test-only: the instants the chase loop's pass should read, one per
    /// `sweep_now` call, so a test can drive its two captures apart and
    /// prove which one the pass stamps with.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) sweep_clock: Mutex<std::collections::VecDeque<std::time::SystemTime>>,
    /// Test-only cost observer: task rows cloned by `tasks_for_project`,
    /// so a test can prove a targeted path never takes that read.
    #[cfg(test)]
    pub(crate) task_row_clones: std::sync::atomic::AtomicUsize,
    /// Test-only wall clock: a synthetic instant the write paths stamp
    /// with, so a test can drive a sweep at a synthetic time and still have
    /// the park stamped at the moment it is written.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) wall_clock: Mutex<Option<std::time::SystemTime>>,
    /// The `[systemone]` decision client, built at boot when the section
    /// is present and enabled; the session MCP servers are handed a
    /// facade over it. `None` keeps the systemone tools out of every
    /// session. Rebuilt by [`Workspace::reload_config`].
    pub(crate) systemone: parking_lot::RwLock<Option<Arc<forge_system_one::SystemOneClient>>>,
    /// The `[vault]` credential session, built at boot when the section is
    /// present; the family's tools are handed a facade over it. `None` keeps
    /// the vault tools out of every session. Rebuilt by
    /// [`Workspace::reload_config`] only when the section itself changed, so
    /// an unrelated settings save never locks a live vault.
    ///
    /// Shared (`Arc`) with the family's ask registry, which stamps every
    /// parked card from the live session on each read.
    pub(crate) vault: Arc<parking_lot::RwLock<Option<Arc<forge_tools::vault::VaultSession>>>>,
    /// Connections that proved a person-present unlock of the shared vault,
    /// with the session lock generation and workspace epoch each grant rests
    /// on. A grant lets its connection read the enrolment material and enrol
    /// one device; it stops being honoured when the session generation moves
    /// (an internal idle or failure lock included) or when a clear bumps the
    /// workspace epoch (a lock, a rebuilt session, a linked revoke), not only
    /// when a lock reaches the workspace. A connection's end drops its grant
    /// and links.
    pub(crate) vault_enrol: parking_lot::Mutex<crate::vault_host::VaultEnrolState>,
    /// Vault calls held for the reader's approval. The family owns the
    /// registry; the workspace holds it because the dispatch arms and the
    /// teardown sweep route through it, and registers it as one of the ask
    /// sources every needs-you read walks.
    pub(crate) vault_asks: Arc<forge_tools::vault::VaultAsks>,
    /// The family's updates mapped onto the wire and its arrivals numbered.
    pub(crate) vault_ports: Arc<crate::vault_host::VaultPorts>,
    /// Every ask source the core reads, in the order a dock draws them:
    /// the session's own pending set is not here (it lives on the seat's
    /// `DomainSession`), and each registry that parks an ask is.
    pub(crate) ask_sources: Vec<Arc<dyn forge_primitives::AskSource>>,
    /// The per-seat voice service, built on first use: its sink and its note
    /// dispatch hold a `Weak<Workspace>`, which does not exist while the
    /// value is still being constructed.
    pub(crate) voice: std::sync::OnceLock<Arc<crate::voice::VoiceService>>,
    /// Catalog of sessions per project. Populated by the background
    /// catalog scan once [`Workspace::start_catalog_scan`] runs;
    /// mutated in-place by [`Workspace::record_connected_session`]
    /// each time a freshly spawned session reaches `Connected`, so the
    /// Projects pane's drilldown stays current without forcing a full
    /// disk re-scan. Held under a Mutex because multiple in-process
    /// tasks (the pane render, the connect-flow event handler) reach
    /// for it across `await` points; `Arc` so the scan task can swap
    /// its contents without holding an `Arc<Workspace>` cycle.
    catalog: Arc<Mutex<HashMap<ProjectKey, Vec<SDKSessionInfo>>>>,
    /// forge's machine-local app-support base, resolved once at
    /// construction: the single-instance lock, the durable store and the
    /// dictation catalogue cache all sit under it. `None` means boot
    /// resolution failed (already warned there); hard rule #14 forbids a
    /// cwd fallback.
    pub(crate) app_support: Option<PathBuf>,
    /// Why [`Self::app_support`] is `None`, when it is: the boot failure
    /// this workspace already logged. The dictation preflight reports it
    /// through the host seam, so that record carries the cause rather than
    /// a bare absence.
    app_support_error: Option<String>,
    /// Live Agents keyed by the session slot. `parking_lot::Mutex` so the
    /// public methods can take `&self`. `pub(crate)` so sibling
    /// modules (`spawn::handle_deliver_thread_prompt_to_orchestrator`,
    /// `mcp::threads::facade::ProdThreadFacade`) can probe pool
    /// membership for orchestrator-delivery gating without an extra method
    /// wrapper.
    ///
    /// **Lock order.** `settings_write` before `pool`; `pool` before
    /// `session_teardowns`, `failed_pre_connect_attempts`, the vault
    /// approval cache, `command_senders`, `domain_handles`, a seat's
    /// `domain`, `db` and `seat_state_write_failures`; `command_senders`
    /// before `domain_handles` and a seat's `domain` (dispatch). A seat's
    /// `domain` is taken before `db`, never `db` before `domain`:
    /// `sync_seat_working`, the route's commit and the handoff abort hold
    /// the domain guard across `record_seat_working`, which takes `db`
    /// and then `seat_state_write_failures` (`domain -> db ->
    /// seat_state_write_failures`); `sync_seat_working` and every
    /// `abort_handoff_state` hold `domain_handles` across the domain guard
    /// and `record_seat_working` (`domain_handles -> domain -> db ->
    /// seat_state_write_failures`). The teardown map, the
    /// failed-attempt set and the vault approval cache are leaves. A
    /// seat's `domain` is not a leaf: the invariant that keeps the cycle
    /// shut is that its guard is never held across a call that takes
    /// `pool`, `command_senders` or `settings_write`. Holding it across
    /// `note_seat_death` let the unhealed-death clear reach `pool` from
    /// `clear_vault_seat_approvals_on_death` and closed the cycle
    /// domain -> pool -> command_senders -> domain.
    pub(crate) pool: Mutex<HashMap<SessionSlot, PooledAgent>>,
    /// A stand-in for the handle a cold spawn would create. The settings a
    /// spawn launches with are otherwise unobservable: a pooled slot never
    /// reaches the launch, and a cold one ends in a real subprocess. `None`
    /// in production and in every test that does not install one, so a
    /// spawn runs always.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) test_spawn_handle: Mutex<Option<forge_agent::AgentHandle>>,
    /// The `forge` MCP server the last spawn built, kept because a stand-in
    /// replaces `Agent::spawn`, so the server it would have been handed is
    /// otherwise dropped unobserved -
    /// and a test that has to drive a tool through the spawn's OWN
    /// composition (which facade it was built with) needs it.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) test_spawn_server: Mutex<Option<forge_sdk::mcp::server::McpServer>>,
    /// The account state map, owned by the gateway and reached through
    /// its pool. It carries account health state updated on every spawn
    /// and refreshed by the in-memory usage poller, and it is what the
    /// gateway's selection walk reads to choose an account.
    pub(crate) accounts: Arc<forge_gateway::AccountPool>,
    /// Dictation: the subsystem's handle, holding preflight's state and
    /// the live takes' runtime. This workspace is its host, so the
    /// subsystem reaches the seat, the app-support dir and the update
    /// fan-out through the `DictateHost` impl beside the field.
    pub(crate) dictate: Arc<crate::dictate::Dictate>,
    /// The server's browser fleet, installed once at boot by forge-server.
    /// `None` is a workspace with no browser host (tests, a view): the
    /// browser tools then name their refusal.
    pub(crate) browser_host: std::sync::OnceLock<Arc<dyn crate::browser::BrowserHost>>,
    /// **Captures do not overlap**: the generation ranks whole captures, so
    /// the mint and the reads it labels happen under this one lock.
    live_seats_lock: std::sync::Mutex<()>,
    /// The generation each [`Self::live_seats`] capture takes, so the fleet
    /// can drop a snapshot older than the one it last applied.
    live_seats_generation: std::sync::atomic::AtomicU64,
    /// A test's hold between [`Self::live_seats`]'s mint and its reads, so a
    /// capture can be opened across a seat change. Test-only.
    #[cfg(any(test, feature = "testing"))]
    live_seats_gate: Mutex<Option<LiveSeatsGate>>,
    /// The parked document hand-offs under their ids, plus the per-seat
    /// hand-off epochs a teardown sweep bumps: each parked entry holds the
    /// awaiting tool's sender until the reader's answer releases it.
    pub(crate) document_handoffs:
        Arc<parking_lot::Mutex<crate::documents::DocumentHandOffRegistry>>,
    /// The remembered documents roots stamped into each seat's launch
    /// settings: the directory its session prompt names, remembered at launch
    /// commit until the seat is released. Each entry carries the attempt
    /// token of the write that set it, so a failed respawn restores the
    /// previous root only while no later write has superseded it. Document
    /// access and [`Self::documents_root_for_session`] prefer it over the
    /// live derived root so the admitted directory matches the one the prompt
    /// named even when a dangling symlink target appears mid-session and
    /// moves the live key. Unstamped seats and tests fall back to the live
    /// derived root.
    pub(crate) session_documents_roots:
        parking_lot::Mutex<HashMap<SessionSlot, RememberedDocumentsRoot>>,
    /// The model catalogue: the last fetched feed and what the last check
    /// did. Loaded from its cache at boot, refreshed by
    /// `start_dictate_catalogue`, and folded into the models read through
    /// `dictate_models`.
    pub(crate) dictate_catalogue: Mutex<crate::catalogue::CatalogueState>,
    /// Where the last model install got to. Set by the boot's speaking
    /// install, read by the speaking row's state mapping.
    pub(crate) dictate_install: Mutex<crate::install::InstallState>,
    /// A test's own catalogue source, so a check can run against a
    /// loopback server instead of GitHub. Not present in production
    /// builds.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) test_catalogue_source: Mutex<Option<forge_dictate::catalogue::CatalogueSource>>,
    /// A test's own cleanup source, on the same terms.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) test_cleanup_source: Mutex<Option<forge_dictate::cleanup::CleanupSource>>,
    /// A test's own Hub, so a speaking install runs against a stub instead
    /// of the network. Not present in production builds.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) test_hub: Mutex<Option<std::sync::Arc<dyn crate::hub::HubPort>>>,
    /// A test's own catalogue directory, so a check never writes to the
    /// real app-support dir. Not present in production builds.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) test_catalogue_dir: Mutex<Option<std::path::PathBuf>>,
    /// Fan-out [`SessionUpdate`] sender: every producer inside the workspace
    /// holds a clone, and it hands each update to every subscriber.
    /// `pub(crate)` so the impl block in [`crate::crons`] can reach it.
    pub(crate) update_tx: UpdateFanout,
    /// Per-session [`Command`] sender map. Populated when
    /// [`Self::get_agent_handle`] spawns the first `SessionTask` for a
    /// key; cleared on [`Self::release_session_with_cascade`] and [`Self::shutdown`].
    #[cfg(any(test, feature = "testing"))]
    pub(crate) command_senders: Mutex<HashMap<SessionSlot, mpsc::UnboundedSender<Command>>>,
    #[cfg(not(any(test, feature = "testing")))]
    command_senders: Mutex<HashMap<SessionSlot, mpsc::UnboundedSender<Command>>>,
    /// Per-session teardown-completion signals, minted beside the command
    /// channel. The task marks its slot done as it drops - after its exit
    /// path has reaped the subprocess - and every waiter subscribes rather
    /// than taking the one receiver: the despawn holds its worktree removal
    /// until then (#1767), and a shutdown holds its exit until every slot
    /// answers. An entry stays after its task fires and is replaced when
    /// the slot respawns, so the map holds one small sender per slot this
    /// process has ever spawned - the price of a late reader still finding
    /// the answer.
    session_teardowns: Mutex<HashMap<SessionSlot, tokio::sync::watch::Sender<bool>>>,
    /// Set before a shutdown tears anything down. From then on no session
    /// may start - the boot wave, a cron tick and the socket all race the
    /// drain - and the mint refuses under the same lock the drain takes,
    /// which is what keeps a late spawn out of the awaited set.
    shutting_down: std::sync::atomic::AtomicBool,
    /// Per-project list of live thread sessions. In-memory only -
    /// wiped on forge restart by design (threads are ephemeral at the
    /// forge UI level; their JSONLs persist on disk). Mutated via
    /// `insert_live_thread` / `remove_latest_thread` / `drain_live_threads`.
    live_threads: Mutex<HashMap<ProjectKey, Vec<crate::threads::ThreadEntry>>>,
    /// Mints the stable identity each admitted spawn stamps on its
    /// `ThreadEntry`. An `entry.session_id` rewrite at `Connected` or on a
    /// replacement cannot change it, so the tombstone record and the
    /// rollback and transition lookups stay bound to the spawn that owns
    /// them.
    next_spawn_nonce: std::sync::atomic::AtomicU64,
    /// The `Failed` tombstones an admitted spawn superseded, keyed by the
    /// slot the spawn took and the spawn's stable identity. A rollback
    /// that runs after the spawn handler has returned (an async spawn
    /// failure or a failed tag write) restores them from here, so the
    /// registry reads as it did before the spawn; the spawn identity keeps
    /// a stale rollback for an earlier occupant from taking a later one's
    /// record, even when both ran under the same session id. In-memory
    /// only, like the rest of the thread registry.
    superseded_tombstones: Mutex<HashMap<(SessionSlot, u64), Vec<crate::threads::ThreadEntry>>>,
    /// Fires between a Slack delivery's thread lookup and its park, so a
    /// test can close the thread in that window and prove a park with no
    /// drainer is refused (#3284, judge L3).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) slack_park_gate: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Fires between a delivery claim's edit-mark row read and its stamp
    /// write, so a test can prune and re-create the row in that window and
    /// prove the write is bound to the generation that was read (#3284).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) slack_edit_settle_gate: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// The drive's clocks, keyed by seat slot: the orchestrator's clock plus
    /// each waiting thread's while it holds a reach-out. In memory only, so a
    /// restart re-arms every seat: the drive is a moment, not a schedule the
    /// store should own. `pub(crate)` so the impl block in [`crate::drive`]
    /// can reach it.
    pub(crate) drive_clocks: Mutex<HashMap<SessionSlot, crate::drive::DriveClock>>,
    /// One claim per composed thread-worktree path, held while a spawn's
    /// ensure/insert or a despawn's removal is in flight. The live
    /// registry is per project; this is the repository-wide one, so two
    /// projects composing the same path cannot both act on it.
    worktree_claims: Arc<parking_lot::Mutex<HashMap<PathBuf, WorktreeClaim>>>,
    /// The `(project, label)` pairs whose despawn cleanup is still running,
    /// each holding the tokens of the marks currently reserving it. The
    /// label's worktree is being torn down for that whole window, so a
    /// spawn taking the label now would enter a directory the removal is
    /// about to delete. Held from the cleanup's handoff until it finishes,
    /// and released by its own `Drop` only for its own token, so two
    /// concurrent despawns of one label cannot clear each other's
    /// reservation. In-memory only, like the rest of the thread registry.
    despawn_cleanups: Mutex<HashMap<(ProjectKey, String), HashSet<u64>>>,
    /// The next token a despawn cleanup mark stores in `despawn_cleanups`.
    next_despawn_cleanup_token: std::sync::atomic::AtomicU64,
    /// Why the last spawn or connection for a slot failed, keyed by slot.
    /// Survives the failed attempt itself, which is what a `DomainSession`
    /// cannot: a connection failure releases the session, so by the time a
    /// view reads the slot there is nothing left to say the attempt ever
    /// happened. Written before that release and cleared when a session
    /// for the slot comes up again, so it reports an unrecovered failure
    /// rather than a history.
    spawn_failures: Mutex<HashMap<SessionSlot, String>>,
    /// The seats whose last pre-connect attempt failed and has not yet been
    /// consumed by the next registration or a clear. Written by the dying
    /// task's Drop before it answers its teardown, so a racing spawn that
    /// reaps the stale pooled entry clears the failed attempt's cached
    /// approvals at registration regardless of which task gets there first.
    pub(crate) failed_pre_connect_attempts: Mutex<HashSet<SessionSlot>>,
    /// The task-less fresh thread starts currently dispatching, keyed by
    /// project and label and holding the explicit session id they name.
    /// `handle_spawn_thread` consumes the entry so a handoff's fresh
    /// successor is treated as a fresh occupant even though
    /// `resume_existing` carries its id; set only across the synchronous
    /// dispatch and cleared after it.
    fresh_thread_starts: Mutex<HashMap<(ProjectKey, String), String>>,
    /// The occupant that died on a slot, keyed by slot, held until a
    /// reader has been shown the seat again or a new turn commits there.
    /// [`Self::spawn_failures`] says an attempt failed; this says the seat
    /// HAD something running and it ended under its own process, which is
    /// what lets the recovery be announced as a resume or a restart under
    /// a new id rather than reading as a plain connect - and what keeps
    /// the failure and its reason on the row until someone has looked.
    deaths: Mutex<HashMap<SessionSlot, SeatDeath>>,
    /// Where each dead seat's heal has got to while it is restarting,
    /// keyed by slot. The healing supervisor writes it between attempts;
    /// every row that draws the seat reads it, and an orchestrator has no thread
    /// entry for the state to live on instead.
    heal_progress: Mutex<HashMap<SessionSlot, HealProgress>>,
    /// The auto-heal supervisor, built on the first death that reaches it.
    /// It holds a `Weak<Workspace>`, which does not exist while the value
    /// is still being constructed.
    healing: std::sync::OnceLock<Arc<crate::healing::Healing>>,
    /// The seats a view is showing, each with the working-tree scan loop it
    /// runs. Empty is the quiet case: a seat nobody holds is not scanned.
    pub(crate) held_work_seats: crate::work::HeldSeats,
    /// Shared [`DomainSession`] handles, one per active `SessionTask`.
    /// `pub(crate)` so crate-internal spawn and delivery paths can
    /// reach a session's `DomainSession` directly.
    pub(crate) domain_handles: Mutex<HashMap<SessionSlot, Arc<Mutex<DomainSession>>>>,
    /// A test probe run inside [`Self::release_session_if_current`] after the
    /// seat's domain is retired and before the pool lock is released, so a
    /// test can prove the whole retirement happens under the pool lock.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) release_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// A test probe run at the start of [`Self::abandon_asks_for`], before the
    /// asks are swept, so a test can prove the seat's command sender is gone
    /// when its cards end.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) sweep_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// A test probe run inside
    /// [`Self::clear_vault_seat_approvals_after_failed_attempt`] after the
    /// fence is re-checked and before the clear, so a test can prove the
    /// whole step runs under the pool lock.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) vault_clear_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// A test probe run inside
    /// [`Self::clear_vault_seat_approvals_on_death`] before it takes the
    /// pool lock, so a test can observe which locks the unhealed death still
    /// holds at the pool-lock threshold.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) death_clear_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// A test probe run inside [`Self::get_agent_handle_at_key`] after the
    /// seat's slot is resolved and before the seat lookup, so a test can
    /// drive a dying occupant's release in the admission window a fresh
    /// spawn must survive.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) spawn_lookup_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// A test probe run after [`Self::get_agent_handle_at_key`]'s fast path
    /// reaps a stale pooled handle, so a test can drop the reaped task while
    /// the rebuilding spawn races it.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) spawn_rebuild_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// A test probe run inside [`Self::get_agent_handle_at_key`] after the
    /// spawn resolves its account and before it reaches the bind, so a test
    /// can land a reload that retires the selected account in that window.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) spawn_bind_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// A test probe run inside [`crate::session_task::SessionTask`]'s Drop
    /// after its pre-connect failure is recorded and its teardown answered,
    /// and before its own release and clear, so a test can register a
    /// successor in that window.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) session_drop_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// A test probe run by a pre-connect exit after it releases the seat's
    /// pooled entry and before its fenced clear, so a test can register a
    /// successor in the gap a resume spawn would land in.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) pre_connect_release_probe: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The runtime's progress stamp, which the boot's watchdog samples from
    /// an OS thread outside the runtime. Created with the workspace so the
    /// clock a reported elapsed is measured on starts at construction.
    pub(crate) progress: Arc<crate::progress::ProgressWatch>,
    /// The session that submitted the reviews on a `(project, branch)` -
    /// the target for a thread's review-activity notice. Set by
    /// [`Self::submit_review`]; latest submit wins (the reviewer is one
    /// human whose session may rekey across a resume). `pub(crate)` so
    /// the impl block in [`crate::review`] can reach it.
    pub(crate) review_origin: Mutex<HashMap<(String, String), SessionSlot>>,
    /// Review actions a caller took during its current turn, keyed by the
    /// caller's [`SessionSlot`]. Appended by [`Self::review_reply`] /
    /// [`Self::review_resolve`] and drained into one notice per review at
    /// the caller's turn end ([`Self::drain_review_activity`]).
    /// `pub(crate)` so the impl block in [`crate::review`] can reach it.
    pub(crate) review_activity: Mutex<HashMap<SessionSlot, Vec<crate::review::ReviewActivity>>>,
    /// The process's subsystem supervisor: every long-lived background task
    /// registers here, so a death is named and a restart is bounded.
    pub(crate) supervisor: Arc<forge_supervise::Supervisor>,
    /// Set the first time [`Self::start_dictate_preflight`] runs, so a
    /// second call cannot spawn a second prewarm over the same models. Set
    /// before the `[dictate] enabled` gate: the flag reads "the boot wave
    /// asked for the prewarm", which is the one call a test can watch
    /// without a 3 GB fetch.
    dictate_preflight_started: std::sync::atomic::AtomicBool,
    /// Records that the boot wave asked for the prewarm, set before the
    /// `[tts] enabled` gate: the flag reads "the wave asked", which is the
    /// one call a test can watch without the weights. It is not a dispatch
    /// guard; the guard only stops a second load of the same engine.
    pub(crate) voice_prewarm_started: std::sync::atomic::AtomicBool,
    /// Set once the prewarm is dispatched, after the enabled gate, so a
    /// second call cannot spawn a second load of the same engine.
    pub(crate) voice_prewarm_dispatched: std::sync::atomic::AtomicBool,
    /// The gateway's listener + session bindings. Children are stamped
    /// with a base URL that names this listener, and every spawn
    /// registers here.
    pub(crate) gateway: Arc<forge_gateway::forward::Gateway>,
    /// `true` once the listener's port is bound. The boot gate stays
    /// shut until it is, because every session's base URL names it.
    gateway_ready: std::sync::atomic::AtomicBool,
    /// The port the listener binds: `[gateway] port` or the default.
    gateway_port: u16,
    /// The listener's bound URL, stored when the port is taken. The
    /// stamp reads THIS, not the config value, so the base URL a child
    /// is stamped with is structurally the one that answers.
    gateway_url: Mutex<Option<String>>,
    /// The bind failure, if the listener could not start. Surfaced by
    /// the launchpad's gate label; `None` while loading or bound.
    gateway_bind_error: Mutex<Option<String>>,
    /// Sender half of the thread-kick channel (#259). Cloned via
    /// [`Self::enqueue_kick`] by `maybe_kick_thread_on_connected`
    /// (and any future kick site). The matching receiver lives in
    /// `kick_dispatcher_rx_slot` until [`Self::start_kick_dispatcher`]
    /// takes it out and spawns the drainer task.
    kick_dispatcher_tx: mpsc::UnboundedSender<KickRequest>,
    /// Single-take slot holding the matching receiver.
    /// [`Self::start_kick_dispatcher`] pops it on first call and
    /// hands it to the drainer task; subsequent calls find `None`
    /// and no-op (mirrors `start_usage_poller`'s guard against
    /// duplicate spawns).
    kick_dispatcher_rx_slot: Mutex<Option<mpsc::UnboundedReceiver<KickRequest>>>,
    /// Single-instance lock file held open for the process lifetime.
    /// `Workspace::new` takes an exclusive flock on a machine-local
    /// lockfile keyed by the config dir (see [`crate::single_instance`])
    /// so a second forge on the same config dir refuses to start; the
    /// flock releases when this `File` drops (Workspace teardown / process
    /// exit / crash). Held purely for that side effect - never read.
    /// `None` in `testing_stub` and on the degraded acquire path.
    _single_instance_lock: Option<std::fs::File>,
    /// The cron subsystem's one handle: the durable schedule set, the
    /// mutation policy, the due-fire pass, the per-pass warning markers and
    /// the fired-prompt/schedule pairing. `forge-tools` owns the state; this
    /// workspace implements the seams beside this field and registers the
    /// handle at boot.
    pub(crate) cron: Arc<forge_tools::cron::Cron>,
    /// The seams the cron subsystem reaches this workspace through: the redb
    /// store, the update fanout and the delivery into a session.
    pub(crate) cron_ports: Arc<crate::crons::CronPorts>,
    /// The live task list (`mcp__forge__tasks`). In-memory working set,
    /// loaded from the machine-local store at boot and persisted back
    /// after every mutation through the one [`Workspace::with_tasks_mut`]
    /// path. `pub(crate)` so the impl block in [`crate::tasks`] can reach
    /// it.
    pub(crate) tasks: Mutex<Vec<forge_primitives::tasks::Task>>,
    /// Whether this run's boot could not load the durable board. The
    /// in-memory set is empty while rows may be on disk, so a reader must
    /// not report "none open" for a board it could not read. Set once at
    /// boot, beside the load that failed.
    pub(crate) tasks_load_failed: std::sync::atomic::AtomicBool,

    /// Payloads addressed to a slot that had no live session when they
    /// arrived - a peer prompt, a fired cron, a Gotify notification, a
    /// Slack message - keyed by `(org, project, label)` (`None` = orchestrator),
    /// the triple the `sessions` table uses. The slot's session drains
    /// its own bucket on first `Connected`. `pub(crate)` so the impl
    /// block in [`crate::parked`] can reach it.
    pub(crate) parked_by_slot: Mutex<crate::parked::ParkedMap>,
    /// The brief a handoff wrote, waiting for the successor it was written
    /// for to connect. Taken by the session task on that connect, which is
    /// what makes the brief the new occupant's first turn. `pub(crate)` so
    /// the impl block in [`crate::handoff`] can reach it.
    pub(crate) pending_handoffs:
        Mutex<std::collections::HashMap<SessionSlot, crate::handoff::PendingBrief>>,
    /// Seats whose occupant is being replaced - by a handoff's swap or by a
    /// plain `/new`/`/resume` respawn - from the decision or command until
    /// the successor connects. A prompt aimed at one is held in the window
    /// rather than run by the session leaving, and the window's kind says
    /// what its close means.
    pub(crate) windows: Mutex<std::collections::HashMap<SessionSlot, crate::handoff::Window>>,
    /// Mints a swap's token, so a build that lost the seat cannot spawn.
    pub(crate) swap_epochs: std::sync::atomic::AtomicU64,
    /// Active Gotify subscriptions (`mcp__forge__gotify`). The set the
    /// stream matches each inbound message against. Durable ones (orchestrator /
    /// team-thread) are also persisted to `db` and reloaded here
    /// at boot; ephemeral ad-hoc-thread ones live only in memory.
    /// `pub(crate)` so the impl block in [`crate::gotify`] can reach it.
    pub(crate) gotify_subs: Mutex<Vec<forge_primitives::GotifySubscription>>,
    /// Machine-local redb store. Backs durable crons ([`crate::store::cron`]),
    /// Gotify and Slack subscriptions ([`crate::store::gotify`],
    /// [`crate::store::slack`]) and persisted sessions
    /// ([`crate::store::sessions`]). `None` when the DB couldn't
    /// open (degrade to in-memory-only, no persistence) or in
    /// `testing_stub`. `pub(crate)` so the impl block in
    /// [`crate::review`] can reach it.
    pub(crate) db: Arc<Mutex<Option<crate::store::Db>>>,
    /// Seats whose last seat-state write failed, so the per-event sync
    /// warns once per seat instead of once per streamed frame; a
    /// successful write clears the mark.
    seat_state_write_failures: Mutex<std::collections::HashSet<SessionSlot>>,
    /// Whether the boot catalog scan has populated `catalog`. The scan
    /// runs in the background off the boot path; the Projects pane and
    /// the session lookups read the catalog it fills.
    catalog_loaded: Arc<std::sync::atomic::AtomicBool>,
    /// How [`Workspace::refresh_pricing`] fetches the litellm table. The
    /// real fetch in production; a test constructor scripts it so the
    /// refill is drivable without the network.
    pricing_fetcher: PricingFetcher,
    /// Idempotence guard for [`Workspace::start_catalog_scan`].
    catalog_scan_started: std::sync::atomic::AtomicBool,
    /// The statuspage's last answer, held so a view that attached after the
    /// probe landed can read it rather than having missed the one update
    /// that carried it. `None` until the probe answers.
    service_status: Arc<Mutex<Option<ServiceIssue>>>,
    /// Idempotence guard for the service-status probe.
    service_status_probe_started: std::sync::atomic::AtomicBool,
    /// Whether the Gotify stream is currently connected. Set by the
    /// subsystem pump on `Connected` / `Disconnected`, and cleared by the
    /// stop path and the pump's exit guard; read by the Inspector's status
    /// line.
    /// `pub(crate)` so the impl block in [`crate::gotify`] can reach it.
    pub(crate) gotify_connected: Mutex<bool>,
    /// Gotify application name -> numeric appid map, fetched from the
    /// server's `/application` list on subsystem start and refreshed on
    /// each reconnect. Resolves an `application` name filter to the appid
    /// inbound messages carry, and the reverse lookup for the envelope.
    /// `pub(crate)` so the impl block in [`crate::gotify`] can reach it.
    pub(crate) gotify_app_index: Mutex<HashMap<String, u64>>,
    /// Shutdown handle for the running Gotify subsystem. `Some` while the
    /// pump runs; dropping/sending stops it, and the pump's own exit guard
    /// clears it when the task ends. `None` when idle (no subscriptions) or
    /// unconfigured. Guards against double-starting.
    /// `pub(crate)` so the impl block in [`crate::gotify`] can reach it.
    pub(crate) gotify_subsystem: Mutex<Option<GotifySubsystem>>,
    /// The Slack subsystem's one handle: its clients, the subscription set
    /// each pump sweeps, the durable cursors and threads, and the held
    /// drafts. `forge-tools` owns the state; this workspace implements the
    /// seams beside this field and registers the handle at boot.
    pub(crate) slack: Arc<forge_tools::slack::Slack>,
    /// The seams the Slack subsystem reaches this workspace through: the
    /// redb store, the update fanout, the ask sequence and the two host
    /// actions that need the workspace itself.
    pub(crate) slack_ports: Arc<crate::slack::SlackPorts>,
    /// Browser hand-offs parked for the person at a client, keyed by their id
    /// and carrying the session that asked. The owner is stored beside each so
    /// an answer is only ever applied by the session it was addressed to; the
    /// blocked `browser_hand_off` handler awaits the sender, with no timeout,
    /// for as long as the person takes.
    pub(crate) browser_handoffs: Arc<Mutex<HashMap<uuid::Uuid, ParkedBrowserHandOff>>>,
    /// The per-seat terminals, created lazily on first use and living as long
    /// as the seat: `/new`, `/resume` and a handoff leave the PTY, its shell
    /// and its scrollback untouched; a release ends the seat and its
    /// terminal.
    pub(crate) terminals: Mutex<HashMap<SessionSlot, Arc<crate::terminal::TerminalEntry>>>,
    /// Per-seat close epochs and in-flight spawn counts. A spawn records
    /// itself under the `terminals` lock together with the epoch it captured
    /// and refuses its insert if a close bumped the epoch while it ran. The
    /// entry exists only while a spawn is in flight: the spawn's ticket
    /// removes it when the last spawn leaves, and a close never inserts one.
    pub(crate) terminal_close_epochs:
        Mutex<HashMap<SessionSlot, crate::terminal::TerminalCloseEpoch>>,
    /// Per-seat async action gates: a terminal tool action holds its seat's
    /// gate across its held-check and the screen or PTY work that follows,
    /// so a park cannot land between an action's check and its act. Exit and
    /// Quiet poll loops run ungated; the Pattern poll loop and `wait_pattern`
    /// hold it around the refusal check paired with each screen read, never
    /// across the poll await; the deadline-expiry refusal checks run without
    /// the gate and return no screen read, and a deadline reached before or
    /// while the gate is held returns `false` or the held error rather than a
    /// late match. `wait`'s final check-and-read is gated (the timeout answer
    /// returns no screen text and cursor 0 if its gate wait expires) and gate
    /// waits are bounded by the wait deadline; `hand_off` holds it across
    /// registration only. The entry is kept while any holder or waiter owns
    /// the gate's Arc and pruned when the last owner's guard drops, or by
    /// `close_terminal` once no terminal remains and only the map holds it.
    pub(crate) terminal_gates: Arc<Mutex<HashMap<SessionSlot, Arc<tokio::sync::Mutex<()>>>>>,
    /// Terminal hand-offs: the parked asks for the person at a client, keyed
    /// by their id and carrying the session that asked (the blocked
    /// `terminal__hand_off` handler awaits the sender with no timeout for as
    /// long as the person takes), plus the per-session clearing marks that
    /// keep a seat held between a park leaving and its clear and wake
    /// finishing.
    pub(crate) terminal_handoffs: Arc<Mutex<crate::terminal::TerminalHandOffs>>,
    /// The id the next terminal takes. **One per seat today**, but the wire
    /// carries an id so a second terminal per seat is additive rather than a
    /// protocol change.
    pub(crate) next_terminal_id: std::sync::atomic::AtomicU16,
    /// Configuration writes held for the reader's approval, keyed by the
    /// write's id and carrying the session that asked. Its own registry for
    /// the same reason the draft's is: a held write exists on a seat with no
    /// domain, and nothing reaches `forge.toml` until the blocked handler's
    /// oneshot is answered.
    pub(crate) settings_writes:
        Arc<Mutex<HashMap<uuid::Uuid, crate::settings_ask::ParkedSettingsWrite>>>,
    /// How many asks have ever arrived for a seat. **The ask's identity on the
    /// wire**: one ask replacing another reads as a different ask, and
    /// answering one of several leaves the number where it was.
    pending_seq: Arc<Mutex<HashMap<SessionSlot, u64>>>,
    /// Per-project in-flight guard for the orchestrator Connected
    /// hook's catalog scan. Inserted synchronously when
    /// `respawn_threads_for_orchestrator` starts; removed when
    /// the async scan completes and dispatches its SpawnThread
    /// commands. A concurrent second Connected (e.g. a fast /new
    /// reconnect) checking this set sees the entry and skips its own
    /// respawn, preventing duplicate thread sets while the scan
    /// is in flight. The existing `live_threads.is_empty()` gate
    /// covers the post-dispatch case.
    respawn_in_flight: Mutex<std::collections::HashSet<ProjectKey>>,
    /// Test-only intercept buffer for app-level Commands. When
    /// `Some`, `dispatch` captures the command into the buffer
    /// instead of routing it to the spawn::* handler - used by
    /// respawn tests to assert what would have been
    /// dispatched without spinning up real subprocesses. Always
    /// `None` in production (no enable hook outside test cfg).
    #[cfg(any(test, feature = "testing"))]
    command_intercept: Mutex<Option<Vec<Command>>>,
    /// Test-only project overlay. Entries appended via
    /// `seed_test_project` are searched first in
    /// `find_project_view_by_name` so tests can drive the
    /// Connected-hook respawn trigger without writing a
    /// real `forge.toml`. Empty in production.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) test_extra_projects: Mutex<Vec<LoadedProject>>,
    /// Test-only stand-in for the CLI's per-user preferences document, so
    /// a view fixture reads an ignore preference without the machine's
    /// real `$HOME/.claude.json`. `None` means no fixture seeded one, and
    /// the read goes to the file.
    #[cfg(any(test, feature = "testing"))]
    test_user_preferences: Mutex<Option<serde_json::Value>>,
    /// Test-only stand-in for a seat's live `claude` pid, so a fixture seat's
    /// held loop walks a real process tree with no CLI behind it. A seat with
    /// no entry reads the pid off its own handle, as production does.
    #[cfg(any(test, feature = "testing"))]
    test_claude_pid: Mutex<std::collections::HashMap<SessionSlot, u32>>,
    /// Test-only gate every stale read waits on before it scans, so a fixture
    /// can hold a read in flight and see what a hold answers first. `None`
    /// means reads run as they do in production.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) test_scan_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
}

/// Pool entry wrapping the live `Arc<AgentHandle>`, the account key
/// the subprocess is bound to, the permission mode that spawn resolved
/// for its project, and the session registration a respawn re-sends.
pub(crate) struct PooledAgent {
    pub handle: Arc<AgentHandle>,
    /// The account the subprocess is bound to, resolved at spawn and
    /// refreshed when a respawn re-evaluates the account.
    pub account: AccountKey,
    /// The permission mode this session spawned with, from its
    /// project; `None` when the spawn resolved to no project and the
    /// launcher default applied. The dispatch path reads it to stamp
    /// the same mode onto `/new` and `/resume` re-spawns.
    pub permission_mode: Option<forge_primitives::permission::PermissionMode>,
    /// The session's registration, captured at spawn; a `/new` or
    /// `/resume` respawn re-registers it so the fresh child gets a
    /// fresh binding and env set.
    pub registration: Option<forge_gateway::binding::Registration>,
    /// The id the child currently runs under, as its spawn resolved it
    /// and as `Connected` refreshed it. The slot is the pool's key; this
    /// is the occupant the CLI knows, and what a caller holding only the
    /// slot needs for a CLI argument or a transcript path.
    pub session_id: String,
}

/// Why `insert_live_thread_if_label_absent` refused an insert. Decided
/// under the same lock acquisition as the insert, so the refusal and
/// the pool state can never disagree.
#[derive(Debug)]
pub enum LiveThreadRefusal {
    /// A `Spawning` or `Running` thread already holds the label.
    LabelLive(SessionSlot),
    /// The label's previous despawn is still cleaning up: its worktree is
    /// mid-removal, so a thread admitted onto the label now would be handed
    /// the very directory the removal is about to delete.
    CleanupPending,
    /// The project's thread cap is reached: `live` threads are up
    /// against a cap of `cap`.
    AtCap { live: usize, cap: usize },
}

/// One label's in-flight despawn cleanup, released when it drops.
///
/// Held from the despawn's mark (taken before its teardown) until the
/// cleanup finishes, so a spawn for the same label is refused rather than
/// handed a worktree that the removal is deleting. `Drop` rather than a
/// plain clear at the end: a cleanup that unwinds mid-removal must not
/// leave the label unspawnable for the rest of the run.
pub(crate) struct DespawnCleanupPending {
    workspace: Arc<Workspace>,
    project_key: ProjectKey,
    label: String,
    /// The token of this mark, so the drop clears only its own reservation.
    token: u64,
}

impl Drop for DespawnCleanupPending {
    fn drop(&mut self) {
        let key = (self.project_key.clone(), self.label.clone());
        let mut cleanups = self.workspace.despawn_cleanups.lock();
        let Some(tokens) = cleanups.get_mut(&key) else { return };
        tokens.remove(&self.token);
        if tokens.is_empty() {
            cleanups.remove(&key);
        }
    }
}

/// The session a thread label resumes onto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResumeTarget {
    /// A prior session for the label, named by id.
    Found {
        session_id: String,
        /// The matched tag row predates the `project` field, so the
        /// adopting project must stamp it: the migration window is one
        /// adoption, not one per project forever.
        restamp: bool,
    },
    /// The label has no prior session to resume.
    None,
    /// The label's row names a session that never wrote a transcript (the
    /// thread died before connecting, or never ran a turn): there is
    /// nothing to resume, and a resume must not fall through to the tag
    /// scan for some other session. `transcript_path` is the file the
    /// check looked for, or `None` when `session_transcript_path` rejects
    /// the id.
    NoTranscript { session_id: String, transcript_path: Option<std::path::PathBuf> },
}

/// Kick off the catalog scan on the tokio runtime. Idempotent via
/// `started`; a caller with no runtime gets a warn and an
/// immediately-ready flag with an empty catalog rather than a scan
/// nobody can await. A monitor on the scan task publishes readiness
/// even if the scan dies, so a reader never waits on a readiness that
/// will never come.
fn spawn_background_catalog_scan(
    catalog: &Arc<Mutex<HashMap<ProjectKey, Vec<SDKSessionInfo>>>>,
    db: &Arc<Mutex<Option<crate::store::Db>>>,
    config_dir: &Path,
    update_tx: &UpdateFanout,
    loaded: &Arc<std::sync::atomic::AtomicBool>,
    started: &std::sync::atomic::AtomicBool,
) {
    if started.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let run = run_background_catalog_scan(
        Arc::clone(catalog),
        Arc::clone(db),
        config_dir.to_path_buf(),
        update_tx.clone(),
        Arc::clone(loaded),
    );
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let task = handle.spawn(run);
        let loaded = Arc::clone(loaded);
        handle.spawn(async move {
            if let Err(error) = task.await {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    %error,
                    "catalog scan task died; publishing readiness so a reader sees an empty catalog rather than waiting",
                );
                loaded.store(true, std::sync::atomic::Ordering::Release);
            }
        });
    } else {
        tracing::warn!(
            target: "forge_workspace::workspace",
            config_dir = %config_dir.display(),
            "no tokio runtime at construction; the catalog scan is skipped and the catalog starts empty",
        );
        loaded.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// One service-status probe call, boxed so the task that runs it is not
/// generic over the future's type.
type ServiceStatusProbe =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<ServiceIssue>> + Send>>;

/// How the service-status probe gets its answer. `Workspace::new` passes the
/// real fetch; a test passes a script, so the boot path is drivable without
/// reaching the statuspage.
type ServiceStatusProber = Box<dyn Fn() -> ServiceStatusProbe + Send + Sync>;

/// The real probe: the public statuspage summary.
fn real_service_status_prober() -> ServiceStatusProber {
    Box::new(|| Box::pin(forge_agent::cloud::service_status::fetch_service_status()))
}

/// One pricing fetch, boxed so `refresh_pricing` is not generic over the
/// future's type.
pub type PricingFetch = std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>;

/// How the pricing refill gets its table. `Workspace::new` passes the real
/// litellm fetch; a test constructor passes a script, so the refill's
/// fetch-to-rescan path is drivable without the network.
pub type PricingFetcher = std::sync::Arc<dyn Fn() -> PricingFetch + Send + Sync>;

/// The real fetch: the litellm pricing file.
fn real_pricing_fetcher() -> PricingFetcher {
    std::sync::Arc::new(|| Box::pin(forge_env::token_usage::pricing::fetch_litellm()))
}

/// The fetch a test workspace gets: nothing to fetch, so a kicked refill
/// has nothing to reach - the same no-network promise `new_for_test`
/// already makes for its boot probes.
#[cfg(any(test, feature = "testing"))]
fn inert_pricing_fetcher() -> PricingFetcher {
    std::sync::Arc::new(|| Box::pin(async { None }))
}

/// The fetch a constructor that names none gets.
#[cfg(any(test, feature = "testing"))]
fn default_pricing_fetcher() -> PricingFetcher {
    inert_pricing_fetcher()
}

/// The fetch a constructor that names none gets.
#[cfg(not(any(test, feature = "testing")))]
fn default_pricing_fetcher() -> PricingFetcher {
    real_pricing_fetcher()
}

/// Kick off the statuspage probe on the tokio runtime: one fetch, then the
/// answer is held. A caller with no runtime gets a warn and holds no status
/// rather than a task nobody would run.
fn spawn_background_service_status_probe(
    started: &std::sync::atomic::AtomicBool,
    service_status: &Arc<Mutex<Option<ServiceIssue>>>,
    update_tx: &UpdateFanout,
    prober: ServiceStatusProber,
) {
    if started.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    // Without this line a probe that stops running is invisible: the only
    // other record is the warning for a missing runtime, which is a
    // different failure.
    tracing::info!(
        target: "forge_workspace::workspace",
        event_name = "service_status_probe_started",
        "the statuspage probe is running",
    );
    let run = run_service_status_probe(Arc::clone(service_status), update_tx.clone(), prober);
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(run);
    } else {
        tracing::warn!(
            target: "forge_workspace::workspace",
            event_name = "service_status_probe_skipped",
            "no tokio runtime at construction; the statuspage is not probed and no view reads a service status this run",
        );
    }
}

/// The statuspage probe, off the boot path. Its answer is held before it is
/// announced, so a view that attaches afterwards reads it rather than having
/// missed the one update that carried it.
async fn run_service_status_probe(
    service_status: Arc<Mutex<Option<ServiceIssue>>>,
    update_tx: UpdateFanout,
    prober: ServiceStatusProber,
) {
    let Some(issue) = prober().await else {
        return;
    };
    let update =
        SessionUpdate::ServiceStatus { severity: issue.severity, message: issue.message.clone() };
    *service_status.lock() = Some(issue);
    let _ = update_tx.send(update);
}

/// The boot catalog scan, off the boot path. Reads the workspace's own
/// `config_dir` (canonicalized, so the redb tag-cache keys are the same
/// ones any other scan writes even when the config dir path carries a
/// symlink component) with the redb tag cache - only bytes appended
/// since the last scan are read end to end - swaps the grouped catalog
/// in one lock, prunes cache rows of transcripts that no longer exist,
/// and only then publishes readiness and `SessionUpdate::CatalogLoaded`.
async fn run_background_catalog_scan(
    catalog: Arc<Mutex<HashMap<ProjectKey, Vec<SDKSessionInfo>>>>,
    db: Arc<Mutex<Option<crate::store::Db>>>,
    config_dir: PathBuf,
    update_tx: UpdateFanout,
    loaded: Arc<std::sync::atomic::AtomicBool>,
) {
    // The tag cache is one key space with any other scan of this config
    // dir. Without a projects tree the scan still runs and finds an
    // empty catalog.
    let scan_root = catalog_scan_root(&config_dir)
        .unwrap_or_else(|| std::fs::canonicalize(&config_dir).unwrap_or(config_dir.clone()));
    let tag_cache = std::sync::Arc::new(load_session_tag_cache(db.lock().as_ref()));
    let catalog_entries = forge_userdata::catalog::scan::list_sessions(
        &scan_root,
        None, // every project in the catalog
        None, // no limit
        0,
        forge_userdata::catalog::scan::Threads::Hidden,
        Some(&tag_cache),
    )
    .await;
    persist_session_tag_cache(db.lock().as_ref(), &tag_cache);

    // Group sessions by project key derived from each session's cwd.
    // Sessions without a cwd are skipped - they can't be associated
    // with a project view.
    let mut grouped: HashMap<ProjectKey, Vec<SDKSessionInfo>> = HashMap::new();
    for entry in catalog_entries {
        if let Some(cwd) = entry.cwd.as_deref() {
            let key = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
                Some(cwd),
            ));
            grouped.entry(key).or_default().push(entry);
        }
    }
    // The catalog scan returns entries sorted by `last_modified`
    // descending; the per-project Vec inherits that ordering thanks
    // to push order being preserved.
    //
    // Sessions recorded live while the scan ran sit in the catalog
    // already (record_connected_session) and their transcripts may not
    // be on disk yet, so the disk-built map absorbs them rather than
    // replacing them.
    {
        let mut current = catalog.lock();
        for (key, entries) in current.drain() {
            let slot = grouped.entry(key).or_default();
            // The recorded list is newest-first; inserting each at the
            // head in reverse lands the newest back on top.
            for entry in entries.into_iter().rev() {
                if !slot.iter().any(|s| s.session_id == entry.session_id) {
                    slot.insert(0, entry);
                }
            }
        }
        *current = grouped;
    }

    if let Some(db) = db.lock().as_ref() {
        match crate::store::session_tags::prune_missing(db) {
            Ok(0) => {}
            Ok(count) => tracing::info!(
                target: "forge_workspace::workspace",
                count,
                "pruned session tag rows whose transcripts no longer exist",
            ),
            Err(error) => tracing::warn!(
                target: "forge_workspace::workspace",
                %error,
                "pruning stale session tag rows failed; the table keeps rows of deleted transcripts",
            ),
        }
    }

    loaded.store(true, std::sync::atomic::Ordering::Release);
    let _ = update_tx.send(SessionUpdate::CatalogLoaded);
}

/// The previous run's tag scans, or an empty cache when there is no
/// store: a missing cache costs a full re-scan, never a wrong answer.
fn load_session_tag_cache(
    db: Option<&crate::store::Db>,
) -> forge_userdata::catalog::scan::SessionTagCache {
    let prior = db
        .map(|db| {
            crate::store::session_tags::load_all(db).unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    %error,
                    "loading the session tag cache failed; every transcript will be re-scanned",
                );
                std::collections::HashMap::new()
            })
        })
        .unwrap_or_default();
    forge_userdata::catalog::scan::SessionTagCache::new(prior)
}

fn persist_session_tag_cache(
    db: Option<&crate::store::Db>,
    cache: &forge_userdata::catalog::scan::SessionTagCache,
) {
    let updates = cache.updates();
    if let Some(db) = db
        && let Err(error) = crate::store::session_tags::store_all(db, &updates)
    {
        tracing::warn!(
            target: "forge_workspace::workspace",
            %error,
            "storing the session tag cache failed; the next boot re-scans what it covered",
        );
    }
}

/// This config dir's redb store: `<app_support>/stores/<stable-key>.redb`.
///
/// **The key is stable across Rust releases** ([`forge_sdk::config_dir_store_key`]),
/// unlike the lock's `config_dir_hash`: a nightly bump must not open a new
/// empty store and orphan every row.
fn store_path(app_support: &Path, config_dir: &Path) -> PathBuf {
    crate::store::path_for(app_support, config_dir)
}

/// The store's path for a log line, or a name saying it could not be
/// resolved. The boot knows the config dir; the `Db` handle does not carry
/// a path, and one log dir serves every config dir on the machine.
fn store_location(app_support: Option<&Path>, config_dir: &Path) -> String {
    app_support.map_or_else(
        || "<app-support unknown>".to_owned(),
        |base| store_path(base, config_dir).display().to_string(),
    )
}

/// Compact after a retired-table drop and record the reclaim. A failed
/// compaction leaves the marker awaiting it, so the next boot retries; a
/// failure to record a successful compaction leaves the same marker, and
/// the next boot runs the compaction again, which relocates nothing once
/// there is nothing left to move (redb still walks the top index pages and
/// commits its bookkeeping transactions).
fn compact_retired_tables(
    db: &mut crate::store::Db,
    store: &str,
    migration: &str,
    mark: fn(&crate::store::Db) -> anyhow::Result<()>,
) {
    match db.compact() {
        Ok(_) => {
            if let Err(error) = mark(db) {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    event_name = "retired_tables_compact_failed",
                    store = %store,
                    migration = %migration,
                    %error,
                    "the store was compacted but the reclaim could not be recorded; the next \
                     boot compacts again",
                );
            }
        }
        Err(error) => tracing::warn!(
            target: "forge_workspace::workspace",
            event_name = "retired_tables_compact_failed",
            store = %store,
            migration = %migration,
            %error,
            "compacting the store after dropping the retired tables failed; the next boot \
             retries",
        ),
    }
}

/// Bump one seat's ask counter. **The number is the ask's identity on the
/// wire**, so the workspace's own registries and a subsystem's `AskSink`
/// share this one implementation - a second copy would be a second identity.
pub(crate) fn note_ask_in(seq: &parking_lot::Mutex<HashMap<SessionSlot, u64>>, slot: &SessionSlot) {
    let mut held = seq.lock();
    let next = held.entry(slot.clone()).or_insert(0);
    *next = next.saturating_add(1);
}

/// Whether this path is the home directory's `.claude`, the default config
/// dir.
///
/// The pre-split machine-wide store is the default config dir's state, so
/// only that config dir may adopt it. A scratch or second config dir booting
/// first must not take it; such a dir leaves the legacy file in place.
fn is_default_config_dir(config_dir: &Path) -> bool {
    let Some(home) = dirs::home_dir() else { return false };
    let default = home.join(".claude");
    match (config_dir.canonicalize(), default.canonicalize()) {
        (Ok(ours), Ok(theirs)) => ours == theirs,
        _ => config_dir == default,
    }
}

/// What a boot should do with the pre-split store.
enum Adoption {
    /// Nothing is stranded: there is no legacy file, this config dir already
    /// has its own store, or the legacy file belongs to another config dir.
    Settled,
    /// The legacy file is this default config dir's state and could not be
    /// moved this boot. Opening a fresh store would hide the file for good -
    /// the next boot sees a target and never looks again - so this run goes
    /// memory-only and the next boot retries.
    Deferred,
}

/// Adopt the pre-split machine-wide store into this config dir's own, once.
///
/// **Only the default config dir adopts** (see [`is_default_config_dir`]),
/// and the file is probe-opened first: a store another forge still holds is
/// left where it is rather than renamed behind its back.
fn adopt_legacy_store(app_support: &Path, config_dir: &Path, path: &Path) -> Adoption {
    let legacy = app_support.join("db.redb");
    if path.exists() || !legacy.is_file() {
        return Adoption::Settled;
    }
    if !is_default_config_dir(config_dir) {
        tracing::info!(
            target: "forge_workspace::workspace",
            event_name = "store_legacy_left_in_place",
            legacy = %legacy.display(),
            config_dir = %config_dir.display(),
            "the machine-wide store belongs to the home config dir, so it is left there; a \
             custom-only install can move it under stores/ by hand to keep its rows",
        );
        return Adoption::Settled;
    }
    adopt_legacy_store_from(&legacy, path)
}

/// The adoption itself, with the default-dir verdict already decided.
fn adopt_legacy_store_from(legacy: &Path, path: &Path) -> Adoption {
    match crate::store::Db::open(legacy) {
        // The probe takes the file's own lock and drops it again, so a store
        // another process holds is refused here rather than moved under it.
        Ok(probe) => drop(probe),
        Err(error) => {
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "store_legacy_in_use",
                %error,
                legacy = %legacy.display(),
                "the machine-wide store is held by another process; this run has no durable \
                 state and the next boot retries the adoption",
            );
            return Adoption::Deferred;
        }
    }
    match std::fs::rename(legacy, path) {
        Ok(()) => {
            tracing::info!(
                target: "forge_workspace::workspace",
                event_name = "store_legacy_adopted",
                from = %legacy.display(),
                to = %path.display(),
                "the machine-wide store is adopted by the default config dir",
            );
            Adoption::Settled
        }
        Err(error) => {
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "store_legacy_adopt_failed",
                %error,
                from = %legacy.display(),
                to = %path.display(),
                "the machine-wide store could not be adopted; this run has no durable state and \
                 the next boot retries",
            );
            Adoption::Deferred
        }
    }
}

/// Open this config dir's redb store, creating the directories first.
/// Returns `None` (with a warn) when they can't be created or the DB can't
/// open - forge then runs without durable crons, subscriptions, tasks or
/// dynamic threads this session (hard rule #14: no cwd fallback).
///
/// **The store is keyed by the config dir, as the lock is.** A machine-wide
/// `<app_support>/db.redb` from before the split is adopted once, by the
/// default config dir; a second config dir starts empty, which is the
/// isolation this keying exists for.
fn open_db(app_support: &Path, config_dir: &Path) -> Option<crate::store::Db> {
    // **One key space.** `config_dir_store_key` falls back to the raw path
    // when it cannot canonicalise, so a dir that fails once and resolves
    // later would open a second, empty store. The boot has already created
    // the config dir; a path that still cannot canonicalise gets no durable
    // state rather than a key that may move.
    let Ok(canonical) = config_dir.canonicalize() else {
        tracing::warn!(
            target: "forge_workspace::workspace",
            event_name = "store_dir_unresolved",
            config_dir = %config_dir.display(),
            "the config dir cannot be canonicalised, so its store key would not be stable; \
             durable crons, subscriptions, tasks and dynamic threads will not persist",
        );
        return None;
    };
    let path = store_path(app_support, &canonical);
    let stores = path.parent()?;
    if let Err(error) = std::fs::create_dir_all(stores) {
        tracing::warn!(
            target: "forge_workspace::workspace",
            event_name = "store_dir_create_failed",
            %error,
            path = %stores.display(),
            "creating the app-support stores dir failed; durable crons, subscriptions, tasks and dynamic threads will not persist",
        );
        return None;
    }
    if let Adoption::Deferred = adopt_legacy_store(app_support, config_dir, &path) {
        return None;
    }
    match crate::store::Db::open(&path) {
        Ok(db) => Some(db),
        Err(error) => {
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "store_open_failed",
                %error,
                path = %path.display(),
                "opening the redb store failed; durable crons, subscriptions, tasks and dynamic threads will not persist",
            );
            None
        }
    }
}

/// The configured projects as the store's migrations key them: the
/// catalog key a dynamic thread row carries (a store from before the
/// `lead` to `orchestrator` seat rename), plus the org and name a
/// `sessions` row is keyed by.
fn project_identities(config: &LoadedConfig) -> Vec<crate::store::sessions::ProjectIdentity> {
    config
        .projects
        .iter()
        .map(|project| crate::store::sessions::ProjectIdentity {
            key: project.project_key.clone(),
            org: project.org.clone(),
            name: project.name.clone(),
        })
        .collect()
}

/// The gateway's per-org walk order. Orgs are load-validated to share one
/// pin, so the first project of an org states it.
fn org_pins(config: &LoadedConfig) -> HashMap<String, forge_gateway::selection::OrgPin> {
    let mut pins: HashMap<String, forge_gateway::selection::OrgPin> = HashMap::new();
    for project in &config.projects {
        let pin =
            pins.entry(project.org.clone()).or_insert_with(|| forge_gateway::selection::OrgPin {
                accounts: project.accounts.clone(),
                fallback_accounts: project.fallback_accounts.clone(),
            });
        debug_assert_eq!(pin.accounts, project.accounts, "org pin drifted");
        debug_assert_eq!(pin.fallback_accounts, project.fallback_accounts, "org pin drifted");
    }
    pins
}

/// The scan root for one config dir: the canonical parent of its
/// resolved `projects` dir, or the canonical config dir itself when
/// the resolved tree is not named `projects` (the walk descends into
/// `<root>/projects`, so the target's parent would miss it). `None`
/// when there is no projects tree.
fn catalog_scan_root(config_dir: &std::path::Path) -> Option<PathBuf> {
    let projects = match std::fs::canonicalize(config_dir.join("projects")) {
        Ok(projects) => projects,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::debug!(
                target: "forge_workspace::workspace",
                config_dir = %config_dir.display(),
                "no projects tree; the catalog scan finds nothing here",
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(
                target: "forge_workspace::workspace",
                config_dir = %config_dir.display(),
                %error,
                "cannot resolve this config dir's projects tree; its sessions are invisible to the scan",
            );
            return None;
        }
    };
    if projects.file_name().is_some_and(|name| name.to_str() == Some("projects")) {
        Some(projects.parent().map_or_else(|| config_dir.to_path_buf(), PathBuf::from))
    } else {
        Some(std::fs::canonicalize(config_dir).unwrap_or_else(|_| config_dir.to_path_buf()))
    }
}

/// A forge command's answer: what the reader is told, and how loudly.
///
/// **Returned rather than emitted where the command is handled**, because the
/// answer has to land AFTER the words that asked for it: the dispatcher echoes
/// those once the command has landed, and a notice sent from the handler
/// arrived first, which every client that draws the stream in order put above
/// the prompt it answers.
type ForgeAnswer = (NoticeSeverity, String);

/// The line a forge name invoked wrongly is answered with.
///
/// Answered rather than acted on, and never left to fall through as a prompt:
/// a mistyped command reaching the model reads as a question.
fn forge_misuse(usage: &str) -> ForgeAnswer {
    (NoticeSeverity::Error, usage.to_owned())
}

/// Record the surface a spawn hands its child.
///
/// The child fetches this list once and keeps it for its life, so this line
/// is the only statement of what it was given; the boot init frame's own
/// answer is recorded beside it.
fn record_session_tool_surface(slot: &SessionSlot, orchestrator: bool, names: &[&str]) {
    tracing::debug!(
        target: "forge_workspace::mcp",
        event_name = "session_tool_surface",
        slot = %slot.display(),
        orchestrator,
        count = names.len(),
        tools = %names.join(","),
        "the forge tool surface handed to this spawn",
    );
}

#[cfg(test)]
mod record_session_tool_surface_tests;

/// The transport's seam onto the workspace's per-seat ring.
///
/// The transport owns the conversation budget and decides when a seat's held
/// copy goes; the ring lives in the fan-out the workspace owns. This struct
/// carries the fan-out's handle across that boundary so the eviction drops
/// both halves of one seat's retained memory.
struct WorkspaceRingEvictor {
    update_tx: UpdateFanout,
}

impl crate::ConversationEvictor for WorkspaceRingEvictor {
    fn evict_ring(&self, slot: &forge_primitives::SessionSlot) {
        self.update_tx.evict_ring(slot);
    }

    fn total_ring_bytes(&self) -> usize {
        self.update_tx.total_ring_bytes()
    }

    fn ring_bytes(&self, slot: &forge_primitives::SessionSlot) -> usize {
        self.update_tx.ring_bytes(slot)
    }

    fn epoch_opened_with_rows(&self, slot: &forge_primitives::SessionSlot) -> bool {
        self.update_tx.epoch_opened_with_rows(slot)
    }
}

/// One boot line when the built-in engine's binary is nowhere on the
/// server's `PATH` and some seat can still resolve it.
///
/// A seat resolves the built-in when its project's resolved engine is
/// `forge`: neither the project's own `engine` key nor its org's names
/// `cli`, and a key that says `forge` counts. An org's key covers every
/// project that does not override it. A stored thread row recording
/// `forge` for a project the config still declares resolves it too; a row
/// for a project no longer in the config cannot launch and is not counted.
/// Those seats' spawns all fail on such a machine, and the first spawn's
/// error is a poor place to learn it. The check reuses the PATH scan helper
/// in `forge_env::path_lookup`, so a non-executable file does not suppress the
/// warning; the spawn's own error stays the authority on whether the
/// binary runs.
fn warn_if_built_in_engine_binary_is_absent(workspace: &Workspace) {
    let path = std::env::var_os("PATH");
    warn_engine_binary_absent(workspace, path.as_deref());
}

/// [`warn_if_built_in_engine_binary_is_absent`] with the PATH injected, so
/// a test can present a directory with and without the binary.
fn warn_engine_binary_absent(workspace: &Workspace, path: Option<&std::ffi::OsStr>) {
    let binary = forge_agent::client::FORGE_ENGINE_BINARY;
    let seats = workspace.seats_resolving_forge();
    if seats.is_empty() {
        return;
    }
    let path = path.map(|path| path.to_string_lossy());
    if crate::env::path_lookup::binary_on_path(binary, path.as_deref()) {
        return;
    }
    tracing::warn!(
        target: "forge_workspace::workspace",
        event_name = "engine_binary_absent",
        binary = %binary,
        path = %path.as_deref().unwrap_or_default(),
        resolving = %seats.join(", "),
        "the built-in engine's binary is not on the server's PATH; every spawn that resolves \
         forge will fail until it is installed, a listed project is set to engine 'cli', or a \
         listed thread is resumed with engine 'cli' or despawned",
    );
}

/// The seats a config and its stored rows say can resolve the built-in
/// `forge` engine, named for the boot warning. A project whose config
/// resolves forge is named once, and each of its forge-recording thread
/// rows is named by label as well: a row outranks the project's key, so
/// setting the key to `cli` does not move that thread. An orphaned row's
/// project is not counted, because no launch can resolve it before the row
/// is cleared. A row read that fails is logged rather than dropped, and the
/// project entries still stand.
fn seats_resolving_forge_from(
    config: &crate::config::LoadedConfig,
    rows: anyhow::Result<Vec<crate::store::sessions::SessionRecord>>,
) -> Vec<String> {
    use forge_agent::client::Engine;
    let mut seats: Vec<String> = Vec::new();
    for project in config.projects.iter().filter(|project| project.engine.engine == Engine::Forge) {
        seats.push(format!("{}/{}", project.org, project.name));
    }
    match rows {
        Ok(rows) => {
            for row in rows {
                let configured = config
                    .projects
                    .iter()
                    .any(|project| project.org == row.org && project.name == row.project);
                if configured && row.engine == Some(Engine::Forge) {
                    let seat =
                        format!("{}/{}/{} (a stored thread row)", row.org, row.project, row.label);
                    if !seats.contains(&seat) {
                        seats.push(seat);
                    }
                }
            }
        }
        Err(error) => tracing::warn!(
            target: "forge_workspace::workspace",
            event_name = "engine_seats_unreadable",
            %error,
            "reading stored thread rows for the engine check failed; the boot warning counts \
             configured projects only",
        ),
    }
    seats
}

// How many times [`Workspace::off_runtime_worker`] took the MultiThread
// `block_in_place` branch on this thread, so the worker and blocking-pool
// tests can prove the branch was taken on the running thread. On a runtime
// worker, `block_in_place` yields queued tasks to another thread and runs the
// work here; on a blocking-pool thread the same branch runs inline, so
// nothing moves threads in that case. Per-thread so both closures read their
// own thread's count. Test-only.
#[cfg(test)]
thread_local! {
    static OFF_RUNTIME_WORKER_BLOCK_IN_PLACE: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Read this thread's [`OFF_RUNTIME_WORKER_BLOCK_IN_PLACE`] count. Test-only.
#[cfg(test)]
fn off_runtime_worker_block_in_place_count() -> usize {
    OFF_RUNTIME_WORKER_BLOCK_IN_PLACE.with(std::cell::Cell::get)
}

// How many times [`Workspace::stamp_respawn_overrides`] passed the owner
// fence and made its remembered-documents-root write on this thread, so the
// rollback tests can prove the failing dispatch stamped before rolling back.
// Per-thread so a synchronous dispatch reads its own thread's count.
// Test-only.
#[cfg(test)]
thread_local! {
    static STAMP_RESPAWN_OVERRIDES_WRITES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Read this thread's [`STAMP_RESPAWN_OVERRIDES_WRITES`] count. Test-only.
#[cfg(test)]
pub(crate) fn stamp_respawn_overrides_write_count() -> usize {
    STAMP_RESPAWN_OVERRIDES_WRITES.with(std::cell::Cell::get)
}

impl Workspace {
    /// The seats whose launch can resolve the built-in `forge` engine, from
    /// the live config and store. The boot's PATH warning is owed only when
    /// this is non-empty.
    fn seats_resolving_forge(&self) -> Vec<String> {
        let config = self.config_arc();
        let rows = match self.db.lock().as_ref() {
            Some(db) => crate::store::sessions::list_all(db),
            None => Ok(Vec::new()),
        };
        seats_resolving_forge_from(&config, rows)
    }

    /// Builds a Workspace, kicks off the background catalog scan and
    /// loads `<config_dir>/forge.toml`. Errors if
    /// `forge.toml` is missing or malformed (e.g. no `[[orgs]]` entries, no
    /// `[[orgs.projects]]` entries, unknown account references). No
    /// Agents are spawned on success. The session catalog starts empty
    /// and fills when the scan lands - see [`Workspace::start_catalog_scan`].
    pub fn new(config_dir: PathBuf) -> Result<Self, WorkspaceError> {
        let workspace = Self::new_impl(
            config_dir,
            None,
            true,
            Some(real_service_status_prober()),
            Some(real_pricing_fetcher()),
        )?;
        warn_if_built_in_engine_binary_is_absent(&workspace);
        Ok(workspace)
    }

    /// Like [`Workspace::new`] but puts forge's whole app-support base -
    /// the redb store and the single-instance lock - under a tempdir
    /// inside `config_dir` rather than the real machine
    /// `app_support_dir`, so tests never touch the user's durable store
    /// or contend for their live lock. The catalog scan does NOT
    /// auto-start; tests opt in via [`Workspace::start_catalog_scan`]
    /// so the catalog stays empty until a fixture asks for it. The
    /// statuspage probe does not start either: a test workspace reaches
    /// no network.
    #[cfg(any(test, feature = "testing"))]
    pub fn new_for_test(config_dir: PathBuf) -> Result<Self, WorkspaceError> {
        Self::new_for_test_impl(config_dir, None)
    }

    /// [`Workspace::new_for_test`] with the pricing refill driven by
    /// `fetcher` rather than by the inert default, so the refill's
    /// fetch-to-rescan path is exercisable without the network.
    #[cfg(any(test, feature = "testing"))]
    pub fn new_for_test_with_pricing_fetcher(
        config_dir: PathBuf,
        fetcher: PricingFetcher,
    ) -> Result<Self, WorkspaceError> {
        Self::new_for_test_impl(config_dir, Some(fetcher))
    }

    #[cfg(any(test, feature = "testing"))]
    fn new_for_test_impl(
        config_dir: PathBuf,
        pricing_fetcher: Option<PricingFetcher>,
    ) -> Result<Self, WorkspaceError> {
        let app_support = config_dir.join("app-support");
        let workspace =
            Self::new_impl(config_dir, Some(app_support), false, None, pricing_fetcher)?;
        // Tests never start the listener; the boot gate reads open so
        // spawn paths are exercisable, and the I2 test flips it back to
        // closed explicitly when it needs the refusal.
        workspace.gateway_ready.store(true, std::sync::atomic::Ordering::Release);
        Ok(workspace)
    }

    /// Run the catalog scan in the background and signal readiness
    /// when it lands. `[`Workspace::new`] calls this during
    /// construction; tests built on `new_for_test` opt in explicitly so
    /// the catalog stays empty until a fixture asks for it. Idempotent -
    /// a second call is a no-op.
    pub fn start_catalog_scan(&self) {
        spawn_background_catalog_scan(
            &self.catalog,
            &self.db,
            &self.config_dir,
            &self.update_tx,
            &self.catalog_loaded,
            &self.catalog_scan_started,
        );
    }

    /// Whether the background catalog scan has populated the catalog.
    /// False from construction until the scan lands; always true when
    /// constructed without a tokio runtime (nothing would run it).
    ///
    /// [`Self::resumable_sessions`] reads it: an orchestrator's list is the catalog's
    /// group once the scan has landed, and the directory's own read until
    /// then, so the two sources are told apart rather than an unscanned
    /// catalog being read as a project with no sessions. Tests also await it
    /// to sequence a fixture against the scan.
    pub fn catalog_ready(&self) -> bool {
        self.catalog_loaded.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The process's subsystem supervisor. Every long-lived background task
    /// registers here, so a death is named and a restart is bounded.
    pub fn supervisor(&self) -> &Arc<forge_supervise::Supervisor> {
        &self.supervisor
    }

    /// Shared constructor body. `app_support` supplies the app-support
    /// base dir; `None` resolves the real machine `app_support_dir` and
    /// degrades to no lock and no durable store on failure (hard rule
    /// #14: no cwd fallback).
    ///
    /// `service_status_prober` is `None` for a workspace built by a test.
    /// The probe fetches over the network at boot and announces the answer
    /// on the core's own stream, so a test workspace that ran it would both
    /// depend on a remote service's health and hand every test a slot-less
    /// update it never emitted.
    fn new_impl(
        config_dir: PathBuf,
        app_support: Option<PathBuf>,
        catalog_scan: bool,
        service_status_prober: Option<ServiceStatusProber>,
        pricing_fetcher: Option<PricingFetcher>,
    ) -> Result<Self, WorkspaceError> {
        let config = load_from_dir(&config_dir)?;

        // Create forge's own config subfolder before anything writes into
        // it (the lock, the cron + state stores all live under it). Hard-
        // fail if it can't be created: forge can persist nothing without a
        // writable config dir, so degrading is pointless.
        crate::config::ensure_forge_data_dir(&config_dir).map_err(|source| {
            WorkspaceError::DataDirUnavailable {
                path: crate::config::forge_data_dir(&config_dir),
                source,
            }
        })?;

        // forge's machine-local app-support base, resolved once: the
        // single-instance lock and the redb store both sit under it.
        // `Some` comes from the test constructor, which points the whole
        // base at a tempdir. `None` degrades to no lock and no durable
        // store rather than falling back to cwd (hard rule #14).
        let (app_support, app_support_error) = match app_support {
            Some(dir) => (Some(dir), None),
            None => match forge_sdk::app_support_dir() {
                Ok(dir) => (Some(dir), None),
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::workspace",
                        %error,
                        "app-support dir unresolved; the single-instance guard is skipped and durable state will not persist",
                    );
                    (None, Some(error.to_string()))
                }
            },
        };

        // Single-instance guard: forge runs one process per config dir.
        // The held File is stored on `Self` for the process lifetime;
        // flock auto-releases on exit/crash. A second forge on the same
        // config dir hard-fails here.
        let single_instance_lock = match app_support.as_deref() {
            Some(base) => match crate::single_instance::acquire(&config_dir, base) {
                Ok(lock) => lock,
                Err(crate::single_instance::AcquireError::AlreadyRunning { pid }) => {
                    return Err(WorkspaceError::AlreadyRunning { pid });
                }
            },
            None => None,
        };
        // The guard fell open (lockfile unopenable or flock unsupported).
        // forge still boots, but the cron store's single-writer assumption
        // no longer holds - surface it loudly rather than leaving it at the
        // module-internal warn `acquire` already logged.
        if single_instance_lock.is_none() {
            tracing::error!(
                target: "forge_workspace::workspace",
                config_dir = %config_dir.display(),
                "single-instance guard unavailable; on-disk state (crons, usage cache, settings) is NOT protected against a second forge on this config dir - check the dir is writable and on a flock-capable filesystem",
            );
        }

        // Open the machine-local redb store: durable crons, Gotify and Slack
        // subscriptions all live in it. A failure to resolve the app-
        // support dir or open the DB degrades to no durable state this run
        // (non-fatal, like the state cache) - no cwd fallback (hard rule #14).
        let mut db = app_support.as_deref().and_then(|base| open_db(base, &config_dir));

        // **The reserved-label migration runs above every durable load.**
        // The cron, task, Gotify and Slack sets below all read rows that
        // may name the old seat, so the store is rewritten once, whole,
        // before any of them has read it. A store whose rows cannot be
        // left unambiguous aborts the boot: a guess here would attach one
        // seat's history to another.
        if let Some(db) = &db {
            let projects = project_identities(&config);
            match crate::store::reserved_label::migrate_reserved_label(db, &projects) {
                Ok(outcome) if outcome.already_applied => {}
                Ok(outcome) => tracing::info!(
                    target: "forge_workspace::store::reserved_label",
                    event_name = "reserved_label_migration_complete",
                    sessions_rewritten = outcome.sessions_rewritten,
                    dynamic_rewritten = outcome.dynamic_rewritten,
                    other_rows_rewritten = outcome.other_rows_rewritten,
                    renamed = outcome.renamed.len(),
                    skipped = outcome.skipped,
                    "the durable store's seat vocabulary is migrated",
                ),
                Err(error) => {
                    let backup = app_support.as_deref().map_or_else(
                        || std::path::PathBuf::from("<app-support unknown>"),
                        |base| base.join("backups").join("orchestrator-threads").join("latest"),
                    );
                    return Err(WorkspaceError::ReservedLabelMigration {
                        message: error.to_string(),
                        backup,
                    });
                }
            }
        }

        // **The follow-up pass runs right after the first, still above
        // every durable load.** The first pass skipped a `lead` glued to a
        // path segment, and the verb rule read a backticked or bare label
        // as the verb in `lead with`; its stamp blocks a re-run, so
        // without this pass a kick read by the loads below would still
        // name the dead seat.
        //
        // A failure here is not the first pass's failure: v1 has already
        // committed and this pass is text-only, so a transient write error
        // must not refuse the boot. It warns, the transaction leaves the
        // store unchanged, and the next boot retries it. A pass that ran
        // but withheld its stamp is different: it committed the rewrites it
        // could make and will retry the rest next boot.
        if let Some(db) = &db {
            let projects = project_identities(&config);
            match crate::store::reserved_label::migrate_lead_forms(db, &projects) {
                Ok(outcome) if outcome.already_applied => {}
                Ok(outcome) if outcome.pending.any() => tracing::warn!(
                    target: "forge_workspace::store::reserved_label",
                    event_name = "lead_forms_migration_pending",
                    sessions_rewritten = outcome.sessions_rewritten,
                    dynamic_rewritten = outcome.dynamic_rewritten,
                    crons_rewritten = outcome.crons_rewritten,
                    skipped = outcome.skipped,
                    label_forms_pending = outcome.pending.label_forms,
                    crons_pending = outcome.pending.crons_unreadable,
                    "the follow-up lead-forms pass rewrote what it could and withheld its stamp; \
                     the next boot retries it (bare and backticked label forms are pending while \
                     a stored thread carries the old seat label; cron prompts are pending while \
                     the crons table cannot be read)",
                ),
                Ok(outcome) => tracing::info!(
                    target: "forge_workspace::store::reserved_label",
                    event_name = "lead_forms_migration_complete",
                    sessions_rewritten = outcome.sessions_rewritten,
                    dynamic_rewritten = outcome.dynamic_rewritten,
                    crons_rewritten = outcome.crons_rewritten,
                    skipped = outcome.skipped,
                    "the follow-up pass stamped after rewriting the lead seat references it \
                     could resolve against the configured projects and the readable cron \
                     prompts",
                ),
                Err(error) => {
                    let store = app_support.as_deref().map(|base| {
                        crate::store::path_for(base, &config_dir).display().to_string()
                    });
                    tracing::warn!(
                        target: "forge_workspace::store::reserved_label",
                        event_name = "lead_forms_migration_failed",
                        %error,
                        store = store.as_deref().unwrap_or("<app-support unknown>"),
                        v1_migrated = true,
                        v2_pending = true,
                        "the follow-up lead-forms pass failed; the store is unchanged and the \
                         next boot retries it",
                    );
                }
            }
        }

        // Load durable forge crons into the in-memory working set. Boot
        // catch-up for entries that came due while forge was down runs after
        // construction, once the dispatch machinery is live. A failed load
        // leaves the set empty while rows may still be on disk, so mark the
        // run's crons unavailable rather than letting `cron__list` report an
        // empty registry.
        let mut crons_load_failed = false;
        let crons = if let Some(db) = &db {
            crate::store::cron::list(db).unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    %error,
                    "loading durable crons failed; starting with none this run",
                );
                crons_load_failed = true;
                Vec::new()
            })
        } else {
            crons_load_failed = true;
            Vec::new()
        };
        let mut tasks_load_failed = false;
        let tasks = if let Some(db) = &db {
            crate::store::tasks::list(db).unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    %error,
                    "loading durable tasks failed; starting with none this run",
                );
                tasks_load_failed = true;
                Vec::new()
            })
        } else {
            // The same arm as the cron load: a boot with no store has
            // not read the board, so it must not report "none open".
            tasks_load_failed = true;
            Vec::new()
        };
        let gotify_subs = match &db {
            Some(db) => crate::store::gotify::list(db).unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    %error,
                    "loading durable Gotify subscriptions failed; starting with none",
                );
                Vec::new()
            }),
            None => Vec::new(),
        };
        let mut slack_load_failed = false;
        let slack_subs = match &db {
            Some(db) => crate::store::slack::list(db).unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    %error,
                    "loading durable Slack subscriptions failed; starting with none",
                );
                slack_load_failed = true;
                Vec::new()
            }),
            None => Vec::new(),
        };

        // A row written before the built-in flip stores `"default"` for an
        // explicitly stated CLI, and the enum's serde no longer reads that
        // word. **First, before anything decodes it as a session record**:
        // the reserved-label passes above read the table as raw JSON, which
        // tolerates the stale word, but a typed read would leave every row
        // carrying it unreadable. Non-fatal, like the loads above.
        if let Some(db) = &db {
            match crate::store::sessions::migrate_engine_spelling(db) {
                Ok(0) => {}
                Ok(rewritten) => tracing::info!(
                    target: "forge_workspace::sessions",
                    event_name = "engine_spelling_migrated",
                    rows = rewritten,
                    "rewrote the old `default` engine spelling to `cli`",
                ),
                Err(error) => tracing::warn!(
                    target: "forge_workspace::sessions",
                    event_name = "engine_spelling_migration_failed",
                    %error,
                    "migrating the stored engine spelling failed; a row that says `default` \
                     cannot be read this boot",
                ),
            }
        }
        // The seat-state rename stores `"working"` where older rows say
        // `"in_turn"`, and the enum's serde is strict: rewrite the old
        // spelling before any typed read, like the engine spelling above.
        // Non-fatal: a failure leaves those rows unread for this boot and
        // the next one tries again.
        if let Some(db) = &db {
            match crate::store::sessions::migrate_seat_state_spelling(db) {
                Ok(0) => {}
                Ok(rewritten) => tracing::info!(
                    target: "forge_workspace::sessions",
                    event_name = "seat_state_spelling_migrated",
                    rows = rewritten,
                    "rewrote the old `in_turn` seat state to `working`",
                ),
                Err(error) => tracing::warn!(
                    target: "forge_workspace::sessions",
                    event_name = "seat_state_spelling_migration_failed",
                    store = %store_location(app_support.as_deref(), &config_dir),
                    %error,
                    "migrating the stored seat-state spelling failed; a row that says `in_turn` \
                     cannot be read this boot, and the pass retries on the next boot",
                ),
            }
        }
        // The boot wave derives the open set from `seat_state`, so a row
        // written before the field existed is seeded `idle` here: the first
        // boot on this build opens every project whose orchestrator ever spawned,
        // and every boot after reads an explicit state. Non-fatal, like the
        // migrations above.
        if let Some(db) = &db {
            match crate::store::sessions::seed_seat_state(db) {
                Ok(seeded) if seeded > 0 => tracing::info!(
                    target: "forge_workspace::sessions",
                    event_name = "seat_state_seeded",
                    rows = seeded,
                    "seeded the seats written before the seat-state field",
                ),
                Ok(_) => {}
                Err(error) => tracing::warn!(
                    target: "forge_workspace::sessions",
                    event_name = "seat_state_seed_failed",
                    %error,
                    "seeding the seats written before the seat-state field failed; the rows it \
                     did not reach read as absent, and the boot opens nothing for them",
                ),
            }
        }
        // The retired tables - the thread table from before threads moved
        // onto `sessions`, the OpenRouter catalog cache, and the one-row
        // `settings` table - have no live owner. A pre-retirement store is
        // unsupported, so this drops them without copying anything out;
        // the rows they hold are the loss the maintainer ratified when the
        // tables were retired with no grace window. **The drop runs after
        // the reserved-label passes above on purpose**: the first pass
        // renames `dynamic_workers` rows and the follow-up reads and
        // rewrites them whenever its own stamp is absent, retries included.
        // A first pass that refused the boot never reaches here, and its
        // refusal is deterministic for that store, so the tables wait until
        // the state is repaired rather than for "a later boot". The
        // function's own doc carries the consequences for stored kick and
        // cron text.
        if let Some(db) = db.as_mut() {
            let store = store_location(app_support.as_deref(), &config_dir);
            match crate::store::drop_retired_tables(db) {
                Ok(crate::store::RetiredTables::Settled) => {}
                Ok(crate::store::RetiredTables::CompactionOwed) => {
                    compact_retired_tables(
                        db,
                        &store,
                        crate::store::RETIRED_TABLES_MIGRATION,
                        crate::store::mark_retired_tables_compacted,
                    );
                }
                Ok(crate::store::RetiredTables::Dropped { tables, threads }) => {
                    tracing::info!(
                        target: "forge_workspace::workspace",
                        event_name = "retired_tables_dropped",
                        store = %store,
                        tables = ?tables,
                        threads = ?threads,
                        "dropped the retired store tables; each name carries the rows it held \
                         (no count means the table could not be opened), and `threads` names \
                         the seats the thread table held when it could be opened, so the loss \
                         the no-grace-window retirement ratified can be reconciled; an \
                         unopenable table records no keys",
                    );
                    compact_retired_tables(
                        db,
                        &store,
                        crate::store::RETIRED_TABLES_MIGRATION,
                        crate::store::mark_retired_tables_compacted,
                    );
                }
                Err(error) => tracing::warn!(
                    target: "forge_workspace::workspace",
                    event_name = "retired_tables_drop_failed",
                    store = %store,
                    %error,
                    "dropping the retired store tables failed; they stay for the next boot",
                ),
            }
        }
        // The model-lifecycle removal retired three tables of its own: the
        // runtime-pick table and the two result tables the server-side
        // benches wrote. Nothing in this build reads them, so they are
        // dropped without copying anything out, under their own migration
        // key and deletion pass beside the one above.
        if let Some(db) = db.as_mut() {
            let store = store_location(app_support.as_deref(), &config_dir);
            match crate::store::drop_retired_dictate_tables(db) {
                Ok(crate::store::RetiredDictateTables::Settled) => {}
                Ok(crate::store::RetiredDictateTables::CompactionOwed) => {
                    compact_retired_tables(
                        db,
                        &store,
                        crate::store::RETIRED_DICTATE_TABLES_MIGRATION,
                        crate::store::mark_retired_dictate_tables_compacted,
                    );
                }
                Ok(crate::store::RetiredDictateTables::Dropped { tables }) => {
                    tracing::info!(
                        target: "forge_workspace::workspace",
                        event_name = "retired_dictate_tables_dropped",
                        store = %store,
                        tables = ?tables,
                        "dropped the retired model-lifecycle tables; each name carries the rows \
                         it held (no count means the table could not be opened)",
                    );
                    compact_retired_tables(
                        db,
                        &store,
                        crate::store::RETIRED_DICTATE_TABLES_MIGRATION,
                        crate::store::mark_retired_dictate_tables_compacted,
                    );
                }
                Err(error) => tracing::warn!(
                    target: "forge_workspace::workspace",
                    event_name = "retired_dictate_tables_drop_failed",
                    store = %store,
                    %error,
                    "dropping the retired model-lifecycle tables failed; they stay for the next \
                     boot",
                ),
            }
        }

        // Resolved here rather than lazily so a malformed `[[slack]]`
        // entry refuses the boot, the way the rest of forge.toml does.
        // The client goes through the same TLS-trust helper the Gotify
        // seam uses, so NODE_EXTRA_CA_CERTS behaves identically.
        let slack_http = forge_env::http_trust::with_extra_roots(reqwest::Client::builder())
            .build()
            .map_err(|error| WorkspaceError::ConfigInvalid {
                path: crate::config::forge_data_dir(&config_dir).join("forge.toml"),
                message: format!("slack http client: {error}"),
            })?;
        let slack_clients = Arc::new(
            forge_tools::slack::SlackWorkspaces::from_config(&config.slack, &slack_http).map_err(
                |message| WorkspaceError::ConfigInvalid {
                    path: crate::config::forge_data_dir(&config_dir).join("forge.toml"),
                    message,
                },
            )?,
        );
        let systemone = crate::systemone::client_for(
            config.systemone.as_ref(),
            &crate::config::forge_data_dir(&config_dir).join("forge.toml"),
        )?
        .map(Arc::new);
        // Built above the struct rather than with it: the vault session
        // announces a rotation through this fan-out, and the session is made
        // before the struct's own field exists.
        let update_tx = UpdateFanout::default();
        let pending_seq: Arc<Mutex<HashMap<SessionSlot, u64>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let vault_ports = Arc::new(crate::vault_host::VaultPorts::new(
            update_tx.clone(),
            Arc::clone(&pending_seq),
        ));
        let vault: Arc<parking_lot::RwLock<Option<Arc<forge_tools::vault::VaultSession>>>> =
            Arc::new(parking_lot::RwLock::new(None));
        if let Some(vault_config) = config.vault.as_ref() {
            let emit: Arc<dyn forge_tools::vault::VaultEmit> = vault_ports.clone();
            let session = forge_tools::vault::VaultSession::with_client(
                vault_config,
                app_support.as_deref(),
                &forge_sdk::config_dir_store_key(&config_dir),
                crate::vault_host::production_client(&vault_config.url).map_err(|error| {
                    WorkspaceError::ConfigInvalid {
                        path: crate::config::forge_data_dir(&config_dir).join("forge.toml"),
                        message: format!("[vault] {error}"),
                    }
                })?,
                emit,
            )
            .map_err(|error| WorkspaceError::ConfigInvalid {
                path: crate::config::forge_data_dir(&config_dir).join("forge.toml"),
                message: format!("[vault] {error}"),
            })?;
            *vault.write() = Some(Arc::new(session));
        }
        let sink: Arc<dyn forge_primitives::AskSink> = vault_ports.clone();
        let emit: Arc<dyn forge_tools::vault::VaultEmit> = vault_ports.clone();
        let vault_asks =
            Arc::new(forge_tools::vault::VaultAsks::new(Arc::clone(&vault), emit, sink));
        let browser_handoffs = Arc::new(Mutex::new(HashMap::new()));
        let terminal_handoffs = Arc::new(Mutex::new(crate::terminal::TerminalHandOffs::default()));
        let document_handoffs =
            Arc::new(parking_lot::Mutex::new(crate::documents::DocumentHandOffRegistry::default()));
        let settings_writes = Arc::new(Mutex::new(HashMap::new()));

        // Catalog scan reads against the workspace's canonical
        // `config_dir` (where forge.toml lives). Each spawn binds to
        // its own account `config_dir` separately; multi-account
        // catalog merge is a separate concern.
        // The scan itself runs in the background (#794): reading every
        // transcript end to end for its thread tag was the bulk of the
        // pre-paint pause. The catalog starts empty and fills when the
        // scan lands; nothing on a spawn path waits for it.
        let catalog = Arc::new(Mutex::new(HashMap::new()));

        let accounts = Arc::new(forge_gateway::AccountPool::new(&config.accounts));
        // The forward leg's client comes from the host port, like every
        // other outbound path: the inference upstream then carries the
        // same extra trust roots the probes do.
        let forward_http = forge_agent::cloud::AgentHost
            .streaming_http_client(
                forge_gateway::forward::FORWARD_CONNECT_TIMEOUT,
                forge_gateway::forward::FORWARD_IDLE_TIMEOUT,
            )
            .map_err(|error| WorkspaceError::ConfigInvalid {
                path: crate::config::forge_data_dir(&config_dir).join("forge.toml"),
                message: format!("forward-leg http client: {error}"),
            })?;
        let gateway =
            Arc::new(forge_gateway::forward::Gateway::new(Arc::clone(&accounts), forward_http));
        // Hand the gateway each org's walk order so an unbound session
        // can select an account from its path alone - the restart case,
        // where the bindings are gone but the config is loaded.
        gateway.set_org_pins(org_pins(&config));
        gateway.set_rotation_numbers(config.gateway_rotation);
        // The per-model routing blocks the forward leg injects on an
        // OpenRouter account. No model block, no provider object: the
        // request then forwards byte for byte.
        gateway.set_provider_routing(config.model_provider_routing());

        // Seed account usage from the machine-local store so usage
        // reads have data immediately at cold boot.
        // Anthropic's /api/oauth/usage rate-limiter can stall the first
        // live probe for 30 s+; without seed data every account reads as
        // unknown during that window, so nothing is demoted for being at
        // its cap. The background poller refreshes these snapshots on the
        // configured interval (60 s by default) - the cache is purely
        // "last known value" seed.
        let state = match &db {
            Some(db) => crate::account_cache::load(db),
            None => crate::account_cache::ForgeState::empty(),
        };
        accounts.seed_from_cache(&state.account_usage);

        let gateway_port = config.gateway_port;
        let (kick_dispatcher_tx, kick_dispatcher_rx) = mpsc::unbounded_channel::<KickRequest>();
        let config_dictate = config.dictate.clone();
        let db = Arc::new(Mutex::new(db));
        let (cron, cron_ports) =
            crate::crons::build(crons, crons_load_failed, Arc::clone(&db), update_tx.clone());
        // The fired-prompt pairings had no retention: every fire added a row
        // and nothing took one away. A boot drops the ones past the window,
        // through the subsystem's own seam - the prune happens here rather
        // than with the retired-table drops above because the seam reads the
        // shared store handle, which exists from this line on.
        match cron.prune_names(std::time::SystemTime::now()) {
            Ok(0) => {}
            Ok(removed) => tracing::debug!(
                target: "forge_workspace::workspace",
                event_name = "cron_names_pruned",
                removed,
                "dropped fired-prompt pairings older than the retention window",
            ),
            Err(error) => tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "cron_names_prune_failed",
                %error,
                "sweeping old fired-prompt pairings failed; they stay until the next boot",
            ),
        }
        let (slack, slack_ports) = crate::slack::build(
            slack_clients,
            config.slack.clone(),
            slack_subs,
            slack_load_failed,
            Arc::clone(&db),
            update_tx.clone(),
            Arc::clone(&pending_seq),
        );
        // **One registration list**, built by the helper both constructors
        // call. Every needs-you read walks it, and the guard test's table is
        // what these sources name, so a new kind cannot be added without a
        // source that raises it - and the test stub cannot drift from this
        // list.
        let ask_sources: Vec<Arc<dyn forge_primitives::AskSource>> = crate::ask_sources::registered(
            &slack,
            &browser_handoffs,
            &terminal_handoffs,
            &document_handoffs,
            &vault_asks,
            &settings_writes,
        );
        let catalog_loaded = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let catalog_scan_started = std::sync::atomic::AtomicBool::new(false);
        if catalog_scan {
            spawn_background_catalog_scan(
                &catalog,
                &db,
                &config_dir,
                &update_tx,
                &catalog_loaded,
                &catalog_scan_started,
            );
        }
        // The statuspage answer is the same for every viewer too, and it
        // has to outlive the view that used to fetch it.
        let service_status: Arc<Mutex<Option<ServiceIssue>>> = Arc::new(Mutex::new(None));
        let (settings, _settings_rx) = tokio::sync::watch::channel(None);
        let workspace = Self {
            config_dir,
            config: parking_lot::RwLock::new(Arc::new(config)),
            evidence_verifier: parking_lot::RwLock::new(Arc::new(
                crate::env::evidence::GitEvidence,
            )),
            settings,
            settings_write: parking_lot::Mutex::new(()),
            reload_generation: std::sync::atomic::AtomicU64::new(0),
            reload_gate: std::sync::Mutex::new(()),
            reload_serial: Mutex::new(()),
            #[cfg(any(test, feature = "testing"))]
            reload_pause: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            chase_interleave: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            move_interleave: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            sweep_clock: Mutex::new(std::collections::VecDeque::new()),
            #[cfg(test)]
            task_row_clones: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(any(test, feature = "testing"))]
            wall_clock: Mutex::new(None),
            systemone: parking_lot::RwLock::new(systemone),
            voice: std::sync::OnceLock::new(),
            catalog,
            app_support,
            app_support_error,
            pool: Mutex::new(HashMap::new()),
            pricing_fetcher: pricing_fetcher.unwrap_or_else(default_pricing_fetcher),
            #[cfg(any(test, feature = "testing"))]
            test_spawn_handle: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_spawn_server: Mutex::new(None),
            accounts,
            gateway,
            gateway_ready: std::sync::atomic::AtomicBool::new(false),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
            gateway_port,
            gateway_url: Mutex::new(None),
            gateway_bind_error: Mutex::new(None),
            dictate: Arc::new(crate::dictate::Dictate::new(&config_dictate)),
            browser_host: std::sync::OnceLock::new(),
            live_seats_lock: std::sync::Mutex::new(()),
            live_seats_generation: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            live_seats_gate: Mutex::new(None),
            document_handoffs,
            session_documents_roots: parking_lot::Mutex::new(HashMap::new()),
            dictate_catalogue: Mutex::new(crate::catalogue::CatalogueState::default()),
            dictate_install: Mutex::new(crate::install::InstallState::default()),
            #[cfg(any(test, feature = "testing"))]
            test_catalogue_source: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_cleanup_source: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_hub: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_catalogue_dir: Mutex::new(None),
            update_tx,
            command_senders: Mutex::new(HashMap::new()),
            session_teardowns: Mutex::new(HashMap::new()),
            live_threads: Mutex::new(HashMap::new()),
            next_spawn_nonce: std::sync::atomic::AtomicU64::new(1),
            superseded_tombstones: Mutex::new(HashMap::new()),
            #[cfg(any(test, feature = "testing"))]
            slack_park_gate: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            slack_edit_settle_gate: Mutex::new(None),
            drive_clocks: Mutex::new(HashMap::new()),
            worktree_claims: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            despawn_cleanups: Mutex::new(HashMap::new()),
            next_despawn_cleanup_token: std::sync::atomic::AtomicU64::new(1),
            spawn_failures: Mutex::new(HashMap::new()),
            failed_pre_connect_attempts: Mutex::new(HashSet::new()),
            fresh_thread_starts: Mutex::new(HashMap::new()),
            deaths: Mutex::new(HashMap::new()),
            heal_progress: Mutex::new(HashMap::new()),
            healing: std::sync::OnceLock::new(),
            held_work_seats: crate::work::HeldSeats::default(),
            domain_handles: Mutex::new(HashMap::new()),
            #[cfg(any(test, feature = "testing"))]
            release_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            sweep_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            vault_clear_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            death_clear_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            spawn_lookup_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            spawn_rebuild_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            spawn_bind_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            session_drop_probe: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            pre_connect_release_probe: Mutex::new(None),
            progress: Arc::new(crate::progress::ProgressWatch::new()),
            review_origin: Mutex::new(HashMap::new()),
            review_activity: Mutex::new(HashMap::new()),
            supervisor: Arc::new(forge_supervise::Supervisor::new()),
            dictate_preflight_started: std::sync::atomic::AtomicBool::new(false),
            voice_prewarm_started: std::sync::atomic::AtomicBool::new(false),
            voice_prewarm_dispatched: std::sync::atomic::AtomicBool::new(false),
            kick_dispatcher_tx,
            kick_dispatcher_rx_slot: Mutex::new(Some(kick_dispatcher_rx)),
            _single_instance_lock: single_instance_lock,
            cron,
            cron_ports,
            tasks: Mutex::new(tasks),
            tasks_load_failed: std::sync::atomic::AtomicBool::new(tasks_load_failed),
            parked_by_slot: Mutex::new(HashMap::new()),
            pending_handoffs: Mutex::new(HashMap::new()),
            windows: Mutex::new(HashMap::new()),
            swap_epochs: std::sync::atomic::AtomicU64::new(0),
            gotify_subs: Mutex::new(gotify_subs),
            db,
            seat_state_write_failures: Mutex::new(std::collections::HashSet::new()),
            catalog_loaded,
            catalog_scan_started,
            service_status,
            service_status_probe_started: std::sync::atomic::AtomicBool::new(false),
            gotify_connected: Mutex::new(false),
            gotify_app_index: Mutex::new(HashMap::new()),
            gotify_subsystem: Mutex::new(None),
            slack,
            slack_ports,
            browser_handoffs,
            terminals: Mutex::new(HashMap::new()),
            terminal_close_epochs: Mutex::new(HashMap::new()),
            terminal_gates: Arc::new(Mutex::new(HashMap::new())),
            terminal_handoffs,
            next_terminal_id: std::sync::atomic::AtomicU16::new(1),
            settings_writes,
            vault,
            vault_enrol: Mutex::new(crate::vault_host::VaultEnrolState::default()),
            vault_asks,
            vault_ports,
            ask_sources,
            pending_seq,
            respawn_in_flight: Mutex::new(std::collections::HashSet::new()),
            #[cfg(any(test, feature = "testing"))]
            command_intercept: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_extra_projects: Mutex::new(Vec::new()),
            #[cfg(any(test, feature = "testing"))]
            test_user_preferences: Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            test_claude_pid: Mutex::new(std::collections::HashMap::new()),
            #[cfg(any(test, feature = "testing"))]
            test_scan_gate: Mutex::new(None),
        };
        if let Some(prober) = service_status_prober {
            workspace.start_service_status_probe(prober);
        }
        if workspace.db.lock().is_none() {
            // One user-visible notice for the whole best-effort-persist
            // class (durable crons, subscriptions): the
            // store is gone this run, so every one of those warns would
            // otherwise fire per-op into the log only.
            let _ = workspace.update_tx.send(SessionUpdate::ServiceStatus {
                severity: forge_primitives::cloud::service_status::ServiceSeverity::Warning,
                message: "Machine-local store unavailable this run; crons, tasks, Gotify and Slack subscriptions will not persist".to_owned(),
            });
        }
        Ok(workspace)
    }

    /// Effective `[server]` settings: whether the socket's listener starts
    /// and where it binds. Read by the binary entry point, which serves the
    /// socket - the workspace never does.
    pub fn server_config(&self) -> forge_primitives::ServerConfig {
        self.config_arc().server.clone()
    }

    /// The evictor the transport's conversation budget uses to drop a seat's
    /// retained ring when it evicts that seat's held conversation.
    ///
    /// The transport owns the budget and the eviction; the workspace owns the
    /// ring. This seam hands the ring's drop across so the two go together.
    pub fn conversation_evictor(&self) -> Arc<dyn crate::ConversationEvictor> {
        Arc::new(WorkspaceRingEvictor { update_tx: self.update_tx.clone() })
    }

    /// The live config as one owned snapshot. A reload swaps the whole
    /// value, so every reader takes the snapshot it will use rather than a
    /// reference that a reload could pull out from under it.
    pub(crate) fn config_arc(&self) -> Arc<LoadedConfig> {
        Arc::clone(&self.config.read())
    }

    /// The Hub one speaking install talks to. A test supplies its own through
    /// [`Self::set_test_hub_for_test`]; production reads the `[huggingface]`
    /// token and builds the real client.
    pub(crate) fn hub(&self) -> Result<Arc<dyn crate::hub::HubPort>, String> {
        #[cfg(any(test, feature = "testing"))]
        if let Some(hub) = self.test_hub.lock().clone() {
            return Ok(hub);
        }
        let token = self.config_arc().huggingface.token.clone();
        crate::hub::Hub::new(token).map(|hub| Arc::new(hub) as Arc<dyn crate::hub::HubPort>)
    }

    /// Whether a spawn's resolution ran entirely inside one settled config:
    /// the generation is odd while a reload swaps state, so the start must
    /// be even and equal to the end.
    fn resolution_held(generation: u64, settled: u64) -> bool {
        generation.is_multiple_of(2) && generation == settled
    }

    /// Re-read `<config_dir>/forge.toml` and apply what can change without
    /// a restart. A reload is a whole-config replacement: the parsed value
    /// goes through the same loader a boot uses, and only a valid file
    /// replaces the live config. An invalid file returns its error and
    /// leaves the previous config untouched, so a half-written save never
    /// loses a good config.
    ///
    /// What a reader sees after this returns equals what a boot on the same
    /// file would load. Running sessions keep what they spawned with; only
    /// their next use reads the new values.
    ///
    /// # Errors
    ///
    /// The file could not be read, parsed or validated, or the systemone
    /// client could not be built. Nothing was applied.
    pub fn reload_config(self: &Arc<Self>) -> Result<ConfigReload, WorkspaceError> {
        let _one_at_a_time = self.reload_serial.lock();
        self.reload_config_serialized()
    }

    /// Bring the loaded config up to the file when the watch has not.
    ///
    /// **The write path cannot depend on the watch.** A watch that never
    /// armed, or that has gone deaf, leaves `raw_fingerprint` behind the
    /// file; every settings write is then refused as stale and no retry can
    /// help. A file whose fingerprint differs from the loaded one is
    /// reloaded through the same loader a boot uses, so the document and the
    /// write follow it. A file the loader refuses returns its own error and
    /// the last good config stays live.
    pub(crate) fn adopt_config_change(self: &Arc<Self>) -> Result<bool, WorkspaceError> {
        let _one_at_a_time = self.reload_serial.lock();
        let unchanged = std::fs::read_to_string(self.config_path()).is_ok_and(|raw| {
            crate::config::fingerprint_of(&raw) == self.config_arc().raw_fingerprint
        });
        if unchanged {
            return Ok(false);
        }
        self.reload_config_serialized()?;
        Ok(true)
    }

    /// The reload itself, with the one-at-a-time lock already held by the
    /// caller.
    fn reload_config_serialized(self: &Arc<Self>) -> Result<ConfigReload, WorkspaceError> {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.reload_pause.lock().take();
            if let Some((reached, resume)) = gate {
                let _ = reached.send(());
                let _ = resume.recv();
            }
        }
        let next = crate::config::load_from_dir(&self.config_dir)?;
        let forge_toml = crate::config::forge_data_dir(&self.config_dir).join("forge.toml");
        let systemone =
            crate::systemone::client_for(next.systemone.as_ref(), &forge_toml)?.map(Arc::new);
        // The vault session is rebuilt only when its own section changed: a
        // config save that does not touch `[vault]` must not lock a live
        // vault and make the next tool call ask for the master password.
        let previous = self.config.read().clone();
        let vault_rebuilt = next.vault.as_ref() != previous.vault.as_ref();
        let vault = if vault_rebuilt {
            match next.vault.as_ref() {
                Some(vault_config) => {
                    let emit: Arc<dyn forge_tools::vault::VaultEmit> = self.vault_ports.clone();
                    Some(Arc::new(
                        forge_tools::vault::VaultSession::with_client(
                            vault_config,
                            self.app_support.as_deref(),
                            &forge_sdk::config_dir_store_key(&self.config_dir),
                            crate::vault_host::production_client(&vault_config.url).map_err(
                                |error| WorkspaceError::ConfigInvalid {
                                    path: forge_toml.clone(),
                                    message: format!("[vault] {error}"),
                                },
                            )?,
                            emit,
                        )
                        .map_err(|error| {
                            WorkspaceError::ConfigInvalid {
                                path: forge_toml.clone(),
                                message: format!("[vault] {error}"),
                            }
                        })?,
                    ))
                }
                None => None,
            }
        } else {
            self.vault.read().clone()
        };

        let reload = previous.diff(&next);
        let added_accounts: Vec<forge_gateway::AccountKey> = next
            .accounts
            .iter()
            .filter(|account| {
                !previous.accounts.iter().any(|old| old.display_name == account.display_name)
            })
            .map(|account| forge_gateway::AccountKey(account.display_name.clone()))
            .collect();

        // Odd while the swap runs. A spawn that resolves across it retries;
        // see `resolution_held`. **The gate is held for exactly that window**,
        // so a spawn that sees the odd number waits on it rather than
        // spinning on the counter.
        {
            let _settling =
                self.reload_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.reload_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.accounts.replace_accounts(&next.accounts);
            self.gateway.set_org_pins(org_pins(&next));
            // The model blocks are the gateway's own map; a reload
            // replaces it whole.
            self.gateway.set_provider_routing(next.model_provider_routing());
            // The setter rebuilds the rotation state, which would empty the
            // live cooldowns and streaks. Only a live change to the numbers is
            // allowed to do that: a port-only reload reports `server.port` as
            // restart-only and must keep the state.
            if reload.changed.iter().any(|path| path.starts_with("gateway.")) {
                self.gateway.set_rotation_numbers(next.gateway_rotation);
            }
            *self.systemone.write() = systemone;
            *self.vault.write() = vault;
            // A rebuilt `[vault]` session is a new lock state: every
            // connection must prove a fresh person-present unlock. An
            // unchanged section keeps the same session, so its grants stand.
            if vault_rebuilt {
                self.clear_all_vault_grants("rebuild");
            }
            // The subsystem keeps its own copy of `[[slack]]` because its
            // idle window and stale age read it, so a reload has to move
            // both. Two locks cannot be one write; the window between them
            // is invisible: its only readers are a thread prune's idle check
            // and a delivered block's stale header, each of which lands on
            // the new values a moment later and neither of which reaches the
            // wire.
            self.slack.config_handle().write().clone_from(&next.slack);
            *self.config.write() = Arc::new(next);
            self.reload_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        // The settings document is built from the same catalogue the reload
        // summary reads, so its frame follows every applied edit; a save that
        // moved no carried value publishes nothing.
        self.publish_settings();

        // A new account starts `Loading`; kick the same probe a boot runs
        // so it does not wait for the poller's next tick.
        for key in added_accounts {
            let weak = Arc::downgrade(self);
            let span = tracing::info_span!("account_loading", account = %key.0);
            tokio::spawn(
                async move { crate::account_loader::run_account_loading(key, weak).await }
                    .instrument(span),
            );
        }

        // A project-only edit moves the roster, not the pool: the server
        // roster reads it on the next home read, and an `AccountsChanged`
        // frame here would claim a pool move that did not happen.
        if reload.moved("accounts.") {
            self.announce_accounts_changed();
        }
        Ok(reload)
    }

    /// Effective `[client]` settings: which of the sets forge ships a
    /// client draws with. Carried by the greeting, so a client never reads
    /// `forge.toml` itself.
    pub fn client_config(&self) -> forge_primitives::ClientConfig {
        self.config_arc().client.clone()
    }

    /// Publish the first settings document. The server calls this once at
    /// boot, before the socket serves; a reload publishes its own.
    pub fn publish_settings_document(&self) {
        self.publish_settings();
    }

    /// The effective-config document as it stood at the last load. Every
    /// connection takes its own receiver; a reload that changed a drawn value
    /// sends a new one to all of them.
    pub fn subscribe_settings(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<Arc<forge_primitives::SettingsDocument>>> {
        self.settings.subscribe()
    }

    /// Apply a batched settings save to `forge.toml`.
    ///
    /// The file is read under the write lock, the caller's fingerprint is
    /// compared with it, the edits are applied to its text, and the candidate
    /// is validated with the boot loader before an atomic replace. A save
    /// that fails validation writes nothing; the reload and its push are the
    /// watcher's, so every client learns the outcome from one frame.
    ///
    /// # Errors
    ///
    /// The file moved since the caller read it, an edit or the candidate is
    /// not valid, the file on disk cannot be loaded, a guard refused it, or
    /// the write failed.
    pub fn save_settings(
        self: &Arc<Self>,
        fingerprint: &str,
        edits: &[SettingsEditRequest],
    ) -> Result<(), SettingsSaveError> {
        let _one_at_a_time = self.settings_write.lock();
        // **The adopt is what makes a stale caller recoverable.** A save whose
        // caller loaded an older file adopts the file first, which reloads and
        // pushes the fresh document; the caller's own fingerprint is then
        // compared below and refused once, and its next save lands. A file
        // the loader refuses is named with the loader's words and a recovery
        // that exists.
        self.adopt_config_change().map_err(|error| SettingsSaveError::Invalid {
            message: on_disk_unloadable(&error),
            key_path: None,
        })?;
        let path = self.config_path();
        let (candidate, accounts) = self.settings_candidate(&path, fingerprint, edits)?;
        // **The file may have moved between the read and the write.**
        // `write_atomically` re-reads it after the temp exists and before
        // the rename, which is the last moment the check can run.
        write_atomically(&path, &candidate, Some(fingerprint)).map_err(|error| match error {
            WriteRefusal::Stale => SettingsSaveError::Stale,
            WriteRefusal::Io(error) => {
                SettingsSaveError::Io(format!("forge.toml could not be written: {error}"))
            }
        })?;
        // The watcher's reload is debounced, and a `/model` rebind or
        // unbound request in that window must not select a removed account;
        // the reload's `replace_accounts` carries the retired entry forward
        // and bound sessions keep resolving provider and env.
        self.accounts.retire_missing(&accounts);
        Ok(())
    }

    /// Validate a save's candidate without writing it.
    ///
    /// The same checks the save runs, over the whole batch, so a caller can
    /// refuse a write the file would never accept before asking the reader
    /// about it. Not the authority: [`Self::save_settings`] repeats every
    /// check under its write lock.
    pub(crate) fn validate_settings(
        &self,
        fingerprint: &str,
        edits: &[SettingsEditRequest],
    ) -> Result<(), SettingsSaveError> {
        let path = self.config_path();
        self.settings_candidate(&path, fingerprint, edits).map(|_| ())
    }

    /// Build the save's candidate text and run it through every check short
    /// of the write, returning the candidate's loaded accounts alongside.
    fn settings_candidate(
        &self,
        path: &std::path::Path,
        fingerprint: &str,
        edits: &[SettingsEditRequest],
    ) -> Result<(String, Vec<forge_primitives::account::LoadedAccount>), SettingsSaveError> {
        let current = std::fs::read_to_string(path).map_err(|error| {
            SettingsSaveError::Io(format!("forge.toml could not be read: {error}"))
        })?;
        if crate::config::fingerprint_of(&current) != fingerprint {
            return Err(SettingsSaveError::Stale);
        }
        let config = self.config_arc();
        let document = crate::settings::document(&config);

        // **The live-session and loading-account guards run before the
        // loader.** A rename that empties an org fails the loader's own
        // "no projects" rule, and the guard's refusal owes the reader first;
        // the departures are read off the batch itself here, then read again
        // from the loaded candidate below.
        let (departed_projects, departed_accounts) =
            departures_from_edits(&config, edits, &document);
        self.refuse_departures(&config, &departed_projects, &departed_accounts)?;

        // A project's tree must be there before the save lands: the loader
        // accepts any string, and a row pointing at nothing is a project
        // that can never start. A set on the path key states the tree. `~`
        // expands as the loader expands it.
        for edit in edits {
            let path_value = match edit.op {
                SettingsEditOp::Set
                    if document.areas.iter().flat_map(|area| &area.keys).any(|key| {
                        key.path == edit.key_path && key.pattern == "orgs[].projects[].path"
                    }) =>
                {
                    edit.value.as_ref()
                }
                SettingsEditOp::Set | SettingsEditOp::Remove => continue,
            };
            let named = path_value.and_then(serde_json::Value::as_str);
            let holds = named.is_some_and(|path| crate::config::expand_home(path).is_dir());
            if !holds {
                return Err(SettingsSaveError::Refused {
                    message: format!(
                        "a project needs a path that is a directory; `{}` is not",
                        named.unwrap_or("<unset>"),
                    ),
                    key_path: Some(edit.key_path.clone()),
                });
            }
        }

        let candidate = crate::settings_write::apply(&current, edits, &document)
            .map_err(SettingsSaveError::from)?;

        let after = match crate::config::load_from_text(path.to_path_buf(), &candidate) {
            Ok(config) => config,
            Err(error) => {
                // Anchor the refusal at the first edit that fails on its own;
                // the loader's own words carry the line and key it found.
                // **A creation batch has no such edit**: its display_name
                // alone loads as an account with no provider, so anchoring
                // there would report the provider rule for a write that
                // failed on its base_url or another cross-key rule. The
                // whole batch's error already names the account and the key.
                if !creates_account(&config, edits) && !removes_account(edits) {
                    for edit in edits {
                        let Ok(one) = crate::settings_write::apply(
                            &current,
                            std::slice::from_ref(edit),
                            &document,
                        ) else {
                            continue;
                        };
                        if let Err(one_error) =
                            crate::config::load_from_text(path.to_path_buf(), &one)
                        {
                            return Err(SettingsSaveError::Invalid {
                                message: one_error.to_string(),
                                key_path: Some(edit.key_path.clone()),
                            });
                        }
                    }
                }
                return Err(SettingsSaveError::Invalid {
                    message: error.to_string(),
                    key_path: None,
                });
            }
        };

        // **The guards are identity diffs, not op checks.** An entry the
        // save leaves absent (removed, or renamed through `name` /
        // `display_name`) is what the reload strands: a project's sessions
        // keep running but leave every roster, and a retired account still
        // loading leaves `all_accounts_loaded` false for the process's life
        // (#2681). Both are refused by name.
        let after_projects: HashSet<(String, String)> = after
            .projects
            .iter()
            .map(|project| (project.org.clone(), project.name.clone()))
            .collect();
        let after_accounts: HashSet<String> =
            after.accounts.iter().map(|account| account.display_name.clone()).collect();
        self.refuse_departures(&config, &after_projects, &after_accounts)?;

        if candidate == current {
            return Err(SettingsSaveError::Refused {
                message: "the file already matches this save; nothing was written".to_owned(),
                key_path: None,
            });
        }
        Ok((candidate, after.accounts))
    }

    /// Refuse a save that drops an entry something live depends on.
    fn refuse_departures(
        &self,
        before: &LoadedConfig,
        after_projects: &HashSet<(String, String)>,
        after_accounts: &HashSet<String>,
    ) -> Result<(), SettingsSaveError> {
        let before_projects: HashSet<(String, String)> = before
            .projects
            .iter()
            .map(|project| (project.org.clone(), project.name.clone()))
            .collect();
        let mut departed: Vec<&(String, String)> =
            before_projects.difference(after_projects).collect();
        departed.sort();
        for (org, project) in departed {
            let live = self.live_sessions_of(org, project);
            if !live.is_empty() {
                return Err(SettingsSaveError::Refused {
                    message: format!(
                        "project `{org} / {project}` has live sessions: {}; close them before \
                         removing or renaming it",
                        live.join(", "),
                    ),
                    key_path: None,
                });
            }
        }

        let before_accounts: HashSet<String> =
            before.accounts.iter().map(|account| account.display_name.clone()).collect();
        let mut departed: Vec<&String> = before_accounts.difference(after_accounts).collect();
        departed.sort();
        let held = self.accounts.ordered_account_keys();
        for name in departed {
            let key = AccountKey((*name).clone());
            if held.contains(&key)
                && self.accounts.loading_state(&key) == forge_gateway::LoadingState::Loading
            {
                return Err(SettingsSaveError::Refused {
                    message: format!(
                        "account `{name}` is still loading its usage; the save refuses \
                         until its probe settles",
                    ),
                    key_path: None,
                });
            }
        }
        Ok(())
    }

    /// The sessions a project currently has live, by their slots' display
    /// names. A removal refuses while any exists: the reload leaves a live
    /// session running but invisible.
    fn live_sessions_of(&self, org: &str, project: &str) -> Vec<String> {
        let mut live: Vec<String> = self
            .pool
            .lock()
            .keys()
            .chain(self.domain_handles.lock().keys())
            .filter(|slot| slot.org() == org && slot.project() == project)
            .map(SessionSlot::display)
            .collect();
        live.sort_unstable();
        live.dedup();
        live
    }

    /// The effective-config document as the socket holds it, built from the
    /// live config where the server has not published one yet (a test
    /// workspace, or the first moments before the greeting). The settings
    /// MCP tools read this one document, so a key they report and the value
    /// the document carries cannot disagree.
    #[cfg(test)]
    pub(crate) fn settings_snapshot(&self) -> Arc<forge_primitives::SettingsDocument> {
        if let Some(document) = self.settings.borrow().clone() {
            return document;
        }
        Self::settings_document_for(&self.config_arc())
    }

    /// The document for one config snapshot. A settings read resolves its
    /// value and its presence from the SAME config: a published snapshot
    /// read beside a fresh `config_arc()` can straddle a reload and mix two
    /// generations in one answer.
    pub(crate) fn settings_document_for(
        config: &crate::config::LoadedConfig,
    ) -> Arc<forge_primitives::SettingsDocument> {
        Arc::new(crate::settings::document(config))
    }

    /// Build the document from the live config and publish it when it
    /// differs from what the socket already holds.
    fn publish_settings(&self) {
        let config = self.config_arc();
        let document = Arc::new(crate::settings::document(&config));
        if self.settings.borrow().as_ref() != Some(&document) {
            self.settings.send_replace(Some(document));
        }
    }

    /// The server browser's own knobs: `[browser]`'s encoding rate and
    /// quality, and its idle release's two bounds. Absent section keeps the
    /// defaults the struct carries.
    pub fn browser_settings(&self) -> crate::BrowserSettings {
        self.config_arc().browser
    }

    /// The profile names `forge.toml` resolved: each org's, and each
    /// project's override keyed by `(org, project)`. **Project names are
    /// unique inside an org**, so the pair is the key the fleet resolves a
    /// seat against.
    pub fn browser_profile_config(
        &self,
    ) -> (
        std::collections::HashMap<String, String>,
        std::collections::HashMap<(String, String), String>,
    ) {
        let config = self.config_arc();
        let orgs = config.org_browser_profiles.clone();
        let projects = config
            .projects
            .iter()
            .map(|project| {
                (
                    (project.org.clone(), project.name.clone()),
                    project.browser_profile.name().to_owned(),
                )
            })
            .collect();
        (orgs, projects)
    }

    /// The ceiling on one handed document, in bytes: `[documents]
    /// max_size_mib` over the crate's own default. Read by the document
    /// read, which refuses a document over it.
    pub fn document_max_bytes(&self) -> u64 {
        self.config_arc().document_max_bytes
    }

    /// Install the server's browser fleet. **Boot-time and once**: the fleet
    /// outlives every session, and a second install would be two browsers
    /// answering one tool surface.
    pub fn install_browser_host(&self, host: Arc<dyn crate::browser::BrowserHost>) {
        let _ = self.browser_host.set(host);
    }

    /// The browser fleet, when this workspace has one.
    pub fn browser_host(&self) -> Option<Arc<dyn crate::browser::BrowserHost>> {
        self.browser_host.get().cloned()
    }

    /// The push-to-talk key from forge.toml `[dictate] bind`. The value
    /// rides the seat record a client last read, so a reload reaches the
    /// key handler on the next seat read rather than the next event.
    pub fn dictate_bind(&self) -> crate::dictate::DictateBind {
        self.config_arc().dictate.bind
    }

    /// How press/release maps onto starting and stopping a take, from
    /// forge.toml `[dictate] mode`. It rides the seat record like `bind`,
    /// so a reload reaches the key handler on the next seat read.
    pub fn dictate_mode(&self) -> crate::dictate::DictateMode {
        self.config_arc().dictate.mode
    }

    /// Whether dictation is on at all. The key handler reads this so a
    /// press with `[dictate]` disabled is dead rather than a refusal:
    /// the box doc's S0 is "nothing at all", and with the section
    /// absent every Cmd chord would otherwise pop an error.
    pub fn dictate_enabled(&self) -> bool {
        self.config_arc().dictate.enabled
    }

    /// The projects a boot opens, in forge.toml order.
    ///
    /// With no project named, that is every configured project whose orchestrator
    /// row is open (`idle` or `working`) - the seats the user last had
    /// open. A closed orchestrator is left shut, and a project whose orchestrator never
    /// spawned has no row to open. A seat that was working - a turn in flight, a
    /// prompt queued, or background work the CLI reported - carries the restart
    /// note; a parked one is resumed with nothing.
    ///
    /// `only` names one project explicitly, which opens whether its row is
    /// open or closed: naming it is the user's own act, and closing is not
    /// forgetting. A name no project declares is returned as itself so the
    /// spawn handler reports it like any other unknown project.
    ///
    /// A project renamed in `forge.toml` starts with no row, because the
    /// row is keyed by its org and name: the rename is the same act that
    /// loses the stored session id, and there is nothing stable underneath
    /// to key by instead.
    pub fn boot_wave_targets(&self, only: Option<&str>) -> Vec<BootWaveTarget> {
        let config = self.config_arc();
        let mut targets = Vec::new();
        for project in &config.projects {
            if only.is_some_and(|name| project.name != name) {
                continue;
            }
            let slot = SessionSlot::orchestrator(&project.org, &project.name);
            // The migration seeds a row written before the field `idle`,
            // so an absent state after it means the row itself is absent:
            // this orchestrator has never spawned. A seat left open reopens; a
            // closed one does so only when named, and neither has an
            // interrupted turn to report unless the row says `working`.
            let state = self.stored_seat_state(&slot);
            if only.is_some() || state.is_some_and(crate::store::sessions::SeatState::is_open) {
                let resume_kick = orchestrator_resume_kick(state);
                targets.push(BootWaveTarget { project_name: project.name.clone(), resume_kick });
            }
        }
        if let (Some(name), true) = (only, targets.is_empty()) {
            // No configured project carries the name. Return it so the
            // spawn handler answers with the same unknown-project refusal a
            // named launch has always given.
            targets.push(BootWaveTarget { project_name: name.to_owned(), resume_kick: None });
        }
        targets
    }

    /// Every project listed in `forge.toml`, each carrying its catalog
    /// sessions sorted by last-activity descending - `sessions[0]` is
    /// the orchestrator. Empty `sessions` means the project has nothing on
    /// disk yet; the project still surfaces in the returned Vec.
    pub fn list_projects(&self) -> Vec<ProjectView> {
        // A catalog row is a transcript file, named by the id the CLI
        // wrote it under, so openness is answered by the ids forge
        // currently holds rather than by the row's slot.
        let open_sessions: std::collections::HashSet<String> =
            self.pool.lock().values().map(|entry| entry.session_id.clone()).collect();

        // Iterate config.projects, with the test-only overlay appended
        // so unit tests can seed projects via `seed_test_project`
        // and exercise paths that read `list_projects` (matches the
        // `project_root_for_key` / `find_project_view_by_name` overlay
        // pattern). The overlay is snapshotted and its lock dropped
        // before the live key resolution below touches the filesystem.
        let config = self.config_arc();
        #[cfg(any(test, feature = "testing"))]
        let extra = self.test_extra_projects.lock().clone();
        #[cfg(not(any(test, feature = "testing")))]
        let extra: Vec<LoadedProject> = Vec::new();
        let projects: Vec<&LoadedProject> = config.projects.iter().chain(extra.iter()).collect();
        // Every project's live catalog key is resolved before the catalog
        // lock is taken: `live_catalog_key_for` resolves the key through
        // `live_project_key_for_path`, which canonicalizes the project path
        // on the filesystem and yields the worker's queued tasks to another
        // thread for that walk (block_in_place) when on a multi-threaded
        // runtime, and this synchronous read runs on async transport paths, so
        // no workspace mutex is held across it. The catalog lock then covers
        // only the HashMap lookups and the bounded cloning of the owned
        // session info. The prior per-iteration acquire/drop showed up as the
        // dominant hot spot in the home roster read under projects with ~14
        // entries.
        let catalog_keys: Vec<ProjectKey> = projects
            .iter()
            .map(|project| ProjectKey::new(Self::live_catalog_key_for(project)))
            .collect();
        let sessions_by_project: Vec<Vec<SessionView>> = {
            let catalog = self.catalog.lock();
            catalog_keys
                .iter()
                .map(|catalog_key| {
                    catalog
                        .get(catalog_key)
                        .map(|entries| {
                            entries
                                .iter()
                                .map(|info| SessionView {
                                    session: forge_primitives::SessionId::new(
                                        info.session_id.clone(),
                                    ),
                                    label: info.summary.clone(),
                                    is_open: open_sessions.contains(&info.session_id),
                                    last_activity: Some(
                                        UNIX_EPOCH + Duration::from_millis(info.last_modified),
                                    ),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect()
        };
        let mut views = Vec::with_capacity(projects.len());
        for (project, sessions) in projects.iter().zip(sessions_by_project) {
            views.push(ProjectView {
                key: ProjectKey::new(project.project_key.clone()),
                name: project.name.clone(),
                org: project.org.clone(),
                path: project.path.clone(),
                display_path: project.display_path.clone(),
                accounts: project.accounts.clone(),
                fallback_accounts: project.fallback_accounts.clone(),
                has_model: project.model.is_some(),
                sessions,
            });
        }
        views
    }

    /// The handoff trigger this seat runs under: the project's table over the
    /// top-level one, with the defaults under both.
    pub(crate) fn handoff_policy_for(&self, slot: &SessionSlot) -> crate::config::HandoffPolicy {
        let project = self.project_for_slot(slot).and_then(|project| project.handoff);
        let config = self.config_arc();
        crate::config::HandoffPolicy::resolve(&config.handoff, project.as_ref())
    }

    /// Validate that `name` matches a project in `forge.toml`. Used
    /// by callers (e.g. the server's boot) to fail fast on an unknown
    /// CLI positional arg before setup, rather than surface the
    /// same error later via [`Self::get_agent_handle`].
    pub fn validate_project_name(&self, name: &str) -> Result<(), WorkspaceError> {
        self.find_project_by_name(name).map(|_| ())
    }

    /// Stamp [`ORCHESTRATOR_DELEGATION_PREAMBLE`] onto an orchestrator
    /// session's launch settings. No-op for a thread.
    fn apply_orchestrator_delegation(
        settings: &mut SessionLaunchSettings,
        kind: crate::protocol::SessionKind,
    ) {
        if matches!(kind, crate::protocol::SessionKind::Orchestrator) {
            settings.delegation_preamble = Some(ORCHESTRATOR_DELEGATION_PREAMBLE.to_owned());
        }
    }

    /// The slot a spawn fills, from the role its caller stated. The label
    /// is used as given: a thread must never be resolved through the
    /// registry, which answers with the orchestrator's slot once its entry is
    /// gone, and nothing recovers either answer from the key's shape - a
    /// key that looks like a thread is not evidence, and a project named
    /// name once classified a seat as a thread for exactly that reason.
    /// The slot a spawn's role states under `project`. The one source
    /// for both a session's tool surface and its address, so the two
    /// cannot disagree.
    fn slot_for_spawn(
        role: &crate::protocol::SpawnRole,
        project: &LoadedProject,
    ) -> crate::SessionSlot {
        match role {
            crate::protocol::SpawnRole::Orchestrator => {
                crate::SessionSlot::orchestrator(&project.org, &project.name)
            }
            crate::protocol::SpawnRole::Thread { label, .. } => {
                crate::SessionSlot::thread(&project.org, &project.name, label)
            }
        }
    }

    /// Hands out the `Arc<AgentHandle>` for the requested session,
    /// spawning the underlying Agent lazily if it isn't already pooled.
    /// Idempotent - repeated calls for the same target return the same
    /// handle (no second subprocess). `settings` only apply to the
    /// spawn; subsequent calls reuse the existing Agent and ignore the
    /// parameter.
    ///
    /// Each fresh spawn runs the gateway's account selection and
    /// stamps the chosen account's env onto the spawned `claude`
    /// subprocess, so it talks to the gateway listener rather than
    /// upstream. Selection state lives in the in-memory usage cache;
    /// nothing about account choice is persisted across forge
    /// launches.
    ///
    /// Workspace does not track which handle the caller is "using" -
    /// that's the caller's concern.
    /// `role` is what the caller states this session to be. There is no
    /// keyless form: a role forge cannot state is one it would have to
    /// guess from the live-thread registry, which answers with the orchestrator's
    /// slot for a thread whose entry is gone.
    pub fn get_agent_handle(
        self: &Arc<Self>,
        target: SessionTarget,
        settings: SessionLaunchSettings,
        role: &crate::protocol::SpawnRole,
    ) -> Result<Arc<AgentHandle>> {
        self.get_agent_handle_at_key(target, settings, None, role, true, SpawnFreshness::Inferred)
    }

    /// Like [`Self::get_agent_handle`] but takes the key the caller
    /// already resolved, so the pool entry lands under the same key the
    /// caller announced. `None` for callers that have not resolved one.
    ///
    /// `role` is what the caller states this spawn to be. It is the one
    /// source for both the tool surface and the slot's label, so a thread
    /// cannot be handed an orchestrator's tool surface or an orchestrator's address.
    ///
    /// `freshness` decides whether this spawn starts a fresh occupant or
    /// resumes the seat's stored conversation; a fresh occupant clears the
    /// seat's cached vault read approvals at registration.
    ///
    /// `reopen` is the opening door's word: a user's click, the boot wave
    /// and a cron wake open the seat they name, while the heal's recovery
    /// of a death must leave a seat the reader closed shut.
    pub(crate) fn get_agent_handle_at_key(
        self: &Arc<Self>,
        target: SessionTarget,
        mut settings: SessionLaunchSettings,
        resolved_key: Option<SessionSlot>,
        role: &crate::protocol::SpawnRole,
        reopen: bool,
        freshness: SpawnFreshness,
    ) -> Result<Arc<AgentHandle>> {
        // Every session forge launches passes through here, so the tools
        // forge has replaced are denied at this one point rather than at
        // each spawn entry - a fourth entry cannot forget them. The role
        // states the kind, and the slot it is checked against below cannot
        // disagree with it.
        let spawn_kind = match role {
            crate::protocol::SpawnRole::Orchestrator => crate::protocol::SessionKind::Orchestrator,
            crate::protocol::SpawnRole::Thread { .. } => crate::protocol::SessionKind::Thread,
        };
        // `interactive` is passed as `true` because this point cannot know
        // it, and the question denial must not be decided wrongly here: a
        // thread's own spawn writes that name when the flag calls for it,
        // and the merge below leaves it in place.
        crate::spawn::apply_blocked_tools(&mut settings, spawn_kind, true);
        // A shutdown is tearing sessions down and starts none: a session
        // that began behind its drain would sit outside the set the exit
        // waits on, and its tree would outlive forge.
        if self.is_shutting_down() {
            return Err(forge_sdk::Error::Connection {
                reason: "forge is shutting down; no new session can start".to_owned(),
            }
            .into());
        }
        // The boot gate is a spawn precondition, not just a launchpad
        // decoration: a child stamped before the listener is bound
        // points at a base URL nothing answers.
        if !self.gateway_ready.load(std::sync::atomic::Ordering::Acquire) {
            return Err(forge_sdk::Error::Connection {
                reason: format!(
                    "the gateway listener on port {} is not ready; the boot gate is shut, so \
                     the session would be stamped at a base URL nothing serves",
                    self.gateway_port
                ),
            }
            .into());
        }
        // The caller may already have resolved the slot - the spawn
        // handlers do, because the bucket they announce under
        // `Spawning` has to be the one the child connects under.
        let session_slot = match resolved_key {
            Some(slot) => slot,
            None => self.resolve_slot(&target)?,
        };
        #[cfg(any(test, feature = "testing"))]
        if let Some(probe) = self.spawn_lookup_probe.lock().clone() {
            probe();
        }
        // The engine is stamped from the SETTLED project below, inside the
        // reload guard's answer: a stamp read here would come from before
        // the resolution loop's wait, and a reload straddling the spawn
        // would pair the old engine with the new project's model and
        // account - one launch running a binary no key names today.
        // The id the child runs under. `--session-id` and `--resume` are
        // the CLI's own arguments and stay ids; the store row records it
        // under the slot before the child starts, so a restart resolves
        // the same occupant from the same slot.
        let stored = self.stored_resume_id(&session_slot, settings.force_new)?;
        let resuming = stored.is_some();
        // **A fresh occupant replaces the seat's occupant; it does not
        // continue it.** The seat's cached vault read approvals belong to
        // the occupant that parked them, so a fresh spawn clears them at
        // registration rather than carrying them over.
        let fresh_occupant = match freshness {
            SpawnFreshness::Fresh => true,
            SpawnFreshness::Resume => false,
            SpawnFreshness::Inferred => match &target {
                SessionTarget::FreshInProject { .. } => true,
                SessionTarget::Session(_) => false,
                SessionTarget::Default | SessionTarget::Named(_) => !resuming,
            },
        };
        // One shared config dir: every account's child reads the same
        // MCP servers, plugins and settings, so the per-account dir is
        // gone along with the field that carried it.
        let account_dir = self.config_dir.clone();

        // Fast path: cache hit, but only while a session task still
        // consumes the slot. A pooled handle a task has left behind
        // answers nothing - the seat takes no prompt and no child starts -
        // and handing it back made every later spawn fast-path a seat that
        // could never start again (#2683).
        let pooled = {
            let pool = self.pool.lock();
            pool.get(&session_slot)
                .map(|existing| (Arc::clone(&existing.handle), existing.session_id.clone()))
        };
        if let Some((existing, session_id)) = pooled {
            if self.pooled_handle_has_task(&session_slot) {
                // **A spawn that loses the seat still ends the window it
                // named** (rule B's corollary): nothing will adopt this
                // attempt now, and an unowned window would hold its prompts
                // for ever.
                if let Some(intended) = stored.as_deref() {
                    self.settle_window_named_for(&session_slot, intended);
                }
                return Ok(existing);
            }
            tracing::info!(
                target: "forge_workspace::workspace",
                event_name = "pooled_handle_without_task",
                slot = %session_slot.display(),
                occupant = %session_id,
                "a pooled handle has no session task behind it; rebuilding the session",
            );
            self.release_session_if_current(&session_slot, &existing);
            #[cfg(any(test, feature = "testing"))]
            if let Some(probe) = self.spawn_rebuild_probe.lock().clone() {
                probe();
            }
        }

        // Resolve which account this spawn lands under: the walk over
        // the accounts declaring the project's model, which is the same
        // walk the gateway runs on a session's first request. Both the
        // project and its model are required - without a project there
        // is no org, no pin and no model for the walk to run over, and
        // an unregistered spawn would hand the child the account's real
        // credential and a direct base URL.
        // Resolving a project and selecting its account reads two different
        // snapshots (the config and the pool). A reload between them would
        // pair an old pin with the new pool, so the generation is read
        // before and re-checked after; a straddled resolution retries.
        let (project, account_key, config) = loop {
            let generation = self.reload_generation.load(std::sync::atomic::Ordering::Acquire);
            if !generation.is_multiple_of(2) {
                // The swap holds `reload_gate` from odd to even, so taking it
                // is waiting for the generation to settle - no spin.
                drop(self.reload_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                continue;
            }
            let config = self.config_arc();
            let Some(project) = self.project_for_target_in(&config, &target) else {
                return Err(WorkspaceError::SpawnResolvesToNoProject {
                    slot: session_slot.display(),
                }
                .into());
            };
            // The role and the slot are two statements of the same thing -
            // the tool surface comes from the first and the address from
            // the second - so a caller that states them differently is
            // refused rather than handed a thread's address with an orchestrator's
            // tools.
            if Self::slot_for_spawn(role, &project) != session_slot {
                return Err(WorkspaceError::SpawnRoleSlotDisagree {
                    role: role.clone(),
                    slot: session_slot.display(),
                }
                .into());
            }
            // The gateway's walk is the one place a session's account is
            // decided: it looks the org's pin up, filters cooling accounts
            // and walks the accounts declaring the model. The spawn only
            // registers the answer, and that registration is what binds.
            let Some(model) = project.model.as_deref() else {
                return Err(WorkspaceError::ProjectModelMissing {
                    project: project.name.clone(),
                    org: project.org.clone(),
                }
                .into());
            };
            let account_key = self.select_account_for_project(&project, model)?;
            let settled = self.reload_generation.load(std::sync::atomic::Ordering::Acquire);
            if Self::resolution_held(generation, settled) {
                break (project, account_key, config);
            }
        };
        #[cfg(any(test, feature = "testing"))]
        if let Some(probe) = self.spawn_bind_probe.lock().clone() {
            probe();
        }
        // The engine for this launch: one snapshot from the guard settled on
        // decides the binary, the model and the account together. A thread
        // whose own record names an engine carries it on the role, and that
        // outranks the config - the spawn argument beats the project's key,
        // the project's key beats the org's, and an absent one falls through
        // exactly as before. A `/new`, `/resume` or handoff re-spawns on a
        // pooled handle instead and is stamped in
        // `stamp_respawn_overrides`; between the two, every launch carries
        // the engine this spawn resolved - the role's engine when the
        // thread's record named one, else the project's setting.
        let stated_engine = match role {
            crate::protocol::SpawnRole::Orchestrator => None,
            crate::protocol::SpawnRole::Thread { engine, .. } => {
                engine.map(|engine| forge_agent::client::EngineSetting {
                    engine,
                    scope: forge_agent::client::EngineScope::SpawnArgument,
                })
            }
        };
        Self::stamp_engine_setting(stated_engine.as_ref().or(Some(&project.engine)), &mut settings);
        // The launch's cwd and documents root come from the same settled
        // project snapshot the account and engine came from, so a reload
        // cannot pair an old cwd with a new root. The documents root is
        // assigned for every target here: a caller's pre-loop value may come
        // from another config generation, and the thread targets would
        // otherwise carry it. A relative config dir derives no absolute root,
        // so the field is cleared rather than stamped.
        // Remembering the root waits for the pool-insert commit below so a
        // refused or raced spawn cannot overwrite or erase another attempt's
        // remembered root.
        let documents_root = self.launch_documents_root_for(Some(&project));
        settings.documents_root.clone_from(&documents_root);
        let launch_cwd = project.path.clone();
        // The account and model checks have passed, so this spawn is
        // committed: record the id its orchestrator will run under, either the
        // one the store held or the one minted for the orchestrator.
        // Nothing is written before this point -
        // a refusal ahead of it would pin an id no child ever adopts,
        // and the next boot would resume onto it.
        // **One rollback for everything between the id record and the pool
        // insert.** Any refusal in between - the loader, a missing project,
        // the bind - would otherwise leave a live-looking domain handle and
        // an id no child ever adopted.
        let mut rollback = SpawnRollback {
            workspace: Arc::clone(self),
            slot: session_slot.clone(),
            stored: stored.clone(),
            // Read before the spawn's own `idle` write, so a refusal puts
            // back the state the row held rather than the one the spawn set.
            prior_seat_state: self.stored_seat_state(&session_slot),
            domain_created: false,
            armed: true,
        };
        // **The opening door is the caller's word.** Naming a closed
        // project, or a wake that names it, runs this path with `reopen`
        // set and the seat it starts is open; every other seat-state write,
        // the heal's included, leaves a closed row closed.
        let session_id = self.record_spawn_id(&session_slot, stored.clone(), reopen);

        // Slow path: spawn a fresh Agent bound to the workspace's
        // shared config_dir. The Agent stores it as a typed field;
        // every in-process accessor (oauth, settings, catalog scans)
        // reads it from there, and the spawned `claude` subprocess
        // inherits it as `CLAUDE_CONFIG_DIR` so each session reads/
        // writes the right account's user-data tree.
        let account_env = self.accounts.env(&account_key).unwrap_or_default();
        apply_project_permission_mode(Some(&project), &mut settings);
        let project_permission_mode = Some(project.permission_mode);
        // The project env merges BEFORE the gateway registers: the
        // stamp must land last, or a project env carrying a
        // base-url key would point the child away from the listener
        // while it still holds the dummy credential - the silent bypass
        // the stamp exists to close, reopened one layer up.
        let merged_env = session_env_for(&project, &account_env);
        // Stamp the child's env from the registration: the base URL
        // names this listener, the credential the child holds is a
        // dummy, and the real one stays in the gateway. The binding is
        // published at the pool commit below and reverted if the launch
        // fails, so a refused or raced spawn leaves no binding behind.
        let registration = self.accounts.provider(&account_key).map(|provider| {
            forge_gateway::binding::Registration {
                org: project.org.clone(),
                project: project.name.clone(),
                session: session_id.clone(),
                account: account_key.clone(),
                provider,
            }
        });
        let mut session_env = match &registration {
            Some(registration) => forge_gateway::binding::Bindings::registration_env(
                registration,
                &self.gateway_listener_url(),
                &merged_env,
            )
            .into_map(),
            None => merged_env,
        };
        if let Some(model) = project.model.as_ref() {
            session_env.insert(SUBAGENT_MODEL_VARIABLE.to_owned(), model.clone());
            if let Some(parameters) = config.models.get(model) {
                stamp_model_parameters(parameters, &mut session_env);
            }
        }
        apply_project_model(Some(&project), &mut settings);

        // Hoist DomainSession creation to BEFORE Agent::spawn. A caller
        // may have registered one at `session_key` already (the cron
        // and gotify delivery paths register a thread's domain before
        // its spawn); reuse it when present so the registrant keeps its
        // handle reference. Otherwise create
        // fresh with conn = None and update post-Agent::spawn at line
        // ~470.
        let (domain_arc, domain_created) = {
            let mut handles = self.domain_handles.lock();
            // A DomainSession is often already registered at
            // `session_key` (the cron and gotify delivery paths register
            // a thread's domain before dispatching its spawn). Reuse it,
            // so whoever registered it keeps the handle reference it was
            // given; otherwise create fresh with conn = None and fill
            // the handle in after `Agent::spawn`. A handle this spawn
            // created is removed again if the bind refuses.
            if let Some(existing) = handles.get(&session_slot).cloned() {
                (existing, false)
            } else {
                let fresh = Arc::new(Mutex::new(DomainSession::new(session_slot.clone(), None)));
                handles.insert(session_slot.clone(), Arc::clone(&fresh));
                (fresh, true)
            }
        };
        rollback.domain_created = domain_created;
        // Carry `--new` onto the domain so a project orchestrator's
        // Connected-time respawn skips the store lookup and brings its
        // threads up fresh alongside the fresh orchestrator.
        domain_arc.lock().spawned_force_new = settings.force_new;
        // The boot wave's restart note belongs to this spawn only when it
        // actually resumed; a fresh spawn (`--new` included) clears what a
        // previous spawn left.
        domain_arc.lock().pending_orchestrator_resume_note =
            resume_kick_for(resuming, settings.resume_kick.take());
        // The effort this spawn asked for, so a session whose hook has
        // not reported one yet still answers with the level it runs at.
        domain_arc.lock().configured_effort =
            crate::domain_session::configured_effort_from_settings(&settings);
        // The mode, the same way: forge stamps its effective default into
        // the launch settings, so this is the mode the session was spawned
        // in rather than a guess.
        domain_arc.lock().configured_permission_mode =
            crate::domain_session::configured_permission_mode_from_settings(&settings);
        // The non-default engine the launch resolved, for the session
        // page's header: the built-in `forge` engine draws nothing, so it
        // is filtered here rather than off the launch the spawn error reads.
        domain_arc.lock().configured_engine = settings
            .engine
            .as_ref()
            .filter(|setting| setting.engine != forge_agent::client::Engine::Forge)
            .map(|setting| setting.engine);
        // Carry the row's provenance the same way: the tag-write
        // rollback runs long after this spawn returned and needs to know
        // whether the row it would delete is this spawn's to take.
        domain_arc.lock().spawn_wrote_row =
            matches!(role, crate::protocol::SpawnRole::Thread { wrote_row: true, .. });

        // Build the per-session `forge` MCP server. ONE server name;
        // tool surface depends on whether this spawn is for a project
        // orchestrator or a thread. Both kinds reach any other session by its
        // slot; an orchestrator additionally gets the four verbs that act on its
        // own project (spawn / despawn / update / capacity). See
        // `crate::protocol::SessionKind` for the rationale.
        // One source for both answers: the slot's label decides the kind,
        // so a thread's tool surface and a thread's address cannot
        // disagree.
        let session_kind = if session_slot.is_orchestrator() {
            crate::protocol::SessionKind::Orchestrator
        } else {
            crate::protocol::SessionKind::Thread
        };
        let forge_server = {
            let workspace_facade = crate::mcp::peers::facade::ProdWorkspaceFacade::from_arc(self);
            let threads_facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(self);
            let browser_facade = crate::mcp_host::browser::ProdBrowserFacade::from_workspace(self);
            let terminal_facade =
                crate::mcp_host::terminal::ProdTerminalFacade::from_workspace(self);
            let documents_facade =
                crate::mcp_host::documents::ProdDocumentFacade::from_workspace(self);
            let review_facade = crate::mcp::review::facade::ProdReviewFacade::from_arc(self);
            let cron_tools = self.cron_tools(session_slot.clone());
            let gotify_facade = crate::mcp::gotify::facade::ProdGotifyFacade::from_arc(self);
            let slack_tools = self.slack_tools(session_slot.clone());
            let settings_facade = crate::mcp_host::settings::ProdSettingsFacade::from_arc(self);
            let tasks_facade = crate::mcp::tasks::facade::ProdTasksFacade::from_arc(self);
            let systemone_facade = self.systemone.read().as_ref().map(|client| {
                forge_system_one::tools::facade::ProdSystemOneFacade::new(Arc::clone(client))
                    .into_arc()
            });
            let families = match role {
                crate::protocol::SpawnRole::Orchestrator => crate::mcp::McpFamily::all(),
                crate::protocol::SpawnRole::Thread { mcp_families, .. } => {
                    crate::mcp::resolve_mcp_families(mcp_families.as_deref())
                }
            };
            crate::mcp::build_forge_server(
                crate::mcp::ForgeServerFacades {
                    workspace: workspace_facade,
                    threads: threads_facade,
                    browser: browser_facade,
                    terminal: terminal_facade,
                    documents: documents_facade,
                    review: review_facade,
                    cron: cron_tools,
                    gotify: gotify_facade,
                    slack: Some(slack_tools),
                    settings: settings_facade,
                    tasks: tasks_facade,
                    systemone: systemone_facade,
                    voice: self.voice_service(),
                    vault: self.vault.read().as_ref().map(|_| {
                        // The family owns the facade and the tools; the host
                        // hands it a weak reference to itself and the registry
                        // its calls park in, so the family never keeps the
                        // workspace alive.
                        let host: Arc<dyn forge_tools::vault::VaultHost> = self.clone();
                        let facade: Arc<dyn forge_tools::vault::VaultFacade> =
                            Arc::new(forge_tools::vault::ProdVaultFacade::new(
                                Arc::downgrade(&host),
                                Arc::clone(&self.vault_asks),
                            ));
                        Arc::new(forge_tools::vault::VaultTools::new(facade, session_slot.clone()))
                            as Arc<dyn forge_mcp::ToolProvider>
                    }),
                },
                &families,
                &session_slot,
                session_kind,
            )
        };
        record_session_tool_surface(
            &session_slot,
            session_slot.is_orchestrator(),
            &forge_server.tool_names(),
        );

        #[cfg(any(test, feature = "testing"))]
        {
            // The stand-in below replaces the call the server would have been
            // handed to, so this is the only way a test sees the one the spawn
            // composed.
            *self.test_spawn_server.lock() = Some(forge_server.clone());
        }
        let spawn_agent = || {
            forge_agent::Agent::spawn(
                account_dir.clone(),
                Some(account_key.0.clone()),
                vec![("forge".to_owned(), forge_server)],
                session_env,
            )
        };
        // A test that installed a stand-in reads the settings this spawn
        // hands its child, which nothing else can observe.
        #[cfg(any(test, feature = "testing"))]
        let handle = self.take_test_spawn_handle().unwrap_or_else(spawn_agent);
        #[cfg(not(any(test, feature = "testing")))]
        let handle = spawn_agent();
        let arc = Arc::new(handle);
        // A project-rooted target (`Default` / `Named`) resumes the
        // project's orchestrator session when its row holds an id, and starts a
        // fresh session under a minted one otherwise. The id is the
        // CLI's argument, so it is named here rather than derived.
        //
        // The launch command is only prepared here and sent inside the pool
        // commit block, after the gateway binding is published: a refused
        // spawn starts no child, and a launched child can never request
        // before its binding exists. Each cwd is resolved from its own
        // source before the pool lock is taken: the settled project's path
        // for a project-rooted launch, the thread's stated cwd or the
        // project's for a thread launch, or the slot's resume cwd (empty
        // when none resolves).
        let launch = match target {
            SessionTarget::Default | SessionTarget::Named(_) => {
                Self::apply_orchestrator_delegation(&mut settings, session_kind);
                let cwd = launch_cwd.to_string_lossy().to_string();
                if resuming { SpawnLaunch::ResumeOrNew { cwd } } else { SpawnLaunch::New { cwd } }
            }
            SessionTarget::Session(slot) => {
                SpawnLaunch::Resume { cwd: self.resume_cwd_for_slot_in(&slot, &project, &config) }
            }
            SessionTarget::FreshInProject { cwd, .. } => {
                // Threadspawn: a fresh session in the tree the spawn
                // resolved - its own `cwd` when it stated one, else the
                // project's. Skip the orchestrator-resume path so each thread
                // runs under the id its caller already minted and
                // recorded.
                let cwd = cwd.map_or_else(
                    || launch_cwd.to_string_lossy().to_string(),
                    |cwd| cwd.to_string_lossy().into_owned(),
                );
                SpawnLaunch::New { cwd }
            }
        };
        let send_launch = |handle: &forge_agent::AgentHandle,
                           session_id: &str,
                           settings: SessionLaunchSettings| {
            match launch {
                SpawnLaunch::New { cwd } => {
                    handle.new_session(Some(session_id.to_owned()), cwd, settings)
                }
                SpawnLaunch::Resume { cwd } => {
                    handle.resume_session(session_id.to_owned(), cwd, settings)
                }
                SpawnLaunch::ResumeOrNew { cwd } => {
                    handle.resume_or_new_session(session_id.to_owned(), cwd, settings)
                }
            }
        };

        // Insert: a concurrent caller's live session wins the slot and hands
        // its handle back (ours drops at end-of-scope); an entry whose task
        // is gone is stale and this spawn replaces it. Single-user scope
        // makes the race effectively impossible, so the check is about the
        // stale entry a crashed task left, not about two live spawns.
        //
        // **A session may not bind to a project the config no longer holds,
        // nor to an account a save removed.** A save's identity diff and this
        // bind are serialized on the settings write lock: for a project,
        // either the save lands first (this refuses, and the handle drops at
        // end of scope) or the session is pooled first (the save's guard sees
        // it and refuses). An account removal refuses a pooled session only
        // while its usage probe is loading; otherwise the pooled session stays
        // bound and keeps working on the retired account. Without the checks
        // below, a spawn resolving mid-save leaves a session running off every
        // roster, or bound to an account the config no longer declares.
        let (cmd_rx, teardown_done, replaced_sender) = {
            let _settings = self.settings_write.lock();
            let held = self.config_arc();
            // **A save that has landed but that the watcher has not reloaded
            // yet is not in `held`.** The file's own fingerprint says the
            // config moved; the file's projects and accounts are then the
            // set a bind must check, or a spawn in the reload window binds to
            // a project or account the reload is about to remove.
            let path = self.config_path();
            let text = std::fs::read_to_string(&path).ok();
            let current = match text
                .as_ref()
                .filter(|text| crate::config::fingerprint_of(text) != held.raw_fingerprint)
            {
                Some(text) => Some(crate::config::load_from_text(path, text)?),
                None => None,
            };
            let fresh = current.as_ref().unwrap_or(held.as_ref());
            let present = fresh.projects.iter().any(|project| {
                project.org == session_slot.org() && project.name == session_slot.project()
            });
            if !present {
                // The guard rolls this spawn's side effects back on the way
                // out, or the project reads live for ever and a boot resumes
                // onto a transcript that never existed.
                return Err(WorkspaceError::SpawnResolvesToNoProject {
                    slot: session_slot.display(),
                }
                .into());
            }
            // **A session may not bind to an account the config no longer
            // holds either.** A removal's save and this bind are serialized
            // on the same settings write lock, and pool retirement waits for
            // the watcher's reload: the fresh file answers a save that landed
            // but has not reloaded, and the pool's ordered keys answer a
            // reload that retired the account after this spawn selected it.
            let account_gone = current.as_ref().is_some_and(|fresh| {
                !fresh.accounts.iter().any(|account| account.display_name == account_key.0)
            }) || !self.accounts.ordered_account_keys().contains(&account_key);
            if account_gone {
                return Err(WorkspaceError::SpawnAccountRemoved {
                    slot: session_slot.display(),
                    account: account_key.0.clone(),
                }
                .into());
            }
            let mut pool = self.pool.lock();
            // **A non-opening spawn stops at a close that landed after its
            // own start.** The heal's `fire` reads `Closed` before it
            // calls in, and the close can still land while the spawn
            // resolves its account. Checked here, in the block that
            // inserts the pool entry under the same lock the close's
            // release takes: the close either writes `Closed` before this
            // read (refused now) or removes the entry this spawn inserts.
            if !reopen
                && matches!(
                    self.stored_seat_state(&session_slot),
                    Some(crate::store::sessions::SeatState::Closed)
                )
            {
                arc.kill_process_group();
                return Err(
                    WorkspaceError::SeatClosedDuringSpawn { slot: session_slot.display() }.into()
                );
            }
            if let Some(existing) = pool.get(&session_slot) {
                // A concurrent spawn won the slot: its handle is the one to
                // hand back, but only while a task consumes it. A handle
                // whose task is gone is this spawn's to replace, the same
                // stale entry the fast path refuses above. **Race-only**: the
                // fast path reads the same state, so no single-threaded test
                // can reach this branch without a seam; it exists for the
                // entry another spawn inserted while this one built a handle.
                if self.pooled_handle_has_task(&session_slot) {
                    rollback.armed = false;
                    let winner = Arc::clone(&existing.handle);
                    drop(pool);
                    // **The named spawn that loses still ends its window**
                    // (rule B's corollary): settlement is outside the seat
                    // lock so the close cannot run under it.
                    if let Some(intended) = stored.as_deref() {
                        self.settle_window_named_for(&session_slot, intended);
                    }
                    return Ok(winner);
                }
            }
            // **Registered before the entry is visible, so a pooled handle
            // never exists without a task behind it.** The teardown signal
            // and the command sender are what a later spawn reads as "a task
            // consumes this slot"; inserting the pool entry first left a
            // window where a concurrent spawn released the winner and both
            // tasks ran (#2683). The order is the invariant and no test can
            // observe its violation: the entry goes in last, under the lock
            // the readers take. A shutdown here starts no session; no child
            // has been launched yet.
            let Some(teardown_done) = self.mint_session_teardown(&session_slot) else {
                arc.kill_process_group();
                return Err(forge_sdk::Error::Connection {
                    reason: "forge is shutting down; the session was not started".to_owned(),
                }
                .into());
            };
            // **The binding is published before the child is launched.**
            // A child that requests the moment it starts already finds its
            // route bound, and a refused spawn starts no child. On a launch
            // error the publication is reverted exactly - a closed tombstone
            // stays one - and the teardown signal answers so the slot reads
            // as no live task.
            let was_closed = registration.as_ref().is_some_and(|registration| {
                self.gateway.bindings.is_closed(
                    &registration.org,
                    &registration.project,
                    &registration.session,
                )
            });
            if let Some(registration) = registration.as_ref() {
                self.gateway.bindings.bind_registration(registration);
            }
            tracing::info!(
                target: "forge_workspace::account",
                event_name = "spawn_bound_to_account",
                slot = %session_slot.display(),
                session_id = %session_id,
                account = %account_key.0,
                "spawn bound to account",
            );
            if let Err(error) = send_launch(&arc, &session_id, settings) {
                if let Some(registration) = registration.as_ref() {
                    if was_closed {
                        self.gateway.bindings.close(
                            &registration.org,
                            &registration.project,
                            &registration.session,
                        );
                    } else {
                        self.gateway.bindings.unbind(
                            &registration.org,
                            &registration.project,
                            &registration.session,
                        );
                    }
                    self.gateway.clear_pending_model_rebind(
                        &registration.org,
                        &registration.project,
                        &registration.session,
                    );
                }
                let _ = teardown_done.send_replace(true);
                return Err(error.into());
            }
            // **A fresh occupant starts with an empty approval cache, and
            // so does a seat whose last pre-connect attempt failed.** The
            // clear sits inside the pool lock at registration, before the
            // new sender and pool entry are visible: a dying occupant that
            // still owned the slot when the spawn was admitted cannot fence
            // it off, and no concurrent spawn can register between the clear
            // and the successor's entry. The failed-attempt record is
            // consumed here for a resume spawn too, because the dying task
            // may not reach its own fenced clear until after this successor
            // is live. A resume spawn with no failed predecessor keeps the
            // seat's approvals.
            let failed_pre_connect = self.take_failed_pre_connect_attempt(&session_slot);
            if fresh_occupant || failed_pre_connect {
                self.clear_vault_seat_approvals(&session_slot);
            }
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<Command>();
            let replaced_sender =
                self.command_senders.lock().insert(session_slot.clone(), cmd_tx).is_some();
            // **The task becomes the closer of the window its spawn was
            // started under, recorded before the pool entry is visible.**
            // The entry is the signal a losing spawn's fast path reads, so
            // the adoption must already be in the windows state when any
            // loser can see it - the state machine's Open -> Adopted
            // transition happens ahead of the race it guards (#3225, W1).
            //
            // **This ordering is stated, not pinned by a test** (#3225, E).
            // No deterministic seam exists: the pool guard is held across
            // both lines, so a settler that reads the entry blocks on the
            // same lock until the adoption beside it has landed, and no
            // single-threaded test can observe the reverse order. Reverting
            // the two lines keeps every test green, which is why the
            // invariant lives here as a claim a reader can check rather than
            // as a test that would fail.
            // **The remembered root lands at the commit point**, beside the
            // pool insert and under the same lock: a loser returns before
            // here without touching the winner's value, and an armed
            // rollback never runs after this line.
            self.remember_documents_root(&session_slot, documents_root.as_deref());
            self.record_adoption(&session_slot, &session_id, &domain_arc);
            pool.insert(
                session_slot.clone(),
                PooledAgent {
                    handle: Arc::clone(&arc),
                    account: account_key.clone(),
                    permission_mode: project_permission_mode,
                    registration: registration.clone(),
                    session_id: session_id.clone(),
                },
            );
            // The session is pooled: its id and domain are its own now.
            rollback.armed = false;
            (cmd_rx, teardown_done, replaced_sender)
        };
        if replaced_sender {
            tracing::info!(
                target: "forge_workspace::workspace",
                event_name = "orphaned_command_sender_replaced",
                slot = %session_slot.display(),
                "a command sender had no live task behind it; the rebuilt session takes the slot",
            );
        }
        {
            // `domain_arc` was hoisted above the spawn. Stamp the live
            // `Arc<AgentHandle>` onto its `conn` slot
            // now that the handle exists. Whoever holds the
            // `Arc<Mutex<...>>` from before the spawn keeps reading
            // from the same one - no second `domain_session_for`
            // round-trip after the spawn lands.
            domain_arc.lock().conn = Some(Arc::clone(&arc));
            let domain = Arc::clone(&domain_arc);
            let task = SessionTask {
                key: session_slot,
                handle: Arc::clone(&arc),
                command_rx: cmd_rx,
                domain,
                update_tx: self.update_tx.clone(),
                // Every spawn now emits Connected on its first connect:
                // nothing replaces a live session's agent in-process any
                // more, so there is no SessionReplaced case to seed.
                connected_once: false,
                workspace: Arc::downgrade(self),
                // Filled by the first `Connected`, which is where this task
                // is handed the history it can later replay.
                compaction_count: 0,
                successor: None,
                teardown_done: Some(teardown_done),
            };
            let span = tracing::info_span!(
                "session_task",
                slot = %task.key.display(),
            );
            tokio::spawn(task.run().instrument(span));
        }

        Ok(arc)
    }

    /// Crate-internal accessor for the boot-time loading task to
    /// drive `LoadingState` transitions on the workspace's account
    /// map. Not exposed beyond the crate - the field stays private
    /// so only intentional callers reach in.
    pub(crate) fn account_pool(&self) -> &forge_gateway::AccountPool {
        &self.accounts
    }

    /// The gateway's bind failure, if the listener could not start.
    /// The launchpad surfaces this instead of "loading accounts" so a
    /// dead bind does not read as an endless wait.
    pub fn gateway_bind_error(&self) -> Option<String> {
        self.gateway_bind_error.lock().clone()
    }

    /// Whether the gateway listener has bound its port. The preflight
    /// screen's gateway row renders this.
    pub fn gateway_ready(&self) -> bool {
        self.gateway_ready.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The port the gateway's listener binds.
    pub fn gateway_port(&self) -> u16 {
        self.gateway_port
    }

    /// The base URL children are stamped with: the listener's BOUND
    /// address, not the config-derived one - the config names the port
    /// that was asked for, the listener names the port that was bound,
    /// and the stamp must carry the one that answers.
    fn gateway_listener_url(&self) -> String {
        match self.gateway_url.lock().clone() {
            Some(url) => url,
            // Unreachable behind the boot gate: the gate is open only
            // after the listener stored its bound address.
            None => format!("http://127.0.0.1:{}", self.gateway_port),
        }
    }

    /// `true` when every `[[accounts]]` entry has reached a terminal
    /// `LoadingState` AND the gateway's listener is bound. The boot wave
    /// and the cron spawn path gate on this - spawning while an account
    /// is still resolving means the walk runs over a partial map, and
    /// spawning before the listener is bound stamps a base URL nothing
    /// answers - and a view reads it for its accounts card. Public so a
    /// view can read the pool's settledness without reaching into the
    /// crate-private account map.
    pub fn all_accounts_loaded(&self) -> bool {
        self.accounts.all_loaded() && self.gateway_ready.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether a spawn in `project_key` would find an account: the
    /// gateway's walk over the project's declared model, which is what a
    /// spawn runs and what a project row's refusal reads. `false` for a
    /// project without a model, or one whose org serves nothing it
    /// declares, which is the refusal a row draws.
    pub fn project_would_bind(&self, project_key: &ProjectKey) -> bool {
        let Some(project) = self.project_for_key(project_key) else {
            return false;
        };
        let Some(model) = project.model.as_deref() else {
            return false;
        };
        self.gateway.select_for(&project.org, model).is_ok()
    }

    /// The cooling that would refuse a spawn in `project_key`, or `None`
    /// when a spawn would find an account.
    ///
    /// Matches the walk's budget failure alone, rather than taking any
    /// error, because that failure is the one carrying a reset to wait
    /// for - and only a refusal that clears on its own is owed a
    /// deferral. The walk's other failure is the config-level one, and
    /// `forge.toml` refuses a project whose model no account in its org
    /// serves (`ProjectModelUndeclared`), so it is not reachable from a
    /// loaded config today. Keep the match narrow anyway: an empty walk
    /// with nothing to wait for must fail as before rather than retry
    /// forever, and this is the line that says so.
    pub(crate) fn project_walk_cooling(&self, project_key: &ProjectKey) -> Option<ProjectCooling> {
        let project = self.project_for_key(project_key)?;
        let model = project.model.as_deref()?;
        match self.gateway.select_for(&project.org, model) {
            Err(forge_gateway::SelectFailure::BudgetExhausted { tried, org, model, reset_in }) => {
                Some(ProjectCooling { org, model, tried, reset_in })
            }
            _ => None,
        }
    }

    /// Snapshot of `(AccountKey display name, LoadingState)` pairs in
    /// declaration order, read by the accounts surface. The order
    /// matches `forge.toml`'s `[[accounts]]` declarations so the rows
    /// sit next to the user's mental model of which-account-is-which.
    pub fn account_loading_snapshot(&self) -> Vec<AccountLoadingRow> {
        self.accounts
            .account_names()
            .into_iter()
            .map(|display_name| {
                let key = AccountKey(display_name.clone());
                let last_error = self.accounts.usage_error(&display_name);
                let retry_after = self.accounts.next_probe_after(&key);
                let auth = self.accounts.auth(&display_name);
                AccountLoadingRow {
                    display_name,
                    state: self.accounts.loading_state(&key),
                    last_error,
                    retry_after,
                    auth: auth.unwrap_or(crate::views::AccountAuth::Token),
                    at_cap: self.accounts.is_saturated(&key),
                    cooling: self.gateway.is_cooling(&key),
                }
            })
            .collect()
    }

    /// The account pool as a view draws it: the rows the home snapshot
    /// carries, and the payload [`SessionUpdate::AccountsChanged`] pushes.
    ///
    /// **One builder for both paths**, so a client folding the frame and a
    /// client reading the snapshot draw the same pool.
    pub fn account_pool_view(&self) -> crate::views::AccountPoolView {
        let loading = self.account_loading_snapshot();
        let usage = loading
            .iter()
            .map(|row| crate::views::AccountUsageView {
                display_name: row.display_name.clone(),
                snapshot: self.usage_for(&row.display_name),
            })
            .collect();
        crate::views::AccountPoolView {
            loading,
            all_loaded: self.all_accounts_loaded(),
            gateway: crate::views::AccountGatewayView {
                ready: self.gateway_ready(),
                port: self.gateway_port(),
                bind_error: self.gateway_bind_error(),
            },
            usage,
        }
    }

    /// The account name back, when that account is saturated or bailed:
    /// the walk takes one of those only when nothing else in the pin
    /// declares the project's model, so a spawn landing there is worth
    /// saying out loud. `None` when it has room, and for an unknown name.
    pub(crate) fn degraded_account_name(&self, account: &str) -> Option<String> {
        let key = AccountKey(account.to_owned());
        let degraded = self.accounts.is_saturated(&key)
            || self.accounts.loading_state(&key) == forge_gateway::LoadingState::Bailed;
        degraded.then(|| account.to_owned())
    }

    /// The `forge.toml` this workspace loaded. Preflight names it as
    /// one of the two ways past an account that will not authenticate;
    /// an edit applies to new work as the file changes. The other is
    /// repairing the account's own credentials, which a poller picks up
    /// in place without one.
    pub fn config_path(&self) -> PathBuf {
        crate::config::forge_data_dir(&self.config_dir).join("forge.toml")
    }

    /// The config dir this workspace owns: `forge.toml`'s parent dir, and
    /// the dir every session's child runs under, so a session's transcript
    /// lives in its `projects/` tree.
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// forge's machine-local app-support base, or the boot failure that left
    /// it unresolved.
    ///
    /// **The one answer for every caller that needs it**: the dictation
    /// preflight, the shared inbox and anything else machine-local read it
    /// here rather than resolving the platform dir again. Hard rule 14: no
    /// cwd fallback, and a failure is reported rather than substituted.
    pub fn app_support_dir(&self) -> Result<PathBuf, String> {
        app_support_answer(self.app_support.as_deref(), self.app_support_error.as_deref())
    }

    /// Per-model dictation progress for the preflight screen. Empty
    /// `models` means `[dictate] enabled` is false and preflight has no
    /// Dictation section to draw.
    pub fn dictate_snapshot(&self) -> crate::dictate::DictateSnapshot {
        self.dictate.state.snapshot.lock().clone()
    }

    /// Where the dictation models land. `None` when the platform has no
    /// usable cache directory and none was configured.
    pub fn dictate_models_dir(&self) -> Option<PathBuf> {
        self.config_arc().dictate.models_dir()
    }

    /// The connection that was streaming a take for `key` has gone: a take
    /// still CAPTURING is DROPPED, not submitted - its audio feed went with
    /// the connection and no stop can ever finalise it, so stopping it now
    /// spends nothing further on it.
    ///
    /// **A take the reader already submitted is left to land**, whether its
    /// runner reached the transcribing phase or the decision is still
    /// waiting in its channel (`LiveRecording::submitting`, stated where the
    /// stop is dispatched and where the runner finalises a capture cap or a
    /// truncation). Its words are the seat's until they are sent,
    /// and the transport folds the landing into the seat's composer whether
    /// or not a connection hears the frame - so the record re-hands them
    /// (`carried`) to the page that comes back: a reload, a phone that
    /// resumed, a reconnect (#1360). Cancelling one here threw away words
    /// the reader spoke because the connection that carried the stop
    /// happened to close while the transcript was still running.
    ///
    /// Only a take by THIS connection is closed: an entry with no sink
    /// is not a connection's to close, and a take that ended with
    /// another one started since is not this connection's to close. The
    /// seat is free the moment this returns, and a submitted take moved to
    /// the finishing list does not hold the next one back - a new recording
    /// only waits on the live map - so a client that reconnects and starts
    /// again is not refused by the take it left behind. An Escape stop still
    /// routes to a finishing take (`DictateRuntime::stop_channel_for`).
    ///
    /// Answers whether an ABANDON was delivered to a capture: a channel that
    /// already holds an ending took nothing here, so the caller's line must
    /// not call the take dropped.
    pub fn dictate_close(&self, key: &SessionSlot, initiator: u64) -> bool {
        let mut runtime = self.dictate.runtime.lock();
        let ours = runtime
            .recordings
            .get(key)
            .is_some_and(|live| live.sink.is_some() && live.initiator == Some(initiator));
        if !ours {
            return false;
        }
        if runtime.recordings.get(key).is_some_and(|live| live.submitting) {
            // **The reader submitted: the take is finalising.** It moves to
            // the finishing list here, so the seat is free for the next take
            // at once and an Escape still routes to it; its runner's own move
            // is then a no-op.
            runtime.finish_submitting(key, initiator);
            return false;
        }
        let Some(take) = runtime.recordings.remove(key) else {
            return false;
        };
        // `false` is the abandon the runner already honours for Esc: the
        // capture is released and its audio is transcribed no further. A
        // channel nobody is reading yet still takes the value.
        take.stop.try_send(false).is_ok()
    }

    /// The dictate axes in force: `forge.toml` over the crate's own
    /// defaults. What a capturing client starts on and resets to.
    pub fn dictate_axes(&self) -> crate::dictate::DictateAxes {
        self.config_arc().dictate.axes()
    }

    /// Push one frame of client-captured audio into the seat's live take,
    /// answering whether the samples were kept.
    ///
    /// **The take must be `initiator`'s own.** A frame carries no seat, and
    /// a seat's live take can be another connection's - decision 3's own
    /// scenario, where a client whose start was refused still has its
    /// microphone open for the frames already on the wire - so a push from
    /// any other connection is dropped rather than landing in someone
    /// else's dictation. `false` also means the seat has no live take
    /// (never started, refused, or already resolved) or the take has
    /// stopped (the cap, or the speaker let go). A caller drops the frame
    /// rather than holding it, because the take's own answer is what a
    /// reader sees either way.
    pub fn dictate_push(&self, key: &SessionSlot, samples: &[f32], initiator: Option<u64>) -> bool {
        let runtime = self.dictate.runtime.lock();
        runtime.frame_sink_for(key, initiator).is_some_and(|sink| sink.push_mono(samples))
    }

    /// Fetch, verify and load the dictation models. One task per forge
    /// run, started beside the account loaders; a no-op when dictation
    /// is switched off.
    ///
    /// **This is the prewarm the run keeps resident**: the engine it parks
    /// in the state serves every take, so a press pays no model load, and
    /// the task it runs on is spawned rather than awaited, so none of the
    /// fetch, the verify or the load is on the boot path. The one event it
    /// writes says which of the two ended it.
    ///
    /// The active models are resolved first - the config key or the compiled
    /// pin, per role - and the resolution's failure is the same stop a failed
    /// fetch is, naming the config key that could not be answered.
    pub fn start_dictate_preflight(self: &Arc<Self>) {
        // Before the gate below, so the flag reads "the wave asked for the
        // prewarm" and a second call cannot start a second one.
        if self.dictate_preflight_started.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let settings = self.config_arc().dictate.clone();
        if !settings.enabled {
            return;
        }
        let state = Arc::clone(&self.dictate.state);
        let this = Arc::clone(self);
        let updates = self.update_sender();
        let span = tracing::info_span!("dictate_preflight");
        tokio::spawn(
            async move {
                let started = std::time::Instant::now();
                let resolved = match this.resolve_active(&settings).await {
                    Ok(resolved) => resolved,
                    Err(message) => {
                        tracing::warn!(
                            event_name = "dictate_prewarm_failed",
                            failure = %message,
                            "no dictation model is resident; a take will be refused"
                        );
                        state.fail(crate::dictate::DictateFailure::Other { message }, None);
                        let models = this.dictate_models();
                        let _ = updates.send(SessionUpdate::DictateModelsChanged { models });
                        return;
                    }
                };
                state.set_active(&resolved);
                // The models read's rows move with the resolution: a role
                // the config key names is not the pin it read a moment ago.
                let models = this.dictate_models();
                let _ = updates.send(SessionUpdate::DictateModelsChanged { models });

                let cfg = crate::dictate::preflight_config(&settings, &resolved, this.as_ref());
                crate::dictate::run_dictate_preflight(cfg, Arc::clone(&state)).await;
                // `run_dictate_preflight` parks the engine in the state
                // only on success, and every failure path ends the run,
                // so a held engine is the whole availability signal.
                if state.engine.lock().is_some() {
                    let files: Vec<&str> =
                        resolved.iter().map(|(_, model)| model.spec.file.as_str()).collect();
                    tracing::info!(
                        event_name = "dictate_prewarm_ready",
                        elapsed_ms = started.elapsed().as_millis(),
                        models = ?files,
                        "the dictation models are resident; a take pays no load"
                    );
                    // A variant the config resolved from the feed is on
                    // disk now: record it so the models read and the bench
                    // see it.
                    this.record_resolved_installs(&resolved);
                    let _ = updates.send(SessionUpdate::DictateAvailability);
                } else if let Some(failure) = &state.snapshot.lock().failure {
                    // The screen carries this for a view; the log is where a
                    // headless run reads it.
                    if failure.is_cancelled() {
                        tracing::debug!(
                            event_name = "dictate_prewarm_cancelled",
                            "the prewarm was stopped before it finished"
                        );
                    } else {
                        tracing::warn!(
                            event_name = "dictate_prewarm_failed",
                            failure = ?failure,
                            "no dictation model is resident; a take will be refused"
                        );
                    }
                }
            }
            .instrument(span),
        );
    }

    /// Resolve `project_key` to the per-session chip the Projects pane
    /// renders next to each row: the account a spawn in it would land
    /// on, and that account's current visual-state category. Returns
    /// `None` when the project is unknown, declares no model, or its
    /// org serves nothing it declares.
    ///
    /// The walk is per org and model, so every row in a project shows
    /// the same account - which is what a spawn does.
    ///
    /// State derivation:
    /// - `LoadingState::Bailed` splits by the recorded failure class,
    ///   the same split the account rows render: auth failures
    ///   (`Unauthorized` / `Expired`) -> `SessionChipState::Bailed`
    ///   (red with a `⚠ ` prefix); transient classes and an unrecorded
    ///   bail -> `Degraded` (warning yellow, the pollers heal it).
    /// - `Ready` + any usage window at the cap (the same
    ///   `is_saturated` signal the walk demotes an account for) ->
    ///   `AtCap` (yellow; the session still spawns but will throttle).
    /// - Every account serving the model inside a rotation cooldown ->
    ///   `RateLimited`, naming the account whose cooldown lifts first:
    ///   the one the first spawn after the thaw lands on. The walk still
    ///   refuses a spawn; only this read looks past the cooldown.
    /// - Otherwise -> `Normal` (DIM; default chip).
    pub fn session_chip_for(&self, project_key: &ProjectKey) -> Option<SessionChipInfo> {
        let project = self.project_for_key(project_key)?;
        let model = project.model.as_deref()?;
        let account_key = match self.gateway.select_for(&project.org, model) {
            Ok(key) => key,
            Err(forge_gateway::SelectFailure::BudgetExhausted { .. }) => {
                let key = self.gateway.cooling_account_serving(&project.org, model)?;
                return Some(SessionChipInfo {
                    account_name: key.0,
                    state: SessionChipState::RateLimited,
                });
            }
            Err(_) => return None,
        };

        let loading = self.accounts.loading_state(&account_key);
        let saturated = self.accounts.is_saturated(&account_key);
        let last_error = self.accounts.usage_error(&account_key.0);

        let state = match loading {
            forge_gateway::LoadingState::Bailed => match last_error {
                Some(
                    forge_gateway::UsageFetchStatus::Unauthorized
                    | forge_gateway::UsageFetchStatus::Expired,
                ) => SessionChipState::Bailed,
                _ => SessionChipState::Degraded,
            },
            forge_gateway::LoadingState::Ready if saturated => SessionChipState::AtCap,
            _ => SessionChipState::Normal,
        };

        Some(SessionChipInfo { account_name: account_key.0, state })
    }

    /// The account the gateway walks for a project's declared model,
    /// with the walk's failures turned into the vocabulary a spawn
    /// reports.
    fn select_account_for_project(
        &self,
        project: &LoadedProject,
        model: &str,
    ) -> Result<AccountKey, anyhow::Error> {
        use forge_gateway::SelectFailure;
        self.gateway.select_for(&project.org, model).map_err(|failure| match failure {
            SelectFailure::NoEligibleAccount { org, model } => {
                WorkspaceError::NoAccountServesProjectModel {
                    project: project.name.clone(),
                    org,
                    model,
                    accounts: project
                        .accounts
                        .iter()
                        .chain(project.fallback_accounts.iter())
                        .cloned()
                        .collect::<Vec<String>>()
                        .join(", "),
                }
                .into()
            }
            SelectFailure::BudgetExhausted { org, model, reset_in, .. } => {
                WorkspaceError::AllAccountsCooling {
                    project: project.name.clone(),
                    org,
                    model,
                    seconds: reset_in.as_secs(),
                }
                .into()
            }
            SelectFailure::UnknownOrg { org } => anyhow::anyhow!(
                "project '{}' names org '{org}', which the gateway holds no pin for",
                project.name
            ),
        })
    }

    /// Spawn one boot-time loading task per `[[accounts]]` entry in
    /// `forge.toml`. Each task runs the per-account loading state
    /// machine (in the crate-private `account_loader` module) until
    /// the account reaches a terminal `LoadingState` (`Ready` or
    /// `Bailed`). Called once at startup, replacing the older
    /// "single-probe-then-poll" boot model with the explicit loading
    /// gate that the launchpad now consults via
    /// `AccountStateMap::all_loaded()`.
    pub fn start_account_loading_tasks(self: &Arc<Self>) {
        for key in self.accounts.ordered_account_keys() {
            let span = tracing::info_span!("account_loading", account = %key.0);
            let weak = Arc::downgrade(self);
            tokio::spawn(
                async move {
                    crate::account_loader::run_account_loading(key, weak).await;
                }
                .instrument(span),
            );
        }
    }

    /// Enqueue a thread kick on the dispatcher channel (#259). The
    /// drainer task fires one `Command::Prompt` per
    /// `KICK_DISPATCH_INTERVAL`, so simultaneous boot-time kicks
    /// across a team of N threads spread out as N × INTERVAL instead
    /// of all hitting Anthropic's per-IP burst limit in the same tick.
    ///
    /// Send errors (channel closed - workspace has shut down) are
    /// logged at `error` because they signal a kick was dropped after
    /// `maybe_kick_thread_on_connected` already decided to send. The
    /// thread stays idle in that case; this is rare in practice
    /// (workspace shutdown drains all sessions before the kick path
    /// could fire), but the log line preserves diagnosability.
    pub(crate) fn enqueue_kick(&self, request: KickRequest) {
        if let Err(err) = self.kick_dispatcher_tx.send(request) {
            tracing::error!(
                target: "forge_workspace::workspace",
                error = %err,
                "enqueue_kick: channel closed (workspace shutting down?); kick dropped",
            );
        }
    }

    /// Spawn the thread-kick drainer task (#259). Takes the receiver
    /// out of `kick_dispatcher_rx_slot` and starts a tokio task that
    /// loops on `recv()`, calls
    /// [`Self::dispatch_forged_prompt`] for each request, then sleeps
    /// `KICK_DISPATCH_INTERVAL` before the next pull.
    ///
    /// Call once at construction, AFTER `Workspace::new` returns and
    /// the result is Arc-wrapped (mirrors `start_account_loading_tasks`
    /// / `start_usage_poller` shape). Subsequent calls find the slot
    /// empty and no-op, so a caller's programming error can't
    /// duplicate the drainer.
    ///
    /// The drainer holds an `Arc::downgrade(self)` so the task exits
    /// cleanly when the workspace is dropped: each `upgrade()` returns
    /// `None` and the loop breaks. No explicit shutdown signal needed.
    pub fn start_kick_dispatcher(self: &Arc<Self>) {
        let Some(mut rx) = self.kick_dispatcher_rx_slot.lock().take() else {
            tracing::debug!(
                target: "forge_workspace::workspace",
                "start_kick_dispatcher called more than once; ignoring",
            );
            return;
        };
        let weak = Arc::downgrade(self);
        let span = tracing::info_span!("kick_dispatcher");
        tokio::spawn(
            async move {
                while let Some(req) = rx.recv().await {
                    let Some(workspace) = weak.upgrade() else {
                        return; // Workspace dropped; exit cleanly.
                    };
                    let session_key = req.slot.clone();
                    if let Err(err) =
                        workspace.dispatch_forged_prompt(&session_key, req.prompt_body)
                    {
                        tracing::error!(
                            target: "forge_workspace::workspace",
                            slot = %session_key.display(),
                            error = ?err,
                            "kick dispatcher: dispatch failed; kick dropped",
                        );
                    }
                    // Drop the Arc before sleeping so the workspace
                    // isn't held alive across the interval.
                    drop(workspace);
                    tokio::time::sleep(KICK_DISPATCH_INTERVAL).await;
                }
            }
            .instrument(span),
        );
    }

    /// Bind the gateway's inference listener and open the boot gate
    /// once the port is ours. Called once at boot, from the server's
    /// startup. On success the launchpad's gate opens; on failure
    /// the gate STAYS SHUT and every spawn attempt
    /// are refused at the spawn entries with the reason attached - the
    /// refusal is the protection, not the log line.
    pub fn start_gateway_listener(self: &Arc<Self>) {
        let port = self.gateway_port;
        let weak = Arc::downgrade(self);
        self.supervisor.spawn("gateway_listener", forge_supervise::Policy::Never, move || {
            let weak = weak.clone();
            async move {
                let Some(workspace) = weak.upgrade() else { return };
                match forge_gateway::listener::GatewayListener::bind(port).await {
                    Ok(listener) => {
                        *workspace.gateway_url.lock() = Some(listener.local_url());
                        workspace.gateway_ready.store(true, std::sync::atomic::Ordering::Release);
                        workspace.announce_accounts_changed();
                        tracing::info!(
                            target: "forge_workspace::workspace",
                            port,
                            "gateway listener bound",
                        );
                        let handler: Arc<dyn forge_gateway::listener::RouteHandler> =
                            workspace.gateway.clone();
                        listener.run(handler).await;
                    }
                    Err(error) => {
                        *workspace.gateway_bind_error.lock() = Some(error.to_string());
                        workspace.announce_accounts_changed();
                        tracing::error!(
                            target: "forge_workspace::workspace",
                            error = %error,
                            "the gateway listener could not start; the boot gate stays shut and \
                             spawn attempts are refused until forge restarts",
                        );
                    }
                }
            }
        });
    }

    /// Whether this is the only live forge on the machine: no other config
    /// dir's lock is held.
    ///
    /// **A boot may change shared app-support state only when this is true.**
    /// The test beside the store tests pins the peer case.
    ///
    /// **The app-support tree is machine-wide**, so a boot that changes
    /// something shared in it - the browser host's per-version prune - has
    /// to establish this first, or it deletes a peer's state.
    pub fn sole_instance(&self) -> bool {
        match self.app_support.as_deref() {
            Some(base) => !crate::single_instance::another_instance_running(&self.config_dir, base),
            None => false,
        }
    }

    /// Announce the roster on every rotation change: a cooldown a live 429
    /// starts (a write the gateway publishes) and the clock-driven thaw
    /// after it (which no write announces, so this task sleeps to it).
    ///
    /// **A project row's `would_bind` is derived from the selection walk**,
    /// so both moments change what the home draws with nothing else to hang
    /// an update on. Started once at boot; the registry makes a second call
    /// a no-op, since a second watcher would double every frame.
    pub fn start_rotation_announcer(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        // **The subscribe happens before the member starts**, so a cooldown
        // written between this call and the driver's first poll is seen.
        let rotation = self.gateway.rotation_watch();
        self.supervisor.spawn(
            "rotation_announcer",
            forge_supervise::Policy::backoff(),
            move || {
                let weak = weak.clone();
                let mut rotation = rotation.clone();
                async move {
                    let Some(workspace) = weak.upgrade() else { return };
                    drop(workspace);
                    loop {
                        let Some(workspace) = weak.upgrade() else { return };
                        let thaw =
                            workspace.gateway.soonest_cooldown_end(std::time::SystemTime::now());
                        drop(workspace);
                        match thaw {
                            None => {
                                // Nothing is cooling: the next wake is a write.
                                if rotation.changed().await.is_err() {
                                    return;
                                }
                            }
                            Some(end) => {
                                let wait = end
                                    .duration_since(std::time::SystemTime::now())
                                    .unwrap_or(std::time::Duration::ZERO);
                                // A cooldown that started or was replaced restarts
                                // the sleep; the thaw itself ends it.
                                tokio::select! {
                                    () = tokio::time::sleep(wait) => {}
                                    changed = rotation.changed() => {
                                        if changed.is_err() {
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                        let Some(workspace) = weak.upgrade() else { return };
                        workspace.announce_accounts_changed();
                    }
                }
            },
        );
    }

    /// Spawn the background account-usage poller on the interval
    /// `[usage] poll_seconds` resolves to (60 s by default). Fetches
    /// OAuth usage for every `[[accounts]]` entry via the per-
    /// account config-dir's credentials file (no Agent spawn
    /// required), writes each result into `AccountStateMap.by_key`.
    /// The session page draws its 5h/7d utilization from that cache,
    /// and the gateway's account selection reads it too.
    ///
    /// Called once at boot, AFTER `start_account_loading_tasks`
    /// (which subsumed the old `spawn_initial_account_probe` in #246).
    /// The supervisor's registry is the idempotency: a second call while
    /// the poller is running is a no-op, so a caller's programming error
    /// can't multiply the poll rate.
    pub fn start_usage_poller(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let poll_interval = self.config_arc().usage_poll_interval;
        let span = tracing::info_span!("usage_poller");
        self.supervisor.spawn("usage_poller", forge_supervise::Policy::backoff(), move || {
            let weak = weak.clone();
            let span = span.clone();
            async move {
                // Skip the immediate-fire tick: the boot-time loading
                // tasks (`start_account_loading_tasks`, #246) already
                // drove the live probes. Firing again right away would
                // burn another round of Anthropic-side per-IP rate-
                // limiter capacity for no gain. First tick of this
                // interval lands one poll interval after boot.
                let mut interval = tokio::time::interval_at(
                    tokio::time::Instant::now() + poll_interval,
                    poll_interval,
                );
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let Some(workspace) = weak.upgrade() else {
                        return; // Workspace dropped; exit cleanly.
                    };
                    // A reload's `[usage] poll_seconds` lands on the tick
                    // after it, so the loop never holds a stale interval.
                    let configured = workspace.config_arc().usage_poll_interval;
                    if configured != interval.period() {
                        interval = tokio::time::interval_at(
                            tokio::time::Instant::now() + configured,
                            configured,
                        );
                        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    }
                    workspace.refresh_account_usage_once().await;
                }
            }
            .instrument(span)
        });
    }

    /// One pass of the usage poller: fetch OAuth usage for every
    /// configured account in parallel, write each result back to
    /// `AccountStateMap`. Per-account fetch errors are logged at
    /// `warn` so persistent auth failures (revoked token, expired
    /// refresh, missing credentials file) surface in default log
    /// output. Snapshot-mapping errors stay at `debug` because they
    /// indicate a response-shape drift rather than something the
    /// user needs to act on. Public so tests can drive a
    /// deterministic refresh without waiting for the poll tick.
    pub async fn refresh_account_usage_once(self: &Arc<Self>) {
        // Skip accounts inside an active backoff window - a recent
        // probe failed and re-probing now would just re-trip the same
        // rate limit. `scheduler_should_probe` ORs the backoff gate
        // (`should_probe_now`) with the one-shot reset-clear override
        // hook (`has_just_cleared_cap_window`): cold-cache accounts
        // probe immediately, and a snapshot whose resets_at moment has
        // passed gets a fresh probe via the override even if the
        // backoff timer is still active.
        let entries = self.accounts.probe_entries();

        // Disarm any account where the override hook was the deciding
        // factor (should_probe_now was false but the hook said yes).
        // One-shot semantics: each successful probe arms the hook once
        // via set_usage; the override fires once, and subsequent
        // stale-reset state respects the backoff schedule until a
        // fresh snapshot lands.
        let due: Vec<AccountKey> = entries.iter().map(|(key, _, _)| key.clone()).collect();
        self.accounts.disarm_backoff_overrides(&due);
        // Sequential probes. Anthropic's `/api/oauth/usage` endpoint
        // has a per-IP burst limit; parallel spawns trip the limit
        // and produce HTTP 429s even well under the user's own quota.
        // Serial execution staggers requests by per-probe latency
        // (~hundreds of ms), within the configured poll interval (60 s
        // by default).
        let mut any_success = false;
        for (key, provider, env) in entries {
            // The backend owns the probe; an auth failure surfaces and
            // the account stays bailed until the credential heals.
            let fetch_result = crate::provider_probe::probe_via_backend(provider, &env).await;
            match fetch_result {
                Ok(snapshot) => {
                    self.record_usage_success(&key, snapshot);
                    any_success = true;
                }
                Err(forge_gateway::ProbeError::Unmappable(message)) => {
                    self.accounts.set_last_error(
                        &key,
                        forge_gateway::UsageFetchStatus::Other,
                        None,
                    );
                    // This arm writes the pool too: `set_last_error` moves
                    // `last_error` and the re-probe instant, both of which
                    // cross on the account row. A pass whose only write is
                    // this one would otherwise announce nothing.
                    self.announce_accounts_changed();
                    tracing::debug!(
                        target: "forge_workspace::account",
                        account = %key.0,
                        error = %message,
                        "usage_poll snapshot mapping failed",
                    );
                }
                Err(err) => {
                    let status = classify_oauth_usage_error(&err);
                    // Pull the server-provided Retry-After out of the
                    // 429 variant so the next probe schedules against
                    // Anthropic's actual reset time rather than our
                    // local guess.
                    let retry_after = match &err {
                        forge_gateway::ProbeError::Fetch(
                            forge_primitives::usage::oauth::OauthUsageError::RateLimited {
                                retry_after,
                                ..
                            },
                        ) => *retry_after,
                        _ => None,
                    };
                    self.accounts.set_last_error(&key, status, retry_after);
                    // A 429 is a reading even though it heals nothing: keep
                    // its windows so the rail can say which one is spent.
                    if let Some(snapshot) = err.rate_limited_snapshot() {
                        self.accounts.set_limit_reading(&key, snapshot.clone());
                    }
                    self.announce_accounts_changed();
                    // Branch the log message by error class so anyone
                    // reading triage logs gets the right framing.
                    // The previous shape said "persistent failures
                    // usually mean stale OAuth credentials" for every
                    // error variant - which misclassified 429
                    // rate-limits (a transient Anthropic throttle) as
                    // an auth/credentials issue and sent users hunting
                    // for /login problems that didn't exist.
                    let message: &str = match status {
                        forge_gateway::UsageFetchStatus::RateLimited => {
                            "usage_poll fetch rate-limited by Anthropic; sub-second Retry-After is treated as 'no hint' and we back off exponentially"
                        }
                        forge_gateway::UsageFetchStatus::Expired
                        | forge_gateway::UsageFetchStatus::Unauthorized => {
                            // The probe's own snapshot, not the state map: a
                            // reload can move the map between the probe and
                            // this log.
                            auth_repair_hint(forge_gateway::auth_for(provider, &env))
                        }
                        forge_gateway::UsageFetchStatus::NetworkFailed => {
                            "usage_poll fetch failed with network error; will retry on next tick"
                        }
                        forge_gateway::UsageFetchStatus::Other => {
                            "usage_poll fetch failed with unhandled error class; see error field for details"
                        }
                    };
                    // A 429 is a healthy poller meeting its rate limit,
                    // which the backoff above already handles; the other
                    // classes mean the account's figures are missing for
                    // a reason someone may need to fix.
                    if matches!(status, forge_gateway::UsageFetchStatus::RateLimited) {
                        tracing::debug!(
                            target: "forge_workspace::account",
                            account = %key.0,
                            error = %err,
                            retry_after_secs = ?retry_after.map(|d| d.as_secs()),
                            status = ?status,
                            "{message}",
                        );
                    } else {
                        tracing::warn!(
                            target: "forge_workspace::account",
                            account = %key.0,
                            error = %err,
                            retry_after_secs = ?retry_after.map(|d| d.as_secs()),
                            status = ?status,
                            "{message}",
                        );
                    }
                }
            }
        }

        // Persist the snapshot to disk so the next forge launch's usage
        // reads have seed data even if Anthropic 429s the first probe.
        // Skipped when no probe succeeded this round -
        // no point rewriting the file with the same contents.
        if any_success {
            let snapshots = self.accounts.snapshots_for_cache();
            let account_count = snapshots.len();
            // A redb write is a small mmap'd transaction, not the old
            // load-merge-write of a TOML file, so it runs inline on the
            // held store handle like the cron + gotify writes do.
            if let Some(db) = self.db.lock().as_ref() {
                crate::account_cache::store(db, &snapshots);
            }
            tracing::info!(
                target: "forge_workspace::account_cache",
                event_name = "account_cache_written",
                accounts = account_count,
                "usage cache updated in the store after a successful poll round",
            );
        }
    }

    /// Write one successful poll result. A healed account is
    /// immediately eligible for new spawns: the walk reads the state
    /// map directly, so there is nothing to recompute. Existing
    /// sessions keep the account they bound to.
    pub(crate) fn record_usage_success(
        &self,
        key: &AccountKey,
        snapshot: forge_primitives::usage::UsageSnapshot,
    ) {
        use forge_gateway::LoadingState;
        let previous = self.accounts.usage(&key.0);
        let was_loading = self.accounts.loading_state(key);
        let was_error = self.accounts.usage_error(&key.0);
        let healed = was_loading == LoadingState::Bailed;
        // A window at the cap with a reset ahead is proven exhaustion:
        // the gateway cools the account until that reset and every
        // bound session re-selects. Read off the incoming snapshot -
        // the pre-write pool state is the stale one.
        let probe_reset_at = snapshot
            .binding_reset_at()
            .and_then(|reset| reset.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs());
        self.accounts.set_usage(key, snapshot);
        if let Some(reset_at) = probe_reset_at {
            self.gateway.report_probe_limit(key, Some(reset_at));
        }
        if healed {
            tracing::info!(
                target: "forge_workspace::account",
                event_name = "account_healed",
                account = %key.0,
                outcome = "ready",
                "Bailed -> Ready on a clean usage poll; the walk serves it for new sessions",
            );
        }
        // A poll that found the figures already held is no news, and
        // announcing it costs every home subscriber a full read for an
        // answer that cannot differ. Everything the wire carries is
        // compared: the loading state, the last probe failure (a success
        // after a transient failure clears it, and the figures can be
        // identical; its hold-down instant is cleared with it, so the error
        // is the whole of that change), and the usage's own fields.
        // `fetched_at` is the one exclusion - it records when the reading
        // was taken rather than what it says, and it moves on every probe.
        let moved = was_loading != self.accounts.loading_state(key)
            || was_error != self.accounts.usage_error(&key.0)
            || match (&previous, &self.accounts.usage(&key.0)) {
                (Some(before), Some(after)) => !before.same_usage(after),
                (None, None) => false,
                _ => true,
            };
        if moved {
            self.announce_accounts_changed();
        }
    }

    /// The newest usage reading the pool holds for an account, by display
    /// name: a rate-limited response's windows when one landed after the
    /// last successful probe, else that probe's snapshot. `None` while the
    /// account has reported nothing. A view renders the 5h / 7d bars from
    /// this reading.
    pub fn usage_for(&self, display_name: &str) -> Option<forge_primitives::usage::UsageSnapshot> {
        self.accounts.latest_reading(display_name)
    }

    /// The account the gateway is serving `key`'s session with right
    /// now, which a re-selection may have moved off the spawn-time
    /// pick. The lookup goes through the pooled registration: bindings
    /// are keyed by the segment the child's base URL was stamped with,
    /// which is the id the occupant runs under.
    pub fn bound_account_for(&self, key: &SessionSlot) -> Option<AccountKey> {
        let (org, project, session) = {
            let pool = self.pool.lock();
            let registration = pool.get(key).and_then(|entry| entry.registration.as_ref())?;
            (registration.org.clone(), registration.project.clone(), registration.session.clone())
        };
        self.gateway.bindings.binding_for(&org, &project, &session)
    }

    /// Move the seat's gateway binding onto an account that declares
    /// `model` when the bound account does not: a `/model` switch must
    /// move the binding, since the forward gate refuses a bound account
    /// that does not declare the request's model. An open segment with no
    /// binding gets bound to a declarer at switch time. `session` is the
    /// id the task's occupant runs under at execution time, which after a
    /// queued `/new` or `/resume` is the successor's segment rather than
    /// the registration's route-time value. A model no org account
    /// declares leaves the binding as it was, and a switch whose every
    /// attempt loses the binding to concurrent writers leaves it to
    /// whatever the concurrent writer set; the CLI's first request for the
    /// model then faces the gateway's bound-model gate: a bound declarer
    /// serves, a bound non-declaring account answers 503, and an unbound
    /// segment selects and binds a declarer, answering 503 when no
    /// eligible declarer exists (none declared, all cooling, or all still
    /// loading or retired; an unknown org answers 404); whichever account
    /// the request settles on, a missing or unusable credential answers 503.
    /// A rebind or fresh bind is recorded by the gateway; the seat rolls
    /// it back (or unbinds it again) when the CLI refuses the model.
    pub(crate) fn rebind_gateway_for_model(&self, key: &SessionSlot, session: &str, model: &str) {
        let org = key.org();
        let project = key.project();
        match self.gateway.rebind_session_for_model(org, project, session, model) {
            forge_gateway::forward::ModelRebind::Rebound { from, to } => tracing::info!(
                target: "forge_workspace::account",
                event_name = "set_model_rebound_account",
                slot = %key.display(),
                org = %org,
                project = %project,
                model = %model,
                from_account = %from.0,
                to_account = %to.0,
                "the model switch rebound the seat to an account declaring the model",
            ),
            forge_gateway::forward::ModelRebind::Bound { to } => tracing::info!(
                target: "forge_workspace::account",
                event_name = "set_model_bound_account",
                slot = %key.display(),
                org = %org,
                project = %project,
                model = %model,
                to_account = %to.0,
                "the model switch bound the unbound seat to an account declaring the model",
            ),
            forge_gateway::forward::ModelRebind::NoDeclarer => tracing::debug!(
                target: "forge_workspace::account",
                event_name = "set_model_no_declaring_account",
                slot = %key.display(),
                org = %org,
                model = %model,
                "no account in the org declares the model; the gateway refuses the request as before",
            ),
            forge_gateway::forward::ModelRebind::Contended => tracing::debug!(
                target: "forge_workspace::account",
                event_name = "set_model_rebind_contended",
                slot = %key.display(),
                org = %org,
                project = %project,
                model = %model,
                "concurrent binding changes kept moving the seat; the switch did not rebind",
            ),
            forge_gateway::forward::ModelRebind::Kept
            | forge_gateway::forward::ModelRebind::Closed => {}
        }
    }

    /// Roll back a pending `/model` rebind on the segment `session` names
    /// when the CLI refuses `model`: the slot carries the org and project
    /// the binding is keyed by. A rebind is restored to its previous
    /// account; a switch that bound an unbound segment is unbound again.
    /// A late failure for a previous occupant rolls back only its own
    /// segment (which cleanup may have cleared), never the current
    /// occupant's.
    pub(crate) fn rollback_model_rebind(&self, key: &SessionSlot, session: &str, model: &str) {
        let org = key.org();
        let project = key.project();
        let Some(rollback) = self.gateway.rollback_model_rebind(org, project, session, model)
        else {
            return;
        };
        match rollback {
            forge_gateway::forward::ModelRollback::Restored { from, to } => tracing::info!(
                target: "forge_workspace::account",
                event_name = "set_model_rebind_rolled_back",
                slot = %key.display(),
                org = %org,
                project = %project,
                model = %model,
                from = %from.0,
                to = %to.0,
                "the model switch failed; the seat is bound to its previous account again",
            ),
            forge_gateway::forward::ModelRollback::Unbound { from } => tracing::info!(
                target: "forge_workspace::account",
                event_name = "set_model_rebind_unbound",
                slot = %key.display(),
                org = %org,
                project = %project,
                model = %model,
                from = %from.0,
                "the model switch failed; the seat is unbound again",
            ),
        }
    }

    /// Stamp the engine the seat's launch runs on onto a launch.
    ///
    /// **A thread's own record is the first source**: a thread spawned with
    /// its own `engine` argument keeps that engine for every re-spawn, so a
    /// project key moved in between does not move it. Every other seat -
    /// and every orchestrator - resolves the config. A launch settings that arrived
    /// carrying an engine of its own is overwritten, so a spawn never runs a
    /// binary no key and no spawn argument names; a config that names
    /// nothing overwrites it with the built-in `forge`.
    ///
    /// `project` is the loaded project `slot` names - [`Self::project_for_slot`]
    /// for the slot - passed in so a caller holding one config snapshot
    /// answers both this and the documents root from it. A project whose org
    /// or name does not match the slot is treated as absent, so a stale or
    /// mismatched project can never stamp the launch.
    pub(crate) fn stamp_engine(
        &self,
        slot: &SessionSlot,
        project: Option<&LoadedProject>,
        launch_settings: &mut SessionLaunchSettings,
    ) {
        let project =
            project.filter(|project| project.org == slot.org() && project.name == slot.project());
        // A thread's own engine outlives the key that did not choose it:
        // once its spawn stated one, every re-spawn of that seat - `/new`,
        // `/resume`, a handoff - resolves it from the row, so a project key
        // moved in between does not move the thread. A thread whose row
        // names none, and every orchestrator, resolve the config as always.
        let stored_engine = if slot.is_orchestrator() {
            None
        } else {
            // The thread row lives under the slot's own project, whose org
            // and name the guard above matched.
            project.and_then(|project| {
                self.recorded_thread_engine_for(&project.org, &project.name, slot.label())
                    .unwrap_or_else(|error| {
                        tracing::warn!(
                            target: "forge_workspace::workspace",
                            event_name = "thread_row_engine_unreadable",
                            slot = %slot.display(),
                            %error,
                            "reading the thread's recorded engine failed; resolving the project's key",
                        );
                        None
                    })
            })
        };
        let stored = stored_engine.map(|engine| forge_agent::client::EngineSetting {
            engine,
            scope: forge_agent::client::EngineScope::SpawnArgument,
        });
        let engine = stored.or_else(|| project.map(|project| project.engine.clone()));
        Self::stamp_engine_setting(engine.as_ref(), launch_settings);
    }

    /// One resolved engine onto a launch, shared by the cold spawn and the
    /// respawn stamps so both write the field the same way.
    ///
    /// **The resolved setting is carried whole, the built-in included.** A
    /// machine with no `claude-headless` has to name what chose forge - a
    /// project key, a thread's row, a spawn argument - and a launch that
    /// dropped the choice could only answer "the built-in". The seat record
    /// and the session header filter the built-in out where the display
    /// derives from it; the binary the launch runs is the engine's either
    /// way.
    fn stamp_engine_setting(
        engine: Option<&forge_agent::client::EngineSetting>,
        launch_settings: &mut SessionLaunchSettings,
    ) {
        launch_settings.engine = engine.cloned();
    }

    /// Stamp a respawn's gateway registration for a child that runs
    /// under `session_id`: the non-empty gateway-owned keys ride
    /// `launch_settings` as overrides, the binding moves to that
    /// segment, and the one it replaces is dropped. The pool entry
    /// records the same id, so `bound_account_for` reads the binding the
    /// child actually answers to. The gateway half is a no-op when the
    /// slot is not pooled, carries no registration, or its pool entry is
    /// owned by a successor: the launch then keeps the account env the
    /// original spawn laid down.
    ///
    /// The respawn re-evaluates the seat's account against the project's
    /// current model: when the candidate (the live binding when present,
    /// else the stored registration account) no longer declares that model,
    /// or is cooling, it selects a replacement. The chosen candidate and its
    /// provider are written back to `registration.account`,
    /// `registration.provider` and `entry.account` on every resolved respawn -
    /// kept, rebound or failed selection - and the binding moves to the new
    /// id. A rebind moves only `registration.account`/`registration.provider`,
    /// `entry.account` and the gateway binding; the child keeps its original
    /// spawn account env. Only a `Rebound` outcome logs
    /// `respawn_rebound_account`; a `Kept` or `KeptUnchecked` write-back syncs
    /// the stored account silently; a failed selection logs
    /// `respawn_account_selection_failed`.
    ///
    /// The tools forge has replaced are denied unconditionally, because a
    /// respawn's settings are built by a view and carry no spawn-time
    /// flags - so `/new` and `/resume` are exactly where those denials
    /// would otherwise come back. A thread's own denials come back with
    /// them: the kind decides the worktree pins, and the row's own
    /// `interactive` flag decides the question.
    ///
    /// `owner` fences the remembered-documents-root write, the pool
    /// registration update, the seat's configured-engine record and the
    /// project model stamp: only the task holding the pool entry's handle
    /// may make them. The fence returns `None` before the gateway half runs,
    /// so a superseded task whose seat now belongs to a successor still
    /// stamps engine/charter/blocks/documents_root in its own launch
    /// settings, but returns `None` without remembering a root, updating the
    /// pool entry, moving the seat record, pinning the project model (the
    /// caller's model stays) or stamping gateway env overrides; a slot with
    /// no pool entry also returns `None` and keeps the caller's model.
    ///
    /// Returns the receipt for the remembered documents root write when
    /// this owner made it. A caller whose dispatch fails hands the receipt
    /// to [`Self::rollback_documents_root`] so the old occupant's
    /// remembered root is restored; a caller that drops it keeps the
    /// stamped root. `None` means the seat was released or a successor owns
    /// the pool entry, so the remembered documents root and the pool and
    /// seat state were not updated.
    pub(crate) fn stamp_respawn_overrides(
        &self,
        slot: &SessionSlot,
        session_id: &str,
        owner: &Arc<AgentHandle>,
        launch_settings: &mut SessionLaunchSettings,
    ) -> Option<DocumentsRootWrite> {
        enum AccountOutcome {
            Kept,
            KeptUnchecked,
            Rebound {
                org: String,
                project: String,
                model: String,
                from: String,
                to: String,
            },
            SelectionFailed {
                org: String,
                project: String,
                model: String,
                account: String,
                error: forge_gateway::SelectFailure,
            },
        }
        // One project snapshot answers the engine fallback and the
        // documents root, so a reload between them cannot pair a seat's
        // engine with another generation's directory.
        let project = self.project_for_slot(slot);
        // `/new`, `/resume` and a handoff re-spawn on a pooled handle,
        // where the cold-spawn stamp never runs, so the engine is stamped
        // here: the thread's own record when it names one, else the config
        // as it stands now.
        self.stamp_engine(slot, project.as_ref(), launch_settings);
        // The documents root rides every respawn, not just an
        // orchestrator's: the new `/new` or `/resume` prompt names the live
        // derived root from this snapshot, so the stamp re-derives and
        // remembers it for the successor (a dangling symlink target that
        // appeared since the cold spawn moves it with the new prompt). A
        // relative config dir derives no absolute root, so any stale caller
        // stamp is cleared. The write's receipt lets a failed dispatch put
        // the previous occupant's remembered root back without clobbering a
        // later write.
        let documents_root = self.launch_documents_root_for(project.as_ref());
        launch_settings.documents_root.clone_from(&documents_root);
        let configured_engine = launch_settings
            .engine
            .as_ref()
            .filter(|setting| setting.engine != forge_agent::client::Engine::Forge)
            .map(|setting| setting.engine);
        let kind = if slot.is_orchestrator() {
            crate::protocol::SessionKind::Orchestrator
        } else {
            crate::protocol::SessionKind::Thread
        };
        // An orchestrator is the session whose row the user is looking at, so the
        // question is never denied to it. A thread's row answers for it,
        // and a row that never carried the flag was spawned under the
        // non-interactive default.
        let interactive = match kind {
            crate::protocol::SessionKind::Orchestrator => true,
            crate::protocol::SessionKind::Thread => {
                self.stored_interactive_for(slot).unwrap_or(false)
            }
        };
        crate::spawn::apply_blocked_tools(launch_settings, kind, interactive);
        // **A respawn rebuilds both of an orchestrator's blocks.** A thread's charter
        // is re-delivered from the store by the caller, and an orchestrator has no
        // stored row to read one from - its two blocks are stamped at spawn
        // and were lost here, so a `/new`, a `/resume` or a handoff handed
        // back an orchestrator with neither its mission nor its delegation rules.
        if matches!(kind, crate::protocol::SessionKind::Orchestrator) {
            crate::spawn::apply_orchestrator_charter(launch_settings);
            // **A failed policy read does not stop the spawn.** The orchestrator
            // still needs its charter and delegation rules; the notes are
            // additive, so a read failure logs and the orchestrator starts without
            // them rather than failing to start at all.
            match self.policy_notes_for_project(slot.project()) {
                Ok(notes) => crate::spawn::append_policy_notes(launch_settings, &notes),
                Err(error) => tracing::warn!(
                    target: "forge_workspace::workspace",
                    event_name = "policy_notes_unavailable_at_spawn",
                    project = slot.project(),
                    %error,
                    "an orchestrator's policy notes could not be read; spawning without them",
                ),
            }
            Self::apply_orchestrator_delegation(launch_settings, kind);
        }
        // A respawn re-evaluates the gateway account against the project's
        // current model: a seat whose candidate (the live binding when
        // present, else the stored registration account) no longer declares
        // it must not spawn under the predecessor's account. The project
        // snapshot and account selection must come from one settled config
        // generation, so a reload between them retries rather than pairing a
        // stale model with a fresh pool. The candidate read, the account
        // selection (including the cooling check), the registration
        // write-back and the binding move all run inside the pool commit
        // block below, behind the owner fence. With no registration the stamp
        // returns early without an account plan; a project with no model (or
        // no project at all) or a selection failure keeps the candidate.
        let listener_base = self.gateway_listener_url();
        let (documents_root_write, env_overrides) = {
            let mut pool = self.pool.lock();
            let entry = pool.get_mut(slot)?;
            if !std::sync::Arc::ptr_eq(&entry.handle, owner) {
                return None;
            }
            // The seat's record moves with the stamp. The successor's
            // `SessionReplaced` already makes every client re-read the
            // record, so the header redraws the engine from this field
            // with no frame of its own. It sits inside the owner fence so
            // a superseded task cannot rewrite a successor's record;
            // `domain_session_for` takes `domain_handles` under the pool
            // lock, the order `release_session_if_current` takes.
            if let Some(domain) = self.domain_session_for(slot) {
                domain.lock().configured_engine = configured_engine;
            }
            let write = self.remember_documents_root(slot, documents_root.as_deref());
            #[cfg(test)]
            STAMP_RESPAWN_OVERRIDES_WRITES.with(|count| count.set(count.get() + 1));
            let Some(registration) = entry.registration.as_mut() else {
                return Some(write);
            };
            let snapshot = registration.clone();
            let (fresh_project, chosen, provider, outcome, env_overrides) = loop {
                let (fresh_project, resolved) = loop {
                    let generation =
                        self.reload_generation.load(std::sync::atomic::Ordering::Acquire);
                    if !generation.is_multiple_of(2) {
                        // The swap holds `reload_gate` from odd to even, so taking
                        // it is waiting for the generation to settle - no spin.
                        drop(
                            self.reload_gate
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner),
                        );
                        continue;
                    }
                    let fresh_project = self.project_for_slot(slot);
                    let candidate = self
                        .gateway
                        .bindings
                        .binding_for(&snapshot.org, &snapshot.project, &snapshot.session)
                        .unwrap_or_else(|| snapshot.account.clone());
                    let model = fresh_project.as_ref().and_then(|project| project.model.as_deref());
                    let (chosen, outcome) = match (fresh_project.as_ref(), model) {
                        (Some(project), Some(model)) => {
                            if !self.accounts.declares(&candidate, model)
                                || self.gateway.is_cooling(&candidate)
                            {
                                match self.gateway.select_for(&project.org, model) {
                                    Ok(selected) => {
                                        let outcome = AccountOutcome::Rebound {
                                            org: project.org.clone(),
                                            project: project.name.clone(),
                                            model: model.to_owned(),
                                            from: candidate.0.clone(),
                                            to: selected.0.clone(),
                                        };
                                        (selected, outcome)
                                    }
                                    Err(failure) => {
                                        let outcome = AccountOutcome::SelectionFailed {
                                            org: project.org.clone(),
                                            project: project.name.clone(),
                                            model: model.to_owned(),
                                            account: candidate.0.clone(),
                                            error: failure,
                                        };
                                        (candidate, outcome)
                                    }
                                }
                            } else {
                                (candidate, AccountOutcome::Kept)
                            }
                        }
                        _ => (candidate, AccountOutcome::KeptUnchecked),
                    };
                    let provider = self.accounts.provider(&chosen).unwrap_or(snapshot.provider);
                    let settled = self.reload_generation.load(std::sync::atomic::Ordering::Acquire);
                    if Self::resolution_held(generation, settled) {
                        break (fresh_project, (chosen, provider, outcome));
                    }
                };
                let (chosen, provider, outcome) = resolved;
                // `KeptUnchecked` (no project or no project model) runs no
                // selection, so requiring availability would spin on a
                // cooling candidate forever under the pool lock.
                // `SelectionFailed` keeps the candidate deliberately.
                // `Rebound` and evaluated `Kept` bind under the rotation
                // lock so a candidate that cooled between the check and the
                // bind re-runs selection.
                let require_available =
                    matches!(outcome, AccountOutcome::Rebound { .. } | AccountOutcome::Kept);
                if let Some(env_overrides) = self.gateway.respawn_binding(
                    &snapshot.org,
                    &snapshot.project,
                    session_id,
                    &snapshot.session,
                    &chosen,
                    provider,
                    &listener_base,
                    require_available,
                ) {
                    break (fresh_project, chosen, provider, outcome, env_overrides);
                }
            };
            apply_project_model(fresh_project.as_ref(), launch_settings);
            match &outcome {
                AccountOutcome::Kept | AccountOutcome::KeptUnchecked => {}
                AccountOutcome::Rebound { org, project, model, from, to } => {
                    tracing::info!(
                        target: "forge_workspace::account",
                        event_name = "respawn_rebound_account",
                        slot = %slot.display(),
                        org = %org,
                        project = %project,
                        model = %model,
                        from_account = %from,
                        to_account = %to,
                        "the respawn rebound the seat to an account serving the project's model",
                    );
                }
                AccountOutcome::SelectionFailed { org, project, model, account, error } => {
                    tracing::warn!(
                        target: "forge_workspace::account",
                        event_name = "respawn_account_selection_failed",
                        slot = %slot.display(),
                        org = %org,
                        project = %project,
                        model = %model,
                        account = %account,
                        error = ?error,
                        "the respawn could not select an account for the project's model; keeping the bound account",
                    );
                }
            }
            registration.account.clone_from(&chosen);
            registration.provider = provider;
            session_id.clone_into(&mut registration.session);
            session_id.clone_into(&mut entry.session_id);
            entry.account = chosen;
            (write, env_overrides)
        };
        launch_settings.env_overrides = env_overrides;
        Some(documents_root_write)
    }

    /// Resolves a `SessionTarget` to the slot it names. A
    /// project-rooted target resolves to that project's orchestrator slot; a
    /// specific session names its own. For `Named` with no matching
    /// project, returns [`WorkspaceError::ProjectNotFound`].
    pub(crate) fn resolve_slot(
        &self,
        target: &SessionTarget,
    ) -> Result<SessionSlot, WorkspaceError> {
        match target {
            SessionTarget::Default => {
                let config = self.config_arc();
                let project = config.default_project();
                Ok(SessionSlot::orchestrator(&project.org, &project.name))
            }
            SessionTarget::Named(name) => {
                let project = self.find_project_by_name(name)?;
                Ok(SessionSlot::orchestrator(&project.org, &project.name))
            }
            SessionTarget::Session(slot) | SessionTarget::FreshInProject { slot, .. } => {
                Ok(slot.clone())
            }
        }
    }

    /// The project a spawn under `target` belongs to. A project-rooted
    /// target names it directly; a specific session slot names it by
    /// org and name.
    #[cfg(test)]
    fn project_for_target(&self, target: &SessionTarget) -> Option<LoadedProject> {
        self.project_for_target_in(&self.config_arc(), target)
    }

    /// The spawn's project resolution over a caller's config snapshot: the
    /// test-only `project_for_target` delegates here, so a spawn resolves
    /// its project and every launch fact from one generation.
    fn project_for_target_in(
        &self,
        config: &LoadedConfig,
        target: &SessionTarget,
    ) -> Option<LoadedProject> {
        match target {
            SessionTarget::Default => Some(config.default_project().clone()),
            SessionTarget::Named(name) => self.find_project_view_by_name_in(config, name),
            SessionTarget::Session(slot) | SessionTarget::FreshInProject { slot, .. } => config
                .projects
                .iter()
                .find(|project| project.org == slot.org() && project.name == slot.project())
                .cloned(),
        }
    }

    /// [`Self::find_project_view_by_name`] over a caller's config snapshot.
    fn find_project_view_by_name_in(
        &self,
        config: &LoadedConfig,
        name: &str,
    ) -> Option<LoadedProject> {
        #[cfg(any(test, feature = "testing"))]
        if let Some(found) =
            self.test_extra_projects.lock().iter().find(|p| p.name == name).cloned()
        {
            return Some(found);
        }
        config.projects.iter().find(|p| p.name == name).cloned()
    }

    /// The project `slot` names, if `forge.toml` still declares it.
    pub(crate) fn project_for_slot(&self, slot: &SessionSlot) -> Option<LoadedProject> {
        let config = self.config_arc();
        self.project_for_slot_in(&config, slot)
    }

    /// [`Self::project_for_slot`] over a caller's config snapshot, so a
    /// caller resolving several facts from one generation reads the config
    /// once.
    fn project_for_slot_in(
        &self,
        config: &LoadedConfig,
        slot: &SessionSlot,
    ) -> Option<LoadedProject> {
        let find =
            |project: &LoadedProject| project.org == slot.org() && project.name == slot.project();
        if let Some(project) = config.projects.iter().find(|project| find(project)) {
            return Some(project.clone());
        }
        #[cfg(any(test, feature = "testing"))]
        if let Some(project) = self.test_extra_projects.lock().iter().find(|project| find(project))
        {
            return Some(project.clone());
        }
        None
    }

    /// The Slack workspace bound to `slot`'s project: the project's own
    /// binding, else its org's. `None` when the slot names no configured
    /// project or nothing binds one - both leave the Slack tools refusing
    /// with the key to add.
    pub(crate) fn slack_workspace_for_slot(&self, slot: &SessionSlot) -> Option<String> {
        self.project_for_slot(slot).and_then(|project| project.slack_workspace)
    }

    /// Look up a project by `name` from `forge.toml`. Returns
    /// [`WorkspaceError::ProjectNotFound`] when no project carries
    /// that name.
    fn find_project_by_name(&self, name: &str) -> Result<LoadedProject, WorkspaceError> {
        self.config_arc().projects.iter().find(|project| project.name == name).cloned().ok_or_else(
            || WorkspaceError::ProjectNotFound {
                name: name.to_owned(),
                path: crate::config::forge_data_dir(&self.config_dir).join("forge.toml"),
            },
        )
    }

    /// The charter the store holds for `slot`, if any. A thread's mission
    /// lives in its conversation, so a `/new` that emptied it has to
    /// re-deliver this or the thread comes back with no idea what it is
    /// for. Only a thread has one, and an orchestrator's absence is the ordinary
    /// answer here.
    pub(crate) fn stored_charter_for(&self, slot: &SessionSlot) -> Option<String> {
        let db = self.db.lock();
        let db = db.as_ref()?;
        crate::store::sessions::get(db, slot.org(), slot.project(), slot.label())
            .ok()
            .flatten()
            .and_then(|row| row.charter)
    }

    /// Whether the store's row for `slot` says its session may ask its user
    /// a question. `None` when the store holds no row: an orchestrator has none, and
    /// a thread without one was never spawned.
    pub(crate) fn stored_interactive_for(&self, slot: &SessionSlot) -> Option<bool> {
        let db = self.db.lock();
        let db = db.as_ref()?;
        crate::store::sessions::get(db, slot.org(), slot.project(), slot.label())
            .ok()
            .flatten()
            .and_then(|row| row.interactive)
    }

    /// The id the store holds for `slot`, unless `--new` (`force_new`)
    /// forces a fresh session. `Ok(Some(id))` => resume that id;
    /// `Ok(None)` => start fresh under a minted one. `force_new`
    /// overrides a stored id - that is what makes the boot wave's orchestrators
    /// come up fresh under `--new`, while every non-boot spawn leaves
    /// `force_new` false and resumes.
    ///
    /// The store is the only source. A row with no id is a session that
    /// has never run, so the caller mints rather than re-deriving one
    /// from the transcripts. A store that cannot be read is an error
    /// rather than a mint: the session it names would be forked, and the
    /// new id written over the row that could not be read.
    fn stored_resume_id(
        &self,
        slot: &SessionSlot,
        force_new: bool,
    ) -> Result<Option<String>, WorkspaceError> {
        if force_new {
            return Ok(None);
        }
        match self.stored_session_id(slot.org(), slot.project(), slot.label()) {
            Ok(id) => Ok(id),
            Err(source) => {
                tracing::error!(
                    target: "forge_workspace::sessions",
                    org = slot.org(),
                    project = slot.project(),
                    label = slot.label(),
                    %source,
                    "reading the session row failed; refusing the spawn rather than minting over it",
                );
                Err(WorkspaceError::SessionStoreUnreadable {
                    org: slot.org().to_owned(),
                    project: slot.project().to_owned(),
                    label: slot.label().to_owned(),
                })
            }
        }
    }

    /// Record `id` as the session for `slot`, minting a fresh one when
    /// the caller has none to hand in. A spawn leaves the seat open with
    /// no turn in flight; the boot wave read its pre-spawn state already,
    /// and the turn its note starts flips it back.
    fn record_spawn_id(&self, slot: &SessionSlot, id: Option<String>, reopen: bool) -> String {
        let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.record_session_id(slot.org(), slot.project(), slot.label(), &id);
        self.write_seat_state(slot, SPAWNED_SEAT_STATE, reopen);
        id
    }

    /// Move `slot`'s row to `state`. A write that cannot land is warned and
    /// not retried: the row is what the next boot derives from, and a
    /// missing write reads as the state it held before. A closed row is
    /// left closed; only the spawn path reopens it.
    pub(crate) fn record_seat_state(
        &self,
        slot: &SessionSlot,
        state: crate::store::sessions::SeatState,
    ) {
        self.write_seat_state(slot, state, false);
    }

    /// Record whether `slot`'s seat is working on its row: `Working` while
    /// the domain's own predicate says so, `Idle` when it does not. The one
    /// writer of the working state; the door transitions (spawn,
    /// replacement, close) write `Idle`/`Closed` directly.
    pub(crate) fn record_seat_working(&self, slot: &SessionSlot, working: bool) {
        let state = if working {
            crate::store::sessions::SeatState::Working
        } else {
            crate::store::sessions::SeatState::Idle
        };
        self.record_seat_state(slot, state);
    }

    /// Whether `slot`'s seat is working: the domain's own predicate
    /// (`DomainSession::working`), and nothing else. A slot with no domain
    /// is not working.
    pub fn seat_working(&self, slot: &SessionSlot) -> bool {
        self.domain_session_for(slot).is_some_and(|domain| domain.lock().working())
    }

    /// The one write behind [`Self::record_seat_state`] and the spawn's
    /// reopen. `reopen` is the opening door's word, not a turn's: a spawn
    /// the user or the boot wave asked for may open a closed seat, while a
    /// settle or a swap landing late must not.
    fn write_seat_state(
        &self,
        slot: &SessionSlot,
        state: crate::store::sessions::SeatState,
        reopen: bool,
    ) {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return };
        match crate::store::sessions::set_seat_state(
            db,
            slot.org(),
            slot.project(),
            slot.label(),
            state,
            reopen,
        ) {
            Ok(_) => {
                self.seat_state_write_failures.lock().remove(slot);
            }
            Err(error) => {
                let first = self.seat_state_write_failures.lock().insert(slot.clone());
                if first {
                    tracing::warn!(
                        target: "forge_workspace::sessions",
                        event_name = "seat_state_write_failed",
                        slot = %slot.display(),
                        state = ?state,
                        %error,
                        "recording the seat's state failed; the next boot reads the state it held before",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_workspace::sessions",
                        event_name = "seat_state_write_failed_repeat",
                        slot = %slot.display(),
                        state = ?state,
                        %error,
                        "recording the seat's state failed again for this seat",
                    );
                }
            }
        }
    }

    /// Put `slot`'s row back to the state it held before a refused spawn.
    /// Not a transition: the value is written verbatim, `None` included.
    fn restore_seat_state(
        &self,
        slot: &SessionSlot,
        state: Option<crate::store::sessions::SeatState>,
        expected: crate::store::sessions::SeatState,
    ) {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return };
        if let Err(error) = crate::store::sessions::restore_seat_state(
            db,
            slot.org(),
            slot.project(),
            slot.label(),
            state,
            expected,
        ) {
            tracing::warn!(
                target: "forge_workspace::sessions",
                event_name = "seat_state_restore_failed",
                slot = %slot.display(),
                state = ?state,
                %error,
                "restoring the seat's state after a refused spawn failed; the next boot reads what the spawn wrote",
            );
        }
    }

    /// The state `slot`'s row holds, or `None` when the row is absent, was
    /// written before the field existed, or could not be read.
    pub(crate) fn stored_seat_state(
        &self,
        slot: &SessionSlot,
    ) -> Option<crate::store::sessions::SeatState> {
        let db = self.db.lock();
        let db = db.as_ref()?;
        match crate::store::sessions::seat_state(db, slot.org(), slot.project(), slot.label()) {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::sessions",
                    event_name = "seat_state_read_failed",
                    slot = %slot.display(),
                    %error,
                    "reading the seat's state failed; the boot opens nothing for this seat and \
                     a resumed thread carries no kick",
                );
                None
            }
        }
    }

    /// Undo a spawn's recorded id after a bind refuses: the store keeps the
    /// id it held before, or none at all, so a boot never resumes onto a
    /// transcript that never existed.
    fn forget_spawn_id(&self, slot: &SessionSlot, previous: Option<&str>) {
        if let Some(previous) = previous {
            self.record_session_id(slot.org(), slot.project(), slot.label(), previous);
            return;
        }
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return };
        if let Err(error) =
            crate::store::sessions::clear_session_id(db, slot.org(), slot.project(), slot.label())
        {
            tracing::warn!(
                target: "forge_workspace::sessions",
                org = slot.org(),
                project = slot.project(),
                label = slot.label(),
                %error,
                "clearing a refused spawn's session id failed",
            );
        }
    }

    /// Record the id the CLI adopted for a live session, so the store
    /// stops disagreeing with what is running. An in-session `/resume`, a
    /// `/clear`, a login or a logout can move a session's id without
    /// forge choosing it, and a boot resolves a session from this row.
    ///
    /// `slot` is the one the task is registered under, so the row is
    /// named rather than derived: a session's role is what its spawn
    /// stated and nothing re-derives it from the live-thread registry.
    pub(crate) fn note_running_session_id(&self, slot: &SessionSlot, session_id: &str) {
        self.note_thread_session_id(slot, session_id);
        let stored = match self.stored_session_id(slot.org(), slot.project(), slot.label()) {
            Ok(stored) => stored,
            Err(error) => {
                tracing::error!(
                    target: "forge_workspace::sessions",
                    org = slot.org(),
                    project = slot.project(),
                    label = slot.label(),
                    %error,
                    "reading the session row failed; not recording the adopted id over it",
                );
                return;
            }
        };
        if stored.as_deref() == Some(session_id) {
            return;
        }
        tracing::info!(
            target: "forge_workspace::sessions",
            org = slot.org(),
            project = slot.project(),
            label = slot.label(),
            session_id,
            "recording the id the CLI adopted, which is not the one the store held",
        );
        self.record_session_id(slot.org(), slot.project(), slot.label(), session_id);
    }

    /// Mirror the id a live thread adopted onto its registry entry, so
    /// the status echo and `agents__list` name the occupant that is
    /// running rather than the one it was spawned under.
    fn note_thread_session_id(&self, slot: &SessionSlot, session_id: &str) {
        if let Some(entry) = self.pool.lock().get_mut(slot) {
            session_id.clone_into(&mut entry.session_id);
        }
        for entry in self.live_threads.lock().values_mut().flatten() {
            if entry.slot == *slot {
                entry.session_id = Some(forge_primitives::SessionId::new(session_id));
            }
        }
    }

    /// The id the session at `slot` runs under, when this process holds
    /// it live. `None` for a slot with no pooled session. This is the
    /// slot's occupant rather than a snapshot of when a caller last
    /// heard about it, so a read that has to name the id now - a
    /// transcript path, a CLI argument - asks here.
    pub fn running_session_id_for(&self, slot: &SessionSlot) -> Option<String> {
        self.pool.lock().get(slot).map(|entry| entry.session_id.clone())
    }

    /// The id a transcript read for `slot` is looked up under: the live
    /// occupant's when this process holds one, and the store's own row -
    /// the session a wake resumes - otherwise.
    ///
    /// **A sleeping seat still has a session.** The store records the id under
    /// the slot before the child starts and the CLI writes its transcript
    /// under it, so a sleeping seat's history is readable without a spawn; a
    /// read that named only pooled sessions drew one empty. `None` for a
    /// slot with no session at all: nothing live, and no stored id.
    pub fn transcript_session_id_for(&self, slot: &SessionSlot) -> Option<String> {
        if let Some(live) = self.running_session_id_for(slot) {
            return Some(live);
        }
        match self.stored_session_id(slot.org(), slot.project(), slot.label()) {
            Ok(id) => id,
            Err(source) => {
                tracing::warn!(
                    target: "forge_workspace::sessions",
                    org = slot.org(),
                    project = slot.project(),
                    label = slot.label(),
                    %source,
                    "reading the session row failed; the seat reads as one with no history",
                );
                None
            }
        }
    }

    /// Whether an agent is currently pooled for `slot`.
    pub(crate) fn session_is_pooled(&self, slot: &SessionSlot) -> bool {
        self.pool.lock().contains_key(slot)
    }

    /// Whether the slot's pooled handle still has a session task consuming
    /// its commands. The teardown signal is the task's own record of itself:
    /// unanswered while it runs, answered as it drops. A pooled handle with
    /// no such task is one no spawn may hand back (#2683).
    pub(crate) fn pooled_handle_has_task(&self, slot: &SessionSlot) -> bool {
        self.session_teardown(slot).is_some()
    }

    /// Mark the task-less fresh thread start about to dispatch for
    /// `project_key`/`label`, naming the explicit session id it starts
    /// under. `handle_spawn_thread` consumes it so the fresh occupant is not
    /// mistaken for a resume of the stored conversation.
    pub(crate) fn mark_fresh_thread_start(
        &self,
        project_key: &ProjectKey,
        label: &str,
        session_id: &str,
    ) {
        self.fresh_thread_starts
            .lock()
            .insert((project_key.clone(), label.to_owned()), session_id.to_owned());
    }

    /// Drop the fresh thread start marker for `project_key`/`label` when
    /// the dispatch did not reach its spawn handler.
    pub(crate) fn clear_fresh_thread_start(&self, project_key: &ProjectKey, label: &str) {
        self.fresh_thread_starts.lock().remove(&(project_key.clone(), label.to_owned()));
    }

    /// Consume the fresh thread start marker when it names `session_id`,
    /// answering whether this spawn is the fresh task-less start it recorded.
    pub(crate) fn take_fresh_thread_start(
        &self,
        project_key: &ProjectKey,
        label: &str,
        session_id: &str,
    ) -> bool {
        let mut starts = self.fresh_thread_starts.lock();
        let key = (project_key.clone(), label.to_owned());
        let matches = starts.get(&key).is_some_and(|id| id == session_id);
        if matches {
            starts.remove(&key);
        }
        matches
    }

    /// When the transcript of the session at `slot` was last written,
    /// read from the catalog row naming the id it currently runs under.
    /// `None` for a slot with no live session, or one whose transcript
    /// is not on disk yet.
    pub fn session_last_activity(&self, slot: &SessionSlot) -> Option<std::time::SystemTime> {
        let id = self.running_session_id_for(slot)?;
        self.catalog
            .lock()
            .values()
            .flatten()
            .find(|info| info.session_id == id)
            .map(|info| UNIX_EPOCH + Duration::from_millis(info.last_modified))
    }

    /// The sessions the seat at `slot` can jump back to with `/resume`,
    /// newest first, and never the one it is already on.
    ///
    /// **The set is what `claude --resume` can find from the directory the
    /// seat's own resume runs in** ([`Self::cwd_for_session`], which is what
    /// `--resume` is handed): an orchestrator's project root, a thread's worktree, or
    /// the project root for a thread with none. An orchestrator gets its project's own
    /// sessions and never its threads' - `Threads::Hidden`, which is what
    /// keeps an orchestrator's turns out of a transcript tagged for a thread - while a
    /// thread gets only the transcripts carrying its own label.
    ///
    /// **An orchestrator is answered from the boot catalog's group for its project**,
    /// which the boot scan already read from disk and holds in memory, with
    /// each row kept only if its transcript is still there: the catalog also
    /// mirrors every Connected, including a session that never wrote a turn,
    /// and `--resume` cannot find that one. A thread's runs are not in the
    /// catalog, so its own directory is scanned - its worktree for a git
    /// thread, the project root otherwise. A seat whose project forge has not
    /// loaded has no directory to resume from, and answers empty.
    pub async fn resumable_sessions(&self, slot: &SessionSlot) -> Vec<SDKSessionInfo> {
        let Some(cwd) = self.cwd_for_session(slot) else {
            return Vec::new();
        };
        let threads = if slot.is_orchestrator() {
            forge_userdata::catalog::scan::Threads::Hidden
        } else {
            forge_userdata::catalog::scan::Threads::Only(slot.label().to_owned())
        };
        // A thread's runs are not in the catalog at all - the boot scan hides
        // them and nothing mirrors them - so only an orchestrator takes this source.
        let from_catalog =
            if slot.is_orchestrator() { self.catalog_sessions_for(&cwd) } else { None };
        let mut entries = match from_catalog {
            Some(mut held) => {
                let dir = self.transcript_dir_for(&cwd);
                held.retain(|info| dir.join(format!("{}.jsonl", info.session_id)).is_file());
                held
            }
            None => self.scan_sessions(&cwd, threads).await,
        };
        let occupant = self.transcript_session_id_for(slot);
        entries.retain(|info| Some(&info.session_id) != occupant.as_ref());
        // A row the catalog mirrored at Connected states a placeholder title
        // until the next scan reads the transcript. The transcript is there
        // now and the row is a real jump, so read the one file: the occupant
        // has already gone, so this is a session the seat left, not the one it
        // is writing.
        let dir = self.transcript_dir_for(&cwd);
        for info in &mut entries {
            if info.file_size.is_none() {
                let path = dir.join(format!("{}.jsonl", info.session_id));
                if let Some(read) = forge_userdata::catalog::scan::read_session_info_at(&path) {
                    *info = read;
                }
            }
        }
        entries.sort_by_key(|info| std::cmp::Reverse(info.last_modified));
        entries.truncate(Self::RESUME_CANDIDATES);
        entries
    }

    /// The newest sessions a `/resume` picker offers: a reader picks from the
    /// top, and the record is re-encoded on every seat open and reread, so the
    /// answer cannot grow with the project's history.
    const RESUME_CANDIDATES: usize = 50;

    /// The catalog key for a loaded project, resolved live from its path by
    /// [`Self::live_project_key_for_path`]: a dangling symlink whose target
    /// appears after load keys differently from the load-time cache. A `..`
    /// remainder is resolved lexically at load, so it already matches the
    /// live resolution. Touches the filesystem (canonicalizes the longest
    /// existing ancestor) on every call, so callers resolve it before taking
    /// a lock.
    fn live_catalog_key_for(project: &LoadedProject) -> String {
        Self::live_project_key_for_path(&project.path)
    }

    /// Run a synchronous filesystem walk off a multi-threaded runtime worker:
    /// `block_in_place` yields this thread's queued tasks to another thread
    /// and runs the walk on this one; a current-thread runtime has no other
    /// thread and stays inline. A blocking-pool thread (e.g. inside
    /// `spawn_blocking`) also reports `MultiThread`, and `block_in_place`
    /// runs inline there safely on the repo's tokio. A `LocalSet` is not
    /// detected - tokio still reports `MultiThread` there, where
    /// `block_in_place` panics - and the workspace runs none. Same idiom as
    /// `spawn::worktree_dirty_verdict`.
    fn off_runtime_worker<T>(work: impl FnOnce() -> T) -> T {
        let on_runtime_worker = tokio::runtime::Handle::try_current().is_ok_and(|handle| {
            handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        });
        if on_runtime_worker {
            #[cfg(test)]
            OFF_RUNTIME_WORKER_BLOCK_IN_PLACE.with(|count| count.set(count.get() + 1));
            return tokio::task::block_in_place(work);
        }
        work()
    }

    /// The live catalog key for a project path, resolved through the
    /// off-worker guard because `project_key_for_project_path` runs a
    /// synchronous `std::fs::canonicalize` walk (plus NFC), and callers reach
    /// here on async transport paths.
    fn live_project_key_for_path(path: &std::path::Path) -> String {
        Self::off_runtime_worker(|| crate::config::project_key_for_project_path(path))
    }

    /// The CLI's on-disk catalog key for a session cwd no loaded project
    /// claims, resolved through the same off-worker guard because
    /// `project_key_for_directory` also canonicalizes the path synchronously.
    fn catalog_key_for_unmatched_cwd(cwd: &str) -> String {
        Self::off_runtime_worker(|| {
            forge_userdata::catalog::scan::project_key_for_directory(Some(cwd))
        })
    }

    /// The catalog key for a session's cwd: the live key of the loaded
    /// project whose path is `cwd`, resolved from the path the way
    /// `transcript_dir_for` keys its directory, so a session recorded or
    /// read from a project's directory sits under the key `list_projects`
    /// reads even when a dangling symlink target appeared after load (a
    /// `..` remainder is resolved lexically at load and already matches).
    /// A cwd no loaded project claims keeps the CLI's on-disk key. The
    /// test-only overlay's path is cloned out of its lock before the live
    /// resolution touches the filesystem.
    fn catalog_key_for_cwd(&self, cwd: &str) -> String {
        let path = std::path::Path::new(cwd);
        let config = self.config_arc();
        if let Some(project) = config.projects.iter().find(|project| project.path.as_path() == path)
        {
            return Self::live_catalog_key_for(project);
        }
        #[cfg(any(test, feature = "testing"))]
        {
            let matched_path = {
                let extra = self.test_extra_projects.lock();
                extra
                    .iter()
                    .find(|project| project.path.as_path() == path)
                    .map(|project| project.path.clone())
            };
            if let Some(project_path) = matched_path {
                return Self::live_project_key_for_path(&project_path);
            }
        }
        Self::catalog_key_for_unmatched_cwd(cwd)
    }

    /// The boot catalog's group for the project at `cwd`, or `None` while the
    /// boot scan has not landed: a group missing because nothing has scanned
    /// is not a project with no sessions.
    fn catalog_sessions_for(&self, cwd: &str) -> Option<Vec<SDKSessionInfo>> {
        if !self.catalog_ready() {
            return None;
        }
        let key = ProjectKey::new(self.catalog_key_for_cwd(cwd));
        let catalog = self.catalog.lock();
        Some(catalog.get(&key).cloned().unwrap_or_default())
    }

    /// The directory claude writes `cwd`'s transcripts in, under this
    /// workspace's config dir.
    fn transcript_dir_for(&self, cwd: &str) -> std::path::PathBuf {
        forge_sdk::projects_dir_for(&self.session_scan_root())
            .join(forge_userdata::catalog::scan::project_key_for_directory(Some(cwd)))
    }

    /// Where this workspace's `projects/` tree resolves, with the boot scan's
    /// own fallbacks.
    fn session_scan_root(&self) -> std::path::PathBuf {
        catalog_scan_root(&self.config_dir).unwrap_or_else(|| {
            std::fs::canonicalize(&self.config_dir).unwrap_or_else(|_| self.config_dir.clone())
        })
    }

    /// One directory scanned for the sessions a seat may resume - a thread's
    /// own runs, and an orchestrator's before the boot catalog has landed - through the
    /// store's tag cache like the boot scan: an unchanged transcript is not
    /// re-read end to end for a list a reader opens for a moment.
    ///
    /// The cap bounds the reads as well as the answer: the scan reads the
    /// newest transcripts first and stops once the rows it serves are in
    /// hand, filling from the next batch when one comes back short - and a
    /// transcript a thread's cached tag rules out is not read at all
    /// (#2567), so a non-git thread sharing the project root no longer pays
    /// the project's whole scan. An orchestrator takes the catalog above for a list
    /// that costs no read at all.
    async fn scan_sessions(
        &self,
        cwd: &str,
        threads: forge_userdata::catalog::scan::Threads,
    ) -> Vec<SDKSessionInfo> {
        // Loaded but NOT persisted: the boot scan owns this table, and a redb
        // commit on the open path is a cost nothing here needs.
        let tag_cache = std::sync::Arc::new(load_session_tag_cache(self.db.lock().as_ref()));
        forge_userdata::catalog::scan::list_sessions(
            &self.session_scan_root(),
            Some(cwd),
            Some(Self::RESUME_CANDIDATES),
            0,
            threads,
            Some(&tag_cache),
        )
        .await
    }

    /// A fresh id for a session starting now, recorded against `slot`'s
    /// row.
    pub(crate) fn fresh_session_id_for(&self, slot: &SessionSlot) -> String {
        // A swap is not an opening door: a `/new` a dying task drains after
        // the close must not reopen the row.
        self.record_spawn_id(slot, None, false)
    }

    /// The session id the store holds for `(org, project, label)`.
    ///
    /// `Ok(None)` means no id: the row is absent, or it carries none.
    /// That is a session which has never run, and a caller may mint for
    /// it. `Err` means the row could not be read, which is a different
    /// answer and must never be treated as absence: a caller that minted
    /// there would fork the session and write the new id over the row it
    /// failed to read.
    fn stored_session_id(
        &self,
        org: &str,
        project: &str,
        label: &str,
    ) -> Result<Option<String>, anyhow::Error> {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else {
            // No store at all, so there is no row to read and none a mint
            // could overwrite.
            return Ok(None);
        };
        Ok(crate::store::sessions::get(db, org, project, label)?.and_then(|row| row.session_id))
    }

    /// Record `id` as the session for `(org, project, label)`, keeping the
    /// fields a thread's row already carries. A write that cannot land is
    /// warned and not retried: the session still runs under `id`, and the
    /// next boot reads whatever the row held.
    pub(crate) fn record_session_id(&self, org: &str, project: &str, label: &str, id: &str) {
        let db = self.db.lock();
        let Some(db) = db.as_ref() else { return };
        let existing = crate::store::sessions::get(db, org, project, label).ok().flatten();
        let row = crate::store::sessions::SessionRecord {
            org: org.to_owned(),
            project: project.to_owned(),
            label: label.to_owned(),
            session_id: Some(id.to_owned()),
            charter: existing.as_ref().and_then(|row| row.charter.clone()),
            kick: existing.as_ref().and_then(|row| row.kick.clone()),
            resume_kick: existing.as_ref().and_then(|row| row.resume_kick.clone()),
            interactive: existing.as_ref().and_then(|row| row.interactive),
            seat_state: existing.as_ref().and_then(|row| row.seat_state),
            is_git_repo: existing.as_ref().and_then(|row| row.is_git_repo),
            mcp_families: existing.as_ref().and_then(|row| row.mcp_families.clone()),
            cwd: existing.as_ref().and_then(|row| row.cwd.clone()),
            // The thread's own engine belongs to the row, not the occupant,
            // so re-recording an id carries it. The read above turns a
            // store error into absence, so this carry is best-effort: on a
            // failed read the rebuilt row loses the engine with the rest.
            engine: existing.and_then(|row| row.engine),
        };
        if let Err(error) = crate::store::sessions::put(db, &row) {
            tracing::warn!(
                target: "forge_workspace::sessions",
                org, project, label, session_id = %id, %error,
                "recording the session id failed; it will not survive a restart",
            );
        }
    }

    /// Locate a `ProjectView`-like (`LoadedProject`) by `name` from
    /// `forge.toml`. Returns `None` when no project carries that name.
    /// Used by the spawn handlers to resolve the project's path / cwd
    /// before emitting `SessionUpdate::Spawning`.
    pub(crate) fn find_project_view_by_name(&self, name: &str) -> Option<LoadedProject> {
        #[cfg(any(test, feature = "testing"))]
        if let Some(found) =
            self.test_extra_projects.lock().iter().find(|p| p.name == name).cloned()
        {
            return Some(found);
        }
        self.config_arc().projects.iter().find(|p| p.name == name).cloned()
    }

    /// The seat a project-scoped section update routes on: the project's
    /// orchestrator, which exists for every declared project. `None` for a name no
    /// project carries, the shape a project that left forge.toml leaves.
    pub(crate) fn orchestrator_slot_for_project(&self, project_name: &str) -> Option<SessionSlot> {
        self.find_project_view_by_name(project_name)
            .map(|project| SessionSlot::orchestrator(project.org, project.name))
    }

    /// Internal accessor for the SessionUpdate fan-out sender. Used
    /// by `spawn.rs` to emit `Spawning` / `ConnectionFailed` from the
    /// App-level handlers.
    pub(crate) fn update_tx(&self) -> &UpdateFanout {
        &self.update_tx
    }

    /// Tell every view the account pool moved.
    ///
    /// Called from the writes that move it - a boot probe settling, the usage
    /// poller landing or failing, and the listener binding - because none of
    /// them belongs to a seat. The frame carries the pool's drawn state, built
    /// by [`Self::account_pool_view`], so a subscriber applies a usage-only
    /// move without a home re-read; a move in what a project row binds on
    /// still asks for the snapshot that refreshes it.
    pub(crate) fn announce_accounts_changed(&self) {
        let _ = self
            .update_tx
            .send(SessionUpdate::AccountsChanged { accounts: self.account_pool_view() });
    }

    /// The cwd a project orchestrator's slot runs in: its project's path.
    /// `claude --resume` indexes by the project key derived from the
    /// subprocess's working directory, so every explicit-resume code
    /// path must spawn the subprocess in the session's original cwd or
    /// the resume hits "No conversation found with session ID ..." even
    /// when the `.jsonl` exists.
    ///
    /// Read from the slot rather than from the catalog: a catalog row is
    /// keyed by the id the CLI adopted, which `/new` replaces, so the
    /// lookup answered nothing for the session that had just started and
    /// resume was handed an empty working directory.
    ///
    /// A THREAD answers nothing here, deliberately. Its cwd is its
    /// worktree, which only the live-thread registry can compose; the
    /// project root is a plausible-looking wrong answer that would shadow
    /// the registry arm in [`Self::cwd_for_session`] and send a git
    /// thread's resume to the wrong directory.
    fn session_cwd_for(&self, slot: &SessionSlot) -> Option<String> {
        if !slot.is_orchestrator() {
            return None;
        }
        Some(self.project_for_slot(slot)?.path.to_string_lossy().into_owned())
    }

    /// Insert (or update) a session entry under the project that owns
    /// `cwd`, keyed by the live catalog key derived from that loaded
    /// project's path when a loaded project's path equals `cwd`, else the
    /// `claude` CLI's on-disk key `project_key_for_directory` derives.
    /// Called after every `Connected` migration so newly spawned sessions
    /// surface in the Projects-pane drilldown immediately, without forcing
    /// a full disk re-scan. The entry is placed at the head of the
    /// project's session list to match the most-recent-first ordering the
    /// scan produces.
    pub fn record_connected_session(&self, cwd: &str, session_id: &str, summary: Option<String>) {
        let storage_key = self.catalog_key_for_cwd(cwd);
        let key = ProjectKey::new(storage_key.clone());
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let entry = SDKSessionInfo {
            session_id: session_id.to_owned(),
            summary: summary.unwrap_or_else(|| "new session".to_owned()),
            last_modified: now_ms,
            file_size: None,
            custom_title: None,
            first_prompt: None,
            git_branch: None,
            cwd: Some(cwd.to_owned()),
            storage_key,
            tag: None,
            created_at: None,
        };
        let mut catalog = self.catalog.lock();
        let entries = catalog.entry(key).or_default();
        entries.retain(|e| e.session_id != session_id);
        entries.insert(0, entry);
    }

    /// Subscribe without answering the workspace's prompts: a logger, a
    /// mirror, anything that reads the stream but renders no prompt.
    ///
    /// Every caller gets its own stream, so a second view attaches beside
    /// the first rather than being refused, and the workspace drops the
    /// matching subscription once its receiver goes. A stream carries what
    /// is emitted after this call; a subscriber reads what it missed from
    /// the subject's snapshot instead.
    ///
    /// The distinction from [`Self::subscribe_answerer`] is narrow rather
    /// than descriptive. Every prompt reaches both roles, and a permission,
    /// question or tool ask parks until the person answers or the session
    /// goes - an observer attached at the raise costs it nothing, and a
    /// client that attaches later reads the ask from `pending_asks`.
    ///
    /// **The browser and terminal hand-offs still fail closed**: neither
    /// has an ask to hold when no view can draw it, so its registration
    /// hands the blocked call a dead receiver and the tool answers the
    /// reason rather than parking a session on a prompt nothing can draw.
    ///
    /// Every frame arrives as a [`SeatUpdate`], carrying the number its
    /// seat minted for it.
    pub fn subscribe_mirror(&self) -> mpsc::UnboundedReceiver<SeatUpdate> {
        self.update_tx.subscribe(SubscriberRole::Observing)
    }

    /// Subscribe as an answerer: the same stream, for a client that renders
    /// prompts and can answer them.
    ///
    /// The answering half of [`Self::subscribe_mirror`]. The role decides one
    /// thing: whether the browser and terminal hand-offs may raise on this
    /// subscriber.
    pub fn subscribe_answerer(&self) -> mpsc::UnboundedReceiver<SeatUpdate> {
        self.update_tx.subscribe(SubscriberRole::Answering)
    }

    /// Clone the workspace's [`SessionUpdate`] sender. Internal to this
    /// crate: a view's own async work belongs on a channel of its own,
    /// so that the subscription methods above are the whole of what the core
    /// owes a frontend.
    pub(crate) fn update_sender(&self) -> UpdateFanout {
        self.update_tx.clone()
    }

    /// The number `key`'s next frame will be minted under: what a client
    /// reading the seat expects next, beside the occupant that names the
    /// epoch it belongs to.
    pub fn seat_next_seq(&self, key: &SessionSlot) -> u64 {
        self.update_tx.next_seq(key)
    }

    /// The frames `key`'s stream emitted under the numbers in `from..=to`,
    /// oldest first: the answer to a client's range ask while the seat's own
    /// window holds them.
    pub fn seat_frames_between(&self, key: &SessionSlot, from: u64, to: u64) -> Vec<SeatUpdate> {
        self.update_tx.frames_between(key, from, to)
    }

    /// The oldest number `key`'s window still holds, `None` for a seat that
    /// has emitted nothing: what tells a range answered from memory from one
    /// that has to be read off the transcript.
    pub fn seat_oldest_kept_seq(&self, key: &SessionSlot) -> Option<u64> {
        self.update_tx.oldest_kept(key)
    }

    /// How many times `key`'s stream has compacted: what a copy rebuilt from
    /// the seat's window reports, since the window holds only the boundaries
    /// after its front.
    pub fn seat_compaction_count(&self, key: &SessionSlot) -> u32 {
        self.update_tx.compactions(key)
    }

    /// How many times `key`'s stream had compacted before frame `seq`: the
    /// count a copy rebuilt from the window seeds with, so the boundaries it
    /// applies are counted exactly once.
    pub fn seat_compaction_count_before(&self, key: &SessionSlot, seq: u64) -> u32 {
        self.update_tx.compactions_before(key, seq)
    }

    /// How many of the numbers in `from..=to` on `key`'s stream no window
    /// holds: the frames that close an epoch are numbered but kept out of the
    /// ring, so a reader measuring whether a copy covers a stretch leaves them
    /// out of what it must account for.
    pub fn seat_unringed_between(&self, key: &SessionSlot, from: u64, to: u64) -> u64 {
        self.update_tx.unringed_between(key, from, to)
    }

    /// The fill window for `key` ending at `want`, measured in one snapshot
    /// of the seat's retained frames.
    ///
    /// `None` is returned only when `First` finds no usable front; every other
    /// `front` answers a window, and callers must compare `frames.len()`
    /// against `needed` to refuse a short range.
    pub fn seat_fill_window(
        &self,
        key: &SessionSlot,
        want: u64,
        base_from: u64,
        front: SeatWindowFront,
    ) -> Option<SeatFillWindow> {
        self.update_tx.fill_window(key, want, base_from, front)
    }

    /// Whether `key`'s latest epoch-opening seal carried rows, which no ring
    /// holds: what tells a copy filled from the window that it cannot reach
    /// the rows the epoch began with.
    pub fn seat_epoch_opened_with_rows(&self, key: &SessionSlot) -> bool {
        self.update_tx.epoch_opened_with_rows(key)
    }

    /// Borrow the workspace-side [`DomainSession`] for `key`.
    ///
    /// Returns the [`Arc`]-cloned mutex protecting the domain bucket.
    /// Callers `.lock()` to read or mutate. `None` when no
    /// `SessionTask` is registered for `key` (e.g., the session was
    /// closed or hasn't been spawned yet).
    ///
    /// Callers should hold the lock for the shortest scope possible;
    /// concurrent reducers and the per-session `SessionTask` share
    /// this mutex.
    pub fn domain_session_for(&self, key: &SessionSlot) -> Option<Arc<Mutex<DomainSession>>> {
        self.domain_handles.lock().get(key).cloned()
    }

    /// The prompts this forge has drawn in the seat's conversation, oldest
    /// first: the delivery ids a transcript read puts back on the CLI's own
    /// rows (#3073). Empty for a seat with no session task.
    ///
    /// **A read the server's page assembly makes, not a view's** - the
    /// surface reads it on the same blocking call that reads the transcript,
    /// and no client sees this list. It is bounded per occupant, and a row
    /// with no record there keeps the CLI's id, so a miss is a visible
    /// duplicate rather than a lost row.
    pub fn delivered_log(
        &self,
        slot: &SessionSlot,
    ) -> forge_primitives::transcript_rows::DeliveredLog {
        self.domain_session_for(slot)
            .map(|domain| domain.lock().delivered_log())
            .unwrap_or_default()
    }

    /// [`Self::delivered_log`] as a few numbers, for a caller that only needs
    /// to tell one delivery state from another: the bodies are not cloned, so
    /// a cache key costs a lock and four reads rather than up to 256 prompts.
    pub fn delivered_stamp(
        &self,
        slot: &SessionSlot,
    ) -> forge_primitives::transcript_rows::DeliveredStamp {
        self.domain_session_for(slot)
            .map(|domain| domain.lock().delivered_stamp())
            .unwrap_or_default()
    }

    /// The slash commands the CLI last advertised for the session at
    /// `slot`. Empty for a slot whose session has not connected yet, or
    /// whose CLI advertised none.
    pub fn available_commands_for(&self, slot: &SessionSlot) -> Vec<AvailableCommand> {
        self.domain_session_for(slot)
            .map(|domain| domain.lock().available_commands.clone())
            .unwrap_or_default()
    }

    /// The subagents the CLI last advertised for the session at `slot`.
    /// Empty in the same two cases as [`Self::available_commands_for`].
    pub fn available_agents_for(&self, slot: &SessionSlot) -> Vec<AvailableAgent> {
        self.domain_session_for(slot)
            .map(|domain| domain.lock().available_agents.clone())
            .unwrap_or_default()
    }

    /// The sub-agent instances the session at `slot` has folded, as the list
    /// the session task pushes when it moves.
    ///
    /// **A record reads this rather than folding the conversation itself.**
    /// The task folds a card per frame and announces the list moving, so a
    /// second fold over the held conversation would be a second answer to a
    /// question one fold already answers - and one that disagrees with the
    /// frames as soon as the conversation a record can see is shorter than the
    /// one the session has run.
    pub fn subagent_cards_for(
        &self,
        slot: &SessionSlot,
    ) -> Vec<forge_primitives::runtime_view::SubagentCard> {
        self.domain_session_for(slot)
            .map(|domain| domain.lock().cards_snapshot.clone())
            .unwrap_or_default()
    }

    /// Whether the session at `key` currently has a live agent
    /// handle stamped onto its [`DomainSession`]. Encapsulates the
    /// presence check so callers don't need to peek at
    /// `DomainSession.conn` directly - the field layout is a
    /// workspace internal.
    pub fn has_agent_for(&self, key: &SessionSlot) -> bool {
        self.domain_session_for(key).is_some_and(|d| d.lock().conn.is_some())
    }

    /// The non-default engine the seat's last launch resolved: `cli` for the
    /// `claude` CLI, and `None` for the built-in `forge` engine or while the
    /// seat holds no launch record. **The seat's own launch, never the
    /// project's configured engine**: a seat nothing has started has no
    /// engine to name, and a view that guessed from the config would mark a
    /// row that is not running one.
    pub fn configured_engine(&self, key: &SessionSlot) -> Option<forge_agent::client::Engine> {
        self.domain_session_for(key).and_then(|domain| domain.lock().configured_engine)
    }

    /// Apply a `/dictate` override edit to the session's `DomainSession`
    /// and echo the full set back. An unknown session is refused the same
    /// way the per-session commands are: there is nothing to edit.
    ///
    /// # Errors
    ///
    /// Returns [`DispatchError::UnknownSession`] when no `DomainSession`
    /// is registered for the key.
    fn apply_dictate_override(
        self: &Arc<Self>,
        key: &SessionSlot,
        update: crate::dictate::DictateOverrideUpdate,
    ) -> Result<(), DispatchError> {
        let Some(domain) = self.domain_session_for(key) else {
            return Err(DispatchError::UnknownSession(key.clone()));
        };
        match update {
            crate::dictate::DictateOverrideUpdate::Styling(v) => {
                domain.lock().dictate_overrides.styling = Some(v);
            }
            crate::dictate::DictateOverrideUpdate::Structure(v) => {
                domain.lock().dictate_overrides.structure = Some(v);
            }
            crate::dictate::DictateOverrideUpdate::Context(v) => {
                domain.lock().dictate_overrides.context = Some(v);
            }
            crate::dictate::DictateOverrideUpdate::Reset => {
                domain.lock().dictate_overrides = crate::dictate::DictateOverrides::default();
            }
        }
        let overrides = domain.lock().dictate_overrides;
        let _ = self
            .update_sender()
            .send(SessionUpdate::DictateOverrides { key: key.clone(), overrides });
        Ok(())
    }

    /// Dispatch a workspace-originated prompt under `PromptSource::Forge`.
    ///
    /// A delivery - a cron fire, a peer comm, a Gotify or Slack push - calls
    /// [`Self::dispatch_workspace_prompt_under`] with its own source and the
    /// id it minted for its typed update instead: its row then draws at the
    /// CLI's `started` carrying that source, and the server's held
    /// conversation gets the row. Forge's own words - a thread kick, an
    /// auto-continue, a board notice - take [`Self::dispatch_forged_prompt`],
    /// which forges their row at dispatch because nothing else carries them.
    pub fn dispatch_workspace_prompt(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
    ) -> Result<(), DispatchError> {
        self.dispatch_workspace_prompt_from(key, text, PromptSource::Forge)
    }

    /// [`Self::dispatch_workspace_prompt`], with the row's source label named
    /// by the caller: a delivery knows what it is (a cron fire, a Gotify
    /// notification, a peer comm) and the row drawn at the CLI's `started`
    /// has to say so.
    pub fn dispatch_workspace_prompt_from(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
        source: PromptSource,
    ) -> Result<(), DispatchError> {
        let uuid = match source {
            PromptSource::Forge => forge_sdk::request_id::next_forged_prompt_id(),
            _ => forge_sdk::request_id::next_prompt_id(),
        };
        self.dispatch_workspace_prompt_under(key, text, source, &uuid).map(|_| ())
    }

    /// [`Self::dispatch_workspace_prompt_from`] with the id supplied by the
    /// caller, for a site that already minted one: the typed update a delivery
    /// also sends carries the same id, so the row drawn at the CLI's `started`
    /// and the prompt's lifecycle frames are one thing by id.
    ///
    /// The answer says whether the prompt was run here or held for the
    /// successor of a swap or respawn, so a delivery whose hand-off it commits
    /// on an accepted prompt can tell "delivered" from "carried" (#3190).
    pub fn dispatch_workspace_prompt_under(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
        source: PromptSource,
        uuid: &str,
    ) -> Result<PromptDisposition, DispatchError> {
        self.dispatch_workspace_prompt_claiming(key, text, source, uuid, None)
    }

    /// [`Self::dispatch_workspace_prompt_under`] carrying the Slack claim a
    /// held delivery must settle: the drain records the claim on the domain,
    /// the prompt's own `started` frame commits it, and a window that ends
    /// without one releases it for re-offer.
    pub(crate) fn dispatch_workspace_prompt_claiming(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
        source: PromptSource,
        uuid: &str,
        slack_delivery: Option<crate::handoff::SlackHeldDelivery>,
    ) -> Result<PromptDisposition, DispatchError> {
        // A prompt arriving while the seat swaps its occupant waits for the
        // successor: the session on its way out must not start a turn the new
        // one would never carry. Every machinery delivery - peer, cron,
        // Gotify, Slack - comes through here, so one gate holds them all.
        // **The claim outlives this door.** A held prompt keeps it on the
        // hold; a routed one records it on the domain before the command is
        // routed, so the task's lifecycle settles it - a re-hold after the
        // route, or a session that dies before starting the prompt, has a
        // record to release (#3237, #3225 R1).
        let routed_claim = slack_delivery.clone();
        if self.hold_prompt(
            key,
            crate::handoff::HeldPrompt {
                text: text.clone(),
                attachments: Vec::new(),
                source,
                uuid: uuid.to_owned(),
                sender: None,
                slack_delivery,
            },
        ) {
            // A held prompt never reaches `route`, so it records its own op:
            // the runtime took the delivery and parked it, and that is the
            // last thing it was asked to do here.
            self.progress.record_op(crate::progress::seat_op(key, "PromptUnder"));
            return Ok(PromptDisposition::Held);
        }
        // The row a refusal draws, built before the command takes the prompt's
        // words. The typed update a delivery also sends no longer forges a row,
        // so without this a route failure would drop them silently.
        //
        // Only a source whose caller settles this error here draws: a `Forge`
        // prompt carries its own dispatch row (the failure notice's is forged
        // from its typed update downstream), and a live cron fire or Slack
        // batch is retried by its caller under a fresh id, so a row here would
        // paint the failed attempt as well as the delivered one.
        let fallback =
            matches!(source, PromptSource::Peer | PromptSource::Gotify | PromptSource::Board)
                .then(|| Message::display_only_user(text.clone(), uuid.to_owned()));
        // **Recorded before the command is visible.** The task may settle or
        // die the moment `route` hands the prompt over, so a claim recorded
        // after that return can land in a domain nothing settles - or be
        // dropped with the domain gone. The record goes in first, the way
        // the carry path records its own, and every way this door can fail
        // takes it back (#3225, R1).
        let routed_domain = self.domain_session_for(key);
        let recorded = match (routed_claim, routed_domain.as_ref()) {
            (Some(claim), Some(domain)) => {
                domain.lock().record_slack_claim(uuid, claim);
                true
            }
            (Some(claim), None) => {
                // No task owns this seat, so nothing here can settle the
                // claim: give it back rather than leave it in flight for the
                // process's life.
                claim.release(self);
                false
            }
            (None, _) => false,
        };
        // `route` rather than `dispatch`: the prompt has no frame of its own
        // to forge. Every source draws at the CLI's `started`; a row forged
        // here would draw it at dispatch instead.
        let result = self.route(Command::PromptUnder {
            key: key.clone(),
            text,
            attachments: Vec::new(),
            uuid: uuid.to_owned(),
            source,
            dispatch_id: None,
        });
        if result.is_err()
            && let Some(frame) = fallback
        {
            self.send_never_routed_row(key, frame, source);
        }
        // The take is scoped out of the domain's guard: the release is
        // store work, and a pump delivering to this seat waits on the slot's
        // mutex behind it.
        let claim = if result.is_err() && recorded {
            routed_domain.as_ref().and_then(|domain| domain.lock().take_slack_claim(uuid))
        } else {
            None
        };
        if let Some(claim) = claim {
            // The command never reached a task, so the claim goes back to
            // its sweep for a retry rather than reading as in flight.
            claim.release(self);
        }
        result.map(|()| PromptDisposition::Routed)
    }

    /// Send the row a prompt never got: `route` refused it before the session
    /// task saw it, so neither the CLI's `started` frame nor the task's own
    /// dispatch-failure fallback will ever draw the words. The caller builds
    /// them while it still owns them, and only calls this for a source it does
    /// not retry - a retried source draws on the retry, under a fresh id.
    pub(crate) fn send_never_routed_row(
        &self,
        key: &SessionSlot,
        mut frame: Message,
        source: PromptSource,
    ) {
        frame.stamp_if_absent(&crate::install::rfc3339_now());
        let _ = self.update_sender().send(SessionUpdate::ChatAppended {
            key: key.clone(),
            msg: frame,
            source: Some(source),
        });
    }

    /// Fire the continuation for a seat whose turn just failed: one prompt
    /// of forge's own, the moment the failure lands (#2146).
    ///
    /// Every non-cancelled failed turn is this one's to answer, whatever its
    /// class - a transient server error included, which nobody's retry
    /// ladder throws back at the CLI once the turn has died. The decision is
    /// taken under the lock; the dispatch is not.
    pub(crate) fn fire_auto_continue(self: &Arc<Self>, key: &SessionSlot) {
        let Some(domain) = self.domain_session_for(key) else {
            return;
        };
        let (reason, uuid) = {
            let mut guard = domain.lock();
            // Spent either way: the decision for this failure is made here,
            // so nothing can send the same nudge twice.
            let Some(pending) = guard.auto_continue.take() else {
                return;
            };
            guard.auto_continue_spent = true;
            // The prompt is keyed to the occupant the failure belonged to -
            // the same tick's fold cannot have moved it - so a replacement
            // drained ahead of it is not handed words about a history it
            // does not have; the check is where the queued prompt runs.
            let uuid = forge_sdk::request_id::next_forged_prompt_id();
            guard.auto_continue_queued = Some((uuid.clone(), guard.session_id.clone()));
            (pending.reason, uuid)
        };
        let text = auto_continue_prompt(&reason);
        if let Err(error) = self.dispatch_forged_prompt_under(key, text, uuid) {
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "auto_continue_dispatch_failed",
                slot = %key.display(),
                %error,
                "the continuation prompt for a failed turn could not be dispatched",
            );
            return;
        }
        tracing::info!(
            target: "forge_workspace::workspace",
            event_name = "auto_continued_failed_turn",
            slot = %key.display(),
            "continued a failed turn",
        );
    }

    /// Dispatch a workspace-originated prompt whose words no other frame
    /// draws: a thread kick, an auto-continue, a board notice, a handoff
    /// brief. [`Self::dispatch_workspace_prompt_under`] exactly, plus the
    /// frame - the machinery's source is the one the session task leaves to
    /// this forge, so a delivery (which draws at the CLI's `started`) must not
    /// be routed through here.
    pub fn dispatch_forged_prompt(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
    ) -> Result<(), DispatchError> {
        self.dispatch_forged_prompt_under(key, text, forge_sdk::request_id::next_forged_prompt_id())
    }

    /// [`Self::dispatch_forged_prompt`] with the id supplied by the caller,
    /// for a forged prompt an association has to outlive the dispatch: the
    /// auto-continue records the id it sent under, so the prompt can be
    /// matched where it runs. The frame and the prompt carry one id either
    /// way - the row a view draws and the turn the model receives are one
    /// thing by id.
    pub(crate) fn dispatch_forged_prompt_under(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
        uuid: String,
    ) -> Result<(), DispatchError> {
        self.dispatch_forged_prompt_held(key, text, uuid, true)
    }

    /// The brief a handoff's successor runs as its first turn.
    ///
    /// **Its own row, forged like the machinery's other prompts.** The
    /// successor's transcript opens with this prompt and the client draws it
    /// as the handoff procedure; the CLI never echoes a stdin prompt, so this
    /// frame is the page's only carrier of it.
    pub(crate) fn dispatch_handoff_brief(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
        uuid: String,
    ) -> Result<(), DispatchError> {
        self.dispatch_forged_prompt_held(key, text, uuid, true)
    }

    /// The handoff's own judgment prompt.
    ///
    /// **The one prompt a swap's gate lets through.** The gate opens when
    /// the handoff begins, and this is the prompt the handoff is built on:
    /// held like any other, it would wait for a successor that is waiting
    /// for it.
    pub(crate) fn dispatch_handoff_prompt(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
        uuid: String,
    ) -> Result<(), DispatchError> {
        self.dispatch_forged_prompt_held(key, text, uuid, false)
    }

    fn dispatch_forged_prompt_held(
        self: &Arc<Self>,
        key: &SessionSlot,
        text: String,
        uuid: String,
        holdable: bool,
    ) -> Result<(), DispatchError> {
        // Stamped at the forge: the CLI never echoes a prompt, so this row
        // opens every turn the machinery starts - and a page attaching
        // mid-turn anchors its running clock on the first row that carries a
        // stamp.
        let mut frame = Message::display_only_user(text.clone(), uuid.clone());
        frame.stamp_if_absent(&crate::install::rfc3339_now());
        // One source for both the dispatch and the frame the dispatch forges:
        // the row a view labels and the frame a reader's follow reads arm
        // alike only while they are one fact (#2198).
        let source = crate::protocol::PromptSource::Forge;
        let result = if holdable {
            self.dispatch_workspace_prompt_under(key, text, source, &uuid).map(|_| ())
        } else {
            self.route(Command::PromptUnder {
                key: key.clone(),
                text,
                attachments: Vec::new(),
                uuid,
                source,
                dispatch_id: None,
            })
        };
        if result.is_ok() {
            let _ = self.update_sender().send(SessionUpdate::ChatAppended {
                key: key.clone(),
                msg: frame,
                source: Some(source),
            });
        }
        result
    }

    /// Tell a row's live owner what the user just did to it, one line.
    ///
    /// **Forged, not plain.** The board's edits carry no envelope update of
    /// their own, so a prompt routed the plain way queues invisibly in a
    /// view - the forged frame is what draws the line the moment it lands.
    /// Silent for an ownerless row and a sleeping seat: the board is where
    /// that edit shows, and a prompt is a real turn.
    fn tell_row_owner(self: &Arc<Self>, task: &forge_primitives::tasks::Task, text: String) {
        if let Some(owner) = &task.owner
            && self.seat_is_live(owner)
        {
            let _ = self.dispatch_forged_prompt(owner, text);
        }
    }

    /// What a board notice calls the lane a move landed in: the board's own
    /// names, so `Pending` reads `backlog` as its lane does.
    fn lane_words(to: forge_primitives::tasks::TaskStatus) -> &'static str {
        use forge_primitives::tasks::TaskStatus;
        match to {
            TaskStatus::Pending => "backlog",
            TaskStatus::InProgress => "in progress",
            TaskStatus::Waiting => "waiting",
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Canceled => "canceled",
        }
    }

    /// Route a [`Command`]. Per-session commands (`cmd.key() ==
    /// Some(key)`) fan out to the matching `SessionTask`. App-level
    /// commands (`cmd.key() == None` - `SpawnProject`) route to the
    /// workspace's own handler.
    ///
    /// Test fallback: when no `SessionTask` is registered for `key`
    /// but a `DomainSession` carries a stub `AgentHandle` (e.g., the
    /// `Workspace::testing_stub` path), the command runs
    /// synchronously against that handle. This keeps `#[test]`-flavor
    /// unit tests (no tokio runtime) able to observe the
    /// `forge_primitives::AgentCommand` emitted on the stub's channel
    /// without spinning up an async actor.
    ///
    /// # Errors
    ///
    /// Returns [`DispatchError::UnknownSession`] when no `SessionTask`
    /// is registered for the requested key (e.g., the session was just
    /// closed), with one exception: a `ResumeSession` starts the seat on the
    /// id it names, which is the recovery a failed start leaves. Returns
    /// [`DispatchError::SessionClosed`] when the task's command receiver has
    /// been dropped.
    pub fn dispatch(self: &Arc<Self>, cmd: Command) -> Result<(), DispatchError> {
        self.dispatch_answered(cmd)
    }

    /// A snooze's until as the board states it: `activity`, or a duration
    /// from now. Anything else is `None`, so the refusal names the two
    /// forms.
    fn parse_snooze(stated: &str) -> Option<forge_primitives::tasks::SnoozeUntil> {
        let stated = stated.trim();
        if stated.eq_ignore_ascii_case("activity") {
            return Some(forge_primitives::tasks::SnoozeUntil::Activity);
        }
        let period = forge_primitives::tasks::Estimate::parse(stated)?;
        Some(forge_primitives::tasks::SnoozeUntil::At(
            std::time::SystemTime::now() + std::time::Duration::from_secs(period.secs),
        ))
    }

    /// Dispatch one command a view sent over the socket.
    ///
    /// The same dispatch as [`Self::dispatch`]: the frame a prompt draws is
    /// the session task's, emitted when the CLI starts it, so no entry needs
    /// to say which door the words came through.
    ///
    /// # Errors
    ///
    /// As [`Self::dispatch`].
    pub fn dispatch_from_view(self: &Arc<Self>, cmd: Command) -> Result<(), DispatchError> {
        self.dispatch_answered(cmd)
    }

    /// Route a command, answering the prompts forge handles itself.
    ///
    /// **A prompt draws its turn in the session task, never here** (#2816):
    /// the queue carries its words from dispatch and the page takes the row
    /// when the CLI starts it. Only the answer a forge command, a misuse or an
    /// unrunnable slash name owes is emitted from this path, because the task
    /// never sees those prompts.
    ///
    /// NOT from `dispatch_workspace_prompt`, which is the machinery's path: a
    /// delivery takes `dispatch_workspace_prompt_from` and draws at the CLI's
    /// `started`, so neither path forges the refusal's frame.
    fn dispatch_answered(self: &Arc<Self>, cmd: Command) -> Result<(), DispatchError> {
        // The id is minted HERE, before the prose is taken, so the prompt and
        // its lifecycle frames carry one thing by id: a plain `Prompt` becomes
        // the `PromptUnder` the rest of the tree already treats identically,
        // keeping the mint on one path instead of two.
        let cmd = match cmd {
            Command::Prompt { key, text, attachments } => Command::PromptUnder {
                key,
                text,
                attachments,
                uuid: forge_sdk::request_id::next_prompt_id(),
                source: crate::protocol::PromptSource::You,
                dispatch_id: None,
            },
            Command::PromptUnder { key, text, attachments, uuid, source, dispatch_id, .. } => {
                Command::PromptUnder { key, text, attachments, uuid, source, dispatch_id }
            }
            other => other,
        };
        let key = match &cmd {
            Command::PromptUnder { key, .. } => Some(key.clone()),
            _ => None,
        };
        // A composer's text that names a forge command is FORGE'S, not the
        // CLI's. Decided here rather than in a view, because this is where
        // both entries dispatch: the UI's own entry and the socket's reach
        // the same commands only by taking the same path, and some of these
        // names the CLI answers differently or not at all - `/new` is its own
        // `/clear`, which rotates a conversation forge never records.
        //
        // A forge command's answer comes back with the outcome rather than
        // being emitted where it is decided, so it lands after the command has
        // run and never before a refusal that wrote nothing.
        let (outcome, answer, answered_here) = match &cmd {
            Command::PromptUnder { key, text, .. } => match crate::prompt::forge_invocation(text) {
                Some(crate::prompt::Invocation::Command(prompt)) => {
                    let (outcome, answer) = self.run_forge_prompt(key, &prompt);
                    (outcome, answer, true)
                }
                Some(crate::prompt::Invocation::Misuse(usage)) => {
                    (Ok(()), Some(forge_misuse(usage)), true)
                }
                None => {
                    if let Some(refusal) = self.unrunnable_slash_name(key, text) {
                        (Ok(()), Some(forge_misuse(&refusal)), true)
                    } else {
                        (self.route(cmd), None, false)
                    }
                }
            },
            _ => (self.route(cmd), None, false),
        };
        // A refused prompt never reached a model, so the refusal is written to
        // the asking socket alone. The task draws the prompt's row once it has
        // it, so a route refusal never draws one.
        if answered_here
            && outcome.is_ok()
            && let Some(key) = key
            && let Some((severity, answer)) = answer
        {
            self.notice(&key, severity, &answer);
        }
        outcome
    }

    /// Run one of forge's own commands against `key`'s seat.
    ///
    /// The launch settings are built here rather than taken from the caller:
    /// a view that supplied its own would spawn a session with what its own
    /// snapshot happened to hold, and a client has no snapshot to supply.
    ///
    /// The answer is returned rather than emitted, so the dispatcher can land
    /// it after the command has run.
    fn run_forge_prompt(
        self: &Arc<Self>,
        key: &SessionSlot,
        prompt: &crate::prompt::ForgePrompt,
    ) -> (Result<(), DispatchError>, Option<ForgeAnswer>) {
        use crate::prompt::ForgePrompt;
        // A mode the CLI has no name for is answered rather than sent: the
        // command carries the enum, so an unparsed one cannot be dispatched
        // at all.
        let command = match prompt {
            ForgePrompt::NewSession => {
                let (cwd, launch_settings) = self.spawn_inputs(key);
                // **A replacement is not a sweep**: the slot stays and the
                // previous occupant's tabs close before the new one starts.
                self.replace_browser_seat(key);
                Command::NewSession {
                    key: key.clone(),
                    cwd,
                    launch_settings,
                    session_id: None,
                    handoff_build: false,
                }
            }
            // The brief is asked of the session: the same process the
            // automatic trigger runs, with the trigger being the person.
            ForgePrompt::Handoff => Command::Handoff { key: key.clone(), brief: None },
            ForgePrompt::ResumeSession { session_id } => {
                let (cwd, launch_settings) = self.spawn_inputs(key);
                self.replace_browser_seat(key);
                Command::ResumeSession {
                    key: key.clone(),
                    session_id: session_id.clone(),
                    cwd,
                    launch_settings,
                }
            }
            ForgePrompt::ShowMode => return self.show_mode(key),
            ForgePrompt::SetMode { mode } => {
                let Some(mode) = forge_primitives::permission::PermissionMode::from_wire(mode)
                else {
                    return (Ok(()), Some(forge_misuse(&format!("Unknown mode: {mode}"))));
                };
                Command::SetMode { key: key.clone(), mode }
            }
            ForgePrompt::SetModel { model } => {
                Command::SetModel { key: key.clone(), model: model.clone() }
            }
            ForgePrompt::ShowEffort => return self.show_effort(key),
            ForgePrompt::SetEffort { level } => return self.set_effort(key, level),
        };
        (self.route(command), None)
    }

    /// **A bare `/mode` answers what the session is on**, not what the
    /// command's usage is (#1626). The hook's observation outranks the
    /// launch's own setting - the precedence the inspector draws - because
    /// the CLI can change mode without re-emitting status. A session that
    /// has reported neither is answered with the usage line it answered
    /// before.
    fn show_mode(&self, key: &SessionSlot) -> (Result<(), DispatchError>, Option<ForgeAnswer>) {
        let mode = self.domain_session_for(key).and_then(|domain| {
            let domain = domain.lock();
            domain.observed_permission_mode.or(domain.configured_permission_mode)
        });
        (
            Ok(()),
            Some(match mode {
                Some(mode) => (NoticeSeverity::Info, format!("Mode: {}", mode.as_wire())),
                None => forge_misuse("Usage: /mode <id>"),
            }),
        )
    }

    /// **A bare `/effort` answers the level in force**, on `show_mode`'s
    /// terms: the observed level, else the one the launch asked for (#1626).
    fn show_effort(&self, key: &SessionSlot) -> (Result<(), DispatchError>, Option<ForgeAnswer>) {
        let level = self.domain_session_for(key).map(|domain| {
            let domain = domain.lock();
            domain.observed_effort.unwrap_or(domain.configured_effort)
        });
        (
            Ok(()),
            Some(match level {
                Some(level) => (NoticeSeverity::Info, format!("Effort: {}", level.as_stored())),
                None => forge_misuse("Usage: /effort <level>"),
            }),
        )
    }

    /// Tell the fleet a `/new` or `/resume` kept the slot and swapped the
    /// occupant, so the previous occupant's tabs close. **Best-effort**, like
    /// the spawn's own warm: a workspace with no fleet has no tabs to replace.
    pub(crate) fn replace_browser_seat(&self, seat: &SessionSlot) {
        let (Some(host), Ok(runtime)) =
            (self.browser_host(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        let seat = seat.clone();
        runtime.spawn(async move { host.replace_seat(&seat).await });
    }

    /// **A session ended**, told to the fleet as a fact rather than left to
    /// the next sweep: a sweep rebuilds its set from configuration, so a
    /// closed orchestrator is still in it. The tombstone is synchronous, so it lands
    /// before the release work; the tab close is the fleet's own async work.
    fn release_browser_seat(&self, seat: &SessionSlot) {
        let Some(host) = self.browser_host() else { return };
        host.session_ended(seat);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            // **The tombstone landed; the tab close did not.** A close
            // called off a runtime thread leaves the seat's tabs to the next
            // sweep, and says so rather than returning silently.
            tracing::warn!(
                target: "forge_workspace::workspace",
                seat = %seat.display(),
                "a seat ended but its browser tab replacement could not be spawned \
                 (event_name browser_seat_end_without_replacement)"
            );
            return;
        };
        let seat = seat.clone();
        runtime.spawn(async move { host.replace_seat(&seat).await });
    }

    /// The cwd and settings a re-spawn on `key` carries.
    fn spawn_inputs(&self, key: &SessionSlot) -> (String, SessionLaunchSettings) {
        let cwd = self.cwd_for_session(key).unwrap_or_default();
        let launch_settings = self.launch_settings_for(key, &cwd);
        (cwd, launch_settings)
    }

    /// Start a seat when no task is running for it: the `/resume <old-id>`
    /// recovery a failed handoff names, and a `/new` that mints a fresh id.
    ///
    /// An orchestrator goes through the project wake, so a failed start
    /// surfaces the same `ConnectionFailed` and the same fallback a wake has.
    /// The id is recorded first because that path resumes the slot's stored
    /// id; a resume names a transcript that already exists, so a failed start
    /// leaves a real id rather than an unrun one, and a `/new` mints the
    /// fresh one the wake then starts under. A thread goes through the spawn
    /// its boot re-spawn uses, with the row's own charter, tree and family
    /// selection; a fresh thread spawn mints its own id, so its window waits
    /// for the first connect.
    ///
    /// **The replacement window opens here, workspace-side.** A seat with no
    /// live task has no `SessionTask` to open one, and the first connect this
    /// starts is the successor's: a delivery arriving before then is held and
    /// drained by that connect, instead of being routed into a task that is
    /// not there while the delivery's claim is already in flight (#3190).
    /// **One replacement at a time**: a second command while this window is
    /// in flight is refused rather than starting a second successor for the
    /// one seat (#3225, C1).
    fn start_without_task(
        self: &Arc<Self>,
        key: &SessionSlot,
        session_id: Option<String>,
        launch_settings: SessionLaunchSettings,
        failure_reason: &str,
        fresh: bool,
    ) -> Result<(), DispatchError> {
        let attempt = self
            .open_replacement(key, crate::handoff::WindowKind::Respawn)
            .map_err(|_| DispatchError::ReplacementInFlight(key.clone()))?;
        if key.is_orchestrator() {
            let successor = session_id.unwrap_or_else(|| self.fresh_session_id_for(key));
            self.note_running_session_id(key, &successor);
            self.set_successor(key, attempt, &successor);
            // The failure is surfaced by the frame the handler emits; this
            // recovery path has no caller to answer with it.
            if crate::spawn::handle_spawn_project_as(self, key.project(), launch_settings, fresh)
                .is_err()
            {
                // Nothing started, so nothing will connect: give back what
                // the window took.
                self.settle_unstarted_window(key, attempt, failure_reason);
            }
            return Ok(());
        }
        let Some(view) = self
            .list_projects()
            .into_iter()
            .find(|view| view.org == key.org() && view.name == key.project())
        else {
            self.settle_unstarted_window(key, attempt, failure_reason);
            return Err(DispatchError::UnknownSession(key.clone()));
        };
        let row = match self.stored_thread_row(&view.key, key.label()) {
            Ok(Some(row)) => row,
            Ok(None) => {
                self.settle_unstarted_window(key, attempt, failure_reason);
                return Err(DispatchError::UnknownSession(key.clone()));
            }
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    event_name = "resume_thread_row_unreadable",
                    slot = %key.display(),
                    %error,
                    "the thread's row could not be read; a task-less start needs it for the charter and tree",
                );
                self.settle_unstarted_window(key, attempt, failure_reason);
                return Err(DispatchError::UnknownSession(key.clone()));
            }
        };
        // A resumed thread's window names the id it is resuming; a fresh one
        // waits for whichever occupant the spawn starts.
        let resuming = !fresh && session_id.is_some();
        if let Some(session_id) = session_id.as_deref() {
            self.set_successor(key, attempt, session_id);
        }
        // A fresh start that names its successor's id explicitly (a
        // task-less handoff's `NewSession`) still has to reach the handler
        // as a fresh occupant, not a resume of the stored conversation.
        if fresh && let Some(session_id) = session_id.as_deref() {
            self.mark_fresh_thread_start(&view.key, key.label(), session_id);
        }
        let (return_to, mut reply) = tokio::sync::oneshot::channel();
        let outcome = self.dispatch(Command::SpawnThread {
            project_key: view.key.clone(),
            label: key.label().to_owned(),
            charter: row.charter.unwrap_or_default(),
            spawned_by: SessionSlot::orchestrator(key.org(), key.project()),
            resume_existing: session_id,
            // **An explicit `/resume` or `/new` is the reader's own act**, so
            // it delivers the re-orient kick whatever the row says: unlike a
            // boot re-spawn or a heal, the person is asking this seat to
            // carry on.
            kick: row.resume_kick.or_else(|| Some(DYNAMIC_THREAD_RESTART_NOTE.to_owned())),
            resume_kick: None,
            interactive: row.interactive.unwrap_or(false),
            mcp_families: row.mcp_families,
            cwd: row.cwd,
            // The engine the thread's own record holds: an explicit
            // `/resume` of a thread spawned with one lands back on it.
            engine: row.engine,
            // **A user-driven restore is the row restore a boot re-spawn
            // does.** The row already holds the thread's cap slot and tree,
            // so the restore semantics fit: no cap check, and a failure kept
            // as the visible tombstone. The refusal the handler does answer
            // is surfaced below rather than dropped.
            from_boot_respawn: true,
            return_to: Some(return_to),
        });
        self.clear_fresh_thread_start(&view.key, key.label());
        // The handler answers before it returns, so a restore that was
        // refused says why instead of echoing as accepted.
        let refused = match reply.try_recv() {
            Ok(Err(reason)) => {
                self.notice(
                    key,
                    NoticeSeverity::Error,
                    &format!(
                        "the {} was refused: {reason}",
                        if resuming { "resume" } else { "new" }
                    ),
                );
                true
            }
            _ => false,
        };
        if outcome.is_err() || refused {
            // Nothing started, so nothing will connect: give back what the
            // window took.
            self.settle_unstarted_window(key, attempt, failure_reason);
        }
        outcome
    }

    /// The `/resume <old-id>` recovery a failed handoff names.
    fn resume_without_task(
        self: &Arc<Self>,
        key: &SessionSlot,
        session_id: &str,
        launch_settings: SessionLaunchSettings,
    ) -> Result<(), DispatchError> {
        self.start_without_task(
            key,
            Some(session_id.to_owned()),
            launch_settings,
            "the resume failed before this prompt could run",
            false,
        )
    }

    /// Record the attempt this spawn adopted on the seat's domain, if it
    /// adopted one.
    ///
    /// **A spawn that did not adopt leaves the marker alone.** Writing the
    /// result unconditionally erased a running task's closing key when a
    /// spawn whose intended id did not match reached the seat: the task's
    /// window stayed owned and became unclosable, holding every later
    /// replacement off and its deliveries unsettled (#3225, delta 3).
    fn record_adoption(
        &self,
        slot: &SessionSlot,
        intended: &str,
        domain: &Arc<Mutex<DomainSession>>,
    ) {
        if let Some(attempt) = self.adopt_window(slot, intended) {
            domain.lock().adopted_attempt = Some(attempt);
        }
    }

    /// **A spawn that loses the seat still ends the window it named.** Rule
    /// B's corollary: a window ends by its spawn's first connect or by a
    /// settlement when that spawn cannot become the seat. A named spawn can
    /// lose a cold-spawn race and hand back the winner's handle without
    /// adopting - with no closer, the window would hold its prompts and
    /// their claims for ever. **The check and the take are one lock
    /// acquisition** (rule B's state machine): a window a spawn adopts in
    /// between is Adopted, and the settler refuses it (#3225, W1).
    fn settle_window_named_for(self: &Arc<Self>, slot: &SessionSlot, intended: &str) {
        let Some(closed) = self.take_unadopted_window_named(slot, intended) else { return };
        self.settle_closed_window(slot, closed, "the replacement lost the seat to another spawn");
    }

    /// Settle what a window held when nothing will connect for it: a Slack
    /// claim goes back to its sweep and each press ends unsent under
    /// `reason`. **Only the attempt the caller opened is closed**: a later
    /// window on the seat is another replacement's and its holds are not this
    /// failure's to settle. A settler's close refuses a window a spawn has
    /// adopted; that window's own connect or death closes it (#3225, W1).
    fn settle_unstarted_window(
        self: &Arc<Self>,
        key: &SessionSlot,
        attempt: crate::handoff::Attempt,
        reason: &str,
    ) {
        let Some(closed) = self.close_window(key, attempt, "start_failed") else { return };
        self.settle_closed_window(key, closed, reason);
    }

    /// The ending for a window that has already been closed under the
    /// windows lock: one ending per held prompt, exactly once (#3225, P2).
    fn settle_closed_window(
        self: &Arc<Self>,
        key: &SessionSlot,
        closed: crate::handoff::ClosedWindow,
        reason: &str,
    ) {
        if !closed.held.is_empty() {
            // A start that never came up is the reader's cue for why a
            // delivery did not land: which seat, and how many presses it is
            // giving back to their sweeps.
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "replacement_start_failed_holds_released",
                slot = %key.display(),
                released = closed.held.len(),
                reason = %reason,
                "the replacement never started; its held deliveries go back to their sweeps",
            );
        }
        for prompt in closed.held {
            // Nothing held here will run: take the queue copy out and give
            // the claim back, wherever it is held - the ending below is this
            // prompt's only one.
            self.settle_held_prompt(key, &prompt.uuid, prompt.slack_delivery.as_ref());
            let (state, source) =
                crate::session_task::forge_not_sent(reason, "the session never started");
            if let Some(domain) = self.domain_session_for(key) {
                domain.lock().record_queue_ending(
                    prompt.text.clone(),
                    reason.to_owned(),
                    prompt.source,
                );
            }
            let _ = self.update_sender().send(SessionUpdate::PromptLifecycle {
                key: key.clone(),
                uuid: prompt.uuid.clone(),
                state,
                source,
            });
            if let Some(sender) = &prompt.sender {
                self.notice_undelivered_message(
                    sender,
                    key,
                    crate::peers::PeerFailureReason::TargetConnectionFailed,
                );
            }
        }
    }

    /// Fill in the launch settings a caller did not build.
    ///
    /// A caller with its own snapshot of the documents builds them and
    /// hands them over; a client has no config to read, so a spawn it asks
    /// for arrives with none, and a spawn that ran on those alone would carry
    /// no language, no model and the CLI's own defaults for permissions,
    /// effort and output style - a session launched differently from one
    /// started with the documents in hand.
    ///
    /// Read from the workspace's own config dir, which is what a session with
    /// no account-scoped dir of its own runs under. A caller bound to an
    /// account builds its own from that account, so the two can differ where
    /// an account names a dir of its own - and where they do, the caller that
    /// supplied settings keeps them.
    fn fill_launch_settings(&self, launch_settings: &mut SessionLaunchSettings, cwd: Option<&str>) {
        if launch_settings.settings.is_some() {
            return;
        }
        let empty = || serde_json::Value::Object(serde_json::Map::new());
        let documents_cwd = cwd.filter(|cwd| !cwd.is_empty()).map(std::path::Path::new);
        let documents =
            forge_userdata::settings::settings_documents(self.config_dir(), documents_cwd);
        let user = documents.user.unwrap_or_else(empty);
        let local = documents.project_local.unwrap_or_else(empty);
        let preferences = self.user_preferences().unwrap_or_else(empty);
        let built = crate::launch_settings::session_launch_settings(
            &crate::launch_settings::LaunchSettingsDocuments {
                user: &user,
                local: &local,
                preferences: &preferences,
            },
        );
        launch_settings.language = built.language;
        launch_settings.settings = built.settings;
        launch_settings.agent_progress_summaries = built.agent_progress_summaries;
    }

    /// `/effort <level>`: write the level the next launch reads.
    ///
    /// A settings write rather than a session command - the CLI carries no
    /// control request for effort - so it lands in the same document the
    /// launch builder reads and takes effect when the session next starts.
    fn set_effort(
        self: &Arc<Self>,
        key: &SessionSlot,
        level: &str,
    ) -> (Result<(), DispatchError>, Option<ForgeAnswer>) {
        let Some(level) = forge_primitives::EffortLevel::from_stored(level) else {
            return (Ok(()), Some(forge_misuse(&format!("Unknown effort level: {level}"))));
        };
        // The seat's own config dir where there is one, and the one forge runs
        // under otherwise: effort is a user-level setting, so it does not
        // depend on a session being live.
        let config_dir =
            self.config_dir_for(key).unwrap_or_else(|| self.config_dir().to_path_buf());
        let path = config_dir.join("settings.json");
        let held = forge_userdata::settings::settings_documents(&config_dir, None)
            .user
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        // A settings file holding something other than an object is one this
        // cannot add a key to. Writing the key alone is better than reporting
        // a success over a document nothing was added to.
        let mut document =
            if held.is_object() { held } else { serde_json::Value::Object(serde_json::Map::new()) };
        document["effortLevel"] = serde_json::Value::String(level.as_stored().to_owned());
        match forge_userdata::settings::save_document(&path, &document) {
            Ok(()) => (
                Ok(()),
                Some((
                    NoticeSeverity::Info,
                    format!("Effort: {} (takes effect next session)", level.label()),
                )),
            ),
            Err(err) => (Ok(()), Some(forge_misuse(&format!("Failed to save effort: {err}")))),
        }
    }

    /// The line to answer a slash name this session cannot run, or `None`
    /// when the text is the CLI's to read.
    ///
    /// What a session can run is what its CLI advertised, or one of the names
    /// the CLI resolves without advertising ([`crate::prompt::FORWARDED`]).
    /// A session that has advertised nothing refuses nothing: an empty
    /// catalogue is not knowing, and refusing on ignorance would drop names
    /// the CLI has.
    fn unrunnable_slash_name(&self, key: &SessionSlot, text: &str) -> Option<String> {
        let name = text.split_whitespace().next()?;
        if !name.starts_with('/') {
            return None;
        }
        let advertised = self.available_commands_for(key);
        if advertised.is_empty()
            || advertised
                .iter()
                .any(|command| forge_agent::translate::commands::slash_name(&command.name) == name)
            || crate::prompt::is_forwarded_name(name)
        {
            return None;
        }
        Some(format!("{name} is not yet supported"))
    }

    /// Emit one line the core has for a view about `key`.
    pub(crate) fn notice(&self, key: &SessionSlot, severity: NoticeSeverity, text: &str) {
        let _ = self.update_sender().send(SessionUpdate::Notice {
            key: key.clone(),
            id: crate::protocol::new_notice_id(),
            severity,
            text: text.to_owned(),
        });
    }

    /// The settings a launch on `key` carries, read from the same documents
    /// the CLI reads.
    pub(crate) fn launch_settings_for(
        &self,
        key: &SessionSlot,
        cwd: &str,
    ) -> SessionLaunchSettings {
        let empty = || serde_json::Value::Object(serde_json::Map::new());
        // An empty cwd is no cwd: joining `.claude/settings.local.json` onto
        // one would read it against the process working directory.
        let documents_cwd = (!cwd.is_empty()).then(|| std::path::Path::new(cwd));
        let documents = self.settings_documents(key, documents_cwd);
        let user =
            documents.as_ref().and_then(|documents| documents.user.clone()).unwrap_or_else(empty);
        let local = documents
            .as_ref()
            .and_then(|documents| documents.project_local.clone())
            .unwrap_or_else(empty);
        let preferences = self.user_preferences().unwrap_or_else(empty);
        crate::launch_settings::session_launch_settings(
            &crate::launch_settings::LaunchSettingsDocuments {
                user: &user,
                local: &local,
                preferences: &preferences,
            },
        )
    }

    /// Route a command that carries no frame of its own.
    pub(crate) fn route(self: &Arc<Self>, mut cmd: Command) -> Result<(), DispatchError> {
        // The stall watchdog's subject: most user commands and every delivery
        // that reaches routing cross this funnel, so the last op the runtime
        // took is usually named here. Only a forge-command prompt answered
        // inline in `dispatch_answered` returns before this point and records
        // nothing; the subject's age in the report is what keeps that
        // absence honest rather than making the name look current. Written
        // before the routing decisions, because a command that never reaches
        // a task is still what the runtime was asked to do when it stopped.
        self.progress.record_op(crate::progress::subject_for(&cmd));
        // A spawn a caller could not complete is completed here, ahead of
        // routing: a client has no config to read, so what it sends carries no
        // settings, and a spawn that ran on those alone would carry no
        // language and the CLI's own defaults for permissions, effort and
        // output style. Ahead of the intercept below because a command is
        // finished before it is dispatched, and what a test reads there is
        // what the handler will receive.
        if let Command::SpawnProject { project_name, launch_settings } = &mut cmd {
            let cwd = self
                .find_project_view_by_name(project_name)
                .map(|project| project.path.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.fill_launch_settings(launch_settings, Some(&cwd));
        }
        // Test intercept (when armed): capture EVERY Command - both
        // app-level and per-session - before any routing. Tests use
        // this to assert what would have been dispatched without
        // spinning up real subprocesses or stub SessionTasks. Always
        // a no-op in production builds without the testing feature.
        #[cfg(any(test, feature = "testing"))]
        {
            let mut intercept = self.command_intercept.lock();
            if let Some(buffer) = intercept.as_mut() {
                buffer.push(cmd);
                return Ok(());
            }
        }
        // A prompt already answered, or one that asked something else, is a
        // dock that is gone: the reader's click did nothing. The session task
        // itself just logs that, and by the time it sees the answer the caller
        // is long gone - so it is refused here, the last layer that can still
        // tell one.
        match &cmd {
            Command::RespondPermission { key, tool_id, .. } => {
                let waiting = self
                    .domain_session_for(key)
                    .is_some_and(|domain| domain.lock().awaits_permission(tool_id));
                if !waiting {
                    return Err(DispatchError::NoPromptWaiting {
                        key: key.clone(),
                        tool_id: tool_id.clone(),
                    });
                }
            }
            Command::RespondQuestion { key, tool_id, .. } => {
                let waiting = self
                    .domain_session_for(key)
                    .is_some_and(|domain| domain.lock().awaits_question(tool_id));
                if !waiting {
                    return Err(DispatchError::NoPromptWaiting {
                        key: key.clone(),
                        tool_id: tool_id.clone(),
                    });
                }
            }
            Command::RespondSlackPost { key, id, .. } => {
                let waiting = self.slack.slack_draft_waiting(*id, key);
                if !waiting {
                    return Err(DispatchError::NoDraftWaiting { key: key.clone(), id: *id });
                }
            }
            Command::RespondBrowserHandOff { key, id, .. } => {
                let waiting = self.browser_handoff_waiting(*id, key);
                if !waiting {
                    return Err(DispatchError::NoBrowserHandOffWaiting {
                        key: key.clone(),
                        id: *id,
                    });
                }
            }
            Command::RespondTerminalHandOff { key, id, .. } => {
                let waiting = self.terminal_handoff_waiting(*id, key);
                if !waiting {
                    return Err(DispatchError::NoTerminalHandOffWaiting {
                        key: key.clone(),
                        id: *id,
                    });
                }
            }
            Command::AnswerDocumentHandOff { key, id, .. } => {
                let waiting = self.document_handoff_waiting(*id, key);
                if !waiting {
                    return Err(DispatchError::NoDocumentHandOffWaiting {
                        key: key.clone(),
                        id: *id,
                    });
                }
            }
            Command::RespondSettingsWrite { key, id, .. } => {
                let waiting = self.settings_write_waiting(*id, key);
                if !waiting {
                    return Err(DispatchError::NoSettingsWriteWaiting {
                        key: key.clone(),
                        id: *id,
                    });
                }
            }
            Command::RespondVaultAsk { key, id, .. } => {
                let waiting = self.vault_asks.is_waiting(*id, key);
                if !waiting {
                    return Err(DispatchError::NoVaultAskWaiting { key: key.clone(), id: *id });
                }
            }
            _ => {}
        }
        if let Some(key) = cmd.key() {
            // The /dictate override edits are workspace state on the
            // DomainSession, never agent traffic: apply inline and
            // echo, ahead of the SessionTask routing below.
            match cmd {
                Command::SetDictateOverride { key, update } => {
                    return self.apply_dictate_override(&key, update);
                }
                Command::ResetDictateOverrides { key } => {
                    return self.apply_dictate_override(
                        &key,
                        crate::dictate::DictateOverrideUpdate::Reset,
                    );
                }
                // The seat's voice state: workspace state, never agent
                // traffic, so it does not ride the session task.
                Command::VoiceMode { key, on, explicit, initiator } => {
                    let client = initiator.unwrap_or(0);
                    let voice = self.voice_service();
                    if voice.enabled() {
                        voice.set_listening(&key, client, on, explicit);
                    }
                    let listeners = u32::try_from(voice.listeners(&key)).unwrap_or(u32::MAX);
                    let _ =
                        self.update_sender().send(SessionUpdate::VoiceModeState { key, listeners });
                    return Ok(());
                }
                _ => {}
            }
            let key = key.clone();
            // **A hand-off parked by the outgoing occupant cannot outlive
            // it.** `/new` and `/resume` replace the session that is waiting,
            // and a park left behind would blind the new occupant's first
            // terminal call with an ask nobody owns.
            if matches!(&cmd, Command::NewSession { .. } | Command::ResumeSession { .. }) {
                self.abandon_terminal_hand_offs(&key);
            }
            // /new and /resume re-spawn on the already-pooled handle, where
            // get_agent_handle_at_key's stamp never runs.
            let resuming = matches!(&cmd, Command::ResumeSession { .. });
            if let Command::NewSession { launch_settings, .. }
            | Command::ResumeSession { launch_settings, .. } = &mut cmd
            {
                let pooled =
                    self.pool.lock().get(&key).map(|p| (p.permission_mode, p.account.clone()));
                match pooled {
                    // A resume on a seat whose task has gone has no pooled
                    // handle by design; the wake's own spawn stamps it. The
                    // warning is for a live seat caught between teardown and
                    // release.
                    None if resuming => tracing::debug!(
                        target: "forge_workspace::workspace",
                        event_name = "resume_without_pool_entry",
                        slot = %key.display(),
                        "a task-less resume has no pooled handle to stamp; the wake's spawn stamps itself",
                    ),
                    None => tracing::warn!(
                        target: "forge_workspace::workspace",
                        slot = %key.display(),
                        "permission_mode stamp skipped: respawn routed but no pool entry \
                         (release_session teardown window)",
                    ),
                    Some((mode, account)) => {
                        if let Some(mode) = mode {
                            spawn::stamp_permission_mode(launch_settings, mode);
                        } else {
                            tracing::debug!(
                                target: "forge_workspace::workspace",
                                slot = %key.display(),
                                account = %account.0,
                                "respawn keeps the launcher default: no project resolved for \
                                 this session, so there is no permission mode to stamp",
                            );
                        }
                    }
                }
            }
            let senders = self.command_senders.lock();
            if let Some(sender) = senders.get(&key) {
                // Stamp turn_pending only on the routed path (set + route
                // together) so the in-flight guards can't race a Prompt
                // whose wire-lagged `Running` echo hasn't landed yet. The
                // committed turn also spends the previous turn's failure
                // mark: the newest turn is this one now.
                let mut committed = false;
                if matches!(cmd, Command::Prompt { .. } | Command::PromptUnder { .. })
                    && let Some(domain) = self.domain_session_for(&key)
                {
                    let mut guard = domain.lock();
                    // A prompt committed with no turn in flight starts a new
                    // one, and a cancel stamp the last turn left armed expires
                    // here: nothing would spend it, and left standing it would
                    // exempt this turn's genuine failure. A prompt that only
                    // queues behind a busy turn keeps the stamp - that turn
                    // is still the one it was armed for, and its error Result
                    // still has to read as the reader's own cancel.
                    //
                    // The nudge is the running turn's for the same reason:
                    // a queued prompt is not the turn that will fail next.
                    //
                    // The failure mark is the run's too. A committed prompt
                    // spends it because the newest turn is then this one; a
                    // prompt that only queues has committed nothing, and
                    // clearing the mark there leaves a failure nobody has
                    // seen drawing no rail mark.
                    if !guard.turn_in_flight() {
                        guard.pending_cancel = false;
                        guard.auto_continue = None;
                        guard.failed_turn_at = None;
                    }
                    committed = guard.commit_turn();
                    // **The row follows the working predicate, written while
                    // the domain guard is still held** so a concurrent
                    // event-end sync cannot land an older read over it.
                    self.record_seat_working(&key, guard.working());
                }
                // A prompt the reader's own hands sent moves the seat on: a
                // death trace still standing is taken with it, whether the
                // prompt commits a turn or queues behind one - it is the
                // reader looking, not the turn. A cron's, a peer's or
                // forge's own prompt is not, so none of those spends it.
                if let Command::PromptUnder { source: crate::protocol::PromptSource::You, .. } =
                    &cmd
                {
                    self.spend_death(&key);
                }
                // Arm the cancel stamp on the routed path, so the turn's
                // own failed `Result` can tell a reader's interrupt from a
                // genuine error. An idle Cancel arms nothing.
                if matches!(cmd, Command::Cancel { .. })
                    && let Some(domain) = self.domain_session_for(&key)
                {
                    let mut guard = domain.lock();
                    if guard.turn_in_flight() {
                        guard.pending_cancel = true;
                    }
                }
                // **A send that never reached the task spends the turn it
                // just committed.** No Result is coming for a prompt the task
                // never saw, so leaving `turn_pending` set draws a turn in
                // flight on the header that nothing can close.
                if let Err(unsent) = sender.send(cmd) {
                    let _ = unsent;
                    if committed {
                        // No turn is running for a prompt the task never
                        // saw, so the row follows the predicate: Idle
                        // unless something else (background work) still is
                        // working. The uncommit and the write happen under
                        // one guard so a concurrent event sync cannot land
                        // between them.
                        if let Some(domain) = self.domain_session_for(&key) {
                            let mut guard = domain.lock();
                            guard.uncommit_turn();
                            self.record_seat_working(&key, guard.working());
                        } else {
                            self.record_seat_working(&key, false);
                        }
                    }
                    return Err(DispatchError::SessionClosed(key));
                }
                return Ok(());
            }
            drop(senders);
            // **`/resume` or `/new` on a seat whose task has exited is the
            // recovery the handoff promises.** The task leaves with its
            // child, so the command lands here with no sender; start the seat
            // rather than answering `UnknownSession` - on the id a `/resume`
            // names, or on a fresh id a `/new` mints. A failed start still
            // surfaces as `ConnectionFailed`, and the project wake remains the
            // fallback beside it.
            // A test that wired a stub handle expects the synchronous fallback
            // below to take the command; only a genuinely ownerless seat goes
            // through the wake.
            let stub_fallback_can_take_it =
                cfg!(any(test, feature = "testing")) && self.agent_handle_for(&key).is_some();
            if !stub_fallback_can_take_it {
                if let Command::ResumeSession { key, session_id, launch_settings, .. } = &cmd {
                    return self.resume_without_task(key, session_id, launch_settings.clone());
                }
                if let Command::NewSession { key, session_id, launch_settings, .. } = &cmd {
                    return self.start_without_task(
                        key,
                        session_id.clone(),
                        launch_settings.clone(),
                        "the new session failed before this prompt could run",
                        true,
                    );
                }
            }
            // In production this branch returns `UnknownSession`: a
            // per-session `Command` arrives before a `SessionTask`
            // exists, which is the contract violation the error
            // signals. Under `cfg(any(test, feature = "testing"))`,
            // tests that wire a stub `AgentHandle` directly onto a
            // `DomainSession` (without a running tokio runtime to host
            // a real `SessionTask`) get a synchronous fallback so the
            // command still reaches the stub. Gating this here means
            // the fallback is structurally unreachable in production -
            // a future refactor can't open the race window silently.
            #[cfg(any(test, feature = "testing"))]
            {
                let Some(handle) = self.agent_handle_for(&key) else {
                    return Err(DispatchError::UnknownSession(key));
                };
                let sid = self.domain_handles.lock().get(&key).and_then(|d| {
                    d.lock().session_id.as_ref().map(std::string::ToString::to_string)
                });
                let fresh = match &cmd {
                    Command::NewSession { session_id: Some(id), .. } => Some(id.clone()),
                    Command::NewSession { session_id: None, .. } => {
                        Some(self.fresh_session_id_for(&key))
                    }
                    _ => None,
                };
                // A respawn moves the id the child runs under, so its
                // gateway binding moves with it. The routed path stamps
                // in the `SessionTask`, where `/new`'s id is minted;
                // this fallback holds the same id here, so it stamps the
                // same way rather than leaving the child on the previous
                // occupant's segment.
                let respawn_id = match &cmd {
                    Command::NewSession { .. } => fresh.clone(),
                    Command::ResumeSession { session_id, .. } => Some(session_id.clone()),
                    _ => None,
                };
                let documents_root_write = if let Some(respawn_id) = respawn_id.as_deref()
                    && let Command::NewSession { launch_settings, .. }
                    | Command::ResumeSession { launch_settings, .. } = &mut cmd
                {
                    self.stamp_respawn_overrides(&key, respawn_id, &handle, launch_settings)
                } else {
                    None
                };
                if let Ok(()) = crate::session_task::execute_command_via_handle(
                    &handle,
                    &key,
                    sid.as_deref(),
                    fresh,
                    cmd,
                ) {
                    Ok(())
                } else {
                    if let Some(write) = documents_root_write {
                        self.rollback_documents_root(write);
                    }
                    Err(DispatchError::SessionClosed(key))
                }
            }
            #[cfg(not(any(test, feature = "testing")))]
            {
                let _ = cmd;
                Err(DispatchError::UnknownSession(key))
            }
        } else {
            // App-level commands. The `spawn::*` handlers are sync -
            // they emit one event, kick off `get_agent_handle_at_key`
            // (which internally tokio::spawns the agent), and return.
            // Run them inline under the span; no detach needed.
            match cmd {
                Command::SpawnProject { project_name, launch_settings } => {
                    let span = tracing::info_span!(
                        "spawn_project",
                        project = %project_name,
                    );
                    let _enter = span.enter();
                    // A command has no caller to answer: the failure reaches
                    // the views through the frame the handler emits.
                    let _ = spawn::handle_spawn_project(self, &project_name, launch_settings);
                }
                Command::DeliverPeerPrompt { caller, target_project, wrapped, respond } => {
                    let span = tracing::info_span!(
                        "deliver_peer_prompt",
                        target = %target_project,
                        message_id = %wrapped.id,
                    );
                    let _enter = span.enter();
                    let outcome =
                        spawn::handle_deliver_peer_prompt(self, &caller, target_project, wrapped);
                    // The answer is the handler's own, handed back to
                    // whoever awaited the dispatch: a caller that got no
                    // answer must not read one into the silence.
                    if let Some(respond) = respond {
                        let _ = respond.send(outcome);
                    }
                }
                Command::SpawnThread {
                    project_key,
                    label,
                    charter,
                    spawned_by,
                    resume_existing,
                    kick,
                    resume_kick,
                    interactive,
                    mcp_families,
                    cwd,
                    engine,
                    from_boot_respawn,
                    return_to,
                } => {
                    let span = tracing::info_span!(
                        "spawn_thread",
                        project = %project_key.as_str(),
                        label = %label,
                        resume = resume_existing.is_some(),
                        interactive,
                    );
                    let _enter = span.enter();
                    spawn::handle_spawn_thread(
                        self,
                        project_key,
                        spawn::ThreadSpawnArgs {
                            label,
                            charter,
                            kick,
                            resume_kick,
                            interactive,
                            mcp_families,
                            cwd,
                            engine,
                        },
                        spawned_by,
                        resume_existing.as_deref(),
                        from_boot_respawn,
                        return_to.unwrap_or_else(crate::protocol::unanswerable),
                    );
                }
                Command::CloseThread { project_key, label } => {
                    let span = tracing::info_span!(
                        "close_thread",
                        project = %project_key.as_str(),
                        label = %label,
                    );
                    let _enter = span.enter();
                    spawn::handle_close_thread(self, &project_key, &label);
                }
                Command::DespawnThread { project_key, label, force, respond } => {
                    let span = tracing::info_span!(
                        "despawn_thread",
                        project = %project_key.as_str(),
                        label = %label,
                        force,
                    );
                    let _enter = span.enter();
                    spawn::handle_despawn_thread(
                        self,
                        &project_key,
                        &label,
                        force,
                        respond.unwrap_or_else(crate::protocol::unanswerable),
                    );
                }
                Command::DeliverThreadPrompt {
                    caller,
                    project_key,
                    target_label,
                    wrapped,
                    respond,
                } => {
                    let span = tracing::info_span!(
                        "deliver_thread_prompt",
                        project = %project_key.as_str(),
                        label = %target_label,
                        message_id = %wrapped.id,
                    );
                    let _enter = span.enter();
                    spawn::handle_deliver_thread_prompt(
                        self,
                        &caller,
                        &project_key,
                        &target_label,
                        wrapped,
                        respond,
                    );
                }
                Command::DeliverThreadPromptToOrchestrator {
                    caller,
                    target_orchestrator_key,
                    wrapped,
                    respond,
                } => {
                    let span = tracing::info_span!(
                        "deliver_thread_prompt_to_orchestrator",
                        slot = %target_orchestrator_key.display(),
                        message_id = %wrapped.id,
                    );
                    let _enter = span.enter();
                    spawn::handle_deliver_thread_prompt_to_orchestrator(
                        self,
                        &caller,
                        &target_orchestrator_key,
                        wrapped,
                        respond,
                    );
                }
                Command::DeliverGotifyMessage { project, team_role, notification } => {
                    let span = tracing::info_span!(
                        "deliver_gotify_message",
                        project = %project,
                        app = %notification.app,
                        priority = notification.priority,
                    );
                    let _enter = span.enter();
                    spawn::deliver_gotify_message(
                        self,
                        &project,
                        team_role.as_deref(),
                        notification,
                    );
                }
                Command::RespondSlackPost { key, id, answer } => {
                    // A send-back with no words is not an answer: it would
                    // drop the reader's card and hand the agent nothing. The
                    // draft stays waiting so the field can be sent again.
                    if let forge_primitives::slack::SlackDraftAnswer::SendBack { note } = &answer
                        && note.trim().is_empty()
                    {
                        return Err(DispatchError::EmptySlackFeedback { key: key.clone(), id });
                    }
                    // The guard above already refused a draft this one is not
                    // waiting for, so a `false` here is a resolve that landed
                    // between the two: the same refusal, not a silent drop.
                    let answered = self.slack.resolve_slack_draft(
                        id,
                        &key,
                        forge_tools::slack::DraftResolution::Answered(answer),
                    );
                    if !answered {
                        return Err(DispatchError::NoDraftWaiting { key: key.clone(), id });
                    }
                }
                Command::RespondBrowserHandOff { key, id, answer } => {
                    // Same shape as the Slack arm above: the guard already
                    // refused one that is not waiting, so a `false` here is a
                    // resolve that landed between the two.
                    // **The answer names its own hand**: the ending, the door
                    // that sent it and the connection it came over, so a
                    // hand-off never resolves with nothing attributable
                    // behind it (2026-10-07, 2026-10-26).
                    tracing::debug!(
                        event_name = "browser_hand_off_answered",
                        key = ?key,
                        id = %id,
                        ending = ?answer.ending,
                        source = ?answer.source,
                        client = answer.client,
                        "a client answered a parked browser hand-off"
                    );
                    let answered = self.resolve_browser_hand_off(id, &key, answer);
                    if !answered {
                        return Err(DispatchError::NoBrowserHandOffWaiting {
                            key: key.clone(),
                            id,
                        });
                    }
                }
                Command::RespondTerminalHandOff { key, id, answer } => {
                    // Same shape as the browser arm above: the guard already
                    // refused one that is not waiting, and the answer names
                    // its own hand.
                    tracing::debug!(
                        event_name = "terminal_hand_off_answered",
                        key = ?key,
                        id = %id,
                        ending = ?answer.ending,
                        source = ?answer.source,
                        client = answer.client,
                        "a client answered a parked terminal hand-off"
                    );
                    let answered = self.resolve_terminal_hand_off(id, &key, answer);
                    if !answered {
                        return Err(DispatchError::NoTerminalHandOffWaiting {
                            key: key.clone(),
                            id,
                        });
                    }
                }
                Command::AnswerDocumentHandOff { key, id, answer } => {
                    // Same shape as the browser arm above: the guard already
                    // refused one that is not waiting, so a `false` here is a
                    // resolve that landed between the two.
                    tracing::debug!(
                        event_name = "document_hand_off_answered",
                        key = ?key,
                        id = %id,
                        ?answer,
                        "a client answered a parked document hand-off"
                    );
                    let answered = self.resolve_document_hand_off(id, &key, answer);
                    if !answered {
                        return Err(DispatchError::NoDocumentHandOffWaiting {
                            key: key.clone(),
                            id,
                        });
                    }
                }
                Command::RespondSettingsWrite { key, id, approved } => {
                    // Same shape as the two arms above: the guard already
                    // refused one that is not waiting, so a `false` here is a
                    // resolve that landed between the two.
                    let answered = self.resolve_settings_write(id, &key, approved);
                    if !answered {
                        return Err(DispatchError::NoSettingsWriteWaiting { key: key.clone(), id });
                    }
                }
                Command::RespondVaultAsk { key, id, answer } => {
                    let answered = self.vault_asks.resolve(id, &key, answer);
                    if !answered {
                        return Err(DispatchError::NoVaultAskWaiting { key: key.clone(), id });
                    }
                }
                Command::DictateStream { key, options, surface, initiator } => {
                    let updates = self.update_sender();
                    // Registered HERE, inline, rather than on a spawned
                    // task: the connection this arrived on is ordered, so
                    // the audio frame a client sends next must find the
                    // take. Nothing on this path opens a device, so there
                    // is nothing to take off the runtime thread. The test
                    // `a_stream_take_registers_synchronously_and_keeps_its_frames`
                    // fails the moment this moves onto one.
                    match crate::dictate::register_stream_take(
                        self.as_ref(),
                        &self.dictate,
                        &key,
                        options,
                        surface.clone(),
                        initiator,
                    ) {
                        Ok(take) => {
                            let _ = updates.send(SessionUpdate::DictateStarted {
                                key: key.clone(),
                                floor_db: take.floor_db,
                                generation: take.generation,
                                initiator,
                            });
                            tokio::spawn(crate::dictate::run_stream_take(
                                Arc::clone(self) as Arc<dyn crate::dictate::DictateHost>,
                                Arc::clone(&self.dictate),
                                key,
                                take,
                            ));
                        }
                        Err(message) => {
                            // The start refused, so any park the press's
                            // release left behind answers a take that will
                            // never exist.
                            self.dictate.runtime.lock().clear_stop_pending(&key, initiator);
                            let _ = updates.send(SessionUpdate::DictateEnded {
                                key,
                                outcome: crate::protocol::DictateOutcome::Refused { message },
                                generation: 0,
                                surface,
                                initiator,
                            });
                        }
                    }
                }
                Command::DictateStop { key, submit, initiator } => {
                    // **The reader's decision is recorded HERE, in the ordered
                    // dispatch**, before the routing runs on its own task: a
                    // close that lands after this frame must find the submit
                    // already stated, or it would abandon words the reader
                    // chose to keep.
                    self.dictate.runtime.lock().note_submit(&key, initiator, submit);
                    let ws = Arc::clone(self);
                    tokio::spawn(async move {
                        crate::dictate::handle_dictate_stop(&ws.dictate, &key, submit, initiator)
                            .await;
                    });
                }
                // User-action store writes routed through the command
                // bus. Synchronous inline handlers - the writes are
                // local redb operations, and the view has already
                // applied its optimistic state.
                Command::SetReviewThreadStatus { project, branch, thread_id, status } => {
                    let span = tracing::info_span!(
                        "set_review_thread_status",
                        project = %project,
                        branch = %branch,
                        thread_id = %thread_id,
                        status = ?status,
                    );
                    let _enter = span.enter();
                    self.set_review_thread_status(&project, &branch, &thread_id, status);
                }
                Command::CloseSession { session_key } => {
                    let span = tracing::info_span!(
                        "close_session",
                        slot = %session_key.display(),
                    );
                    let _enter = span.enter();
                    self.release_session_with_cascade(&session_key);
                }
                Command::UpsertReviewThread {
                    project,
                    branch,
                    thread,
                    origin: _,
                    sent_words: _,
                    respond,
                } => {
                    let span = tracing::info_span!(
                        "upsert_review_thread",
                        project = %project,
                        branch = %branch,
                        thread_id = %thread.id,
                    );
                    let _enter = span.enter();
                    if let Some(respond) = respond {
                        let _ = respond.send(self.upsert_review_thread(&project, &branch, thread));
                    }
                }
                Command::DeleteReviewThread { project, branch, thread_id, respond } => {
                    let span = tracing::info_span!(
                        "delete_review_thread",
                        project = %project,
                        branch = %branch,
                        thread_id = %thread_id,
                    );
                    let _enter = span.enter();
                    if let Some(respond) = respond {
                        let _ =
                            respond.send(self.delete_review_thread(&project, &branch, &thread_id));
                    }
                }
                Command::SubmitReview { project, branch, summary, thread_ids, origin, respond } => {
                    let span = tracing::info_span!(
                        "submit_review",
                        project = %project,
                        branch = %branch,
                        threads = thread_ids.len(),
                    );
                    let _enter = span.enter();
                    if let Some(respond) = respond {
                        let _ = respond.send(self.submit_review(
                            &project,
                            &branch,
                            summary,
                            &thread_ids,
                            origin,
                        ));
                    }
                }
                // The board's edits are the user's own moves: stamped
                // `By::User` in the history, and no session routes them -
                // the board is the user's surface, and each carries its
                // project.
                Command::TaskVerdict { project, id, approve, words } => {
                    let id = TaskId::from(id.as_str());
                    let moved = if approve {
                        self.approve_task(&project, &id)
                    } else {
                        self.send_back_task(&project, &id, words.as_deref().unwrap_or(""))
                    };
                    match moved {
                        Ok(Some(task)) => {
                            // A send-back is news its owner wants, with the
                            // user's words in it; an approval ends the row
                            // and has nothing to resume. The notice goes to a
                            // live owner and nowhere else - the
                            // owner-and-liveness check, without the chase's
                            // fallback to the orchestrator.
                            if !approve {
                                let back = words.as_deref().unwrap_or("");
                                self.tell_row_owner(
                                    &task,
                                    crate::chase::with_board_skill(if back.is_empty() {
                                        format!(
                                            "task board: \"{}\" came back from the user's look \
                                             with no words - resume it.",
                                            task.subject,
                                        )
                                    } else {
                                        format!(
                                            "task board: \"{}\" came back from the user's look: \
                                             \"{back}\" - resume it.",
                                            task.subject,
                                        )
                                    }),
                                );
                            }
                        }
                        Ok(None) => {
                            tracing::debug!(
                                target: "forge_workspace",
                                project = %project,
                                id = %id.as_str(),
                                "a user verdict named a row that is not there",
                            );
                            self.board_edit_refused(
                                "a verdict",
                                "the row it named is no longer there",
                            );
                        }
                        Err(refused) => {
                            tracing::debug!(
                                target: "forge_workspace",
                                project = %project,
                                id = %id.as_str(),
                                refusal = %refused,
                                "a user verdict was refused",
                            );
                            self.board_edit_refused("a verdict", &refused.to_string());
                        }
                    }
                }
                Command::TaskAnswer { project, id, choice, text, disposition, lesson, words } => {
                    let id = TaskId::from(id.as_str());
                    // **One door, one value for the kind**, the same rule the
                    // MCP door enforces: the board's answer carries exactly
                    // one of `choice`, `text` or `disposition`, and a
                    // disposition outside the four is refused by name rather
                    // than falling through and resuming a wait with no value
                    // recorded.
                    let value = match (&choice, &text, &disposition) {
                        (Some(choice), None, None) => {
                            Ok(forge_primitives::tasks::AnswerValue::Choice(choice.clone()))
                        }
                        (None, Some(text), None) => {
                            Ok(forge_primitives::tasks::AnswerValue::Text(text.clone()))
                        }
                        (None, None, Some(disposition)) => {
                            match forge_primitives::tasks::Disposition::parse(disposition) {
                                Some(disposition) => Ok(
                                    forge_primitives::tasks::AnswerValue::Disposition(disposition),
                                ),
                                None => Err(format!(
                                    "a disposition is one of {}; \"{disposition}\" is not",
                                    forge_primitives::tasks::Disposition::ALL
                                        .map(forge_primitives::tasks::Disposition::as_str)
                                        .join(", "),
                                )),
                            }
                        }
                        _ => {
                            Err("an answer states exactly one of `choice`, `text` or `disposition`"
                                .to_owned())
                        }
                    };
                    let answered: Result<Option<forge_primitives::tasks::Task>, String> =
                        match value {
                            // The user's own door carries no version: there is no
                            // second reader to refuse, and the board they acted
                            // on is the one they saw.
                            Ok(value) => self
                                .answer_decision(
                                    &project,
                                    &id,
                                    forge_primitives::tasks::By::User,
                                    value,
                                    Some(words.as_str()),
                                    lesson.as_deref(),
                                )
                                .map_err(|refused| refused.to_string()),
                            Err(refused) => Err(refused),
                        };
                    match answered {
                        Ok(Some(task)) => {
                            // The choice and the words ride the notice: the
                            // owner should read what the user said where it
                            // is told to resume, not go looking for it.
                            // What the person said rides the notice, whether
                            // it came as the value or as the note: the owner
                            // should not have to go looking for it.
                            let said = match (&choice, &text, &disposition, words.is_empty()) {
                                (Some(choice), _, _, _) => format!("\"{choice}\""),
                                (None, Some(text), _, _) if !text.trim().is_empty() => {
                                    format!("\"{text}\"")
                                }
                                (None, _, Some(disposition), _)
                                    if !disposition.trim().is_empty() =>
                                {
                                    format!("\"{disposition}\"")
                                }
                                (None, _, _, false) => format!("\"{words}\""),
                                (None, _, _, true) => "with no words".to_owned(),
                            };
                            self.tell_row_owner(
                                &task,
                                crate::chase::with_board_skill(format!(
                                    "task board: the user answered \"{}\": {said} - resume it.",
                                    task.subject,
                                )),
                            );
                        }
                        Ok(None) => {
                            tracing::debug!(
                                target: "forge_workspace",
                                project = %project,
                                id = %id.as_str(),
                                "a user answer named a row that is not there",
                            );
                            self.board_edit_refused(
                                "an answer",
                                "the row it named is no longer there",
                            );
                        }
                        Err(refused) => {
                            tracing::debug!(
                                target: "forge_workspace",
                                project = %project,
                                id = %id.as_str(),
                                refusal = %refused,
                                "a user answer was refused",
                            );
                            self.board_edit_refused("an answer", &refused);
                        }
                    }
                }
                Command::BoardSeen { project } => {
                    self.record_board_seen(&project, std::time::SystemTime::now());
                }
                Command::TaskAck { project, id } => {
                    let id = TaskId::from(id.as_str());
                    match self.acknowledge_task(&project, &id) {
                        Ok(Some(_)) => {}
                        Ok(None) => self.board_edit_refused(
                            "an acknowledgement",
                            "the row it named is no longer there",
                        ),
                        Err(refused) => {
                            tracing::debug!(
                                target: "forge_workspace",
                                project = %project,
                                id = %id.as_str(),
                                refusal = %refused,
                                "an acknowledgement was refused",
                            );
                            self.board_edit_refused("an acknowledgement", &refused.to_string());
                        }
                    }
                }
                Command::TaskSnooze { project, id, until } => {
                    let id = TaskId::from(id.as_str());
                    match Self::parse_snooze(&until) {
                        None => self.board_edit_refused(
                            "a snooze",
                            "the until is a duration (\"2h\", \"1d\") or \"activity\"",
                        ),
                        Some(until) => match self.snooze_task(&project, &id, until) {
                            Ok(Some(_)) => {}
                            Ok(None) => self.board_edit_refused(
                                "a snooze",
                                "the row it named is no longer there",
                            ),
                            Err(refused) => {
                                tracing::debug!(
                                    target: "forge_workspace",
                                    project = %project,
                                    id = %id.as_str(),
                                    refusal = %refused,
                                    "a snooze was refused",
                                );
                                self.board_edit_refused("a snooze", &refused.to_string());
                            }
                        },
                    }
                }
                Command::TaskRank { project, id, to } => {
                    match self.rank_task(&project, &TaskId::from(id.as_str()), to) {
                        // A drag that lands the row back where it started is
                        // not an edit: the queue is unchanged, and a notice
                        // would be a turn spent on nothing.
                        Ok(Some((task, true))) => {
                            self.tell_row_owner(
                                &task,
                                crate::chase::with_board_skill(format!(
                                    "task board: the user re-ordered \"{}\" in its queue.",
                                    task.subject,
                                )),
                            );
                        }
                        Ok(Some((_, false))) => {}
                        Ok(None) => {
                            tracing::debug!(
                                target: "forge_workspace::tasks",
                                project = %project,
                                id = %id.as_str(),
                                "a board re-order named a row that is not there",
                            );
                            self.board_edit_refused(
                                "a re-order",
                                "the row it named is no longer there",
                            );
                        }
                        Err(refused) => {
                            tracing::debug!(
                                target: "forge_workspace::tasks",
                                project = %project,
                                id = %id.as_str(),
                                refusal = %refused,
                                "a board re-order was refused",
                            );
                            self.board_edit_refused("a re-order", &refused.to_string());
                        }
                    }
                }
                Command::TaskMove { project, id, to, place } => {
                    match self.user_move_task(&project, &TaskId::from(id.as_str()), to) {
                        // The landed status, not the asked one: a drag into
                        // `completed` on a verify=user row lands in waiting,
                        // and the notice must name the lane the board shows.
                        Ok(Some(task)) => {
                            // A drag carries where it landed: the row keeps
                            // the place the reader chose. A place that does
                            // not apply is LOGGED, not said on the board's
                            // line - the move itself landed, and a refusal
                            // would report the whole edit as failed.
                            if let Some(place) = place {
                                match self.rank_task(&project, &TaskId::from(id.as_str()), place) {
                                    Ok(Some(_)) => {}
                                    Ok(None) => {
                                        tracing::debug!(
                                            target: "forge_workspace::tasks",
                                            project = %project,
                                            id = %id.as_str(),
                                            "a drop's place named a row that is not there; the move landed without it",
                                        );
                                    }
                                    Err(refused) => {
                                        tracing::debug!(
                                            target: "forge_workspace::tasks",
                                            project = %project,
                                            id = %id.as_str(),
                                            refusal = %refused,
                                            "a drop's place was refused; the move landed without it",
                                        );
                                    }
                                }
                            }
                            self.tell_row_owner(
                                &task,
                                crate::chase::with_board_skill(format!(
                                    "task board: the user moved \"{}\" to {}.",
                                    task.subject,
                                    Self::lane_words(task.status),
                                )),
                            );
                        }
                        Ok(None) => {
                            tracing::debug!(
                                target: "forge_workspace::tasks",
                                project = %project,
                                id = %id.as_str(),
                                "a board move named a row that is not there",
                            );
                            self.board_edit_refused(
                                "a move",
                                "the row it named is no longer there",
                            );
                        }
                        Err(refused) => {
                            tracing::debug!(
                                target: "forge_workspace::tasks",
                                project = %project,
                                id = %id.as_str(),
                                refusal = %refused,
                                "a board move was refused",
                            );
                            self.board_edit_refused("a move", &refused.to_string());
                        }
                    }
                }
                Command::TaskReopen { project, id } => {
                    let id = TaskId::from(id.as_str());
                    match self.reopen_task(&project, &id) {
                        Ok(Some(task)) => {
                            self.tell_row_owner(
                                &task,
                                crate::chase::with_board_skill(format!(
                                    "task board: the user reopened \"{}\" - the look is owed \
                                     again; when it completes it parks on the user for the \
                                     new look.",
                                    task.subject,
                                )),
                            );
                        }
                        Ok(None) => self
                            .board_edit_refused("a reopen", "the row it named is no longer there"),
                        Err(refused) => {
                            tracing::debug!(
                                target: "forge_workspace::tasks",
                                project = %project,
                                id = %id.as_str(),
                                refusal = %refused,
                                "a reopen was refused",
                            );
                            self.board_edit_refused("a reopen", &refused.to_string());
                        }
                    }
                }
                Command::TaskReserve { project, id, reserved } => {
                    let id = TaskId::from(id.as_str());
                    match self.reserve_task(&project, &id, reserved) {
                        Ok(Some(_)) => {}
                        Ok(None) => self.board_edit_refused(
                            "a reservation",
                            "the row it named is no longer there",
                        ),
                        Err(refused) => {
                            self.board_edit_refused("a reservation", &refused.to_string());
                        }
                    }
                }
                Command::TaskRestore { project, id } => {
                    let id = TaskId::from(id.as_str());
                    match self.restore_task(&project, &id) {
                        Ok(Some(_)) => {}
                        Ok(None) => self.board_edit_refused(
                            "a restore",
                            "the archive does not hold the row it named",
                        ),
                        Err(refused) => {
                            tracing::debug!(
                                target: "forge_workspace::tasks",
                                project = %project,
                                id = %id.as_str(),
                                refusal = %refused,
                                "a board restore was refused",
                            );
                            self.board_edit_refused("a restore", &refused.to_string());
                        }
                    }
                }
                Command::TaskDetail { project, id } => {
                    // **One row whole, on demand.** The board's bulk read
                    // carries the window's fields only, so a drawer asks for
                    // the brief and the history when it opens; the answer is
                    // a `task_detail` update on the project's orchestrator seat, the
                    // same route every other board announcement takes.
                    let id = TaskId::from(id.as_str());
                    let now = SystemTime::now();
                    let live = self
                        .board_rows(&project, now, crate::board::DEFAULT_STALE_SECS)
                        .into_iter()
                        .find(|row| row.task.id == id);
                    // **A closed row's page is derived like a live one's**,
                    // and a store it could not read is refused as retryable
                    // rather than answering "no such row".
                    let row = match live {
                        Some(row) => Ok(Some(row)),
                        None => self.archived_tasks_for_project_checked(&project).map(|archived| {
                            archived.into_iter().find(|task| task.id == id).map(|task| {
                                let history = {
                                    let guard = self.db.lock();
                                    guard.as_ref().map_or_else(Vec::new, |db| {
                                        crate::store::task_history::list_for_project(db, &project)
                                            .unwrap_or_default()
                                    })
                                };
                                let owner_live = task
                                    .owner
                                    .as_ref()
                                    .is_none_or(|owner| self.seat_is_live(owner));
                                crate::board::detail_row(task, &history, now, owner_live)
                            })
                        }),
                    };
                    match row {
                        Ok(row) => match self.orchestrator_slot_for_project(&project) {
                            Some(key) => {
                                let _ = self.update_tx.send(SessionUpdate::TaskDetail {
                                    key,
                                    project: project.clone(),
                                    row: row.map(Box::new),
                                });
                            }
                            None => {
                                tracing::debug!(
                                    target: "forge_workspace::tasks",
                                    project = %project,
                                    "a row-detail read named a project no project carries",
                                );
                            }
                        },
                        Err(error) => {
                            tracing::warn!(
                                target: "forge_workspace::tasks",
                                event_name = "task_detail_archive_read_failed",
                                project = %project,
                                id = %id.as_str(),
                                %error,
                                "a row read could not reach the archive; the read is refused as retryable",
                            );
                            self.board_edit_refused(
                                "a row read",
                                "the task archive could not be read; retry",
                            );
                        }
                    }
                }
                Command::TaskAssign { project, id, owner } => {
                    // A project this forge does not carry has no seat to name
                    // and no row to hold: an assignment to it is refused
                    // rather than written against an invented empty-org slot.
                    let config = self.config_arc();
                    if let Some(row) = config.projects.iter().find(|p| p.name == project) {
                        let owner_slot =
                            owner.map(|label| SessionSlot::new(&row.org, &project, label.clone()));
                        match self.assign_task(&project, &TaskId::from(id.as_str()), owner_slot) {
                            // Both ends of a hand-over hear it, and neither
                            // does when the owner did not actually change.
                            Ok(Some((task, prior))) if prior != task.owner => {
                                if let Some(old) = prior
                                    && self.seat_is_live(&old)
                                {
                                    let _ = self.dispatch_forged_prompt(
                                        &old,
                                        crate::chase::with_board_skill(format!(
                                            "task board: the user took \"{}\" from you.",
                                            task.subject,
                                        )),
                                    );
                                }
                                self.tell_row_owner(
                                    &task,
                                    crate::chase::with_board_skill(format!(
                                        "task board: the user gave \"{}\" to you.",
                                        task.subject,
                                    )),
                                );
                            }
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                tracing::debug!(
                                    target: "forge_workspace::tasks",
                                    project = %project,
                                    id = %id.as_str(),
                                    "a board assignment named a row that is not there",
                                );
                                self.board_edit_refused(
                                    "an assignment",
                                    "the row it named is no longer there",
                                );
                            }
                            Err(refused) => {
                                tracing::debug!(
                                    target: "forge_workspace::tasks",
                                    project = %project,
                                    id = %id.as_str(),
                                    refusal = %refused,
                                    "a board assignment was refused",
                                );
                                self.board_edit_refused("an assignment", &refused.to_string());
                            }
                        }
                    } else {
                        self.board_edit_refused("an assignment", "no project carries that name");
                    }
                }
                Command::TaskCreate { project, subject, parent } => {
                    let now = std::time::SystemTime::now();
                    let task = forge_primitives::tasks::Task {
                        id: TaskId::from(uuid::Uuid::new_v4().to_string()),
                        project_name: project.clone(),
                        subject,
                        active_form: None,
                        detail: None,
                        status: forge_primitives::tasks::TaskStatus::Pending,
                        kind: forge_primitives::tasks::TaskKind::Finite,
                        owner: None,
                        parent: parent.map(|id| TaskId::from(id.as_str())),
                        waiting_on: None,
                        request: None,
                        estimate: None,
                        cadence: None,
                        rank: None,
                        verify: None,
                        attested: None,
                        reserved: None,
                        links: Vec::new(),
                        // **A row created on the board carries no evidence.**
                        // An earlier cut put a placeholder commit here, and it
                        // reached agents through `tasks__get` as a real claim;
                        // a completion states its own evidence like any other
                        // row's.
                        evidence: None,
                        version: 0,
                        archived_at: None,
                        created_at: now,
                        updated_at: now,
                    };
                    self.push_task(task);
                }
                Command::BiometricEnrol {
                    enrolment,
                    device,
                    purpose,
                    blob,
                    respond,
                    initiator,
                } => {
                    // **The gate is the vault's purpose only**: another
                    // purpose keeps its ungated contract, since the vault
                    // material is what the grant protects. Trim once so the
                    // gate and the store agree on a padded purpose.
                    let purpose = purpose.trim();
                    let gated = purpose == crate::vault_host::VAULT_PURPOSE;
                    // The clear fence is read before the grant take and the
                    // store write: a clear that lands while either is out
                    // makes the link below insert nothing.
                    let fence = self.vault_enrol_clear_seq();
                    let taken = if gated {
                        let Some(taken) = self.take_vault_enrolment_grant(initiator) else {
                            tracing::info!(
                                event_name = "vault_enrol_gate_refused",
                                connection = ?initiator,
                                command = "biometric_enrol",
                                "a vault enrolment command was refused: the connection holds no grant"
                            );
                            return Err(DispatchError::BiometricRefused {
                                reason: crate::vault_host::VAULT_UNLOCK_FIRST_ENROL.to_owned(),
                            });
                        };
                        Some(taken)
                    } else {
                        None
                    };
                    // The write's own answer rides the reply: `false` is what
                    // a rotation rewrite turns into a lock (decision 15), and
                    // a refusal is a dispatch error so the two cannot be
                    // mistaken for each other. A failed write puts back the
                    // grant the take spent, so a store refusal leaves the
                    // unlock's authority intact.
                    if let Err(reason) = self.enrol_biometric(enrolment, &device, purpose, &blob) {
                        if let Some(taken) = &taken {
                            self.restore_vault_enrolment_grant(taken);
                        }
                        return Err(DispatchError::BiometricRefused { reason });
                    }
                    if gated {
                        // The grant was spent by the take; the link lets a
                        // later revoke of that enrolment clear this
                        // connection's grant. A non-vault enrol neither spends
                        // nor links.
                        self.link_vault_enrolment(initiator, enrolment, fence);
                    }
                    if let Some(respond) = respond {
                        let _ = respond.send(true);
                    }
                }
                Command::BiometricRewrite { enrolment, purpose, blob, respond } => {
                    // **Update-only**: an unknown id or purpose answers
                    // `false`, which the rotation turns into a lock rather
                    // than letting a revoked device re-register itself.
                    let replaced = self
                        .rewrite_biometric(enrolment, &purpose, &blob)
                        .map_err(|reason| DispatchError::BiometricRefused { reason })?;
                    if let Some(respond) = respond {
                        let _ = respond.send(replaced);
                    }
                }
                Command::BiometricRelease { enrolment, purpose, respond, initiator } => {
                    // The clear fence is read before the release's row check:
                    // a clear that lands while the read is out makes the link
                    // below insert nothing.
                    let fence = self.vault_enrol_clear_seq();
                    // The wait the transport answered: a store failure is a
                    // dispatch refusal, so it surfaces as a refusal rather
                    // than as `null` - the answer that means "not enrolled"
                    // and sends the client to its password.
                    let answer = self
                        .release_biometric(enrolment, &purpose)
                        .map_err(|reason| DispatchError::BiometricRefused { reason })?;
                    // **Only a matched row links**: a client-named enrolment
                    // the store does not hold teaches nothing and must not
                    // grow the link set or strip a grant. No gate: the blob
                    // is wrapped and the base row was already exposed.
                    if answer.is_some() {
                        self.link_vault_enrolment(initiator, enrolment, fence);
                    }
                    if let Some(respond) = respond {
                        let _ = respond.send(answer);
                    }
                }
                Command::BiometricRevoke { enrolment, purpose, initiator } => {
                    // The gate requires the grant for a whole-device or
                    // vault-purpose revoke; another purpose is ungated. Trim
                    // once so the gate and the store agree on a padded
                    // purpose.
                    let purpose = purpose.as_deref().map(str::trim);
                    let gated =
                        purpose.is_none_or(|purpose| purpose == crate::vault_host::VAULT_PURPOSE);
                    if gated && !self.vault_enrolment_granted(initiator) {
                        tracing::info!(
                            event_name = "vault_enrol_gate_refused",
                            connection = ?initiator,
                            command = "biometric_revoke",
                            "a vault enrolment command was refused: the connection holds no grant"
                        );
                        return Err(DispatchError::BiometricRefused {
                            reason: crate::vault_host::VAULT_UNLOCK_FIRST_REVOKE.to_owned(),
                        });
                    }
                    // After a successful revoke the linked connections' grants
                    // are cleared only when the vault purpose was actually
                    // removed: a whole-device revoke of an existing row reports
                    // whether the row carried one, and a named non-vault or
                    // no-op revoke clears nothing. An unrelated connection
                    // keeps its own grant.
                    if self
                        .revoke_biometric(enrolment, purpose)
                        .map_err(|reason| DispatchError::BiometricRefused { reason })?
                    {
                        self.clear_vault_grants_for_enrolment(enrolment);
                    }
                }
                // The shared vault's lock is workspace state, never agent
                // traffic; the dispatch is answered by the re-stamped cards,
                // and the change is carried on the home read.
                Command::VaultLock => {
                    self.lock_vault();
                }
                Command::VaultEnrolmentMaterial { respond, initiator } => {
                    // The material rides the reply alone: a locked session or
                    // an ungranted connection answers `null`, which is the
                    // state a device cannot enrol from. The grant check and
                    // the read are one step under the vault enrolment lock.
                    let material = self.vault_enrolment_material_for(initiator);
                    if let Some(respond) = respond {
                        let _ = respond.send(material);
                    }
                }
                // The client's own direct unlock: the session's network work
                // runs in its spawned task and the outcome rides the reply.
                Command::VaultUnlock { password, two_factor, released, respond, initiator } => {
                    self.start_vault_unlock(password, two_factor, released, respond, initiator);
                }
                // **The socket's own.** A file upload's registry, its
                // partials and its inbox write live on the transport,
                // which answers these before dispatch because the chunks
                // that follow are binary frames only it sees. One reaching
                // here is a caller that bypassed the wire.
                Command::FileUploadBegin { .. }
                | Command::FileUploadResume { .. }
                | Command::FileUploadEnd { .. } => {
                    tracing::debug!(
                        target: "forge_workspace",
                        "a file upload command reached the workspace; the transport answers it",
                    );
                }
                other => {
                    tracing::warn!(
                        target: "forge_workspace",
                        command = ?other,
                        "unexpected App-level command (no key but not a spawn variant); ignored",
                    );
                }
            }
            Ok(())
        }
    }

    /// Say on the service line why a board edit did not land: a refusal a
    /// reader cannot see is indistinguishable from a press that did
    /// nothing.
    fn board_edit_refused(&self, what: &str, why: &str) {
        let _ = self.update_tx.send(SessionUpdate::ServiceStatus {
            severity: forge_primitives::cloud::service_status::ServiceSeverity::Warning,
            message: format!("The board refused {what}: {why}"),
        });
    }

    /// Re-spawn this project's persisted threads on orchestrator reconnect,
    /// resuming by label off the id the store holds for that label.
    /// Charter and kick come from the DB row.
    ///
    /// Since this holds the thread set, it decides the kick directly:
    /// a resume of a thread whose row says `working` (it was working when
    /// forge stopped) takes the row's own `resume_kick` and falls back to
    /// the forge restart note, telling it to continue rather than restart;
    /// a resume of a parked thread gets nothing, and a fresh re-spawn
    /// (never prompted, so no store row) re-delivers the stored kick.
    /// `maybe_kick_thread_on_connected` then just delivers whatever this
    /// put on the `ThreadEntry`.
    pub(crate) fn dispatch_thread_respawns(
        self: &Arc<Self>,
        orchestrator: &SessionSlot,
        project_key: &crate::target::ProjectKey,
        dynamic: &[crate::store::sessions::SessionRecord],
        force_new: bool,
    ) {
        // `--new`: the orchestrator came up fresh, so its threads do too - every
        // row spawns fresh rather than resuming its stored id.
        let project = if force_new { None } else { self.project_for_key(project_key) };
        for thread in dynamic {
            let resume_existing = match project
                .as_ref()
                .map(|p| self.stored_session_id(&p.org, &p.name, &thread.label))
            {
                None | Some(Ok(None)) => None,
                Some(Ok(Some(id))) => Some(id),
                Some(Err(error)) => {
                    // A row that cannot be read is not a row without an
                    // id: spawning fresh here would mint over it and fork
                    // the thread's session.
                    tracing::error!(
                        target: "forge_workspace::threads",
                        project = %project_key.as_str(),
                        label = %thread.label,
                        %error,
                        "reading the thread's session row failed; skipping this thread rather than spawning fresh over it",
                    );
                    continue;
                }
            };
            // A resume starts the subprocess in the thread's worktree,
            // and a subprocess cannot enter a directory that is not
            // there: the spawn fails on every boot and the row never
            // clears. A FRESH re-spawn runs in its tree and takes
            // `--worktree`, so it is the resume this skip is for: a
            // fresh one that cannot get a worktree is refused by the
            // spawn itself, which leaves its row failed with the reason.
            //
            // The tree composed here is the ROW's own: a thread the
            // spawn pointed at another directory reads back to that
            // directory, so the wave and the spawn ask about the same
            // one.
            let root = thread.cwd.as_deref().map_or_else(
                || project.as_ref().map(|p| p.path.clone()),
                |cwd| Some(std::path::PathBuf::from(cwd)),
            );
            if let Some(root) = root.as_deref()
                && !crate::threads::thread_row_can_start(
                    root,
                    &thread.label,
                    thread.is_git_repo,
                    resume_existing.is_some(),
                )
            {
                let wanted = crate::threads::thread_tag_dir(
                    root,
                    &thread.label,
                    matches!(thread.is_git_repo, Some(true)),
                );
                tracing::warn!(
                    target: "forge_workspace::threads",
                    event_name = "boot_respawn_skipped_missing_worktree",
                    project = %project_key.as_str(),
                    label = %thread.label,
                    directory = %wanted.display(),
                    "the thread's directory is gone, so this boot re-spawn has nowhere to \
                     start; the row is kept and stays unoffered until it is back",
                );
                continue;
            }
            // **Only a thread that was working resumes with a kick.** The
            // row's `Working` state says the seat had a turn in flight, a
            // prompt queued or background work when forge stopped; a thread
            // that was idle is resumed parked, its kick stays on the row
            // for a future fresh spawn, and a crash does not put an idle
            // seat back to work.
            let kick = if resume_existing.is_some() {
                thread_resume_kick(thread)
            } else {
                thread.kick.clone()
            };
            let (tx, _rx) = tokio::sync::oneshot::channel();
            let cmd = crate::protocol::Command::SpawnThread {
                project_key: project_key.clone(),
                label: thread.label.clone(),
                charter: thread.charter.clone().unwrap_or_default(),
                spawned_by: orchestrator.clone(),
                resume_existing,
                kick,
                // The row this re-spawn is replaying already holds it.
                resume_kick: None,
                // And its family selection rides the same row; the spawn
                // reads it back rather than restating it here.
                mcp_families: thread.mcp_families.clone(),
                interactive: thread.interactive.unwrap_or(false),
                // The row's own tree, which is what this re-spawn
                // restores: the handler records it back verbatim.
                cwd: thread.cwd.clone(),
                // And the engine the row holds, for the same reason: the
                // boot comes back on the binary the thread was spawned with.
                engine: thread.engine,
                from_boot_respawn: true,
                return_to: Some(tx),
            };
            if let Err(err) = self.dispatch(cmd) {
                tracing::error!(
                    target: "forge_workspace::threads",
                    project = %project_key.as_str(),
                    label = %thread.label,
                    error = ?err,
                    "dispatch_thread_respawns: dispatch failed for label"
                );
            }
        }
    }

    /// Orchestrator Connected-hook entry point. Synchronously claims a
    /// per-project in-flight guard, then dispatches one
    /// `Command::SpawnThread` per persisted row, resuming by the id the
    /// store holds for that row's label. The guard is released after
    /// the dispatches go out so a fast double-Connected can't slip a
    /// second wave through.
    ///
    /// No-op when the per-project guard is already claimed (another
    /// wave is in flight). The first-pass `live_threads.is_empty()`
    /// gate in `session_task::maybe_respawn_threads_on_connected` catches
    /// the post-dispatch case; this guard covers the in-flight window.
    pub(crate) fn respawn_threads_for_orchestrator(
        self: &Arc<Self>,
        orchestrator: &SessionSlot,
        project_key: crate::target::ProjectKey,
        force_new: bool,
    ) {
        let dynamic = self.thread_rows_for_project(&project_key);
        if dynamic.is_empty() {
            return;
        }
        if !self.try_claim_respawn(&project_key) {
            tracing::debug!(
                target: "forge_workspace::threads",
                project = %project_key.as_str(),
                "thread-spawn already in flight; skipping duplicate Connected fire",
            );
            return;
        }
        // Dispatching a thread probes its project path for git-repo-ness
        // inline, so this runs off the event loop rather than inside
        // `translate_event`. Outside a runtime (the sync `#[test]`
        // fixtures in `connected_hook_tests`) there is none to hand it
        // to, so dispatch inline.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::debug!(
                target: "forge_workspace::threads",
                project = %project_key.as_str(),
                "no tokio runtime in scope; dispatching thread-spawns inline (test path)",
            );
            self.dispatch_thread_respawns(orchestrator, &project_key, &dynamic, force_new);
            self.release_respawn(&project_key);
            return;
        };
        let workspace = Arc::clone(self);
        let orchestrator = orchestrator.clone();
        handle.spawn(async move {
            tracing::info!(
                target: "forge_workspace::threads",
                project = %project_key.as_str(),
                orchestrator_slot = %orchestrator.display(),
                thread_count = dynamic.len(),
                "dispatching SpawnThread per persisted row",
            );
            workspace.dispatch_thread_respawns(&orchestrator, &project_key, &dynamic, force_new);
            workspace.release_respawn(&project_key);
        });
    }

    /// Claim the per-project respawn in-flight guard. Returns true
    /// if the guard was acquired (entry was absent), false if another
    /// wave was already in flight.
    fn try_claim_respawn(&self, project_key: &crate::target::ProjectKey) -> bool {
        self.respawn_in_flight.lock().insert(project_key.clone())
    }

    /// The session a thread label resumes onto.
    ///
    /// The row the label is registered under is authoritative while its
    /// session's transcript is on disk: a thread that has one opens as it
    /// always has. A row naming a session with no transcript on disk
    /// answers `ResumeTarget::NoTranscript` and does not fall through to
    /// the tag scan - there is nothing on disk to continue, and some other
    /// session's history is not this label's to resume. The transcripts
    /// are the recovery path for a row that is gone - a despawn deleted
    /// it, or this install never had it - and there the newest transcript
    /// in `run_dir`'s directory carrying the label's thread tag wins.
    ///
    /// `check_transcript` gates the transcript check on the row's stored
    /// session id: `true` for an ordinary spawn, `false` for the heal's
    /// resume, which returns the row's session id as `Found` without
    /// statting the transcript (base behaviour, so a metadata error does
    /// not refuse a heal either). The ordinary spawn's caller passes
    /// `check_transcript && !label_live`: a live thread already holding the
    /// label is refused as already live by the shared core, so its stored
    /// no-transcript row must not turn that refusal into `NoTranscript`.
    ///
    /// `Ok(ResumeTarget::None)` is a label with nothing in either,
    /// `Ok(ResumeTarget::NoTranscript { .. })` is a row whose session
    /// never wrote a transcript, and `Err` is a store, directory or
    /// transcript that is there but could not be read. Only `None` is a
    /// fresh fallback: a caller that started a fresh session on the error
    /// would be answering a question the lookup never answered.
    pub(crate) fn resolve_thread_resume_session(
        &self,
        org: &str,
        project: &str,
        run_dir: &std::path::Path,
        label: &str,
        check_transcript: bool,
    ) -> Result<ResumeTarget, anyhow::Error> {
        if let Some(session_id) = self.stored_session_id(org, project, label)? {
            if !check_transcript {
                return Ok(ResumeTarget::Found { session_id, restamp: false });
            }
            return if forge_userdata::transcripts::session_transcript_exists(
                &self.config_dir,
                run_dir,
                &session_id,
            )? {
                Ok(ResumeTarget::Found { session_id, restamp: false })
            } else {
                let transcript_path = forge_userdata::transcripts::session_transcript_path(
                    &self.config_dir,
                    run_dir,
                    &session_id,
                );
                Ok(ResumeTarget::NoTranscript { session_id, transcript_path })
            };
        }
        // The tag scan is what the store's cache is for: without it every
        // candidate transcript is read end to end, and the directory a
        // thread without a worktree runs in holds every session that ever
        // ran in its project. A cache that cannot be read or written
        // costs a re-scan, never an answer.
        let cache = {
            let db = self.db.lock();
            load_session_tag_cache(db.as_ref())
        };
        let owner = format!("{org}/{project}");
        let found = forge_userdata::transcripts::newest_thread_session(
            &self.config_dir,
            run_dir,
            label,
            &owner,
            Some(&cache),
        );
        {
            let db = self.db.lock();
            persist_session_tag_cache(db.as_ref(), &cache);
        }
        Ok(match found? {
            Some((session_id, restamp)) => {
                if restamp {
                    // A tag row that predates the project field is adopted
                    // only from a directory no OTHER declared project
                    // reads; the check counts the sanitised key the lookup
                    // opens, so a key collision counts even when the paths
                    // differ.
                    let composing = self.projects_composing(run_dir, label);
                    if let Some((_, other)) =
                        composing.iter().find(|(owner, name)| owner != org || name != project)
                    {
                        anyhow::bail!(
                            "the transcript for '{label}' at '{}' predates project tags and is \
                             in a directory project '{other}' composes, so it cannot be known to \
                             be this project's",
                            run_dir.display(),
                        );
                    }
                }
                ResumeTarget::Found { session_id, restamp }
            }
            None => ResumeTarget::None,
        })
    }

    /// Stamp an adopted pre-field transcript with the adopting project,
    /// so a second project can never adopt it.
    pub(crate) fn stamp_adopted_thread_transcript(
        &self,
        project_key: &crate::ProjectKey,
        label: &str,
        session_id: &str,
        run_dir: &std::path::Path,
    ) -> anyhow::Result<()> {
        let Some((org, name)) = self.project_identity_for_key(project_key) else {
            anyhow::bail!("no configured project for {}", project_key.as_str());
        };
        let tag = forge_primitives::thread_tag(label);
        forge_userdata::catalog::mutations::tag_session(
            &self.config_dir,
            session_id,
            Some(&tag),
            &format!("{org}/{name}"),
            Some(&run_dir.to_string_lossy()),
        )
        .map_err(anyhow::Error::from)
    }

    /// The declared projects whose transcript lookup for `label` opens
    /// `run_dir`: the directory their thread runs in, or the sanitised
    /// key that directory is stored under.
    fn projects_composing(&self, run_dir: &std::path::Path, label: &str) -> Vec<(String, String)> {
        // **One spelling per path, resolved the same way on both sides.** A
        // thread directory that is gone cannot be canonicalised at all, so
        // `resolve_existing_prefix` resolves the part that exists and keeps
        // the rest; the key is then built from that same spelling rather than
        // resolved a second time, or a directory removed between the two
        // resolutions would compare under a different key than its path.
        let composed = resolve_existing_prefix(run_dir);
        let key = forge_userdata::catalog::scan::project_key_for_directory(Some(
            &composed.to_string_lossy(),
        ));
        let key_of = |dir: &std::path::Path| {
            forge_userdata::catalog::scan::project_key_for_directory(Some(&dir.to_string_lossy()))
        };
        self.list_projects()
            .into_iter()
            .filter(|view| {
                let is_git = self
                    .recorded_thread_is_git_repo(&view.key, label)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| forge_env::worktree::is_git_repo(&view.path));
                let root = resolve_existing_prefix(&view.path);
                let dir = crate::threads::thread_tag_dir(&root, label, is_git);
                let dir = resolve_existing_prefix(&dir);
                dir == composed || key_of(&dir) == key
            })
            .map(|view| (view.org, view.name))
            .collect()
    }

    /// Release the per-project respawn in-flight guard. Paired with
    /// `try_claim_respawn`; called once the dispatches have gone out, on
    /// each path that can issue them.
    fn release_respawn(&self, project_key: &crate::target::ProjectKey) {
        self.respawn_in_flight.lock().remove(project_key);
    }

    /// Set the `session_id` field on the workspace's `DomainSession`
    /// for `key`. No-op when no domain handle is registered for
    /// `key`. Stamps the claude-issued UUID once the first
    /// `Connected` event fires - the workspace consults this when
    /// routing `AgentHandle` calls that take a session_id.
    pub fn set_session_id_in_domain(
        &self,
        key: &SessionSlot,
        value: Option<forge_primitives::SessionId>,
    ) {
        let Some(domain) = self.domain_handles.lock().get(key).cloned() else {
            return;
        };
        domain.lock().session_id = value;
    }

    /// Graceful shutdown of every pooled Agent. Drains the pool, then
    /// drops each `Arc<AgentHandle>`.
    ///
    /// The subprocess kill is asynchronous through each `SessionTask`:
    /// dropping the command senders closes every task's command channel,
    /// each task's run loop exits, and its exit path awaits
    /// `AgentHandle::disconnect`, which takes the bridge's client slot
    /// and runs the SDK's graceful shutdown (signal reader task, drain,
    /// close the child). `Client` has no `Drop` of its own, so without
    /// that disconnect the child would survive the pool drain.
    /// A well-behaved caller releases its handle reference before calling
    /// shutdown, so Workspace is the sole owner of every pool entry.
    /// Callers that hold cloned handles across shutdown keep the
    /// AgentHandle's task alive until they release them.
    ///
    /// **The return waits for those exit paths**, because the runtime a
    /// caller is about to drop does not poll them: each child sits in its
    /// own process group and only its own close signals that group, so a
    /// shutdown that returned early would leave the tree running. No
    /// session may start once it begins - the gate goes up before the first
    /// drain and the mint reads it under the same lock - and the drain is
    /// repeated until nothing is registered. The wait is bounded by the
    /// same `TEARDOWN_WAIT` the despawn's removal holds to.
    ///
    /// Returns the slots that had not answered; empty is a clean stop. The
    /// caller turns a non-empty answer into a non-zero exit, so a
    /// supervisor can tell a clean stop from one that left a tree.
    pub async fn shutdown(&self) -> Vec<SessionSlot> {
        self.shutdown_within(crate::spawn::TEARDOWN_WAIT).await
    }

    /// [`Self::shutdown`] with the budget injected, so a case can drive the
    /// expiry without sitting out the production wait. Returns the slots
    /// that had not answered by the deadline; empty is a clean stop.
    pub(crate) async fn shutdown_within(&self, wait: std::time::Duration) -> Vec<SessionSlot> {
        // Up before anything is torn down: from here on a spawn refuses,
        // and a mint cannot land behind the drain below.
        self.shutting_down.store(true, std::sync::atomic::Ordering::Release);
        // A pump left to the task's drop reports a stream end at every
        // clean stop; signalling it reaches its own shutdown branch.
        self.stop_gotify_subsystem();
        // Release any live dictation before the pools go: a recording
        // task outliving its session's teardown would otherwise hold
        // the microphone for a composer nobody can reach.
        crate::dictate::teardown_all(&self.dictate);
        // Drop command senders first so every SessionTask sees its
        // command channel close and exits cleanly; each task's exit
        // path then disconnects its subprocess (see the doc above).
        let _ = self.command_senders.lock().drain().collect::<Vec<_>>();
        let _ = self.domain_handles.lock().drain().collect::<Vec<_>>();
        // **The remembered-root clear takes the pool lock first**, the order
        // the spawn commit path takes (pool -> session_documents_roots): an
        // in-flight spawn that passed `mint_session_teardown` before the gate
        // went up can still remember its root under the pool lock, so holding
        // the pool across the drain and the clear makes that remember complete
        // before the clear runs, and the clear covers it.
        let drained: Vec<_> = {
            let mut pool = self.pool.lock();
            let drained: Vec<_> = pool.drain().collect();
            self.session_documents_roots.lock().clear();
            drained
        };
        drop(drained);

        let deadline = tokio::time::Instant::now() + wait;
        loop {
            // The senders are taken with the drain but not dropped: each
            // subscription below reads the answer off the channel.
            let batch: Vec<(SessionSlot, tokio::sync::watch::Sender<bool>)> =
                self.session_teardowns.lock().drain().collect();
            if batch.is_empty() {
                return Vec::new();
            }
            let mut receivers: Vec<(SessionSlot, tokio::sync::watch::Receiver<bool>)> =
                batch.iter().map(|(slot, tx)| (slot.clone(), tx.subscribe())).collect();
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                let unready = unready_slots(&receivers);
                warn_shutdown_expired(&unready, wait);
                return unready;
            }
            // One budget for the batch: the tasks run concurrently, so a
            // later one is usually already done by its turn.
            let _ = tokio::time::timeout(remaining, async {
                for (_, rx) in &mut receivers {
                    wait_for_teardown(rx).await;
                }
            })
            .await;
            // Read the answers off the values, never off the order they
            // were polled in: a session that fired at any point counts.
            let unready = unready_slots(&receivers);
            if !unready.is_empty() {
                warn_shutdown_expired(&unready, wait);
                return unready;
            }
            // Nothing is registered now, but a spawn that passed the gate
            // just before it could still have minted: drain again.
        }
    }

    /// Release a single session's pool entry: drops the workspace's
    /// `Arc<AgentHandle>` for that key so the underlying `claude`
    /// subprocess exits once the consumer (a view's bucket) also
    /// drops its reference.
    ///
    /// Cascade-aware orchestrator release. Use this when closing a project's
    /// orchestrator session from a view: the orchestrator-row `×` click, the launchpad's
    /// per-row close on a failed orchestrator bucket, etc.
    ///
    /// When `session_key` is a project's orchestrator - it appears in the
    /// project's catalog AND is NOT in `live_threads[project]` - every
    /// live thread under that project is released first via the
    /// non-cascading `release_session` primitive. Threads' JSONLs
    /// persist on disk; only the in-memory live state + the running
    /// claude subprocesses are torn down.
    ///
    /// The "in-catalog AND not-in-live_threads" rule is the
    /// discriminator (rather than `sessions.first()`): the catalog
    /// also indexes thread sessions once their Connected fires, so
    /// `sessions[0]` is not a reliable orchestrator marker after a thread
    /// reaches Running. `live_threads` is the authoritative
    /// "this session is a child agent" registry.
    pub fn release_session_with_cascade(self: &Arc<Self>, session_key: &SessionSlot) {
        // **The close door is the only thing that closes a seat.** A bare
        // boot skips what it closed; opening the project again resumes its
        // stored session and writes `idle` like any spawn. A thread's row
        // is never written here: the cascade takes its live entries, and
        // its row is the despawn's or its next re-spawn's business.
        if session_key.is_orchestrator() {
            self.record_seat_state(session_key, crate::store::sessions::SeatState::Closed);
        }
        // The cascade is the orchestrator's, and an orchestrator's slot is the one whose
        // label says so: a thread's slot carries its own label, so a
        // closed thread cannot be misidentified as its orchestrator however far
        // the registry has moved.
        let cascade_project = session_key.is_orchestrator().then(|| {
            self.list_projects()
                .into_iter()
                .find(|view| view.org == session_key.org() && view.name == session_key.project())
        });
        let cascade_project = cascade_project.flatten();
        // **Every record this close dismisses is cleared before the first
        // frame that makes a view re-read.** The orchestrator's announcement below is
        // one; each live thread's removal is another. A stranded thread- a
        // record with no live entry left to carry it - is the project's too,
        // so every persisted label is cleared here rather than only what
        // `live_threads` still holds.
        if let Some(view) = cascade_project.as_ref() {
            for row in self.thread_rows_for_project(&view.key) {
                let slot = SessionSlot::thread(&row.org, &row.project, &row.label);
                self.clear_spawn_failure(&slot);
                self.spend_death(&slot);
                self.clear_vault_seat_approvals(&slot);
            }
        }
        // Announced before anything is torn down, so the seat's row starts
        // saying where it is going at the gesture rather than after the
        // threads this cascade takes with it (#1930). A viewer's mark is a
        // set, so a second announcement would be spent.
        self.announce_release(session_key);
        if let Some(view) = cascade_project.as_ref() {
            for entry in self.drain_live_threads(&view.key) {
                // An entry whose label has no persisted row is only here.
                self.clear_spawn_failure(&entry.slot);
                self.spend_death(&entry.slot);
                // The cascade is the orchestrator's close taking its threads with
                // it: their deaths are the stop's, not crashes to heal.
                self.healing().note_stopped(&entry.slot);
                let _ = self.update_tx.send(SessionUpdate::ThreadStatusChanged {
                    project_key: view.key.clone(),
                    action: crate::protocol::ThreadStatusAction::Removed,
                    status: entry.to_status(),
                });
                // The cascade takes a thread's browser tabs with it too;
                // `release_session` is the one door that tells the fleet.
                self.release_session(&entry.slot);
            }
        }
        self.release_session(session_key);
    }

    /// Announce that a seat's release has begun.
    ///
    /// One place for the close doors to say it, so a viewer draws the seat as
    /// going to sleep from the gesture instead of keeping the state it last
    /// read. Each door calls it where the close is certain and the teardown
    /// has not started: an orchestrator before its cascade, a thread before its own
    /// kill - where a despawn's removal frame only follows the worktree
    /// cleanup, minutes later (#1930).
    ///
    /// The seat's failure record and any standing death go with the
    /// announcement, before the frame that makes a view re-read: a close is
    /// the reader acting on the row, and a trace that outlived the seat kept
    /// it in the needs-you group with nothing left to act on.
    pub(crate) fn announce_release(self: &Arc<Self>, key: &SessionSlot) {
        self.clear_vault_seat_approvals(key);
        self.clear_spawn_failure(key);
        self.spend_death(key);
        // A stop owns the seat from here: any heal attempt standing for it
        // - a backoff already counted down - is cancelled rather than left
        // to resurrect what the stop is taking down, and the subprocess
        // death the stop causes is not read as a crash.
        self.clear_heal_progress(key);
        self.healing().note_stopped(key);
        let _ = self.update_tx.send(SessionUpdate::Releasing { key: key.clone() });
    }

    /// Non-cascading single-session release - the primitive. Drops
    /// the pool entry, command sender, domain handle, and gateway binding
    /// for `session_key`. It closes the gateway binding as well as dropping
    /// it: the triple is marked closed so a late bind is refused until a
    /// fresh registration or respawn. No side effects beyond that single
    /// session.
    ///
    /// Use this for ANY session close where cascade semantics are
    /// undesirable or undefined:
    /// - `handle_close_thread` (per-row threadX click) - the close
    ///   must affect only the thread being closed.
    /// - The orchestrator-cascade loop inside `release_session_with_cascade`
    ///   itself, when releasing each thread.
    ///
    /// Use `release_session_with_cascade` instead when the caller is
    /// the orchestrator-row close gesture.
    pub(crate) fn release_session(self: &Arc<Self>, session_key: &SessionSlot) {
        self.clear_vault_seat_approvals(session_key);
        // **A closed seat is gone now, not at the next sweep.** The fleet
        // hears the tombstone before the close work, so a hand-off resolved
        // after it does not keep the tab for a session that has ended; the
        // async tab close follows.
        self.release_browser_seat(session_key);
        // **The seat ended, so its terminal ends with it.** A `/new` or
        // `/resume` swaps the occupant and never reaches this path, which is
        // what leaves the PTY, its shell and its scrollback untouched.
        self.close_terminal(session_key);
        crate::dictate::teardown_for_closed_session(&self.dictate, session_key);
        // **The seat stops reading live before its asks are swept.** The
        // command sender leaves first, so a call that checks liveness after
        // the sweep cannot see a seat whose cards have already ended.
        let _ = self.command_senders.lock().remove(session_key);
        // **Every tool ask the gone session was holding ends with it**: the
        // settings write, vault call, Slack draft and document hand-off
        // registries. The blocked handlers are detached control tasks, so
        // nothing else answers them.
        self.abandon_asks_for(session_key);
        // Anything parked for this session's owner was waiting on a
        // session that is now gone: fail the peer asks so their callers
        // are told, rather than letting them wait out the timeout.
        self.expire_parked_for_slot(
            session_key,
            crate::peers::PeerFailureReason::TargetConnectionFailed,
        );
        // **A released seat is dead to any reader holding its domain.** The
        // domain handle leaves the map here, but a task or a deadline may
        // still hold the `Arc`; clearing its `session_id` is what makes those
        // readers see the occupant gone rather than a stale live id (#3225,
        // D).
        let retired = self.domain_handles.lock().remove(session_key);
        if let Some(domain) = retired {
            domain.lock().session_id = None;
        }
        let mut pool = self.pool.lock();
        let removed = pool.remove(session_key);
        if let Some(registration) = removed.as_ref().and_then(|entry| entry.registration.as_ref()) {
            self.gateway.bindings.close(
                &registration.org,
                &registration.project,
                &registration.session,
            );
            self.gateway.clear_pending_model_rebind(
                &registration.org,
                &registration.project,
                &registration.session,
            );
        }
        // **The remembered documents root leaves under the pool lock**, the
        // order the spawn commit path takes when it remembers one (pool ->
        // session_documents_roots), so a successor spawn cannot insert
        // between the pool removal and the clear.
        self.forget_documents_root(session_key);
        drop(pool);
        drop(removed);
        // The task this signal belonged to is exiting (its command channel
        // just closed). Its teardown entry stays: the task's drop is what
        // answers it, and a shutdown may still be waiting on that answer.
    }

    /// End every parked tool ask `slot` still holds: the settings write,
    /// vault call, Slack draft and document hand-off registries. The browser
    /// and terminal hand-offs are their own paths and are not swept here.
    ///
    /// **A tool ask outlives the session that raised it.** The blocked tool
    /// handler is a detached control task, so its future is not dropped when
    /// the session goes and the handler's own drop guard never fires. The
    /// sweep is what answers the waiter, tells every view the card is over,
    /// and keeps a later occupant of the slot from inheriting an ask it never
    /// raised.
    pub(crate) fn abandon_asks_for(&self, slot: &SessionSlot) {
        #[cfg(any(test, feature = "testing"))]
        if let Some(probe) = self.sweep_probe.lock().clone() {
            probe();
        }
        self.abandon_settings_writes(slot);
        self.vault_asks.abandon(slot);
        self.slack.abandon_drafts_for(slot);
        self.abandon_document_handoffs(slot);
    }

    /// Whether a session task still exists for `key`, which is what
    /// makes it live: its command channel is registered and routable.
    pub(crate) fn session_is_live(&self, key: &SessionSlot) -> bool {
        self.command_senders.lock().contains_key(key)
    }

    /// Whether a shutdown has begun: no new session may start.
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Mint the slot's teardown signal, or `None` when a shutdown is
    /// already underway and no session may start. The refusal is read under
    /// the same lock a shutdown drains with, so a spawn can never register
    /// behind the drain.
    pub(crate) fn mint_session_teardown(
        &self,
        key: &SessionSlot,
    ) -> Option<tokio::sync::watch::Sender<bool>> {
        let mut slots = self.session_teardowns.lock();
        if self.shutting_down.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        let (tx, _rx) = tokio::sync::watch::channel(false);
        let _ = slots.insert(key.clone(), tx.clone());
        Some(tx)
    }

    /// Subscribe to the slot's teardown signal, if a session task is
    /// registered behind it and has not answered yet. `None` for a slot
    /// with no task - a stranded row - and for an entry a finished task
    /// already answered: either way the caller has nothing to wait for,
    /// and the despawn's mid-spawn guard reads `None` exactly that way.
    ///
    /// The entry itself stays in the map, unlike the one receiver it
    /// replaced: more than one waiter may need the same answer, and a
    /// shutdown's drain reads every entry's value rather than subscribing
    /// blind.
    pub(crate) fn session_teardown(
        &self,
        key: &SessionSlot,
    ) -> Option<tokio::sync::watch::Receiver<bool>> {
        let slots = self.session_teardowns.lock();
        let tx = slots.get(key)?;
        // An answered entry belongs to a task that is already gone: a
        // re-spawn's own signal is not minted yet, and handing the previous
        // answer back would wave a despawn's removal through over a child
        // that is only starting (#1767's mid-spawn window).
        if *tx.borrow() {
            return None;
        }
        Some(tx.subscribe())
    }

    /// Whether `senders`' teardown signal is the one the slot's map carries:
    /// the task that minted it is the task the seat currently runs behind.
    ///
    /// **A superseded task's drop is not the seat's end.** A predecessor can
    /// drop after a successor's spawn replaced the teardown entry - and after
    /// the successor's connect closed the seat's window - so neither the slot
    /// nor the window keeps it from expiring a parked bucket a live successor
    /// is about to drain. A task with no signal of its own is not the seat's
    /// current one.
    pub(crate) fn is_current_task(
        &self,
        key: &SessionSlot,
        teardown: Option<&tokio::sync::watch::Sender<bool>>,
    ) -> bool {
        let Some(mine) = teardown else { return false };
        self.session_teardowns.lock().get(key).is_some_and(|current| current.same_channel(mine))
    }

    /// Supersession-safe release: drop `session_key`'s pool entry,
    /// command sender, domain handle, and gateway binding ONLY when the
    /// pooled agent is still `handle` (by `Arc` identity). A SessionTask
    /// whose session was re-spawned under the same key is a
    /// stale predecessor - when it exits and runs this cleanup, the
    /// pool already holds the successor's handle, so the guard no-ops
    /// and the live re-spawned session is left intact. Gating all three
    /// maps and the gateway binding close on the one identity check
    /// keeps a superseded task from half-cleaning its successor. Answers
    /// whether this task owned the seat and released it, so a caller may
    /// clear seat-scoped state only when the release was its own.
    pub(crate) fn release_session_if_current(
        &self,
        session_key: &SessionSlot,
        handle: &Arc<AgentHandle>,
    ) -> bool {
        let mut pool = self.pool.lock();
        if !pool.get(session_key).is_some_and(|pooled| Arc::ptr_eq(&pooled.handle, handle)) {
            return false;
        }
        let removed = pool.remove(session_key);
        if let Some(registration) = removed.as_ref().and_then(|entry| entry.registration.as_ref()) {
            self.gateway.bindings.close(
                &registration.org,
                &registration.project,
                &registration.session,
            );
            self.gateway.clear_pending_model_rebind(
                &registration.org,
                &registration.project,
                &registration.session,
            );
        }
        drop(removed);
        // **The seat's domain retires under the same pool lock.** A successor
        // spawn hoists the seat's domain first and only then takes the pool
        // to insert its entry (and connects well after that). Holding the
        // pool across the domain forecast's removal and the id clear means no
        // successor can insert, let alone connect, in the gap - so a live
        // successor's id can never be wiped by the dying task (#3225,
        // delta 2). The pool-then-domain nesting already holds at the
        // spawn's own adoption write.
        // **A released seat is dead to any reader holding its domain.** The
        // domain handle leaves the map here, but a task or a deadline may
        // still hold the `Arc`; clearing its `session_id` is what makes those
        // readers see the occupant gone rather than a stale live id (#3225,
        // D).
        let retired = self.domain_handles.lock().remove(session_key);
        if let Some(domain) = retired {
            domain.lock().session_id = None;
        }
        // **The remembered documents root leaves under the same pool lock**,
        // beside the domain retirement, matching the spawn commit path's
        // pool -> session_documents_roots order so a successor spawn cannot
        // insert between the pool removal and the clear.
        self.forget_documents_root(session_key);
        // The probe runs after the retirement, so it proves the pool is held
        // through it - not only at its entry, where a drop moved a line
        // lower would still pass (#3225, T3).
        #[cfg(any(test, feature = "testing"))]
        if let Some(probe) = self.release_probe.lock().clone() {
            probe();
        }
        drop(pool);
        // **The child's death ends the asks it was holding.** Its tool
        // handlers are detached control tasks, so nothing else answers them;
        // the identity check above is what keeps a superseded task from
        // sweeping its successor's. The command sender leaves before the
        // sweep, so the seat is never reported live after its cards ended.
        let _ = self.command_senders.lock().remove(session_key);
        self.abandon_asks_for(session_key);
        // The teardown entry stays, as on the release path: this task's
        // drop answers it, and a shutdown may still be waiting. A
        // superseded predecessor stopped above, so the successor's entry
        // is untouched.
        true
    }

    // ---- Live threads (project-internal child-agent coordination) ----

    /// Every seat that exists right now: each configured project's orchestrator, and
    /// every thread the store holds - running or not, because a durable
    /// thread's seat exists until it is despawned.
    ///
    /// The browser sweep reads this: a tab whose owning seat is not here is
    /// an orphan and closes. **No profile is deleted by that sweep** - a
    /// profile's logins are the org's and stay until the idle clock closes
    /// the host - so the cost of a wrong answer is a closed tab, not a lost
    /// login. **Captures are serialised, the lock spanning the mint and the
    /// reads** ([`crate::browser::LiveSeats`]): a higher generation is a later
    /// seat set, which is what lets the fleet drop a stale one - including for
    /// a seat released without a sweep of its own, since only a capture that
    /// read after the release can drop its tombstone and every snapshot still
    /// listing the seat is older than that capture. It still holds two rules,
    /// because a closed tab is a page an agent was working in:
    ///
    /// - **It errs toward INCLUSION**: a seat wrongly present leaves one tab
    ///   to the next sweep, while a seat wrongly absent would close a live
    ///   session's page.
    /// - **It fails closed**: `None` when the store cannot be read, so no
    ///   caller can mistake an unread store for "no seats exist" and sweep
    ///   everything. Nothing sends a set it could not read.
    pub fn live_seats(&self) -> Option<crate::browser::LiveSeats> {
        use std::collections::BTreeSet;

        // **Held across the reads**: the mint ranks a whole capture, so no
        // other capture may read between the two.
        let _capture = self.live_seats_lock.lock();
        let views = self.list_projects();
        let stored = {
            let guard = self.db.lock();
            let db = guard.as_ref()?;
            match crate::store::sessions::thread_row_index(db) {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::workspace",
                        %error,
                        "listing the persisted threads for the seat set failed, so no seat set \
                         is answered",
                    );
                    return None;
                }
            }
        };
        // Minted after the fail-closed read, so a capture that answers no set
        // takes no generation.
        let generation =
            self.live_seats_generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        #[cfg(any(test, feature = "testing"))]
        self.pass_live_seats_gate();
        let mut triples: BTreeSet<(String, String, String)> = BTreeSet::new();
        for view in &views {
            triples.insert((
                view.org.clone(),
                view.name.clone(),
                String::from(forge_primitives::ORCHESTRATOR_LABEL),
            ));
        }
        for row in stored {
            if row.label != forge_primitives::ORCHESTRATOR_LABEL {
                triples.insert((row.org, row.project, row.label));
            }
        }
        for view in &views {
            for thread in self.list_live_threads(&view.key) {
                triples.insert((view.org.clone(), view.name.clone(), thread.label));
            }
        }
        Some(crate::browser::LiveSeats {
            generation,
            seats: triples
                .into_iter()
                .map(|(org, project, label)| {
                    forge_primitives::SessionSlot::new(org, project, label)
                })
                .collect(),
        })
    }

    /// Snapshot the live threads for `project_key`. Returns an empty
    /// Vec when no threads exist (rather than `None`) so a view's tree-
    /// child render can branch only on `is_empty`.
    pub fn list_live_threads(&self, project_key: &ProjectKey) -> Vec<crate::threads::ThreadEntry> {
        self.live_threads.lock().get(project_key).cloned().unwrap_or_default()
    }

    /// Every live thread's liveness, keyed by project.
    ///
    /// The launchpad's thread rows read this once per frame, which is
    /// what the shape is for: one lock answers every project row, and
    /// the projection leaves each thread's charter in the registry
    /// instead of copying it, which [`Self::list_live_threads`] does on
    /// every call.
    pub fn live_thread_states_by_project(
        &self,
    ) -> HashMap<ProjectKey, Vec<crate::threads::LiveThreadState>> {
        self.live_threads
            .lock()
            .iter()
            .map(|(project, threads)| {
                let states = threads
                    .iter()
                    .map(|w| crate::threads::LiveThreadState {
                        label: w.label.clone(),
                        status: w.status,
                        slot: w.slot.clone(),
                        diagnostic: w.diagnostic.clone(),
                    })
                    .collect();
                (project.clone(), states)
            })
            .collect()
    }

    /// When `slot`'s newest turn ended in failure, for the rail's mark.
    /// `None` for a slot whose newest turn succeeded, never ran, was
    /// cancelled by the reader, or has since been moved past with a new
    /// turn.
    pub fn session_failed_turn(&self, slot: &SessionSlot) -> Option<std::time::SystemTime> {
        self.domain_session_for(slot).and_then(|domain| domain.lock().failed_turn_at)
    }

    /// What the session at `slot` is waiting on a person for, or `None`
    /// when it can advance on its own.
    ///
    /// **The one predicate every needs-you surface reads.** A session
    /// activity, a roster row, a rail mark and a notification all ask this
    /// rather than each keeping a list of sources: the lists drifted, and a
    /// terminal hand-off drew in the dock while its seat read as running
    /// (#2954).
    ///
    /// The order is fixed. The hand-offs lead because each parks in a
    /// registry of the workspace's own rather than in the session's pending
    /// set, so a seat with no domain can still be holding one; then the
    /// question outranks the permission prompt beside it, because both hold
    /// a turn and the question is the one a person has to read; then the
    /// remaining registries, the Slack draft first.
    ///
    /// **The row names the strongest ask; the dock draws its own queue.**
    /// [`Self::pending_asks`] fronts a draft because a card is what a person
    /// reads first, while this answers one kind - so a seat holding a Slack
    /// draft and a document hand-off names the hand-off on its row and shows
    /// the draft at the front of the dock.
    pub fn pending_interaction(&self, slot: &SessionSlot) -> Option<PendingInteractionKind> {
        self.pending_ask_ledger(slot).into_iter().find(|(_, held)| *held > 0).map(|(kind, _)| kind)
    }

    /// How many asks the session at `slot` is holding, zero when none.
    /// **The same ledger [`Self::pending_interaction`] reads**, summed, so a
    /// view showing one of them can say how many wait behind it.
    pub fn pending_interaction_depth(&self, slot: &SessionSlot) -> usize {
        self.pending_ask_ledger(slot).iter().map(|(_, held)| held).sum()
    }

    /// The row's two needs-you facts from ONE ledger walk: the strongest ask
    /// and how many wait behind it. A row that draws both reads this rather
    /// than walking every registered source twice.
    pub fn pending_interaction_summary(
        &self,
        slot: &SessionSlot,
    ) -> (Option<PendingInteractionKind>, usize) {
        let ledger = self.pending_ask_ledger(slot);
        let strongest = ledger.iter().find(|(_, held)| *held > 0).map(|(kind, _)| *kind);
        let depth = ledger.iter().map(|(_, held)| held).sum();
        (strongest, depth)
    }

    /// Every ask kind the core can mark, in [`Self::pending_interaction`]'s
    /// precedence order, with the number held.
    ///
    /// **One list feeds the kind and the depth**, so a source cannot be
    /// counted without being answered or answered without being counted.
    /// The registries come from [`Self::ask_sources`], the registered list a
    /// moved subsystem joins; the session's own pending set is read here
    /// because it lives on the seat's `DomainSession`, not in a registry.
    ///
    /// **Lock order:** each source read takes and releases its own lock, and
    /// the domain guard is off before the sources are read, so no path here
    /// holds a registry lock and the domain lock together.
    fn pending_ask_ledger(&self, slot: &SessionSlot) -> Vec<(PendingInteractionKind, usize)> {
        // **The precedence order is the core's, not a source's.** It is what
        // a needs-you row names when a seat holds several asks, and it stays
        // here so registration order never changes what a row draws.
        const PRECEDENCE: [PendingInteractionKind; 8] = [
            PendingInteractionKind::DocumentHandOff,
            PendingInteractionKind::BrowserHandOff,
            PendingInteractionKind::TerminalHandOff,
            PendingInteractionKind::Question,
            PendingInteractionKind::Permission,
            PendingInteractionKind::SlackDraft,
            PendingInteractionKind::SettingsWrite,
            PendingInteractionKind::Vault,
        ];
        let mut ledger: Vec<(PendingInteractionKind, usize)> =
            PRECEDENCE.into_iter().map(|kind| (kind, 0)).collect();

        let (questions, permissions) = match self.domain_session_for(slot) {
            Some(domain) => {
                let guard = domain.lock();
                let questions = guard
                    .pending_interactions
                    .values()
                    .filter(|pending| {
                        matches!(pending, crate::protocol::PendingInteractionSlot::Question { .. })
                    })
                    .count();
                // The set holds questions and permissions and nothing else.
                (questions, guard.pending_interactions.len().saturating_sub(questions))
            }
            None => (0, 0),
        };
        for source in &self.ask_sources {
            for (kind, count) in source.held(slot) {
                if let Some(entry) = ledger.iter_mut().find(|(held, _)| *held == kind) {
                    entry.1 += count;
                }
            }
        }
        for (kind, count) in [
            (PendingInteractionKind::Question, questions),
            (PendingInteractionKind::Permission, permissions),
        ] {
            if let Some(entry) = ledger.iter_mut().find(|(held, _)| *held == kind) {
                entry.1 += count;
            }
        }
        ledger
    }

    /// Note that an ask arrived for `slot`.
    ///
    /// **The number is the ask's identity on the wire.** A client announces a
    /// new ask by it, so a re-read of the roster is not news, an ask replacing
    /// another at the same depth is, and an answer that shrinks a batch is
    /// not.
    pub(crate) fn note_ask(&self, slot: &SessionSlot) {
        note_ask_in(&self.pending_seq, slot);
    }

    /// How many asks have ever arrived for `slot`, zero when none has.
    pub fn pending_request_seq(&self, slot: &SessionSlot) -> u64 {
        self.pending_seq.lock().get(slot).copied().unwrap_or(0)
    }

    /// The statuspage's last answer, or `None`.
    ///
    /// `None` covers both "every relevant component is operational" and
    /// "the statuspage could not be reached", which is the fetch's own
    /// contract rather than something invented here - and a view that draws
    /// nothing for it is drawing the answer, not a gap.
    ///
    /// The core probes rather than the view because the answer is the same
    /// for every viewer and because it must outlive any one of them: a
    /// client that attaches later would otherwise never see a
    /// service status at all.
    pub fn service_status(&self) -> Option<ServiceIssue> {
        self.service_status.lock().clone()
    }

    /// Kick off the statuspage probe. Idempotent, and off the boot path.
    fn start_service_status_probe(&self, prober: ServiceStatusProber) {
        spawn_background_service_status_probe(
            &self.service_status_probe_started,
            &self.service_status,
            &self.update_tx,
            prober,
        );
    }

    /// What the seat at `slot` is holding - **a draft leads, then arrival
    /// order** - empty when it is holding nothing. Every hop keeps that
    /// order, so a re-read and the live folds cannot disagree about the
    /// front, with one exception: two drafts held at once - and two
    /// configuration writes held at once - come back in the registry's own
    /// order, because the registry keeps none to offer.
    ///
    /// **The list rather than one ask**, because a parallel batch parks
    /// several at once and a view that attached mid-batch has no other way to
    /// read the ones behind the front: the stream is a mirror with no backlog,
    /// and the request beside the answer's oneshot is what is left. A view
    /// draws the front.
    ///
    /// A draft leads because it is parked in its own registry rather than in
    /// the session's pending set, so a seat with no domain can still hold one.
    pub fn pending_asks(&self, slot: &SessionSlot) -> Vec<crate::protocol::PendingAsk> {
        // The registered sources in registration order, each in its own
        // order; then the session's own pending set, which is not a registry.
        let mut asks: Vec<crate::protocol::PendingAsk> = self
            .ask_sources
            .iter()
            .flat_map(|source| source.asks(slot))
            .map(|ask| ask.payload)
            .collect();
        if let Some(domain) = self.domain_session_for(slot) {
            let guard = domain.lock();
            asks.extend(
                guard
                    .pending_interactions
                    .values()
                    .map(crate::protocol::PendingInteractionSlot::ask),
            );
        }
        asks
    }

    /// What `entry`'s session is doing right now. The two liveness states
    /// that need no session of their own answer here; everything else is
    /// [`Self::session_activity`].
    ///
    /// Call this with no thread lock held - it reaches for
    /// `domain_handles` and then the `DomainSession`.
    pub fn thread_activity(
        &self,
        entry: &crate::threads::ThreadEntry,
    ) -> forge_primitives::SessionLifecycleState {
        use forge_primitives::{SessionLifecycleState as L, ThreadLiveness};

        // None of these has a connected session to interrogate.
        match entry.status {
            ThreadLiveness::Spawning => return L::Spawning,
            ThreadLiveness::Failed => return L::Failed,
            ThreadLiveness::Restarting => return L::Restarting,
            ThreadLiveness::Running => {}
        }
        self.session_activity(&entry.slot)
    }

    /// Why the last spawn or connection for `slot` failed, when it has not
    /// come up since. `None` for a slot that is running, was never tried,
    /// or recovered.
    pub fn spawn_failure(&self, slot: &SessionSlot) -> Option<String> {
        self.spawn_failures.lock().get(slot).cloned()
    }

    /// Record that `slot`'s spawn or connection failed, and why. Called
    /// before the failure releases the session, because the release is
    /// what takes the rest of the evidence with it.
    pub(crate) fn record_spawn_failure(&self, slot: &SessionSlot, message: &str) {
        self.spawn_failures.lock().insert(slot.clone(), message.to_owned());
    }

    /// Clear `slot`'s recorded failure: a session for it came up. Called
    /// from the `Connected` arm, which is the path production takes - the
    /// spawn entries hoist a domain straight into `domain_handles` rather
    /// than registering one, so clearing on registration would never run.
    pub(crate) fn clear_spawn_failure(&self, slot: &SessionSlot) {
        let _ = self.spawn_failures.lock().remove(slot);
    }

    /// Record that the occupant running on `slot` died, with the reason it
    /// left, keeping both until a reader has been shown the seat and the
    /// recovery has announced itself. The lifecycle is NOT held down by
    /// this: a recovering connect clears the failure as it always did, and
    /// what rides on until shown is the death - `died` on the row, with the
    /// reason and the mark the client draws from it.
    pub(crate) fn record_death(&self, slot: &SessionSlot, occupant: SessionId, reason: &str) {
        self.deaths.lock().insert(
            slot.clone(),
            SeatDeath { occupant, reason: reason.to_owned(), announced: false, shown: false },
        );
    }

    /// The died occupant recorded for `slot` when the recovery has not
    /// announced it yet, consuming that one announcement: the notice fires
    /// on the first connect that answers the death and stays quiet after.
    ///
    /// **The spend does not consume it.** A reader who opens the crashed
    /// seat's page spends the row's trace and then wakes the seat, so the
    /// connect that answers their own click is the first one to see the
    /// death - and it is owed the sentence like any other.
    pub(crate) fn unannounced_death(&self, slot: &SessionSlot) -> Option<SessionId> {
        let mut deaths = self.deaths.lock();
        let death = deaths.get_mut(slot)?;
        if death.announced {
            return None;
        }
        death.announced = true;
        let occupant = death.occupant.clone();
        if death.shown {
            deaths.remove(slot);
        }
        Some(occupant)
    }

    /// Whether a death stands unshown on `slot`: the row carries `died` with
    /// its reason while one does, so a crash nobody watched is still
    /// readable when someone looks. `pub` because the row a view reads
    /// carries it.
    pub fn death_stands(&self, slot: &SessionSlot) -> bool {
        self.deaths.lock().get(slot).is_some_and(|death| !death.shown)
    }

    /// The reason a standing death left, for the row to draw beside its
    /// mark. `None` once a reader has been shown the seat.
    pub fn death_reason(&self, slot: &SessionSlot) -> Option<String> {
        self.deaths.lock().get(slot).filter(|death| !death.shown).map(|death| death.reason.clone())
    }

    /// Record that `slot` is between heal attempts: which attempt is next
    /// and when it fires. Written by the healing supervisor and read by
    /// every row that draws the seat.
    pub fn set_heal_progress(&self, slot: &SessionSlot, attempt: u32, next_at: SystemTime) {
        self.heal_progress.lock().insert(slot.clone(), HealProgress { attempt, next_at });
    }

    /// Forget `slot`'s heal progress: an occupant connected, or the seat
    /// gave up and its row now draws the failure instead.
    pub fn clear_heal_progress(&self, slot: &SessionSlot) {
        let _ = self.heal_progress.lock().remove(slot);
    }

    /// Where `slot`'s heal has got to, or `None` when the seat is not
    /// restarting.
    pub fn heal_progress(&self, slot: &SessionSlot) -> Option<HealProgress> {
        self.heal_progress.lock().get(slot).copied()
    }

    /// How many restarts a heal may make, from the current config: the row
    /// says `restarting (attempt 1 of 3)` from this.
    pub fn heal_attempts(&self) -> Option<u32> {
        u32::try_from(self.config_arc().sessions.heal_attempts).ok()
    }

    /// The supervisor, built on first use.
    fn healing(self: &Arc<Self>) -> Arc<crate::healing::Healing> {
        self.healing.get_or_init(|| crate::healing::Healing::for_workspace(self)).clone()
    }

    /// A seat that had been up died: hand the death to the supervisor. A
    /// resume's new occupant that never came up is a death here too - the
    /// attempt failed rather than a first spawn being surfaced.
    pub(crate) fn note_seat_death(
        self: &Arc<Self>,
        slot: &SessionSlot,
        diagnostic: &str,
        owner: Option<&tokio::sync::watch::Sender<bool>>,
    ) {
        self.healing().note_death(slot, diagnostic, owner);
    }

    /// A session came up on `slot`, which cancels any scheduled heal.
    pub(crate) fn note_seat_connected(self: &Arc<Self>, slot: &SessionSlot) {
        if let Some(healing) = self.healing.get() {
            healing.note_connected(slot);
        }
    }

    /// `slot`'s thread is between heal attempts: its row draws
    /// `Restarting`, and the label is free for the resume. Answers the
    /// spawn identity of the entry it marked, so the heal can name that
    /// occupant on a later transition without re-resolving the slot.
    pub(crate) fn mark_thread_restarting(
        &self,
        project_key: &ProjectKey,
        slot: &SessionSlot,
    ) -> Option<u64> {
        let entry = {
            let mut threads = self.live_threads.lock();
            threads.get_mut(project_key).and_then(|entries| {
                entries.iter_mut().find(|entry| entry.slot == *slot).map(|entry| {
                    entry.status = forge_primitives::ThreadLiveness::Restarting;
                    entry.clone()
                })
            })
        };
        let entry = entry?;
        let spawn_nonce = entry.spawn_nonce;
        let status = self.thread_status_snapshot(&entry);
        let _ = self.update_tx.send(SessionUpdate::ThreadStatusChanged {
            project_key: project_key.clone(),
            action: crate::protocol::ThreadStatusAction::StatusChanged,
            status,
        });
        Some(spawn_nonce)
    }

    /// A reader has been shown the death on `slot` - the seat's page was
    /// opened: the row's trace goes (whether or not the recovery has
    /// announced itself yet), and the answer says whether there was one to
    /// spend. `pub` because the seat being shown is the server's to see,
    /// and this is the spend the server makes on the view's behalf.
    pub fn spend_death(&self, slot: &SessionSlot) -> bool {
        let mut deaths = self.deaths.lock();
        let Some(death) = deaths.get_mut(slot) else {
            return false;
        };
        let spent = !death.shown;
        death.shown = true;
        if death.announced {
            deaths.remove(slot);
        }
        spent
    }

    /// What the session at `slot` is doing right now - the axis
    /// `ThreadLiveness` does not answer, since it stops moving once the
    /// thread connects. Reachable without a `ThreadEntry`, which a project
    /// orchestrator has none of.
    ///
    /// A pending interaction outranks the turn it is blocking:
    /// `Attention` is the state an orchestrator has to act on, and reporting the
    /// blocked thread as `Running` is what let the deadlock stay
    /// invisible.
    ///
    /// The gate is the one working predicate (`DomainSession::working`): a
    /// chat turn in flight, a prompt queued for the CLI, or background work
    /// the CLI reported. Attention outranks Running for a seat blocked on a
    /// person.
    ///
    /// Call this with no thread lock held - it reaches for
    /// `domain_handles` and then the `DomainSession`.
    pub fn session_activity(&self, slot: &SessionSlot) -> forge_primitives::SessionLifecycleState {
        use forge_primitives::SessionLifecycleState as L;

        // A seat between heal attempts outranks the failure that started
        // the heal: the failure is being answered, and drawing it would
        // tell a reader nothing is happening when something is.
        if self.heal_progress(slot).is_some() {
            return L::Restarting;
        }
        // Both of these are terminal for the session's own progress, so
        // they answer before anything about turns: a session waiting to
        // be let in, and one whose last attempt to start is still the
        // last thing that happened to it.
        if self.spawn_failure(slot).is_some() {
            return L::Failed;
        }
        let Some(domain) = self.domain_session_for(slot) else {
            return L::Sleeping;
        };
        if domain.lock().awaiting_login {
            return L::AuthRequired;
        }
        let requires_action = {
            let guard = domain.lock();
            // The seat reads Idle only when the one working predicate is
            // false; a held interaction matters while the seat is working,
            // and a seat with nothing working that still holds an ask reads
            // Idle here rather than as a person's to answer (#672). A
            // working seat blocked on a person reads Attention below:
            // background work alone is Running, and a pending ask over it
            // stays needs-you.
            if !guard.working() {
                return L::Idle;
            }
            // `RequiresAction` is the CLI naming its own block; a held ask
            // is forge naming it, through the predicate below. Either way a
            // human has to move first, and calling that `Running` is what
            // makes a blocked thread invisible. This arm is reachable only
            // because `working()` includes `turn_in_flight()`, which counts
            // `RequiresAction` as in-flight: drop it from that OR and a
            // `RequiresAction` session falls through the gate above to
            // `Idle` instead.
            matches!(
                guard.runtime_state,
                Some(forge_primitives::RuntimeSessionState::RequiresAction)
            )
        };
        // **Every ask kind reads through the one predicate**, after the
        // domain guard comes off: each parks in its own registry, and
        // `pending_interaction` keeps the registry locks and the domain lock
        // from being held together. Knowing only some sources is what kept
        // the lifecycle quiet while the dock sat unanswered - the Slack
        // draft (#1758), the browser hand-off, the document hand-off, the
        // settings write and the vault call, and the terminal hand-off last
        // (#2954).
        if requires_action || self.pending_interaction(slot).is_some() {
            L::Attention
        } else {
            L::Running
        }
    }

    /// `entry` projected to the wire shape with `activity` derived.
    /// This is the `agents__list` projection; `ThreadEntry::to_status`
    /// is the event-path one that leaves `activity` unset.
    pub fn thread_status_snapshot(
        &self,
        entry: &crate::threads::ThreadEntry,
    ) -> forge_primitives::ThreadStatus {
        let heal = self.heal_progress(&entry.slot);
        forge_primitives::ThreadStatus {
            activity: Some(self.thread_activity(entry)),
            heal_attempt: heal.map(|progress| progress.attempt),
            heal_next_at: heal.map(|progress| progress.next_at),
            ..entry.to_status()
        }
    }

    /// The forge.toml project NAME that owns `cwd`, matched by the
    /// project whose expanded path is an ancestor-or-equal of `cwd`
    /// (component-aware, longest wins), so a thread in a
    /// `<project>/.claude/worktrees/<label>` worktree resolves to its
    /// parent project. `cwd` is `~`-expanded before the lexical match so
    /// a tilde form can't miss the already-expanded `ProjectView.path`.
    /// `None` when `cwd` is blank or under no configured project. The
    /// Inspector stamps this NAME onto a tab's UI bucket once (at
    /// Connect), then scopes SCHEDULES / GOTIFY by name rather than
    /// re-deriving the project every render tick from a stale cwd.
    pub fn project_name_for_path(&self, cwd: &str) -> Option<String> {
        if cwd.is_empty() {
            return None;
        }
        let cwd = crate::config::expand_home(cwd);
        self.list_projects()
            .into_iter()
            .filter(|view| cwd.starts_with(&view.path))
            .max_by_key(|view| view.path.as_os_str().len())
            .map(|view| view.name)
    }

    /// The forge.toml project NAME that owns the RESOLVED `cwd`: the
    /// match [`Self::project_name_for_path`] makes, retried with both
    /// sides canonicalized when the lexical one misses. A spawn's tree is
    /// canonical - the CLI derives its state directory from the canonical
    /// path - while a declared path may reach the same directory through
    /// an alias (`/tmp` for `/private/tmp`, a symlinked parent), and the
    /// lexical rule alone would miss: a crossing-into-another-project
    /// check that misses is the rule the check exists for.
    ///
    /// Both sides resolve together or not at all, the way the sibling's
    /// lexical match keeps them in one form - a per-side canonicalize
    /// would put an existing root on one side of the comparison and an
    /// uncanonicalized child on the other.
    pub fn project_name_for_resolved_path(&self, cwd: &str) -> Option<String> {
        if let Some(name) = self.project_name_for_path(cwd) {
            return Some(name);
        }
        let canonical = std::fs::canonicalize(crate::config::expand_home(cwd)).ok()?;
        self.list_projects()
            .into_iter()
            .filter_map(|view| {
                let declared = std::fs::canonicalize(&view.path).ok()?;
                canonical.starts_with(&declared).then_some((declared, view.name))
            })
            .max_by_key(|(declared, _)| declared.as_os_str().len())
            .map(|(_, name)| name)
    }

    /// The `(org, project name)` a project key names, when forge.toml
    /// still declares it. The `sessions` table is keyed by the pair
    /// while every thread site holds the key, so a thread's row cannot be
    /// written or found without this translation.
    fn project_identity_for_key(&self, project_key: &ProjectKey) -> Option<(String, String)> {
        self.project_for_key(project_key).map(|project| (project.org, project.name))
    }

    /// Write `label`'s thread row: the id it runs under plus the
    /// re-spawn arguments its spawn stated. The row is the only thing a
    /// boot re-spawns from, so the charter, the kick, the interactive
    /// flag and the gitness its worktree derives from land here rather
    /// than staying in memory.
    ///
    /// `Err` when the store is closed, the project is no longer
    /// configured, or the write failed, so the caller can warn the orchestrator
    /// that this thread will not survive a restart.
    pub(crate) fn record_thread_row(
        &self,
        project_key: &ProjectKey,
        label: &str,
        id: &str,
        charter: &str,
        kick: Option<&str>,
        resume_kick: Option<&str>,
        interactive: bool,
        tree: crate::threads::ThreadTree,
        mcp_families: Option<&[String]>,
        engine: Option<forge_agent::client::Engine>,
    ) -> anyhow::Result<()> {
        let Some((org, project)) = self.project_identity_for_key(project_key) else {
            anyhow::bail!("no configured project for {}", project_key.as_str());
        };
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            anyhow::bail!("the session store is unavailable this session");
        };
        // A boot re-spawn or a heal passes no re-orient message of its
        // own - it hands the row's `resume_kick` to the child as the kick
        // only when the row says it was working, and nothing when the
        // thread was parked - so a `None` here carries the stored value
        // forward rather than erasing the field its caller just read. Same
        // for `kick`: only a first spawn states one, and a resume that
        // wrote its own live kick here would replace the thread's original
        // first turn with it.
        let existing = crate::store::sessions::get(db, &org, &project, label).ok().flatten();
        crate::store::sessions::put(
            db,
            &crate::store::sessions::SessionRecord {
                org,
                project,
                label: label.to_owned(),
                session_id: Some(id.to_owned()),
                charter: Some(charter.to_owned()),
                mcp_families: match mcp_families {
                    Some(names) if !names.is_empty() => Some(names.to_vec()),
                    // Empty resolves to every family, stored as absence;
                    // a resume states none and carries the stored value.
                    Some(_) => None,
                    None => existing.as_ref().and_then(|row| row.mcp_families.clone()),
                },
                kick: kick
                    .map(str::to_owned)
                    .or_else(|| existing.as_ref().and_then(|row| row.kick.clone())),
                resume_kick: resume_kick
                    .map(str::to_owned)
                    .or_else(|| existing.and_then(|row| row.resume_kick)),
                interactive: Some(interactive),
                // A spawn and a re-spawn both leave the thread open with
                // no turn in flight; its kick, when one is due, is what
                // flips it.
                seat_state: Some(crate::store::sessions::SeatState::Idle),
                is_git_repo: Some(tree.is_git_repo),
                // Stored as the spawn resolved it, never carried forward
                // from an older row: a spawn that states no tree runs in
                // the project root, and only a resume adopts one.
                cwd: tree.cwd,
                // And the engine the spawn chose, carried the same way: the
                // spawn handler resolves a resume's stored value before it
                // gets here, so this is always the thread's engine now.
                engine,
            },
        )
    }

    /// The git flag the thread's row records, or `Ok(None)` when there is
    /// no row to read or its row predates the field. The spawn reads it in
    /// preference to probing the project path, so the cwd it builds is the
    /// one the launchpad already checked.
    ///
    /// A read failure is an `Err`, not an absent row: an absent row means
    /// the caller may probe, while an unreadable one means the answer is
    /// unknown and the caller should say so rather than quietly compose a
    /// different directory. Distinct from [`Self::stored_thread_row`],
    /// which reports both the same way because its callers act on the row
    /// itself rather than on a field of it.
    pub(crate) fn recorded_thread_is_git_repo(
        &self,
        project_key: &ProjectKey,
        label: &str,
    ) -> anyhow::Result<Option<bool>> {
        let Some((org, project)) = self.project_identity_for_key(project_key) else {
            return Ok(None);
        };
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            anyhow::bail!("the session store is unavailable this session");
        };
        Ok(crate::store::sessions::get(db, &org, &project, label)?.and_then(|row| row.is_git_repo))
    }

    /// The MCP-family selection the thread's row records, or `Ok(None)`
    /// when there is no row or its row names none (which resolves to
    /// every family). Same failure contract as
    /// [`Self::recorded_thread_is_git_repo`]: an unreadable row is an
    /// `Err`, not an absence.
    pub(crate) fn recorded_thread_mcp_families(
        &self,
        project_key: &ProjectKey,
        label: &str,
    ) -> anyhow::Result<Option<Vec<String>>> {
        let Some((org, project)) = self.project_identity_for_key(project_key) else {
            return Ok(None);
        };
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            anyhow::bail!("the session store is unavailable this session");
        };
        Ok(crate::store::sessions::get(db, &org, &project, label)?.and_then(|row| row.mcp_families))
    }

    /// The engine the thread's row records, or `Ok(None)` when there is no
    /// row or its spawn stated none (which keeps the project's key
    /// answering). Same failure contract as
    /// [`Self::recorded_thread_is_git_repo`]: an unreadable row is an
    /// `Err`, not an absence.
    pub(crate) fn recorded_thread_engine(
        &self,
        project_key: &ProjectKey,
        label: &str,
    ) -> anyhow::Result<Option<forge_agent::client::Engine>> {
        let Some((org, project)) = self.project_identity_for_key(project_key) else {
            return Ok(None);
        };
        self.recorded_thread_engine_for(&org, &project, label)
    }

    /// The engine the thread's row records under `(org, project, label)`:
    /// `Ok(None)` when there is no row or its spawn stated none. The project
    /// identity is already resolved, so the caller reads no config again.
    fn recorded_thread_engine_for(
        &self,
        org: &str,
        project: &str,
        label: &str,
    ) -> anyhow::Result<Option<forge_agent::client::Engine>> {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            anyhow::bail!("the session store is unavailable this session");
        };
        Ok(crate::store::sessions::get(db, org, project, label)?.and_then(|row| row.engine))
    }

    /// Delete a thread's persisted row so it never re-spawns. The row is
    /// the only thing that brings one back, so a delete that cannot land
    /// is an error rather than a warn.
    ///
    /// `Ok` reports whether a row was there to remove. `Err` means the row
    /// could not be addressed or the delete failed - which is not the same
    /// answer as an absent row, so `spawn::handle_despawn_thread` reports
    /// the failure rather than NotFound when it gets one.
    pub(crate) fn delete_thread_row(
        &self,
        project_key: &ProjectKey,
        label: &str,
    ) -> anyhow::Result<bool> {
        // Every failure here is logged where it happens: the callers that
        // roll a spawn back have nothing to do with an `Err` and would
        // otherwise drop it silently.
        let Some((org, project)) = self.project_identity_for_key(project_key) else {
            tracing::warn!(
                target: "forge_workspace::workspace",
                project = %project_key.as_str(),
                label = %label,
                "no configured project for this thread's key; its row is left where it is",
            );
            anyhow::bail!("no configured project for {}", project_key.as_str());
        };
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "thread_row_delete_store_unavailable",
                project = %project_key.as_str(),
                label = %label,
                "the session store is unavailable; the thread's row is left where it is",
            );
            anyhow::bail!("the session store is unavailable this session");
        };
        match crate::store::sessions::delete(db, &org, &project, label) {
            Ok(existed) => Ok(existed),
            Err(error) => {
                tracing::error!(
                    target: "forge_workspace::workspace",
                    %error,
                    project = %project_key.as_str(),
                    label = %label,
                    "deleting a persisted thread failed; it may re-spawn on restart",
                );
                Err(error)
            }
        }
    }

    /// Every persisted thread row for `project_key`, the orchestrator's own row
    /// excluded. Empty when the DB isn't open or the read fails. Backs
    /// the orchestrator-reconnect re-spawn merge and the durable-identity read.
    pub(crate) fn thread_rows_for_project(
        &self,
        project_key: &ProjectKey,
    ) -> Vec<crate::store::sessions::SessionRecord> {
        self.thread_rows_for_project_strict(project_key).unwrap_or_else(|error| {
            tracing::warn!(
                target: "forge_workspace::workspace",
                %error,
                project = %project_key.as_str(),
                "listing persisted threads failed",
            );
            Vec::new()
        })
    }

    /// The project's durable thread rows, with a store failure surfaced
    /// rather than swallowed: a caller deciding whether a worktree path is
    /// free refuses on an unknown.
    pub(crate) fn thread_rows_for_project_strict(
        &self,
        project_key: &ProjectKey,
    ) -> anyhow::Result<Vec<crate::store::sessions::SessionRecord>> {
        let Some((org, project)) = self.project_identity_for_key(project_key) else {
            return Ok(Vec::new());
        };
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            // A store that is not open is not a project without rows: a
            // caller deciding whether a path is free must refuse on the
            // unknown.
            anyhow::bail!(
                "the session store is unavailable, so project '{project}' has no readable \
                 thread rows"
            );
        };
        Ok(crate::store::sessions::list_for_project(db, &org, &project)?
            .into_iter()
            .filter(|row| row.label != forge_primitives::ORCHESTRATOR_LABEL)
            // A label the reserved-label migration minted keeps its old
            // thread's history; the wave must not restart it.
            .filter(|row| !row.label.starts_with(crate::store::reserved_label::LEGACY_PREFIX))
            .collect())
    }

    /// Every persisted thread label the launchpad still offers, keyed by
    /// the project key it holds. A row the boot wave would not start is
    /// not among them, unless a live thread holds it as Failed: that row
    /// is the failure's own record, and its reason has to be drawable.
    ///
    /// The launchpad's thread rows read this once per frame, which is
    /// what the shape is for: one read transaction answers every project
    /// row, over a projection that skips each row's charter. Unlike
    /// [`Self::list_live_threads`] it answers before the project has
    /// launched, which is when the launchpad renders.
    ///
    /// Empty on a read failure rather than surfacing it, deliberately
    /// unlike the sibling `stored_thread_row`: the caller is a render
    /// path, where a warn plus a bare row beats failing the frame.
    pub fn thread_labels_by_project(&self) -> HashMap<ProjectKey, Vec<String>> {
        let rows = {
            let guard = self.db.lock();
            let Some(db) = guard.as_ref() else {
                return HashMap::new();
            };
            crate::store::sessions::thread_row_index(db).unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    %error,
                    "listing persisted thread labels failed",
                );
                Vec::new()
            })
        };
        let views = self.list_projects();
        let mut out: HashMap<ProjectKey, Vec<String>> = HashMap::new();
        for row in rows {
            if row.label == forge_primitives::ORCHESTRATOR_LABEL {
                continue;
            }
            let Some(view) = views.iter().find(|v| v.org == row.org && v.name == row.project)
            else {
                continue;
            };
            // A live Failed row is the failure's own record: the start probe
            // would drop it with the reason it exists to show (#1593). Any
            // other row the wave would not start is not a thread the
            // launchpad can offer either - the same question, so the pane
            // and the wave answer it with one call. The tree it asks about is
            // the ROW's own: a thread pointed at another directory is offered
            // on that directory, not the project's.
            let failed_live = self.live_threads.lock().get(&view.key).is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry.label == row.label
                        && entry.status == forge_primitives::ThreadLiveness::Failed
                })
            });
            if failed_live
                || crate::threads::thread_row_can_start(
                    row.cwd.as_deref().map_or(view.path.as_path(), std::path::Path::new),
                    &row.label,
                    row.is_git_repo,
                    row.session_id.is_some(),
                )
            {
                out.entry(view.key.clone()).or_default().push(row.label);
            }
        }
        out
    }

    /// The row `label` holds in `project_key`. Distinct from
    /// [`Self::thread_rows_for_project`], which swallows a read failure as
    /// empty: this surfaces the error (and treats a missing store as one)
    /// so the cron fire router can tell "conclusively absent" from "could
    /// not read" and leave the cron on a hiccup.
    pub(crate) fn stored_thread_row(
        &self,
        project_key: &ProjectKey,
        label: &str,
    ) -> anyhow::Result<Option<crate::store::sessions::SessionRecord>> {
        let Some((org, project)) = self.project_identity_for_key(project_key) else {
            anyhow::bail!("no configured project for {}", project_key.as_str());
        };
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            anyhow::bail!("the session store is unavailable this session");
        };
        crate::store::sessions::get(db, &org, &project, label)
    }

    /// Merge the supplied fields onto the thread row for `(project_key,
    /// label)`, leaving a `None` field at its stored value. Returns
    /// whether a row existed; this never creates one, because a row is
    /// what makes a thread re-spawn on the next orchestrator connect. Read and
    /// write share one store lock so a concurrent despawn cannot land
    /// between them and resurrect the row.
    pub(crate) fn update_thread_row(
        &self,
        project_key: &ProjectKey,
        label: &str,
        charter: Option<String>,
        kick: Option<String>,
        resume_kick: Option<String>,
        mcp_families: Option<Vec<String>>,
    ) -> anyhow::Result<bool> {
        let Some((org, project)) = self.project_identity_for_key(project_key) else {
            anyhow::bail!("no configured project for {}", project_key.as_str());
        };
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            anyhow::bail!("the session store is unavailable this session");
        };
        crate::store::sessions::update(
            db,
            &crate::store::sessions::SessionRecord {
                org,
                project,
                label: label.to_owned(),
                session_id: None,
                charter,
                kick,
                resume_kick,
                interactive: None,
                // An update of the thread's charter and kick says nothing
                // about whether a turn is running.
                seat_state: None,
                // `update` leaves an absent field alone; the gitness is
                // fixed at spawn and never re-decided here.
                is_git_repo: None,
                // Absent leaves the stored selection alone; `Some(empty)`
                // resets it to every family.
                mcp_families,
                // And absent leaves the stored tree alone: the tree is
                // fixed at spawn, the way the gitness is.
                cwd: None,
                // Nor does an update revise the thread's engine; a resume
                // that states one is the door that changes it.
                engine: None,
            },
        )
    }

    /// Scan the shared session-JSONL pool into a `UsageReport` for the
    /// `usage` subject. Query-style (a direct method, not a Command):
    /// reads the one real `projects` dir, refreshes the incremental
    /// per-file cache, and rolls the deduped summaries up into the four
    /// windows priced from the bundled table. Does blocking file IO, so
    /// callers run it off the UI thread.
    pub fn scan_usage(&self) -> forge_primitives::token_usage::UsageReport {
        use forge_env::{timezone, token_usage};
        use time_tz::OffsetDateTimeExt;
        // Canonicalize so a symlinked projects tree is read once, not
        // once per alias.
        let projects_dir = forge_sdk::projects_dir_for(&self.config_dir);
        let projects_dir = std::fs::canonicalize(&projects_dir).unwrap_or(projects_dir);
        // Resolve the system timezone once so days bucket on the user's
        // wall clock, and derive "now" in the same zone for the windows.
        let tz = timezone::system_timezone();
        let summaries: Vec<_> = token_usage::usage_files(&projects_dir)
            .iter()
            .filter_map(|path| self.usage_summary_for(path, tz))
            .collect();
        let pricing = self.load_pricing();
        let now = time::OffsetDateTime::now_utc().to_timezone(tz);
        token_usage::roll_up(&summaries, &pricing, now)
    }

    /// Cached summary for `path` when its mtime and size still match,
    /// otherwise re-parse (bucketing by `tz`) and refresh the cache.
    /// `None` when the file vanished between listing and parsing.
    fn usage_summary_for(
        &self,
        path: &Path,
        tz: &time_tz::Tz,
    ) -> Option<forge_env::token_usage::FileUsageSummary> {
        let key = path.to_string_lossy();
        let signature =
            std::fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        if let Some(mut cached) = self.load_usage_summary(&key)
            && signature.is_some_and(|(mtime, size)| cached.mtime == mtime && cached.size == size)
        {
            // An inactive session's mtime never changes, so a project
            // label guessed while its repo was absent would otherwise
            // outlive the checkout coming back.
            cached.refresh_unresolved_project(path);
            return Some(cached);
        }
        let parsed = forge_env::token_usage::parse_file(path, tz)?;
        self.store_usage_summary(&key, &parsed);
        Some(parsed)
    }

    fn load_usage_summary(&self, path: &str) -> Option<forge_env::token_usage::FileUsageSummary> {
        let guard = self.db.lock();
        let db = guard.as_ref()?;
        crate::store::token_usage::load(db, path).unwrap_or_else(|error| {
            tracing::warn!(
                target: "forge_workspace::workspace",
                %error,
                path = %path,
                "loading a usage summary failed",
            );
            None
        })
    }

    fn store_usage_summary(&self, path: &str, summary: &forge_env::token_usage::FileUsageSummary) {
        if let Some(db) = self.db.lock().as_ref()
            && let Err(error) = crate::store::token_usage::store(db, path, summary)
        {
            tracing::warn!(
                target: "forge_workspace::workspace",
                %error,
                path = %path,
                "storing a usage summary failed",
            );
        }
    }

    /// Refresh the LiteLLM pricing cache when it is absent or older than
    /// a day, re-fetching immediately on a missed day. Fire-and-forget
    /// from a view: it fetches through the proxy-aware client and is a
    /// no-op on any network failure, so the last-good cache is kept.
    /// Returns whether a new price table was stored (so a caller can
    /// re-price without a redundant scan when nothing changed).
    /// The redb read and the ~1.6 MB write run on the blocking pool so
    /// the once-a-day fsync can't stall a UI frame.
    pub async fn refresh_pricing(self: &Arc<Self>) -> bool {
        let fresh = {
            let workspace = Arc::clone(self);
            tokio::task::spawn_blocking(move || workspace.pricing_is_fresh()).await.unwrap_or_else(
                |error| {
                    tracing::warn!(
                        target: "forge_workspace::workspace",
                        %error,
                        "pricing freshness-check task failed; treating the cache as stale",
                    );
                    false
                },
            )
        };
        if fresh {
            return false;
        }
        let Some(json) = (self.pricing_fetcher)().await else {
            return false;
        };
        let workspace = Arc::clone(self);
        tokio::task::spawn_blocking(move || workspace.store_fresh_pricing(json))
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::workspace",
                    %error,
                    "pricing store task failed; the cache was not updated",
                );
                false
            })
    }

    /// Store freshly-fetched pricing json unless it parses to an empty
    /// table - a garbage 200 must not wipe a good cache. Returns whether
    /// it stored.
    fn store_fresh_pricing(&self, json: String) -> bool {
        if forge_env::token_usage::pricing::PricingTable::from_litellm_json(&json).is_empty() {
            tracing::warn!(
                target: "forge_workspace::workspace",
                "fetched pricing parsed to an empty table; keeping the existing cache",
            );
            return false;
        }
        self.store_pricing(&crate::store::pricing::CachedPricing {
            fetched_at: std::time::SystemTime::now(),
            json,
        });
        true
    }

    /// The cached pricing, or an empty table before the first fetch
    /// lands (a scan answered in the meantime reports tokens with a blank
    /// cost).
    fn load_pricing(&self) -> forge_env::token_usage::pricing::PricingTable {
        use forge_env::token_usage::pricing::PricingTable;
        let json = self.load_cached_pricing().map(|cached| cached.json);
        PricingTable::from_litellm_json(json.as_deref().unwrap_or("{}"))
    }

    /// Read the cached pricing snapshot, warning (not swallowing) on a
    /// redb or decode error so a corrupt cache is diagnosable.
    fn load_cached_pricing(&self) -> Option<crate::store::pricing::CachedPricing> {
        let guard = self.db.lock();
        let db = guard.as_ref()?;
        crate::store::pricing::load(db).unwrap_or_else(|error| {
            tracing::warn!(
                target: "forge_workspace::workspace",
                %error,
                "loading the pricing cache failed",
            );
            None
        })
    }

    /// Whether the cached pricing is younger than the daily refresh
    /// window; a missing or older cache is stale and re-fetched.
    fn pricing_is_fresh(&self) -> bool {
        const REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
        self.load_cached_pricing()
            .and_then(|cached| cached.fetched_at.elapsed().ok())
            .is_some_and(|age| age < REFRESH_INTERVAL)
    }

    fn store_pricing(&self, entry: &crate::store::pricing::CachedPricing) {
        if let Some(db) = self.db.lock().as_ref()
            && let Err(error) = crate::store::pricing::store(db, entry)
        {
            tracing::warn!(
                target: "forge_workspace::workspace",
                %error,
                "storing the pricing cache failed",
            );
        }
    }

    /// The canonical model forge stamped for `key`'s session: the
    /// project's declared `model`. `None` when the session has no
    /// project registration or the project declares no model.
    pub(crate) fn canonical_model_for_session(&self, key: &SessionSlot) -> Option<String> {
        let project_name = self
            .pool
            .lock()
            .get(key)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.project.clone())?;
        self.config_arc()
            .projects
            .iter()
            .find(|project| project.name == project_name)
            .and_then(|project| project.model.clone())
    }

    /// The `/model` picker rows for a session: the declared models of
    /// the session's org's accounts, in pin order, deduped.
    pub(crate) fn declared_models_for_session(
        &self,
        key: &SessionSlot,
    ) -> Vec<forge_primitives::runtime::AvailableModel> {
        let org = self
            .pool
            .lock()
            .get(key)
            .and_then(|entry| entry.registration.as_ref())
            .map(|registration| registration.org.clone());
        let Some(org) = org else {
            return Vec::new();
        };
        // The org's account walk order, from any of its projects
        // (the pin is shared across the org).
        let mut order: Vec<String> = Vec::new();
        let config = self.config_arc();
        if let Some(project) = config.projects.iter().find(|p| p.org == org) {
            order.extend(project.accounts.iter().cloned());
            order.extend(project.fallback_accounts.iter().cloned());
        }
        let mut seen = std::collections::HashSet::new();
        let mut rows = Vec::new();
        for name in order {
            let Some(account) = config.accounts.iter().find(|a| a.display_name == name) else {
                continue;
            };
            for model in &account.models {
                if seen.insert(model.clone()) {
                    rows.push(forge_primitives::runtime::AvailableModel::new(
                        model.clone(),
                        model.clone(),
                    ));
                }
            }
        }
        rows
    }

    /// Install a redb store into a test workspace so the durable-vs-
    /// ephemeral persistence path is exercisable without `Workspace::new`.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn install_db_for_test(&self, db: crate::store::Db) {
        *self.db.lock() = Some(db);
    }

    /// Mint the stable identity an admitted spawn stamps on its
    /// `ThreadEntry` and carries through its tombstone record and the
    /// rollback and transition lookups.
    pub(crate) fn next_spawn_nonce(&self) -> u64 {
        self.next_spawn_nonce.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Insert a thread entry into `live_threads[project_key]`.
    /// `remove_latest_thread` resolves the single live match. The
    /// one-live-thread-per-label invariant is enforced by
    /// [`Self::insert_live_thread_if_label_absent`]; this raw push is for
    /// callers (tests, re-tag) that already own that guarantee.
    pub fn insert_live_thread(&self, project_key: &ProjectKey, entry: crate::threads::ThreadEntry) {
        self.live_threads.lock().entry(project_key.clone()).or_default().push(entry);
    }

    /// Insert `entry` only if no live (`Spawning` or `Running`) thread
    /// already holds its label in `project_key`, and - when `cap` is
    /// `Some` - only if that project's cap count is under it. The cap
    /// count includes a `Restarting` entry as well as the live ones: a
    /// seat between heal attempts still spends the user's thread budget.
    /// Admitting the insert supersedes any non-live entry (`Failed` or
    /// `Restarting`) for the label, so the registry keeps at most one entry
    /// per label, and hands those superseded entries back. A refused spawn
    /// restores the `Failed` tombstones from them; a `Restarting` tombstone
    /// is dropped at admission, as before, because restoring it can outlive
    /// its heal timer. Holds `live_threads.lock()` across the
    /// label-check, the cap-check AND the insert, so two
    /// genuinely-concurrent SpawnThread dispatches (a reconnect re-spawn
    /// racing a manual `agents__spawn`, say) can't both pass a
    /// check-then-insert window and fork two subprocesses onto one
    /// worktree or overshoot the cap. The label check precedes the cap
    /// check, so a duplicate-label spawn at the cap reports the collision.
    /// `cap: None` is the boot re-spawn exemption. This is the sole
    /// enforcement point for the at-most-one-live-thread-per-label
    /// invariant and the per-project thread cap.
    pub fn insert_live_thread_if_label_absent(
        &self,
        project_key: &ProjectKey,
        entry: crate::threads::ThreadEntry,
        cap: Option<usize>,
    ) -> Result<Vec<crate::threads::ThreadEntry>, LiveThreadRefusal> {
        // The cleanup marker is read while holding the live registry's lock,
        // in the same order `mark_despawn_cleanup_pending` writes it, so a
        // spawn cannot pass between "the label is free" and "the cleanup is
        // remembered". A despawn marks before it tears its entry down; from
        // then until the cleanup ends, this refuses.
        let mut threads = self.live_threads.lock();
        if self.despawn_cleanup_pending(project_key, &entry.label) {
            return Err(LiveThreadRefusal::CleanupPending);
        }
        if let Some(existing) = threads
            .get(project_key)
            .and_then(|entries| crate::threads::live_thread_with_label(entries, &entry.label))
        {
            return Err(LiveThreadRefusal::LabelLive(existing.slot.clone()));
        }
        if let Some(cap) = cap {
            let live = threads
                .get(project_key)
                .map_or(0, |entries| crate::threads::live_thread_count(entries));
            if live >= cap {
                return Err(LiveThreadRefusal::AtCap { live, cap });
            }
        }
        // **Every non-live tombstone for the label goes with the spawn that
        // supersedes it.** The label gate above admits a same-label spawn
        // because a `Failed` or `Restarting` entry is not live, and the cap
        // counts a `Restarting` one; a push beside either leaves two entries
        // on the slot, and the by-slot reads take the first match - the
        // tombstone - so the new entry would never leave `Spawning`, and the
        // heal's timer would abort on the now-live label holding a cap slot
        // for the rest of the run. Cleared after the refusals above, so a
        // refused spawn never frees the slot. The dropped entries are handed
        // back; a refused spawn restores only the `Failed` tombstones, since
        // a restored `Restarting` one can outlive its heal timer.
        let mut superseded = Vec::new();
        threads.entry(project_key.clone()).or_default().retain(|existing| {
            let keep = existing.label != entry.label || existing.is_live();
            if !keep {
                superseded.push(existing.clone());
            }
            keep
        });
        // The `Failed` tombstones among them are recorded under the spawn's
        // slot and stable spawn identity, so a rollback that runs after
        // this handler returns can restore them while a stale rollback for
        // an earlier occupant cannot take a later one's record - even when
        // the later one resumed the same session id; a `Restarting`
        // tombstone stays dropped.
        let failed: Vec<_> = superseded
            .iter()
            .filter(|prior| matches!(prior.status, forge_primitives::ThreadLiveness::Failed))
            .cloned()
            .collect();
        let record_key = (entry.slot.clone(), entry.spawn_nonce);
        {
            let mut recorded = self.superseded_tombstones.lock();
            // A superseded prior can never have its record restored, and a
            // `Restarting` prior is already dropped by design: retire every
            // prior's record in the same lock that retires the entry, so the
            // record of an entry a heal had marked `Restarting`, which a
            // later spawn replaced, does not outlive that entry.
            for prior in &superseded {
                recorded.remove(&(prior.slot.clone(), prior.spawn_nonce));
            }
            if failed.is_empty() {
                recorded.remove(&record_key);
            } else {
                recorded.insert(record_key, failed);
            }
        }
        threads.entry(project_key.clone()).or_default().push(entry);
        Ok(superseded)
    }

    /// The `Failed` tombstones recorded for `slot` and the spawn
    /// `spawn_nonce` identifies, removed so a restore takes them once.
    /// Test-only: the rollback takes them itself, under one lock with the
    /// entry.
    #[cfg(test)]
    pub(crate) fn take_superseded_tombstones(
        &self,
        slot: &SessionSlot,
        spawn_nonce: u64,
    ) -> Vec<crate::threads::ThreadEntry> {
        self.superseded_tombstones.lock().remove(&(slot.clone(), spawn_nonce)).unwrap_or_default()
    }

    /// Drop the recorded superseded tombstones for `slot` and the spawn
    /// `spawn_nonce` identifies: a spawn that reached Running or Failed,
    /// or was closed or drained, has no rollback left to restore them.
    /// Only the record that spawn owns is cleared; a later occupant's
    /// record is its own.
    pub(crate) fn clear_superseded_tombstones(&self, slot: &SessionSlot, spawn_nonce: u64) {
        self.superseded_tombstones.lock().remove(&(slot.clone(), spawn_nonce));
    }

    /// Roll back an admitted spawn that was refused: under one
    /// `live_threads` lock, remove the entry matching `label`, `slot` and
    /// `spawn_nonce` (from the end) and restore the `Failed` tombstones it
    /// superseded - the `superseded` entries the insert handed back plus
    /// any recorded for `slot` and `spawn_nonce`, never a `Restarting` one.
    /// The record is taken before any early return, so an entry already
    /// gone (closed, despawned or transitioned in between) leaves nothing
    /// behind to restore under a later occupant. Returns the removed
    /// entry, or `None` when the entry is already gone, and restores
    /// nothing in that case.
    pub(crate) fn roll_back_spawn(
        &self,
        project_key: &ProjectKey,
        label: &str,
        slot: &SessionSlot,
        spawn_nonce: u64,
        superseded: Vec<crate::threads::ThreadEntry>,
    ) -> Option<crate::threads::ThreadEntry> {
        let mut threads = self.live_threads.lock();
        let mut recorded = self.superseded_tombstones.lock();
        let recorded_entries = recorded.remove(&(slot.clone(), spawn_nonce)).unwrap_or_default();
        let entries = threads.get_mut(project_key)?;
        let idx = entries.iter().rposition(|entry| {
            entry.label == label && entry.slot == *slot && entry.spawn_nonce == spawn_nonce
        })?;
        let removed = entries.remove(idx);
        let mut restore: Vec<crate::threads::ThreadEntry> = superseded
            .into_iter()
            .filter(|prior| matches!(prior.status, forge_primitives::ThreadLiveness::Failed))
            .collect();
        for prior in recorded_entries {
            if !matches!(prior.status, forge_primitives::ThreadLiveness::Failed) {
                continue;
            }
            let duplicate = restore.iter().any(|kept| {
                kept.label == prior.label
                    && kept.slot == prior.slot
                    && kept.session_id == prior.session_id
                    && kept.spawned_at == prior.spawned_at
            });
            if !duplicate {
                restore.push(prior);
            }
        }
        entries.extend(restore);
        Some(removed)
    }

    /// Mark `label`'s despawn cleanup as in flight in `project_key`, and
    /// hand back the guard that releases it.
    ///
    /// A despawn takes this BEFORE its teardown, under the live registry's
    /// lock: from here until the cleanup ends the label must not read as
    /// free to a spawn, because the worktree that cleanup will delete is
    /// still on disk. `Drop` does the releasing, so a cleanup that returns
    /// early or panics cannot leave the label unspawnable for the run.
    pub(crate) fn mark_despawn_cleanup_pending(
        self: &Arc<Self>,
        project_key: &ProjectKey,
        label: &str,
    ) -> DespawnCleanupPending {
        let token =
            self.next_despawn_cleanup_token.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let _live = self.live_threads.lock();
            self.despawn_cleanups
                .lock()
                .entry((project_key.clone(), label.to_owned()))
                .or_default()
                .insert(token);
        }
        DespawnCleanupPending {
            workspace: Arc::clone(self),
            project_key: project_key.clone(),
            label: label.to_owned(),
            token,
        }
    }

    /// Whether `label`'s despawn cleanup is still running in `project_key`.
    pub(crate) fn despawn_cleanup_pending(&self, project_key: &ProjectKey, label: &str) -> bool {
        self.despawn_cleanups.lock().contains_key(&(project_key.clone(), label.to_owned()))
    }

    /// The project's cap-relevant thread count: the same number
    /// `insert_live_thread_if_label_absent` enforces against, read for
    /// `ThreadFacade::capacity`.
    pub fn count_live_threads(&self, project_key: &ProjectKey) -> usize {
        self.live_threads
            .lock()
            .get(project_key)
            .map_or(0, |entries| crate::threads::live_thread_count(entries))
    }

    /// Remove the latest-spawned thread matching `label` from
    /// `live_threads[project_key]`. Returns the removed entry, or
    /// `None` when no match exists.
    pub fn remove_latest_thread(
        &self,
        project_key: &ProjectKey,
        label: &str,
    ) -> Option<crate::threads::ThreadEntry> {
        let mut map = self.live_threads.lock();
        let entries = map.get_mut(project_key)?;
        let last_match_idx = entries.iter().rposition(|e| e.label == label)?;
        Some(entries.remove(last_match_idx))
    }

    /// Remove the thread whose `session_key` exactly matches across
    /// any project's `live_threads`. Used by the async-spawn-failure
    /// path so concurrent same-label spawns don't accidentally
    /// roll back the wrong entry (`remove_latest_thread` would peek
    /// the wrong one when two threads share a label). Returns the
    /// matched `(project_key, entry)` pair, or `None` when no entry
    /// matches.
    pub fn remove_thread_by_session_key(
        &self,
        session_key: &SessionSlot,
    ) -> Option<(ProjectKey, crate::threads::ThreadEntry)> {
        let mut map = self.live_threads.lock();
        for (project_key, entries) in map.iter_mut() {
            if let Some(idx) = entries.iter().position(|e| e.slot == *session_key) {
                let entry = entries.remove(idx);
                return Some((project_key.clone(), entry));
            }
        }
        None
    }

    /// The stable spawn identity of the thread entry currently filling
    /// `slot` while it is still `Restarting`, when one stands: the heal's
    /// fallback when no mark was captured, which names only an entry a
    /// heal left between attempts and never a later live occupant a fresh
    /// spawn admitted over it.
    pub(crate) fn restarting_thread_spawn_nonce(&self, slot: &SessionSlot) -> Option<u64> {
        let threads = self.live_threads.lock();
        threads
            .values()
            .flatten()
            .find(|entry| {
                entry.slot == *slot && entry.status == forge_primitives::ThreadLiveness::Restarting
            })
            .map(|entry| entry.spawn_nonce)
    }

    /// Whether the occupant holding `label` in `project_key` differs from
    /// the `peeked` snapshot: a different spawn identity, a different
    /// slot, an entry that appeared where the snapshot had none, or an
    /// entry that is live where the snapshot was not. Read under the
    /// live registry's lock, so it answers against the registry's current
    /// state rather than a stale snapshot.
    pub(crate) fn label_occupant_changed(
        &self,
        project_key: &ProjectKey,
        label: &str,
        peeked: Option<&crate::threads::ThreadEntry>,
    ) -> bool {
        let threads = self.live_threads.lock();
        let now = threads
            .get(project_key)
            .and_then(|entries| entries.iter().rev().find(|entry| entry.label == label));
        match (peeked, now) {
            (None, None) => false,
            (Some(peeked), Some(now)) => {
                peeked.slot != now.slot
                    || peeked.spawn_nonce != now.spawn_nonce
                    || (now.is_live() && !peeked.is_live())
            }
            _ => true,
        }
    }

    /// Remove the exact thread entry an identity names: the one matching
    /// `label`, `slot` and `spawn_nonce` in `project_key`, with the
    /// tombstone record of that spawn retired in the same
    /// `live_threads` critical section. A different occupant of the slot
    /// is left standing and its record untouched.
    pub(crate) fn take_live_thread_by_identity(
        &self,
        project_key: &ProjectKey,
        label: &str,
        slot: &SessionSlot,
        spawn_nonce: u64,
    ) -> Option<crate::threads::ThreadEntry> {
        let mut threads = self.live_threads.lock();
        let entries = threads.get_mut(project_key)?;
        let idx = entries.iter().rposition(|entry| {
            entry.label == label && entry.slot == *slot && entry.spawn_nonce == spawn_nonce
        })?;
        let removed = entries.remove(idx);
        self.clear_superseded_tombstones(&removed.slot, removed.spawn_nonce);
        Some(removed)
    }

    /// Remove the exact thread entry matching `slot` and `spawn_nonce`
    /// across every project's `live_threads`, retiring that spawn's
    /// tombstone record in the same `live_threads` critical section.
    /// Returns the removed entry, or `None` when no entry matches; the
    /// record for that identity is retired either way, so a spawn that
    /// was already removed leaves nothing behind.
    pub(crate) fn remove_live_thread_by_identity(
        &self,
        slot: &SessionSlot,
        spawn_nonce: u64,
    ) -> Option<crate::threads::ThreadEntry> {
        let mut threads = self.live_threads.lock();
        for entries in threads.values_mut() {
            if let Some(idx) =
                entries.iter().position(|e| e.slot == *slot && e.spawn_nonce == spawn_nonce)
            {
                let removed = entries.remove(idx);
                self.clear_superseded_tombstones(slot, spawn_nonce);
                return Some(removed);
            }
        }
        self.clear_superseded_tombstones(slot, spawn_nonce);
        None
    }

    /// **Park a Slack batch only while the slot's live-thread entry still
    /// stands**, checked and inserted under the registry's lock. A close's
    /// teardown removes that entry under the same lock and expires the
    /// slot's bucket after it, so the park either lands before the removal -
    /// and the teardown's expiry reaches it - or it is refused here, where
    /// the caller hands the claim back to the sweep. Without the shared lock
    /// a delivery that looked the thread up before a close could park after
    /// the close's expiry, leaving a bucket nothing drains, its marks in
    /// flight and the sweep's cursor pinned (#3284, judge L3). A refused
    /// batch comes back for the release.
    pub(crate) fn park_slack_for_live_thread(
        &self,
        slot: &SessionSlot,
        batch: crate::parked::ParkedSlack,
    ) -> Option<crate::parked::ParkedSlack> {
        let threads = self.live_threads.lock();
        let present = threads.values().flatten().any(|entry| {
            entry.slot == *slot && !matches!(entry.status, forge_primitives::ThreadLiveness::Failed)
        });
        if !present {
            return Some(batch);
        }
        self.parked_by_slot.lock().entry(slot.clone()).or_default().slack.push(batch);
        None
    }

    /// Drain every thread entry for `project_key` and return them in
    /// insertion order. The drain is a close, so each drained spawn's
    /// tombstone record is retired in the same `live_threads` critical
    /// section that removes its entry - a later occupant of the slot has
    /// its own identity and its record is left alone.
    pub fn drain_live_threads(&self, project_key: &ProjectKey) -> Vec<crate::threads::ThreadEntry> {
        let mut threads = self.live_threads.lock();
        let drained = threads.remove(project_key).unwrap_or_default();
        let mut recorded = self.superseded_tombstones.lock();
        for entry in &drained {
            recorded.remove(&(entry.slot.clone(), entry.spawn_nonce));
        }
        drained
    }

    /// Locate `(project_key, label, is_git_repo_at_spawn, needs_tag,
    /// cwd)` for any thread matching `session_key` across every
    /// project's `live_threads`. Used by the Connected handler in
    /// `SessionTask::translate_event` to decide whether a just-
    /// connected session is a thread (and what tag to write).
    /// `is_git_repo_at_spawn` lets the tag-write path route to the
    /// worktree-derived JSONL via `thread_tag_dir` in
    /// `crate::threads`, and `needs_tag` says whether that
    /// write has ever landed - the rollback reads it to tell a thread
    /// that never established itself from one that is simply re-tagging.
    /// `cwd` is the tree the spawn resolved, which every composed
    /// directory reads instead of the project's path.
    /// `None` when the session is an orchestrator (or not a thread at all).
    pub fn thread_lookup_for_session(
        &self,
        session_key: &SessionSlot,
    ) -> Option<(ProjectKey, String, bool, bool, Option<std::path::PathBuf>)> {
        self.thread_lookup_with_nonce(session_key).map(
            |(project_key, label, is_git, needs_tag, cwd, _spawn_nonce)| {
                (project_key, label, is_git, needs_tag, cwd)
            },
        )
    }

    /// [`Self::thread_lookup_for_session`] plus the matched entry's stable
    /// spawn identity, which the connect-time tag task carries so its
    /// rollback and transition stay bound to the spawn that admitted the
    /// entry even if the session id is rewritten.
    fn thread_lookup_with_nonce(
        &self,
        session_key: &SessionSlot,
    ) -> Option<(ProjectKey, String, bool, bool, Option<std::path::PathBuf>, u64)> {
        let threads = self.live_threads.lock();
        for (project_key, entries) in threads.iter() {
            if let Some(entry) = entries.iter().find(|e| e.slot == *session_key) {
                return Some((
                    project_key.clone(),
                    entry.label.clone(),
                    entry.is_git_repo_at_spawn,
                    entry.needs_tag,
                    entry.cwd.clone(),
                    entry.spawn_nonce,
                ));
            }
        }
        None
    }

    /// The tree a live thread runs in when that is NOT its project's own
    /// directory: the root its spawn resolved. `None` for an orchestrator, for a
    /// thread in its project's directory, and for a thread this cannot
    /// place - so a caller that gets one has a tree to name.
    pub fn thread_tree_for_session(&self, session_key: &SessionSlot) -> Option<std::path::PathBuf> {
        let (project_key, _label, _is_git, _needs_tag, cwd) =
            self.thread_lookup_for_session(session_key)?;
        let root = self.live_thread_root(&project_key, cwd.as_deref())?;
        let project = self.project_root_for_key(&project_key)?;
        // Both sides resolve before they compare: a recorded root is
        // canonical, while a declared path may reach the same directory
        // through an alias.
        let same = match (std::fs::canonicalize(&root), std::fs::canonicalize(&project)) {
            (Ok(root), Ok(project)) => root == project,
            _ => root == project,
        };
        (!same).then_some(root)
    }

    /// What a thread's composed worktree path collides with, when it does:
    /// a declared project's own checkout, or the worktree of a thread
    /// under another project with the same label.
    ///
    /// The base is repository-global (#2460), so two projects of one
    /// repository - the main checkout and a linked worktree of it, or two
    /// linked worktrees - compose the same `<main>/.claude/worktrees/
    /// <label>` and the same `worktree-<label>` branch for one label. The
    /// one-live-thread guard is per project, so without this the second
    /// spawn would run in the first thread's tree and a despawn would
    /// remove it; a label naming a checkout parked under `.claude/worktrees`
    /// would do the same to that project. A crashed thread's row still
    /// claims its path until the row is closed - refusing is the safe
    /// direction - and a durable row claims it even with no in-memory
    /// entry (after a restart, before that project's orchestrator connects).
    /// Callers refuse rather than reuse or remove. A separate forge
    /// process is not visible here.
    pub(crate) fn worktree_collision(
        &self,
        path: &std::path::Path,
        own: &ProjectKey,
        own_label: &str,
        own_op: WorktreeOp,
    ) -> Option<WorktreeRefusal> {
        let composed = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(reason) = self.claim_conflict(&composed, own, own_label, own_op) {
            return Some(reason);
        }
        for view in self.list_projects() {
            let declared = std::fs::canonicalize(&view.path).unwrap_or_else(|_| view.path.clone());
            if declared == composed {
                return Some(WorktreeRefusal::permanent(format!(
                    "'{}' is the checkout of project '{}'; a thread cannot run in, or be \
                     removed from, a project's own tree",
                    path.display(),
                    view.name
                )));
            }
        }
        // Snapshot the other projects' threads before composing: the tag
        // dir resolves a git root, and no subprocess runs under the
        // registry lock.
        let others: Vec<(ProjectKey, String, bool, Option<std::path::PathBuf>)> = {
            let threads = self.live_threads.lock();
            threads
                .iter()
                .filter(|(key, _)| *key != own)
                .flat_map(|(key, entries)| {
                    // Every state counts: a crashed thread's row still
                    // claims its path until the row is closed.
                    entries.iter().map(|entry| {
                        (
                            key.clone(),
                            entry.label.clone(),
                            entry.is_git_repo_at_spawn,
                            entry.cwd.clone(),
                        )
                    })
                })
                .collect()
        };
        for (key, label, is_git, cwd) in others {
            let Some(root) = self.live_thread_root(&key, cwd.as_deref()) else {
                continue;
            };
            let other = crate::threads::thread_tag_dir(&root, &label, is_git);
            let other = std::fs::canonicalize(&other).unwrap_or(other);
            if other == composed {
                let project = self
                    .project_identity_for_key(&key)
                    .map_or_else(|| key.as_str().to_owned(), |(_, name)| name);
                return Some(WorktreeRefusal::permanent(format!(
                    "the thread '{label}' of project '{project}' already holds '{}'",
                    path.display()
                )));
            }
        }
        // A thread with a durable row but no in-memory entry - after a
        // restart, or under a project whose orchestrator has not connected yet -
        // still owns its tree on disk. The rows are the same any-state
        // rule: an old row claims the path until it is closed.
        for view in self.list_projects() {
            if view.key == *own {
                continue;
            }
            // A guard that cannot read the rows refuses: an unknown is not
            // a free path.
            let rows = match self.thread_rows_for_project_strict(&view.key) {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(
                        target: "forge_workspace::workspace",
                        event_name = "worktree_collision_rows_unreadable",
                        %error,
                        project = %view.name,
                        path = %path.display(),
                        "the project's thread rows could not be read, so the worktree path is \
                         refused rather than reused",
                    );
                    return Some(WorktreeRefusal::permanent(format!(
                        "could not read the thread rows of project '{}' ({error}), so '{}' \
                         cannot be known to be free",
                        view.name,
                        path.display()
                    )));
                }
            };
            for row in rows {
                if row.is_git_repo == Some(false) {
                    // A non-git thread's tree is its project root, never
                    // the composed worktree.
                    continue;
                }
                // A row from before the field existed still names the
                // path by base+label; refusing on that name is the safe
                // direction.
                let root =
                    row.cwd.as_deref().map_or_else(|| view.path.clone(), std::path::PathBuf::from);
                let other = crate::threads::thread_tag_dir(&root, &row.label, true);
                let other = std::fs::canonicalize(&other).unwrap_or(other);
                if other == composed {
                    return Some(WorktreeRefusal::permanent(format!(
                        "the thread '{}' of project '{}' already holds '{}'",
                        row.label,
                        view.name,
                        path.display()
                    )));
                }
            }
        }
        None
    }

    /// Claim the composed worktree path for this (project, label) while a
    /// spawn's ensure/insert or a despawn's removal acts on it.
    ///
    /// Re-entrant for the same owner: a resume's pre-ensure claim and the
    /// core handler's claim are one spawn. Refused when another project
    /// or label holds it, which is the repository-wide half of the
    /// one-live rule - the live registry is per project, and two projects
    /// of one repository compose the same path. A discard claim - a
    /// refused spawn's rollback removing the tree it minted - refuses
    /// every operation, the same owner and label included.
    pub(crate) fn claim_worktree(
        &self,
        path: &std::path::Path,
        project_key: &ProjectKey,
        label: &str,
        op: WorktreeOp,
    ) -> Result<WorktreeClaimGuard, WorktreeRefusal> {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        {
            let mut claims = self.worktree_claims.lock();
            match claims.get_mut(&path) {
                Some(claim)
                    if claim.project_key == *project_key
                        && claim.label == label
                        && claim.op == op =>
                {
                    claim.count += 1;
                }
                Some(claim) => {
                    return Err(self.claim_message(claim, &path));
                }
                None => {
                    claims.insert(
                        path.clone(),
                        WorktreeClaim {
                            project_key: project_key.clone(),
                            label: label.to_owned(),
                            op,
                            count: 1,
                        },
                    );
                }
            }
        }
        Ok(WorktreeClaimGuard { claims: Arc::clone(&self.worktree_claims), path })
    }

    /// Turn the caller's spawn claim into the discard claim, under the
    /// claims lock. The exclusion is the Discard claim state itself - the
    /// mutex is not held across the removal - so `claim_worktree` refuses
    /// a re-entrant spawn of the same owner and label until the guard
    /// drops. Answers `false` when the caller holds no claim or does not
    /// hold it alone - another in-flight claim of the same owner and
    /// label, or a claim of another owner or operation - and the path is
    /// therefore not the caller's to discard.
    pub(crate) fn begin_worktree_discard(
        &self,
        claim: Option<&WorktreeClaimGuard>,
        own: &ProjectKey,
        own_label: &str,
    ) -> bool {
        let Some(guard) = claim else { return false };
        let mut claims = self.worktree_claims.lock();
        let Some(entry) = claims.get_mut(&guard.path) else { return false };
        if entry.project_key != *own
            || entry.label != own_label
            || entry.op != WorktreeOp::Spawn
            || entry.count != 1
        {
            return false;
        }
        entry.op = WorktreeOp::Discard;
        true
    }

    /// What a composed path is claimed by, when a seat other than
    /// `own`/`own_label` on the SAME operation holds it. A different
    /// operation on the same owner and label is a conflict: a despawn must
    /// not enter a resume's claim.
    fn claim_conflict(
        &self,
        composed: &std::path::Path,
        own: &ProjectKey,
        own_label: &str,
        own_op: WorktreeOp,
    ) -> Option<WorktreeRefusal> {
        let claims = self.worktree_claims.lock();
        let claim = claims.get(composed)?;
        if claim.project_key == *own && claim.label == own_label && claim.op == own_op {
            return None;
        }
        Some(self.claim_message(claim, composed))
    }

    fn claim_message(&self, claim: &WorktreeClaim, path: &std::path::Path) -> WorktreeRefusal {
        let project = self
            .project_identity_for_key(&claim.project_key)
            .map_or_else(|| claim.project_key.as_str().to_owned(), |(_, name)| name);
        match claim.op {
            WorktreeOp::Spawn => WorktreeRefusal::permanent(format!(
                "the worktree '{}' is in use by the thread '{}' of project '{project}'",
                path.display(),
                claim.label
            )),
            WorktreeOp::Despawn => WorktreeRefusal::permanent(format!(
                "the thread '{}' of project '{project}' is still cleaning up the worktree '{}'",
                claim.label,
                path.display()
            )),
            WorktreeOp::Discard => WorktreeRefusal::transient(format!(
                "the worktree '{}' is being removed after a refused spawn of the thread '{}' of \
                 project '{project}'; retry once the rollback finishes",
                path.display(),
                claim.label
            )),
        }
    }

    /// What a composed path is held by, when it is held by anything other
    /// than a spawn of `own`/`own_label` or the caller's own discard
    /// claim: a re-entrant same-owner same-label spawn claim (two claims
    /// in flight, count > 1), an in-flight claim of another owner or
    /// operation, or a live seat of ANY project (a same-project winner of
    /// a spawn race included). Used by a rollback deciding whether a tree
    /// it minted is still its own.
    pub(crate) fn worktree_held_elsewhere(
        &self,
        path: &std::path::Path,
        own: &ProjectKey,
        own_label: &str,
    ) -> Option<String> {
        let composed = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        {
            let claims = self.worktree_claims.lock();
            if let Some(claim) = claims.get(&composed) {
                let ours = claim.project_key == *own && claim.label == own_label;
                if ours && claim.op == WorktreeOp::Discard && claim.count == 1 {
                    // The caller's own rollback claim, taken before the
                    // decision: not held elsewhere.
                } else if ours && claim.op == WorktreeOp::Spawn {
                    if claim.count > 1 {
                        return Some(format!(
                            "the worktree '{}' is in use by another spawn of the thread \
                             '{own_label}'",
                            path.display()
                        ));
                    }
                    // The caller's own single spawn claim.
                } else {
                    return Some(self.claim_message(claim, path).to_string());
                }
            }
        }
        let seats: Vec<(ProjectKey, String, bool, Option<std::path::PathBuf>)> = {
            let threads = self.live_threads.lock();
            threads
                .iter()
                .flat_map(|(key, entries)| {
                    entries
                        .iter()
                        .filter(|entry| entry.is_live())
                        .map(|entry| {
                            (
                                key.clone(),
                                entry.label.clone(),
                                entry.is_git_repo_at_spawn,
                                entry.cwd.clone(),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        for (key, label, is_git, cwd) in seats {
            let Some(root) = self.live_thread_root(&key, cwd.as_deref()) else {
                continue;
            };
            let other = crate::threads::thread_tag_dir(&root, &label, is_git);
            let other = std::fs::canonicalize(&other).unwrap_or(other);
            if other == composed {
                let project = self
                    .project_identity_for_key(&key)
                    .map_or_else(|| key.as_str().to_owned(), |(_, name)| name);
                return Some(format!(
                    "the worktree '{}' is in use by the thread '{label}' of project '{project}'",
                    path.display()
                ));
            }
        }
        None
    }

    /// The tree a live thread's directory composes against: the one its
    /// spawn resolved, or the project's own `forge.toml` path when the
    /// spawn stated none. `None` when the session is not a live thread,
    /// or its project is no longer loaded.
    fn live_thread_root(
        &self,
        project_key: &ProjectKey,
        cwd: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        match cwd {
            Some(root) => Some(root.to_path_buf()),
            None => self.project_root_for_key(project_key),
        }
    }

    /// The working directory forge holds for `session_key`. Two
    /// sources, in order:
    /// 1. The sessions catalog (`session_cwd_for`). Orchestrators only: the
    ///    boot scan hides thread-tagged sessions and the Connected
    ///    handler skips the catalog mirror for threads, so a thread
    ///    never has a row to read.
    /// 2. The thread registry (`live_threads` via
    ///    `thread_lookup_for_session`), composed by `thread_tag_dir`
    ///    against the tree the thread's spawn resolved - its own root
    ///    when it has one, the project's `forge.toml` path otherwise -
    ///    the worktree for a git thread, that root itself otherwise.
    ///    This is the authoritative source for every thread.
    ///
    /// `None` leaves the caller to decide what an unknown cwd means:
    /// `resume_cwd_for_slot` hands claude an empty cwd, while the
    /// review MCP reports `SessionCwdUnknown` to the caller.
    pub fn cwd_for_session(&self, session_key: &SessionSlot) -> Option<String> {
        if let Some(cwd) = self.session_cwd_for(session_key) {
            return Some(cwd);
        }
        self.thread_composed_cwd(session_key, None)
    }

    /// The working directory a thread's registry entry composes, resolving a
    /// missing spawn root through `config` when the caller already holds a
    /// snapshot and the live config otherwise. `None` when the slot has no
    /// registry entry, or when its project key resolves to no loaded project
    /// (the drift [`Self::cwd_for_session`] warns about).
    fn thread_composed_cwd(
        &self,
        session_key: &SessionSlot,
        config: Option<&LoadedConfig>,
    ) -> Option<String> {
        let (project_key, label, is_git, _, cwd) = self.thread_lookup_for_session(session_key)?;
        let root = cwd.or_else(|| match config {
            Some(config) => {
                self.project_for_key_in(config, &project_key).map(|project| project.path)
            }
            None => self.project_root_for_key(&project_key),
        });
        let Some(root) = root else {
            // Unreachable while `forge.toml` and `live_threads` agree,
            // so treat a firing as drift rather than a normal miss.
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "session_cwd_registry_contradiction",
                slot = %session_key.display(),
                project_key = project_key.as_str(),
                thread_label = %label,
                "thread registry resolves this session but no loaded project matches its \
                 project_key, so no cwd can be composed",
            );
            return None;
        };
        Some(crate::threads::thread_tag_dir(&root, &label, is_git).to_string_lossy().into_owned())
    }

    /// The documents root remembered for `session_key` from its launch
    /// stamp, if any.
    pub(crate) fn remembered_documents_root(&self, session_key: &SessionSlot) -> Option<PathBuf> {
        self.session_documents_roots.lock().get(session_key).and_then(|entry| entry.root.clone())
    }

    /// Remember the documents root stamped into `slot`'s launch settings,
    /// returning the write's receipt. `None` clears any earlier entry, so a
    /// stale stamp cannot outlive the settings it was taken from (a relative
    /// config dir derives no root). Each write takes a fresh attempt token so
    /// a rollback can only undo its own write.
    pub(crate) fn remember_documents_root(
        &self,
        slot: &SessionSlot,
        documents_root: Option<&str>,
    ) -> DocumentsRootWrite {
        let mut roots = self.session_documents_roots.lock();
        let prior = roots.get(slot).cloned();
        let attempt =
            NEXT_DOCUMENTS_ROOT_ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        roots.insert(
            slot.clone(),
            RememberedDocumentsRoot { root: documents_root.map(PathBuf::from), attempt },
        );
        DocumentsRootWrite { slot: slot.clone(), attempt, prior }
    }

    /// Undo one remembered documents root write whose launch did not commit:
    /// restore the entry it replaced (or remove the entry when there was
    /// none) only while the slot still holds that write's attempt token, so a
    /// later committed write is never clobbered.
    pub(crate) fn rollback_documents_root(&self, write: DocumentsRootWrite) {
        let mut roots = self.session_documents_roots.lock();
        if roots.get(&write.slot).is_none_or(|entry| entry.attempt != write.attempt) {
            return;
        }
        match write.prior {
            Some(prior) => {
                roots.insert(write.slot, prior);
            }
            None => {
                roots.remove(&write.slot);
            }
        }
    }

    /// Drop the documents root remembered for `slot` when its seat is
    /// released or torn down.
    fn forget_documents_root(&self, slot: &SessionSlot) {
        self.session_documents_roots.lock().remove(slot);
    }

    /// The seat's documents root: the root remembered from its launch stamp
    /// when present, else the project's live derived root keyed the way its
    /// transcripts and memory are keyed. `None` for a slot naming no loaded
    /// project and holding no remembered root, or when the config dir is
    /// relative so the derived path is not absolute (treated as absent,
    /// matching the read and every stamp).
    pub fn documents_root_for_session(&self, session_key: &SessionSlot) -> Option<PathBuf> {
        if let Some(root) = self.remembered_documents_root(session_key) {
            return Some(root);
        }
        let project = self.project_for_slot(session_key)?;
        self.derived_documents_root_for(&project)
    }

    /// The derived documents root for `project`: keyed on the live catalog
    /// key resolved from the project's path, so a dangling symlink target
    /// that appeared after load lands under the same key the transcripts and
    /// catalog use (a `..` remainder is resolved lexically at load and
    /// already matches). Resolves the live key and touches the filesystem
    /// (canonicalizes the longest existing ancestor) on every call. Launch
    /// stamps and unstamped seats compute it live; a stamped seat reads the
    /// root remembered from its launch instead. `None` when the joined path
    /// is not absolute (a relative config dir), which every caller treats as
    /// an absent directory.
    fn derived_documents_root_for(&self, project: &LoadedProject) -> Option<PathBuf> {
        let root = forge_sdk::projects_dir_for(self.config_dir())
            .join(Self::live_catalog_key_for(project))
            .join("documents");
        root.is_absolute().then_some(root)
    }

    /// A launch's stamped documents root, taken from a settled project
    /// snapshot: the live derived root, resolved once at stamp time and
    /// remembered for the seat by the caller so later document reads admit
    /// the root the session prompt named even if a dangling symlink target
    /// appears mid-session. `None` when the project names none or the
    /// derived root is not absolute, so neither a launch setting nor the
    /// prompt carries a relative path.
    fn launch_documents_root_for(&self, project: Option<&LoadedProject>) -> Option<String> {
        project
            .and_then(|project| self.derived_documents_root_for(project))
            .map(|root| root.to_string_lossy().into_owned())
    }

    /// One seat's document resolution; see [`DocumentAccess`]. The cwd and
    /// the project's configured `document_roots` come from one config
    /// snapshot, so a reload cannot pair one generation's cwd with another's
    /// configured roots. The seat's documents root is the root remembered
    /// from the seat's launch stamp when present, so it matches the directory
    /// the session prompt named even when a dangling symlink target appears
    /// mid-session and moves the live derived root; an unstamped seat (or
    /// test) falls back to the live derived root from this snapshot.
    pub fn document_access_for_session(&self, session_key: &SessionSlot) -> DocumentAccess {
        let config = self.config_arc();
        let project = self.project_for_slot_in(&config, session_key);
        let document_roots =
            project.as_ref().map_or_else(Vec::new, |project| project.document_roots.clone());
        let documents_root = self.remembered_documents_root(session_key).or_else(|| {
            project.as_ref().and_then(|project| self.derived_documents_root_for(project))
        });
        let cwd = if session_key.is_orchestrator() {
            project.as_ref().map(|project| project.path.clone())
        } else {
            self.thread_composed_cwd(session_key, Some(&config)).map(PathBuf::from)
        };
        DocumentAccess { cwd, document_roots, documents_root }
    }

    /// The document roots the seat resolves against: its project's
    /// configured `document_roots` entries, `~`-expanded and absolute at load
    /// (the loader refuses a relative entry), plus the seat's documents root:
    /// the remembered launch root when present, else the live derived root,
    /// when it is absolute and not already listed. Non-absolute entries are
    /// filtered out so a hand-built [`DocumentAccess`] matches the read's
    /// admission rule; the list is empty only when the slot names no loaded
    /// project and holds no remembered root, or when the project declares no
    /// roots, has no remembered root, and the config dir is relative so the
    /// derived root is not absolute.
    pub fn document_roots_for_session(&self, session_key: &SessionSlot) -> Vec<PathBuf> {
        self.document_access_for_session(session_key).admitted_roots()
    }

    /// The cwd to pass `claude --resume` for the session at
    /// `session_key`: [`Self::cwd_for_session`], or an empty string
    /// when forge holds none (pass through and let the bridge surface
    /// ConnectionFailed - the session can't be resumed cleanly anyway).
    ///
    /// `claude --resume` does NOT receive a `--worktree` flag (see
    /// `SessionLaunchSettings::extra_args` in
    /// `forge-agent/src/client.rs` - orchestrator/resume paths leave
    /// extra_args empty), so the subprocess cwd is the ONLY signal
    /// claude uses to derive the JSONL location. Handing a git
    /// thread just its project root makes claude look under the
    /// project's sanitised dir, miss the thread JSONL (which lives
    /// under the worktree's sanitised dir), and exit with "No
    /// conversation found with session ID:" (#245 Layer B).
    #[cfg(test)]
    pub(crate) fn resume_cwd_for_slot(&self, session_key: &SessionSlot) -> String {
        self.cwd_for_session(session_key).unwrap_or_else(|| {
            tracing::warn!(
                target: "forge_workspace::workspace",
                slot = %session_key.display(),
                "resume_cwd_for_slot: no catalog cwd and no live thread entry; \
                 passing empty cwd to claude (resume will fail with ConnectionFailed)",
            );
            String::new()
        })
    }

    /// The spawn's resume cwd over its settled snapshot: the test-only
    /// `resume_cwd_for_slot` delegates here, so an orchestrator resumes at
    /// the settled project's own path, and a thread composes its tree
    /// against the same config generation, with the same warn and empty
    /// fallback when no tree resolves.
    fn resume_cwd_for_slot_in(
        &self,
        session_key: &SessionSlot,
        project: &LoadedProject,
        config: &LoadedConfig,
    ) -> String {
        let cwd = if session_key.is_orchestrator() {
            Some(project.path.to_string_lossy().into_owned())
        } else {
            self.thread_composed_cwd(session_key, Some(config))
        };
        cwd.unwrap_or_else(|| {
            tracing::warn!(
                target: "forge_workspace::workspace",
                slot = %session_key.display(),
                "resume_cwd_for_slot: no catalog cwd and no live thread entry; \
                 passing empty cwd to claude (resume will fail with ConnectionFailed)",
            );
            String::new()
        })
    }

    /// Look up a project root path by its `ProjectKey`. Searches
    /// the test overlay first (under `cfg(test)` / `feature =
    /// "testing"`), then `config.projects`. Returns `None` when no
    /// loaded project's cached catalog key matches the given key.
    ///
    /// Used by [`Self::git_scan_cwd_for_session`] and the test-only
    /// `resume_cwd_for_slot` to derive the project root
    /// from a thread's project_key without depending on the thread's
    /// `cwd_raw` value (which carries the project root for fresh
    /// spawns and the worktree path for resumed sessions - the two
    /// cases would otherwise need different composition logic).
    pub(crate) fn project_root_for_key(&self, target: &ProjectKey) -> Option<std::path::PathBuf> {
        self.project_for_key(target).map(|p| p.path)
    }

    /// The registry key for a project, resolved from its `forge.toml`
    /// name's cached catalog key. `None` when the config no longer names
    /// it.
    pub(crate) fn project_key_for_name(&self, name: &str) -> Option<ProjectKey> {
        let project = self.find_project_view_by_name(name)?;
        Some(ProjectKey::new(project.project_key))
    }

    /// The project whose cached catalog key matches `target`. Consults the
    /// test overlay, like every other project lookup - a resolution
    /// that saw only `config.projects` would return `None` for a seeded
    /// project and make an absence assertion pass vacuously.
    pub(crate) fn project_for_key(&self, target: &ProjectKey) -> Option<LoadedProject> {
        let config = self.config_arc();
        self.project_for_key_in(&config, target)
    }

    /// [`Self::project_for_key`] over a caller's config snapshot, so a caller
    /// resolving several facts from one generation reads the config once.
    /// Matches each project's cached `project_key` - a pure compare that
    /// touches no filesystem, safe on async paths.
    fn project_for_key_in(
        &self,
        config: &LoadedConfig,
        target: &ProjectKey,
    ) -> Option<LoadedProject> {
        #[cfg(any(test, feature = "testing"))]
        {
            if let Some(project) = self
                .test_extra_projects
                .lock()
                .iter()
                .find(|p| p.project_key == target.as_str())
                .cloned()
            {
                return Some(project);
            }
        }
        // `None` when two projects share the key rather than the first
        // match: the key sanitises away punctuation and resolves
        // symlinks, so one repo declared under two org scopes collides.
        // Picking either would hand one project's env to the other's
        // sessions; no project env is the failure that cannot leak.
        let mut matches = config.projects.iter().filter(|p| p.project_key == target.as_str());
        let first = matches.next()?;
        if matches.next().is_some() {
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "project_key_ambiguous",
                project_key = target.as_str(),
                "two projects resolve to this session-storage key, so neither project's \
                 settings are applied - give them distinct paths, or merge the entries if they \
                 are the same directory declared twice",
            );
            return None;
        }
        Some(first.clone())
    }

    /// Resolve the cwd a git-diff scan should run against for the
    /// session at `session_key`. Threads spawned in a git tree run
    /// inside claude's `--worktree <label>` fork at
    /// `<base>/.claude/worktrees/<label>/` (`base` the canonical root of
    /// the tree the thread's spawn resolved - its own when it has one, the
    /// project's `forge.toml` path otherwise), and the thread's `cwd_raw`
    /// carries different values depending on lifecycle:
    /// - fresh spawn -> `cwd_raw = <root>` (the value claude
    ///   sends in `AgentEvent::Connected.cwd` before it chdirs into
    ///   the worktree),
    /// - resumed session -> `cwd_raw = <base>/.claude/worktrees/<label>`
    ///   (claude chdirs before writing the first catalog row, so the
    ///   resume path reads the worktree path back as `cwd`).
    ///
    /// Anchor the composition on the thread's own tree (via
    /// [`Self::thread_lookup_for_session`] + the internal
    /// `live_thread_root` lookup) rather than `cwd_raw` so both
    /// lifecycle states resolve to the same final path. For non-
    /// thread sessions (project orchestrators), non-git threads, or threads
    /// whose root can't be resolved, returns `cwd_raw` unchanged.
    pub fn git_scan_cwd_for_session(
        &self,
        session_key: &SessionSlot,
        cwd_raw: &std::path::Path,
    ) -> std::path::PathBuf {
        let Some((project_key, label, is_git_repo_at_spawn, _, cwd)) =
            self.thread_lookup_for_session(session_key)
        else {
            // Trace-level so a real lookup-miss (race during
            // thread spawn, orchestrator-session call) leaves a grep-able
            // trail without flooding normal logs. The orchestrator-session
            // case is the common path and intentionally not
            // promoted higher.
            tracing::trace!(
                target: "forge_workspace::git_scan",
                slot = %session_key.display(),
                "no thread lookup; using cwd_raw unchanged"
            );
            return cwd_raw.to_path_buf();
        };
        if !is_git_repo_at_spawn {
            // Non-git threads don't fork into a worktree; they run
            // in their tree itself, so `cwd_raw` is already
            // the correct scan target.
            return cwd_raw.to_path_buf();
        }
        let Some(root) = self.live_thread_root(&project_key, cwd.as_deref()) else {
            // Root lookup miss is structurally unusual (a thread
            // entry exists but its project_key doesn't resolve to a
            // loaded project) - log so a regression on the
            // forge.toml refresh path is visible, then fall back to
            // cwd_raw rather than synthesise a wrong path.
            tracing::warn!(
                target: "forge_workspace::git_scan",
                slot = %session_key.display(),
                project_key = project_key.as_str(),
                "thread entry present but its tree could not be resolved; falling back to cwd_raw"
            );
            return cwd_raw.to_path_buf();
        };
        crate::threads::thread_tag_dir(&root, &label, true)
    }

    /// Handle an async thread-spawn failure. Two paths, branching
    /// on the classifier outcome (#245 Layer C):
    ///
    /// - **Worktree-creation failure** (the thread never actually
    ///   started because git worktree setup failed): roll back the
    ///   `ThreadEntry` (the thread doesn't exist; the user-visible
    ///   signal is a typed notice routed to the orchestrator's chat) and
    ///   emit `ThreadStatusChanged { Removed }`. Mirrors the sync
    ///   rollback in `handle_spawn_thread`.
    /// - **Any other failure** (resume against missing JSONL,
    ///   generic dispatch error, claude subprocess exit, etc.):
    ///   keep the `ThreadEntry` and transition it to
    ///   [`ThreadLiveness::Failed`](forge_primitives::ThreadLiveness::Failed)
    ///   with the first line of the message as the diagnostic. The Projects
    ///   pane renders the thread as a red `✕` with a DIM sub-row carrying the
    ///   diagnostic, so a stuck-Spawning-forever case becomes visible instead
    ///   of silently disappearing.
    ///
    /// The classifier uses `is_git_repo_at_spawn` + substring match
    /// against the bridge-wrapped message; see
    /// [`classify_thread_spawn_failure`] for the routing rules and
    /// the bridge-prefix contract.
    ///
    /// Returns `true` when the caller IS a thread (so it knows the
    /// failure was consumed here - the existing `ConnectionFailed`
    /// emission still fires for the view side). `false` for orchestrator
    /// sessions or any other non-thread, in which case the caller's
    /// existing behaviour proceeds unchanged.
    ///
    /// [`classify_thread_spawn_failure`]: crate::mcp::threads::facade::classify_thread_spawn_failure
    pub(crate) fn handle_async_thread_spawn_failure(
        self: &Arc<Self>,
        session_key: &SessionSlot,
        message: &str,
        kind: forge_agent::client::SpawnFailureKind,
    ) -> bool {
        // Look up the thread entry WITHOUT removing it yet - the
        // worktree-failure path still removes (rollback semantics
        // for "thread never existed"); the general-failure path
        // transitions to Failed so the user sees what happened.
        //
        // A failed spawn reports the key it ran under, which is the one
        // its entry holds: every thread spawn, fresh or resumed, hands
        // both the same string.
        let Some((project_key, entry)) = ({
            let threads = self.live_threads.lock();
            threads.iter().find_map(|(project_key, entries)| {
                entries
                    .iter()
                    .find(|e| e.slot == *session_key)
                    .map(|entry| (project_key.clone(), entry.clone()))
            })
        }) else {
            return false;
        };
        // A payload parked for this thread's label has no session left to
        // drain it, so its bucket goes with the spawn.
        self.expire_parked_for_slot(
            &entry.slot,
            crate::peers::PeerFailureReason::TargetConnectionFailed,
        );
        // Classify against the entry's recorded is_git_repo_at_spawn
        // flag - same heuristic the sync agents__spawn path uses.
        let classified = crate::mcp::threads::facade::classify_thread_spawn_failure(
            message,
            entry.is_git_repo_at_spawn,
            kind,
        );
        if let crate::mcp::threads::facade::ThreadSpawnError::WorktreeCreationFailed { reason } =
            &classified
        {
            // Worktree-creation failure: roll back the thread entry
            // (the thread never existed; the user-visible signal is
            // the typed notice routed to the orchestrator, not the thread row).
            // The rollback removes this spawn's exact entry and restores the
            // `Failed` tombstone it superseded in one critical section, so
            // the registry reads as it did before the spawn.
            self.roll_back_spawn(
                &project_key,
                &entry.label,
                &entry.slot,
                entry.spawn_nonce,
                Vec::new(),
            );
            // The failure record goes with the row this arm deletes, or the
            // slot reads Failed with nothing left to clear it.
            self.clear_spawn_failure(session_key);
            // Same release the tag-rollback arm runs: without it the
            // pool entry + command sender + domain handle + SessionTask
            // leak per failed fresh spawn, unbounded across retries.
            self.release_session(session_key);
            // A dynamic thread persisted its row on the optimistic spawn
            // reply, before this async failure. A worktree-creation
            // failure is a hard removal (the thread never started), so
            // delete the row too - otherwise it zombie-re-spawns every
            // restart despite a visibly-failed spawn. The
            // transition-to-Failed path below
            // deliberately keeps the row: a Failed-but-visible thread
            // wasn't despawned, so it should re-spawn to recover or
            // re-fail visibly.
            let _ = self.delete_thread_row(&project_key, &entry.label);
            // Notice goes to the orchestrator session that spawned this
            // thread. Use the workspace's update channel + a fresh
            // Command::Prompt so the orchestrator's claude subprocess sees
            // the envelope as a user turn and the view render path
            // picks up the bracketed prefix via crate::envelope::detect_inbound.
            let orchestrator_slot = entry.spawned_by.clone();
            let pool_has_orchestrator = self.pool.lock().contains_key(&orchestrator_slot);
            if pool_has_orchestrator {
                let wrapped = WrappedPrompt {
                    id: MessageId::mint(),
                    kind: WrappedKind::ThreadSpawnFailedNotice,
                    sender_name: entry.label.clone(),
                    sender_org: String::new(),
                    body: reason.clone(),
                };
                let uuid = forge_sdk::request_id::next_prompt_id();
                if let Err(err) = self.dispatch_workspace_prompt_under(
                    &orchestrator_slot,
                    wrapped.to_prose(),
                    PromptSource::Peer,
                    &uuid,
                ) {
                    tracing::warn!(
                        target: "forge_workspace::thread_async_failure",
                        project = %project_key.as_str(),
                        label = %entry.label,
                        error = ?err,
                        "ThreadSpawnFailedNotice dispatch to orchestrator failed",
                    );
                }
                // The typed update goes out beside the dispatch: the row is
                // the session task's, drawn at the CLI's `started`, and this
                // carries the notice's typed fields. A dispatch that never
                // reaches the task still draws the words, from the row
                // `send_never_routed_row` forges.
                crate::spawn::push_peer_user_turn_into_chat(
                    self,
                    &orchestrator_slot,
                    &wrapped,
                    &uuid,
                );
            } else {
                tracing::warn!(
                    target: "forge_workspace::thread_async_failure",
                    project = %project_key.as_str(),
                    label = %entry.label,
                    slot = %orchestrator_slot.display(),
                    "thread spawn failed but orchestrator session is gone; dropping notice",
                );
            }
            // Emit ThreadStatusChanged::Removed - parity with the
            // sync rollback in handle_spawn_thread.
            let _ = self.update_tx.send(SessionUpdate::ThreadStatusChanged {
                project_key,
                action: crate::protocol::ThreadStatusAction::Removed,
                status: entry.to_status(),
            });
        } else {
            // Non-worktree failure (resume not found, generic
            // ConnectionFailed, etc.): transition to Failed via
            // Layer A's machinery. The thread entry stays visible
            // in `live_threads` + the Projects pane renders it as
            // `✕` with the captured message as the diagnostic
            // sub-row. Without this, the thread would vanish (as
            // it did pre-#245) and the user would be left wondering
            // why a team thread disappeared mid-flight.
            let diagnostic = message.lines().next().map(str::to_owned);
            transition_thread_to_failed(
                self,
                &project_key,
                &entry.slot,
                entry.spawn_nonce,
                diagnostic,
            );
        }
        true
    }

    /// Mark a git threadFailed and release its session when the worktree its
    /// connect is about to run in is gone or unusable. Answers whether it
    /// did, so the first-connect branch can stop before it kicks the thread,
    /// announces it live or hands it parked prompts (#1593).
    ///
    /// The path composes from the row's own root, never the connect cwd: a
    /// resumed thread connects with its worktree as cwd, and composing from
    /// that doubled the path in the reason.
    pub(crate) fn fail_thread_without_worktree(self: &Arc<Self>, slot: &SessionSlot) -> bool {
        let Some((project_key, label, is_git, _, root, spawn_nonce)) =
            self.thread_lookup_with_nonce(slot)
        else {
            return false;
        };
        if !is_git {
            return false;
        }
        let Some(root) = self.live_thread_root(&project_key, root.as_deref()) else {
            return false;
        };
        let path = crate::threads::thread_tag_dir(&root, &label, true);
        let Some(reason) = forge_env::worktree::worktree_missing_reason(&path) else {
            return false;
        };
        tracing::warn!(
            target: "forge_workspace::workspace",
            event_name = "thread_worktree_gone_at_connect",
            slot = %slot.display(),
            label = %label,
            worktree = %path.display(),
            "the thread's worktree is not usable at connect; the thread is marked failed",
        );
        transition_thread_to_failed(self, &project_key, slot, spawn_nonce, Some(reason));
        // A Failed row means nothing is running: every other Failed
        // transition releases the session, and a pooled handle here would let
        // a later re-spawn fast-path a child under an id the row no longer
        // means.
        self.release_session(slot);
        true
    }

    /// Tag a thread session's JSONL with `forge:thread:<label>` and
    /// transition its `ThreadEntry` from `Spawning` to `Running`.
    /// Called from `SessionTask::translate_event` on the thread's first
    /// `Connected`.
    ///
    /// `cwd` is the tree the thread runs in (the `directory`
    /// discriminator `tag_session` uses to find the right `.jsonl` when
    /// CONFIG_DIR hosts multiple project directories).
    ///
    /// The tag-write races against claude CLI's first JSONL write. For
    /// threads spawned with an `initial_prompt`, the file lands within
    /// ~100 ms-2 s of `Connected`, so a 30 x 100 ms retry loop reliably
    /// catches it. For idle-spawned threads (no prompt) claude doesn't
    /// create the JSONL at all until the first user turn arrives later,
    /// so the retry will exhaust with `Io(NotFound)`. That's NOT a
    /// rollback condition - we keep the thread live (it's fully
    /// functional from `live_threads`), transition to `Running`, mark
    /// the entry `needs_tag = true`, and emit `StatusChanged`. The
    /// opportunistic retry on first `DeliverThreadPrompt`
    /// (see `spawn::handle_deliver_thread_prompt`) catches it once
    /// claude is processing the turn.
    ///
    /// Other errors (permission denied, disk full, invalid UUID) still
    /// indicate the thread can't be properly tracked on disk, so we
    /// roll back: remove from `live_threads`, release the session, emit
    /// a `Removed` status event.
    ///
    /// The tag-write runs in a detached tokio task to keep
    /// `translate_event` synchronous.
    ///
    /// Idempotent - calling twice for the same session_key is a no-op
    /// if the entry is already `Running`.
    pub(crate) fn apply_thread_tag_or_rollback(
        self: &Arc<Self>,
        session_key: &SessionSlot,
        session_id: &str,
        cwd: &str,
        minted_row: bool,
        handle: Arc<AgentHandle>,
    ) {
        let Some((project_key, label, is_git_repo_at_spawn, needs_tag, _, spawn_nonce)) =
            self.thread_lookup_with_nonce(session_key)
        else {
            return;
        };
        // Resolve the config_dir for this session via the bridge so
        // the tag-write lands under the workspace's projects/ tree.
        let Some(config_dir) = self.config_dir_for(session_key) else {
            tracing::warn!(
                target: "forge_workspace::workspace",
                slot = %session_key.display(),
                "apply_thread_tag: no agent registered; cannot resolve config_dir"
            );
            return;
        };
        self.apply_thread_tag_or_rollback_with_config_dir(
            session_key,
            session_id,
            spawn_nonce,
            &project_key,
            &label,
            cwd,
            is_git_repo_at_spawn,
            ThreadTagFacts { needs_tag, minted_row },
            &config_dir,
            Some(handle),
        );
    }

    /// Testable inner of [`Self::apply_thread_tag_or_rollback`] that
    /// takes the resolved `config_dir` directly. The production caller
    /// resolves via `config_dir_for`; unit tests pass a tempdir to
    /// exercise the retry / rollback / deferred branches without
    /// having to register a full `AgentHandle`.
    ///
    /// `cwd` is the tree this thread runs in - the root its spawn
    /// resolved, which is the project's `forge.toml` path for a thread
    /// that stated none. For git-repo threads
    /// (`is_git_repo_at_spawn = true`) the tag-write is routed to
    /// `<base>/.claude/worktrees/<label>` via
    /// [`crate::threads::thread_tag_dir`], `base` the CLI's
    /// main working tree, so the lookup matches where claude's
    /// `--worktree <label>` actually wrote the JSONL.
    ///
    /// `facts`' `needs_tag` and `minted_row` together decide whether a
    /// rollback takes the thread's durable row with it; see the arm below.
    pub(crate) fn apply_thread_tag_or_rollback_with_config_dir(
        self: &Arc<Self>,
        session_key: &SessionSlot,
        session_id: &str,
        spawn_nonce: u64,
        project_key: &ProjectKey,
        label: &str,
        cwd: &str,
        is_git_repo_at_spawn: bool,
        facts: ThreadTagFacts,
        config_dir: &std::path::Path,
        handle: Option<Arc<AgentHandle>>,
    ) {
        let effective_cwd =
            crate::threads::thread_tag_dir(std::path::Path::new(cwd), label, is_git_repo_at_spawn);
        // **The spawn checked the path before claude created it; nothing
        // read it again.** A worktree removed before the session connected
        // otherwise left the thread reading live with nowhere to work
        // (#1593). That read is `fail_thread_without_worktree`'s, on the
        // first-connect path before this tag write runs.
        self.apply_thread_tag_or_rollback_with_budget(
            session_key,
            session_id,
            spawn_nonce,
            project_key,
            label,
            &effective_cwd,
            facts,
            config_dir,
            ThreadTagRetryBudget {
                max_attempts: THREAD_TAG_RETRY_ATTEMPTS,
                delay: THREAD_TAG_RETRY_DELAY,
            },
            handle,
        );
    }

    /// [`Self::apply_thread_tag_or_rollback_with_config_dir`] with the
    /// worktree-aware tag directory and the retry budget both injected,
    /// so a test can shrink the detached task's wall time and derive its
    /// own wait from the same numbers the task runs on.
    pub(crate) fn apply_thread_tag_or_rollback_with_budget(
        self: &Arc<Self>,
        session_key: &SessionSlot,
        session_id: &str,
        spawn_nonce: u64,
        project_key: &ProjectKey,
        label: &str,
        effective_cwd: &std::path::Path,
        facts: ThreadTagFacts,
        config_dir: &std::path::Path,
        budget: ThreadTagRetryBudget,
        handle: Option<Arc<AgentHandle>>,
    ) {
        use tracing::Instrument;
        let ThreadTagFacts { needs_tag, minted_row } = facts;
        let workspace = Arc::clone(self);
        let project_key = project_key.clone();
        let session_key = session_key.clone();
        let session_id = session_id.to_owned();
        let label = label.to_owned();
        let effective_cwd = effective_cwd.to_path_buf();
        let config_dir = config_dir.to_path_buf();
        let span = tracing::info_span!(
            "forge_workspace::thread_tag_write",
            slot = %session_key.display(),
            label = %label,
        );
        let Some((org, name)) = self.project_identity_for_key(&project_key) else {
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "thread_tag_project_unknown",
                project = %project_key.as_str(),
                label = %label,
                "the thread's project is no longer configured, so its transcript is not tagged; \
                 an unscoped row would be another project's to adopt",
            );
            return;
        };
        let project = format!("{org}/{name}");
        tokio::spawn(async move {
            let tag = forge_primitives::thread_tag(&label);
            let result = tag_session_with_retry(
                &config_dir,
                &session_id,
                &tag,
                &project,
                &effective_cwd.to_string_lossy(),
                budget.max_attempts,
                budget.delay,
            )
            .await;
            match result {
                Ok(()) => {
                    transition_thread_to_running(
                        &workspace,
                        &project_key,
                        &session_key,
                        spawn_nonce,
                        TagWriteResult::Succeeded,
                    );
                }
                Err(forge_sdk::Error::Io(io_err))
                    if io_err.kind() == std::io::ErrorKind::NotFound =>
                {
                    tracing::warn!(
                        target: "forge_workspace::workspace",
                        slot = %session_key.display(),
                        label = %label,
                        "tag_session_deferred: JSONL not yet on disk after retries; thread stays Running, tag will retry on first turn"
                    );
                    transition_thread_to_running(
                        &workspace,
                        &project_key,
                        &session_key,
                        spawn_nonce,
                        TagWriteResult::DeferredNotFound,
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        target: "forge_workspace::workspace",
                        slot = %session_key.display(),
                        label = %label,
                        error = ?err,
                        "tag_session failed for thread(non-NotFound); rolling back spawn"
                    );
                    // One critical section removes this spawn's exact entry
                    // by the stable identity it captured - never by label or
                    // session id alone, so a stale tag task cannot take a
                    // later occupant - and restores the `Failed` tombstone it
                    // superseded, so the registry reads as it did before the
                    // spawn.
                    let removed = workspace.roll_back_spawn(
                        &project_key,
                        &label,
                        &session_key,
                        spawn_nonce,
                        Vec::new(),
                    );
                    if let Some(entry) = removed {
                        // **A removed entry is not a drainer.** Whatever was
                        // parked for the slot goes with it, so its claim is
                        // released for re-offer (#3284).
                        workspace.expire_parked_for_slot(
                            &entry.slot,
                            crate::peers::PeerFailureReason::TargetConnectionFailed,
                        );
                        // The row goes with the thread only when all
                        // three hold: this connection is the first of a
                        // spawn that minted the row, and the thread never
                        // got as far as a tag.
                        //
                        // Every other shape of this arm - a resume, a
                        // boot re-spawn, a `/new` re-tag - runs over a
                        // row that pre-existed and holds the thread's
                        // charter, kick and the id being resumed, and the
                        // row is the thread rather than this spawn's
                        // leftover: deleting it loses a thread that only
                        // failed to write a JSONL tag. The `/new` case is
                        // why `minted_row` carries the first-connect half:
                        // a `/new` reuses this task and its domain, so the
                        // spawn's provenance is still stamped there, and
                        // only the Connected count tells the two apart.
                        //
                        // `needs_tag` is what separates those from the
                        // case this arm exists for. The spawn sets it and
                        // the first successful tag write clears it, so a
                        // row still carrying it belongs to a thread that
                        // never established itself on disk.
                        if minted_row && needs_tag {
                            let _ = workspace.delete_thread_row(&project_key, &label);
                        }
                        let _ = workspace.update_tx.send(SessionUpdate::ThreadStatusChanged {
                            project_key,
                            action: crate::protocol::ThreadStatusAction::Removed,
                            status: entry.to_status(),
                        });
                    }
                    // **Only the captured occupant's pooled session is
                    // released.** The old release was slot-scoped, so a
                    // rollback that ran after a later occupant took the
                    // slot released that occupant's session. The pooled
                    // handle is the identity that tells them apart; a
                    // newer occupant's pooled session is left alone.
                    if let Some(handle) = handle.as_ref()
                        && workspace.release_session_if_current(&session_key, handle)
                    {
                        workspace.clear_vault_seat_approvals(&session_key);
                        workspace.release_browser_seat(&session_key);
                        workspace.close_terminal(&session_key);
                        crate::dictate::teardown_for_closed_session(
                            &workspace.dictate,
                            &session_key,
                        );
                        workspace.expire_parked_for_slot(
                            &session_key,
                            crate::peers::PeerFailureReason::TargetConnectionFailed,
                        );
                    }
                }
            }
        }
        .instrument(span));
    }

    /// Opportunistically retry the JSONL tag-write for a thread whose
    /// `needs_tag` flag is set. Called by
    /// `spawn::handle_deliver_thread_prompt` when a `DeliverThreadPrompt`
    /// arrives for a thread that was spawned idle (no `initial_prompt`)
    /// and therefore had no JSONL at `Connected`. By the time the first
    /// turn fires, claude is writing the JSONL, so the tag-write should
    /// succeed within a turn or two.
    ///
    /// On success: clear `needs_tag` and emit
    /// `ThreadStatusChanged { StatusChanged }`.
    ///
    /// On failure (any kind): log warn, leave `needs_tag = true` so the
    /// next turn retries again. Never rolls back - the thread stays
    /// functional regardless of the tag's on-disk state.
    pub(crate) fn retry_thread_tag_opportunistic(
        self: &Arc<Self>,
        project_key: &ProjectKey,
        session_key: &SessionSlot,
        session_id: &str,
        label: &str,
        cwd: &str,
        is_git_repo_at_spawn: bool,
    ) {
        let Some(config_dir) = self.config_dir_for(session_key) else {
            tracing::warn!(
                target: "forge_workspace::workspace",
                slot = %session_key.display(),
                "retry_thread_tag: no agent registered; cannot resolve config_dir"
            );
            return;
        };
        self.retry_thread_tag_opportunistic_with_config_dir(
            project_key,
            session_key,
            session_id,
            label,
            cwd,
            is_git_repo_at_spawn,
            &config_dir,
        );
    }

    /// Testable inner of [`Self::retry_thread_tag_opportunistic`] that
    /// takes the resolved `config_dir` directly. Same shape as the
    /// `_with_config_dir` variant of `apply_thread_tag_or_rollback`,
    /// including the worktree-aware cwd routing for git-repo threads.
    pub(crate) fn retry_thread_tag_opportunistic_with_config_dir(
        self: &Arc<Self>,
        project_key: &ProjectKey,
        session_key: &SessionSlot,
        session_id: &str,
        label: &str,
        cwd: &str,
        is_git_repo_at_spawn: bool,
        config_dir: &std::path::Path,
    ) {
        use tracing::Instrument;
        let workspace = Arc::clone(self);
        let project_key = project_key.clone();
        let session_key = session_key.clone();
        let session_id = session_id.to_owned();
        let label = label.to_owned();
        let effective_cwd =
            crate::threads::thread_tag_dir(std::path::Path::new(cwd), &label, is_git_repo_at_spawn);
        let config_dir = config_dir.to_path_buf();
        let span = tracing::info_span!(
            "forge_workspace::thread_tag_write",
            slot = %session_key.display(),
            label = %label,
        );
        let Some((org, name)) = self.project_identity_for_key(&project_key) else {
            tracing::warn!(
                target: "forge_workspace::workspace",
                event_name = "thread_tag_project_unknown",
                project = %project_key.as_str(),
                label = %label,
                "the thread's project is no longer configured, so its transcript is not tagged; \
                 an unscoped row would be another project's to adopt",
            );
            return;
        };
        let project = format!("{org}/{name}");
        tokio::spawn(async move {
            let tag = forge_primitives::thread_tag(&label);
            let result = tag_session_with_retry(
                &config_dir,
                &session_id,
                &tag,
                &project,
                &effective_cwd.to_string_lossy(),
                THREAD_TAG_RETRY_ATTEMPTS,
                THREAD_TAG_RETRY_DELAY,
            )
            .await;
            match result {
                Ok(()) => {
                    let updated = {
                        let mut threads = workspace.live_threads.lock();
                        threads.get_mut(&project_key).and_then(|entries| {
                            entries.iter_mut().find(|e| e.slot == session_key).map(|entry| {
                                entry.needs_tag = false;
                                entry.to_status()
                            })
                        })
                    };
                    if let Some(status) = updated {
                        tracing::info!(
                            target: "forge_workspace::workspace",
                            slot = %session_key.display(),
                            label = %label,
                            "tag_session_retry: deferred tag-write succeeded on opportunistic retry"
                        );
                        let _ = workspace.update_tx.send(SessionUpdate::ThreadStatusChanged {
                            project_key,
                            action: crate::protocol::ThreadStatusAction::StatusChanged,
                            status,
                        });
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        target: "forge_workspace::workspace",
                        slot = %session_key.display(),
                        label = %label,
                        error = ?err,
                        "tag_session_retry: opportunistic retry failed; will try again on next turn"
                    );
                }
            }
        }
        .instrument(span));
    }

    // ---- Refresh helpers (workspace → agent) ----
    //
    // These two methods are query-style: a view says "re-emit state X
    // for `key`" and the payload returns via `SessionUpdate`. They
    // bypass the [`Command`] envelope because they don't carry
    // mutation state, and they need the workspace-side
    // `Arc<AgentHandle>` lookup rather than per-session task routing.

    /// Request a fresh context-usage snapshot for `key`. The bridge
    /// replies via [`SessionUpdate::ContextUsageSnapshot`].
    ///
    /// # Errors
    ///
    /// Returns [`DispatchError::UnknownSession`] when no agent is
    /// registered for `key` (e.g., the session was just closed) or
    /// when the bridge hasn't stamped a `session_id` yet.
    pub fn refresh_context_usage(&self, key: &SessionSlot) -> Result<(), DispatchError> {
        let (handle, sid) = self.handle_and_session_id(key)?;
        handle.get_context_usage(sid).map_err(|_| DispatchError::SessionClosed(key.clone()))
    }

    /// Request a fresh MCP server snapshot for `key`. The bridge
    /// replies via [`SessionUpdate::McpSnapshot`].
    ///
    /// # Errors
    ///
    /// See [`Self::refresh_context_usage`].
    pub fn refresh_mcp_snapshot(&self, key: &SessionSlot) -> Result<(), DispatchError> {
        let (handle, sid) = self.handle_and_session_id(key)?;
        handle.get_mcp_snapshot(sid).map_err(|_| DispatchError::SessionClosed(key.clone()))
    }

    /// Record the OS walk of `key`'s process tree for views to read.
    ///
    /// The walk itself belongs to whoever owns the tick that drives it,
    /// because a walk is a `sysinfo` refresh that costs tens of
    /// milliseconds and no read should pay for one. The answer belongs
    /// here, so a second view reads the tree rather than walking the OS
    /// again. `None` clears it: the walk described a subprocess tree
    /// that is gone.
    ///
    /// No-op for a slot with no session: minting a domain for whoever
    /// asked would leave the workspace routing to a session nobody runs.
    pub fn store_process_snapshot(
        &self,
        key: &SessionSlot,
        snapshot: Option<forge_env::processes::ProcessSnapshot>,
    ) {
        if let Some(domain) = self.domain_session_for(key) {
            domain.lock().process_snapshot = snapshot;
        }
    }

    /// The last OS walk of `key`'s process tree, or `None` when nothing
    /// has walked it or the tree it described is gone.
    pub fn process_snapshot(
        &self,
        key: &SessionSlot,
    ) -> Option<forge_env::processes::ProcessSnapshot> {
        self.domain_session_for(key)?.lock().process_snapshot.clone()
    }

    // ---- Direct-accessor facades (workspace owns the bridge call) ----

    /// Resolve the auto-memory path the bridge would consult for
    /// `cwd`, scoped to `key`'s configured account. Returns `None`
    /// when no agent is registered for `key`.
    pub fn project_memory_path(&self, key: &SessionSlot, cwd: &std::path::Path) -> Option<PathBuf> {
        let handle = self.agent_handle_for(key)?;
        Some(handle.project_memory_path(cwd))
    }

    /// Snapshot the bridge's settings documents for `key` at `cwd`.
    /// Returns `None` when no agent is registered for `key`.
    pub fn settings_documents(
        &self,
        key: &SessionSlot,
        cwd: Option<&std::path::Path>,
    ) -> Option<forge_userdata::settings::SettingsDocuments> {
        let handle = self.agent_handle_for(key)?;
        Some(handle.settings_documents(cwd))
    }

    /// The CLI's per-user preferences document, from `$HOME/.claude.json`.
    ///
    /// Read on each call rather than held, because the user can change a
    /// preference while forge runs.
    pub fn user_preferences(&self) -> Option<serde_json::Value> {
        #[cfg(any(test, feature = "testing"))]
        {
            if let Some(seeded) = self.test_user_preferences.lock().clone() {
                return Some(seeded);
            }
        }
        forge_userdata::settings::user_preferences()
    }

    /// Resolve the agent's configured config_dir for `key`. Returns
    /// `None` when no agent is registered for `key`.
    pub fn config_dir_for(&self, key: &SessionSlot) -> Option<PathBuf> {
        let handle = self.agent_handle_for(key)?;
        Some(handle.config_dir())
    }

    /// OS PID of the `claude` subprocess bound to `key`. Returns
    /// `None` when the session has no live client (pre-spawn /
    /// post-disconnect). The PID is stable
    /// for the lifetime of the subprocess, so consumers (e.g. the
    /// Inspector pane's PROCESSES OS walk) can cache snapshots
    /// keyed off this value.
    pub fn claude_pid(&self, key: &SessionSlot) -> Option<u32> {
        #[cfg(any(test, feature = "testing"))]
        {
            if let Some(seeded) = self.test_claude_pid.lock().get(key) {
                return Some(*seeded);
            }
        }
        self.agent_handle_for(key).and_then(|handle| handle.claude_pid())
    }

    /// Borrow the [`Arc<AgentHandle>`] registered against `key`.
    /// Workspace-internal helper - surfaces a sometimes-`None` to keep
    /// the early-init / disconnected branches explicit.
    fn agent_handle_for(&self, key: &SessionSlot) -> Option<Arc<AgentHandle>> {
        let pool = self.pool.lock();
        if let Some(pooled) = pool.get(key) {
            return Some(Arc::clone(&pooled.handle));
        }
        drop(pool);
        // Fall back to `domain_handles[key].conn` for pre-Connect /
        // testing-stub callers that never went through the pool path.
        let domain = self.domain_handles.lock().get(key).cloned()?;
        domain.lock().conn.clone()
    }

    /// Resolve `(handle, session_id_string)` for `key`. Both must be
    /// available; missing either surfaces as `UnknownSession` for
    /// uniform error handling.
    fn handle_and_session_id(
        &self,
        key: &SessionSlot,
    ) -> Result<(Arc<AgentHandle>, String), DispatchError> {
        let handle =
            self.agent_handle_for(key).ok_or_else(|| DispatchError::UnknownSession(key.clone()))?;
        let sid = self
            .domain_handles
            .lock()
            .get(key)
            .and_then(|d| d.lock().session_id.as_ref().map(std::string::ToString::to_string))
            .ok_or_else(|| DispatchError::UnknownSession(key.clone()))?;
        Ok((handle, sid))
    }
}

/// The repair line the usage poller logs under an auth-classified
/// failure, keyed on how the account authenticates. A session's
/// credentials are fixed at its spawn, so both classes point at the
/// flat-key edit on the account block, never a re-authentication of the
/// shared config dir.
///
/// The class comes from [`forge_gateway::AccountStateMap::auth`], which
/// reads a base url on any provider: a global `[env]` setup token
/// reaches base-url accounts too, and the re-mint advice is for a
/// credential that account never reads.
fn auth_repair_hint(auth: forge_primitives::account::AccountAuth) -> &'static str {
    match auth {
        forge_primitives::account::AccountAuth::BaseUrl => {
            "usage_poll fetch failed with auth error; fix the account's token and base_url keys and restart forge"
        }
        forge_primitives::account::AccountAuth::Token => {
            "usage_poll fetch failed with auth error; mint the setup token on the account block (claude setup-token) and restart forge"
        }
    }
}

/// Map a failed probe to the [`forge_gateway::UsageFetchStatus`]
/// bucket. Separates HTTP 429 (the common multi-instance throttle
/// case) from the auth-related
/// failures (`Expired` / `NoCredentials` / `Unauthorized`) and
/// transport failures (`Network`), so each class keeps its own
/// meaning rather than a generic "fetch error". `Unmappable` never
/// reaches the classifiers - both callers handle a 200 that maps to
/// nothing before classifying.
pub(crate) fn classify_oauth_usage_error(
    err: &forge_gateway::ProbeError,
) -> forge_gateway::UsageFetchStatus {
    use forge_gateway::UsageFetchStatus;
    use forge_primitives::usage::oauth::OauthUsageError;
    match err {
        forge_gateway::ProbeError::NoCredentials => UsageFetchStatus::Expired,
        forge_gateway::ProbeError::Unmappable(_) => UsageFetchStatus::Other,
        forge_gateway::ProbeError::Fetch(err) => match err {
            OauthUsageError::RateLimited { .. } | OauthUsageError::HttpStatus(429, _) => {
                UsageFetchStatus::RateLimited
            }
            OauthUsageError::Unauthorized(_) => UsageFetchStatus::Unauthorized,
            OauthUsageError::NoCredentials | OauthUsageError::Expired => UsageFetchStatus::Expired,
            OauthUsageError::Network(_) => UsageFetchStatus::NetworkFailed,
            OauthUsageError::UaProbe(_)
            | OauthUsageError::HttpStatus(_, _)
            // No probe converts a scope refusal - the token arm calls
            // /v1/messages, which has no scope refusal - and a 403
            // there is not an auth failure either.
            | OauthUsageError::ScopeInsufficient
            | OauthUsageError::Decode(_) => UsageFetchStatus::Other,
        },
    }
}

impl Workspace {
    /// Register a fresh `DomainSession` for `key` under this workspace.
    /// `handle` is `None` for pre-spawn / pre-Connect domains (filled
    /// in later when the spawn handler runs); `Some` for test fixtures
    /// that wire a stub handle up front.
    ///
    /// `DomainSession` carries workspace-internal routing metadata
    /// (`conn` / `session_id` / `pending_interactions`). A view's per-
    /// session operational state lives on the view side; the workspace
    /// does not read or write those fields.
    ///
    /// Returns the inserted `Arc<Mutex<DomainSession>>` so callers
    /// can seed fields on the same handle they just registered.
    pub fn register_domain_session(
        &self,
        key: SessionSlot,
        handle: Option<Arc<forge_agent::AgentHandle>>,
    ) -> Arc<Mutex<DomainSession>> {
        let domain = Arc::new(Mutex::new(DomainSession::new(key.clone(), handle)));
        let mut handles = self.domain_handles.lock();
        if handles.contains_key(&key) {
            // Overwriting silently drops the previous DomainSession
            // along with any pending_interactions oneshots - pending
            // permission/question round-trips would then deny with
            // "response channel closed" instead of completing. Log
            // loudly so a future programming error doesn't manifest
            // as a stale-deny that's hard to trace.
            tracing::error!(
                target: "forge_workspace::workspace",
                slot = %key.display(),
                "register_domain_session overwriting existing entry - pending interactions lost"
            );
        }
        handles.insert(key, Arc::clone(&domain));
        domain
    }

    /// Tell a sender its message never landed.
    ///
    /// The one delivery-ack path, and it is NOT outstanding state coming
    /// back: nothing is tracked between the send and this notice. A message
    /// parked for a sleeping project is dropped when the spawn it waited on
    /// fails, and the parked entry itself carries the sender, so the sender
    /// is told rather than left believing the words arrived.
    pub(crate) fn notice_undelivered_message(
        self: &Arc<Self>,
        sender: &SessionSlot,
        target: &SessionSlot,
        reason: crate::peers::PeerFailureReason,
    ) {
        // Body carries the human-readable failure reason - the sender's
        // chat block surfaces it underneath the bracket header.
        let body = match reason {
            crate::peers::PeerFailureReason::TargetConnectionFailed => {
                "target session connection lost".to_owned()
            }
        };
        let notice = WrappedPrompt {
            id: MessageId::mint(),
            kind: WrappedKind::DeliveryFailureNotice,
            sender_name: crate::peers::seat_name(target),
            sender_org: target.org().to_owned(),
            body,
        };
        // The CLI never echoes stdin-injected prompts back, so paint the
        // visible notice block ourselves before the LLM-side dispatch.
        //
        // **The prompt is the machinery's, not the peer's**, so no `started`
        // row is drawn for it: the row above is the notice's only carrier,
        // and a second one at the CLI's start would draw the same failure
        // twice.
        let uuid = forge_sdk::request_id::next_prompt_id();
        crate::spawn::push_peer_user_turn_into_chat(self, sender, &notice, &uuid);
        if let Err(err) = self.dispatch_workspace_prompt_under(
            sender,
            notice.to_prose(),
            PromptSource::Forge,
            &uuid,
        ) {
            tracing::warn!(
                target: "forge_workspace::workspace",
                slot = %sender.display(),
                error = ?err,
                "notice_undelivered_message: notice dispatch failed (sender closed?)"
            );
        }
    }
}

/// Retry budget for the detached tag-write: how many attempts
/// `tag_session_with_retry` gets to find the thread's
/// `<session_id>.jsonl`, and the delay between them.
#[derive(Clone, Copy)]
pub(crate) struct ThreadTagRetryBudget {
    max_attempts: u32,
    delay: Duration,
}

/// The two facts the connect-time tag path decides on: whether the JSONL
/// still needs its tag, and whether this spawn minted the row a rollback
/// would delete.
#[derive(Clone, Copy)]
pub(crate) struct ThreadTagFacts {
    pub(crate) needs_tag: bool,
    pub(crate) minted_row: bool,
}

/// Discriminator for how a successful `apply_thread_tag_or_rollback`
/// arm decided to transition a thread to `Running`. The `Succeeded`
/// arm clears `needs_tag`; the `DeferredNotFound` arm keeps it set
/// so the opportunistic retry on first `DeliverThreadPrompt` knows
/// to try again.
#[derive(Clone, Copy)]
enum TagWriteResult {
    /// Tag row was appended to the JSONL on disk.
    Succeeded,
    /// JSONL never appeared during the retry window. Threadstays
    /// live with `needs_tag = true` for opportunistic retry later.
    DeferredNotFound,
}

/// Shared transition: flip a thread's status to `Running`, update
/// `needs_tag` according to the tag-write outcome, and emit
/// `ThreadStatusChanged { StatusChanged }`. Idempotent.
///
/// `spawn_nonce` names the spawn the caller belongs to: an entry another
/// spawn admitted for the slot is left untouched, so a stale tag task
/// cannot flip a later occupant or clear its tombstone record. The
/// transition and the record clear happen under one `live_threads` lock,
/// so the match-and-clear is atomic for this spawn's own record; another
/// spawn's record is never touched because it has its own nonce.
fn transition_thread_to_running(
    workspace: &Arc<Workspace>,
    project_key: &ProjectKey,
    session_key: &SessionSlot,
    spawn_nonce: u64,
    result: TagWriteResult,
) {
    let updated = {
        let mut threads = workspace.live_threads.lock();
        let matched = threads.get_mut(project_key).and_then(|entries| {
            entries.iter_mut().find(|e| e.slot == *session_key && e.spawn_nonce == spawn_nonce).map(
                |entry| {
                    entry.status = forge_primitives::ThreadLiveness::Running;
                    entry.needs_tag = matches!(result, TagWriteResult::DeferredNotFound);
                    // Clear any stale diagnostic from a prior Failed
                    // transition - the thread is alive again.
                    entry.diagnostic = None;
                    entry.to_status()
                },
            )
        });
        if matched.is_some() {
            // Only the record this spawn owns is cleared: a later occupant
            // of the slot has its own.
            workspace.clear_superseded_tombstones(session_key, spawn_nonce);
        }
        matched
    };
    if let Some(status) = updated {
        let _ = workspace.update_tx.send(SessionUpdate::ThreadStatusChanged {
            project_key: project_key.clone(),
            action: crate::protocol::ThreadStatusAction::StatusChanged,
            status,
        });
    }
}

/// Shared transition: flip a thread's status to `Failed` with a
/// human-readable `diagnostic`, and emit `ThreadStatusChanged
/// { StatusChanged }`. Called by the `Connected`-never-arrived
/// paths (subprocess exit, ConnectionFailed event, resume rejected
/// by claude when the fall-through-to-fresh path declines to
/// retry).
///
/// Idempotent: when the entry is already `Failed` with an identical
/// diagnostic, this is a no-op (no mutation, no event emission). A
/// fresh diagnostic for an already-Failed entry DOES re-emit so the
/// UI picks up the new reason text.
///
/// Also clears `needs_tag` because a Failed thread won't be reached
/// by the opportunistic tag-retry path - leaving the flag set keeps
/// stale state on the entry the next time the thread resumes and
/// transitions back to Running.
///
/// The diagnostic should be the first line of claude's stderr (when
/// available) or the error variant name. Keep it short - the
/// Projects pane renders it as a one-row sub-line below the thread
/// label, truncated to the row's available width.
///
/// `spawn_nonce` names the spawn the caller belongs to: an entry another
/// spawn admitted for the slot is left untouched, so a stale heal or death
/// task cannot mark a later occupant failed or clear its tombstone record.
/// The transition and the record clear happen under one `live_threads`
/// lock, so the match-and-clear is atomic for this spawn's own record;
/// another spawn's record is never touched because it has its own nonce.
pub(crate) fn transition_thread_to_failed(
    workspace: &Arc<Workspace>,
    project_key: &ProjectKey,
    session_key: &SessionSlot,
    spawn_nonce: u64,
    diagnostic: Option<String>,
) {
    let updated = {
        let mut threads = workspace.live_threads.lock();
        let (matched, updated) = match threads.get_mut(project_key).and_then(|entries| {
            entries.iter_mut().find(|e| e.slot == *session_key && e.spawn_nonce == spawn_nonce)
        }) {
            None => (false, None),
            Some(entry) => {
                // A seat the supervisor is already bringing back keeps its
                // `Restarting`: this failure is the death it is healing, and
                // the row must not be repainted failed under it.
                if workspace.heal_progress(&entry.slot).is_some() {
                    (true, None)
                } else if entry.status == forge_primitives::ThreadLiveness::Failed
                    && entry.diagnostic == diagnostic
                {
                    // Idempotency: same status + same diagnostic -> no-op.
                    (true, None)
                } else {
                    entry.status = forge_primitives::ThreadLiveness::Failed;
                    entry.diagnostic = diagnostic;
                    // Clear needs_tag - a Failed thread won't reach the
                    // opportunistic tag-retry path, and leaving the flag
                    // set would keep stale state if the entry later
                    // transitions back to Running on a successful resume.
                    entry.needs_tag = false;
                    (true, Some(entry.to_status()))
                }
            }
        };
        if matched {
            // Only the record this entry's spawn owns is cleared: a later
            // occupant of the slot has its own. Retired in the same
            // `live_threads` critical section that decided the transition.
            workspace.clear_superseded_tombstones(session_key, spawn_nonce);
        }
        updated
    };
    if let Some(status) = updated {
        tracing::warn!(
            target: "forge_workspace::workspace",
            event_name = "thread_failed",
            project = %project_key.as_str(),
            slot = %session_key.display(),
            diagnostic = ?status.diagnostic,
            "thread session transitioned to Failed; row will render with diagnostic sub-line",
        );
        let _ = workspace.update_tx.send(SessionUpdate::ThreadStatusChanged {
            project_key: project_key.clone(),
            action: crate::protocol::ThreadStatusAction::StatusChanged,
            status,
        });
    }
    // **A failed entry is not a drainer.** Whatever was parked for the slot
    // while it spawned has no session left to read it, so the bucket's
    // expiry runs on EVERY call here - the no-op transitions (a heal already
    // under way, an identical diagnostic) included - by design: the expiry
    // releases each parked claim by presence, so the sweep re-offers the
    // messages rather than reading them delivered (#3284).
    workspace.expire_parked_for_slot(
        session_key,
        crate::peers::PeerFailureReason::TargetConnectionFailed,
    );
}

/// Wrap `mutations::tag_session` with a retry loop scoped to the JSONL-
/// not-yet-on-disk race after `Connected`. claude CLI creates
/// `<session_id>.jsonl` lazily; until that lands, `find_session_file`
/// returns `None` and `tag_session` surfaces `Io(NotFound)`. We retry
/// only on that variant - any other error (permission denied, disk
/// full, invalid UUID, encode error) propagates immediately. The async
/// `tokio::time::sleep` is mandatory: this runs in a tokio task spawned
/// from `apply_thread_tag_or_rollback` (or `retry_thread_tag_opportunistic`),
/// never on a blocking thread.
async fn tag_session_with_retry(
    config_dir: &std::path::Path,
    session_id: &str,
    tag: &str,
    project: &str,
    directory: &str,
    max_attempts: u32,
    delay: Duration,
) -> Result<(), forge_sdk::Error> {
    let mut last_err: Option<forge_sdk::Error> = None;
    for attempt in 0..max_attempts {
        match forge_userdata::catalog::mutations::tag_session(
            config_dir,
            session_id,
            Some(tag),
            project,
            Some(directory),
        ) {
            Ok(()) => return Ok(()),
            Err(forge_sdk::Error::Io(io_err)) if io_err.kind() == std::io::ErrorKind::NotFound => {
                last_err = Some(forge_sdk::Error::Io(io_err));
                tracing::trace!(
                    target: "forge_workspace::workspace",
                    session_id = %session_id,
                    attempt = attempt + 1,
                    max_attempts,
                    "tag_session: JSONL not yet on disk, retrying"
                );
                tokio::time::sleep(delay).await;
            }
            Err(other) => return Err(other),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        forge_sdk::Error::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("session {session_id} not found after {max_attempts} attempts"),
        ))
    }))
}

/// Env for a spawn: the account env with `project`'s declared keys
/// merged over it. The spawn resolves the project first and refuses a
/// target that maps to none, so there is always one to merge.
fn session_env_for(
    project: &LoadedProject,
    account_env: &std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, String> {
    // Logged even when the project declares nothing, so a spawn
    // carrying the wrong project's env is visible.
    tracing::info!(
        target: "forge_workspace::workspace",
        event_name = "session_env_project_applied",
        project = %project.name,
        keys = %crate::config::applied_env_keys(project),
        "`keys` lists what the project env contributed, empty when it declares none",
    );
    crate::config::session_env(project, account_env)
}

/// Stamp the `[models]` table's parameters onto the spawn env for the
/// project's model. An env layer that already names a variable is the
/// user's own word on it and wins.
fn stamp_model_parameters(
    parameters: &crate::config::ModelSettings,
    env: &mut std::collections::HashMap<String, String>,
) {
    let numeric = [
        (AUTO_COMPACT_WINDOW_ENV, parameters.auto_compact_window),
        (MAX_OUTPUT_TOKENS_ENV, parameters.max_output_tokens),
        (MAX_CONTEXT_TOKENS_ENV, parameters.max_context_tokens),
        (MAX_THINKING_TOKENS_ENV, parameters.max_thinking_tokens),
    ];
    for (key, value) in numeric {
        if let Some(value) = value
            && !env.contains_key(key)
        {
            env.insert(key.to_owned(), value.to_string());
        }
    }
    if let Some(effort) =
        parameters.effort.as_deref().and_then(forge_primitives::EffortLevel::from_stored)
        && !env.contains_key(EFFORT_LEVEL_ENV)
    {
        env.insert(EFFORT_LEVEL_ENV.to_owned(), effort.as_stored().to_owned());
    }
    if parameters.disable_thinking == Some(true) && !env.contains_key(DISABLE_THINKING_ENV) {
        env.insert(DISABLE_THINKING_ENV.to_owned(), "1".to_owned());
    }
}

/// Stamp the project's `permission_mode` into the launch settings'
/// `permissions.defaultMode`. A spawn that resolved to no project
/// stamps nothing, so the launcher's session default applies.
fn apply_project_permission_mode(
    project: Option<&crate::config::LoadedProject>,
    settings: &mut SessionLaunchSettings,
) {
    if let Some(mode) = project.map(|project| project.permission_mode) {
        spawn::stamp_permission_mode(settings, mode);
    }
}

/// Stamp the project's canonical `model` into the launch settings, which
/// is how the session's model reaches the CLI. A project that declares
/// no model stamps nothing, so the caller's launch settings (including
/// any stored model, if present) are left untouched.
fn apply_project_model(
    project: Option<&crate::config::LoadedProject>,
    settings: &mut SessionLaunchSettings,
) {
    if let Some(model) = project.and_then(|project| project.model.as_deref()) {
        settings.settings = Some(pin_model_into_settings(settings.settings.take(), model));
    }
}

/// `settings` with `model` pinned to `model`, every other key kept.
fn pin_model_into_settings(settings: Option<serde_json::Value>, model: &str) -> serde_json::Value {
    let mut document = match settings {
        Some(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    document.insert("model".to_owned(), serde_json::Value::String(model.to_owned()));
    serde_json::Value::Object(document)
}

/// Test helper: ensure `forge/` exists and return the production
/// `forge/forge.toml` path, so tests write where forge reads (not the
/// legacy top-level fallback).
#[cfg(test)]
fn forge_toml_path(config_dir: &std::path::Path) -> PathBuf {
    crate::config::ensure_forge_data_dir(config_dir).expect("forge/ dir").join("forge.toml")
}

#[cfg(test)]
type AccountSpec<'a> = (&'a str, &'a str, &'a [&'a str], &'a str, Option<&'a str>);

/// Test helper: write a `forge.toml` into `config_dir` with one org (`org`,
/// its `accounts` and any extra org lines), `projects` as
/// `(name, path, model)` and `accounts` as
/// `(display_name, token, models, provider, base_url)`.
#[cfg(test)]
fn write_forge_toml(
    config_dir: &std::path::Path,
    org: &str,
    org_accounts: &[&str],
    org_extra: &str,
    projects: &[(&str, &str, Option<&str>)],
    accounts: &[AccountSpec<'_>],
) {
    use std::fmt::Write as _;
    let quoted = |names: &[&str]| {
        names.iter().map(|name| format!("\"{name}\"")).collect::<Vec<_>>().join(", ")
    };
    let mut body =
        format!("[[orgs]]\nname = \"{org}\"\naccounts = [{}]\n{org_extra}", quoted(org_accounts));
    for (name, path, model) in projects {
        let _ = write!(body, "[[orgs.projects]]\nname = \"{name}\"\npath = \"{path}\"\n");
        if let Some(model) = model {
            let _ = writeln!(body, "model = \"{model}\"");
        }
    }
    for (display_name, token, models, provider, base_url) in accounts {
        let _ = write!(
            body,
            "[[accounts]]\ndisplay_name = \"{display_name}\"\ntoken = \"{token}\"\n\
             models = [{}]\nprovider = \"{provider}\"\n",
            quoted(models),
        );
        if let Some(base_url) = base_url {
            let _ = writeln!(body, "base_url = \"{base_url}\"");
        }
    }
    std::fs::write(forge_toml_path(config_dir), body).expect("write forge.toml");
}

/// Test helper: persist a thread row for `label` in `project_key` and
/// fail loudly when it did not land. `project_key` must resolve to a
/// configured project - the row is keyed by `(org, project name, label)`,
/// so a bare map key writes nothing and every assertion downstream would
/// then hold for the wrong reason.
#[cfg(test)]
fn seed_thread_row(ws: &Workspace, project_key: &ProjectKey, label: &str) {
    ws.seed_test_thread_row(project_key, label);
    assert!(
        ws.stored_thread_row(project_key, label).expect("read the seeded row").is_some(),
        "the thread row for {label} did not land; does {project_key:?} resolve to a project?",
    );
}

#[cfg(test)]
mod account_stamp_tests;

/// Wait for one slot's teardown answer. `subscribe` marks the current value
/// as seen, so the value is checked before waiting on a change.
async fn wait_for_teardown(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow_and_update() {
        return;
    }
    let _ = rx.changed().await;
}

/// The slots whose task has not answered yet, read off the channel values.
fn unready_slots(
    receivers: &[(SessionSlot, tokio::sync::watch::Receiver<bool>)],
) -> Vec<SessionSlot> {
    receivers.iter().filter(|(_, rx)| !*rx.borrow()).map(|(slot, _)| slot.clone()).collect()
}

/// Name each session that outlasted the shutdown's wait. One line per slot:
/// the shared deadline says nothing about which task was slow, and the
/// value is the only thing that does.
fn warn_shutdown_expired(slots: &[SessionSlot], wait: std::time::Duration) {
    for slot in slots {
        tracing::warn!(
            target: "forge_workspace::workspace",
            event_name = "shutdown_teardown_wait_expired",
            org = slot.org(),
            project = slot.project(),
            label = slot.label(),
            wait = ?wait,
            "shutdown: this session's task did not finish its teardown in the wait; the \
             usual stall is the stderr join after the group kill, where a detached \
             descendant still holds the child's stderr open, so its tree may outlive forge"
        );
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod threads_state_tests;

#[cfg(test)]
mod thread_activity_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod release_session_cascade_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tag_retry_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod thread_respawn_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod async_thread_spawn_failure_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod git_scan_cwd_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod kick_dispatcher_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod catalog_scan_tests;

#[cfg(test)]
mod prompt_dispatch_tests;

/// The host's answer for the preflight's support directory: the base when
/// there is one, else the boot failure this workspace recorded - so the
/// preflight's warning carries the cause rather than a bare absence.
fn app_support_answer(app_support: Option<&Path>, error: Option<&str>) -> Result<PathBuf, String> {
    app_support.map(Path::to_path_buf).ok_or_else(|| {
        error.map_or_else(
            || "the workspace holds no app-support directory".to_owned(),
            str::to_owned,
        )
    })
}

/// The workspace is the dictation subsystem's host: the module reaches the
/// seat, the app-support dir and the update fan-out through this and
/// nothing else. Each update maps one-to-one onto the `SessionUpdate`
/// variant of the same name, so the wire stays exactly what the client
/// already reads.
impl crate::dictate::DictateHost for Workspace {
    fn session_is_live(&self, key: &SessionSlot) -> bool {
        Workspace::session_is_live(self, key)
    }

    fn app_support_dir(&self) -> Result<std::path::PathBuf, String> {
        Workspace::app_support_dir(self)
    }

    fn emit(&self, update: crate::dictate::DictateUpdate) -> bool {
        let frame = match update {
            crate::dictate::DictateUpdate::Level { key, peak_db, generation, initiator } => {
                SessionUpdate::DictateLevel { key, peak_db, generation, initiator }
            }
            crate::dictate::DictateUpdate::Transcribing { key, generation, initiator } => {
                SessionUpdate::DictateTranscribing { key, generation, initiator }
            }
            crate::dictate::DictateUpdate::Progress { key, generation, done, total, initiator } => {
                SessionUpdate::DictateProgress { key, generation, done, total, initiator }
            }
            crate::dictate::DictateUpdate::Ended {
                key,
                outcome,
                generation,
                surface,
                initiator,
            } => SessionUpdate::DictateEnded { key, outcome, generation, surface, initiator },
        };
        self.update_sender().send(frame)
    }
}
