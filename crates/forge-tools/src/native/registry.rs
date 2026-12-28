//! The claude-headless port's built-in tool definitions data: the base
//! definitions array, the description overrides and the Glob/Grep, Monitor
//! and LSP schema resources. The connector keeps which tools are advertised,
//! their order, the schema rewrites and coercions, the permission gate and
//! its ask frames, the hooks, the `ToolContext` and the engine dispatch; this
//! module keeps the exact JSON content those paths read.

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
}
