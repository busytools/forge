//! Plugin inventory + CLI-action wire shapes. `SessionUpdate`
//! variants carry these directly; loaders (`refresh_inventory`,
//! the `claude plugin` shell-out, etc.) live in
//! `forge_agent::userdata::plugins`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;

/// A plugin's `claude plugin details` projection: the always-on token
/// cost every session pays for the plugin being installed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginDetails {
    pub token_cost_always_on: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginCapability {
    Skill,
    Mcp,
}

impl PluginCapability {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Skill => "SKILL",
            Self::Mcp => "MCP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstalledPluginEntry {
    pub id: String,
    pub version: Option<String>,
    pub scope: String,
    pub enabled: bool,
    pub installed_at: Option<String>,
    pub last_updated: Option<String>,
    pub project_path: Option<String>,
    pub capability: PluginCapability,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MarketplaceEntry {
    pub plugin_id: String,
    pub name: String,
    pub description: Option<String>,
    pub marketplace_name: Option<String>,
    pub version: Option<String>,
    pub install_count: Option<u64>,
    pub source: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MarketplaceSourceEntry {
    pub name: String,
    pub source: Option<String>,
    pub repo: Option<String>,
    /// On-disk clone or directory the CLI maintains for this
    /// marketplace; a git-backed one has a HEAD the update path records.
    pub install_location: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginsInventorySnapshot {
    pub installed: Vec<InstalledPluginEntry>,
    pub marketplace: Vec<MarketplaceEntry>,
    pub marketplaces: Vec<MarketplaceSourceEntry>,
    /// Per-plugin component inventory read off disk by the catalog
    /// scan (`forge_agent::userdata::plugins::components`); empty when
    /// the producer does not scan.
    pub components: Vec<PluginComponents>,
    /// Marketplace load health for the Extensions page; empty when the
    /// producer does not scan.
    pub marketplace_health: Vec<MarketplaceHealth>,
    /// Token cost for the plugins the producer fetched details for,
    /// stamped with the version the cost was fetched FOR - an update
    /// landing mid-fetch must not pin the old cost under the new
    /// version's key. The producer decides the fetch set.
    pub token_costs: BTreeMap<String, (String, PluginDetails)>,
}

/// Per-plugin component inventory read straight off disk (the plugin
/// cache plus marketplace manifests). Produced by the scan in
/// `forge_agent::userdata::plugins::components`; one entry per
/// registered plugin, per plugin a manifest or the cache names, and one
/// per marketplace whose manifest failed to load.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginComponents {
    /// Full installed id (`name@marketplace`).
    pub plugin: String,
    pub marketplace: String,
    /// Version of the installed copy, from the plugin registry.
    pub version: Option<String>,
    pub installed: bool,
    /// Every registry entry for the plugin is enabled. False for an
    /// uninstalled plugin.
    pub enabled: bool,
    /// The registry marks the install as an auto-installed dependency.
    pub auto: bool,
    /// Latest version the marketplace manifest declares.
    pub available_version: Option<String>,
    pub skills: Vec<String>,
    pub agents: Vec<String>,
    pub commands: Vec<String>,
    /// Hook trigger events (`SessionStart`, ...), from hooks.json.
    pub hooks: Vec<String>,
    /// The plugin ships `.mcp.json`.
    pub mcp: bool,
    /// LSP servers the marketplace manifest declares: server key to
    /// the binary command it launches.
    pub lsp_servers: BTreeMap<String, String>,
    /// Why the row could not load: a registered install whose dir is
    /// gone, unreadable, or absent from the registry entry, or a
    /// marketplace whose manifest failed to load.
    pub load_error: Option<String>,
}

/// One marketplace's on-disk health for the Extensions page.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MarketplaceHealth {
    pub name: String,
    pub source: String,
    /// Plugin count in the marketplace's manifest; 0 when it cannot
    /// load.
    pub available: usize,
    /// Why the marketplace could not load: no clone recorded on disk,
    /// no manifest found in the clone, a manifest that cannot be read
    /// or cannot be parsed, or the registry error carried onto every
    /// clone row.
    pub load_error: Option<String>,
    pub install_location: PathBuf,
    /// The registry's installLocation sits outside the config dir.
    pub drifted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginsCliActionSuccess {
    pub snapshot: PluginsInventorySnapshot,
    pub message: String,
    pub claude_path: PathBuf,
}

/// Lifecycle of one row in a plugin update run or update check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginRunRowStatus {
    /// Queued for the run, not started yet.
    Queued,
    /// The `claude plugin update` call is in flight.
    Updating,
    /// Installed version moved.
    Updated,
    /// No change to install.
    AlreadyCurrent,
    /// The update call failed.
    Failed,
    /// The run left this entry alone. Nothing in this tree produces it; the
    /// variant is part of the run-report vocabulary the socket carries.
    Skipped,
    /// Check-only: the marketplace reports a different version.
    UpdateAvailable,
}

/// One row of a section-level update run or check report, carried to
/// the pane through `SessionUpdate`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginUpdateRunRow {
    pub plugin_id: String,
    pub scope: String,
    /// Working directory this row's `claude plugin update` runs in;
    /// project/local scope entries update from their own project.
    pub cwd_raw: String,
    pub marketplace: String,
    pub status: PluginRunRowStatus,
    pub installed_version: Option<String>,
    pub available_version: Option<String>,
    /// The failure text for `Failed`, or the reason for `Skipped`.
    pub detail: Option<String>,
}

impl PluginUpdateRunRow {
    /// A row queued from an installed entry.
    pub fn queued(
        plugin_id: String,
        scope: String,
        cwd_raw: String,
        installed_version: Option<String>,
    ) -> Self {
        Self {
            marketplace: plugin_marketplace(&plugin_id).to_owned(),
            plugin_id,
            scope,
            cwd_raw,
            status: PluginRunRowStatus::Queued,
            installed_version,
            available_version: None,
            detail: None,
        }
    }
}

/// A section-level update run or check report: the rows and whether it
/// has finished. Progress updates replace the whole run each time so
/// the pane never reconciles partial state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginUpdateRun {
    pub trigger: PluginUpdateTrigger,
    pub finished: bool,
    pub rows: Vec<PluginUpdateRunRow>,
}

impl PluginUpdateRun {
    pub fn summary(&self) -> String {
        let mut updated = 0;
        let mut failed = 0;
        let mut current = 0;
        let mut available = 0;
        for row in &self.rows {
            match row.status {
                PluginRunRowStatus::Updated => updated += 1,
                PluginRunRowStatus::Failed => failed += 1,
                PluginRunRowStatus::AlreadyCurrent => current += 1,
                PluginRunRowStatus::UpdateAvailable => available += 1,
                _ => {}
            }
        }
        if updated > 0 || failed > 0 {
            format!("{updated} updated, {failed} failed, {current} current")
        } else if available > 0 {
            format!("{available} update(s) available")
        } else {
            "all current".to_owned()
        }
    }

    /// Rows that landed successfully - the "done" side of the
    /// Extensions page's batch counter.
    pub fn finished_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| {
                matches!(
                    row.status,
                    PluginRunRowStatus::Updated | PluginRunRowStatus::AlreadyCurrent
                )
            })
            .count()
    }
}

/// The CLI marker printed when an update finds nothing to do.
const ALREADY_CURRENT_MARKER: &str = "is already at the latest version";

/// Classify one update call from the CLI's output and the observed
/// version change. The CLI exits 0 on some failures, so neither
/// signal alone decides: the marker means current, a version change
/// means updated, and anything else - including a silent exit 0 - is
/// a failure whose detail is the output tail. Failures that exit
/// non-zero never reach here: the runner reports them as errors.
pub fn classify_update_row(
    plugin_id: &str,
    scope: &str,
    version_before: Option<&str>,
    version_after: Option<&str>,
    output: &str,
) -> PluginUpdateRunRow {
    let mut row = PluginUpdateRunRow::queued(
        plugin_id.to_owned(),
        scope.to_owned(),
        String::new(),
        version_before.map(str::to_owned),
    );
    row.installed_version = version_after.map(str::to_owned);
    row.status = if output.contains(ALREADY_CURRENT_MARKER) {
        PluginRunRowStatus::AlreadyCurrent
    } else if version_before != version_after {
        PluginRunRowStatus::Updated
    } else {
        row.detail = Some(output_tail(output));
        PluginRunRowStatus::Failed
    };
    row
}

/// The last line of CLI output worth showing, trimmed. Long failure
/// prose clips so a report row stays one line.
fn output_tail(output: &str) -> String {
    let line = output.lines().rev().find(|line| !line.trim().is_empty());
    let line = line.unwrap_or_default().trim();
    if line.chars().count() > 120 {
        let cut: String = line.chars().take(117).collect();
        format!("{cut}...")
    } else {
        line.to_owned()
    }
}

/// The marketplace part of an installed id (`name@marketplace`), empty
/// when the id carries none.
pub fn plugin_marketplace(id: &str) -> &str {
    id.split_once('@').map_or("", |(_, marketplace)| marketplace)
}

/// An installed entry whose marketplace copy reports a different
/// version - the "check for updates" result, reported without
/// applying anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginUpdateAvailability {
    pub plugin_id: String,
    pub scope: String,
    pub marketplace: String,
    pub installed_version: Option<String>,
    pub available_version: Option<String>,
}

/// Diff the installed list against the marketplace catalog. One row
/// per installed entry; an entry with no marketplace copy of a
/// different version is absent.
pub fn update_availability(
    installed: &[InstalledPluginEntry],
    marketplace: &[MarketplaceEntry],
) -> Vec<PluginUpdateAvailability> {
    installed
        .iter()
        .filter_map(|entry| {
            let available = marketplace
                .iter()
                .find(|candidate| candidate.plugin_id == entry.id)
                .and_then(|candidate| candidate.version.clone())?;
            if Some(&available) == entry.version.as_ref() {
                return None;
            }
            Some(PluginUpdateAvailability {
                marketplace: plugin_marketplace(&entry.id).to_owned(),
                plugin_id: entry.id.clone(),
                scope: entry.scope.clone(),
                installed_version: entry.version.clone(),
                available_version: Some(available),
            })
        })
        .collect()
}

/// What forge remembers after a plugin moved. `marketplace_ref_before`
/// is the marketplace clone's HEAD before the update; `cwd_raw` is the
/// directory the update ran in, recorded on the history row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginUpdateRecord {
    pub plugin_id: String,
    pub marketplace: String,
    pub scope: String,
    #[serde(default)]
    pub cwd_raw: String,
    pub from_version: Option<String>,
    pub to_version: Option<String>,
    pub marketplace_ref_before: Option<String>,
    pub updated_at: String,
    pub trigger: PluginUpdateTrigger,
}

/// What started a plugin update run: a manual action by the reader. Every
/// run a current forge produces is [`Self::Manual`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginUpdateTrigger {
    Manual,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed_entry(id: &str, version: Option<&str>) -> InstalledPluginEntry {
        InstalledPluginEntry {
            id: id.to_owned(),
            version: version.map(str::to_owned),
            scope: "user".to_owned(),
            enabled: true,
            installed_at: None,
            last_updated: None,
            project_path: None,
            capability: PluginCapability::Skill,
        }
    }

    fn marketplace_entry(plugin_id: &str, version: Option<&str>) -> MarketplaceEntry {
        MarketplaceEntry {
            plugin_id: plugin_id.to_owned(),
            name: "hello".to_owned(),
            description: None,
            marketplace_name: None,
            version: version.map(str::to_owned),
            install_count: None,
            source: None,
        }
    }

    #[test]
    fn marketplace_parses_from_installed_id() {
        assert_eq!(plugin_marketplace("pensive@claude-night-market"), "claude-night-market");
        assert_eq!(plugin_marketplace("skills-dir-plugin"), "");
    }

    #[test]
    fn update_outcome_classifies_from_output_and_versions() {
        let updated = classify_update_row(
            "hello@probe-market",
            "user",
            Some("0.2.0"),
            Some("0.3.0"),
            "Plugin \"hello\" updated from 0.2.0 to 0.3.0 for scope user.",
        );
        assert_eq!(updated.status, PluginRunRowStatus::Updated);
        assert_eq!(updated.marketplace, "probe-market");
        assert_eq!(updated.installed_version.as_deref(), Some("0.3.0"));

        let current = classify_update_row(
            "hello@probe-market",
            "user",
            Some("0.2.0"),
            Some("0.2.0"),
            "hello is already at the latest version (0.2.0).",
        );
        assert_eq!(current.status, PluginRunRowStatus::AlreadyCurrent);

        // Probed CLI behaviour: a missing plugin exits 0 with failure
        // prose and no version change. That reads as failed, never as
        // current.
        let exit_zero_failure = classify_update_row(
            "hello@probe-market",
            "user",
            Some("0.2.0"),
            Some("0.2.0"),
            "✘ Failed to update plugin \"hello\": Plugin \"hello\" not found",
        );
        assert_eq!(exit_zero_failure.status, PluginRunRowStatus::Failed);
        assert!(
            exit_zero_failure.detail.as_deref().is_some_and(|detail| detail.contains("not found")),
            "the failure prose is the row detail"
        );

        // An empty success output with an unchanged version is
        // undecidable and reads as failed; the runner no longer
        // produces it (it always hands over the CLI's output).
        let silent_failure =
            classify_update_row("hello@probe-market", "user", Some("0.2.0"), Some("0.2.0"), "");
        assert_eq!(silent_failure.status, PluginRunRowStatus::Failed);
    }

    #[test]
    fn run_summary_counts_rows_by_status() {
        let run = PluginUpdateRun {
            trigger: PluginUpdateTrigger::Manual,
            finished: true,
            rows: vec![
                queued_row_with_status("a@probe-market", PluginRunRowStatus::Updated),
                queued_row_with_status("b@probe-market", PluginRunRowStatus::Failed),
                queued_row_with_status("c@probe-market", PluginRunRowStatus::AlreadyCurrent),
            ],
        };
        assert_eq!(run.summary(), "1 updated, 1 failed, 1 current");
    }

    fn queued_row_with_status(id: &str, status: PluginRunRowStatus) -> PluginUpdateRunRow {
        let mut row = PluginUpdateRunRow::queued(
            id.to_owned(),
            "user".to_owned(),
            String::new(),
            Some("1.0.0".to_owned()),
        );
        row.status = status;
        row
    }

    #[test]
    fn update_availability_reports_version_divergence_only() {
        let installed = vec![
            installed_entry("hello@probe-market", Some("0.2.0")),
            installed_entry("stale@probe-market", Some("1.0.0")),
            installed_entry("absent@probe-market", Some("1.0.0")),
        ];
        let marketplace = vec![
            marketplace_entry("hello@probe-market", Some("0.2.0")),
            marketplace_entry("stale@probe-market", Some("1.1.0")),
        ];

        let rows = update_availability(&installed, &marketplace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].plugin_id, "stale@probe-market");
        assert_eq!(rows[0].installed_version.as_deref(), Some("1.0.0"));
        assert_eq!(rows[0].available_version.as_deref(), Some("1.1.0"));
        assert_eq!(rows[0].marketplace, "probe-market");
    }
}
