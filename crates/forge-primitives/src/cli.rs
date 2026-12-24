//! The CLI wire vocabulary: every shape the `claude` CLI defines and forge
//! mirrors.
//!
//! Direction rule: a `cli::*` file imports only `std`, `serde`, `serde_json`,
//! other `cli::*` modules, and `tracing` (the one recorded exception, below).
//! It never imports an app module.
//!
//! `tracing` is allowed at the decode and serialise sites that already warn:
//! `cli::content` on a content block with no `source`, and `cli::hooks::outputs`
//! on malformed hook output payloads. The warnings stay where they fire so the
//! behaviour does not change; they are the CLI subtree's only non-wire
//! dependency.

pub mod codec;
pub mod content;
pub mod control;
pub mod hooks;
pub mod image;
pub mod mcp_protocol;
pub mod messages;
pub mod options;
pub mod permission;
pub mod permissions;
pub mod public_types;
pub mod question;
pub mod runtime;
