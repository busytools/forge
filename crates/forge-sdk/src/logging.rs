//! Tracing target constants for forge-sdk.
//!
//! Same shape as `forge_agent::logging::targets` - keep target strings
//! consistent across crates so the subscriber's env-filter picks up
//! SDK-side logs under coherent prefixes.

pub mod targets {
    /// The reader-task that decodes stream-json frames coming back
    /// from the `claude` subprocess.
    pub const SDK_READER: &str = "sdk.reader";
    /// Bridge lifecycle events. Same target string the agent crate
    /// uses, so the subscriber's `bridge.lifecycle=debug` directive
    /// picks up SDK-side dispatch traces too.
    pub const BRIDGE_LIFECYCLE: &str = "bridge.lifecycle";
    /// `Subprocess::close` teardown records for a session's child:
    /// `subprocess_close_sigterm` (debug), `subprocess_sigterm_failed`,
    /// `subprocess_close_timeout` and `subprocess_close_kill_failed`
    /// (warn). The forge-server default log directives list
    /// `sdk.close=debug`, which keeps the debug record readable while the
    /// warn records already clear the `info` baseline.
    pub const SDK_CLOSE: &str = "sdk.close";
}
