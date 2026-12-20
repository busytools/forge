//! `forge-workspace` - multi-session orchestrator and view-facing
//! facade.
//!
//! Pools [`forge_agent::Agent`] instances behind a single
//! [`Workspace`] handle. One [`DomainSession`] per active session
//! holds workspace-internal routing metadata (`AgentHandle` slot,
//! claude-issued `session_id`, pending-interaction mailbox).
//! Operational state a view renders (lifecycle, cwd, turn state,
//! account info) stays on the view's side of the wire; workspace is a
//! thin proxy that reacts to `Command`s in and emits `SessionUpdate`s
//! out.
//! A per-session actor pumps events from `AgentHandle::take_events()`,
//! translates them into [`SessionUpdate`]s, and routes [`Command`]s
//! back.
//!
//! ## Communication contract
//!
//! The view ↔ workspace contract is **one entry point in each
//! direction**:
//!
//! - **view → workspace:** [`Workspace::dispatch`] takes a
//!   [`protocol::Command`]. One enum, one entry point.
//! - **workspace → view:** [`Workspace::subscribe_mirror`] and
//!   [`Workspace::subscribe_answerer`] return receivers for
//!   [`protocol::SessionUpdate`]. Every caller gets a stream of its own, so
//!   a second view attaches beside the first, and a stream carries what is
//!   emitted after it subscribes. The socket's own fold takes the mirror;
//!   each client takes the answering or mirror role it declared, through
//!   `ViewSurface::subscribe_client`. The role decides one thing: whether
//!   the browser and terminal hand-offs may raise on that subscriber.
//!
//! No callback hooks, and no state shared between a view and the core. A view
//! does not hold an
//! `Arc<AgentHandle>`: every outbound call goes through
//! `Workspace::dispatch(Command)`; query-style refreshes
//! (`refresh_context_usage`, `refresh_mcp_snapshot`)
//! and direct accessors (`settings_documents`,
//! `project_memory_path`, `config_dir_for`) live as
//! inherent methods on [`Workspace`]. The handle stays on the
//! workspace's [`DomainSession`].
//!
//! ## Facade scope (intentionally thin)
//!
//! The MVVM boundary between a view and the core crates is enforced at
//! the **dependency graph** level: no view depends on `forge-agent`,
//! `forge-env` or `forge-userdata`; everything routes through
//! forge-workspace. The workspace exposes those crates' submodules
//! verbatim via pass-through `pub use` (see the `env`, `tooling`,
//! `translate`, `user_interaction` and `userdata` modules below). Types
//! reached through them are *defined* in the owning crate - the workspace
//! just exposes them under the workspace name so a view can keep its dep
//! graph clean.

mod account_cache;
mod account_loader;
mod agents;
mod ask_sources;
pub mod bench;
mod biometric;
pub mod board;
pub mod browser;
pub mod catalogue;
pub mod chase;
mod config;
pub mod conversation_turns;
pub mod conversation_window;
#[cfg(test)]
mod cron_host_tests;
mod crons;
use forge_dictate::host as dictate;
pub mod documents;
mod domain_session;
pub mod drive;
pub mod envelope;
mod error;
pub mod file_index;
mod gotify;
mod handoff;
mod healing;
pub mod hub;
pub mod install;
pub mod launch_settings;
pub(crate) mod mcp;
/// The host side of the MCP families whose tools live elsewhere - in
/// `forge-tools` (settings, documents), `forge-browser` and
/// `forge-terminal`: each file implements its family's facade trait over
/// this workspace. The tools, the traits and their mocks live with the
/// family; only the code that reads forge's own state stays here.
mod mcp_host;
pub mod output_tail;
mod parked;
mod peers;
pub mod progress;
pub mod prompt;
pub mod protocol;
mod provider_probe;
mod review;
mod session_task;
pub mod settings;
mod settings_ask;
mod settings_write;
mod single_instance;
mod slack;
mod spawn;
pub mod store;
pub mod subagent_cards;
mod systemone;
mod target;
mod tasks;
pub mod terminal;
#[cfg(test)]
pub(crate) mod test_capture;
mod threads;
pub mod tts;
mod update_fanout;
mod vault_host;
mod views;
pub mod voice;
pub mod work;
mod workspace;

/// Fixtures another crate's tests drive: records emitted through the same
/// sites production uses, so a log-filter test cannot pass on a target the
/// site does not carry.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    /// Emit one Slack delivery-class record through the delivery path's own
    /// emitter, so a log-filter test reads it under the default directives.
    pub fn emit_a_slack_delivery_class() {
        crate::spawn::record_slack_delivery_class(
            "acme",
            "forge",
            Some("a"),
            "C1",
            forge_tools::slack::DeliveryClass::MixedBlock,
            false,
        );
    }
}

pub use agents::{agent_path, agents_dir, install_agents};
pub use dictate::{
    DictateAxes, DictateBind, DictateFailure, DictateMode, DictateModel, DictateModelState,
    DictateOverrideUpdate, DictateOverrides, DictateRole, DictateSettings, DictateSnapshot,
};
pub use domain_session::{ContextUsage, DomainSession, McpServers, TurnLiveness, liveness_of};
pub use error::WorkspaceError;
pub use forge_gateway::{LoadingState, UsageFetchStatus};
// The shipped assets' tables reach boot and the installer through this
// facade, so forge-server reads them under the workspace's name.
pub use forge_skills::{
    ShippedAgent, ShippedSkill, retired_skills, shipped_agents, shipped_skills,
};
// The normalizer's prompt axes reach a view only through this
// re-export: no view depends on a forge-dictate crate of its own.
pub use forge_dictate::normalize::{Context, Structure, Styling};
#[cfg(any(test, feature = "testing"))]
pub use handoff::log_brief_built_for_test;
pub use handoff::{
    InstallOutcome, RetireOutcome, install_skill, retire_skill, skill_dir, skill_path,
};
pub use protocol::{
    Command, DictateOutcome, DispatchError, FileDecl, LifecycleSource, NoticeSeverity,
    PromptSource, PromptState, QueueEnding, SessionUpdate, TurnErrorClass,
};
pub use target::{ProjectKey, SessionSlot, SessionTarget};
pub use tts::{TtsSettings, TtsSnapshot, TtsView};

pub use forge_tools::vault::VaultState;
pub use update_fanout::{ConversationEvictor, SeatFillWindow, SeatUpdate, SeatWindowFront};
pub use vault_host::VaultClaim;
pub use views::{
    AccountGatewayView, AccountLoadingRow, AccountPoolView, AccountUsageView, ProjectView,
    SessionView,
};
#[cfg(any(test, feature = "testing"))]
pub use workspace::testing::set_seat_ring_cap;
pub use workspace::{
    BootWaveTarget, DocumentAccess, ORCHESTRATOR_RESTART_NOTE, PendingInteractionKind,
    PricingFetch, PricingFetcher, PromptDisposition, SessionChipInfo, SessionChipState,
    SettingsSaveError, Workspace,
};

// MCP (agents / peers / threads) public surface. The `mcp` module
// itself is crate-private now; these flat re-exports expose only the
// types production consumers (views) need to read off
// `SessionUpdate` payloads. The `testing`-feature block below adds the
// extra surface the `forge-test-harness` integration tests need (MCP
// server builders, mock facades, the caller-key resolver).
pub use forge_tools::cron::schedule::next_fire_after;
pub use gotify::GotifyNotification;
pub use peers::{MessageId, WrappedKind, WrappedPrompt};
pub use threads::{LiveThreadState, ThreadEntry};

// Re-export forge-agent types that public surface returns, so
// callers can write `use forge_workspace::AgentHandle` if they
// prefer.
pub use forge_agent::AgentHandle;
pub use forge_agent::client::Engine;
pub use forge_agent::client::SessionLaunchSettings;
pub use forge_agent::has_a_transcript_row;
pub use forge_agent::session_history;
pub use forge_agent::session_history_main_thread;
pub use forge_agent::transcript_rows;

// Re-export the agent, environment and user-data sub-surfaces the server
// reads, kept as a pass-through so its callers reach them through the
// workspace rather than a direct `forge-agent` / `forge-env` /
// `forge-userdata` dep. Most types here are themselves re-exports from
// `forge_primitives`; the modules also surface helper functions and
// network fetchers that genuinely live in those three crates.
pub use config::{BrowserSettings, ConfigReload};
pub mod env {
    pub mod cli_version {
        pub use forge_env::cli_version::*;
    }
    pub mod config_watch {
        pub use forge_env::config_watch::*;
    }
    pub mod documents {
        pub use forge_env::documents::*;
    }
    pub mod evidence {
        pub use forge_env::evidence::*;
    }
    pub mod file_index {
        pub use forge_env::file_index::*;
    }
    pub mod git_diff {
        pub use forge_env::git_diff::*;
    }
    pub mod path_lookup {
        pub use forge_env::path_lookup::*;
    }
    pub mod processes {
        pub use forge_env::processes::*;
    }
    pub mod timezone {
        pub use forge_env::timezone::*;
    }
}
pub mod logging {
    // One target set, composed from the crates that emit under it: the
    // agent's bridge records, the environment probes and the user-data
    // scan each name their own constants, so the strings their sites emit
    // under and the strings the subscriber filters on are the same values.
    pub mod targets {
        pub use forge_agent::logging::targets::*;
        pub use forge_env::logging::targets::*;
        pub use forge_userdata::logging::targets::*;
    }
}
pub mod tooling {
    pub use forge_agent::tooling::*;
}
pub mod translate {
    pub use forge_agent::translate::*;
}
// The engine client's own budgets a host derives its waits from: the spawn's
// init handshake and the child's close wait. Re-exported so a caller that
// reads the workspace (the server's headless tests) never needs a direct
// `forge-sdk` dependency.
pub use forge_sdk::{CLOSE_WAIT_TIMEOUT, INIT_HANDSHAKE_TIMEOUT};
/// Pass-through for the agent's typed tool-input parsers
/// (`AskUserQuestion`, `Monitor`), which the server reads when folding
/// a tool call into the block a view draws.
pub mod user_interaction {
    pub use forge_agent::user_interaction::*;
}
pub mod userdata {
    pub use forge_userdata::*;
}
pub use forge_primitives::background::BackgroundTask;
pub use forge_primitives::permission::PermissionMode;
pub use forge_primitives::runtime::RuntimeSessionState;

// MCP test-harness re-exports. `forge-test-harness` integration tests
// drive the threads MCP server directly against a mock facade; that
// requires the server-builder and the facade trait / mock to be
// visible cross-crate. Gating on `testing` keeps them out of
// production builds.
#[cfg(feature = "testing")]
pub use mcp::agents::build_server as build_agents_server;
#[cfg(feature = "testing")]
pub use mcp::peers::facade::MockWorkspaceFacade;
pub use mcp::threads::facade::ORCHESTRATOR_LABEL;
#[cfg(feature = "testing")]
pub use mcp::threads::facade::{CallerProject, MockThreadFacade, ThreadFacade};
#[cfg(feature = "testing")]
pub use peers::{PeerLiveness, PeerStatus};
