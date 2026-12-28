//! Runtime view records: the shapes forge derives for a view from CLI data
//! (subagent cards, monitor records, session lifecycle, machine turns).

use serde::{Deserialize, Serialize};

use crate::messages::TaskUsage;

/// One sub-agent instance as a view draws its card: a `Task`/`Agent`
/// dispatch joined with the frames that ran under it.
///
/// The join itself is the core's (`forge_workspace::subagent_cards`); this
/// is the shape it crosses in, so a client draws the instance list rather
/// than folding one of its own from the raw frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentCard {
    /// What the instance is called: the roster's description for it, else
    /// the dispatch's own.
    pub name: String,
    /// The `tool_use` id of the dispatch that opened it, which is what lets
    /// a view join its cards to the chat row the call itself drew.
    pub dispatch_id: String,
    /// The agent type the dispatch named (e.g. `"general-purpose"`), which
    /// is the head's own word for what ran. `None` for a dispatch that
    /// named no type.
    pub agent_type: Option<String>,
    /// Whether the instance is still working.
    pub running: bool,
    /// Whether it ended badly: the row answering its dispatch errored, or
    /// the roster's own word for the ending was a failure. A view draws its
    /// cross from this rather than from the absence of `running`.
    pub failed: bool,
    /// Whether it runs in the background, outliving the turn that spawned
    /// it. From `is_backgrounded` on the roster frame, falling back to the
    /// dispatch's own `run_in_background`.
    pub backgrounded: bool,
    /// When it settled, in Unix milliseconds, when a frame stated an
    /// instant. `None` while it runs and for any ending that named none.
    pub ended_at_ms: Option<u64>,
    /// Every call the instance fired, of which [`Self::tail`] holds the
    /// most recent.
    pub calls: usize,
    /// The instance's most recent calls, oldest first.
    pub tail: Vec<SubagentCall>,
    /// The usage its last progress or notification frame reported.
    pub usage: Option<TaskUsage>,
}

/// One call in a card's tail: the tool, what it named, and how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCall {
    /// The CLI's own name for the tool (e.g. `"Bash"`).
    pub name: String,
    /// What the call names: the command it ran, the file it read.
    pub title: String,
    /// How the call ended. `Pending` while its result is out.
    pub status: SubagentCallStatus,
}

/// How one of an instance's calls ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Killed,
}

/// The machine turn running on a seat, which takes its composer away.
///
/// Both are turns the person did not start and cannot type into: forge's own
/// judgment prompt, and the CLI's compaction. A handoff outranks a compaction,
/// because it is the one that replaces the seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineTurn {
    Handoff,
    Compacting,
}

/// Lifecycle state of a session. `forge-workspace` derives one per
/// session for the roster a view reads, and one per thread for
/// `ThreadStatus::activity`. The two derivations are
/// independent and need not agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SessionLifecycleState {
    /// No subprocess yet; orchestrator exists conceptually but has never
    /// been spawned (or has been freed).
    #[default]
    Sleeping,
    /// Subprocess spawn in flight - between user click and first
    /// `Connected` event from the bridge.
    Spawning,
    /// Subprocess is alive with nothing working: no turn in flight, no
    /// prompt queued, no background work reported.
    Idle,
    /// Subprocess is working: a chat turn in flight, a prompt queued for
    /// the CLI, or background work the CLI reported.
    Running,
    /// Cannot proceed without a human - `forge-workspace` derives it
    /// for a session holding a pending interaction (permission prompt,
    /// `AskUserQuestion`, elicitation).
    Attention,
    /// Bridge is waiting on `/login` to complete before the session
    /// can be spawned.
    AuthRequired,
    /// Setup (or running) hit a fatal error - `ConnectionFailed`
    /// drove this. Bucket is dead but kept in the roster so the
    /// user can see the error banner.
    Failed,
    /// The seat's subprocess died while it was supposed to be up and
    /// the supervisor is between attempts. Nothing occupies the slot
    /// until one lands.
    Restarting,
    /// User triggered `/logout`. The bridge is down; user can start
    /// a new session via /new or by clicking another project.
    LoggedOut,
}

/// Lifecycle status of a Monitor (`Monitor` tool_use).
///
/// A view keeps a monitor section while any of its monitors is running:
/// once every one of them is terminal the set is dropped rather than left
/// standing empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorStatus {
    /// Monitor is active. Persistent monitors stay `Running` until
    /// TaskStop or session end; non-persistent monitors run until
    /// their `timeout_ms` expires or the watched command exits.
    Running,
    /// Monitor terminated via TaskStop / killed / clean exit.
    Stopped,
    /// Monitor completed cleanly (synonym for Stopped on the
    /// renderer; preserved as a distinct variant in case downstream
    /// callers want to disambiguate normal-exit from explicit-kill).
    Completed,
    /// Monitor's `timeout_ms` fired. Renderer surfaces a distinct
    /// `· timed out` badge so users see the failure mode at a glance.
    TimedOut,
}

impl MonitorStatus {
    /// Whether the monitor has finished, whichever way it ended.
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// One Monitor this session has running or has finished: the tool
/// call that started it, the CLI's task id once the wire names one,
/// and where it got to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MonitorRecord {
    /// `tool_use_id` of the `Monitor` tool call - the id every
    /// monitor surface is keyed by.
    pub tool_use_id: String,
    /// Task id the CLI assigned, from `task_started` or a
    /// `task_*` lifecycle message. `None` until one arrives, which
    /// is why a view's transitions key on it rather than the
    /// tool_use id.
    pub task_id: Option<String>,
    /// `tool_input.description` - the headline label.
    pub description: String,
    /// `tool_input.command` - the watched shell command.
    pub command: String,
    /// `tool_input.persistent` - whether the monitor outlives the
    /// event that triggered it.
    pub persistent: bool,
    /// `tool_input.timeout_ms` - zero when no explicit timeout.
    pub timeout_ms: u64,
    pub status: MonitorStatus,
    /// Path the watched command writes to, once `task_notification`
    /// names one. A view reads the file for the monitor's tail.
    pub output_file: Option<String>,
    /// When the task ended, from the `end_time` a `task_updated` patch
    /// carries. `None` while it runs and for any transition that
    /// stated no instant, which is why a view draws an age only when
    /// one is here rather than counting from the status.
    pub ended_at: Option<std::time::SystemTime>,
}
