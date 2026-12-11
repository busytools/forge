//! User-data state on disk. Settings, sessions catalog, memory,
//! plugins, slash commands, MCP config - anything forge reads or writes
//! in a Claude config dir outside a live SDK session.

pub mod catalog;
pub mod memory;
pub mod plugins;
pub mod settings;
pub mod transcripts;

pub mod logging;
pub(crate) mod replay;
