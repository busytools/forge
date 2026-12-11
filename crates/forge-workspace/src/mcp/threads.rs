//! The in-project engine the `agents__*` family drives: the threads
//! facade and the spawn / despawn / update lifecycle behind it.
//!
//! Named for the family it grew out of. The tool surface itself is
//! [`crate::mcp::agents`], and the shared types live in [`crate::threads`],
//! beside the lifecycle they describe.

pub mod facade;
