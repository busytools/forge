//! The claude-headless port's built-in tool definitions and `--tools`
//! registry: the base definitions array, the description overrides and the
//! Glob/Grep, Monitor and LSP schema resources, the built-in name tables the
//! registry and the narrowing rows read, and the pure registry construction
//! and grammar the connector composes with its own gating.
//!
//! The connector keeps which tools are advertised and their order, the schema
//! rewrites and coercions, the permission gate and its ask frames, the hooks,
//! the `ToolContext` and the engine dispatch.

use forge_primitives::permissions::canonical_tool_name;
use serde_json::{Map, Value};

const BASE: &str = include_str!("registry/schemas.json");
const OVERRIDES: &str = include_str!("registry/schemas-overrides.json");
/// Glob and Grep: advertised only when Bash is not (the reference's
/// alternative for a session that cannot run shell commands).
const GLOB_GREP: &str = include_str!("registry/schemas-glob-grep.json");
/// Monitor: always advertised (round 10 removed its `tengu_amber_sentinel`
/// gate).
const MONITOR: &str = include_str!("registry/schemas-monitor.json");
/// LSP: advertised when a loaded plugin contributes a language server.
const LSP: &str = include_str!("registry/schemas-lsp.json");

/// Parses a schema resource array; a malformed resource parses to no tools.
fn parse_array(text: &str) -> Vec<Value> {
    match serde_json::from_str(text) {
        Ok(Value::Array(tools)) => tools,
        _ => Vec::new(),
    }
}

/// Parses a schema override resource; a malformed resource parses to no
/// overrides.
fn parse_object(text: &str) -> Map<String, Value> {
    match serde_json::from_str(text) {
        Ok(Value::Object(overrides)) => overrides,
        _ => Map::new(),
    }
}

/// Parses a standalone schema resource; a malformed resource parses to
/// `null`.
fn parse_schema(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// The base tool definitions from the `schemas.json` resource: Agent, Bash,
/// Edit, EnterWorktree, ExitWorktree, ListAgents, NotebookEdit, Read,
/// ReportFindings, SendMessage, Skill, TaskStop, WebFetch, WebSearch and
/// Write, in that order. The exact JSON content; the connector applies its
/// own gating, rewrites and ordering on top.
pub fn base_tools() -> Vec<Value> {
    parse_array(BASE)
}

/// The description override object from the `schemas-overrides.json`
/// resource, keyed by tool name.
pub fn schema_overrides() -> Map<String, Value> {
    parse_object(OVERRIDES)
}

/// The Glob and Grep definitions from the `schemas-glob-grep.json` resource.
pub fn glob_grep_tools() -> Vec<Value> {
    parse_array(GLOB_GREP)
}

/// The Monitor definition from the `schemas-monitor.json` resource.
pub fn monitor_schema() -> Value {
    parse_schema(MONITOR)
}

/// The LSP definition from the `schemas-lsp.json` resource.
pub fn lsp_schema() -> Value {
    parse_schema(LSP)
}

/// The tool names `--permission-prompt-tool` enables.
const INTERACTIVE_NAMES: &[&str] = &["AskUserQuestion", "EnterPlanMode", "ExitPlanMode"];

/// The file-search pair: the tools outside a model profile that a selection
/// list can add.
pub const SEARCH_FAMILY: &[&str] = &["Glob", "Grep"];

/// The built-in tools `--restricted` removes unless `--tools` names them:
/// the ones that run shell commands or code, plus the network fetch.
pub const RESTRICTED_REMOVED: &[&str] = &["Bash", "REPL", "JavaScript", "WebFetch"];

/// The reference's built-in tool registry, in the order its
/// `list_permission_rules` answers a `--tools` narrowing (measured at
/// 2.1.280 with `--tools Foo`, which withholds every entry). It is not the
/// advertised catalogue: it is fixed across models and profiles, and it
/// names tools this port does not implement, because the reference lists
/// them all the same. `ToolSearch` sits between the resource tools and
/// `WaitForMcpServers` (measured on 2.1.280, 2026-12-27).
const BASE_TOOL_REGISTRY: &[&str] = &[
    "Agent",
    "Bash",
    "ExitPlanMode",
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "memory_list",
    "memory_read",
    "memory_write",
    "WebFetch",
    "TodoWrite",
    "ReportFindings",
    "WebSearch",
    "TaskStop",
    "AskUserQuestion",
    "SendFeedback",
    "Skill",
    "EnterPlanMode",
    "DesignSync",
    "Projects",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
    "Artifact",
    "ArtifactComments",
    "ArtifactData",
    "ArtifactCheck",
    "AppifactRepl",
    "LSP",
    "EnterWorktree",
    "ExitWorktree",
    "SendMessage",
    "SendFile",
    "ListAgents",
    "ShareOnboardingGuide",
    "Poll",
    "Workflow",
    "CronCreate",
    "CronDelete",
    "CronList",
    "ScheduleWakeup",
    "RemoteTrigger",
    "SearchMcpRegistry",
    "SuggestConnectors",
    "ShowOnboardingRolePicker",
    "ReadNotifications",
    "enable__mcp__claude-in-chrome",
    "enable__mcp__remote-devices__Claude_Browser",
    "enable__mcp__remote-devices__computer",
    "ListConnectors",
    "SearchPlugins",
    "SearchSkills",
    "SuggestPluginInstall",
    "SuggestSkills",
    "ListPlugins",
    "ListSkills",
    "Monitor",
    "SendUserMessage",
    "SendUserFile",
    "propose_skills",
    "ProposeGoal",
    "PushNotification",
    "FetchInboxMessage",
    "EndConversation",
    "ListMcpResourcesTool",
    "ReadMcpResourceTool",
    "ReadMcpResourceDirTool",
    "ToolSearch",
    "WaitForMcpServers",
    "Glob",
    "Grep",
];

/// The reference's base-tool registry with `RefreshMcpTools` inserted while
/// `refresh_mcp_tools` is on (the caller's
/// `CLAUDE_CODE_ENABLE_REFRESH_MCP_TOOLS` switch): between
/// `ReadMcpResourceDirTool` and `WaitForMcpServers` (measured 2026-12-22 at
/// 2.1.280: `--tools Read`'s narrowing list carries it only under the
/// switch). Outside the switch it belongs to no registry list.
fn base_tool_registry(refresh_mcp_tools: bool) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::with_capacity(BASE_TOOL_REGISTRY.len() + 1);
    for &name in BASE_TOOL_REGISTRY {
        names.push(name);
        if refresh_mcp_tools && name == "ReadMcpResourceDirTool" {
            names.push("RefreshMcpTools");
        }
    }
    names
}

/// The reference's `vle` set: removed tool names an exclusion may still name,
/// which earn a warning but no `toolsNarrowing` deny row.
const REMOVED_TOOL_NAMES: &[&str] = &[
    "Frame",
    "FrameRead",
    "TeamCreate",
    "TeamDelete",
    "SuggestBackgroundPR",
    "AutofixPr",
    "TaskOutput",
    "AgentOutputTool",
    "BashOutputTool",
    "AgentOutput",
    "BashOutput",
];

/// The built-in tool names `preset:default` expands to (`Sbo`'s
/// `o().map(g => g.name)` over the port's advertiseable set). Glob and Grep
/// stay out: they are not part of the default profile and join only when a
/// selection list names them.
const PRESET_DEFAULT_TOOLS: &[&str] = &[
    "Agent",
    "AskUserQuestion",
    "Bash",
    "Edit",
    "EnterPlanMode",
    "EnterWorktree",
    "ExitPlanMode",
    "ExitWorktree",
    "LSP",
    "ListAgents",
    "ListMcpResourcesTool",
    "Monitor",
    "NotebookEdit",
    "Read",
    "ReadMcpResourceDirTool",
    "ReadMcpResourceTool",
    "RefreshMcpTools",
    "ReportFindings",
    "SendMessage",
    "Skill",
    "TaskStop",
    "ToolSearch",
    "WaitForMcpServers",
    "WebFetch",
    "WebSearch",
    "Write",
];

/// The reference's `Z6r`: splits the `--tools` token list into the kept
/// entries and the excluded tool names (canonicalised through `zc`); the
/// cached `tengu_tools_exclusion_killswitch` gate, when truthy, suppresses
/// the exclusion syntax.
#[derive(Default)]
struct ToolSpecExclusions {
    kept: Vec<String>,
    excluded: Vec<String>,
}

fn tool_spec_exclusions(entries: &[String], exclusion_gate: bool) -> ToolSpecExclusions {
    let mut out = ToolSpecExclusions::default();
    let mut index = 0;
    while index < entries.len() {
        let token = entries[index].as_str();
        let Some(rest) = token.strip_prefix('!') else {
            out.kept.push(token.to_owned());
            index += 1;
            continue;
        };
        let mut body = rest.to_owned();
        if body.is_empty() {
            let Some(next) = entries.get(index + 1) else {
                index += 1;
                continue;
            };
            if next.starts_with('!') || next.starts_with('(') {
                index += 1;
                continue;
            }
            body.clone_from(next);
            index += 1;
        }
        if body.starts_with('(') {
            index += 1;
            continue;
        }
        let name = match body.find('(') {
            Some(at) if at > 0 => body[..at].to_owned(),
            _ => body,
        };
        if !exclusion_gate {
            let canonical = canonical_tool_name(&name).to_owned();
            if !out.excluded.contains(&canonical) {
                out.excluded.push(canonical);
            }
        }
        index += 1;
    }
    out
}

/// `Z6r` + `Sbo` + the `--tools` resolver: the kept-tool allowlist the
/// reference derives from `--tools`, or `None` when every advertised tool is
/// kept. `entries` is the argv parser's `Wp`-split token list. A `!Tool`
/// token excludes that tool (canonicalised through `zc`); the cached
/// `tengu_tools_exclusion_killswitch` gate, when truthy, suppresses the
/// exclusions. `preset:default` beside any other entry expands to every
/// built-in tool; the lone word `default` (any case) also keeps everything.
pub fn tools_filter_from_spec(entries: &[String], exclusion_gate: bool) -> Option<Vec<String>> {
    if entries.join(" ").trim().eq_ignore_ascii_case("default") {
        return None;
    }
    let parsed = tool_spec_exclusions(entries, exclusion_gate);
    let kept = parsed.kept;
    let excluded = parsed.excluded;
    let has_preset = kept.iter().any(|entry| entry == "preset:default");
    // An explicit, unexcluded file-search name beside `preset:default`
    // enables the pair; the preset's allow set carries both names past the
    // filter, so both advertise unless one is excluded.
    let selects_search_pair = kept.iter().any(|entry| {
        matches!(entry.as_str(), "Glob" | "Grep")
            && !excluded.iter().any(|excluded| excluded == canonical_tool_name(entry))
    });
    let mut filter: Vec<String> = if has_preset {
        let mut expanded: Vec<String> =
            PRESET_DEFAULT_TOOLS.iter().map(|name| (*name).to_owned()).collect();
        if selects_search_pair {
            expanded.push("Glob".to_owned());
            expanded.push("Grep".to_owned());
        }
        for entry in kept {
            if entry != "preset:default" {
                expanded.push(entry);
            }
        }
        expanded
    } else {
        kept
    };
    if !excluded.is_empty() {
        filter.retain(|entry| {
            let canonical = canonical_tool_name(entry);
            !excluded.iter().any(|excluded| excluded == canonical)
        });
    }
    if has_preset {
        let keeps_everything = PRESET_DEFAULT_TOOLS.iter().all(|name| {
            let canonical = canonical_tool_name(name);
            filter.iter().any(|entry| canonical_tool_name(entry) == canonical)
        });
        if keeps_everything && !selects_search_pair {
            return None;
        }
    }
    Some(filter)
}

/// `l()`: the session's base tools in registry order, the file-search pair at
/// its own slot after Bash when the session enabled it and absent otherwise
/// (the same order `tools_narrowing_denies` lists rows in).
fn base_tool_names(refresh_mcp_tools: bool, pair_enabled: bool) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for name in base_tool_registry(refresh_mcp_tools) {
        if matches!(name, "Glob" | "Grep") {
            continue;
        }
        names.push(name);
        if name == "Bash" && pair_enabled {
            names.push("Glob");
            names.push("Grep");
        }
    }
    names
}

/// `Wp`: split the raw `--allowedTools` values into rules. Commas and spaces
/// separate, except inside parentheses; pieces are trimmed and empties drop.
pub fn split_tool_values(values: &[String]) -> Vec<String> {
    let mut rules = Vec::new();
    for value in values {
        if value.is_empty() {
            continue;
        }
        let mut current = String::new();
        let mut in_parens = false;
        for character in value.chars() {
            match character {
                '(' => {
                    in_parens = true;
                    current.push(character);
                }
                ')' => {
                    in_parens = false;
                    current.push(character);
                }
                ',' | ' ' if !in_parens => {
                    if !current.trim().is_empty() {
                        rules.push(current.trim().to_owned());
                    }
                    current.clear();
                }
                _ => current.push(character),
            }
        }
        if !current.trim().is_empty() {
            rules.push(current.trim().to_owned());
        }
    }
    rules
}

/// The `toolsNarrowing` deny rules a `--tools` spec implies (`tYn`): the
/// reference's own grammar evaluation (`Z6r` / `Sbo`), not a raw allowlist.
/// Every base tool the spec does not keep is listed in registry order, with
/// the file-search pair at its own slot when enabled and trailing otherwise;
/// an exclusion naming no base tool follows the registry's rows before the
/// trailing pair, and a Bash exclusion also withdraws `AppifactRepl`.
///
/// `search_enabled` says a CLI allow rule (`--allowedTools`) names the
/// file-search pair, which enables it in the session's tool set.
/// `exclusion_gate` is the caller's cached
/// `tengu_tools_exclusion_killswitch` gate, and `refresh_mcp_tools` its
/// `CLAUDE_CODE_ENABLE_REFRESH_MCP_TOOLS` switch.
pub fn tools_narrowing_denies_with_gate(
    tools: &[String],
    search_enabled: bool,
    exclusion_gate: bool,
    refresh_mcp_tools: bool,
) -> Vec<String> {
    // `Wp`: the reference splits raw `--tools` values on commas and spaces
    // outside a specifier's parentheses; the argv parser already did, and a
    // second pass over split entries is idempotent.
    let entries = split_tool_values(tools);
    // `R`: a lone `default` (any case) selects the default tools and denies
    // nothing.
    if entries.join(" ").trim().eq_ignore_ascii_case("default") {
        return Vec::new();
    }
    let parsed = tool_spec_exclusions(&entries, exclusion_gate);
    // `J`: the kept, unexcluded names plus the CLI allow rules; either one
    // naming the file-search pair enables it.
    let pair_enabled = search_enabled
        || parsed.kept.iter().any(|entry| {
            let canonical = canonical_tool_name(entry);
            matches!(canonical, "Glob" | "Grep")
                && !parsed.excluded.iter().any(|excluded| excluded == canonical)
        });
    let base_tools = base_tool_names(refresh_mcp_tools, pair_enabled);
    // `Sbo`: `preset:default` expands to the session's base tools; exclusions
    // remove names.
    let expanded = if parsed.kept.iter().any(|entry| entry == "preset:default") {
        let mut names: Vec<String> = base_tools.iter().map(|name| (*name).to_owned()).collect();
        for entry in &parsed.kept {
            if entry != "preset:default" {
                names.push(entry.clone());
            }
        }
        names
    } else {
        parsed.kept.clone()
    };
    let mut kept_names: Vec<String> = if parsed.excluded.is_empty() {
        expanded
    } else {
        expanded
            .into_iter()
            .filter(|name| {
                let canonical = canonical_tool_name(name);
                !parsed.excluded.iter().any(|excluded| excluded == canonical)
            })
            .collect()
    };
    kept_names = kept_names.iter().map(|name| canonical_tool_name(name).to_owned()).collect();
    // `n_.some(m => d.has(m))` adds the `GetTask` alias when Bash or
    // PowerShell is kept; neither is in today's registry, so the rule only
    // keeps the set right for registry drift.
    if kept_names.iter().any(|name| matches!(name.as_str(), "Bash" | "PowerShell")) {
        kept_names.push("GetTask".to_owned());
    }
    for excluded in &parsed.excluded {
        kept_names.retain(|name| name != excluded);
    }
    if parsed.excluded.iter().any(|name| name == "Bash") {
        kept_names.retain(|name| name != "AppifactRepl");
    }
    let mut denies: Vec<String> = base_tools
        .iter()
        .filter(|name| !kept_names.iter().any(|kept| kept == *name))
        .map(|name| (*name).to_owned())
        .collect();
    for excluded in &parsed.excluded {
        if base_tools.iter().any(|name| name == excluded) {
            continue;
        }
        if REMOVED_TOOL_NAMES.contains(&excluded.as_str()) {
            continue;
        }
        if !denies.iter().any(|name| name == excluded) {
            denies.push(excluded.clone());
        }
    }
    // `if(!R)`: the pair joins the withheld rows when the spec did not keep
    // it.
    for pair in ["Glob", "Grep"] {
        if !kept_names.iter().any(|name| name == pair) && !denies.iter().any(|name| name == pair) {
            denies.push(pair.to_owned());
        }
    }
    denies
}

/// The registry half of the reference's known-tool check: whether a call
/// names a tool the registry knows, so it earns the disabled-session clause
/// rather than the bare no-such-tool line. The connector composes this with
/// its advertised-name fallback.
pub fn known_registry_tool(name: &str, refresh_mcp_tools: bool) -> bool {
    // An alias is known through its canonical name (`Task` is `Agent`), so a
    // call to a removed alias still earns the disabled-session clause rather
    // than the bare no-such-tool line (measured 2026-11-25).
    let name = canonical_tool_name(name);
    // The interactive tools are known but disabled unless the permission
    // prompt is configured; the reference still names the disabled case.
    if INTERACTIVE_NAMES.contains(&name) {
        return true;
    }
    // `RefreshMcpTools` is registered only while its env switch is on, and
    // under the switch a forced call with no servers still earns the
    // disabled-session clause (measured 2026-12-22,
    // hp-mcp-refresh-tool-edges-probe).
    if name == "RefreshMcpTools" {
        return refresh_mcp_tools;
    }
    // Every name in the reference's base-tool registry earns the
    // disabled-session clause when a call names it unadvertised (measured
    // 2026-12-16, hp-unavailable-tool-clause-probe: 33 registry names such as
    // memory_list and the connector/plugin suggestions were bare here).
    BASE_TOOL_REGISTRY.contains(&name)
}

/// Every tool name the reference knows across profiles, for the
/// unknown-versus-disabled sentence: whether the registry knows the tool
/// outside the coordinator's narrowed set, since a tool the coordinator
/// removed takes its own refusal sentence (measured 2026-11-26).
pub fn known_outside_coordinator(name: &str) -> bool {
    let canonical = canonical_tool_name(name);
    // Tools the port inserts by code rather than reading from the profile JSON
    // arrays: Monitor (always advertised), LSP (plugin language servers),
    // ToolSearch, Glob/Grep (when Bash is disabled or a
    // selection names them), and the interactive trio
    // (`--permission-prompt-tool`). Coordinator mode narrows to its five before
    // any of them are inserted, so a call to one still takes the coordinator
    // refusal sentence.
    if INTERACTIVE_NAMES.contains(&canonical)
        || SEARCH_FAMILY.contains(&canonical)
        || matches!(canonical, "LSP" | "Monitor" | "ToolSearch")
    {
        return true;
    }
    base_tools().iter().any(|tool| tool["name"].as_str() == Some(canonical))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The closed base tool set, in the wire order the resource carries.
    const BASE_TOOL_NAMES: &[&str] = &[
        "Agent",
        "Bash",
        "Edit",
        "EnterWorktree",
        "ExitWorktree",
        "ListAgents",
        "NotebookEdit",
        "Read",
        "ReportFindings",
        "SendMessage",
        "Skill",
        "TaskStop",
        "WebFetch",
        "WebSearch",
        "Write",
    ];

    #[test]
    fn the_base_tool_definitions_parse_in_wire_order() {
        let tools = base_tools();
        let names: Vec<&str> =
            tools.iter().map(|tool| tool["name"].as_str().unwrap_or_default()).collect();
        assert_eq!(names, BASE_TOOL_NAMES);
        assert!(
            tools
                .iter()
                .all(|tool| tool["description"].is_string() && tool["input_schema"].is_object()),
            "every base definition carries a description and an input schema"
        );
    }

    #[test]
    fn the_glob_grep_definitions_parse_in_order() {
        let tools = glob_grep_tools();
        let names: Vec<&str> =
            tools.iter().map(|tool| tool["name"].as_str().unwrap_or_default()).collect();
        assert_eq!(names, ["Glob", "Grep"]);
        assert!(
            tools
                .iter()
                .all(|tool| tool["description"].is_string() && tool["input_schema"].is_object()),
            "every file-search definition carries a description and an input schema"
        );
    }

    #[test]
    fn the_monitor_and_lsp_schemas_parse() {
        let monitor = monitor_schema();
        assert_eq!(monitor["name"].as_str(), Some("Monitor"));
        assert!(monitor["description"].is_string());
        assert!(monitor["input_schema"].is_object());
        let lsp = lsp_schema();
        assert_eq!(lsp["name"].as_str(), Some("LSP"));
        assert!(lsp["description"].is_string());
        assert!(lsp["input_schema"].is_object());
    }

    #[test]
    fn the_schema_override_resource_parses_as_an_object() {
        let raw: Value = serde_json::from_str(include_str!("registry/schemas-overrides.json"))
            .expect("the override resource is JSON");
        assert!(raw.is_object(), "the override resource is a JSON object");
        assert_eq!(Value::Object(schema_overrides()), raw);
    }

    #[test]
    fn parse_object_reads_an_object_and_falls_back_on_malformed_text() {
        let parsed = parse_object(r#"{"Bash":{"description":"override"}}"#);
        assert_eq!(
            parsed.get("Bash").and_then(|value| value.get("description")).and_then(Value::as_str),
            Some("override")
        );
        assert!(parse_object("[]").is_empty());
        assert!(parse_object("not json").is_empty());
    }

    #[test]
    fn the_former_known_unadvertised_names_are_known_through_the_base_registry() {
        for name in [
            "Glob",
            "Grep",
            "LSP",
            "Monitor",
            "ListMcpResourcesTool",
            "ReadMcpResourceTool",
            "ReadMcpResourceDirTool",
        ] {
            assert!(BASE_TOOL_REGISTRY.contains(&name), "{name}");
            assert!(known_registry_tool(name, false), "{name}");
        }
        assert!(!known_registry_tool("NoSuchTool", false));
    }

    /// The reference's base-tool registry names tools this port trimmed too:
    /// a `--tools` narrowing reply lists them as deny rows and a call earns
    /// the disabled-session clause, not the bare no-such-tool line.
    #[test]
    fn the_base_tool_registry_keeps_the_trimmed_reference_tools() {
        for name in [
            "TodoWrite",
            "ScheduleWakeup",
            "Workflow",
            "Artifact",
            "ArtifactComments",
            "ArtifactData",
            "ArtifactCheck",
        ] {
            assert!(BASE_TOOL_REGISTRY.contains(&name), "{name}");
            assert!(base_tool_registry(false).contains(&name), "{name}");
            assert!(known_registry_tool(name, false), "{name}");
        }
        let registry = base_tool_registry(false);
        let position = |name: &str| registry.iter().position(|entry| *entry == name);
        for name in [
            "WebFetch",
            "TodoWrite",
            "ReportFindings",
            "CronList",
            "ScheduleWakeup",
            "RemoteTrigger",
            "TaskList",
            "Artifact",
            "ArtifactComments",
            "ArtifactData",
            "ArtifactCheck",
            "AppifactRepl",
            "Poll",
            "Workflow",
            "CronCreate",
        ] {
            assert!(position(name).is_some(), "{name}");
        }
        assert_eq!(position("TodoWrite"), position("WebFetch").map(|at| at + 1));
        assert_eq!(position("ReportFindings"), position("TodoWrite").map(|at| at + 1));
        assert_eq!(position("ScheduleWakeup"), position("CronList").map(|at| at + 1));
        assert_eq!(position("RemoteTrigger"), position("ScheduleWakeup").map(|at| at + 1));
        assert_eq!(position("Artifact"), position("TaskList").map(|at| at + 1));
        assert_eq!(position("ArtifactComments"), position("Artifact").map(|at| at + 1));
        assert_eq!(position("ArtifactData"), position("ArtifactComments").map(|at| at + 1));
        assert_eq!(position("ArtifactCheck"), position("ArtifactData").map(|at| at + 1));
        assert_eq!(position("AppifactRepl"), position("ArtifactCheck").map(|at| at + 1));
        assert_eq!(position("Workflow"), position("Poll").map(|at| at + 1));
        assert_eq!(position("CronCreate"), position("Workflow").map(|at| at + 1));
    }

    #[test]
    fn a_tools_list_withholds_every_registry_tool_it_does_not_allow() {
        let denies = |entries: &[&str], search_enabled: bool| -> Vec<String> {
            tools_narrowing_denies_with_gate(
                &entries.iter().map(|entry| (*entry).to_owned()).collect::<Vec<String>>(),
                search_enabled,
                false,
                false,
            )
        };
        // No `--tools` at all is the caller's `None`; an explicit empty list
        // withholds the whole registry, which starts Agent, Bash and ends
        // with the file-search pair.
        let empty = denies(&[], false);
        assert_eq!(empty.len(), BASE_TOOL_REGISTRY.len());
        assert_eq!(empty.first().map(String::as_str), Some("Agent"));
        assert_eq!(empty.get(1).map(String::as_str), Some("Bash"));
        assert_eq!(
            empty.iter().rev().take(2).map(String::as_str).collect::<Vec<_>>(),
            ["Grep", "Glob"]
        );
        // Allowed names leave their slot empty and the order intact.
        let read = denies(&["Read"], false);
        assert_eq!(read.len(), BASE_TOOL_REGISTRY.len() - 1);
        assert!(!read.iter().any(|name| name == "Read"));
        assert_eq!(denies(&["Read", "Grep"], false).len(), BASE_TOOL_REGISTRY.len() - 2);
        // An enabled file-search pair sits at its own slot after Agent and
        // Bash: naming it in `--tools` enables it, and so does a CLI allow
        // rule, while a settings allow rule does not (all measured 2.1.280).
        assert_eq!(denies(&["Read", "Grep"], false).get(2).map(String::as_str), Some("Glob"));
        assert_eq!(denies(&["Bash", "Grep"], false).get(1).map(String::as_str), Some("Glob"));
        let allowed_grep = denies(&["Read"], true);
        assert_eq!(
            allowed_grep.get(2..4).map(<[String]>::to_vec),
            Some(vec!["Glob".to_owned(), "Grep".to_owned()])
        );
        assert_eq!(allowed_grep.len(), BASE_TOOL_REGISTRY.len() - 1);
        // Matching is canonical, and a specifier names a rule, not a tool.
        assert!(!denies(&["Task"], false).iter().any(|name| name == "Agent"));
        assert_eq!(denies(&["Bash(git push:*)"], false).len(), BASE_TOOL_REGISTRY.len());
        // `default` advertises everything, so it narrows nothing; beside a
        // real name it is just an unknown entry.
        assert!(denies(&["default"], false).is_empty());
        assert!(denies(&["DEFAULT"], false).is_empty());
        assert_eq!(denies(&["default", "Read"], false).len(), BASE_TOOL_REGISTRY.len() - 1);
    }

    /// The `toolsNarrowing` rows are the reference's `tYn` grammar over the
    /// `--tools` spec: `!Bash` withholds the whole registry, `preset:default`
    /// leaves the file-search pair withheld, naming the pair beside the
    /// preset enables it, a Bash exclusion also withdraws `AppifactRepl`, an
    /// unknown exclusion joins before the pair, and the kill switch suppresses
    /// the exclusion syntax (all measured against 2.1.280).
    #[test]
    fn tools_narrowing_denies_evaluate_the_tools_grammar() {
        let denies = |spec: &str| -> Vec<String> {
            tools_narrowing_denies_with_gate(&[spec.to_owned()], false, false, false)
        };
        let bang = denies("!Bash");
        assert_eq!(bang.len(), BASE_TOOL_REGISTRY.len());
        assert_eq!(bang.first().map(String::as_str), Some("Agent"));
        assert_eq!(bang.get(1).map(String::as_str), Some("Bash"));
        assert_eq!(denies("preset:default"), ["Glob", "Grep"]);
        assert_eq!(denies("preset:default,Read"), ["Glob", "Grep"]);
        assert!(denies("preset:default,Glob").is_empty());
        assert_eq!(denies("preset:default !Bash"), ["Bash", "AppifactRepl", "Glob", "Grep"]);
        assert_eq!(
            denies("preset:default !Bash !Read"),
            ["Bash", "Read", "AppifactRepl", "Glob", "Grep"]
        );
        assert_eq!(denies("preset:default !NoSuchTool"), ["NoSuchTool", "Glob", "Grep"]);
        let unknown = denies("!NoSuchTool");
        assert_eq!(unknown.len(), BASE_TOOL_REGISTRY.len() + 1);
        assert_eq!(
            unknown.iter().rev().take(3).map(String::as_str).collect::<Vec<_>>(),
            ["Grep", "Glob", "NoSuchTool"]
        );
        // An exclusion naming a removed tool earns no row.
        let removed = denies("!AgentOutput");
        assert_eq!(removed.len(), BASE_TOOL_REGISTRY.len());
        assert!(!removed.iter().any(|name| name == "AgentOutput"));
        // The cached kill switch suppresses the exclusion syntax.
        assert_eq!(
            tools_narrowing_denies_with_gate(
                &["preset:default !Bash".to_owned()],
                false,
                true,
                false
            ),
            ["Glob", "Grep"]
        );
    }

    /// `RefreshMcpTools` joins the base-tool registry only under the refresh
    /// switch (`CLAUDE_CODE_ENABLE_REFRESH_MCP_TOOLS`), between
    /// `ReadMcpResourceDirTool` and `WaitForMcpServers`, and its forced-call
    /// clause names it while the switch is on.
    #[test]
    fn refresh_mcp_tools_is_registered_only_under_its_env_switch() {
        let names = |entries: &[&str], refresh: bool| {
            tools_narrowing_denies_with_gate(
                &entries.iter().map(|entry| (*entry).to_owned()).collect::<Vec<String>>(),
                false,
                false,
                refresh,
            )
        };
        assert!(!known_registry_tool("RefreshMcpTools", false));
        assert!(!base_tool_registry(false).contains(&"RefreshMcpTools"));
        let without = names(&["Read"], false);
        assert!(!without.iter().any(|name| name == "RefreshMcpTools"));
        assert!(known_registry_tool("RefreshMcpTools", true));
        let with = names(&["Read"], true);
        let at = with
            .iter()
            .position(|name| name == "RefreshMcpTools")
            .expect("RefreshMcpTools is registered under the switch");
        let wait = with
            .iter()
            .position(|name| name == "WaitForMcpServers")
            .expect("WaitForMcpServers is registered");
        let dir = with
            .iter()
            .position(|name| name == "ReadMcpResourceDirTool")
            .expect("ReadMcpResourceDirTool is registered");
        let search =
            with.iter().position(|name| name == "ToolSearch").expect("ToolSearch is registered");
        assert_eq!((dir + 1, at + 1, search + 1), (at, search, wait));
        let registry = base_tool_registry(true);
        let dir = registry
            .iter()
            .position(|name| *name == "ReadMcpResourceDirTool")
            .expect("ReadMcpResourceDirTool is registered");
        assert_eq!(registry.get(dir + 1), Some(&"RefreshMcpTools"));
        assert_eq!(registry.get(dir + 2), Some(&"ToolSearch"));
        assert_eq!(registry.get(dir + 3), Some(&"WaitForMcpServers"));
        assert!(!known_registry_tool("RefreshMcpTools", false));
    }

    /// The registry-only half of the port's known-tool assertions: a base
    /// registry name or an interactive name is known unadvertised, the three
    /// names the reference refuses bare stay unknown, and ToolSearch is known
    /// through the base-tool registry.
    #[test]
    fn the_registry_knows_the_listed_and_interactive_names() {
        assert!(known_registry_tool("Bash", false), "a disabled tool stays known");
        // Measured 2026-11-22: these three take the bare no-such-tool
        // sentence, while the resource tools keep the disabled one.
        assert!(!known_registry_tool("JavaScript", false));
        assert!(!known_registry_tool("REPL", false));
        assert!(!known_registry_tool("PowerShell", false));
        assert!(known_registry_tool("ReadMcpResourceTool", false));
        // The reference's base-tool registry names all earn the disabled
        // clause (measured 2026-12-16, hp-unavailable-tool-clause-probe).
        assert!(known_registry_tool("memory_list", false));
        assert!(known_registry_tool("SendFeedback", false));
        // ToolSearch is a base-tool registry member, so the registry half
        // knows it (measured on 2.1.280, 2026-12-27).
        assert!(known_registry_tool("ToolSearch", false));
        // The LSP tool is known even when no plugin registers a server, so a
        // call takes the disabled-session sentence (measured 2026-12-04).
        assert!(known_registry_tool("LSP", false));
        // An alias is known through its canonical name.
        assert!(known_registry_tool("Task", false));
        assert!(known_registry_tool("KillShell", false));
        assert!(known_registry_tool("ListPeers", false));
        for name in INTERACTIVE_NAMES {
            assert!(known_registry_tool(name, false), "{name}");
        }
        assert!(!known_registry_tool("NoSuchTool", false));
    }

    /// Monitor and the other code-inserted tools are absent from the profile
    /// JSON arrays, so a coordinator Monitor call must take the coordinator
    /// refusal sentence rather than the disabled-for-this-session one; a base
    /// definition is known there too and an unknown name is not.
    #[test]
    fn code_inserted_tools_are_known_outside_the_coordinator_set() {
        for name in [
            "Monitor",
            "LSP",
            "ToolSearch",
            "Glob",
            "Grep",
            "AskUserQuestion",
            "EnterPlanMode",
            "ExitPlanMode",
        ] {
            assert!(known_outside_coordinator(name), "{name}");
        }
        assert!(known_outside_coordinator("Agent"));
        assert!(known_outside_coordinator("Task"));
        assert!(!known_outside_coordinator("NoSuchTool"));
    }

    /// `--tools` filter resolution: the lone word `default` keeps everything,
    /// `preset:default` expands to the session's default tools (a plain
    /// preset keeps everything and returns `None`), naming the file-search
    /// pair beside it enables the pair, and `!Tool` exclusions drop names
    /// unless the exclusion gate suppresses the syntax.
    #[test]
    fn tools_filter_from_spec_expands_the_preset_and_applies_exclusions() {
        let spec = |entries: &[&str], exclusion_gate: bool| -> Option<Vec<String>> {
            tools_filter_from_spec(
                &entries.iter().map(|entry| (*entry).to_owned()).collect::<Vec<String>>(),
                exclusion_gate,
            )
        };
        assert_eq!(spec(&["default"], false), None);
        assert_eq!(spec(&["DEFAULT"], false), None);
        assert_eq!(spec(&["preset:default"], false), None);
        assert_eq!(spec(&["preset:default", "Write"], false), None);
        let pair = spec(&["preset:default", "Glob"], false).expect("the pair keeps the filter");
        assert_eq!(
            pair.len(),
            PRESET_DEFAULT_TOOLS.len() + 3,
            "the preset's tools, the enabled pair and the kept name"
        );
        assert_eq!(&pair[pair.len() - 3..], ["Glob", "Grep", "Glob"]);
        let without_bash =
            spec(&["preset:default", "!Bash"], false).expect("the exclusion keeps a filter");
        assert_eq!(without_bash.len(), PRESET_DEFAULT_TOOLS.len() - 1);
        assert!(!without_bash.contains(&"Bash".to_owned()));
        // The cached kill switch suppresses the exclusion syntax: the preset
        // keeps everything, so the filter resolves to `None`.
        assert_eq!(spec(&["preset:default", "!Bash"], true), None);
        // A bare spec keeps exactly its named entries; an exclusion drops a
        // name the spec also keeps.
        assert_eq!(
            spec(&["Read", "Write"], false),
            Some(vec!["Read".to_owned(), "Write".to_owned()])
        );
        assert_eq!(spec(&["Read", "!Write"], false), Some(vec!["Read".to_owned()]));
        assert_eq!(spec(&["Read", "!Read"], false), Some(Vec::new()));
        assert_eq!(spec(&["!Bash"], false), Some(Vec::new()));
        assert_eq!(spec(&["!Bash"], true), Some(Vec::new()));
        // A canonicalized exclusion of a preset tool drops it from the filter
        // (`Task` canonicalises to `Agent`).
        let without_task =
            spec(&["preset:default", "!Task"], false).expect("the exclusion keeps a filter");
        assert_eq!(without_task.len(), PRESET_DEFAULT_TOOLS.len() - 1);
        assert!(!without_task.contains(&"Agent".to_owned()));
        // Naming the file-search pair beside the preset enables it, while an
        // exclusion of the other half removes that half.
        let pair_minus_grep = spec(&["preset:default", "Glob", "!Grep"], false)
            .expect("the pair and its exclusion keep the filter");
        assert!(pair_minus_grep.contains(&"Glob".to_owned()));
        assert!(!pair_minus_grep.contains(&"Grep".to_owned()));
        assert_eq!(pair_minus_grep.len(), PRESET_DEFAULT_TOOLS.len() + 2);
        // An exclusion-only spec keeps nothing.
        assert_eq!(spec(&["!Glob"], false), Some(Vec::new()));
        // Beside a real name, the lone-word `default` rule does not apply.
        assert_eq!(spec(&["default", "!Bash"], false), Some(vec!["default".to_owned()]));
    }

    /// `Wp`: commas and spaces split raw tool values outside parentheses;
    /// pieces are trimmed and empties drop.
    #[test]
    fn split_tool_values_splits_on_commas_and_spaces_outside_parentheses() {
        let split = |values: &[&str]| {
            split_tool_values(&values.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(split(&["Read, Write"]), vec!["Read", "Write"]);
        assert_eq!(split(&["Bash(git *) Edit"]), vec!["Bash(git *)", "Edit"]);
        assert_eq!(split(&[""]), Vec::<String>::new());
        assert_eq!(split(&["Read,Write"]), vec!["Read", "Write"]);
        assert_eq!(split(&["Read(a,b)"]), vec!["Read(a,b)"], "a comma inside parentheses stays");
    }
}
