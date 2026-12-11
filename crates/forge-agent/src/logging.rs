//! Tracing target constants used by the agent's bridge code. Strings
//! stay consistent with the server's `logging::targets` so the
//! subscriber's env-filter picks up agent-side logs.

pub mod targets {
    pub const APP_INPUT: &str = "app.input";
    pub const APP_PERMISSION: &str = "app.permission";
    pub const BRIDGE_LIFECYCLE: &str = "bridge.lifecycle";
    pub const SERVICE_STATUS: &str = "agent.service_status";
}
