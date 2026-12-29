//! # forge-sdk
//!
//! A peer reference implementation in Rust of a client for Anthropic's
//! `claude` CLI. Spawns the binary as a subprocess and speaks
//! stream-json over stdio. Wire compatibility with the CLI is the only
//! hard external invariant; API shape is whatever serves
//! [`forge-agent`](https://github.com/busytools/forge/tree/main/crates/forge-agent)
//! (and through it the views) best.
//!
//! ## Design
//!
//! The SDK is a thin wrapper around the `claude` binary. All agentic
//! work - tool dispatch, conversation history, session persistence -
//! happens inside the CLI itself. This crate is responsible for:
//!
//! - Spawning the subprocess with the right flags.
//! - Parsing the stream-json output into typed Rust values.
//! - Serialising user messages into stream-json input.
//! - Bridging the `can_use_tool` callback (when enabled) across the wire.
//! - Transporting host-native tools: the host declares its tool catalogue in
//!   the initialize control request and answers `host_tool_call` requests.
//!   External MCP servers still ride `--mcp-config`.
//!
//! [`Client`] is `Clone`-able; all commands take `&self`. Internally
//! a reader task owns the subprocess after init, decodes lines,
//! dispatches inbound `control_request`s on detached tasks, and
//! routes outbound `control_response`s to per-request waiters.
//!
//! ## Minimal example
//!
//! ```no_run
//! # async fn example() -> anyhow::Result<()> {
//! use forge_sdk::{Client, OptionsBuilder};
//!
//! let options = OptionsBuilder::new().build();
//! let (client, mut events) = Client::spawn(options).await?;
//! client.send_user_message("hello").await?;
//! while let Some(item) = events.recv().await {
//!     let event = item?;
//!     println!("{event:?}");
//! }
//! client.disconnect().await?;
//! # Ok(()) }
//! ```

#![forbid(unsafe_code)]

pub mod argv;
mod client;
pub mod control;
mod error;
pub mod hooks;
pub mod host_tools;
pub(crate) mod logging;
mod options;
pub(crate) mod permissions;
pub mod request_id;
pub mod transport;

pub use client::{Client, ClientEvents, INIT_HANDSHAKE_TIMEOUT};
pub use error::Error;
pub use hooks::{
    BaseHookInput, HookCallback, HookContext, HookDecision, HookKind, Hooks, HooksBuilder,
    NotificationInput, PermissionRequestInput, PostToolUseFailureInput, PostToolUseInput,
    PreCompactInput, PreToolUseHookSpecificOutput, PreToolUseInput, StopInput, SubagentContext,
    SubagentStartInput, SubagentStopInput, UserPromptSubmitHookSpecificOutput,
    UserPromptSubmitInput,
};
pub use options::{Options, OptionsBuilder, PermissionMode, SystemPromptKind};
// The machine-local path helpers live in their own leaf; re-exported here
// for the callers that already depend on this crate. A crate that needs
// only the paths should depend on `forge-paths` directly.
pub use forge_paths::{config_dir_hash, config_dir_store_key, projects_dir_for};

/// Resolve forge's machine-local application-support directory
/// (`~/Library/Application Support/forge` on macOS,
/// `$XDG_DATA_HOME/forge` on Linux). Distinct from the `claude`
/// config dir: this holds forge's OWN per-machine state - the
/// diagnostics logs and the single-instance lock both live under
/// here, and it is never synced across machines.
///
/// The resolution lives in `forge-paths`; this wrapper answers this
/// crate's [`Error`] because that is the contract every fallible API
/// here states, and because callers that already depend on the sdk
/// read it that way.
///
/// # Errors
///
/// [`Error::Connection`] when none of the platform data, cache or home
/// directories resolve. Per the project's Hard Rule #14 there is no
/// `current_dir()` fallback - the path must not vary with the launch
/// directory.
pub fn app_support_dir() -> Result<std::path::PathBuf, Error> {
    forge_paths::app_support_dir()
        .map_err(|error| Error::Connection { reason: error.reason().to_owned() })
}
pub use permissions::CanUseToolCallback;
pub use transport::process::CLOSE_WAIT_TIMEOUT;

/// Convenient alias for `Result<T, forge_sdk::Error>`.
pub type Result<T, E = Error> = core::result::Result<T, E>;
