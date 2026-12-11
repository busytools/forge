//! Tracing targets for this crate's events.
//!
//! The values are unchanged from the ones `forge-agent` carried before the
//! split, and the modules that emit under an explicit `target:` literal keep
//! those literals byte for byte: the server's env-filter directives match on
//! these exact strings, and a crate move must not move the log target a
//! reader filters by (rule 16).

pub mod targets {
    pub const CATALOG_SCAN: &str = "agent.catalog_scan";
}
