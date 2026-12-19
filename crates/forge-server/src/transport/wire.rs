//! A subject's wire form, and the one place it is decided.
//!
//! The server hands a view the surface's own values, and a client reads a
//! shape built for it here rather than the core's structs. A twin per
//! subject keeps a wire change in one file instead of in a handler and a
//! test, and the fixtures beside this module are what make a changed shape
//! fail a test rather than a client.
//!
//! **The twins are complete.** A field is carried unless it is a Rust
//! mechanism rather than data - a `oneshot`, an `Arc<Workspace>` - because
//! the client is not today's pages: it is built against this wire, and a
//! field missing here cannot be added later without a server change.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::Result;
use forge_primitives::git_diff::LayerState;
use forge_primitives::plugins::{PluginUpdateRun, PluginsInventorySnapshot};
use forge_primitives::review::{ReviewAnchor, ReviewSet, ReviewSide, ReviewThread};
use forge_primitives::runtime::{AvailableAgent, AvailableCommand, MonitorRecord};
use forge_primitives::slack::SlackSubscription;
use forge_primitives::tasks::TaskId;
use forge_primitives::{ContentBlock, GotifySubscription, Message, SessionSlot, UserEnvelope};
use forge_workspace::bench::{
    BenchResult, BenchState, ReadAloudState, SpeakingBenchResult, SpeakingBenchState,
};
use forge_workspace::board::FleetRow;
use forge_workspace::catalogue::{CatalogueCheck, CatalogueRow, InUseModel, ModelUpdate};
use forge_workspace::env::git_diff::content::{
    DiffContent, FileContent, MAX_TOTAL_BYTES, scan as scan_content, scan_branch,
};
use forge_workspace::env::git_diff::file::{merge_base, read_file_lines};
use forge_workspace::env::git_diff::resolver::{
    AnchorPlacement, OutdatedReason, place_anchor_in_content, place_anchor_in_lines_with,
};
use forge_workspace::env::processes::ProcessSnapshot;
use forge_workspace::install::{ActivateState, InstallState, InstalledModel};
use forge_workspace::{McpServers, ProjectView, SeatWindowFront, TtsView};
use futures_util::StreamExt as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::file_index::FileIndex;
use crate::surface::{AgentRow, PendingAsk, ViewSurface};
use crate::transcript::{Rendered, TaskEnding, TurnSpan};
use crate::transport::TransportState;
use crate::transport::conversation::{Conversation, Conversations, Held, apply_frame_to};
use crate::transport::envelope::Subject;
use crate::work::{WorkCache, WorkState, git_work_view, work_from_scan};

/// The server run's own identity, minted once.
///
/// **A client's ask marks outlive a forge restart while the counter does
/// not**, so the roster carries this and every mark is scoped by it.
fn boot_id() -> &'static str {
    static BOOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BOOT.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |held| held.as_nanos());
        format!("{}-{nanos}", std::process::id())
    })
}

/// The seat the fixture surface is populated for.
///
/// One seat is enough: a fixture pins the SHAPE of a snapshot, and a second
/// seat would pin the same shape twice.
pub fn fixture_seat() -> SessionSlot {
    SessionSlot::orchestrator("TestOrg", "proj")
}

/// The fixture fleet's own board subscription: one project, `proj` in
/// `TestOrg`, which is what the fixture fleet declares.
#[cfg(test)]
fn board_subject() -> Subject {
    Subject::Board { org: "TestOrg".to_owned(), name: "proj".to_owned() }
}

/// One of the surface's two independent review reads: the records, or why
/// they could not be read. They fail apart, so neither is collapsed into
/// the other, and a client can tell an empty branch from an unreadable one.
#[derive(Serialize, Deserialize)]
#[serde(tag = "outcome", content = "value", rename_all = "snake_case")]
pub enum ReadWire<T> {
    Read(T),
    Failed(String),
}

impl<T> From<std::result::Result<T, String>> for ReadWire<T> {
    fn from(read: std::result::Result<T, String>) -> Self {
        match read {
            Ok(records) => Self::Read(records),
            Err(why) => Self::Failed(why),
        }
    }
}

/// The home, as a client sees it: every read a home-scoped view makes.
///
/// The last two are the App-level state that reaches a home subscriber as
/// an update and nothing else - a subject's snapshot has to cover every
/// update that subject receives, or a late subscriber sees a smaller world
/// than one that attached at boot.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct HomeWire {
    pub projects: Vec<ProjectWire>,
    pub agents: Vec<AgentWire>,
    /// One row per project for the fleet page: the counts and the named
    /// misses (a stalled queue, a thread holding no row). A project's own
    /// rows ride [`ProjectBoardWire::rows`]; this is the glance.
    pub fleet: Vec<forge_workspace::board::FleetRow>,
    /// Why the fleet's task-derived values could not be read, or `None`
    /// when they could.
    ///
    /// **A failed boot is not an empty queue.** When the durable task store
    /// could not be read at boot the in-memory set may hold none of the
    /// rows on disk, so every count in [`Self::fleet`] would read as zero
    /// over a live decision queue. The server's own words ride here and the
    /// home draws them above the rows, the same refusal the board's own
    /// read draws (rule 25, #3118).
    ///
    /// **The rows still ride [`Self::fleet`]**: their seat facts and the
    /// home's doors do not depend on the task set, and a page that dropped
    /// them would be a dead end over a broken count. Only the values derived
    /// from tasks are unknown, and the refusal is what says so.
    ///
    /// **Omitted when `None`, unlike the home's other nullable fields**: the
    /// omission is what keeps a healthy read byte-identical to the recorded
    /// v39 socket contract, and absence already reads as "the fleet was
    /// read" on every client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_refused: Option<String>,
    /// The seats whose last turn finished while no client was showing them.
    ///
    /// A view draws a mark per row from this, and it is the fact a
    /// viewer cannot reconstruct: a turn that ended before a client attached
    /// leaves nothing in the transcript to say it went unwatched, so a client
    /// reading only the records would draw every row as settled.
    pub unseen: Vec<SessionSlot>,
    /// The pool as both the snapshot and `AccountsChanged` state it; see
    /// [`forge_workspace::AccountPoolView`].
    pub accounts: forge_workspace::AccountPoolView,
    pub connectors: ConnectorsWire,
    pub dictate: DictateWire,
    /// The speaking role's switch and model directory: the machine-wide
    /// facts a voice control reads before it names a seat.
    pub voice: VoiceWire,
    /// The claude CLI versions the core holds, as the core's own snapshot
    /// serialises. Its crate is one this one may not name.
    pub cli_version: Option<Value>,
    /// The forge build serving this socket: the full stamp and the short one.
    ///
    /// **A client draws the short one as its `server` build, beside its own
    /// labelled `client` build.** The header states which forge commit is
    /// RUNNING, and the client is a different program with a version of its
    /// own, so the two are named apart rather than one standing for both.
    pub forge_version: String,
    pub forge_version_short: String,
    /// The server run's own identity, minted once per process.
    ///
    /// **An ask's number restarts with the process**, so a client that kept
    /// its marks across a forge restart would read a fresh ask as one it had
    /// already announced. The run rides the roster and every mark is scoped
    /// by it, so no two runs can be confused.
    pub boot_id: String,
    pub service_status: Option<Value>,
}

/// The Extensions page's read: the plugin inventory, the PATH checks the
/// scan cannot carry, and the last update run.
///
/// **`snapshot` and `update_run` are the same shapes the live frames
/// carry.** `PluginsCliActionSucceeded`, `PluginsUpdateRunProgress` and
/// `PluginsUpdateRunFinished` each embed these objects, so a client that
/// takes one off the stream and a client that read the snapshot are
/// drawing the same bytes (rule 25: the read path and the live path are
/// one obligation). `lsp` is read-only - no frame carries it, and a page
/// re-reads to refresh it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ExtensionsWire {
    /// `None` when no plugins root resolves (`CLAUDE_CONFIG_DIR` or
    /// `HOME`): the inventory is unknowable, which is its own state rather
    /// than an empty one.
    pub snapshot: Option<PluginsInventorySnapshot>,
    pub update_run: Option<PluginUpdateRun>,
    pub lsp: Vec<LspCheckWire>,
}

/// One declared LSP server and whether its binary resolves on PATH.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct LspCheckWire {
    pub plugin: String,
    pub server: String,
    pub command: String,
    pub on_path: bool,
}

/// One project on the home wire.
///
/// **The catalog session list does not cross.** The workspace's [`ProjectView`]
/// carries every transcript on disk for the project (528 rows for one live
/// project, 189 KB); a home row reads only the instant the project last moved,
/// so the wire carries the newest catalog session's `last_activity` - the
/// transcript's last-modified instant the catalog scan records, never a seat's
/// `AgentWire.last_activity` - and nothing else of the list.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct HomeProjectWire {
    pub key: forge_workspace::ProjectKey,
    pub name: String,
    pub org: String,
    pub path: std::path::PathBuf,
    pub display_path: String,
    pub accounts: Vec<String>,
    pub fallback_accounts: Vec<String>,
    pub has_model: bool,
    pub last_activity: Option<SystemTime>,
}

impl From<&ProjectView> for HomeProjectWire {
    fn from(project: &ProjectView) -> Self {
        Self {
            key: project.key.clone(),
            name: project.name.clone(),
            org: project.org.clone(),
            path: project.path.clone(),
            display_path: project.display_path.clone(),
            accounts: project.accounts.clone(),
            fallback_accounts: project.fallback_accounts.clone(),
            has_model: project.has_model,
            last_activity: project
                .sessions
                .iter()
                .filter_map(|session| session.last_activity)
                .max(),
        }
    }
}

/// One project row: the project, and the per-row reads the home draws it from.
///
/// The cells beside the project are what the row states, and each is reached
/// from the ROW rather than from a seat: a home row is a project, and a
/// project is a row whether or not anything has started it. The board's own
/// detail - rows, schedules and connector sets - is [`ProjectBoardWire`]'s
/// (#2517).
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ProjectWire {
    pub project: HomeProjectWire,
    /// The branch and the count for the project's own tree.
    ///
    /// **Keyed by the project's ORCHESTRATOR slot, which exists for every declared
    /// project** whether or not a session has opened it, and read at the
    /// project's own path - so a row's cell is filled for a project nobody
    /// has started, which is the whole point of the cell. That is also why it
    /// is not the read a SEAT draws: a thread's own tree is `AgentWire::work`,
    /// and this one is the project's own path whichever seat is asking.
    ///
    /// This is the shared cache the transport holds, so several clients
    /// subscribing do not multiply git invocations: the cache is what makes
    /// the per-row cost one scan's rather than N times it.
    pub work: WorkState,
    /// Whether a spawn in this project would find an account. Read beside
    /// `project.has_model`, which is what tells the two reasons a spawn cannot
    /// run apart.
    pub would_bind: bool,
    /// The account this project's row chips, and its state.
    ///
    /// A view draws the chip from `Roster::chip_for`, which derives the
    /// state from the project's model and the account pool. `has_model` is not
    /// enough to derive it from, so a client could draw the row and not the
    /// chip it carries.
    pub chip: Option<forge_workspace::SessionChipInfo>,
}

/// The board's own read: ONE project's live detail, for the page and the
/// rail that draw it (#2517, #3384).
///
/// **Its own subject and its own snapshot.** The rows, schedules and
/// connector sets are most of what a ~708 KB home read used to carry, and a
/// home read happens on every update that covers the fleet; a page that draws
/// none of them should not pay for them.
///
/// **The list stays and carries exactly one entry.** The wire kept its shape
/// when the subject became project-scoped, so a client reads a project list
/// as it always did; the entry is the project the subscription named.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BoardWire {
    pub projects: Vec<ProjectBoardWire>,
}

/// The board's closed view, for the page's archived toggle: every
/// project's terminal rows, the live ones first and the archive after
/// them. `archived_at` says which shelf a row is on, and `None` means it
/// has ended but has not reached the archive yet - or was just restored.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ArchivedWire {
    pub projects: Vec<ProjectArchivedWire>,
    /// The archive read failed: the toggle draws the refusal rather than an
    /// empty shelf, which would read as "nothing has ended" and be believed.
    #[serde(default)]
    pub refused: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ProjectArchivedWire {
    pub project: ProjectIdentity,
    pub rows: Vec<forge_primitives::tasks::Task>,
}

/// One project's identity: the key a patch entry places a project by, and all
/// a board row needs to place it.
///
/// All the remaining fields of [`ProjectView`] - `key`, `path`, `display_path`,
/// `accounts`, `fallback_accounts`, `has_model`, and the newest catalog
/// session's `last_activity` in place of the catalog list - cross on the home
/// wire as [`HomeProjectWire`]; the board neither hears nor draws any of it
/// (#2517).
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ProjectIdentity {
    pub org: String,
    pub name: String,
}

/// One project's board detail.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ProjectBoardWire {
    pub project: ProjectIdentity,
    /// The project's live rows as the window draws them: the record
    /// without its prose or history, plus what the board derives on each -
    /// worked time, ages, whether the owner is live, and the marks.
    ///
    /// **The bulk read carries only the window's fields.** A row's `detail`
    /// brief and its transition history load on demand (`tasks__get`), so the
    /// wire is bounded by its row count rather than by how much each row has
    /// accumulated. The server still folds each row's whole history when it
    /// builds the board; the trim is the wire's, not the store's. The client
    /// advances the time-derived figures from each row's timestamps and the
    /// read's own instant (`client/src/board/clock.ts`) - a watched board
    /// ticks with no read.
    pub rows: Vec<Value>,
    /// How many live rows the project holds before the bulk read's bound.
    ///
    /// **`rows` is capped, this is not.** The board draws a header total and
    /// truncates what it draws to [`MAX_BOARD_ROWS`]; a client given only the
    /// truncated list would state that number as the project's row count.
    pub rows_total: usize,
    /// The schedules this project holds.
    ///
    /// A view draws its SCHEDULES section from these, and nothing on
    /// this wire carried them: a client could create a cron and never see it
    /// again.
    pub crons: Vec<forge_primitives::CronEntry>,
    /// What this project's sessions are subscribed to, one list per connector.
    ///
    /// The subscriptions are per PROJECT and the section that draws them sits
    /// on the row, so they ride here rather than on the home's
    /// [`ConnectorsWire`] - which carries the liveness facts, which belong to
    /// the server and the workspace rather than to a project.
    pub connectors: ProjectConnectorsWire,
    /// The window's attention facts: when this board was last looked at, the
    /// instant of the read (`checked_at`), and the `delta` the digest strip
    /// counts.
    pub attention: Value,
}

/// One seat's row: the surface's own [`AgentRow`], plus the read that is per
/// SEAT rather than per project.
///
/// A home row is a seat, and its `where` cell is that seat's own working tree.
/// `ProjectWire::work` cannot answer it - that read is the project's own path
/// from the orchestrator's seat - so a thread row drew the project's branch, and on a
/// fleet with threads in worktrees that is eight rows reading `main`.
///
/// The fields are spelled out rather than the row being carried whole, so a
/// field added to [`AgentRow`] has to be carried here deliberately rather than
/// reaching a client by accident.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct AgentWire {
    pub slot: SessionSlot,
    pub label: String,
    pub lifecycle: forge_primitives::SessionLifecycleState,
    /// Which heal attempt is next while the seat is `Restarting`; `None`
    /// for every other lifecycle.
    pub heal_attempt: Option<u32>,
    /// How many restarts a heal may make, so the row can say "1 of 3".
    pub heal_attempts: Option<u32>,
    pub has_background_work: bool,
    pub pending: Option<forge_workspace::PendingInteractionKind>,
    pub pending_depth: usize,
    /// The ask's identity: how many asks have ever arrived for the seat.
    /// A client announces a new ask by this number, so a re-read is not news
    /// and an ask replacing another is.
    pub pending_seq: u64,
    pub last_activity: Option<std::time::SystemTime>,
    pub reason: Option<String>,
    /// When the seat's newest turn ended in failure, filtered by what has
    /// been shown: `None` once the seat has been shown since the failure,
    /// or while it is being shown now.
    pub failed_turn: Option<std::time::SystemTime>,
    /// Whether a session on the seat ended and no reader has been shown it
    /// since: the row's failure is the durable trace of a crash nobody
    /// watched.
    pub died: bool,
    /// The seat's own tree as a NAME, home-shortened, when the thread runs
    /// somewhere other than its project's directory: the fact the row's
    /// where cell says. `None` for a seat in its project's own tree.
    pub tree: Option<String>,
    /// The non-default engine the seat's last launch resolved - `cli`, for
    /// the `claude` CLI - and `None` for the built-in `forge` engine or
    /// while the seat holds no launch record. The rail marks a row running
    /// a non-default engine from this value and nothing else; absence reads
    /// as no chip, which is the default seat and the one nothing started.
    pub engine: Option<forge_workspace::Engine>,
    /// The same tree's STATE - branch, changed count, gate - `None` for a
    /// seat forge holds no directory for.
    ///
    /// Read through the same shared cache the project rows use, so an orchestrator's
    /// tree is one read drawn twice rather than two reads.
    pub work: Option<WorkState>,
}

impl From<&AgentRow> for AgentWire {
    fn from(row: &AgentRow) -> Self {
        Self {
            slot: row.slot.clone(),
            label: row.label.clone(),
            lifecycle: row.lifecycle,
            heal_attempt: row.heal_attempt,
            heal_attempts: row.heal_attempts,
            has_background_work: row.has_background_work,
            pending: row.pending,
            pending_depth: row.pending_depth,
            pending_seq: row.pending_seq,
            last_activity: row.last_activity,
            reason: row.reason.clone(),
            failed_turn: row.failed_turn,
            died: row.died,
            tree: row.tree.clone(),
            engine: row.engine,
            work: None,
        }
    }
}

/// What the inbound connectors are watching, server-wide.
///
/// The liveness facts and nothing else: what each connector is subscribed to
/// belongs to a project and rides [`ProjectBoardWire::connectors`], so a
/// subscriptions field here would be one no read can fill - and a page drawing
/// it shows the section empty however long it waits.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ConnectorsWire {
    pub gotify: GotifyWire,
    pub slack: SlackWire,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GotifyWire {
    pub connected: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SlackWire {
    /// Workspace label to whether that workspace's pump is live, as a list
    /// of pairs: JSON objects with dynamic keys are awkward for a client to
    /// iterate, and the order is the store's.
    pub connected_workspaces: Vec<(String, bool)>,
    pub load_failed: bool,
}

/// One project's connector subscriptions, as the row's section draws them.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ProjectConnectorsWire {
    pub gotify: Vec<GotifySubscription>,
    pub slack: Vec<SlackSubscription>,
}

/// Dictation's preflight state.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DictateWire {
    /// Whether `[dictate] enabled` is set. **Carried rather than inferred
    /// from an empty `models` list**: the list is empty both for a
    /// switched-off section and for a default snapshot, so a reader asserting
    /// the cause from the value tells a healthy configuration it is off, and
    /// nothing in the payload says which.
    pub enabled: bool,
    pub snapshot: Value,
    pub models_dir: Option<std::path::PathBuf>,
}

/// The voice switch and where its model lands, as the home carries them.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct VoiceWire {
    pub enabled: bool,
    pub models_dir: Option<std::path::PathBuf>,
}

/// One session, as a client sees it: every read a session-scoped view makes.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SessionWire {
    pub slot: SessionSlot,
    pub state: SessionStateWire,
    /// What this seat's composer is doing, which no record answered before.
    pub composer: ComposerWire,
    pub header: SessionHeaderWire,
    pub mcp: Option<McpServers>,
    pub processes: Option<ProcessSnapshot>,
    /// The seat's live tasks, which the processes feed leads its rows with:
    /// the CLI's background registry plus the long foreground calls it is
    /// tracking while they run, each saying which it is (`is_backgrounded`).
    ///
    /// The tasks the OS walk cannot see for itself are the ones this exists
    /// for: a backgrounded bash is `setsid`-detached, so it sits outside
    /// claude's tree, and a view draws it from the registry - with the
    /// command telling it whether the walk has already adopted the process
    /// behind one. A foreground call is in the tree already; the row is what
    /// names it while it runs.
    pub background_tasks: Vec<forge_workspace::BackgroundTask>,
    pub monitors: Vec<MonitorRecord>,
    /// The seat's terminal, when it has one: the strip's row and the state
    /// it draws. Absent until the terminal is opened; the strip draws its
    /// row for every seat and reads this for the state, so a seat with none
    /// draws **off** and **start**.
    pub terminal: Option<forge_primitives::terminal::TerminalSummary>,
    /// The prompt a one-ask dock draws: the front of `pending_asks`.
    ///
    /// **Derived from the same list at serialisation**, so the two cannot
    /// drift. What a client reading only this draws is the front, which on a
    /// mixed set is NOT what the single read answered before the list: that
    /// preferred a question over a permission prompt and took same-kind asks
    /// in map order, where the front is the oldest ask with a draft leading.
    pub pending_ask: Option<PendingAskWire>,
    /// Every prompt this seat is holding: **a draft leads, then arrival
    /// order**. A parallel batch parks several at once, so a client that
    /// attached mid-batch reads the ones behind the front rather than losing
    /// all but one.
    pub pending_asks: Vec<PendingAskWire>,
    /// The newest turns, not the whole conversation. See [`SUBSCRIBE_TURNS`].
    pub conversation: ConversationWire,
    pub slash_commands: Vec<AvailableCommand>,
    pub subagents: Vec<AvailableAgent>,
    /// The session's sub-agent instances, as the core joined them: one card
    /// per dispatch with its calls under it. The catalogue above names the
    /// TYPES the CLI offers; this is what actually ran.
    pub subagent_instances: Vec<forge_primitives::runtime::SubagentCard>,
    /// The seat's own walk, from the store its loop keeps fresh, or a walk
    /// taken for the read when the loop has not run. Shared rather than walked
    /// per subscriber: the walk is a whole tree. Serialises as the index
    /// itself.
    pub file_index: Arc<FileIndex>,
    /// The sessions this seat can jump back to with `/resume`, newest first.
    ///
    /// Carried on the record because the composer's other sources are: a
    /// `/resume` list is only asked for while a draft's argument is being
    /// typed, and a read on demand would need its own ask, its own answer and
    /// a shell command to carry it - the record already reaches every reader
    /// the composer draws on. Both an orchestrator's and a thread's read is one scan of
    /// the directory that seat's own resume runs in.
    pub resume_sessions: Vec<ResumableSessionWire>,
    pub reviews: ReviewsWire,
    /// The seat-tree review half, beside the branch's: the files page's
    /// comments, each thread placed against the seat's working files. Same
    /// wire shape as `reviews` so a page parses one thing; the scope is
    /// the seat, not a branch, which is what the files page keys to.
    pub tree_reviews: ReviewsWire,
    /// The working tree behind the git section: the branch, how much has
    /// changed, and the gate. The changed files themselves ride `diff`
    /// below.
    pub work: WorkState,
    /// The tree behind the git row's depth: the uncommitted files with
    /// their marks and counts, the branch's chain ahead of its default
    /// with the commits that produced it, and which branch that is.
    ///
    /// What the row above cannot say: a branch and a count tell a reader
    /// nothing about WHAT is working, and this is what a hover over the
    /// row draws. The content read below carries the same layers with
    /// hunks, for the surface that reviews them.
    pub git: forge_primitives::git_diff::GitWorkView,
    /// The open pull request this seat's branch is on, and the issues it
    /// closes.
    ///
    /// Beside `work` rather than inside it because the two come from
    /// different reads - the branch and the count are the row's own, and this
    /// is the heavier scan - and a client draws the inspector's GIT section
    /// from both. Nothing carried them, so a client would draw the section
    /// without the `PR #N -> closes #M` row a view leads it with.
    pub pr: Option<forge_primitives::git::GitPrInfo>,
    pub closes: Vec<forge_primitives::git::GitIssueRef>,
    /// The changed files with their raw hunks, bounded and flagged; `null` on
    /// every read that is not the review page's own (`review: true`).
    ///
    /// The review page's own read is the only read that ships the hunks: an
    /// ordinary record read, an ordinary reconnect or an ordinary seat swap
    /// leaves `diff` `null` rather than handing out hunks no seat page draws.
    /// An ordinary read still scans the content when a review thread anchored
    /// against the diff's default branch needs placement or an excerpt and the
    /// branch layer is populated, then drops the hunks from `diff`. Its caps
    /// and flags live in `forge-env`'s `git_diff::content`, which is where the
    /// read's shape is decided.
    pub diff: Option<DiffContent>,
}

/// One session a seat can resume, as `/resume`'s list draws it: the id a pick
/// writes into the draft, and the transcript's own title beside it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ResumableSessionWire {
    pub session_id: String,
    pub summary: String,
}

/// Where a session's reads find their own working tree.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SessionStateWire {
    pub slot: SessionSlot,
    pub scan_cwd: std::path::PathBuf,
    /// The prompts still waiting in the CLI's queue, oldest first.
    ///
    /// The read path for the pile: `prompt_queued` and `prompt_lifecycle`
    /// speak only on a change, so a client attaching mid-queue - a fresh
    /// load, a refresh, a seat switch - has nothing else to draw the waiting
    /// prompts from, and two attached clients have to agree about them.
    pub queue: Vec<forge_workspace::protocol::QueuedPrompt>,
    /// The last prompt that left the queue without being sent, with the
    /// reason and the sender a page that attaches afterwards draws on the
    /// ending line.
    ///
    /// **The frame speaks once.** A load, a refresh or a seat switch after a
    /// cancel would otherwise read a queue with nothing in it and no line
    /// where the card was, and a prompt that vanishes without a word reads as
    /// delivered.
    pub queue_ended: Option<forge_workspace::protocol::QueueEnding>,
    /// Clients with voice on for this seat, this one included.
    pub voice_listeners: u32,
}

/// What one seat's composer is doing.
///
/// A client attaching to a running session cannot reconstruct any of it: the
/// stream announces a compaction and a sign-in once each and retains nothing.
///
/// **No take, and the notice only when it is unsent**: a take belongs to the
/// connection that started it, whose own updates carry its meter, its phases
/// and its words, so the shared record says nothing about one and no other
/// subscriber draws it. A LANDED take's words, though, are the seat's until a
/// prompt carries them away - a page that reloads between the landing and the
/// send reads them back here (#1360) - and they are marked `carried` so a
/// page reads a re-hand as the seat's words rather than a landing of its own.
///
/// The ASKS the composer is answering ride `pending_asks` on this same record
/// rather than appearing here, because that is the same thing the session's own
/// read answers and two copies of it would drift.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ComposerWire {
    /// The machine turn running on the seat, which takes the composer away:
    /// absent for a seat taking input.
    pub machine: Option<forge_primitives::runtime::MachineTurn>,
    /// The push-to-talk key and how a press maps onto a take, in the
    /// vocabulary `forge.toml` accepts.
    ///
    /// **Carried rather than left to each client's default.** What a
    /// keyboard press means is the user's own configuration, and a client
    /// that drew the affordance from a hardcoded key would honour a
    /// different chord on every install that moved it.
    pub bind: String,
    pub mode: String,
    /// The landed dictation nobody has sent yet, in the same shape the
    /// `dictate_ended` update carries, plus `carried: true`.
    pub notice: Option<serde_json::Value>,
}

/// The session's header facts, including the three a client cannot otherwise
/// reach: the catalogue a picker draws its rows from, the engine the seat's
/// last launch resolved, and whether a turn is in flight.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SessionHeaderWire {
    /// The occupant's id, or `None` when there is no occupant to name:
    /// nothing started, nothing connected yet, or an id dropped since.
    ///
    /// **This is the epoch [`Self::seq`] belongs to.** Every numbered frame
    /// the seat's stream carries is numbered under this epoch, and a change
    /// of occupant starts the count over at 1 - so a client that reads this
    /// id with the number below knows which frames it missed and which it
    /// never had.
    pub session_id: Option<forge_primitives::SessionId>,
    /// The number the seat's next numbered frame will carry.
    ///
    /// A client that attaches mid-stream reads where the stream stands, so
    /// the numbered frames it hears from here continue the count it holds
    /// rather than looking like a gap. It is the successor - never 0, never
    /// the last number minted. The `voice_audio` clip and the forged
    /// delivery turn (`chat_appended`, `seq: null`, `span: 0`) are
    /// unsequenced seat-bearing frames on the seat's stream and carry no
    /// seat number; the five take frames (`dictate_started`,
    /// `dictate_level`, `dictate_transcribing`, `dictate_progress`,
    /// `dictate_ended`) are unsequenced too, on the connection's `dictate`
    /// subject and never a seat subscription. `dictate_overrides` is a seat
    /// frame and takes a seat number like any other. The out-of-band
    /// `read_call_output` answer (`call_output`, `seq: null`, `span: 1`)
    /// names a seat but is unnumbered as well.
    pub seq: u64,
    pub model: Option<Value>,
    pub effort: Value,
    pub permission_mode: Option<Value>,
    pub context: Value,
    pub available_models: Vec<Value>,
    /// The non-default engine the seat's launch settings resolved, drawn
    /// beside the build facts: `"cli"` for the `claude` CLI, and `null` for
    /// the built-in `forge` engine or a seat that holds no session record
    /// (nothing launched yet, or a launch that failed and left no record).
    pub engine: Option<forge_workspace::Engine>,
    pub turn_in_flight: bool,
}

/// What a seat is held on: every kind of parked interaction, not the two the
/// dock happened to draw first. Each request crosses as the core's own shape,
/// because a client draws it rather than re-deriving it.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "request", rename_all = "snake_case")]
pub enum PendingAskWire {
    Permission(Value),
    Question(Value),
    SlackDraft(Value),
    BrowserHandOff(Value),
    TerminalHandOff(Value),
    DocumentHandOff(Value),
    SettingsWrite(Value),
    Vault(Value),
    VaultBatch(Value),
}

impl From<&PendingAsk> for PendingAskWire {
    fn from(ask: &PendingAsk) -> Self {
        let encode = |body: Result<Value, serde_json::Error>| body.unwrap_or(Value::Null);
        match ask {
            PendingAsk::Permission(request) => {
                Self::Permission(encode(serde_json::to_value(request.as_ref())))
            }
            PendingAsk::Question(request) => {
                Self::Question(encode(serde_json::to_value(request.as_ref())))
            }
            PendingAsk::SlackDraft(draft) => {
                Self::SlackDraft(encode(serde_json::to_value(draft.as_ref())))
            }
            PendingAsk::BrowserHandOff(handoff) => {
                Self::BrowserHandOff(encode(serde_json::to_value(handoff.as_ref())))
            }
            PendingAsk::TerminalHandOff(handoff) => {
                Self::TerminalHandOff(encode(serde_json::to_value(handoff.as_ref())))
            }
            PendingAsk::DocumentHandOff(ask) => {
                Self::DocumentHandOff(encode(serde_json::to_value(ask.as_ref())))
            }
            PendingAsk::SettingsWrite(ask) => {
                Self::SettingsWrite(encode(serde_json::to_value(ask.as_ref())))
            }
            PendingAsk::Vault(draft) => Self::Vault(encode(serde_json::to_value(draft.as_ref()))),
            PendingAsk::VaultBatch(draft) => {
                Self::VaultBatch(encode(serde_json::to_value(draft.as_ref())))
            }
        }
    }
}

/// The conversation a session's transcript replayed, and how many times it
/// has compacted.
///
/// **Its turns, not a bare frame list.** A client folds turns, so a
/// conversation handed over as frames with no boundaries is one it cannot fold
/// at all; carrying the same turns a page carries is what makes the whole
/// conversation and a window of it read the same way.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ConversationWire {
    pub turns: Vec<TurnWire>,
    /// The handle above the newest page, the same one a `more` answers with.
    ///
    /// A snapshot carries the page a `more` would fetch, cursor included, so
    /// a client seeds its conversation from this answer and pages above it
    /// from here rather than asking for the same page twice (#2420). `None`
    /// is the conversation's first page: there is nothing above it.
    pub cursor: Option<String>,
    pub compaction_count: u32,
}

/// The review reads for one branch, each carrying its own answer.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ReviewsWire {
    pub threads: ReadWire<Vec<ReviewedThreadWire>>,
    pub reviews: ReadWire<Vec<ReviewSet>>,
}

/// One file's content at a revision, as the `file_content` answer carries
/// it: the lines a review page's between-hunk expansion draws.
///
/// A read that answered something is never folded into one that failed -
/// the same distinction the diff reader keeps - so a refusal crosses as its
/// own arm with its own words rather than as an empty read.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FileContentWire {
    /// The lines the read carried, and whether its ceiling cut them short.
    Read { lines: Vec<String>, truncated: bool },
    /// The read could not run, in its own sentence.
    Failed { why: String },
}

/// One review thread as a record carries it: the stored thread, and where
/// its anchor sits in the content this read scanned - the review read ships
/// that content as `diff`, while an ordinary read scans the branch layer and
/// drops the hunks.
///
/// **The landing is resolved here because only the server can resolve
/// it.** A client draws what this record sends - the bounded content on a
/// review read, placements and excerpts on any read - and has no working
/// tree to re-scan; the server's own resolver is the one answer to
/// whether an anchor still lands, so the record carries that answer
/// rather than a second implementation deriving one a language away.
///
/// **A thread written inside a commit lands too, when the content
/// carries it.** Its own commit's view draws it at its recorded line
/// without any of this; the landing is what lets the all-changes view
/// draw it beside the same code in the branch's numbering - earned by
/// content and neighbours, never by the commit-numbered line, which
/// addresses unrelated code here.
///
/// `resolution` is `None` when this read has no landing to report: a thread
/// numbered against another base or with no resolved default branch, a
/// branch layer the scan did not populate, a document whose bytes are not
/// text, a whole-file read cut before the anchored line, or a tree-review
/// file that could not be read or whose seat has no cwd.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ReviewedThreadWire {
    #[serde(flatten)]
    pub thread: ReviewThread,
    /// Where the anchor sits in the content this read scanned, or `None`
    /// when this read has no landing to report (the cases the struct's own
    /// note lists).
    pub resolution: Option<ThreadResolutionWire>,
    /// Up to five lines from the branch hunks around the placed line, the
    /// window the chat review excerpt draws; absent when this read placed
    /// nothing in a hunk, and on a commit-scoped thread even when placed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<Vec<String>>,
}

/// Where an anchor sits, as a view draws it: the line in the anchor's own
/// side's numbering, or why it could not be placed.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ThreadResolutionWire {
    /// Placed, at `line`. `moved_from` is the recorded line when the
    /// anchor no longer sits where it was written.
    Placed { line: u32, moved_from: Option<u32> },
    /// Not placed, for `reason`.
    Outdated { reason: OutdatedReasonWire },
}

/// The resolver's own reason, crossing as data rather than as prose.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutdatedReasonWire {
    Gone,
    Ambiguous { matches: usize },
}

/// How many lines either side of a placed line the chat's excerpt carries.
const EXCERPT_AROUND: usize = 2;

/// The hunk lines around `line` on the anchor's side, in the window the chat
/// drew from the record's diff before the diff came only on a review read.
fn excerpt_around(anchor: &ReviewAnchor, files: &[FileContent], line: u32) -> Option<Vec<String>> {
    let file = files.iter().find(|file| file.path == anchor.path)?;
    for hunk in &file.hunks {
        let at = hunk.lines.iter().position(|held| match anchor.side {
            ReviewSide::New => held.new_line == Some(line),
            ReviewSide::Old => held.old_line == Some(line),
        });
        if let Some(at) = at {
            let from = at.saturating_sub(EXCERPT_AROUND);
            let to = (at + EXCERPT_AROUND + 1).min(hunk.lines.len());
            return Some(hunk.lines[from..to].iter().map(|held| held.text.clone()).collect());
        }
    }
    None
}

/// Every thread with its landing against the scanned branch-layer `files` -
/// the review read ships that content as `diff`, while an ordinary read scans
/// only the branch layer to place review threads anchored against the diff's
/// default branch and build their excerpts, and drops the hunks from `diff` -
/// and the hunk excerpt around a placed line. `branch_files` is `None` on a
/// read that skipped the scan or found no populated branch layer, which
/// leaves every thread unplaced and excerptless.
///
/// **Only a thread numbered against this diff's own base is placed.** A
/// whole-diff anchor records the base it was written against, and a
/// view's overlay opened against another target writes line numbers that
/// address unrelated code here (the placement refuses exactly that:
/// "line numbers against another base would anchor onto unrelated code"). A
/// thread from another base answers `None` - no landing - which the page
/// draws as itself rather than parking it on a guess.
fn reviewed_threads(
    threads: Vec<ReviewThread>,
    branch_files: Option<&[FileContent]>,
    default_branch: Option<&str>,
    whole: &WholeFiles,
) -> Vec<ReviewedThreadWire> {
    threads
        .into_iter()
        .map(|thread| {
            let home_base = default_branch == Some(thread.anchor.base_ref.as_str());
            let resolution = match (&thread.commit, branch_files) {
                (_, Some(files)) if home_base => {
                    // **A commit-scoped anchor's line counts in its own
                    // commit's numbering**, so the in-place shortcut is off
                    // for it: the landing has to be earned by content and
                    // neighbours (the resolver's own `trust_line_number`),
                    // which is what keeps the line from anchoring onto
                    // unrelated code here.
                    let trusted = thread.commit.is_none();
                    resolution_wire(&thread.anchor, files, trusted, trusted.then_some(whole))
                }
                _ => None,
            };
            let excerpt = match (&resolution, branch_files) {
                (Some(ThreadResolutionWire::Placed { line, .. }), Some(files))
                    if thread.commit.is_none() =>
                {
                    excerpt_around(&thread.anchor, files, *line)
                }
                _ => None,
            };
            ReviewedThreadWire { thread, resolution, excerpt }
        })
        .collect()
}

/// One whole file an anchor needed, and whether the read carried all of it.
#[derive(Clone)]
struct WholeFile {
    lines: Vec<String>,
    truncated: bool,
}

impl WholeFile {
    /// The content bytes this read holds, the measure the whole-file cache
    /// is bounded on.
    fn byte_len(&self) -> usize {
        self.lines.iter().map(String::len).sum()
    }
}

/// The whole files an anchor needed, one per `(path, side)`.
type WholeFiles = std::collections::HashMap<(String, ReviewSide), Arc<WholeFile>>;

/// One whole-file read's outcome, with the ceiling it was taken at and the
/// tick it was last stored or hit at.
struct WholeFileRead {
    ceiling: u64,
    file: Arc<WholeFile>,
    last_used: u64,
}

/// The whole-file cache's bounds for one seat's cached branch scan: the most
/// entries it keeps and the most whole-file content they may hold between
/// them. `MAX_TOTAL_BYTES` caps the scan's own diff content; the whole-file
/// reads taken to place anchors the hunks do not carry are held on that same
/// scale, so the cached reads cannot grow with every file review threads
/// have ever touched.
const WHOLE_FILE_CACHE_MAX_BYTES: usize = MAX_TOTAL_BYTES;
const WHOLE_FILE_CACHE_MAX_ENTRIES: usize = 16;

/// Whole-file resolution remembered beside a cached branch scan: each
/// old-side base's resolved merge-base and each successful `(rev, path)`
/// file read. A failed attempt is not cached, so a transient failure retries
/// on the next encode.
///
/// **Bounded per seat's cached scan**: at most `WHOLE_FILE_CACHE_MAX_ENTRIES`
/// reads holding `WHOLE_FILE_CACHE_MAX_BYTES` of whole-file content between
/// them, with the least-recently-used read evicted to fit a new one. A read
/// whose file alone exceeds the byte bound is not retained at all; the
/// encode that took it still receives it.
#[derive(Default)]
struct WholeFileCache {
    merge_bases: HashMap<String, String>,
    reads: HashMap<(String, String), WholeFileRead>,
    bytes: usize,
    tick: u64,
}

impl WholeFileCache {
    /// The cached read for `key` taken at `ceiling`, refreshing the entry's
    /// recency. The file is an `Arc` clone taken under the caller's brief
    /// lock.
    fn cached(&mut self, key: &(String, String), ceiling: u64) -> Option<Arc<WholeFile>> {
        let held = self.reads.get_mut(key)?;
        if held.ceiling != ceiling {
            return None;
        }
        let tick = self.tick.saturating_add(1);
        self.tick = tick;
        held.last_used = tick;
        Some(Arc::clone(&held.file))
    }

    /// Remember `file` for `key` at `ceiling`, keeping the cache within its
    /// entry and byte bounds. A read whose file exceeds the byte bound on
    /// its own is not retained; otherwise least-recently-used entries are
    /// evicted until the new entry fits.
    fn store(&mut self, key: (String, String), ceiling: u64, file: Arc<WholeFile>) {
        let bytes = file.byte_len();
        let previous = self.reads.remove(&key).map_or(0, |held| held.file.byte_len());
        self.bytes = self.bytes.saturating_sub(previous);
        if bytes > WHOLE_FILE_CACHE_MAX_BYTES {
            return;
        }
        while !self.reads.is_empty()
            && (self.reads.len() >= WHOLE_FILE_CACHE_MAX_ENTRIES
                || self.bytes.saturating_add(bytes) > WHOLE_FILE_CACHE_MAX_BYTES)
        {
            let oldest = self
                .reads
                .iter()
                .min_by_key(|(_, held)| held.last_used)
                .map(|(held_key, _)| held_key.clone());
            let Some(oldest) = oldest else {
                break;
            };
            let evicted = self.reads.remove(&oldest).map_or(0, |held| held.file.byte_len());
            self.bytes = self.bytes.saturating_sub(evicted);
        }
        let tick = self.tick.saturating_add(1);
        self.tick = tick;
        self.reads.insert(key, WholeFileRead { ceiling, file, last_used: tick });
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

/// At most this many distinct `(path, side)` files outside the hunks are read
/// per record encode. An ordinary read that skips the scan reads none; one
/// that scans the branch layer may read whole files for review threads
/// anchored against the diff's default branch outside its hunks. Once this
/// many distinct `(path, side)` files outside the hunks have been read,
/// further anchors answer from the bounded content rather than running an
/// unbounded pile of git subprocesses on every seat encode. Zero reads when
/// every anchor sits inside its hunks or no content was scanned.
const WHOLE_FILE_READS_PER_RECORD: usize = 8;

/// Whether any hunk of `files` carries `anchor.line` on the anchor's side.
///
/// **This is the rule that decides which authority answers**: a line the
/// hunks carry is placed there, and a line they do not carry is answered by
/// the whole file alone - never by a content match to some other hunk line
/// that happens to read the same.
fn line_carried(anchor: &ReviewAnchor, files: &[FileContent]) -> bool {
    files.iter().filter(|file| file.path == anchor.path).any(|file| {
        file.hunks.iter().any(|hunk| {
            hunk.lines.iter().any(|line| match anchor.side {
                ReviewSide::New => line.new_line == Some(anchor.line),
                ReviewSide::Old => line.old_line == Some(anchor.line),
            })
        })
    })
}

/// The whole files for the anchors no hunk carries a line for.
///
/// **A comment written on a revealed context line is outside the diff's
/// hunks by construction**, and the file it was written on is the whole
/// answer. The new side is numbered at the branch tip and the old side at
/// the merge-base, because the branch-ahead diff is a three-dot diff; an old
/// side read at the base's current tip would shift every line when the base
/// has advanced. A renamed file's old side is read at its old path. Only a
/// thread this record's own diff can draw is read for: another base's
/// thread, or a commit-scoped one whose line counts in its own commit, keeps
/// the resolver's answer. A read that fails leaves the anchor to the bounded
/// content, as before. `branch_files` is `None` on a read that skipped the
/// scan or found no populated branch layer, which needs no whole-file read
/// either. A cached branch-scan `entry` remembers each resolved merge-base
/// and each successful `(rev, path)` read, so an ordinary cache hit spawns no
/// git subprocess for a file it already read and the cache still holds; a
/// failed attempt is not remembered and retries on the next encode.
async fn whole_files_for(
    cwd: &std::path::Path,
    ceiling: u64,
    threads: &[ReviewThread],
    branch_files: Option<&[FileContent]>,
    default_branch: Option<&str>,
    // The revision the old side resolves against: the sha the diff was pinned
    // to when the read refreshed its base, else the ref's name. A pinned diff
    // read at the name's merge-base would place anchors against a base the
    // diff does not describe.
    base_rev: Option<&str>,
    // The cached branch-scan entry whose whole-file cache this read reuses,
    // when the branch scan was itself a cache hit or a fresh scan an ordinary
    // read keeps. `None` on a review read, which scans fresh every time.
    entry: Option<&BranchScanEntry>,
) -> WholeFiles {
    let Some(files) = branch_files else {
        return WholeFiles::new();
    };
    let mut whole = WholeFiles::new();
    // Resolved once per encode, and only if an old-side anchor asks for it.
    // **The attempt is remembered for the rest of this encode, not only its
    // success**: a base whose merge-base cannot be resolved must not cost one
    // resolve per anchor, and the read bound below never sees those attempts.
    // Only a resolved sha is cached, so a transient failure retries on the
    // next encode.
    let mut old_rev: Option<Option<String>> = None;
    let mut reads = 0_usize;
    let mut attempted: HashSet<(String, ReviewSide)> = HashSet::new();
    for thread in threads {
        let anchor = &thread.anchor;
        if thread.commit.is_some() || default_branch != Some(anchor.base_ref.as_str()) {
            continue;
        }
        let Some(file) = files.iter().find(|file| file.path == anchor.path) else {
            continue;
        };
        if line_carried(anchor, files) {
            continue;
        }
        let key = (anchor.path.clone(), anchor.side);
        if attempted.contains(&key) || reads >= WHOLE_FILE_READS_PER_RECORD {
            continue;
        }
        let (rev, path) = match anchor.side {
            ReviewSide::New => ("HEAD".to_owned(), file.path.clone()),
            ReviewSide::Old => {
                let Some(base) = base_rev.or(default_branch) else {
                    continue;
                };
                if old_rev.is_none() {
                    let cached = entry.and_then(|entry| {
                        let cache =
                            entry.whole.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        cache.merge_bases.get(base).cloned()
                    });
                    old_rev = Some(if let Some(found) = cached {
                        Some(found)
                    } else {
                        note_whole_file_work();
                        let found = merge_base(cwd, base).await;
                        if let (Some(entry), Some(found_sha)) = (entry, found.as_ref()) {
                            entry
                                .whole
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .merge_bases
                                .insert(base.to_owned(), found_sha.clone());
                        }
                        found
                    });
                }
                let Some(found) = old_rev.as_ref().and_then(|held| held.as_deref()) else {
                    continue;
                };
                (found.to_owned(), file.old_path.clone().unwrap_or_else(|| file.path.clone()))
            }
        };
        attempted.insert(key.clone());
        reads += 1;
        let read_key = (rev, path);
        let cached: Option<Arc<WholeFile>> = entry.and_then(|entry| {
            let mut cache = entry.whole.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.cached(&read_key, ceiling)
        });
        let read = if let Some(file) = cached {
            Some(file)
        } else {
            note_whole_file_work();
            let file = read_file_lines(cwd, &read_key.0, &read_key.1, ceiling)
                .await
                .ok()
                .map(|read| Arc::new(WholeFile { lines: read.lines, truncated: read.truncated }));
            if let (Some(entry), Some(file)) = (entry, file.as_ref()) {
                let mut cache =
                    entry.whole.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.store(read_key, ceiling, Arc::clone(file));
            }
            file
        };
        if let Some(file) = read {
            whole.insert(key, file);
        }
    }
    whole
}

/// One anchor placed against the bounded content this read scanned - the
/// review read ships that content as `diff`, while an ordinary read scans the
/// branch layer and drops the hunks. With `trusted` the line number is
/// evidence too, because the branch-ahead layer is the numbering the anchor
/// was written in - the same trust a view's overlay extends to its own home
/// scope. Untrusted, the placement is earned by content and neighbours alone.
///
/// `whole` is the file held for a line the hunks do not carry, and `None`
/// for a commit-scoped thread, whose numbering belongs to its own commit and
/// must not borrow the branch's read. A read cut before the anchored line
/// cannot answer, and answers no landing rather than `Gone`.
fn resolution_wire(
    anchor: &ReviewAnchor,
    files: &[FileContent],
    trusted: bool,
    whole: Option<&WholeFiles>,
) -> Option<ThreadResolutionWire> {
    let held = whole.and_then(|map| map.get(&(anchor.path.clone(), anchor.side)));
    let placed = if line_carried(anchor, files) {
        place_anchor_in_content(anchor, files, trusted)
    } else {
        match held {
            Some(file) => {
                let past_the_cut =
                    usize::try_from(anchor.line).is_ok_and(|line| line > file.lines.len());
                if file.truncated && past_the_cut {
                    return None;
                }
                place_anchor_in_lines_with(anchor, &file.lines, trusted)
            }
            // The whole file is the authority for a line the hunks do not
            // carry; without the read, the bounded content is the fallback.
            None => place_anchor_in_content(anchor, files, trusted),
        }
    };
    Some(match placed {
        AnchorPlacement::Placed { line, moved_from } => ThreadResolutionWire::Placed {
            line,
            // **A cross-scope landing names no `moved_from`**: the recorded
            // number counts in another scope's numbering, and naming it
            // beside a line of this one would be a number the reader cannot
            // place.
            moved_from: if trusted { moved_from } else { None },
        },
        AnchorPlacement::Outdated(reason) => ThreadResolutionWire::Outdated {
            reason: match reason {
                OutdatedReason::Gone => OutdatedReasonWire::Gone,
                OutdatedReason::Ambiguous { matches } => OutdatedReasonWire::Ambiguous { matches },
            },
        },
    })
}

/// [`resolution_wire`]'s twin for the seat tree: the placement the surface
/// already resolved against the seat's own working file crosses as-is -
/// the numbering is the anchor's home, so `moved_from` is always named
/// when there is one.
pub(crate) fn placement_wire(placement: AnchorPlacement) -> ThreadResolutionWire {
    match placement {
        AnchorPlacement::Placed { line, moved_from } => {
            ThreadResolutionWire::Placed { line, moved_from }
        }
        AnchorPlacement::Outdated(reason) => ThreadResolutionWire::Outdated {
            reason: match reason {
                OutdatedReason::Gone => OutdatedReasonWire::Gone,
                OutdatedReason::Ambiguous { matches } => OutdatedReasonWire::Ambiguous { matches },
            },
        },
    }
}

/// One turn, as a page carries it: the key the server named it by, and the
/// messages it ran as.
///
/// **The messages, not a drawing of them.** How a run of tool calls groups
/// inside a turn is a drawing decision, so it belongs to whoever draws; what
/// crosses is the turn's own boundary, and that stays here because the paging
/// contract is built on it - `more` asks for turns, and a page cuts on them
/// where it can.
///
/// **A turn larger than the page's budget is served in pieces**, each a
/// `TurnWire` of its own: the newest rows that fit, then the rest of it on the
/// page above, with the cursor naming the row a piece opened at. So a page can
/// carry a stretch inside a turn: below the window's floor a running turn's
/// older rows are one, a budget cut inside an over-budget turn is another, and
/// a piece is why a page can open on a tool result whose call sits on the page
/// above.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TurnWire {
    /// `None` when nothing named the turn: the key comes from a `Result`
    /// frame, and a conversation read from a transcript carries none. A page
    /// keeps the key on the piece that opens the turn where the turn has one
    /// and carries `None` on a piece cut out of the turn's middle; a
    /// `settled_turns` delta's pieces keep the rendered turn's key on every
    /// piece.
    pub key: Option<String>,
    /// The frames this turn ran as, which is the same shape the session
    /// record's `conversation` carries.
    pub messages: Vec<Value>,
}

/// One page of history: the newest turns, in conversation order, and the
/// handle that asks for the ones above them. **A turn over the page's byte
/// budget arrives as several of these**, newest piece first across pages.
pub struct Page {
    pub turns: Vec<TurnWire>,
    /// `None` means there is nothing above this page, which is the one case
    /// a client stops asking.
    pub cursor: Option<String>,
}

/// Where each turn opens, one entry per turn, and what names it.
///
/// **One message opens one turn**, so a user row carrying two blocks does not
/// put two boundaries at one index - which is what keeps a page's cut on a
/// turn boundary from preferring one of two openings at the same message.
fn opens_of(spans: &[TurnSpan]) -> Vec<(usize, Option<&str>)> {
    let mut opens: Vec<(usize, Option<&str>)> = Vec::with_capacity(spans.len());
    for span in spans {
        match opens.last_mut() {
            Some((at, key)) if *at == span.opens_at => {
                if key.is_none() {
                    *key = span.key.as_deref();
                }
            }
            _ => opens.push((span.opens_at, span.key.as_deref())),
        }
    }
    opens
}

/// The messages `from..to` as one turn, which is the shape both the session
/// record and a page carry.
///
/// **A task ending a call in this turn is owed rides along.** A client folds
/// one turn at a time, so an ending the CLI persisted in another turn is one
/// it cannot reach - and the notice opens a turn of its own, which puts it in
/// another turn whenever anything that does open one sits between. The row
/// the CLI wrote stays where it is and draws nothing; what is added is a frame
/// of its own, which is content of the wire's own type rather than a second
/// copy of a drawing.
fn turn_wire(
    messages: &[Message],
    from: usize,
    to: usize,
    key: Option<&str>,
    endings: &HashMap<String, TaskEnding>,
) -> TurnWire {
    let (mut turn, _rows) = turn_wire_rows(messages, from, to, key, endings);
    fold_counters(&mut turn.messages);
    turn
}

/// [`turn_wire`]'s frames, with the message row each came from - and counters
/// NOT yet folded.
///
/// **A page cut inside a turn needs the rows and the raw counters.** The
/// cursor names a message, and a piece of a turn opens on whatever frame the
/// byte budget kept rather than on the turn's opening row - so the served
/// frames have to answer which row their first one is. And a page's cut can
/// land inside a counter storm: the fold has to cover the piece's own counters
/// and nothing above its cut, or two pieces of one turn would each carry a
/// fold over the same counters and a client would sum both. So this answers
/// the frames as the CLI sent them after [`prune_repeats`], and the caller
/// folds what it serves ([`fold_counters`]).
fn turn_wire_rows(
    messages: &[Message],
    from: usize,
    to: usize,
    key: Option<&str>,
    endings: &HashMap<String, TaskEnding>,
) -> (TurnWire, Vec<Option<usize>>) {
    let mut frames: Vec<Value> =
        messages[from..to].iter().map(|message| frame_of(message, message.session_id())).collect();
    let mut rows: Vec<Option<usize>> = (from..to).map(Some).collect();
    for ending in owed_endings(messages, from, to, endings) {
        let forged = forged_ending(ending);
        frames.push(frame_of(&forged, forged.session_id()));
        rows.push(None);
    }
    prune_repeats(&mut frames, &mut rows);
    (TurnWire { key: key.map(str::to_owned), messages: frames }, rows)
}

/// One message as the page carries it, or the notice that says it will not.
///
/// **A failed encode used to cross as `Value::Null`**, and the fold reads
/// `type` off every frame - so the page threw on exactly the frame it could
/// not describe. The notice names the failure and draws in its place: nothing
/// is dropped, and nothing arrives as a value no reader can read. The warning
/// names the session the frame belongs to, which is the identity a reader of
/// the log can act on.
fn frame_of<T: Serialize>(value: &T, session: Option<&str>) -> Value {
    match serde_json::to_value(value) {
        Ok(frame) => frame,
        Err(error) => {
            tracing::warn!(
                event_name = "conversation_frame_unsent",
                session = session.unwrap_or("unknown"),
                error = %error,
                "a conversation frame could not be serialised; drawn as a notice instead",
            );
            serde_json::json!({
                "type": "system",
                "subtype": "forge_notice",
                "severity": "warning",
                "text": format!("a conversation frame could not be serialised: {error}"),
            })
        }
    }
}

/// Whether the frame is a thinking-token counter.
fn is_counter(frame: &Value) -> bool {
    frame["type"] == "system" && frame["subtype"] == "thinking_tokens"
}

/// The stamp a counter frame carries, when it carries one.
fn counter_stamp(frame: &Value) -> Option<&Value> {
    frame.get("timestamp").filter(|stamp| stamp.is_string())
}

/// The growth one counter frame stands for: one frame's delta, or a run's sum.
fn grown(frame: &Value) -> i64 {
    frame["estimated_tokens_delta"].as_i64().unwrap_or(0)
}

/// How many frames a counter stands for, itself included.
fn counted(frame: &Value) -> u64 {
    frame["folded_frames"].as_u64().unwrap_or(1)
}

/// The transient frames a TURN repeats, keyed by whose progress each reports.
///
/// **Only the latest copy of one speaks for the turn.** A reader folds a
/// `thinking_tokens` frame for its growth and its stamp and draws no row for
/// it; a `tool_progress` heartbeat carries the running call's elapsed time,
/// a sub-agent's `task_progress` tick says nothing its card does not, and a
/// `hook_progress` the run's latest state. Earlier copies of the same one say
/// nothing the page's reader can still use, so the page keeps the last of
/// each and drops the rest - a long agentic turn measured 1,669 counter
/// frames and 65 progress ticks of one turn's 1.31 MB (#3035).
///
/// **A frame the live path draws a row for is not pruned** (rule 25's parity).
/// A workflow's `task_progress` carries the whole phase tree on every tick and
/// the chat fold draws each one as its own row, so every tick is served; the
/// lifecycle frames (`task_started`, `task_updated`, `task_notification`, the
/// hook pair) are events whose every copy is a fact, and no rule here may drop
/// one. The `tool_progress` heartbeat is the one stated asymmetry: its live row
/// is the fold's provisional fallback rather than a face, the beat is an
/// elapsed-time snapshot whose latest subsumes the rest, and the live path
/// still crosses every beat - see `docs/book/src/socket.md`.
///
/// **Per owner rather than per kind**, because two runs of one kind are two
/// facts: a sub-agent's counters are its own (the chat fold skips them), two
/// calls keep their own clocks, and two hook runs keep their own progress.
///
/// A heartbeat names its call in `parent_tool_use_id` and suffixes its own id
/// (`...-heartbeat-3`); a beat without a parent falls back to the id minus the
/// suffix, so two beats of one call never read as two calls.
fn turn_transient_key(frame: &Value) -> Option<String> {
    if frame["type"] == "tool_progress" {
        let parent = frame
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty());
        let owner = if let Some(call) = parent {
            call.to_owned()
        } else {
            let beat = frame.get("tool_use_id").and_then(Value::as_str).unwrap_or_default();
            beat.split("-heartbeat-").next().unwrap_or_default().to_owned()
        };
        return Some(format!("tool_progress:{owner}"));
    }
    if frame["type"] != "system" {
        return None;
    }
    let subtype = frame.get("subtype").and_then(Value::as_str)?;
    let owner = match subtype {
        "thinking_tokens" => {
            frame.get("parent_tool_use_id").and_then(Value::as_str).unwrap_or_default()
        }
        "task_progress" => {
            // A workflow's tick is a drawn row on both paths: the phase tree
            // it carries is the only place that tree is drawn.
            if frame.get("workflow_progress").is_some_and(Value::is_array) {
                return None;
            }
            frame.get("task_id").and_then(Value::as_str).unwrap_or_default()
        }
        "hook_progress" => frame.get("hook_id").and_then(Value::as_str).unwrap_or_default(),
        _ => return None,
    };
    Some(format!("{subtype}:{owner}"))
}

/// The transient frames a PAGE repeats, which say the conversation's own state
/// rather than a turn's: `init` (the handshake), `status` (the status line),
/// `background_tasks_changed`, `commands_changed` and `vcs_state_changed`.
///
/// **Each is a snapshot, and each draws no row of its own** (all five are
/// named as plumbing by the client's own `SYSTEM_DRAWN_ELSEWHERE`, and the
/// two lists feed surfaces of their own). So one copy says everything on a
/// page: a seat whose five turns each carried a 17,482-byte `init` spent
/// 87 KB of its page on the same frame five times. Pruning
/// `vcs_state_changed` per page is intended: it is the working tree's state,
/// and the newest copy on the page is the state.
///
/// **Kept per page rather than per turn**, which is where the repetition is:
/// a turn's own progress belongs to the turn, but this is one state the page
/// states.
fn page_transient_kind(frame: &Value) -> Option<&'static str> {
    if frame["type"] != "system" {
        return None;
    }
    match frame.get("subtype").and_then(Value::as_str)? {
        "init" => Some("init"),
        "status" => Some("status"),
        "background_tasks_changed" => Some("background_tasks_changed"),
        "commands_changed" => Some("commands_changed"),
        "vcs_state_changed" => Some("vcs_state_changed"),
        _ => None,
    }
}

/// Serve the latest copy of each NON-COUNTER frame a turn repeats.
///
/// **Only the latest copy of one speaks for the turn.** A `tool_progress`
/// heartbeat carries the running call's elapsed time, a sub-agent's
/// `task_progress` tick says nothing its card does not, and a `hook_progress`
/// the run's latest state. Earlier copies of the same one say nothing the
/// page's reader can still use, so the piece keeps the last of each and drops
/// the rest - a long agentic turn measured 1,669 counter frames and 65
/// progress ticks of one turn's 1.31 MB (#3035).
///
/// **A frame the live path draws a row for is not pruned** (rule 25's parity).
/// A workflow's `task_progress` carries the whole phase tree on every tick and
/// the chat fold draws each one as its own row, so every tick is served; the
/// lifecycle frames (`task_started`, `task_updated`, `task_notification`, the
/// hook pair) are events whose every copy is a fact, and no rule here may drop
/// one. The `tool_progress` heartbeat is the one stated asymmetry: its live row
/// is the fold's provisional fallback rather than a face, the beat is an
/// elapsed-time snapshot whose latest subsumes the rest, and the live path
/// still crosses every beat - see `docs/book/src/socket.md`.
///
/// **Counters are not touched here.** Their fold is [`fold_counters`], which
/// runs on the frames a page actually serves, so a piece cut out of a turn
/// never carries a fold built over counters above its cut.
fn prune_repeats(frames: &mut Vec<Value>, rows: &mut Vec<Option<usize>>) {
    let mut latest: HashMap<String, usize> = HashMap::new();
    for (at, frame) in frames.iter().enumerate() {
        if let Some(key) = turn_transient_key(frame)
            && !is_counter(frame)
        {
            latest.insert(key, at);
        }
    }
    let held = std::mem::take(frames);
    let held_rows = std::mem::take(rows);
    let mut kept_frames: Vec<Value> = Vec::with_capacity(held.len());
    let mut kept_rows: Vec<Option<usize>> = Vec::with_capacity(held.len());
    for (at, frame) in held.into_iter().enumerate() {
        // Only a key this pass collected is a copy behind its latest; a
        // counter's key is not, and counters are not this pass's to drop.
        if let Some(key) = turn_transient_key(&frame)
            && latest.get(&key).is_some_and(|&last| last != at)
        {
            continue;
        }
        kept_frames.push(frame);
        kept_rows.push(held_rows[at]);
    }
    *frames = kept_frames;
    *rows = kept_rows;
}

/// Fold thinking counters into one frame per dispatch, over exactly the frames
/// passed in.
///
/// **A counter is a DELTA, not a snapshot**, so earlier copies cannot just be
/// dropped: their growth is summed into the one that survives, with
/// `folded_frames` and `folded_from` naming the range it covers - the same
/// exchange the client's live fold already merges (`batch::merge`). A reader
/// that sums `estimated_tokens_delta` reads the same figure as over the frames
/// folded.
///
/// **The frames passed are the ones served**, which is what keeps a split
/// turn's accounting whole: a piece's fold covers that piece's own counters
/// and starts at the first counter the piece carries, so two pieces' folds are
/// disjoint and a client summing both reads the turn's true growth.
///
/// **Frames that OPEN on counters keep that whole leading run as it came.**
/// The window's front can cut inside a running turn, so a page can open
/// mid-storm: a client that holds the same run live dedupes counters by their
/// own ids and pairs a page to its held copy by the run's stamps. A fold over
/// part of the run would be neither carried by the held raw counters nor cover
/// them - the client's containment check would count both - so the run is
/// served raw and the counters after the first non-counter frame are the ones
/// folded.
///
/// **A counter group with a frame that carries no stamp is left whole.** The
/// coverage a landing reads is a stamp range: frames that cannot be placed
/// cannot be claimed by one frame without a client double-counting counters it
/// already holds, so the group is served as it came.
fn fold_counters(frames: &mut Vec<Value>) {
    // The newest copy of each counter run, and what the copies before it add
    // up to.
    struct Fold {
        delta: i64,
        count: u64,
        from: Option<Value>,
        stamped: bool,
    }
    let mut latest: HashMap<String, usize> = HashMap::new();
    let mut folds: HashMap<String, Fold> = HashMap::new();
    // How many counters the frames OPEN on: a window's front cut can land
    // inside a running turn's storm, and that run is served as it came (see
    // the doc above).
    let mut leading = 0usize;
    while frames.get(leading).is_some_and(is_counter) {
        leading += 1;
    }
    for (at, frame) in frames.iter().enumerate() {
        if !is_counter(frame) {
            continue;
        }
        let Some(key) = turn_transient_key(frame) else {
            continue;
        };
        latest.insert(key.clone(), at);
        if at < leading {
            continue;
        }
        let fold = folds.entry(key).or_insert_with(|| Fold {
            delta: 0,
            count: 0,
            from: None,
            stamped: true,
        });
        fold.delta = fold.delta.saturating_add(grown(frame));
        fold.count = fold.count.saturating_add(counted(frame));
        if fold.from.is_none() {
            fold.from = frame.get("folded_from").or_else(|| counter_stamp(frame)).cloned();
        }
        fold.stamped = fold.stamped && counter_stamp(frame).is_some();
    }

    let held = std::mem::take(frames);
    let mut kept_frames: Vec<Value> = Vec::with_capacity(held.len());
    for (at, mut frame) in held.into_iter().enumerate() {
        if is_counter(&frame)
            && let Some(key) = turn_transient_key(&frame)
        {
            let foldable = folds.get(&key).is_some_and(|fold| fold.stamped);
            let last = latest.get(&key).copied().unwrap_or(at);
            if last != at {
                // A group that cannot be placed is served as it came, and so
                // is the run the frames open on; any other earlier copy goes.
                if !foldable || at < leading {
                    kept_frames.push(frame);
                }
                continue;
            }
            if let Some(fold) = folds.get(&key)
                && fold.stamped
                && fold.count > 1
                && let Some(object) = frame.as_object_mut()
            {
                if let Some(from) = fold.from.clone() {
                    object.insert("folded_from".to_owned(), from);
                }
                object.insert("estimated_tokens_delta".to_owned(), Value::from(fold.delta));
                object.insert("folded_frames".to_owned(), Value::from(fold.count));
            }
        }
        kept_frames.push(frame);
    }
    *frames = kept_frames;
}

/// Drop the page-transient frames behind the one copy a page keeps.
///
/// `seen` is what the pieces already served (newer than this one) hold, and a
/// kind it names is one this piece has nothing to add to. Inside the piece the
/// LAST copy of an unseen kind is the one kept, so a turn carrying two
/// handshakes still serves one. The rows move with their frames, so a page cut
/// inside a turn still knows which message each kept frame came from.
fn retain_page_transients(
    frames: &mut Vec<Value>,
    rows: &mut Vec<Option<usize>>,
    seen: &HashSet<&'static str>,
) {
    let mut latest: HashMap<&'static str, usize> = HashMap::new();
    for (at, frame) in frames.iter().enumerate() {
        if let Some(kind) = page_transient_kind(frame) {
            latest.insert(kind, at);
        }
    }
    let held = std::mem::take(frames);
    let held_rows = std::mem::take(rows);
    let mut kept_frames = Vec::with_capacity(held.len());
    let mut kept_rows = Vec::with_capacity(held.len());
    for (at, (frame, row)) in held.into_iter().zip(held_rows).enumerate() {
        if let Some(kind) = page_transient_kind(&frame)
            && (seen.contains(&kind) || latest.get(&kind).copied() != Some(at))
        {
            continue;
        }
        kept_frames.push(frame);
        kept_rows.push(row);
    }
    *frames = kept_frames;
    *rows = kept_rows;
}

/// The page-transient kinds `frames` carry, for a piece the page keeps.
fn page_transient_kinds(frames: &[Value]) -> HashSet<&'static str> {
    frames.iter().filter_map(page_transient_kind).collect()
}

/// The keys a client actually draws out of a structured record: a mutation's
/// patch and its outside-edit mark, a question's answers and the notes typed
/// beside them.
const DRAWN_RECORD_KEYS: [&str; 4] = ["structuredPatch", "userModified", "answers", "annotations"];

/// What the cap did to one served record, for the log line beside it.
#[derive(Clone)]
pub(crate) struct RecordCap {
    /// The record's size before the cap saw it.
    pub bytes: usize,
    /// The keys the served record kept, empty when the marker replaced it.
    pub kept: String,
}

/// One frame the cap bounded: its place in the turn, the call it answers and
/// what the cap did - so a page cut below the frame can drop its report.
type CappedFrame = (usize, Option<String>, RecordCap);

/// The record reduced to `keys`, or `None` when it holds none of them.
fn reduced_to(record: &Value, keys: &[&str]) -> Option<Value> {
    let held = record.as_object()?;
    let mut kept = serde_json::Map::new();
    for key in keys {
        if let Some(value) = held.get(*key) {
            kept.insert((*key).to_owned(), value.clone());
        }
    }
    (!kept.is_empty()).then_some(Value::Object(kept))
}

/// Whether a value serialises into the cap.
fn fits(record: &Value, cap: usize) -> bool {
    serde_json::to_string(record).is_ok_and(|text| text.len() <= cap)
}

/// Bound one served `tool_use_result` to `cap` bytes (#2374).
///
/// **The record is REDUCED before it is dropped, and the reduction is
/// staged**: the drawn keys together first, then the one key that carries the
/// row's own drawing - a question's `answers`, an edit's `structuredPatch`.
/// A question whose typed notes are what pushed it over keeps its answer and
/// loses only the notes, so it draws as the card it was, exactly as the live
/// frame does. The bare marker is the last resort; `userModified` rides it
/// because the row's outside-edit mark reads it.
///
/// `Some` says the record was over the cap, and what it kept, so the caller
/// can log what the served page left out.
pub(crate) fn cap_tool_record(record: &mut Value, cap: usize) -> Option<RecordCap> {
    if cap == usize::MAX {
        return None;
    }
    let Ok(text) = serde_json::to_string(&*record) else {
        return None;
    };
    if text.len() <= cap {
        return None;
    }
    let bytes = text.len();
    let stages: [&[&str]; 3] = [&DRAWN_RECORD_KEYS, &["answers"], &["structuredPatch"]];
    for keys in stages {
        let Some(reduced) = reduced_to(record, keys) else {
            continue;
        };
        if !fits(&reduced, cap) {
            continue;
        }
        let kept = reduced
            .as_object()
            .map(|held| held.keys().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_default();
        *record = reduced;
        return Some(RecordCap { bytes, kept });
    }
    let mut marker = serde_json::json!({ "omitted": true, "bytes": bytes });
    if record.get("userModified").and_then(Value::as_bool) == Some(true) {
        marker["userModified"] = Value::Bool(true);
    }
    *record = marker;
    Some(RecordCap { bytes, kept: String::new() })
}

/// Say what the cap did to an executed call's record (#2374).
///
/// Debug, because a bounded page is forge working as intended rather than a
/// problem of its own - and named by seat and call, so "where did this payload
/// go" is answered by one line rather than by a reproduction.
fn log_record_cap(seat: &SessionSlot, id: Option<&str>, cap: usize, report: &RecordCap) {
    tracing::debug!(
        event_name = "tool_record_capped",
        slot = %seat.display(),
        tool_use_id = id.unwrap_or(""),
        bytes = report.bytes,
        cap,
        kept = %report.kept,
        disposition = if report.kept.is_empty() { "omitted" } else { "reduced" },
        "a served page bounded an executed tool call's record; the call ran and the transcript \
         keeps the whole record, and [server] tool_record_cap_kb = 0 serves it whole",
    );
}

/// Bound every frame's `tool_use_result` in a page about to be SERVED (#2374).
///
/// **Only what a client is served is bounded; the transcript and the visible
/// `tool_result` block are untouched.** The structured record is drawn only
/// for mutations and questions - everything else is parsed and kept for
/// nothing - and one seat's mailbox records made a single page 70 MB, so the
/// page caps the record by `[server] tool_record_cap_kb` and leaves a marker
/// the client draws where it would have read the record. `usize::MAX` (the
/// `0` key) serves records whole.
pub(crate) fn cap_tool_records(turns: &mut [TurnWire], cap: usize, seat: &SessionSlot) {
    for turn in turns {
        for (_, id, report) in cap_turn(turn, cap) {
            log_record_cap(seat, id.as_deref(), cap, &report);
        }
    }
}

/// [`cap_tool_records`] for one turn, answering what it bounded, the frame it
/// bounded and the call each belongs to rather than logging it here.
///
/// **A caller that may not serve the frame must be able to drop the report**:
/// a page cut to a byte budget bounds the records it MEASURES, and a frame the
/// cut drops (or a piece of an oversized turn) is never served - so only the
/// reports of served frames are logged.
fn cap_turn(turn: &mut TurnWire, cap: usize) -> Vec<CappedFrame> {
    if cap == usize::MAX {
        return Vec::new();
    }
    let mut reports = Vec::new();
    for (at, frame) in turn.messages.iter_mut().enumerate() {
        // The call's own id, read off the result block that answers it, so
        // the line names the exact call a reader can find in the transcript.
        let id = frame
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(Value::as_array)
            .and_then(|blocks| {
                blocks.iter().find_map(|block| {
                    block.get("tool_use_id").and_then(Value::as_str).map(str::to_owned)
                })
            });
        if let Some(result) = frame.get_mut("tool_use_result")
            && let Some(report) = cap_tool_record(result, cap)
        {
            reports.push((at, id, report));
        }
    }
    reports
}

/// Hand the window's floor back as a page's cursor when the page opens on the
/// window's front (#2420).
///
/// **The window's own start is not the history's**: a page cut there carries
/// no handle of its own while the history above it begins at the floor. Both
/// a `more` answer and the session record serve that page, and both must hand
/// the same handle back or a client reads the history above as ended.
pub(crate) fn floor_cursor(page: &mut Page, dropped: usize) {
    if page.cursor.is_none() && dropped > 0 {
        page.cursor = Some(dropped.to_string());
    }
}

/// The same bound on a live frame's record, before it goes to a client
/// (#2374): a reload and a live frame draw the same record or the marker.
pub(crate) fn cap_message_record(msg: &mut Message, cap: usize, seat: &SessionSlot) {
    if let Message::User { tool_use_result: Some(record), message, .. } = msg {
        let id = message.content.iter().find_map(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. }
            | ContentBlock::ServerToolResult { tool_use_id, .. } => Some(tool_use_id.to_owned()),
            _ => None,
        });
        if let Some(report) = cap_tool_record(record, cap) {
            log_record_cap(seat, id.as_deref(), cap, &report);
        }
    }
}

/// The endings that name a call this turn holds and that the turn does not
/// already carry.
fn owed_endings<'a>(
    messages: &[Message],
    from: usize,
    to: usize,
    endings: &'a HashMap<String, TaskEnding>,
) -> Vec<&'a TaskEnding> {
    let calls = call_ids(&messages[from..to]);
    endings
        .values()
        .filter(|ending| !(from..to).contains(&ending.at))
        .filter(|ending| calls.contains(ending.call.as_str()))
        .collect()
}

/// The call ids these frames make, collected in one pass so each ending's
/// membership test is O(1) rather than a rescan of the slice per ending.
fn call_ids(messages: &[Message]) -> HashSet<&str> {
    let mut calls = HashSet::new();
    for message in messages {
        let Message::Assistant { message: envelope, .. } = message else {
            continue;
        };
        for block in &envelope.content {
            if let ContentBlock::ToolUse { id, .. } | ContentBlock::ServerToolUse { id, .. } = block
            {
                calls.insert(id.as_str());
            }
        }
    }
    calls
}

/// The notice as a frame of its own, for the turn that holds the call it ends.
///
/// Forged rather than read off the wire, like the turn a delivery draws as:
/// the CLI wrote this ending into a row of its own, and this is that ending
/// delivered where a per-turn fold can see it. It carries no `uuid`, because
/// the CLI mints the transcript's id for its own row and nothing here may
/// invent one that disagrees with it.
fn forged_ending(ending: &TaskEnding) -> Message {
    Message::User {
        message: UserEnvelope {
            role: "user".to_owned(),
            content: vec![crate::transcript::notice_block(&ending.text)],
            extras: serde_json::Map::new(),
        },
        session_id: String::new(),
        parent_tool_use_id: None,
        uuid: None,
        tool_use_result: None,
        timestamp: None,
        synthetic: false,
        extras: serde_json::Map::new(),
    }
}

/// The message range of every turn `spans` names, in conversation order, each
/// with what names it.
///
/// **The one place a turn's boundaries are computed.** The session record
/// carries every turn and a page carries a window of them, and a second
/// computation is how the two would come to disagree about what a turn is.
/// Ranges rather than turns, so a page renders the window it keeps instead of
/// every turn the conversation holds.
fn turn_ranges<'a>(
    messages: &[Message],
    spans: &'a [TurnSpan],
) -> Vec<(usize, usize, Option<&'a str>)> {
    let opens = opens_of(spans);
    // **A conversation can hold no turn at all**, and a client folds turns, so
    // it rides one instead of none. A session whose only rows are shapes the
    // fold opens nothing at - an interrupt marker, a body no call holds, an
    // agent's ending whose dispatch row is outside the window - is the case;
    // handing a client no turns would leave the whole of it unreachable, which
    // is exactly what a page's `None` cursor stops it asking for.
    if opens.is_empty() {
        return if messages.is_empty() { Vec::new() } else { vec![(0, messages.len(), None)] };
    }
    // A frame above the first turn - an assistant or system row, a delivery
    // the CLI pressed into a running turn - comes before it, so the first turn
    // carries it. Leaving it above would put it where no walk reaches.
    (0..opens.len())
        .map(|at| {
            let from = if at == 0 { 0 } else { opens[at].0 };
            let to = opens.get(at + 1).map_or(messages.len(), |&(open, _)| open);
            (from, to, opens[at].1)
        })
        .collect()
}

/// `messages` as the whole turns `rendered` names, in conversation order.
///
/// The fold's own answer is what a caller passes, so the endings it read ride
/// along rather than being searched for again here.
pub fn all_turns(messages: &[Message], rendered: &Rendered) -> Vec<TurnWire> {
    turn_ranges(messages, &rendered.turns)
        .into_iter()
        .map(|(from, to, key)| turn_wire(messages, from, to, key, &rendered.endings))
        .collect()
}

/// Slice a conversation into turns, newest first.
///
/// **The fold is what says where a turn begins** - the span `render` reports,
/// in message terms. A page held to a byte budget serves a turn over it in
/// pieces, each opening where the page above ended; slicing on a count of
/// messages instead would cut a turn at a place no handle names, which is the
/// breakage the design exists to avoid.
///
/// **The cursor errs toward OVERLAP, never toward a gap.** A client asking
/// for more may be handed a turn it already has - it keys its turns and drops
/// the repeats - but never a HOLE, which is history it has no way to ask for
/// again.
///
/// **The cursor is a POSITION, not a name, and the reason is a fact about the
/// read rather than a preference.** A turn's name is its key, and the fold
/// builds one only from a `Message::Result` frame - while a conversation read
/// from a transcript carries none: `SessionMessageKind` is `User | Assistant |
/// System` with no Result kind, and the replay synthesizer never emits one. So
/// a keyed cursor is `None` on every page of every transcript-derived
/// conversation, and a client reading `None` as "nothing above" stops after
/// the first page. The message the page's first turn opens at is the one thing
/// that always names it.
///
/// **`dropped` is the base that position is measured from** - the messages the
/// held conversation has lost off the front, or the positive base a rebuilt
/// tail carries for a front it cannot count below - and it is what makes the
/// position survive a drop: the held list is renumbered by one and the
/// conversation is not, so a page carries the conversation's numbering and
/// this is the offset between the two.
///
/// **The cursor precondition [`page_within`] states applies here too**: a
/// cursor at or under `dropped` is the `more` walk's to answer below the
/// floor, and handing one to this page gets an empty page with no cursor.
pub fn page(
    messages: &[Message],
    rendered: &Rendered,
    dropped: usize,
    dropped_thinking: i64,
    before: Option<&str>,
    turns: u32,
) -> Page {
    page_within(
        messages,
        rendered,
        dropped,
        dropped_thinking,
        before,
        turns,
        usize::MAX,
        "page",
        None,
    )
}

/// [`page`], with the turns it carries held to `budget` bytes.
///
/// **A page of twenty turns is unbounded in bytes**, and the first page is
/// what a seat switch waits on: a few large turns made one 5 MB, which is
/// seconds over a network and milliseconds locally. A `more` answer is held
/// the same way (`[server] more_page_cap_kb`): one large turn crossed whole
/// and a single page could be tens of megabytes. So the newest page is cut
/// where the budget runs out. The handle it carries is the row the first kept
/// piece opened at, so `more` walks the history above it as it always did.
///
/// **A page is cut on turn boundaries, and inside one only when that turn
/// alone is over the whole budget.** A client draws turns, and a turn handed
/// over with no handle to the rest of it is one it cannot place - but a turn
/// over the budget served whole is the page spending the reader's fold on it,
/// which is what cut the history above the Playground orchestrator's 1.31 MB open turn
/// (#3035). So a turn that fits is served whole, and one that does not is
/// served in pieces: the newest frames that fit, then the rest of it on the
/// page above, then the history above that. The cursor names the row the page
/// starts at, which for such a page is a row inside the turn.
///
/// **The bytes counted are the bytes SERVED**: a turn is pruned of the
/// transient frames it repeats and its records are bounded by `cap` before it
/// is measured, so the page's size follows what the client receives rather
/// than what the transcript holds. A storm of counters
/// or a repeated handshake cannot spend the budget history needs, and one
/// `init` frame is carried per page rather than one per turn.
///
/// **A page is never empty.** A budget under one frame serves that frame: an
/// empty page carries `cursor: null`, which a client reads as the end of the
/// history. `usize::MAX` is no budget.
///
/// **A cursor at or under `dropped` is not this function's to answer.** The
/// `more` walk intercepts those and reads the transcript below the window's
/// oldest row (`below_the_floor`), which is what lets `dropped` be a base a
/// copy cannot count from. Handed one here, `named - dropped` is zero or
/// under and the page comes back empty with no cursor, which a client reads as
/// the end of the history.
///
/// `budget_key` is the `forge.toml` key the budget came from, named on a cut:
/// two caps share the default, and a line that did not say which one moved
/// would mislead.
pub fn page_within(
    messages: &[Message],
    rendered: &Rendered,
    dropped: usize,
    dropped_thinking: i64,
    before: Option<&str>,
    turns: u32,
    budget: usize,
    budget_key: &'static str,
    cap: Option<(usize, &SessionSlot)>,
) -> Page {
    // A page of no turns ends where it began: its cursor would name the row it
    // already opened at, so a client walking back would ask for the same page
    // forever.
    let turns = turns.max(1) as usize;
    let ranges = turn_ranges(messages, &rendered.turns);

    // Where the page ENDS, in the conversation's own numbering: a cursor names
    // the row the page above it BEGAN at, so this page finishes where that one
    // started and the two meet exactly.
    //
    // **A cursor can name a row inside a turn**, which is what a page cut
    // inside an oversized turn hands back. `dropped` is the base the cursor is
    // measured from, so a cursor written before a drop still names the row it
    // meant. **A cursor at or under the base never arrives here**: the `more`
    // walk intercepts those and answers them from the transcript by the
    // window's oldest row (`below_the_floor`), which is what makes any
    // positive base exact for a copy that cannot count below its front. A
    // caller that bypasses that routing and hands one here gets an empty page
    // with no cursor; one naming a row this conversation does not have keeps
    // the fallback it always had.
    let end = match before.and_then(|cursor| cursor.parse::<usize>().ok()) {
        None => messages.len(),
        Some(named) => match named.checked_sub(dropped) {
            None => 0,
            Some(started) => started.min(messages.len()),
        },
    };

    // Newest first while they are built, reversed at the end.
    let mut pieces: Vec<TurnWire> = Vec::new();
    let mut total = 0usize;
    let mut at = end;
    let mut first_row = end;
    let mut cut_by_budget = false;
    // The page-transient kinds a newer piece already carried: one `init`, one
    // `status` and so on per page, whichever turn they land in.
    let mut seen: HashSet<&'static str> = HashSet::new();

    while pieces.len() < turns && at > 0 {
        // Only the window is rendered: building every turn to keep a few of
        // them would walk and encode the whole conversation on a path a reader
        // hits while scrolling.
        let Some((from, _to, key)) = range_holding(&ranges, at) else { break };
        let (mut piece, mut rows) = turn_wire_rows(messages, from, at, key, &rendered.endings);
        // The page is served bounded, so it is measured bounded. The pruning
        // runs before the cap so a report's frame index is the index the cut
        // reads, and only the reports of served frames are logged. The counters
        // are folded on a probe because the piece may be split below: the fold
        // a piece serves must cover its own frames and no more.
        retain_page_transients(&mut piece.messages, &mut rows, &seen);
        let reports = cap.map_or_else(Vec::new, |(cap, _)| cap_turn(&mut piece, cap));
        let mut probe = piece.messages.clone();
        fold_counters(&mut probe);
        let bytes = wire_len(&TurnWire { key: piece.key.clone(), messages: probe });
        if budget != usize::MAX {
            let fits = total.saturating_add(bytes) <= budget;
            if !fits && !pieces.is_empty() {
                cut_by_budget = true;
                break;
            }
            if !fits {
                // The newest piece alone is over the budget: serve the newest
                // frames of it that fit, so the reader's fold is bounded and
                // the rows above it are askable.
                let Some((served, start_row, kept)) =
                    cut_piece(&piece, &rows, reports, budget, false)
                else {
                    break;
                };
                cut_by_budget = true;
                if let Some((cap, seat)) = cap {
                    for (_, id, report) in kept {
                        log_record_cap(seat, id.as_deref(), cap, &report);
                    }
                }
                seen.extend(page_transient_kinds(&served.messages));
                total = wire_len(&served);
                first_row = start_row;
                pieces.push(served);
                at = start_row;
                continue;
            }
        }
        if let Some((cap, seat)) = cap {
            for (_, id, report) in reports {
                log_record_cap(seat, id.as_deref(), cap, &report);
            }
        }
        fold_counters(&mut piece.messages);
        seen.extend(page_transient_kinds(&piece.messages));
        total = total.saturating_add(bytes);
        first_row = from;
        pieces.push(piece);
        at = from;
    }

    // **The debt rides the page that serves the turn's first counter.** The
    // window can drop counters off the front and fold their growth into the
    // first counter it keeps (`dropped_thinking`); the page that carries that
    // counter is where the figure belongs, and a piece cut above it is not
    // that page - so the debt is applied by whichever page's row range
    // contains the turn's first counter, and by no other.
    let debt_row = ranges.last().and_then(|&(from, to, _)| {
        (from..to).find(|&row| matches!(messages[row], Message::ThinkingTokens { .. }))
    });

    // The debt belongs to the conversation's newest turn, and is folded into
    // the first counter the page serves from it, so a client's own fold sums
    // the whole turn.
    if dropped_thinking != 0
        && debt_row.is_some_and(|row| first_row <= row && row < end)
        && let Some(counter) = pieces
            .iter_mut()
            .flat_map(|turn| turn.messages.iter_mut())
            .find(|frame| is_counter(frame))
    {
        let total = grown(counter).saturating_add(dropped_thinking);
        if let Some(object) = counter.as_object_mut() {
            object.insert("estimated_tokens_delta".to_owned(), Value::from(total));
        }
    }

    // **The cut is named where it happens.** A page that stopped at its budget
    // is not a page that ran out of history: its cursor is what says the rows
    // above it are still askable, and a reader of the log should not have to
    // tell a short page from a finished walk.
    if let Some((_, seat)) = cap.filter(|_| cut_by_budget) {
        tracing::debug!(
            event_name = "page_cut_by_budget",
            slot = %seat.display(),
            budget_key,
            budget,
            pieces_kept = pieces.len(),
            turns_available =
                ranges.iter().filter(|(from, to, _)| *from < end && *to > first_row).count(),
            "the page stopped at its byte budget; its cursor names the rows above it",
        );
    }

    // `None` is the real "nothing above this page": a page already opening on
    // the conversation's first row has nothing to walk back to, and that is
    // the one case a client stops asking.
    let cursor = if first_row == 0 {
        None
    } else {
        // Written back into the conversation's numbering, which is the
        // numbering the client hands it back in.
        Some(first_row.saturating_add(dropped).to_string())
    };

    pieces.reverse();
    Page { turns: pieces, cursor }
}

/// The rows a turn end settled, folded as a page folds them and bounded to
/// the same byte budget.
///
/// `from` and `to` are where the turn-end frame's span sat in the
/// conversation's own numbering (`dropped + index`). Only the rows inside
/// `[from, to)` are served: each rendered turn overlapping the span
/// contributes the part of itself that lies in the span (from its opening row
/// when it opened inside the span, or from the span's start when it opened
/// before it) through to its end clipped at `to`, keeping the rendered turn's
/// key so the client attaches the rows to the turn it already holds. A
/// rendered turn can span several Results and so several turn-end frames;
/// each frame's delta serves only the rows after the previous span's end. A
/// span over `budget` keeps its newest pieces, as `page_within` keeps a
/// page's.
#[cfg(test)]
pub(crate) fn settled_within(
    messages: &[Message],
    rendered: &Rendered,
    dropped: usize,
    dropped_thinking: i64,
    from: usize,
    to: usize,
    budget: usize,
    cap: Option<(usize, &SessionSlot)>,
) -> Vec<TurnWire> {
    SettledSnapshot::from_parts(messages, rendered, dropped, dropped_thinking, from, to)
        .build(budget, cap)
}

/// One turn-end span's rows and fold data, copied out from under the
/// conversation's lock so the fold and serialisation run without holding it.
pub(crate) struct SettledSnapshot {
    /// The span's messages, renumbered from zero: local row `i` is the
    /// conversation's row `start + i`.
    messages: Vec<Message>,
    /// The fold's turn spans and endings for that slice, with every rendered
    /// turn overlapping the span clipped to it and keyed as the fold named it.
    rendered: Rendered,
    /// The cut's dropped thinking debt. The debt belongs to the conversation's
    /// newest turn and is paid onto the first counter the turn serves; the
    /// snapshot carries it so `build` can pay it when this span is the one
    /// that holds that counter.
    dropped_thinking: i64,
    /// The newest rendered turn's first thinking counter, in this slice's
    /// numbering, when it lies in the span. `None` when the debt belongs to
    /// another span: a counter for the same turn lies earlier than this span
    /// (an earlier span already serves the turn's first counter), or the
    /// span holds no counter. `build` pays the debt onto the first served
    /// counter only when `debt_row` is set and survives the cut.
    debt_row: Option<usize>,
}

/// What reading one turn-end span off a conversation answered.
pub(crate) enum SettledRead {
    /// The copy's stream epoch is not the epoch the turn-end frame was minted
    /// in: a reseed moved the copy before the span was read.
    StaleEpoch,
    /// The copy is the frame's epoch but no longer holds a span for its seq.
    MissingSpan,
    /// The snapshot, with the copy generation it was read under.
    Ready(SettledSnapshot, u64),
}

impl SettledSnapshot {
    /// Copy the rows and fold data one turn-end span settles out of
    /// `conversation` at stream epoch `epoch`, refusing a copy that has moved
    /// to another epoch.
    ///
    /// **Nothing but this copy happens under the conversation's lock**, so a
    /// delta's fold and serialisation never block the stream fold on the
    /// seat's `Held::lock`. The copy's epoch and generation are read on the
    /// same lock acquisition as the span, so a reseed cannot interleave.
    pub(crate) fn of(conversation: &Conversation, seq: u64, epoch: u64) -> SettledRead {
        if conversation.stream_epoch() != epoch {
            return SettledRead::StaleEpoch;
        }
        let generation = conversation.generation();
        let Some((from, to)) = conversation.turn_end_span(seq) else {
            return SettledRead::MissingSpan;
        };
        SettledRead::Ready(
            Self::from_parts(
                conversation.messages(),
                conversation.rendered(),
                conversation.dropped(),
                conversation.dropped_thinking(),
                from,
                to,
            ),
            generation,
        )
    }

    /// Build the snapshot for an absolute span `from..to`.
    fn from_parts(
        messages: &[Message],
        rendered: &Rendered,
        dropped: usize,
        dropped_thinking: i64,
        from: usize,
        to: usize,
    ) -> Self {
        let start = from.saturating_sub(dropped).min(messages.len());
        let end = to.saturating_sub(dropped).min(messages.len());
        if end <= start {
            return Self {
                messages: Vec::new(),
                rendered: Rendered { turns: Vec::new(), endings: HashMap::new() },
                dropped_thinking: 0,
                debt_row: None,
            };
        }
        // Only the span's rows are copied. Its turns are the rendered turns
        // clipped to the slice: a turn that opened before the span starts the
        // slice at zero with its own key, and a turn that runs past the span
        // ends where the slice does. The clip walks only the turns that
        // overlap the span rather than rebuilding every range.
        let slice_messages = messages[start..end].to_vec();
        let turns = clipped_turns(&rendered.turns, messages.len(), start, end);
        let calls = call_ids(&slice_messages);
        // Only endings the slice can reach ride along: one whose row lies in
        // the span (remapped to slice numbering) and one whose call appears in
        // the slice (kept with `at` outside the slice so the turn builder
        // forges the ending into the turn holding that call). An ending that
        // is neither is one no turn built from this slice can read.
        let endings: HashMap<String, TaskEnding> = rendered
            .endings
            .iter()
            .filter(|(_, ending)| {
                (ending.at >= start && ending.at < end) || calls.contains(ending.call.as_str())
            })
            .map(|(call, ending)| {
                let at = if ending.at >= start && ending.at < end {
                    ending.at - start
                } else {
                    usize::MAX
                };
                (
                    call.clone(),
                    TaskEnding {
                        call: ending.call.clone(),
                        status: ending.status,
                        summary: ending.summary.clone(),
                        text: ending.text.clone(),
                        at,
                    },
                )
            })
            .collect();
        let debt_row = if dropped_thinking != 0 && !messages.is_empty() {
            // The conversation's newest turn, as `turn_ranges` ends it: from
            // the last rendered open (or zero when it is the only turn) to the
            // window's end. The debt rides the span holding that turn's FIRST
            // counter, as the page pays it. Keeping the scan slice-proportional:
            // first look for a counter before this span (it belongs to an
            // earlier span), then scan only the span's part of the turn.
            let last_from = if rendered.turns.is_empty() {
                0
            } else {
                let last_open = rendered.turns.last().map_or(0, |turn| turn.opens_at);
                let last_group = rendered.turns.partition_point(|turn| turn.opens_at < last_open);
                if last_group == 0 { 0 } else { last_open }
            };
            let earlier_lo = last_from.min(start);
            let earlier_hi = start.min(messages.len());
            let counter_before = earlier_lo < earlier_hi
                && (earlier_lo..earlier_hi)
                    .any(|row| matches!(messages[row], Message::ThinkingTokens { .. }));
            if counter_before {
                None
            } else {
                let lo = last_from.max(start);
                let hi = end.min(messages.len());
                (lo..hi)
                    .find(|&row| matches!(messages[row], Message::ThinkingTokens { .. }))
                    .map(|row| row - start)
            }
        } else {
            None
        };
        Self {
            messages: slice_messages,
            rendered: Rendered { turns, endings },
            dropped_thinking,
            debt_row,
        }
    }

    /// Fold the snapshot's rows and bound them to `budget`, as `page_within`
    /// bounds a page.
    pub(crate) fn build(self, budget: usize, cap: Option<(usize, &SessionSlot)>) -> Vec<TurnWire> {
        let messages = &self.messages;
        let len = messages.len();
        if len == 0 {
            return Vec::new();
        }
        let ranges = turn_ranges(messages, &self.rendered.turns);
        let mut pieces: Vec<TurnWire> = Vec::new();
        let mut total = 0usize;
        let mut at = len;
        let mut first_row = len;
        let mut cut_by_budget = false;
        let mut seen: HashSet<&'static str> = HashSet::new();
        while at > 0 {
            let Some((open, _to, key)) = range_holding(&ranges, at) else { break };
            if open >= at {
                break;
            }
            let (mut piece, mut rows) =
                turn_wire_rows(messages, open, at, key, &self.rendered.endings);
            retain_page_transients(&mut piece.messages, &mut rows, &seen);
            let reports = cap.map_or_else(Vec::new, |(cap, _)| cap_turn(&mut piece, cap));
            // **The piece is folded in place first**, and its folded bytes are
            // what the budget weighs. The raw frames `cut_piece` measures are
            // rebuilt from the snapshot slice only on the cold path where the
            // newest piece alone is over the whole budget.
            fold_counters(&mut piece.messages);
            let bytes = if budget == usize::MAX { 0 } else { wire_len(&piece) };
            if budget != usize::MAX {
                let fits = total.saturating_add(bytes) <= budget;
                if !fits && !pieces.is_empty() {
                    cut_by_budget = true;
                    break;
                }
                if !fits {
                    let (mut raw_piece, mut raw_rows) =
                        turn_wire_rows(messages, open, at, key, &self.rendered.endings);
                    retain_page_transients(&mut raw_piece.messages, &mut raw_rows, &seen);
                    if let Some((cap, _)) = cap {
                        let _ = cap_turn(&mut raw_piece, cap);
                    }
                    let Some((served, start_row, kept)) =
                        cut_piece(&raw_piece, &raw_rows, reports, budget, true)
                    else {
                        break;
                    };
                    // A settled piece keeps the rendered turn's key so the
                    // client attaches every piece of the turn to it;
                    // `page_within` keeps its own piece-key behaviour.
                    cut_by_budget = true;
                    if let Some((cap, seat)) = cap {
                        for (_, id, report) in kept {
                            log_record_cap(seat, id.as_deref(), cap, &report);
                        }
                    }
                    seen.extend(page_transient_kinds(&served.messages));
                    total = wire_len(&served);
                    first_row = start_row;
                    pieces.push(served);
                    at = start_row;
                    continue;
                }
            }
            if let Some((cap, seat)) = cap {
                for (_, id, report) in reports {
                    log_record_cap(seat, id.as_deref(), cap, &report);
                }
            }
            seen.extend(page_transient_kinds(&piece.messages));
            total = total.saturating_add(bytes);
            first_row = open;
            pieces.push(piece);
            at = open;
        }
        if self.dropped_thinking != 0
            && self.debt_row.is_some_and(|row| first_row <= row && row < len)
            && let Some(counter) = pieces
                .iter_mut()
                .flat_map(|turn| turn.messages.iter_mut())
                .find(|frame| is_counter(frame))
        {
            let total = grown(counter).saturating_add(self.dropped_thinking);
            if let Some(object) = counter.as_object_mut() {
                object.insert("estimated_tokens_delta".to_owned(), Value::from(total));
            }
        }
        if cut_by_budget && let Some((_, seat)) = cap {
            tracing::debug!(
                event_name = "settled_turns_cut_by_budget",
                slot = %seat.display(),
                budget_key = "more_page_cap_kb",
                budget,
                pieces_kept = pieces.len(),
                "the settled-turn delta stopped at its byte budget",
            );
        }
        pieces.reverse();
        pieces
    }
}

/// The turn range holding the row `at - 1`, which is the turn a page ending at
/// `at` opens its newest piece in.
fn range_holding<'a>(
    ranges: &'a [(usize, usize, Option<&'a str>)],
    at: usize,
) -> Option<(usize, usize, Option<&'a str>)> {
    ranges.iter().rev().find(|(from, _, _)| *from < at).copied()
}

/// The rendered turns clipped to the message slice `start..end`, in the shape
/// `turn_ranges` gives that slice.
///
/// Walks only the span groups that overlap the slice - binary-searching for
/// the group covering `start` and the groups opening inside the slice - while
/// keeping the duplicate-open collapse and first-key rule `opens_of` applies.
fn clipped_turns(
    spans: &[TurnSpan],
    messages_len: usize,
    start: usize,
    end: usize,
) -> Vec<TurnSpan> {
    if spans.is_empty() {
        return if messages_len == 0 {
            Vec::new()
        } else {
            vec![TurnSpan { opens_at: 0, key: None, named: true }]
        };
    }
    let key_of = |group_start: usize, group_end: usize| -> Option<String> {
        spans[group_start..group_end].iter().find_map(|span| span.key.as_deref()).map(str::to_owned)
    };
    let after = spans.partition_point(|span| span.opens_at <= start);
    let first_open = if after > 0 { spans[after - 1].opens_at } else { spans[0].opens_at };
    let first_start = spans.partition_point(|span| span.opens_at < first_open);
    let first_end = spans.partition_point(|span| span.opens_at <= first_open);
    let mut turns: Vec<TurnSpan> = Vec::new();
    let from = if first_start == 0 { 0 } else { first_open };
    let to = if first_end < spans.len() { spans[first_end].opens_at } else { messages_len };
    if from < end && to > start {
        turns.push(TurnSpan {
            opens_at: from.saturating_sub(start),
            key: key_of(first_start, first_end),
            named: true,
        });
    }
    let mut idx = first_end;
    while idx < spans.len() {
        let open = spans[idx].opens_at;
        if open >= end {
            break;
        }
        let group_end = spans.partition_point(|span| span.opens_at <= open);
        let to = if group_end < spans.len() { spans[group_end].opens_at } else { messages_len };
        if open < end && to > start {
            turns.push(TurnSpan {
                opens_at: open.saturating_sub(start),
                key: key_of(idx, group_end),
                named: true,
            });
        }
        idx = group_end;
    }
    turns
}

/// A turn as the page counts it, which is the bytes the wire would carry.
fn wire_len(turn: &TurnWire) -> usize {
    json_len(turn).map_or(0, |len| len.saturating_add(1))
}

/// The serialised bytes of `value` as JSON, counted through a sink that keeps
/// nothing so measuring never allocates a discarded String.
fn json_len<T: Serialize>(value: &T) -> Result<usize, serde_json::Error> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).map(|()| counter.0)
}

/// Serve a piece's newest frames that fit `budget`, folded over that slice
/// alone, and the row they open on.
///
/// **A piece that alone is over the budget is served in pieces** (#3035): the
/// Playground orchestrator's open turn was 1.31 MB against a 512 KB page, so the page
/// spent the reader's whole fold on that turn and the history above was cut.
/// The tail is what the reader is looking at, so it is what the page carries,
/// and the row above it is the handle that asks for the rest.
///
/// **The fold is the SLICE's own.** A page's cut can land inside a counter
/// storm, and a fold built over the whole turn would count counters the piece
/// above the cut also serves - so the counters are folded after the slice is
/// chosen, and two pieces of one turn carry disjoint ranges.
///
/// **At least one frame is served**, even one over the budget: an empty page
/// carries no cursor a client can trust, and a page it cannot place is worse
/// than a large one. A forged ending names no row, so a piece that would open
/// only on one takes the nearest row above it rather than a cursor naming the
/// place the page already ends at - a walk that has to move.
fn cut_piece(
    piece: &TurnWire,
    rows: &[Option<usize>],
    reports: Vec<CappedFrame>,
    budget: usize,
    keep_key: bool,
) -> Option<(TurnWire, usize, Vec<CappedFrame>)> {
    let len = piece.messages.len();
    if len == 0 || len != rows.len() {
        return None;
    }
    let key = if keep_key { piece.key.clone() } else { None };
    let raw: Vec<usize> = piece
        .messages
        .iter()
        .map(|frame| json_len(frame).map_or(0, |len| len.saturating_add(1)))
        .collect();
    // The empty turn's own bytes, so the count is the SERVED page's.
    let envelope = wire_len(&TurnWire { key: key.clone(), messages: Vec::new() });
    // A folded slice is never larger than its frames raw, so a slice whose raw
    // bytes fit cannot serve over the budget: this is the safe first cut.
    let mut start = len;
    let mut raw_total = envelope;
    while start > 0 {
        let next = raw[start - 1];
        if start < len && raw_total.saturating_add(next) > budget {
            break;
        }
        raw_total = raw_total.saturating_add(next);
        start -= 1;
    }
    // A served piece opens on a message row: a forged ending names none, and a
    // cursor built from it would name the place the page already ends at.
    while start > 0 && rows[start].is_none() {
        start -= 1;
    }
    // Folding the slice frees the room its counters took, so spend that on the
    // rows above it, a round at a time, until a round frees nothing.
    for _ in 0..4 {
        let folded = folded_len(&piece.messages[start..], key.as_deref());
        if folded > budget {
            // Unreachable from the safe cut, kept as the guard: trim the
            // oldest frames, never past one and never onto a forged one.
            while start + 1 < len
                && rows[start + 1].is_some()
                && folded_len(&piece.messages[start..], key.as_deref()) > budget
            {
                start += 1;
            }
            break;
        }
        let deficit = budget - folded;
        let mut at = start;
        let mut added = 0usize;
        while at > 0 && added.saturating_add(raw[at - 1]) <= deficit {
            added = added.saturating_add(raw[at - 1]);
            at -= 1;
        }
        if at == start {
            break;
        }
        start = at;
    }
    let start_row = rows.get(start).copied().flatten()?;
    let mut served = TurnWire { key, messages: piece.messages[start..].to_vec() };
    fold_counters(&mut served.messages);
    let kept = reports.into_iter().filter(|(at, _, _)| *at >= start).collect();
    Some((served, start_row, kept))
}

/// The bytes a slice of frames would serve as, folded as one piece under
/// `key`.
///
/// **Measured without cloning the frames**: the fold decision is computed
/// over the slice and only a counter frame the fold rewrites is cloned to
/// serialise its new bytes, so a cut round does not deep-clone a whole turn.
/// The byte count is exactly the one `wire_len` gives the folded turn: the
/// envelope measured with `messages: []`, plus each kept frame's own JSON
/// bytes and the commas between them.
fn folded_len(frames: &[Value], key: Option<&str>) -> usize {
    struct Fold {
        delta: i64,
        count: u64,
        from: Option<Value>,
        stamped: bool,
    }
    let mut latest: HashMap<String, usize> = HashMap::new();
    let mut folds: HashMap<String, Fold> = HashMap::new();
    let mut leading = 0usize;
    while frames.get(leading).is_some_and(is_counter) {
        leading += 1;
    }
    for (at, frame) in frames.iter().enumerate() {
        if !is_counter(frame) {
            continue;
        }
        let Some(key) = turn_transient_key(frame) else {
            continue;
        };
        latest.insert(key.clone(), at);
        if at < leading {
            continue;
        }
        let fold = folds.entry(key).or_insert_with(|| Fold {
            delta: 0,
            count: 0,
            from: None,
            stamped: true,
        });
        fold.delta = fold.delta.saturating_add(grown(frame));
        fold.count = fold.count.saturating_add(counted(frame));
        if fold.from.is_none() {
            fold.from = frame.get("folded_from").or_else(|| counter_stamp(frame)).cloned();
        }
        fold.stamped = fold.stamped && counter_stamp(frame).is_some();
    }
    let mut total = wire_len(&TurnWire { key: key.map(str::to_owned), messages: Vec::new() });
    let mut kept = 0usize;
    for (at, frame) in frames.iter().enumerate() {
        if is_counter(frame)
            && let Some(fold_key) = turn_transient_key(frame)
        {
            let foldable = folds.get(&fold_key).is_some_and(|fold| fold.stamped);
            let last = latest.get(&fold_key).copied().unwrap_or(at);
            if last != at {
                if !foldable || at < leading {
                    total = total.saturating_add(json_len(frame).unwrap_or(0));
                    kept += 1;
                }
                continue;
            }
            if let Some(fold) = folds.get(&fold_key)
                && fold.stamped
                && fold.count > 1
            {
                let mut rewritten = frame.clone();
                if let Some(object) = rewritten.as_object_mut() {
                    if let Some(from) = fold.from.clone() {
                        object.insert("folded_from".to_owned(), from);
                    }
                    object.insert("estimated_tokens_delta".to_owned(), Value::from(fold.delta));
                    object.insert("folded_frames".to_owned(), Value::from(fold.count));
                }
                total = total.saturating_add(json_len(&rewritten).unwrap_or(0));
                kept += 1;
                continue;
            }
        }
        total = total.saturating_add(json_len(frame).unwrap_or(0));
        kept += 1;
    }
    // `total` measured `messages: []`; the kept frames replace the empty
    // array with their serialisations and the commas between them.
    total.saturating_add(kept.saturating_sub(1))
}

/// How long a request waits for a live seat's first `Connected` before
/// answering without a conversation.
///
/// The fold applies the seal within a frame of it arriving, so this is a
/// failure case rather than a pacing mechanism. **What it decides is the
/// same for both readers and they answer differently**: a snapshot carries an
/// empty conversation, which a client draws as a seat with nothing to show,
/// while a page is REFUSED - an empty page carries `cursor: null`, and a
/// client reads that as the end of the history rather than as a delay.
pub(crate) const SEED_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether `held` may answer as `slot`'s current copy: the loose occupant
/// match, except while the seat's latest epoch opened on rows a copy could
/// be missing - then only a copy proven for the header's occupant answers
/// (`Held::sealed_for`), so an occupant-less copy waits for the seal.
fn copy_is_current(
    surface: &ViewSurface,
    slot: &SessionSlot,
    held: &Held,
    occupant: Option<&forge_primitives::SessionId>,
) -> bool {
    if occupant.is_some() && surface.seat_epoch_opened_with_rows(slot) {
        held.sealed_for(occupant)
    } else {
        held.holds_occupant(occupant)
    }
}

/// Whether `slot`'s copy looks answerable right now: a current copy for the
/// header's occupant whose consumed watermark covers the next sequence number.
///
/// The look a settling wait runs after enabling its notifications; the
/// subscribe answer itself is still `catch_up`'s to make.
pub(crate) fn copy_looks_current(state: &TransportState, slot: &SessionSlot) -> bool {
    let want = state.surface.seat_next_seq(slot).saturating_sub(1);
    let occupant = state.surface.header(slot).session_id;
    state.conversations.get(slot).is_some_and(|held| {
        copy_is_current(&state.surface, slot, &held, occupant.as_ref())
            && (want == 0 || state.conversations.consumed_for(slot) >= want)
    })
}

/// Wait until the seat's copy looks answerable, or `deadline` passes.
///
/// **The notifications are enabled before the look**, as `await_current`
/// does, so a copy that becomes current between a failed read and this wait
/// is still seen on this pass. Answers whether the copy looks current; the
/// caller re-runs its read on a `true` and faults on a `false`.
pub(crate) async fn wait_for_copy_current(
    state: &TransportState,
    slot: &SessionSlot,
    deadline: tokio::time::Instant,
) -> bool {
    loop {
        let seeded = state.conversations.seeded_notice();
        tokio::pin!(seeded);
        seeded.as_mut().enable();
        let mut consumed = state.conversations.consumed_watch(slot);
        if copy_looks_current(state, slot) {
            return true;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        tokio::select! {
            () = seeded.as_mut() => {}
            _ = consumed.changed() => {}
            () = tokio::time::sleep(left) => return false,
        }
    }
}

/// The seat's conversation, answering from its own transcript when the
/// stream holds none.
///
/// **A seat has two sources of history and each answers what it alone can.**
/// The transport's held copy is the live one: the fold applies every
/// `ChatAppended` the session emits, so a seat that has run in this process
/// already has its conversation here. The transcript on disk is what a seat
/// LEFT: a sleeping seat has no copy, and reading its file costs no wait
/// (measured live 2026-10-12: ~2.6s for a history on disk).
///
/// So a copy is returned as it stands, and a seat with none is seeded from
/// the file. **A copy of another occupant is waited for, never replaced and
/// never answered over**: the seal the header moved on from is the fold's to
/// apply, and a transcript seed here would be a row subset - the `Result`
/// frames a transcript never carries would go with the copy.
///
/// **The two paths do not cost the same on failure.** A held copy that never
/// turns current spends the wait and is then answered as no conversation -
/// refused rather than filled from a subset. A seat with no copy pays the
/// file read and answers at once with what the read inserted, or with
/// nothing when the read's own occupant is stale; a file that holds nothing
/// yet falls through to the same bounded wait for its first `Connected`.
///
/// No lock is held across the wait, and two callers on two cold seats do not
/// serialise: each waits on its own seat's arrival, and the notice only says
/// that some seat's copy moved.
pub async fn conversation_for(
    state: &TransportState,
    slot: &SessionSlot,
    timings: &mut OpenTimings,
    cover: u64,
) -> Option<Arc<Held>> {
    // **A copy of another occupant is no copy.** Answering with it would pair
    // the new epoch's count with rows it never wrote.
    let occupant = state.surface.header(slot).session_id;
    let current = |held: &Arc<Held>| copy_is_current(&state.surface, slot, held, occupant.as_ref());
    if let Some(held) = state.conversations.get(slot) {
        if current(&held) {
            return Some(held);
        }
        // The seal is on its way; the fold's reseed lands on the copy the
        // seat already holds and wakes this wait.
        return await_current(state, slot, &current, SEED_WAIT).await;
    }
    // **The file seeds only a seat with NO copy.** `insert` keeps what is
    // there, so a copy that appeared while the file was read is the stream's
    // and must not be overwritten.
    if let Some(held) = seed_from_transcript(state, slot, timings, cover).await {
        // **The seed must be the seat's copy too.** Its occupant is the
        // read's own resolution, which can lag a header that already moved
        // on: that copy would answer for the run it did not read.
        return current(&held).then_some(held);
    }
    // **The file holds nothing yet.** A live session's first `Connected` may
    // still be on its way; wait for the fold to apply it, bounded, so a page
    // opening on a just-spawned seat draws it rather than an empty
    // conversation.
    await_current(state, slot, &current, SEED_WAIT).await
}

/// Wait, up to `within`, for `slot`'s held copy to satisfy `current`, and
/// answer it when it does.
///
/// **The notice is enabled before the first look**, so a copy that moves
/// between the look and the wait is still seen on this pass rather than
/// costing the caller its whole budget. `None` when no current copy arrives,
/// which the caller answers as a seat with no conversation.
async fn await_current(
    state: &TransportState,
    slot: &SessionSlot,
    current: &impl Fn(&Arc<Held>) -> bool,
    within: std::time::Duration,
) -> Option<Arc<Held>> {
    let deadline = std::time::Instant::now() + within;
    loop {
        // **A fresh notice every pass.** `Notified` is fused once it completes,
        // and this one fires for any seat: a reused future would return Ready
        // on every later poll (the timeout polls it first) and spin this loop
        // to its deadline instead of waiting. Enabled before the look, so a
        // copy that moves between the look and the wait is still seen.
        let seeded = state.conversations.seeded_notice();
        tokio::pin!(seeded);
        seeded.as_mut().enable();
        if let Some(held) = state.conversations.get(slot).filter(current) {
            return Some(held);
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        if tokio::time::timeout(left, seeded.as_mut()).await.is_err() {
            break;
        }
    }
    let held = state.conversations.get(slot).filter(current);
    if held.is_none() {
        tracing::debug!(
            event_name = "conversation_not_current",
            slot = %slot.display(),
            waited_ms = within.as_millis(),
            "no current conversation for this seat within the wait; the request is answered \
             without one, which a client draws the same way it draws a seat that is not \
             running",
        );
    }
    held
}

/// The seat's conversation for a page read, waited on until its copy is
/// current.
///
/// **A page never refuses a copy that is merely late**: a held copy that is
/// not yet current, or a seat whose first copy has not arrived, waits on the
/// fold's notifications until it can answer. The caller's `READ_BOUND` (the
/// id-less read bound) is the fault answer; the transcript seed is paid once,
/// only while the seat still holds no copy.
pub(crate) async fn page_conversation(
    state: &TransportState,
    slot: &SessionSlot,
    timings: &mut OpenTimings,
    cover: u64,
) -> Arc<Held> {
    let mut seeded_tried = false;
    loop {
        let seeded = state.conversations.seeded_notice();
        tokio::pin!(seeded);
        seeded.as_mut().enable();
        let mut consumed = state.conversations.consumed_watch(slot);
        let occupant = state.surface.header(slot).session_id;
        let current =
            |held: &Arc<Held>| copy_is_current(&state.surface, slot, held, occupant.as_ref());
        if let Some(held) = state.conversations.get(slot).filter(|held| current(held)) {
            return held;
        }
        if !seeded_tried && state.conversations.get(slot).is_none() {
            seeded_tried = true;
            if let Some(held) = seed_from_transcript(state, slot, timings, cover).await
                && current(&held)
            {
                return held;
            }
            if let Some(held) = state.conversations.get(slot).filter(|held| current(held)) {
                return held;
            }
        }
        tokio::select! {
            () = seeded.as_mut() => {}
            _ = consumed.changed() => {}
        }
    }
}

/// The conversation the seat's transcript holds, for a seat this transport
/// holds nothing for.
///
/// **This is the read a resume performs** (`session_history`), so what it
/// seeds is what a `Connected` would bring - only sooner, because the file
/// is already written. `None` when the seat records no session at all, or
/// its file holds nothing yet: a seat that has never run has no history, and
/// an empty conversation would claim exactly that.
async fn seed_from_transcript(
    state: &TransportState,
    slot: &SessionSlot,
    timings: &mut OpenTimings,
    cover: u64,
) -> Option<Arc<Held>> {
    // A test can hold the seed here, between the cache check that found no
    // copy and the read: a `Connected` that lands while this is held is the
    // race the insert below is written to lose.
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_seed_hold().await;
    let at = std::time::Instant::now();
    let surface = Arc::clone(&state.surface);
    let seat = slot.clone();
    let read =
        tokio::task::spawn_blocking(move || surface.conversation(&seat, Path::new(""))).await;
    let read = read.ok()?;
    if read.messages.is_empty() {
        return None;
    }
    let mut conversation =
        // A file read, whole: the cap's own drop is what the floor counts.
        Conversation::new(read.messages, read.compaction_count, 0);
    // The read is the cold open's cost and nothing else's, so it is timed
    // where it runs rather than inferred from the conversation's total.
    timings.seed_ms = at.elapsed().as_secs_f64() * 1000.0;
    // **The copy says which run it holds** (#2256). A transcript seeded while
    // the seat ran one occupant must not answer under another: the seal the
    // fold has not applied yet leaves this copy standing while the header
    // already names the new run.
    let occupant = read.session_id.map(forge_primitives::SessionId::new);
    conversation.set_occupant(occupant.clone());
    // **The seed is a copy of the rows up to `cover`, and it says so.** Without
    // the number, the answer would carry the empty copy's own coverage (1) and
    // every later fill would apply frames the seed already holds. The mark and
    // the insert happen under the seat's fill lock, so a catch-up on this seat
    // either finds no copy and takes the seed, or waits and then finds the
    // watermark it must fill above.
    conversation.set_watermark(cover);
    let fill = state.conversations.fill_lock(slot);
    let _filling = fill.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // **A copy the stream inserted while the file was read is the live one,
    // and it stays.** The seat held none when this read started, so a copy
    // that appeared since came from the stream, which carries frames a
    // transcript does not.
    if let Some(held) = state.conversations.get(slot) {
        return Some(held);
    }
    let held = state.conversations.insert(slot, conversation);
    state.conversations.advance_consumed(slot, cover);
    Some(held)
}

/// How many of a conversation's newest turns a subscribe carries.
///
/// **A subscribe is not a request for a whole transcript.** A client draws a
/// window and asks `more` for what is above it, so handing it the whole
/// conversation is a transcript's worth of bytes written per client per
/// connect and per refresh - measured at 111.7 MB of socket for four
/// refreshes of a 68.9 MB transcript, which is 99% of that connection's
/// traffic - for turns it will not draw.
///
/// The window matches the client's own `SUBSCRIBE_TURNS` (20), which its seat
/// record trims to, and the `MORE_TURNS` page a client asks for: the newest
/// page a subscribe carries and the newest page a client asks for are the same
/// page, so a client that asks anyway is handed what it already holds, which it
/// drops by turn key.
///
/// **It is a ceiling, not the page.** `[server] first_frame_cap_kb` holds the
/// same page to its bytes (see [`page_within`]), so a conversation whose
/// turns are large carries fewer than this.
pub const SUBSCRIBE_TURNS: u32 = 20;

/// The slices of one session open, in milliseconds, gathered as its read
/// runs (#2374).
///
/// **What splits a slow switch between this server and the client.** A
/// client's own marks say when its click happened and when the first row
/// drew; these are what the server was doing in between, so a gap the two
/// artefacts have to explain is placed by them rather than guessed at.
///
/// **The slices are disjoint.** Each is taken around one read on the path,
/// in the order the path runs them, and what these slices, the open's four
/// waits (queue, prelude, queued, hold) and the snapshot's own two write
/// numbers do not cover is `open_ms`'s remainder, logged as `unattributed_ms`
/// rather than left to subtraction (#2992). The seed is the transcript read
/// only a cold seat pays, and the conversation total excludes it. The frame's
/// own
/// record, `frame_write`, carries `prep_ms` (the record serialised and
/// compressed into the bytes) and `write_ms` (the handoff to the connection's
/// writer) - both inside `open_ms`, and split out of what the record's own
/// reads would otherwise have to explain. **The frame's transfer is no longer
/// server-attributed**: the writer owns the socket, so `write_ms` is the
/// handoff rather than the socket's share.
#[derive(Debug, Default)]
pub struct OpenTimings {
    pub seed_ms: f64,
    pub conversation_ms: f64,
    pub page_ms: f64,
    /// The page read's wait for a blocking thread and the join back, apart
    /// from the fold those brackets enclose. A starved machine parks the
    /// spawn for seconds with work on neither side of it, which is where a
    /// slow open's time can sit with no slice of its own (#2992). A fold that
    /// failed, and a seat with no copy to read, leave this zero: their window
    /// is `unattributed_ms`'s.
    pub page_wait_ms: f64,
    pub encode_ms: f64,
    pub prologue_ms: f64,
    pub header_ms: f64,
    pub catch_up_ms: f64,
    pub cards_ms: f64,
    pub work_ms: f64,
    /// The review read's base refresh: the fetch and the tip it is checked
    /// against, waited on with no cap and served off the connection's loop.
    pub base_ms: f64,
    /// The scan pinned to the sha that refresh resolved.
    pub rescan_ms: f64,
    pub content_ms: f64,
    pub reviews_ms: f64,
    pub tree_reviews_ms: f64,
    pub state_ms: f64,
    pub index_ms: f64,
    pub resume_ms: f64,
    pub tail_ms: f64,
    /// How old the PR attempt behind this record is, in seconds; absent when
    /// the scan has never attempted one. The record can carry a PR past its
    /// refetch window while the watch refreshes it, and this is what says how
    /// stale what a reader drew was.
    pub pr_age_s: Option<f64>,
}

/// One read's share of the open, in milliseconds.
fn slice_ms(at: std::time::Instant) -> f64 {
    at.elapsed().as_secs_f64() * 1000.0
}

/// A subject's wire form. The ONE place a full subject record is produced.
///
/// Async because a session's git section is a filesystem read, so the
/// working tree's state is awaited rather than guessed at.
///
/// A seat naming no project forge has loaded is an error rather than an empty
/// snapshot, because a client drawing an empty page would read that as a
/// broken one rather than as a seat that does not exist.
///
/// **A project that has simply not started is not that case**: its directory
/// resolves from the declaration, so it is answered - with the session's own
/// fields empty and a working tree read per read, since no held seat has a
/// store to keep one in.
pub async fn encode_subject(state: &TransportState, subject: &Subject) -> Result<Value> {
    encode_subject_timed(state, subject, false)
        .await
        .map(|(value, _)| value)
        .map_err(anyhow::Error::from)
}

/// The patch fields of one seat, encoded without building the seat's record.
///
/// **A dirty seat patch carries only [`SEAT_PATCH_FIELDS`].** Encoding the
/// whole record to project the patch fields built the conversation page, cut
/// it at `first_frame_cap_kb` and capped every tool record in it, then threw
/// the page away: in the 2026-12-15 lock window, seat-patch re-encodes
/// accounted for 87 first-frame page cuts and 959 capped records. This reads
/// the patch fields' own sources and nothing of the conversation.
///
/// **The answer is the patch projection, not a full record.** It carries
/// exactly the fields in [`SEAT_PATCH_FIELDS`] and cannot stand in for
/// [`encode_subject`]'s answer.
///
/// **It skips the record-open side effects.** A full record read asks for a
/// context-usage reading and an MCP snapshot when the seat reports none
/// (`request_context_usage_if_unreported`,
/// `request_mcp_snapshot_if_unreported`), marks the seat's record read
/// (`note_record_read`) for its watch, and reads the seat's file index and
/// process store; this encode does none of those, leaving them to the record
/// open.
pub(crate) async fn encode_seat_patch(state: &TransportState, slot: &SessionSlot) -> Result<Value> {
    let surface = &state.surface;
    let Some(cwd) = surface.roster().cwd_for(slot) else {
        anyhow::bail!("forge holds no session for {}", slot.display());
    };
    let held = surface.work(slot, &cwd, false).await;
    let branch = work_from_scan(&held.diff, &held.cwd).branch.unwrap_or_default();
    let reviews = surface.reviews(slot.project(), &branch);
    let needs_content = needs_diff_content(
        false,
        reviews.threads.as_ref().ok().map(Vec::as_slice),
        held.diff.default_branch.as_deref(),
        held.diff.branch_ahead.is_populated(),
    );
    let (branch_scan, branch_entry) = if needs_content {
        ordinary_branch_scan(state, slot, &held, None).await
    } else {
        (None, None)
    };
    let branch_files = match branch_scan.as_deref() {
        Some(LayerState::Populated(files)) => Some(files.as_slice()),
        Some(LayerState::Clean | LayerState::ScanFailed) | None => None,
    };
    let whole = match &reviews.threads {
        Ok(threads) => {
            whole_files_for(
                &held.cwd,
                surface.document_max_bytes(),
                threads,
                branch_files,
                held.diff.default_branch.as_deref(),
                None,
                branch_entry.as_deref(),
            )
            .await
        }
        Err(_) => WholeFiles::new(),
    };
    let reviews =
        branch_reviews_wire(reviews, branch_files, held.diff.default_branch.as_deref(), &whole);
    let tree_reviews = seat_tree_reviews_wire(state, slot).await;
    let resume_sessions = seat_resume_sessions_wire(surface, slot).await;
    let composer = seat_composer_wire(state, surface, slot);
    Ok(serde_json::json!({
        "composer": composer,
        "reviews": reviews,
        "tree_reviews": tree_reviews,
        "resume_sessions": resume_sessions,
    }))
}

/// The branch-layer scan an ordinary read needs: reused from the seat's cached
/// scan while the branch identity holds, else scanned fresh and stored. A
/// read that needed no scan never calls this.
async fn ordinary_branch_scan(
    state: &TransportState,
    slot: &SessionSlot,
    held: &forge_workspace::work::WorkSnapshot,
    base_ref: Option<&str>,
) -> (Option<Arc<LayerState<Vec<FileContent>>>>, Option<Arc<BranchScanEntry>>) {
    let entry = if let Some(held_entry) = state.branch_scans.cached(slot, held, base_ref) {
        held_entry
    } else {
        note_branch_scan();
        let scanned = Arc::new(scan_branch(&held.cwd, &held.diff, base_ref).await);
        let key = BranchScanKey::of(held, base_ref);
        state.branch_scans.store(slot, key, scanned)
    };
    (Some(Arc::clone(&entry.layer)), Some(entry))
}

/// The branch reviews as the wire carries them: each thread placed against the
/// scanned branch-layer content, with the hunk excerpt around a placed line.
fn branch_reviews_wire(
    views: crate::surface::reviews::ReviewsView,
    branch_files: Option<&[FileContent]>,
    default_branch: Option<&str>,
    whole: &WholeFiles,
) -> ReviewsWire {
    ReviewsWire {
        threads: ReadWire::from(
            views
                .threads
                .map(|threads| reviewed_threads(threads, branch_files, default_branch, whole)),
        ),
        reviews: ReadWire::from(views.reviews),
    }
}

/// The seat's tree-scope reviews, read off the reactor like the file walks.
///
/// Zero tree threads means zero reads. A panicked read answers `Err`, so the
/// record and the patch draw the failure as itself rather than as an empty
/// review.
async fn seat_tree_reviews_wire(state: &TransportState, slot: &SessionSlot) -> ReviewsWire {
    let tree_reviews = {
        let surface = std::sync::Arc::clone(&state.surface);
        let seat = slot.clone();
        tokio::task::spawn_blocking(move || surface.tree_reviews(&seat)).await.unwrap_or_else(
            |error| {
                tracing::warn!(
                    event_name = "tree_reviews_read_failed",
                    %error,
                    slot = %slot.display(),
                    "the seat-tree review read did not finish; the tree reviews answer the failure",
                );
                let why = "the seat tree's reviews could not be read".to_owned();
                crate::surface::reviews::TreeReviewsView {
                    scope: forge_primitives::review::tree_scope_ref(slot),
                    threads: Err(why.clone()),
                    reviews: Err(why),
                }
            },
        )
    };
    ReviewsWire {
        threads: ReadWire::from(tree_reviews.threads.map(|threads| {
            threads
                .into_iter()
                .map(|held| ReviewedThreadWire {
                    thread: held.thread,
                    resolution: held.placement.map(placement_wire),
                    excerpt: None,
                })
                .collect()
        })),
        reviews: ReadWire::from(tree_reviews.reviews),
    }
}

/// `/resume`'s list, on the record with the composer's other sources.
async fn seat_resume_sessions_wire(
    surface: &ViewSurface,
    slot: &SessionSlot,
) -> Vec<ResumableSessionWire> {
    surface
        .resumable_sessions(slot)
        .await
        .into_iter()
        .map(|info| ResumableSessionWire { session_id: info.session_id, summary: info.summary })
        .collect()
}

/// The composer's resolved facts and the landed dictation it re-hands.
fn seat_composer_wire(
    state: &TransportState,
    surface: &ViewSurface,
    slot: &SessionSlot,
) -> ComposerWire {
    let live = crate::live::Live::lock(&state.live).snapshot();
    let composer = &live.composer;
    ComposerWire {
        machine: crate::surface::machine_turn(
            surface.handoff_in_flight(slot),
            composer.compacting(slot),
        ),
        bind: surface.dictate_bind().label().to_owned(),
        mode: surface.dictate_mode().label().to_owned(),
        notice: composer.landed(slot).map(|landed| {
            serde_json::json!({
                "kind": "landed",
                "text": landed.text,
                "truncated": landed.truncated,
                "generation": landed.generation,
                "carried": true,
                "surface": landed.surface,
            })
        }),
    }
}

/// [`encode_subject`], carrying the session's own open timings.
///
/// **Split from the plain encode so the thirty readers that want only the
/// value keep their call**: a session's timeline is the open path's own
/// business, and it is the only arm that fills one.
///
/// `review` is the review page's own read: it refreshes the branch diff's
/// base and pins the stats and content reads to the sha that refresh found.
/// Every other read serves what the stores hold, so a record read never waits
/// on the network.
pub(crate) async fn encode_subject_timed(
    state: &TransportState,
    subject: &Subject,
    review: bool,
) -> Result<(Value, OpenTimings), ReadFailure> {
    encode_subject_timed_at(state, subject, review, None).await
}

/// [`encode_subject_timed`] with the seat's next-seq cut handed in for a
/// pushed snapshot.
///
/// **A push's cut is taken on the connection loop before its capture opens**,
/// so every frame the push captures is numbered at or above `header.seq` and
/// replays as live news rather than being discarded as already drawn. A
/// subscribe read passes `None` and reads the counter itself.
pub(crate) async fn encode_subject_timed_at(
    state: &TransportState,
    subject: &Subject,
    review: bool,
    seq_cut: Option<u64>,
) -> Result<(Value, OpenTimings), ReadFailure> {
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_read_hold().await;
    let surface = &state.surface;
    let mut timings = OpenTimings::default();
    match subject {
        Subject::Home => {
            let wire = home(state, surface).await;
            // **A test parks here, after the record was read and before it is
            // serialised**, so a patch cycle's encode can be held while the
            // connection loop must stay free. Test-only; passes through in
            // production.
            #[cfg(any(test, feature = "testing"))]
            {
                state.conversations.pass_the_encode_hold(subject).await;
                state.conversations.panic_encode_if_armed(subject);
            }
            Ok((other(serde_json::to_value(wire))?, timings))
        }
        Subject::Board { org, name } => {
            let wire = other(board(state, org, name))?;
            Ok((other(serde_json::to_value(wire))?, timings))
        }
        Subject::Archived => Ok((other(serde_json::to_value(archived(surface)))?, timings)),
        Subject::Session(slot) => {
            let at = std::time::Instant::now();
            let roster = surface.roster();
            let Some(cwd) = roster.cwd_for(slot) else {
                #[cfg(any(test, feature = "testing"))]
                state.conversations.pass_the_sessionless_hold().await;
                return Err(ReadFailure::Sessionless(slot.clone()));
            };
            // The record's reads ARE the seat's first read: the connection
            // holds the seat before this encode, so its snapshot takes the
            // stores under the seat's gate and the watch's first pass starts
            // from what this record carries (#2506).
            request_context_usage_if_unreported(surface, slot);
            request_mcp_snapshot_if_unreported(surface, slot);
            timings.prologue_ms = slice_ms(at);
            let wire = session(state, surface, slot, &cwd, &mut timings, review, seq_cut).await?;
            // The record's own serialisation, and nothing else: what the
            // measurement pass timed as the encode, so the numbers line up.
            let at = std::time::Instant::now();
            let value = other(serde_json::to_value(&wire))?;
            timings.encode_ms = at.elapsed().as_secs_f64() * 1000.0;
            Ok((value, timings))
        }
        // The pool's own report, scanned here rather than carried in another
        // snapshot: it belongs to no seat, and a home snapshot that scanned
        // the pool would pay for the walk on every subscribe.
        Subject::Usage => {
            Ok((other(serde_json::to_value(other(surface.usage().await)?))?, timings))
        }
        // The models page's read, off the workspace's own state: no walk,
        // no lock held across a scan - the fetch that changes it runs
        // elsewhere and lands as its own update.
        Subject::DictateModels => {
            Ok((other(serde_json::to_value(surface.dictate_models()))?, timings))
        }
        // The Extensions page's read: one disk scan of the plugin
        // inventory per read, plus the PATH checks and the last run.
        Subject::Extensions => Ok((other(serde_json::to_value(extensions(state).await))?, timings)),
        // **A dictate subscription has no read state.** The take's phases
        // arrive as updates; answering `null` clears the client's read bound
        // at once, so it never re-asks for a snapshot nothing fills.
        Subject::Dictate => Ok((Value::Null, timings)),
    }
}

/// The Extensions page's read, as the wire carries it.
async fn extensions(state: &TransportState) -> ExtensionsWire {
    let view = state.surface.extensions().await;
    ExtensionsWire {
        snapshot: view.snapshot,
        update_run: view.update_run,
        lsp: view
            .lsp
            .into_iter()
            .map(|check| LspCheckWire {
                plugin: check.plugin,
                server: check.server,
                command: check.command,
                on_path: check.on_path,
            })
            .collect(),
    }
}

/// Ask the core for a context reading on `slot` when the seat reports none.
///
/// The reading exists only once the CLI has computed it, and a view asks
/// for the seat it is addressing. A client subscribing to a seat is that same
/// act, so the ask belongs on the read that encodes the subject: a seat only a
/// client watches would otherwise report nothing for the life of its session,
/// and the header would draw the dash an unasked seat draws rather than a bar.
///
/// Guarded on the reading rather than on the ask having happened, so a seat
/// that already reports one is not probed again by every subscribe, reconnect
/// and second tab. The answer arrives as
/// [`SessionUpdate::ContextUsageSnapshot`](crate::SessionUpdate::ContextUsageSnapshot)
/// on the stream the subscriber is already reading.
fn request_context_usage_if_unreported(surface: &ViewSurface, slot: &SessionSlot) {
    if surface.header(slot).context.percent.is_some() {
        return;
    }
    if let Err(error) = surface.refresh_context_usage(slot) {
        tracing::debug!(
            event_name = "context_usage_request_failed",
            %error,
            slot = %slot.display(),
            "a seat a client reads reports no context usage and its probe was not requested",
        );
    }
}

/// Ask the core for an MCP snapshot on `slot` when the seat reports none.
///
/// The snapshot exists only once the bridge has answered one, and only a
/// view's connect, poll and `/mcp` paths ask for it. A client subscribing
/// to a seat is that same act, so the ask belongs on the read that encodes the
/// subject: a seat only a client watches would otherwise report `mcp: None`
/// for the life of its session, and the strip's MCP row would never draw.
///
/// Guarded on the reading rather than on the ask having happened, so a seat
/// that already reports one - an empty set included, which is a snapshot
/// carrying none rather than no snapshot - is not probed again by every
/// subscribe, reconnect and second tab. The answer arrives as
/// [`SessionUpdate::McpSnapshot`](crate::SessionUpdate::McpSnapshot) on the
/// stream the subscriber is already reading. A seat replacement clears the
/// snapshot, which is the one re-ask this guard makes on its own: the field
/// reads `None` again and the next read asks.
fn request_mcp_snapshot_if_unreported(surface: &ViewSurface, slot: &SessionSlot) {
    if surface.mcp_servers(slot).is_some() {
        return;
    }
    if let Err(error) = surface.refresh_mcp_snapshot(slot) {
        tracing::debug!(
            event_name = "mcp_snapshot_request_failed",
            %error,
            slot = %slot.display(),
            "a seat a client reads reports no MCP snapshot and its ask was not requested",
        );
    }
}

/// How many per-slot work reads one home record runs at once.
///
/// **Independent per slot, but not free**: each cache miss spawns two git
/// children (`rev-parse --abbrev-ref HEAD`, `status --porcelain`), so the
/// serial walk paid one wave per stale row after the 5 s cache expired: 0.8
/// and 1.65 s in the 2026-12-16 slow-opens. Bounded so a wide fleet launches
/// at most `2 * HOME_WORK_READ_CONCURRENCY` children; `bounded_work_reads`
/// restores input order by sorting on the captured index.
const HOME_WORK_READ_CONCURRENCY: usize = 4;

/// Await independent per-slot reads in input order, at most
/// [`HOME_WORK_READ_CONCURRENCY`] in flight.
///
/// **`buffer_unordered` over index-tagged futures, never `buffered`**: the
/// ordered stream keeps a finished row in its window until the slowest
/// earlier one yields, so one slow slot drops the effective window to one
/// read. Sorting by the captured index restores the input order.
async fn bounded_work_reads<T, F>(reads: Vec<F>) -> Vec<T>
where
    F: std::future::Future<Output = T>,
{
    let mut done: Vec<(usize, T)> = futures_util::stream::iter(
        reads.into_iter().enumerate().map(|(at, read)| async move { (at, read.await) }),
    )
    .buffer_unordered(HOME_WORK_READ_CONCURRENCY)
    .collect()
    .await;
    done.sort_unstable_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, value)| value).collect()
}

/// One per-slot work read a home record asks for: a project row's
/// orchestrator tree, or an agent row's own tree when it resolves one.
enum HomeWorkAsk {
    Project { seat: SessionSlot, path: PathBuf },
    Agent { slot: SessionSlot, cwd: Option<PathBuf> },
}

/// One finished home work read, tagged so the combined window's results split
/// back into roster order and agent order.
enum HomeWorkDone {
    Project(WorkState),
    Agent(Option<WorkState>),
}

/// Read one home row's work from the shared cache.
async fn home_work_read(work: Arc<WorkCache>, ask: HomeWorkAsk) -> HomeWorkDone {
    match ask {
        HomeWorkAsk::Project { seat, path } => {
            HomeWorkDone::Project(work.snapshot(&seat, &path).await)
        }
        HomeWorkAsk::Agent { slot, cwd } => {
            let done = match cwd {
                Some(cwd) => Some(work.snapshot(&slot, cwd.as_path()).await),
                None => None,
            };
            HomeWorkDone::Agent(done)
        }
    }
}

/// The home's record, from the reads a home-scoped view makes.
///
/// Async because a row's work state is a filesystem read, cached by the
/// shared `WorkCache` the transport holds.
async fn home(state: &TransportState, surface: &ViewSurface) -> HomeWire {
    let roster = surface.roster();
    let accounts = surface.accounts();
    let agents = surface.agents();
    let connectors = surface.connectors(None);
    let dictate = surface.dictate();

    // **One bounded window covers both the project rows and the agent rows**,
    // so a slow slot in one list cannot hold the other behind a second wave.
    // The live snapshot filters the failure mark by what has been shown - the
    // same facts the diamond rides, read once for both. `snapshot` copies an
    // owned `LiveState` out and its guard drops at the end of the statement,
    // so taking it before the window costs freshness instead: `failed_mark`
    // and `unseen` can be up to one work-read window older than the rows the
    // window read.
    let live = crate::live::Live::lock(&state.live).snapshot();
    // Each seat's own tree, read at the directory `cwd_for` resolves FOR IT:
    // the project's path for an orchestrator, the worktree for a git thread. A seat
    // forge holds no directory for keeps `None` rather than borrowing the
    // project's read, which is what the cell's blank has to mean.
    let all_agents = agents.all();
    let asks: Vec<HomeWorkAsk> = roster
        .projects
        .iter()
        .map(|project| HomeWorkAsk::Project {
            seat: SessionSlot::orchestrator(project.org.clone(), project.name.clone()),
            path: project.path.clone(),
        })
        .chain(all_agents.iter().map(|agent| HomeWorkAsk::Agent {
            slot: agent.slot.clone(),
            cwd: roster.cwd_for(&agent.slot),
        }))
        .collect();
    let reads: Vec<_> = asks
        .into_iter()
        .map(|ask| {
            let work = Arc::clone(&state.work);
            home_work_read(work, ask)
        })
        .collect();
    let completed = bounded_work_reads(reads).await;
    let mut project_work = Vec::with_capacity(roster.projects.len());
    let mut agent_work = Vec::with_capacity(all_agents.len());
    for done in completed {
        match done {
            HomeWorkDone::Project(work) => project_work.push(work),
            HomeWorkDone::Agent(work) => agent_work.push(work),
        }
    }
    let mut projects = Vec::with_capacity(roster.projects.len());
    for (project, work) in roster.projects.iter().zip(project_work) {
        projects.push(ProjectWire {
            work,
            would_bind: roster.would_bind(&project.key),
            chip: roster.chip_for(&project.key),
            project: HomeProjectWire::from(project),
        });
    }
    let mut agent_rows = Vec::with_capacity(all_agents.len());
    for (agent, work) in all_agents.iter().zip(agent_work) {
        let mut row = AgentWire { work, ..AgentWire::from(agent) };
        row.failed_turn = row.failed_turn.and_then(|at| live.failed_mark(&agent.slot, at));
        agent_rows.push(row);
    }

    // **A failed boot load is not an empty queue.** The fleet's counts
    // derive from the in-memory set, which may hold none of the rows on disk
    // when the boot could not read the durable table - so the read carries
    // the refusal beside the rows, and the home draws the server's own words
    // above them (rule 25, #3118). The rows keep every seat fact and every
    // door; only their task-derived values are unknown.
    let fleet = surface.fleet();
    let fleet_refused = surface.durable_tasks_unavailable().then(|| {
        format!(
            "{BOARD_UNAVAILABLE}, so these counts, waits and misses would read as none over a \
             live board"
        )
    });

    HomeWire {
        fleet,
        fleet_refused,
        accounts,
        connectors: ConnectorsWire {
            gotify: GotifyWire { connected: connectors.gotify.connected },
            slack: SlackWire {
                connected_workspaces: connectors.slack.connected_workspaces.into_iter().collect(),
                load_failed: connectors.slack.load_failed,
            },
        },
        dictate: DictateWire {
            enabled: dictate.enabled,
            snapshot: serde_json::to_value(dictate.snapshot).unwrap_or(Value::Null),
            models_dir: dictate.models_dir,
        },
        voice: {
            let voice = surface.voices();
            VoiceWire { enabled: voice.enabled, models_dir: voice.models_dir }
        },
        cli_version: surface.cli_version().and_then(|version| serde_json::to_value(version).ok()),
        forge_version: crate::FORGE_VERSION.to_owned(),
        forge_version_short: crate::FORGE_VERSION_SHORT.to_owned(),
        boot_id: boot_id().to_owned(),
        service_status: surface.service_status().and_then(|issue| serde_json::to_value(issue).ok()),
        agents: agent_rows,
        unseen: agents
            .all()
            .iter()
            .map(|row| row.slot.clone())
            .filter(|slot| live.unseen.is_unseen(slot))
            .collect(),
        projects,
    }
}

/// The first sentence every read draws when the boot could not load the
/// durable board.
///
/// **One cause, one opening.** The board's own read and the home's fleet
/// counts refuse on the same flag, and a reader meeting both should read
/// one fact rather than two - so the tail differs and this half does not.
const BOARD_UNAVAILABLE: &str =
    "the board could not be read at boot: its durable table is unavailable";

/// The most live rows one board read carries.
///
/// **The board's page draws a bounded window, and the read is what bounds
/// it.** Waiting rows come first, then in-progress, then the rest, so the
/// truncation drops rows nobody is blocked on before it drops a row that
/// needs a look; `rows_total` states how many were there before the cut.
pub const MAX_BOARD_ROWS: usize = 100;

/// The board's record for ONE project, from the reads a board-scoped view
/// makes.
///
/// No filesystem read, no seat hold and no conversation scan: the rows,
/// schedules and connector sets are the workspace's own state, which is what
/// makes a board read cheap next to the home read it left (#2517). The scan
/// the attention block used to run walked every held seat of every project
/// on each read (#3384); the block is now the workspace's own counters.
fn board(state: &TransportState, org: &str, name: &str) -> anyhow::Result<BoardWire> {
    let surface = &state.surface;
    // **A failed boot load is not an empty board.** The in-memory set is
    // missing every on-disk row, so this read would draw a healthy empty
    // board over a live one. The read refuses, and the client draws its
    // existing failed state.
    if surface.durable_tasks_unavailable() {
        anyhow::bail!(
            "{BOARD_UNAVAILABLE}, so this read would draw a healthy empty board over a live one"
        );
    }
    let roster = surface.roster();
    let Some(project) =
        roster.projects.iter().find(|project| project.org == org && project.name == name)
    else {
        anyhow::bail!("forge holds no project {org}/{name}");
    };
    let now = SystemTime::now();
    let held = surface.board_rows(&project.name);
    let rows_total = held.len();
    let mut ordered: Vec<&forge_workspace::board::BoardRow> = held.iter().collect();
    ordered.sort_by_key(|row| match row.task.status {
        forge_primitives::tasks::TaskStatus::Waiting => 0,
        forge_primitives::tasks::TaskStatus::InProgress => 1,
        _ => 2,
    });
    ordered.truncate(MAX_BOARD_ROWS);
    let subscribed = surface.connectors(Some(&project.name));
    Ok(BoardWire {
        projects: vec![ProjectBoardWire {
            project: ProjectIdentity { org: project.org.clone(), name: project.name.clone() },
            rows: ordered.into_iter().map(window_row).collect(),
            rows_total,
            crons: roster.crons_for_project(&project.name),
            connectors: ProjectConnectorsWire {
                gotify: subscribed.gotify.subscriptions,
                slack: subscribed.slack.subscriptions,
            },
            attention: attention(state, &project.name, now),
        }],
    })
}

/// **The window's attention facts**: when the board was last looked at and
/// what changed since, as the digest strip counts it.
///
/// One workspace read and no conversation walk: the seats' actions are not
/// this block's business, and sampling them was the scan a board read paid
/// on every subscribe (#3384).
fn attention(state: &TransportState, project: &str, now: SystemTime) -> Value {
    let (last_look, delta) = state.surface.board_attention(project);
    serde_json::json!({
        "last_look": last_look.map(rfc3339),
        "checked_at": rfc3339(now),
        "delta": delta,
    })
}

fn rfc3339(at: SystemTime) -> String {
    time::OffsetDateTime::from(at)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".to_owned())
}

/// One row as the board's bulk read carries it.
///
/// The record minus its `detail` brief and its history, which are the two
/// unbounded parts: the brief is prose a drawer reads on open, and the
/// history is capped at twenty transitions per row yet still what makes a
/// wide board heavy. Both are `tasks__get`'s, and a row whose detail is
/// dropped reads it back from there.
fn window_row(row: &forge_workspace::board::BoardRow) -> Value {
    let mut value = serde_json::to_value(row).unwrap_or(Value::Null);
    // **The acknowledged-but-forgotten state is a fact on the row**, derived
    // from the acknowledgement the row already keeps and the one threshold
    // the drive names at; a client reads it rather than keeping a timer.
    let forgotten = row.task.waiting_on.as_ref().and_then(|wait| wait.acknowledged_at).is_some_and(
        |acknowledged| {
            SystemTime::now()
                .duration_since(acknowledged)
                .is_ok_and(|age| age.as_secs() >= forge_workspace::drive::FORGOTTEN_ACK_SECS)
        },
    );
    if let Some(object) = value.as_object_mut() {
        object.remove("history");
        object.remove("history_total");
        object.insert("forgotten".to_owned(), Value::Bool(forgotten));
        if let Some(task) = object.get_mut("task").and_then(Value::as_object_mut) {
            task.remove("detail");
        }
    }
    value
}

/// The board's closed view: one project's terminal rows, live first and
/// archived after.
fn archived(surface: &ViewSurface) -> ArchivedWire {
    let roster = surface.roster();
    let mut projects = Vec::with_capacity(roster.projects.len());
    let mut refused = None;
    for project in &roster.projects {
        match surface.archived_rows(&project.name) {
            Ok(rows) => projects.push(ProjectArchivedWire {
                project: ProjectIdentity { org: project.org.clone(), name: project.name.clone() },
                rows,
            }),
            // One store answers every project, so one failure is the read's.
            Err(error) => {
                refused = Some(format!("the task archive could not be read: {error}"));
                break;
            }
        }
    }
    ArchivedWire { projects, refused }
}

/// How long an encode waits for the fold loop to catch up before filling the
/// gap from the seat's own window.
///
/// **A scheduling hop, not a stall.** The common case is already caught up
/// (the wait is not entered) or one hop behind; the fallback below is what
/// keeps the bound from being a way to lose frames.
pub(crate) const CATCH_UP_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// How long a read whose copy needs an unapplied seal waits for the fold
/// before refusing.
///
/// **The window cannot stand in for the fold here.** A seal's history is not
/// ringed, so nothing the fill below can reach carries it; only the fold's own
/// apply does. That apply lands in milliseconds when the fold is running, so
/// this bound is reached only by a fold that is not - and a refusal costs the
/// client a whole re-ask (`client/src/session/live.ts`), so the wait is what
/// keeps an ordinary lag from paying it.
pub(crate) const SEAL_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Why a read could not bring its copy current, which the refusal's text says
/// apart: they are different losses and only one is about a number.
#[derive(Debug)]
pub(crate) enum NotReady {
    /// The seat's window no longer reaches back to the copy's front.
    Behind,
    /// The epoch's seal rows are unapplied, so its history cannot be reached.
    AwaitsSeal,
    /// The fill's blocking task did not run to completion, so nothing is
    /// marked either way.
    Failed,
    /// No current copy is held for the seat's occupant, answered by
    /// [`catch_up`] only for `want == 0`. With `want > 0` a seat whose window
    /// has no front (First-None) takes the fill's `Ok(())` path instead: a
    /// read seeds from the transcript, and a turn-end build finds no copy
    /// after catch-up and lands on `settled_turns_copy_missing` with a reread
    /// cue.
    Missing,
    /// The held copy's stream epoch is no longer the epoch a turn-end build
    /// asked for: either a newer epoch superseded it (stale, silent) or the
    /// fold still had not applied the seal within the bounded wait (a genuine
    /// failure for the build's own classification).
    Stale,
}

impl NotReady {
    /// The refusal's own words for this cause.
    pub(crate) fn prose(&self) -> &'static str {
        match self {
            Self::Behind => "its copy is behind the number an answer would carry",
            Self::AwaitsSeal => {
                "the fold has not applied its epoch's seal, whose history an answer would be missing"
            }
            Self::Failed => "its fill did not run to completion",
            Self::Stale => "its copy moved to another stream epoch",
            Self::Missing => "no current copy is held",
        }
    }
}

/// Why a subscribe-path record read could not answer.
///
/// **Typed, not matched on its sentence**: the subscribe path waits on a
/// sessionless seat or a settling copy and refuses anything else, so those
/// two causes cross as variants while every other failure keeps its words.
/// `Display` is the refusal text the bounded callers always had.
#[derive(Debug)]
pub(crate) enum ReadFailure {
    /// The roster resolves no session for the seat.
    Sessionless(SessionSlot),
    /// The seat's conversation copy has not settled: `catch_up` answered
    /// `Behind`, `AwaitsSeal`, `Failed` or `Stale`.
    UnsettledCopy { slot: SessionSlot, why: NotReady },
    /// Any other failure, in its own words.
    Other(anyhow::Error),
}

impl std::fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sessionless(slot) => write!(f, "forge holds no session for {}", slot.display()),
            Self::UnsettledCopy { slot, why } => {
                write!(
                    f,
                    "the seat's stream has not settled for {}; {}",
                    slot.display(),
                    why.prose()
                )
            }
            Self::Other(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ReadFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Other(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<anyhow::Error> for ReadFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

/// Wrap a non-subscribe failure in [`ReadFailure::Other`].
fn other<T>(result: Result<T, impl Into<anyhow::Error>>) -> Result<T, ReadFailure> {
    result.map_err(|error| ReadFailure::Other(error.into()))
}

/// Where a seat's held copy stands relative to the stream epoch a turn-end
/// build scheduled.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyEpoch {
    /// The seat's stream epoch and held copy both name the scheduled epoch
    /// (or the seat holds no copy yet, which the fill decides).
    Current,
    /// The stream or the held copy moved past the scheduled epoch: the build
    /// is stale and a replacement is on its way.
    Ahead,
    /// The fold still trails the scheduled epoch after the bounded wait.
    Behind,
}

/// How long a turn-end build waits for a fold lagging across a seal to apply
/// the copy's new epoch before classifying the copy behind.
const COPY_EPOCH_WAIT: std::time::Duration = SEAL_WAIT;

/// Classify `slot`'s held copy against `scheduled`, waiting bounded for a
/// fold lagging across a seal to apply it before deciding.
pub(crate) async fn copy_epoch_state(
    state: &TransportState,
    slot: &SessionSlot,
    scheduled: u64,
) -> CopyEpoch {
    let read =
        || (state.conversations.stream_epoch(slot), state.conversations.copy_stream_epoch(slot));
    let (cache_epoch, copy_epoch) = read();
    if cache_epoch > scheduled || copy_epoch.is_some_and(|epoch| epoch > scheduled) {
        return CopyEpoch::Ahead;
    }
    if cache_epoch < scheduled || copy_epoch.is_some_and(|epoch| epoch < scheduled) {
        // **The fold is lagging across a seal.** Wait for the held copy to
        // reach the scheduled epoch, then re-check: an epoch that moved past
        // it is stale, one that never reached it is behind.
        let _ = state.conversations.await_copy_epoch(slot, scheduled, COPY_EPOCH_WAIT).await;
        let (cache_epoch, copy_epoch) = read();
        if cache_epoch > scheduled || copy_epoch.is_some_and(|epoch| epoch > scheduled) {
            return CopyEpoch::Ahead;
        }
        if cache_epoch < scheduled || copy_epoch.is_some_and(|epoch| epoch < scheduled) {
            return CopyEpoch::Behind;
        }
    }
    CopyEpoch::Current
}

/// Bring `slot`'s held conversation up to `want`, or report that it cannot.
///
/// **One requirement: the copy an answer carries must hold every frame
/// numbered at or below `want`.** The fold loop consumes the fanout in a task
/// of its own, so a frame minted before the counter was read can reach the
/// copy after it - waited on here, briefly. When the wait runs out the frames
/// come from the seat's own window instead, which the fanout feeds directly
/// (every frame, subscriber or not) under its two ceilings - a frame count and
/// a byte budget, so a heavy seat's window holds fewer than the cap. Only a
/// gap wider than that window is refused, loudly and by name: a stuck fold is
/// forge's problem, and an answer that pretended otherwise is a row lost in
/// silence.
pub(crate) async fn catch_up(
    state: &TransportState,
    slot: &SessionSlot,
    want: u64,
    expected_epoch: Option<u64>,
) -> Result<(), NotReady> {
    // **A build's copy must stand at the scheduled epoch.** A copy that moved
    // past it is stale; one still behind it means the fold has not applied
    // the seal yet, waited on bounded before deciding.
    if let Some(expected) = expected_epoch
        && copy_epoch_state(state, slot, expected).await != CopyEpoch::Current
    {
        return Err(NotReady::Stale);
    }
    let occupant = state.surface.header(slot).session_id;
    // **The consumed watermark belongs to the copy it described, so eviction
    // removes it with the copy and catch_up also refuses a stale mark.** The
    // fast path trusts a live copy, never the watermark alone: an occupant
    // mismatch or a stale mark must not let a missing copy pass as current.
    // A turn-end build's fast path also requires the held copy's own stream
    // epoch to be the scheduled one, so a previous epoch's watermark cannot
    // stand in across a seal. With nothing to catch (want zero) a seat still
    // owes a copy, and one missing is reported rather than assumed.
    let has_copy = state.conversations.get(slot).is_some_and(|held| {
        copy_is_current(&state.surface, slot, &held, occupant.as_ref())
            && expected_epoch.is_none_or(|epoch| held.stream_epoch() == epoch)
    });
    if want == 0 {
        return if has_copy { Ok(()) } else { Err(NotReady::Missing) };
    }
    if has_copy && state.conversations.consumed_for(slot) >= want {
        return Ok(());
    }
    // **A seat with no copy is not a fold lag.** The fold marks a watermark
    // only where there is a copy to take it, so waiting on the fold would burn
    // the catch-up wait on every read of an evicted seat and still find the
    // gap. The waits run only where a copy can arrive.
    if has_copy && state.conversations.await_consumed(slot, want, CATCH_UP_WAIT).await {
        return Ok(());
    }
    // **A seal's rows the fold has not applied cannot be stood in for by the
    // ring.** They are what the epoch opened on, and no window holds them
    // (#2446), so the fill below would answer the new epoch's number without
    // them. Waited on here, before the fill lock, for the fold's own mark:
    // applying the seal resets it to zero and the frames after it climb back
    // to `want`, so reaching `want` means the reseed is in place. The wait is
    // what keeps a transient lag from failing the read. It only applies where
    // no current copy exists, which is what `awaits_seal_history` reads.
    if awaits_seal_history(state, slot)
        && state.conversations.await_consumed(slot, want, SEAL_WAIT).await
    {
        return Ok(());
    }
    // **The fill runs under the seat's lock, on the blocking pool, and
    // re-reads the watermark.** The fold may have caught up while the wait
    // ran, and it applies the same frames if it did: the check, the applies
    // and the mark are one step, so a frame crosses exactly once whichever
    // path got there first. **The whole step is one blocking task**: every
    // frame's apply takes the seat's fold lock, and inline in the encode's
    // poll a reconnect's fill parks a runtime worker per frame - blocked
    // workers are not replaced (#3391).
    let conversations = Arc::clone(&state.conversations);
    let surface = Arc::clone(&state.surface);
    let seat = slot.clone();
    let filled = tokio::task::spawn_blocking(move || {
        fill_seat(&conversations, &surface, &seat, want, expected_epoch)
    })
    .await;
    match filled {
        Ok(outcome) => outcome,
        Err(error) => {
            // **A panic is forge's own problem; a cancellation is shutdown.**
            // The panic hook records the panic itself, so the refusal's own
            // site takes the level its consequence earns (hard rule 20).
            if error.is_panic() {
                tracing::error!(
                    event_name = "seat_fill_panicked",
                    slot = %slot.display(),
                    %error,
                    "the seat's fill panicked; the read is refused rather than answered with a \
                     copy it cannot vouch for",
                );
            } else {
                tracing::debug!(
                    event_name = "seat_fill_cancelled",
                    slot = %slot.display(),
                    %error,
                    "the seat's fill was cancelled, so the read is refused rather than answered \
                     with a copy it cannot vouch for",
                );
            }
            Err(NotReady::Failed)
        }
    }
}

/// A catch-up's fill, on a blocking thread.
///
/// **One step under the seat's fill lock**: the watermark recheck, the
/// rebuild from the window, the applies and the mark, so a frame crosses
/// exactly once whichever of the fold and the fill gets there first. Every
/// apply takes the seat's fold lock, which is why the caller hands this whole
/// section to the blocking pool (#3391).
fn fill_seat(
    conversations: &Conversations,
    surface: &ViewSurface,
    slot: &SessionSlot,
    want: u64,
    expected_epoch: Option<u64>,
) -> Result<(), NotReady> {
    let fill = conversations.fill_lock(slot);
    let _filling = fill.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // **A turn-end build's fill never serves a copy from another epoch.** A
    // seal applied while the catch-up waited moves the copy's epoch; that is
    // stale, not Behind. Checking under the fill lock keeps the message right
    // instead of logging a copy-behind error for a superseded epoch.
    if let Some(expected) = expected_epoch {
        let cache_epoch = conversations.stream_epoch(slot);
        let copy_epoch = conversations.get(slot).map(|held| held.lock().stream_epoch());
        if cache_epoch != expected || copy_epoch.is_some_and(|epoch| epoch != expected) {
            return Err(NotReady::Stale);
        }
    }
    let occupant = surface.header(slot).session_id;
    let existing = conversations.get(slot).filter(|held| held.holds_occupant(occupant.as_ref()));
    if existing.is_some() && conversations.consumed_for(slot) >= want {
        return Ok(());
    }
    // **A copy that exists is behind by the stretch above its watermark; a
    // seat with no copy is rebuilt from its window's own front.** The front is
    // a window cut, and below it the transcript answers - the same rule the
    // client's range repair follows - so a front past the epoch's start is not
    // a hole. With nothing in the window there is nothing to rebuild from and
    // the read seeds from the transcript instead.
    // **One snapshot of the window, not a read per fact.** A concurrent emit
    // trimming the ring at its cap between reading the front and reading the
    // frames would pair an old front with a trimmed ring and refuse a fill
    // the ring actually covers.
    let base_from = conversations.consumed_for(slot).saturating_add(1);
    let front_use = if existing.is_some() {
        // A held copy that fell behind the window's reach rebuilds from the
        // window's front, the same contract an evicted seat uses: the rows
        // below the front are old and the transcript answers them. It falls
        // back to the front only when the range above its watermark is short.
        SeatWindowFront::WhenShort
    } else if conversations.was_evicted(slot) {
        // **A dropped seat rebuilds from its window's own front.** The rows
        // below it are old, and the transcript answers for them; the front is
        // a window cut, not a hole. With nothing left in the window there is
        // nothing to rebuild from, and the read seeds from the transcript.
        SeatWindowFront::First
    } else {
        // A seat with no copy and no drop behind it must reach back to its
        // first frame, and the coverage check below refuses it otherwise.
        SeatWindowFront::Never
    };
    let Some(window) = surface.seat_fill_window(slot, want, base_from, front_use) else {
        return Ok(());
    };
    let from = window.from;
    let frames = window.frames;
    let needed = window.needed;
    // **A stretch holding only a seal is not a stretch the copy is behind on.**
    // The frames that close an epoch are numbered but never ringed, so no
    // window can serve them however far back it reaches - and counting them as
    // missing would refuse a seat whose newest frame is a release, which is
    // every seat a client reconnects to after it went to sleep. The snapshot
    // already leaves them out of `needed`.
    if u64::try_from(frames.len()).unwrap_or(u64::MAX) < needed {
        tracing::error!(
            event_name = "seat_copy_behind",
            slot = %slot.display(),
            want,
            got = frames.len(),
            "the seat's copy is behind the number an answer would carry and its own window no \
             longer reaches back; the read is refused rather than answered with a hole",
        );
        return Err(NotReady::Behind);
    }
    // **A held copy that fell behind the window's reach rebuilds from the
    // window's front**, the same contract an evicted seat uses: the rows
    // below the front are old and the transcript answers them. A seat with
    // no copy and no eviction behind it is not rebuilt this way - nothing
    // says its missing front is old.
    let rebuild = existing.is_some() && from > base_from;
    // **A seat with no copy gets one from the frames themselves, and a copy of
    // another occupant is no copy.** The fold holds nothing for a seat nothing
    // has connected on, and a seal the fold has not applied yet leaves the
    // previous run's copy standing: neither may answer for the number this
    // call carries. The stretch materialises a copy - seeded EMPTY, built by
    // the applies below, one place a row may enter so nothing doubles - tagged
    // with the occupant it is for, and the fold skips these frames afterwards
    // by the watermark this marks last.
    //
    // **Except when the epoch opened on a seal's rows, which the ring cannot
    // carry.** A copy built from the frames below would answer the new
    // epoch's number without them, and the occupant check cannot catch it:
    // the synthetic copy carries the header's own occupant (#2446). Refused
    // rather than synthesised; the fold's apply of the seal is what makes the
    // read answer. **A held copy kept by the `holds_occupant` check is rebuilt
    // as a tail only when its epoch's seal is not owed**: a copy with no
    // recorded occupant cannot prove its seal landed, so a pending
    // seal-with-rows still refuses `AwaitsSeal`.
    let sealed = existing.as_ref().is_some_and(|held| held.sealed_for(occupant.as_ref()));
    if !sealed && surface.seat_epoch_opened_with_rows(slot) {
        tracing::error!(
            event_name = "seat_copy_awaits_seal",
            slot = %slot.display(),
            want,
            "the seat's copy is behind a seal the fold has not applied, and the ring cannot \
             carry the history that seal opened on; the read is refused rather than answered \
             with a hole",
        );
        return Err(NotReady::AwaitsSeal);
    }
    if existing.is_none() || rebuild {
        // **A front past the seat's first frame is claimed as a cut.** The
        // ring starts above it, so the rebuilt copy is a tail whose pages must
        // carry a cursor that crosses into the transcript rather than the
        // `null` a client reads as the conversation's first page. **The test
        // is an over-approximation, and safely so**: frames below the front
        // that were unringed epoch seals carried no rows, so a copy marked a
        // tail it is not pays one transcript read that answers empty - never a
        // gap - and the client's paced retry stops on it.
        let mut conversation = if from > 1 { Conversation::tail() } else { Conversation::empty() };
        conversation.set_occupant(occupant);
        // **The count BEFORE the window's front.** The applies below count the
        // window's own boundaries through `Conversation::push`, so seeding
        // with the running total would count them twice.
        conversation.set_compaction_count(surface.seat_compaction_count_before(slot, from));
        // **The replacement is whole before it is installed.** Ring frames are
        // applied to the local copy, never through the held map, so a
        // concurrent read cannot see an empty or partial replacement. Ring
        // frames are never epoch frames: seals are kept out of the ring. A
        // replay that panics sheds the ring instead of panicking the read
        // again on every attempt.
        let replayed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for frame in &frames {
                // **The rebuilt copy names the epoch its frames were minted
                // in**, even when the fold thread has not applied one of them
                // yet: the cache epoch moves with it under `replace`.
                conversations.note_frame_epoch(slot, frame.epoch);
                apply_frame_to(&mut conversation, &frame.update, frame.seq, slot);
            }
        }));
        if let Err(payload) = replayed {
            shed_after_replay_panic(conversations, slot, want, payload.as_ref());
            return Ok(());
        }
        if existing.is_some() && rebuild {
            tracing::warn!(
                event_name = "seat_copy_rebuilt",
                slot = %slot.display(),
                want,
                prior = conversations.consumed_for(slot),
                from,
                got = frames.len(),
                dropped = conversation.dropped(),
                "the seat's copy fell behind the window's reach and was rebuilt as a tail from \
                 the window's front",
            );
        }
        conversations.replace(slot, conversation);
        conversations.consumed(slot, want);
        return Ok(());
    }
    let replayed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for frame in &frames {
            conversations.apply_at(&frame.update, frame.seq, Some(frame.epoch));
        }
    }));
    if let Err(payload) = replayed {
        shed_after_replay_panic(conversations, slot, want, payload.as_ref());
        return Ok(());
    }
    conversations.consumed(slot, want);
    Ok(())
}

/// Log a replayed window frame's panic and shed the seat's held copy and
/// ring so the next read seeds from the transcript instead of replaying the
/// same panicking frame again. The caller still holds the seat's fill lock.
fn shed_after_replay_panic(
    conversations: &Conversations,
    slot: &SessionSlot,
    want: u64,
    payload: &(dyn std::any::Any + Send),
) {
    let payload = super::panic_message(payload);
    tracing::error!(
        event_name = "seat_fill_frame_failed",
        slot = %slot.display(),
        want,
        payload = %payload,
        "a frame could not be replayed into the seat's copy; the ring is shed and the seat will \
         seed from the transcript",
    );
    conversations.shed_after_fill_panic(slot);
}

/// Whether `slot`'s copy is missing rows its epoch opened on.
///
/// The mark describes the LATEST seal, so between an occupant change and its
/// seal's mint the value is still the previous seal's - which is what notices
/// that gap whenever the previous epoch carried rows. A seat whose first
/// epoch is pending, or whose previous seal was empty, has no such mark, and a
/// read in that mint gap can still synthesise a copy.
fn awaits_seal_history(state: &TransportState, slot: &SessionSlot) -> bool {
    let occupant = state.surface.header(slot).session_id;
    let matching = state
        .conversations
        .get(slot)
        .is_some_and(|held| copy_is_current(&state.surface, slot, &held, occupant.as_ref()));
    !matching && state.surface.seat_epoch_opened_with_rows(slot)
}

/// The refresh a record may state as its own check: none when the run
/// answered nothing (its leader panicked or was cancelled, or a bound cut
/// it), because the words beside that state are forge's own rather than
/// git's.
fn checked_refresh(
    refresh: Option<&forge_workspace::env::git_diff::BaseRefresh>,
) -> Option<&forge_workspace::env::git_diff::BaseRefresh> {
    refresh.filter(|refresh| !refresh.unanswered && !refresh.cut)
}

/// Why a record's `diff` could not check its base: the refresh's words when
/// it ran, the store's when the refresh answered nothing, and none when no
/// refresh ran - the field names git's words, never forge's own.
fn diff_base_error<'a>(
    refresh: Option<&'a forge_workspace::env::git_diff::BaseRefresh>,
    stored_error: Option<&'a str>,
) -> Option<&'a str> {
    match (refresh, checked_refresh(refresh)) {
        (_, Some(refresh)) => refresh.error.as_deref(),
        (Some(_), None) => stored_error,
        (None, None) => None,
    }
}

/// The base a record's `git` row states. **When the read refreshed, the row
/// states the check its `diff` was read against**, never the store's newer
/// measurement (a bypass answered while a fetch landed); a read that did not
/// refresh, or one whose refresh answered nothing, states what the store
/// holds.
fn stated_base<'a>(
    refresh: Option<&'a forge_workspace::env::git_diff::BaseRefresh>,
    stored: Option<forge_primitives::git_diff::BaseState>,
    stored_error: Option<&'a str>,
) -> (Option<forge_primitives::git_diff::BaseState>, Option<&'a str>) {
    match checked_refresh(refresh) {
        Some(refresh) => (Some(refresh.state), refresh.error.as_deref()),
        None => (stored, stored_error),
    }
}

/// Which scan a content read ran: a review read scans both layers, an ordinary
/// read the branch layer alone.
#[cfg(any(test, feature = "testing"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContentScanKind {
    Full,
    Branch,
}

// Counts the content scans this thread ran, so a test can prove that an
// ordinary read with no review thread anchored against the diff's default
// branch skips the scan a review read or such a thread needs. **Thread-local,
// not process-global**: plain `cargo test` runs the lib's tests as parallel
// threads in one process, so a shared counter would race another test's
// scans; every test drives the encode on its own current-thread runtime, so
// the poll that notes a scan is the test thread's own.
#[cfg(any(test, feature = "testing"))]
thread_local! {
    static CONTENT_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CONTENT_SCAN_KINDS: std::cell::RefCell<Vec<ContentScanKind>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Record one diff-content scan and its kind. Production compiles to nothing.
#[cfg(any(test, feature = "testing"))]
fn note_scan(kind: ContentScanKind) {
    CONTENT_SCANS.with(|scans| scans.set(scans.get().saturating_add(1)));
    CONTENT_SCAN_KINDS.with(|kinds| kinds.borrow_mut().push(kind));
}

/// Record one full diff-content scan. Production compiles to nothing.
#[cfg(any(test, feature = "testing"))]
fn note_content_scan() {
    note_scan(ContentScanKind::Full);
}

#[cfg(not(any(test, feature = "testing")))]
fn note_content_scan() {}

/// Record one branch-layer content scan. Production compiles to nothing.
#[cfg(any(test, feature = "testing"))]
fn note_branch_scan() {
    note_scan(ContentScanKind::Branch);
}

#[cfg(not(any(test, feature = "testing")))]
fn note_branch_scan() {}

#[cfg(test)]
fn content_scans() -> usize {
    CONTENT_SCANS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn scan_kinds() -> Vec<ContentScanKind> {
    CONTENT_SCAN_KINDS.with(|kinds| kinds.borrow().clone())
}

#[cfg(test)]
fn reset_content_scans() {
    CONTENT_SCANS.with(|scans| scans.set(0));
    CONTENT_SCAN_KINDS.with(|kinds| kinds.borrow_mut().clear());
}

// Counts the git subprocesses whole-file resolution spawned this thread: one
// merge-base resolve or one whole-file read. Thread-local for the same reason
// the scan counters are.
#[cfg(any(test, feature = "testing"))]
thread_local! {
    static WHOLE_FILE_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Record one whole-file git call. Production compiles to nothing.
#[cfg(any(test, feature = "testing"))]
fn note_whole_file_work() {
    WHOLE_FILE_WORK.with(|work| work.set(work.get().saturating_add(1)));
}

#[cfg(not(any(test, feature = "testing")))]
fn note_whole_file_work() {}

#[cfg(test)]
fn whole_file_work() -> usize {
    WHOLE_FILE_WORK.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_whole_file_work() {
    WHOLE_FILE_WORK.with(|work| work.set(0));
}

/// Whether this read needs the diff content scanned: the review page's own
/// read, or a review thread anchored against the diff's default branch that
/// has to be placed against a populated branch layer. A thread over a `Clean`
/// or `ScanFailed` branch layer is unplaced and excerptless without the
/// content, so an ordinary read skips the scan.
fn needs_diff_content(
    review: bool,
    threads: Option<&[ReviewThread]>,
    default_branch: Option<&str>,
    branch_ahead_populated: bool,
) -> bool {
    review
        || (branch_ahead_populated
            && threads.is_some_and(|threads| {
                threads.iter().any(|thread| default_branch == Some(thread.anchor.base_ref.as_str()))
            }))
}

/// How many seats' branch-layer content scans the cache may hold.
///
/// **Bounded so a fleet's slots cannot grow it without bound**: one seat's
/// scan is capped at `MAX_TOTAL_BYTES` of diff content, the whole-file cache
/// beside it at `WHOLE_FILE_CACHE_MAX_ENTRIES` reads holding
/// `WHOLE_FILE_CACHE_MAX_BYTES` of content between them, and only seats
/// whose reads actually scanned the branch layer hold an entry.
const BRANCH_SCAN_CACHE_SLOTS: usize = 16;

/// The branch-layer content scan a seat last took, held so an ordinary read
/// reuses it while the branch identity behind it holds.
///
/// **Keyed on the branch identity, not on time.** An ordinary seat read scans
/// the branch layer only to place review threads anchored against the diff's
/// default branch and build their excerpts; a worktree-only `WorkChanged`
/// patches the seat up to once a second, and re-scanning the unchanged branch
/// layer on every patch was a `git diff --name-status` plus one subprocess per
/// changed file for content that cannot have moved. A read whose branch
/// identity matches the held entry reuses it without a scan, and reuses the
/// whole-file reads it already took for the same `(revision, path)` and the
/// merge-base it resolved. The whole-file cache it reuses is bounded and
/// evicts the least-recently-used read to fit a new one (see
/// `WholeFileCache`). A moved identity
/// (a branch switch, a new commit, a changed base or default branch, or a
/// changed layer state) replaces it. **Bounded by recency**: when the cache
/// is full a store evicts the least-recently-used seat, and a cache hit
/// refreshes a seat's recency so a hot seat outlives an idle one. A failed
/// scan is neither stored nor served, so a transient `scan_branch` failure
/// retries on the next ordinary read. A review
/// read never reads or writes this cache: it scans both layers fresh every
/// time.
pub struct BranchScanCache {
    inner: std::sync::Mutex<BranchScanInner>,
}

/// The cache's map and its recency clock: a monotonically increasing tick
/// stamped on each store and refreshed on each hit.
struct BranchScanInner {
    entries: HashMap<SessionSlot, CachedBranchScan>,
    tick: u64,
}

/// One stored scan and the tick it was last stored or hit at.
struct CachedBranchScan {
    entry: Arc<BranchScanEntry>,
    last_used: u64,
}

/// One seat's cached branch-layer scan under the identity it was taken for,
/// with the whole-file reads an ordinary read took against it.
struct BranchScanEntry {
    key: BranchScanKey,
    layer: Arc<LayerState<Vec<FileContent>>>,
    whole: std::sync::Mutex<WholeFileCache>,
}

/// What must hold for a cached branch-layer scan to still describe the
/// branch: the tree it was read in and the identity of the range it read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BranchScanKey {
    cwd: PathBuf,
    branch: forge_primitives::git::GitBranch,
    base_ref: Option<String>,
    default_branch: Option<String>,
    layer: BranchLayerKey,
}

/// The branch layer's own state, with the identity of its ahead chain when
/// populated: the count, the ordered commit chain (each sha and commit time)
/// and the aggregate stats move whenever the range the scan reads could.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BranchLayerKey {
    Clean,
    ScanFailed,
    Populated {
        commit_count: u32,
        chain: Vec<(String, u64)>,
        stats: forge_primitives::git_diff::GitDiffStats,
    },
    /// The snapshot says the branch is ahead but its commit chain is empty
    /// (the chain read failed or was cut off), so the range's exact commits
    /// are unknown: never cached or reused.
    Unidentified,
}

impl BranchLayerKey {
    fn of_ahead(ahead: &forge_primitives::git_diff::GitBranchAhead) -> Self {
        if ahead.commit_count > 0 && ahead.commits.is_empty() {
            return Self::Unidentified;
        }
        Self::Populated {
            commit_count: ahead.commit_count,
            chain: ahead.commits.iter().map(|commit| (commit.sha.clone(), commit.time)).collect(),
            stats: ahead.stats.clone(),
        }
    }

    fn is_unidentified(&self) -> bool {
        matches!(self, Self::Unidentified)
    }

    /// Whether this stored layer key describes `snapshot`'s branch layer,
    /// compared in place: no chain or stats list is cloned, though the stats
    /// compare walks both per-file lists element-wise. A count above zero
    /// with an empty commit chain is unidentified and matches nothing.
    fn matches(&self, snapshot: &forge_workspace::work::WorkSnapshot) -> bool {
        match &snapshot.diff.branch_ahead {
            LayerState::Clean => matches!(self, Self::Clean),
            LayerState::ScanFailed => matches!(self, Self::ScanFailed),
            LayerState::Populated(ahead) => self.matches_ahead(ahead),
        }
    }

    fn matches_ahead(&self, ahead: &forge_primitives::git_diff::GitBranchAhead) -> bool {
        if ahead.commit_count > 0 && ahead.commits.is_empty() {
            return false;
        }
        let Self::Populated { commit_count, chain, stats } = self else {
            return false;
        };
        *commit_count == ahead.commit_count
            && chain.len() == ahead.commits.len()
            && chain
                .iter()
                .zip(&ahead.commits)
                .all(|((sha, time), commit)| sha == &commit.sha && *time == commit.time)
            && stats == &ahead.stats
    }
}

impl BranchScanKey {
    fn of(snapshot: &forge_workspace::work::WorkSnapshot, base_ref: Option<&str>) -> Self {
        let layer = match &snapshot.diff.branch_ahead {
            LayerState::Clean => BranchLayerKey::Clean,
            LayerState::ScanFailed => BranchLayerKey::ScanFailed,
            LayerState::Populated(ahead) => BranchLayerKey::of_ahead(ahead),
        };
        Self {
            cwd: snapshot.cwd.clone(),
            branch: snapshot.diff.branch.clone(),
            base_ref: base_ref.map(str::to_owned),
            default_branch: snapshot.diff.default_branch.clone(),
            layer,
        }
    }

    /// Whether this stored key still describes `snapshot` and `base_ref`,
    /// compared by reference so a cache hit builds no owned key: no chain,
    /// path, branch or stats list is cloned. Stats equality is still a
    /// borrowed element-wise compare over its per-file list.
    fn matches(
        &self,
        snapshot: &forge_workspace::work::WorkSnapshot,
        base_ref: Option<&str>,
    ) -> bool {
        self.cwd == snapshot.cwd
            && self.branch == snapshot.diff.branch
            && self.base_ref.as_deref() == base_ref
            && self.default_branch.as_deref() == snapshot.diff.default_branch.as_deref()
            && self.layer.matches(snapshot)
    }
}

impl Default for BranchScanCache {
    fn default() -> Self {
        Self::new()
    }
}

impl BranchScanCache {
    pub fn new() -> Self {
        Self { inner: std::sync::Mutex::new(BranchScanInner { entries: HashMap::new(), tick: 0 }) }
    }

    /// The cached branch-layer scan for `slot`, when the held entry's key
    /// still describes `snapshot` and `base_ref`. Compared in place, so a hit
    /// allocates nothing; stats equality still compares the per-file list
    /// element-wise. A cached `ScanFailed` result is a miss so the next
    /// ordinary read retries the scan.
    fn cached(
        &self,
        slot: &SessionSlot,
        snapshot: &forge_workspace::work::WorkSnapshot,
        base_ref: Option<&str>,
    ) -> Option<Arc<BranchScanEntry>> {
        let mut inner = self.inner();
        if !inner.entries.get(slot).is_some_and(|held| {
            held.entry.key.matches(snapshot, base_ref)
                && !matches!(held.entry.layer.as_ref(), LayerState::ScanFailed)
        }) {
            return None;
        }
        let tick = inner.tick.saturating_add(1);
        inner.tick = tick;
        let held = inner.entries.get_mut(slot)?;
        held.last_used = tick;
        Some(Arc::clone(&held.entry))
    }

    /// Keep `layer` for `slot` under `key`, replacing the seat's previous
    /// scan and evicting the least-recently-used seat's entry when the cache
    /// is full. An unidentified key and a `ScanFailed` result are not stored.
    fn store(
        &self,
        slot: &SessionSlot,
        key: BranchScanKey,
        layer: Arc<LayerState<Vec<FileContent>>>,
    ) -> Arc<BranchScanEntry> {
        let cacheable =
            !key.layer.is_unidentified() && !matches!(layer.as_ref(), LayerState::ScanFailed);
        let entry = Arc::new(BranchScanEntry {
            key,
            layer,
            whole: std::sync::Mutex::new(WholeFileCache::default()),
        });
        if cacheable {
            let mut inner = self.inner();
            let tick = inner.tick.saturating_add(1);
            inner.tick = tick;
            if !inner.entries.contains_key(slot) && inner.entries.len() >= BRANCH_SCAN_CACHE_SLOTS {
                let evicted = inner
                    .entries
                    .iter()
                    .min_by_key(|(_, held)| held.last_used)
                    .map(|(held_slot, _)| held_slot.clone());
                if let Some(evicted) = evicted {
                    inner.entries.remove(&evicted);
                }
            }
            inner.entries.insert(
                slot.clone(),
                CachedBranchScan { entry: Arc::clone(&entry), last_used: tick },
            );
        }
        entry
    }

    /// A panicking task must not take the cache with it: the map holds no
    /// invariant a panic can break.
    fn inner(&self) -> std::sync::MutexGuard<'_, BranchScanInner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One session's record, from the reads a session-scoped view makes.
async fn session(
    state: &TransportState,
    surface: &ViewSurface,
    slot: &SessionSlot,
    cwd: &Path,
    timings: &mut OpenTimings,
    review: bool,
    seq_cut: Option<u64>,
) -> Result<SessionWire, ReadFailure> {
    let at = std::time::Instant::now();
    let header = surface.header(slot);
    timings.header_ms = slice_ms(at);
    // **The number is read BEFORE the copy's frames are.** Every frame minted
    // before this read is one the read below must carry; anything minted after
    // it carries a number at or above `seq`, which a client applies live rather
    // than skipping as already drawn. Read after the read, a frame minted in
    // between is in neither - a silently lost row on the reconnect path. **A
    // pushed snapshot hands its cut in**, taken on the loop before the push's
    // capture opened, so a frame captured while the encode ran cannot replay
    // below the header it was already counted in.
    let seq = seq_cut.unwrap_or_else(|| surface.seat_next_seq(slot));
    // **The budget is held off this seat while the read walks to its copy.**
    // A catch-up can rebuild a copy the record is about to be built from, and
    // an eviction landing between the two would drop what the read just built.
    let _reading = state.conversations.reading(slot);
    // **And the copy has to have caught up to it.** The copy is filled by the
    // fold loop consuming the same stream in another task, so a frame minted
    // before the read can land after it: waited on briefly, and filled from
    // the seat's own window when the wait runs out. The answer never names a
    // number its copy cannot cover - a refusal is visible, a lost row is not.
    let at = std::time::Instant::now();
    // **A missing copy with no window to rebuild one is not yet a refusal**:
    // the conversation lookup below may still seed from the transcript. With
    // nothing to seed, the read answers as an empty seat, which is what a cold
    // seat did before.
    let why = match catch_up(state, slot, seq.saturating_sub(1), None).await {
        Ok(()) | Err(NotReady::Missing) => None,
        Err(why) => Some(why),
    };
    if let Some(why) = why {
        return Err(ReadFailure::UnsettledCopy { slot: slot.clone(), why });
    }
    timings.catch_up_ms = slice_ms(at);
    // The conversation's share of the record, taken through one blocking task
    // so the fold never runs on the reactor or under the lock. A seat with no
    // conversation is answered with the empty one.
    let at = std::time::Instant::now();
    let conversation = conversation_for(state, slot, timings, seq.saturating_sub(1)).await;
    // **The slices are DISJOINT, and the seed is taken out of this total.**
    // The transcript read a cold seat pays is timed inside `conversation_for`,
    // so a total over the whole call would carry it twice: the sum the line's
    // remainder is read against would go short by the whole read - worst on
    // exactly the slow cold open the line exists to explain.
    timings.conversation_ms = at.elapsed().as_secs_f64() * 1000.0 - timings.seed_ms;
    // The served page's records are bounded here, off the lock like the page
    // itself: a mailbox seat's structured records made one page 70 MB (#2374).
    let cap = surface.tool_record_cap_bytes();
    let first_frame = surface.first_frame_cap_bytes();
    // **The fold is timed inside its blocking task, so its wait for a thread
    // and the join back are timed here.** On a starved machine the spawn can
    // park for seconds, and that window belongs to neither side of the task:
    // it landed in no slice at all until this one (#2992). The two are
    // disjoint - `page_wait_ms` is the elapsed less the closure's own time.
    let page_at = std::time::Instant::now();
    let read = match conversation {
        Some(held) => {
            // **A test can park the read here** - after the window's clock
            // and inside the arm that spawns - so `page_wait_ms` is driven
            // rather than raced on a pool that is usually immediate. The hold
            // is keyed by this seat, so a read for another one passes through.
            #[cfg(any(test, feature = "testing"))]
            state.conversations.pass_the_page_hold(slot).await;
            let seat = slot.clone();
            let capped = seat.clone();
            match tokio::task::spawn_blocking(move || {
                let at = std::time::Instant::now();
                // **The record's conversation IS a page, cursor and all**
                // (#2420): a client seeds its conversation from this answer
                // instead of asking `more` for the same page, and the handle
                // is what names the history above it.
                let (mut page, count, covered) = held.read(|held| {
                    let mut page = page_within(
                        held.messages(),
                        held.rendered(),
                        held.dropped(),
                        held.dropped_thinking(),
                        None,
                        SUBSCRIBE_TURNS,
                        first_frame,
                        "first_frame_cap_kb",
                        Some((cap, &capped)),
                    );
                    floor_cursor(&mut page, held.dropped());
                    (page, held.compaction_count(), held.watermark())
                });
                // **A page cut to a byte budget was capped as it was
                // measured**, turn by turn, so this pass would walk every
                // record of it for nothing. Only the uncut page still needs
                // it.
                if first_frame == usize::MAX {
                    cap_tool_records(&mut page.turns, cap, &capped);
                }
                let page_ms = at.elapsed().as_secs_f64() * 1000.0;
                (page.turns, page.cursor, count, page_ms, covered)
            })
            .await
            {
                Ok(read) => Some(read),
                // **A failed fold leaves its window to `unattributed_ms`.**
                // Nothing in the page read completed, so no wait is named:
                // `page_wait_ms` counts the spawn and the join of work that
                // ran, and the panic's own time is not that work.
                Err(error) => {
                    tracing::warn!(
                        event_name = "transcript_fold_failed",
                        %error,
                        slot = %seat.display(),
                        "the fold did not finish; the record is answered without it",
                    );
                    None
                }
            }
        }
        // **No copy, no task.** The no-copy arm answers an empty page, and
        // naming the match's own dispatch as a wait would claim a blocking
        // read that never ran; that window is `unattributed_ms`'s.
        None => None,
    };
    let (turns, cursor, compaction_count, covered) = match read {
        Some((turns, cursor, count, page_ms, covered)) => {
            timings.page_ms = page_ms;
            timings.page_wait_ms = slice_ms(page_at) - page_ms;
            (turns, cursor, count, covered)
        }
        None => (Vec::new(), None, 0, 0),
    };
    // **The answer's number is the copy's own**, not catch_up's pass: a seal
    // can reseed the copy after that check, and a pre-seal number would have
    // the client skip the new run's first frames as already drawn (#2443).
    let seq = seq.min(covered.saturating_add(1));
    // The instance list crosses from the fold that ANNOUNCES it rather than
    // from a second walk here: the session task folds a card per frame and
    // pushes `SubagentCardsChanged` off the same walk, so this is what that
    // fold holds. **It was folded here until the cap landed** - over the whole
    // held conversation on every read, which a drop would have shortened: a
    // record answering a window of cards over a window of messages is a
    // section that shrinks with the cap rather than with the conversation.
    let at = std::time::Instant::now();
    let instances = surface.subagent_cards(slot);
    timings.cards_ms = slice_ms(at);
    // The seat's scan, as the loop that owns it last answered it. Nothing is
    // read here: the tree is read for a seat somebody is showing, and this
    // answers what that read found - the tile's branch, count and PR are one
    // instant, so a branch switch cannot render a PR for a branch this record
    // does not name.
    let at = std::time::Instant::now();
    let held = surface.work(slot, cwd, review).await;
    timings.work_ms = slice_ms(at);
    // **Only the review page's own read checks the base.** An ordinary record
    // read serves the stores as they stand - a seat page never waits on the
    // network - and the review read answers the last completed check and kicks
    // a background refresh. A seat with no session is the exception: no watch
    // delivers a kicked check there, so that read waits for its own (#2818).
    let at = std::time::Instant::now();
    let refresh = if review { surface.refresh_diff_base(slot, &held).await } else { None };
    timings.base_ms = slice_ms(at);
    // The refresh and the scan taken after it are one read of one base: the
    // count, the chain and the files cannot describe two refs.
    let at = std::time::Instant::now();
    let pin = match &refresh {
        Some(refresh) => surface
            .diff_scan(slot, &held.cwd, refresh)
            .await
            .map(|scan| (scan, refresh.base_ref.as_deref())),
        None => None,
    };
    // **A refused pin is re-read locally, never served from the pre-refresh
    // store.** The refresh moved the base; the store's count predates it, and
    // that count beside content read at the ref the fetch left is the
    // two-commits answer this read exists to prevent. The re-read is pinned to
    // the sha the refresh resolved and carries its state, so the count, the
    // files and the row's `base` all describe that one base; only a refresh
    // that resolved no sha falls back to the ref's name for both.
    let (held, base_ref) = match pin {
        Some((scan, base_ref)) => (scan, base_ref),
        None => match &refresh {
            Some(refresh) => (
                surface
                    .work_pinned_local(slot, &held.cwd, refresh.base_ref.as_deref(), Some(refresh))
                    .await,
                refresh.base_ref.as_deref(),
            ),
            None => (held, None),
        },
    };
    timings.rescan_ms = slice_ms(at);
    // The row, the git view and the review rows come from the held scan and
    // the branch it names - none of them reads the diff content, so they are
    // taken ahead of the content read the placement gate may skip.
    let (row_base, row_base_error) =
        stated_base(refresh.as_ref(), held.base, held.base_error.as_deref());
    // The tree behind the row's depth, from the same held scan and through
    // the same constructor the pushed frame goes through - one derivation,
    // so a client that applies the update lands on the record's own answer.
    let at = std::time::Instant::now();
    let work = work_from_scan(&held.diff, &held.cwd);
    let git = git_work_view(&held.diff, row_base, row_base_error);
    timings.work_ms += slice_ms(at);
    let branch = work.branch.clone().unwrap_or_default();
    let at = std::time::Instant::now();
    let reviews = surface.reviews(slot.project(), &branch);
    let reviews_read_ms = slice_ms(at);
    // The content read, bounded: taken only when this read needs it - the
    // review page's own read, or a review thread anchored against the diff's
    // default branch to place against a populated branch layer - because an
    // ordinary record read draws no diff and ships no hunks. The review read
    // scans both layers; an ordinary read scans the branch layer alone and
    // never the worktree, reusing the seat's held scan while the branch
    // identity holds (see [`BranchScanCache`]).
    let base = match &refresh {
        // The drawn diff reads the ref the refresh left: the gate's pinned
        // scan, or the local re-read at the same sha; only a refresh that
        // resolved no sha reads by name. Either way the state the fetch found
        // is this diff's state.
        Some(refresh) => Some(refresh.state),
        // A review read with a populated branch layer and no resolved default
        // branch has no refresh to state a base, so the state says the base
        // went unchecked.
        None if held.diff.branch_ahead.is_populated() => {
            Some(forge_primitives::git_diff::BaseState::Unverified)
        }
        None => None,
    };
    // Why the refresh could not run, in git's own words: the page draws it
    // beside the base line rather than only saying the base could not be
    // checked. An ordinary read has no refresh and names no failure, and a
    // placeholder refresh names the store's own check rather than forge's
    // words for a run that never reported.
    let base_error = diff_base_error(refresh.as_ref(), held.base_error.as_deref());
    let needs_content = needs_diff_content(
        review,
        reviews.threads.as_ref().ok().map(Vec::as_slice),
        held.diff.default_branch.as_deref(),
        held.diff.branch_ahead.is_populated(),
    );
    let at = std::time::Instant::now();
    let (diff, branch_scan, branch_entry) = if needs_content {
        if review {
            note_content_scan();
            let diff = scan_content(&held.cwd, &held.diff, base, base_ref, base_error).await;
            (Some(diff), None, None)
        } else {
            let (scan, entry) = ordinary_branch_scan(state, slot, &held, base_ref).await;
            (None, scan, entry)
        }
    } else {
        (None, None, None)
    };
    let branch_files = match (&diff, &branch_scan) {
        (Some(content), _) => match &content.branch_ahead {
            LayerState::Populated(files) => Some(files.as_slice()),
            LayerState::Clean | LayerState::ScanFailed => None,
        },
        (None, Some(layer)) => match layer.as_ref() {
            LayerState::Populated(files) => Some(files.as_slice()),
            LayerState::Clean | LayerState::ScanFailed => None,
        },
        (None, None) => None,
    };
    timings.content_ms = slice_ms(at);
    timings.pr_age_s = held
        .diff
        .pr_fetched_at
        .and_then(|at| std::time::SystemTime::now().duration_since(at).ok())
        .map(|age| age.as_secs_f64());
    // The whole files for anchors the bounded content cannot place: a read
    // that skipped the scan reads none, while one that scanned the branch
    // layer may read whole files for review threads anchored against the
    // diff's default branch outside its hunks. Once
    // `WHOLE_FILE_READS_PER_RECORD` (8) distinct `(path, side)` files outside
    // the hunks have been read, further anchors answer from the bounded
    // content; zero reads when every anchor sits inside its hunks or no
    // content was scanned.
    let at = std::time::Instant::now();
    let whole = match &reviews.threads {
        Ok(threads) => {
            whole_files_for(
                &held.cwd,
                surface.document_max_bytes(),
                threads,
                branch_files,
                held.diff.default_branch.as_deref(),
                // The sha this diff was pinned to, when the read refreshed and
                // pinned one; the name stands in when it did not.
                base_ref,
                branch_entry.as_deref(),
            )
            .await
        }
        Err(_) => WholeFiles::new(),
    };
    let reviews =
        branch_reviews_wire(reviews, branch_files, held.diff.default_branch.as_deref(), &whole);
    timings.reviews_ms = reviews_read_ms + slice_ms(at);
    // The seat's tree half, placed against the working files: the reads
    // are files off disk, so they run off the reactor like the walk below.
    let at = std::time::Instant::now();
    let tree_reviews = seat_tree_reviews_wire(state, slot).await;
    timings.tree_reviews_ms = slice_ms(at);
    let at = std::time::Instant::now();
    let state_at = surface.session(slot, cwd);
    timings.state_ms = slice_ms(at);
    // The seat's own loop walks the index and pushes the movement, so this
    // answers that store - and a seat nothing has walked yet takes the same
    // walk under the seat's gate, off the reactor: whichever of the record and
    // the first pass gets there first stores, and the other answers it rather
    // than walking the same tree again.
    let at = std::time::Instant::now();
    let file_index = surface.file_index_for_record(slot).await;
    timings.index_ms = slice_ms(at);
    // **The reads the watch seeds from are all taken, so the mark fires here**
    // - after the tree's scan, the index and the process walk, and before the
    // record's remaining reads and its serialisation. The first pass starts
    // from these stores while this frame is still being built; `processes` is
    // read here so the record carries the same walk the pass seeds from.
    let at = std::time::Instant::now();
    let processes = surface.processes(slot);
    surface.note_record_read(slot);

    // One read for both halves of the record: the front is the first of the
    // list, so the two cannot disagree.
    let asks = surface.pending_asks(slot);

    // `/resume`'s list, on the record with the composer's other sources: a
    // orchestrator reads the boot catalog's group, keeping a row only where its
    // transcript is still on disk, and a thread scans its own directory -
    // filesystem work both ways, so it is timed like the other reads and kept
    // out of the tail slice.
    let resume_at = std::time::Instant::now();
    let resume_sessions = seat_resume_sessions_wire(surface, slot).await;
    timings.resume_ms = slice_ms(resume_at);

    let wire = SessionWire {
        slot: slot.clone(),
        file_index,
        resume_sessions,
        slash_commands: surface.slash_commands(slot),
        subagents: surface.subagents(slot),
        subagent_instances: instances,
        mcp: surface.mcp_servers(slot),
        processes,
        background_tasks: surface.background_tasks(slot),
        monitors: surface.monitors(slot),
        terminal: surface.terminal(slot),
        pending_ask: asks.first().map(PendingAskWire::from),
        pending_asks: asks.iter().map(PendingAskWire::from).collect(),
        conversation: ConversationWire { turns, cursor, compaction_count },
        header: SessionHeaderWire {
            session_id: header.session_id.clone(),
            seq,
            model: header.model.as_ref().and_then(|model| serde_json::to_value(model).ok()),
            effort: serde_json::to_value(header.effort).unwrap_or(Value::Null),
            permission_mode: header
                .permission_mode
                .as_ref()
                .and_then(|mode| serde_json::to_value(mode).ok()),
            context: serde_json::to_value(header.context).unwrap_or(Value::Null),
            available_models: header
                .available_models
                .iter()
                .filter_map(|model| serde_json::to_value(model).ok())
                .collect(),
            engine: header.engine,
            turn_in_flight: header.turn_in_flight,
        },
        reviews,
        tree_reviews,
        state: SessionStateWire {
            slot: state_at.slot,
            scan_cwd: state_at.scan_cwd,
            queue: state_at.queue,
            queue_ended: state_at.queue_ended,
            voice_listeners: state_at.voice_listeners,
        },
        composer: seat_composer_wire(state, surface, slot),
        work,
        git,
        pr: held.diff.pr,
        closes: held.diff.closes,
        diff: if review { diff } else { None },
    };
    // The tail clock opened before the process read and the resume read falls
    // inside its window, so its slice is the elapsed less that read: the
    // numbers a reader subtracts are disjoint, and the glue that remains is
    // the record's own assembly.
    timings.tail_ms = slice_ms(at) - timings.resume_ms;
    Ok(wire)
}

/// The number a subject's stream is at.
///
/// **One counter per subject per connection.** Each connection keeps the
/// base its own client holds, so the number is that pair's: the subscribe
/// answer states the version its record is at, every patch states the next
/// one, and the server sends them in order. A client holds the version of its
/// own copy: `held + 1` applies, and any other number is a gap - the one way
/// a subject can go stale - answered with one whole read per subject, never a
/// loop. A reconnect or a return from sleep asks for the whole read too,
/// because the patches minted while it was away are gone.
///
/// **The rule for every patch below: an absent field means unchanged.** A
/// field present with a value replaces it, and a record field that is itself
/// optional crosses as a present `null` when it is cleared - which is why
/// those patch fields are `Option<Option<T>>` and a missing key still means
/// keep. An unchanged patch therefore serialises as `{}` and is not sent at
/// all.
///
/// **A patch is written, never read.** The patch types derive `Serialize`
/// only: the server emits them and a client applies JSON. `Deserialize`
/// would also collapse a present `null` into a missing key - serde decodes
/// `Option<Option<T>>` from both as the outer `None` - which is exactly the
/// distinction "absent means unchanged" needs.
///
/// **Dictation has no patch type.** [`Subject::Dictate`]'s subscribe answer
/// carries no record - a take belongs to the connection and its frames are
/// the deltas - so there is nothing for a whole read to replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StreamVersion(pub u64);

/// One list entry in a patch: a record set under its id, or that id removed.
///
/// **The id is the entry's address, not its position.** A set replaces the
/// record holding that id where it stands, a removal takes it out, and the
/// order entries arrive in does not move anything else in the list.
#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PatchEntry<Id, Record> {
    Set { id: Id, record: Record },
    Removed { id: Id },
}

/// One home project's moved fields: absent means unchanged, and a present
/// `null` clears an optional field.
#[derive(Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct HomeProjectPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<HomeProjectWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub would_bind: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chip: Option<Option<forge_workspace::SessionChipInfo>>,
}

/// One home change: only the fields that moved.
///
/// Home's three lists travel by id ([`PatchEntry`]): a project by its org and
/// name, a seat by its slot, a fleet row by its project name. A project travels
/// as its moved fields ([`HomeProjectPatch`]); `unseen` and the whole fields
/// are replaced when they change.
#[derive(Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct HomePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<PatchEntry<ProjectIdentity, HomeProjectPatch>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<PatchEntry<SessionSlot, AgentWire>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet: Option<Vec<PatchEntry<String, FleetRow>>>,
    /// **Its clear arm cannot cross today, and that is not a defect**: the
    /// boot flag this refusal is read from never moves during a run, so no
    /// patch can carry the refused-to-healthy transition. The field is here
    /// to satisfy the record/patch correspondence guard below. A clear would
    /// still not cross with a `skip_serializing_if` dropped here, either:
    /// every patch is diffed against [`HomeWire::fleet_refused`], which
    /// omits itself when it is `None`, so there is no null for `home_patch`
    /// to see.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_refused: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unseen: Option<Vec<SessionSlot>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounts: Option<forge_workspace::AccountPoolView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connectors: Option<ConnectorsWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictate: Option<DictateWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<Option<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forge_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forge_version_short: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_status: Option<Option<Value>>,
}

/// One board change: only the projects whose detail moved.
#[derive(Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct BoardPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<BoardProjectEntry>>,
}

/// One project's board entry: its detail set, or the project removed.
#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BoardProjectEntry {
    /// A project's board, with only the lists that moved. A project the
    /// client has never read arrives with every field set.
    Set {
        identity: ProjectIdentity,
        board: ProjectBoardPatch,
    },
    Removed {
        identity: ProjectIdentity,
    },
}

/// One project's board change: only the lists that moved.
///
/// Rows travel by task id ([`PatchEntry`]): a row added or replaced is a
/// `set`, a deleted row is `removed`. `crons` and `connectors` are replaced
/// whole when they change.
#[derive(Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct ProjectBoardPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    // **A row crosses as the window's own JSON**, never as the whole
    // `BoardRow`: the bulk read strips the brief and history, and a patch
    // that carried them back would undo the trim on every move.
    pub rows: Option<Vec<PatchEntry<TaskId, Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crons: Option<Vec<forge_primitives::CronEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connectors: Option<ProjectConnectorsWire>,
}

/// One seat change: only the fields that moved.
///
/// **The conversation is frames, not this.** A seat's messages already arrive
/// as `Update` frames numbered on the seat's counter; the subscribe answer
/// carries the first window and a gap is answered by the seat's own repair
/// reads. `conversation` is carried here so the patch is total over the
/// record, and a live patch leaves it absent. `pending_ask` is derived from
/// `pending_asks` when the record is built, so a patch that moves one moves
/// the other.
#[derive(Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct SessionPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<SessionSlot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<SessionStateWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub composer: Option<ComposerWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<SessionHeaderWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Option<McpServers>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processes: Option<Option<ProcessSnapshot>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_tasks: Option<Vec<forge_workspace::BackgroundTask>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitors: Option<Vec<MonitorRecord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<Option<forge_primitives::terminal::TerminalSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_ask: Option<Option<PendingAskWire>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_asks: Option<Vec<PendingAskWire>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation: Option<ConversationWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slash_commands: Option<Vec<AvailableCommand>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagents: Option<Vec<AvailableAgent>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_instances: Option<Vec<forge_primitives::runtime::SubagentCard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_index: Option<Arc<FileIndex>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_sessions: Option<Vec<ResumableSessionWire>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviews: Option<ReviewsWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree_reviews: Option<ReviewsWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<forge_primitives::git_diff::GitWorkView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<Option<forge_primitives::git::GitPrInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closes: Option<Vec<forge_primitives::git::GitIssueRef>>,
}

/// One models-page change: only the fields that moved.
///
/// A bench tick, an install and a catalogue check each move one field, so a
/// running bench carries the bench state and nothing of the feed.
#[derive(Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct DictateModelsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_dir: Option<Option<std::path::PathBuf>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaking: Option<TtsView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_use: Option<Vec<InUseModel>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<CatalogueCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updates: Option<Vec<ModelUpdate>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<CatalogueRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install: Option<InstallState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activate: Option<ActivateState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed: Option<Vec<InstalledModel>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bench: Option<BenchState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<BenchResult>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaking_bench: Option<SpeakingBenchState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaking_results: Option<Vec<SpeakingBenchResult>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_aloud: Option<ReadAloudState>,
}

/// One extensions-page change: only the fields that moved.
///
/// The inventory and the update run are the same objects the live frames
/// carry, so a patch that moves either carries what the frame carried.
#[derive(Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct ExtensionsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Option<PluginsInventorySnapshot>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_run: Option<Option<PluginUpdateRun>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lsp: Option<Vec<LspCheckWire>>,
}

/// The patch that carries `new` over `old`, or `None` when nothing moved.
///
/// **The record's own serialised keys are the patch's fields.** A change is
/// found by comparing the two records field by field, so a field added to a
/// record crosses without this function learning its name - which is what
/// keeps the patch total (rule 25) without a second table to drift from the
/// record. Home and the board address their lists by id; every other subject
/// replaces a whole field, because its lists have no ids to address (the
/// seat's stream is numbered by its own frames; the small records change
/// whole).
pub(crate) fn patch_for_record(subject: &Subject, old: &Value, new: &Value) -> Option<Value> {
    match subject {
        Subject::Home => home_patch(old, new),
        Subject::Board { .. } => board_patch(old, new),
        Subject::Session(_) | Subject::DictateModels | Subject::Extensions => {
            whole_fields(old, new)
        }
        // **Three subjects have no patch, for their own reasons.**
        //
        // A take is not a record: its frames are the deltas, and a subscribe
        // is answered with nothing to keep.
        //
        // **The token pool has no push.** Nothing in the stream announces a
        // transcript being written, so nothing ever marks `Usage` dirty; its
        // subscription is one scan on the ask and its version never moves. A
        // patch type for it would be dead code, which is why there is none.
        //
        // **The closed view is read once per opening of its toggle.** The
        // page asks when the toggle opens and releases the subject with the
        // answer, so nothing stays subscribed to patch; a task write reaches
        // that reader through the board's own store, and the next opening
        // reads the shelf again.
        Subject::Dictate | Subject::Usage | Subject::Archived => None,
    }
}

/// The seat's delta: the fields its frames do not carry.
///
/// **A seat's frames deliver nearly everything as it moves** - the
/// conversation, the asks, the processes, the index, the working tree - and
/// the patch exists for what no frame announces: the resolved composer
/// (`machine_turn`'s abort says only "not a handoff"), the review rows, the
/// tree placements and the `/resume` list. Those four are live-patched;
/// `diff` is the review page's own read (`review: true`) and is never a patch
/// field, so a tree move never ships the branch's hunks to every subscriber.
/// Diffing the whole record would re-send whatever a run of frames moved
/// since the base, and for `conversation` alone that is the entire window -
/// the megabytes the frames already drew.
const SEAT_PATCH_FIELDS: &[&str] = &["composer", "reviews", "tree_reviews", "resume_sessions"];

/// What a patch for this subject can carry, as the base keeps it.
///
/// **A connection's patch base is the projection, not the whole record.** A
/// seat's patch can carry only [`SEAT_PATCH_FIELDS`], so holding its whole
/// record per connection buys nothing but megabytes - the conversation and the
/// file index are never patched, and a large seat is tens of megabytes held
/// once per connection that reads it. The other subjects' whole-field patches
/// can carry any field, so their projection is the record itself; the three
/// subjects with no patch at all project to null and their base costs nothing.
pub(crate) fn patch_projection(subject: &Subject, record: &Value) -> Value {
    match subject {
        Subject::Session(_) => {
            let Some(fields) = record.as_object() else {
                return Value::Null;
            };
            let mut projected = serde_json::Map::new();
            for field in SEAT_PATCH_FIELDS {
                if let Some(value) = fields.get(*field) {
                    projected.insert((*field).to_owned(), value.clone());
                }
            }
            Value::Object(projected)
        }
        Subject::Dictate | Subject::Usage | Subject::Archived => Value::Null,
        _ => record.clone(),
    }
}

/// [`patch_projection`] taking the record by value: the same projection, but
/// the fields a patch cannot carry are dropped rather than cloned.
///
/// **The patch cycle projects its fresh record HERE, before answering**, so
/// the answer carries the handful of fields a patch can name rather than a
/// whole seat record across the channel.
pub(crate) fn project_patch(subject: &Subject, record: Value) -> Value {
    match subject {
        Subject::Session(_) => {
            let Value::Object(mut fields) = record else {
                return Value::Null;
            };
            let mut projected = serde_json::Map::new();
            for field in SEAT_PATCH_FIELDS {
                if let Some(value) = fields.remove(*field) {
                    projected.insert((*field).to_owned(), value);
                }
            }
            Value::Object(projected)
        }
        Subject::Dictate | Subject::Usage | Subject::Archived => Value::Null,
        _ => record,
    }
}

/// Every field whose value moved, as itself.
fn whole_fields(old: &Value, new: &Value) -> Option<Value> {
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else {
        return None;
    };
    let mut patch = serde_json::Map::new();
    for (key, value) in new {
        if old.get(key) != Some(value) {
            patch.insert(key.clone(), value.clone());
        }
    }
    (!patch.is_empty()).then_some(Value::Object(patch))
}

/// One field's change: the new value when it differs, `None` otherwise.
fn whole_field(old: Option<&Value>, new: &Value) -> Option<Value> {
    (old != Some(new)).then(|| new.clone())
}

/// The home: its three list fields travel by id, and every other field is
/// replaced whole when it moves.
fn home_patch(old: &Value, new: &Value) -> Option<Value> {
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else {
        return None;
    };
    let mut patch = serde_json::Map::new();
    for (key, value) in new {
        let changed = match key.as_str() {
            "projects" => project_entries_field(old.get(key), value),
            "agents" => entry_field(old.get(key), value, |entry| entry.get("slot").cloned()),
            "fleet" => entry_field(old.get(key), value, |entry| entry.get("project").cloned()),
            _ => whole_field(old.get(key), value),
        };
        if let Some(value) = changed {
            patch.insert(key.clone(), value);
        }
    }
    (!patch.is_empty()).then_some(Value::Object(patch))
}

/// The board: each project's entry carries only its moved lists, its rows
/// addressed by task id; a project that vanished is a removal.
fn board_patch(old: &Value, new: &Value) -> Option<Value> {
    let new = new.get("projects").and_then(Value::as_array)?;
    let old = old.get("projects").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let old_by_id = by_id(old, |entry| entry.get("project").cloned());
    let mut entries = Vec::new();
    let mut kept = std::collections::HashSet::new();
    for entry in new {
        let Some(identity) = entry.get("project").cloned() else { continue };
        let key = id_key(&identity);
        kept.insert(key.clone());
        let board = match old_by_id.get(&key) {
            Some((_, held)) => project_board_field_diff(held, entry),
            None => Some(whole_board_detail(entry)),
        };
        if let Some(board) = board {
            entries.push(serde_json::json!({
                "op": "set",
                "identity": identity,
                "board": board,
            }));
        }
    }
    for (key, (identity, _)) in &old_by_id {
        if !kept.contains(key) {
            entries.push(serde_json::json!({ "op": "removed", "identity": identity }));
        }
    }
    (!entries.is_empty()).then_some(serde_json::json!({ "projects": entries }))
}

/// One project's moved board lists: rows by task id, crons and connectors
/// whole. `project` is the entry's identity and never part of the detail.
fn project_board_field_diff(old: &Value, new: &Value) -> Option<Value> {
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else {
        return None;
    };
    let mut patch = serde_json::Map::new();
    for (key, value) in new {
        let changed = match key.as_str() {
            "project" => None,
            "rows" => board_rows_field(old.get(key), value),
            "attention" => attention_field(old.get(key), value),
            _ => whole_field(old.get(key), value),
        };
        if let Some(value) = changed {
            patch.insert(key.clone(), value);
        }
    }
    (!patch.is_empty()).then_some(Value::Object(patch))
}

/// A row's clock readings, which the page re-derives itself.
///
/// `worked_secs`, `updated_secs_ago` and `wait_secs` are ages computed at the
/// instant of the encode, and `client/src/board/clock.ts` advances every one
/// of them from the row's own anchor. So they move on every encode, and a
/// row whose only difference is one of them has not changed: a board diff
/// that compared them re-sent every row on every patch, which is how one
/// dirty mark came to cost a 725 KB patch carrying the whole board
/// (measured 2026-12-02).
const BOARD_CLOCK_FIELDS: [&str; 3] = ["worked_secs", "updated_secs_ago", "wait_secs"];

/// Whether two board rows are the same row, clock readings aside.
fn board_row_equal(old: &Value, new: &Value) -> bool {
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else {
        return old == new;
    };
    let clock = |key: &str| BOARD_CLOCK_FIELDS.contains(&key);
    old.iter().all(|(key, value)| clock(key) || new.get(key) == Some(value))
        && new.keys().all(|key| clock(key) || old.contains_key(key))
}

/// One project's rows by task id, with a clock-only movement no movement.
fn board_rows_field(old: Option<&Value>, new: &Value) -> Option<Value> {
    entry_field_same(
        old,
        new,
        |row| row.get("task").and_then(|task| task.get("id")).cloned(),
        board_row_equal,
    )
}

/// The window's attention facts, with its encode instant left out.
///
/// `checked_at` is stamped with the moment of every encode, so comparing it
/// would put the block into every patch and make a patch impossible when
/// nothing else moved. It still crosses whenever the block does, so a reader
/// draws the instant of the read that actually carried the facts.
fn attention_field(old: Option<&Value>, new: &Value) -> Option<Value> {
    fn without_instant(value: &Value) -> Value {
        let Some(fields) = value.as_object() else {
            return value.clone();
        };
        Value::Object(
            fields
                .iter()
                .filter(|(key, _)| key.as_str() != "checked_at")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        )
    }
    let same = old.is_some_and(|old| without_instant(old) == without_instant(new));
    (!same).then(|| new.clone())
}

/// A project entry the client has never read: every list of its detail.
fn whole_board_detail(entry: &Value) -> Value {
    let Some(entry) = entry.as_object() else {
        return Value::Object(serde_json::Map::new());
    };
    Value::Object(
        entry
            .iter()
            .filter(|(key, _)| key.as_str() != "project")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

/// A project entry's identity: its org and name, never the whole view.
fn project_identity(entry: &Value) -> Option<Value> {
    let project = entry.get("project")?;
    Some(serde_json::json!({
        "org": project.get("org")?,
        "name": project.get("name")?,
    }))
}

/// The projects list: a project the base holds crosses as the fields that
/// moved, a new project crosses whole, and a vanished one is a removal.
///
/// Before this change a whole-entry `set` here sent the whole record, catalog
/// included, of each project entry that moved, on every flip of the account
/// pool's cooldown/cooling state (governed by the gateway rotation); a hidden
/// page stays subscribed and still receives the patches (measured 2026-12-16:
/// a cooling toggle cost ~233 KB; sustained flip bursts pulled ~118 MB/h).
fn project_entries_field(old: Option<&Value>, new: &Value) -> Option<Value> {
    let old = old.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let new = new.as_array()?;
    let old_by_id = by_id(old, project_identity);
    let mut entries = Vec::new();
    let mut kept = std::collections::HashSet::new();
    for entry in new {
        let Some(entry_id) = project_identity(entry) else { continue };
        let key = id_key(&entry_id);
        kept.insert(key.clone());
        let record = match old_by_id.get(&key) {
            Some((_, held)) => match whole_fields(held, entry) {
                Some(moved) => moved,
                None => continue,
            },
            None => entry.clone(),
        };
        entries.push(serde_json::json!({ "op": "set", "id": entry_id, "record": record }));
    }
    for (key, (entry_id, _)) in &old_by_id {
        if !kept.contains(key) {
            entries.push(serde_json::json!({ "op": "removed", "id": entry_id }));
        }
    }
    (!entries.is_empty()).then_some(Value::Array(entries))
}

/// One list field's delta: a `set` for an entry that is new or moved, a
/// `removed` for an id the new list no longer holds.
fn entry_field(
    old: Option<&Value>,
    new: &Value,
    id: impl Fn(&Value) -> Option<Value>,
) -> Option<Value> {
    entry_field_same(old, new, id, |held, entry| *held == *entry)
}

/// The same, with the caller saying what counts as one entry unchanged.
///
/// **A field some other side re-derives is not a change** - the board's rows
/// carry clock readings the page advances itself - so the comparison is the
/// record's to state rather than this helper's.
fn entry_field_same(
    old: Option<&Value>,
    new: &Value,
    id: impl Fn(&Value) -> Option<Value>,
    same: impl Fn(&Value, &Value) -> bool,
) -> Option<Value> {
    let old = old.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let new = new.as_array()?;
    let old_by_id = by_id(old, &id);
    let mut entries = Vec::new();
    let mut kept = std::collections::HashSet::new();
    for entry in new {
        let Some(entry_id) = id(entry) else { continue };
        let key = id_key(&entry_id);
        kept.insert(key.clone());
        if old_by_id.get(&key).is_none_or(|(_, held)| !same(held, entry)) {
            entries.push(serde_json::json!({ "op": "set", "id": entry_id, "record": entry }));
        }
    }
    for (key, (entry_id, _)) in &old_by_id {
        if !kept.contains(key) {
            entries.push(serde_json::json!({ "op": "removed", "id": entry_id }));
        }
    }
    (!entries.is_empty()).then_some(Value::Array(entries))
}

/// A list keyed by the id its entries carry, each id kept as it crosses.
fn by_id(
    entries: &[Value],
    id: impl Fn(&Value) -> Option<Value>,
) -> std::collections::HashMap<String, (Value, &Value)> {
    entries.iter().filter_map(|entry| id(entry).map(|id| (id_key(&id), (id, entry)))).collect()
}

/// One id as a stable key: an object's fields in a fixed order, so two
/// serialisations of the same slot or project identity match.
fn id_key(id: &Value) -> String {
    match id {
        Value::Object(fields) => {
            let mut names: Vec<&String> = fields.keys().collect();
            names.sort();
            let mut key = String::new();
            for name in names {
                key.push_str(name);
                key.push('\u{0}');
                key.push_str(&id_key(&fields[name]));
                key.push('\u{1}');
            }
            key
        }
        Value::Array(items) => items.iter().map(id_key).collect::<Vec<_>>().join("\u{1}"),
        other => other.to_string(),
    }
}

/// The patch types' proof: what a record carries, its patch can carry, and a
/// field added to either side cannot compile until the other catches up.
///
/// **The fixture is the conversion, not the assertion.** Each `whole_*`
/// function destructures its record without `..` and fills every field of the
/// patch, so a field added to the record - or to the patch - is a compile
/// error here rather than a silent gap on the wire. The conversion is never
/// called: compiling it is what the test asserts.
#[cfg(test)]
mod patches {
    use super::*;
    use forge_workspace::catalogue::DictateModelsSnapshot;

    fn whole_home_project(project: ProjectView) -> HomeProjectWire {
        let ProjectView {
            key,
            name,
            org,
            path,
            display_path,
            accounts,
            fallback_accounts,
            has_model,
            sessions,
        } = project;
        let last_activity = sessions.iter().filter_map(|session| session.last_activity).max();
        HomeProjectWire {
            key,
            name,
            org,
            path,
            display_path,
            accounts,
            fallback_accounts,
            has_model,
            last_activity,
        }
    }

    fn whole_project(record: ProjectWire) -> HomeProjectPatch {
        let ProjectWire { project, work, would_bind, chip } = record;
        HomeProjectPatch {
            project: Some(project),
            work: Some(work),
            would_bind: Some(would_bind),
            chip: Some(chip),
        }
    }

    fn whole_home(record: HomeWire) -> HomePatch {
        let HomeWire {
            projects,
            agents,
            fleet,
            fleet_refused,
            unseen,
            accounts,
            connectors,
            dictate,
            voice,
            cli_version,
            forge_version,
            forge_version_short,
            boot_id,
            service_status,
        } = record;
        HomePatch {
            projects: Some(
                projects
                    .into_iter()
                    .map(|row| PatchEntry::Set {
                        id: ProjectIdentity {
                            org: row.project.org.clone(),
                            name: row.project.name.clone(),
                        },
                        record: whole_project(row),
                    })
                    .collect(),
            ),
            agents: Some(
                agents
                    .into_iter()
                    .map(|row| PatchEntry::Set { id: row.slot.clone(), record: row })
                    .collect(),
            ),
            fleet: Some(
                fleet
                    .into_iter()
                    .map(|row| PatchEntry::Set { id: row.project.clone(), record: row })
                    .collect(),
            ),
            fleet_refused: Some(fleet_refused),
            unseen: Some(unseen),
            accounts: Some(accounts),
            connectors: Some(connectors),
            dictate: Some(dictate),
            voice: Some(voice),
            cli_version: Some(cli_version),
            forge_version: Some(forge_version),
            forge_version_short: Some(forge_version_short),
            boot_id: Some(boot_id),
            service_status: Some(service_status),
        }
    }

    fn whole_board(record: BoardWire) -> BoardPatch {
        let BoardWire { projects } = record;
        BoardPatch {
            projects: Some(
                projects
                    .into_iter()
                    .map(|project| {
                        let ProjectBoardWire { project: identity, rows, crons, connectors, .. } =
                            project;
                        BoardProjectEntry::Set {
                            identity,
                            board: ProjectBoardPatch {
                                rows: Some(
                                    rows.into_iter()
                                        .map(|row| {
                                            // **A row with no id is a sample fault, not
                                            // an empty board**: dropping it here would
                                            // let the compile-proof pass on zero rows.
                                            let id = row
                                                .get("task")
                                                .and_then(|task| task.get("id"))
                                                .and_then(Value::as_str)
                                                .expect("a sampled board row carries its task id");
                                            PatchEntry::Set { id: TaskId::from(id), record: row }
                                        })
                                        .collect(),
                                ),
                                crons: Some(crons),
                                connectors: Some(connectors),
                            },
                        }
                    })
                    .collect(),
            ),
        }
    }

    fn whole_session(record: SessionWire) -> SessionPatch {
        let SessionWire {
            slot,
            state,
            composer,
            header,
            mcp,
            processes,
            background_tasks,
            monitors,
            terminal,
            pending_ask,
            pending_asks,
            conversation,
            slash_commands,
            subagents,
            subagent_instances,
            file_index,
            resume_sessions,
            reviews,
            tree_reviews,
            work,
            git,
            pr,
            closes,
            diff: _,
        } = record;
        SessionPatch {
            slot: Some(slot),
            state: Some(state),
            composer: Some(composer),
            header: Some(header),
            mcp: Some(mcp),
            processes: Some(processes),
            background_tasks: Some(background_tasks),
            monitors: Some(monitors),
            terminal: Some(terminal),
            pending_ask: Some(pending_ask),
            pending_asks: Some(pending_asks),
            conversation: Some(conversation),
            slash_commands: Some(slash_commands),
            subagents: Some(subagents),
            subagent_instances: Some(subagent_instances),
            file_index: Some(file_index),
            resume_sessions: Some(resume_sessions),
            reviews: Some(reviews),
            tree_reviews: Some(tree_reviews),
            work: Some(work),
            git: Some(git),
            pr: Some(pr),
            closes: Some(closes),
        }
    }

    fn whole_dictate_models(record: DictateModelsSnapshot) -> DictateModelsPatch {
        let DictateModelsSnapshot {
            enabled,
            models_dir,
            speaking,
            in_use,
            check,
            updates,
            rows,
            install,
            activate,
            installed,
            bench,
            results,
            speaking_bench,
            speaking_results,
            read_aloud,
        } = record;
        DictateModelsPatch {
            enabled: Some(enabled),
            models_dir: Some(models_dir),
            speaking: Some(speaking),
            in_use: Some(in_use),
            check: Some(check),
            updates: Some(updates),
            rows: Some(rows),
            install: Some(install),
            activate: Some(activate),
            installed: Some(installed),
            bench: Some(bench),
            results: Some(results),
            speaking_bench: Some(speaking_bench),
            speaking_results: Some(speaking_results),
            read_aloud: Some(read_aloud),
        }
    }

    fn whole_extensions(record: ExtensionsWire) -> ExtensionsPatch {
        let ExtensionsWire { snapshot, update_run, lsp } = record;
        ExtensionsPatch { snapshot: Some(snapshot), update_run: Some(update_run), lsp: Some(lsp) }
    }

    #[test]
    fn the_home_patch_carries_every_home_field() {
        let _: fn(HomeWire) -> HomePatch = whole_home;
    }

    #[test]
    fn the_home_project_patch_carries_every_project_field() {
        let _: fn(ProjectWire) -> HomeProjectPatch = whole_project;
    }

    #[test]
    fn the_home_project_wire_carries_every_project_view_field() {
        let _: fn(ProjectView) -> HomeProjectWire = whole_home_project;
    }

    #[test]
    fn the_board_patch_carries_every_board_field() {
        let _: fn(BoardWire) -> BoardPatch = whole_board;
    }

    /// **Every session field but `diff`, which no patch may carry.** `diff` is
    /// the one session field a patch never carries: it belongs to the
    /// review-scoped read alone.
    #[test]
    fn the_session_patch_carries_every_session_field() {
        let _: fn(SessionWire) -> SessionPatch = whole_session;
    }

    #[test]
    fn the_dictate_models_patch_carries_every_field() {
        let _: fn(DictateModelsSnapshot) -> DictateModelsPatch = whole_dictate_models;
    }

    #[test]
    fn the_extensions_patch_carries_every_extensions_field() {
        let _: fn(ExtensionsWire) -> ExtensionsPatch = whole_extensions;
    }

    /// Every subject states whether its deltas are a patch or its own frames:
    /// a variant added to the wire fails to compile here until that is decided.
    #[test]
    fn every_subject_has_a_patch_decision() {
        fn carries(subject: &Subject) -> &'static str {
            match subject {
                Subject::Home => "home patch",
                Subject::Board { .. } => "board patch",
                Subject::Session(_) => "session patch",
                Subject::Usage => "no push: one scan on the ask, and its version never moves",
                Subject::DictateModels => "dictate models patch",
                Subject::Extensions => "extensions patch",
                Subject::Dictate => "no record: its own frames are the deltas",
                Subject::Archived => {
                    "no patch: read once per opening, and nothing stays subscribed"
                }
            }
        }
        let _: fn(&Subject) -> &'static str = carries;
    }

    /// The rule, at the wire: a patch with nothing changed is an empty object,
    /// so an unchanged subject sends nothing at all.
    #[test]
    fn an_unchanged_patch_carries_no_keys() {
        let patches = [
            ("home", serde_json::to_value(HomePatch::default()).expect("home")),
            ("board", serde_json::to_value(BoardPatch::default()).expect("board")),
            ("session", serde_json::to_value(SessionPatch::default()).expect("session")),
            (
                "dictate models",
                serde_json::to_value(DictateModelsPatch::default()).expect("dictate models"),
            ),
            ("extensions", serde_json::to_value(ExtensionsPatch::default()).expect("extensions")),
        ];
        for (subject, patch) in patches {
            assert_eq!(
                patch,
                serde_json::json!({}),
                "an unchanged {subject} patch must carry no keys",
            );
        }
    }

    /// A record field that is itself optional needs three states on the wire:
    /// absent (keep), present with a value (replace), present `null` (clear).
    #[test]
    fn a_cleared_optional_field_crosses_as_null_not_absent() {
        let cleared = HomePatch { cli_version: Some(None), ..HomePatch::default() };
        assert_eq!(
            serde_json::to_value(cleared).expect("json"),
            serde_json::json!({ "cli_version": null }),
            "clearing a value is a present null, not an absent key",
        );

        let set = HomePatch { forge_version: Some("build".to_owned()), ..HomePatch::default() };
        assert_eq!(
            serde_json::to_value(set).expect("json"),
            serde_json::json!({ "forge_version": "build" }),
            "a changed plain field crosses alone",
        );
    }

    /// One list vocabulary for every subject: a set replaces by id, a removal
    /// takes the id out.
    #[test]
    fn a_list_entry_is_a_set_or_a_removal_by_id() {
        let set: PatchEntry<String, u32> = PatchEntry::Set { id: "row".to_owned(), record: 7 };
        assert_eq!(
            serde_json::to_value(set).expect("json"),
            serde_json::json!({ "op": "set", "id": "row", "record": 7 }),
        );
        let removed: PatchEntry<String, u32> = PatchEntry::Removed { id: "row".to_owned() };
        assert_eq!(
            serde_json::to_value(removed).expect("json"),
            serde_json::json!({ "op": "removed", "id": "row" }),
        );
    }

    fn a_slot(org: &str, project: &str, label: &str) -> Value {
        serde_json::json!({ "org": org, "project": project, "label": label })
    }

    fn a_home() -> Value {
        serde_json::json!({
            "projects": [{
                "project": { "org": "TestOrg", "name": "proj" },
                "work": { "branch": "main", "changed": 0, "gate": "in_repo" },
                "would_bind": true,
                "chip": null,
            }],
            "agents": [{
                "slot": a_slot("TestOrg", "proj", "orchestrator"),
                "label": "orchestrator",
                "lifecycle": "Idle",
            }],
            "fleet": [{ "project": "proj", "live_threads": 1, "slots": null, "queue": 0 }],
            "unseen": [],
            "accounts": { "loading": [] },
            "connectors": {
                "gotify": { "connected": false },
                "slack": { "connected_workspaces": [], "load_failed": false },
            },
            "dictate": { "enabled": false, "snapshot": null, "models_dir": null },
            "voice": { "enabled": false, "models_dir": null },
            "cli_version": null,
            "forge_version": "1.2.3",
            "forge_version_short": "abc",
            "boot_id": "boot",
            "service_status": null,
        })
    }

    fn a_board() -> Value {
        serde_json::json!({
            "projects": [{
                "project": { "org": "TestOrg", "name": "proj" },
                "rows": [{
                    "task": { "id": "t1", "subject": "a row" },
                    "worked_secs": 1,
                }],
                "rows_total": 1,
                "crons": [],
                "connectors": { "gotify": [], "slack": [] },
            }],
        })
    }

    fn a_session() -> Value {
        serde_json::json!({
            "slot": a_slot("TestOrg", "proj", "orchestrator"),
            "composer": { "machine": null, "bind": "hold", "mode": "toggle", "notice": null },
            "header": { "seq": 7 },
            "resume_sessions": [],
        })
    }

    fn an_extensions() -> Value {
        serde_json::json!({ "snapshot": null, "update_run": null, "lsp": [] })
    }

    fn dictate_models() -> Value {
        serde_json::json!({ "enabled": false, "models_dir": null, "bench": null, "rows": [] })
    }

    fn usage() -> Value {
        serde_json::json!({
            "today": { "by_model": [], "by_project": [], "total": { "label": "TOTAL" } },
            "week": { "by_model": [], "by_project": [], "total": { "label": "TOTAL" } },
            "month": { "by_model": [], "by_project": [], "total": { "label": "TOTAL" } },
            "lifetime": { "by_model": [], "by_project": [], "total": { "label": "TOTAL" } },
            "pricing_available": false,
        })
    }

    /// A record that did not move sends nothing at all.
    #[test]
    fn an_unchanged_record_makes_no_patch() {
        for (subject, record) in [
            (Subject::Home, a_home()),
            (board_subject(), a_board()),
            (Subject::Session(fixture_seat()), a_session()),
            (Subject::Extensions, an_extensions()),
            (Subject::DictateModels, dictate_models()),
            (Subject::Usage, usage()),
        ] {
            assert_eq!(
                patch_for_record(&subject, &record, &record),
                None,
                "{subject:?} sent a patch with nothing changed",
            );
        }
    }

    /// Home's lists travel by id: a changed agent is one entry, a vanished
    /// project is a removal, and a whole field is replaced as itself.
    #[test]
    fn a_home_patch_carries_only_what_moved() {
        let old = a_home();
        let mut new = old.clone();
        new["agents"][0]["label"] = serde_json::json!("renamed");
        let patch = patch_for_record(&Subject::Home, &old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({
                "agents": [{
                    "op": "set",
                    "id": a_slot("TestOrg", "proj", "orchestrator"),
                    "record": new["agents"][0],
                }],
            }),
            "only the moved agent crosses, addressed by its slot",
        );

        let mut new = old.clone();
        new["projects"] = serde_json::json!([]);
        new["cli_version"] = serde_json::json!({ "installed": "2", "latest": "2" });
        let patch = patch_for_record(&Subject::Home, &old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({
                "projects": [{
                    "op": "removed",
                    "id": { "org": "TestOrg", "name": "proj" },
                }],
                "cli_version": { "installed": "2", "latest": "2" },
            }),
            "the removed project is named and the whole field is replaced",
        );
    }

    /// Board rows travel by task id inside their project's entry, and a
    /// vanished project is a removal.
    #[test]
    fn a_board_patch_carries_the_moved_rows_and_projects() {
        let old = a_board();
        let mut new = old.clone();
        new["projects"][0]["rows"][0]["task"]["subject"] = serde_json::json!("a renamed row");
        let patch = patch_for_record(&board_subject(), &old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({
                "projects": [{
                    "op": "set",
                    "identity": { "org": "TestOrg", "name": "proj" },
                    "board": {
                        "rows": [{
                            "op": "set",
                            "id": "t1",
                            "record": new["projects"][0]["rows"][0],
                        }],
                    },
                }],
            }),
            "the row crosses under its task id and nothing else does",
        );

        let mut new = old.clone();
        new["projects"] = serde_json::json!([]);
        let patch = patch_for_record(&board_subject(), &old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({
                "projects": [{
                    "op": "removed",
                    "identity": { "org": "TestOrg", "name": "proj" },
                }],
            }),
        );
    }

    /// **A blocks-only movement is a row change.** `blocks` is derived on
    /// read, so a row that gains or loses a waiter crosses alone in the patch
    /// rather than staying stale until another field moves.
    #[test]
    fn a_blocks_only_change_re_sends_that_row() {
        let mut old = a_board();
        old["projects"][0]["rows"][0]["blocks"] = serde_json::json!(["t2"]);
        let mut new = old.clone();
        new["projects"][0]["rows"][0]["blocks"] = serde_json::json!(["t2", "t3"]);
        let patch = patch_for_record(&board_subject(), &old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({
                "projects": [{
                    "op": "set",
                    "identity": { "org": "TestOrg", "name": "proj" },
                    "board": {
                        "rows": [{
                            "op": "set",
                            "id": "t1",
                            "record": new["projects"][0]["rows"][0],
                        }],
                    },
                }],
            }),
            "a blocks-only movement re-sends that row under its task id",
        );
    }

    /// **A clock reading is not a change.** The board's ages are re-derived at
    /// draw time from the row's own anchor (`client/src/board/clock.ts`), and
    /// all three move on every encode, so diffing them made every board patch
    /// a whole board: 299/299 rows re-sent at ~725 KB per patch, several a
    /// minute, while nothing on the board had actually moved (measured
    /// 2026-12-02 from a guest socket and the client's frame log).
    #[test]
    fn a_board_row_that_only_aged_makes_no_patch() {
        let old = a_board();
        let mut new = old.clone();
        new["projects"][0]["rows"][0]["worked_secs"] = serde_json::json!(61);
        new["projects"][0]["rows"][0]["updated_secs_ago"] = serde_json::json!(700);
        new["projects"][0]["rows"][0]["wait_secs"] = serde_json::json!(700);
        assert_eq!(
            patch_for_record(&board_subject(), &old, &new),
            None,
            "a row whose only movement is its clock is not news",
        );
    }

    /// The window's `checked_at` is stamped with the instant of every encode,
    /// so diffing it would put the attention block into every patch and make
    /// a patch with nothing else moved impossible.
    #[test]
    fn a_board_re_encode_at_a_new_instant_makes_no_patch() {
        let mut old = a_board();
        old["projects"][0]["attention"] = serde_json::json!({
            "last_look": null,
            "checked_at": "2026-12-02T03:50:29.870513Z",
            "delta": { "moved": 1, "landed": 0, "expired": 0, "merged": 0 },
        });
        let mut new = old.clone();
        new["projects"][0]["attention"]["checked_at"] =
            serde_json::json!("2026-12-02T03:50:32.931056Z");
        assert_eq!(patch_for_record(&board_subject(), &old, &new), None);

        new["projects"][0]["attention"]["delta"]["moved"] = serde_json::json!(2);
        let patch = patch_for_record(&board_subject(), &old, &new).expect("a patch");
        let projects = patch["projects"].as_array().expect("the entry list");
        assert_eq!(
            projects[0]["board"]["attention"], new["projects"][0]["attention"],
            "a moved count carries the block whole, checked_at and all",
        );
    }

    /// **The masked fields are the row's clock, and nothing else.** The row
    /// below is a full literal on purpose: a field added to `BoardRow` is a
    /// compile error here, and a field the fixture advances has to be masked
    /// (or declared not a clock) rather than compared or silently dropped.
    #[test]
    fn the_board_rows_clock_is_exactly_the_masked_fields() {
        fn row(advanced: u64) -> forge_workspace::board::BoardRow {
            // The task itself was not touched between the two encodes: only
            // what the encode derives from the instant moves.
            let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
            forge_workspace::board::BoardRow {
                task: forge_primitives::tasks::Task {
                    id: "t1".into(),
                    project_name: "proj".to_owned(),
                    subject: "a row".to_owned(),
                    active_form: None,
                    detail: None,
                    status: forge_primitives::tasks::TaskStatus::InProgress,
                    kind: forge_primitives::tasks::TaskKind::Finite,
                    owner: None,
                    parent: Some("epic".into()),
                    waiting_on: None,
                    request: None,
                    estimate: None,
                    cadence: None,
                    rank: None,
                    verify: None,
                    attested: None,
                    reserved: None,
                    links: Vec::new(),
                    evidence: None,
                    version: 0,
                    archived_at: None,
                    created_at: at,
                    updated_at: at,
                },
                worked_secs: advanced,
                updated_secs_ago: advanced,
                owner_live: true,
                wait_secs: Some(advanced),
                marks: forge_workspace::board::Marks::default(),
                rollup: Some((1, 1)),
                parent_subject: Some("epic".to_owned()),
                blocks: Vec::new(),
                history: Vec::new(),
                history_total: 0,
            }
        }
        let before = super::window_row(&row(100));
        let after = super::window_row(&row(110));
        assert!(board_row_equal(&before, &after), "a clock-only movement is a change: {before}");
        let mut moved: Vec<&str> = before
            .as_object()
            .expect("a row is an object")
            .keys()
            .chain(after.as_object().expect("and so is the next").keys())
            .filter(|key| before.get(*key) != after.get(*key))
            .map(String::as_str)
            .collect();
        moved.sort_unstable();
        moved.dedup();
        let mut masked = BOARD_CLOCK_FIELDS.to_vec();
        masked.sort_unstable();
        assert_eq!(
            moved, masked,
            "a field derived at the instant is the mask's to name, not the diff's to compare",
        );
    }

    /// **A dependency wait's blockers cross as a JSON array, and a row's
    /// derived `blocks` list does too.** Both are arrays of ids on the wire;
    /// a `null` or a bare string for either is a client drawing no wait or
    /// no reverse edge.
    #[test]
    fn a_board_row_carries_an_array_on_and_blocks() {
        let at = std::time::UNIX_EPOCH;
        let row = forge_workspace::board::BoardRow {
            task: forge_primitives::tasks::Task {
                id: "t-waiter".into(),
                project_name: "proj".to_owned(),
                subject: "a multi-blocker waiter".to_owned(),
                active_form: None,
                detail: None,
                status: forge_primitives::tasks::TaskStatus::Waiting,
                kind: forge_primitives::tasks::TaskKind::Finite,
                owner: None,
                parent: None,
                waiting_on: Some(forge_primitives::tasks::Waiting {
                    kind: Some(forge_primitives::tasks::WaitingKind::Dependency),
                    detail: None,
                    question: None,
                    on: vec![
                        forge_primitives::tasks::TaskId::from("t-2"),
                        forge_primitives::tasks::TaskId::from("t-3"),
                    ],
                    verification: false,
                    parked: false,
                    replan: false,
                    since: None,
                    raised_at: None,
                    due: None,
                    acknowledged_at: None,
                    snoozed: None,
                    expired_at: None,
                }),
                request: None,
                estimate: None,
                cadence: None,
                rank: None,
                verify: None,
                attested: None,
                reserved: None,
                links: Vec::new(),
                evidence: None,
                version: 1,
                archived_at: None,
                created_at: at,
                updated_at: at,
            },
            worked_secs: 0,
            updated_secs_ago: 0,
            owner_live: true,
            wait_secs: None,
            marks: forge_workspace::board::Marks::default(),
            rollup: None,
            parent_subject: None,
            blocks: vec![
                forge_primitives::tasks::TaskId::from("t-4"),
                forge_primitives::tasks::TaskId::from("t-5"),
            ],
            history: Vec::new(),
            history_total: 0,
        };
        let encoded = super::window_row(&row);
        assert_eq!(
            encoded["task"]["waiting_on"]["on"],
            serde_json::json!(["t-2", "t-3"]),
            "a dependency wait's blockers cross as a JSON array of ids",
        );
        assert!(
            encoded["task"]["waiting_on"]["on"].is_array(),
            "on is an array, not a string or null",
        );
        assert_eq!(
            encoded["blocks"],
            serde_json::json!(["t-4", "t-5"]),
            "the derived blocks list crosses as a JSON array of ids",
        );
        assert!(encoded["blocks"].is_array(), "blocks is an array, not a string or null");
    }

    /// **A non-dependency wait crosses with `on` as an empty JSON array**,
    /// never omitted or null: a client narrowing `on` reads an array for
    /// every wait kind.
    #[test]
    fn a_user_wait_row_carries_an_empty_on_array() {
        let at = std::time::UNIX_EPOCH;
        let row = forge_workspace::board::BoardRow {
            task: forge_primitives::tasks::Task {
                id: "t-user".into(),
                project_name: "proj".to_owned(),
                subject: "a user wait".to_owned(),
                active_form: None,
                detail: None,
                status: forge_primitives::tasks::TaskStatus::Waiting,
                kind: forge_primitives::tasks::TaskKind::Finite,
                owner: None,
                parent: None,
                waiting_on: Some(forge_primitives::tasks::Waiting {
                    kind: Some(forge_primitives::tasks::WaitingKind::User),
                    detail: Some("which shape?".to_owned()),
                    question: Some("Which shape?".to_owned()),
                    on: Vec::new(),
                    verification: false,
                    parked: false,
                    replan: false,
                    since: None,
                    raised_at: None,
                    due: None,
                    acknowledged_at: None,
                    snoozed: None,
                    expired_at: None,
                }),
                request: None,
                estimate: None,
                cadence: None,
                rank: None,
                verify: None,
                attested: None,
                reserved: None,
                links: Vec::new(),
                evidence: None,
                version: 1,
                archived_at: None,
                created_at: at,
                updated_at: at,
            },
            worked_secs: 0,
            updated_secs_ago: 0,
            owner_live: true,
            wait_secs: Some(0),
            marks: forge_workspace::board::Marks::default(),
            rollup: None,
            parent_subject: None,
            blocks: Vec::new(),
            history: Vec::new(),
            history_total: 0,
        };
        let encoded = super::window_row(&row);
        assert_eq!(
            encoded["task"]["waiting_on"]["kind"],
            serde_json::json!("user"),
            "the row's user wait crosses as itself",
        );
        assert_eq!(
            encoded["task"]["waiting_on"]["on"],
            serde_json::json!([]),
            "a user wait crosses with an empty on array",
        );
        assert!(
            encoded["task"]["waiting_on"]["on"].is_array(),
            "on is an array for a user wait too, not omitted or null",
        );
    }

    /// A seat patch replaces whole fields - the seat's list fields have no
    /// ids to address, and its stream is versioned by its own frame numbers.
    ///
    /// **Both sides are projected first**, exactly as `write_snapshot` and
    /// the patch cycle do: the base is what a patch can carry, so a field
    /// outside the projection is not the diff's to see.
    #[test]
    fn a_seat_patch_carries_the_whole_moved_field() {
        fn seat_patch(old: &Value, new: &Value) -> Option<Value> {
            let subject = Subject::Session(fixture_seat());
            patch_for_record(
                &subject,
                &patch_projection(&subject, old),
                &patch_projection(&subject, new),
            )
        }

        let old = a_session();
        let mut new = old.clone();
        new["composer"]["machine"] = serde_json::json!({ "kind": "compacting" });
        let patch = seat_patch(&old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({ "composer": new["composer"] }),
            "one whole field, no entries",
        );

        // **The conversation is frames, not a patch.** A run of chat frames
        // since the base moves it, and re-sending the window here would send
        // the megabytes the frames already drew.
        let mut new = old.clone();
        new["conversation"] = serde_json::json!({ "turns": [{ "messages": [] }] });
        assert_eq!(seat_patch(&old, &new), None, "a conversation-only change is not a patch");

        // The review diff is a read, never a patch: a diff-only change sends
        // nothing to any subscriber.
        let mut old = a_session();
        old["diff"] = serde_json::json!({
            "worktree": "clean",
            "branch_ahead": "clean",
            "base": null,
            "base_error": null,
            "truncated": false,
        });
        let mut new = old.clone();
        new["diff"]["truncated"] = serde_json::json!(true);
        assert_eq!(seat_patch(&old, &new), None, "a diff-only change is not a patch");

        let mut new = old.clone();
        new["reviews"] = serde_json::json!({
            "threads": { "outcome": "read", "value": [] },
            "reviews": { "outcome": "read", "value": [] },
        });
        assert_eq!(
            seat_patch(&old, &new),
            Some(serde_json::json!({ "reviews": new["reviews"] })),
            "a review row crossed as its own field",
        );
    }

    /// **The base a patch is diffed against is the projection, not the
    /// record.** A seat's base holds the fields its patch can name and none of
    /// the megabytes no patch can carry; the subjects with no patch hold
    /// nothing.
    #[test]
    fn a_seat_base_is_the_projection_a_patch_can_carry() {
        let mut record = a_session();
        record["diff"] = serde_json::json!({
            "worktree": "clean",
            "branch_ahead": "clean",
            "base": null,
            "base_error": null,
            "truncated": false,
        });
        let projected = patch_projection(&Subject::Session(fixture_seat()), &record);
        let fields = projected.as_object().expect("a seat's projection is an object");
        for field in fields.keys() {
            assert!(
                SEAT_PATCH_FIELDS.contains(&field.as_str()),
                "the projection carries {field}, which no patch can name",
            );
        }
        for present in ["composer", "resume_sessions"] {
            assert!(fields.contains_key(present), "the projection dropped {present}");
        }
        assert!(
            !fields.contains_key("diff"),
            "the projection carried diff, which no patch may send"
        );
        assert_eq!(patch_projection(&Subject::Usage, &usage()), Value::Null);
        assert_eq!(patch_projection(&Subject::Dictate, &Value::Null), Value::Null);
    }

    /// **The by-value projection drops what a patch cannot carry and moves
    /// the rest**, and the subjects with no patch or a whole-record patch
    /// project the same way the seed projection does.
    #[test]
    fn project_patch_drops_unpatched_seat_fields_and_moves_the_rest() {
        let record = serde_json::json!({
            "composer": { "machine": null },
            "reviews": [],
            "tree_reviews": [],
            "resume_sessions": [],
            "diff": { "base": null },
            "conversation": ["megabytes"],
            "file_index": ["more"],
        });
        let projected = project_patch(&Subject::Session(fixture_seat()), record);
        let fields = projected.as_object().expect("a seat's projection is an object");
        for field in fields.keys() {
            assert!(
                SEAT_PATCH_FIELDS.contains(&field.as_str()),
                "the projection carries {field}, which no patch can name",
            );
        }
        for present in SEAT_PATCH_FIELDS {
            assert!(fields.contains_key(*present), "the projection dropped {present}");
        }
        assert!(
            !fields.contains_key("diff"),
            "the projection carries diff, which no patch may send"
        );
        assert_eq!(
            fields.get("composer"),
            Some(&serde_json::json!({ "machine": null })),
            "the carried field's value moved whole",
        );

        let home = serde_json::json!({ "fleet": [], "unsupported_field": 1 });
        assert_eq!(
            project_patch(&Subject::Home, home.clone()),
            home,
            "a non-session subject returns its record unchanged",
        );
        let board = serde_json::json!({ "rows": [1] });
        assert_eq!(
            project_patch(
                &Subject::Board { org: "TestOrg".to_owned(), name: "proj".to_owned() },
                board.clone()
            ),
            board,
            "a board subject returns its record unchanged",
        );
        for subject in [Subject::Dictate, Subject::Usage, Subject::Archived] {
            assert_eq!(
                project_patch(&subject, serde_json::json!({ "x": 1 })),
                Value::Null,
                "a subject with no patch projects to null",
            );
        }
        assert_eq!(
            project_patch(&Subject::Session(fixture_seat()), Value::Null),
            Value::Null,
            "a non-object seat record projects to null",
        );
    }

    /// A home project's identity is its org and name. A field moving inside the
    /// project view must not read as one project removed and another added.
    #[test]
    fn a_home_project_keeps_its_identity_when_a_field_moves_inside_it() {
        let old = a_home();
        let mut new = old.clone();
        new["projects"][0]["project"]["last_activity"] =
            serde_json::json!({ "secs_since_epoch": 7, "nanos_since_epoch": 0 });
        let patch = patch_for_record(&Subject::Home, &old, &new).expect("a patch");
        let entries = patch["projects"].as_array().expect("the project entries");
        assert_eq!(entries.len(), 1, "one project read as two: {patch}");
        assert_eq!(entries[0]["op"], "set");
        assert_eq!(
            entries[0]["id"],
            serde_json::json!({ "org": "TestOrg", "name": "proj" }),
            "the identity is the org and name pair",
        );
        assert_eq!(
            entries[0]["record"],
            serde_json::json!({ "project": new["projects"][0]["project"] }),
            "only the project view that moved crosses",
        );
    }

    /// A chip and binding-answer move sends those two fields and nothing else of
    /// the project entry; a cleared chip crosses as a present null.
    #[test]
    fn a_home_project_patch_carries_only_the_fields_that_moved() {
        let old = a_home();
        let mut new = old.clone();
        new["projects"][0]["would_bind"] = serde_json::json!(false);
        new["projects"][0]["chip"] =
            serde_json::json!({ "account_name": "Acct", "state": "rate_limited" });
        let patch = patch_for_record(&Subject::Home, &old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({
                "projects": [{
                    "op": "set",
                    "id": { "org": "TestOrg", "name": "proj" },
                    "record": {
                        "would_bind": false,
                        "chip": { "account_name": "Acct", "state": "rate_limited" },
                    },
                }],
            }),
            "a project's chip and binding cross alone; the rest of the entry stays home",
        );

        let mut cleared = new.clone();
        cleared["projects"][0]["chip"] = serde_json::json!(null);
        let patch = patch_for_record(&Subject::Home, &new, &cleared).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({
                "projects": [{
                    "op": "set",
                    "id": { "org": "TestOrg", "name": "proj" },
                    "record": { "chip": null },
                }],
            }),
            "a cleared chip is a present null; absent means unchanged",
        );
        assert_eq!(
            patch_for_record(&Subject::Home, &new, &new),
            None,
            "an unchanged project sends nothing",
        );
    }

    /// A move inside the project's work state sends the whole work object and
    /// nothing else of the project entry.
    #[test]
    fn a_home_project_patch_carries_a_moved_work_field_alone() {
        let old = a_home();
        let mut new = old.clone();
        new["projects"][0]["work"]["branch"] = serde_json::json!("feature");
        let patch = patch_for_record(&Subject::Home, &old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({
                "projects": [{
                    "op": "set",
                    "id": { "org": "TestOrg", "name": "proj" },
                    "record": { "work": new["projects"][0]["work"] },
                }],
            }),
            "a moved work field crosses whole, and the rest of the entry stays home",
        );
    }

    /// A project the connection's base does not hold crosses whole; one it held
    /// and no longer sees is a removal.
    #[test]
    fn a_home_project_patch_carries_a_new_project_whole_and_names_a_removal() {
        let old = a_home();
        let fresh = serde_json::json!({
            "project": { "org": "TestOrg", "name": "next", "last_activity": null },
            "work": { "branch": "main", "changed": 0, "gate": "in_repo" },
            "would_bind": true,
            "chip": null,
        });
        let mut new = old.clone();
        new["projects"].as_array_mut().expect("projects").push(fresh.clone());
        let patch = patch_for_record(&Subject::Home, &old, &new).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({ "projects": [{
                "op": "set",
                "id": { "org": "TestOrg", "name": "next" },
                "record": fresh,
            }]}),
            "a project the connection has never read crosses whole",
        );

        let mut gone = old.clone();
        gone["projects"] = serde_json::json!([]);
        let patch = patch_for_record(&Subject::Home, &old, &gone).expect("a patch");
        assert_eq!(
            patch,
            serde_json::json!({ "projects": [{
                "op": "removed",
                "id": { "org": "TestOrg", "name": "proj" },
            }]}),
        );
    }

    /// The small records replace a whole field per change, and a field no
    /// table knows about still crosses - the rule-25 control.
    #[test]
    fn the_small_records_carry_any_moved_field() {
        let old = an_extensions();
        let mut new = old.clone();
        new["lsp"] = serde_json::json!([{ "server": "rust-analyzer", "on_path": true }]);
        assert_eq!(
            patch_for_record(&Subject::Extensions, &old, &new),
            Some(serde_json::json!({ "lsp": new["lsp"] })),
        );

        let old = dictate_models();
        let mut new = old.clone();
        new["bench"] = serde_json::json!({ "kind": "running" });
        assert_eq!(
            patch_for_record(&Subject::DictateModels, &old, &new),
            Some(serde_json::json!({ "bench": { "kind": "running" } })),
        );

        let old = usage();
        let mut new = old.clone();
        new["pricing_available"] = serde_json::json!(true);
        assert_eq!(
            patch_for_record(&Subject::Usage, &old, &new),
            None,
            "the token pool has no push, so it has no patch",
        );

        let old = a_home();
        let mut new = old.clone();
        new["a_field_added_later"] = serde_json::json!(7);
        assert_eq!(
            patch_for_record(&Subject::Home, &old, &new),
            Some(serde_json::json!({ "a_field_added_later": 7 })),
            "a field no table knows about still crosses",
        );
    }
}

#[cfg(test)]
mod tests {
    /// **The queue a view reads is three fields.** The attachments the task
    /// keeps for the started row are core-side, and the seat read is where
    /// they are dropped: `QueuedPrompt.attachments` is `#[serde(skip)]`, so no
    /// seat record read carries a payload (#2440). The started row itself
    /// carries its images' base64 by design - the attachment row opens onto
    /// the picture - so the payload rides exactly once, on the frame that
    /// draws it, and never on the queue copy a view reads every poll.
    #[test]
    fn the_served_queue_carries_no_attachment_payload() {
        let state = super::SessionStateWire {
            slot: forge_primitives::SessionSlot::orchestrator("TestOrg", "proj"),
            scan_cwd: std::path::PathBuf::from("/tmp/proj"),
            queue: vec![forge_workspace::protocol::QueuedPrompt {
                uuid: "p1".to_owned(),
                source: forge_workspace::protocol::PromptSource::You,
                text: "hello".to_owned(),
                attachments: vec![forge_primitives::ImageAttachment {
                    data: "iVBORw0KGgo=".to_owned(),
                    mime_type: "image/png".to_owned(),
                }],
                pending_send: false,
            }],
            queue_ended: None,
            voice_listeners: 0,
        };
        let encoded = serde_json::to_string(&state).expect("the state encodes");
        assert!(
            !encoded.contains("iVBORw0KGgo=") && !encoded.contains("\"attachments\""),
            "the queue a view reads carries no attachment payload: {encoded}",
        );
        assert!(
            encoded.contains("\"uuid\":\"p1\"") && encoded.contains("\"text\":\"hello\""),
            "and carries the row a view draws: {encoded}",
        );
    }

    /// **A held vault batch crosses under its own ask kind**, carrying the
    /// draft's draw fields: the dock's `vaultBatchFrom` reads `kind`,
    /// `request` and the draft's own keys.
    #[test]
    fn a_vault_batch_ask_encodes_with_its_own_kind() {
        use forge_primitives::vault::{VaultBatchDraft, VaultBatchItem, VaultDraft, VaultTool};

        let draft = VaultBatchDraft::new(vec![
            VaultBatchItem::from_draft(&VaultDraft::new(
                VaultTool::Get,
                "read the password for 'bank'",
            )),
            VaultBatchItem::from_draft(&VaultDraft::new(
                VaultTool::Trash,
                "move 'bank' to the trash",
            )),
        ])
        .with_unlock_state(true);
        let encoded = serde_json::to_value(super::PendingAskWire::from(&PendingAsk::VaultBatch(
            Box::new(draft.clone()),
        )))
        .expect("the ask encodes");
        assert_eq!(encoded.get("kind").and_then(Value::as_str), Some("vault_batch"));
        let request = encoded.get("request").expect("the draft rides the request");
        let id = draft.id.to_string();
        assert_eq!(request.get("id").and_then(Value::as_str), Some(id.as_str()));
        assert_eq!(request.get("summary").and_then(Value::as_str), Some(draft.summary.as_str()));
        assert_eq!(request.get("needs_unlock").and_then(Value::as_bool), Some(true));
        let actions = request.get("actions").and_then(Value::as_array).expect("the actions");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].get("tool").and_then(Value::as_str), Some("vault__get"));
        assert_eq!(actions[1].get("tool").and_then(Value::as_str), Some("vault__trash"));
    }

    /// The transcript rows one turn leaves: what the user wrote, what the
    /// assistant said, and the result that closes it. The result carries a
    /// `uuid`, which is what the fold names the turn by - so a turn's report
    /// has a key, and a key is what a page's cursor is.
    fn a_turns_rows(turn: usize) -> String {
        format!(
            r#"{{"type":"user","uuid":"u{turn}","message":{{"role":"user","content":"turn {turn}"}}}}
{{"type":"assistant","uuid":"a{turn}","message":{{"id":"m{turn}","role":"assistant","model":"claude-opus-5","content":[{{"type":"text","text":"reply {turn}"}}]}}}}
{{"type":"result","uuid":"r{turn}","subtype":"success","duration_ms":1,"duration_api_ms":1,"is_error":false,"num_turns":1,"session_id":"s"}}"#
        )
    }

    /// **The row states the check its diff was read against.** The store can
    /// hold a newer measurement (a bypass answered while a fetch landed), and
    /// taking the row from that side would leave the record disagreeing with
    /// its own diff.
    #[test]
    fn a_record_states_one_base_across_its_diff_and_its_row() {
        use forge_primitives::git_diff::BaseState;
        use forge_workspace::env::git_diff::BaseRefresh;

        let refresh = BaseRefresh {
            state: BaseState::Unverified,
            base_ref: None,
            error: None,
            cut: false,
            unanswered: false,
            at: std::time::Instant::now(),
        };
        assert_eq!(
            super::stated_base(Some(&refresh), Some(BaseState::Current), Some("stale words")),
            (Some(BaseState::Unverified), None),
            "the read's own check is the frame's base, not the store's newer measurement",
        );
        assert_eq!(
            super::stated_base(None, Some(BaseState::Current), Some("last check")),
            (Some(BaseState::Current), Some("last check")),
            "and a read that did not refresh states what the store holds",
        );
        assert!(super::checked_refresh(Some(&refresh)).is_some(), "an answered run is a check");
        let mut failed = refresh.clone();
        failed.error = Some("fatal: could not resolve host".to_owned());
        assert_eq!(
            super::diff_base_error(Some(&failed), Some("last check")),
            Some("fatal: could not resolve host"),
            "a run that ran and failed names its own words",
        );

        for placeholder in [
            BaseRefresh {
                cut: true,
                error: Some("the fetch did not finish inside the 10s it was given".to_owned()),
                ..refresh.clone()
            },
            BaseRefresh {
                unanswered: true,
                error: Some("the base refresh ended without an answer".to_owned()),
                ..refresh.clone()
            },
        ] {
            assert!(
                super::checked_refresh(Some(&placeholder)).is_none(),
                "a placeholder run is not a check",
            );
            assert_eq!(
                super::stated_base(
                    Some(&placeholder),
                    Some(BaseState::Current),
                    Some("last check")
                ),
                (Some(BaseState::Current), Some("last check")),
                "so the row falls back to the store, never to forge's own words",
            );
            assert_eq!(
                super::diff_base_error(Some(&placeholder), Some("git's own failure")),
                Some("git's own failure"),
                "and the diff's reason is git's words, never forge's own",
            );
        }
        assert_eq!(
            super::diff_base_error(None, Some("last check")),
            None,
            "a read with no refresh names no failure of its own",
        );
    }

    /// A value whose serialisation fails, which is the only case a message
    /// can reach the page as anything but itself.
    struct WillNotSerialise;

    impl Serialize for WillNotSerialise {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("this value cannot be a frame"))
        }
    }

    /// **A null frame throws the fold that receives it.** The page reads
    /// `type` off every frame, so a message that will not serialise must
    /// arrive as a notice naming the failure rather than as `Value::Null`.
    #[test]
    fn a_frame_that_will_not_serialise_draws_a_notice_rather_than_null() {
        let frame = frame_of(&WillNotSerialise, Some("a-session"));
        assert!(
            !frame.is_null(),
            "the null this replaces is the value the fold throws on: {frame}",
        );
        assert_eq!(frame.get("type").and_then(Value::as_str), Some("system"), "{frame}");
        assert_eq!(
            frame.get("subtype").and_then(Value::as_str),
            Some("forge_notice"),
            "the frame is the notice the client already draws: {frame}",
        );
        let Some(text) = frame.get("text").and_then(Value::as_str) else {
            panic!("the notice says what failed: {frame}");
        };
        assert!(text.contains("could not be serialised"), "the failure is named: {frame}");

        let held = frame_of(&serde_json::json!({ "type": "widget_state", "n": 1 }), None);
        assert_eq!(
            held,
            serde_json::json!({ "type": "widget_state", "n": 1 }),
            "a frame that serialises is carried unchanged",
        );
    }

    /// The messages and the fold's own answer for them, over a transcript of
    /// `rows`, read the way the transport reads them.
    fn a_conversation(rows: &[&str]) -> (Vec<Message>, Rendered) {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", rows)
            .expect("the transcript seeds");
        let seat = fixture_seat();
        let surface = fleet.surface();
        let cwd = surface.roster().cwd_for(&seat).expect("the seat has a directory");

        let messages = surface.conversation(&seat, &cwd).messages;
        let rendered = crate::transcript::render(&messages, false);
        (messages, rendered)
    }

    /// `turns` finished turns, as the transcript rows they are.
    fn turns_of(turns: usize) -> Vec<String> {
        (0..turns).map(a_turns_rows).collect()
    }

    /// The words a turn opened on, read off the messages the page carried.
    ///
    /// A turn's identity is its messages now, so this is what a reader checks
    /// one by: the evidence cannot be a position, because `page` hands back
    /// values and no value is ever `ptr::eq` to the original.
    fn opened_on(turn: &TurnWire) -> String {
        turn.messages
            .iter()
            .find_map(|frame| frame["message"]["content"][0]["text"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// The words every turn of a conversation opened on, oldest first.
    fn every_turn(messages: &[Message], rendered: &Rendered) -> Vec<String> {
        page(messages, rendered, 0, 0, None, u32::MAX).turns.iter().map(opened_on).collect()
    }

    /// The bytes a page's turns occupy on the wire, which is what a budget
    /// counts.
    fn wire_bytes(turns: &[TurnWire]) -> usize {
        turns
            .iter()
            .map(|turn| serde_json::to_string(turn).expect("a turn serialises").len() + 1)
            .sum()
    }

    /// **A first page held to a byte budget is the newest WHOLE turns that
    /// fit, and it is cut nowhere else.** No turn is split, the order is the
    /// conversation's, and the cursor still names the message the first kept
    /// turn opened at - so the page above it is the page above that turn.
    #[test]
    fn a_page_over_the_budget_is_the_newest_whole_turns_that_fit() {
        let rows = turns_of(8);
        let borrowed: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (messages, rendered) = a_conversation(&borrowed);
        let every = page(&messages, &rendered, 0, 0, None, u32::MAX);
        let newest_two = &every.turns[every.turns.len() - 2..];
        let budget = wire_bytes(newest_two);

        let bounded =
            page_within(&messages, &rendered, 0, 0, None, SUBSCRIBE_TURNS, budget, "test", None);

        assert_eq!(
            bounded.turns.iter().map(opened_on).collect::<Vec<_>>(),
            newest_two.iter().map(opened_on).collect::<Vec<_>>(),
            "the budget keeps the newest whole turns and nothing below them",
        );
        assert_eq!(
            bounded.cursor,
            page(&messages, &rendered, 0, 0, None, 2).cursor,
            "the handle above the page names the message the first kept turn opened at",
        );
    }

    /// **A turn larger than the whole budget is served in pieces.** A budget
    /// that answered with no page would be a seat drawn empty; one that served
    /// the turn whole is the page spending the reader's fold on a single turn
    /// and cutting the history above it (#3035). So the page carries the
    /// newest rows that fit, its handle names the row above them, and a walk
    /// of the pages reaches every row of the conversation exactly once, in
    /// order.
    #[test]
    fn a_page_cuts_inside_a_turn_that_alone_is_over_the_budget() {
        let rows = turns_of(3);
        let borrowed: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (messages, rendered) = a_conversation(&borrowed);

        let mut served: Vec<String> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            pages += 1;
            assert!(pages < 20, "the walk terminates rather than cycling");
            let page = page_within(
                &messages,
                &rendered,
                0,
                0,
                cursor.as_deref(),
                SUBSCRIBE_TURNS,
                1,
                "test",
                None,
            );
            assert!(
                page.turns.iter().all(|turn| !turn.messages.is_empty()),
                "a page is never empty, even under a budget below one frame",
            );
            for turn in &page.turns {
                for frame in &turn.messages {
                    if let Some(uuid) = frame["uuid"].as_str() {
                        served.push(uuid.to_owned());
                    }
                }
            }
            match page.cursor {
                Some(next) => {
                    assert_ne!(Some(next.clone()), cursor, "the handle moves the walk up");
                    cursor = Some(next);
                }
                None => break,
            }
        }

        assert!(pages > 3, "a 1-byte budget cuts inside turns rather than serving them whole");
        served.reverse();
        let every: Vec<String> = messages
            .iter()
            .map(|message| frame_of(message, message.session_id()))
            .filter_map(|frame| frame["uuid"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(served, every, "every row is served once, in the conversation's order");
    }

    /// **A split turn's counters are folded once each across its pieces.**
    ///
    /// The counters are INTERLEAVED with a non-counter so a cut lands between
    /// runs of one dispatch: a fold built over the whole turn before the cut
    /// would be carried by the newest piece and counted again when the piece
    /// above re-folds the counters it holds, and a client sums
    /// `estimated_tokens_delta` over both. Each piece's fold must cover its own
    /// counters and start at its own first one, so the walk adds up to the
    /// turn.
    #[test]
    fn a_split_turns_counters_fold_once_across_its_pieces() {
        let messages = vec![
            opens_turn(),
            counter(1, 10),
            counter(2, 10),
            says(3),
            counter(4, 10),
            counter(5, 10),
            says(6),
            counter(7, 10),
        ];
        let rendered = crate::transcript::render(&messages, true);
        let whole = page(&messages, &rendered, 0, 0, None, u32::MAX);
        assert_eq!(counters_on(&whole), vec![(50, Some(5))], "the turn's growth, folded once");

        let mut served: i64 = 0;
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            pages += 1;
            assert!(pages < 20, "the walk terminates rather than cycling");
            let page = page_within(
                &messages,
                &rendered,
                0,
                0,
                cursor.as_deref(),
                SUBSCRIBE_TURNS,
                700,
                "test",
                None,
            );
            assert!(
                wire_bytes(&page.turns) <= 700,
                "a split page is served within its budget: {} bytes",
                wire_bytes(&page.turns),
            );
            served += page
                .turns
                .iter()
                .flat_map(|turn| turn.messages.iter())
                .filter(|frame| is_counter(frame))
                .filter_map(|frame| frame["estimated_tokens_delta"].as_i64())
                .sum::<i64>();
            match page.cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert!(pages > 1, "the turn is served in pieces");
        assert_eq!(served, 50, "the turn's growth is counted once across its pieces");
    }

    /// **The cut debt rides the page that serves the turn's first counter.**
    ///
    /// The window drops counters off the front and folds their growth into the
    /// first counter it keeps. A piece cut above that counter does not carry
    /// it, so pinning the debt to the newest piece loses it; the page that
    /// contains the counter is the one that must add it, and exactly one page
    /// does.
    #[test]
    fn the_cut_debt_lands_on_the_piece_that_holds_the_counter() {
        let messages = vec![opens_turn(), counter(1, 10), says(2), says(3), says(4)];
        let rendered = crate::transcript::render(&messages, true);

        let mut served: i64 = 0;
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            pages += 1;
            assert!(pages < 20, "the walk terminates rather than cycling");
            let page = page_within(
                &messages,
                &rendered,
                0,
                1_000,
                cursor.as_deref(),
                SUBSCRIBE_TURNS,
                200,
                "test",
                None,
            );
            served += page
                .turns
                .iter()
                .flat_map(|turn| turn.messages.iter())
                .filter(|frame| is_counter(frame))
                .filter_map(|frame| frame["estimated_tokens_delta"].as_i64())
                .sum::<i64>();
            match page.cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert!(pages > 2, "the turn is served in pieces");
        assert_eq!(served, 1_010, "the shed growth rides the piece that holds the counter");
    }

    /// **A budget larger than the page changes nothing.** The count is what a
    /// client asked for, and the bytes only ever cut the page it fits in.
    #[test]
    fn a_page_under_the_budget_is_the_page_its_count_asks_for() {
        let rows = turns_of(30);
        let borrowed: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (messages, rendered) = a_conversation(&borrowed);
        let counted = page(&messages, &rendered, 0, 0, None, SUBSCRIBE_TURNS);
        let budget = wire_bytes(&counted.turns);

        let bounded =
            page_within(&messages, &rendered, 0, 0, None, SUBSCRIBE_TURNS, budget, "test", None);

        assert_eq!(
            bounded.turns.len(),
            counted.turns.len(),
            "a page that fits its budget is the page the count asked for",
        );
        assert_eq!(bounded.cursor, counted.cursor, "on the same handle");
    }

    /// A wire frame as a page carries it.
    fn a_frame(text: &str) -> Message {
        serde_json::from_str(text).expect("a wire frame decodes")
    }

    /// A prompt, which is what opens a turn.
    fn opens_turn() -> Message {
        opens_turn_at(1)
    }

    /// The same, under an id and a clock of its own.
    fn opens_turn_at(seq: u32) -> Message {
        a_frame(&format!(
            r#"{{"type":"user","uuid":"u-{seq}","session_id":"s","timestamp":"2026-10-24T09:00:{seq:02}.000000Z","message":{{"role":"user","content":[{{"type":"text","text":"turn {seq}"}}]}}}}"#
        ))
    }

    /// The result that closes a turn.
    fn ends_turn(seq: u32) -> Message {
        a_frame(&format!(
            r#"{{"type":"result","uuid":"r-{seq}","session_id":"s","subtype":"success","is_error":false,"duration_ms":1,"duration_api_ms":1,"num_turns":1}}"#
        ))
    }

    /// One thinking-token counter, as the CLI emits them.
    fn counter(seq: u32, delta: i64) -> Message {
        counter_of(seq, delta, None)
    }

    /// The same, under a sub-agent's dispatch when `dispatch` names one.
    fn counter_of(seq: u32, delta: i64, dispatch: Option<&str>) -> Message {
        let parent =
            dispatch.map_or_else(String::new, |id| format!(r#","parent_tool_use_id":"{id}""#));
        a_frame(&format!(
            r#"{{"type":"system","subtype":"thinking_tokens","estimated_tokens":{delta},"estimated_tokens_delta":{delta},"uuid":"t-{seq}","session_id":"s","timestamp":"2026-10-24T09:00:00.{seq:06}Z"{parent}}}"#
        ))
    }

    /// An assistant message, which draws a row of its own between runs.
    fn says(seq: u32) -> Message {
        a_frame(&format!(
            r#"{{"type":"assistant","uuid":"a-{seq}","session_id":"s","timestamp":"2026-10-24T09:00:00.{seq:06}Z","message":{{"id":"m-{seq}","role":"assistant","model":"claude-opus-5","content":[{{"type":"text","text":"reply"}}]}}}}"#
        ))
    }

    /// A tool result, which draws nothing and is no counter either.
    fn answers(seq: u32) -> Message {
        a_frame(&format!(
            r#"{{"type":"user","uuid":"r-{seq}","session_id":"s","timestamp":"2026-10-24T09:00:00.{seq:06}Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"call-1","content":"ok"}}]}}}}"#
        ))
    }

    /// The counters a page's frames carry, as `(delta, folded_frames)`.
    fn counters_on(page: &Page) -> Vec<(i64, Option<u64>)> {
        page.turns
            .iter()
            .flat_map(|turn| turn.messages.iter())
            .filter(|frame| frame["subtype"] == "thinking_tokens")
            .map(|frame| {
                (
                    frame["estimated_tokens_delta"].as_i64().expect("a delta"),
                    frame["folded_frames"].as_u64(),
                )
            })
            .collect()
    }

    /// **A turn's counter storm is one frame per dispatch on a page.**
    ///
    /// The fold reads a counter for its growth and its stamp and draws no row
    /// for it, so the page carries the whole turn's sum and newest stamp once,
    /// and the figure a reader sees is the same number either way. One agentic
    /// turn measured 1,669 counter frames of its 1,934 (#3035), and a page
    /// that repeated even each consecutive run of them still spent the
    /// reader's fold on frames that draw nothing.
    #[test]
    fn a_turns_counters_are_one_frame_per_dispatch_on_a_page() {
        let messages = vec![
            opens_turn(),
            counter(1, 10),
            counter(2, 20),
            counter(3, 5),
            says(4),
            counter(5, 7),
            counter(6, 3),
            answers(7),
            counter(8, 9),
        ];
        let rendered = crate::transcript::render(&messages, true);

        let page = page(&messages, &rendered, 0, 0, None, u32::MAX);

        assert_eq!(page.turns.len(), 1, "the frames are one live turn");
        let served = &page.turns[0].messages;
        assert_eq!(served.len(), 4, "nine frames, the six counters one: {served:?}");
        assert_eq!(
            counters_on(&page),
            vec![(54, Some(6))],
            "the turn's whole growth is one frame carrying its sum and its count",
        );
        let first = served.iter().find(|frame| is_counter(frame)).expect("the counter");
        assert_eq!(first["uuid"], "t-8", "the surviving frame is the newest of its run");
        assert_eq!(
            first["folded_from"], "2026-10-24T09:00:00.000001Z",
            "and it names where its range starts, so a landing knows which counters it covers",
        );
        assert_eq!(
            first["timestamp"], "2026-10-24T09:00:00.000008Z",
            "so the turn's clock reads the newest stamp, as it did over the raw run",
        );
        assert_eq!(
            first["estimated_tokens"], 9,
            "the running value is the newest frame's own, the same exchange the live fold makes",
        );
        assert_eq!(
            served.last().map(|frame| &frame["timestamp"]),
            Some(&serde_json::json!("2026-10-24T09:00:00.000008Z")),
            "the turn still ends on the instant its newest frame was stamped",
        );
    }

    /// **A run is one dispatch's.** A sub-agent's counters are the subagents
    /// surface's, and the chat fold skips them whole - folding them into the
    /// turn's own run, or into another sub-agent's, would move the running
    /// figure and the clock.
    #[test]
    fn a_dispatched_counters_do_not_fold_into_the_turns_own() {
        let messages = vec![
            opens_turn(),
            counter_of(1, 10, Some("tool-1")),
            counter_of(2, 20, Some("tool-1")),
            counter_of(3, 7, Some("tool-2")),
            counter(4, 5),
        ];
        let rendered = crate::transcript::render(&messages, true);

        let page = page(&messages, &rendered, 0, 0, None, u32::MAX);

        assert_eq!(
            counters_on(&page),
            vec![(30, Some(2)), (7, None), (5, None)],
            "each dispatch keeps its own run, and the turn's own counter stays its own",
        );
        let folded = page.turns[0]
            .messages
            .iter()
            .find(|frame| frame["folded_frames"] == 2)
            .expect("the first dispatch's run");
        assert_eq!(folded["parent_tool_use_id"], "tool-1", "under the dispatch it ran as");
        assert_eq!(
            folded["folded_from"], "2026-10-24T09:00:00.000001Z",
            "and its range is its own run's, not the turn's",
        );
    }

    /// A system frame of `subtype`, as the CLI sends one, with `extra`'s fields
    /// beside its own.
    fn a_system(subtype: &str, uuid: &str, extra: Value) -> Message {
        let mut data = serde_json::json!({"uuid": uuid});
        if let (Some(fields), Value::Object(extra)) = (data.as_object_mut(), extra) {
            fields.extend(extra);
        }
        Message::System { subtype: subtype.to_owned(), session_id: Some("s".to_owned()), data }
    }

    /// The uuids a page's frames carry, in the order it serves them.
    fn uuids_of(page: &Page) -> Vec<String> {
        page.turns
            .iter()
            .flat_map(|turn| turn.messages.iter())
            .filter_map(|frame| frame["uuid"].as_str().map(str::to_owned))
            .collect()
    }

    /// **A turn serves one copy of each progress frame it repeats.**
    ///
    /// These draw no row of their own, and the latest copy says everything the
    /// earlier ones did: two tasks keep their own latest tick, a call its own
    /// latest heartbeat, a hook its own latest state, and the turn keeps one
    /// handshake and one status line. A page that served every copy spent the
    /// reader's fold on frames no row draws (#3035).
    ///
    /// **A workflow's tick is not one of them**: the chat fold draws each as
    /// its own row, so every tick is served. So is every lifecycle frame - two
    /// `task_updated` patches of one task are two facts, and nothing may fold
    /// them. The heartbeat here carries the shape the CLI sends - the call in
    /// `parent_tool_use_id` and the beat's own id suffixed
    /// (`...-heartbeat-1`) - which is what makes two beats one call rather
    /// than two.
    #[test]
    fn a_turn_serves_one_copy_of_each_transient_frame() {
        let messages = vec![
            opens_turn(),
            a_system("init", "i-1", serde_json::json!({})),
            a_system("init", "i-2", serde_json::json!({})),
            a_system("task_progress", "p-1", serde_json::json!({"task_id": "t1"})),
            a_system("task_progress", "p-2", serde_json::json!({"task_id": "t1"})),
            a_system("task_progress", "p-3", serde_json::json!({"task_id": "t2"})),
            a_system(
                "task_progress",
                "w-1",
                serde_json::json!({"task_id": "wf", "workflow_progress": []}),
            ),
            a_system(
                "task_progress",
                "w-2",
                serde_json::json!({"task_id": "wf", "workflow_progress": []}),
            ),
            a_system(
                "task_updated",
                "up-1",
                serde_json::json!({"task_id": "t1", "patch": {"status": "running"}}),
            ),
            a_system(
                "task_updated",
                "up-2",
                serde_json::json!({"task_id": "t1", "patch": {"status": "completed"}}),
            ),
            a_system("hook_progress", "k-1", serde_json::json!({"hook_id": "h1"})),
            a_system("hook_progress", "k-2", serde_json::json!({"hook_id": "h1"})),
            a_system("status", "s-1", serde_json::json!({"status": "requesting"})),
            a_system("status", "s-2", serde_json::json!({"status": "thinking"})),
            Message::ToolProgress {
                tool_use_id: "toolu-c1-heartbeat-0".to_owned(),
                tool_name: "Bash".to_owned(),
                elapsed_time_seconds: 30.0,
                heartbeat: true,
                parent_tool_use_id: Some("toolu-c1".to_owned()),
                session_id: Some("s".to_owned()),
                uuid: Some("h-1".to_owned()),
                extras: serde_json::Map::new(),
            },
            Message::ToolProgress {
                tool_use_id: "toolu-c1-heartbeat-1".to_owned(),
                tool_name: "Bash".to_owned(),
                elapsed_time_seconds: 60.0,
                heartbeat: true,
                parent_tool_use_id: Some("toolu-c1".to_owned()),
                session_id: Some("s".to_owned()),
                uuid: Some("h-2".to_owned()),
                extras: serde_json::Map::new(),
            },
            says(1),
        ];
        let rendered = crate::transcript::render(&messages, true);

        let page = page(&messages, &rendered, 0, 0, None, u32::MAX);

        assert_eq!(
            uuids_of(&page),
            ["u-1", "i-2", "p-2", "p-3", "w-1", "w-2", "up-1", "up-2", "k-2", "s-2", "h-2", "a-1"],
            "the latest of each kind and owner, the workflow's and lifecycle frames, and what \
             nothing repeats",
        );
    }

    /// **A page serves one copy of the conversation's own state.** The
    /// handshake, the background task list and the command list are one state
    /// the page states rather than a turn's progress, so the newest copy on
    /// the page is the one kept - a seat whose five turns each carried a
    /// 17,482-byte `init` spent 87 KB of its page on it.
    #[test]
    fn a_page_serves_one_copy_of_its_own_state() {
        let messages = vec![
            opens_turn_at(1),
            a_system("init", "i-1", serde_json::json!({})),
            a_system("commands_changed", "c-1", serde_json::json!({"commands": []})),
            ends_turn(2),
            opens_turn_at(3),
            a_system("init", "i-2", serde_json::json!({})),
            says(4),
        ];
        let rendered = crate::transcript::render(&messages, false);

        let page = page(&messages, &rendered, 0, 0, None, u32::MAX);

        assert_eq!(
            uuids_of(&page),
            ["u-1", "c-1", "r-2", "u-3", "i-2", "a-4"],
            "the newest init and command list on the page, and neither repeated per turn",
        );
    }

    /// **A page above the newest turn carries no cut debt.** The debt belongs
    /// to the turn open at the window's end, so a page that stops below it
    /// leaves every counter as it was.
    #[test]
    fn a_before_page_does_not_carry_the_cut_debt() {
        let messages =
            vec![opens_turn_at(1), counter(2, 10), ends_turn(3), opens_turn_at(4), counter(5, 20)];
        let rendered = crate::transcript::render(&messages, false);
        let newest = page_within(&messages, &rendered, 0, 1_000, None, 1, usize::MAX, "test", None);
        assert_eq!(counters_on(&newest), vec![(1_020, None)], "the newest page carries the debt");
        let cursor = newest.cursor.expect("a page above the newest turn");
        let above =
            page_within(&messages, &rendered, 0, 1_000, Some(&cursor), 2, usize::MAX, "test", None);

        assert_eq!(
            counters_on(&above),
            vec![(10, None)],
            "the page above the newest turn serves its own counters, not the debt",
        );
    }

    /// **The debt lands on the newest turn only.** A page carrying several
    /// turns folds the cut's growth into the first counter of the turn open at
    /// its end, and leaves every older turn's counters alone.
    #[test]
    fn the_cut_debt_lands_on_the_newest_turn_only() {
        let messages =
            vec![opens_turn_at(1), counter(2, 10), ends_turn(3), opens_turn_at(4), counter(5, 20)];
        let rendered = crate::transcript::render(&messages, false);
        let served =
            page_within(&messages, &rendered, 0, 1_000, None, u32::MAX, usize::MAX, "test", None);

        assert_eq!(
            counters_on(&served),
            vec![(10, None), (1_020, None)],
            "the older turn keeps its own counter and the newest carries the debt once",
        );
    }

    /// **A turn that opens on counters keeps that whole run as it came.** The
    /// window's front can cut inside a running turn, and a client holding the
    /// same run live dedupes by the counters' own ids and pairs the page by
    /// their stamps - a fold over part of the run would be counted on top of
    /// the held raw ones. The counters after the first non-counter still fold.
    #[test]
    fn a_leading_run_of_a_cut_turn_is_served_raw() {
        let messages = vec![
            counter(1, 10),
            counter(2, 20),
            says(3),
            counter(4, 7),
            counter(5, 3),
            answers(6),
            counter(7, 5),
        ];
        let rendered = crate::transcript::render(&messages, true);

        let page = page(&messages, &rendered, 0, 0, None, u32::MAX);

        assert_eq!(
            counters_on(&page),
            vec![(10, None), (20, None), (15, Some(3))],
            "the leading run keeps its own frames, and the three counters after it are one",
        );
        assert_eq!(
            uuids_of(&page)[..2],
            ["t-1", "t-2"],
            "the page opens on the frames a client dedupes by id",
        );
    }

    /// **A counter group with a frame that carries no stamp is served whole.**
    /// A fold's coverage is a stamp range, so a group whose start cannot be
    /// placed cannot be claimed by one frame without a client double-counting
    /// counters it already holds.
    #[test]
    fn a_counter_group_with_no_stamp_is_served_whole() {
        let unstamped = |seq: u32, delta: i64| {
            a_frame(&format!(
                r#"{{"type":"system","subtype":"thinking_tokens","estimated_tokens":{delta},"estimated_tokens_delta":{delta},"uuid":"t-{seq}","session_id":"s"}}"#
            ))
        };
        let messages = vec![opens_turn(), unstamped(1, 10), counter(2, 20), counter(3, 5)];
        let rendered = crate::transcript::render(&messages, true);

        let page = page(&messages, &rendered, 0, 0, None, u32::MAX);

        assert_eq!(
            counters_on(&page),
            vec![(10, None), (20, None), (5, None)],
            "a group with an unplaceable frame is served as it came",
        );
    }

    /// **The budget counts the page it SERVES, pruned and folded.** A turn's
    /// counter storm is not what the client pays to fold, so it cannot spend
    /// the budget history needs: four turns whose raw bytes would fill a
    /// larger budget than their served bytes keep all four.
    #[test]
    fn the_budget_counts_the_pruned_page_it_serves() {
        let mut messages = Vec::new();
        let mut seq = 0;
        for turn in 1..=4 {
            messages.push(opens_turn_at(turn));
            for _ in 0..40 {
                seq += 1;
                messages.push(counter(seq, 10));
            }
            messages.push(ends_turn(turn));
        }
        let rendered = crate::transcript::render(&messages, false);
        let ranges = turn_ranges(&messages, &rendered.turns);
        // What the turn's frames weigh before the page prunes them, which is
        // the budget the old whole-turn cut kept two of.
        let raw_turn = |&(from, to, _): &(usize, usize, Option<&str>)| {
            messages[from..to]
                .iter()
                .map(|message| {
                    serde_json::to_string(&frame_of(message, message.session_id()))
                        .map_or(0, |text| text.len() + 1)
                })
                .sum::<usize>()
                + wire_len(&TurnWire { key: None, messages: Vec::new() })
        };
        let newest_two: usize = ranges[ranges.len() - 2..].iter().map(raw_turn).sum();

        let bounded = page_within(
            &messages,
            &rendered,
            0,
            0,
            None,
            SUBSCRIBE_TURNS,
            newest_two,
            "test",
            None,
        );

        assert_eq!(
            bounded.turns.len(),
            4,
            "the pruned page fits turns whose raw bytes would not: {newest_two} bytes",
        );
        assert!(
            wire_bytes(&bounded.turns) < newest_two,
            "and the page is served folded: {} bytes under a {newest_two}-byte cut",
            wire_bytes(&bounded.turns),
        );
    }

    /// A turn whose structured tool result is `pad` bytes of payload.
    fn a_big_result_rows(turn: usize, pad: usize) -> String {
        format!(
            r#"{{"type":"user","uuid":"u{turn}","message":{{"role":"user","content":"turn {turn}"}}}}
{{"type":"assistant","uuid":"a{turn}","message":{{"id":"m{turn}","role":"assistant","model":"claude-opus-5","content":[{{"type":"text","text":"reply {turn}"}}]}}}}
{{"type":"user","uuid":"t{turn}","session_id":"s","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"call-{turn}","content":"ok"}}]}},"toolUseResult":{{"payload":"{}"}}}}
{{"type":"result","uuid":"r{turn}","subtype":"success","duration_ms":1,"duration_api_ms":1,"is_error":false,"num_turns":1,"session_id":"s"}}"#,
            "x".repeat(pad),
        )
    }

    /// **The budget counts what the cap serves, not the raw record.** A
    /// seat with a few multi-MB records would otherwise keep one turn where
    /// the capped page fits several, and the first frame's size would follow
    /// a payload the client never receives.
    #[test]
    fn the_budget_counts_the_capped_record_it_serves() {
        let rows: Vec<String> = (0..4).map(|turn| a_big_result_rows(turn, 20_000)).collect();
        let borrowed: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (messages, rendered) = a_conversation(&borrowed);
        let seat = fixture_seat();

        let raw =
            page_within(&messages, &rendered, 0, 0, None, SUBSCRIBE_TURNS, 2_048, "test", None);
        assert_eq!(raw.turns.len(), 1, "a raw record of 20 KB leaves one turn in 2 KB");

        let capped = page_within(
            &messages,
            &rendered,
            0,
            0,
            None,
            SUBSCRIBE_TURNS,
            2_048,
            "test",
            Some((1_024, &seat)),
        );
        assert!(
            capped.turns.len() > 1,
            "the capped records are small, so the same budget fits more: {} turns",
            capped.turns.len(),
        );
    }

    /// How many task endings the frames name `call` in.
    fn endings_in(turn: &TurnWire, call: &str) -> usize {
        turn.messages
            .iter()
            .filter(|frame| {
                frame["message"]["content"].as_array().is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block["type"] == "queued_command"
                            && block["commandMode"] == "task-notification"
                            && block["prompt"].as_str().is_some_and(|text| text.contains(call))
                    })
                })
            })
            .count()
    }

    /// Whether a turn's frames make the call `id`.
    fn holds_call(turn: &TurnWire, id: &str) -> bool {
        turn.messages.iter().any(|frame| {
            frame["message"]["content"].as_array().is_some_and(|blocks| {
                blocks.iter().any(|block| {
                    matches!(block["type"].as_str(), Some("tool_use" | "server_tool_use"))
                        && block["id"] == id
                })
            })
        })
    }

    /// A page's client folds one turn at a time, so an ending that sits in
    /// another turn is an ending it cannot reach - and about three notices in
    /// ten on this machine sit exactly there.
    ///
    /// Both carriers are carried into the call's turn: the copy is a frame of
    /// its own, and the row the CLI persisted stays where it is.
    #[test]
    fn the_ending_is_carried_into_the_call_turn() {
        for (rows, call, said) in [
            (
                crate::fixtures::BACKGROUND_END_USER_ROW,
                "call_da4c7ee117d14d48ba99e036",
                "Background command \"Watch the account-lifecycle CI run\" failed with exit code 1",
            ),
            (
                crate::fixtures::CROSS_TURN_ATTACHMENT,
                "call_17c05f64497746b0ac450728",
                "Background command \"Restart the harness with a long terminate window\" failed with exit code 100",
            ),
        ] {
            let (messages, rendered) = a_conversation(rows);
            let turns = all_turns(&messages, &rendered);

            // **One turn holds the call, so one turn can end it.** A
            // cross-turn notice is carried as well as kept, so the
            // conversation holds the ending twice - the row the CLI wrote it
            // in and the copy - and only the copy is inside a turn that makes
            // the call.
            let holding: Vec<&TurnWire> =
                turns.iter().filter(|turn| holds_call(turn, call)).collect();
            assert_eq!(holding.len(), 1, "one turn holds {call}, so one can end it");
            let held = holding[0];
            assert!(
                endings_in(held, call) > 0,
                "and the ending rides that turn, where a per-turn fold reads it",
            );
            assert!(
                held.messages.iter().any(|frame| {
                    frame["message"]["content"].as_array().is_some_and(|blocks| {
                        blocks.iter().any(|block| {
                            block["type"] == "queued_command"
                                && block["prompt"].as_str().is_some_and(|text| text.contains(said))
                        })
                    })
                }),
                "reaching the wire as the block a view reads, not as the row's own text",
            );
            assert!(
                turns.iter().flat_map(|turn| turn.messages.iter()).all(|frame| {
                    frame["message"]["content"].as_array().is_none_or(|blocks| {
                        blocks.iter().all(|block| {
                            !(block["type"] == "text"
                                && block["text"]
                                    .as_str()
                                    .is_some_and(|text| text.contains("<task-notification>")))
                        })
                    })
                }),
                "and no turn carries the raw notice as the reader's own words",
            );

            // **And the carry survives a page, which is the path a client
            // walking history actually reads.** `page` cuts its own window
            // from the same fold, and a carry that only `all_turns` made would
            // leave the ending unreachable where scrolling looks for it - a
            // hole no test above this line would show.
            let mut before: Option<String> = None;
            let mut held_on_a_page = 0_usize;
            let mut ended_where_held = 0_usize;
            loop {
                let page = page(&messages, &rendered, 0, 0, before.as_deref(), 1);
                for turn in &page.turns {
                    if holds_call(turn, call) {
                        held_on_a_page += 1;
                        if endings_in(turn, call) > 0 {
                            ended_where_held += 1;
                        }
                    }
                }
                match page.cursor {
                    Some(cursor) if Some(&cursor) != before.as_ref() => before = Some(cursor),
                    _ => break,
                }
            }
            assert!(held_on_a_page > 0, "the walk reaches the turn that holds the call");
            assert_eq!(
                ended_where_held, held_on_a_page,
                "and every copy of that turn a page carries ends it",
            );
        }
    }

    /// **Every row a page serves carries the stamp of the file row it came
    /// from**, for every kind a turn holds: the prompt, a hoisted queued
    /// command, an assistant message, the hook summary and the compaction
    /// boundary.
    ///
    /// The stamp is what a page's clock is read from - an open page anchors a
    /// running turn on the first row carrying one - so a kind that reaches the
    /// wire without its own stamp is a turn that draws no age, or the wrong
    /// one, and nothing downstream can recover a fact the read dropped.
    #[test]
    fn every_kind_a_turn_holds_reaches_a_page_stamped() {
        let (messages, rendered) = a_conversation(&[
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]},"uuid":"u1","sessionId":"s","timestamp":"2026-10-15T05:18:05.217Z"}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"queued words","commandMode":"prompt"},"uuid":"q1","sessionId":"s","timestamp":"2026-10-15T05:19:00.100Z"}"#,
            r#"{"type":"queue-operation","operation":"remove","timestamp":"2026-10-15T05:19:03.000Z","sessionId":"s","content":"queued words"}"#,
            r#"{"type":"assistant","message":{"id":"m1","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"working"}]},"uuid":"a1","sessionId":"s","timestamp":"2026-10-15T05:19:05.544Z"}"#,
            r#"{"type":"system","subtype":"stop_hook_summary","hookCount":1,"hookInfos":[],"hookErrors":[],"hasOutput":false,"level":"suggestion","preventedContinuation":false,"stopReason":"","toolUseID":"tu1","uuid":"h1","sessionId":"s","timestamp":"2026-10-15T05:19:40.632Z"}"#,
            r#"{"type":"system","subtype":"compact_boundary","uuid":"b1","sessionId":"s","compactMetadata":{"trigger":"auto","preTokens":1018466,"postTokens":19526},"timestamp":"2026-10-15T05:20:11.004Z"}"#,
        ]);
        let served = page(&messages, &rendered, 0, 0, None, u32::MAX);

        let frames: Vec<&Value> =
            served.turns.iter().flat_map(|turn| turn.messages.iter()).collect();
        let kinds: Vec<String> = frames
            .iter()
            .map(|frame| {
                let subtype = frame["subtype"].as_str().unwrap_or("");
                if subtype.is_empty() {
                    frame["type"].as_str().unwrap_or("?").to_owned()
                } else {
                    format!("{}/{subtype}", frame["type"].as_str().unwrap_or("?"))
                }
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "user",
                "assistant",
                "system/stop_hook_summary",
                "system/compact_boundary",
            ],
            "the page carries every kind the read kept - the denominator this test asserts over",
        );

        let stamps: Vec<Option<&str>> =
            frames.iter().map(|frame| frame["timestamp"].as_str()).collect();
        assert_eq!(
            stamps,
            vec![
                Some("2026-10-15T05:18:05.217Z"),
                Some("2026-10-15T05:19:03.000Z"),
                Some("2026-10-15T05:19:05.544Z"),
                Some("2026-10-15T05:19:40.632Z"),
                Some("2026-10-15T05:20:11.004Z"),
            ],
            "each row carries the row's own stamp, in the row's own order",
        );
    }

    /// A page of no turns ended where it began - an empty page whose cursor
    /// named the turn it had already opened at - so a client walking back
    /// asked for it forever.
    #[test]
    fn a_page_of_no_turns_still_walks_backwards() {
        let rows = turns_of(6);
        let borrowed: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (messages, rendered) = a_conversation(&borrowed);

        // Reached the way a client reaches one, from the cursor below it.
        let lower = page(&messages, &rendered, 0, 0, None, 2);
        let cursor = lower.cursor.expect("there is a page above this one");

        let above = page(&messages, &rendered, 0, 0, Some(&cursor), 0);

        assert!(!above.turns.is_empty(), "a page carries turns rather than none at all");
        assert_ne!(
            above.cursor.as_deref(),
            Some(cursor.as_str()),
            "and it moves rather than naming the turn it already opened at",
        );
    }

    /// The conversation's opening rows come before its first turn, so a page
    /// starting at that turn leaves them above every page, where no walk
    /// reaches them.
    #[test]
    fn the_rows_before_the_first_turn_ride_the_first_page() {
        let (messages, rendered) = a_conversation(&[
            r#"{"type":"assistant","uuid":"a0","message":{"id":"m0","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"a delivery arrived"}]}}"#,
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"hello"},"session_id":"s"}"#,
            r#"{"type":"result","uuid":"r1","subtype":"success","duration_ms":1,"duration_api_ms":1,"is_error":false,"num_turns":1,"session_id":"s"}"#,
        ]);

        let first = page(&messages, &rendered, 0, 0, None, 10);

        assert_eq!(first.turns.len(), 1, "precondition: this conversation is one turn");
        assert_eq!(
            first.turns[0].messages.first().map(|frame| frame["uuid"].clone()),
            Some(Value::String("a0".to_owned())),
            "the row before the first turn rides that turn rather than sitting above every page: \
             {:?}",
            first.turns[0].messages,
        );
    }

    /// A conversation with content and no turn boundary still pages.
    ///
    /// The interrupt marker is a user row the fold opens no turn at, so a
    /// session holding only its own interrupted exchange has no boundary at
    /// all. A page that listed no turns AND said `cursor: null` would tell a
    /// client there is nothing above a conversation it has never seen - and
    /// the walk would stop there, with the whole of it unreachable.
    #[test]
    fn a_conversation_with_no_turns_still_pages() {
        // The interrupt marker is a user row the fold opens no turn at, so
        // this conversation has content and no boundary: the shape the page's
        // fallback is for. A delivery's envelope row is a boundary, which is
        // why it cannot stand in for one here.
        let (messages, rendered) = a_conversation(&[
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"[Request interrupted by user]"},"session_id":"s"}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"id":"m1","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"morning"}]}}"#,
            r#"{"type":"result","uuid":"r1","subtype":"success","duration_ms":1,"duration_api_ms":1,"is_error":false,"num_turns":1,"session_id":"s"}"#,
        ]);

        assert!(
            rendered.turns.is_empty(),
            "precondition: nothing in this conversation opens a turn",
        );
        assert!(!messages.is_empty(), "precondition: and it has content");

        let page = page(&messages, &rendered, 0, 0, None, 10);

        assert_eq!(page.turns.len(), 1, "the conversation rides one turn rather than none");
        assert_eq!(page.turns[0].messages.len(), messages.len(), "and that turn carries all of it");
        assert_eq!(page.cursor, None, "with nothing above it, which is the one honest null");
    }

    /// A page opens no turn at a sub-agent's own task notification. The
    /// tracker parents the frame to the dispatch, so its frames ride the turn
    /// that is already open - and a conversation holding nothing else keeps
    /// the existing single no-turn fallback rather than gaining a turn per
    /// notification.
    ///
    /// **Decoded as live wire frames, not seeded to a transcript.** The
    /// transcript read drops any parented row and the `task_notification`
    /// subtype before the fold sees them, so a seeded conversation cannot
    /// carry the frame the tracker stamps on the live stream.
    #[test]
    fn a_dispatched_task_notification_pages_inside_the_enclosing_turn() {
        let notification = r#"{"type":"system","subtype":"task_notification","task_id":"t1","tool_use_id":"call-inner","status":"completed","output_file":"","summary":"done","uuid":"n1","session_id":"s","parent_tool_use_id":"call-dispatch"}"#;
        let child = r#"{"type":"assistant","uuid":"a-child","session_id":"s","parent_tool_use_id":"call-dispatch","message":{"id":"m-child","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"child"}]}}"#;
        let result = r#"{"type":"result","uuid":"r1","subtype":"success","duration_ms":1,"duration_api_ms":1,"is_error":false,"num_turns":1,"session_id":"s"}"#;
        let messages: Vec<Message> = [
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"hello"},"session_id":"s"}"#,
            notification,
            child,
            result,
            r#"{"type":"user","uuid":"u2","message":{"role":"user","content":"next"},"session_id":"s"}"#,
        ]
        .map(a_frame)
        .to_vec();
        let rendered = crate::transcript::render(&messages, false);
        assert_eq!(rendered.turns.len(), 2, "the prompts open the only two turns");

        let first = page(&messages, &rendered, 0, 0, None, 10);
        assert_eq!(first.turns.len(), 2, "the page carries the two prompt turns");
        assert_eq!(
            first.turns[0].messages.len(),
            4,
            "the notification and the child frame ride the turn that was already open",
        );
        assert_eq!(first.cursor, None);

        // A conversation of nothing but the sub-agent's frames has no turn
        // opening at all: it rides the existing single fallback turn, which
        // the client folds to zero rows and omits.
        let only: Vec<Message> = [notification, child].map(a_frame).to_vec();
        let rendered = crate::transcript::render(&only, false);
        assert!(rendered.turns.is_empty(), "no turn opens at the notification");
        let fallback = page(&only, &rendered, 0, 0, None, 10);
        assert_eq!(fallback.turns.len(), 1, "the no-turn fallback serves it as one turn");
        assert_eq!(fallback.turns[0].messages.len(), only.len());
    }

    /// A user row carrying two blocks opens one turn, not two.
    ///
    /// Two blocks that each open a turn would put two spans at one message. A
    /// cursor names a message and resolves to the first match, so a second
    /// boundary at that index would hand a walker a page of its own before it
    /// moved - an empty one, since the two boundaries are the same message.
    #[test]
    fn a_user_row_with_two_blocks_opens_one_turn() {
        let (messages, rendered) = a_conversation(&[
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"text","text":"one"},{"type":"text","text":"two"}]},"session_id":"s"}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"id":"m1","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"reply"}]}}"#,
            r#"{"type":"result","uuid":"r1","subtype":"success","duration_ms":1,"duration_api_ms":1,"is_error":false,"num_turns":1,"session_id":"s"}"#,
        ]);

        assert_eq!(rendered.turns.len(), 2, "precondition: the fold opens a turn per block");
        assert_eq!(
            rendered.turns[0].opens_at, rendered.turns[1].opens_at,
            "precondition: and both open at the one message that carried them",
        );

        let page = page(&messages, &rendered, 0, 0, None, 10);

        assert_eq!(page.turns.len(), 1, "one message is one turn on the page");
        assert_eq!(
            page.turns[0].messages.len(),
            messages.len(),
            "carrying the whole conversation, since both blocks open at its first row",
        );
        assert_eq!(page.cursor, None, "and the walk is not sent after a page that cannot move");
    }

    /// A page opens on a turn, and consecutive pages meet without a gap.
    #[test]
    fn a_page_opens_on_a_turn_and_the_pages_meet_exactly() {
        let rows = turns_of(50);
        let borrowed: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (messages, rendered) = a_conversation(&borrowed);
        let first = page(&messages, &rendered, 0, 0, None, 10);

        // A page is the turns it was asked for, each opening where a turn
        // does. A page beginning anywhere else hands a client the tail of one
        // turn and no way to tell that is what it has.
        assert_eq!(first.turns.len(), 10, "a page is the turns it was asked for");
        // The page is the NEWEST ten, and it lists them in conversation order: a
        // client walking back gets each page in reading order and asks for the ones
        // above it.
        assert_eq!(
            opened_on(first.turns.first().expect("ten turns")),
            "turn 40",
            "the page reaches back exactly as far as it was asked for, no further",
        );
        assert_eq!(
            opened_on(first.turns.last().expect("ten turns")),
            "turn 49",
            "and it ends on the newest turn of the conversation",
        );

        // And the next page must reach back to where this one began. It may
        // repeat turns - the client keys them and drops the repeats - but it
        // may never skip one, because a skipped turn is history the reader has
        // no way to ask for again.
        let all = every_turn(&messages, &rendered);
        let second = page(&messages, &rendered, 0, 0, first.cursor.as_deref(), 10);
        let second_turns: Vec<String> = second.turns.iter().map(opened_on).collect();

        assert!(!second_turns.is_empty(), "asking for more turns returns some");
        let above = all
            .iter()
            .position(|held| *held == opened_on(&first.turns[0]))
            .and_then(|at| at.checked_sub(1))
            .map(|at| all[at].clone());
        assert_eq!(
            second_turns.last().cloned(),
            above,
            "the page above ends on the turn directly above this one, so no turn is skipped",
        );
    }

    /// A client walking back through history reaches EVERY turn, and the walk
    /// TERMINATES.
    ///
    /// **This is the assertion the keyed cursor failed.** A cursor the fold
    /// could not supply is `None` on every page, and `None` is the one signal
    /// a client reads as "nothing above this page" - so the walk stopped after
    /// one page and every turn above it was unreachable. Not an error and not
    /// a gap a client can see: a conversation that appeared to begin where the
    /// page did. `pages > 1` is the half that catches it.
    #[test]
    fn walking_back_through_history_sees_every_turn_and_ends() {
        let rows = turns_of(25);
        let borrowed: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (messages, rendered) = a_conversation(&borrowed);
        let every = every_turn(&messages, &rendered);

        let mut seen: Vec<String> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            let asked = page(&messages, &rendered, 0, 0, cursor.as_deref(), 5);
            pages += 1;
            assert!(pages < every.len() + 2, "the walk terminates rather than cycling");
            seen.extend(asked.turns.iter().map(opened_on));
            match asked.cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }

        assert!(pages > 1, "the walk goes past the first page, or nothing above it is reachable");
        for turn in &every {
            assert!(seen.contains(turn), "every turn is reached, and {turn} was not");
        }
        assert!(
            seen.contains(&every[0]),
            "and the walk ends only once the OLDEST turn has been seen: {pages} pages",
        );
    }

    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::surface::PendingKind;
    use crate::testing::ViewFacts;
    use crate::transport::Heartbeat;
    use crate::work::WorkCache;
    use forge_primitives::git_diff::GitDiffSnapshot;

    /// Where a run builds its fixture fleet: a directory of its own, so two
    /// runs overlapping on one machine share neither the store, the
    /// single-instance lock, nor the tree the record reads. Under `/tmp`
    /// rather than the ambient temp dir, which is the root the usage
    /// fixture's own label rule folds to (`/tmp` paths read as `scratch`) -
    /// a `$TMPDIR` root would pin a different label. Every form of the root
    /// stands in as `<fixture>` before a fixture is compared - see
    /// [`volatile`].
    ///
    /// The guard removes the directory when the test is done, and it does that
    /// only because of where it is declared: locals drop in reverse order, so a
    /// `dir` taken before `state` releases the tree after the store opened
    /// under it has closed.
    fn fixture_dir() -> tempfile::TempDir {
        tempfile::Builder::new().tempdir_in("/tmp").expect("the fixture's directory")
    }

    /// The fixture's own repository at `path`: `main` with one commit, a
    /// `worktree-pr` branch one commit ahead of it, and uncommitted work -
    /// so the record's content read carries a worktree layer and a
    /// branch-ahead layer, both populated.
    ///
    /// Deterministic on purpose: the fixture pins the hunks this builds,
    /// word for word.
    fn fixture_repo(path: &Path) {
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_COMMON_DIR")
                // The dates are pinned because the record now carries the
                // branch's commit chain, and a sha covers the commit's
                // timestamps: unpinned, every run minted a different sha and
                // the fixture could not hold one.
                .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00+00:00")
                .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00+00:00")
                .arg("-C")
                .arg(path)
                .args(args)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        std::fs::create_dir_all(path).expect("the fixture's directory");
        git(&["init", "-q"]);
        git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        git(&["config", "user.email", "fixture@example.test"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(path.join("kept.txt"), "one\ntwo\n").expect("write kept.txt");
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        git(&["checkout", "-q", "-b", "worktree-pr"]);
        std::fs::write(
            path.join("branch.txt"),
            "committed on the branch\nsecond line\nthird line\n",
        )
        .expect("write");
        git(&["add", "-A"]);
        git(&["commit", "-qm", "branch"]);
        // Uncommitted: a modification, and an addition staged so it is a
        // tracked change against HEAD.
        std::fs::write(path.join("kept.txt"), "one\ntwo\nthree\n").expect("write kept.txt");
        std::fs::write(path.join("added.txt"), "added one\n").expect("write added.txt");
        git(&["add", "added.txt"]);
    }

    /// The surface the fixtures are produced from, and both halves of the
    /// reason are deliberate.
    ///
    /// DETERMINISTIC, because every form of `root` stands in as `<fixture>`
    /// before anything is compared against a committed fixture - see
    /// [`volatile`] - so which directory the fleet lives in does not pin the
    /// shape. POPULATED, because an empty fleet pins almost nothing: most of
    /// a session's fields would be `null`, and a field renamed to `null`
    /// would still pass.
    async fn fixture_state(root: &Path) -> TransportState {
        fixture_state_seeded(root, |_| {}).await
    }

    /// [`fixture_state`] with one more seed of the test's own, laid down
    /// before the surface is built - for a test that pins a shape the default
    /// fixture deliberately leaves empty.
    async fn fixture_state_seeded(
        root: &Path,
        seed: impl FnOnce(&crate::testing::Fleet),
    ) -> TransportState {
        let fleet =
            crate::testing::Fleet::in_dir(root, &[("TestOrg", &["proj"])]).expect("the fleet");
        fleet.start("TestOrg", "proj").expect("the project starts");
        fleet.set_cli_version(Some("1.0.0"), Some("1.1.0"));
        fleet.set_user_preferences(serde_json::json!({}));
        fleet.add_worker("TestOrg", "proj", "w1").expect("the thread is added");
        fleet.install_agent("TestOrg", "proj", "orchestrator");
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &[
                    r#"{"type":"user","message":{"role":"user","content":"hello"},"session_id":"s"}"#,
                    // A tool call, so the fixture pins a group's rows: the
                    // class it keys on, the word it draws and the tool's own
                    // name.
                    r#"{"type":"assistant","uuid":"a1","message":{"id":"m1","role":"assistant","model":"claude-opus-5","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"ls","description":"List files"}}]}}"#,
                    r#"{"type":"user","uuid":"u2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"a\nb"}]}}"#,
                    // A counted turn, so the usage fixture carries real
                    // tokens rather than a pool that reads as empty. The
                    // stamp is fixed in the past: a "now" stamp would put
                    // the record in the rolling windows, and which of them
                    // hold it flips at midnight.
                    r#"{"type":"assistant","uuid":"a2","timestamp":"2025-01-02T03:04:05.000Z","message":{"id":"m-usage","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"counted"}],"usage":{"input_tokens":7,"output_tokens":11,"cache_read_input_tokens":13,"cache_creation_input_tokens":17}}}"#,
                    // A sub-agent dispatch, so the record carries a
                    // POPULATED card rather than an empty list a rename
                    // could cross unseen.
                    r#"{"type":"assistant","uuid":"a3","message":{"id":"m-sub","role":"assistant","model":"claude-opus-5","content":[{"type":"tool_use","id":"tu-sub","name":"Task","input":{"description":"map the calls","subagent_type":"general-purpose","run_in_background":false,"prompt":"do the thing"}}]}}"#,
                    r#"{"type":"result","subtype":"success","duration_ms":1,"duration_api_ms":1,"is_error":false,"num_turns":1,"session_id":"s"}"#,
                ],
            )
            .expect("the transcript seeds");
        fleet.seed_test_pending_interaction(&fixture_seat(), PendingKind::Permission);
        // A rostered background task, so the fixture carries a populated
        // registry rather than an empty list a reader cannot tell from an
        // unwired field - and the two sub-agent facts, which the session
        // task's one fold raises and this fixture has no task to run: the
        // dispatch the transcript seeded, as the card list and the flag a
        // seat that ran it would hold.
        fleet.seed_view_facts(
            &fixture_seat(),
            ViewFacts {
                background_tasks: vec![forge_workspace::BackgroundTask {
                    task_id: "t-fixture".to_owned(),
                    is_backgrounded: true,
                    task_type: "local_bash".to_owned(),
                    description: "gh run watch".to_owned(),
                    command: Some("gh run watch 123 --exit-status".to_owned()),
                    tool_use_id: Some("tu-fixture".to_owned()),
                }],
                cards: vec![forge_primitives::runtime::SubagentCard {
                    name: "map the calls".to_owned(),
                    dispatch_id: "tu-sub".to_owned(),
                    agent_type: Some("general-purpose".to_owned()),
                    running: false,
                    failed: false,
                    backgrounded: false,
                    ended_at_ms: Some(1_750_000_000_000),
                    calls: 1,
                    tail: vec![forge_primitives::runtime::SubagentCall {
                        name: "Read".to_owned(),
                        title: "Read src/lib.rs".to_owned(),
                        status: forge_primitives::runtime::SubagentCallStatus::Completed,
                    }],
                    usage: Some(forge_primitives::messages::TaskUsage {
                        total_tokens: 9_714,
                        tool_uses: 1,
                        duration_ms: 2_716,
                        extras: serde_json::Map::new(),
                    }),
                }],
                ..ViewFacts::default()
            },
        );
        seed(&fleet);
        // A scan the fixture pins the working tree, the PR row and the
        // diff content from. It is taken of a repository of its own beside
        // the fleet rather than of the seat's project directory: building
        // one AT that path would also make the path exist, and the home
        // fixture's rows - pinned with that directory gone - would move
        // with it. The scan is real, so the record's content read has both
        // layers to carry rather than pinning a failed layer; the PR row
        // is stamped on top, since a temp repo has no remote for `gh` to
        // find one through.
        let surface = fleet.surface();
        let work = Arc::new(WorkCache::new());
        let repo = root.join("diff-repo");
        fixture_repo(&repo);
        let mut diff =
            forge_workspace::env::git_diff::scan(&repo, &std::collections::HashMap::new(), None)
                .await;
        diff.pr = Some(forge_primitives::git::GitPrInfo {
            number: 1249,
            url: "https://example.test/pull/1249".to_owned(),
            draft: false,
        });
        diff.closes = vec![forge_primitives::git::GitIssueRef {
            number: 1215,
            url: "https://example.test/issues/1215".to_owned(),
        }];
        diff.pushed_sha = Some("abc123".to_owned());
        diff.pr_fetched_at = None;
        surface.store_work_snapshot(
            &fixture_seat(),
            forge_workspace::work::WorkSnapshot {
                diff,
                cwd: repo,
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );

        let state = TransportState {
            surface,
            work,
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        // The transport does not read a transcript, so the seat's
        // conversation is put where a `Connected` would have left it.
        fleet
            .hold_conversation(&state, "TestOrg", "proj", "orchestrator")
            .expect("the fixture's conversation is held");
        state
    }

    /// [`fixture_state`] with every field a seat patch carries populated: a
    /// branch review thread, a tree-scope review thread, a resumable session
    /// and a landed composer notice, so the lockstep test pins real values in
    /// all four fields rather than an empty shape.
    async fn fixture_state_patch_seeded(root: &Path) -> TransportState {
        let state = fixture_state_seeded(root, |fleet| {
            let thread =
                |id: &str, path: &str, text: &str| forge_primitives::review::ReviewThread {
                    id: id.to_owned(),
                    anchor: forge_primitives::review::ReviewAnchor {
                        path: path.to_owned(),
                        side: forge_primitives::review::ReviewSide::New,
                        line: 1,
                        content_hash: forge_workspace::env::git_diff::resolver::anchor_hash(text),
                        context: Vec::new(),
                        base_ref: "main".to_owned(),
                    },
                    comments: vec![forge_primitives::review::ReviewComment {
                        author: forge_primitives::review::ReviewAuthor::User,
                        text: "c".to_owned(),
                        at: "2026-01-01T00:00:00Z".to_owned(),
                        review_id: None,
                    }],
                    status: forge_primitives::review::ReviewStatus::Open,
                    created_at: "2026-01-01T00:00:00Z".to_owned(),
                    updated_at: "2026-01-01T00:00:00Z".to_owned(),
                    commit: None,
                };
            assert!(
                fleet.workspace().upsert_review_thread(
                    "proj",
                    "worktree-pr",
                    thread("branch-thread", "branch.txt", "committed on the branch"),
                ),
                "the branch review thread stores",
            );
            assert!(
                fleet.workspace().upsert_review_thread(
                    "proj",
                    &forge_primitives::review::tree_scope_ref(&fixture_seat()),
                    thread("tree-thread", "kept.txt", "one"),
                ),
                "the tree review thread stores",
            );
        })
        .await;
        // A session the seat can resume, written where the CLI leaves the
        // transcripts and under an id other than the live occupant's.
        let cwd = state
            .surface
            .roster()
            .cwd_for(&fixture_seat())
            .expect("the fixture seat has a directory");
        let cwd = cwd.to_str().expect("a utf-8 fixture path");
        let key = forge_workspace::userdata::catalog::scan::project_key_for_directory(Some(cwd));
        let project_dir = root.join("projects").join(key);
        std::fs::create_dir_all(&project_dir).expect("the project's transcripts");
        std::fs::write(
            project_dir.join("aaaa-0000.jsonl"),
            format!(
                "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"a session before\"}}}}\n"
            ),
        )
        .expect("write the resumable transcript");
        crate::live::Live::lock(&state.live).landed(&crate::SessionUpdate::DictateEnded {
            key: fixture_seat(),
            outcome: crate::surface::DictateOutcome::Landed {
                text: "the seeded landing".to_owned(),
                truncated: false,
            },
            generation: 3,
            surface: Some("composer".to_owned()),
            initiator: Some(u64::MAX),
        });
        state
    }

    /// **A seat patch encodes the four projected fields and nothing of the
    /// record**, and it is in lockstep with the full encode's projection.
    ///
    /// The fixture's held copy is dropped first, so only the full record's
    /// read would seed one from the seated transcript - the patch encode must
    /// leave the seat with no copy.
    #[tokio::test]
    async fn a_seat_patch_matches_the_record_projection_without_seeding_the_conversation() {
        let dir = fixture_dir();
        let mut state = fixture_state_patch_seeded(dir.path()).await;
        state.conversations = Arc::new(crate::transport::conversation::Conversations::new());
        assert!(
            state.conversations.get(&fixture_seat()).is_none(),
            "precondition: the fixture holds no conversation copy for the seat",
        );

        let patch = encode_seat_patch(&state, &fixture_seat()).await.expect("patch");
        assert!(
            state.conversations.get(&fixture_seat()).is_none(),
            "the patch encode seeded a conversation copy from the transcript",
        );
        let array = |field: &str, path: &[&str]| -> usize {
            let mut held = &patch[field];
            for step in path {
                held = &held[*step];
            }
            held.as_array().expect("an array").len()
        };
        assert!(
            array("reviews", &["threads", "value"]) > 0,
            "precondition: the fixture seeds a branch review thread: {patch}",
        );
        assert!(
            array("tree_reviews", &["threads", "value"]) > 0,
            "precondition: the fixture seeds a tree review thread: {patch}",
        );
        assert!(
            array("resume_sessions", &[]) > 0,
            "precondition: the fixture seeds a resumable session: {patch}",
        );
        assert!(
            patch["composer"]["notice"].is_object(),
            "precondition: the fixture seeds a landed composer notice: {patch}",
        );

        let full = encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");
        assert!(
            state.conversations.get(&fixture_seat()).is_some(),
            "precondition: the full record encode seeds a conversation copy from the transcript",
        );
        assert_eq!(
            patch,
            patch_projection(&Subject::Session(fixture_seat()), &full),
            "the patch encode and the full record's projection drifted apart",
        );
        let keys: BTreeSet<&str> =
            patch.as_object().expect("a patch is an object").keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = SEAT_PATCH_FIELDS.iter().copied().collect();
        assert_eq!(keys, expected, "the patch carries exactly the seat patch fields");
    }

    /// **A seat patch skips the record-open side effects.** Opening the full
    /// record asks the agent for context usage and an MCP snapshot when the
    /// seat reports none, marks the record read for the held watch, and reads
    /// the file index; the patch encode does none of those.
    #[tokio::test]
    async fn a_seat_patch_leaves_the_record_open_side_effects_untaken() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let mut commands = fleet.install_agent("TestOrg", "proj", "orchestrator");
        fleet.seed_view_facts(
            &fixture_seat(),
            ViewFacts {
                session_id: Some(forge_primitives::SessionId::new("d4f70669-1f2a")),
                ..ViewFacts::default()
            },
        );
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let workspace = fleet.workspace();
        state.surface.hold_seat(&fixture_seat());
        let pass =
            workspace.watch_pass_done_for_test(&fixture_seat()).expect("the held seat's watch");

        let _ = encode_seat_patch(&state, &fixture_seat()).await.expect("patch");

        assert!(
            commands.try_recv().is_err(),
            "the patch encode asked the agent for context usage or an MCP snapshot",
        );
        assert!(
            state.surface.file_index(&fixture_seat()).is_none(),
            "the patch encode walked the file index",
        );
        assert!(
            !workspace.watch_record_read_marked(&fixture_seat()),
            "the patch encode marked the record read for the held watch",
        );

        // Positive control: the full record encode takes every one of them.
        let _ = encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");
        assert!(
            workspace.watch_record_read_marked(&fixture_seat()),
            "the full record encode takes the record-read mark",
        );
        let mut asked = Vec::new();
        while let Ok(command) = commands.try_recv() {
            asked.push(command);
        }
        assert!(
            asked.iter().any(|command| matches!(
                command,
                forge_primitives::AgentCommand::GetContextUsage { .. }
            )),
            "the full record encode asks for context usage: {asked:?}",
        );
        assert!(
            asked.iter().any(|command| matches!(
                command,
                forge_primitives::AgentCommand::GetMcpSnapshot { .. }
            )),
            "and for an MCP snapshot: {asked:?}",
        );
        assert!(
            state.surface.file_index(&fixture_seat()).is_some(),
            "and walks and stores the file index",
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), pass.notified()).await.expect(
            "the full record encode marks the record read and starts the watch's first pass",
        );
    }

    /// **A board that could not load its durable table refuses its read.**
    /// The in-memory set is empty while the rows are on disk; drawing a
    /// healthy empty board would tell the page there is no work when there
    /// is.
    #[test]
    fn a_board_that_could_not_load_refuses_its_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        std::fs::write(
            forge.join("forge.toml"),
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "/tmp/board-fixture"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        // A file where the app-support base must be a directory, so the boot
        // opens no DB and the board's table is never read.
        std::fs::write(dir.path().join("app-support"), b"not a directory")
            .expect("block the app-support base");
        let workspace = Arc::new(
            forge_workspace::Workspace::new_for_test(dir.path().to_owned())
                .expect("workspace boots"),
        );
        assert!(
            workspace.durable_tasks_unavailable(),
            "a boot with no store has not read the board",
        );
        let state = TransportState {
            surface: Arc::new(ViewSurface::new(Arc::clone(&workspace))),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(Arc::clone(&workspace)),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let read = board(&state, "TestOrg", "proj");
        assert!(read.is_err(), "a board that could not load must refuse its read");

        // **The clearing half.** A guard that never clears would refuse a
        // board that reads perfectly, so the same read must succeed when
        // the boot did load the table. A second workspace with a real
        // app-support directory opens the store and clears the flag.
        let readable_dir = tempfile::tempdir().expect("tempdir");
        let readable_forge = readable_dir.path().join("forge");
        std::fs::create_dir_all(&readable_forge).expect("forge/");
        std::fs::write(
            readable_forge.join("forge.toml"),
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "/tmp/board-fixture"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        let readable_workspace = Arc::new(
            forge_workspace::Workspace::new_for_test(readable_dir.path().to_owned())
                .expect("workspace boots"),
        );
        assert!(
            !readable_workspace.durable_tasks_unavailable(),
            "a boot with a store has read the board",
        );
        let readable_state = TransportState {
            surface: Arc::new(ViewSurface::new(Arc::clone(&readable_workspace))),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(Arc::clone(&readable_workspace)),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let readable = board(&readable_state, "TestOrg", "proj");
        assert!(
            readable.is_ok(),
            "a board that loaded must read, not refuse: {:?}",
            readable.err(),
        );
    }

    /// **A home whose boot could not read the durable board carries the
    /// refusal, not zero counts.** The fleet's counts derive from the
    /// in-memory set, which may hold none of the rows on disk, so the home
    /// would draw a live decision queue as an idle one (#3118's flag; rule
    /// 25). The rest of the read still answers - the projects, the seats and
    /// the fleet's own rows - because the refusal is the counts', not the
    /// page's.
    #[tokio::test]
    async fn a_home_that_could_not_load_its_tasks_carries_the_refusal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        std::fs::write(
            forge.join("forge.toml"),
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "/tmp/home-fixture"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        // A file where the app-support base must be a directory, so the boot
        // opens no DB and the board's table is never read.
        std::fs::write(dir.path().join("app-support"), b"not a directory")
            .expect("block the app-support base");
        let workspace = Arc::new(
            forge_workspace::Workspace::new_for_test(dir.path().to_owned())
                .expect("workspace boots"),
        );
        assert!(
            workspace.durable_tasks_unavailable(),
            "a boot with no store has not read the board",
        );
        let state = TransportState {
            surface: Arc::new(ViewSurface::new(Arc::clone(&workspace))),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(Arc::clone(&workspace)),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let read = home(&state, &state.surface).await;
        let refusal = read
            .fleet_refused
            .as_deref()
            .expect("a home that could not load its tasks drew a healthy fleet");
        assert!(
            refusal.starts_with(BOARD_UNAVAILABLE),
            "the fleet's refusal does not open with the board's own words: {refusal}",
        );
        assert!(
            read.fleet.iter().any(|row| row.project == "proj"),
            "the refused fleet dropped its rows: the home lost its project doors",
        );
        assert!(
            read.projects.iter().any(|row| row.project.name == "proj"),
            "the fleet's refusal took the rest of the home with it",
        );
        // **The refusal crosses under its own key, not only in the typed
        // field.** A rename would pass every assertion above and restore the
        // zero-count bug on the page.
        let wired = serde_json::to_value(&read).expect("the home encodes");
        assert!(
            wired["fleet_refused"].as_str().is_some_and(|why| !why.is_empty()),
            "the refusal did not reach the wire: {wired}",
        );

        // **The clearing half.** A guard that never clears would refuse a
        // home whose store read perfectly, so the same read must carry the
        // counts when the boot did load the table. A second workspace with
        // a real app-support directory opens the store and clears the flag.
        let readable_dir = tempfile::tempdir().expect("tempdir");
        let readable_forge = readable_dir.path().join("forge");
        std::fs::create_dir_all(&readable_forge).expect("forge/");
        std::fs::write(
            readable_forge.join("forge.toml"),
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "/tmp/home-fixture"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        let readable_workspace = Arc::new(
            forge_workspace::Workspace::new_for_test(readable_dir.path().to_owned())
                .expect("workspace boots"),
        );
        assert!(
            !readable_workspace.durable_tasks_unavailable(),
            "a boot with a store has read the board",
        );
        // One ready unowned row, so the clearing half pins the counts
        // themselves rather than only the absence of a refusal.
        readable_workspace.seed_test_task(forge_primitives::tasks::Task {
            id: forge_primitives::tasks::TaskId::from("t-1"),
            project_name: "proj".to_owned(),
            subject: "a ready row".to_owned(),
            active_form: None,
            detail: None,
            status: forge_primitives::tasks::TaskStatus::Pending,
            kind: forge_primitives::tasks::TaskKind::Finite,
            owner: None,
            parent: None,
            waiting_on: None,
            request: None,
            estimate: None,
            cadence: None,
            rank: None,
            verify: None,
            attested: None,
            reserved: None,
            links: Vec::new(),
            evidence: None,
            version: 0,
            archived_at: None,
            created_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
        });
        let readable_state = TransportState {
            surface: Arc::new(ViewSurface::new(Arc::clone(&readable_workspace))),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(Arc::clone(&readable_workspace)),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let readable = home(&readable_state, &readable_state.surface).await;
        assert!(
            readable.fleet_refused.is_none(),
            "a home that loaded drew a refusal: {:?}",
            readable.fleet_refused,
        );
        // And the key is ABSENT, not null: the healthy read stays
        // byte-identical to the recorded socket contract.
        let wired = serde_json::to_value(&readable).expect("the home encodes");
        assert!(
            wired.get("fleet_refused").is_none(),
            "a healthy home carried a refusal key: {wired}",
        );
        let row =
            readable.fleet.iter().find(|row| row.project == "proj").expect("the project's row");
        assert_eq!(row.queue, 1, "the ready unowned row is the queue");
        assert_eq!(row.rows, 1, "and the project's row count");
    }

    /// The substrings a fixture must not pin: the directory the fleet
    /// happens to live in, in every form the wire spells it.
    ///
    /// Three forms, because the wire carries all three. A path arrives raw
    /// (`ProjectView::path`), canonically (anything that resolved a symlink)
    /// and SLUGGED (`ProjectKey`, every non-alphanumeric turned into `-`).
    /// The slug form is why replacing the plain path alone is not enough:
    /// the key is a temp directory spelled with dashes, and it differs per
    /// machine just as much as the path does.
    fn volatile(root: &Path) -> Vec<(String, &'static str)> {
        let raw = root.to_string_lossy().into_owned();
        let canonical = root
            .canonicalize()
            .unwrap_or_else(|_| root.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let mut forms = vec![
            (raw.clone(), "<fixture>"),
            (canonical.clone(), "<fixture>"),
            (slug(&raw), "<fixture>"),
            (slug(&canonical), "<fixture>"),
            // The build stamp carries the commit the binary was built from, so
            // it moves on every commit and a fixture pinning it would fail on
            // the next one. Each gets its OWN stand-in: collapsing them to one
            // placeholder would leave a client unable to tell which field is
            // which.
            (crate::FORGE_VERSION.to_owned(), "<forge-version>"),
            (crate::FORGE_VERSION_SHORT.to_owned(), "<forge-version-short>"),
            // The run's own identity differs per process, so a fixture that
            // pinned it would fail on the next run.
            (boot_id().to_owned(), "<boot-id>"),
        ];
        forms.sort_by_key(|(form, _)| std::cmp::Reverse(form.len()));
        forms.dedup_by(|left, right| left.0 == right.0);
        forms
    }

    /// The slug `ProjectKey` builds: every non-alphanumeric becomes `-`.
    fn slug(path: &str) -> String {
        path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
    }

    fn normalise(value: &mut Value, forms: &[(String, &'static str)]) {
        match value {
            Value::String(text) => {
                for (form, stands_in) in forms {
                    if let Some(rest) = text.strip_prefix(form.as_str()) {
                        *text = format!("{stands_in}{rest}");
                        break;
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| normalise(item, forms)),
            Value::Object(fields) => {
                // The board's attention block carries the read's own clock:
                // a fixture pinning it would fail on the next run.
                if fields.contains_key("checked_at") {
                    fields
                        .insert("checked_at".to_owned(), Value::String("<checked-at>".to_owned()));
                }
                fields.values_mut().for_each(|field| normalise(field, forms));
            }
            _ => {}
        }
    }

    /// **The home's attention item is the whole ask.** The default fixture
    /// pins an empty list, so a shape no test ever draws could be renamed
    /// unseen; this seeds waiting rows and reads the items the fleet row
    /// encodes - the task, the seat, the subject, the ask's words, the
    /// moment the wait began, and the raise stamp when one is set.
    #[tokio::test]
    async fn a_decision_wait_crosses_with_its_ask() {
        let dir = fixture_dir();
        let state = fixture_state_seeded(dir.path(), |fleet| {
            let wait_row = |id: &str, raised_at: Option<std::time::SystemTime>| {
                forge_primitives::tasks::Task {
                    id: forge_primitives::tasks::TaskId::from(id),
                    project_name: "proj".to_owned(),
                    subject: "ship the parser".to_owned(),
                    active_form: None,
                    detail: None,
                    status: forge_primitives::tasks::TaskStatus::Waiting,
                    kind: forge_primitives::tasks::TaskKind::Finite,
                    owner: Some(forge_primitives::SessionSlot::thread("TestOrg", "proj", "w1")),
                    parent: None,
                    waiting_on: Some(forge_primitives::tasks::Waiting {
                        kind: Some(forge_primitives::tasks::WaitingKind::User),
                        detail: Some("sign this off".to_owned()),
                        on: Vec::new(),
                        verification: false,
                        parked: false,
                        replan: false,
                        question: None,
                        since: Some(
                            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5),
                        ),
                        raised_at,
                        due: None,
                        acknowledged_at: None,
                        snoozed: None,
                        expired_at: None,
                    }),
                    request: None,
                    estimate: None,
                    cadence: None,
                    rank: None,
                    verify: None,
                    attested: None,
                    reserved: None,
                    links: Vec::new(),
                    evidence: None,
                    version: 0,
                    archived_at: None,
                    created_at: std::time::SystemTime::UNIX_EPOCH,
                    // An edit after the wait began must not move the item's date.
                    updated_at: std::time::SystemTime::UNIX_EPOCH
                        + std::time::Duration::from_secs(9),
                }
            };
            fleet.seed_task(wait_row("t-wait", None));
            fleet.seed_task(wait_row(
                "t-raised",
                Some(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(12)),
            ));
        })
        .await;

        let mut encoded = encode_subject(&state, &Subject::Home).await.expect("encode");
        normalise(&mut encoded, &volatile(dir.path()));
        let row = encoded["fleet"]
            .as_array()
            .expect("the fleet")
            .iter()
            .find(|row| row["project"] == "proj")
            .expect("the project's row");
        assert_eq!(row["waiting_on_user"], 2, "both waits count");
        let attention = row["attention"].as_array().expect("the attention list");
        let item = |id: &str| {
            attention.iter().find(|item| item["task"] == id).expect("the attention item")
        };
        let wait = item("t-wait");
        assert_eq!(wait["task"], "t-wait", "the row's id");
        assert_eq!(wait["owner"], "w1", "the seat that raised it");
        assert_eq!(wait["subject"], "ship the parser", "the row's subject");
        assert_eq!(wait["words"], "sign this off", "the ask's own words");
        assert_eq!(
            wait["at"],
            serde_json::json!({ "secs_since_epoch": 5, "nanos_since_epoch": 0 }),
            "the moment the wait began",
        );
        assert_eq!(
            wait["raised_at"],
            serde_json::Value::Null,
            "a wait never raised carries a null raise stamp",
        );
        let raised = item("t-raised");
        assert_eq!(
            raised["raised_at"],
            serde_json::json!({ "secs_since_epoch": 12, "nanos_since_epoch": 0 }),
            "a raised wait carries its stamp as a seconds-and-nanos object",
        );
    }

    /// Every subject a client can watch, with the fixture that pins its wire
    /// shape.
    fn fixtures() -> Vec<(Subject, PathBuf)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/wire_fixtures");
        vec![
            (Subject::Home, dir.join("home.json")),
            (board_subject(), dir.join("board.json")),
            (Subject::Session(fixture_seat()), dir.join("session.json")),
            (Subject::Usage, dir.join("usage.json")),
        ]
    }

    /// Writes each subject's fixture from the encoder. Run deliberately:
    /// `cargo nextest run -p forge-server --run-ignored ignored-only write_the_fixtures`.
    ///
    /// **What this writes is only what the encoder currently emits**, so a
    /// fixture produced here pins the present shape and a wrong one equally.
    /// Each has to be READ against the intended shape before it is
    /// committed; generating one is not the work.
    #[tokio::test]
    #[ignore = "writes the fixtures; run deliberately"]
    async fn write_the_fixtures() {
        let dir = fixture_dir();
        let state = fixture_state(dir.path()).await;
        let forms = volatile(dir.path());
        std::fs::create_dir_all(fixtures()[0].1.parent().expect("a directory")).expect("mkdir");
        for (subject, fixture) in fixtures() {
            let mut encoded = encode_subject(&state, &subject).await.expect("encode");
            normalise(&mut encoded, &forms);
            std::fs::write(&fixture, serde_json::to_string_pretty(&encoded).expect("render"))
                .expect("write");
        }
    }

    /// The home project carries the newest catalog session's `last_activity`,
    /// and its wire bytes do not grow with the catalog's row count.
    #[test]
    fn a_home_project_takes_the_newest_catalog_activity_and_no_more() {
        use forge_workspace::SessionView;
        let base = std::time::UNIX_EPOCH;
        let at = |secs: u64| Some(base + std::time::Duration::from_secs(secs));
        let session = |last_activity| {
            SessionView::new_for_test(
                forge_primitives::SessionId::new("s".to_owned()),
                "s",
                false,
                last_activity,
            )
        };
        let project = |sessions| {
            ProjectView::new_for_test(
                forge_workspace::ProjectKey::new("k".to_owned()),
                "proj",
                "/tmp/proj",
                sessions,
            )
        };

        let three = project(vec![session(at(10)), session(at(30)), session(at(20)), session(None)]);
        let wire = HomeProjectWire::from(&three);
        assert_eq!(
            wire.last_activity,
            at(30),
            "the newest catalog session wins, not first or last"
        );

        let none = HomeProjectWire::from(&project(Vec::new()));
        assert_eq!(none.last_activity, None, "no catalog sessions is no activity");

        let all_none = HomeProjectWire::from(&project(vec![session(None), session(None)]));
        assert_eq!(
            all_none.last_activity, None,
            "a catalog whose sessions all lack activity is no activity"
        );

        // Same second, different nanos: the later instant sits first in the
        // list so a secs-only comparator picking the last maximum reads the
        // earlier one and this assertion fails.
        let early =
            base + std::time::Duration::from_secs(30) + std::time::Duration::from_millis(200);
        let late =
            base + std::time::Duration::from_secs(30) + std::time::Duration::from_millis(700);
        let sub_second =
            HomeProjectWire::from(&project(vec![session(Some(late)), session(Some(early))]));
        assert_eq!(
            sub_second.last_activity,
            Some(late),
            "the newer sub-second instant wins within one second"
        );

        // One session at the newest instant and a catalog of 501 sessions (that
        // one plus 500 older ones) serialize to the same project bytes.
        let one = HomeProjectWire::from(&project(vec![session(at(30))]));
        let mut many_sessions = vec![session(at(30))];
        many_sessions.extend((0..500u64).map(|i| session(at(i % 30))));
        let many = HomeProjectWire::from(&project(many_sessions));
        assert_eq!(
            serde_json::to_value(&one).expect("one"),
            serde_json::to_value(&many).expect("many"),
            "the project wire is independent of the catalog's row count",
        );
        assert_eq!(
            serde_json::to_value(&many).expect("many")["last_activity"],
            serde_json::json!({ "secs_since_epoch": 30, "nanos_since_epoch": 0 }),
        );
    }

    /// The home project carries no session catalog: `last_activity` crosses as
    /// null before any session and as a WireTime pair once one is recorded, and
    /// no project row carries a `sessions` key.
    #[tokio::test]
    async fn a_home_project_carries_only_the_newest_catalog_activity() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let empty = encode_subject(&state, &Subject::Home).await.expect("encode");
        let project = &empty["projects"][0]["project"];
        assert_eq!(project["last_activity"], serde_json::json!(null), "no catalog is no activity");
        assert!(
            project.get("sessions").is_none(),
            "the home project still carries a catalog: {project}",
        );

        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let cwd = fleet.workspace().cwd_for_session(&slot).expect("the project's directory");
        fleet.workspace().record_connected_session(&cwd, "first-session", Some("one".to_owned()));
        let seeded = encode_subject(&state, &Subject::Home).await.expect("encode");
        let at = &seeded["projects"][0]["project"]["last_activity"];
        assert!(
            at.get("secs_since_epoch").is_some() && at.get("nanos_since_epoch").is_some(),
            "the catalog session's time crosses as a WireTime pair: {at}",
        );
        for row in seeded["projects"].as_array().expect("projects") {
            assert!(row["project"].get("sessions").is_none(), "a catalog crossed: {row}");
        }
    }

    /// A seat's own working tree crosses on its row, which is what lets a
    /// thread's row draw its own branch rather than its project's.
    ///
    /// Read through the same shared cache the project rows use, so this is one
    /// read drawn twice rather than two reads - and it is a read a page cannot
    /// derive from the project's, because the two name different directories.
    #[tokio::test]
    async fn a_home_agents_row_carries_its_own_tree() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Home).await.expect("encode");
        let row = encoded["agents"]
            .as_array()
            .expect("agents is a list")
            .iter()
            .find(|row| row["slot"]["label"] == "orchestrator")
            .expect("the started project's orchestrator is a row");

        assert!(
            row.get("work").is_some(),
            "the seat's own tree crosses on the row, not the project's read: {row}"
        );
    }

    /// A seat between heal attempts crosses the home with its state and its
    /// attempt, which is what a row draws `restarting (1 of 3)` from.
    /// Catches a wire that spells `AgentRow`'s fields out and drops the two
    /// new ones, which would draw the seat as something it is not.
    #[tokio::test]
    async fn a_home_agents_row_carries_the_heal_attempt() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let orchestrator = forge_primitives::SessionSlot::orchestrator("TestOrg", "proj");
        let next_at =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_790_000_000);
        fleet.workspace().set_heal_progress(&orchestrator, 1, next_at);
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Home).await.expect("encode");
        let row = encoded["agents"]
            .as_array()
            .expect("agents is a list")
            .iter()
            .find(|row| row["slot"]["label"] == "orchestrator")
            .expect("the started project's orchestrator is a row");

        assert_eq!(row["lifecycle"], serde_json::json!("Restarting"), "the state the row draws");
        assert_eq!(row["heal_attempt"], serde_json::json!(1), "the attempt it names");
        assert_eq!(row["heal_attempts"], serde_json::json!(3), "the cap the row's 'of 3' reads");
    }

    /// A seat's resolved engine crosses the home on its row, which is what
    /// the rail's chip is drawn from. Catches a wire that spells `AgentRow`'s
    /// fields out and drops this one: the row would draw no chip on a seat
    /// that runs the CLI, with nothing saying why.
    #[tokio::test]
    async fn a_home_agents_row_carries_its_engine() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let orchestrator = forge_primitives::SessionSlot::orchestrator("TestOrg", "proj");
        fleet
            .workspace()
            .domain_session_for(&orchestrator)
            .expect("the started orchestrator holds a session")
            .lock()
            .configured_engine = Some(forge_workspace::Engine::Cli);
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Home).await.expect("encode");
        let row = encoded["agents"]
            .as_array()
            .expect("agents is a list")
            .iter()
            .find(|row| row["slot"]["label"] == "orchestrator")
            .expect("the started project's orchestrator is a row");

        assert_eq!(
            row["engine"],
            serde_json::json!("cli"),
            "the row states the non-default engine its launch resolved: {row}"
        );
    }

    /// **Home's per-slot work reads run bounded-concurrent and keep their
    /// order.** The serial walk paid a git wave per stale row (0.8-1.65 s on
    /// 2026-12-16); rows and work values must stay unchanged. Each project is
    /// its own git repo on a branch named for it, so a scrambled row carries
    /// a different `WorkState` and the equality checks below can fail.
    #[tokio::test]
    async fn home_reads_work_with_bounded_concurrency_and_keeps_row_order() {
        use super::HOME_WORK_READ_CONCURRENCY;
        let projects: Vec<String> =
            (0..2 * HOME_WORK_READ_CONCURRENCY).map(|i| format!("p{i}")).collect();
        let names: Vec<&str> = projects.iter().map(String::as_str).collect();
        let dir = tempfile::tempdir().expect("a config dir of its own");
        for name in &projects {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).expect("the project's directory");
            let git = |args: &[&str]| {
                let out = std::process::Command::new("git")
                    .env_remove("GIT_DIR")
                    .env_remove("GIT_WORK_TREE")
                    .env_remove("GIT_COMMON_DIR")
                    .arg("-C")
                    .arg(&path)
                    .args(args)
                    .output()
                    .expect("run git");
                assert!(
                    out.status.success(),
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            };
            git(&["init", "-q"]);
            git(&["symbolic-ref", "HEAD", &format!("refs/heads/{name}")]);
            git(&[
                "-c",
                "user.email=fixture@example.test",
                "-c",
                "user.name=Fixture",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ]);
        }
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &names)])
            .expect("the fleet builds");
        for project in &projects {
            fleet.start("TestOrg", project).expect("the project starts");
            fleet.add_worker("TestOrg", project, "w1").expect("the worker is seeded");
        }
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        state.work.reset_work_probe();
        let hold = Arc::new(crate::work::SlotHold::default());
        state.work.hold_the_slot(&SessionSlot::orchestrator("TestOrg", "p0"), Arc::clone(&hold));
        let reading = {
            let state = Arc::clone(&state);
            tokio::spawn(async move { super::home(&state, &state.surface).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the slow slot parked at its hold");
        // **The window must keep moving behind the slow slot.** The test
        // builds 2*K projects each with a worker (4K distinct cold slots;
        // with one slot parked 4K-1 can complete), so 3*K is satisfiable for
        // every K >= 2 (8 cold slots -> 7 available for K=2; 6 needed), while
        // ordered `buffered` stalls at K-1 and a serial walk at 0 (K =
        // HOME_WORK_READ_CONCURRENCY).
        let target = 3 * HOME_WORK_READ_CONCURRENCY;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let (_, completed) = state.work.work_probe();
            if completed >= target {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the work-read window stalled behind the slow slot: {completed} cold reads \
                 completed while p0 was parked, target {target}",
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        hold.release.add_permits(1);
        let read = tokio::time::timeout(std::time::Duration::from_secs(10), reading)
            .await
            .expect("home finished once the slow slot was released")
            .expect("the home task did not panic");
        let (peak, reads) = state.work.work_probe();
        assert!(
            peak > 1 && peak <= HOME_WORK_READ_CONCURRENCY,
            "peak in-flight work reads {peak} must exceed 1 and stay within \
             {HOME_WORK_READ_CONCURRENCY}",
        );
        let distinct = state
            .surface
            .agents()
            .all()
            .iter()
            .map(|row| row.slot.clone())
            .chain(
                state
                    .surface
                    .roster()
                    .projects
                    .iter()
                    .map(|p| SessionSlot::orchestrator(p.org.clone(), p.name.clone())),
            )
            .collect::<std::collections::HashSet<_>>()
            .len();
        // **One window for projects and agents removes the phase-spanning
        // 5 s-TTL dependency**: the duplicate orchestrator read starts in the
        // same wave and waits on the per-slot `refreshing` mutex, answering
        // from the cache right after the first read stores it.
        assert_eq!(reads, distinct, "every distinct slot was read once from git");

        let roster_names: Vec<String> =
            state.surface.roster().projects.iter().map(|p| p.name.clone()).collect();
        let home_names: Vec<String> =
            read.projects.iter().map(|row| row.project.name.clone()).collect();
        assert_eq!(home_names, roster_names, "project rows keep roster order");
        let agent_slots: Vec<SessionSlot> =
            state.surface.agents().all().iter().map(|row| row.slot.clone()).collect();
        let home_slots: Vec<SessionSlot> = read.agents.iter().map(|row| row.slot.clone()).collect();
        assert_eq!(home_slots, agent_slots, "agent rows keep agents().all() order");

        for row in &read.projects {
            let seat = SessionSlot::orchestrator(row.project.org.clone(), row.project.name.clone());
            let expected = state.work.snapshot(&seat, row.project.path.as_path()).await;
            assert_eq!(row.work, expected, "the project row's work equals a direct read");
        }
        for row in &read.agents {
            let expected = match state.surface.roster().cwd_for(&row.slot) {
                Some(cwd) => Some(state.work.snapshot(&row.slot, cwd.as_path()).await),
                None => None,
            };
            assert_eq!(row.work, expected, "the agent row's work equals a direct read");
        }
    }

    /// **The home carries the fleet glance and the board carries the board**
    /// (#2517): the three fields that were most of the home's ~708 KB payload
    /// moved to their own subject, and the board's answer carries every one.
    #[tokio::test]
    async fn the_home_carries_no_board_and_the_board_carries_all_of_it() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        fleet.add_task("TestOrg", "proj", "a counted row", "w1", None).expect("the task is seeded");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let home = encode_subject(&state, &Subject::Home).await.expect("the home encodes");
        let home_project = &home["projects"][0];
        for field in ["rows", "crons", "connectors"] {
            assert!(
                home_project.get(field).is_none(),
                "the home still carries the board's `{field}`: {home_project}",
            );
        }

        let board = encode_subject(&state, &board_subject()).await.expect("the board encodes");
        let board_project = &board["projects"][0];
        for field in ["rows", "crons", "connectors"] {
            assert!(
                board_project.get(field).is_some(),
                "the board's snapshot does not carry `{field}`, which its updates move: \
                 {board_project}",
            );
        }

        // **The header's total is the board's own row count**, on a project
        // that holds one: the fleet row must count it, not count it minus one.
        let board_rows = board_project["rows"].as_array().map(Vec::len);
        assert_eq!(board_rows, Some(1), "the seeded row did not reach the board: {board}");
        assert_eq!(
            home["fleet"][0]["rows"].as_u64(),
            Some(1),
            "the fleet row's total does not match the board's rows: {home}",
        );
    }

    /// **The bulk board carries only the window's fields.** A row's brief and
    /// its history are the two unbounded parts, and both are `tasks__get`'s:
    /// the board read must not grow with how much each row has accumulated.
    #[tokio::test]
    async fn a_board_row_carries_no_brief_and_no_history() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.add_task("TestOrg", "proj", "a live row", "w1", None).expect("the task is seeded");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let board = encode_subject(&state, &board_subject()).await.expect("encode");
        let row = &board["projects"][0]["rows"][0];
        assert!(row.get("history").is_none(), "the history loads on demand: {row}");
        assert!(row.get("history_total").is_none(), "and so does its count: {row}");
        assert!(row["task"].get("detail").is_none(), "the brief loads on demand: {row}");
        assert!(row["task"]["subject"].is_string(), "the row itself is there: {row}");
        assert!(row["marks"].is_object(), "with the server's own marks: {row}");
    }

    /// **A board read carries ONE project** (#3384): the subscription names a
    /// project, and another project's rows are neither read nor drawn - the
    /// split that keeps a fleet-wide scan off every board subscribe.
    #[tokio::test]
    async fn a_board_read_carries_one_project_only() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj", "other"])]).expect("the fleet");
        fleet.add_task("TestOrg", "proj", "proj's row", "w1", None).expect("the task is seeded");
        fleet.add_task("TestOrg", "other", "other's row", "w2", None).expect("the task is seeded");
        let state = TransportState::for_workspace(&fleet.workspace());

        let encoded = encode_subject(&state, &board_subject()).await.expect("encode");
        let projects = encoded["projects"].as_array().expect("the project list");
        assert_eq!(projects.len(), 1, "the read carries exactly its own project: {encoded}");
        assert_eq!(projects[0]["project"]["org"], "TestOrg");
        assert_eq!(projects[0]["project"]["name"], "proj");
        let rows = projects[0]["rows"].as_array().expect("the project's rows");
        assert_eq!(rows.len(), 1, "only this project's row: {encoded}");
        assert_eq!(rows[0]["task"]["subject"], "proj's row");
        assert_eq!(projects[0]["rows_total"], 1, "the pre-truncation count is this project's");

        // **The attention block is the window's counters and nothing else**:
        // the agent sample that walked every held seat is gone with the scan.
        let attention = projects[0]["attention"].as_object().expect("the attention block");
        let mut keys: Vec<&str> = attention.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["checked_at", "delta", "last_look"],
            "the attention block carries no agents and no sample: {attention:?}",
        );
    }

    /// **A board read names a project the roster must hold**: an unknown one is
    /// a refusal in the envelope's own words, not an empty board a client
    /// would draw as a broken page.
    #[tokio::test]
    async fn a_board_read_refuses_a_project_the_roster_lacks() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet");
        let state = TransportState::for_workspace(&fleet.workspace());
        let refused = encode_subject(
            &state,
            &Subject::Board { org: "TestOrg".to_owned(), name: "missing".to_owned() },
        )
        .await
        .expect_err("a project the roster lacks must refuse");
        assert_eq!(
            refused.to_string(),
            "forge holds no project TestOrg/missing",
            "the refusal names the project the client asked for",
        );
    }

    /// **The board read is bounded, and the bound keeps what is blocked
    /// on someone.** `MAX_BOARD_ROWS` rows cross, ordered Waiting first then
    /// InProgress, and `rows_total` still states the project's full count.
    #[tokio::test]
    async fn a_board_read_bounds_its_rows() {
        fn task(
            id: &str,
            status: forge_primitives::tasks::TaskStatus,
        ) -> forge_primitives::tasks::Task {
            forge_primitives::tasks::Task {
                id: forge_primitives::tasks::TaskId::from(id),
                project_name: "proj".to_owned(),
                subject: id.to_owned(),
                active_form: None,
                detail: None,
                status,
                kind: forge_primitives::tasks::TaskKind::Finite,
                owner: None,
                parent: None,
                waiting_on: None,
                request: None,
                estimate: None,
                cadence: None,
                rank: None,
                verify: None,
                attested: None,
                reserved: None,
                links: Vec::new(),
                evidence: None,
                version: 0,
                archived_at: None,
                created_at: std::time::SystemTime::UNIX_EPOCH,
                updated_at: std::time::SystemTime::UNIX_EPOCH,
            }
        }

        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet");
        // **The backlog is seeded FIRST**, so a ranking that tied it with
        // in-progress would keep it and drop running work - which is what the
        // assertions below would catch.
        for index in 0..3 {
            fleet.seed_task(task(
                &format!("backlog-{index}"),
                forge_primitives::tasks::TaskStatus::Pending,
            ));
        }
        for index in 0..MAX_BOARD_ROWS + 5 {
            fleet.seed_task(task(
                &format!("row-{index}"),
                forge_primitives::tasks::TaskStatus::InProgress,
            ));
        }
        fleet.seed_task(task("a-waiting-row", forge_primitives::tasks::TaskStatus::Waiting));

        let state = TransportState::for_workspace(&fleet.workspace());
        let encoded = encode_subject(&state, &board_subject()).await.expect("encode");
        let project = &encoded["projects"][0];
        let rows = project["rows"].as_array().expect("the project's rows");
        assert_eq!(rows.len(), MAX_BOARD_ROWS, "the read is bounded: {project}");
        assert_eq!(
            project["rows_total"],
            MAX_BOARD_ROWS + 9,
            "the count is the pre-truncation one: {project}",
        );
        assert_eq!(
            rows[0]["task"]["id"], "a-waiting-row",
            "the waiting row is first and survives the truncation: {project}",
        );
        assert!(
            rows.iter()
                .all(|row| row["task"]["status"] != "waiting"
                    || row["task"]["id"] == "a-waiting-row"),
            "every waiting row survives: {project}",
        );
        assert!(
            rows.iter().any(|row| row["task"]["id"] == "row-0"),
            "the in-progress rows keep their order behind the waiting ones: {project}",
        );
        assert!(
            rows.iter().all(|row| row["task"]["status"] != "pending"),
            "the backlog is what the cap drops first: {project}",
        );
        assert_eq!(
            rows.iter().filter(|row| row["task"]["status"] == "in_progress").count(),
            MAX_BOARD_ROWS - 1,
            "every kept row behind the wait is in-progress work: {project}",
        );
    }

    /// **The board read takes no conversation lock at all** (#3384). The old
    /// attention sample locked every held seat of the read's own project; the
    /// block is the workspace's counters now, so even its own project's copy
    /// stays untouched. The counter makes the absence assertable - a timing
    /// check cannot.
    #[tokio::test]
    async fn the_board_read_takes_no_conversation_lock() {
        use forge_primitives::Message;

        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj", "other"])]).expect("the fleet");
        fleet.add_task("TestOrg", "proj", "a live row", "w1", None).expect("the task is seeded");
        let state = TransportState::for_workspace(&fleet.workspace());
        // A copy with real content, so a scan that skipped only empty
        // conversations is still caught.
        let conversation = || {
            let message: Message = serde_json::from_value(serde_json::json!({
                "type": "assistant",
                "message": {
                    "id": "m",
                    "type": "message",
                    "role": "assistant",
                    "model": "a-model",
                    "content": [{
                        "type": "tool_use",
                        "id": "call",
                        "name": "Bash",
                        "input": { "command": "echo held" },
                    }],
                    "stop_reason": "tool_use",
                },
                "session_id": "s",
                "timestamp": "2026-01-01T00:00:00Z",
            }))
            .expect("a well-formed assistant turn");
            crate::transport::conversation::Conversation::new(vec![message], 0, 0)
        };
        let own = state
            .conversations
            .insert(&SessionSlot::thread("TestOrg", "proj", "w-1"), conversation());
        let other = state
            .conversations
            .insert(&SessionSlot::thread("TestOrg", "other", "w-2"), conversation());
        let before_own = own.locks_taken();
        let before_other = other.locks_taken();

        encode_subject(&state, &board_subject()).await.expect("encode");

        assert_eq!(
            own.locks_taken(),
            before_own,
            "the board read locked its own project's held conversation",
        );
        assert_eq!(
            other.locks_taken(),
            before_other,
            "the board read locked another project's held conversation",
        );
    }

    /// A board read's cost does not follow held conversation size: the old
    /// sample walked the held seats of every project whenever a copy's
    /// content moved; with the walk deleted it is the workspace's own
    /// counters, however large the read's own project and another project
    /// are. Ignored because it seeds
    /// 20k messages; run deliberately:
    /// `cargo nextest run -p forge-server --run-ignored ignored-only \
    ///  the_board_read_does_not_scan_held_conversations --no-capture`.
    #[tokio::test]
    #[ignore = "bench: seeds large held conversations and prints the read's ms"]
    async fn the_board_read_does_not_scan_held_conversations() {
        use forge_primitives::Message;

        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj", "other"])]).expect("the fleet");
        fleet.add_task("TestOrg", "proj", "a live row", "w1", None).expect("the task is seeded");
        let state = TransportState::for_workspace(&fleet.workspace());

        let history = |count: usize| -> Vec<Message> {
            (0..count)
                .map(|index| {
                    serde_json::from_value(serde_json::json!({
                        "type": "assistant",
                        "message": {
                            "id": format!("m-{index}"),
                            "type": "message",
                            "role": "assistant",
                            "model": "a-model",
                            "content": [{
                                "type": "tool_use",
                                "id": format!("call-{index}"),
                                "name": "Bash",
                                "input": { "command": "echo held" },
                            }],
                            "stop_reason": "tool_use",
                        },
                        "session_id": "s",
                        "timestamp": "2026-01-01T00:00:00Z",
                    }))
                    .expect("a well-formed assistant turn")
                })
                .collect()
        };
        let own = state.conversations.insert(
            &SessionSlot::thread("TestOrg", "proj", "w-1"),
            crate::transport::conversation::Conversation::new(history(10_000), 0, 0),
        );
        let other = state.conversations.insert(
            &SessionSlot::thread("TestOrg", "other", "w-2"),
            crate::transport::conversation::Conversation::new(history(10_000), 0, 0),
        );
        let before_own = own.locks_taken();
        let before_other = other.locks_taken();

        let at = std::time::Instant::now();
        let encoded = encode_subject(&state, &board_subject()).await.expect("encode");
        let elapsed_ms = at.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "board read with 10000 own + 10000 foreign assistant messages held: {elapsed_ms:.1} ms"
        );
        assert_eq!(
            encoded["projects"][0]["rows"].as_array().map(Vec::len),
            Some(1),
            "the board itself still read: {encoded}",
        );
        assert_eq!(own.locks_taken(), before_own, "the read locked its own project's conversation");
        assert_eq!(other.locks_taken(), before_other, "the read locked a foreign conversation");
        assert!(
            elapsed_ms < 5_000.0,
            "a board read scaled with held conversation content: {elapsed_ms:.1} ms",
        );
    }

    /// The closed view is its own subject: the bulk board drops a terminal
    /// row at once, and the archived read carries it with the shelf it is
    /// on. A page that never opens the toggle pays for none of it.
    #[tokio::test]
    async fn the_archived_subject_carries_the_rows_the_board_drops() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.add_task("TestOrg", "proj", "a live row", "w1", None).expect("the task is seeded");
        let now = std::time::SystemTime::now();
        fleet.seed_task(forge_primitives::tasks::Task {
            id: forge_primitives::tasks::TaskId::from("an ended row"),
            project_name: "proj".to_owned(),
            subject: "an ended row".to_owned(),
            active_form: None,
            detail: None,
            status: forge_primitives::tasks::TaskStatus::Completed,
            kind: forge_primitives::tasks::TaskKind::Finite,
            owner: None,
            parent: None,
            waiting_on: None,
            request: None,
            estimate: None,
            cadence: None,
            rank: None,
            verify: None,
            attested: None,
            reserved: None,
            links: Vec::new(),
            evidence: None,
            version: 0,
            archived_at: None,
            created_at: now,
            updated_at: now,
        });
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let board = encode_subject(&state, &board_subject()).await.expect("encode");
        assert_eq!(board["projects"][0]["rows"].as_array().map(Vec::len), Some(1), "{board}");

        let archived = encode_subject(&state, &Subject::Archived).await.expect("encode");
        let rows = archived["projects"][0]["rows"].as_array().expect("the rows");
        assert_eq!(rows.len(), 1, "the closed view carries the ended row: {archived}");
        assert_eq!(rows[0]["subject"], "an ended row");
        assert_eq!(rows[0]["status"], "completed");
        assert!(rows[0]["archived_at"].is_null(), "closed but not archived yet: {archived}");
    }

    /// **A board row's owner-gone chip is read from the seat registry on the
    /// encode**, not from the task: an owner nothing holds is `stale`, and a
    /// seat that comes up clears it on the next read (#2517).
    #[tokio::test]
    async fn a_board_row_marks_an_owner_whose_seat_is_not_live() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.add_task("TestOrg", "proj", "an owned row", "w1", None).expect("the task is seeded");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let board = encode_subject(&state, &board_subject()).await.expect("encode");
        let gone_chip = |board: &Value| board["projects"][0]["rows"][0]["marks"]["stale"].clone();
        let owner_live = |board: &Value| board["projects"][0]["rows"][0]["owner_live"].clone();
        assert_eq!(owner_live(&board), Value::Bool(false), "the seat is not live: {board}");
        assert_eq!(
            gone_chip(&board),
            Value::Bool(true),
            "an owner no seat holds must draw the gone chip: {board}",
        );

        // The seat comes up: the next read clears the chip.
        let _commands = fleet.install_agent("TestOrg", "proj", "w1");
        let board = encode_subject(&state, &board_subject()).await.expect("encode");
        assert_eq!(owner_live(&board), Value::Bool(true), "the seat is live now: {board}");
        assert_eq!(
            gone_chip(&board),
            Value::Bool(false),
            "a live owner must not draw the gone chip: {board}",
        );
    }

    /// The rows the processes feed leads with: the CLI's background-task
    /// registry, which no read answered.
    ///
    /// Without it a client drew the OS walk and nothing else, so a
    /// `setsid`-detached bash - the case the registry exists for - was a
    /// missing row rather than an empty field.
    #[tokio::test]
    async fn a_session_snapshot_carries_the_background_registry() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        fleet.seed_view_facts(
            &fixture_seat(),
            ViewFacts {
                background_tasks: vec![forge_workspace::BackgroundTask {
                    task_id: "t1".to_owned(),
                    is_backgrounded: true,
                    task_type: "local_bash".to_owned(),
                    description: "gh run watch".to_owned(),
                    command: Some("gh run watch 123 --exit-status".to_owned()),
                    tool_use_id: Some("tu-1".to_owned()),
                }],
                ..ViewFacts::default()
            },
        );
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded =
            encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");

        assert_eq!(
            encoded["background_tasks"][0]["task_id"], "t1",
            "the seat's registry crosses: {encoded}"
        );
        assert_eq!(
            encoded["background_tasks"][0]["description"], "gh run watch",
            "with the line the row leads with: {encoded}"
        );
        assert_eq!(
            encoded["background_tasks"][0]["command"], "gh run watch 123 --exit-status",
            "and the command the scan adopts by: {encoded}"
        );
    }

    /// The occupant's id crosses on the header: the `Connected` that named it
    /// reaches nobody who was not attached when it fired, so a page opened on
    /// a running seat has this rather than the frame. The thread registry
    /// carries the same id for a live dynamic thread, and nothing else does.
    #[tokio::test]
    async fn a_session_snapshot_carries_the_occupants_id() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        fleet.seed_view_facts(
            &fixture_seat(),
            ViewFacts {
                session_id: Some(forge_primitives::SessionId::new("d4f70669-1f2a")),
                ..ViewFacts::default()
            },
        );
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded =
            encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");

        assert_eq!(
            encoded["header"]["session_id"], "d4f70669-1f2a",
            "the occupant the core named crosses on the header: {encoded}"
        );
    }

    /// `/resume`'s list rides the record, because the composer's other sources
    /// do: a field that never reached the JSON would leave the popover with
    /// nothing to offer and nothing on screen saying why.
    #[tokio::test]
    async fn a_session_snapshot_carries_the_sessions_the_seat_can_resume() {
        let dir = tempfile::tempdir().expect("fleet dir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let cwd =
            fleet.workspace().cwd_for_session(&fixture_seat()).expect("the project's directory");
        let key = forge_workspace::userdata::catalog::scan::project_key_for_directory(Some(&cwd));
        let project_dir = dir.path().join("projects").join(key);
        std::fs::create_dir_all(&project_dir).expect("the project's transcripts");
        for (id, summary, secs) in [
            ("aaaa-0000", "the older session", 1_700_000_100_u64),
            ("bbbb-1111", "the newer session", 1_700_000_200),
        ] {
            let path = project_dir.join(format!("{id}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"{summary}\"}}}}\n"
                ),
            )
            .expect("write a transcript");
            let file = std::fs::File::options().write(true).open(&path).expect("open it");
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
                .expect("pin the transcript's mtime");
        }
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded =
            encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");

        assert_eq!(
            encoded["resume_sessions"][0]["session_id"], "bbbb-1111",
            "the newest session leads, by the id a pick writes: {encoded}"
        );
        assert_eq!(
            encoded["resume_sessions"][0]["summary"], "the newer session",
            "with the transcript's own title beside it: {encoded}"
        );
        assert_eq!(
            encoded["resume_sessions"][1]["session_id"], "aaaa-0000",
            "and the older one follows: {encoded}"
        );
    }

    /// **The instance list the record carries is the workspace's**, not a
    /// fold the record takes over the conversation.
    ///
    /// It was folded here until the cap landed - over the whole held
    /// conversation, on every read - and the two answers part company the
    /// moment the conversation a record can see is shorter than the one the
    /// session has run: a section that shrank with the cap would be one no
    /// viewer of the session's own frames agrees with. The seat below
    /// dispatches in its conversation, so a fold here would answer a card,
    /// and what the record carries has to be the workspace's rather than it.
    #[tokio::test]
    async fn the_record_reads_the_instance_list_from_the_workspace() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &[
                    r#"{"type":"user","message":{"role":"user","content":"map it"},"session_id":"s"}"#,
                    r#"{"type":"assistant","uuid":"a1","message":{"id":"m1","role":"assistant","model":"claude-opus-5","content":[{"type":"tool_use","id":"tu-sub","name":"Task","input":{"description":"from the conversation","subagent_type":"Explore"}}]}}"#,
                ],
            )
            .expect("the transcript seeds");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        fleet
            .hold_conversation(&state, "TestOrg", "proj", "orchestrator")
            .expect("the fixture's conversation is held");

        let before =
            encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");
        assert_eq!(
            before["subagent_instances"].as_array().expect("a list").len(),
            0,
            "the conversation's own dispatch is not folded by the read: {before}",
        );

        fleet.seed_view_facts(
            &fixture_seat(),
            ViewFacts {
                cards: vec![forge_primitives::runtime::SubagentCard {
                    name: "from the workspace".to_owned(),
                    dispatch_id: "tu-sub".to_owned(),
                    agent_type: Some("Explore".to_owned()),
                    running: true,
                    failed: false,
                    backgrounded: false,
                    ended_at_ms: None,
                    calls: 0,
                    tail: Vec::new(),
                    usage: None,
                }],
                ..ViewFacts::default()
            },
        );

        let after =
            encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");
        let cards = after["subagent_instances"].as_array().expect("a list");
        assert_eq!(
            cards.len(),
            1,
            "and the list the workspace holds is the one that crosses: {after}"
        );
        assert_eq!(
            cards[0]["name"], "from the workspace",
            "named by the fold that announces it rather than by a second one here: {after}",
        );
    }

    /// **A seat whose loop never ran is walked at the read**, the same
    /// fallback the work row takes. A fixture holds no seat, so no loop runs
    /// for one: the record's index is the tree's rather than an empty list
    /// standing in for a tree nobody looked at.
    #[tokio::test]
    async fn the_record_walks_the_index_when_the_store_holds_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("proj");
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(root.join("found.rs"), "").expect("write");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded =
            encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");

        let entries = encoded["file_index"]["entries"].as_object().expect("an index crosses");
        assert!(
            entries.contains_key("found.rs"),
            "a seat nothing has walked is walked at the read: {encoded}",
        );
    }

    /// The PR row the inspector leads its GIT section with: the open pull
    /// request, and the issues it closes.
    ///
    /// The keys are asserted PRESENT rather than populated, because a
    /// populated one needs `gh`, a pushed branch and an open PR - which this
    /// fixture cannot produce. The key's presence is the property that matters
    /// here: a client drawing the section reads a field that is there and
    /// null, rather than finding no field at all.
    ///
    /// The POPULATED shape is pinned next door, from a seeded scan, and in
    /// the committed fixture; the live walk that reached a real PR is in the
    /// plan's ledger at
    /// `docs/superpowers/ledgers/2026-09-28-forge-server-socket/` (git-excluded,
    /// so no repo-visible artifact carries it).
    #[tokio::test]
    async fn a_session_snapshot_carries_the_pr_row() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded =
            encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");

        assert!(encoded.get("pr").is_some(), "the session carries a PR field: {encoded}");
        assert_eq!(
            encoded["closes"],
            serde_json::json!([]),
            "and the issues it closes, empty when there is no PR: {encoded}"
        );
    }

    /// **The record answers the machine turn a page attaching mid-handoff
    /// needs.** The live page learns it from the update; this is what a
    /// second client reads while the judgment turn runs.
    #[tokio::test]
    async fn a_record_attached_mid_handoff_carries_the_machine_turn() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let workspace = fleet.workspace();
        let seat = fixture_seat();
        let domain = match workspace.domain_session_for(&seat) {
            Some(domain) => domain,
            None => workspace.register_domain_session(seat.clone(), None),
        };
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let subject = Subject::Session(seat);

        let idle = encode_subject(&state, &subject).await.expect("the record encodes");
        assert_eq!(idle["composer"]["machine"], Value::Null, "an idle seat takes input");

        domain.lock().handoff.awaiting = true;
        let mid = encode_subject(&state, &subject).await.expect("the record encodes");
        assert_eq!(
            mid["composer"]["machine"],
            serde_json::json!("handoff"),
            "a page attaching mid-handoff reads the machine turn",
        );
    }

    /// A one-file content read carrying `hunks`, for the excerpt tests.
    fn excerpt_files(hunks: Vec<forge_workspace::env::git_diff::hunks::Hunk>) -> Vec<FileContent> {
        vec![FileContent {
            path: "f.txt".to_owned(),
            old_path: None,
            status: forge_workspace::env::git_diff::hunks::FileStatus::Modified,
            binary: false,
            submodule: false,
            truncated: false,
            hunks,
        }]
    }

    /// One hunk line with the kind and per-side numbers given.
    fn excerpt_line(
        kind: forge_workspace::env::git_diff::hunks::DiffLineKind,
        text: &str,
        old_line: Option<u32>,
        new_line: Option<u32>,
    ) -> forge_workspace::env::git_diff::hunks::DiffLine {
        forge_workspace::env::git_diff::hunks::DiffLine {
            kind,
            text: text.to_owned(),
            old_line,
            new_line,
        }
    }

    /// A hunk holding `lines`.
    fn excerpt_hunk(
        lines: Vec<forge_workspace::env::git_diff::hunks::DiffLine>,
    ) -> forge_workspace::env::git_diff::hunks::Hunk {
        forge_workspace::env::git_diff::hunks::Hunk {
            old_start: 1,
            old_count: 0,
            new_start: 1,
            new_count: 0,
            lines,
        }
    }

    fn excerpt_anchor(side: ReviewSide, line: u32) -> ReviewAnchor {
        ReviewAnchor {
            path: "f.txt".to_owned(),
            side,
            line,
            content_hash: 1,
            context: Vec::new(),
            base_ref: "main".to_owned(),
        }
    }

    /// **An old-side anchor reads the old numbering even where an old and a
    /// new line carry the same number in one hunk.** The window centres on
    /// the removed line, not the added line beside it.
    #[test]
    fn excerpt_around_anchors_on_the_anchors_own_side() {
        use forge_workspace::env::git_diff::hunks::DiffLineKind::{Added, Context, Removed};
        let lines = vec![
            excerpt_line(Context, "one", Some(1), Some(1)),
            excerpt_line(Context, "two", Some(2), Some(2)),
            excerpt_line(Context, "three", Some(3), Some(3)),
            excerpt_line(Removed, "removed four", Some(4), None),
            excerpt_line(Added, "added four", None, Some(4)),
            excerpt_line(Context, "five", Some(5), Some(5)),
            excerpt_line(Context, "six", Some(6), Some(6)),
        ];
        let files = excerpt_files(vec![excerpt_hunk(lines)]);
        assert_eq!(
            excerpt_around(&excerpt_anchor(ReviewSide::Old, 4), &files, 4),
            Some(vec![
                "two".to_owned(),
                "three".to_owned(),
                "removed four".to_owned(),
                "added four".to_owned(),
                "five".to_owned(),
            ]),
            "the old side centres on the removed line",
        );
        assert_eq!(
            excerpt_around(&excerpt_anchor(ReviewSide::New, 4), &files, 4),
            Some(vec![
                "three".to_owned(),
                "removed four".to_owned(),
                "added four".to_owned(),
                "five".to_owned(),
                "six".to_owned(),
            ]),
            "the new side centres on the added line with the same number",
        );
    }

    /// **A mid-hunk anchor yields five lines (two either side), and an anchor
    /// at a short hunk's end clamps the window rather than reading past it.**
    #[test]
    fn excerpt_around_is_five_lines_and_clamps_at_the_hunks_end() {
        use forge_workspace::env::git_diff::hunks::DiffLineKind::Added;
        let lines: Vec<_> =
            (1..=10).map(|n| excerpt_line(Added, &format!("line {n}"), None, Some(n))).collect();
        let files = excerpt_files(vec![excerpt_hunk(lines)]);
        let excerpt = excerpt_around(&excerpt_anchor(ReviewSide::New, 6), &files, 6)
            .expect("a mid-hunk anchor finds its window");
        assert_eq!(
            excerpt,
            vec!["line 4", "line 5", "line 6", "line 7", "line 8"]
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<String>>(),
            "two lines either side of the anchor",
        );
        assert_eq!(excerpt.len(), 5, "exactly five lines");

        let short: Vec<_> =
            (1..=5).map(|n| excerpt_line(Added, &format!("short {n}"), None, Some(n))).collect();
        let files = excerpt_files(vec![excerpt_hunk(short)]);
        assert_eq!(
            excerpt_around(&excerpt_anchor(ReviewSide::New, 5), &files, 5),
            Some(vec!["short 3".to_owned(), "short 4".to_owned(), "short 5".to_owned(),]),
            "an anchor at the hunk's end clamps its window",
        );
    }

    /// **When two hunks carry the anchored number, the first match wins.**
    #[test]
    fn excerpt_around_takes_the_first_hunk_carrying_the_line() {
        use forge_workspace::env::git_diff::hunks::DiffLineKind::Added;
        let first: Vec<_> =
            (4..=6).map(|n| excerpt_line(Added, &format!("first {n}"), None, Some(n))).collect();
        let second: Vec<_> =
            (4..=6).map(|n| excerpt_line(Added, &format!("second {n}"), None, Some(n))).collect();
        let files = excerpt_files(vec![excerpt_hunk(first), excerpt_hunk(second)]);
        assert_eq!(
            excerpt_around(&excerpt_anchor(ReviewSide::New, 5), &files, 5),
            Some(vec!["first 4".to_owned(), "first 5".to_owned(), "first 6".to_owned(),]),
            "the first hunk containing the number answers",
        );
    }

    /// **An anchor with no hunk line to centre on yields no excerpt**: a path
    /// the scanned content does not carry, or a line no hunk holds.
    #[test]
    fn excerpt_around_is_none_without_a_carried_line() {
        use forge_workspace::env::git_diff::hunks::DiffLineKind::Added;
        let lines: Vec<_> =
            (1..=3).map(|n| excerpt_line(Added, &format!("line {n}"), None, Some(n))).collect();
        let files = excerpt_files(vec![excerpt_hunk(lines)]);

        let mut missing = excerpt_anchor(ReviewSide::New, 2);
        missing.path = "other.txt".to_owned();
        assert_eq!(
            excerpt_around(&missing, &files, 2),
            None,
            "a path the scanned content does not carry has no excerpt",
        );
        assert_eq!(
            excerpt_around(&excerpt_anchor(ReviewSide::New, 9), &files, 9),
            None,
            "a line no hunk carries has no excerpt",
        );
        assert_eq!(
            excerpt_around(&excerpt_anchor(ReviewSide::Old, 2), &files, 2),
            None,
            "an old-side anchor has no removed line at the added line's number",
        );
    }

    /// **The content scan's gate is exact**: the review page's own read, or a
    /// review thread anchored against the diff's default branch over a
    /// populated branch layer.
    #[test]
    fn needs_diff_content_says_which_reads_scan_the_content() {
        let thread = |base: &str, commit: Option<&str>| forge_primitives::review::ReviewThread {
            id: "t".to_owned(),
            anchor: forge_primitives::review::ReviewAnchor {
                path: "branch.txt".to_owned(),
                side: forge_primitives::review::ReviewSide::New,
                line: 1,
                content_hash: 1,
                context: Vec::new(),
                base_ref: base.to_owned(),
            },
            comments: Vec::new(),
            status: forge_primitives::review::ReviewStatus::Open,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            commit: commit.map(str::to_owned),
        };

        assert!(
            needs_diff_content(true, None, None, false),
            "the review page's read always scans, populated branch layer or none",
        );
        let branch = [thread("main", None)];
        assert!(
            needs_diff_content(false, Some(&branch), Some("main"), true),
            "a review thread anchored against the diff's default branch needs the content",
        );
        let scoped = [thread("main", Some("abc123"))];
        assert!(
            needs_diff_content(false, Some(&scoped), Some("main"), true),
            "a commit-scoped thread against the same base is placed here too",
        );
        assert!(
            !needs_diff_content(false, Some(&branch), Some("main"), false),
            "a thread anchored against the diff's default branch over a Clean or ScanFailed \
             branch layer scans nothing",
        );
        assert!(
            !needs_diff_content(false, Some(&scoped), Some("main"), false),
            "nor does a commit-scoped one",
        );
        assert!(
            !needs_diff_content(false, Some(&[]), Some("main"), true),
            "no threads needs no scan",
        );
        assert!(
            !needs_diff_content(false, Some(&branch), None, true),
            "a thread with no default branch to anchor against scans nothing",
        );
        let other = [thread("HEAD", None)];
        assert!(
            !needs_diff_content(false, Some(&other), Some("main"), true),
            "a thread numbered against another base is never placed here",
        );
        assert!(
            !needs_diff_content(false, None, Some("main"), true),
            "an Err threads read scans nothing",
        );
    }

    /// **An ordinary read carries no diff; the review-scoped read carries
    /// it.** The same seat encodes to `diff: null` on an ordinary read and to
    /// the two layers' files on the review page's own.
    #[tokio::test]
    async fn only_a_review_read_carries_the_diff() {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = fixture_state(root.path()).await;
        let seat = fixture_seat();
        let subject = Subject::Session(seat.clone());

        let encoded = encode_subject(&state, &subject).await.expect("the seat encodes");
        assert!(encoded["diff"].is_null(), "an ordinary read carries no diff: {encoded}");

        let (reviewed, _) =
            encode_subject_timed(&state, &subject, true).await.expect("the review read encodes");
        let worktree = reviewed["diff"]["worktree"]["populated"]
            .as_array()
            .expect("the worktree layer is populated");
        assert!(
            worktree.iter().any(|file| file["path"] == "added.txt"),
            "the worktree file crosses: {reviewed}",
        );
        let ahead = reviewed["diff"]["branch_ahead"]["populated"]
            .as_array()
            .expect("the branch layer is populated");
        assert!(
            ahead.iter().any(|file| file["path"] == "branch.txt"),
            "the branch file crosses: {reviewed}",
        );
        assert_eq!(reviewed["diff"]["truncated"], false, "nothing was withheld");
    }

    /// **An ordinary read with no review thread anchored against the diff's
    /// default branch skips the content scan.** The review page's own read
    /// still scans once and carries the hunks.
    #[tokio::test]
    async fn an_ordinary_read_skips_the_content_scan_without_a_default_branch_anchored_thread() {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = fixture_state(root.path()).await;

        reset_content_scans();
        let ordinary = encode_subject(&state, &Subject::Session(fixture_seat()))
            .await
            .expect("the seat encodes");
        assert!(ordinary["diff"].is_null(), "an ordinary read carries no diff: {ordinary}");
        assert_eq!(
            content_scans(),
            0,
            "an ordinary read with no review thread anchored against the diff's default branch \
             scanned the content",
        );

        reset_content_scans();
        let (reviewed, _) = encode_subject_timed(&state, &Subject::Session(fixture_seat()), true)
            .await
            .expect("the review read encodes");
        assert_eq!(content_scans(), 1, "the review read scans the content once");
        let ahead = reviewed["diff"]["branch_ahead"]["populated"]
            .as_array()
            .expect("the review read carries the branch hunks");
        assert!(
            ahead.iter().any(|file| file["path"] == "branch.txt"),
            "the branch file crosses: {reviewed}",
        );
    }

    /// **An ordinary read still places a review thread anchored against the
    /// diff's default branch and carries its excerpt**, with the same answer
    /// the review page's own read gives: the content scan is gated per read,
    /// not per seat.
    #[tokio::test]
    async fn an_ordinary_read_places_default_branch_anchored_threads_as_a_review_read_does() {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = fixture_state_seeded(root.path(), |fleet| {
            let thread = forge_primitives::review::ReviewThread {
                id: "placed".to_owned(),
                anchor: forge_primitives::review::ReviewAnchor {
                    path: "branch.txt".to_owned(),
                    side: forge_primitives::review::ReviewSide::New,
                    line: 1,
                    content_hash: forge_workspace::env::git_diff::resolver::anchor_hash(
                        "committed on the branch",
                    ),
                    context: Vec::new(),
                    base_ref: "main".to_owned(),
                },
                comments: vec![forge_primitives::review::ReviewComment {
                    author: forge_primitives::review::ReviewAuthor::User,
                    text: "c".to_owned(),
                    at: "2026-01-01T00:00:00Z".to_owned(),
                    review_id: None,
                }],
                status: forge_primitives::review::ReviewStatus::Open,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                updated_at: "2026-01-01T00:00:00Z".to_owned(),
                commit: None,
            };
            assert!(
                fleet.workspace().upsert_review_thread("proj", "worktree-pr", thread),
                "the review thread anchored against the diff's default branch stores",
            );
        })
        .await;

        reset_content_scans();
        let ordinary = encode_subject(&state, &Subject::Session(fixture_seat()))
            .await
            .expect("the seat encodes");
        assert_eq!(
            content_scans(),
            1,
            "the ordinary read with a review thread anchored against the diff's default branch \
             scanned once",
        );
        assert!(ordinary["diff"].is_null(), "and carries no diff: {ordinary}");

        reset_content_scans();
        let (reviewed, _) = encode_subject_timed(&state, &Subject::Session(fixture_seat()), true)
            .await
            .expect("the review read encodes");
        assert_eq!(content_scans(), 1, "the review read scanned once too");

        let ordinary_threads =
            ordinary["reviews"]["threads"]["value"].as_array().expect("the threads read");
        let reviewed_threads =
            reviewed["reviews"]["threads"]["value"].as_array().expect("the threads read");
        assert_eq!(ordinary_threads.len(), 1, "the stored thread crossed: {ordinary}");
        assert_eq!(
            ordinary_threads[0]["resolution"],
            serde_json::json!({"state": "placed", "line": 1, "moved_from": null}),
            "the ordinary read places the thread: {ordinary}",
        );
        assert_eq!(
            ordinary_threads[0]["resolution"], reviewed_threads[0]["resolution"],
            "the ordinary read and the review read place the thread alike",
        );
        assert_eq!(
            ordinary_threads[0]["excerpt"],
            serde_json::json!(["committed on the branch", "second line", "third line"]),
            "the ordinary read carries the hunk window around the placed line: {ordinary}",
        );
        assert_eq!(
            reviewed_threads[0]["excerpt"], ordinary_threads[0]["excerpt"],
            "and the review read carries the same excerpt",
        );
    }

    /// **An ordinary read that needs content scans the branch layer alone; a
    /// review read scans both layers.** The read picks which scan runs, and
    /// the counter records the kind.
    #[tokio::test]
    async fn an_ordinary_read_scans_the_branch_layer_only_and_a_review_read_scans_both() {
        let root = fixture_dir();
        let state = fixture_state_seeded(root.path(), |fleet| {
            assert!(
                fleet.workspace().upsert_review_thread(
                    "proj",
                    "worktree-pr",
                    default_branch_anchored_thread()
                ),
                "the review thread anchored against the diff's default branch stores",
            );
        })
        .await;
        let seat = fixture_seat();

        reset_content_scans();
        let ordinary = encode_subject(&state, &Subject::Session(seat.clone()))
            .await
            .expect("the seat encodes");
        assert!(ordinary["diff"].is_null(), "an ordinary read carries no diff: {ordinary}");
        assert_eq!(content_scans(), 1, "the ordinary read scans once");
        assert_eq!(
            scan_kinds(),
            vec![ContentScanKind::Branch],
            "an ordinary read scans the branch layer alone (full 0)",
        );

        reset_content_scans();
        let (reviewed, _) = encode_subject_timed(&state, &Subject::Session(seat), true)
            .await
            .expect("the review read encodes");
        assert_eq!(content_scans(), 1, "the review read scans once");
        assert_eq!(
            scan_kinds(),
            vec![ContentScanKind::Full],
            "a review read scans both layers in one full scan",
        );
        let ahead = reviewed["diff"]["branch_ahead"]["populated"]
            .as_array()
            .expect("the review read carries the branch hunks");
        assert!(
            ahead.iter().any(|file| file["path"] == "branch.txt"),
            "the branch file crosses: {reviewed}",
        );
    }

    /// **An ordinary read with a review thread anchored against the diff's
    /// default branch over a branch layer that is not populated skips the
    /// content scan.** `Clean` and `ScanFailed` both leave the thread unplaced
    /// and excerptless, so scanning would only burn git subprocesses; the
    /// review page's own read still scans for its worktree layer.
    #[tokio::test]
    async fn an_ordinary_read_skips_the_scan_when_the_branch_layer_is_not_populated() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let surface = fleet.surface();
        let repo = tempfile::tempdir().expect("a repository directory");
        fixture_repo(repo.path());
        let thread = forge_primitives::review::ReviewThread {
            id: "placed".to_owned(),
            anchor: forge_primitives::review::ReviewAnchor {
                path: "branch.txt".to_owned(),
                side: forge_primitives::review::ReviewSide::New,
                line: 1,
                content_hash: forge_workspace::env::git_diff::resolver::anchor_hash(
                    "committed on the branch",
                ),
                context: Vec::new(),
                base_ref: "main".to_owned(),
            },
            comments: Vec::new(),
            status: forge_primitives::review::ReviewStatus::Open,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            commit: None,
        };
        assert!(
            fleet.workspace().upsert_review_thread("proj", "worktree-pr", thread),
            "the review thread anchored against the diff's default branch stores",
        );
        let state = TransportState {
            surface,
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        for layer in [
            forge_primitives::git_diff::LayerState::Clean,
            forge_primitives::git_diff::LayerState::ScanFailed,
        ] {
            let mut diff = forge_workspace::env::git_diff::scan(
                repo.path(),
                &std::collections::HashMap::new(),
                None,
            )
            .await;
            diff.branch_ahead = layer;
            state.surface.store_work_snapshot(
                &seat,
                forge_workspace::work::WorkSnapshot {
                    diff,
                    cwd: repo.path().to_owned(),
                    read_at: std::time::Instant::now(),
                    base: None,
                    base_at: None,
                    base_error: None,
                },
            );

            reset_content_scans();
            let ordinary = encode_subject(&state, &Subject::Session(seat.clone()))
                .await
                .expect("the seat encodes");
            assert_eq!(
                content_scans(),
                0,
                "an ordinary read over a non-populated branch layer scanned the content",
            );
            assert!(ordinary["diff"].is_null(), "and carries no diff: {ordinary}");
            let threads =
                ordinary["reviews"]["threads"]["value"].as_array().expect("the threads read");
            assert_eq!(threads.len(), 1, "the stored thread crossed: {ordinary}");
            assert!(
                threads[0]["resolution"].is_null(),
                "a thread with no branch layer to place against is unplaced: {ordinary}",
            );
            assert!(threads[0].get("excerpt").is_none(), "and carries no excerpt: {ordinary}");

            reset_content_scans();
            let _ = encode_subject_timed(&state, &Subject::Session(seat.clone()), true)
                .await
                .expect("the review read encodes");
            assert_eq!(content_scans(), 1, "the review page's own read still scans");
        }
    }

    /// One review thread on `branch.txt`'s first line, anchored against `main`.
    fn default_branch_anchored_thread() -> forge_primitives::review::ReviewThread {
        forge_primitives::review::ReviewThread {
            id: "placed".to_owned(),
            anchor: forge_primitives::review::ReviewAnchor {
                path: "branch.txt".to_owned(),
                side: forge_primitives::review::ReviewSide::New,
                line: 1,
                content_hash: forge_workspace::env::git_diff::resolver::anchor_hash(
                    "committed on the branch",
                ),
                context: Vec::new(),
                base_ref: "main".to_owned(),
            },
            comments: Vec::new(),
            status: forge_primitives::review::ReviewStatus::Open,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            commit: None,
        }
    }

    /// Re-scan `repo` into `surface`'s stored seat snapshot, as the watch's
    /// pass does when the tree or the branch moves.
    async fn store_repo_scan(
        surface: &crate::surface::ViewSurface,
        seat: &SessionSlot,
        repo: &Path,
    ) {
        let diff =
            forge_workspace::env::git_diff::scan(repo, &std::collections::HashMap::new(), None)
                .await;
        surface.store_work_snapshot(
            seat,
            forge_workspace::work::WorkSnapshot {
                diff,
                cwd: repo.to_owned(),
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );
    }

    /// **An ordinary read reuses its branch-layer scan while the branch
    /// identity holds.** A worktree-only move patches the seat up to once a
    /// second, and the branch-ahead content cannot change on it; the cached
    /// scan answers again without another content scan. A new commit moves
    /// the branch identity and scans afresh.
    #[tokio::test]
    async fn an_ordinary_read_reuses_the_branch_scan_until_the_branch_identity_changes() {
        let root = fixture_dir();
        let state = fixture_state_seeded(root.path(), |fleet| {
            assert!(
                fleet.workspace().upsert_review_thread(
                    "proj",
                    "worktree-pr",
                    default_branch_anchored_thread()
                ),
                "the thread stores",
            );
        })
        .await;
        let seat = fixture_seat();
        let repo = root.path().join("diff-repo");

        reset_content_scans();
        let first = encode_subject(&state, &Subject::Session(seat.clone()))
            .await
            .expect("the seat encodes");
        assert_eq!(content_scans(), 1, "the first ordinary read scans the branch layer once");
        let placed = first["reviews"]["threads"]["value"][0]["resolution"].clone();
        assert_eq!(
            placed,
            serde_json::json!({"state": "placed", "line": 1, "moved_from": null}),
            "the review thread anchored against the diff's default branch is placed: {first}",
        );

        // A worktree-only move: the branch commits hold.
        std::fs::write(repo.join("kept.txt"), "one\ntwo\nthree\nfour\n").expect("write kept.txt");
        store_repo_scan(&state.surface, &seat, &repo).await;
        let again = encode_subject(&state, &Subject::Session(seat.clone()))
            .await
            .expect("the seat re-encodes");
        assert_eq!(content_scans(), 1, "a worktree-only move reuses the cached branch scan");
        assert_eq!(
            again["reviews"]["threads"]["value"][0]["resolution"], placed,
            "the cached branch layer places the thread the same way: {again}",
        );

        // A new commit on the branch moves the branch identity.
        git_in(&repo, &["add", "-A"]);
        git_in(&repo, &["commit", "-qm", "second"]);
        store_repo_scan(&state.surface, &seat, &repo).await;
        let _ = encode_subject(&state, &Subject::Session(seat))
            .await
            .expect("the seat encodes after the commit");
        assert_eq!(content_scans(), 2, "a new branch commit re-scans the branch layer");
    }

    /// **A review read scans both layers fresh every encode.** The cache an
    /// ordinary read keeps does not answer a review read, whose `diff`
    /// carries the hunks at this instant.
    #[tokio::test]
    async fn a_review_read_rescans_the_content_every_time() {
        let root = fixture_dir();
        let state = fixture_state_seeded(root.path(), |fleet| {
            assert!(
                fleet.workspace().upsert_review_thread(
                    "proj",
                    "worktree-pr",
                    default_branch_anchored_thread()
                ),
                "the thread stores",
            );
        })
        .await;
        let seat = fixture_seat();

        reset_content_scans();
        let _ = encode_subject_timed(&state, &Subject::Session(seat.clone()), true)
            .await
            .expect("the review read encodes");
        assert_eq!(content_scans(), 1, "the first review read scans both layers once");
        let _ = encode_subject_timed(&state, &Subject::Session(seat), true)
            .await
            .expect("the review read encodes again");
        assert_eq!(content_scans(), 2, "a second review read scans both layers again");
    }

    /// A work snapshot for `cwd` under `layer`, with the fixture branch and
    /// base; its branch-ahead layer carries the key `layer` describes.
    fn scan_snapshot(cwd: &Path, layer: BranchLayerKey) -> forge_workspace::work::WorkSnapshot {
        let branch_ahead = match layer {
            BranchLayerKey::Clean => LayerState::Clean,
            BranchLayerKey::ScanFailed => LayerState::ScanFailed,
            BranchLayerKey::Populated { commit_count, chain, stats } => {
                LayerState::Populated(forge_primitives::git_diff::GitBranchAhead {
                    commit_count,
                    stats,
                    commits: chain
                        .into_iter()
                        .map(|(sha, time)| forge_primitives::git::GitCommit {
                            sha,
                            subject: String::new(),
                            stats: forge_primitives::git_diff::GitDiffStats::default(),
                            time,
                        })
                        .collect(),
                })
            }
            BranchLayerKey::Unidentified => {
                LayerState::Populated(forge_primitives::git_diff::GitBranchAhead {
                    commit_count: 1,
                    stats: forge_primitives::git_diff::GitDiffStats::default(),
                    commits: Vec::new(),
                })
            }
        };
        forge_workspace::work::WorkSnapshot {
            diff: forge_primitives::git_diff::GitDiffSnapshot {
                branch: forge_primitives::git::GitBranch::Named("worktree-pr".to_owned()),
                pushed_sha: None,
                pr_fetched_at: None,
                default_branch: Some("main".to_owned()),
                repo_gate: forge_primitives::git_diff::RepoGate::InRepo,
                worktree: LayerState::Clean,
                branch_ahead,
                pr: None,
                closes: Vec::new(),
            },
            cwd: cwd.to_path_buf(),
            read_at: std::time::Instant::now(),
            base: None,
            base_at: None,
            base_error: None,
        }
    }

    /// A populated layer key over `chain` with `files` changed files.
    fn populated_layer(count: u32, chain: &[(&str, u64)], files: usize) -> BranchLayerKey {
        BranchLayerKey::Populated {
            commit_count: count,
            chain: chain.iter().map(|(sha, time)| ((*sha).to_owned(), *time)).collect(),
            stats: forge_primitives::git_diff::GitDiffStats {
                total_files: files,
                ..forge_primitives::git_diff::GitDiffStats::default()
            },
        }
    }

    /// **The branch-scan identity covers the whole ahead chain, not only its
    /// newest commit.** A count-preserving rewrite whose chain differs behind
    /// the same tip, or whose tip differs, must not reuse the old scan; a
    /// changed stats block invalidates too.
    #[test]
    fn a_branch_scan_key_covers_the_whole_commit_chain() {
        let cache = BranchScanCache::new();
        let slot = fixture_seat();
        let cwd = Path::new("/tmp/scan-key-repo");
        let layer: Arc<LayerState<Vec<FileContent>>> = Arc::new(LayerState::Clean);
        let original = scan_snapshot(cwd, populated_layer(2, &[("tip", 20), ("older", 10)], 1));
        cache.store(&slot, BranchScanKey::of(&original, None), Arc::clone(&layer));
        assert!(cache.cached(&slot, &original, None).is_some(), "the identical identity hits");

        let rewritten = scan_snapshot(cwd, populated_layer(2, &[("tip", 20), ("other", 10)], 1));
        assert!(
            cache.cached(&slot, &rewritten, None).is_none(),
            "the same count and tip with a different chain behind it misses",
        );
        let moved = scan_snapshot(cwd, populated_layer(2, &[("newer", 21), ("older", 10)], 1));
        assert!(cache.cached(&slot, &moved, None).is_none(), "a different tip misses");
        let restatted = scan_snapshot(cwd, populated_layer(2, &[("tip", 20), ("older", 10)], 2));
        assert!(cache.cached(&slot, &restatted, None).is_none(), "changed stats miss");

        let mut elsewhere = original.clone();
        elsewhere.cwd = Path::new("/tmp/other-repo").to_path_buf();
        assert!(cache.cached(&slot, &elsewhere, None).is_none(), "a different cwd misses");
        let mut other_branch = original.clone();
        other_branch.diff.branch = forge_primitives::git::GitBranch::Named("other".to_owned());
        assert!(cache.cached(&slot, &other_branch, None).is_none(), "a different branch misses");
        let mut other_default = original.clone();
        other_default.diff.default_branch = Some("master".to_owned());
        assert!(
            cache.cached(&slot, &other_default, None).is_none(),
            "a different default branch misses",
        );
        assert!(
            cache.cached(&slot, &original, Some("origin/main")).is_none(),
            "a different base ref misses",
        );
        assert!(
            cache.cached(&slot, &original, None).is_some(),
            "the unchanged identity still hits after the misses",
        );
    }

    /// **An ahead count above zero with an empty commit chain is
    /// unidentified**: the range's commits are unknown, so the key is never
    /// stored and never served from the cache.
    #[test]
    fn an_unidentified_branch_layer_is_never_cached_or_reused() {
        let ahead = forge_primitives::git_diff::GitBranchAhead {
            commit_count: 3,
            stats: forge_primitives::git_diff::GitDiffStats::default(),
            commits: Vec::new(),
        };
        assert!(
            matches!(BranchLayerKey::of_ahead(&ahead), BranchLayerKey::Unidentified),
            "a positive count with no commits is unidentified",
        );
        let empty = forge_primitives::git_diff::GitBranchAhead {
            commit_count: 0,
            stats: forge_primitives::git_diff::GitDiffStats::default(),
            commits: Vec::new(),
        };
        assert!(
            matches!(
                BranchLayerKey::of_ahead(&empty),
                BranchLayerKey::Populated { commit_count: 0, .. }
            ),
            "a clean ahead range stays populated",
        );

        let cache = BranchScanCache::new();
        let slot = fixture_seat();
        let snapshot = scan_snapshot(Path::new("/tmp/scan-key-repo"), BranchLayerKey::Unidentified);
        let layer: Arc<LayerState<Vec<FileContent>>> = Arc::new(LayerState::Populated(Vec::new()));
        let _ = cache.store(&slot, BranchScanKey::of(&snapshot, None), layer);
        assert!(
            cache.cached(&slot, &snapshot, None).is_none(),
            "an unidentified branch identity is never served from the cache",
        );
    }

    /// **Eviction drops the least-recently-used seat's scan, not an arbitrary
    /// one.** Filling past the slot bound evicts the oldest entry; a seat
    /// touched by a cache hit survives ahead of an untouched one.
    #[test]
    fn the_branch_scan_cache_evicts_the_least_recently_used_seat() {
        let cache = BranchScanCache::new();
        let cwd = Path::new("/tmp/scan-key-repo");
        let layer: Arc<LayerState<Vec<FileContent>>> = Arc::new(LayerState::Clean);
        let snapshot = scan_snapshot(cwd, populated_layer(1, &[("tip", 10)], 1));
        let key = BranchScanKey::of(&snapshot, None);
        let slots: Vec<SessionSlot> = (0..=BRANCH_SCAN_CACHE_SLOTS)
            .map(|n| SessionSlot::thread("TestOrg", "proj", format!("seat-{n}")))
            .collect();
        for slot in &slots[..BRANCH_SCAN_CACHE_SLOTS] {
            cache.store(slot, key.clone(), Arc::clone(&layer));
        }
        assert_eq!(
            cache.inner().entries.len(),
            BRANCH_SCAN_CACHE_SLOTS,
            "the cache fills to its slot bound",
        );

        assert!(
            cache.cached(&slots[0], &snapshot, None).is_some(),
            "the oldest seat is still held"
        );
        cache.store(&slots[BRANCH_SCAN_CACHE_SLOTS], key.clone(), Arc::clone(&layer));

        assert_eq!(
            cache.inner().entries.len(),
            BRANCH_SCAN_CACHE_SLOTS,
            "the bound holds after eviction",
        );
        assert!(
            cache.cached(&slots[1], &snapshot, None).is_none(),
            "the least-recently-used seat was evicted",
        );
        assert!(
            cache.cached(&slots[0], &snapshot, None).is_some(),
            "the seat touched by a hit survived the eviction",
        );
        assert!(
            cache.cached(&slots[BRANCH_SCAN_CACHE_SLOTS], &snapshot, None).is_some(),
            "the seat just stored is held",
        );
    }

    /// **A `ScanFailed` branch scan is neither stored nor served from the
    /// cache**, so a transient scan failure retries on the next ordinary read
    /// while a clean or populated layer stays cached.
    #[test]
    fn a_failed_branch_scan_is_not_cached_or_served() {
        let cache = BranchScanCache::new();
        let slot = fixture_seat();
        let snapshot =
            scan_snapshot(Path::new("/tmp/scan-key-repo"), populated_layer(1, &[("tip", 10)], 1));
        let key = BranchScanKey::of(&snapshot, None);
        let failed: Arc<LayerState<Vec<FileContent>>> = Arc::new(LayerState::ScanFailed);
        let _ = cache.store(&slot, key.clone(), failed);
        assert!(
            cache.cached(&slot, &snapshot, None).is_none(),
            "a failed scan is not served from the cache",
        );
        assert!(cache.inner().entries.is_empty(), "a failed scan is not stored");

        let clean: Arc<LayerState<Vec<FileContent>>> = Arc::new(LayerState::Clean);
        cache.store(&slot, key.clone(), clean);
        assert!(cache.cached(&slot, &snapshot, None).is_some(), "a clean scan is cached");
        let populated: Arc<LayerState<Vec<FileContent>>> =
            Arc::new(LayerState::Populated(Vec::new()));
        cache.store(&slot, key.clone(), populated);
        assert!(cache.cached(&slot, &snapshot, None).is_some(), "a populated scan is cached");

        let entry = Arc::new(BranchScanEntry {
            key: key.clone(),
            layer: Arc::new(LayerState::ScanFailed),
            whole: std::sync::Mutex::new(WholeFileCache::default()),
        });
        cache.inner().entries.insert(slot.clone(), CachedBranchScan { entry, last_used: 1 });
        assert!(
            cache.cached(&slot, &snapshot, None).is_none(),
            "a cached failed scan reads as a miss even if one is present",
        );
    }

    /// **A whole-file read larger than the cache's byte bound is not
    /// cached**, so one big file cannot pin the whole budget on its own.
    #[test]
    fn a_whole_file_read_over_the_cache_budget_is_not_retained() {
        let mut cache = WholeFileCache::default();
        let key = ("HEAD".to_owned(), "big.txt".to_owned());
        let over = Arc::new(WholeFile {
            lines: vec!["x".repeat(WHOLE_FILE_CACHE_MAX_BYTES + 1)],
            truncated: false,
        });
        cache.store(key.clone(), 1 << 20, over);
        assert!(cache.cached(&key, 1 << 20).is_none(), "an over-budget read is not retained");
        assert_eq!(cache.bytes, 0, "and its bytes are not counted");
    }

    /// **Whole-file cache eviction drops the least-recently-used read**, not
    /// an arbitrary one: a read touched by a hit outlives an untouched one,
    /// and the entry bound holds after a store past it.
    #[test]
    fn the_whole_file_cache_evicts_the_least_recently_used_read() {
        let mut cache = WholeFileCache::default();
        let key = |n: usize| ("HEAD".to_owned(), format!("f{n}.txt"));
        let file =
            |n: usize| Arc::new(WholeFile { lines: vec![format!("file {n}")], truncated: false });
        for n in 0..WHOLE_FILE_CACHE_MAX_ENTRIES {
            cache.store(key(n), 1 << 20, file(n));
        }
        assert_eq!(
            cache.reads.len(),
            WHOLE_FILE_CACHE_MAX_ENTRIES,
            "the cache fills to its entry bound",
        );
        assert!(cache.cached(&key(0), 1 << 20).is_some(), "the oldest read is still held");
        cache.store(key(WHOLE_FILE_CACHE_MAX_ENTRIES), 1 << 20, file(WHOLE_FILE_CACHE_MAX_ENTRIES));
        assert_eq!(
            cache.reads.len(),
            WHOLE_FILE_CACHE_MAX_ENTRIES,
            "the entry bound holds after eviction",
        );
        assert!(
            cache.cached(&key(1), 1 << 20).is_none(),
            "the least-recently-used read was evicted"
        );
        assert!(cache.cached(&key(0), 1 << 20).is_some(), "the read touched by a hit survived");
        assert!(
            cache.cached(&key(WHOLE_FILE_CACHE_MAX_ENTRIES), 1 << 20).is_some(),
            "the read just stored is held",
        );
    }

    /// **The cache also evicts by bytes**: entries that fit one at a time
    /// cannot both stay, and the total held stays within the byte bound.
    #[test]
    fn the_whole_file_cache_evicts_oldest_reads_to_fit_its_byte_bound() {
        let mut cache = WholeFileCache::default();
        let half = WHOLE_FILE_CACHE_MAX_BYTES / 2 + 1;
        let key = |n: usize| ("HEAD".to_owned(), format!("f{n}.txt"));
        let file = |n: usize| {
            Arc::new(WholeFile { lines: vec![format!("{n}").repeat(half)], truncated: false })
        };
        cache.store(key(0), 1 << 20, file(0));
        cache.store(key(1), 1 << 20, file(1));
        assert!(
            cache.cached(&key(0), 1 << 20).is_none(),
            "the older read was evicted so the new one fits",
        );
        assert!(cache.cached(&key(1), 1 << 20).is_some(), "the newer read is held");
        assert!(cache.bytes <= WHOLE_FILE_CACHE_MAX_BYTES, "the byte bound holds");
        assert_eq!(cache.reads.len(), 1, "only one half-budget read fits beside itself");
    }

    /// **A whole-file cache hit hands back the cached `Arc`, not a copy of
    /// its lines**, so an ordinary encode's hit is O(1).
    #[test]
    fn a_whole_file_cache_hit_shares_the_cached_arc() {
        let mut cache = WholeFileCache::default();
        let key = ("HEAD".to_owned(), "wide.txt".to_owned());
        let file = Arc::new(WholeFile { lines: vec!["wide 1".to_owned()], truncated: false });
        cache.store(key.clone(), 1 << 20, Arc::clone(&file));
        let hit = cache.cached(&key, 1 << 20).expect("the read hits");
        assert!(Arc::ptr_eq(&hit, &file), "a hit shares the cached allocation");
    }

    /// The review read carries the changed files' hunks, bounded and flagged:
    /// a review surface has no other read of them.
    ///
    /// Its own fleet and its own repository rather than `fixture_state`'s: what
    /// this pins is the hunk shape of a three-file diff, and the shared
    /// fixture's record is a tree of a different shape.
    #[tokio::test]
    async fn the_record_carries_the_changed_files_with_their_hunks() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let surface = fleet.surface();
        let repo = tempfile::tempdir().expect("a repository directory");
        fixture_repo(repo.path());
        let diff = forge_workspace::env::git_diff::scan(
            repo.path(),
            &std::collections::HashMap::new(),
            None,
        )
        .await;
        surface.store_work_snapshot(
            &seat,
            forge_workspace::work::WorkSnapshot {
                diff,
                cwd: repo.path().to_owned(),
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );
        let state = TransportState {
            surface,
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let (encoded, _) =
            encode_subject_timed(&state, &Subject::Session(seat), true).await.expect("encode");

        let files = encoded["diff"]["worktree"]["populated"]
            .as_array()
            .expect("the worktree layer is populated");
        let added = files.iter().find(|file| file["path"] == "added.txt").expect("added.txt");
        assert_eq!(added["status"], "added", "the status crosses: {encoded}");
        let lines = added["hunks"][0]["lines"].as_array().expect("hunks carry their lines");
        assert!(
            lines.iter().any(|line| line["kind"] == "added" && line["text"] == "added one"),
            "the hunk's own lines cross: {encoded}",
        );
        assert_eq!(encoded["diff"]["truncated"], false, "nothing was withheld");
        let ahead = encoded["diff"]["branch_ahead"]["populated"]
            .as_array()
            .expect("the branch layer is populated too");
        assert!(
            ahead.iter().any(|file| file["path"] == "branch.txt"),
            "and the branch's own commit is there: {encoded}",
        );
    }

    /// The record resolves each all-changes thread against the branch content
    /// the read scanned; the `diff` field itself ships only on review reads.
    ///
    /// The landing rides the read because a client has no working tree to
    /// re-scan.
    ///
    /// **A commit-scoped thread is placed here too, when the branch's
    /// content still carries it** - the all-changes view draws it beside
    /// the same code, and the recorded line is never the evidence: it
    /// counts in the commit's numbering. A thread the branch no longer
    /// carries answers outdated, and a cross-scope landing carries no
    /// `moved_from`, whose number belongs to the other scope.
    ///
    /// **A thread written against another base is refused the landing too**:
    /// its line numbers belong to a diff this record does not carry, and a
    /// placement would be a guess (the placement refuses exactly that).
    #[tokio::test]
    async fn the_record_carries_each_threads_landing() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let surface = fleet.surface();
        let repo = tempfile::tempdir().expect("a repository directory");
        fixture_repo(repo.path());
        let diff = forge_workspace::env::git_diff::scan(
            repo.path(),
            &std::collections::HashMap::new(),
            None,
        )
        .await;
        surface.store_work_snapshot(
            &seat,
            forge_workspace::work::WorkSnapshot {
                diff,
                cwd: repo.path().to_owned(),
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );
        let thread = |id: &str,
                      path: &str,
                      text: &str,
                      line: u32,
                      context: &[&str],
                      commit: Option<&str>,
                      base: &str|
         -> forge_primitives::review::ReviewThread {
            forge_primitives::review::ReviewThread {
                id: id.to_owned(),
                anchor: forge_primitives::review::ReviewAnchor {
                    path: path.to_owned(),
                    side: forge_primitives::review::ReviewSide::New,
                    line,
                    content_hash: forge_workspace::env::git_diff::resolver::anchor_hash(text),
                    context: context.iter().map(|held| (*held).to_owned()).collect(),
                    base_ref: base.to_owned(),
                },
                comments: vec![forge_primitives::review::ReviewComment {
                    author: forge_primitives::review::ReviewAuthor::User,
                    text: "c".to_owned(),
                    at: "2026-01-01T00:00:00Z".to_owned(),
                    review_id: None,
                }],
                status: forge_primitives::review::ReviewStatus::Open,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                updated_at: "2026-01-01T00:00:00Z".to_owned(),
                commit: commit.map(str::to_owned),
            }
        };
        for (id, text, line, context, commit, base) in [
            ("placed", "committed on the branch", 1, &[][..], None, "main"),
            ("gone", "a line the branch does not carry", 1, &[][..], None, "main"),
            (
                "scoped",
                "second line",
                2,
                &["committed on the branch", "third line"][..],
                Some("abc123"),
                "main",
            ),
            ("scoped-moved", "third line", 1, &["second line"][..], Some("abc123"), "main"),
            ("scoped-gone", "not on the branch at all", 1, &[][..], Some("abc123"), "main"),
            ("other-base", "committed on the branch", 1, &[][..], None, "HEAD"),
        ] {
            assert!(
                fleet.workspace().upsert_review_thread(
                    "proj",
                    "worktree-pr",
                    thread(id, "branch.txt", text, line, context, commit, base),
                ),
                "the {id} thread stores",
            );
        }
        let state = TransportState {
            surface,
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let (encoded, _) =
            encode_subject_timed(&state, &Subject::Session(seat), true).await.expect("encode");

        let threads =
            encoded["reviews"]["threads"]["value"].as_array().expect("the threads read answered");
        let of = |id: &str| threads.iter().find(|held| held["id"] == id).expect(id);
        assert_eq!(
            of("placed")["resolution"],
            serde_json::json!({"state": "placed", "line": 1, "moved_from": null}),
            "an anchored line still carrying its text lands where it was written: {encoded}",
        );
        assert_eq!(
            of("placed")["excerpt"],
            serde_json::json!(["committed on the branch", "second line", "third line"]),
            "the placed thread carries the hunk window around its line: {encoded}",
        );
        for excerptless in ["gone", "scoped", "scoped-moved", "scoped-gone", "other-base"] {
            assert!(
                of(excerptless).get("excerpt").is_none(),
                "the {excerptless} thread carries no excerpt: {encoded}",
            );
        }
        assert_eq!(
            of("gone")["resolution"],
            serde_json::json!({"state": "outdated", "reason": "gone"}),
            "code the branch no longer carries is outdated, in the resolver's own words",
        );
        assert_eq!(
            of("scoped")["resolution"],
            serde_json::json!({"state": "placed", "line": 2, "moved_from": null}),
            "a commit-scoped thread the branch still carries lands there, by content: {encoded}",
        );
        assert_eq!(
            of("scoped-moved")["resolution"],
            serde_json::json!({"state": "placed", "line": 3, "moved_from": null}),
            "and the recorded line is not named beside this scope's: it counts in the commit's",
        );
        assert_eq!(
            of("scoped-gone")["resolution"],
            serde_json::json!({"state": "outdated", "reason": "gone"}),
            "a commit-scoped thread the branch no longer carries is outdated there",
        );
        assert_eq!(
            of("other-base")["resolution"],
            serde_json::Value::Null,
            "nor has one numbered against another base, whose lines address other code here",
        );
    }

    /// A branch and its base sharing a wide file, so a change in its middle
    /// leaves the ends outside the branch-ahead diff's hunks.
    fn wide_repo(path: &Path) {
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_COMMON_DIR")
                .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00+00:00")
                .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00+00:00")
                .arg("-C")
                .arg(path)
                .args(args)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        let wide = |ten: &str| -> String {
            (1..=20)
                .map(|n| if n == 10 { format!("{ten}\n") } else { format!("wide {n}\n") })
                .collect()
        };
        std::fs::create_dir_all(path).expect("the fixture's directory");
        git(&["init", "-q"]);
        git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        git(&["config", "user.email", "fixture@example.test"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(path.join("wide.txt"), wide("wide ten")).expect("write wide.txt");
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        git(&["checkout", "-q", "-b", "worktree-pr"]);
        std::fs::write(path.join("wide.txt"), wide("wide ten changed")).expect("write wide.txt");
        git(&["add", "-A"]);
        git(&["commit", "-qm", "branch"]);
    }

    /// **A comment written on a revealed line lands in the whole file.**
    /// The line exists in the branch, but outside the branch-ahead diff's
    /// bounded hunk; the record holds the whole file for exactly that case,
    /// at the revision the anchor's side is numbered in. Text the file does
    /// not carry is still outdated.
    #[tokio::test]
    async fn the_record_places_a_thread_outside_the_hunks_in_the_whole_file() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let surface = fleet.surface();
        let repo = tempfile::tempdir().expect("a repository directory");
        wide_repo(repo.path());
        let diff = forge_workspace::env::git_diff::scan(
            repo.path(),
            &std::collections::HashMap::new(),
            None,
        )
        .await;
        surface.store_work_snapshot(
            &seat,
            forge_workspace::work::WorkSnapshot {
                diff,
                cwd: repo.path().to_owned(),
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );
        let thread = |id: &str, side, text: &str, context: &[&str], commit: Option<&str>| {
            forge_primitives::review::ReviewThread {
                id: id.to_owned(),
                anchor: forge_primitives::review::ReviewAnchor {
                    path: "wide.txt".to_owned(),
                    side,
                    line: 2,
                    content_hash: forge_workspace::env::git_diff::resolver::anchor_hash(text),
                    context: context.iter().map(|held| (*held).to_owned()).collect(),
                    base_ref: "main".to_owned(),
                },
                comments: vec![forge_primitives::review::ReviewComment {
                    author: forge_primitives::review::ReviewAuthor::User,
                    text: "c".to_owned(),
                    at: "2026-01-01T00:00:00Z".to_owned(),
                    review_id: None,
                }],
                status: forge_primitives::review::ReviewStatus::Open,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                updated_at: "2026-01-01T00:00:00Z".to_owned(),
                commit: commit.map(str::to_owned),
            }
        };
        for held in [
            thread("revealed-new", ReviewSide::New, "wide 2", &["wide 1", "wide 3"], None),
            thread("revealed-old", ReviewSide::Old, "wide 2", &["wide 1", "wide 3"], None),
            thread("revealed-gone", ReviewSide::New, "not in the file", &[], None),
            // The same path and side as an eligible read, but its line counts
            // in its own commit: it must not borrow that read.
            thread(
                "scoped-borrow",
                ReviewSide::New,
                "wide 2",
                &["wide 1", "wide 3"],
                Some("abc123"),
            ),
        ] {
            assert!(
                fleet.workspace().upsert_review_thread("proj", "worktree-pr", held),
                "the thread stores",
            );
        }
        let state = TransportState {
            surface,
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let encoded = encode_subject(&state, &Subject::Session(seat)).await.expect("encode");
        let threads =
            encoded["reviews"]["threads"]["value"].as_array().expect("the threads read answered");
        let of = |id: &str| threads.iter().find(|held| held["id"] == id).expect(id);
        assert_eq!(
            of("revealed-new")["resolution"],
            serde_json::json!({"state": "placed", "line": 2, "moved_from": null}),
            "a new-side line outside the hunks lands in the branch tip's file: {encoded}",
        );
        assert_eq!(
            of("revealed-old")["resolution"],
            serde_json::json!({"state": "placed", "line": 2, "moved_from": null}),
            "and an old-side one in the base's, whose numbering is its own: {encoded}",
        );
        assert_eq!(
            of("revealed-gone")["resolution"],
            serde_json::json!({"state": "outdated", "reason": "gone"}),
            "code the file does not carry is still outdated: {encoded}",
        );
        assert_eq!(
            of("scoped-borrow")["resolution"],
            serde_json::json!({"state": "outdated", "reason": "gone"}),
            "a commit-scoped thread never borrows the branch's read: {encoded}",
        );
        for whole_file in ["revealed-new", "revealed-old"] {
            assert!(
                of(whole_file).get("excerpt").is_none(),
                "the whole-file-placed {whole_file} thread carries no excerpt: the window is \
                 hunk-only: {encoded}",
            );
        }
    }

    /// **An ordinary read reuses its whole-file reads while the branch
    /// identity holds.** A worktree-only move patches the seat up to once a
    /// second; the branch tip and the merge-base cannot move on it, so a
    /// second encode spawns no git subprocess for a whole file already read
    /// for the same revision. A new branch commit moves the identity and
    /// reads afresh.
    #[tokio::test]
    async fn an_ordinary_read_reuses_whole_file_reads_until_the_branch_identity_changes() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let surface = fleet.surface();
        let repo = tempfile::tempdir().expect("a repository directory");
        wide_repo(repo.path());
        let diff = forge_workspace::env::git_diff::scan(
            repo.path(),
            &std::collections::HashMap::new(),
            None,
        )
        .await;
        surface.store_work_snapshot(
            &seat,
            forge_workspace::work::WorkSnapshot {
                diff,
                cwd: repo.path().to_owned(),
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );
        let thread = |id: &str, side| forge_primitives::review::ReviewThread {
            id: id.to_owned(),
            anchor: forge_primitives::review::ReviewAnchor {
                path: "wide.txt".to_owned(),
                side,
                line: 2,
                content_hash: forge_workspace::env::git_diff::resolver::anchor_hash("wide 2"),
                context: vec!["wide 1".to_owned(), "wide 3".to_owned()],
                base_ref: "main".to_owned(),
            },
            comments: Vec::new(),
            status: forge_primitives::review::ReviewStatus::Open,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            commit: None,
        };
        for held in
            [thread("revealed-new", ReviewSide::New), thread("revealed-old", ReviewSide::Old)]
        {
            assert!(
                fleet.workspace().upsert_review_thread("proj", "worktree-pr", held),
                "the thread stores",
            );
        }
        let state = TransportState {
            surface,
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        reset_content_scans();
        reset_whole_file_work();
        let first = encode_subject(&state, &Subject::Session(seat.clone()))
            .await
            .expect("the seat encodes");
        assert_eq!(content_scans(), 1, "the first ordinary read scans the branch layer once");
        assert_eq!(
            whole_file_work(),
            3,
            "the first encode resolves the merge-base once and reads both whole files",
        );
        let placed = serde_json::json!({"state": "placed", "line": 2, "moved_from": null});
        assert_eq!(landing(&first, "revealed-new"), placed, "the new-side anchor places: {first}");
        assert_eq!(landing(&first, "revealed-old"), placed, "the old-side anchor places: {first}");

        // A worktree-only move: the branch identity holds.
        std::fs::write(repo.path().join("wide.txt"), "working tree edit\n").expect("write");
        store_repo_scan(&state.surface, &seat, repo.path()).await;
        let again = encode_subject(&state, &Subject::Session(seat.clone()))
            .await
            .expect("the seat re-encodes");
        assert_eq!(content_scans(), 1, "a worktree-only move reuses the cached branch scan");
        assert_eq!(
            whole_file_work(),
            3,
            "and reuses the whole-file reads: no git subprocess ran for them",
        );
        assert_eq!(
            landing(&again, "revealed-new"),
            placed,
            "the cached whole file places the new-side anchor: {again}",
        );
        assert_eq!(
            landing(&again, "revealed-old"),
            placed,
            "the cached whole file places the old-side anchor: {again}",
        );

        // A new commit on the branch moves the branch identity, with the
        // branch's own line still outside the hunks.
        std::fs::write(repo.path().join("wide.txt"), wide_lines("wide ten changed again"))
            .expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "second"]);
        store_repo_scan(&state.surface, &seat, repo.path()).await;
        let third = encode_subject(&state, &Subject::Session(seat))
            .await
            .expect("the seat encodes after the commit");
        assert_eq!(content_scans(), 2, "a new branch commit re-scans the branch layer");
        assert_eq!(whole_file_work(), 6, "and whole-file resolution reads the branch tip afresh");
        assert_eq!(
            landing(&third, "revealed-new"),
            placed,
            "the fresh whole file places the new-side anchor: {third}",
        );
        assert_eq!(
            landing(&third, "revealed-old"),
            placed,
            "the fresh whole file places the old-side anchor: {third}",
        );
    }

    /// Run one git command in a fixture repository, with pinned dates.
    fn git_in(path: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00+00:00")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00+00:00")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// Init a fixture repository on `main` with `user`/`email`/no signing.
    fn init_repo(path: &Path) {
        std::fs::create_dir_all(path).expect("the fixture's directory");
        git_in(path, &["init", "-q"]);
        git_in(path, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git_in(path, &["config", "user.email", "fixture@example.test"]);
        git_in(path, &["config", "user.name", "Fixture"]);
        git_in(path, &["config", "commit.gpgsign", "false"]);
    }

    /// Twenty numbered lines, with `ten` at the tenth.
    fn wide_lines(ten: &str) -> String {
        (1..=20).map(|n| if n == 10 { format!("{ten}\n") } else { format!("wide {n}\n") }).collect()
    }

    /// Store `diff` as the seat's scan and encode the record.
    async fn encode_repo(
        fleet: &crate::testing::Fleet,
        seat: &SessionSlot,
        repo: &Path,
    ) -> serde_json::Value {
        let surface = fleet.surface();
        let diff =
            forge_workspace::env::git_diff::scan(repo, &std::collections::HashMap::new(), None)
                .await;
        surface.store_work_snapshot(
            seat,
            forge_workspace::work::WorkSnapshot {
                diff,
                cwd: repo.to_owned(),
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );
        let state = TransportState {
            surface,
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        encode_subject(&state, &Subject::Session(seat.clone())).await.expect("encode")
    }

    /// One thread anchored on `wide.txt` at `line`, on `side`.
    fn wide_thread(
        id: &str,
        side: ReviewSide,
        line: u32,
        text: &str,
        context: &[&str],
        commit: Option<&str>,
    ) -> ReviewThread {
        ReviewThread {
            id: id.to_owned(),
            anchor: ReviewAnchor {
                path: "wide.txt".to_owned(),
                side,
                line,
                content_hash: forge_workspace::env::git_diff::resolver::anchor_hash(text),
                context: context.iter().map(|held| (*held).to_owned()).collect(),
                base_ref: "main".to_owned(),
            },
            comments: vec![forge_primitives::review::ReviewComment {
                author: forge_primitives::review::ReviewAuthor::User,
                text: "c".to_owned(),
                at: "2026-01-01T00:00:00Z".to_owned(),
                review_id: None,
            }],
            status: forge_primitives::review::ReviewStatus::Open,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            commit: commit.map(str::to_owned),
        }
    }

    /// The landing of one thread in an encoded record.
    fn landing(encoded: &serde_json::Value, id: &str) -> serde_json::Value {
        let threads =
            encoded["reviews"]["threads"]["value"].as_array().expect("the threads read answered");
        threads.iter().find(|held| held["id"] == id).expect(id)["resolution"].clone()
    }

    /// **The old side is numbered at the merge-base, not at the base's
    /// current tip.** A base that has advanced since the branch forked shifts
    /// every line in its tip, so a revealed old-side comment read there would
    /// land one line off (or park Gone). A once-forked, then-advanced base is
    /// the ordinary shape of a long-lived branch.
    #[tokio::test]
    async fn the_record_reads_the_old_side_at_the_merge_base() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let repo = tempfile::tempdir().expect("a repository directory");
        init_repo(repo.path());
        std::fs::write(repo.path().join("wide.txt"), wide_lines("wide 10")).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "base"]);
        git_in(repo.path(), &["checkout", "-q", "-b", "worktree-pr"]);
        std::fs::write(repo.path().join("wide.txt"), wide_lines("wide 10 changed")).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "branch"]);
        // The base advances under the fork: a line inserted at the top shifts
        // every line number below it.
        git_in(repo.path(), &["checkout", "-q", "main"]);
        let advanced: String = std::iter::once("wide 0\n".to_owned())
            .chain((1..=20).map(|n| format!("wide {n}\n")))
            .collect();
        std::fs::write(repo.path().join("wide.txt"), advanced).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "advance"]);
        git_in(repo.path(), &["checkout", "-q", "worktree-pr"]);
        for held in [
            // The old side numbers at the merge-base.
            wide_thread("revealed-old", ReviewSide::Old, 2, "wide 2", &["wide 1", "wide 3"], None),
            // And the new side at the branch tip: the base's own numbering
            // shifted the same line, so a read there would place it one down.
            wide_thread(
                "revealed-new",
                ReviewSide::New,
                16,
                "wide 16",
                &["wide 15", "wide 17"],
                None,
            ),
        ] {
            assert!(
                fleet.workspace().upsert_review_thread("proj", "worktree-pr", held),
                "the thread stores",
            );
        }
        let encoded = encode_repo(&fleet, &seat, repo.path()).await;
        assert_eq!(
            landing(&encoded, "revealed-old"),
            serde_json::json!({"state": "placed", "line": 2, "moved_from": null}),
            "the merge-base's line 2 is the comment's own, though main's tip shifted it: {encoded}",
        );
        assert_eq!(
            landing(&encoded, "revealed-new"),
            serde_json::json!({"state": "placed", "line": 16, "moved_from": null}),
            "and the branch tip's line 16 is the new side's own: {encoded}",
        );
    }

    /// **The old side resolves against the base the diff was pinned to, not
    /// the ref's name.** The name can have moved to a commit the branch now
    /// contains - the base-only move - and the merge-base resolved at that
    /// name is a different commit from the one the diff was computed against.
    #[tokio::test]
    async fn the_old_side_reads_the_pinned_base_not_the_moved_name() {
        let repo = tempfile::tempdir().expect("a repository directory");
        init_repo(repo.path());
        std::fs::write(repo.path().join("wide.txt"), wide_lines("wide 10")).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "base"]);
        git_in(repo.path(), &["checkout", "-q", "-b", "worktree-pr"]);
        std::fs::write(repo.path().join("wide.txt"), wide_lines("wide 10 changed")).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "branch"]);
        let base = forge_workspace::env::git_diff::file::merge_base(repo.path(), "main")
            .await
            .expect("the fork point");
        // The base advances with a line inserted at the top, which shifts every
        // line number below it, and the branch then merges that advance: the
        // committed-to name IS the branch's history, while the pinned base the
        // diff was computed against is the fork.
        git_in(repo.path(), &["checkout", "-q", "main"]);
        let advanced: String = std::iter::once("wide 0\n".to_owned())
            .chain((1..=20).map(|n| format!("wide {n}\n")))
            .collect();
        std::fs::write(repo.path().join("wide.txt"), advanced).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "advance"]);
        let moved = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rev-parse", "main"])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            .expect("git rev-parse");
        git_in(repo.path(), &["checkout", "-q", "worktree-pr"]);
        git_in(repo.path(), &["merge", "-q", "--no-edit", "-X", "theirs", "main"]);

        let snapshot = forge_workspace::env::git_diff::scan(
            repo.path(),
            &std::collections::HashMap::new(),
            None,
        )
        .await;
        let branch =
            forge_workspace::env::git_diff::content::scan_branch(repo.path(), &snapshot, None)
                .await;
        let LayerState::Populated(branch) = branch else {
            panic!("the branch layer is populated");
        };
        let threads = vec![wide_thread(
            "revealed-old",
            ReviewSide::Old,
            2,
            "wide 2",
            &["wide 1", "wide 3"],
            None,
        )];
        let key = ("wide.txt".to_owned(), ReviewSide::Old);

        let pinned = whole_files_for(
            repo.path(),
            1 << 20,
            &threads,
            Some(&branch),
            Some("main"),
            Some(&base),
            None,
        )
        .await;
        assert!(pinned.contains_key(&key), "the pinned base places the anchor");
        assert!(
            pinned[&key].lines.iter().any(|line| line.as_str() == "wide 2"),
            "and the file it read is the merge-base's",
        );

        let by_name = whole_files_for(
            repo.path(),
            1 << 20,
            &threads,
            Some(&branch),
            Some("main"),
            Some(&moved),
            None,
        )
        .await;
        assert_eq!(
            by_name[&key].lines.get(1).map(String::as_str),
            Some("wide 1"),
            "the moved base reads a shifted line 2, which is the anchor's own proof it moved",
        );
    }

    /// **A line the hunks do not carry is answered by the whole file alone.**
    /// A repeated block inside a hunk offers a content-and-neighbours match
    /// for an outside line that reads the same; the bounded content must not
    /// place the comment there.
    #[tokio::test]
    async fn the_whole_file_wins_for_a_line_no_hunk_carries() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let repo = tempfile::tempdir().expect("a repository directory");
        init_repo(repo.path());
        let body = |target: &str| -> String {
            let mut lines: Vec<String> = (1..=30).map(|n| format!("filler {n}\n")).collect();
            lines[1] = "alpha\n".to_owned();
            lines[2] = "beta\n".to_owned();
            lines[3] = "gamma\n".to_owned();
            lines[17] = "alpha\n".to_owned();
            lines[18] = "beta\n".to_owned();
            lines[19] = "gamma\n".to_owned();
            lines[20] = format!("{target}\n");
            lines.concat()
        };
        std::fs::write(repo.path().join("wide.txt"), body("target")).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "base"]);
        git_in(repo.path(), &["checkout", "-q", "-b", "worktree-pr"]);
        std::fs::write(repo.path().join("wide.txt"), body("target changed")).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "branch"]);
        for held in [
            // Outside the hunk (which covers 18..=24), and its text plus
            // neighbours also match the repeated block inside it.
            wide_thread("outside", ReviewSide::New, 3, "beta", &["alpha", "gamma"], None),
            // And the hunk's own copy still places there.
            wide_thread("inside", ReviewSide::New, 19, "beta", &["alpha", "gamma"], None),
        ] {
            assert!(
                fleet.workspace().upsert_review_thread("proj", "worktree-pr", held),
                "the thread stores",
            );
        }
        let encoded = encode_repo(&fleet, &seat, repo.path()).await;
        assert_eq!(
            landing(&encoded, "outside"),
            serde_json::json!({"state": "placed", "line": 3, "moved_from": null}),
            "the outside line is its own, not the hunk's lookalike: {encoded}",
        );
        assert_eq!(
            landing(&encoded, "inside"),
            serde_json::json!({"state": "placed", "line": 19, "moved_from": null}),
            "a line the hunks carry still places in the hunks: {encoded}",
        );
    }

    /// **The old side's read follows the rename.** A file renamed with edits
    /// keeps its old content at the old path in the base tree; reading the
    /// new path there would park an old-side comment Gone though its line is
    /// untouched.
    #[tokio::test]
    async fn the_record_reads_a_renamed_files_old_side_at_its_old_path() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let repo = tempfile::tempdir().expect("a repository directory");
        init_repo(repo.path());
        std::fs::write(repo.path().join("wide.txt"), wide_lines("wide 10")).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "base"]);
        git_in(repo.path(), &["checkout", "-q", "-b", "worktree-pr"]);
        git_in(repo.path(), &["mv", "wide.txt", "renamed.txt"]);
        std::fs::write(repo.path().join("renamed.txt"), wide_lines("wide 10 changed"))
            .expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "rename"]);
        let mut held =
            wide_thread("revealed-old", ReviewSide::Old, 2, "wide 2", &["wide 1", "wide 3"], None);
        held.anchor.path = "renamed.txt".to_owned();
        assert!(fleet.workspace().upsert_review_thread("proj", "worktree-pr", held), "stores");
        let encoded = encode_repo(&fleet, &seat, repo.path()).await;
        assert_eq!(
            landing(&encoded, "revealed-old"),
            serde_json::json!({"state": "placed", "line": 2, "moved_from": null}),
            "the old side lives at the old path, unchanged: {encoded}",
        );
    }

    /// **The whole-file reads are bounded per record.** Ten comments outside
    /// their hunks ask for ten files; the encode reads eight and leaves the
    /// rest to the bounded content, so a heavily commented branch cannot cost
    /// an unbounded pile of git subprocesses on every seat read.
    #[tokio::test]
    async fn the_whole_file_reads_are_bounded_per_record() {
        let repo = tempfile::tempdir().expect("a repository directory");
        init_repo(repo.path());
        let mut files = Vec::new();
        let mut threads = Vec::new();
        for n in 0..10 {
            let path = format!("f{n}.txt");
            std::fs::write(repo.path().join(&path), "one\ntwo\nthree\n").expect("write");
            files.push(FileContent {
                path: path.clone(),
                old_path: None,
                status: forge_workspace::env::git_diff::hunks::FileStatus::Modified,
                binary: false,
                submodule: false,
                truncated: false,
                hunks: vec![forge_workspace::env::git_diff::hunks::Hunk {
                    old_start: 3,
                    old_count: 1,
                    new_start: 3,
                    new_count: 1,
                    lines: vec![forge_workspace::env::git_diff::hunks::DiffLine {
                        kind: forge_workspace::env::git_diff::hunks::DiffLineKind::Context,
                        text: "three".to_owned(),
                        old_line: Some(3),
                        new_line: Some(3),
                    }],
                }],
            });
            threads.push(ReviewThread {
                id: format!("t{n}"),
                anchor: ReviewAnchor {
                    path,
                    side: ReviewSide::New,
                    line: 2,
                    content_hash: forge_workspace::env::git_diff::resolver::anchor_hash("two"),
                    context: vec!["one".to_owned(), "three".to_owned()],
                    base_ref: "main".to_owned(),
                },
                comments: Vec::new(),
                status: forge_primitives::review::ReviewStatus::Open,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                updated_at: "2026-01-01T00:00:00Z".to_owned(),
                commit: None,
            });
        }
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "base"]);
        let whole = whole_files_for(
            repo.path(),
            10 * 1024 * 1024,
            &threads,
            Some(&files),
            Some("main"),
            Some("main"),
            None,
        )
        .await;
        assert_eq!(whole.len(), 8, "the encode stops at its eight-file bound");
        assert!(
            !whole.contains_key(&("f9.txt".to_owned(), ReviewSide::New)),
            "and the threads past it keep the bounded content's answer",
        );
    }

    /// **An over-budget whole-file read is still answered to the encode that
    /// took it.** The cache does not retain it, but the record's own
    /// `WholeFiles` keeps the file the anchor was placed against.
    #[tokio::test]
    async fn an_over_budget_whole_file_read_still_answers_its_own_encode() {
        let repo = tempfile::tempdir().expect("a repository directory");
        init_repo(repo.path());
        let line = "x".repeat(1024);
        let contents = format!("{line}\n").repeat(600);
        std::fs::write(repo.path().join("big.txt"), &contents).expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "base"]);
        let files = vec![FileContent {
            path: "big.txt".to_owned(),
            old_path: None,
            status: forge_workspace::env::git_diff::hunks::FileStatus::Modified,
            binary: false,
            submodule: false,
            truncated: false,
            hunks: vec![forge_workspace::env::git_diff::hunks::Hunk {
                old_start: 1,
                old_count: 1,
                new_start: 1,
                new_count: 1,
                lines: vec![forge_workspace::env::git_diff::hunks::DiffLine {
                    kind: forge_workspace::env::git_diff::hunks::DiffLineKind::Context,
                    text: line.clone(),
                    old_line: Some(1),
                    new_line: Some(1),
                }],
            }],
        }];
        let thread = ReviewThread {
            id: "big".to_owned(),
            anchor: ReviewAnchor {
                path: "big.txt".to_owned(),
                side: ReviewSide::New,
                line: 500,
                content_hash: forge_workspace::env::git_diff::resolver::anchor_hash(&line),
                context: vec![line.clone(), line.clone()],
                base_ref: "main".to_owned(),
            },
            comments: Vec::new(),
            status: forge_primitives::review::ReviewStatus::Open,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            commit: None,
        };
        let entry = BranchScanEntry {
            key: BranchScanKey::of(&scan_snapshot(repo.path(), BranchLayerKey::Clean), None),
            layer: Arc::new(LayerState::Clean),
            whole: std::sync::Mutex::new(WholeFileCache::default()),
        };
        reset_whole_file_work();
        let whole = whole_files_for(
            repo.path(),
            10 * 1024 * 1024,
            &[thread],
            Some(&files),
            Some("main"),
            Some("main"),
            Some(&entry),
        )
        .await;
        let key = ("big.txt".to_owned(), ReviewSide::New);
        assert!(whole.contains_key(&key), "the encode still gets the freshly read file");
        assert_eq!(whole[&key].lines.len(), 600, "all of it, past the cache budget");
        assert_eq!(whole_file_work(), 1, "one whole-file read ran");
        let cache = entry.whole.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(cache.reads.is_empty(), "but the over-budget read is not cached");
        assert_eq!(cache.bytes, 0, "and holds no cached bytes");
    }

    /// **A failed whole-file attempt is not remembered across encodes**: a
    /// read or merge-base that fails is retried on the next encode instead
    /// of being served as a miss until the branch identity moves.
    #[tokio::test]
    async fn a_failed_whole_file_attempt_is_not_cached_and_retries() {
        let repo = tempfile::tempdir().expect("a repository directory");
        init_repo(repo.path());
        std::fs::write(repo.path().join("present.txt"), "one\ntwo\nthree\n").expect("write");
        git_in(repo.path(), &["add", "-A"]);
        git_in(repo.path(), &["commit", "-qm", "base"]);
        let files = vec![FileContent {
            path: "missing.txt".to_owned(),
            old_path: None,
            status: forge_workspace::env::git_diff::hunks::FileStatus::Modified,
            binary: false,
            submodule: false,
            truncated: false,
            hunks: vec![forge_workspace::env::git_diff::hunks::Hunk {
                old_start: 3,
                old_count: 1,
                new_start: 3,
                new_count: 1,
                lines: vec![forge_workspace::env::git_diff::hunks::DiffLine {
                    kind: forge_workspace::env::git_diff::hunks::DiffLineKind::Context,
                    text: "three".to_owned(),
                    old_line: Some(3),
                    new_line: Some(3),
                }],
            }],
        }];
        let thread = |side| ReviewThread {
            id: "failed".to_owned(),
            anchor: ReviewAnchor {
                path: "missing.txt".to_owned(),
                side,
                line: 2,
                content_hash: forge_workspace::env::git_diff::resolver::anchor_hash("two"),
                context: vec!["one".to_owned(), "three".to_owned()],
                base_ref: "main".to_owned(),
            },
            comments: Vec::new(),
            status: forge_primitives::review::ReviewStatus::Open,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            commit: None,
        };
        let entry = BranchScanEntry {
            key: BranchScanKey::of(&scan_snapshot(repo.path(), BranchLayerKey::Clean), None),
            layer: Arc::new(LayerState::Clean),
            whole: std::sync::Mutex::new(WholeFileCache::default()),
        };

        reset_whole_file_work();
        let first = whole_files_for(
            repo.path(),
            1 << 20,
            &[thread(ReviewSide::New)],
            Some(&files),
            Some("main"),
            Some("main"),
            Some(&entry),
        )
        .await;
        assert!(first.is_empty(), "the missing file leaves the anchor unread");
        assert_eq!(whole_file_work(), 1, "one read was attempted");
        {
            let cache = entry.whole.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(cache.reads.is_empty(), "the failed read is not remembered");
        }
        let second = whole_files_for(
            repo.path(),
            1 << 20,
            &[thread(ReviewSide::New)],
            Some(&files),
            Some("main"),
            Some("main"),
            Some(&entry),
        )
        .await;
        assert!(second.is_empty(), "the retry still finds no file");
        assert_eq!(whole_file_work(), 2, "the next encode retries the failed read");

        reset_whole_file_work();
        let third = whole_files_for(
            repo.path(),
            1 << 20,
            &[thread(ReviewSide::Old)],
            Some(&files),
            Some("main"),
            Some("no-such-ref"),
            Some(&entry),
        )
        .await;
        assert!(third.is_empty(), "an unresolvable base leaves the anchor unread");
        assert_eq!(whole_file_work(), 1, "one merge-base resolve was attempted");
        {
            let cache = entry.whole.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(cache.merge_bases.is_empty(), "the failed merge-base is not remembered");
        }
        let fourth = whole_files_for(
            repo.path(),
            1 << 20,
            &[thread(ReviewSide::Old)],
            Some(&files),
            Some("main"),
            Some("no-such-ref"),
            Some(&entry),
        )
        .await;
        assert!(fourth.is_empty(), "the retry still finds no base");
        assert_eq!(whole_file_work(), 2, "the next encode retries the merge-base resolve");
    }

    /// A read cut before the anchored line cannot answer: the record carries
    /// no landing rather than calling the code gone.
    #[test]
    fn a_read_cut_before_the_anchor_answers_no_landing() {
        let anchor = ReviewAnchor {
            path: "wide.txt".to_owned(),
            side: ReviewSide::New,
            line: 5,
            content_hash: forge_workspace::env::git_diff::resolver::anchor_hash("wide 5"),
            context: Vec::new(),
            base_ref: "main".to_owned(),
        };
        let cut = WholeFiles::from([(
            ("wide.txt".to_owned(), ReviewSide::New),
            Arc::new(WholeFile { lines: vec!["wide 1".to_owned()], truncated: true }),
        )]);
        assert!(
            resolution_wire(&anchor, &[], true, Some(&cut)).is_none(),
            "a line past the cut is unresolved, not gone",
        );
        let whole = WholeFiles::from([(
            ("wide.txt".to_owned(), ReviewSide::New),
            Arc::new(WholeFile { lines: vec!["wide 1".to_owned()], truncated: false }),
        )]);
        assert!(
            matches!(
                resolution_wire(&anchor, &[], true, Some(&whole)),
                Some(ThreadResolutionWire::Outdated { reason: OutdatedReasonWire::Gone })
            ),
            "a complete read that does not carry the line is gone",
        );
    }

    /// A commit-scoped thread must not borrow the branch's whole-file read:
    /// its line counts in its own commit's numbering.
    #[test]
    fn a_commit_scoped_thread_does_not_borrow_the_branch_read() {
        let anchor = wide_thread("commit", ReviewSide::New, 2, "wide 2", &["wide 1"], None).anchor;
        let whole = WholeFiles::from([(
            ("wide.txt".to_owned(), ReviewSide::New),
            Arc::new(WholeFile {
                lines: vec!["wide 1".to_owned(), "wide 2".to_owned()],
                truncated: false,
            }),
        )]);
        assert!(
            matches!(
                resolution_wire(&anchor, &[], false, None),
                Some(ThreadResolutionWire::Outdated { reason: OutdatedReasonWire::Gone })
            ),
            "with no read of its own, the commit's thread is not placed by the branch's",
        );
        assert!(
            matches!(
                resolution_wire(&anchor, &[], false, Some(&whole)),
                Some(ThreadResolutionWire::Placed { line: 2, .. })
            ),
            "and the same anchor would have been placed had it been eligible",
        );
    }

    /// A POPULATED PR row, from a seeded scan rather than from `gh`.
    ///
    /// The key's presence is not enough on its own: a regression that answers
    /// no PR - a wrong directory handed to the read, say - keeps the key and
    /// passes that. This drives the values a client draws.
    #[tokio::test]
    async fn the_pr_row_carries_the_scans_pr_and_its_closing_issues() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let surface = fleet.surface();
        let cwd = surface.roster().cwd_for(&seat).expect("the seat has a directory");
        surface.store_work_snapshot(
            &seat,
            forge_workspace::work::WorkSnapshot {
                diff: scanned(),
                cwd: std::path::PathBuf::from(&cwd),
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );
        let work = Arc::new(WorkCache::new());
        let state = TransportState {
            surface,
            work,
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Session(seat)).await.expect("encode");

        assert_eq!(encoded["pr"]["number"], 1249, "the open PR crosses with its number: {encoded}");
        assert_eq!(encoded["closes"][0]["number"], 1215, "and the issues it closes: {encoded}");
        assert_eq!(
            encoded["work"]["branch"], "worktree-pr",
            "and the branch comes from the SAME scan as the PR, so the two cannot disagree: \
             {encoded}"
        );
        assert_eq!(encoded["work"]["changed"], 3, "with the count that scan took: {encoded}");
    }

    /// The pushed row and the record's own fields are one answer.
    ///
    /// Both are the seat's store read the same way, so a client that applies
    /// the update lands on exactly what a client that read the record holds -
    /// a second derivation is the only way the two could ever disagree.
    #[tokio::test]
    async fn the_pushed_row_is_the_records_own_fields() {
        // Its OWN fleet rather than `fixture_state`'s: what this pins is a
        // snapshot built by `scanned()`, not the fixture's own tree.
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let seat = fixture_seat();
        let surface = fleet.surface();
        let cwd = surface.roster().cwd_for(&seat).expect("the seat has a directory");
        surface.store_work_snapshot(
            &seat,
            forge_workspace::work::WorkSnapshot {
                diff: scanned(),
                cwd: std::path::PathBuf::from(&cwd),
                read_at: std::time::Instant::now(),
                base: None,
                base_at: None,
                base_error: None,
            },
        );
        let state = TransportState {
            surface,
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded =
            encode_subject(&state, &Subject::Session(seat.clone())).await.expect("encode");
        let held = state.surface.work(&seat, std::path::Path::new(&cwd), false).await;
        let pushed = forge_workspace::work::work_from_scan(&held.diff, &held.cwd);

        assert_eq!(
            encoded["work"],
            serde_json::to_value(&pushed).expect("encode"),
            "the row the seat pushes is the row its record answers",
        );
        assert_eq!(
            encoded["pr"],
            serde_json::to_value(&held.diff.pr).expect("encode"),
            "and so is the PR beside it",
        );
        assert_eq!(
            encoded["closes"],
            serde_json::to_value(&held.diff.closes).expect("encode"),
            "and the issues it closes",
        );
        assert_eq!(
            encoded["git"],
            serde_json::to_value(forge_workspace::work::git_work_view(&held.diff, None, None))
                .expect("encode"),
            "and the tree behind the row's depth",
        );
    }

    /// A scan as a view's inspector reads it: one branch, one worktree
    /// layer, one chain ahead, one PR and one closing issue. Both depth
    /// layers are populated so the record-vs-constructor guard covers both
    /// axes - a derivation omitting either reddens.
    fn scanned() -> GitDiffSnapshot {
        use forge_primitives::git::{GitBranch, GitCommit, GitIssueRef, GitPrInfo};
        use forge_primitives::git_diff::{GitBranchAhead, GitDiffStats, LayerState, RepoGate};
        GitDiffSnapshot {
            branch: GitBranch::Named("worktree-pr".to_owned()),
            pushed_sha: Some("abc123".to_owned()),
            pr_fetched_at: None,
            default_branch: Some("main".to_owned()),
            repo_gate: RepoGate::InRepo,
            worktree: LayerState::Populated(GitDiffStats {
                files: Vec::new(),
                total_files: 3,
                total_added: 9,
                total_removed: 2,
            }),
            branch_ahead: LayerState::Populated(GitBranchAhead {
                commit_count: 1,
                stats: GitDiffStats {
                    files: Vec::new(),
                    total_files: 0,
                    total_added: 0,
                    total_removed: 0,
                },
                commits: vec![GitCommit {
                    sha: "a1b2c3d".to_owned(),
                    subject: "the branch's own commit".to_owned(),
                    stats: GitDiffStats::default(),
                    time: 1_766_000_000,
                }],
            }),
            pr: Some(GitPrInfo {
                number: 1249,
                url: "https://example.test/pull/1249".to_owned(),
                draft: false,
            }),
            closes: vec![GitIssueRef {
                number: 1215,
                url: "https://example.test/issues/1215".to_owned(),
            }],
        }
    }

    /// The token/cost report, on the `usage` subject.
    /// Nothing carried it: the pool is scanned off-thread by the server,
    /// and a client had no way to ask for the same numbers.
    ///
    /// Its own fleet rather than `fixture_state`'s, whose transcript pool the
    /// usage scan reads for a whole record: what this pins is a pool of one
    /// transcript.
    #[tokio::test]
    async fn a_usage_subscription_is_answered_with_the_pools_report() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        // A stamp in the past on purpose: a record stamped "now" flips which
        // rolling windows hold it at midnight, so the assertion below would be
        // a coin toss once a day.
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &[r#"{"type":"assistant","timestamp":"2025-01-02T03:04:05.000Z","message":{"id":"m-usage","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"counted"}],"usage":{"input_tokens":7,"output_tokens":11}}}"#],
            )
            .expect("the transcript seeds");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Usage).await.expect("encode");

        assert_eq!(
            encoded["lifetime"]["total"]["input"], 7,
            "the pool's own count crosses, so the read is the scanner's: {encoded}"
        );
        assert_eq!(
            encoded["today"]["total"]["input"], 0,
            "and a record from a past day is in no rolling window: {encoded}"
        );
        assert!(
            encoded.get("pricing_available").is_some(),
            "and the flag that blanks costs rather than reading a misleading zero: {encoded}"
        );
    }

    /// **The served page caps an oversized `tool_use_result` (#2374), and
    /// only there.** The held copy keeps the record whole - the transcript
    /// and the visible block are untouched - while the page replaces it
    /// with an `omitted` marker; a record under the cap crosses as it is.
    #[tokio::test]
    async fn the_served_page_caps_an_oversized_tool_record() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let huge = "x".repeat(100_000);
        let frame = |uuid: &str, record: Value| -> Message {
            serde_json::from_value(serde_json::json!({
                "type": "user",
                "uuid": uuid,
                "message": {"role": "user", "content": "the call"},
                "tool_use_result": record,
                "session_id": "s",
            }))
            .expect("a user frame")
        };
        let big = frame("b1", serde_json::json!({"payload": huge}));
        let small = frame("s1", serde_json::json!({"answers": {"q": "a"}}));
        state.conversations.insert(
            &fixture_seat(),
            crate::transport::conversation::Conversation::new(
                vec![big.clone(), small.clone()],
                0,
                0,
            ),
        );

        let (value, _) = encode_subject_timed(&state, &Subject::Session(fixture_seat()), false)
            .await
            .expect("the seat encodes");
        let turns = value["conversation"]["turns"].as_array().expect("the page carries turns");
        let frame = |uuid: &str| -> &Value {
            turns
                .iter()
                .flat_map(|turn| turn["messages"].as_array().into_iter().flatten())
                .find(|frame| frame["uuid"] == uuid)
                .unwrap_or_else(|| panic!("the page carries the frame {uuid}"))
        };
        let capped = &frame("b1")["tool_use_result"];
        assert_eq!(capped["omitted"], true, "the big record is marked: {capped}");
        assert!(
            capped["bytes"].as_u64().is_some_and(|bytes| bytes > 100_000),
            "and says how much it weighed: {capped}",
        );
        assert_eq!(
            frame("s1")["tool_use_result"],
            serde_json::json!({"answers": {"q": "a"}}),
            "a record under the cap crosses as it is",
        );

        // The page is bounded by the cap rather than by the record.
        let conversation = serde_json::to_vec(&value["conversation"]).expect("serialises");
        assert!(
            conversation.len() < 30_000,
            "the served conversation is bounded: {} bytes",
            conversation.len(),
        );

        // **And the held copy still carries it whole**: the cap is the
        // page's, not the transcript's.
        let held = state.conversations.get(&fixture_seat()).expect("the seat is held");
        let kept = held.lock().messages()[0].clone();
        let Message::User { tool_use_result, .. } = kept else {
            panic!("the held frame is the user frame it was seeded with");
        };
        assert_eq!(
            tool_use_result.expect("the held copy keeps its record")["payload"]
                .as_str()
                .map(str::len),
            Some(100_000),
            "the held copy is untouched by the page's cap",
        );
    }

    /// **The cap keeps what a client draws before it drops the record**
    /// (#2374). A Write update carries the whole file in
    /// `content`/`originalFile`, which nothing draws; keeping the patch and
    /// the outside-edit mark leaves the row intact under the cap.
    #[test]
    fn an_oversized_record_keeps_the_keys_a_client_draws() {
        let patch = serde_json::json!([
            {"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1, "lines": ["-one", "+two"]}
        ]);
        let mut record = serde_json::json!({
            "content": "x".repeat(100_000),
            "originalFile": "x".repeat(100_000),
            "structuredPatch": patch,
            "userModified": true,
        });
        let report = cap_tool_record(&mut record, 64 * 1024).expect("the record is over the cap");
        assert_eq!(
            report.kept, "structuredPatch,userModified",
            "the drawn keys fit, so the record was reduced to them",
        );
        assert_eq!(record["structuredPatch"], patch, "the drawn patch survives the cap: {record}");
        assert_eq!(record["userModified"], true, "and the outside-edit mark with it: {record}");
        assert!(record.get("content").is_none(), "the unread whole file is dropped: {record}");
        assert!(record.get("omitted").is_none(), "nothing was omitted: {record}");
    }

    /// The reduction keeps a question's drawn keys too: `answers` and
    /// `annotations` survive an over-cap record, so the card still draws what
    /// was picked and typed (#2374).
    #[test]
    fn an_oversized_question_record_keeps_its_answers() {
        let mut record = serde_json::json!({
            "answers": {"Which one?": "the second"},
            "annotations": {"Which one?": {"notes": "because"}},
            "debug": "x".repeat(100_000),
        });
        cap_tool_record(&mut record, 64 * 1024);
        assert_eq!(
            record["answers"]["Which one?"], "the second",
            "the picked answer survives the cap: {record}",
        );
        assert_eq!(
            record["annotations"]["Which one?"]["notes"], "because",
            "and the typed note with it: {record}",
        );
        assert!(record.get("omitted").is_none(), "nothing was omitted: {record}");
    }

    /// **A question whose notes are what pushed it over keeps its answer**
    /// (#2374): the drawn keys do not fit together, so the reduction keeps
    /// `answers` alone and the live and transcript pages draw the same card.
    #[test]
    fn a_question_over_the_cap_keeps_its_answer_and_drops_the_notes() {
        let mut record = serde_json::json!({
            "answers": {"Which one?": "the second"},
            "annotations": {"Which one?": {"notes": "x".repeat(100_000)}},
        });
        let report = cap_tool_record(&mut record, 64 * 1024).expect("the record is over the cap");
        assert_eq!(
            record["answers"]["Which one?"], "the second",
            "the answer survives the cap: {record}",
        );
        assert!(record.get("annotations").is_none(), "the notes are dropped: {record}");
        assert_eq!(report.kept, "answers", "and the log says what was kept");
    }

    /// **A capped record is logged against the call it capped** (#2374): the
    /// seat, the call's id, the record's own size, the cap and what survived,
    /// so "where did this payload go" is answered by one line. Both entry
    /// points are pinned, and a record under the cap logs nothing.
    #[test]
    fn a_capped_record_is_logged_with_its_seat_call_and_size() {
        use crate::test_support::logged;

        let seat = fixture_seat();
        let record = serde_json::json!({
            "structuredPatch": [
                {"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
                 "lines": ["-one", format!("+{}", "x".repeat(100_000))]}
            ],
            "userModified": true,
        });
        let bytes = serde_json::to_string(&record).expect("serialises").len();
        let mut turns = vec![TurnWire {
            key: None,
            messages: vec![serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_edit", "content": "ok"}
                ]},
                "tool_use_result": record.clone(),
            })],
        }];
        let events = logged(|| cap_tool_records(&mut turns, 64 * 1024, &seat));
        assert!(
            events.iter().any(|(level, fields)| {
                *level == tracing::Level::DEBUG
                    && fields.contains(r#"event_name="tool_record_capped""#)
                    && fields.contains(&format!("slot={}", seat.display()))
                    && fields.contains(r#"tool_use_id="toolu_edit""#)
                    && fields.contains(&format!("bytes={bytes}"))
                    && fields.contains("cap=65536")
                    && fields.contains(r#"disposition="omitted""#)
            }),
            "the page's cap is recorded against the call it capped: {events:?}",
        );

        // The live path has its own call site, so dropping one and keeping the
        // other must not read green.
        let live = |record: &Value| -> Message {
            serde_json::from_value(serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_live", "content": "ok"}
                ]},
                "session_id": "s1",
                "tool_use_result": record.clone(),
            }))
            .expect("the frame decodes")
        };
        let mut msg = live(&record);
        let events = logged(|| cap_message_record(&mut msg, 64 * 1024, &seat));
        assert!(
            events.iter().any(|(level, fields)| {
                *level == tracing::Level::DEBUG
                    && fields.contains(r#"event_name="tool_record_capped""#)
                    && fields.contains(r#"tool_use_id="toolu_live""#)
            }),
            "the live path records its own cap: {events:?}",
        );

        let mut under = live(&serde_json::json!({"payload": "x"}));
        let events = logged(|| cap_message_record(&mut under, 64 * 1024, &seat));
        assert!(
            events.is_empty(),
            "a record under the cap says nothing, and so logs nothing: {events:?}",
        );
    }

    /// **A record exactly at the cap crosses whole**: the bound is `<=`, so a
    /// page does not mark a record it fully carries (#2374).
    #[test]
    fn a_record_at_the_cap_is_not_capped() {
        let record = serde_json::json!({"payload": "x".repeat(100_000)});
        let exact = serde_json::to_string(&record).expect("serialises").len();
        let mut at = record.clone();
        assert!(
            cap_tool_record(&mut at, exact).is_none(),
            "a record at the cap is served as it is, and nothing is logged",
        );
        assert_eq!(at, record, "a record at the cap is served as it is");
        let mut over = record.clone();
        let report = cap_tool_record(&mut over, exact - 1).expect("one byte over is capped");
        assert_eq!(report.kept, "", "nothing drawable fits, so the marker replaced it");
        assert_eq!(report.bytes, exact, "the log line carries the record's own size");
        assert_eq!(over["omitted"], true, "one byte over and it is marked: {over}");
    }

    /// When even the drawn keys are over the cap the record becomes the
    /// marker, and `userModified` rides it so the row still says the file
    /// changed outside the edit (#2374).
    #[test]
    fn a_record_over_the_cap_after_reduction_is_the_marker() {
        let mut record = serde_json::json!({
            "structuredPatch": [{"lines": ["x".repeat(100_000)]}],
            "userModified": true,
        });
        cap_tool_record(&mut record, 64 * 1024);
        assert_eq!(record["omitted"], true, "the record is the marker: {record}");
        assert_eq!(record["userModified"], true, "and keeps the outside-edit mark: {record}");
        assert!(
            record["bytes"].as_u64().is_some_and(|bytes| bytes > 100_000),
            "and says how much it weighed: {record}",
        );
    }

    /// **The open path carries its own numbers (#2374).** A session encode is
    /// where a client's switch waits on this half, so the slices of that wait
    /// - the page's cut and the record's encode - ride back with the value;
    /// with the client's own marks, a slow switch is then placed from the
    /// artefacts rather than guessed at.
    #[tokio::test]
    async fn the_open_path_carries_its_own_timings() {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = fixture_state(root.path()).await;

        let (_, timings) = encode_subject_timed(&state, &Subject::Session(fixture_seat()), false)
            .await
            .expect("the seat encodes");

        assert!(timings.page_ms > 0.0, "the page's cut is work on the path: {timings:?}");
        assert!(timings.encode_ms > 0.0, "the record's encode is work on the path: {timings:?}");
        assert_eq!(timings.seed_ms, 0.0, "a HELD copy pays no transcript read: {timings:?}");
        // **An ordinary read neither refreshes the base nor re-scans for one.**
        // Both slices are on the path and both are empty here; a read that
        // reached the network or re-scanned would say so in them.
        assert!(
            timings.base_ms < 1.0,
            "no child runs for an ordinary read's base (a git call costs whole ms): {timings:?}",
        );
        assert!(timings.rescan_ms < 1.0, "and nothing re-scans the tree for one: {timings:?}");
    }

    /// The other half: a seat the transport holds nothing for pays the
    /// transcript read, and the number says so.
    ///
    /// **A transcript big enough that the read dominates its own call**, so
    /// the assertion below has teeth: the seed is a whole file's read and the
    /// rest of `conversation_for` is a lookup and an ask, and the two must
    /// not overlap - a total that swallowed the read is short by the whole
    /// read on exactly the slow cold open the line exists to explain.
    #[tokio::test]
    async fn a_cold_seats_seed_is_timed_outside_the_conversation_total() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let rows: Vec<String> = (0..3_000).map(a_turns_rows).collect();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", &rows)
            .expect("the transcript seeds");
        // An empty transport over that fleet: the seed path is what a seat
        // nobody holds takes.
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let (_, timings) = encode_subject_timed(&state, &Subject::Session(fixture_seat()), false)
            .await
            .expect("the seat encodes");

        assert!(
            timings.seed_ms > 0.0,
            "the transcript read a cold seat takes is timed: {timings:?}"
        );
        assert!(
            timings.conversation_ms < timings.seed_ms,
            "the conversation total EXCLUDES the seed, so a read that took real time must \
             dominate the lookup around it - the two overlapping is the bug this pins: {timings:?}"
        );
    }

    /// The Extensions read crosses with the inventory, the PATH checks and
    /// the run, and the inventory half is **the same shape the live frames
    /// carry** - a client that took either would be drawing the same bytes
    /// (rule 25).
    #[tokio::test]
    async fn an_extensions_subscription_is_answered_with_the_inventory() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("fleet");
        let mut components = forge_primitives::plugins::PluginComponents {
            plugin: "demo@probe-market".to_owned(),
            marketplace: "probe-market".to_owned(),
            installed: true,
            enabled: true,
            version: Some("1.0.0".to_owned()),
            available_version: Some("1.1.0".to_owned()),
            skills: vec!["one".to_owned()],
            ..forge_primitives::plugins::PluginComponents::default()
        };
        components.lsp_servers.insert("absent-server".to_owned(), "not-a-binary-xyz".to_owned());
        let snapshot = forge_primitives::plugins::PluginsInventorySnapshot {
            components: vec![components],
            ..forge_primitives::plugins::PluginsInventorySnapshot::default()
        };
        let pinned = snapshot.clone();
        fleet.workspace().set_plugin_scan_for_test(move || Some(pinned.clone()));
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Extensions).await.expect("encode");

        assert_eq!(
            encoded["snapshot"]["components"][0]["plugin"], "demo@probe-market",
            "the inventory crosses: {encoded}"
        );
        assert_eq!(
            encoded["snapshot"]["components"][0]["available_version"], "1.1.0",
            "with the version the marketplace reports"
        );
        assert_eq!(
            encoded["snapshot"],
            serde_json::to_value(&snapshot).expect("value"),
            "the snapshot half is byte-for-byte the object the Plugins frames embed"
        );
        assert_eq!(
            encoded["lsp"][0]["server"], "absent-server",
            "the PATH check crosses beside it"
        );
        assert_eq!(
            encoded["lsp"][0]["on_path"], false,
            "and reflects this machine rather than guessing"
        );
        assert!(encoded["update_run"].is_null(), "no run has happened this process");

        // The read's own type accepts its own bytes back.
        let wire: ExtensionsWire = serde_json::from_value(encoded).expect("round trip");
        assert_eq!(wire.snapshot.expect("snapshot").components.len(), 1);
        assert_eq!(wire.lsp.len(), 1);
    }

    /// What one fixture pins, and what it only appears to.
    ///
    /// The byte-compare above makes a renamed field fail, and it is silent
    /// about how much it is covering. A key the fixture carries as `null`
    /// pins the key's existence and nothing behind it; an ARRAY it carries
    /// empty pins nothing about the element shape at all, so a field renamed
    /// inside one is invisible to every pin in the tree. `projects[]/tasks[]`
    /// and `projects[]/crons[]` are on that list: named on every run and not
    /// yet seeded, which is #1367.
    ///
    /// Counted rather than listed, and printed on every run: the number is
    /// what says whether the fixture is the instrument it is taken for.
    #[derive(Default)]
    struct Coverage {
        keys: usize,
        nulls: BTreeSet<String>,
        empty_arrays: BTreeSet<String>,
    }

    fn coverage(value: &Value, path: &str, out: &mut Coverage) {
        match value {
            Value::Object(fields) => {
                for (key, held) in fields {
                    out.keys += 1;
                    let here = format!("{path}/{key}");
                    if held.is_null() {
                        out.nulls.insert(here.clone());
                    }
                    coverage(held, &here, out);
                }
            }
            Value::Array(items) => {
                if items.is_empty() {
                    out.empty_arrays.insert(format!("{path}[]"));
                }
                for item in items {
                    coverage(item, &format!("{path}[]"), out);
                }
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn every_subject_round_trips_through_its_fixture() {
        let dir = fixture_dir();
        let state = fixture_state(dir.path()).await;
        let forms = volatile(dir.path());
        let mut keys = 0usize;
        let mut nulls = 0usize;
        let mut empty: BTreeSet<String> = BTreeSet::new();

        for (subject, fixture) in fixtures() {
            let mut encoded = encode_subject(&state, &subject).await.expect("encode");
            normalise(&mut encoded, &forms);
            let expected: Value =
                serde_json::from_str(&std::fs::read_to_string(&fixture).expect("read"))
                    .expect("parse");
            assert_eq!(encoded, expected, "{} changed shape", fixture.display());

            let mut pin = Coverage::default();
            coverage(&encoded, "", &mut pin);
            keys += pin.keys;
            nulls += pin.nulls.len();
            empty.extend(pin.empty_arrays);
        }

        // The floor: an empty fixture compares equal to a snapshot of nothing
        // and would otherwise report as clean as a populated one.
        assert!(keys > 0, "no fixture carries a key, so there is nothing to pin");
        eprintln!(
            "wire fixtures: {keys} key slots carried, {nulls} null (the key is named, nothing \
             behind it is pinned), {} empty collections (no element shape pinned anywhere): {}",
            empty.len(),
            empty.iter().cloned().collect::<Vec<_>>().join(", "),
        );
    }

    /// The push-to-talk key and its press mapping reach the composer's record.
    ///
    /// A client draws the affordance the keyboard drives, and this is its only
    /// read of what `forge.toml` configured: without it the key is whatever
    /// the client hardcodes, which is the same for every install.
    #[tokio::test]
    async fn the_composer_carries_the_configured_bind_and_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).expect("the project's directory");
        std::fs::write(
            forge.join("forge.toml"),
            format!(
                "\
[[orgs]]
name = \"TestOrg\"
accounts = [\"Acct\"]

[[orgs.projects]]
name = \"proj\"
path = \"{}\"

[[accounts]]
display_name = \"Acct\"
token = \"t\"
models = [\"claude-sonnet-5\"]
provider = \"anthropic\"

[dictate]
enabled = true
bind = \"left_cmd\"
mode = \"toggle\"
",
                project.display()
            ),
        )
        .expect("write forge.toml");
        let workspace = Arc::new(
            forge_workspace::Workspace::new_for_test(dir.path().to_owned()).expect("workspace"),
        );
        let state = TransportState {
            surface: Arc::new(ViewSurface::new(Arc::clone(&workspace))),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(Arc::clone(&workspace)),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let session =
            encode_subject(&state, &Subject::Session(fixture_seat())).await.expect("encode");
        assert_eq!(
            session["composer"]["bind"], "left_cmd",
            "the composer carries the configured push-to-talk key, not a default: {session}",
        );
        assert_eq!(
            session["composer"]["mode"], "toggle",
            "and how a press maps onto a take, not a default either: {session}",
        );
    }

    /// **A landed take nobody has sent is re-handed by the record** (#1360).
    ///
    /// The landing reaches its dictating connection live, and nothing
    /// retained it: a page that reloaded between the landing and the send
    /// lost the words. The seat holds them now, and the record says they are
    /// the seat's - `carried` - so any page may place them without reading
    /// them as a landing of its own.
    #[tokio::test]
    async fn the_composer_re_hands_a_landing_nobody_has_sent() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        let seat = fixture_seat();
        let landing = crate::SessionUpdate::DictateEnded {
            key: seat.clone(),
            outcome: crate::surface::DictateOutcome::Landed {
                text: "the unsent words".to_owned(),
                truncated: true,
            },
            generation: 7,
            surface: Some("review".to_owned()),
            initiator: None,
        };

        let session =
            encode_subject(&state, &Subject::Session(seat.clone())).await.expect("encode");
        assert!(session["composer"]["notice"].is_null(), "nothing landed yet: {session}");

        crate::live::Live::lock(&state.live).apply(&landing);
        let session =
            encode_subject(&state, &Subject::Session(seat.clone())).await.expect("encode");
        assert_eq!(
            session["composer"]["notice"]["text"], "the unsent words",
            "the unsent landing is on the record: {session}",
        );
        assert_eq!(
            session["composer"]["notice"]["generation"], 7,
            "with the take's own number, the landing memory's discriminator",
        );
        assert_eq!(
            session["composer"]["notice"]["truncated"], true,
            "and whether the take was partial, which the client draws a warn line from",
        );
        assert_eq!(
            session["composer"]["notice"]["carried"], true,
            "and marked as the seat's re-hand rather than a landing of this page's own",
        );
        assert_eq!(
            session["composer"]["notice"]["surface"], "review",
            "and naming the surface that began it, so only that surface places it",
        );

        let msg: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "user",
            "session_id": "s1",
            "message": {"role": "user", "content": "about to be sent"},
        }))
        .expect("a user frame");
        crate::live::Live::lock(&state.live).apply(&crate::SessionUpdate::ChatAppended {
            key: seat.clone(),
            msg,
            source: Some(forge_workspace::PromptSource::You),
        });
        let session = encode_subject(&state, &Subject::Session(seat)).await.expect("encode");
        assert!(
            session["composer"]["notice"].is_null(),
            "and a prompt takes the words with it, so sent words are never handed back: {session}",
        );
    }

    /// The account a project's row chips, and its state.
    ///
    /// The state is derived from the project's model and the account pool, so
    /// `has_model` is not enough to draw it from - a client could draw the row
    /// and not the chip on it.
    ///
    /// The fixture's projects declare no model, so nothing binds and the chip
    /// is absent here: what this pins is the field being on the row at all,
    /// and the POPULATED case is the acceptance walk's, against a config whose
    /// projects do declare one.
    #[tokio::test]
    async fn a_projects_row_carries_the_chip_field() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Home).await.expect("encode");
        let rows = encoded["projects"].as_array().expect("the home carries project rows");

        assert!(rows[0].get("chip").is_some(), "the row carries a chip: {}", rows[0]);
        assert_eq!(
            rows[0]["project"]["has_model"], false,
            "and this fixture's project declares no model, which is why the chip is absent",
        );
    }

    /// A view draws a project's SCHEDULES section from a read the wire
    /// never carried, so a client could create a cron and never see it again.
    #[tokio::test]
    async fn a_projects_schedules_ride_its_board_row() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.add_cron("proj", "a nightly sweep").expect("the cron is added");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &board_subject()).await.expect("encode");
        let rows = encoded["projects"].as_array().expect("the board carries project rows");
        let crons = rows[0]["crons"].as_array().expect("and each row carries its schedules");

        assert_eq!(crons.len(), 1, "the project's own cron reached the wire: {crons:?}");
        assert_eq!(crons[0]["prompt"], "a nightly sweep");
    }

    /// A project's connector subscriptions ride its row, which is the read the
    /// section draws.
    ///
    /// The home's own `connectors` carried a `subscriptions` list that no read
    /// could fill - it was built with no project scope, and `None` means "the
    /// liveness facts only" - so a page drawing that list showed the connector
    /// section empty however long it waited, and would have flip-flopped
    /// against the next re-read once a frame patched it.
    #[tokio::test]
    async fn a_projects_connector_subscriptions_ride_its_board_row() {
        let (workspace, _dir) = crate::surface::testing::workspace_with_connector_subs();
        let state = TransportState {
            surface: Arc::new(crate::surface::ViewSurface::new(Arc::clone(&workspace))),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(Arc::clone(&workspace)),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(
            &state,
            &Subject::Board { org: "TestOrg".to_owned(), name: "forge".to_owned() },
        )
        .await
        .expect("encode");
        let rows = encoded["projects"].as_array().expect("the board carries project rows");
        let row = rows
            .iter()
            .find(|row| row["project"]["name"] == "forge")
            .unwrap_or_else(|| panic!("the project has a row: {encoded}"));

        assert_eq!(
            row["connectors"]["gotify"].as_array().map(Vec::len),
            Some(1),
            "the project's own gotify subscription is on its row: {encoded}",
        );
        assert_eq!(
            row["connectors"]["gotify"][0]["applications"][0], "forge",
            "as the subscription itself, not a placeholder",
        );
        assert_eq!(
            row["connectors"]["slack"].as_array().map(Vec::len),
            Some(1),
            "and so is its slack subscription: {encoded}",
        );

        // The home-level `connectors` is the liveness facts and nothing else:
        // a subscription field a stale reader still looks for is a section
        // that draws empty forever.
        let home = encode_subject(&state, &Subject::Home).await.expect("encode");
        assert!(
            home["connectors"]["gotify"].get("subscriptions").is_none(),
            "the home's own connectors carries no subscription list: {home}",
        );
        assert!(
            home["connectors"]["slack"].get("subscriptions").is_none(),
            "for either connector: {home}",
        );
        assert!(
            home["connectors"]["slack"]["connected_workspaces"].is_array(),
            "the facts it does carry are still there: {home}",
        );
    }

    /// A thread's row draws ITS OWN working tree, not its project's.
    ///
    /// The home carried one `work` per project, read at the project's own path
    /// from the orchestrator's seat, so every thread row under it drew that branch and
    /// that count. On a fleet with a thread in a worktree that is a plausible
    /// wrong answer rather than an obviously missing one - `main` on a thread's
    /// row reads as the thread's branch - which is why the client drew no
    /// branch at all on a thread's row rather than another seat's.
    #[tokio::test]
    async fn a_threads_row_carries_its_own_tree_and_not_the_projects() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The trees go up BEFORE the fleet does. A project's registry key is
        // derived from its path and the derivation canonicalises, so a key
        // taken while the directory is absent is not the key taken once it is
        // there - and a thread registered under the first is registered under
        // one nothing looks up again.
        let root = dir.path().join("proj");
        let worktree = root.join(".claude/worktrees/w1");
        repo_at(&root, "main", 1);
        repo_at(&worktree, "worktree-em-dash-sweep", 2);
        // The composed directory is canonical, as the CLI's own worktree
        // root is; a `/var` tempdir would otherwise compare a spelling
        // claude never uses.
        let worktree = std::fs::canonicalize(&worktree).expect("canonical worktree");

        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        fleet.add_git_worker("TestOrg", "proj", "w1").expect("the thread is added");

        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Home).await.expect("encode");
        let rows = encoded["agents"].as_array().expect("the home carries agent rows");
        let row_of = |label: &str| {
            rows.iter().find(|row| row["label"] == label).expect("the seat has a row")
        };

        // The premise, so a row with no tree at all cannot pass as a row with
        // the right one: the thread's seat resolves to its own worktree.
        assert_eq!(
            state
                .surface
                .roster()
                .cwd_for(&SessionSlot::thread("TestOrg", "proj", "w1"))
                .as_deref(),
            Some(worktree.as_path()),
            "precondition: the thread's own directory is the worktree",
        );
        assert_eq!(
            row_of("orchestrator")["work"]["branch"],
            "main",
            "the orchestrator's row draws the project's own tree: {encoded}",
        );
        assert_eq!(
            row_of("orchestrator")["work"]["changed"],
            1,
            "with the count that tree has: {encoded}"
        );
        assert_eq!(
            row_of("w1")["work"]["branch"],
            "worktree-em-dash-sweep",
            "and the thread's row draws its own, which the project's read cannot answer: \
             {encoded}",
        );
        assert_eq!(
            row_of("w1")["work"]["changed"],
            2,
            "with the thread's own count beside it: {encoded}",
        );
    }

    /// A seat forge holds no directory for draws NO tree, rather than the
    /// project's.
    ///
    /// The row is real: a despawned thread leaves its label behind and is
    /// drawn until the label goes, and the registry has nothing to compose a
    /// directory from. `None` is what says so, and the tempting repair - fall
    /// back to `ProjectWire::work` so the cell is not blank - is the bug this
    /// whole read exists to remove, one row narrower.
    #[tokio::test]
    async fn a_seat_with_no_directory_borrows_no_tree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("proj");
        repo_at(&root, "main", 1);

        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        fleet.add_despawned_worker("proj", "gone").expect("the label is left behind");

        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };

        let encoded = encode_subject(&state, &Subject::Home).await.expect("encode");
        let rows = encoded["agents"].as_array().expect("the home carries agent rows");
        let row_of = |label: &str| {
            rows.iter().find(|row| row["label"] == label).expect("the seat has a row")
        };

        assert_eq!(
            state.surface.roster().cwd_for(&SessionSlot::thread("TestOrg", "proj", "gone")),
            None,
            "precondition: forge holds no directory for the despawned label",
        );
        assert_eq!(
            row_of("gone")["work"],
            Value::Null,
            "so its row draws no tree rather than borrowing the project's: {encoded}",
        );
        assert_eq!(
            row_of("orchestrator")["work"]["branch"],
            "main",
            "while the project's own row still draws the project's tree: {encoded}",
        );
    }

    /// A git repository at `dir` on `branch`, with `changed` uncommitted files.
    ///
    /// `.claude/` is ignored so a thread's worktree, nested inside the
    /// project, does not land in the project's own count as an untracked
    /// directory.
    fn repo_at(dir: &Path, branch: &str, changed: usize) {
        std::fs::create_dir_all(dir).expect("mkdir");
        git(dir, &["init", "-q"]);
        git(dir, &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")]);
        git(dir, &["config", "user.email", "t@e.com"]);
        git(dir, &["config", "user.name", "T"]);
        git(dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join(".gitignore"), ".claude/\n").expect("write");
        std::fs::write(dir.join("tracked.txt"), "one\n").expect("write");
        git(dir, &["add", ".gitignore", "tracked.txt"]);
        git(dir, &["commit", "-qm", "init"]);
        for file in 0..changed {
            std::fs::write(dir.join(format!("changed-{file}.txt")), "x\n").expect("write");
        }
    }

    /// Spawn git with the ambient repo-location variables scrubbed, as the
    /// product's own constructor does: a fixture that skipped it would answer
    /// about a foreign repository when the suite runs under a git hook.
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

    /// A transport over `fleet` whose conversation budget is `budget`.
    fn a_budgeted_transport(
        fleet: &crate::testing::Fleet,
        budget: usize,
    ) -> crate::transport::TransportState {
        use crate::transport::{Heartbeat, TransportState, WorkCache};
        TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::with_budget(
                budget,
                Some(fleet.workspace().conversation_evictor()),
            )),
            live: std::sync::Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        }
    }

    /// Drive one frame the way the socket's fold does: mint it on the fan-out
    /// (which is what the ring and the seat's next number come from), fold it
    /// into the copy, and mark what the fold consumed - only where a copy
    /// exists to take the mark.
    fn drive(
        state: &crate::transport::TransportState,
        fleet: &crate::testing::Fleet,
        update: &forge_workspace::SessionUpdate,
    ) {
        let slot = update.slot().cloned();
        let seq = slot.as_ref().map(|slot| state.surface.seat_next_seq(slot));
        fleet.emit(update.clone());
        state.conversations.apply(update, seq);
        if let (Some(slot), Some(seq)) = (slot, seq)
            && state.conversations.get(&slot).is_some()
        {
            state.conversations.consumed(&slot, seq);
        }
    }

    /// Mint a frame on the fan-out and fold it, WITHOUT the mark a fold that
    /// has not finished would leave: what a copy evicted mid-fold sees.
    fn mint(
        state: &crate::transport::TransportState,
        fleet: &crate::testing::Fleet,
        update: &forge_workspace::SessionUpdate,
    ) {
        let seq = update.slot().map(|slot| state.surface.seat_next_seq(slot));
        fleet.emit(update.clone());
        state.conversations.apply(update, seq);
    }

    /// A chat frame for `slot`.
    fn a_chat(slot: &SessionSlot, msg: Message) -> forge_workspace::SessionUpdate {
        forge_workspace::SessionUpdate::ChatAppended { key: slot.clone(), msg, source: None }
    }

    /// A connect for `slot` carrying `history`.
    fn a_connect_for(slot: &SessionSlot, history: Vec<Message>) -> forge_workspace::SessionUpdate {
        forge_workspace::SessionUpdate::Connected {
            key: slot.clone(),
            session_id: forge_primitives::SessionId::new("0f3a5c6d-7e8f-4a9b-8c0d-1e2f3a4b5c6d"),
            cwd: "/tmp".to_owned(),
            current_model: forge_primitives::runtime::CurrentModel {
                requested_id: None,
                resolved_id: "claude-opus-5".to_owned(),
                display_name_short: "Opus".to_owned(),
                display_name_long: "Opus 5".to_owned(),
                catalog_id: None,
                supports_effort: false,
                supported_effort_levels: Vec::new(),
                supports_auto_mode: None,
                supports_adaptive_thinking: None,
                is_authoritative: false,
            },
            available_models: Vec::new(),
            mode: None,
            history,
            dropped: 0,
            compaction_count: 0,
        }
    }

    /// `turns` transcript rows, each a prompt whose words a page can name.
    fn transcript_rows(turns: usize) -> Vec<String> {
        (0..turns)
            .map(|at| {
                format!(
                    "{{\"type\":\"user\",\"uuid\":\"u{at}\",\"session_id\":\"s1\",\
                     \"message\":{{\"role\":\"user\",\"content\":\"turn {at}\"}}}}"
                )
            })
            .collect()
    }

    /// The process-wide JSON capture for records emitted on the fold or a
    /// blocking thread. **Installed once per process**: a `OnceLock` keeps a
    /// same-process runner from installing a second global subscriber, and the
    /// production filter is used so every record the shipped log enables
    /// reaches the buffer.
    static CAPTURED: std::sync::OnceLock<Arc<Mutex<Vec<u8>>>> = std::sync::OnceLock::new();

    struct CaptureSink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for CaptureSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("the capture is not poisoned").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Install the capture and answer its buffer, shaped the way the shipped
    /// log is: one JSON line per record, the fields flattened.
    fn install_capture() -> Arc<Mutex<Vec<u8>>> {
        let buffer = CAPTURED.get_or_init(|| {
            let buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
            let sink = Arc::clone(&buffer);
            let subscriber = tracing_subscriber::fmt()
                .json()
                .flatten_event(true)
                .with_env_filter(crate::logging::DEFAULT_LOG_DIRECTIVES)
                .with_writer(move || CaptureSink(Arc::clone(&sink)))
                .with_ansi(false)
                .finish();
            let _ = tracing::subscriber::set_global_default(subscriber);
            buffer
        });
        Arc::clone(buffer)
    }

    /// Everything the capture has written so far.
    fn captured() -> String {
        let buffer =
            CAPTURED.get().expect("the capture was installed").lock().expect("not poisoned");
        String::from_utf8(buffer.clone()).expect("the capture holds utf-8")
    }

    /// The words one message carries.
    fn text_of(message: &Message) -> String {
        let Message::User { message, .. } = message else {
            return String::new();
        };
        message
            .content
            .iter()
            .find_map(|block| match block {
                forge_primitives::ContentBlock::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// A fleet whose orchestrator seat has a six-row transcript, the seat's copy held
    /// from it, and a budget that the seat plus one more seat's copy exceeds
    /// by a single byte.
    fn an_evictable_seat() -> (
        crate::testing::Fleet,
        tempfile::TempDir,
        crate::transport::TransportState,
        SessionSlot,
        SessionSlot,
        Vec<Message>,
    ) {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let rows = transcript_rows(6);
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", &refs)
            .expect("the session's transcript");

        // Measure the transcript-backed copy, and the other seat's, so the
        // budget is arithmetic: one byte under their sum.
        let measuring = a_budgeted_transport(&fleet, usize::MAX);
        fleet
            .hold_conversation(&measuring, "TestOrg", "proj", "orchestrator")
            .expect("the held window");
        let weight = measuring.conversations.get(&seat).expect("held").bytes();
        assert!(weight > 0, "the transcript's copy weighs something");
        let filler: Vec<Message> = (0..6)
            .map(|i| {
                a_frame(&format!(
                    "{{\"type\":\"user\",\"uuid\":\"f{i}\",\"session_id\":\"other\",\
                     \"message\":{{\"role\":\"user\",\"content\":\"filler {i}\"}}}}"
                ))
            })
            .collect();
        let other_weight =
            crate::transport::conversation::Conversation::new(filler.clone(), 0, 0).bytes();
        let budget = weight + other_weight - 1;

        let state = a_budgeted_transport(&fleet, budget);
        fleet
            .hold_conversation(&state, "TestOrg", "proj", "orchestrator")
            .expect("the held window");
        (fleet, dir, state, seat, SessionSlot::orchestrator("TestOrg", "other"), filler)
    }

    /// **An evicted seat reopens through the read path.** The A finding: the
    /// copy goes with the budget, and the next read must settle - catch_up
    /// followed by the copy lookup - rather than refuse because the watermark
    /// was left where the eviction found it.
    #[tokio::test]
    async fn an_evicted_seat_reopens_from_the_transcript_it_seeded_from() {
        let (fleet, _dir, state, seat, other, filler) = an_evictable_seat();
        // One frame minted against the copy but not yet marked, so the
        // eviction leaves the watermark below the seat's number: the seed has
        // to carry the gap forward or a later fill would refuse it.
        mint(&state, &fleet, &a_chat(&seat, opens_turn_at(1)));
        // The second seat's copy pushes the total over and the first goes.
        drive(&state, &fleet, &a_connect_for(&other, filler));
        assert!(state.conversations.get(&seat).is_none(), "the transcript-backed seat was evicted");
        assert_eq!(state.conversations.consumed_for(&seat), 0, "the fold never marked the frame");

        // Nothing was minted after the eviction, so the transcript seeds it.
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert!(want > 0, "the seat kept the number its stream reached");
        assert!(
            state.conversations.get(&seat).is_none(),
            "precondition: the eviction dropped the copy and left no ring front to rebuild from",
        );
        super::catch_up(&state, &seat, want, None)
            .await
            .expect("the read settles, not refuses: it seeds from the transcript below");
        let held = super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), want)
            .await
            .expect("the seat serves a copy again");
        let texts: Vec<String> = held.lock().messages().iter().map(text_of).collect();
        assert_eq!(
            texts,
            (0..6).map(|i| format!("turn {i}")).collect::<Vec<_>>(),
            "the transcript's own rows, in order",
        );
        assert_eq!(held.lock().watermark(), want, "the copy covers the number the answer carries");
        assert_eq!(
            state.conversations.consumed_for(&seat),
            want,
            "and a later fill does not apply the same rows again",
        );
    }

    /// **A stale consumed watermark with no held copy does not pass the
    /// catch-up's fast path.** When the seat's window still exists the fill
    /// rebuilds the copy from it; when the window is gone the fill rebuilds
    /// nothing and answers `Ok(())`, and the read seeds from the transcript
    /// instead of taking the stale mark for a copy.
    #[tokio::test]
    async fn a_stale_consumed_watermark_does_not_stand_in_for_a_missing_copy() {
        use crate::transport::{Heartbeat, TransportState, WorkCache};

        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let other = SessionSlot::orchestrator("TestOrg", "other");
        let weight = Conversation::new(vec![opens_turn_at(1)], 0, 0).bytes();
        assert!(weight > 0, "precondition: the copy weighs something");

        // The seat's ring holds one frame, minted on the fanout but never
        // folded into a copy.
        let minted = a_chat(&seat, opens_turn_at(1));
        fleet.emit(minted.clone());
        assert_eq!(state_seq(&fleet, &seat), 2, "precondition: one numbered frame was minted");

        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(Conversations::with_budget(weight, None)),
            live: std::sync::Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        state.conversations.insert(&seat, Conversation::new(vec![opens_turn_at(1)], 0, 0));
        state
            .conversations
            .insert(&other, Conversation::new(vec![opens_turn_at(2), opens_turn_at(3)], 0, 0));
        assert!(state.conversations.get(&seat).is_none(), "precondition: the budget evicted it");
        assert_eq!(state.conversations.consumed_for(&seat), 0, "the eviction cleared the mark");
        // What a stale watermark would look like had it survived the drop.
        state.conversations.consumed(&seat, 1);
        super::catch_up(&state, &seat, 1, None)
            .await
            .expect("the ring still reaches the seat's number, so the fill rebuilds it");
        let rebuilt = state.conversations.get(&seat).expect("the fill rebuilt the seat's copy");
        assert_eq!(
            text_of(&rebuilt.lock().messages()[0]),
            "turn 1",
            "the rebuilt copy carries the ring's own frame",
        );
        assert_eq!(state.conversations.consumed_for(&seat), 1, "and covers the number caught up");

        // With the seat's window evicted too, the same stale mark does not
        // stand in for a copy: the fill's First-None rebuilds nothing and
        // answers Ok, so the read seeds from the transcript.
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(Conversations::with_budget(
                weight,
                Some(fleet.workspace().conversation_evictor()),
            )),
            live: std::sync::Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            branch_scans: Arc::new(crate::transport::wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        state.conversations.insert(&seat, Conversation::new(vec![opens_turn_at(1)], 0, 0));
        state
            .conversations
            .insert(&other, Conversation::new(vec![opens_turn_at(2), opens_turn_at(3)], 0, 0));
        assert!(state.conversations.get(&seat).is_none(), "precondition: the budget evicted it");
        state.conversations.consumed(&seat, 1);
        super::catch_up(&state, &seat, 1, None)
            .await
            .expect("the fill runs and, with the ring gone, the read seeds from the transcript");
        assert!(
            state.conversations.get(&seat).is_none(),
            "the stale mark was never taken for a copy: the fill ran and rebuilt nothing",
        );
    }

    /// The number the seat's stream will mint next, from the workspace's own
    /// fan-out.
    fn state_seq(fleet: &crate::testing::Fleet, seat: &SessionSlot) -> u64 {
        fleet.workspace().seat_next_seq(seat)
    }

    /// **A seat evicted while it is still producing reopens from its window.**
    /// The other half of A: after the eviction the fold keeps seeing the
    /// seat's frames with no copy to put them in, and the read rebuilds from
    /// the ring's own front rather than refusing.
    #[tokio::test]
    async fn an_evicted_seat_that_keeps_producing_reopens_from_its_window() {
        let (fleet, _dir, state, seat, other, filler) = an_evictable_seat();
        mint(&state, &fleet, &a_chat(&seat, opens_turn_at(1)));
        drive(&state, &fleet, &a_connect_for(&other, filler));
        assert!(state.conversations.get(&seat).is_none(), "the transcript-backed seat was evicted");

        // Minted AFTER the eviction: ringed, folded into nothing, unmarked.
        drive(
            &state,
            &fleet,
            &a_chat(
                &seat,
                a_frame(
                    "{\"type\":\"user\",\"uuid\":\"after\",\"session_id\":\"s\",\
                     \"message\":{\"role\":\"user\",\"content\":\
                     [{\"type\":\"text\",\"text\":\"after the eviction\"}]}}",
                ),
            ),
        );
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 2, "the seat minted two numbered frames");
        super::catch_up(&state, &seat, want, None).await.expect("the read settles, not refuses");
        let held = super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), want)
            .await
            .expect("the seat serves a copy again");
        let texts: Vec<String> = held.lock().messages().iter().map(text_of).collect();
        assert_eq!(
            texts,
            vec!["after the eviction".to_owned()],
            "the window's newest row is served"
        );
        assert_eq!(
            held.lock().watermark(),
            want,
            "and the copy covers the number the answer carries",
        );
    }

    /// **A window rebuilt from the ring is a TAIL, and its page says so.**
    ///
    /// An evicted seat reopens from the ring's front, which is a window cut:
    /// the transcript has rows below it. A page that reached that front and
    /// handed `cursor: null` would tell a client the conversation begins
    /// there, and a seat whose window was evicted would open on its last few
    /// turns with no way to page above them - the blank band a short window
    /// leaves over the visible height.
    #[tokio::test]
    async fn an_evicted_seat_serves_a_cursor_below_its_rebuilt_window() {
        let (fleet, _dir, state, seat, other, filler) = an_evictable_seat();
        mint(&state, &fleet, &a_chat(&seat, opens_turn_at(1)));
        drive(&state, &fleet, &a_connect_for(&other, filler));
        assert!(state.conversations.get(&seat).is_none(), "the transcript-backed seat was evicted");

        // Minted AFTER the eviction: the ring's frame is the whole rebuilt
        // window, and the transcript's six turns sit below it.
        drive(
            &state,
            &fleet,
            &a_chat(
                &seat,
                a_frame(
                    "{\"type\":\"user\",\"uuid\":\"after\",\"session_id\":\"s\",\
                     \"message\":{\"role\":\"user\",\"content\":\
                     [{\"type\":\"text\",\"text\":\"after the eviction\"}]}}",
                ),
            ),
        );
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        super::catch_up(&state, &seat, want, None).await.expect("the read settles, not refuses");
        let held = super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), want)
            .await
            .expect("the seat serves a copy again");

        let (rows, cursor) = held.read(|held| {
            let mut page = page_within(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                SUBSCRIBE_TURNS,
                usize::MAX,
                "test",
                None,
            );
            floor_cursor(&mut page, held.dropped());
            (page.turns.len(), page.cursor)
        });
        assert_eq!(rows, 1, "the rebuilt window is the ring's one turn");
        assert_eq!(
            cursor.as_deref(),
            Some("1"),
            "its page hands the cursor below it, so the walk reaches the transcript",
        );

        // **The RECORD a client opens on carries it too.** The seat's snapshot
        // mints the same cursor through `floor_cursor`, and a client opens on
        // that record: a record path that dropped it would leave `held.cursor`
        // null in the column and the fill would never ask.
        let record = encode_subject(&state, &Subject::Session(seat.clone()))
            .await
            .expect("the seat's record encodes");
        assert_eq!(
            record["conversation"]["cursor"],
            serde_json::json!("1"),
            "the record's conversation hands the cursor below the rebuilt window",
        );
    }

    /// **A held copy that fell behind its ring recovers from the window's
    /// front.** The seat had a copy and nothing dropped it, yet its frames ran
    /// past the ring's reach; the fill rebuilds it as a tail from the ring's
    /// front, the same contract an evicted seat's rebuild carries.
    #[tokio::test]
    async fn a_present_copy_behind_its_ring_recovers_from_the_windows_front() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = a_budgeted_transport(&fleet, usize::MAX);
        forge_workspace::set_seat_ring_cap(&fleet.workspace(), 3);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        for at in 0..10u32 {
            fleet.emit(a_chat(&seat, opens_turn_at(at)));
        }
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 10, "the seat minted ten numbered frames");
        super::catch_up(&state, &seat, want, None).await.expect("the held copy recovers");
        let held = state.conversations.get(&seat).expect("the held copy recovers");
        let texts: Vec<String> = held.lock().messages().iter().map(text_of).collect();
        assert_eq!(
            texts,
            (7..10).map(|at| format!("turn {at}")).collect::<Vec<_>>(),
            "the copy holds the ring's last three turns",
        );
        assert!(held.lock().dropped() > 0, "and marks its front as a cut below the ring");
        assert_eq!(
            state.conversations.consumed_for(&seat),
            want,
            "and marks the number an answer carries",
        );
        let cursor = held.read(|held| {
            let mut page = page_within(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                SUBSCRIBE_TURNS,
                usize::MAX,
                "test",
                None,
            );
            floor_cursor(&mut page, held.dropped());
            page.cursor
        });
        assert_eq!(
            cursor.as_deref(),
            Some("1"),
            "and its page hands the cursor below the rebuilt window",
        );
    }

    /// **A rebuilt copy records the turn-end spans it replays.** The fill's
    /// rebuild path folds ring frames through `apply_frame_to`, so a turn end
    /// in the replayed window must record its span and move the next span's
    /// start exactly as the fold's apply does.
    #[tokio::test]
    async fn a_rebuilt_copy_records_the_turn_end_spans_it_replays() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = a_budgeted_transport(&fleet, usize::MAX);
        forge_workspace::set_seat_ring_cap(&fleet.workspace(), 3);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        fleet.emit(a_chat(&seat, opens_turn_at(0)));
        fleet.emit(a_chat(&seat, opens_turn_at(1)));
        fleet.emit(a_chat(&seat, opens_turn_at(2)));
        fleet.emit(forge_workspace::SessionUpdate::TurnComplete {
            key: seat.clone(),
            terminal_reason: None,
        });
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 4, "the seat minted four numbered frames");
        assert_eq!(
            state.surface.seat_oldest_kept_seq(&seat),
            Some(2),
            "the ring keeps the last two turns and the turn end",
        );
        super::catch_up(&state, &seat, want, None).await.expect("the held copy recovers");
        let held = state.conversations.get(&seat).expect("the fill rebuilt the seat's copy");
        {
            let conversation = held.lock();
            assert_eq!(
                conversation.turn_end_span(4),
                Some((1, 3)),
                "the rebuilt tail recorded the replayed turn-end span",
            );
            let epoch = conversation.stream_epoch();
            assert!(
                matches!(
                    super::SettledSnapshot::of(&conversation, 4, epoch),
                    super::SettledRead::Ready(..)
                ),
                "the rebuilt copy serves the replayed turn end's snapshot",
            );
        }
        // One more appended row and the next turn end: its span starts where
        // the replayed turn end settled, not at the tail's base.
        drive(&state, &fleet, &a_chat(&seat, opens_turn_at(3)));
        drive(
            &state,
            &fleet,
            &forge_workspace::SessionUpdate::TurnComplete {
                key: seat.clone(),
                terminal_reason: None,
            },
        );
        let conversation = held.lock();
        assert_eq!(
            conversation.watermark(),
            6,
            "precondition: the following turn end applied at seq 6",
        );
        assert_eq!(
            conversation.turn_end_span(6),
            Some((3, 4)),
            "the next turn-end span starts at the previous end, not the tail's base",
        );
    }

    /// **A sealed copy behind its ring rebuilds from the ring's front.** The
    /// seat's latest epoch opened on history a seal frame carried, and that
    /// seal was applied to the held copy, which is therefore proven for the
    /// header's occupant (`sealed_for`). When the ring later sheds the frames
    /// below the copy's watermark, the fill rebuilds the copy from the
    /// window's front rather than refusing `AwaitsSeal` for the rest of the
    /// epoch: the seal's history is already consumed, so the rows below the
    /// front are old and the transcript answers them. A strict check that
    /// refused this rebuild would strand the seat behind its own seal.
    #[tokio::test]
    async fn a_sealed_copy_behind_its_ring_rebuilds_from_the_windows_front() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let domain = fleet.workspace().domain_session_for(&seat).expect("the seat is registered");
        let session_id = forge_primitives::SessionId::new("0f3a5c6d-7e8f-4a9b-8c0d-1e2f3a4b5c6d");
        domain.lock().session_id = Some(session_id.clone());
        install_capture();
        let state = a_budgeted_transport(&fleet, usize::MAX);
        forge_workspace::set_seat_ring_cap(&fleet.workspace(), 2);
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        // The seal carries one row and is applied: the copy touches the seal
        // frame's number, so it is proven for the header's occupant; the mark
        // says the epoch opened on rows, and the mint cleared the ring.
        drive(&state, &fleet, &a_connect_for(&seat, vec![opens_turn_at(0)]));
        let settled = state.conversations.get(&seat).expect("the seal seeded the copy");
        assert!(
            settled.sealed_for(Some(&session_id)),
            "the copy proves its epoch's seal for the header's occupant",
        );
        assert_eq!(state.conversations.consumed_for(&seat), 1, "the seal's number is marked");
        assert!(state.surface.seat_epoch_opened_with_rows(&seat), "the epoch opened on rows");
        // Four frames after the seal: the ring cap keeps only the last two,
        // and the copy stays at the seal's watermark.
        for at in 1..5u32 {
            fleet.emit(a_chat(&seat, opens_turn_at(at)));
        }
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 4, "the post-seal frames are numbered from 1 again");
        assert_eq!(
            state.surface.seat_oldest_kept_seq(&seat),
            Some(3),
            "the ring's front is past the range's base above the watermark",
        );
        super::catch_up(&state, &seat, want, None)
            .await
            .expect("the sealed copy rebuilds rather than awaiting a seal");
        let held = state.conversations.get(&seat).expect("the held copy rebuilt");
        let texts: Vec<String> = held.lock().messages().iter().map(text_of).collect();
        assert_eq!(
            texts,
            vec!["turn 3".to_owned(), "turn 4".to_owned()],
            "the rebuild is the ring's last two turns",
        );
        assert!(held.lock().dropped() > 0, "the rebuilt copy is marked a tail");
        assert_eq!(
            state.conversations.consumed_for(&seat),
            want,
            "and marks the number an answer carries",
        );
        let caught = captured();
        let line = caught
            .lines()
            // **This test's own record, not a parallel test's**: the capture
            // subscriber is process-global, so another rebuild test writing
            // the same slot and `want` is in the same buffer.
            .find(|line| {
                line.contains("\"seat_copy_rebuilt\"")
                    && line.contains("\"slot\":\"TestOrg/proj/orchestrator\"")
                    && line.contains("\"want\":4")
                    && line.contains("\"prior\":1")
                    && line.contains("\"from\":3")
                    && line.contains("\"got\":2")
            })
            .unwrap_or_else(|| panic!("the rebuild logs its own record; caught: {caught}"));
        let parsed: serde_json::Value = serde_json::from_str(line).expect("the line is JSON");
        assert_eq!(parsed["event_name"], "seat_copy_rebuilt");
        assert_eq!(parsed["slot"], "TestOrg/proj/orchestrator");
        assert_eq!(parsed["want"], 4);
        assert_eq!(parsed["prior"], 1);
        assert_eq!(parsed["from"], 3);
        assert_eq!(parsed["got"], 2);
        assert!(
            parsed["dropped"].as_u64().is_some_and(|dropped| dropped > 0),
            "the rebuilt copy's dropped count is logged: {parsed}",
        );
    }

    /// **A held copy the ring still reaches fills without a tail.** The ring
    /// has already shed the front of the seat's stream, strictly below the
    /// range above the copy's watermark, yet that range is still fully in the
    /// window: the fill applies those frames onto the copy it holds and
    /// leaves its own rows and its front alone. Rebuilding unconditionally
    /// from the ring's front would drop the rows the copy already holds, hand
    /// the copy a duplicate of the turn at its watermark, and mark it a tail.
    #[tokio::test]
    async fn a_present_copy_the_ring_still_reaches_fills_without_a_tail() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = a_budgeted_transport(&fleet, usize::MAX);
        forge_workspace::set_seat_ring_cap(&fleet.workspace(), 5);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state.conversations.insert(
            &seat,
            crate::transport::conversation::Conversation::new(
                vec![opens_turn_at(0), opens_turn_at(1), opens_turn_at(2)],
                0,
                0,
            ),
        );
        state.conversations.consumed(&seat, 3);
        for at in 0..7u32 {
            fleet.emit(a_chat(&seat, opens_turn_at(at)));
        }
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 7, "the seat minted seven numbered frames");
        assert_eq!(
            state.surface.seat_oldest_kept_seq(&seat),
            Some(3),
            "the ring's front sits strictly below the range's base (4), yet holds it whole",
        );
        super::catch_up(&state, &seat, want, None).await.expect("the held copy fills");
        let held = state.conversations.get(&seat).expect("the copy is held");
        let texts: Vec<String> = held.lock().messages().iter().map(text_of).collect();
        assert_eq!(
            texts,
            (0..7).map(|at| format!("turn {at}")).collect::<Vec<_>>(),
            "the copy keeps its original three rows and appends the four new ones, with no turn 2 twice",
        );
        assert_eq!(held.lock().dropped(), 0, "and its front is the conversation's own start");
        assert_eq!(state.conversations.consumed_for(&seat), want, "and it marks what it covers");
    }

    /// **A copy with no recorded occupant cannot prove its seal landed.** An
    /// occupant-less held copy matches a header naming a new session through
    /// `holds_occupant`, so the seal guard must check the strict occupant
    /// mirror instead: a pending seal that carried rows refuses the rebuild
    /// rather than replacing the copy with a tail missing that history.
    #[tokio::test]
    async fn an_occupant_less_copy_cannot_prove_its_seal_landed() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = a_budgeted_transport(&fleet, usize::MAX);
        forge_workspace::set_seat_ring_cap(&fleet.workspace(), 1);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        fleet.emit(a_connect_for(&seat, vec![opens_turn_at(0)]));
        for at in 1..=3u32 {
            fleet.emit(a_chat(&seat, opens_turn_at(at)));
        }
        assert!(
            state.surface.seat_epoch_opened_with_rows(&seat),
            "the seal opened its epoch on a row the ring cannot carry",
        );
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 3, "the seat minted three frames in the new epoch");
        match super::catch_up(&state, &seat, want, None).await {
            Err(super::NotReady::AwaitsSeal) => {}
            other => {
                panic!("expected the pending seal to refuse the rebuild, got {other:?}");
            }
        }
    }

    /// **A rebuilt window taller than one page walks to its front.** The cut's
    /// base rides every cursor the copy mints: the newest page of a 30-turn
    /// rebuilt window is ten turns up (base 1 + first kept row 10), and the
    /// page above it serves the rest and reaches the front with the base
    /// alone. An off-by-one in that base skips or repeats a turn and the
    /// client's descent never lands on the transcript.
    #[tokio::test]
    async fn a_rebuilt_window_taller_than_a_page_walks_to_its_front() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let state = a_budgeted_transport(&fleet, usize::MAX);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let mut rebuilt = crate::transport::conversation::Conversation::tail();
        for at in 0..30u32 {
            rebuilt.append(opens_turn_at(at));
        }
        state.conversations.insert(&seat, rebuilt);
        let held = state.conversations.get(&seat).expect("the seat is held");

        let (newest, cursor) = held.read(|held| {
            let mut page = page_within(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                SUBSCRIBE_TURNS,
                usize::MAX,
                "test",
                None,
            );
            floor_cursor(&mut page, held.dropped());
            (page.turns.len(), page.cursor)
        });
        assert_eq!(newest, SUBSCRIBE_TURNS as usize, "the page keeps the count's turns");
        assert_eq!(
            cursor.as_deref(),
            Some("11"),
            "the front is ten turns up, and the cut's base is one",
        );

        let (older, front) = held.read(|held| {
            let mut page = page_within(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                Some("11"),
                SUBSCRIBE_TURNS,
                usize::MAX,
                "test",
                None,
            );
            floor_cursor(&mut page, held.dropped());
            (page.turns.len(), page.cursor)
        });
        assert_eq!(older, 10, "the page above serves the rest of the window");
        assert_eq!(
            front.as_deref(),
            Some("1"),
            "and the front's cursor is the base the transcript answers below",
        );
    }

    /// **A window rebuilt from the seat's own first frame is not a tail.**
    /// A seat nothing has folded answers from its first frame, and its front
    /// IS the conversation's front: the page hands `cursor: null`, which a
    /// client reads as the end of the history rather than asking the
    /// transcript for rows that are not there. Constructing every rebuild as
    /// a tail would hand `1` here and put every such seat on a paced retry of
    /// empty below-floor reads.
    #[tokio::test]
    async fn a_window_rebuilt_from_its_first_frame_hands_no_cursor() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let state = a_budgeted_transport(&fleet, usize::MAX);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        mint(&state, &fleet, &a_chat(&seat, opens_turn_at(1)));
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 1, "the seat minted one numbered frame");
        super::catch_up(&state, &seat, want, None).await.expect("the read settles");
        let held = super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), want)
            .await
            .expect("the seat serves a copy");

        let (rows, cursor) = held.read(|held| {
            let mut page = page_within(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                SUBSCRIBE_TURNS,
                usize::MAX,
                "test",
                None,
            );
            floor_cursor(&mut page, held.dropped());
            (page.turns.len(), page.cursor)
        });
        assert_eq!(rows, 1, "the rebuilt window is the ring's one turn");
        assert_eq!(cursor, None, "its front is the conversation's front, so it hands no cursor");
    }

    /// A compaction boundary, as the CLI writes one.
    fn a_compact_boundary() -> Message {
        Message::CompactBoundary {
            trigger: "auto".to_owned(),
            pre_tokens: 10,
            post_tokens: 4,
            uuid: "c1".to_owned(),
            session_id: "s".to_owned(),
            metadata_extras: serde_json::Map::default(),
            extras: serde_json::Map::default(),
        }
    }

    /// **A rebuilt copy counts its boundaries once.** The fan-out's running
    /// count already includes every boundary since the seal; the copy applies
    /// the window's own boundaries as frames, so it must seed with the count
    /// BEFORE the window's front or the header draws one too high.
    #[tokio::test]
    async fn a_rebuilt_seat_counts_its_compactions_once() {
        let (fleet, _dir, state, seat, other, filler) = an_evictable_seat();
        // One boundary folds into the held copy, then the budget drops it.
        drive(&state, &fleet, &a_chat(&seat, a_compact_boundary()));
        assert_eq!(
            fleet.workspace().seat_compaction_count(&seat),
            1,
            "the stream has compacted once",
        );
        drive(&state, &fleet, &a_connect_for(&other, filler));
        assert!(state.conversations.get(&seat).is_none(), "the seat was evicted");

        // A second boundary after the eviction: ringed, folded into nothing.
        drive(&state, &fleet, &a_chat(&seat, a_compact_boundary()));
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(fleet.workspace().seat_compaction_count(&seat), 2, "and twice by the read");
        super::catch_up(&state, &seat, want, None).await.expect("the read settles");
        let held = super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), want)
            .await
            .expect("the seat serves a copy again");
        assert_eq!(
            held.lock().compaction_count(),
            fleet.workspace().seat_compaction_count(&seat),
            "the copy reports the stream's count, not one per applied boundary too many",
        );
    }

    /// **The catch-up fill's applies take no seat lock on a runtime worker.**
    ///
    /// The fill applies the window's frames through the seat's fold lock;
    /// inside the encode's poll that is one parked runtime worker per frame
    /// (#3391). The fill runs on the blocking pool now, and a test-only probe
    /// records where its applies landed. The runtime is pinned to one thread,
    /// so the sampled `worker` is the runtime's only one.
    #[tokio::test(flavor = "current_thread")]
    async fn the_catch_up_fill_locks_no_seat_on_a_runtime_worker() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = a_budgeted_transport(&fleet, usize::MAX);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        // A held copy the ring still reaches: the fill applies the window's
        // frame through the seat's lock rather than installing a replacement.
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        fleet.emit(a_chat(&seat, opens_turn_at(1)));
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 1, "the seat minted one numbered frame");

        let worker = std::thread::current().id();
        let probe_window = crate::transport::conversation::lock_probe::arm();
        super::catch_up(&state, &seat, want, None).await.expect("the read settles");
        let locks = crate::transport::conversation::lock_probe::take(&probe_window);
        let held = state.conversations.get(&seat).expect("the seat's copy is held");
        let covered = std::ptr::from_ref(Arc::as_ref(&held)).addr();

        assert_eq!(
            state.conversations.consumed_for(&seat),
            want,
            "the fill applied the window's frame and marked it",
        );
        let recorded: Vec<std::thread::ThreadId> =
            locks.iter().filter(|(seat, _)| *seat == covered).map(|(_, thread)| *thread).collect();
        assert!(
            !recorded.is_empty(),
            "the fill applied the frame through the seat's lock, so the probe saw the path run",
        );
        assert!(
            recorded.iter().all(|thread| *thread != worker),
            "the held seat's lock belongs to the blocking pool, never the runtime worker: \
             {recorded:?}",
        );
        assert!(
            locks.iter().all(|(_, thread)| *thread != worker),
            "no seat lock in the window landed on the runtime worker: {locks:?}",
        );
    }

    /// **The production switch reads the config.** `for_workspace` is the one
    /// site that turns `conversation_memory_budget_bytes` into the transport's
    /// budget and attaches the workspace's ring evictor; a transport a test
    /// builds by hand cannot see that site at all.
    #[tokio::test]
    async fn the_transport_carries_the_configured_budget_from_the_workspace() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet = crate::testing::Fleet::in_dir_with_server(
            dir.path(),
            &[("TestOrg", &["proj"])],
            "[server]\nconversation_memory_budget_bytes = 268435456\n",
        )
        .expect("a fleet");
        let state = crate::transport::TransportState::for_workspace(&fleet.workspace());
        assert_eq!(
            state.conversations.budget_bytes(),
            268_435_456,
            "the file's value reaches the transport",
        );
        assert!(state.conversations.has_ring_evictor(), "and the evictor is attached");
    }

    /// **Zero is the opt-out on the production path too**, not just in a
    /// hand-built set: no total budget. The ring evictor handle is still
    /// attached, because the handle is not the budget switch - it is how
    /// fold-panic recovery sheds a ring and how a budget eviction drops one;
    /// zero still disables over-budget eviction (`evict_over_budget` returns
    /// early at a zero budget).
    #[tokio::test]
    async fn a_zero_budget_leaves_the_transport_unbounded() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet = crate::testing::Fleet::in_dir_with_server(
            dir.path(),
            &[("TestOrg", &["proj"])],
            "[server]\nconversation_memory_budget_bytes = 0\n",
        )
        .expect("a fleet");
        let state = crate::transport::TransportState::for_workspace(&fleet.workspace());
        assert_eq!(state.conversations.budget_bytes(), 0, "zero means no total budget");
        assert!(
            state.conversations.has_ring_evictor(),
            "the ring handle is still attached for panic recovery; zero disables over-budget eviction",
        );
    }

    /// **A fold panic on a seat whose seal carried rows sheds the ring and its
    /// mark.** The seal frame was already consumed by the fold and its history
    /// lived only in the discarded copy; leaving `sealed_with_rows` set would
    /// refuse every later read `AwaitsSeal` for the rest of the epoch.
    /// Recovery evicts the ring (which clears the mark), so the next read
    /// settles and seeds from the transcript.
    #[tokio::test]
    async fn the_fold_recovers_a_panicked_seat_whose_seal_carried_rows() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(3);
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", &refs)
            .expect("the session's transcript");
        let state = Arc::new(a_budgeted_transport(&fleet, usize::MAX));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        // The with-rows seal is emitted and applied through the helper, so it
        // is marked consumed at its number and the seat holds its history.
        drive(&state, &fleet, &a_connect_for(&seat, vec![opens_turn_at(0)]));
        assert!(state.surface.seat_epoch_opened_with_rows(&seat), "the seal carried a row");
        let updates = fleet.workspace().subscribe_mirror();
        let _folding = crate::transport::spawn_fold_thread(Arc::clone(&state), updates)
            .expect("the fold thread starts");
        // The next ordinary frame is numbered 1 again and panics inside the
        // fold while the seat's fill lock is held.
        crate::transport::arm_fold_panic(seat.clone(), 1);
        fleet.emit(a_chat(&seat, opens_turn_at(1)));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while state.conversations.get(&seat).is_some() || !state.conversations.was_evicted(&seat) {
            assert!(tokio::time::Instant::now() < deadline, "the fold discarded the panicked seat");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            !state.surface.seat_epoch_opened_with_rows(&seat),
            "the seal's mark is cleared with the ring, so the next read is not refused AwaitsSeal",
        );
        assert_eq!(
            state.surface.seat_oldest_kept_seq(&seat),
            None,
            "the ring is shed so nothing can rebuild past the seal's rows",
        );
        assert_eq!(state.conversations.consumed_for(&seat), 0, "and the watermark is reset");
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        super::catch_up(&state, &seat, want, None)
            .await
            .expect("the next read settles instead of awaiting a seal");
        let held = super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), want)
            .await
            .expect("the seat seeds from the transcript");
        let texts: Vec<String> = held.lock().messages().iter().map(text_of).collect();
        assert_eq!(
            texts,
            (0..3).map(|at| format!("turn {at}")).collect::<Vec<_>>(),
            "the transcript's own rows, in order",
        );
    }

    /// **A fold panic on the with-rows seal frame itself sheds the ring and
    /// its mark too.** The seal's rows never reach a copy at all; the next
    /// read settles and seeds from the transcript rather than refusing
    /// `AwaitsSeal` forever.
    #[tokio::test]
    async fn the_fold_recovers_a_panicked_seal_frame_whose_epoch_opened_with_rows() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(2);
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", &refs)
            .expect("the session's transcript");
        let state = Arc::new(a_budgeted_transport(&fleet, usize::MAX));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        let updates = fleet.workspace().subscribe_mirror();
        let _folding = crate::transport::spawn_fold_thread(Arc::clone(&state), updates)
            .expect("the fold thread starts");
        crate::transport::arm_fold_panic(seat.clone(), 1);
        fleet.emit(a_connect_for(&seat, vec![opens_turn_at(0)]));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while state.conversations.get(&seat).is_some() || !state.conversations.was_evicted(&seat) {
            assert!(tokio::time::Instant::now() < deadline, "the fold discarded the panicked seat");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(!state.surface.seat_epoch_opened_with_rows(&seat), "the mark is shed");
        assert_eq!(state.surface.seat_oldest_kept_seq(&seat), None, "and the ring is shed");
        assert_eq!(state.conversations.consumed_for(&seat), 0, "and the watermark is reset");
        super::catch_up(&state, &seat, 1, None)
            .await
            .expect("the next read settles instead of awaiting a seal");
        let held = super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), 1)
            .await
            .expect("the seat seeds from the transcript");
        let texts: Vec<String> = held.lock().messages().iter().map(text_of).collect();
        assert_eq!(
            texts,
            (0..2).map(|at| format!("turn {at}")).collect::<Vec<_>>(),
            "the transcript's own rows, in order",
        );
    }

    /// **A panicking replayed ring frame sheds the ring and seeds from the
    /// transcript.** The recovery path replays the ring's frames through the
    /// shared apply helper inside the fill's blocking task; a deterministic
    /// apply panic there would fail every read with `Failed` forever unless
    /// the fill catches it, sheds the ring, and lets the read fall back to
    /// the transcript seed.
    #[tokio::test]
    async fn the_fill_sheds_a_seat_whose_replayed_ring_frame_panics() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(3);
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", &refs)
            .expect("the session's transcript");
        let state = a_budgeted_transport(&fleet, usize::MAX);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        crate::transport::conversation::arm_panic_apply(&seat, 1);
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        fleet.emit(a_chat(&seat, opens_turn_at(1)));
        let want = state.surface.seat_next_seq(&seat).saturating_sub(1);
        assert_eq!(want, 1, "the seat minted one numbered frame");
        super::catch_up(&state, &seat, want, None)
            .await
            .expect("a panicking replayed frame must not fail the read");
        assert_eq!(
            state.surface.seat_oldest_kept_seq(&seat),
            None,
            "the ring is shed so the panicking frame cannot replay again",
        );
        let held = super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), want)
            .await
            .expect("the seat seeds from the transcript");
        let texts: Vec<String> = held.lock().messages().iter().map(text_of).collect();
        assert_eq!(
            texts,
            (0..3).map(|at| format!("turn {at}")).collect::<Vec<_>>(),
            "the transcript's own rows stand in for the shed ring",
        );
    }

    /// **An occupant-less copy cannot answer while a seal-with-rows is
    /// pending.** With the header naming the new occupant and the mark set,
    /// `conversation_for` and `awaits_seal_history` must use the strict
    /// `sealed_for` proof: the loose `holds_occupant` match would answer the
    /// stale occupant-less copy straight away instead of waiting for the seal
    /// to land.
    #[tokio::test]
    async fn an_occupant_less_copy_cannot_answer_while_a_seal_with_rows_is_pending() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let domain = fleet.workspace().domain_session_for(&seat).expect("the seat is registered");
        let next = forge_primitives::SessionId::new("0f3a5c6d-7e8f-4a9b-8c0d-1e2f3a4b5c6d");
        domain.lock().session_id = Some(next.clone());
        let state = a_budgeted_transport(&fleet, usize::MAX);
        let copy = state.conversations.insert(
            &seat,
            crate::transport::conversation::Conversation::new(vec![opens_turn_at(9)], 0, 0),
        );
        // Mint the seal with history but do not apply it: the mark is set and
        // the stale occupant-less copy is all the transport holds.
        fleet.emit(a_connect_for(&seat, vec![opens_turn_at(0)]));
        assert!(
            state.surface.seat_epoch_opened_with_rows(&seat),
            "the seal-with-rows minted its mark",
        );
        assert!(
            !super::copy_is_current(&state.surface, &seat, &copy, Some(&next)),
            "an occupant-less copy cannot prove the pending seal for the header's occupant",
        );
        assert!(
            super::awaits_seal_history(&state, &seat),
            "the stale occupant-less copy does not satisfy the pending seal",
        );
        let answered =
            super::conversation_for(&state, &seat, &mut super::OpenTimings::default(), 1).await;
        assert!(
            answered.is_none(),
            "the stale occupant-less copy must not answer while the seal is pending",
        );
    }

    /// A queued mid-turn prompt row, which the fold opens a turn on.
    fn queued_prompt_at(seq: u32) -> Message {
        a_frame(&format!(
            r#"{{"type":"user","uuid":"q-{seq}","session_id":"s","timestamp":"2026-10-24T09:00:{seq:02}.000000Z","message":{{"role":"user","content":[{{"type":"queued_command","prompt":"queued {seq}","commandMode":"prompt"}}]}}}}"#
        ))
    }

    /// The uuids a turn's frames carry, in served order.
    fn uuids_in(turn: &TurnWire) -> Vec<String> {
        turn.messages.iter().filter_map(|frame| frame["uuid"].as_str().map(str::to_owned)).collect()
    }

    /// **A turn end's span serves the same newest turn a page serves** for
    /// the rows it settled.
    #[test]
    fn settled_within_serves_the_turn_a_turn_end_settled() {
        let messages =
            vec![opens_turn_at(1), says(1), ends_turn(1), opens_turn_at(2), says(2), ends_turn(2)];
        let rendered = crate::transcript::render(&messages, false);
        let page = page_within(&messages, &rendered, 0, 0, None, 1, usize::MAX, "test", None);
        let settled = settled_within(&messages, &rendered, 0, 0, 3, 6, usize::MAX, None);

        assert_eq!(settled.len(), 1, "one turn for the completed span");
        assert_eq!(
            serde_json::to_value(&settled).expect("the served turns encode"),
            serde_json::to_value(&page.turns).expect("the page's turns encode"),
            "the delta serves the same newest turn the page serves for the same rows",
        );
    }

    /// **A queued prompt splits one CLI turn into two rendered turns**, and a
    /// span over both serves both in conversation order.
    #[test]
    fn settled_within_serves_two_turns_one_cli_turn_split_into() {
        let messages = vec![opens_turn_at(1), says(1), queued_prompt_at(2), says(2), ends_turn(2)];
        let rendered = crate::transcript::render(&messages, false);
        assert_eq!(rendered.turns.len(), 2, "precondition: the queued prompt opens a second turn");

        let settled = settled_within(&messages, &rendered, 0, 0, 0, 5, usize::MAX, None);

        assert_eq!(settled.len(), 2, "both turns the span touched are served");
        assert_eq!(opened_on(&settled[0]), "turn 1", "the older turn comes first");
        assert_eq!(
            uuids_in(&settled[1]).first().map(String::as_str),
            Some("q-2"),
            "and the queued prompt opens the newer turn",
        );
    }

    /// **Only the span's own rows of a rendered turn are served**: a turn
    /// that opened before the span contributes its rows from the span's start
    /// onward, still keyed as that rendered turn, and `to` clips a turn that
    /// runs past the span.
    #[test]
    fn settled_within_serves_only_the_spans_rows_of_the_open_turn_and_clips_at_to() {
        let messages = vec![
            opens_turn_at(1),
            says(1),
            ends_turn(1),
            opens_turn_at(2),
            says(2),
            says(3),
            ends_turn(2),
        ];
        let rendered = crate::transcript::render(&messages, false);

        let suffix = settled_within(&messages, &rendered, 0, 0, 4, 7, usize::MAX, None);
        assert_eq!(suffix.len(), 1, "only the spanning turn is served");
        assert_eq!(
            uuids_in(&suffix[0]),
            vec!["a-2".to_owned(), "a-3".to_owned(), "r-2".to_owned()],
            "the turn contributes only its rows inside the span, not the opening row before `from`",
        );
        assert_eq!(
            suffix[0].key.as_deref(),
            rendered.turns.last().and_then(|turn| turn.key.as_deref()),
            "and keeps the rendered turn's own key so the client attaches the suffix to it",
        );

        let clipped = settled_within(&messages, &rendered, 0, 0, 4, 5, usize::MAX, None);
        assert_eq!(clipped.len(), 1);
        assert_eq!(
            uuids_in(&clipped[0]),
            vec!["a-2".to_owned()],
            "a span ending mid-turn clips the turn at `to` as well",
        );
    }

    /// **A rendered turn spanning several Results serves each turn-end span
    /// only the rows added since the previous one.** `render` does not close a
    /// rendered turn on a Result, so a long agentic turn carries several
    /// turn-end frames; re-serving the whole turn for each would resend every
    /// earlier row up to the budget on every turn end.
    #[test]
    fn settled_within_serves_only_the_new_rows_of_a_multi_result_turn() {
        let messages = vec![
            opens_turn_at(1),
            says(1),
            ends_turn(1),
            says(2),
            ends_turn(2),
            says(3),
            ends_turn(3),
        ];
        let rendered = crate::transcript::render(&messages, false);
        assert_eq!(
            rendered.turns.len(),
            1,
            "precondition: the Results name one turn without opening a new one",
        );

        // Production renders a fresh fold at each build stage: after the first
        // Result, the fold holds only the rows up to it, then the rows up to
        // the next Result. Rendering each prefix is what shows the key stays
        // stable across suffix deltas.
        let through_first = &messages[..3];
        let rendered_first = crate::transcript::render(through_first, false);
        let through_second = &messages[..5];
        let rendered_second = crate::transcript::render(through_second, false);
        let through_third = &messages[..7];
        let rendered_third = crate::transcript::render(through_third, false);
        let first = settled_within(through_first, &rendered_first, 0, 0, 0, 3, usize::MAX, None);
        let second = settled_within(through_second, &rendered_second, 0, 0, 3, 5, usize::MAX, None);
        let third = settled_within(through_third, &rendered_third, 0, 0, 5, 7, usize::MAX, None);

        assert_eq!(
            uuids_in(&first[0]),
            vec!["u-1".to_owned(), "a-1".to_owned(), "r-1".to_owned()],
            "the first span serves the opening rows",
        );
        assert_eq!(
            uuids_in(&second[0]),
            vec!["a-2".to_owned(), "r-2".to_owned()],
            "the second span serves only the rows added since the first span's end",
        );
        assert_eq!(
            uuids_in(&third[0]),
            vec!["a-3".to_owned(), "r-3".to_owned()],
            "and the third only what the second did not have",
        );
        let first_key = first[0].key.clone();
        assert!(
            first_key.is_some(),
            "precondition: the rendered turn is keyed by its first Result"
        );
        assert_eq!(
            second[0].key, first_key,
            "the second stage's render keeps the first Result's key",
        );
        assert_eq!(third[0].key, first_key, "so the client attaches each suffix to the same turn");
        let all: Vec<String> =
            [first, second, third].iter().flat_map(|it| it.iter()).flat_map(uuids_in).collect();
        let unique: BTreeSet<String> = all.iter().cloned().collect();
        assert_eq!(all.len(), unique.len(), "the spans together serve every row exactly once");

        // Past a budget, a second span does not re-send rows the first span
        // already settled even when the rendered turn alone is over budget.
        let mut big = vec![opens_turn_at(1)];
        for at in 1..=30 {
            big.push(says(at));
        }
        big.push(ends_turn(1));
        let split = big.len();
        for at in 31..=60 {
            big.push(says(at));
        }
        big.push(ends_turn(2));
        let big_first_rendered = crate::transcript::render(&big[..split], false);
        let big_rendered = crate::transcript::render(&big, false);
        assert_eq!(big_rendered.turns.len(), 1, "precondition: one rendered turn over two Results");
        let budget = 8_000;
        let first_span =
            settled_within(&big[..split], &big_first_rendered, 0, 0, 0, split, budget, None);
        let second_span = settled_within(&big, &big_rendered, 0, 0, split, big.len(), budget, None);
        let first_uuids: BTreeSet<String> = first_span.iter().flat_map(uuids_in).collect();
        let second_uuids: Vec<String> = second_span.iter().flat_map(uuids_in).collect();
        assert!(!second_uuids.is_empty(), "precondition: the second span serves rows of its own");
        assert!(
            second_uuids.iter().all(|uuid| !first_uuids.contains(uuid)),
            "the second over-budget span serves only its own rows, never re-sending the first's",
        );
        assert!(
            wire_bytes(&second_span) <= budget,
            "and the second span still fits the budget: {} over {budget}",
            wire_bytes(&second_span),
        );
        assert_eq!(
            second_span.iter().map(|piece| piece.key.clone()).collect::<Vec<_>>(),
            first_span.iter().map(|piece| piece.key.clone()).collect::<Vec<_>>(),
            "both over-budget spans keep the rendered turn's key across their renders",
        );
    }

    /// **A counter run within a turn-end span folds to one frame**, the same
    /// fold a page serves, so the delta carries the summed growth once.
    #[test]
    fn settled_within_folds_a_counter_run() {
        let messages = vec![
            opens_turn(),
            counter(1, 10),
            counter(2, 20),
            counter(3, 5),
            says(4),
            ends_turn(5),
        ];
        let rendered = crate::transcript::render(&messages, false);
        let settled =
            settled_within(&messages, &rendered, 0, 0, 0, messages.len(), usize::MAX, None);
        let page = Page { turns: settled, cursor: None };
        assert_eq!(
            counters_on(&page),
            vec![(35, Some(3))],
            "the three counter frames fold into one summed frame, counting its run",
        );
    }

    /// **An over-budget turn is served as the page serves it**, disjoint
    /// newest pieces within the budget, and a record over the cap is bounded
    /// the same way.
    #[test]
    fn settled_within_splits_an_over_budget_turn_and_caps_records() {
        let mut messages = vec![opens_turn_at(1)];
        for at in 1..=60 {
            messages.push(says(at));
        }
        let rendered = crate::transcript::render(&messages, false);
        let end = messages.len();
        let full =
            page_within(&messages, &rendered, 0, 0, None, u32::MAX, usize::MAX, "test", None);
        let full_bytes = wire_bytes(&full.turns);
        assert_eq!(full.turns.len(), 1, "precondition: one turn");
        let budget = full_bytes / 4;

        let pieces = settled_within(&messages, &rendered, 0, 0, 0, end, budget, None);
        let page = page_within(&messages, &rendered, 0, 0, None, u32::MAX, budget, "test", None);

        assert_eq!(
            serde_json::to_value(&pieces).expect("pieces encode"),
            serde_json::to_value(&page.turns).expect("page turns encode"),
            "the delta serves the same over-budget piece the page serves",
        );
        assert!(!pieces.is_empty(), "an over-budget turn still serves its newest piece");
        assert!(
            wire_bytes(&pieces) <= budget,
            "the served piece fits the budget: {} bytes over {budget}",
            wire_bytes(&pieces),
        );
        let served: Vec<String> = pieces.iter().flat_map(uuids_in).collect();
        let unique: BTreeSet<String> = served.iter().cloned().collect();
        assert_eq!(served.len(), unique.len(), "the served frames are disjoint");
        let expected: Vec<String> = messages
            .iter()
            .filter_map(|message| {
                let frame = frame_of(message, message.session_id());
                frame["uuid"].as_str().map(str::to_owned)
            })
            .collect();
        assert_eq!(
            served,
            expected[expected.len() - served.len()..].to_vec(),
            "and are the newest suffix of the turn, in order",
        );
        assert!(served.len() < expected.len(), "the older frames are left for the live copy");

        // A `tool_use_result` over the cap crosses as the page's bounded record.
        let big = a_frame(&format!(
            r#"{{"type":"user","uuid":"big-1","session_id":"s","timestamp":"2026-10-24T09:00:00.000100Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"call-1","content":"ok"}}]}},"tool_use_result":{{"payload":"{}"}}}}"#,
            "x".repeat(20_000),
        ));
        let capped_messages = vec![opens_turn_at(1), big];
        let capped_rendered = crate::transcript::render(&capped_messages, false);
        let seat = fixture_seat();
        let settled = settled_within(
            &capped_messages,
            &capped_rendered,
            0,
            0,
            0,
            capped_messages.len(),
            usize::MAX,
            Some((1_024, &seat)),
        );
        let capped_page = page_within(
            &capped_messages,
            &capped_rendered,
            0,
            0,
            None,
            u32::MAX,
            usize::MAX,
            "test",
            Some((1_024, &seat)),
        );
        assert_eq!(
            serde_json::to_value(&settled).expect("the capped delta encodes"),
            serde_json::to_value(&capped_page.turns).expect("the capped page encodes"),
            "the capped record crosses as the page serves it",
        );
        let record = settled[0]
            .messages
            .iter()
            .find(|frame| frame["uuid"] == "big-1")
            .and_then(|frame| frame.get("tool_use_result"))
            .cloned()
            .expect("the big frame is served with its record");
        assert_eq!(record["omitted"], true, "an over-cap record is marked omitted: {record}");
        assert!(
            record["bytes"].as_u64().is_some_and(|bytes| bytes > 20_000),
            "and says how much it weighed: {record}",
        );

        // **An over-budget piece of a keyed turn keeps the rendered turn's
        // key** so the client attaches each piece to the turn it holds.
        let mut keyed = vec![opens_turn_at(1)];
        for at in 1..=40 {
            keyed.push(says(at));
        }
        keyed.push(ends_turn(1));
        let keyed_rendered = crate::transcript::render(&keyed, false);
        assert_eq!(keyed_rendered.turns.len(), 1, "precondition: one keyed turn");
        let turn_key = keyed_rendered.turns[0].key.clone();
        assert!(turn_key.is_some(), "precondition: the Result named the turn");
        let keyed_bytes = wire_bytes(
            &page_within(&keyed, &keyed_rendered, 0, 0, None, u32::MAX, usize::MAX, "test", None)
                .turns,
        );
        let keyed_pieces =
            settled_within(&keyed, &keyed_rendered, 0, 0, 0, keyed.len(), keyed_bytes / 3, None);
        assert!(!keyed_pieces.is_empty(), "a keyed over-budget turn serves its newest piece");
        assert!(
            keyed_pieces.iter().all(|piece| piece.key == turn_key),
            "every settled over-budget piece keeps the rendered turn's key: {:?}",
            keyed_pieces.iter().map(|piece| piece.key.clone()).collect::<Vec<_>>(),
        );
    }

    /// **The cut's dropped thinking debt rides the first counter the delta
    /// serves**, the same way a page pays it.
    #[test]
    fn settled_within_applies_the_dropped_thinking_debt_to_its_first_counter() {
        let messages = vec![opens_turn(), counter(1, 10), says(2)];
        let rendered = crate::transcript::render(&messages, true);

        let settled =
            settled_within(&messages, &rendered, 0, 1_000, 0, messages.len(), usize::MAX, None);
        let page = Page { turns: settled, cursor: None };

        assert_eq!(
            counters_on(&page),
            vec![(1_010, None)],
            "the cut's dropped growth rides the first counter the delta serves",
        );
    }

    /// **The folded-length measurement without cloned frames equals the
    /// probe-folded serialisation** for runs, stamped counters, leading
    /// counters, and plain frames.
    #[test]
    fn folded_len_matches_the_folded_serialisation() {
        let frames: Vec<Value> = vec![
            frame_of(&says(1), Some("s")),
            frame_of(&counter(1, 10), Some("s")),
            frame_of(&counter(2, 20), Some("s")),
            frame_of(&says(2), Some("s")),
            frame_of(&counter(3, 5), Some("s")),
        ];
        let probe = |slice: &[Value], key: Option<&str>| {
            let mut owned = slice.to_vec();
            fold_counters(&mut owned);
            wire_len(&TurnWire { key: key.map(str::to_owned), messages: owned })
        };
        for start in 0..frames.len() {
            assert_eq!(
                folded_len(&frames[start..], Some("turn-1")),
                probe(&frames[start..], Some("turn-1")),
                "folded length matches the probe for a slice starting at {start}",
            );
        }
        assert_eq!(folded_len(&frames, None), probe(&frames, None));
        let storm: Vec<Value> =
            (1..=4).map(|seq| frame_of(&counter(seq, i64::from(seq)), Some("s"))).collect();
        for start in 0..storm.len() {
            assert_eq!(
                folded_len(&storm[start..], None),
                probe(&storm[start..], None),
                "folded length matches for a leading counter run starting at {start}",
            );
        }
        assert_eq!(folded_len(&[], Some("k")), probe(&[], Some("k")));
    }

    /// **Only the span holding the newest turn's first counter pays the
    /// dropped thinking debt.** A rendered turn spanning two Results settles
    /// as two deltas; the debt belongs to the one that carries the turn's
    /// first counter, and the later span pays none and matches the page's
    /// rows.
    #[test]
    fn settled_within_pays_the_thinking_debt_only_on_the_span_holding_the_first_counter() {
        let messages = vec![
            opens_turn_at(1),
            counter_of(1, 10, Some("dispatch-1")),
            says(1),
            ends_turn(1),
            counter_of(2, 20, Some("dispatch-2")),
            says(2),
            ends_turn(2),
        ];
        let rendered = crate::transcript::render(&messages, false);
        assert_eq!(rendered.turns.len(), 1, "precondition: the two Results name one rendered turn");
        let debt = 1_000;

        let first = settled_within(&messages, &rendered, 0, debt, 0, 4, usize::MAX, None);
        assert_eq!(
            counters_on(&Page { turns: first, cursor: None }),
            vec![(1_010, None)],
            "the span holding the turn's first counter pays the debt",
        );

        let second = settled_within(&messages, &rendered, 0, debt, 4, 7, usize::MAX, None);
        assert_eq!(
            counters_on(&Page { turns: second.clone(), cursor: None }),
            vec![(20, None)],
            "the later span holds a counter but not the first, so it pays none",
        );
        let page =
            page_within(&messages, &rendered, 0, debt, None, u32::MAX, usize::MAX, "test", None);
        let span2_uuids = ["t-2", "a-2", "r-2"];
        let page_rows: Vec<serde_json::Value> = page.turns[0]
            .messages
            .iter()
            .filter(|frame| frame["uuid"].as_str().is_some_and(|uuid| span2_uuids.contains(&uuid)))
            .cloned()
            .collect();
        assert_eq!(
            serde_json::to_value(&second[0].messages).expect("the span's rows encode"),
            serde_json::to_value(&page_rows).expect("the page's rows encode"),
            "the later span's rows equal the page's rows for the same messages",
        );
    }

    /// An assistant row that makes one tool call, for the ending tests.
    fn tool_use_row(uuid: &str, call: &str, stamp: &str) -> Message {
        a_frame(&format!(
            r#"{{"type":"assistant","uuid":"{uuid}","session_id":"s","timestamp":"{stamp}","message":{{"id":"m-{uuid}","role":"assistant","model":"claude-opus-5","content":[{{"type":"tool_use","id":"{call}","name":"Bash","input":{{"command":"ls"}}}}]}}}}"#
        ))
    }

    /// The result row answering one tool call.
    fn tool_result_row(uuid: &str, call: &str, stamp: &str) -> Message {
        a_frame(&format!(
            r#"{{"type":"user","uuid":"{uuid}","session_id":"s","timestamp":"{stamp}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{call}","content":"ok"}}]}}}}"#
        ))
    }

    /// One task notice row, as the transcript persists it.
    fn task_notice_row(uuid: &str, call: &str, stamp: &str) -> Message {
        let text = format!(
            "<task-notification>\\n<tool-use-id>{call}</tool-use-id>\\n<status>completed</status>\\n\
             <summary>done</summary>\\n</task-notification>"
        );
        a_frame(&format!(
            r#"{{"type":"user","uuid":"{uuid}","session_id":"s","timestamp":"{stamp}","message":{{"role":"user","content":"{text}"}}}}"#
        ))
    }

    /// **A clipped snapshot carries exactly the endings its slice can use**,
    /// and its clipped turns and rows equal the page's turns for the same
    /// suffix: an ending whose row lies inside the span is remapped, one whose
    /// row is outside but whose call is inside the slice is carried into the
    /// call's turn, and one whose call is nowhere in the slice is dropped.
    #[test]
    fn settled_within_clips_turns_and_endings_like_the_page() {
        let messages = vec![
            opens_turn_at(1),
            task_notice_row("n-dropped", "call-dropped", "2026-10-24T09:00:00.000002Z"),
            task_notice_row("n-cross", "call-cross", "2026-10-24T09:00:00.000003Z"),
            opens_turn_at(4),
            tool_use_row("a-cross", "call-cross", "2026-10-24T09:00:00.000005Z"),
            tool_result_row("r-cross", "call-cross", "2026-10-24T09:00:00.000006Z"),
            opens_turn_at(7),
            tool_use_row("a-inside", "call-inside", "2026-10-24T09:00:00.000008Z"),
            tool_result_row("r-inside", "call-inside", "2026-10-24T09:00:00.000009Z"),
            task_notice_row("n-inside", "call-inside", "2026-10-24T09:00:00.000010Z"),
            says(10),
            ends_turn(11),
        ];
        let rendered = crate::transcript::render(&messages, false);
        let start = 3;
        let page = page_within(&messages, &rendered, 0, 0, None, 3, usize::MAX, "test", None);
        let settled =
            settled_within(&messages, &rendered, 0, 0, start, messages.len(), usize::MAX, None);
        assert_eq!(page.turns.len(), 3, "precondition: the suffix holds three rendered turns");
        assert_eq!(
            serde_json::to_value(&settled).expect("the settled turns encode"),
            serde_json::to_value(&page.turns).expect("the page turns encode"),
            "the clipped snapshot serves what the page serves for the same turns and endings",
        );
        assert!(
            settled.iter().any(|turn| endings_in(turn, "call-cross") == 1),
            "the ending whose row is outside the span rides the turn holding its call",
        );
        assert!(
            settled.iter().all(|turn| endings_in(turn, "call-dropped") == 0),
            "an ending whose call is outside the slice is not carried",
        );
        assert!(
            settled.iter().any(|turn| endings_in(turn, "call-inside") >= 1),
            "the ending whose row is inside the span is carried",
        );
    }

    /// **A span measured from a dropped window's base lands on the same rows
    /// a page cut from that window serves**, and the byte count used for
    /// budgets equals the bytes the serialised turn carries.
    #[test]
    fn settled_within_keeps_a_dropped_window_base_and_wire_len_matches_serialisation() {
        let messages = vec![opens_turn_at(1), says(1), ends_turn(1), opens_turn_at(2), says(2)];
        let rendered = crate::transcript::render(&messages, false);
        let dropped = 10;
        let settled = settled_within(
            &messages,
            &rendered,
            dropped,
            0,
            dropped,
            dropped + messages.len(),
            usize::MAX,
            None,
        );
        let page =
            page_within(&messages, &rendered, dropped, 0, None, u32::MAX, usize::MAX, "test", None);
        assert_eq!(
            serde_json::to_value(&settled).expect("settled encodes"),
            serde_json::to_value(&page.turns).expect("page encodes"),
            "the dropped base is subtracted once, so the clients' rows agree",
        );
        let sample = TurnWire {
            key: Some("key".to_owned()),
            messages: vec![serde_json::json!({"type": "user", "uuid": "u-1"})],
        };
        assert_eq!(
            wire_len(&sample),
            serde_json::to_string(&sample).expect("sample encodes").len() + 1,
            "the counting writer measures exactly what the serialised turn carries plus a newline",
        );
    }
}
