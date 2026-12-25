//! `forge-agent` - drives one [`forge_sdk::Client`] and exposes a
//! channel-based [`Agent`] / [`AgentHandle`] surface to UI consumers.
//!
//! Public API: [`Agent::spawn`] returns an [`AgentHandle`] holding
//! `Sender<Command>`, a `take_events()` for the bridge's `AgentEvent`
//! stream, and direct-accessor passthroughs (config_dir,
//! settings_documents, oauth_*).
//!
//! `ForgeSdkBridge` is a `pub(crate)` implementation detail - Agent's
//! dispatcher task is the only caller.
//!
//! # Module layout
//!
//! - [`agent`] - `Agent::spawn` + `AgentHandle` (the public API).
//! - [`client`] - `AgentEvent` enum + supporting types.
//! - [`cloud`] - network-side state: oauth + cli usage fetchers.
//! - [`commands`] / [`session_lifecycle`] - bridge helpers consumed by
//!   the dispatcher and the workspace.
//! - `forge_sdk_worker` (crate-private) / [`tooling`] /
//!   [`user_interaction`] - internal implementation modules consumed by
//!   `agent`'s dispatcher and translator paths.
//!
//! The environment and on-disk user-data halves live in `forge-env` and
//! `forge-userdata`, each a crate the workspace also reads directly.

pub mod agent;
pub mod client;
pub mod cloud;
pub mod commands;
pub(crate) mod forge_sdk_bridge;
pub(crate) mod forge_sdk_worker;
pub mod logging;
pub mod session_lifecycle;
pub mod tooling;
pub mod translate;
pub mod user_interaction;

pub use agent::{Agent, AgentError, AgentHandle};
pub use client::{AgentEvent, SessionLaunchSettings};
pub use forge_primitives::permission::PermissionMode;

/// Point every session spawn this process makes at a mock binary, so a
/// cross-crate fixture can drive the real spawn path against a child it
/// controls; `None` restores the real one. Process-wide - see its own doc.
#[cfg(any(test, feature = "testing"))]
pub use forge_sdk_worker::set_test_sdk_binary;

#[cfg(any(test, feature = "testing"))]
pub use forge_sdk_worker::{
    documents_directory_prompt_for_testing, session_conduct_prompt_for_testing,
};

/// The messages a session's transcript holds and the compactions it
/// records. The same read the spawn performs, available for a session that
/// is already running.
///
/// **A view is not the only way to a running session's conversation any
/// more.** The socket's transport holds one it is seeded with by the session
/// task, so this read is for a consumer that has no such copy - a view
/// attaching late, or a fixture.
pub fn session_history(
    config_dir: &std::path::Path,
    session_id: &str,
    cwd: &str,
) -> forge_primitives::ConversationHistory {
    forge_sdk_worker::load_history_messages(config_dir, session_id, cwd, session_id)
}

/// [`session_history`] over the session's own rows only: sub-agent sidecars
/// are not opened or folded. The handoff brief takes this one, so it pays for
/// neither the frames nor the parse, and the cold page read (the cold-seat
/// seed) takes it too. A resume does not: it reads the folded history so the
/// agent cards seed, and the workspace strips the parented frames from the
/// history it hands the chat copy. An expanded dispatch row reads its own
/// sidecar through [`dispatch_sidecar_rows`].
pub fn session_history_main_thread(
    config_dir: &std::path::Path,
    session_id: &str,
    cwd: &str,
) -> forge_primitives::ConversationHistory {
    forge_sdk_worker::load_history_messages_main_thread(config_dir, session_id, cwd, session_id)
}

/// Whether a transcript row carries a frame, which is what tells a copy's
/// numbering from the file's when the frames the CLI never wrote are in it.
pub use forge_userdata::catalog::scan::has_a_transcript_row;

/// Read one dispatch's sidecar rows on demand for a cold seat.
pub use forge_userdata::catalog::scan::{DispatchSidecarRows, dispatch_sidecar_rows};

/// The rows of a session's transcript that sit strictly before `below`, for a
/// paging read that has walked below the window a conversation is kept in.
///
/// [`session_history`] is the whole file and answers what a session IS; this
/// is a page of it and answers what a page needs. `below` is the row the page
/// above stopped at - the id it carries and, once a read has seen it, the byte
/// it starts at - and `None` reads the file's own newest rows, which is the
/// walk's first ask on a window that holds no row to name.
pub fn transcript_rows(
    config_dir: &std::path::Path,
    session_id: &str,
    cwd: &str,
    below: Option<&forge_primitives::TranscriptAnchor>,
    rows: usize,
) -> Option<forge_primitives::TranscriptSpan> {
    let dir = if cwd.is_empty() { None } else { Some(cwd) };
    forge_userdata::catalog::scan::read_rows(config_dir, session_id, dir, below, rows)
}
