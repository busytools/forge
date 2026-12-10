//! The orchestrator charter forge stamps onto every orchestrator spawn.
//!
//! **The embedded asset is the source of truth** (hard rule 28): a spawn
//! stamps these bytes onto the launch settings, so a change to the charter is
//! a change to this file and nothing else. The apply path lives in
//! `forge-workspace`.

/// Charter every orchestrator session is launched with.
pub const DEFAULT_ORCHESTRATOR_CHARTER: &str = include_str!("spawn/orchestrator_charter.md");
