//! The registry module's root exports, read from outside the crate.
//!
//! A descendant test inside the crate still compiles if an export narrows to
//! `pub(crate)`, so these import the names through
//! `forge_tools::native::registry` the way a host crate does.

use forge_tools::native::registry::{
    BASE_TOOL_REGISTRY, INTERACTIVE_NAMES, KNOWN_UNADVERTISED, PRESET_DEFAULT_TOOLS,
    REMOVED_TOOL_NAMES, RESTRICTED_REMOVED, SEARCH_FAMILY, base_tool_names, base_tool_registry,
    base_tools, glob_grep_tools, known_outside_coordinator, known_registry_tool, lsp_schema,
    monitor_schema, schema_overrides, split_tool_values, tools_filter_from_spec,
    tools_narrowing_denies_with_gate,
};

#[test]
fn the_schema_accessors_return_the_resource_definitions() {
    let tools = base_tools();
    let names: Vec<&str> =
        tools.iter().map(|tool| tool["name"].as_str().unwrap_or_default()).collect();
    assert_eq!(
        names,
        [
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
        ]
        .as_slice()
    );
    let file_search = glob_grep_tools();
    let names: Vec<&str> =
        file_search.iter().map(|tool| tool["name"].as_str().unwrap_or_default()).collect();
    assert_eq!(names, ["Glob", "Grep"].as_slice());
    assert_eq!(monitor_schema()["name"].as_str(), Some("Monitor"));
    assert_eq!(lsp_schema()["name"].as_str(), Some("LSP"));
    assert_eq!(serde_json::Value::Object(schema_overrides()), serde_json::json!({}));
}

#[test]
fn the_name_tables_keep_the_registry_contents() {
    assert_eq!(BASE_TOOL_REGISTRY.len(), 73);
    assert_eq!(&BASE_TOOL_REGISTRY[..2], ["Agent", "Bash"].as_slice());
    let tail: Vec<&str> = BASE_TOOL_REGISTRY.iter().rev().take(2).copied().collect();
    assert_eq!(tail, vec!["Grep", "Glob"]);
    let search = BASE_TOOL_REGISTRY
        .iter()
        .position(|name| *name == "ToolSearch")
        .expect("ToolSearch is a registry row");
    assert_eq!(BASE_TOOL_REGISTRY[search - 1], "ReadMcpResourceDirTool");
    assert_eq!(BASE_TOOL_REGISTRY[search + 1], "WaitForMcpServers");
    for name in [
        "TodoWrite",
        "ScheduleWakeup",
        "Workflow",
        "Artifact",
        "ArtifactComments",
        "ArtifactData",
        "ArtifactCheck",
    ] {
        assert!(BASE_TOOL_REGISTRY.contains(&name), "trimmed reference row {name}");
    }
    assert_eq!(INTERACTIVE_NAMES, ["AskUserQuestion", "EnterPlanMode", "ExitPlanMode"].as_slice());
    assert_eq!(SEARCH_FAMILY, ["Glob", "Grep"].as_slice());
    assert_eq!(RESTRICTED_REMOVED, ["Bash", "REPL", "JavaScript", "WebFetch"].as_slice());
    assert!(REMOVED_TOOL_NAMES.contains(&"AgentOutput"));
    assert!(PRESET_DEFAULT_TOOLS.contains(&"RefreshMcpTools"));
    assert!(PRESET_DEFAULT_TOOLS.contains(&"ToolSearch"));
    assert!(!PRESET_DEFAULT_TOOLS.contains(&"Glob"));
    assert!(KNOWN_UNADVERTISED.contains(&"Monitor"));
}

#[test]
fn base_tool_registry_adds_refresh_after_the_resource_dir_tool() {
    let without = base_tool_registry(false);
    assert_eq!(without, BASE_TOOL_REGISTRY.to_vec());
    assert!(!without.contains(&"RefreshMcpTools"));
    let with = base_tool_registry(true);
    assert_eq!(with.len(), BASE_TOOL_REGISTRY.len() + 1);
    let dir = with
        .iter()
        .position(|name| *name == "ReadMcpResourceDirTool")
        .expect("ReadMcpResourceDirTool is in the registry");
    let at = with
        .iter()
        .position(|name| *name == "RefreshMcpTools")
        .expect("RefreshMcpTools is inserted under the switch");
    let wait = with
        .iter()
        .position(|name| *name == "WaitForMcpServers")
        .expect("WaitForMcpServers is in the registry");
    let search =
        with.iter().position(|name| *name == "ToolSearch").expect("ToolSearch is in the registry");
    assert_eq!((dir + 1, at + 1, search + 1), (at, search, wait));
}

#[test]
fn base_tool_names_places_the_file_search_pair_after_bash() {
    let absent = base_tool_names(false, false);
    assert!(!absent.contains(&"Glob"));
    assert!(!absent.contains(&"Grep"));
    assert_eq!(absent.get(1), Some(&"Bash"));
    assert_eq!(absent.get(2), Some(&"ExitPlanMode"));
    let enabled = base_tool_names(false, true);
    assert_eq!(enabled.get(1), Some(&"Bash"));
    assert_eq!(&enabled[2..4], ["Glob", "Grep"].as_slice());
    assert_eq!(enabled.len(), absent.len() + 2);
}

#[test]
fn tools_filter_from_spec_expands_preset_and_applies_exclusions() {
    let spec = |entries: &[&str], exclusion_gate: bool| -> Option<Vec<String>> {
        tools_filter_from_spec(
            &entries.iter().map(|entry| (*entry).to_owned()).collect::<Vec<_>>(),
            exclusion_gate,
        )
    };
    assert_eq!(spec(&["default"], false), None);
    assert_eq!(spec(&["DEFAULT"], false), None);
    assert_eq!(spec(&["preset:default"], false), None);
    let without_bash = spec(&["preset:default", "!Bash"], false).expect("the exclusion filters");
    assert_eq!(without_bash.len(), PRESET_DEFAULT_TOOLS.len() - 1);
    assert!(!without_bash.contains(&"Bash".to_owned()));
    assert_eq!(spec(&["preset:default", "!Bash"], true), None);
    let pair = spec(&["preset:default", "Glob"], false).expect("the pair keeps the filter");
    assert!(pair.contains(&"Glob".to_owned()));
    assert!(pair.contains(&"Grep".to_owned()));
    assert_eq!(spec(&["Read", "!Write"], false), Some(vec!["Read".to_owned()]));
    assert_eq!(spec(&["Read", "Write"], false), Some(vec!["Read".to_owned(), "Write".to_owned()]));
}

#[test]
fn tools_narrowing_denies_with_gate_lists_registry_order_rows() {
    let denies = |spec: &str, search: bool, gate: bool, refresh: bool| -> Vec<String> {
        tools_narrowing_denies_with_gate(&[spec.to_owned()], search, gate, refresh)
    };
    let empty = denies("", false, false, false);
    assert_eq!(empty.len(), BASE_TOOL_REGISTRY.len());
    assert_eq!(empty.first().map(String::as_str), Some("Agent"));
    assert_eq!(empty.get(1).map(String::as_str), Some("Bash"));
    assert_eq!(&empty[empty.len() - 2..], ["Glob", "Grep"].as_slice());
    assert!(denies("default", false, false, false).is_empty());
    assert_eq!(
        denies("preset:default", false, false, false),
        vec!["Glob".to_owned(), "Grep".to_owned()]
    );
    assert_eq!(
        denies("preset:default !Bash", false, false, false),
        vec!["Bash".to_owned(), "AppifactRepl".to_owned(), "Glob".to_owned(), "Grep".to_owned(),]
    );
    assert_eq!(
        denies("preset:default !Bash", false, true, false),
        vec!["Glob".to_owned(), "Grep".to_owned()]
    );
    let without_refresh = denies("Read", false, false, false);
    assert_eq!(without_refresh.len(), BASE_TOOL_REGISTRY.len() - 1);
    assert!(!without_refresh.iter().any(|name| name == "RefreshMcpTools"));
    let refresh = denies("Read", false, false, true);
    assert_eq!(refresh.len(), BASE_TOOL_REGISTRY.len());
    let at = refresh
        .iter()
        .position(|name| name == "RefreshMcpTools")
        .expect("RefreshMcpTools is withheld under the refresh switch");
    assert_eq!(refresh.get(at - 1).map(String::as_str), Some("ReadMcpResourceDirTool"));
    assert_eq!(refresh.get(at + 1).map(String::as_str), Some("ToolSearch"));
    assert_eq!(refresh.get(at + 2).map(String::as_str), Some("WaitForMcpServers"));
    assert_eq!(
        denies("Read", true, false, false).get(2..4),
        Some(["Glob".to_owned(), "Grep".to_owned()].as_slice())
    );
}

#[test]
fn known_registry_tool_and_known_outside_coordinator_cover_the_tables() {
    assert!(known_registry_tool("Read", false));
    assert!(known_registry_tool("Task", false), "an alias canonicalises to Agent");
    assert!(known_registry_tool("memory_list", false), "a trimmed reference row");
    assert!(known_registry_tool("AskUserQuestion", false), "an interactive tool");
    assert!(!known_registry_tool("RefreshMcpTools", false));
    assert!(known_registry_tool("RefreshMcpTools", true));
    assert!(known_registry_tool("Monitor", false), "a known unadvertised built-in");
    assert!(!known_registry_tool("JavaScript", false));
    assert!(known_registry_tool("ToolSearch", false), "a base-tool registry member");
    assert!(!known_registry_tool("NoSuchTool", false));

    for name in ["Monitor", "LSP", "ToolSearch", "Glob", "Grep", "AskUserQuestion", "Task"] {
        assert!(known_outside_coordinator(name), "{name}");
    }
    assert!(!known_outside_coordinator("NoSuchTool"));
}

#[test]
fn split_tool_values_splits_the_raw_values() {
    let split = |values: &[&str]| -> Vec<String> {
        split_tool_values(&values.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>())
    };
    assert_eq!(split(&["Read, Write"]), vec!["Read".to_owned(), "Write".to_owned()]);
    assert_eq!(split(&["Bash(git *) Edit"]), vec!["Bash(git *)".to_owned(), "Edit".to_owned()]);
    assert_eq!(split(&["Read(a,b)"]), vec!["Read(a,b)".to_owned()]);
    assert_eq!(split(&[""]), Vec::<String>::new());
}
