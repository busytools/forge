//! The registry module's root exports, read from outside the crate.
//!
//! A descendant test inside the crate still compiles if an export narrows to
//! `pub(crate)`, so these import the names through
//! `forge_tools::native::registry` the way a host crate does.

use forge_tools::native::registry::{
    RESTRICTED_REMOVED, SEARCH_FAMILY, base_tools, glob_grep_tools, known_outside_coordinator,
    known_registry_tool, lsp_schema, monitor_schema, schema_overrides, split_tool_values,
    tools_filter_from_spec, tools_narrowing_denies_with_gate,
};

#[test]
fn base_tools_is_reachable() {
    assert!(!base_tools().is_empty());
}

#[test]
fn schema_overrides_is_reachable() {
    assert!(schema_overrides().is_empty(), "schemas-overrides.json is an empty object");
}

#[test]
fn glob_grep_tools_is_reachable() {
    assert_eq!(glob_grep_tools().len(), 2);
}

#[test]
fn monitor_schema_is_reachable() {
    assert_eq!(monitor_schema()["name"].as_str(), Some("Monitor"));
}

#[test]
fn lsp_schema_is_reachable() {
    assert_eq!(lsp_schema()["name"].as_str(), Some("LSP"));
}

#[test]
fn search_family_is_reachable() {
    assert_eq!(SEARCH_FAMILY, ["Glob", "Grep"]);
}

#[test]
fn restricted_removed_is_reachable() {
    assert!(RESTRICTED_REMOVED.contains(&"Bash"));
}

#[test]
fn tools_filter_from_spec_is_reachable() {
    assert_eq!(tools_filter_from_spec(&["Read".to_owned()], false), Some(vec!["Read".to_owned()]));
}

#[test]
fn tools_narrowing_denies_with_gate_is_reachable() {
    assert!(
        tools_narrowing_denies_with_gate(&["default".to_owned()], false, false, false).is_empty()
    );
}

#[test]
fn known_registry_tool_is_reachable() {
    assert!(known_registry_tool("Bash", false));
}

#[test]
fn known_outside_coordinator_is_reachable() {
    assert!(known_outside_coordinator("Monitor"));
}

#[test]
fn split_tool_values_is_reachable() {
    assert_eq!(split_tool_values(&["Read, Write".to_owned()]), vec!["Read", "Write"]);
}
