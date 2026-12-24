//! Control-protocol messages exchanged over the main stream-json stdio channel.
//!
//! These carry out-of-band requests that the SDK must answer synchronously,
//! such as permission checks (`can_use_tool`). The shapes here mirror what
//! the CLI emits on that channel, observed rather than specified.
//!
//! The types live in forge-primitives' `control` module; this module
//! re-exports them so existing `forge_sdk::control::*` paths keep working.

pub use forge_primitives::control::{
    AllowBehavior, ControlRequest, ControlRequestKind, ControlRequestType, ControlResponse,
    ControlResponseKind, ControlResponseType,
};
