//! The cross-project engine the `agents__*` family drives: the narrow
//! workspace-state surface its cross-project calls need.
//!
//! Named for the family it grew out of. The tool surface itself is
//! [`crate::mcp::agents`], and the wire types the family shares with the
//! in-project engine live in [`crate::peers`], beside their producers.

pub mod facade;
