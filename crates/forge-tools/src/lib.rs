//! `forge-tools` - one module per integration, inbound or outbound, plus the
//! host-native tool families that own their own tools.
//!
//! Each module owns the network client, payload mapping and matching rules
//! for one integration, and the moved families own their tools and held asks
//! too - Gotify's tools still live in the workspace. The cron module owns the
//! durable schedule set and the policy over it. What a module needs from its
//! host arrives through the
//! ports that module declares, implemented by forge-workspace - Gotify's
//! [`GotifyHost`](gotify::GotifyHost), the vault family's
//! [`vault::VaultHost`] and [`vault::VaultEmit`], the Slack family's
//! [`slack::SlackStore`], [`slack::SlackEmit`] and
//! [`slack::facade::SlackFacadeHost`], the cron family's
//! [`cron::CronStore`], [`cron::CronEmit`], [`cron::CronHost`] and
//! [`cron::facade::CronFacadeHost`] - so each module stays transport +
//! mapping and is testable offline.
//!
//! Two of the small families moved out of the workspace with their facades:
//! [`settings`] and [`documents`]. Each is a
//! [`native::host::HostToolProvider`] over a facade trait its host implements,
//! the same seam cron, Slack and vault use, so a family never depends on the
//! CLI subprocess crate. The other families live with the crate that owns
//! them: `forge-browser`'s `tools` module (the browser crate is not a leaf),
//! and `forge-terminal`'s and `forge-system-one`'s (leaves but for their seam
//! crates); `review` and `voice` stay in the workspace until their own crates
//! land.
//!
//! [`native`] is the seam for the tools the engine runs in-process:
//! [`native::host`] carries the host-native tool seam
//! ([`native::host::HostToolProvider`]) that the settings, documents, cron,
//! Slack and vault families declare their catalogue through. The moved
//! families own their descriptions, validation, execution and formatting
//! behind a host port, and the connector keeps the permission gate, the
//! hooks and the session wiring. LSP, the web tools, Monitor, TaskStop,
//! Skill, EnterWorktree and ExitWorktree and the file tools (Read, Write,
//! Edit, NotebookEdit, Glob and Grep) are the moved families there today,
//! beside `native::bash`, which carries the Bash gate's command-analysis
//! seam (its parser, AST classifier and removal guard host-free and called
//! directly by the connector's Bash gate, its path-gate answers arriving
//! through a host port), the Bash tool body behind its own host port, and
//! the `bashEditDiff` engine behind `BashEditDiffHost` (its
//! `reference_read_only_command` helpers exposed for the connector's Bash
//! permission analyzer); the port's sandbox, shell-task registry, and the
//! Bash child's process spawn and child environment stay connector-side.
//! The small tools `native::report_findings` (ReportFindings),
//! `native::repair` (the streamed tool-input repair behind `RepairHost`),
//! `native::result_persist` (the result persistence behind
//! `ResultPersistHost`) and `native::messaging` (SendMessage and ListAgents
//! behind `MessagingHost`) are exposed there for the connector, along with
//! `native::registry` (the built-in tool definitions data, the name tables
//! and the `--tools` grammar); the connector has not adopted them yet.
//!
//! Four integrations exist today, and there is still deliberately no generic
//! connector trait: the ports differ because what each integration needs
//! differs.

pub mod cron;
pub mod documents;
pub mod gotify;
pub mod native;
pub mod settings;
pub mod slack;
#[cfg(test)]
pub(crate) mod test_support;
pub mod vault;
