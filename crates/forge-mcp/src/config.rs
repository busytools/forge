//! The external MCP client's configuration surface: the protocol and connect
//! constants, the connect budget and environment reads, project and user
//! server config loading, status rows, config normalization and equality, the
//! server policy, transport selection, headers helper types and the
//! `McpHost` connect seam.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use forge_primitives::public_types::{McpServerConnectionStatus, McpServerInfo, McpServerStatus};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::client::{RefreshRow, list_all_tools};
use crate::control::staged::{control_display_name, control_sanitize};
use crate::control::{control_policy_config, decode_uri_component, helper_of_mut};
use crate::host::{AllowRule, Host, Mode, SettingsView, TrustState};
use crate::skills::sanitize_unicode_value;
use crate::support::{
    DeepJson, Numeric, clone_deep, drop_deep, expand_env_vars_with, js_to_number_value, js_trim,
    js_truthy, js_value_text, json_text, node_error, node_error_no_path, numeric_value, utf16_len,
};
use crate::tools::{
    ToolsChanged, ToolsChangedGate, ToolsChangedNotice, matching_servers,
    run_tools_changed_supervisor, tools_capability_advertised, wire_name,
};
use crate::transport::schema::apply_tool_schema_gates;
use crate::transport::stdio::join_close_workers;
use crate::transport::{
    ConnectionStatus, LaunchConnector, McpServer, ReadyCallback, ServerSpec, Transport,
    connect_failure, connect_transport, connect_transport_within_queued, server_commands,
};

/// The MCP protocol version the reference's client requests.
pub(crate) const PROTOCOL_VERSION: &str = "2025-11-25";

/// The revision its streamable-HTTP client probes with `server/discover`
/// before falling back to `initialize`.
pub(crate) const DISCOVER_VERSION: &str = "2026-07-28";

/// The reference's version rule: a negotiated protocol version is the modern
/// 2026 era (`>= 2026-07-28`).
pub(crate) fn modern_protocol(version: Option<&str>) -> bool {
    version.is_some_and(|version| version >= DISCOVER_VERSION)
}

/// The version-negotiation probe id: the reference's probe name on a fresh
/// connection is `server-discover-probe-1`.
pub(crate) const DISCOVER_PROBE_ID: &str = "server-discover-probe-1";

/// A DiscoverResult's `_meta` carries the server's identity under this key,
/// which the modern era's status row reports as `serverInfo`.
pub(crate) const SERVER_INFO_META: &str = "io.modelcontextprotocol/serverInfo";

/// The key an acknowledged `subscriptions/listen` notification names its
/// subscription under in `params._meta`
/// (`io.modelcontextprotocol/subscriptionId`).
pub(crate) const SUBSCRIPTION_ID_META: &str = "io.modelcontextprotocol/subscriptionId";

/// The reference's client identity.
pub(crate) const CLIENT_INFO: &str = r#"{"name":"forge","title":"Forge","version":""}"#;

/// The MCP connect budget from `MCP_TIMEOUT` when it is set and positive
/// (clamped to the platform's millisecond ceiling), else 30 s.
pub(crate) fn connect_budget(host: &Host) -> ConnectBudget {
    connect_budget_from(host.settings().env_value("MCP_TIMEOUT").as_deref())
}

/// The reference's connect-budget value: the `MCP_TIMEOUT` env-int schema
/// (its numeric reader), a positive check, then the clamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ConnectBudget {
    pub(crate) duration: Duration,
    pub(crate) millis: f64,
}

impl ConnectBudget {
    pub(crate) const DEFAULT: Self = Self { duration: Duration::from_secs(30), millis: 30_000.0 };
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is positive and clamped to i32::MAX milliseconds, so the microsecond count is a positive integer"
)]
pub(crate) fn connect_budget_from(value: Option<&str>) -> ConnectBudget {
    let millis = value.and_then(|raw| match numeric_value(raw) {
        Numeric::Value(number) if number.is_finite() && number > 0.0 => Some(number),
        _ => None,
    });
    let Some(millis) = millis else {
        return ConnectBudget::DEFAULT;
    };
    let millis = millis.min(f64::from(i32::MAX));
    ConnectBudget { duration: Duration::from_micros((millis * 1000.0).round() as u64), millis }
}

/// The reference's listen timeout: the timeout the auto-era connect hands its
/// client, `max(connect budget - 5000, floor(connect budget / 3))`. The
/// connect-time `subscriptions/listen` request and ack wait run under it, so
/// an unacknowledged listen gives up and the connect proceeds without a
/// subscription before the whole-connect race fails it.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the budget is positive and clamped, so both halves of the max are non-negative"
)]
pub(crate) fn modern_listen_timeout(budget: ConnectBudget) -> Duration {
    let millis = (budget.millis - 5000.0).max((budget.millis / 3.0).floor());
    Duration::from_micros((millis * 1000.0).round() as u64)
}

/// JS `Number(text)` for the shapes the reference accepts; `None` is `NaN`.
pub(crate) fn js_number(text: &str) -> Option<f64> {
    let text = js_trim(text);
    if text.is_empty() {
        return Some(0.0);
    }
    // JS's Infinity keyword is case-sensitive: `Number("infinity")` is NaN.
    if text == "Infinity" || text == "+Infinity" {
        return Some(f64::INFINITY);
    }
    if text == "-Infinity" {
        return Some(f64::NEG_INFINITY);
    }
    // A radix prefix takes NO sign in JS: `Number("+0x10")` and
    // `Number("-0x10")` are NaN (measured 2026-11-21).
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(digits) = text.strip_prefix(prefix) {
            return radix_value(digits, radix);
        }
    }
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, text.strip_prefix('+').unwrap_or(text)),
    };
    // Rust's parser accepts the `inf`/`infinity`/`nan` words case-insensitively
    // where JS accepts only the exact `Infinity` keyword; a decimal literal's
    // overflow (`1e999`) is Infinity in JS too, so only a stray letter is a
    // refusal.
    if rest
        .chars()
        .any(|character| character.is_ascii_alphabetic() && character != 'e' && character != 'E')
    {
        return None;
    }
    rest.parse::<f64>().ok().map(|value| sign * value)
}

/// A prefixed JS number: the digits as an integer, then a rounded f64 for a
/// value past u128 (JS rounds the same way).
#[allow(
    clippy::cast_precision_loss,
    reason = "a radix literal past u128 rounds to the nearest f64 exactly as JS Number does"
)]
pub(crate) fn radix_value(digits: &str, radix: u32) -> Option<f64> {
    // JS allows no sign inside a radix literal (`Number("0x+10")` is NaN),
    // though Rust's parser accepts one.
    if digits.starts_with('+') || digits.starts_with('-') {
        return None;
    }
    if let Ok(value) = u128::from_str_radix(digits, radix) {
        return Some(value as f64);
    }
    let mut value = 0.0_f64;
    let mut any = false;
    for character in digits.chars() {
        value = value * f64::from(radix) + f64::from(character.to_digit(radix)?);
        any = true;
    }
    any.then_some(value)
}

/// A JS number as JS `String` renders it: integers without a decimal point.
pub(crate) fn js_number_string(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e21 {
        format!("{number:.0}")
    } else {
        format!("{number}")
    }
}

/// One environment variable parsed as the reference's env-int schema: its
/// numeric reader (scientific literals and thousands-grouped ints read
/// exactly, anything else through `parseInt`'s leading-integer rule), finite,
/// and at least `min`. A value that fails any check reads as unset.
pub(crate) fn env_int(host: &Host, name: &str, min: Option<f64>) -> Option<f64> {
    let raw = host.settings().env_value(name)?;
    let Numeric::Value(number) = numeric_value(&raw) else {
        return None;
    };
    if !number.is_finite() || min.is_some_and(|min| number < min) {
        return None;
    }
    Some(number)
}

/// Local (stdio) server connect pool size from
/// `MCP_SERVER_CONNECTION_BATCH_SIZE` (int min 1), else 3.
pub(crate) fn local_connection_batch_size(host: &Host) -> usize {
    connection_batch_size(host, "MCP_SERVER_CONNECTION_BATCH_SIZE", 3)
}

/// Remote server connect pool size from `MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE`
/// (int min 1), else 20.
pub(crate) fn remote_connection_batch_size(host: &Host) -> usize {
    connection_batch_size(host, "MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE", 20)
}

/// One environment variable read as the reference's `triBool`: an explicit
/// true or false spelling, `None` for anything else.
pub(crate) fn env_tri_bool(host: &Host, name: &str) -> Option<bool> {
    let raw = host.settings().env_value(name)?;
    let lower = raw.trim().to_lowercase();
    if ["1", "true", "yes", "on"].contains(&lower.as_str()) {
        Some(true)
    } else if ["0", "false", "no", "off"].contains(&lower.as_str()) {
        Some(false)
    } else {
        None
    }
}

/// The `MCP_CONNECT_TIMEOUT_MS` wait bound for the startup connect wait, a
/// positive number clamped to 2147483647, else 5000 ms.
pub(crate) fn connect_wait_budget(host: &Host) -> Duration {
    let millis = env_int(host, "MCP_CONNECT_TIMEOUT_MS", None)
        .filter(|millis| *millis > 0.0)
        .map_or(5000.0, |millis| millis.min(MAX_TOOL_TIMEOUT_MS));
    millis_duration(millis)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "the value is at least 1 and checked against the usize bound before the cast; the bound itself loses precision as f64"
)]
pub(crate) fn connection_batch_size(host: &Host, name: &str, default: usize) -> usize {
    env_int(host, name, Some(1.0)).map_or(default, |limit| {
        if limit >= usize::MAX as f64 { usize::MAX } else { limit.floor() as usize }
    })
}

/// The transports the reference pools under the local batch size.
pub(crate) fn local_mcp_transport(transport: &Transport) -> bool {
    matches!(transport, Transport::Stdio { .. })
}

/// Runs `run` over `items` with at most `limit` futures in flight at once, as
/// the reference's `p-map` concurrency pool does.
pub(crate) async fn pool_each<T, F, Fut>(items: Vec<T>, limit: usize, run: F)
where
    F: Fn(T) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let limit = limit.max(1);
    futures_util::stream::iter(items.into_iter().map(run))
        .buffer_unordered(limit)
        .for_each(|()| async {})
        .await;
}

/// The reference's default per-call tool timeout: 1e8 ms.
pub(crate) const DEFAULT_TOOL_TIMEOUT_MS: f64 = 100_000_000.0;
/// The reference's timeout ceiling.
pub(crate) const MAX_TOOL_TIMEOUT_MS: f64 = 2_147_483_647.0;

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "callers pass a non-negative finite millisecond count"
)]
pub(crate) fn millis_duration(millis: f64) -> Duration {
    Duration::from_micros((millis * 1000.0).round() as u64)
}

fn timeout_sentence(name: &str, budget: ConnectBudget) -> String {
    format!(
        "MCP server \"{name}\" connection timed out after {}ms",
        js_number_string(budget.millis)
    )
}

/// The reference's source gates on the session's server set: the
/// `userSettings` source must be enabled for the user-config read to read the
/// user config's `mcpServers`, the `projectSettings` source must be enabled
/// for the project-config read to read `.mcp.json` at all, and a server whose
/// name an enabled settings source lists in `disabledMcpjsonServers` is
/// rejected, so the engine's server set excludes it and no status row names it
/// (measured 2026-12-06 and 2026-12-07 on the reference).
#[derive(Clone, Debug, Default)]
pub struct ProjectMcpFilters {
    /// Whether the user settings source is among the enabled
    /// `--setting-sources`.
    pub user_source_enabled: bool,
    /// Whether the project settings source is among the enabled
    /// `--setting-sources`.
    pub source_enabled: bool,
    /// The merged settings' `disabledMcpjsonServers` entries.
    pub disabled: Vec<String>,
}

impl ProjectMcpFilters {
    pub fn from_settings(host: &Host, settings: &dyn SettingsView) -> Self {
        Self {
            user_source_enabled: host.settings().source_enabled("userSettings"),
            source_enabled: host.settings().project_settings_enabled(),
            disabled: match settings.get("disabledMcpjsonServers") {
                Some(Value::Array(entries)) => entries
                    .into_iter()
                    .filter_map(|entry| entry.as_str().map(str::to_owned))
                    .collect(),
                _ => Vec::new(),
            },
        }
    }

    /// The reference compares the sanitised spellings, so `bad.server` and
    /// `bad_server` name the same server here.
    fn rejects(&self, name: &str) -> bool {
        let sanitized = sanitized_server_name(name);
        self.disabled.iter().any(|entry| sanitized_server_name(entry) == sanitized)
    }
}

/// Every character outside `[A-Za-z0-9_-]` becomes `_`.
pub(crate) fn sanitized_server_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// The `mcp_status` rows for the servers configured in the project scope.
///
/// Rows come from project `.mcp.json` configs and carry the shallow schema
/// projection; a host-supplied deep `config` from `mcp_set_servers` appears
/// only in [`McpHost::status_rows_all`] and [`McpHost::status_rows_live`].
/// On those host-row surfaces serialize returned rows with
/// [`crate::support::json_array_text`] (or a single row with
/// [`crate::support::json_text`]) and release them with
/// [`crate::support::drop_deep`] on `Value::Array(rows)`; do not call
/// `serde_json::to_string` on a deep row or let one drop on a small stack.
pub fn status_rows(host: &Host, cwd: &Path, filters: &ProjectMcpFilters) -> Vec<Value> {
    serialize_status_rows(status_rows_typed(host, cwd, filters))
}

pub(crate) fn status_rows_typed(
    host: &Host,
    cwd: &Path,
    filters: &ProjectMcpFilters,
) -> Vec<McpServerStatus> {
    // With the project source not among the enabled setting sources the
    // reference reads no `.mcp.json` at all, so it lists nothing.
    if !filters.source_enabled {
        return Vec::new();
    }
    let disabled = host.settings().disabled_mcp_servers(cwd);
    status_rows_typed_with(host, cwd, &disabled, filters)
}

/// The project `.mcp.json` paths that apply to `base`: the project-config
/// root (`--project-config-root` when given, else `base`) and every ancestor
/// up to but excluding the filesystem root, root-most first. The reference's
/// project-config walk walks the path as given and merges root-most to deepest
/// (measured 2026-12-15).
pub(crate) fn project_config_paths(host: &Host, base: &Path) -> Vec<PathBuf> {
    let start = host.settings().project_config_root(base);
    let mut paths = Vec::new();
    let mut current = start.as_path();
    while let Some(parent) = current.parent() {
        paths.push(current.join(".mcp.json"));
        current = parent;
    }
    paths.reverse();
    paths
}

pub(crate) fn status_rows_typed_with(
    host: &Host,
    cwd: &Path,
    disabled: &[String],
    filters: &ProjectMcpFilters,
) -> Vec<McpServerStatus> {
    // Every ancestor `.mcp.json` is validated independently and merged
    // root-most first: an invalid entry is dropped before the merge and a
    // deeper same-named valid entry overrides the earlier one in place
    // (matching the reference's `Object.assign`, measured 2026-12-15).
    let mut merged = Map::new();
    let mut dropped: Vec<Value> = Vec::new();
    for path in project_config_paths(host, cwd) {
        // An existing file that cannot be read is not an absent config;
        // skip it rather than dropping the other paths' servers.
        let Ok(text) = host.settings().read_config_text(&path) else {
            continue;
        };
        let Some(mut value) = host.settings().parse_config_document(&text) else {
            continue;
        };
        let servers = match value.get_mut("mcpServers") {
            Some(Value::Object(map)) => std::mem::take(map),
            _ => Map::new(),
        };
        drop_deep(value);
        for (name, config) in servers {
            // A rejected project server is not in the reference's session
            // set, so `mcp_status` lists no row for it at all (measured
            // 2026-12-06); an entry the schema rejects is skipped before the
            // merge too.
            if filters.rejects(&name) || schema_rejection(&config).is_some() {
                dropped.push(config);
                continue;
            }
            if let Some(previous) = merged.insert(name, config) {
                dropped.push(previous);
            }
        }
    }
    let mut rows: Vec<McpServerStatus> = merged
        .iter()
        .filter_map(|(name, config)| row(name, config, disabled.contains(name)))
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    drop_deep(Value::Array(dropped));
    drop_deep(Value::Object(merged));
    rows
}

fn row(name: &str, config: &Value, disabled: bool) -> Option<McpServerStatus> {
    // An entry the schema rejects is skipped entirely (measured 2026-11-21);
    // a valid entry whose variant reports no config (a WebSocket server)
    // still gets its row, with the `config` field absent.
    if schema_rejection(config).is_some() {
        return None;
    }
    let status = if disabled {
        McpServerConnectionStatus::Disabled
    } else {
        McpServerConnectionStatus::Pending
    };
    Some(McpServerStatus {
        name: name.to_owned(),
        status,
        config: configured_config(config),
        scope: Some("project".to_owned()),
        source: Some("project".to_owned()),
        ..McpServerStatus::default()
    })
}

/// The raw configured project entry for `name` from the `.mcp.json` walk,
/// validated like `status_rows`/`load` but kept unprojected: the control
/// refusals resolve a configured server that is not a live row (strict/safe
/// mode or a persisted-disabled one), with the config a WebSocket entry's
/// status row loses.
pub(crate) fn configured_project_entry(
    host: &Host,
    project_dir: &Path,
    filters: &ProjectMcpFilters,
    name: &str,
) -> Option<DeepJson> {
    if !filters.source_enabled {
        return None;
    }
    let mut selected: Option<DeepJson> = None;
    for path in project_config_paths(host, project_dir) {
        let Ok(text) = host.settings().read_config_text(&path) else {
            continue;
        };
        let Some(mut value) = host.settings().parse_config_document(&text) else {
            continue;
        };
        // Take the servers map out of the document so the entry is moved
        // rather than cloned and the document's remainder is released
        // iteratively.
        let mut servers = match value.get_mut("mcpServers") {
            Some(Value::Object(map)) => std::mem::take(map),
            _ => Map::new(),
        };
        drop_deep(value);
        let entry = servers.remove(name);
        drop_deep(Value::Object(servers));
        if let Some(entry) = entry {
            // A rejected or schema-invalid entry never enters the session
            // set; a valid deeper entry overrides an earlier one in place.
            if !filters.rejects(name) && schema_rejection(&entry).is_none() {
                let (expanded, _) = expand_config_entry(host, &entry);
                if let Some(previous) = selected.replace(expanded) {
                    drop(previous);
                }
            }
            drop_deep(entry);
        }
    }
    selected
}

/// The raw configured user-scope entry for `name` from the global config's
/// `mcpServers`, validated like `load`: skipped when the user settings source
/// is not enabled. `--strict-mcp-config` does not gate this lookup: the
/// reference's config lookup is gated on the user settings source, not on
/// strict, so the control refusals still resolve a user-scope server under
/// strict (measured 2.1.280). The control refusals use it for a
/// configured server no live row holds (a persisted-disabled user server).
pub(crate) fn configured_user_entry(
    host: &Host,
    config_dir: Option<&Path>,
    filters: &ProjectMcpFilters,
    name: &str,
) -> Option<DeepJson> {
    if !filters.user_source_enabled {
        return None;
    }
    let config_dir = config_dir?;
    let mut document = read_config_silent(host, &host.settings().global_config_in(config_dir))?;
    // Take the servers map out of the document so the entry is moved rather
    // than cloned and the document's remainder is released iteratively.
    let mut servers = match document.get_mut("mcpServers") {
        Some(Value::Object(map)) => std::mem::take(map),
        _ => Map::new(),
    };
    drop_deep(document);
    let entry = servers.remove(name);
    drop_deep(Value::Object(servers));
    let entry = entry?;
    if schema_rejection(&entry).is_some() {
        drop_deep(entry);
        return None;
    }
    let (expanded, _) = expand_config_entry(host, &entry);
    drop_deep(entry);
    Some(expanded)
}

/// The configured entry the control oracles resolve for `name`: the
/// reference's config lookup skips an unapproved project entry (its
/// project-approval gate) and continues to the user scope. Returns the source
/// label (`"project"` or
/// `"user"`) and the expanded entry as a [`DeepJson`]; a caller keeps that
/// handle alive across [`McpHost::connect_configured_server`] and passes
/// [`DeepJson::value`] to it (the handle's copies and drops are iterative, so
/// a deep unknown key stays stack-safe).
pub fn configured_known_entry(
    host: &Host,
    cwd: &Path,
    project_dir: &Path,
    config_dir: Option<&Path>,
    filters: &ProjectMcpFilters,
    name: &str,
) -> Option<(&'static str, DeepJson)> {
    if host.settings().project_mcp_servers_approved(cwd)
        && let Some(config) = configured_project_entry(host, project_dir, filters, name)
    {
        return Some(("project", config));
    }
    configured_user_entry(host, config_dir, filters, name).map(|config| ("user", config))
}

/// Serializes status rows built from the shared wire types into the JSON
/// objects this crate's row surfaces carry.
pub(crate) fn serialize_status_rows(rows: Vec<McpServerStatus>) -> Vec<Value> {
    rows.into_iter().filter_map(|row| serde_json::to_value(row).ok()).collect()
}

/// A status row plus the initialize handshake's raw `serverInfo` object and
/// the connected server's raw tool entries.
///
/// `McpServerStatus.server_info` is the typed name/version view, which drops
/// extra keys (title, icons) and a version-less object; the reference
/// normalizes the handshake object through the reference SDK's
/// `Implementation` schema. `tools` for a connected row carries the
/// reference-shaped tool entries rather than the typed `McpToolInfo` list.
pub(crate) struct StatusEntry {
    pub(crate) row: McpServerStatus,
    pub(crate) raw_server_info: Option<Value>,
    pub(crate) raw_tools: Option<Vec<Value>>,
}

/// The wire spelling of a connection status (`kebab-case`, matching the
/// shared type's serde form).
fn connection_status_name(status: McpServerConnectionStatus) -> &'static str {
    match status {
        McpServerConnectionStatus::Connected => "connected",
        McpServerConnectionStatus::Failed => "failed",
        McpServerConnectionStatus::NeedsAuth => "needs-auth",
        McpServerConnectionStatus::Pending => "pending",
        McpServerConnectionStatus::Disabled => "disabled",
    }
}

/// Serializes one status entry into the row object this crate's surfaces
/// carry, keeping the reference's key order
/// (`name,status,serverInfo,error,config,scope,source,tools`), the normalized
/// handshake `serverInfo`, and the reference-shaped tool entries for a
/// connected row.
///
/// The row is assembled field by field and its `config` value is moved into
/// the output rather than converted through serde: a dynamic config can hold
/// an unknown key or `args` tens of thousands of levels deep, which a
/// recursive serialization or clone would overflow the stack on.
#[allow(clippy::needless_pass_by_value, reason = "the serializer takes the owned status entry")]
pub(crate) fn serialize_status_entry(entry: StatusEntry) -> Option<Value> {
    let StatusEntry { mut row, raw_server_info, raw_tools } = entry;
    let mut output = Map::new();
    output.insert("name".to_owned(), Value::String(row.name));
    output
        .insert("status".to_owned(), Value::String(connection_status_name(row.status).to_owned()));
    if let Some(raw) = raw_server_info {
        if let Some(normalized) = normalize_server_info(&raw) {
            output.insert("serverInfo".to_owned(), normalized);
        }
        drop_deep(raw);
    } else if let Some(info) = row.server_info.take() {
        let mut value = Map::new();
        value.insert("name".to_owned(), Value::String(info.name));
        value.insert("version".to_owned(), Value::String(info.version));
        output.insert("serverInfo".to_owned(), Value::Object(value));
    }
    if let Some(error) = row.error.take() {
        output.insert("error".to_owned(), Value::String(error));
    }
    if let Some(config) = row.config.take() {
        output.insert("config".to_owned(), config);
    }
    if let Some(scope) = row.scope.take() {
        output.insert("scope".to_owned(), Value::String(scope));
    }
    if let Some(source) = row.source.take() {
        output.insert("source".to_owned(), Value::String(source));
    }
    if let Some(tools) = raw_tools {
        output.insert("tools".to_owned(), Value::Array(tools));
    }
    Some(Value::Object(output))
}

/// The connection state a status row reports for this crate's internal state.
pub(crate) fn connection_status(status: ConnectionStatus) -> McpServerConnectionStatus {
    match status {
        ConnectionStatus::Connected => McpServerConnectionStatus::Connected,
        ConnectionStatus::Failed => McpServerConnectionStatus::Failed,
        ConnectionStatus::NeedsAuth => McpServerConnectionStatus::NeedsAuth,
        ConnectionStatus::Disabled => McpServerConnectionStatus::Disabled,
        ConnectionStatus::Pending | ConnectionStatus::Cached => McpServerConnectionStatus::Pending,
    }
}

/// The initialize handshake's `serverInfo` as the shared wire type.
pub(crate) fn status_server_info(info: &Value) -> Option<McpServerInfo> {
    serde_json::from_value(info.clone()).ok()
}

/// The initialize handshake's `serverInfo` normalized through the reference
/// SDK's `Implementation` schema: `{name, title?, icons?, version,
/// websiteUrl?, description?}`, unknown keys stripped and fields in schema
/// order. `None` when the schema rejects the object.
pub(crate) fn normalize_server_info(info: &Value) -> Option<Value> {
    let info = info.as_object()?;
    let name = info.get("name")?.as_str()?;
    let version = info.get("version")?.as_str()?;
    let mut normalized = Map::new();
    normalized.insert("name".to_owned(), Value::String(name.to_owned()));
    if let Some(title) = info.get("title") {
        normalized.insert("title".to_owned(), Value::String(title.as_str()?.to_owned()));
    }
    if let Some(icons) = info.get("icons") {
        let icons = icons.as_array()?.iter().map(normalize_icon).collect::<Option<Vec<_>>>()?;
        normalized.insert("icons".to_owned(), Value::Array(icons));
    }
    normalized.insert("version".to_owned(), Value::String(version.to_owned()));
    if let Some(website_url) = info.get("websiteUrl") {
        normalized.insert("websiteUrl".to_owned(), Value::String(website_url.as_str()?.to_owned()));
    }
    if let Some(description) = info.get("description") {
        normalized
            .insert("description".to_owned(), Value::String(description.as_str()?.to_owned()));
    }
    Some(Value::Object(normalized))
}

/// One icon of the `Implementation` schema: `{src, mimeType?, sizes?,
/// theme?}`, unknown keys stripped and fields in schema order.
pub(crate) fn normalize_icon(icon: &Value) -> Option<Value> {
    let icon = icon.as_object()?;
    let src = icon.get("src")?.as_str()?;
    let mut normalized = Map::new();
    normalized.insert("src".to_owned(), Value::String(src.to_owned()));
    if let Some(mime_type) = icon.get("mimeType") {
        normalized.insert("mimeType".to_owned(), Value::String(mime_type.as_str()?.to_owned()));
    }
    if let Some(sizes) = icon.get("sizes") {
        let sizes = sizes
            .as_array()?
            .iter()
            .map(|size| size.as_str().map(|size| Value::String(size.to_owned())))
            .collect::<Option<Vec<_>>>()?;
        normalized.insert("sizes".to_owned(), Value::Array(sizes));
    }
    if let Some(theme) = icon.get("theme") {
        if !matches!(theme.as_str(), Some("light" | "dark")) {
            return None;
        }
        normalized.insert("theme".to_owned(), theme.clone());
    }
    Some(Value::Object(normalized))
}

/// One tool entry of a connected status row, in the reference's shape:
/// `{name, annotations: {readOnly?, destructive?, openWorld?}, _meta?}`.
/// Each flag appears only when its annotation hint is `true`; the annotations
/// object is always present (measured: a tool without annotations reports
/// `annotations: {}`), and `title`/`idempotentHint` never ride the row.
pub(crate) fn status_tool(tool: &Value) -> Option<Value> {
    let name = tool.get("name")?.as_str()?;
    let annotations = tool.get("annotations").and_then(Value::as_object);
    let mut flags = Map::new();
    for (key, flag) in [
        ("readOnlyHint", "readOnly"),
        ("destructiveHint", "destructive"),
        ("openWorldHint", "openWorld"),
    ] {
        if matches!(
            annotations.and_then(|annotations| annotations.get(key)),
            Some(Value::Bool(true))
        ) {
            flags.insert(flag.to_owned(), Value::Bool(true));
        }
    }
    let mut entry = Map::new();
    entry.insert("name".to_owned(), Value::String(name.to_owned()));
    entry.insert("annotations".to_owned(), Value::Object(flags));
    if let Some(meta) = tool_ui_meta(tool) {
        entry.insert("_meta".to_owned(), meta);
    }
    Some(Value::Object(entry))
}

/// The reference's MCP entry schema for a config-file server, as measured
/// through its own `mcp list` diagnostics (2026-11-21): eight field checks
/// across the five variants, each one shallow. A deep `args` element is
/// `args.0: Invalid input` and the entry is skipped, which is why no
/// validator or clone here ever recurses into the value.
///
/// `None` means the entry passes. `Some(reason)` is the reference's
/// diagnostic with the failing field path, kept for tests; the headless
/// surfaces skip the entry silently.
pub(crate) fn schema_rejection(value: &Value) -> Option<String> {
    let Some(entry) = value.as_object() else {
        return Some("(root): Invalid input".to_owned());
    };
    // The fields every variant shares.
    if let Some(timeout) = entry.get("timeout") {
        // A JS safe integer of at least 1: `2.0` passes, `1.5`, `0`, `-1`
        // and `2^53` do not (measured 2026-11-21).
        let valid = timeout.as_f64().is_some_and(|seconds| {
            seconds.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&seconds)
        });
        if !valid {
            return Some("timeout: Invalid input".to_owned());
        }
    }
    if let Some(always_load) = entry.get("alwaysLoad")
        && !always_load.is_boolean()
    {
        return Some("alwaysLoad: Invalid input".to_owned());
    }
    let kind = match entry.get("type") {
        None => None,
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(_) => return Some("type: Invalid input".to_owned()),
    };
    // A string-valued record: `headers` and `env` reject a non-object and a
    // non-string entry (measured on both).
    let record_rejection = |field: &str| -> Option<String> {
        let record = entry.get(field)?;
        let Some(record) = record.as_object() else {
            return Some(format!("{field}: Invalid input"));
        };
        record
            .iter()
            .find(|(_, value)| !value.is_string())
            .map(|(name, _)| format!("{field}.{name}: Invalid input"))
    };
    match kind {
        Some("sse" | "http") => {
            if !entry.get("url").is_some_and(Value::is_string) {
                return Some("url: Invalid input".to_owned());
            }
            if let Some(rejection) = record_rejection("headers") {
                return Some(rejection);
            }
            if let Some(oauth) = entry.get("oauth") {
                let Some(oauth) = oauth.as_object() else {
                    return Some("oauth: Invalid input".to_owned());
                };
                // The schema's members, in its own order (measured 2026-11-26
                // on the reference's skip warning): `clientId` and `scopes`
                // are strings, `callbackPort` a non-negative integer (no upper
                // bound), `authServerMetadataUrl` an https:// string whose
                // refusal carries its own sentence; unknown members ride
                // through validation and never reach `mcp_status`.
                let mut issues: Vec<String> = Vec::new();
                if let Some(field) = oauth.get("clientId")
                    && !field.is_string()
                {
                    issues.push("oauth.clientId: Invalid input".to_owned());
                }
                if let Some(field) = oauth.get("callbackPort") {
                    let valid =
                        field.as_f64().is_some_and(|port| port.fract() == 0.0 && port >= 0.0);
                    if !valid {
                        issues.push("oauth.callbackPort: Invalid input".to_owned());
                    }
                }
                if let Some(field) = oauth.get("authServerMetadataUrl") {
                    // The schema checks the field is a URL and then refines it
                    // to https://, so a non-URL or non-string value carries
                    // both issues in that order (measured 2026-11-26: "http"
                    // reports Invalid input and the https sentence, a full
                    // http URL only the sentence).
                    let url = field.as_str().filter(|url| !url.is_empty());
                    if url.is_none_or(|url| reqwest::Url::parse(url).is_err()) {
                        issues.push("oauth.authServerMetadataUrl: Invalid input".to_owned());
                    }
                    if url.is_none_or(|url| !url.starts_with("https://")) {
                        issues.push(
                            "oauth.authServerMetadataUrl: authServerMetadataUrl must use https://"
                                .to_owned(),
                        );
                    }
                }
                if let Some(field) = oauth.get("scopes")
                    && !field.is_string()
                {
                    issues.push("oauth.scopes: Invalid input".to_owned());
                }
                if !issues.is_empty() {
                    return Some(issues.join("; "));
                }
            }
            if let Some(helper) = entry.get("headersHelper")
                && !helper.is_string()
            {
                return Some("headersHelper: Invalid input".to_owned());
            }
            None
        }
        Some("ws") => {
            if !entry.get("url").is_some_and(Value::is_string) {
                return Some("url: Invalid input".to_owned());
            }
            record_rejection("headers")
        }
        // An explicit `stdio` reads the same fields; only an entry with no
        // type at all can earn the "url without type" sentence.
        Some("stdio") | None => {
            if kind.is_none() && entry.get("command").is_none() && entry.get("url").is_some() {
                return Some("url without type".to_owned());
            }
            match entry.get("command") {
                Some(command) if command.as_str().is_some_and(|s| !s.is_empty()) => {}
                Some(command) if command.is_string() => {
                    return Some("command: Command cannot be empty".to_owned());
                }
                _ => return Some("command: Invalid input".to_owned()),
            }
            if let Some(args) = entry.get("args") {
                let Some(args) = args.as_array() else {
                    return Some("args: Invalid input".to_owned());
                };
                if let Some((index, _)) = args.iter().enumerate().find(|(_, v)| !v.is_string()) {
                    return Some(format!("args.{index}: Invalid input"));
                }
            }
            record_rejection("env")
        }
        Some(other) => Some(format!("unknown MCP server type {other:?}")),
    }
}

/// The config `mcp_status` reports for a schema-parsed config-file server:
/// the reference reports the parsed object, so unknown keys (unknown `oauth`
/// members included) are gone and stdio's `args` is always an array. Every
/// member is rebuilt from validated strings, so the projection is shallow
/// whatever the entry's own nesting was.
pub(crate) fn configured_config(value: &Value) -> Option<Value> {
    let entry = value.as_object()?;
    let mut mapped = Map::new();
    match entry.get("type").and_then(Value::as_str) {
        Some("sse" | "http") => {
            mapped.insert("type".to_owned(), json!(entry.get("type")?));
            mapped.insert("url".to_owned(), json!(entry.get("url")?.as_str()?));
            if let Some(headers) = entry.get("headers").and_then(Value::as_object) {
                let mut strings = Map::new();
                for (name, value) in headers {
                    strings.insert(name.clone(), json!(value.as_str()?));
                }
                mapped.insert("headers".to_owned(), Value::Object(strings));
            }
            if let Some(oauth) = entry.get("oauth").and_then(Value::as_object) {
                // The schema's members in its own order (measured 2026-11-26:
                // clientId, callbackPort, authServerMetadataUrl, scopes, xaa).
                let mut projected = Map::new();
                if let Some(field) = oauth.get("clientId").and_then(Value::as_str) {
                    projected.insert("clientId".to_owned(), json!(field));
                }
                if let Some(field) = oauth.get("callbackPort").and_then(Value::as_u64) {
                    projected.insert("callbackPort".to_owned(), json!(field));
                }
                if let Some(field) = oauth.get("authServerMetadataUrl").and_then(Value::as_str) {
                    projected.insert("authServerMetadataUrl".to_owned(), json!(field));
                }
                if let Some(field) = oauth.get("scopes").and_then(Value::as_str) {
                    projected.insert("scopes".to_owned(), json!(field));
                }
                if let Some(field) = oauth.get("xaa").and_then(Value::as_bool) {
                    projected.insert("xaa".to_owned(), json!(field));
                }
                mapped.insert("oauth".to_owned(), Value::Object(projected));
            }
        }
        // A valid WebSocket entry reports no config (measured 2026-11-21).
        Some("ws") => return None,
        _ => {
            mapped.insert("type".to_owned(), json!("stdio"));
            mapped.insert("command".to_owned(), json!(entry.get("command")?.as_str()?));
            let args: Vec<Value> = entry
                .get("args")
                .and_then(Value::as_array)
                .map(|args| args.iter().filter_map(|arg| arg.as_str()).map(|a| json!(a)).collect())
                .unwrap_or_default();
            mapped.insert("args".to_owned(), Value::Array(args));
        }
    }
    Some(Value::Object(mapped))
}

/// The config object `mcp_status` reports for a dynamic `mcp_set_servers`
/// entry: that path reports the raw config (unknown keys included), unlike
/// the schema-parsed config-file rows.
pub(crate) fn normalized_config(config: &Value) -> Option<Value> {
    let config = config.as_object()?;
    let kind = config.get("type").and_then(Value::as_str);
    let mut mapped = Map::new();
    if matches!(kind, Some("sse" | "http")) {
        mapped.insert("type".to_owned(), json!(kind));
        mapped.insert("url".to_owned(), clone_deep(config.get("url")?));
        for key in ["headers", "oauth"] {
            if let Some(value) = config.get(key) {
                mapped.insert(key.to_owned(), clone_deep(value));
            }
        }
    } else {
        mapped.insert("type".to_owned(), json!("stdio"));
        mapped.insert("command".to_owned(), clone_deep(config.get("command")?));
        if let Some(args) = config.get("args") {
            mapped.insert("args".to_owned(), clone_deep(args));
        }
    }
    Some(Value::Object(mapped))
}

/// Whether a JSON value is the reference schema's positive safe integer: a
/// positive safe integer (`2.0` passes, `1.5`, `0`, `-1` and `2^53` do not),
/// the same check `schema_rejection` makes for `timeout`.
pub(crate) fn positive_safe_int(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|number| number.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(number))
}

/// A positive safe-integer value in the JSON spelling the schema parse emits
/// (an integral double prints without a fraction, like JS's `Number`).
pub(crate) fn positive_safe_int_value(value: &Value) -> Option<Value> {
    positive_safe_int(value).map(|number| Value::Number(crate::support::js_number(number)))
}

/// A Zod `record(string(), string())` projection: a string-valued record with
/// `"__proto__"` skipped, as the reference's `mergeObjectSync` does.
pub(crate) fn string_record_value(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut record = Map::new();
    for (name, member) in object {
        if name == "__proto__" {
            continue;
        }
        let text = member.as_str()?;
        record.insert(name.clone(), Value::String(text.to_owned()));
    }
    Some(Value::Object(record))
}

/// The reference's oauth schema: the five known members with unknown members
/// stripped and each member validated.
pub(crate) fn parsed_oauth(value: &Value) -> Option<Value> {
    let oauth = value.as_object()?;
    let mut projected = Map::new();
    if let Some(client_id) = oauth.get("clientId") {
        projected.insert("clientId".to_owned(), Value::String(client_id.as_str()?.to_owned()));
    }
    if let Some(callback_port) = oauth.get("callbackPort") {
        projected.insert("callbackPort".to_owned(), positive_safe_int_value(callback_port)?);
    }
    if let Some(metadata_url) = oauth.get("authServerMetadataUrl") {
        let url = metadata_url.as_str()?;
        if !url.starts_with("https://") || reqwest::Url::parse(url).is_err() {
            return None;
        }
        projected.insert("authServerMetadataUrl".to_owned(), Value::String(url.to_owned()));
    }
    if let Some(scopes) = oauth.get("scopes") {
        let scopes = scopes.as_str().filter(|text| !text.is_empty())?;
        projected.insert("scopes".to_owned(), Value::String(scopes.to_owned()));
    }
    if let Some(xaa) = oauth.get("xaa") {
        projected.insert("xaa".to_owned(), Value::Bool(xaa.as_bool()?));
    }
    Some(Value::Object(projected))
}

/// The reference's per-tool schema: each entry keeps only `name` and a valid
/// `permission_policy`, so `org_max_permission` and unknown keys strip.
pub(crate) fn parsed_remote_tools(value: &Value) -> Option<Value> {
    let entries = value.as_array()?;
    let mut tools = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry = entry.as_object()?;
        let mut parsed = Map::new();
        parsed.insert("name".to_owned(), Value::String(entry.get("name")?.as_str()?.to_owned()));
        if let Some(policy) = entry.get("permission_policy") {
            let policy = policy.as_str().filter(|policy| {
                matches!(*policy, "always_allow" | "always_ask" | "always_deny")
            })?;
            parsed.insert("permission_policy".to_owned(), Value::String(policy.to_owned()));
        }
        tools.push(Value::Object(parsed));
    }
    Some(Value::Array(tools))
}

/// The reference's `toolPermissions` record: every enum member must be valid
/// (an invalid value fails the whole record parse, as the Zod record does);
/// `"__proto__"` is skipped before its value is validated.
pub(crate) fn parsed_tool_permissions(value: &Value) -> Option<Value> {
    let permissions = value.as_object()?;
    let mut projected = Map::new();
    for (name, permission) in permissions {
        if name == "__proto__" {
            continue;
        }
        let permission = permission
            .as_str()
            .filter(|permission| matches!(*permission, "allow" | "ask" | "blocked"))?;
        projected.insert(name.clone(), Value::String(permission.to_owned()));
    }
    Some(Value::Object(projected))
}

/// The schema parse the reference loader applies to a config-file entry
/// (stdio, sse, http and ws variants): unknown keys stripped, stdio `args`
/// defaulted to `[]`, `role` kept only when it is exactly `"comms"`, a remote
/// entry's `request_timeout_ms` folded into `timeout` (capped at 300000), and
/// each `tools` entry projected to its schema members. The result is the
/// config `mcp_set_servers` equality compares against for a loaded row.
pub(crate) fn parsed_loaded_config(value: &Value) -> Option<Value> {
    let entry = value.as_object()?;
    let kind = match entry.get("type") {
        None => None,
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(_) => return None,
    };
    let mut parsed = Map::new();
    match kind {
        None | Some("stdio") => {
            if let Some("stdio") = kind {
                parsed.insert("type".to_owned(), Value::String("stdio".to_owned()));
            }
            let command = entry.get("command")?.as_str()?;
            parsed.insert("command".to_owned(), Value::String(command.to_owned()));
            let args = match entry.get("args") {
                Some(args) => Value::Array(
                    args.as_array()?
                        .iter()
                        .map(|argument| {
                            argument.as_str().map(|text| Value::String(text.to_owned()))
                        })
                        .collect::<Option<Vec<Value>>>()?,
                ),
                None => Value::Array(Vec::new()),
            };
            parsed.insert("args".to_owned(), args);
            if let Some(env) = entry.get("env") {
                parsed.insert("env".to_owned(), string_record_value(env)?);
            }
            if let Some(timeout) = entry.get("timeout") {
                parsed.insert("timeout".to_owned(), positive_safe_int_value(timeout)?);
            }
            if let Some(always_load) = entry.get("alwaysLoad") {
                parsed.insert("alwaysLoad".to_owned(), Value::Bool(always_load.as_bool()?));
            }
            if entry.get("role").and_then(Value::as_str) == Some("comms") {
                parsed.insert("role".to_owned(), Value::String("comms".to_owned()));
            }
        }
        Some("sse" | "http" | "streamable-http") => {
            let parsed_type = if kind == Some("sse") { "sse" } else { "http" };
            parsed.insert("type".to_owned(), Value::String(parsed_type.to_owned()));
            let url = entry.get("url")?.as_str()?;
            parsed.insert("url".to_owned(), Value::String(url.to_owned()));
            if let Some(headers) = entry.get("headers") {
                parsed.insert("headers".to_owned(), string_record_value(headers)?);
            }
            if let Some(helper) = entry.get("headersHelper") {
                parsed
                    .insert("headersHelper".to_owned(), Value::String(helper.as_str()?.to_owned()));
            }
            if let Some(oauth) = entry.get("oauth") {
                parsed.insert("oauth".to_owned(), parsed_oauth(oauth)?);
            }
            if let Some(timeout) = entry.get("timeout") {
                parsed.insert("timeout".to_owned(), positive_safe_int_value(timeout)?);
            } else if let Some(request_timeout_ms) =
                entry.get("request_timeout_ms").and_then(positive_safe_int)
            {
                parsed.insert(
                    "timeout".to_owned(),
                    Value::Number(crate::support::js_number(request_timeout_ms.min(300_000.0))),
                );
            }
            if let Some(tools) = entry.get("tools") {
                parsed.insert("tools".to_owned(), parsed_remote_tools(tools)?);
            }
            if let Some(always_load) = entry.get("alwaysLoad") {
                parsed.insert("alwaysLoad".to_owned(), Value::Bool(always_load.as_bool()?));
            }
            if let Some(discovery) = entry.get("discoveryCache") {
                parsed.insert("discoveryCache".to_owned(), Value::Bool(discovery.as_bool()?));
            }
            if entry.get("role").and_then(Value::as_str) == Some("comms") {
                parsed.insert("role".to_owned(), Value::String("comms".to_owned()));
            }
            if let Some(permissions) = entry.get("toolPermissions") {
                parsed.insert("toolPermissions".to_owned(), parsed_tool_permissions(permissions)?);
            }
        }
        Some("ws") => {
            parsed.insert("type".to_owned(), Value::String("ws".to_owned()));
            let url = entry.get("url")?.as_str()?;
            parsed.insert("url".to_owned(), Value::String(url.to_owned()));
            if let Some(headers) = entry.get("headers") {
                parsed.insert("headers".to_owned(), string_record_value(headers)?);
            }
            if let Some(helper) = entry.get("headersHelper") {
                parsed
                    .insert("headersHelper".to_owned(), Value::String(helper.as_str()?.to_owned()));
            }
            if let Some(timeout) = entry.get("timeout") {
                parsed.insert("timeout".to_owned(), positive_safe_int_value(timeout)?);
            }
            if let Some(always_load) = entry.get("alwaysLoad") {
                parsed.insert("alwaysLoad".to_owned(), Value::Bool(always_load.as_bool()?));
            }
            if entry.get("role").and_then(Value::as_str) == Some("comms") {
                parsed.insert("role".to_owned(), Value::String("comms".to_owned()));
            }
        }
        Some(_) => return None,
    }
    Some(Value::Object(parsed))
}

/// The provenance and runtime keys the reference's config equality
/// canonicalizer drops before comparing two `mcp_set_servers` configs.
/// `agentSource` is kept.
const CONFIG_EQUALITY_DROPPED_KEYS: [&str; 15] = [
    "scope",
    "pluginSource",
    "pluginPath",
    "declaredIn",
    "configError",
    "configErrorReason",
    "expandedFromEnv",
    "tools",
    "discoveryCache",
    "cachedInitResponse",
    "cachedDiscoverResponse",
    "discoverSupport",
    "eligible",
    "ineligibleReason",
    "enterpriseManaged",
];

/// Inserts `value` under `key`, releasing any previous value iteratively so
/// replacing a deep unknown value cannot overflow the stack.
fn insert_dropping(map: &mut Map<String, Value>, key: &str, value: Value) {
    if let Some(previous) = map.insert(key.to_owned(), value) {
        drop_deep(previous);
    }
}

/// The reference's config normalization before the equality canonicalizer: an
/// `http`/`sse` config folds `request_timeout_ms` into `timeout` (JS
/// `Math.min(Number(x), 300000)` when no `timeout` is set) and strips `tools`,
/// collapsing each entry's truthy `org_max_permission` other than `"allow"`
/// into `toolPermissions` (the key is JS `String(name)`, missing is
/// `"undefined"`, and a `"__proto__"` key creates no own property). Other
/// config types pass through unchanged.
pub(crate) fn normalize_mcp_config_for_equality(value: &Value) -> Value {
    let mut normalized = clone_deep(value);
    let Value::Object(object) = &mut normalized else {
        return normalized;
    };
    if !matches!(object.get("type").and_then(Value::as_str), Some("http" | "sse")) {
        return normalized;
    }
    if let Some(request_timeout_ms) = object.remove("request_timeout_ms") {
        if !object.contains_key("timeout") {
            let milliseconds = js_to_number_value(&request_timeout_ms);
            let timeout = if milliseconds.is_nan() {
                Value::Null
            } else {
                let clamped = milliseconds.min(300_000.0);
                if clamped.is_finite() {
                    Value::Number(crate::support::js_number(clamped))
                } else {
                    Value::Null
                }
            };
            insert_dropping(object, "timeout", timeout);
        }
        drop_deep(request_timeout_ms);
    }
    let tools = object.remove("tools");
    let mut permissions = Map::new();
    match tools {
        Some(Value::Array(entries)) => {
            for entry in entries {
                if let Value::Object(entry) = &entry
                    && let Some(permission) = entry.get("org_max_permission")
                    && js_truthy(permission)
                    && permission.as_str() != Some("allow")
                {
                    let name = match entry.get("name") {
                        Some(name) => js_value_text(name),
                        None => "undefined".to_owned(),
                    };
                    if name != "__proto__" {
                        insert_dropping(&mut permissions, &name, clone_deep(permission));
                    }
                }
                drop_deep(entry);
            }
        }
        Some(other) => drop_deep(other),
        None => {}
    }
    if !permissions.is_empty() {
        insert_dropping(object, "toolPermissions", Value::Object(permissions));
    }
    normalized
}

/// The provenance keys the reference's authoritative desired path strips
/// before normalization. The canonicalizer drops most of them too but re-adds
/// a stored `agentSource`; the desired side drops all eight.
const REFERENCE_PROVENANCE_KEYS: [&str; 8] = [
    "scope",
    "pluginSource",
    "pluginPath",
    "agentSource",
    "declaredIn",
    "configError",
    "configErrorReason",
    "expandedFromEnv",
];

/// A copy of `value` with the reference provenance keys removed. Both the
/// clone and the removed values' release are iterative, so a deeply nested
/// member cannot exhaust the stack.
pub(crate) fn strip_reference_provenance(value: &Value) -> Value {
    let mut stripped = clone_deep(value);
    if let Value::Object(object) = &mut stripped {
        for key in REFERENCE_PROVENANCE_KEYS {
            if let Some(removed) = object.remove(key) {
                drop_deep(removed);
            }
        }
    }
    stripped
}

/// Whether two `mcp_set_servers` configs are the same server, as the
/// reference's `areMcpConfigsEqual` decides it: the desired config has its
/// provenance keys stripped before normalization and canonicalization, and the
/// two canonical values are compared on an explicit stack and released
/// iteratively, so a deeply nested unknown config key cannot overflow the
/// stack in either the equality walk or the canonical values' drop.
pub(crate) fn mcp_configs_equal(left: &Value, right: &Value) -> bool {
    let normalized_left = normalize_mcp_config_for_equality(left);
    let canonical_left = canonical_mcp_config(&normalized_left);
    drop_deep(normalized_left);
    let desired = strip_reference_provenance(right);
    let normalized_right = normalize_mcp_config_for_equality(&desired);
    drop_deep(desired);
    let canonical_right = canonical_mcp_config(&normalized_right);
    drop_deep(normalized_right);
    let equal = json_values_equal(&canonical_left, &canonical_right);
    drop_deep(canonical_left);
    drop_deep(canonical_right);
    equal
}

/// Structural JSON equality on an explicit stack: arrays compare element-wise,
/// objects compare by key set and value, and scalars compare within their
/// variant. Mirrors `Value::eq` without serde's recursive walk.
pub(crate) fn json_values_equal(left: &Value, right: &Value) -> bool {
    let mut stack = vec![(left, right)];
    while let Some((left, right)) = stack.pop() {
        match (left, right) {
            (Value::Null, Value::Null) => {}
            (Value::Bool(left), Value::Bool(right)) if left == right => {}
            (Value::Number(left), Value::Number(right)) if left == right => {}
            (Value::String(left), Value::String(right)) if left == right => {}
            (Value::Array(left), Value::Array(right)) => {
                if left.len() != right.len() {
                    return false;
                }
                stack.extend(left.iter().zip(right.iter()));
            }
            (Value::Object(left), Value::Object(right)) => {
                if left.len() != right.len() {
                    return false;
                }
                for (key, left_value) in left {
                    let Some(right_value) = right.get(key) else {
                        return false;
                    };
                    stack.push((left_value, right_value));
                }
            }
            _ => return false,
        }
    }
    true
}

/// The canonical equality value the reference hashes: dropped
/// provenance/runtime keys, the stdio `type`/`args` defaults, a URL's query
/// sorted, the empty-URL `unconfigured` marker, and recursively sorted object
/// keys.
pub(crate) fn canonical_mcp_config(value: &Value) -> Value {
    let unconfigured = value.get("configErrorReason").and_then(Value::as_str) == Some("url_empty")
        || (!value.get("configError").is_some_and(js_truthy)
            && value.get("url").and_then(Value::as_str).is_some_and(|url| url.trim().is_empty()));
    let mut canonical = clone_deep(value);
    if let Value::Object(object) = &mut canonical {
        for key in CONFIG_EQUALITY_DROPPED_KEYS {
            if let Some(removed) = object.remove(key) {
                drop_deep(removed);
            }
        }
        let stdio = object.get("type").and_then(Value::as_str) == Some("stdio")
            || (!object.contains_key("type") && object.contains_key("command"));
        if stdio {
            insert_dropping(object, "type", Value::String("stdio".to_owned()));
            if object.get("args").is_none_or(Value::is_null) {
                insert_dropping(object, "args", Value::Array(Vec::new()));
            }
        }
        if let Some(url) = object
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| reqwest::Url::parse(url).is_ok())
            .map(canonical_url_query)
        {
            insert_dropping(object, "url", Value::String(url));
        }
        if unconfigured {
            insert_dropping(object, "unconfigured", Value::Bool(true));
        }
    }
    sorted_json_keys(canonical)
}

/// The reference's URL query canonicalization: on the raw URL, split the
/// query before any `#` on `&`, sort the segments by the text before
/// their first `=` in JavaScript UTF-16 code-unit order (stable on ties), and
/// reassemble. A `?` after a `#` or no `?` leaves the URL unchanged.
pub(crate) fn canonical_url_query(url: &str) -> String {
    let Some(question) = url.find('?') else {
        return url.to_owned();
    };
    if url[..question].contains('#') {
        return url.to_owned();
    }
    let after_question = &url[question + 1..];
    let query_end = after_question.find('#').unwrap_or(after_question.len());
    let query = &after_question[..query_end];
    let remainder = &after_question[query_end..];
    let mut segments: Vec<&str> = query.split('&').collect();
    segments.sort_by(|left, right| {
        let left_key = left.split_once('=').map_or(*left, |(key, _)| key);
        let right_key = right.split_once('=').map_or(*right, |(key, _)| key);
        left_key.encode_utf16().cmp(right_key.encode_utf16())
    });
    format!("{}{}{}", &url[..=question], segments.join("&"), remainder)
}

/// Sorts every object's keys recursively in plain string order, keeping
/// arrays in order. The walk is iterative so a deeply nested config cannot
/// exhaust the caller's stack.
pub(crate) fn sorted_json_keys(value: Value) -> Value {
    enum Job {
        Value(Value),
        Array(usize),
        Object(Vec<String>, usize),
    }
    let mut stack = vec![Job::Value(value)];
    let mut built: Vec<Value> = Vec::new();
    while let Some(job) = stack.pop() {
        match job {
            Job::Value(Value::Array(items)) => {
                stack.push(Job::Array(items.len()));
                stack.extend(items.into_iter().rev().map(Job::Value));
            }
            Job::Value(Value::Object(map)) => {
                let mut entries: Vec<(String, Value)> = map.into_iter().collect();
                entries.sort_by(|(left, _), (right, _)| left.cmp(right));
                let keys: Vec<String> = entries.iter().map(|(key, _)| key.clone()).collect();
                stack.push(Job::Object(keys, entries.len()));
                stack.extend(entries.into_iter().rev().map(|(_, item)| Job::Value(item)));
            }
            Job::Value(scalar) => built.push(scalar),
            Job::Array(count) => {
                let start = built.len() - count;
                let items = built.split_off(start);
                built.push(Value::Array(items));
            }
            Job::Object(keys, count) => {
                let start = built.len() - count;
                let values = built.split_off(start);
                let mut map = serde_json::Map::new();
                for (key, item) in keys.into_iter().zip(values) {
                    map.insert(key, item);
                }
                built.push(Value::Object(map));
            }
        }
    }
    built.pop().unwrap_or(Value::Null)
}

/// The `_meta.ui` schema's checks: an object whose optional `resourceUri` is a
/// `ui://` string, whose optional `visibility` is an array of `"model"` /
/// `"app"`, and whose JSON spelling is at most 4096 UTF-16 units.
pub(crate) fn valid_ui_meta(ui: &Value) -> bool {
    let Value::Object(fields) = ui else {
        return false;
    };
    if let Some(uri) = fields.get("resourceUri")
        && !uri.as_str().is_some_and(|uri| uri.starts_with("ui://"))
    {
        return false;
    }
    if let Some(visibility) = fields.get("visibility") {
        let Some(items) = visibility.as_array() else {
            return false;
        };
        if !items.iter().all(|item| matches!(item.as_str(), Some("model" | "app"))) {
            return false;
        }
    }
    utf16_len(&json_text(ui)) <= 4096
}

/// The MCP Apps members of a tool's `_meta`, as the status row reports them:
/// the `ui` object and the deprecated flat `ui/resourceUri`. A valid `ui` needs
/// no `resourceUri`; its optional `resourceUri` must be a `ui://` string and
/// its optional `visibility` an array of `"model"` / `"app"`, the JSON spelling
/// of the whole object is capped at 4096 UTF-16 units, and its extra members
/// ride through. The flat `ui/resourceUri` must be a `ui://` string within the
/// same bound. Every other `_meta` key is withheld, and any member that fails
/// its check is dropped rather than failing the row.
pub(crate) fn tool_ui_meta(tool: &Value) -> Option<Value> {
    let meta = tool.get("_meta")?.as_object()?;
    let mut mapped = Map::new();
    if let Some(ui) = meta.get("ui")
        && valid_ui_meta(ui)
    {
        mapped.insert("ui".to_owned(), ui.clone());
    }
    if let Some(uri) = meta.get("ui/resourceUri").and_then(Value::as_str)
        && uri.starts_with("ui://")
        && utf16_len(uri) <= 4096
    {
        mapped.insert("ui/resourceUri".to_owned(), json!(uri));
    }
    (!mapped.is_empty()).then_some(Value::Object(mapped))
}

/// Whether the tool is kept from the model. Hidden unless `ui` is absent/null,
/// is a plain object, and its own `visibility` is absent/null or an array
/// including `"model"`.
pub(crate) fn hidden_from_model(meta: Option<&Value>) -> bool {
    let Some(meta) = meta.and_then(Value::as_object) else {
        return false;
    };
    let Some(ui) = meta.get("ui") else {
        return false;
    };
    if ui.is_null() {
        return false;
    }
    let Value::Object(ui) = ui else {
        return true;
    };
    match ui.get("visibility") {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => !items.iter().any(|item| item.as_str() == Some("model")),
        Some(_) => true,
    }
}

/// An `http`/`sse` config's `headersHelper`: the command and the reference's
/// two source-derived policies.
#[derive(Clone, Debug, PartialEq)]
pub struct HeadersHelper {
    pub command: String,
    /// Whether the helper's environment is scrubbed: true for project
    /// sources, false for user and `--mcp-config` ones (the reference's
    /// `scrubCredentialEnv`).
    pub scrub: bool,
    /// Why the helper may not run, if it may not: a repo-scope helper is
    /// refused in an untrusted workspace (the reference's `missing_trust`),
    /// and the reason distinguishes a never-trusted workspace from a trust
    /// store that could not be read.
    pub refusal: Option<String>,
}

impl HeadersHelper {
    /// The config's own helper before any source-derived policy is applied.
    pub(crate) fn configured(command: String) -> HeadersHelper {
        HeadersHelper { command, scrub: false, refusal: None }
    }
}

/// Why a connect failed: an ordinary sentence, a `headersHelper` guard
/// expiry, which abandons the server (measured 2026-11-20: the reference
/// leaves it pending and connects nothing), or the whole-connect budget
/// expiring (the connect budget, measured: one deadline covers transport,
/// discover and initialize, so a per-phase drip cannot outlive it).
#[derive(Debug)]
pub(crate) enum ConnectFailure {
    Message(String),
    /// The stdio child never started: the spawn itself failed (a missing
    /// command, measured 2026-12-08 with `/bin/false` absent). The reference
    /// reports this row `failed` at its first control answer, where a child
    /// that did start reads `pending` until its outcome publishes.
    SpawnFailed(String),
    Abandoned,
    TimedOut(ConnectBudget),
    /// A 401 or 403 that needs authentication: the reference reports the
    /// server's `needs-auth` state (measured 2026-11-26; 403 measured
    /// 2026-12-27).
    AuthRequired {
        sentence: String,
    },
}

impl From<String> for ConnectFailure {
    fn from(message: String) -> ConnectFailure {
        ConnectFailure::Message(message)
    }
}

/// What a remote connect's response tracking carries. This crate carries no
/// MCP OAuth flow or credential store, so a remote server authenticates only
/// through its own configured headers; the connect still tracks the last
/// response status for the 401/403 `needs-auth` classification.
#[derive(Clone, Default)]
pub struct RemoteAuth {
    /// The status of the last response a request read. A 401 or 403 here
    /// drives the connect's auth-required path even when the body's JSON-RPC
    /// union dump is what the request fails with (measured 2026-11-26; 403
    /// measured 2026-12-27).
    pub last_status: std::sync::Arc<std::sync::Mutex<Option<u16>>>,
    /// The plain-http dial's `server/discover` probe timed out on this dial:
    /// the caller reconnects pinned legacy within the remaining budget
    /// (measured 2026-12-08).
    pub probe_timed_out: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The plain-http dial's `server/discover` probe failed before answering
    /// (a transport or body-read error, not a timeout): the reference's rescue
    /// reconnects pinned legacy (measured 2026-12-09,
    /// `an_https_transport_parses_its_default_port_and_reports_a_failed_discovery`).
    pub probe_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The headers this dial resolved: the transport's static headers merged
    /// with any `headersHelper` answer. Per-dial so failure sentences redact
    /// helper values without the row's transport storing them, and a reconnect
    /// runs the helper again.
    resolved_headers: std::sync::Arc<std::sync::Mutex<Option<BTreeMap<String, String>>>>,
}

impl RemoteAuth {
    /// The auth cells for one connect.
    pub(crate) fn for_server() -> RemoteAuth {
        RemoteAuth {
            last_status: std::sync::Arc::new(std::sync::Mutex::new(None)),
            probe_timed_out: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            probe_failed: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resolved_headers: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Records the headers a remote dial resolved: the transport's static
    /// headers plus any `headersHelper` answer.
    pub(crate) fn record_resolved_headers(&self, headers: &BTreeMap<String, String>) {
        if let Ok(mut slot) = self.resolved_headers.lock() {
            *slot = Some(headers.clone());
        }
    }

    /// A failed server's sentence sanitized against the transport's config
    /// plus the headers this dial resolved. A dial that resolved no headers
    /// keeps the transport's static-config redaction.
    pub(crate) fn sanitized_status_error(&self, transport: &Transport, sentence: &str) -> String {
        match self.resolved_headers.lock() {
            Ok(slot) => match slot.as_ref() {
                Some(headers) => crate::redact::sanitize_status_error(
                    &redaction_source_with_resolved(transport, headers),
                    sentence,
                ),
                None => sanitized_status_error(transport, sentence),
            },
            Err(_) => sanitized_status_error(transport, sentence),
        }
    }

    /// Whether this dial's discover probe timed out.
    pub(crate) fn probe_timed_out(&self) -> bool {
        self.probe_timed_out.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether this dial's discover probe failed before answering.
    pub(crate) fn probe_failed(&self) -> bool {
        self.probe_failed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Records one response's status; `note_challenge` in the client
    /// delegates here, and the SSE stream's inline response does too.
    pub(crate) fn record_response(&self, status: reqwest::StatusCode) {
        if let Ok(mut cell) = self.last_status.lock() {
            *cell = Some(status.as_u16());
        }
    }

    /// Clears the per-attempt response cell before a connect retry, so the
    /// retry's own outcome is what the connect reports.
    pub(crate) fn reset_response(&self) {
        if let Ok(mut cell) = self.last_status.lock() {
            *cell = None;
        }
    }

    pub(crate) fn last_status(&self) -> Option<u16> {
        self.last_status.lock().ok().and_then(|cell| *cell)
    }
}

/// The reference's failed-state `errorCode` for a connect failure: the last
/// HTTP status a remote dial saw, the failure's own transport code (an
/// errno, `CONNECTION_CLOSED`), the connect-timeout gate's `CONNECT_TIMEOUT`,
/// or the HTTP-404 `ENDPOINT_NOT_FOUND`.
pub(crate) fn connect_failure_error_code(
    host: &Host,
    transport: &Transport,
    failure: &ConnectFailure,
    auth: &RemoteAuth,
) -> Option<String> {
    match failure {
        ConnectFailure::Abandoned | ConnectFailure::AuthRequired { .. } => None,
        ConnectFailure::TimedOut(_) => connect_timeout_error_code(host),
        ConnectFailure::SpawnFailed(sentence) | ConnectFailure::Message(sentence) => {
            // Only the POST-error sentence is an HTTP status failure; a
            // successful response carrying a JSON-RPC error leaves the
            // last-status cell at its 200 and must not read as status "200".
            if sentence.starts_with("Error POSTing to endpoint")
                && let Some(status) = auth.last_status()
            {
                if status == 404 && matches!(transport, Transport::Http { .. }) {
                    return Some("ENDPOINT_NOT_FOUND".to_owned());
                }
                return Some(status.to_string());
            }
            sentence_error_code(host, sentence)
        }
    }
}

/// `CONNECT_TIMEOUT` when the reference's connect-timeout retry gate is on
/// (the default), else no code.
pub(crate) fn connect_timeout_error_code(host: &Host) -> Option<String> {
    if host.settings().feature_gate("tengu_mcp_connect_timeout_retry", true) {
        Some("CONNECT_TIMEOUT".to_owned())
    } else {
        None
    }
}

/// The backoff ladder for a remote server whose initial connect failed
/// transiently: three retries after the first connect, four attempts in all.
pub(crate) const REMOTE_CONNECT_RETRY_BACKOFFS_MS: [u64; 3] = [500, 1500, 4000];

/// The reference's retryable error-code set: the HTTP statuses, the transport
/// codes, `23` and the auth-rejection codes.
const RETRYABLE_REMOTE_CONNECT_ERROR_CODES: [&str; 20] = [
    "500",
    "502",
    "503",
    "504",
    "ECONNREFUSED",
    "ETIMEDOUT",
    "ECONNRESET",
    "ECONNABORTED",
    "ENOTFOUND",
    "ENETUNREACH",
    "EAI_AGAIN",
    "ConnectionRefused",
    "ConnectionClosed",
    "FailedToOpenSocket",
    "ERR_SOCKET_CLOSED",
    "ERR_PROXY_TUNNEL",
    "23",
    "CLI_OWNED_BEARER_REJECTED",
    "HEADERS_HELPER_AUTH_REJECTED",
    "CONNECT_TIMEOUT",
];

/// The reference's predicate: a `failed` remote (`http`/`sse`) row is retried
/// on the initial-connect ladder when its `errorCode` is in the retryable set,
/// or, with no code, when it is an `sse` row.
pub(crate) fn retryable_remote_connect_failure(
    transport: &Transport,
    status: ConnectionStatus,
    error_code: Option<&str>,
) -> bool {
    if status != ConnectionStatus::Failed {
        return false;
    }
    let remote = match transport {
        Transport::Http { .. } => "http",
        Transport::Sse { .. } => "sse",
        _ => return false,
    };
    match error_code {
        Some(code) => RETRYABLE_REMOTE_CONNECT_ERROR_CODES.contains(&code),
        None => remote == "sse",
    }
}

/// The request-timeout sentence `until` answers: a timeout is terminal for a
/// list page, unlike the other transport failures.
pub(crate) const MCP_TIMEOUT_SENTENCE: &str = "MCP server timed out";

/// The code a failed sentence itself carries: the connection-closed state,
/// the connect timeout, a Node errno or `ERR_INVALID_URL`, or the
/// `getaddrinfo` resolver code.
pub(crate) fn sentence_error_code(host: &Host, sentence: &str) -> Option<String> {
    if sentence == "Connection closed" || sentence == "MCP server closed its stream" {
        return Some("CONNECTION_CLOSED".to_owned());
    }
    if sentence == MCP_TIMEOUT_SENTENCE
        || (sentence.starts_with("MCP server \"")
            && sentence.contains("connection timed out after"))
    {
        return connect_timeout_error_code(host);
    }
    if let Some(host_error) = sentence.strip_prefix("getaddrinfo ") {
        let code = host_error.split_whitespace().next().unwrap_or_default();
        if !code.is_empty() {
            return Some(code.to_owned());
        }
    }
    if sentence.contains("(ERR_INVALID_URL)") {
        return Some("ERR_INVALID_URL".to_owned());
    }
    let code = sentence.split(':').next().unwrap_or_default();
    let errno_shaped = code.len() >= 3
        && code.starts_with('E')
        && code
            .chars()
            .all(|character| character.is_ascii_uppercase() || character.is_ascii_digit());
    errno_shaped.then(|| code.to_owned())
}

/// The reference's HTTP-404 sentence for a streamable-HTTP server: the URL's
/// origin, or `(unparseable url)` when the url does not parse.
pub(crate) fn endpoint_not_found_sentence(transport: &Transport) -> Option<String> {
    let Transport::Http { url, .. } = transport else {
        return None;
    };
    let origin = reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            let host = parsed.host_str()?;
            let port = parsed.port().map(|port| format!(":{port}")).unwrap_or_default();
            Some(format!("{}://{host}{port}", parsed.scheme()))
        })
        .unwrap_or_else(|| "(unparseable url)".to_owned());
    Some(format!("MCP endpoint not found at {origin}. Check the URL in your MCP config."))
}

/// Replaces a failure sentence with the reference's HTTP-404 sentence when
/// the failure was classified `ENDPOINT_NOT_FOUND`.
pub(crate) fn apply_endpoint_not_found(
    transport: &Transport,
    error_code: Option<&str>,
    error: Option<String>,
) -> Option<String> {
    if error_code == Some("ENDPOINT_NOT_FOUND") {
        endpoint_not_found_sentence(transport).or(error)
    } else {
        error
    }
}

/// The raw config type string, as the clear-auth sentence quotes it.
pub(crate) fn raw_config_type(value: &Value) -> Option<String> {
    value.get("type").and_then(Value::as_str).map(str::to_owned)
}

/// A config's raw numeric `timeout` (ms), when it carries one.
pub(crate) fn config_timeout_ms(value: &Value) -> Option<f64> {
    value.get("timeout").and_then(Value::as_f64)
}

/// The config's `alwaysLoad === true` flag.
pub(crate) fn config_always_load(value: &Value) -> bool {
    value.get("alwaysLoad").and_then(Value::as_bool) == Some(true)
}

/// The reference's MCP server policy (`deniedMcpServers` /
/// `allowedMcpServers`): a deny match blocks the server; when
/// `allowedMcpServers` is defined (even empty) only a matching entry admits
/// it, and the denylist wins over the allowlist.
#[derive(Clone, Debug)]
pub(crate) struct McpPolicy {
    /// `None` (undefined) admits every server; `Some(list)` admits only a
    /// matching entry, and an empty list admits none.
    allowed: Option<Vec<Value>>,
    denied: Vec<Value>,
}

impl McpPolicy {
    /// The policy from the merged effective settings: user, project, local
    /// and the `--settings` flag layer, with the arrays unioned the way the
    /// reference merges them.
    pub(crate) fn from_settings(host: &Host, cwd: &Path) -> Self {
        match host.settings().load_settings(cwd, None, None) {
            Ok(settings) => Self::from_settings_value(host, settings.as_ref()),
            Err(error) => Self::from_settings_load_error(host, cwd, &error),
        }
    }

    /// A settings load failure must not widen the policy to an empty one.
    /// The reference reads an unparseable filesystem source as absent and
    /// keeps the rest; this crate re-reads the `--settings` flag layer on
    /// every load, so an inline document or file that fails after boot (or
    /// an unparseable layer) must lose only that layer. Re-read with the
    /// failing source dropped: the flag layer first while keeping the
    /// session's `--setting-sources`, then the sources while keeping the
    /// flag layer, then both. A settings load failure is our own problem,
    /// so it is reported to the host's stderr sink rather than swallowed.
    /// When every attempt fails the final fallback blocks every server: an
    /// empty allowlist admits none.
    fn from_settings_load_error(host: &Host, cwd: &Path, error: &str) -> Self {
        host.stderr().write_stderr(&format!("MCP policy: settings load failed: {error}"));
        let sources = host.settings().cli_setting_sources();
        if let Ok(settings) = host.settings().load_settings(cwd, Some("{}"), sources.as_deref()) {
            return Self::from_settings_value(host, settings.as_ref());
        }
        if let Ok(settings) = host.settings().load_settings(cwd, None, Some("user,project,local")) {
            return Self::from_settings_value(host, settings.as_ref());
        }
        match host.settings().load_settings(cwd, Some("{}"), Some("user,project,local")) {
            Ok(settings) => Self::from_settings_value(host, settings.as_ref()),
            Err(_) => Self { allowed: Some(Vec::new()), denied: Vec::new() },
        }
    }

    /// The policy entries of already-merged settings, with the reference's
    /// environment expansion of the `serverUrl` and `serverCommand`
    /// predicates applied before matching: an allowlist URL whose expansion is
    /// unsafe keeps its literal entry, and a denylist entry expands as
    /// configured (`asConfigured`).
    fn from_settings_value(host: &Host, settings: &dyn SettingsView) -> Self {
        let entries = |key: &str, deny: bool| -> Option<Vec<Value>> {
            settings.get(key).and_then(|value| match value {
                Value::Array(entries) => Some(
                    entries.iter().map(|entry| expand_policy_entry(host, entry, deny)).collect(),
                ),
                _ => None,
            })
        };
        let allowed = entries("allowedMcpServers", false);
        let denied = entries("deniedMcpServers", true).unwrap_or_default();
        Self { allowed, denied }
    }

    /// Whether the policy blocks the named server with this config.
    pub(crate) fn blocks(&self, name: &str, config: &Value) -> bool {
        if self.denied.iter().any(|entry| policy_entry_matches(entry, name, config)) {
            return true;
        }
        let Some(allowed) = &self.allowed else {
            return false;
        };
        if allowed.is_empty() {
            return true;
        }
        let has_command_entries = allowed.iter().any(|entry| entry_command(entry).is_some());
        let has_url_entries = allowed.iter().any(|entry| entry_url(entry).is_some());
        if let Some(command) = config_command(config) {
            let admitted = if has_command_entries {
                allowed.iter().filter_map(entry_command).any(|entry| entry == command)
            } else {
                allowed.iter().any(|entry| entry_name(entry) == Some(name))
            };
            return !admitted;
        }
        if let Some(url) = config_url(config) {
            let admitted = if has_url_entries {
                allowed
                    .iter()
                    .filter_map(entry_url)
                    .any(|pattern| url_pattern_matches(&url, &pattern))
            } else {
                allowed.iter().any(|entry| entry_name(entry) == Some(name))
            };
            return !admitted;
        }
        !allowed.iter().any(|entry| entry_name(entry) == Some(name))
    }
}

pub(crate) fn entry_name(entry: &Value) -> Option<&str> {
    entry.get("serverName").and_then(Value::as_str)
}

/// One policy entry with its `serverUrl` and `serverCommand` predicates
/// environment-expanded: the reference expands `${VAR}`/`${VAR:-default}` in
/// those fields before matching, a URL pattern through the URL-predicate
/// expansion and a command string in the plain form. An allowlist URL whose
/// expansion is unsafe keeps the literal entry; a denylist URL expands
/// `asConfigured` (`remoteSink: false`).
fn expand_policy_entry(host: &Host, entry: &Value, deny: bool) -> Value {
    let Some(object) = entry.as_object() else {
        return entry.clone();
    };
    let mut expanded = object.clone();
    if let Some(url) = object.get("serverUrl").and_then(Value::as_str) {
        match expand_policy_url(host, url, deny) {
            Some(url) => {
                expanded.insert("serverUrl".to_owned(), Value::String(url));
            }
            None => return entry.clone(),
        }
    }
    if let Some(command) = object.get("serverCommand").and_then(Value::as_array) {
        let mut missing = Vec::new();
        let command: Vec<Value> = command
            .iter()
            .map(|item| match item {
                Value::String(text) => {
                    Value::String(expand_env_for_host(host, text, false, &mut missing))
                }
                other => other.clone(),
            })
            .collect();
        expanded.insert("serverCommand".to_owned(), Value::Array(command));
    }
    Value::Object(expanded)
}

/// The reference's URL-predicate expansion and guard. An allowlist entry
/// (`as_configured == false`) expands in the remote-sink form and
/// returns `None` when the expansion is unsafe - a variable value injects a
/// wildcard, restructures the scheme, authority or query, or adds a dot path
/// segment - so the caller keeps the literal entry. A denylist entry
/// (`as_configured == true`) expands the configured form (`remoteSink:
/// false`): unset blanked credential names keep their literal placeholder.
fn expand_policy_url(host: &Host, pattern: &str, as_configured: bool) -> Option<String> {
    let stripped = strip_policy_controls(pattern);
    let star = format!("zzadminwc{}zz", &uuid::Uuid::new_v4().simple().to_string()[..16]);
    let sentinel = stripped.replace('*', &star);
    let mut missing = Vec::new();
    let expanded = expand_env_for_host(host, &sentinel, !as_configured, &mut missing);
    if as_configured {
        return Some(expanded.replace(&star, "*"));
    }
    let masked = policy_masked_expansion(host, &sentinel);
    let real_parts = parse_policy_url(&expanded, &star);
    let masked_parts = parse_policy_url(&masked, &star);
    let ve = masked != sentinel;
    let roles = if ve { policy_url_roles(host, &sentinel, &star) } else { Vec::new() };
    let real_host = real_parts.as_ref().map(|parts| parts.hostname.as_str());
    let masked_host = masked_parts.as_ref().map(|parts| parts.hostname.as_str());
    let unsafe_expansion = policy_has_wildcard_vars(host, &sentinel)
        || (ve && policy_roles_escape(host, &roles))
        || (real_parts.is_none() != masked_parts.is_none())
        || (ve && real_parts.is_none())
        || real_parts.as_ref().is_some_and(|parts| {
            (!parts.hash.is_empty()
                && masked_parts.as_ref().is_none_or(|masked| masked.hash.is_empty()))
                || (!parts.search.is_empty()
                    && masked_parts.as_ref().is_none_or(|masked| masked.search.is_empty()))
        })
        || (ve && policy_ref_values_unsafe(host, &sentinel))
        || (stripped.contains('$') && policy_has_dot_segment(&expanded))
        || real_host.is_some_and(|host| {
            let masked_host = masked_host.unwrap_or("");
            (host.contains('*') && !masked_host.contains('*'))
                || (host.ends_with('.') && !masked_host.ends_with('.'))
                || (host.contains(&star) && !masked_host.contains(&star))
        });
    if unsafe_expansion { None } else { Some(expanded.replace(&star, "*")) }
}

/// The policy expansion strips the reference's `[\t\n\r]` control
/// characters before any reference is replaced.
fn strip_policy_controls(value: &str) -> String {
    value.chars().filter(|character| !matches!(character, '\t' | '\n' | '\r')).collect()
}

/// The reference's policy reference: one `${NAME}` or `${NAME:-default}`
/// reference, capturing the variable name.
fn policy_reference_regex() -> Option<&'static regex::Regex> {
    static REGEX: OnceLock<Option<regex::Regex>> = OnceLock::new();
    REGEX
        .get_or_init(|| {
            let compiled = regex::Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-[^}]*)?\}");
            debug_assert!(compiled.is_ok(), "the policy reference regex literal is valid");
            compiled.ok()
        })
        .as_ref()
}

/// The reference's dot-segment test.
fn policy_dot_segment_regex() -> Option<&'static regex::Regex> {
    static REGEX: OnceLock<Option<regex::Regex>> = OnceLock::new();
    REGEX
        .get_or_init(|| {
            let compiled = regex::Regex::new(r"(?i)(^|/)(\.|%2e)(\.|%2e)?(/|$)");
            debug_assert!(compiled.is_ok(), "the dot segment regex literal is valid");
            compiled.ok()
        })
        .as_ref()
}

/// The process environment's value for a policy predicate reference, the
/// reference's policy env map lookup.
fn policy_env_value(host: &Host, name: &str) -> Option<String> {
    host.settings().effective_env_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// Expands `${NAME}` / `${NAME:-default}` references against the host's
/// effective environment, recording unresolved names in `missing`.
fn expand_env_for_host(
    host: &Host,
    value: &str,
    remote: bool,
    missing: &mut Vec<String>,
) -> String {
    expand_env_vars_with(value, remote, missing, &|name| policy_env_value(host, name))
}

/// Whether any referenced variable that expands non-blank into an allowlist
/// URL predicate carries wildcard semantics (an NFKC or percent-decoded `*`),
/// which the expansion marks unsafe.
fn policy_has_wildcard_vars(host: &Host, pattern: &str) -> bool {
    let Some(regex) = policy_reference_regex() else {
        return false;
    };
    for captures in regex.captures_iter(pattern) {
        let Some(name) = captures.get(1).map(|captured| captured.as_str()) else {
            continue;
        };
        let Some(value) = policy_env_value(host, name) else {
            continue;
        };
        let mut missing = Vec::new();
        let probe = expand_env_for_host(host, &format!("${{{name}}}"), true, &mut missing);
        if probe == value && policy_u_ge(&value) {
            return true;
        }
    }
    false
}

/// A value carries wildcard semantics when its NFKC form holds `*`, when it
/// holds `%2a` in any case, or when its percent-decoded form (when
/// `decodeURIComponent` accepts it) holds `*`.
fn policy_u_ge(value: &str) -> bool {
    use unicode_normalization::UnicodeNormalization;
    let normalized: String = value.nfkc().collect();
    if normalized.contains('*')
        || value.as_bytes().windows(3).any(|window| {
            window[0] == b'%' && window[1] == b'2' && matches!(window[2], b'a' | b'A')
        })
    {
        return true;
    }
    if !value.contains('%') {
        return false;
    }
    // `decode_uri_component` returns the raw text when the escapes are
    // malformed; the reference's caught URIError also yields no wildcard,
    // and a value whose raw text still held `*` already returned above.
    let decoded = decode_uri_component(value);
    let decoded_normalized: String = decoded.nfkc().collect();
    decoded_normalized.contains('*')
}

/// The masked expansion: plain substitution over a proxy environment whose
/// present values pass through the shape-preserving placeholder (numbers to
/// zeros, addresses to `::`, anything else to the fixed substitution
/// placeholder) while a blanked variable still expands to empty, so the
/// comparison with the real expansion exposes a value that restructured the
/// URL.
fn policy_masked_expansion(host: &Host, pattern: &str) -> String {
    let Some(regex) = policy_reference_regex() else {
        return pattern.to_owned();
    };
    let mut out = String::with_capacity(pattern.len());
    let mut last = 0;
    for captures in regex.captures_iter(pattern) {
        let Some(matched) = captures.get(0) else {
            continue;
        };
        let Some(name) = captures.get(1).map(|captured| captured.as_str()) else {
            continue;
        };
        out.push_str(&pattern[last..matched.start()]);
        let text = matched.as_str();
        let inner = text.strip_prefix("${").and_then(|rest| rest.strip_suffix('}')).unwrap_or(text);
        let default = inner.split_once(":-").map(|(_, default)| default);
        let mut missing = Vec::new();
        if let Some(value) = policy_env_value(host, name) {
            let probe = expand_env_for_host(host, &format!("${{{name}}}"), true, &mut missing);
            if probe == value {
                out.push_str(&policy_dme(&value));
            }
        } else {
            let probe = expand_env_for_host(host, &format!("${{{name}}}"), true, &mut missing);
            if !probe.is_empty() {
                match default {
                    Some(default) => out.push_str(default),
                    None => out.push_str(text),
                }
            }
        }
        last = matched.end();
    }
    out.push_str(&pattern[last..]);
    out
}

/// The reference's shape-preserving placeholder: a value mapped with trailing
/// dots kept, digit runs collapsed to `0`, IPv6-like text to `::`, everything
/// else to the fixed substitution placeholder.
fn policy_dme(value: &str) -> String {
    let trimmed = value.trim_end_matches('.');
    if trimmed.len() < value.len() && !trimmed.is_empty() {
        return format!("{}{}", policy_dme(trimmed), &value[trimmed.len()..]);
    }
    if !value.is_empty()
        && value
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        let mut out = String::with_capacity(value.len());
        let mut in_digits = false;
        for character in value.chars() {
            if character.is_ascii_digit() {
                if !in_digits {
                    out.push('0');
                }
                in_digits = true;
            } else {
                in_digits = false;
                out.push(character);
            }
        }
        return out;
    }
    if value.contains(':')
        && value.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b':' || byte == b'.')
    {
        return "::".to_owned();
    }
    "zzenvsubzz".to_owned()
}

/// Plain substitution for the role probe: every reference is replaced by the
/// lookup's value, else its `:-` default, else its literal text.
fn substitute_policy_refs(pattern: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let Some(regex) = policy_reference_regex() else {
        return pattern.to_owned();
    };
    let mut out = String::with_capacity(pattern.len());
    let mut last = 0;
    for captures in regex.captures_iter(pattern) {
        let Some(matched) = captures.get(0) else {
            continue;
        };
        let Some(name) = captures.get(1).map(|captured| captured.as_str()) else {
            continue;
        };
        out.push_str(&pattern[last..matched.start()]);
        let text = matched.as_str();
        let inner = text.strip_prefix("${").and_then(|rest| rest.strip_suffix('}')).unwrap_or(text);
        let default = inner.split_once(":-").map(|(_, default)| default);
        match lookup(name) {
            Some(value) => out.push_str(&value),
            None => match default {
                Some(default) => out.push_str(default),
                None => out.push_str(text),
            },
        }
        last = matched.end();
    }
    out.push_str(&pattern[last..]);
    out
}

/// Where a variable's value lands when a policy URL predicate expands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PolicyUrlRole {
    Scheme,
    Authority,
    Rest,
}

/// The reference's role classification: classify each referenced variable
/// present in the environment by the URL part its value lands in, first with
/// every other variable masked, then with the scheme-position variables' real
/// values.
fn policy_url_roles(
    host: &Host,
    pattern: &str,
    pattern_star: &str,
) -> Vec<(String, PolicyUrlRole)> {
    let Some(regex) = policy_reference_regex() else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for captures in regex.captures_iter(pattern) {
        let Some(name) = captures.get(1).map(|captured| captured.as_str()) else {
            continue;
        };
        if policy_env_value(host, name).is_some() && !names.iter().any(|seen| seen == name) {
            names.push(name.to_owned());
        }
    }
    let classify = |target: &str, scheme_names: &[String]| -> PolicyUrlRole {
        let marker = format!("zzv{}zz", names.iter().position(|name| name == target).unwrap_or(0));
        let expansion = substitute_policy_refs(pattern, |name| {
            if name == target {
                return Some(marker.clone());
            }
            let value = policy_env_value(host, name)?;
            if scheme_names.iter().any(|seen| seen == name) {
                Some(value)
            } else {
                Some(policy_dme(&value))
            }
        });
        let Some(parts) = parse_policy_url(&expansion, pattern_star) else {
            return PolicyUrlRole::Authority;
        };
        if parts.protocol.contains(&marker) {
            return PolicyUrlRole::Scheme;
        }
        if parts.username.contains(&marker)
            || parts.password.contains(&marker)
            || parts.hostname.contains(&marker)
            || parts.port.contains(&marker)
        {
            return PolicyUrlRole::Authority;
        }
        if parts.pathname.contains(&marker)
            || parts.search.contains(&marker)
            || parts.hash.contains(&marker)
        {
            return PolicyUrlRole::Rest;
        }
        PolicyUrlRole::Scheme
    };
    let scheme_names: Vec<String> =
        names.iter().filter(|name| classify(name, &[]) == PolicyUrlRole::Scheme).cloned().collect();
    names
        .iter()
        .map(|name| {
            let role = if scheme_names.iter().any(|seen| seen == name) {
                PolicyUrlRole::Scheme
            } else {
                classify(name, &scheme_names)
            };
            (name.clone(), role)
        })
        .collect()
}

/// A value in the scheme or authority position that carries a URL delimiter
/// (or whitespace) restructures the expanded URL.
fn policy_roles_escape(host: &Host, roles: &[(String, PolicyUrlRole)]) -> bool {
    roles.iter().any(|(name, role)| {
        if *role == PolicyUrlRole::Rest {
            return false;
        }
        let Some(value) = policy_env_value(host, name) else {
            return false;
        };
        value.chars().any(|character| {
            matches!(character, '/' | '@' | '#' | '?' | '\\')
                || (*role == PolicyUrlRole::Scheme && character == ':')
                || character.is_whitespace()
                || character == '\u{feff}'
        })
    })
}

/// A referenced variable's value carrying `?`/`#` or a dot path segment
/// restructures the expanded URL.
fn policy_ref_values_unsafe(host: &Host, pattern: &str) -> bool {
    let Some(regex) = policy_reference_regex() else {
        return false;
    };
    for captures in regex.captures_iter(pattern) {
        let Some(name) = captures.get(1).map(|captured| captured.as_str()) else {
            continue;
        };
        let Some(value) = policy_env_value(host, name) else {
            continue;
        };
        if value.contains('?') || value.contains('#') {
            return true;
        }
        if policy_dot_segment_regex()
            .is_some_and(|regex| regex.is_match(&normalize_policy_path(&value)))
        {
            return true;
        }
    }
    false
}

/// The expanded URL's path (cut before `?`/`#`, after trimming the
/// control/space edges) carries a dot segment.
fn policy_has_dot_segment(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && bytes[start] <= 32 {
        start += 1;
    }
    while end > start && bytes[end - 1] <= 32 {
        end -= 1;
    }
    let trimmed = &text[start..end];
    let normalized = normalize_policy_path(trimmed);
    let cut = normalized.find(['?', '#']).map_or(normalized.as_str(), |at| &normalized[..at]);
    policy_dot_segment_regex().is_some_and(|regex| regex.is_match(cut))
}

/// The reference's path normalization for these checks: remove `[\t\n\r]`,
/// turn `\` into `/` and `%2e` (any case) into `.`.
fn normalize_policy_path(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\t' | b'\n' | b'\r' => {
                index += 1;
            }
            b'\\' => {
                out.push('/');
                index += 1;
            }
            b'%' if index + 2 < bytes.len()
                && bytes[index + 1] == b'2'
                && matches!(bytes[index + 2], b'e' | b'E') =>
            {
                out.push('.');
                index += 3;
            }
            _ => {
                let Some(character) = value[index..].chars().next() else {
                    break;
                };
                out.push(character);
                index += character.len_utf8();
            }
        }
    }
    out
}

/// One parsed URL predicate, the reference's component shape with the
/// wildcard star mapped back to `*`.
#[derive(Clone, Debug, Default)]
struct PolicyUrlParts {
    protocol: String,
    hostname: String,
    username: String,
    password: String,
    port: String,
    pathname: String,
    search: String,
    hash: String,
}

/// The reference's URL parse: replace `*` with an internal placeholder so
/// wildcards parse, retry once with a wildcard port (`:<placeholder>`) rewritten
/// to `:0`, and map the placeholder back to `*` in the parts. The
/// pattern's own sentinel stays distinct so the unsafe-expansion checks can
/// tell a literal pattern star from an injected one.
fn parse_policy_url(text: &str, pattern_star: &str) -> Option<PolicyUrlParts> {
    let star = format!("zzwildcard{}zz", &uuid::Uuid::new_v4().simple().to_string()[..16]);
    let substituted = text.replace('*', &star);
    let parsed = if let Ok(parsed) = reqwest::Url::parse(&substituted) {
        parsed
    } else {
        let patched = replace_policy_port_wildcard(&substituted, &star, pattern_star)?;
        if patched == substituted {
            return None;
        }
        reqwest::Url::parse(&patched).ok()?
    };
    let restore = |value: &str| value.replace(&star, "*");
    let query = parsed
        .query()
        .filter(|query| !query.is_empty())
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let fragment = parsed
        .fragment()
        .filter(|fragment| !fragment.is_empty())
        .map(|fragment| format!("#{fragment}"))
        .unwrap_or_default();
    Some(PolicyUrlParts {
        protocol: format!("{}:", parsed.scheme()),
        hostname: restore(parsed.host_str().unwrap_or("")),
        username: restore(parsed.username()),
        password: restore(parsed.password().unwrap_or("")),
        port: parsed.port().map(|port| port.to_string()).unwrap_or_default(),
        pathname: restore(parsed.path()),
        search: restore(&query),
        hash: restore(&fragment),
    })
}

/// The port-wildcard fallback: the reference's non-global port-wildcard
/// pattern replaces only the first match with `:0`.
fn replace_policy_port_wildcard(text: &str, star: &str, pattern_star: &str) -> Option<String> {
    for (colon, _) in text.match_indices(':') {
        let rest = &text[colon + 1..];
        let consumed = if rest.starts_with(star) {
            Some(star.len())
        } else if rest.starts_with(pattern_star) {
            Some(pattern_star.len())
        } else {
            None
        };
        let Some(consumed) = consumed else {
            continue;
        };
        let after = &rest[consumed..];
        if after.is_empty()
            || after.starts_with('/')
            || after.starts_with('?')
            || after.starts_with('#')
        {
            return Some(format!("{}:0{}", &text[..colon], after));
        }
    }
    None
}

fn entry_url(entry: &Value) -> Option<String> {
    entry.get("serverUrl").and_then(Value::as_str).map(str::to_owned)
}

fn entry_command(entry: &Value) -> Option<Vec<String>> {
    entry
        .get("serverCommand")
        .and_then(Value::as_array)
        .map(|entries| entries.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

fn config_command(config: &Value) -> Option<Vec<String>> {
    let command = config.get("command").and_then(Value::as_str)?;
    let mut line = vec![command.to_owned()];
    if let Some(args) = config.get("args").and_then(Value::as_array) {
        line.extend(args.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    Some(line)
}

fn config_url(config: &Value) -> Option<String> {
    config.get("url").and_then(Value::as_str).map(str::to_owned)
}

fn policy_entry_matches(entry: &Value, name: &str, config: &Value) -> bool {
    if entry_name(entry) == Some(name) {
        return true;
    }
    if let Some(command) = config_command(config)
        && entry_command(entry).is_some_and(|denied| denied == command)
    {
        return true;
    }
    if let Some(url) = config_url(config)
        && entry_url(entry).is_some_and(|pattern| url_pattern_matches(&url, &pattern))
    {
        return true;
    }
    false
}

const URL_WILDCARD_SENTINEL: &str = "zzwildcardzz";

/// The reference's URL wildcard matcher: `*` is valid at most once, a pattern
/// that parses as a URL matches protocol (or a `*` scheme), wildcard
/// host labels, port and path+query; a pattern that does not parse falls back
/// to an anchored `[^/]*`-per-star regex over the config URL.
fn url_pattern_matches(url: &str, pattern: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let Ok(target) = reqwest::Url::parse(url) else {
        return false;
    };
    let substituted = pattern.replace('*', URL_WILDCARD_SENTINEL);
    let mut wildcard_port = false;
    let parsed = if let Ok(parsed) = reqwest::Url::parse(&substituted) {
        parsed
    } else {
        let marker = format!(":{URL_WILDCARD_SENTINEL}");
        let mut patched = None;
        for (at, _) in substituted.match_indices(&marker) {
            let rest = &substituted[at + marker.len()..];
            if rest.is_empty()
                || rest.starts_with('/')
                || rest.starts_with('?')
                || rest.starts_with('#')
            {
                patched = Some(format!("{}:0{}", &substituted[..at], rest));
                break;
            }
        }
        if let Some(parsed) = patched.and_then(|candidate| reqwest::Url::parse(&candidate).ok()) {
            wildcard_port = true;
            parsed
        } else {
            let full = url_full_string(&target);
            let regex = wildcard_pattern_regex(pattern, "[^/]*");
            return regex::Regex::new(&format!("^{regex}$"))
                .is_ok_and(|regex| regex.is_match(&full));
        }
    };
    let scheme = parsed.scheme();
    if scheme != URL_WILDCARD_SENTINEL && scheme != target.scheme() {
        return false;
    }
    let target_host = target.host_str().unwrap_or("");
    let target_host = target_host.strip_suffix('.').unwrap_or(target_host).to_ascii_lowercase();
    let pattern_host = parsed.host_str().unwrap_or("");
    let pattern_host = pattern_host
        .strip_suffix('.')
        .unwrap_or(pattern_host)
        .to_ascii_lowercase()
        .replace(URL_WILDCARD_SENTINEL, "*");
    let host_regex = wildcard_pattern_regex(&pattern_host, "[^/]*");
    if !regex::Regex::new(&format!("^{host_regex}$"))
        .is_ok_and(|regex| regex.is_match(&target_host))
    {
        return false;
    }
    if parsed.port().is_none() && parsed.host_str().unwrap_or("").contains(URL_WILDCARD_SENTINEL) {
        wildcard_port = true;
    }
    if !wildcard_port && parsed.port() != target.port() {
        return false;
    }
    let pattern_path = parsed.path();
    let pattern_query = parsed.query().unwrap_or("");
    if (pattern_path == "/" || pattern_path.is_empty())
        && pattern_query.is_empty()
        && !substituted.ends_with('/')
    {
        return true;
    }
    let pattern_tail = format!(
        "{}{}",
        pattern_path,
        if pattern_query.is_empty() { String::new() } else { format!("?{pattern_query}") }
    )
    .replace(URL_WILDCARD_SENTINEL, "*");
    let target_tail = format!(
        "{}{}",
        target.path(),
        target.query().map(|query| format!("?{query}")).unwrap_or_default()
    );
    let path_regex = wildcard_pattern_regex(&pattern_tail, ".*");
    regex::Regex::new(&format!("^{path_regex}$")).is_ok_and(|regex| regex.is_match(&target_tail))
}

fn url_full_string(url: &reqwest::Url) -> String {
    let mut out = format!("{}//{}", url.scheme(), url.host_str().unwrap_or(""));
    if let Some(port) = url.port() {
        out.push(':');
        out.push_str(&port.to_string());
    }
    out.push_str(url.path());
    if let Some(query) = url.query() {
        out.push('?');
        out.push_str(query);
    }
    out
}

/// Escapes regex metacharacters in a wildcard pattern, turning `*` into the
/// placeholder (the reference's escape-before-replace order).
fn wildcard_pattern_regex(text: &str, star: &str) -> String {
    let mut out = String::new();
    for character in text.chars() {
        if character == '*' {
            out.push_str(star);
        } else {
            if matches!(
                character,
                '.' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\'
            ) {
                out.push('\\');
            }
            out.push(character);
        }
    }
    out
}

/// The `${NAME}` / `${NAME:-default}` environment pass a non-plugin MCP server
/// entry gets as its config loads (measured
/// 2026-12-07: a project header carrying the literal
/// `Bearer ${CLOUDFLARE_API_TOKEN}` is what `mcp.cloudflare.com` answers with
/// a 401, where the reference sends the resolved bearer). Fields follow the
/// reference's transport split: a stdio entry expands `command`, every `args`
/// element and every `env` value; an sse/http/ws entry expands `url` and
/// every header value in the remote-sink form; other entries pass through
/// untouched. An unset name takes its `:-` default or keeps its placeholder,
/// and the names are returned.
pub(crate) fn expand_config_entry(host: &Host, value: &Value) -> (DeepJson, Vec<String>) {
    let Some(entry) = value.as_object() else {
        return (DeepJson::new(clone_deep(value)), Vec::new());
    };
    let mut missing = Vec::new();
    let expand = |text: &str, remote: bool, missing: &mut Vec<String>| {
        Value::String(expand_env_for_host(host, text, remote, missing))
    };
    let mut map = serde_json::Map::new();
    match entry.get("type").and_then(Value::as_str) {
        None | Some("stdio") => {
            for (key, member) in entry {
                let member = match (key.as_str(), member) {
                    ("command", Value::String(text)) => expand(text, false, &mut missing),
                    ("args", Value::Array(items)) => Value::Array(
                        items
                            .iter()
                            .map(|item| match item {
                                Value::String(text) => expand(text, false, &mut missing),
                                other => clone_deep(other),
                            })
                            .collect(),
                    ),
                    ("env", Value::Object(values)) => Value::Object(
                        values
                            .iter()
                            .map(|(name, member)| {
                                let member = match member {
                                    Value::String(text) => expand(text, false, &mut missing),
                                    other => clone_deep(other),
                                };
                                (name.clone(), member)
                            })
                            .collect(),
                    ),
                    _ => clone_deep(member),
                };
                map.insert(key.clone(), member);
            }
        }
        Some("sse" | "http" | "ws") => {
            for (key, member) in entry {
                let member = match (key.as_str(), member) {
                    ("url", Value::String(text)) => expand(text, true, &mut missing),
                    ("headers", Value::Object(values)) => Value::Object(
                        values
                            .iter()
                            .map(|(name, member)| {
                                let member = match member {
                                    Value::String(text) => expand(text, true, &mut missing),
                                    other => clone_deep(other),
                                };
                                (name.clone(), member)
                            })
                            .collect(),
                    ),
                    _ => clone_deep(member),
                };
                map.insert(key.clone(), member);
            }
        }
        Some(_) => {
            return (DeepJson::new(clone_deep(value)), Vec::new());
        }
    }
    (DeepJson::new(Value::Object(map)), missing)
}

/// Loads the servers from `--mcp-config`, the project's `.mcp.json` and the
/// user config's `mcpServers` map, in that precedence. `filters` carries the
/// reference's project-scope gates: a disabled project settings source means
/// no `.mcp.json` read at all, and a rejected name never enters the set.
/// `project_base` is the original working directory project `.mcp.json`
/// discovery walks from: the reference keeps the launch directory there even
/// after `--worktree` moves the session cwd.
pub fn load(
    host: &Host,
    cwd: &Path,
    project_base: &Path,
    config_dir: Option<&Path>,
    flag_values: &[String],
    strict: bool,
    filters: &ProjectMcpFilters,
) -> Result<Vec<ServerSpec>, String> {
    let mut servers: Vec<ServerSpec> = Vec::new();
    let mut push = |spec: ServerSpec| {
        if let Some(existing) = servers.iter_mut().find(|existing| existing.name == spec.name) {
            *existing = spec;
        } else {
            servers.push(spec);
        }
    };
    let policy = McpPolicy::from_settings(host, cwd);
    if !strict {
        // The reference's user-config read returns an empty server set when the
        // user settings source is not enabled, so the user config's
        // `mcpServers` is never read (measured 2026-12-07 on the reference).
        if filters.user_source_enabled
            && let Some(config_dir) = config_dir
            && let Some(document) =
                read_config_silent(host, &host.settings().global_config_in(config_dir))
        {
            if let Some(map) = document.get("mcpServers").and_then(Value::as_object) {
                for (name, value) in map {
                    if schema_rejection(value).is_some() {
                        continue;
                    }
                    let (value, _) = expand_config_entry(host, value);
                    let Some(parsed) = parsed_loaded_config(&value) else {
                        continue;
                    };
                    if policy.blocks(name, &value) {
                        continue;
                    }
                    if let Some(transport) = transport_or_skip(&value) {
                        push(ServerSpec {
                            name: name.clone(),
                            source: "user",
                            transport,
                            config: configured_config(&value).map(DeepJson::new),
                            raw_config: Some(DeepJson::new(parsed)),
                            display_name: None,
                            icon_url: None,
                            config_type: raw_config_type(&value),
                            timeout: config_timeout_ms(&value),
                            always_load: config_always_load(&value),
                        });
                    }
                }
            }
            // serde's Drop is recursive: a deep store's document is released
            // iteratively.
            drop_deep(document);
        }
        // The reference's project-config read returns an empty server set when
        // the project settings source is not enabled, so `.mcp.json` is never
        // read
        // (measured 2026-12-06 on the reference). An unapproved project is
        // skipped too: its `.mcp.json` servers are neither loaded nor
        // dialled. With the source enabled every ancestor `.mcp.json` from
        // the project base up to the filesystem root is read root-most first;
        // a malformed file is skipped without blocking the farther ones and a
        // deeper file overrides a same-named server (measured 2026-12-15).
        if filters.source_enabled && host.settings().project_mcp_servers_approved(cwd) {
            // The trust store is read once for the whole walk: every
            // repo-scope helper sees the same refusal.
            let project_refusal: Option<String> = match config_dir {
                Some(config) => match host.settings().persisted_trust_state(cwd, config) {
                    TrustState::Trusted => None,
                    TrustState::Untrusted => {
                        Some("this workspace has no persisted trust".to_owned())
                    }
                    TrustState::Unreadable(_) => {
                        // Measured 2026-11-20: an unreadable store is treated
                        // exactly like no persisted trust, not as its own
                        // refusal.
                        Some("this workspace has no persisted trust".to_owned())
                    }
                },
                None => Some("this workspace has no persisted trust".to_owned()),
            };
            for project in project_config_paths(host, project_base) {
                let Some(document) = read_config_or_warn(host, &project) else {
                    continue;
                };
                if let Some(map) = document.get("mcpServers").and_then(Value::as_object) {
                    for (name, value) in map {
                        if filters.rejects(name) || schema_rejection(value).is_some() {
                            continue;
                        }
                        let (value, _) = expand_config_entry(host, value);
                        let Some(parsed) = parsed_loaded_config(&value) else {
                            continue;
                        };
                        if policy.blocks(name, &value) {
                            continue;
                        }
                        if let Some(mut transport) = transport_or_skip(&value) {
                            // A repo-scope helper is scrubbed and, in an
                            // untrusted workspace, not run at all (the
                            // reference's `missing_trust`).
                            if let Some(helper) = helper_of_mut(&mut transport) {
                                helper.scrub = true;
                                // The reference's stderr sentence names the
                                // server, the reason, the cwd and the store
                                // path (measured 2026-11-20).
                                helper.refusal = project_refusal.as_ref().map(|reason| {
                                    let store = config_dir
                                        .map(|config| host.settings().global_config_in(config))
                                        .map(|path| path.display().to_string())
                                        .unwrap_or_default();
                                    // The reference names the canonical cwd,
                                    // the same key the trust store uses
                                    // (`/var/folders` is `/private/var/folders`
                                    // on macOS).
                                    let shown = std::fs::canonicalize(cwd)
                                        .unwrap_or_else(|_| cwd.to_path_buf());
                                    format!(
                                        "MCP server '{name}': headersHelper not run \u{2014} {reason}; accept the trust dialog here once interactively, or set projects[\"{}\"].hasTrustDialogAccepted in {store}.",
                                        shown.display()
                                    )
                                });
                            }
                            push(ServerSpec {
                                name: name.clone(),
                                source: "project",
                                transport,
                                config: configured_config(&value).map(DeepJson::new),
                                raw_config: Some(DeepJson::new(parsed)),
                                display_name: None,
                                icon_url: None,
                                config_type: raw_config_type(&value),
                                timeout: config_timeout_ms(&value),
                                always_load: config_always_load(&value),
                            });
                        }
                    }
                }
                drop_deep(document);
            }
        }
    }
    let mut flag_errors: Vec<String> = Vec::new();
    for value in flag_values {
        let trimmed = js_trim(value);
        if trimmed.is_empty() {
            continue;
        }
        // The reference's discriminator (measured 2026-11-21): a value that
        // JSON-parses to something JS-truthy is inline (`42`, `true`, `"foo"`,
        // `[1]`, `{}`); a parse failure or a falsy value (`0`, `false`, `""`,
        // `null`) is a path.
        let inline = host.settings().parse_config_document(trimmed).filter(js_truthy);
        let document = if let Some(document) = inline {
            document
        } else {
            // The reference names the canonical cwd in its sentence.
            let base = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
            let path = if Path::new(trimmed).is_absolute() {
                PathBuf::from(trimmed)
            } else {
                base.join(trimmed)
            };
            match read_config_file(host, &path) {
                Ok(document) => document,
                Err(error) => {
                    flag_errors.push(error);
                    continue;
                }
            }
        };
        let Some(map) = document.get("mcpServers").and_then(Value::as_object) else {
            // The reference validates the document against its schema: a
            // non-object is `Invalid input`, an object without an object
            // `mcpServers` names the field (measured 2026-11-21). Every bad
            // value contributes one line under the shared header (measured
            // 2026-12-21).
            let is_object = document.is_object();
            drop_deep(document);
            flag_errors.push(if is_object {
                "mcpServers: Invalid input".to_owned()
            } else {
                "Invalid input".to_owned()
            });
            continue;
        };
        for (name, value) in map {
            // `--mcp-config` entries go through the same schema as the config
            // files: an invalid entry is skipped and a valid one reports the
            // parsed projection (measured 2026-11-21).
            if schema_rejection(value).is_some() {
                continue;
            }
            let (value, _) = expand_config_entry(host, value);
            let Some(parsed) = parsed_loaded_config(&value) else {
                continue;
            };
            if policy.blocks(name, &value) {
                continue;
            }
            if let Some(transport) = transport_or_skip(&value) {
                push(ServerSpec {
                    name: name.clone(),
                    source: "dynamic",
                    transport,
                    config: configured_config(&value).map(DeepJson::new),
                    raw_config: Some(DeepJson::new(parsed)),
                    // Projected to a string, never cloned out of the deep
                    // document: a deeply nested `displayName`/`iconUrl` is a
                    // value the schema leaves in place as an unknown key, and
                    // a raw clone (and later Drop) overflows the main thread.
                    display_name: value
                        .get("displayName")
                        .and_then(Value::as_str)
                        .map(|text| DeepJson::new(json!(text))),
                    icon_url: value
                        .get("iconUrl")
                        .and_then(Value::as_str)
                        .map(|text| DeepJson::new(json!(text))),
                    config_type: raw_config_type(&value),
                    timeout: config_timeout_ms(&value),
                    always_load: config_always_load(&value),
                });
            }
        }
        drop_deep(document);
    }
    if !flag_errors.is_empty() {
        // The reference reports every bad `--mcp-config` value as one line
        // under a single header (measured 2026-12-21).
        return Err(format!("Error: Invalid MCP configuration:\n{}", flag_errors.join("\n")));
    }
    // A server a previous `mcp_toggle` disabled is not connected; its
    // configured row still reports `disabled` in `mcp_status` (measured).
    let disabled = host.settings().disabled_mcp_servers(cwd);
    servers.retain(|spec| !disabled.contains(&spec.name));
    Ok(servers)
}

/// Unpacks the blocking project-server load a relocation runs: a clean load
/// returns its specs, while a load error or a failed blocking task reports
/// the cwd and cause through the host's stderr sink and yields nothing.
pub(crate) fn relocate_load_outcome(
    host: &Host,
    cwd: &Path,
    loaded: Result<Result<Vec<ServerSpec>, String>, tokio::task::JoinError>,
) -> Option<Vec<ServerSpec>> {
    match loaded {
        Ok(Ok(specs)) => Some(specs),
        Ok(Err(cause)) => {
            report_relocate_load_failure(host, cwd, &cause);
            None
        }
        Err(error) => {
            report_relocate_load_failure(host, cwd, &error.to_string());
            None
        }
    }
}

/// Writes one relocation load failure to the host's stderr sink, naming the
/// cwd and the cause.
fn report_relocate_load_failure(host: &Host, cwd: &Path, cause: &str) {
    host.stderr().write_stderr(&format!(
        "MCP relocation: server config load failed for {}: {cause}",
        cwd.display()
    ));
}

/// Reads a project or user config. A missing file is silent.
fn read_config_or_warn(host: &Host, path: &Path) -> Option<Value> {
    read_config_file(host, path).ok()
}

/// The global config's `mcpServers` read: an unreadable or malformed store is
/// absent here. The reference's fatal configuration error for a corrupt store
/// belongs to the settings layer (recorded as a measured residual); the MCP
/// layer must not print its own sentence over it.
fn read_config_silent(host: &Host, path: &Path) -> Option<Value> {
    // The shared read: lossy UTF-8 with a UTF-8 BOM stripped, so invalid
    // bytes inside a string are U+FFFD and a BOM'd file still parses. The
    // deep lenient parse keeps a deeply nested store's servers visible.
    let text = host.settings().read_config_text(path).ok()?;
    host.settings().parse_config_document(&text)
}

fn read_config_file(host: &Host, path: &Path) -> Result<Value, String> {
    // The sentence names the path as resolved (the caller's cwd is canonical),
    // not a canonicalised leaf: the reference prints the spelling it was
    // given (measured 2026-11-21). The caller prefixes the shared
    // `Error: Invalid MCP configuration:` header.
    let display = path.to_path_buf();
    let text = host.settings().read_config_text(path).map_err(|error| {
        // The reference's sentences (measured 2026-11-21): a missing file and
        // a non-directory component are "not found"; any other read failure
        // is Node's own rendering under `Failed to read file:`.
        match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
                format!("MCP config file not found: {}", display.display())
            }
            _ => {
                let detail = if error.raw_os_error() == Some(libc::EISDIR) {
                    node_error_no_path(&error, "read")
                } else {
                    node_error(&error, "open", &display.to_string_lossy())
                };
                format!("Failed to read file: Error: {detail}")
            }
        }
    })?;
    // The reference's own sentence for an unparseable config file (measured
    // 2026-11-21).
    host.settings()
        .parse_config_document(&text)
        .ok_or_else(|| "MCP config is not a valid JSON".to_owned())
}

/// One `mcpServers` entry as a transport. `None` means the entry carries
/// neither a `type` nor a `command` (a bare `url`): a config file registers
/// nothing for it, while `mcp_set_servers` turns the same shape into a failed
/// dynamic row with the spread sentence. `Some(Err(reason))` is a configured
/// server whose config cannot be used, so the caller names the reason instead
/// of dropping it. Both arms are reachable and pinned by tests
/// (`a_config_file_skips_every_unusable_entry_and_keeps_the_valid_one`,
/// `a_dynamic_set_names_unusable_entries_with_the_reference_sentences`).
pub(crate) fn transport(value: &Value) -> Option<Result<Transport, String>> {
    let kind = value.get("type").and_then(Value::as_str);
    let header_config = |value: &Value| {
        value
            .get("headersHelper")
            .and_then(Value::as_str)
            .map(|command| HeadersHelper::configured(command.to_owned()))
    };
    match kind {
        Some("sse") => Some(match value.get("url").and_then(Value::as_str) {
            Some(url) => Ok(Transport::Sse {
                url: url.to_owned(),
                headers: headers(value),
                headers_helper: header_config(value),
            }),
            // Measured 2026-11-20 with `mcp_set_servers`: a url-less remote
            // entry is added as a row and the dial reports this sentence.
            // A config file carrying the same entry is skipped silently.
            None => Err(UNPARSEABLE_URL.to_owned()),
        }),
        Some("http") => Some(match value.get("url").and_then(Value::as_str) {
            Some(url) => Ok(Transport::Http {
                url: url.to_owned(),
                headers: headers(value),
                headers_helper: header_config(value),
            }),
            None => Err(UNPARSEABLE_URL.to_owned()),
        }),
        Some("stdio") | None => {
            let command = value.get("command").and_then(Value::as_str);
            if kind.is_none() && command.is_none() {
                return None;
            }
            Some(match command {
                Some(command) => Ok(Transport::Stdio {
                    command: command.to_owned(),
                    args: value
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|args| {
                            args.iter().filter_map(Value::as_str).map(str::to_owned).collect()
                        })
                        .unwrap_or_default(),
                    env: value
                        .get("env")
                        .and_then(Value::as_object)
                        .map(|env| {
                            env.iter()
                                .filter_map(|(name, value)| {
                                    value.as_str().map(|value| (name.clone(), value.to_owned()))
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                }),
                // Measured 2026-11-20 with `mcp_set_servers`: the reference
                // spreads the absent command list and reports the TypeError
                // sentence; a config file carrying the same entry is skipped
                // silently.
                None => Err(SPREAD_SENTENCE.to_owned()),
            })
        }
        // The reference dials a WebSocket transport: the same handshake over
        // one frame channel, `Sec-WebSocket-Protocol: mcp` at the upgrade
        // (measured 2026-11-27). An entry with no url keeps the measured
        // unreachable-dial sentence.
        Some("ws") => Some(match value.get("url").and_then(Value::as_str) {
            Some(url) => Ok(Transport::Ws { url: url.to_owned(), headers: headers(value) }),
            None => Err(ws_failure_sentence(value)),
        }),
        // Measured 2026-11-20 with `mcp_set_servers`: the reference's own
        // error detail redaction fails on this shape and the row carries
        // that sentence; a config file carrying the same entry is skipped
        // silently.
        Some(_) => Some(Err(REDACTION_FAILED.to_owned())),
    }
}

/// The measured `mcp_set_servers` sentence for a `type:"ws"` entry whose
/// origin cannot be dialled: `WebSocket connection to '<origin>' failed:
/// Failed to connect` (measured 2026-11-20; the origin drops the path).
fn ws_failure_sentence(value: &Value) -> String {
    let url = value.get("url").and_then(Value::as_str).unwrap_or_default();
    let origin = reqwest::Url::parse(url)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?;
            let port = url.port().map(|port| format!(":{port}")).unwrap_or_default();
            Some(format!("{}://{host}{port}", url.scheme()))
        })
        .unwrap_or_else(|| url.to_owned());
    format!("WebSocket connection to '{origin}' failed: Failed to connect")
}

/// The reference's sentence for a remote entry with no parseable url.
pub(crate) const UNPARSEABLE_URL: &str = "TypeError dialing [unparseable url] (ERR_INVALID_URL)";
/// The reference's sentence for an entry whose command spread fails.
pub(crate) const SPREAD_SENTENCE: &str =
    "Spread syntax requires ...iterable not be null or undefined";
/// The reference's sentence when its own detail redaction fails.
pub(crate) const REDACTION_FAILED: &str = "[mcp error detail unavailable: redaction failed]";

/// A `mcpServers` entry's transport for the config-load path. A configured
/// but unusable entry is skipped silently: measured 2026-11-20, the
/// reference registers no row and writes no stderr for any of these shapes
/// in a config file (the dynamic `mcp_set_servers` path does add a failed
/// row with the sentence).
pub(crate) fn transport_or_skip(value: &Value) -> Option<Transport> {
    match transport(value) {
        Some(Ok(transport)) => Some(transport),
        Some(Err(_)) | None => None,
    }
}

/// A `mcpServers` entry as a transport for the dynamic `mcp_set_servers`
/// path, which spreads a stdio entry's `args` before spawning. Measured
/// 2026-12-07: the reference throws
/// `Spread syntax requires ...iterable not be null or undefined` before it
/// spawns anything when `args` is absent or null, and the set reply's errors
/// map and the status row both carry that sentence. A config file carrying
/// the same entry spawns with no arguments (its loader defaults `args`), so
/// this rule stays on the dynamic path and `transport` keeps the config
/// reading.
pub(crate) fn dynamic_transport(value: &Value) -> Option<Result<Transport, String>> {
    let stdio = matches!(value.get("type").and_then(Value::as_str), Some("stdio") | None);
    if stdio
        && value.get("command").and_then(Value::as_str).is_some()
        && value.get("args").is_none_or(Value::is_null)
    {
        return Some(Err(SPREAD_SENTENCE.to_owned()));
    }
    transport(value)
}

pub(crate) fn headers(value: &Value) -> BTreeMap<String, String> {
    value
        .get("headers")
        .and_then(Value::as_object)
        .map(|headers| {
            headers
                .iter()
                .filter_map(|(name, value)| {
                    value.as_str().map(|value| (name.clone(), value.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The identity a turn stamps on the deferred `notifications/tools/list_changed`
/// notices its own tool calls' POST response streams queue. A turn sharing the
/// [`McpHost`] (a background subagent) releases only its own owner's notices,
/// so it cannot drain another turn's notice before that turn's round request
/// is assembled. Owners are minted once per turn tree: a main session reuses
/// one across its turns, and every subagent gets its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeferredToolsOwner(u64);

impl DeferredToolsOwner {
    /// A fresh owner, distinct from every other minted owner in the process.
    pub fn next() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// The connected servers in configuration order. The rows sit behind a lock
/// because a control-plane toggle or reconnect mutates them while turns read
/// the advertised set.
pub struct McpHost {
    pub(crate) host: Host,
    pub(crate) servers: std::sync::RwLock<Vec<McpServer>>,
    /// A launched project stdio child's outcome is published only after its
    /// hold passes: the reference spawns the child during launch but answers
    /// an early control `pending` whatever the handshake has done (see
    /// `PROJECT_STDIO_PUBLISH_HOLD`).
    pub(crate) publish_holds: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    /// Whether every launch-time connect has settled; `wait_ready` gates the
    /// control-plane reads on it while the pending rows answer.
    pub(crate) connected: std::sync::atomic::AtomicBool,
    pub(crate) ready: tokio::sync::Notify,
    /// Test-only hook run inside the readiness wait after the connected flag
    /// is read and before the waiter awaits, to exercise the notify race.
    #[cfg(test)]
    pub(crate) ready_wait_hook: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// The first turn's prewait deadline, fixed at its first read so the init
    /// event and the turn's request share one bounded wait.
    pub(crate) prewait_deadline: std::sync::OnceLock<tokio::time::Instant>,
    /// The reference's launch rule: a launch set carrying a `--mcp-config`
    /// (dynamic-source) server owes its connects the whole `MCP_TIMEOUT` as
    /// the first-turn prewait, not the 2 s default (measured 2026-12-09).
    /// Config-file and plugin servers do not set it.
    pub(crate) explicit_config_wait: bool,
    /// Each server's raw config `timeout` (ms) by name: the tool-call timeout
    /// and the idle watchdog's ceiling read it, while `MCP_TIMEOUT` stays the
    /// connect budget alone.
    pub(crate) server_timeouts: std::sync::RwLock<HashMap<String, f64>>,
    /// `MCP_CONNECTION_NONBLOCKING` resolved at launch: only its explicit
    /// false spelling makes the first turn await every connect.
    pub(crate) blocking_connects: bool,
    /// Names whose config marks `alwaysLoad === true`: awaited before the
    /// first turn even in the default nonblocking mode.
    pub(crate) required_servers: std::sync::RwLock<HashSet<String>>,
    /// Names `mcp_set_servers` added (not `--mcp-config` rows): their tools
    /// stay advertised while a `disabled` toggle holds, and a tool call
    /// re-dials the server on demand.
    pub(crate) dynamic_set: std::sync::RwLock<HashSet<String>>,
    /// The user agent the host was connected with; a lazy re-dial for a
    /// disabled dynamic-set tool call reuses it.
    pub(crate) user_agent: std::sync::RwLock<String>,
    /// When the connect stage began (the first connect gate opened): the
    /// anchor for the `MCP_CONNECT_TIMEOUT_MS` startup wait (measured from the
    /// reference's connect start rather than from launch).
    pub(crate) connects_started: std::sync::OnceLock<tokio::time::Instant>,
    /// The reconnect queue a transport's reader posts to when its retry ladder
    /// closes it; `launch` runs the supervisor that drains it.
    pub(crate) reconnect: Option<mpsc::UnboundedSender<String>>,
    /// `set_mcp_permission_mode_override`: a per-server mode pinned over the
    /// control channel, keyed by the server's exact name. The reference keeps
    /// it on the session's permission context; the gate reads it here.
    pub(crate) permission_mode_overrides: std::sync::RwLock<HashMap<String, Mode>>,
    /// The queue a reader posts its server name and connection gate to on
    /// `notifications/tools/list_changed`; `launch` runs the supervisor that
    /// refetches the server's tool list.
    pub(crate) tools_changed: Option<mpsc::UnboundedSender<ToolsChangedNotice>>,
    /// Notices a POST response stream carried for `notifications/tools/
    /// list_changed`, drained into the supervisor once the round's request is
    /// assembled (the reference's microtask-ordered handler; measured on
    /// 2.1.280, deferral-on 2026-12-27).
    pub(crate) deferred_tools_changed: std::sync::Arc<std::sync::Mutex<Vec<ToolsChangedNotice>>>,
    /// Names whose connect is in flight, refcounted per dial: the
    /// tools-changed supervisor waits while a server is being re-dialled
    /// instead of reading the stale row, and a concurrent dial for the same
    /// name keeps the mark until the last one lands.
    pub(crate) connecting: std::sync::Mutex<HashMap<String, usize>>,
    /// Opens the launch-time connects. The reference answers an early control
    /// from its control plane before its launch connects settle (an immediate
    /// `mcp_status` reads `pending` on both project shapes, measured) while a
    /// read three seconds in sees a fast refusal settled; this crate's own
    /// startup finishes faster than the reference's, so the connects open on
    /// the first turn's wait or after the startup window rather than racing
    /// the first queued control.
    pub(crate) connect_gate: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// Opens the launch-time connects once the startup phase has published
    /// the live session id; a stdio child's environment carries the live id,
    /// so a spawn before it exists is stale (measured 2026-12-09). The
    /// reference waits on the policy-limits verdict here; this crate does not.
    pub(crate) startup_gate: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl McpHost {
    pub fn new(host: Host) -> Self {
        Self {
            host,
            servers: std::sync::RwLock::new(Vec::new()),
            publish_holds: std::sync::Mutex::new(HashMap::new()),
            connected: std::sync::atomic::AtomicBool::new(false),
            ready: tokio::sync::Notify::new(),
            #[cfg(test)]
            ready_wait_hook: std::sync::Mutex::new(None),
            prewait_deadline: std::sync::OnceLock::new(),
            explicit_config_wait: false,
            server_timeouts: std::sync::RwLock::new(HashMap::new()),
            blocking_connects: false,
            required_servers: std::sync::RwLock::new(HashSet::new()),
            dynamic_set: std::sync::RwLock::new(HashSet::new()),
            user_agent: std::sync::RwLock::new(String::new()),
            connects_started: std::sync::OnceLock::new(),
            reconnect: None,
            permission_mode_overrides: std::sync::RwLock::new(HashMap::new()),
            tools_changed: None,
            deferred_tools_changed: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            connecting: std::sync::Mutex::new(HashMap::new()),
            connect_gate: std::sync::Mutex::new(None),
            startup_gate: std::sync::Mutex::new(None),
        }
    }

    pub fn host(&self) -> &Host {
        &self.host
    }
}

/// How long host teardown waits for tracked stdio close workers to finish
/// their bounded wait ladder before leaving them to complete on their own.
const CLOSE_WORKER_TEARDOWN_WAIT: Duration = Duration::from_millis(750);

impl Drop for McpHost {
    /// Drops the server rows and their live clients first so every connected
    /// stdio child is signalled synchronously and its close worker spawned,
    /// then joins the tracked close workers with a bounded wait so a process
    /// exit cannot leave a child or its process group behind.
    fn drop(&mut self) {
        let servers = match self.servers.write() {
            Ok(mut servers) => std::mem::take(&mut *servers),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        };
        drop(servers);
        join_close_workers(CLOSE_WORKER_TEARDOWN_WAIT);
    }
}

/// Clears one dial's `connecting` mark on every return path.
pub(crate) struct ConnectingGuard<'a> {
    pub(crate) host: &'a McpHost,
    pub(crate) name: String,
}

impl Drop for ConnectingGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut connecting) = self.host.connecting.lock()
            && let Some(count) = connecting.get_mut(&self.name)
        {
            *count = count.saturating_sub(1);
            let landed = *count == 0;
            if landed {
                connecting.remove(&self.name);
            }
        }
    }
}

/// Places one batch-dialed row as soon as its dial settles, keeping the batch's
/// slot order among the rows already landed after `base_len`.
fn insert_landed_row(
    servers: &mut Vec<McpServer>,
    base_len: usize,
    landed: &mut [bool],
    slot: usize,
    row: McpServer,
) {
    let before =
        landed.get(..slot).map_or(0, |earlier| earlier.iter().filter(|&&done| done).count());
    let position = (base_len + before).min(servers.len());
    servers.insert(position, row);
    if let Some(entry) = landed.get_mut(slot) {
        *entry = true;
    }
}

/// The reference's command-table filter: a row whose `userInvocable` is
/// explicitly `false` leaves the typed slash surface and
/// `init.slash_commands`, while the Skill tool still resolves it. A row
/// without the field (a plain MCP prompt) is invocable; a skill row's
/// `isHidden` is derived from the same flag.
pub(crate) fn command_user_invocable(command: &Value) -> bool {
    command["userInvocable"].as_bool() != Some(false)
}

/// One server's connect, shared by the startup set and a plugin reload. A
/// connected server's `prompts/list` rows become commands named
/// `mcp__<server>__<prompt>`, described by the config's `prompts.<name>`
/// override when it carries one, else the prompt's own description. The
/// validated rows run through the reference's Unicode sanitisation first, so
/// the command name, description and declared arguments all come from the
/// sanitised copy; a row that fails to sanitise yields an empty command list
/// for the server (the reference's prompt-list catch). The reference adds
/// `<server>:<prompt>` aliases only for a first-party design-server URL and
/// reads official-plugin description overrides from a GrowthBook payload;
/// neither path is reachable in this harness, so both are left out.
/// Transcribed from the 2.1.280 reference - the reference's live
/// `tengu_mcp_skills` gate is unmeasured.
pub(crate) fn prompt_commands(
    server: &str,
    config: Option<&Value>,
    prompts: &[Value],
) -> Vec<Value> {
    let overrides = config.and_then(|config| config.get("prompts"));
    let Some(prompts) = prompts.iter().map(sanitize_unicode_value).collect::<Option<Vec<Value>>>()
    else {
        return Vec::new();
    };
    prompts
        .iter()
        .filter_map(|prompt| {
            let name = prompt.get("name").and_then(Value::as_str)?;
            let description = overrides
                .and_then(|map| map.get(name))
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .or_else(|| prompt.get("description").and_then(Value::as_str))
                .unwrap_or("");
            let arg_names: Vec<Value> = prompt
                .get("arguments")
                .and_then(Value::as_array)
                .map(|arguments| {
                    arguments.iter().filter_map(|argument| argument.get("name").cloned()).collect()
                })
                .unwrap_or_default();
            Some(json!({
                "type": "prompt",
                "name": format!("mcp__{}__{name}", McpHost::tool_server_name(server)),
                "description": description,
                "hasUserSpecifiedDescription": !description.is_empty(),
                "contentLength": 0,
                "isMcp": true,
                "loadedFrom": "mcp",
                "isHidden": false,
                "source": "mcp",
                "argNames": arg_names,
                // The prompt's declared arguments, positional order and
                // `required` flags: the expansion's argument mapping and its
                // missing-argument sentence read them.
                "arguments": prompt.get("arguments").cloned().unwrap_or_else(|| json!([])),
            }))
        })
        .collect()
}

/// How long a launched project stdio child's outcome stays out of the status
/// surfaces. The reference spawns the child and sends its `initialize` during
/// launch (measured 2026-12-08: a stub logs the frames at 1-2 ms), yet its
/// first control answers report the row `pending` - for a child that exits, a
/// `/bin/cat` echo and a healthy server alike - and publish the real state
/// ~150-200 ms in (pending at 100 ms, settled by 200 ms on every measured
/// shape). A command that never spawns is the exception: its `posix_spawn`
/// failure is in the first answer.
pub(crate) const PROJECT_STDIO_PUBLISH_HOLD: std::time::Duration =
    std::time::Duration::from_millis(150);

pub(crate) async fn connect_spec(
    host: &Host,
    spec: ServerSpec,
    user_agent: &str,
    reconnect: Option<mpsc::UnboundedSender<String>>,
    tools_changed: Option<ToolsChanged>,
) -> McpServer {
    connect_spec_with_hold(host, spec, user_agent, reconnect, tools_changed).await.0
}

/// `connect_spec`, plus the status-surface hold its row needs: `Some(window)`
/// when a project stdio child actually spawned (its connect outcome must read
/// `pending` until the window passes), `None` otherwise.
pub(crate) async fn connect_spec_with_hold(
    host: &Host,
    spec: ServerSpec,
    user_agent: &str,
    reconnect: Option<mpsc::UnboundedSender<String>>,
    tools_changed: Option<ToolsChanged>,
) -> (McpServer, Option<std::time::Duration>) {
    let ServerSpec {
        name,
        source,
        transport,
        config,
        raw_config,
        display_name,
        icon_url,
        config_type,
        timeout: _,
        always_load: _,
    } = spec;
    let auth = RemoteAuth::for_server();
    let is_stdio = matches!(transport, Transport::Stdio { .. });
    let (server, spawned) = match connect_transport_within_queued(
        host,
        &transport,
        user_agent,
        &name,
        &auth,
        connect_budget(host),
        reconnect,
        tools_changed,
    )
    .await
    {
        Ok((client, handshake)) => (
            McpServer {
                name: name.clone(),
                source,
                status: ConnectionStatus::Connected,
                commands: server_commands(
                    &name,
                    config.as_deref(),
                    &handshake.prompts,
                    &handshake.skills,
                ),
                resource_rows: handshake.resource_rows,
                tools: handshake.tools,
                instructions: handshake.instructions,
                resources: handshake.resources,
                transport,
                client: Some(std::sync::Arc::new(tokio::sync::Mutex::new(client))),
                error: None,
                error_code: None,
                server_info: handshake.server_info,
                dynamic_config: config,
                equality_config: raw_config,
                display_name: display_name.map(DeepJson::into_value),
                icon_url: icon_url.map(DeepJson::into_value),
                config_type,
                capabilities: handshake.capabilities,
                protocol_version: handshake.protocol_version,
            },
            true,
        ),
        Err(failure) => {
            // The budget expiry fails the server and the turn still runs: a
            // stdio initialize that never settles before the budget (silence,
            // or a malformed JSON-RPC error with no string message) reports
            // `failed` in `system init` (the row carries no error field; the
            // connect sentence rides the server's error for the status rows),
            // and a working API exits 0 through the turn (measured 2026-11-26
            // on both the silent and the malformed server, with a working and
            // an unreachable API). The reference SDK request itself never
            // settles, so the failure is the outer budget's, not the
            // initialize answer's.
            // A headersHelper guard expiry abandons the connect: the
            // reference leaves the server pending with no error (measured
            // 2026-11-20).
            // A remote 401 or 403 answers the reference's `needs-auth` state
            // with no error sentence (measured 2026-11-26; 403 measured
            // 2026-12-27).
            let aborted = matches!(&failure, ConnectFailure::Abandoned);
            let auth_required = matches!(&failure, ConnectFailure::AuthRequired { .. });
            // A child that never spawned is the one stdio connect outcome the
            // reference reports before its startup hold: only a real spawn
            // can leave the row `pending` until the hold passes.
            let spawned =
                !matches!(&failure, ConnectFailure::SpawnFailed(_) | ConnectFailure::Abandoned);
            let error_code = connect_failure_error_code(host, &transport, &failure, &auth);
            let error = match &failure {
                // Abandoned leaves the row pending with no error; the
                // `needs-auth` row carries no sentence either.
                ConnectFailure::Abandoned | ConnectFailure::AuthRequired { .. } => None,
                ConnectFailure::TimedOut(budget) => Some(timeout_sentence(&name, *budget)),
                // A remote connect that failed answers the reference's dial
                // sentence, as the control-plane path does; a raw status row
                // (reload_plugins) reports that sentence.
                ConnectFailure::Message(error) => match &transport {
                    Transport::Http { url, .. } => Some(
                        connect_failure(host, &name, url).await.unwrap_or_else(|| error.clone()),
                    ),
                    // The legacy SSE client wraps the dial probe's reason in
                    // its `SSE error: ` prefix (measured 2026-12-27).
                    Transport::Sse { url, .. } => Some(
                        connect_failure(host, &name, url)
                            .await
                            .map_or_else(|| error.clone(), |reason| format!("SSE error: {reason}")),
                    ),
                    _ => Some(error.clone()),
                },
                // The spawn's own sentence, as the reference reports it (a
                // missing command answers `ENOENT: ... posix_spawn 'stdio'`).
                ConnectFailure::SpawnFailed(error) => Some(error.clone()),
            };
            let error = apply_endpoint_not_found(&transport, error_code.as_deref(), error);
            let error_code = error_code.or_else(|| {
                error.as_deref().and_then(|sentence| sentence_error_code(host, sentence))
            });
            // The reference's status-error sanitizer runs on the sentence
            // before the failed state carries it (measured
            // 2026-12-08: a version-negotiation timeout redacts its URL's
            // path segment).
            let error = error.map(|sentence| auth.sanitized_status_error(&transport, &sentence));
            (
                McpServer {
                    name,
                    source,
                    status: if aborted {
                        ConnectionStatus::Pending
                    } else if auth_required {
                        ConnectionStatus::NeedsAuth
                    } else {
                        ConnectionStatus::Failed
                    },
                    tools: Vec::new(),
                    commands: Vec::new(),
                    resource_rows: None,
                    instructions: None,
                    resources: false,
                    transport,
                    client: None,
                    error,
                    error_code,
                    server_info: None,
                    dynamic_config: config,
                    equality_config: raw_config,
                    display_name: display_name.map(DeepJson::into_value),
                    icon_url: icon_url.map(DeepJson::into_value),
                    config_type,
                    capabilities: json!({}),
                    protocol_version: None,
                },
                spawned,
            )
        }
    };
    // A launched project stdio child's outcome is held from the status
    // surfaces for the reference's startup window, whether the handshake
    // connected or failed: `/bin/cat` echoes the initialize and its
    // method-not-found reply completes in ~2 ms, yet the reference's first
    // answers still read `pending` (measured 2026-12-08).
    let hold = (spawned && source == "project" && is_stdio).then_some(PROJECT_STDIO_PUBLISH_HOLD);
    (server, hold)
}

/// The reference truncates a status row's failure sentence (measured
/// 2026-11-26 on the union-dump sentence): the first 2506 characters, then a
/// final `     …` line - 2513 characters in all, the ellipsis at index 2512,
/// no trailing newline. Shorter sentences are unchanged.
pub(crate) fn truncated_status_error(sentence: &str) -> String {
    const LIMIT: usize = 2506;
    if sentence.chars().count() <= LIMIT {
        return sentence.to_owned();
    }
    let mut cut: String = sentence.chars().take(LIMIT).collect();
    cut.push_str("\n     …");
    cut
}

/// The config values the reference's status-error sanitizer reads, as the
/// transport carries them.
pub(crate) fn redaction_source(transport: &Transport) -> crate::redact::RedactionSource<'_> {
    redaction_source_with_headers(transport, None)
}

/// The redaction source for a dial that resolved headers at connect time:
/// the headers a `headersHelper` answered with replace the transport's static
/// header map so a helper-supplied secret in a failure sentence is redacted.
pub(crate) fn redaction_source_with_resolved<'a>(
    transport: &'a Transport,
    resolved_headers: &'a BTreeMap<String, String>,
) -> crate::redact::RedactionSource<'a> {
    redaction_source_with_headers(transport, Some(resolved_headers))
}

fn redaction_source_with_headers<'a>(
    transport: &'a Transport,
    resolved_headers: Option<&'a BTreeMap<String, String>>,
) -> crate::redact::RedactionSource<'a> {
    let header_values = |headers: &'a BTreeMap<String, String>| -> Vec<&'a str> {
        headers.values().map(String::as_str).collect()
    };
    match transport {
        Transport::Stdio { env, .. } => crate::redact::RedactionSource {
            kind: Some("stdio"),
            env: env.values().map(String::as_str).collect(),
            ..crate::redact::RedactionSource::default()
        },
        Transport::Http { url, headers, .. } => crate::redact::RedactionSource {
            kind: Some("http"),
            url: Some(url),
            headers: header_values(resolved_headers.unwrap_or(headers)),
            ..crate::redact::RedactionSource::default()
        },
        Transport::Sse { url, headers, .. } => crate::redact::RedactionSource {
            kind: Some("sse"),
            url: Some(url),
            headers: header_values(resolved_headers.unwrap_or(headers)),
            ..crate::redact::RedactionSource::default()
        },
        Transport::Ws { url, headers } => crate::redact::RedactionSource {
            kind: Some("ws"),
            url: Some(url),
            headers: header_values(resolved_headers.unwrap_or(headers)),
            ..crate::redact::RedactionSource::default()
        },
    }
}

/// A failed server's sentence as the reference's status-error sanitizer
/// leaves it.
pub(crate) fn sanitized_status_error(transport: &Transport, sentence: &str) -> String {
    crate::redact::sanitize_status_error(&redaction_source(transport), sentence)
}

/// The reference's configured-connect outcome: a configured connect answers
/// success only for a connected row, the row's error sentence for a failed
/// one, and `Server status: <status>` for any other landed status.
pub(crate) fn configured_connect_outcome(
    status: ConnectionStatus,
    error: Option<&str>,
) -> Result<(), String> {
    match status {
        ConnectionStatus::Connected => Ok(()),
        ConnectionStatus::Failed => Err(error.unwrap_or("Connection failed").to_owned()),
        status => Err(format!("Server status: {}", status.as_str())),
    }
}

/// Waits until `connected` reports true, or `deadline` (when set) passes.
/// Registers the `notified` future (`enable`) before the flag check, so a
/// `mark_connected` that stores the flag and calls `notify_waiters` between
/// the check and the await cannot be lost: a bare `notified.await` registers
/// only on its first poll, after the flag was already read false.
async fn wait_for_connected<F, H>(
    ready: &tokio::sync::Notify,
    connected: F,
    deadline: Option<tokio::time::Instant>,
    before_wait: H,
) where
    F: Fn() -> bool,
    H: Fn(),
{
    loop {
        let notified = ready.notified();
        tokio::pin!(notified);
        let _ = notified.as_mut().enable();
        if connected() {
            return;
        }
        before_wait();
        match deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() || tokio::time::timeout(remaining, notified).await.is_err() {
                    return;
                }
            }
            None => notified.await,
        }
    }
}

impl McpHost {
    pub(crate) fn read_servers(&self) -> std::sync::RwLockReadGuard<'_, Vec<McpServer>> {
        self.servers.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn write_servers(&self) -> std::sync::RwLockWriteGuard<'_, Vec<McpServer>> {
        self.servers.write().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `name` was added by `mcp_set_servers` (rather than arriving
    /// from `--mcp-config`).
    pub(crate) fn is_dynamic_set(&self, name: &str) -> bool {
        self.dynamic_set.read().unwrap_or_else(std::sync::PoisonError::into_inner).contains(name)
    }

    /// Whether a row contributes tools to the advertised surface: a connected
    /// server, or a `disabled` row that `mcp_set_servers` added (the
    /// reference's dynamic-clients layer keeps those tools beside the engine
    /// set).
    pub(crate) fn serves_advertised_tools(&self, server: &McpServer) -> bool {
        server.status == ConnectionStatus::Connected
            || (server.status == ConnectionStatus::Disabled && self.is_dynamic_set(&server.name))
    }

    /// Whether `WaitForMcpServers` joins the tool list: never. Under the
    /// always-on tool search the reference advertises it from neither the
    /// init list nor a request, a pending server included, and a forced call
    /// answers the disabled-session sentence; the still-connecting servers
    /// travel in the deferred reminder's paragraph instead (measured on
    /// 2.1.280, deferral-on 2026-12-27).
    pub fn wait_for_servers_advertised(&self) -> bool {
        false
    }

    /// The still-connecting MCP server names, sorted: the deferred reminder's
    /// still-connecting paragraph and the `deferred_tools_delta` rows name
    /// them (measured on 2.1.280, deferral-on 2026-12-27).
    pub fn pending_server_names(&self) -> Vec<String> {
        let mut names = self.status_names(ConnectionStatus::Pending);
        names.sort();
        names
    }

    /// Whether `RefreshMcpTools` joins the tool list: the reference's
    /// `isEnabled` is "any MCP client entry exists", so the env switch with
    /// a failed-only or pending server still advertises it (measured
    /// 2026-11-28; 2026-12-22).
    pub fn refresh_tools_advertised(&self) -> bool {
        self.host.settings().env_flag("CLAUDE_CODE_ENABLE_REFRESH_MCP_TOOLS")
            && !self.read_servers().is_empty()
    }

    /// The launch tools the init list gains: `RefreshMcpTools` under its gate
    /// (`WaitForMcpServers` never joins under the always-on tool search;
    /// measured on 2.1.280, deferral-on 2026-12-27).
    pub fn launch_tool_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if self.refresh_tools_advertised() {
            names.push("RefreshMcpTools".to_owned());
        }
        names
    }

    /// `CLAUDE_CODE_MCP_STARTUP_WAIT_MS` when it reads as a non-negative
    /// number, clamped to the platform's millisecond ceiling
    /// (`2147483647` ms) so the first turn's deadline arithmetic stays in
    /// range: the first turn waits at most that long for launching servers,
    /// then runs with their rows pending (measured 2026-11-28).
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the value is checked finite and non-negative and clamped to the millisecond ceiling before the cast"
    )]
    pub fn startup_wait_budget(host: &Host) -> Option<std::time::Duration> {
        host.settings()
            .env_value("CLAUDE_CODE_MCP_STARTUP_WAIT_MS")
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|milliseconds| milliseconds.is_finite() && *milliseconds >= 0.0)
            .map(|milliseconds| {
                std::time::Duration::from_millis(milliseconds.min(MAX_TOOL_TIMEOUT_MS) as u64)
            })
    }

    /// `WaitForMcpServers`: waits at most the reference's fixed 5000 ms
    /// budget for the selected server set, then reports each selected
    /// server's state - the reference's object (measured 2026-11-28, and
    /// 2026-12-22 for the selection and wire-alias rules: `ready`,
    /// `connected`, `cached`, `failed`, `stillPending`, `needsAuth`,
    /// `disabled`, `unconfigured`, `unknown`). The selection is the
    /// reference's: the named `servers` when non-empty, else every
    /// pending server's name, else every failed server's name; a selected
    /// name matches a registered server by exact name or wire-name form, and
    /// a selected name that matches no registered server is `unknown`.
    /// `ready` requires no still-pending, failed, needs-auth, disabled or
    /// unknown server among the selection. The wait loop's budget is the
    /// reference's fixed 5000 ms, independent of
    /// `CLAUDE_CODE_MCP_STARTUP_WAIT_MS`, which only bounds the init/first
    /// turn prewait (measured 2026-12-22).
    pub async fn wait_for_mcp_servers(&self, input: &Value) -> Value {
        let asked: Vec<String> = input
            .get("servers")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let selected: Vec<String> = if asked.is_empty() {
            let pending = self.status_names(ConnectionStatus::Pending);
            if pending.is_empty() { self.status_names(ConnectionStatus::Failed) } else { pending }
        } else {
            asked
        };
        let wanted_wire: std::collections::HashSet<String> =
            selected.iter().map(|name| wire_name(name)).collect();
        let budget = std::time::Duration::from_millis(5000);
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            let any_pending = {
                let servers = self.read_servers();
                servers.iter().any(|entry| {
                    entry.status == ConnectionStatus::Pending
                        && wanted_wire.contains(&wire_name(&entry.name))
                })
            };
            if !any_pending || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let mut connected = Vec::new();
        let mut cached = Vec::new();
        let mut failed = Vec::new();
        let mut still_pending = Vec::new();
        let mut needs_auth = Vec::new();
        let mut disabled = Vec::new();
        let mut matched_wire = std::collections::HashSet::new();
        {
            let servers = self.read_servers();
            for entry in
                servers.iter().filter(|entry| wanted_wire.contains(&wire_name(&entry.name)))
            {
                matched_wire.insert(wire_name(&entry.name));
                match entry.status {
                    ConnectionStatus::Connected => connected.push(entry.name.clone()),
                    ConnectionStatus::Cached => cached.push(entry.name.clone()),
                    // This crate carries no `UNCONFIGURED` error code, so every
                    // failed row reports in `failed` (as the reference does
                    // for a failed row without that code).
                    ConnectionStatus::Failed => failed.push(entry.name.clone()),
                    ConnectionStatus::Pending => still_pending.push(entry.name.clone()),
                    ConnectionStatus::NeedsAuth => needs_auth.push(entry.name.clone()),
                    ConnectionStatus::Disabled => disabled.push(entry.name.clone()),
                }
            }
        }
        let unknown: Vec<String> = selected
            .iter()
            .filter(|name| !matched_wire.contains(&wire_name(name)))
            .cloned()
            .collect();
        let ready = still_pending.is_empty()
            && failed.is_empty()
            && needs_auth.is_empty()
            && disabled.is_empty()
            && unknown.is_empty();
        json!({
            "ready": ready,
            "connected": connected,
            "cached": cached,
            "failed": failed,
            "stillPending": still_pending,
            "needsAuth": needs_auth,
            "disabled": disabled,
            "unconfigured": Vec::<String>::new(),
            "unknown": unknown,
        })
    }

    /// `RefreshMcpTools`: re-query each selected connected server's tool list
    /// over its existing connection, update the stored tools and report the
    /// added/removed names (measured 2026-11-28: one entry per server with
    /// `server`, `status`, `toolCount`, `added`, `removed`; names carry the
    /// `mcp__server__tool` form; a server not connected reports
    /// `not_connected` and is never dialled). A named server the registry
    /// does not know is the reference's thrown not-found sentence. Each
    /// server's refetch gets one connect-budget deadline (`MCP_TIMEOUT`), and
    /// the per-server client guard is acquired and dropped inside that bound,
    /// so a server that accepts `tools/list` and never answers reports
    /// `status: "error"` with the timeout sentence and releases the client.
    pub async fn refresh_mcp_tools(&self, input: &Value) -> Result<Value, String> {
        // The reference's selection: a truthy server name filters through the
        // exact-or-wire lookup, and an empty string is falsy (refresh every
        // server).
        let asked = input.get("server").and_then(Value::as_str).filter(|name| !name.is_empty());
        let rows: Vec<RefreshRow> = {
            let servers = self.read_servers();
            let selected: Vec<&McpServer> = match asked {
                Some(name) => {
                    let matched = matching_servers(&servers, name);
                    if matched.is_empty() {
                        return Err(Self::server_not_found_sentence(&servers, name));
                    }
                    matched
                }
                None => servers.iter().collect(),
            };
            selected
                .into_iter()
                .map(|server| {
                    (
                        server.name.clone(),
                        server.status,
                        server.client.clone(),
                        server.transport.clone(),
                        DeepJson::new(clone_deep(&server.capabilities)),
                    )
                })
                .collect()
        };
        let mut report = Vec::new();
        for (name, status, client, transport, capabilities) in rows {
            if status != ConnectionStatus::Connected || client.is_none() {
                report.push(json!({
                    "server": name,
                    "status": "not_connected",
                    "error": format!(
                        "server connection state is \"{}\" \u{2014} this tool only re-reads tool lists over live connections and never dials",
                        status.as_str()
                    ),
                }));
                continue;
            }
            let listed = if !tools_capability_advertised(&capabilities) {
                Ok(Vec::new())
            } else if let Some(shared) = client {
                let deadline = tokio::time::Instant::now() + connect_budget(&self.host).duration;
                match tokio::time::timeout_at(deadline, async {
                    let mut client = shared.lock().await;
                    list_all_tools(&mut client, Some(deadline)).await
                })
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(MCP_TIMEOUT_SENTENCE.to_owned()),
                }
            } else {
                Ok(Vec::new())
            };
            match listed {
                Ok(tools) => {
                    let tools = apply_tool_schema_gates(&self.host, &transport, tools);
                    let prefix = format!("mcp__{}__", Self::tool_server_name(&name));
                    let old: Vec<String> = self
                        .read_servers()
                        .iter()
                        .find(|server| server.name == name)
                        .map(|server| {
                            server
                                .tools
                                .iter()
                                .filter_map(|tool| {
                                    tool["name"]
                                        .as_str()
                                        .map(|tool| format!("{prefix}{}", wire_name(tool)))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let new: Vec<String> = tools
                        .iter()
                        .filter_map(|tool| {
                            tool["name"].as_str().map(|tool| format!("{prefix}{}", wire_name(tool)))
                        })
                        .collect();
                    let added: Vec<String> =
                        new.iter().filter(|name| !old.contains(name)).cloned().collect();
                    let removed: Vec<String> =
                        old.iter().filter(|name| !new.contains(name)).cloned().collect();
                    let tool_count = tools.len();
                    if let Some(server) =
                        self.write_servers().iter_mut().find(|server| server.name == name)
                    {
                        server.replace_tools(tools);
                    }
                    report.push(json!({
                        "server": name,
                        "status": "refreshed",
                        "toolCount": tool_count,
                        "added": added,
                        "removed": removed,
                    }));
                }
                // The reference answers a failed refetch as kept-previous,
                // which the tool reports as `status:"error"`
                // with the fetch error; the previous tool set is untouched
                // (measured 2026-12-09: the refresh retries on the same
                // 250/500/1000 ms ladder as the connect, then keeps the old
                // set).
                Err(error) => report.push(json!({
                    "server": name,
                    "status": "error",
                    "error": if error.is_empty() {
                        "tools/list failed; the previous tool set was kept".to_owned()
                    } else {
                        error
                    },
                })),
            }
        }
        Ok(Value::Array(report))
    }

    /// One server's status, when the registry carries it.
    pub fn status_of(&self, name: &str) -> Option<&'static str> {
        self.read_servers()
            .iter()
            .find(|server| Self::server_answers_to(&server.name, name))
            .map(|server| server.status.as_str())
    }

    /// The names with one status, in registry order.
    fn status_names(&self, status: ConnectionStatus) -> Vec<String> {
        self.read_servers()
            .iter()
            .filter(|server| server.status == status)
            .map(|server| server.name.clone())
            .collect()
    }

    pub fn pending_tool_search_names(&self) -> Vec<String> {
        self.read_servers()
            .iter()
            .filter(|server| server.status == ConnectionStatus::Pending)
            .map(|server| server.name.clone())
            .collect()
    }

    /// The rows `ToolSearch` reports for configured servers whose connect
    /// failed: `{name, errorCode?, error?}`. The reference omits the
    /// `UNCONFIGURED` kind; this crate models no such error code, so every
    /// failed server is included.
    pub fn failed_tool_search_rows(&self) -> Vec<Value> {
        self.read_servers()
            .iter()
            .filter(|server| server.status == ConnectionStatus::Failed)
            .map(|server| {
                let mut row = json!({"name": server.name});
                if let Some(code) = server.error_code() {
                    row["errorCode"] = Value::String(code.to_owned());
                }
                if let Some(error) = &server.error {
                    row["error"] = Value::String(error.clone());
                }
                row
            })
            .collect()
    }

    /// Connects every server; one that fails is reported `failed` and
    /// contributes no tools. A stdio budget expiry fails the server too, and
    /// the run continues.
    pub async fn connect(host: Host, specs: Vec<ServerSpec>, user_agent: &str) -> Self {
        let server_timeouts = specs
            .iter()
            .filter_map(|spec| spec.timeout.map(|timeout| (spec.name.clone(), timeout)))
            .collect();
        let required_servers =
            specs.iter().filter(|spec| spec.always_load).map(|spec| spec.name.clone()).collect();
        let mut servers = Vec::new();
        for spec in specs {
            servers.push(connect_spec(&host, spec, user_agent, None, None).await);
        }
        let mut host = Self::new(host);
        host.servers = std::sync::RwLock::new(servers);
        host.server_timeouts = std::sync::RwLock::new(server_timeouts);
        host.required_servers = std::sync::RwLock::new(required_servers);
        host.user_agent = std::sync::RwLock::new(user_agent.to_owned());
        host.mark_connected();
        host
    }

    /// A configured server's entry before its connect finishes.
    fn pending_entry(spec: &ServerSpec) -> McpServer {
        McpServer {
            name: spec.name.clone(),
            source: spec.source,
            status: ConnectionStatus::Pending,
            tools: Vec::new(),
            commands: Vec::new(),
            resource_rows: None,
            instructions: None,
            transport: spec.transport.clone(),
            client: None,
            error: None,
            error_code: None,
            server_info: None,
            capabilities: json!({}),
            protocol_version: None,
            resources: false,
            dynamic_config: spec.config.clone(),
            equality_config: spec.raw_config.clone(),
            display_name: spec.display_name.as_deref().map(clone_deep),
            icon_url: spec.icon_url.as_deref().map(clone_deep),
            config_type: spec.config_type.clone(),
        }
    }

    /// Starts every connect as a task on the caller's runtime and returns at
    /// once. The host carries a `pending` entry per configured server, so the
    /// control plane answers `mcp_status` while a connect is still running,
    /// and `wait_ready` gates the first turn (measured 2026-11-26: the
    /// reference's control plane answers `pending` at 1.5 s into a 30 s
    /// connect and exits on stdin EOF without waiting for it).
    ///
    /// The task runs on the session's runtime on purpose: a stdio server's
    /// pipes are tokio I/O registrations owned by the runtime that creates
    /// them, and the host keeps those pipes for the whole session. Connect
    /// them under a short-lived runtime and its io driver shuts down when the
    /// connect finishes, so every later tool call fails with "A Tokio 1.x
    /// context was found, but it is being shutdown." (measured 2026-11-26 on
    /// the ExitPlanMode permission test and the stdio echo call).
    pub fn launch(
        host: Host,
        specs: Vec<ServerSpec>,
        user_agent: &str,
        deny: Vec<AllowRule>,
        on_ready: impl FnOnce() + Send + 'static,
    ) -> std::sync::Arc<Self> {
        let (reconnect, mut reconnect_requests) = mpsc::unbounded_channel::<String>();
        let (tools_changed, tools_changed_requests) =
            mpsc::unbounded_channel::<ToolsChangedNotice>();
        // At launch the `dynamic` source is exactly the `--mcp-config` set;
        // its entries are the reference's condition for the full-budget
        // prewait.
        let explicit_config_wait = specs.iter().any(|spec| spec.source == "dynamic");
        let server_timeouts = specs
            .iter()
            .filter_map(|spec| spec.timeout.map(|timeout| (spec.name.clone(), timeout)))
            .collect();
        let required_servers =
            specs.iter().filter(|spec| spec.always_load).map(|spec| spec.name.clone()).collect();
        let blocking_connects = env_tri_bool(&host, "MCP_CONNECTION_NONBLOCKING") == Some(false);
        let mut launched = Self::new(host);
        launched.servers = std::sync::RwLock::new(specs.iter().map(Self::pending_entry).collect());
        launched.reconnect = Some(reconnect.clone());
        launched.tools_changed = Some(tools_changed.clone());
        launched.explicit_config_wait = explicit_config_wait;
        launched.server_timeouts = std::sync::RwLock::new(server_timeouts);
        launched.blocking_connects = blocking_connects;
        launched.required_servers = std::sync::RwLock::new(required_servers);
        launched.user_agent = std::sync::RwLock::new(user_agent.to_owned());
        let host = std::sync::Arc::new(launched);
        // The reconnect supervisor: a transport that closed itself on its third
        // consecutive terminal error posts its name here, the host drops the
        // closed client and re-dials the server, and the whole recreation runs
        // the same connect the reference does (measured 2026-11-28).
        {
            let weak = std::sync::Arc::downgrade(&host);
            let agent = user_agent.to_owned();
            tokio::spawn(async move {
                while let Some(name) = reconnect_requests.recv().await {
                    let Some(host) = weak.upgrade() else {
                        break;
                    };
                    if !host.detach_client(&name) {
                        continue;
                    }
                    let _ = host.reconnect(&name, &agent).await;
                }
            });
        }
        if specs.is_empty() {
            host.mark_connected();
            on_ready();
            return host;
        }
        // The tools supervisor: a server's `notifications/tools/list_changed`
        // posts its name here and the host refetches that server's tool list
        // over the live connection, so the next request advertises the new
        // set (measured 2026-12-01 against 2.1.280). The refetch pacing
        // follows the reference policy (1000 ms initial delay, 30000 ms cap).
        {
            let weak = std::sync::Arc::downgrade(&host);
            tokio::spawn(async move {
                run_tools_changed_supervisor(weak, tools_changed_requests).await;
            });
        }
        let connected = std::sync::Arc::clone(&host);
        let user_agent = user_agent.to_owned();
        let on_ready: ReadyCallback =
            std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(on_ready))));
        let remaining = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(specs.len()));
        let connect_reconnect = reconnect.clone();
        let connect_tools_changed = ToolsChanged::new(tools_changed.clone())
            .with_deferred(std::sync::Arc::clone(&host.deferred_tools_changed));
        let (gate, connect_start) = tokio::sync::oneshot::channel::<()>();
        if let Ok(mut slot) = host.connect_gate.lock() {
            *slot = Some(gate);
        }
        let (startup_gate, startup_start) = tokio::sync::oneshot::channel::<()>();
        if let Ok(mut slot) = host.startup_gate.lock() {
            *slot = Some(startup_gate);
        }
        // Project-source NETWORK entries are held behind the startup window:
        // the reference answers an early control before its project HTTP/SSE
        // connects settle (an immediate `mcp_status` reads `pending` on a
        // refused project server, measured) while its project stdio children
        // are spawned and observed during launch (/bin/false reads failed at
        // the same early read) and a `--mcp-config` entry has already settled.
        // The dynamic, user and plugin sets and the project stdio set dial
        // once the startup gate opens (after the live session id is published;
        // the reference waits on the policy-limits verdict here and this crate
        // does not);
        // the project network set opens on the first turn's wait or the
        // window.
        let (immediate, deferred): (Vec<_>, Vec<_>) = specs.into_iter().partition(|spec| {
            spec.source != "project" || matches!(&spec.transport, Transport::Stdio { .. })
        });
        let finish: std::sync::Arc<dyn Fn() + Send + Sync> = {
            let connected = std::sync::Arc::clone(&connected);
            let remaining = std::sync::Arc::clone(&remaining);
            let on_ready = std::sync::Arc::clone(&on_ready);
            std::sync::Arc::new(move || {
                if remaining.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                    connected.mark_connected();
                    let callback = on_ready.lock().ok().and_then(|mut slot| slot.take());
                    if let Some(callback) = callback {
                        callback();
                    }
                }
            })
        };
        {
            let connector = LaunchConnector {
                host: std::sync::Arc::clone(&connected),
                user_agent: user_agent.clone(),
                deny: deny.clone(),
                reconnect: Some(connect_reconnect.clone()),
                tools_changed: Some(connect_tools_changed.clone()),
                finish: std::sync::Arc::clone(&finish),
                hold: true,
            };
            tokio::spawn(async move {
                let _ = startup_start.await;
                let (local, remote): (Vec<_>, Vec<_>) =
                    immediate.into_iter().partition(|spec| local_mcp_transport(&spec.transport));
                let local_limit = local_connection_batch_size(connector.host.host());
                let remote_limit = remote_connection_batch_size(connector.host.host());
                tokio::join!(
                    connector.connect_set(local, local_limit),
                    connector.connect_set(remote, remote_limit),
                );
            });
        }
        {
            let connector = LaunchConnector {
                host: std::sync::Arc::clone(&host),
                user_agent: user_agent.clone(),
                deny,
                reconnect: Some(connect_reconnect),
                tools_changed: Some(connect_tools_changed),
                finish,
                hold: false,
            };
            tokio::spawn(async move {
                let _ = connect_start.await;
                let (local, remote): (Vec<_>, Vec<_>) =
                    deferred.into_iter().partition(|spec| local_mcp_transport(&spec.transport));
                let local_limit = local_connection_batch_size(connector.host.host());
                let remote_limit = remote_connection_batch_size(connector.host.host());
                tokio::join!(
                    connector.connect_set(local, local_limit),
                    connector.connect_set(remote, remote_limit),
                );
            });
        }
        host
    }

    /// Drops one server's live client, whose `Drop` runs its close protocol.
    /// Answers whether a client was there to drop.
    pub(crate) fn detach_client(&self, name: &str) -> bool {
        let client = {
            let mut servers = self.write_servers();
            let Some(server) = servers.iter_mut().find(|entry| entry.name == name) else {
                return false;
            };
            let Some(client) = server.client.take() else {
                return false;
            };
            // The row is between connections while the supervisor awaits its
            // reconnect: it must not stay `connected` with no client to answer
            // requests.
            server.status = ConnectionStatus::Pending;
            client
        };
        // Release the client outside the write lock so its close waits cannot
        // block server readers.
        drop(client);
        true
    }

    fn reconnect_sender(&self) -> Option<mpsc::UnboundedSender<String>> {
        self.reconnect.clone()
    }

    fn tools_changed_sender(&self) -> Option<ToolsChanged> {
        self.tools_changed.as_ref().map(|sender| {
            ToolsChanged::new(sender.clone())
                .with_deferred(std::sync::Arc::clone(&self.deferred_tools_changed))
        })
    }

    /// Forwards the `notifications/tools/list_changed` notices a POST response
    /// stream carried that belong to `owner`, leaving another turn's notices
    /// queued. A notice queued outside a turn's own tool calls (a control
    /// `mcp_call`, a hook's tool) carries no owner and matches every release.
    /// The turn loop calls this once the round's deferred-tool snapshot is
    /// taken, so the round's own request keeps the pre-refetch pool like the
    /// reference's microtask-ordered handler (measured on 2.1.280,
    /// deferral-on 2026-12-27).
    pub fn release_deferred_tools_changed(&self, owner: DeferredToolsOwner) {
        let notices: Vec<ToolsChangedNotice> = self
            .deferred_tools_changed
            .lock()
            .map(|mut queue| {
                let mut released = Vec::new();
                queue.retain(|notice| {
                    if !self.server_present(&notice.server) {
                        return false;
                    }
                    let mine = notice.owner.is_none() || notice.owner == Some(owner);
                    if mine {
                        released.push(notice.clone());
                    }
                    !mine
                });
                released
            })
            .unwrap_or_default();
        if notices.is_empty() {
            return;
        }
        let Some(sender) = &self.tools_changed else {
            return;
        };
        for notice in notices {
            if notice.gate.advertised.load(std::sync::atomic::Ordering::Acquire) {
                let _ = sender.send(notice);
            }
        }
    }

    /// Whether `name` still has a server row or a connect in flight; an idle
    /// tools-changed pacing entry or a deferred notice for a name that has
    /// neither can no longer refetch anything.
    pub(crate) fn server_present(&self, name: &str) -> bool {
        self.is_connecting(name) || self.read_servers().iter().any(|entry| entry.name == name)
    }

    /// Whether a connect for `name` is in flight.
    pub(crate) fn is_connecting(&self, name: &str) -> bool {
        self.connecting
            .lock()
            .is_ok_and(|connecting| connecting.get(name).is_some_and(|count| *count > 0))
    }

    /// Marks `name` connecting until the returned guard drops.
    pub(crate) fn mark_connecting(&self, name: &str) -> ConnectingGuard<'_> {
        if let Ok(mut connecting) = self.connecting.lock() {
            *connecting.entry(name.to_owned()).or_default() += 1;
        }
        ConnectingGuard { host: self, name: name.to_owned() }
    }

    /// The refetch a server's `notifications/tools/list_changed` triggers. A
    /// notice can beat the connect's row update (a server may notify right
    /// after initialize), so the row is waited out while a connect is in
    /// flight rather than the notice dropped: the reference registers its
    /// handler on the client before connect, so its refetch happens either
    /// way (measured 2026-12-01). The wait is bounded: a row that settled
    /// with no client (an abandoned, failed or disabled connect) returns
    /// without refetching instead of polling forever. The notice's gate is
    /// bound to the connection that advertised a truthy
    /// `capabilities.tools.listChanged`, so the refetch waits for the row's
    /// current client to be that connection and drops the notice when a later
    /// connection owns the row.
    pub(crate) async fn refresh_tools_after_connect(&self, notice: ToolsChangedNotice) -> bool {
        let deadline = tokio::time::Instant::now() + connect_budget(&self.host).duration;
        loop {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            let row = {
                let servers = self.read_servers();
                servers
                    .iter()
                    .find(|entry| entry.name == notice.server)
                    .map(|entry| entry.client.clone())
            };
            let Some(client) = row else {
                // No row yet: wait while the connect that owns this gate is
                // still landing, otherwise the server is gone.
                if self.is_connecting(&notice.server) {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    continue;
                }
                return false;
            };
            if let Some(client) = client {
                let matched = tokio::time::timeout_at(deadline, async {
                    let client = client.lock().await;
                    client.tools_changed_gate_matches(&notice.gate)
                })
                .await;
                match matched {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(_) => return false,
                }
            }
            // The row settled without this connection as its client: an
            // abandoned, failed or disabled row has no client to refetch
            // from, and a client whose gate differs belongs to a later
            // connection. Any dial in flight is waited out above, so nothing
            // can change the row here.
            if !self.is_connecting(&notice.server) {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let _ = self.refresh_mcp_tools(&json!({"server": notice.server})).await.ok();
        true
    }

    /// Whether the row's live client belongs to a different connection than
    /// `gate`: the tools supervisor prunes pacing state from the row's client
    /// gate, never from connection id order. `false` while a dial is in flight,
    /// while the row has no live client (a run's outcome decides), or while the
    /// client lock is busy (a later notice re-checks).
    pub(crate) fn tools_changed_gate_superseded(
        &self,
        server: &str,
        gate: &std::sync::Arc<ToolsChangedGate>,
    ) -> bool {
        if self.is_connecting(server) {
            return false;
        }
        let servers = self.read_servers();
        let Some(entry) = servers.iter().find(|entry| entry.name == server) else {
            return false;
        };
        let Some(client) = entry.client.as_ref() else {
            return false;
        };
        match client.try_lock() {
            Ok(client) => !client.tools_changed_gate_matches(gate),
            Err(_) => false,
        }
    }

    /// Replaces one server's row (by name) with its connect's outcome.
    pub(crate) fn set_server(&self, server: McpServer) {
        let replaced = {
            let mut servers = self.write_servers();
            if let Some(entry) = servers.iter_mut().find(|entry| entry.name == server.name) {
                // A late row must not downgrade a connected one: a concurrent
                // dial can land its failure after another connect published
                // the live client.
                if entry.client.is_some() && server.client.is_none() {
                    return;
                }
                Some(std::mem::replace(entry, server))
            } else {
                servers.push(server);
                None
            }
        };
        // Release the replaced row outside the write lock so its client's
        // close waits cannot block server readers.
        drop(replaced);
    }

    /// Holds a launched project stdio child's outcome from the status
    /// surfaces for `window`, measured from now.
    pub(crate) fn hold_publish(&self, name: &str, window: std::time::Duration) {
        if let Ok(mut holds) = self.publish_holds.lock() {
            holds.insert(name.to_owned(), std::time::Instant::now() + window);
        }
    }

    /// The state a status surface reports for one server: a project stdio
    /// child inside its publish hold reads `pending`, whatever its connect
    /// has already concluded.
    fn visible_status(&self, server: &McpServer) -> ConnectionStatus {
        if server.status != ConnectionStatus::Pending
            && let Ok(holds) = self.publish_holds.lock()
            && holds.get(&server.name).is_some_and(|at| std::time::Instant::now() < *at)
        {
            return ConnectionStatus::Pending;
        }
        server.status
    }

    fn mark_connected(&self) {
        self.connected.store(true, std::sync::atomic::Ordering::SeqCst);
        self.ready.notify_waiters();
    }

    /// Lets the launch-time project stdio spawns land before the command
    /// reader starts. The reference attempts each spawn during launch, so a
    /// command that does not exist (`/bin/false` on this host) already reads
    /// `failed` with its `posix_spawn` sentence at the first control answer.
    /// A child that DID spawn reads `pending` at that answer however far its
    /// handshake got - its outcome is held by `PROJECT_STDIO_PUBLISH_HOLD` -
    /// so this only waits out the spawn attempt itself; a connect still in
    /// flight stays pending.
    pub async fn settle_project_stdio(&self, budget: std::time::Duration) {
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            let pending = self.read_servers().iter().any(|server| {
                server.source == "project"
                    && matches!(&server.transport, Transport::Stdio { .. })
                    && server.status == ConnectionStatus::Pending
            });
            if !pending || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// Opens the launch-time connects, once. Called by the first turn's waits
    /// and by the startup fallback; a second call is a no-op. Opening a gate
    /// starts the connect stage, so it stamps the `MCP_CONNECT_TIMEOUT_MS`
    /// startup-wait anchor when none is set yet.
    pub fn begin_connects(&self) {
        if let Ok(mut slot) = self.connect_gate.lock()
            && let Some(gate) = slot.take()
        {
            let _ = self.connects_started.get_or_init(tokio::time::Instant::now);
            let _ = gate.send(());
        }
    }

    /// Opens the launch-time connects once the startup phase has published
    /// the live session id. Called by the startup; a second call is a no-op.
    pub fn begin_startup_connects(&self) {
        if let Ok(mut slot) = self.startup_gate.lock()
            && let Some(gate) = slot.take()
        {
            let _ = self.connects_started.get_or_init(tokio::time::Instant::now);
            let _ = gate.send(());
        }
    }

    /// Test-only hook for the readiness wait's notify race.
    #[cfg(test)]
    fn run_ready_wait_hook(&self) {
        if let Ok(hook) = self.ready_wait_hook.lock()
            && let Some(hook) = hook.as_ref()
        {
            hook();
        }
    }

    /// Waits until every launch-time connect has settled; a host built by
    /// `connect` is ready already.
    pub async fn wait_ready(&self) {
        self.begin_connects();
        #[cfg(test)]
        let before_wait = || self.run_ready_wait_hook();
        #[cfg(not(test))]
        let before_wait = || {};
        wait_for_connected(
            &self.ready,
            || self.connected.load(std::sync::atomic::Ordering::SeqCst),
            None,
            before_wait,
        )
        .await;
    }

    /// The first turn's MCP prewait: the reference's prewait under the
    /// always-on tool search waits only for the servers whose tools a request
    /// needs at
    /// once - the `alwaysLoad` set, a blocking launch
    /// (`MCP_CONNECTION_NONBLOCKING=false`) and an explicit `--mcp-config` set
    /// (whose budget is `MCP_TIMEOUT`) - plus a positive
    /// `CLAUDE_CODE_MCP_STARTUP_WAIT_MS`; a project or plugin server without
    /// `alwaysLoad` is not awaited, so the init and first request report its
    /// row pending (measured on 2.1.280, deferral-on 2026-12-27: a 1.5 s
    /// project server reads `pending` at init, the 2000 ms startup budget
    /// connects it, and 500 ms leaves it pending). The reference starts its
    /// first turn and init frame with a slow project server still `pending`
    /// (the row travels as pending, the deferred reminder names it, and a
    /// call to its tool answers the plain no-such-tool sentence). A fast
    /// refusal is not settled before init on the prompt-immediate shape: a
    /// project HTTP server pointing at a refused localhost port reads
    /// `pending` at init when the prompt arrives immediately (measured on
    /// 2.1.280, deferral-on 2026-12-28, every run), and reads `failed` only
    /// when the prompt arrives after the dial settled (200 ms later or behind
    /// an initialize control request).
    pub async fn wait_first_turn_ready(&self) {
        self.begin_connects();
        let startup_wait = Self::startup_wait_budget(&self.host);
        let deadline = *self.prewait_deadline.get_or_init(|| {
            let budget = startup_wait.unwrap_or_else(|| {
                if self.explicit_config_wait {
                    connect_budget(&self.host).duration
                } else {
                    std::time::Duration::from_millis(2000)
                }
            });
            tokio::time::Instant::now() + budget
        });
        // The `alwaysLoad` servers (and every server in blocking mode) are
        // awaited before the first turn's init, bounded by the
        // `MCP_CONNECT_TIMEOUT_MS` startup wait (else 5000 ms) from the connect
        // stage.
        let required_names: std::collections::HashSet<String> =
            self.required_servers.read().map(|set| set.clone()).unwrap_or_default();
        if self.blocking_connects || !required_names.is_empty() {
            let started = *self.connects_started.get_or_init(tokio::time::Instant::now);
            let wait_deadline = started + connect_wait_budget(&self.host);
            loop {
                let pending = {
                    let servers = self.read_servers();
                    servers.iter().any(|server| {
                        server.status == ConnectionStatus::Pending
                            && (self.blocking_connects || required_names.contains(&server.name))
                    })
                };
                if !pending {
                    break;
                }
                let remaining =
                    wait_deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                tokio::time::sleep(remaining.min(Duration::from_millis(20))).await;
            }
        }
        // The reference's prewait does not await deferrable servers (a project
        // or plugin server without `alwaysLoad`) unless the startup wait env is
        // positive: its waitForDeferrable stays false under the always-on tool
        // search (measured on 2.1.280, deferral-on 2026-12-27).
        let startup_budget_declared = startup_wait.is_some_and(|budget| !budget.is_zero());
        if !self.explicit_config_wait
            && !self.blocking_connects
            && required_names.is_empty()
            && !startup_budget_declared
        {
            return;
        }
        #[cfg(test)]
        let before_wait = || self.run_ready_wait_hook();
        #[cfg(not(test))]
        let before_wait = || {};
        wait_for_connected(
            &self.ready,
            || self.connected.load(std::sync::atomic::Ordering::SeqCst),
            Some(deadline),
            before_wait,
        )
        .await;
    }

    /// Disables a server (`enabled: false`) or connects it (`true`) on the
    /// live host. Disabling drops its client and tools, so a later call or
    /// request sees no such tool. A `mcp_set_servers` server is the
    /// exception: it keeps its tools and re-dials on the next call.
    pub async fn set_enabled(
        &self,
        name: &str,
        enabled: bool,
        user_agent: &str,
    ) -> Result<(), String> {
        if enabled {
            return self.reconnect(name, user_agent).await;
        }
        let dynamic_set = self.is_dynamic_set(name);
        let client = {
            let mut servers = self.write_servers();
            let Some(server) = servers.iter_mut().find(|entry| entry.name == name) else {
                return Err(format!("Server not found: {name}"));
            };
            let client = server.client.take();
            server.status = ConnectionStatus::Disabled;
            server.error = None;
            server.error_code = None;
            if !dynamic_set {
                server.discard_tools();
                server.instructions = None;
                server.discard_server_info();
                server.replace_capabilities(json!({}));
                server.protocol_version = None;
            }
            client
        };
        // Release the client outside the write lock so its close waits cannot
        // block server readers.
        drop(client);
        Ok(())
    }

    /// Connects one configured server the host has no row for (a toggle enable
    /// after a restart or in strict mode): builds its spec from the raw config,
    /// connects it, lands the row and answers the dial failure sentence on a
    /// failed connect.
    pub async fn connect_configured_server(
        &self,
        name: &str,
        source: &'static str,
        config: &Value,
        user_agent: &str,
    ) -> Result<(), String> {
        let transport = match transport(config) {
            Some(Ok(transport)) => transport,
            Some(Err(reason)) => return Err(reason),
            None => return Err(format!("Server not found: {name}")),
        };
        let spec = ServerSpec {
            name: name.to_owned(),
            source,
            transport,
            config: configured_config(config).map(DeepJson::new),
            raw_config: parsed_loaded_config(config).map(DeepJson::new),
            display_name: None,
            icon_url: None,
            config_type: raw_config_type(config),
            timeout: config_timeout_ms(config),
            always_load: config_always_load(config),
        };
        if let Ok(mut timeouts) = self.server_timeouts.write() {
            match config_timeout_ms(config) {
                Some(timeout) => {
                    timeouts.insert(name.to_owned(), timeout);
                }
                None => {
                    timeouts.remove(name);
                }
            }
        }
        if let Ok(mut required) = self.required_servers.write() {
            if config_always_load(config) {
                required.insert(name.to_owned());
            } else {
                required.remove(name);
            }
        }
        // A notice that arrives while this dial is in flight waits for the row
        // instead of reading the absent row and dropping at the gate check.
        let _connecting = self.mark_connecting(name);
        let (server, hold) = connect_spec_with_hold(
            &self.host,
            spec,
            user_agent,
            self.reconnect_sender(),
            self.tools_changed_sender(),
        )
        .await;
        if let Some(window) = hold {
            self.hold_publish(&server.name, window);
        }
        let outcome = configured_connect_outcome(server.status, server.error.as_deref());
        self.set_server(server);
        outcome
    }

    /// The reference `mcp_clear_auth` flow for `name`: the owner config is the
    /// configured-file entry for a config-file-scope row or an absent name,
    /// the live config for a dynamic row; the live row's config falls back to
    /// the owner config. A missing live config answers `Server not found`, a
    /// non-sse/http written type answers the type error, and the no-dial
    /// condition (no owner, a blocked or disabled live config) clears without
    /// a dial and lands the failed/disabled row the reference lands; otherwise
    /// the server re-dials.
    pub async fn control_clear_auth(
        &self,
        name: &str,
        cwd: &Path,
        project_dir: &Path,
        config_dir: Option<&Path>,
        filters: &ProjectMcpFilters,
        user_agent: &str,
    ) -> Result<(), String> {
        let approved = self.host.settings().project_mcp_servers_approved(cwd);
        let row = {
            let servers = self.read_servers();
            servers.iter().find(|entry| entry.name == name).map(|entry| {
                (
                    entry.source,
                    entry.status,
                    entry.equality_config.clone(),
                    control_policy_config(entry).map(DeepJson::new),
                )
            })
        };
        let live_config = row.as_ref().and_then(|(_, _, raw_config, policy_config)| {
            raw_config.clone().or_else(|| policy_config.clone())
        });
        let owner = match &row {
            Some((source, _, _, _)) if *source == "project" || *source == "user" => {
                configured_known_entry(&self.host, cwd, project_dir, config_dir, filters, name)
                    .map(|(scope, config)| (config, Some(scope)))
            }
            Some((_, _, _, _)) => live_config.clone().map(|config| (config, None)),
            None => configured_known_entry(&self.host, cwd, project_dir, config_dir, filters, name)
                .map(|(scope, config)| (config, Some(scope))),
        };
        let ue = owner.as_ref().map(|(config, _)| config.clone()).or(live_config.clone());
        let Some(ue) = ue else {
            return Err(format!("Server not found: {}", control_sanitize(name)));
        };
        let written = ue.get("type").and_then(Value::as_str);
        if !matches!(written, Some("http" | "sse")) {
            return Err(format!(
                "Cannot clear auth for server type {:?}",
                written.unwrap_or("undefined")
            ));
        }
        let row_scope = row.as_ref().and_then(|(source, _, _, _)| match *source {
            "project" => Some("project"),
            "user" => Some("user"),
            _ => None,
        });
        let blocked = |config: &Value, scope: Option<&str>| -> Option<&'static str> {
            if McpPolicy::from_settings(&self.host, cwd).blocks(name, config) {
                return Some("managed-policy");
            }
            let project =
                scope == Some("project") || (scope.is_none() && row_scope == Some("project"));
            (project && !approved).then_some("project-approval")
        };
        let owner_scope = owner.as_ref().and_then(|(_, scope)| *scope);
        let ue_block = blocked(ue.value(), owner_scope);
        let disabled =
            row.as_ref().is_some_and(|(_, status, _, _)| *status == ConnectionStatus::Disabled)
                || self
                    .host
                    .settings()
                    .disabled_mcp_servers(cwd)
                    .iter()
                    .any(|disabled| disabled == name);
        if owner.is_none() || ue_block.is_some() || disabled {
            if let Some((_, status, _, _)) = &row
                && *status != ConnectionStatus::Disabled
            {
                let live_block =
                    live_config.as_ref().and_then(|config| blocked(config.value(), row_scope));
                if live_block == Some("managed-policy") {
                    self.land_clear_auth_row(
                        name,
                        ConnectionStatus::Failed,
                        Some("Blocked by enterprise managed policy".to_owned()),
                        Some("POLICY_BLOCKED".to_owned()),
                    );
                } else if disabled {
                    self.land_clear_auth_row(name, ConnectionStatus::Disabled, None, None);
                } else if live_block.is_some() {
                    self.land_clear_auth_row(
                        name,
                        ConnectionStatus::Failed,
                        Some(
                            "Not approved for this project - approve it via /mcp first".to_owned(),
                        ),
                        Some("APPROVAL_REQUIRED".to_owned()),
                    );
                } else {
                    self.land_clear_auth_row(
                        name,
                        ConnectionStatus::Failed,
                        Some("Authentication cleared".to_owned()),
                        None,
                    );
                }
            }
            return Ok(());
        }
        if row.is_some() {
            let _ = self.reconnect(name, user_agent).await;
            return Ok(());
        }
        if let Some((config, Some(scope))) = &owner {
            let _ = self.connect_configured_server(name, scope, config.value(), user_agent).await;
        }
        Ok(())
    }

    fn land_clear_auth_row(
        &self,
        name: &str,
        status: ConnectionStatus,
        error: Option<String>,
        error_code: Option<String>,
    ) {
        let client = {
            let mut servers = self.write_servers();
            let Some(server) = servers.iter_mut().find(|entry| entry.name == name) else {
                return;
            };
            let client = server.client.take();
            server.status = status;
            server.error = error;
            server.error_code = error_code;
            server.discard_tools();
            server.discard_commands();
            server.discard_resource_rows();
            client
        };
        // Release the client outside the write lock so its close waits cannot
        // block server readers.
        drop(client);
    }

    /// The resolved transport type a sentence quotes (`stdio` for an entry
    /// with no `type`).
    pub fn transport_type(&self, name: &str) -> Option<&'static str> {
        let servers = self.read_servers();
        let server = servers.iter().find(|entry| entry.name == name)?;
        Some(match &server.transport {
            Transport::Stdio { .. } => "stdio",
            Transport::Sse { .. } => "sse",
            Transport::Http { .. } => "http",
            Transport::Ws { .. } => "ws",
        })
    }

    /// The config's `type` as written, for `mcp_clear_auth`'s sentence.
    pub fn config_type(&self, name: &str) -> Option<Option<String>> {
        let servers = self.read_servers();
        let server = servers.iter().find(|entry| entry.name == name)?;
        Some(server.config_type.clone())
    }

    /// The reference's refusals before a control `mcp_reconnect` dials: managed
    /// policy, the persisted disabled set, and project approval, in that
    /// order. `None` means the reconnect may proceed (or the name is unknown
    /// and `reconnect` answers not-found).
    pub fn reconnect_refusal(
        &self,
        name: &str,
        cwd: &Path,
        project_dir: &Path,
        config_dir: Option<&Path>,
        filters: &ProjectMcpFilters,
    ) -> Option<String> {
        let disabled = self.host.settings().disabled_mcp_servers(cwd);
        self.reconnect_refusal_with(name, cwd, project_dir, config_dir, filters, &disabled)
    }

    fn reconnect_refusal_with(
        &self,
        name: &str,
        cwd: &Path,
        project_dir: &Path,
        config_dir: Option<&Path>,
        filters: &ProjectMcpFilters,
        disabled: &[String],
    ) -> Option<String> {
        let live = {
            let servers = self.read_servers();
            servers
                .iter()
                .find(|entry| entry.name == name)
                .map(|entry| (entry.source, control_policy_config(entry).map(DeepJson::new)))
        };
        let Some((source, policy_config)) = live else {
            // A configured row the host did not dial is still a known server:
            // the reference's `isKnownMcpServer` sees its connection entry,
            // so the policy and disabled sentences precede a dial. Its raw
            // `.mcp.json` entry carries the config a WebSocket row's status
            // projection loses, and a persisted-disabled user-scope server is
            // removed from the host at `load` and never in the project walk.
            let (_, config) =
                configured_known_entry(&self.host, cwd, project_dir, config_dir, filters, name)?;
            if McpPolicy::from_settings(&self.host, cwd).blocks(name, &config) {
                return Some(control_sanitize(&format!(
                    "MCP server {} is blocked by enterprise managed policy",
                    control_sanitize(name)
                )));
            }
            if disabled.iter().any(|entry| entry == name) {
                return Some(control_sanitize(&format!(
                    "MCP server {} is disabled \u{2014} enable it (mcp_toggle) before reconnecting",
                    control_display_name(name)
                )));
            }
            return None;
        };
        // A managed-policy block outranks the disabled and approval checks;
        // `control_policy_config` rebuilds a statically configured WebSocket
        // row's config, whose status projection carries none.
        if policy_config
            .as_ref()
            .is_some_and(|config| McpPolicy::from_settings(&self.host, cwd).blocks(name, config))
        {
            return Some(control_sanitize(&format!(
                "MCP server {} is blocked by enterprise managed policy",
                control_sanitize(name)
            )));
        }
        if disabled.iter().any(|entry| entry == name) {
            return Some(control_sanitize(&format!(
                "MCP server {} is disabled \u{2014} enable it (mcp_toggle) before reconnecting",
                control_display_name(name)
            )));
        }
        if source == "project" && !self.host.settings().project_mcp_servers_approved(cwd) {
            return Some(control_sanitize(&format!(
                "MCP server {} is not approved for this project \u{2014} approve it in /mcp before reconnecting",
                control_display_name(name)
            )));
        }
        None
    }

    /// The reference's refusals before a `mcp_toggle` enable persists or
    /// dials: managed policy, then the owner-config resolution (a live
    /// config-file-scope row resolves through the reference's config lookup,
    /// which skips an unapproved project entry; a live non-config-file row
    /// uses its own config), then the policy check.
    pub fn toggle_enable_refusal(
        &self,
        name: &str,
        cwd: &Path,
        project_dir: &Path,
        config_dir: Option<&Path>,
        filters: &ProjectMcpFilters,
    ) -> Option<String> {
        let live = {
            let servers = self.read_servers();
            servers
                .iter()
                .find(|entry| entry.name == name)
                .map(|entry| (entry.source, control_policy_config(entry).map(DeepJson::new)))
        };
        let g = match live {
            Some((source, _)) if source == "project" || source == "user" => {
                // The reference's `ownerConfig`: a config-file-scope row
                // resolves through the config lookup (an approved project
                // entry, then a user entry), never from the live config for an
                // enable; a removed entry or an unapproved project with no user
                // entry leaves it null -> not found.
                configured_known_entry(&self.host, cwd, project_dir, config_dir, filters, name)
                    .map(|(_, config)| config)
            }
            Some((_, policy_config)) => policy_config,
            None => {
                let Some((_, config)) =
                    configured_known_entry(&self.host, cwd, project_dir, config_dir, filters, name)
                else {
                    return Some(control_sanitize(&format!(
                        "Server not found: {}",
                        control_sanitize(name)
                    )));
                };
                Some(config)
            }
        };
        let Some(config) = g else {
            return Some(control_sanitize(&format!(
                "Server not found: {}",
                control_sanitize(name)
            )));
        };
        if McpPolicy::from_settings(&self.host, cwd).blocks(name, &config) {
            return Some(control_sanitize(&format!(
                "MCP server {} is blocked by enterprise managed policy",
                control_sanitize(name)
            )));
        }
        None
    }

    /// Reconnects a server on the live host: a fresh process for a stdio
    /// server, a fresh handshake for a remote one. A failed connect keeps the
    /// row failed and answers its sentence.
    pub async fn reconnect(&self, name: &str, user_agent: &str) -> Result<(), String> {
        let transport = {
            let servers = self.read_servers();
            let Some(server) = servers.iter().find(|entry| entry.name == name) else {
                return Err(format!("Server not found: {name}"));
            };
            // A dynamic row whose config failed to parse carries a placeholder
            // transport and its own reason; answer that reason instead of
            // dialling the placeholder.
            if let Some(config) = server.dynamic_config.as_ref() {
                match dynamic_transport(config) {
                    Some(Err(reason)) => return Err(reason),
                    None => {
                        return Err(server
                            .error
                            .clone()
                            .unwrap_or_else(|| format!("Server not found: {name}")));
                    }
                    Some(Ok(_)) => {}
                }
            }
            server.transport.clone()
        };
        let auth = RemoteAuth::for_server();
        // The row keeps its old client until this dial's row update lands;
        // the mark lets a tools-changed notice wait for the new connection
        // instead of reading the stale row.
        let _connecting = self.mark_connecting(name);
        let result = connect_transport(
            &self.host,
            &transport,
            user_agent,
            name,
            &auth,
            self.reconnect_sender(),
            self.tools_changed_sender(),
        )
        .await;
        let auth_required = matches!(&result, Err(ConnectFailure::AuthRequired { .. }));
        let error_code = match &result {
            Ok(_) => None,
            Err(failure) => connect_failure_error_code(&self.host, &transport, failure, &auth),
        };
        let (landing, failure) = match result {
            Ok((client, handshake)) => {
                (ReconnectLanding::Connected(Box::new((client, handshake))), None)
            }
            Err(ConnectFailure::Abandoned) => (ReconnectLanding::Abandoned, None),
            Err(ConnectFailure::TimedOut(budget)) => {
                let sentence =
                    auth.sanitized_status_error(&transport, &timeout_sentence(name, budget));
                (
                    ReconnectLanding::Failed {
                        status: ConnectionStatus::Failed,
                        error: Some(sentence.clone()),
                        error_code,
                    },
                    Some(sentence),
                )
            }
            Err(
                ConnectFailure::Message(sentence)
                | ConnectFailure::SpawnFailed(sentence)
                | ConnectFailure::AuthRequired { sentence },
            ) => {
                // A remote connect that failed answers the reference's dial
                // sentence, not reqwest's flattened message: the same mapping
                // the first-connect probe uses.
                let sentence = match &transport {
                    Transport::Http { url, .. } => {
                        connect_failure(&self.host, name, url).await.unwrap_or(sentence)
                    }
                    // The legacy SSE client wraps the dial probe's reason in
                    // its `SSE error: ` prefix (measured 2026-12-27).
                    Transport::Sse { url, .. } => connect_failure(&self.host, name, url)
                        .await
                        .map(|reason| format!("SSE error: {reason}"))
                        .unwrap_or(sentence),
                    _ => sentence,
                };
                let sentence =
                    apply_endpoint_not_found(&transport, error_code.as_deref(), Some(sentence))
                        .unwrap_or_default();
                let error_code =
                    error_code.or_else(|| sentence_error_code(&self.host, sentence.as_str()));
                // The reference sanitizes the sentence before the failed
                // state and the toggle reply carry it.
                let sentence = auth.sanitized_status_error(&transport, &sentence);
                (
                    ReconnectLanding::Failed {
                        status: if auth_required {
                            ConnectionStatus::NeedsAuth
                        } else {
                            ConnectionStatus::Failed
                        },
                        // A remote 401 or 403 leaves the row `needs-auth` with
                        // no error sentence; the toggle reply still carries the
                        // sentence.
                        error: if auth_required { None } else { Some(sentence.clone()) },
                        error_code,
                    },
                    Some(sentence),
                )
            }
        };
        let replaced = {
            let mut servers = self.write_servers();
            let Some(server) = servers.iter_mut().find(|entry| entry.name == name) else {
                return Err(format!("Server not found: {name}"));
            };
            match landing {
                ReconnectLanding::Connected(connected) => {
                    let (client, handshake) = *connected;
                    let replaced =
                        server.client.replace(std::sync::Arc::new(tokio::sync::Mutex::new(client)));
                    server.replace_tools(handshake.tools);
                    server.instructions = handshake.instructions;
                    server.replace_server_info(handshake.server_info);
                    server.replace_capabilities(handshake.capabilities);
                    server.protocol_version = handshake.protocol_version;
                    server.error = None;
                    server.error_code = None;
                    server.status = ConnectionStatus::Connected;
                    replaced
                }
                ReconnectLanding::Abandoned => {
                    // A helper guard expiry abandons the connect: pending, no
                    // error, and no sentence to report.
                    let replaced = server.client.take();
                    server.discard_tools();
                    server.instructions = None;
                    server.discard_server_info();
                    server.replace_capabilities(json!({}));
                    server.protocol_version = None;
                    server.error = None;
                    server.error_code = None;
                    server.status = ConnectionStatus::Pending;
                    replaced
                }
                ReconnectLanding::Failed { status, error, error_code } => {
                    let replaced = server.client.take();
                    server.discard_tools();
                    server.instructions = None;
                    server.discard_server_info();
                    server.replace_capabilities(json!({}));
                    server.protocol_version = None;
                    server.error = error;
                    server.error_code = error_code;
                    server.status = status;
                    replaced
                }
            }
        };
        // Release the previous client outside the write lock so its close
        // waits cannot block server readers.
        drop(replaced);
        match failure {
            Some(sentence) => Err(sentence),
            None => Ok(()),
        }
    }

    /// Replaces the session's dynamic servers, as `mcp_set_servers` does.
    /// Returns the reference's `added`, `removed` and per-name connect errors;
    /// a server that fails to connect still counts as added and carries its
    /// sentence in `errors`.
    pub async fn set_servers(
        &self,
        configs: &serde_json::Map<String, Value>,
        user_agent: &str,
    ) -> (Vec<String>, Vec<String>, BTreeMap<String, String>) {
        let (existing, unchanged): (Vec<String>, Vec<String>) = {
            let servers = self.read_servers();
            let existing: Vec<String> = servers
                .iter()
                .filter(|server| server.source == "dynamic")
                .map(|server| server.name.clone())
                .collect();
            // A dynamic entry re-sent with an equal config keeps its live row
            // and connection; a changed config is replaced (the reference's
            // `areMcpConfigsEqual` comparison).
            let unchanged: Vec<String> = servers
                .iter()
                .filter(|server| server.source == "dynamic")
                .filter(|server| {
                    configs.get(&server.name).is_some_and(|config| {
                        server
                            .equality_config
                            .as_ref()
                            .or(server.dynamic_config.as_ref())
                            .is_some_and(|stored| mcp_configs_equal(stored, config))
                    })
                })
                .map(|server| server.name.clone())
                .collect();
            (existing, unchanged)
        };
        let removed: Vec<String> =
            existing.iter().filter(|name| !configs.contains_key(*name)).cloned().collect();
        user_agent.clone_into(
            &mut self.user_agent.write().unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        {
            let mut dynamic_set =
                self.dynamic_set.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            for name in &removed {
                dynamic_set.remove(name);
            }
        }
        if let Ok(mut timeouts) = self.server_timeouts.write() {
            for name in &removed {
                timeouts.remove(name);
            }
            for (name, config) in configs {
                match config_timeout_ms(config) {
                    Some(timeout) => {
                        timeouts.insert(name.clone(), timeout);
                    }
                    None => {
                        timeouts.remove(name);
                    }
                }
            }
        }
        if let Ok(mut required) = self.required_servers.write() {
            for name in &removed {
                required.remove(name);
            }
            for (name, config) in configs {
                if config_always_load(config) {
                    required.insert(name.clone());
                } else {
                    required.remove(name);
                }
            }
        }
        {
            let mut servers = self.write_servers();
            let (kept, dropped): (Vec<McpServer>, Vec<McpServer>) =
                std::mem::take(&mut *servers).into_iter().partition(|server| {
                    server.source != "dynamic"
                        || (configs.contains_key(&server.name) && unchanged.contains(&server.name))
                });
            *servers = kept;
            // Release the lock before dropping replaced rows: a stdio client's
            // close wait must not block server readers.
            drop(servers);
            drop(dropped);
        }
        let mut added = Vec::new();
        let mut errors = BTreeMap::new();
        let mut rows: Vec<Option<McpServer>> = Vec::new();
        let mut row_configs: Vec<Option<&Value>> = Vec::new();
        let mut dials: Vec<(usize, String, Transport)> = Vec::new();
        for (name, config) in configs {
            if unchanged.contains(name) {
                continue;
            }
            added.push(name.clone());
            self.dynamic_set
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(name.clone());
            let slot = rows.len();
            match dynamic_transport(config) {
                Some(Ok(transport)) => {
                    rows.push(None);
                    row_configs.push(Some(config));
                    dials.push((slot, name.clone(), transport));
                }
                Some(Err(reason)) => {
                    // A configured server whose config cannot be used is a
                    // row-level error, not a silent drop.
                    errors.insert(name.clone(), reason.clone());
                    rows.push(Some(dynamic_invalid_row(&self.host, name, config, reason)));
                    row_configs.push(None);
                }
                None => {
                    // The measured sentences for a bare-url entry with no
                    // type and no command (2026-11-20/21): without an `args`
                    // array the spread fails; with one the reference tries to
                    // spawn an undefined file.
                    let sentence = if config.get("args").is_some_and(Value::is_array) {
                        "The \"file\" argument must be of type string. Received undefined"
                            .to_owned()
                    } else {
                        SPREAD_SENTENCE.to_owned()
                    };
                    errors.insert(name.clone(), sentence.clone());
                    rows.push(Some(dynamic_invalid_row(&self.host, name, config, sentence)));
                    row_configs.push(None);
                }
            }
        }
        let base_len = self.read_servers().len();
        let mut landed = vec![false; rows.len()];
        {
            let mut servers = self.write_servers();
            for (slot, row) in rows.iter_mut().enumerate() {
                if let Some(row) = row.take() {
                    insert_landed_row(&mut servers, base_len, &mut landed, slot, row);
                }
            }
        }
        let (sender, mut receiver) =
            mpsc::unbounded_channel::<(usize, Option<DynamicDialOutcome>)>();
        let expected = dials.len();
        // Keep each connecting mark until its own row lands, so a
        // tools-changed notice waits for that connection's row.
        let mut guards: Vec<(usize, ConnectingGuard<'_>)> =
            dials.iter().map(|(slot, name, _)| (*slot, self.mark_connecting(name))).collect();
        let (local, remote): (Vec<_>, Vec<_>) =
            dials.into_iter().partition(|(_, _, transport)| local_mcp_transport(transport));
        let local_limit = local_connection_batch_size(&self.host);
        let remote_limit = remote_connection_batch_size(&self.host);
        let run = {
            let host = self;
            let row_configs = &row_configs;
            let sender = sender.clone();
            move |(slot, name, transport): (usize, String, Transport)| {
                let host = host;
                let row_configs = row_configs;
                let sender = sender.clone();
                async move {
                    let outcome = match row_configs.get(slot).and_then(|entry| *entry) {
                        Some(config) => Some(
                            dial_dynamic_server(host, name, config, transport, user_agent).await,
                        ),
                        None => None,
                    };
                    let _ = sender.send((slot, outcome));
                }
            }
        };
        drop(sender);
        let landing = async {
            for _ in 0..expected {
                let Some((slot, outcome)) = receiver.recv().await else {
                    break;
                };
                let guard = guards
                    .iter()
                    .position(|(entry, _)| *entry == slot)
                    .map(|index| guards.swap_remove(index).1);
                let Some(outcome) = outcome else {
                    drop(guard);
                    continue;
                };
                if let Some(error) = outcome.error {
                    errors.insert(outcome.row.name.clone(), error);
                }
                let mut servers = self.write_servers();
                insert_landed_row(&mut servers, base_len, &mut landed, slot, outcome.row);
                drop(servers);
                // Drop the connecting mark once the row is visible, so a
                // tools-changed notice waits for this connection's row.
                drop(guard);
            }
        };
        tokio::join!(
            pool_each(local, local_limit, &run),
            pool_each(remote, remote_limit, &run),
            landing,
        );
        drop(guards);
        (added, removed, errors)
    }

    /// Re-registers the project servers a trusted `set_cwd` moved into view,
    /// as the reference's directory-move config refresh does. The previous
    /// directory's project rows and the previous move's dynamic rows are
    /// dropped; the new directory's `.mcp.json` servers join as dynamic rows
    /// (measured 2026-11-22: `scope` and `source` are `dynamic`). User, flag,
    /// plugin and dynamic servers stay.
    pub async fn relocate_project_servers(
        &self,
        cwd: &Path,
        config_dir: Option<&Path>,
        filters: &ProjectMcpFilters,
        previous: &[String],
        user_agent: &str,
    ) -> Vec<String> {
        let host = self.host.clone();
        let cwd = cwd.to_path_buf();
        let load_cwd = cwd.clone();
        let config_dir = config_dir.map(Path::to_path_buf);
        let filters = filters.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            load(&host, &load_cwd, &load_cwd, config_dir.as_deref(), &[], false, &filters)
        })
        .await;
        let Some(specs) = relocate_load_outcome(&self.host, &cwd, loaded) else {
            return Vec::new();
        };
        {
            let mut servers = self.write_servers();
            let (kept, dropped): (Vec<McpServer>, Vec<McpServer>) =
                std::mem::take(&mut *servers).into_iter().partition(|server| {
                    !(server.source == "project"
                        || (server.source == "dynamic" && previous.contains(&server.name)))
                });
            *servers = kept;
            // Release the lock before dropping replaced rows: a stdio client's
            // close wait must not block server readers.
            drop(servers);
            drop(dropped);
        }
        {
            let mut dynamic_set =
                self.dynamic_set.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            for name in previous {
                dynamic_set.remove(name);
            }
        }
        let mut registered = Vec::new();
        let (base_len, mut seen): (usize, HashSet<String>) = {
            let servers = self.read_servers();
            (servers.len(), servers.iter().map(|server| server.name.clone()).collect())
        };
        let mut candidates: Vec<ServerSpec> = Vec::new();
        for spec in specs.into_iter().filter(|spec| spec.source == "project") {
            if !seen.insert(spec.name.clone()) {
                continue;
            }
            registered.push(spec.name.clone());
            if let Some(timeout) = spec.timeout
                && let Ok(mut timeouts) = self.server_timeouts.write()
            {
                timeouts.insert(spec.name.clone(), timeout);
            }
            if spec.always_load
                && let Ok(mut required) = self.required_servers.write()
            {
                required.insert(spec.name.clone());
            }
            candidates.push(spec);
        }
        // Keep each connecting mark until its own row lands, so a
        // tools-changed notice from these dials waits for its row.
        let mut guards: Vec<(usize, ConnectingGuard<'_>)> = candidates
            .iter()
            .enumerate()
            .map(|(slot, spec)| (slot, self.mark_connecting(&spec.name)))
            .collect();
        let (sender, mut receiver) = mpsc::unbounded_channel::<(usize, McpServer)>();
        let expected = candidates.len();
        let mut landed = vec![false; expected];
        let (local, remote): (Vec<_>, Vec<_>) = candidates
            .into_iter()
            .enumerate()
            .partition(|(_, spec)| local_mcp_transport(&spec.transport));
        let local_limit = local_connection_batch_size(&self.host);
        let remote_limit = remote_connection_batch_size(&self.host);
        let run = {
            let host = self;
            let sender = sender.clone();
            move |(slot, spec): (usize, ServerSpec)| {
                let host = host;
                let sender = sender.clone();
                async move {
                    let row = dial_relocated_server(host, spec, user_agent).await;
                    let _ = sender.send((slot, row));
                }
            }
        };
        drop(sender);
        let landing = async {
            for _ in 0..expected {
                let Some((slot, row)) = receiver.recv().await else {
                    break;
                };
                let guard = guards
                    .iter()
                    .position(|(entry, _)| *entry == slot)
                    .map(|index| guards.swap_remove(index).1);
                let mut servers = self.write_servers();
                insert_landed_row(&mut servers, base_len, &mut landed, slot, row);
                drop(servers);
                drop(guard);
            }
        };
        tokio::join!(
            pool_each(local, local_limit, &run),
            pool_each(remote, remote_limit, &run),
            landing,
        );
        drop(guards);
        registered
    }

    /// The `mcp_status` rows the live host owns: every server it connected or
    /// failed, with its config, connect state and tools. `project_approved`
    /// decides the mask: a configured project server's failure reads `pending`
    /// only while its project source is unapproved, and an approved one
    /// reports the live failure and its sentence (measured 2026-11-21 and
    /// 2026-12-06). A user-scope server is never
    /// masked.
    ///
    /// A row's `config` can be a host-supplied deep value (from
    /// `mcp_set_servers`), so serialize returned rows with
    /// [`crate::support::json_array_text`] (or a single row with
    /// [`crate::support::json_text`]) and release them with
    /// [`crate::support::drop_deep`] on `Value::Array(rows)`; do not call
    /// `serde_json::to_string` on a deep row or let one drop on a small stack.
    pub fn status_rows_all(&self, project_approved: bool) -> Vec<Value> {
        self.status_rows_values(true, project_approved)
    }

    /// The same rows with each server's real state: `reload_plugins` reports
    /// a failed project server's own sentence, where an unapproved
    /// `mcp_status` masks it to `pending` (measured 2026-11-19).
    ///
    /// A row's `config` can be a host-supplied deep value (from
    /// `mcp_set_servers`), so serialize returned rows with
    /// [`crate::support::json_array_text`] (or a single row with
    /// [`crate::support::json_text`]) and release them with
    /// [`crate::support::drop_deep`] on `Value::Array(rows)`; do not call
    /// `serde_json::to_string` on a deep row or let one drop on a small stack.
    pub fn status_rows_live(&self) -> Vec<Value> {
        self.status_rows_values(false, true)
    }

    fn status_rows_values(&self, mask: bool, project_approved: bool) -> Vec<Value> {
        self.status_entries(mask, project_approved)
            .into_iter()
            .filter_map(serialize_status_entry)
            .collect()
    }

    fn status_entries(&self, mask: bool, project_approved: bool) -> Vec<StatusEntry> {
        self.read_servers()
            .iter()
            .map(|server| {
                // A launched project stdio child inside its publish hold reads
                // `pending` on every surface, its outcome and payload hidden.
                let live = self.visible_status(server);
                // A project server that is not connected reports `pending`
                // only while its project source is unapproved; a toggled-off
                // server reports `disabled`, and every other source reports
                // the live state, failure sentence included.
                let masked = mask
                    && server.source == "project"
                    && !project_approved
                    && live != ConnectionStatus::Connected
                    && live != ConnectionStatus::Disabled;
                let status = if masked { ConnectionStatus::Pending } else { live };
                // The reference puts a failure's sentence directly after the
                // status, and a connected row's serverInfo there instead.
                let error = if status == ConnectionStatus::Pending {
                    None
                } else {
                    server.error.as_deref().map(truncated_status_error)
                };
                let raw_server_info = if status == ConnectionStatus::Connected {
                    server.server_info.as_ref().map(clone_deep)
                } else {
                    None
                };
                let server_info = if status == ConnectionStatus::Connected {
                    server.server_info.as_ref().and_then(status_server_info)
                } else {
                    None
                };
                let raw_tools = if status == ConnectionStatus::Connected {
                    Some(server.tools.iter().filter_map(status_tool).collect())
                } else {
                    None
                };
                // A plugin-contributed server reports the dynamic scope with
                // `plugin` as its source (measured 2026-11-20 on both
                // `mcp_status` and `reload_plugins`).
                let scope = if server.source == "plugin" { "dynamic" } else { server.source };
                StatusEntry {
                    row: McpServerStatus {
                        name: server.name.clone(),
                        status: connection_status(status),
                        server_info,
                        error,
                        // The row reports the schema's projection, not the raw
                        // `mcp_set_servers` config: env, timeout and unknown keys
                        // are dropped (measured on the reference).
                        config: server.dynamic_config.as_deref().and_then(normalized_config),
                        scope: Some(scope.to_owned()),
                        source: Some(server.source.to_owned()),
                        tools: None,
                        sampling_configured: None,
                        sampling_required: None,
                    },
                    raw_server_info,
                    raw_tools,
                }
            })
            .collect()
    }
}

/// One reconnect dial's outcome, applied to the row under the server write
/// lock after the dial settles.
enum ReconnectLanding {
    Connected(Box<(crate::client::Client, crate::transport::Handshake)>),
    Abandoned,
    Failed { status: ConnectionStatus, error: Option<String>, error_code: Option<String> },
}

/// The row and optional error sentence a dynamic `mcp_set_servers` dial
/// produces.
struct DynamicDialOutcome {
    row: McpServer,
    error: Option<String>,
}

/// The row's config has no dialable transport; a placeholder keeps the failed
/// row's shape and `reconnect` answers the stored reason before ever touching
/// it.
fn dynamic_placeholder_transport() -> Transport {
    Transport::Stdio { command: String::new(), args: Vec::new(), env: BTreeMap::new() }
}

/// The failed row shape a dynamic `mcp_set_servers` entry lands when its
/// config cannot be dialled.
fn dynamic_invalid_row(host: &Host, name: &str, config: &Value, sentence: String) -> McpServer {
    McpServer {
        name: name.to_owned(),
        source: "dynamic",
        status: ConnectionStatus::Failed,
        tools: Vec::new(),
        commands: Vec::new(),
        resource_rows: None,
        instructions: None,
        resources: false,
        transport: dynamic_placeholder_transport(),
        client: None,
        error_code: sentence_error_code(host, &sentence),
        error: Some(sentence),
        server_info: None,
        dynamic_config: Some(DeepJson::new(strip_reference_provenance(config))),
        equality_config: None,
        display_name: None,
        icon_url: None,
        config_type: raw_config_type(config),
        capabilities: json!({}),
        protocol_version: None,
    }
}

/// Dials one `mcp_set_servers` entry and lands its row shape.
async fn dial_dynamic_server(
    host: &McpHost,
    name: String,
    config: &Value,
    transport: Transport,
    user_agent: &str,
) -> DynamicDialOutcome {
    let auth = RemoteAuth::for_server();
    let result = connect_transport(
        &host.host,
        &transport,
        user_agent,
        &name,
        &auth,
        host.reconnect_sender(),
        host.tools_changed_sender(),
    )
    .await;
    let error_code = match &result {
        Ok(_) => None,
        Err(failure) => connect_failure_error_code(&host.host, &transport, failure, &auth),
    };
    // The reference's dynamic state stores the provenance-stripped config the
    // payload carried, so a later resend compares against that rather than
    // the raw provenance keys.
    let stored_config = || DeepJson::new(strip_reference_provenance(config));
    let config_type = raw_config_type(config);
    match result {
        Ok((client, handshake)) => DynamicDialOutcome {
            row: McpServer {
                name: name.clone(),
                source: "dynamic",
                status: ConnectionStatus::Connected,
                commands: server_commands(
                    &name,
                    Some(config),
                    &handshake.prompts,
                    &handshake.skills,
                ),
                resource_rows: handshake.resource_rows,
                tools: handshake.tools,
                instructions: handshake.instructions,
                resources: handshake.resources,
                transport,
                client: Some(std::sync::Arc::new(tokio::sync::Mutex::new(client))),
                error: None,
                error_code: None,
                server_info: handshake.server_info,
                dynamic_config: Some(stored_config()),
                equality_config: None,
                display_name: None,
                icon_url: None,
                config_type,
                capabilities: handshake.capabilities,
                protocol_version: handshake.protocol_version,
            },
            error: None,
        },
        Err(ConnectFailure::Abandoned) => DynamicDialOutcome {
            row: McpServer {
                name,
                source: "dynamic",
                status: ConnectionStatus::Pending,
                tools: Vec::new(),
                commands: Vec::new(),
                resource_rows: None,
                instructions: None,
                resources: false,
                transport,
                client: None,
                error: None,
                error_code: None,
                server_info: None,
                dynamic_config: Some(stored_config()),
                equality_config: None,
                display_name: None,
                icon_url: None,
                config_type,
                capabilities: json!({}),
                protocol_version: None,
            },
            error: None,
        },
        Err(ConnectFailure::TimedOut(budget)) => {
            let sentence =
                auth.sanitized_status_error(&transport, &timeout_sentence(&name, budget));
            DynamicDialOutcome {
                row: McpServer {
                    name,
                    source: "dynamic",
                    status: ConnectionStatus::Failed,
                    tools: Vec::new(),
                    commands: Vec::new(),
                    resource_rows: None,
                    instructions: None,
                    resources: false,
                    transport,
                    client: None,
                    error: Some(sentence.clone()),
                    error_code,
                    server_info: None,
                    dynamic_config: Some(stored_config()),
                    equality_config: None,
                    display_name: None,
                    icon_url: None,
                    config_type,
                    capabilities: json!({}),
                    protocol_version: None,
                },
                error: Some(sentence),
            }
        }
        Err(ConnectFailure::AuthRequired { .. }) => DynamicDialOutcome {
            row: McpServer {
                name,
                source: "dynamic",
                status: ConnectionStatus::NeedsAuth,
                tools: Vec::new(),
                commands: Vec::new(),
                resource_rows: None,
                instructions: None,
                resources: false,
                transport,
                client: None,
                error: None,
                error_code: None,
                server_info: None,
                dynamic_config: Some(stored_config()),
                equality_config: None,
                display_name: None,
                icon_url: None,
                config_type,
                capabilities: json!({}),
                protocol_version: None,
            },
            error: None,
        },
        Err(ConnectFailure::Message(sentence) | ConnectFailure::SpawnFailed(sentence)) => {
            // The reference sanitizes the error it reports beside the failed
            // row.
            let sentence =
                apply_endpoint_not_found(&transport, error_code.as_deref(), Some(sentence))
                    .unwrap_or_default();
            let error_code =
                error_code.or_else(|| sentence_error_code(&host.host, sentence.as_str()));
            let sentence = auth.sanitized_status_error(&transport, &sentence);
            DynamicDialOutcome {
                row: McpServer {
                    name,
                    source: "dynamic",
                    status: ConnectionStatus::Failed,
                    tools: Vec::new(),
                    commands: Vec::new(),
                    resource_rows: None,
                    instructions: None,
                    resources: false,
                    transport,
                    client: None,
                    error: Some(sentence.clone()),
                    error_code,
                    server_info: None,
                    dynamic_config: Some(stored_config()),
                    equality_config: None,
                    display_name: None,
                    icon_url: None,
                    config_type,
                    capabilities: json!({}),
                    protocol_version: None,
                },
                error: Some(sentence),
            }
        }
    }
}

/// Dials one relocated project server and lands its row shape.
async fn dial_relocated_server(host: &McpHost, spec: ServerSpec, user_agent: &str) -> McpServer {
    let auth = RemoteAuth::for_server();
    let result = connect_transport(
        &host.host,
        &spec.transport,
        user_agent,
        &spec.name,
        &auth,
        host.reconnect_sender(),
        host.tools_changed_sender(),
    )
    .await;
    let error_code = match &result {
        Ok(_) => None,
        Err(failure) => connect_failure_error_code(&host.host, &spec.transport, failure, &auth),
    };
    match result {
        Ok((client, handshake)) => McpServer {
            commands: server_commands(
                &spec.name,
                spec.config.as_deref(),
                &handshake.prompts,
                &handshake.skills,
            ),
            resource_rows: handshake.resource_rows,
            name: spec.name,
            source: "dynamic",
            status: ConnectionStatus::Connected,
            tools: handshake.tools,
            instructions: handshake.instructions,
            resources: handshake.resources,
            transport: spec.transport,
            client: Some(std::sync::Arc::new(tokio::sync::Mutex::new(client))),
            error: None,
            error_code: None,
            server_info: handshake.server_info,
            dynamic_config: spec.config,
            equality_config: spec.raw_config,
            display_name: spec.display_name.map(DeepJson::into_value),
            icon_url: spec.icon_url.map(DeepJson::into_value),
            config_type: spec.config_type,
            capabilities: handshake.capabilities,
            protocol_version: handshake.protocol_version,
        },
        Err(ConnectFailure::Abandoned) => McpServer {
            name: spec.name,
            source: "dynamic",
            status: ConnectionStatus::Pending,
            tools: Vec::new(),
            commands: Vec::new(),
            resource_rows: None,
            instructions: None,
            resources: false,
            transport: spec.transport,
            client: None,
            error: None,
            error_code: None,
            server_info: None,
            dynamic_config: spec.config,
            equality_config: spec.raw_config,
            display_name: spec.display_name.map(DeepJson::into_value),
            icon_url: spec.icon_url.map(DeepJson::into_value),
            config_type: spec.config_type,
            capabilities: json!({}),
            protocol_version: None,
        },
        Err(failure) => {
            let (status, error) = match failure {
                ConnectFailure::TimedOut(budget) => {
                    (ConnectionStatus::Failed, Some(timeout_sentence(&spec.name, budget)))
                }
                ConnectFailure::AuthRequired { .. } => (ConnectionStatus::NeedsAuth, None),
                ConnectFailure::Message(sentence) | ConnectFailure::SpawnFailed(sentence) => {
                    (ConnectionStatus::Failed, Some(sentence))
                }
                // Matched by the arm above; kept total without a panic.
                ConnectFailure::Abandoned => (ConnectionStatus::Pending, None),
            };
            let error = apply_endpoint_not_found(&spec.transport, error_code.as_deref(), error);
            let error_code = error_code.or_else(|| {
                error.as_deref().and_then(|sentence| sentence_error_code(&host.host, sentence))
            });
            let error =
                error.map(|sentence| auth.sanitized_status_error(&spec.transport, &sentence));
            McpServer {
                name: spec.name,
                source: "dynamic",
                status,
                tools: Vec::new(),
                commands: Vec::new(),
                resource_rows: None,
                instructions: None,
                resources: false,
                transport: spec.transport,
                client: None,
                error,
                error_code,
                server_info: None,
                dynamic_config: spec.config,
                equality_config: spec.raw_config,
                display_name: spec.display_name.map(DeepJson::into_value),
                icon_url: spec.icon_url.map(DeepJson::into_value),
                config_type: spec.config_type,
                capabilities: json!({}),
                protocol_version: None,
            }
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl McpHost {
    /// A host carrying one connected server whose listed tools are `tools`,
    /// for tests of tool-list assembly that need advertised MCP names.
    pub fn with_tools_for_test(host: Host, server: &str, tools: Vec<Value>) -> Self {
        let host = Self::new(host);
        *host.servers.write().unwrap_or_else(std::sync::PoisonError::into_inner) =
            vec![McpServer {
                name: server.to_owned(),
                source: "dynamic",
                status: ConnectionStatus::Connected,
                tools,
                commands: Vec::new(),
                resource_rows: None,
                instructions: None,
                resources: false,
                transport: Transport::Stdio {
                    command: String::new(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                client: None,
                error: None,
                error_code: None,
                server_info: None,
                dynamic_config: None,
                equality_config: None,
                display_name: None,
                icon_url: None,
                config_type: None,
                capabilities: json!({}),
                protocol_version: None,
            }];
        host
    }

    /// A host carrying one connected server configured `alwaysLoad === true`
    /// whose listed tools are `tools`, for the prompt snapshot tests.
    pub fn with_always_load_tools_for_test(host: Host, server: &str, tools: Vec<Value>) -> Self {
        let host = Self::with_tools_for_test(host, server, tools);
        if let Ok(mut required) = host.required_servers.write() {
            required.insert(server.to_owned());
        }
        host
    }

    /// A host carrying one connected resources-capable server with no tools,
    /// for the resource tools' deferral tests.
    pub fn with_resources_for_test(host: Host, server: &str) -> Self {
        let host = Self::with_tools_for_test(host, server, Vec::new());
        if let Ok(mut servers) = host.servers.write() {
            for entry in servers.iter_mut() {
                entry.resources = true;
            }
        }
        host
    }

    /// A host carrying one connected server named "connected" with no tools
    /// plus one still-connecting project server `server` (no tools yet), for
    /// the startup-surface tests.
    pub fn with_pending_server_for_test(host: Host, server: &str) -> Self {
        let host = Self::with_tools_for_test(host, "connected", Vec::new());
        if let Ok(mut servers) = host.servers.write() {
            servers.push(McpServer {
                name: server.to_owned(),
                source: "project",
                status: ConnectionStatus::Pending,
                tools: Vec::new(),
                commands: Vec::new(),
                resource_rows: None,
                instructions: None,
                resources: false,
                transport: Transport::Stdio {
                    command: String::new(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                client: None,
                error: None,
                error_code: None,
                server_info: None,
                dynamic_config: None,
                equality_config: None,
                display_name: None,
                icon_url: None,
                config_type: None,
                capabilities: json!({}),
                protocol_version: None,
            });
        }
        host
    }
}
