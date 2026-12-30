//! Ported unit tests for `config.rs`: status rows, config loading, the
//! server policy, config normalization and equality, prompt commands, wire
//! names, connect budgets, failure classification, timeouts and deadlines.

use std::collections::BTreeMap;
use std::path::Path;

use forge_primitives::public_types::McpServerConnectionStatus;
use serde_json::{Value, json};

use crate::call::{
    days_from_civil, mcp_call_connect_deadline, parse_expires_at_ms, tool_call_timeout_ms,
    tool_idle_timeout_sentence, tool_idle_window_ms, tool_timeout_sentence,
};
use crate::config::{
    ConnectBudget, MCP_TIMEOUT_SENTENCE, McpHost, McpPolicy, ProjectMcpFilters,
    REMOTE_CONNECT_RETRY_BACKOFFS_MS, apply_endpoint_not_found, canonical_mcp_config,
    canonical_url_query, config_always_load, config_timeout_ms, configured_config,
    configured_known_entry, connect_budget, connect_budget_from, connect_failure_error_code,
    connect_timeout_error_code, connect_wait_budget, endpoint_not_found_sentence, env_int,
    env_tri_bool, expand_config_entry, hidden_from_model, json_values_equal, load,
    local_connection_batch_size, mcp_configs_equal, modern_listen_timeout,
    normalize_mcp_config_for_equality, parsed_loaded_config, parsed_oauth, parsed_remote_tools,
    parsed_tool_permissions, pool_each, positive_safe_int, project_config_paths, prompt_commands,
    raw_config_type, remote_connection_batch_size, retryable_remote_connect_failure,
    sanitized_server_name, schema_rejection, sentence_error_code, sorted_json_keys, status_rows,
    status_rows_typed, string_record_value, strip_reference_provenance, tool_ui_meta, transport,
    valid_ui_meta,
};
use crate::tools::wire_name;
use crate::transport::{ConnectionStatus, ServerSpec, Transport};

use super::{TempDir, TestHost, test_server};

fn remote(url: &str) -> Value {
    json!({"type": "http", "url": url})
}

fn policy(settings: Value) -> McpPolicy {
    let test = TestHost::new().settings_value(settings);
    McpPolicy::from_settings(&test.host(), Path::new("/"))
}

fn policy_blocks(settings: Value, name: &str, config: &Value) -> bool {
    policy(settings).blocks(name, config)
}

fn empty_filters() -> ProjectMcpFilters {
    ProjectMcpFilters { user_source_enabled: true, source_enabled: true, disabled: Vec::new() }
}

// ---------------------------------------------------------------------------
// Status rows
// ---------------------------------------------------------------------------

#[test]
fn a_settings_disabled_server_reports_disabled() {
    let temp = TempDir::new("status-disabled");
    let cwd = temp.join("project");
    temp.write(
        "project/.mcp.json",
        json!({"mcpServers": {
            "beta": {"type": "http", "url": "http://127.0.0.1:1/mcp"},
            "alpha": {"command": "true"},
        }})
        .to_string(),
    );
    let test = TestHost::new().disabled(vec!["beta".to_owned()]);
    let host = test.host();
    let rows = status_rows_typed(&host, &cwd, &empty_filters());
    let status = |name: &str| rows.iter().find(|row| row.name == name).map(|row| row.status);
    assert_eq!(status("beta"), Some(McpServerConnectionStatus::Disabled));
    assert_eq!(status("alpha"), Some(McpServerConnectionStatus::Pending));
    assert_eq!(
        rows.iter().map(|row| row.name.clone()).collect::<Vec<_>>(),
        vec!["alpha", "beta"],
        "the rows are sorted by name"
    );
}

#[test]
fn connection_statuses_keep_their_wire_spellings_on_the_status_surfaces() {
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    let cases = [
        ("pending-row", ConnectionStatus::Pending, "pending"),
        ("connected-row", ConnectionStatus::Connected, "connected"),
        ("failed-row", ConnectionStatus::Failed, "failed"),
        ("needs-auth-row", ConnectionStatus::NeedsAuth, "needs-auth"),
        ("disabled-row", ConnectionStatus::Disabled, "disabled"),
    ];
    {
        let mut servers = host.write_servers();
        for (name, status, _) in cases {
            servers.push(test_server(name, "user", status, Vec::new()));
        }
    }
    let rows = host.status_rows_live();
    let init = host.init_servers();
    for (name, status, wire) in cases {
        assert_eq!(host.status_of(name), Some(wire), "{name}");
        let row =
            rows.iter().find(|row| row["name"] == json!(name)).expect("the status row is present");
        assert_eq!(row["status"], json!(wire), "{name}");
        let init_row =
            init.iter().find(|row| row["name"] == json!(name)).expect("the init row is present");
        assert_eq!(init_row["status"], json!(wire), "{name}");
        assert_eq!(status.as_str(), wire, "{name}");
        assert_eq!(wire.parse::<ConnectionStatus>(), Ok(status), "{name}");
    }
    assert!("unknown".parse::<ConnectionStatus>().is_err());
}

#[test]
fn a_rejected_project_server_has_no_status_row() {
    let temp = TempDir::new("status-rejected");
    let cwd = temp.join("project");
    temp.write(
        "project/.mcp.json",
        json!({"mcpServers": {
            "bad": {"type": "http", "url": "http://127.0.0.1:1/mcp"},
            "bad.server": {"type": "http", "url": "http://127.0.0.1:1/mcp"},
            "keep": {"command": "true"},
        }})
        .to_string(),
    );
    let filters = ProjectMcpFilters {
        source_enabled: true,
        user_source_enabled: true,
        disabled: vec!["bad".to_owned(), "bad_server".to_owned()],
    };
    let test = TestHost::new();
    let rows = status_rows(&test.host(), &cwd, &filters);
    let names: Vec<&str> = rows.iter().filter_map(|row| row["name"].as_str()).collect();
    assert_eq!(names, vec!["keep"], "only the accepted server is listed: {rows:?}");
}

#[test]
fn project_mcp_filters_read_host_sources_and_settings() {
    let test = TestHost::new()
        .user_source(false)
        .project_source(true)
        .settings_value(json!({"disabledMcpjsonServers": ["bad", 7, "other"]}));
    let host = test.host();
    let view = host
        .settings()
        .load_settings(Path::new("/"), None, None)
        .expect("the test host loads settings");
    let filters = ProjectMcpFilters::from_settings(&host, view.as_ref());
    assert!(!filters.user_source_enabled);
    assert!(filters.source_enabled);
    assert_eq!(filters.disabled, vec!["bad".to_owned(), "other".to_owned()]);

    let test = TestHost::new().user_source(true).project_source(false);
    let host = test.host();
    let view = host.settings().load_settings(Path::new("/"), None, None).expect("settings");
    let filters = ProjectMcpFilters::from_settings(&host, view.as_ref());
    assert!(filters.user_source_enabled);
    assert!(!filters.source_enabled);
    assert!(filters.disabled.is_empty());
}

#[test]
fn no_status_rows_when_the_project_source_is_disabled() {
    let temp = TempDir::new("status-nosource");
    let cwd = temp.join("project");
    temp.write(
        "project/.mcp.json",
        json!({"mcpServers": {"probe": {"command": "true"}}}).to_string(),
    );
    let filters = ProjectMcpFilters {
        source_enabled: false,
        user_source_enabled: true,
        disabled: Vec::new(),
    };
    let test = TestHost::new();
    assert!(status_rows(&test.host(), &cwd, &filters).is_empty());

    let gated = TestHost::new().project_source(false);
    let view = gated.host().settings().load_settings(Path::new("/"), None, None).expect("settings");
    let filters = ProjectMcpFilters::from_settings(&gated.host(), view.as_ref());
    assert!(status_rows(&gated.host(), &cwd, &filters).is_empty());
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

#[test]
fn load_applies_the_user_source_gate() {
    let temp = TempDir::new("load-usergate");
    let config = temp.join("config");
    let cwd = temp.join("project");
    std::fs::create_dir_all(&config).expect("config dir");
    std::fs::create_dir_all(&cwd).expect("cwd");
    std::fs::write(
        config.join(".claude.json"),
        json!({"mcpServers": {"user": {"type": "http", "url": "http://127.0.0.1:1/mcp"}}})
            .to_string(),
    )
    .expect("user config");
    temp.write(
        "project/.mcp.json",
        json!({"mcpServers": {"proj": {"command": "true"}}}).to_string(),
    );
    let test = TestHost::new();
    let host = test.host();
    let gated = ProjectMcpFilters {
        user_source_enabled: false,
        source_enabled: true,
        disabled: Vec::new(),
    };
    let mut names: Vec<String> = load(&host, &cwd, &cwd, Some(&config), &[], false, &gated)
        .expect("load")
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    names.sort();
    assert_eq!(names, vec!["proj".to_owned()], "the user-scope server is not read when disabled");
    let mut names: Vec<String> =
        load(&host, &cwd, &cwd, Some(&config), &[], false, &empty_filters())
            .expect("load")
            .into_iter()
            .map(|spec| spec.name)
            .collect();
    names.sort();
    assert_eq!(names, vec!["proj".to_owned(), "user".to_owned()]);
}

#[test]
fn load_applies_the_project_gates() {
    let temp = TempDir::new("load-gates");
    let cwd = temp.join("project");
    temp.write(
        "project/.mcp.json",
        json!({"mcpServers": {
            "bad": {"type": "http", "url": "http://127.0.0.1:1/mcp"},
            "keep": {"command": "true"},
        }})
        .to_string(),
    );
    let test = TestHost::new();
    let host = test.host();
    let rejected = ProjectMcpFilters {
        source_enabled: true,
        user_source_enabled: true,
        disabled: vec!["bad".to_owned()],
    };
    let specs = load(&host, &cwd, &cwd, None, &[], false, &rejected).expect("load");
    let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(names, vec!["keep"], "the rejected server is never loaded");
    let gated = ProjectMcpFilters {
        source_enabled: false,
        user_source_enabled: true,
        disabled: Vec::new(),
    };
    assert!(load(&host, &cwd, &cwd, None, &[], false, &gated).expect("load").is_empty());
}

#[test]
fn load_skips_project_servers_until_the_project_is_approved() {
    let temp = TempDir::new("load-project-approval");
    let cwd = temp.path().join("project");
    let config_dir = temp.path().join("config");
    let project_text = json!({"mcpServers": {"proj": {"command": "/bin/cat"}}}).to_string();
    let user_text = json!({"mcpServers": {"user": {"command": "/bin/cat"}}}).to_string();
    let test = TestHost::new()
        .project_approved(false)
        .config_text(&cwd.join(".mcp.json"), &project_text)
        .config_text(&config_dir.join(".claude.json"), &user_text);
    let host = test.host();
    let filters = empty_filters();
    let names = |host: &crate::host::Host| -> Vec<String> {
        let mut names: Vec<String> =
            load(host, &cwd, &cwd, Some(&config_dir), &[], false, &filters)
                .expect("load")
                .into_iter()
                .map(|spec| spec.name)
                .collect();
        names.sort();
        names
    };
    assert_eq!(
        names(&host),
        vec!["user".to_owned()],
        "an unapproved project server is not loaded while the user server still is"
    );
    test.project_approved(true);
    assert_eq!(
        names(&host),
        vec!["proj".to_owned(), "user".to_owned()],
        "an approved project loads its `.mcp.json` server"
    );
}

#[test]
fn project_config_walks_ancestors_and_merges_deeper_in_place() {
    let temp = TempDir::new("load-ancestors");
    let repo = temp.join("repo");
    let deep = repo.join("a").join("b");
    std::fs::create_dir_all(&deep).expect("deep cwd");
    temp.write(
        ".mcp.json",
        json!({"mcpServers": {
            "parent-srv": {"type": "http", "url": "http://127.0.0.1:1/parent"},
            "both": {"type": "http", "url": "http://127.0.0.1:1/both-parent"},
        }})
        .to_string(),
    );
    temp.write(
        "repo/.mcp.json",
        json!({"mcpServers": {
            "main-srv": {"type": "http", "url": "http://127.0.0.1:1/main"},
            "both": {"type": "http", "url": "http://127.0.0.1:1/both-main"},
        }})
        .to_string(),
    );
    temp.write(
        "repo/a/b/.mcp.json",
        json!({"mcpServers": {
            "deep-srv": {"type": "http", "url": "http://127.0.0.1:1/deep"},
            "both": {"type": "http", "url": "http://127.0.0.1:1/both-deep"},
        }})
        .to_string(),
    );
    let filters = empty_filters();
    let test = TestHost::new();
    let host = test.host();
    let specs = load(&host, &deep, &deep, None, &[], false, &filters).expect("load");
    let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["parent-srv", "both", "main-srv", "deep-srv"],
        "root-most first, a replaced name keeps its first-seen position"
    );
    let url_of = |name: &str| {
        specs.iter().find(|spec| spec.name == name).map(|spec| match &spec.transport {
            Transport::Http { url, .. } => url.clone(),
            other => format!("{other:?}"),
        })
    };
    assert_eq!(url_of("both").as_deref(), Some("http://127.0.0.1:1/both-deep"));
    let rows = status_rows(&host, &deep, &filters);
    let row_names: Vec<&str> = rows.iter().filter_map(|row| row["name"].as_str()).collect();
    assert_eq!(row_names, vec!["both", "deep-srv", "main-srv", "parent-srv"]);
    let both_row = rows.iter().find(|row| row["name"] == json!("both")).expect("both row");
    assert_eq!(both_row["config"]["url"], json!("http://127.0.0.1:1/both-deep"));
}

#[test]
fn a_malformed_nearer_project_config_does_not_block_farther_files() {
    let temp = TempDir::new("load-malformed");
    let repo = temp.join("repo");
    let near = repo.join("a");
    std::fs::create_dir_all(&near).expect("near cwd");
    temp.write(
        "repo/.mcp.json",
        json!({"mcpServers": {"main-srv": {"type": "http", "url": "http://127.0.0.1:1/main"}}})
            .to_string(),
    );
    std::fs::write(near.join(".mcp.json"), "{not json").expect("near config");
    let filters = empty_filters();
    let test = TestHost::new();
    let host = test.host();
    let specs = load(&host, &near, &near, None, &[], false, &filters).expect("load");
    let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(names, vec!["main-srv"], "a malformed nearer file is skipped");
    let rows = status_rows(&host, &near, &filters);
    let row_names: Vec<&str> = rows.iter().filter_map(|row| row["name"].as_str()).collect();
    assert_eq!(row_names, vec!["main-srv"]);
}

#[test]
fn load_reads_project_config_from_the_project_base_not_cwd() {
    let temp = TempDir::new("load-base");
    let repo = temp.join("repo");
    let wt = repo.join(".claude").join("worktrees").join("x");
    std::fs::create_dir_all(&wt).expect("worktree cwd");
    temp.write(
        "repo/.mcp.json",
        json!({"mcpServers": {"from-main": {"type": "http", "url": "http://127.0.0.1:1/from-main"}}})
            .to_string(),
    );
    temp.write(
        "repo/.claude/worktrees/x/.mcp.json",
        json!({"mcpServers": {"from-wt": {"type": "http", "url": "http://127.0.0.1:1/from-wt"}}})
            .to_string(),
    );
    let filters = empty_filters();
    let test = TestHost::new();
    let host = test.host();
    let from_main: Vec<String> = load(&host, &wt, &repo, None, &[], false, &filters)
        .expect("load")
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(from_main, vec!["from-main".to_owned()]);
    let from_cwd: Vec<String> = load(&host, &wt, &wt, None, &[], false, &filters)
        .expect("load")
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    assert!(from_cwd.contains(&"from-wt".to_owned()));
}

#[test]
fn a_schema_invalid_deeper_entry_does_not_erase_a_valid_ancestor_server() {
    let temp = TempDir::new("load-invalid-merge");
    let repo = temp.join("repo");
    let deep = repo.join("a");
    std::fs::create_dir_all(&deep).expect("deep cwd");
    temp.write(
        "repo/.mcp.json",
        json!({"mcpServers": {
            "shared": {"type": "http", "url": "http://127.0.0.1:1/ancestor"},
            "ancestor-only": {"type": "http", "url": "http://127.0.0.1:1/ancestor-only"},
        }})
        .to_string(),
    );
    temp.write(
        "repo/a/.mcp.json",
        json!({"mcpServers": {
            "shared": {"type": "stdio"},
            "deep-only": {"type": "http", "url": "http://127.0.0.1:1/deep-only"},
        }})
        .to_string(),
    );
    let filters = empty_filters();
    let test = TestHost::new();
    let host = test.host();
    let specs = load(&host, &deep, &deep, None, &[], false, &filters).expect("load");
    let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(names, vec!["shared", "ancestor-only", "deep-only"]);
    let shared_url =
        specs.iter().find(|spec| spec.name == "shared").map(|spec| match &spec.transport {
            Transport::Http { url, .. } => url.clone(),
            other => format!("{other:?}"),
        });
    assert_eq!(shared_url.as_deref(), Some("http://127.0.0.1:1/ancestor"));
    let rows = status_rows(&host, &deep, &filters);
    let row_names: Vec<&str> = rows.iter().filter_map(|row| row["name"].as_str()).collect();
    assert_eq!(row_names, vec!["ancestor-only", "deep-only", "shared"]);
    let shared_row = rows.iter().find(|row| row["name"] == json!("shared")).expect("shared row");
    assert_eq!(shared_row["config"]["url"], json!("http://127.0.0.1:1/ancestor"));
    assert!(
        project_config_paths(&host, Path::new("/")).is_empty(),
        "the filesystem root itself has no .mcp.json to read"
    );
}

#[test]
fn project_config_paths_use_the_configured_project_config_root() {
    let temp = TempDir::new("config-root");
    let base = temp.join("base");
    let root = temp.join("root").join("sub");
    std::fs::create_dir_all(&base).expect("base");
    std::fs::create_dir_all(&root).expect("root");
    let test = TestHost::new().project_config_root(&root);
    let host = test.host();
    let paths = project_config_paths(&host, &base);
    assert!(paths.contains(&root.join(".mcp.json")));
    assert!(!paths.contains(&base.join(".mcp.json")));
}

// ---------------------------------------------------------------------------
// UI meta and config projections
// ---------------------------------------------------------------------------

#[test]
fn the_status_row_reports_only_the_ui_meta_members() {
    let tool = json!({
        "_meta": {
            "ui": {"resourceUri": "ui://res", "visibility": ["model", "app"], "extra": "e"},
            "ui/resourceUri": "ui://flat",
            "other": "withheld",
        }
    });
    assert_eq!(
        tool_ui_meta(&tool),
        Some(json!({
            "ui": {"resourceUri": "ui://res", "visibility": ["model", "app"], "extra": "e"},
            "ui/resourceUri": "ui://flat",
        }))
    );
    assert_eq!(tool_ui_meta(&json!({"_meta": {"ui/resourceUri": "ui/flat"}})), None);
    assert_eq!(tool_ui_meta(&json!({"_meta": {"ui": {"resourceUri": "x"}}})), None);
    assert_eq!(tool_ui_meta(&json!({"name": "t"})), None);
}

#[test]
fn tool_ui_meta_validates_and_bounds_its_members() {
    assert_eq!(
        tool_ui_meta(&json!({"_meta": {"ui": {"visibility": ["app"]}}})),
        Some(json!({"ui": {"visibility": ["app"]}}))
    );
    assert_eq!(
        tool_ui_meta(&json!({"_meta": {"ui": {"visibility": []}}})),
        Some(json!({"ui": {"visibility": []}}))
    );
    assert_eq!(tool_ui_meta(&json!({"_meta": {"ui": {}}})), Some(json!({"ui": {}})));
    assert_eq!(
        tool_ui_meta(
            &json!({"_meta": {"ui": {"resourceUri": "ui://probe/res", "visibility": ["other"]}}})
        ),
        None
    );
    assert_eq!(
        tool_ui_meta(
            &json!({"_meta": {"ui": {"resourceUri": "ui://probe/res", "visibility": null}}})
        ),
        None
    );
    assert_eq!(
        tool_ui_meta(&json!({"_meta": {"ui": {"resourceUri": "http://x", "visibility": ["app"]}}})),
        None
    );
    assert_eq!(tool_ui_meta(&json!({"_meta": {"ui": "x"}})), None);
    assert_eq!(tool_ui_meta(&json!({"_meta": {"ui": []}})), None);
    assert_eq!(
        tool_ui_meta(
            &json!({"_meta": {"ui": {"resourceUri": "ui://probe/res", "extra": "y".repeat(5000)}}})
        ),
        None
    );
    let oversize_flat = format!("ui://{}", "a".repeat(4100));
    assert_eq!(tool_ui_meta(&json!({"_meta": {"ui/resourceUri": oversize_flat}})), None);
    let bounded_flat = format!("ui://{}", "a".repeat(4091));
    assert_eq!(
        tool_ui_meta(&json!({"_meta": {"ui/resourceUri": bounded_flat}})),
        Some(json!({"ui/resourceUri": bounded_flat}))
    );
    assert_eq!(
        tool_ui_meta(&json!({"_meta": {"ui": {"resourceUri": "ui://res", "extra": 1}}})),
        Some(json!({"ui": {"resourceUri": "ui://res", "extra": 1}}))
    );
    assert_eq!(tool_ui_meta(&json!({"_meta": {"anthropic/other": "zorg"}})), None);
    assert_eq!(
        tool_ui_meta(&json!({"_meta": {
            "ui": {"visibility": ["model"]},
            "ui/resourceUri": "ui://both",
        }})),
        Some(json!({"ui": {"visibility": ["model"]}, "ui/resourceUri": "ui://both"}))
    );
    assert!(valid_ui_meta(&json!({})));
    assert!(!valid_ui_meta(&json!([])));
}

#[test]
fn hidden_from_model_hides_non_model_ui() {
    assert!(!hidden_from_model(None));
    assert!(!hidden_from_model(Some(&json!({}))));
    assert!(!hidden_from_model(Some(&json!(null))));
    assert!(!hidden_from_model(Some(&json!({"ui": null}))));
    assert!(!hidden_from_model(Some(&json!({"ui": {}}))));
    assert!(!hidden_from_model(Some(&json!({"ui": {"visibility": ["model"]}}))));
    assert!(!hidden_from_model(Some(&json!({"ui": {"visibility": null}}))));
    assert!(hidden_from_model(Some(&json!({"ui": "x"}))));
    assert!(hidden_from_model(Some(&json!({"ui": {"visibility": ["app"]}}))));
    assert!(hidden_from_model(Some(&json!({"ui": {"visibility": "model"}}))));
}

#[test]
fn server_entries_parse_into_transports() {
    assert_eq!(
        transport(&json!({"command": "npx", "args": ["-y", "server"], "env": {"A": "b"}})),
        Some(Ok(Transport::Stdio {
            command: "npx".to_owned(),
            args: vec!["-y".to_owned(), "server".to_owned()],
            env: BTreeMap::from([("A".to_owned(), "b".to_owned())]),
        }))
    );
    assert_eq!(
        transport(
            &json!({"type": "sse", "url": "https://x/sse", "headers": {"Authorization": "Bearer t"}})
        ),
        Some(Ok(Transport::Sse {
            url: "https://x/sse".to_owned(),
            headers: BTreeMap::from([("Authorization".to_owned(), "Bearer t".to_owned())]),
            headers_helper: None,
        }))
    );
    assert_eq!(transport(&json!({"url": "https://x/sse"})), None);
    assert_eq!(
        transport(&json!({"type": "http", "url": "https://x/mcp"})),
        Some(Ok(Transport::Http {
            url: "https://x/mcp".to_owned(),
            headers: BTreeMap::new(),
            headers_helper: None,
        }))
    );
    assert_eq!(
        transport(&json!({"type": "http"})),
        Some(Err(crate::config::UNPARSEABLE_URL.to_owned()))
    );
    assert_eq!(
        transport(&json!({"type": "stdio"})),
        Some(Err(crate::config::SPREAD_SENTENCE.to_owned()))
    );
    assert_eq!(
        transport(&json!({"type": "bogus", "url": "https://x"})),
        Some(Err(crate::config::REDACTION_FAILED.to_owned()))
    );
    assert_eq!(raw_config_type(&json!({"type": "http"})).as_deref(), Some("http"));
    assert_eq!(config_timeout_ms(&json!({"timeout": 2500})), Some(2500.0));
    assert!(config_always_load(&json!({"alwaysLoad": true})));
    assert!(!config_always_load(&json!({"alwaysLoad": 1})));
}

#[test]
fn a_plugin_servers_tool_resolves_by_its_wire_name() {
    let test = TestHost::new();
    let host = McpHost::with_tools_for_test(
        test.host(),
        "plugin:mcp-plugin:plug",
        vec![json!({"name": "plugin_tool"})],
    );
    {
        let mut servers = host.write_servers();
        servers[0].source = "plugin";
    }
    assert!(host.has_tool("mcp__plugin_mcp-plugin_plug__plugin_tool"));
    assert_eq!(host.status_of("plugin_mcp-plugin_plug"), Some("connected"));
    assert_eq!(
        host.registered_name("plugin_mcp-plugin_plug").as_deref(),
        Some("plugin:mcp-plugin:plug")
    );
}

#[test]
fn wire_tool_names_normalize_every_unsafe_character() {
    assert_eq!(wire_name("dot.tool"), "dot_tool");
    assert_eq!(wire_name("slash/tool"), "slash_tool");
    assert_eq!(wire_name("plugin:mcp-plugin:plug"), "plugin_mcp-plugin_plug");
    assert_eq!(wire_name("a b"), "a_b");
    assert_eq!(sanitized_server_name("bad.server"), "bad_server");
    let test = TestHost::new();
    let host =
        McpHost::with_tools_for_test(test.host(), "plugin:p:s", vec![json!({"name": "dot.tool"})]);
    assert!(host.has_tool("mcp__plugin_p_s__dot_tool"));
    assert_eq!(
        host.registered_tool("plugin_p_s", "dot_tool"),
        Some(("plugin:p:s".to_owned(), "dot.tool".to_owned()))
    );
    assert_eq!(host.tool_schemas()[0]["name"].as_str(), Some("mcp__plugin_p_s__dot_tool"));
}

// ---------------------------------------------------------------------------
// Schema and schema-parsed config helpers
// ---------------------------------------------------------------------------

#[test]
fn the_entry_schema_skips_exactly_the_measured_shapes() {
    let cases: Vec<(Value, Option<&str>)> = vec![
        (json!({"command": "/bin/cat"}), None),
        (json!({"command": "/bin/cat", "args": ["-u"]}), None),
        (json!({"type": "stdio", "command": "/bin/cat"}), None),
        (json!({"type": "stdio"}), Some("command: Invalid input")),
        (
            json!({"type": "stdio", "command": "/bin/cat", "args": [1]}),
            Some("args.0: Invalid input"),
        ),
        (
            json!({"command": "/bin/cat", "env": {"A": "1"}, "timeout": 2.0, "alwaysLoad": true}),
            None,
        ),
        (json!({"command": "/bin/cat", "url": 5}), None),
        (json!({"command": "/bin/cat", "cwd": 5, "headersHelper": 5}), None),
        (json!({"type": "http", "url": "http://x", "args": 5}), None),
        (json!({"command": 42}), Some("command: Invalid input")),
        (json!({}), Some("command: Invalid input")),
        (json!({"command": ""}), Some("command: Command cannot be empty")),
        (json!({"url": "http://x"}), Some("url without type")),
        (json!({"command": "/bin/cat", "args": 5}), Some("args: Invalid input")),
        (json!({"command": "/bin/cat", "args": [1]}), Some("args.0: Invalid input")),
        (json!({"command": "/bin/cat", "args": [["x"]]}), Some("args.0: Invalid input")),
        (json!({"command": "/bin/cat", "env": {"A": 1}}), Some("env.A: Invalid input")),
        (json!({"command": "/bin/cat", "env": null}), Some("env: Invalid input")),
        (json!({"command": "/bin/cat", "timeout": 0}), Some("timeout: Invalid input")),
        (json!({"command": "/bin/cat", "timeout": 1.5}), Some("timeout: Invalid input")),
        (
            json!({"command": "/bin/cat", "timeout": 9_007_199_254_740_992_u64}),
            Some("timeout: Invalid input"),
        ),
        (json!({"command": "/bin/cat", "alwaysLoad": "x"}), Some("alwaysLoad: Invalid input")),
        (json!({"type": "http", "url": "http://x"}), None),
        (
            json!({"type": "sse", "url": "http://x", "headers": {"A": "b"}, "oauth": {"clientId": "c", "scopes": "s"}, "headersHelper": "/bin/false"}),
            None,
        ),
        (json!({"type": "http"}), Some("url: Invalid input")),
        (
            json!({"type": "http", "url": "http://x", "headers": {"A": 1}}),
            Some("headers.A: Invalid input"),
        ),
        (json!({"type": "http", "url": "http://x", "oauth": 5}), Some("oauth: Invalid input")),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"clientId": 5}}),
            Some("oauth.clientId: Invalid input"),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"scopes": ["x"]}}),
            Some("oauth.scopes: Invalid input"),
        ),
        (json!({"type": "http", "url": "http://x", "oauth": {"callbackPort": 45001}}), None),
        (json!({"type": "http", "url": "http://x", "oauth": {"callbackPort": 70000}}), None),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"callbackPort": "45001"}}),
            Some("oauth.callbackPort: Invalid input"),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"callbackPort": 4.5}}),
            Some("oauth.callbackPort: Invalid input"),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"callbackPort": -1}}),
            Some("oauth.callbackPort: Invalid input"),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"authServerMetadataUrl": "https://x.test/m.json"}}),
            None,
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"authServerMetadataUrl": "http://x.test/m.json"}}),
            Some("oauth.authServerMetadataUrl: authServerMetadataUrl must use https://"),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"authServerMetadataUrl": "HTTPS://x.test/m.json"}}),
            Some("oauth.authServerMetadataUrl: authServerMetadataUrl must use https://"),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"authServerMetadataUrl": "http"}}),
            Some(
                "oauth.authServerMetadataUrl: Invalid input; oauth.authServerMetadataUrl: authServerMetadataUrl must use https://",
            ),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"authServerMetadataUrl": ""}}),
            Some(
                "oauth.authServerMetadataUrl: Invalid input; oauth.authServerMetadataUrl: authServerMetadataUrl must use https://",
            ),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"authServerMetadataUrl": 5}}),
            Some(
                "oauth.authServerMetadataUrl: Invalid input; oauth.authServerMetadataUrl: authServerMetadataUrl must use https://",
            ),
        ),
        (
            json!({"type": "http", "url": "http://x", "oauth": {"clientId": 5, "callbackPort": "x", "authServerMetadataUrl": "http", "scopes": 5}}),
            Some(
                "oauth.clientId: Invalid input; oauth.callbackPort: Invalid input; oauth.authServerMetadataUrl: Invalid input; oauth.authServerMetadataUrl: authServerMetadataUrl must use https://; oauth.scopes: Invalid input",
            ),
        ),
        (
            json!({"type": "http", "url": "http://x", "headersHelper": 5}),
            Some("headersHelper: Invalid input"),
        ),
        (json!({"type": "ws", "url": "ws://x"}), None),
        (json!({"type": "ws", "url": "ws://x", "headersHelper": 5, "oauth": 5}), None),
        (
            json!({"type": "ws", "url": "ws://x", "headers": {"A": 1}}),
            Some("headers.A: Invalid input"),
        ),
        (json!({"type": "ws"}), Some("url: Invalid input")),
        (json!({"type": "foo", "command": "x"}), Some("unknown MCP server type \"foo\"")),
        (json!({"type": 42, "command": "x"}), Some("type: Invalid input")),
        (json!({"type": null, "command": "x"}), Some("type: Invalid input")),
        (json!([1, 2]), Some("(root): Invalid input")),
    ];
    for (entry, expected) in cases {
        assert_eq!(schema_rejection(&entry).as_deref(), expected, "{entry}");
    }
}

#[test]
fn a_deep_argument_list_is_rejected_without_recursing() {
    let mut deep = json!([]);
    for _ in 0..50_000 {
        deep = Value::Array(vec![deep]);
    }
    let mut entry = json!({"command": "/bin/cat"});
    entry["args"] = Value::Array(vec![deep]);
    let rejection = schema_rejection(&entry);
    crate::support::drop_deep(entry);
    assert_eq!(rejection.as_deref(), Some("args.0: Invalid input"));
}

#[test]
fn a_schema_parsed_entry_reports_the_measured_projection() {
    assert_eq!(
        configured_config(&json!({"command": "/bin/cat"})),
        Some(json!({"type": "stdio", "command": "/bin/cat", "args": []}))
    );
    assert_eq!(
        configured_config(
            &json!({"command": "/bin/cat", "args": ["-u"], "env": {"A": "1"}, "cwd": "/tmp", "timeout": 5})
        ),
        Some(json!({"type": "stdio", "command": "/bin/cat", "args": ["-u"]}))
    );
    assert_eq!(
        configured_config(
            &json!({"type": "http", "url": "http://x", "headers": {"A": "b"}, "oauth": {"clientId": "c", "scopes": "s", "unknown": {"a": 1}}, "headersHelper": "/bin/false", "timeout": 5})
        ),
        Some(
            json!({"type": "http", "url": "http://x", "headers": {"A": "b"}, "oauth": {"clientId": "c", "scopes": "s"}})
        )
    );
    assert_eq!(
        configured_config(&json!({"type": "sse", "url": "http://x"})),
        Some(json!({"type": "sse", "url": "http://x"}))
    );
    assert_eq!(
        configured_config(
            &json!({"type": "http", "url": "http://x", "oauth": {"clientId": "c", "callbackPort": 45002, "authServerMetadataUrl": "https://x.test/m.json", "scopes": "s", "xaa": true, "unknown": 1}})
        ),
        Some(
            json!({"type": "http", "url": "http://x", "oauth": {"clientId": "c", "callbackPort": 45002, "authServerMetadataUrl": "https://x.test/m.json", "scopes": "s", "xaa": true}})
        )
    );
    assert_eq!(configured_config(&json!({"type": "ws", "url": "ws://x"})), None);
    let mut deep = json!([]);
    for _ in 0..50_000 {
        deep = Value::Array(vec![deep]);
    }
    let mut entry = json!({"type": "http", "url": "http://x", "oauth": {"clientId": "c"}});
    entry["oauth"]["extra"] = deep;
    let projection = configured_config(&entry);
    crate::support::drop_deep(entry);
    assert_eq!(
        projection,
        Some(json!({"type": "http", "url": "http://x", "oauth": {"clientId": "c"}}))
    );
}

#[test]
fn parsed_loaded_config_matches_the_reference_schema() {
    assert_eq!(parsed_loaded_config(&json!([1])), None);
    assert_eq!(parsed_loaded_config(&json!({"type": "nope", "command": "x"})), None);
    assert_eq!(
        parsed_loaded_config(&json!({
            "command": "x",
            "displayName": "Alpha",
            "env": {"A": "1"},
            "timeout": 2,
            "alwaysLoad": true,
            "role": "worker",
        })),
        Some(json!({
            "command": "x",
            "args": [],
            "env": {"A": "1"},
            "timeout": 2,
            "alwaysLoad": true,
        }))
    );
    assert_eq!(
        parsed_loaded_config(
            &json!({"type": "stdio", "command": "x", "args": ["a"], "role": "comms"})
        ),
        Some(json!({"type": "stdio", "command": "x", "args": ["a"], "role": "comms"}))
    );
    assert_eq!(
        parsed_loaded_config(&json!({
            "type": "http",
            "url": "http://x",
            "headers": {"A": "b"},
            "headersHelper": "/h",
            "oauth": {
                "clientId": "c",
                "callbackPort": 45002,
                "authServerMetadataUrl": "https://x.test/m.json",
                "scopes": "s",
                "xaa": true,
                "extra": 1,
            },
            "request_timeout_ms": 400_000,
            "tools": [{"name": "t", "permission_policy": "always_ask", "org_max_permission": "ask"}],
            "discoveryCache": true,
            "role": "comms",
            "toolPermissions": {"t": "ask"},
            "displayName": "Alpha",
        })),
        Some(json!({
            "type": "http",
            "url": "http://x",
            "headers": {"A": "b"},
            "headersHelper": "/h",
            "oauth": {
                "clientId": "c",
                "callbackPort": 45002,
                "authServerMetadataUrl": "https://x.test/m.json",
                "scopes": "s",
                "xaa": true,
            },
            "timeout": 300_000,
            "tools": [{"name": "t", "permission_policy": "always_ask"}],
            "discoveryCache": true,
            "role": "comms",
            "toolPermissions": {"t": "ask"},
        }))
    );
    assert_eq!(
        parsed_loaded_config(
            &json!({"type": "http", "url": "http://x", "toolPermissions": {"t": "ask", "bad": "nope"}})
        ),
        None
    );
    assert_eq!(
        parsed_loaded_config(
            &json!({"type": "http", "url": "http://x", "toolPermissions": {"__proto__": "nope", "t": "ask"}})
        ),
        Some(json!({"type": "http", "url": "http://x", "toolPermissions": {"t": "ask"}}))
    );
    assert_eq!(
        parsed_loaded_config(&json!({
            "type": "sse",
            "url": "http://x",
            "timeout": 10,
            "request_timeout_ms": 2500,
            "toolPermissions": {"t": "blocked", "x": "allow", "y": "ask"},
        })),
        Some(json!({
            "type": "sse",
            "url": "http://x",
            "timeout": 10,
            "toolPermissions": {"t": "blocked", "x": "allow", "y": "ask"},
        }))
    );
    assert_eq!(
        parsed_loaded_config(
            &json!({"type": "http", "url": "http://x", "request_timeout_ms": "2500"})
        ),
        Some(json!({"type": "http", "url": "http://x"}))
    );
    assert_eq!(
        parsed_loaded_config(&json!({
            "type": "ws",
            "url": "ws://x",
            "headers": {"A": "b"},
            "headersHelper": "/h",
            "timeout": 5,
            "alwaysLoad": false,
            "role": "comms",
            "extra": 1,
        })),
        Some(json!({
            "type": "ws",
            "url": "ws://x",
            "headers": {"A": "b"},
            "headersHelper": "/h",
            "timeout": 5,
            "alwaysLoad": false,
            "role": "comms",
        }))
    );
    assert_eq!(
        parsed_loaded_config(
            &json!({"type": "http", "url": "http://x", "tools": [{"permission_policy": "always_ask"}]})
        ),
        None
    );
}

#[test]
fn parsed_helpers_validate_their_members() {
    assert_eq!(positive_safe_int(&json!(2.0)), Some(2.0));
    assert_eq!(positive_safe_int(&json!(1.5)), None);
    assert_eq!(positive_safe_int(&json!(0)), None);
    assert_eq!(positive_safe_int(&json!(-1)), None);
    assert_eq!(
        string_record_value(&json!({"A": "b", "__proto__": "skip", "C": "d"})),
        Some(json!({"A": "b", "C": "d"}))
    );
    assert_eq!(string_record_value(&json!({"A": 1})), None);
    assert_eq!(
        parsed_oauth(
            &json!({"clientId": "c", "callbackPort": 45001, "scopes": "s", "xaa": true, "extra": 1})
        ),
        Some(json!({"clientId": "c", "callbackPort": 45001, "scopes": "s", "xaa": true}))
    );
    assert_eq!(parsed_oauth(&json!({"authServerMetadataUrl": "http://x"})), None);
    assert_eq!(parsed_oauth(&json!({"scopes": ""})), None);
    assert_eq!(
        parsed_remote_tools(&json!([{"name": "t", "permission_policy": "always_ask", "extra": 1}])),
        Some(json!([{"name": "t", "permission_policy": "always_ask"}]))
    );
    assert_eq!(parsed_remote_tools(&json!([{"name": "t", "permission_policy": "bogus"}])), None);
    assert_eq!(
        parsed_tool_permissions(&json!({"__proto__": "nope", "t": "ask"})),
        Some(json!({"t": "ask"}))
    );
    assert_eq!(parsed_tool_permissions(&json!({"t": "nope"})), None);
}

// ---------------------------------------------------------------------------
// Normalization and equality
// ---------------------------------------------------------------------------

#[test]
fn canonical_url_query_sorts_segments_stably_by_key() {
    assert_eq!(canonical_url_query("http://x/path"), "http://x/path");
    assert_eq!(canonical_url_query("http://x/p?b=2&a=1&a=0"), "http://x/p?a=1&a=0&b=2");
    assert_eq!(canonical_url_query("http://x?z=1&a=2#frag"), "http://x?a=2&z=1#frag");
    assert_eq!(canonical_url_query("http://x?b&a=1"), "http://x?a=1&b");
    assert_eq!(canonical_url_query("http://x/#f?b=2&a=1"), "http://x/#f?b=2&a=1");
}

#[test]
fn sorted_json_keys_sorts_recursively() {
    let sorted = sorted_json_keys(json!({
        "b": {"z": 1, "a": 2},
        "a": [{"d": 1, "c": 2}],
        "\u{e9}": 1,
        "z": 2,
    }));
    assert_eq!(
        crate::support::json_text(&sorted),
        r#"{"a":[{"c":2,"d":1}],"b":{"a":2,"z":1},"z":2,"é":1}"#
    );
}

#[test]
fn strip_reference_provenance_and_canonical_config_helpers() {
    let stripped = strip_reference_provenance(&json!({
        "type": "http",
        "url": "http://x/mcp",
        "scope": "user",
        "pluginSource": "p",
        "pluginPath": "/p",
        "agentSource": "plugin",
        "declaredIn": "x",
        "configError": true,
        "configErrorReason": "url_empty",
        "expandedFromEnv": ["A"],
        "kept": 1,
    }));
    assert_eq!(stripped, json!({"type": "http", "url": "http://x/mcp", "kept": 1}));

    assert_eq!(
        canonical_mcp_config(&json!({"command": "x"})),
        json!({"type": "stdio", "command": "x", "args": []})
    );
    let canonical = canonical_mcp_config(&json!({
        "type": "http",
        "url": "http://x?b=2&a=1",
        "discoveryCache": true,
        "tools": [],
    }));
    assert_eq!(canonical["url"], json!("http://x?a=1&b=2"));
    assert!(canonical.get("discoveryCache").is_none());
    assert!(canonical.get("tools").is_none());
    assert_eq!(
        canonical_mcp_config(&json!({"type": "http", "url": "  "}))["unconfigured"],
        json!(true)
    );
    assert!(json_values_equal(&json!({"a": [1, 2]}), &json!({"a": [1, 2]})));
    assert!(!json_values_equal(&json!({"a": [1, 2]}), &json!({"a": [1, 3]})));
    assert!(!json_values_equal(&json!({"a": 1}), &json!({"b": 1})));
}

#[test]
fn normalize_mcp_config_for_equality_folds_timeouts_and_tools() {
    let normalized = normalize_mcp_config_for_equality(&json!({
        "type": "http",
        "url": "http://x",
        "request_timeout_ms": 400_000,
        "tools": [
            {"name": "ask", "org_max_permission": "ask"},
            {"name": "allow", "org_max_permission": "allow"},
            {"org_max_permission": "blocked"},
            {"name": "__proto__", "org_max_permission": "ask"},
        ],
    }));
    assert_eq!(normalized["timeout"], json!(300_000));
    assert_eq!(normalized["toolPermissions"], json!({"ask": "ask", "undefined": "blocked"}));
    assert!(normalized.get("tools").is_none());
    assert!(normalized.get("request_timeout_ms").is_none());
    let kept = normalize_mcp_config_for_equality(
        &json!({"type": "http", "url": "http://x", "timeout": 10, "request_timeout_ms": 2500}),
    );
    assert_eq!(kept["timeout"], json!(10));
    assert_eq!(
        normalize_mcp_config_for_equality(&json!({"command": "x"})),
        json!({"command": "x"})
    );
}

#[test]
fn mcp_configs_equal_handles_deeply_nested_configs_without_recursion() {
    fn nested(depth: usize, leaf: Value) -> Value {
        let mut value = leaf;
        for _ in 0..depth {
            value = Value::Array(vec![value]);
        }
        value
    }
    fn config(nested_value: Value) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("command".to_owned(), json!("node"));
        map.insert("args".to_owned(), json!(["s"]));
        map.insert("x".to_owned(), nested_value);
        Value::Object(map)
    }
    fn with(mut base: Value, key: &str, value: Value) -> Value {
        if let Value::Object(base) = &mut base {
            base.insert(key.to_owned(), value);
        }
        base
    }
    fn equal(left: Value, right: Value) -> bool {
        let outcome = mcp_configs_equal(&left, &right);
        crate::support::drop_deep(left);
        crate::support::drop_deep(right);
        outcome
    }
    fn tool(permission: Value) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("name".to_owned(), json!("t"));
        map.insert("org_max_permission".to_owned(), permission);
        Value::Array(vec![Value::Object(map)])
    }
    let left = config(nested(50_000, json!(0)));
    let right = crate::support::clone_deep(&left);
    let mut changed_value = crate::support::clone_deep(&left);
    if let Value::Object(map) = &mut changed_value {
        map.insert("args".to_owned(), json!(["t"]));
    }
    assert!(equal(crate::support::clone_deep(&left), right));
    assert!(!equal(crate::support::clone_deep(&left), changed_value));

    let http = json!({"type": "http", "url": "http://127.0.0.1:1/mcp"});
    assert!(equal(with(http.clone(), "discoveryCache", nested(50_000, json!(0))), http.clone(),));
    assert!(equal(
        with(http.clone(), "tools", Value::Array(vec![nested(50_000, json!(0))])),
        http.clone(),
    ));
    assert!(equal(with(http.clone(), "tools", nested(50_000, json!(0))), http.clone()));
    assert!(equal(with(http.clone(), "tools", Value::Array(vec![Value::Null])), http.clone()));
    assert!(equal(
        with(
            with(http.clone(), "timeout", json!(10)),
            "request_timeout_ms",
            nested(50_000, json!(0)),
        ),
        with(http.clone(), "timeout", json!(10)),
    ));
    assert!(equal(
        with(http.clone(), "tools", tool(nested(50_000, json!(0)))),
        with(http.clone(), "tools", tool(nested(50_000, json!(0)))),
    ));
    assert!(!equal(
        with(http.clone(), "tools", tool(nested(50_000, json!(0)))),
        with(http, "tools", tool(json!("ask"))),
    ));
    crate::support::drop_deep(left);
}

#[test]
fn mcp_configs_equal_normalizes_http_timeouts_and_tools_permissions() {
    fn with(mut base: Value, extra: Value) -> Value {
        if let (Value::Object(base), Value::Object(extra)) = (&mut base, extra) {
            base.extend(extra);
        }
        base
    }
    let http = json!({"type": "http", "url": "http://127.0.0.1:1/mcp"});
    let sse = json!({"type": "sse", "url": "http://127.0.0.1:1/sse"});
    assert!(mcp_configs_equal(&http, &with(http.clone(), json!({"agentSource": "plugin"}))));
    assert!(!mcp_configs_equal(&with(http.clone(), json!({"agentSource": "plugin"})), &http));
    assert!(!mcp_configs_equal(
        &with(http.clone(), json!({"agentSource": "plugin"})),
        &with(http.clone(), json!({"agentSource": "plugin"})),
    ));
    assert!(mcp_configs_equal(
        &http,
        &with(http.clone(), json!({"configErrorReason": "url_empty"}))
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"request_timeout_ms": 2500})),
        &with(http.clone(), json!({"timeout": 2500})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"request_timeout_ms": 400_000})),
        &with(http.clone(), json!({"timeout": 300_000})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"timeout": 10, "request_timeout_ms": 2500})),
        &with(http.clone(), json!({"timeout": 10})),
    ));
    assert!(!mcp_configs_equal(
        &with(http.clone(), json!({"request_timeout_ms": 400_000})),
        &with(http.clone(), json!({"timeout": 299_999})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"tools": [{"name": "t", "org_max_permission": "ask"}]})),
        &with(http.clone(), json!({"toolPermissions": {"t": "ask"}})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"tools": [{"name": "t", "org_max_permission": "allow"}]})),
        &http,
    ));
    assert!(mcp_configs_equal(
        &with(
            http.clone(),
            json!({"tools": [
                {"name": "missing"},
                {"name": "false", "org_max_permission": false},
                {"name": "allow", "org_max_permission": "allow"},
            ]})
        ),
        &http,
    ));
    assert!(mcp_configs_equal(
        &with(
            http.clone(),
            json!({"tools": [
                {"name": "allow", "org_max_permission": "allow"},
                {"name": "ask", "org_max_permission": "ask"},
            ]})
        ),
        &with(http.clone(), json!({"toolPermissions": {"ask": "ask"}})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"request_timeout_ms": "2500"})),
        &with(http.clone(), json!({"timeout": 2500})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"request_timeout_ms": null})),
        &with(http.clone(), json!({"timeout": 0})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"request_timeout_ms": true})),
        &with(http.clone(), json!({"timeout": 1})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"request_timeout_ms": [5]})),
        &with(http.clone(), json!({"timeout": 5})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"request_timeout_ms": {}})),
        &with(http.clone(), json!({"timeout": null})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"tools": [{"org_max_permission": "ask"}]})),
        &with(http.clone(), json!({"toolPermissions": {"undefined": "ask"}})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"tools": [{"name": 5, "org_max_permission": "ask"}]})),
        &with(http.clone(), json!({"toolPermissions": {"5": "ask"}})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"tools": [{"name": null, "org_max_permission": "ask"}]})),
        &with(http.clone(), json!({"toolPermissions": {"null": "ask"}})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"tools": [{"name": ["a", "b"], "org_max_permission": "ask"}]})),
        &with(http.clone(), json!({"toolPermissions": {"a,b": "ask"}})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"tools": [{"name": {"a": 1}, "org_max_permission": "ask"}]})),
        &with(http.clone(), json!({"toolPermissions": {"[object Object]": "ask"}})),
    ));
    assert!(mcp_configs_equal(
        &with(http.clone(), json!({"tools": [{"name": "__proto__", "org_max_permission": "ask"}]})),
        &http,
    ));
    assert!(mcp_configs_equal(
        &with(sse.clone(), json!({"request_timeout_ms": 2500})),
        &with(sse.clone(), json!({"timeout": 2500})),
    ));
    assert!(mcp_configs_equal(
        &with(sse.clone(), json!({"tools": [{"name": "t", "org_max_permission": "ask"}]})),
        &with(sse, json!({"toolPermissions": {"t": "ask"}})),
    ));
    let stdio = json!({"command": "x"});
    assert!(!mcp_configs_equal(
        &with(stdio.clone(), json!({"request_timeout_ms": 2500})),
        &with(stdio.clone(), json!({"timeout": 2500})),
    ));
    assert!(mcp_configs_equal(
        &with(stdio.clone(), json!({"request_timeout_ms": 2500})),
        &with(stdio, json!({"request_timeout_ms": 2500})),
    ));
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

#[test]
fn the_server_policy_allow_and_deny_lists_block_by_name_url_and_command() {
    let server = json!({"type": "http", "url": "http://127.0.0.1:5000/mcp"});
    let name = |value: &str| json!({"serverName": value});
    let url = |value: &str| json!({"serverUrl": value});
    let allow = |entries: Vec<Value>, denied: Vec<Value>| json!({"allowedMcpServers": entries, "deniedMcpServers": denied});
    assert!(!policy_blocks(json!({}), "s", &server));
    assert!(policy_blocks(json!({"deniedMcpServers": [name("s")]}), "s", &server));
    assert!(!policy_blocks(json!({"deniedMcpServers": [name("other")]}), "s", &server));
    assert!(policy_blocks(
        json!({"deniedMcpServers": [url("http://127.0.0.1:5000/mcp")]}),
        "s",
        &server
    ));
    assert!(!policy_blocks(
        json!({"deniedMcpServers": [url("http://127.0.0.1:1/other")]}),
        "s",
        &server
    ));
    assert!(policy_blocks(allow(vec![name("s")], vec![name("s")]), "s", &server));
    assert!(!policy_blocks(allow(vec![name("s")], vec![]), "s", &server));
    assert!(policy_blocks(allow(vec![], vec![]), "s", &server));
    assert!(policy_blocks(allow(vec![name("other")], vec![]), "s", &server));
    assert!(!policy_blocks(allow(vec![url("http://127.0.0.1:*/mcp")], vec![]), "s", &server));
    assert!(!policy_blocks(
        json!({"deniedMcpServers": [url("http://127.0.0.1:*/other")]}),
        "s",
        &server
    ));
    let stdio = json!({"command": "node", "args": ["srv.mjs"]});
    let command = json!({"serverCommand": ["node", "srv.mjs"]});
    assert!(policy_blocks(json!({"deniedMcpServers": [command]}), "s", &stdio));
    assert!(!policy_blocks(allow(vec![name("s")], vec![]), "s", &stdio));
    assert!(policy_blocks(allow(vec![name("other")], vec![]), "s", &stdio));
}

#[test]
fn the_url_matcher_strips_exactly_one_trailing_dot() {
    let pattern = json!({"allowedMcpServers": [{"serverUrl": "http://example.com../mcp"}]});
    assert!(!policy_blocks(pattern.clone(), "s", &remote("http://example.com../mcp")));
    assert!(policy_blocks(pattern, "s", &remote("http://example.com/mcp")));
}

#[test]
fn load_drops_project_servers_blocked_by_the_merged_settings_policy() {
    let temp = TempDir::new("policy-load");
    temp.write(
        ".mcp.json",
        json!({"mcpServers": {
            "blocked": {"type": "http", "url": "http://127.0.0.1:1/blocked"},
            "kept": {"type": "http", "url": "http://127.0.0.1:1/kept"},
        }})
        .to_string(),
    );
    let test = TestHost::new().settings_value(json!({
        "allowedMcpServers": null,
        "deniedMcpServers": [{"serverName": "blocked"}],
    }));
    let host = test.host();
    let root = temp.path();
    let filters = ProjectMcpFilters {
        user_source_enabled: false,
        source_enabled: true,
        disabled: Vec::new(),
    };
    let specs = load(&host, root, root, None, &[], false, &filters).expect("load");
    let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(names, vec!["kept"]);
}

#[test]
fn the_policy_reads_merged_settings_and_expands_env_entry_patterns() {
    let test = TestHost::new()
        .env("HP_MCP_POLICY_HOST", "env.example.com")
        .env("HP_MCP_POLICY_CMD", "node")
        .settings_value(json!({
            "deniedMcpServers": [{"serverName": "user-denied"}],
            "allowedMcpServers": [
                {"serverUrl": "http://allowed.example.com/*"},
                {"serverUrl": "http://${HP_MCP_POLICY_HOST}/mcp"},
                {"serverCommand": ["${HP_MCP_POLICY_CMD}", "run"]},
            ],
        }));
    let policy = McpPolicy::from_settings(&test.host(), Path::new("/"));
    assert!(policy.blocks("user-denied", &remote("http://allowed.example.com/mcp")));
    assert!(!policy.blocks("ok", &remote("http://allowed.example.com/mcp")));
    assert!(!policy.blocks("ok", &remote("http://env.example.com/mcp")));
    assert!(policy.blocks("ok", &remote("http://other.example.com/mcp")));
    let stdio = |arg: &str| json!({"command": "node", "args": [arg]});
    assert!(!policy.blocks("ok", &stdio("run")));
    assert!(policy.blocks("ok", &stdio("other")));
}

#[test]
fn a_settings_load_error_keeps_the_surviving_policy_layers() {
    let test = TestHost::new().load_settings_error("settings unreadable").settings_value(json!({
        "deniedMcpServers": [
            {"serverName": "user-denied"},
            {"serverName": "project-denied"},
        ],
        "allowedMcpServers": [{"serverUrl": "http://allowed.example.com/*"}],
    }));
    let policy = McpPolicy::from_settings(&test.host(), Path::new("/"));
    assert!(policy.blocks("user-denied", &remote("http://allowed.example.com/mcp")));
    assert!(policy.blocks("project-denied", &remote("http://allowed.example.com/mcp")));
    assert!(!policy.blocks("ok", &remote("http://allowed.example.com/mcp")));
    assert!(policy.blocks("ok", &remote("http://other.example.com/mcp")));
    assert_eq!(
        test.stderr_lines(),
        vec!["MCP policy: settings load failed: settings unreadable".to_owned()]
    );
}

#[test]
fn a_policy_load_failure_runs_its_retries_and_falls_back_to_the_surviving_layer() {
    let retry_layer = TestHost::new()
        .load_settings_error("first read failed")
        .load_settings_error("flag layer failed")
        .load_settings_value(json!({"deniedMcpServers": [{"serverName": "blocked"}]}));
    let policy = McpPolicy::from_settings(&retry_layer.host(), Path::new("/"));
    assert!(policy.blocks("blocked", &remote("http://any.example.com/mcp")));
    assert!(!policy.blocks("ok", &remote("http://any.example.com/mcp")));
    assert_eq!(
        retry_layer.stderr_lines(),
        vec!["MCP policy: settings load failed: first read failed".to_owned()]
    );

    let unrecoverable = TestHost::new().fail_load_settings("all layers unreadable");
    let policy = McpPolicy::from_settings(&unrecoverable.host(), Path::new("/"));
    assert!(
        policy.blocks("ok", &remote("http://any.example.com/mcp")),
        "every load attempt failing blocks every server instead of failing open"
    );
    assert_eq!(
        unrecoverable.stderr_lines(),
        vec!["MCP policy: settings load failed: all layers unreadable".to_owned()],
        "the load failure is reported once, not once per retry"
    );
    let normal = TestHost::new();
    let policy = McpPolicy::from_settings(&normal.host(), Path::new("/"));
    assert!(
        !policy.blocks("ok", &remote("http://any.example.com/mcp")),
        "a normal settings load with no policy admits the server"
    );
}

#[test]
fn the_policy_keeps_an_unsafe_allowed_url_expansion_literal() {
    let test = TestHost::new()
        .env("HP_MCP_POLICY_WILDCARD_URL", "https://*")
        .env("HP_MCP_POLICY_HOST", "safe.example.com")
        .env("HP_MCP_POLICY_PATH", "../admin")
        .env("HP_MCP_POLICY_AUTH", "a/b")
        .settings_value(json!({
            "allowedMcpServers": [
                {"serverUrl": "${HP_MCP_POLICY_WILDCARD_URL}"},
                {"serverUrl": "https://example.com/${HP_MCP_POLICY_PATH}/mcp"},
                {"serverUrl": "https://${HP_MCP_POLICY_AUTH}.example.com/mcp"},
                {"serverUrl": "https://${HP_MCP_POLICY_HOST}/mcp"},
            ],
        }));
    let policy = McpPolicy::from_settings(&test.host(), Path::new("/"));
    assert!(policy.blocks("s", &remote("https://any.example.com/mcp")));
    assert!(policy.blocks("s", &remote("https://example.com/admin/mcp")));
    assert!(!policy.blocks("s", &remote("https://safe.example.com/mcp")));
    assert!(policy.blocks("s", &remote("https://other.example.com/mcp")));
}

#[test]
fn the_policy_expands_denied_urls_as_configured() {
    let test = TestHost::new().unset_env("CLAUDE_CODE_OAUTH_TOKEN").settings_value(json!({
        "deniedMcpServers": [
            {"serverUrl": "https://denied.example.com/${CLAUDE_CODE_OAUTH_TOKEN}mcp"},
            {"serverName": "named-denied"},
        ],
    }));
    let policy = McpPolicy::from_settings(&test.host(), Path::new("/"));
    assert!(
        !policy.blocks("s", &remote("https://denied.example.com/mcp")),
        "an unset credential in a deny path does not collapse to an empty segment"
    );
    assert!(policy.blocks("named-denied", &remote("https://other.example.com/mcp")));
}

#[test]
fn a_config_entry_expands_environment_names() {
    let test = TestHost::new().env("HOME", "/home/tester");
    let host = test.host();
    let (stdio, missing) = expand_config_entry(
        &host,
        &json!({
            "type": "stdio",
            "command": "${HOME}/bin/server",
            "args": ["--fallback=${HP_NEVER_SET_VALUE:-dflt}", "--missing=${HP_NEVER_SET_VALUE}"],
            "env": {"FROM_ENV": "${HOME}"},
        }),
    );
    assert_eq!(stdio["command"], "/home/tester/bin/server");
    assert_eq!(stdio["args"][0], "--fallback=dflt");
    assert_eq!(stdio["args"][1], "--missing=${HP_NEVER_SET_VALUE}");
    assert_eq!(stdio["env"]["FROM_ENV"], "/home/tester");
    assert_eq!(missing, vec!["HP_NEVER_SET_VALUE".to_owned()]);
    let (http, missing) = expand_config_entry(
        &host,
        &json!({
            "type": "http",
            "url": "${HOME}/mcp",
            "headers": {"Authorization": "Bearer ${HOME}", "X-Missing": "${HP_NEVER_SET_VALUE}"},
            "headersHelper": "${HOME}/helper.mjs",
        }),
    );
    assert_eq!(http["url"], "/home/tester/mcp");
    assert_eq!(http["headers"]["Authorization"], "Bearer /home/tester");
    assert_eq!(http["headers"]["X-Missing"], "${HP_NEVER_SET_VALUE}");
    assert_eq!(http["headersHelper"], "${HOME}/helper.mjs");
    assert_eq!(missing, vec!["HP_NEVER_SET_VALUE".to_owned()]);
}

#[test]
fn expand_config_entry_is_deep_safe() {
    let mut deep = json!(0);
    for _ in 0..50_000 {
        deep = Value::Array(vec![deep]);
    }
    let mut entry = serde_json::Map::new();
    entry.insert("type".to_owned(), json!("stdio"));
    entry.insert("command".to_owned(), json!("node"));
    entry.insert("displayName".to_owned(), deep);
    let entry = Value::Object(entry);
    let test = TestHost::new();
    let (expanded, missing) = expand_config_entry(&test.host(), &entry);
    assert!(missing.is_empty());
    assert_eq!(expanded.get("command"), Some(&json!("node")));
    assert_eq!(expanded.get("displayName").map(crate::support::value_depth), Some(50_001));
    drop(expanded);
    crate::support::drop_deep(entry);
}

#[test]
fn loading_a_deep_unknown_key_entry_and_resolving_it_is_deep_safe() {
    let temp = TempDir::new("deep-config-entry");
    let cwd = temp.join("cwd");
    let config = temp.join("cfg");
    std::fs::create_dir_all(&cwd).expect("cwd");
    std::fs::create_dir_all(&config).expect("cfg");
    let deep = format!("{}0{}", "[".repeat(2_000), "]".repeat(2_000));
    temp.write(
        "cwd/.mcp.json",
        format!("{{\"mcpServers\":{{\"deep\":{{\"command\":\"/bin/cat\",\"unknown\":{deep}}}}}}}"),
    );
    let test = TestHost::new().project_approved(true);
    let host = test.host();
    let filters = empty_filters();
    let specs = load(&host, &cwd, &cwd, Some(&config), &[], false, &filters).expect("load");
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "deep");
    drop(specs);
    let (_, entry) = configured_known_entry(&host, &cwd, &cwd, Some(&config), &filters, "deep")
        .expect("the configured entry resolves");
    assert!(crate::support::value_depth(entry.value()) > 2_000);
    drop(entry);
}

#[tokio::test]
async fn a_deep_dynamic_config_status_read_does_not_abort_on_a_default_stack() {
    std::thread::spawn(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the current-thread runtime builds");
        runtime.block_on(async {
            let mut nested = json!(0);
            for _ in 0..20_000 {
                nested = Value::Array(vec![nested]);
            }
            let mut config = serde_json::Map::new();
            config.insert("type".to_owned(), json!("stdio"));
            config.insert("command".to_owned(), json!("/nonexistent/deep-config-probe"));
            config.insert("args".to_owned(), Value::Array(vec![nested]));
            let mut configs = serde_json::Map::new();
            configs.insert("deep".to_owned(), Value::Object(config));
            let test = TestHost::new();
            let host = McpHost::new(test.host());
            let (added, removed, errors) = host.set_servers(&configs, "ua").await;
            assert_eq!(added, vec!["deep".to_owned()]);
            assert!(removed.is_empty());
            assert!(errors.contains_key("deep"), "{errors:?}");
            let rows = host.status_rows_live();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["name"], json!("deep"));
            assert!(
                crate::support::value_depth(&rows[0]["config"]) > 20_000,
                "the status row carries the deep args config"
            );
            let rows_json = crate::support::json_array_text(&rows);
            assert!(
                rows_json.starts_with('[') && rows_json.ends_with(']'),
                "the rows serialize as a JSON array"
            );
            assert!(
                rows_json.contains("\"name\":\"deep\""),
                "the serialized rows carry the server name"
            );
            crate::support::drop_deep(Value::Array(rows));
            crate::support::drop_deep(Value::Object(configs));
            drop(host);
        });
    })
    .join()
    .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
}

#[tokio::test]
async fn a_deep_stored_config_is_released_iteratively_on_replace_remove_and_host_drop() {
    fn nested(depth: usize, leaf: Value) -> Value {
        let mut value = leaf;
        for _ in 0..depth {
            value = Value::Array(vec![value]);
        }
        value
    }
    fn deep_config(leaf: Value) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("x".to_owned(), nested(50_000, leaf));
        Value::Object(map)
    }
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    let mut configs = serde_json::Map::new();
    configs.insert("deep".to_owned(), deep_config(json!(0)));
    let (added, removed, errors) = host.set_servers(&configs, "ua").await;
    assert_eq!(added, vec!["deep".to_owned()]);
    assert!(removed.is_empty());
    assert!(errors.contains_key("deep"), "{errors:?}");
    assert_eq!(host.status_of("deep"), Some("failed"));
    let (added, removed, _) = host.set_servers(&configs, "ua").await;
    assert!(added.is_empty());
    assert!(removed.is_empty());
    if let Some(previous) = configs.insert("deep".to_owned(), deep_config(json!(1))) {
        crate::support::drop_deep(previous);
    }
    let (added, _, _) = host.set_servers(&configs, "ua").await;
    assert_eq!(added, vec!["deep".to_owned()]);
    let empty = serde_json::Map::new();
    let (added, removed, _) = host.set_servers(&empty, "ua").await;
    assert!(added.is_empty());
    assert_eq!(removed, vec!["deep".to_owned()]);
    assert_eq!(host.status_of("deep"), None);
    let (added, _, _) = host.set_servers(&configs, "ua").await;
    assert_eq!(added, vec!["deep".to_owned()]);
    crate::support::drop_deep(Value::Object(configs));
    drop(host);
    let spec = ServerSpec {
        name: "deep".to_owned(),
        source: "dynamic",
        transport: Transport::Stdio {
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
        },
        config: Some(crate::support::DeepJson::new(nested(50_000, json!(0)))),
        raw_config: Some(crate::support::DeepJson::new(nested(50_000, json!(1)))),
        display_name: Some(crate::support::DeepJson::new(json!("deep"))),
        icon_url: None,
        config_type: None,
        timeout: None,
        always_load: false,
    };
    let copy = spec.clone();
    drop(copy);
    drop(spec);
}

#[test]
fn a_deep_server_spec_debug_formats_on_a_two_mib_thread() {
    fn nested(depth: usize, leaf: Value) -> Value {
        let mut value = leaf;
        for _ in 0..depth {
            value = Value::Array(vec![value]);
        }
        value
    }
    let handle = std::thread::Builder::new()
        .name("deep-server-spec-debug".to_owned())
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let depth = 50_000;
            let spec = ServerSpec {
                name: "deep".to_owned(),
                source: "dynamic",
                transport: Transport::Stdio {
                    command: String::new(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                config: Some(crate::support::DeepJson::new(nested(depth, json!(0)))),
                raw_config: None,
                display_name: Some(crate::support::DeepJson::new(json!("deep"))),
                icon_url: None,
                config_type: None,
                timeout: None,
                always_load: false,
            };
            let rendered = format!("{spec:?}");
            let config_text =
                format!("{}Number(0){}", "Array [".repeat(depth), "]".repeat(depth));
            let expected = format!(
                "ServerSpec {{ name: \"deep\", source: \"dynamic\", transport: Stdio {{ command: \"\", args: [], env: {{}} }}, config: Some({config_text}), raw_config: None, display_name: Some(String(\"deep\")), icon_url: None, config_type: None, timeout: None, always_load: false }}"
            );
            assert_eq!(rendered, expected);
        })
        .expect("spawn the 2 MiB thread");
    handle.join().unwrap_or_else(|payload| std::panic::resume_unwind(payload));
}

#[test]
fn a_project_config_entry_expands_environment_names_as_it_loads() {
    let temp = TempDir::new("load-expand");
    let cwd = temp.join("cwd");
    let config = temp.join("cfg");
    std::fs::create_dir_all(&cwd).expect("cwd");
    std::fs::create_dir_all(&config).expect("cfg");
    temp.write(
        "cwd/.mcp.json",
        serde_json::to_string(&json!({"mcpServers": {
            "probe": {"type": "http", "url": "https://example.invalid/mcp",
                      "headers": {"Authorization": "Bearer ${HOME}"}},
        }}))
        .expect("json"),
    );
    let test = TestHost::new().env("HOME", "/home/tester");
    let host = test.host();
    let specs = load(&host, &cwd, &cwd, Some(&config), &[], false, &empty_filters()).expect("load");
    let spec = specs.iter().find(|spec| spec.name == "probe").expect("probe");
    let Transport::Http { headers, .. } = &spec.transport else {
        panic!("the entry is an http transport");
    };
    assert_eq!(headers["Authorization"], "Bearer /home/tester");
    assert_eq!(
        spec.config.as_ref().and_then(|config| config["headers"]["Authorization"].as_str()),
        Some("Bearer /home/tester")
    );
}

// ---------------------------------------------------------------------------
// Prompt commands and sanitization
// ---------------------------------------------------------------------------

#[test]
fn a_prompt_row_becomes_an_mcp_command() {
    let prompts = vec![
        json!({
            "name": "greet",
            "description": "Say hello",
            "arguments": [{"name": "who", "required": true}, {"name": "tone"}],
        }),
        json!({"name": "bare-prompt"}),
    ];
    let commands = prompt_commands("stub", None, &prompts);
    assert_eq!(
        commands,
        vec![
            json!({
                "type": "prompt",
                "name": "mcp__stub__greet",
                "description": "Say hello",
                "hasUserSpecifiedDescription": true,
                "contentLength": 0,
                "isMcp": true,
                "loadedFrom": "mcp",
                "isHidden": false,
                "source": "mcp",
                "argNames": ["who", "tone"],
                "arguments": [{"name": "who", "required": true}, {"name": "tone"}],
            }),
            json!({
                "type": "prompt",
                "name": "mcp__stub__bare-prompt",
                "description": "",
                "hasUserSpecifiedDescription": false,
                "contentLength": 0,
                "isMcp": true,
                "loadedFrom": "mcp",
                "isHidden": false,
                "source": "mcp",
                "argNames": [],
                "arguments": [],
            }),
        ]
    );
    let config = json!({"prompts": {"greet": "Overridden hello"}});
    let commands = prompt_commands("stub", Some(&config), &prompts);
    assert_eq!(commands[0]["description"], "Overridden hello");
    assert_eq!(commands[0]["hasUserSpecifiedDescription"], true);
    let commands = prompt_commands("a:b", None, &prompts);
    assert_eq!(commands[0]["name"], "mcp__a_b__greet");
    assert!(crate::config::command_user_invocable(&json!({})));
    assert!(!crate::config::command_user_invocable(&json!({"userInvocable": false})));
}

#[test]
fn the_unicode_sanitizer_matches_the_reference_n_ar() {
    use crate::skills::sanitize_unicode_string;
    assert_eq!(sanitize_unicode_string("ｒｅｖｉｅｗ").as_deref(), Some("review"));
    assert_eq!(sanitize_unicode_string("re\u{200b}view").as_deref(), Some("review"));
    assert_eq!(sanitize_unicode_string("review\u{feff}").as_deref(), Some("review"));
    assert_eq!(sanitize_unicode_string("tar\u{fb01}le").as_deref(), Some("tarfile"));
    assert_eq!(sanitize_unicode_string("plain text").as_deref(), Some("plain text"));
    let mixed = sanitize_unicode_string("ｒｅ\u{200b}ｖｉｅｗ").expect("the mixed name sanitises");
    assert_eq!(mixed, "review");
    assert_eq!(sanitize_unicode_string(&mixed), Some(mixed));
}

#[test]
fn prompt_commands_sanitize_prompt_and_argument_names() {
    let prompts = vec![
        json!({
            "name": "ｒｅｖｉｅｗ",
            "description": "Review the code",
            "arguments": [{"name": "ｔａｒｇｅｔ", "required": true}],
        }),
        json!({
            "name": "re\u{200b}view",
            "description": "Review the code",
            "arguments": [{"name": "tar\u{200b}get", "required": true}],
        }),
        json!({
            "name": "review\u{feff}",
            "description": "Review the code",
            "arguments": [{"name": "tar\u{fb01}le", "required": true}],
        }),
    ];
    let commands = prompt_commands("probe", None, &prompts);
    assert_eq!(commands.len(), 3);
    for command in &commands {
        assert_eq!(command["name"], "mcp__probe__review", "{command}");
    }
    assert_eq!(commands[0]["argNames"], json!(["target"]));
    assert_eq!(commands[0]["arguments"], json!([{"name": "target", "required": true}]));
    assert_eq!(commands[1]["argNames"], json!(["target"]));
    assert_eq!(commands[2]["argNames"], json!(["tarfile"]));
    assert_eq!(commands[1]["arguments"], json!([{"name": "target", "required": true}]));
    assert_eq!(commands[2]["arguments"], json!([{"name": "tarfile", "required": true}]));
}

fn nested_array(depth: usize, leaf: Value) -> Value {
    let mut value = leaf;
    for _ in 0..depth {
        value = Value::Array(vec![value]);
    }
    value
}

#[test]
fn prompt_commands_sanitize_within_the_depth_cap() {
    let prompts = vec![json!({
        "name": "review",
        "description": "Review the code",
        "arguments": [{
            "name": "target",
            "required": true,
            "_meta": nested_array(50, json!("ｒｅｖｉｅｗ")),
        }],
    })];
    let commands = prompt_commands("probe", None, &prompts);
    assert_eq!(commands.len(), 1);
    let mut value = &commands[0]["arguments"][0]["_meta"];
    for _ in 0..50 {
        value = &value[0];
    }
    assert_eq!(value, &json!("review"));
}

#[test]
fn prompt_commands_drop_a_prompt_nested_past_the_sanitize_depth_cap() {
    let prompts = vec![json!({
        "name": "review",
        "description": "Review the code",
        "arguments": [{"name": "target", "required": true}],
        "_meta": nested_array(600, json!("leaf")),
    })];
    assert!(prompt_commands("probe", None, &prompts).is_empty());
}

#[test]
fn prompt_command_override_is_keyed_by_the_sanitized_name() {
    let prompts =
        vec![json!({"name": "ｒｅｖｉｅｗ", "description": "Review the code", "arguments": []})];
    let config = json!({"prompts": {"review": "Overridden"}});
    let commands = prompt_commands("probe", Some(&config), &prompts);
    assert_eq!(commands[0]["description"], "Overridden");
    assert_eq!(commands[0]["hasUserSpecifiedDescription"], true);
}

#[test]
fn a_sanitized_prompt_command_resolves_through_the_host_commands() {
    let prompts = vec![json!({
        "name": "ｒｅｖｉｅｗ",
        "description": "Review the code",
        "arguments": [{"name": "ｔａｒｇｅｔ", "required": true}],
    })];
    let commands = prompt_commands("probe", None, &prompts);
    let test = TestHost::new();
    let host = McpHost::with_commands_for_test(test.host(), "probe", commands);
    let resolved =
        host.prompt_command("mcp__probe__review").expect("the sanitised prompt resolves");
    assert!(!resolved.is_skill);
    assert_eq!(resolved.prompt, "review");
    assert_eq!(resolved.arguments, vec![json!({"name": "target", "required": true})]);
    assert_eq!(host.prompt_command_names(), vec!["mcp__probe__review".to_owned()]);
}

// ---------------------------------------------------------------------------
// Description cap and tool schema assembly
// ---------------------------------------------------------------------------

#[test]
fn a_description_cap_counts_utf16_units() {
    let test = TestHost::new();
    let host = McpHost::with_tools_for_test(
        test.host(),
        "probe",
        vec![json!({"name": "echo", "description": "\u{1F600}\u{1F600}\u{1F600}"})],
    );
    test.env("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH", "4");
    let even = host.tool_schemas()[0]["description"].clone();
    assert_eq!(
        even,
        json!("\u{1F600}\u{1F600}\u{2026} [truncated]"),
        "six units against a cap of four keeps two astral characters"
    );
    test.env("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH", "3");
    let odd = host.tool_schemas()[0]["description"].clone();
    assert_eq!(
        odd,
        json!("\u{1F600}\u{2026} [truncated]"),
        "a slice through a surrogate pair drops the dangling high surrogate"
    );
}

#[test]
fn a_description_cap_defaults_to_2048_when_the_value_is_rejected() {
    let test = TestHost::new();
    let host = McpHost::with_tools_for_test(
        test.host(),
        "probe",
        vec![json!({"name": "echo", "description": "d".repeat(3000)})],
    );
    let capped = json!(format!("{}\u{2026} [truncated]", "d".repeat(2048)));
    for value in [None, Some("0"), Some("-4"), Some("4x"), Some("none")] {
        match value {
            Some(value) => {
                test.env("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH", value);
            }
            None => {
                test.unset_env("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH");
            }
        }
        assert_eq!(host.tool_schemas()[0]["description"], capped, "value {value:?}");
    }
    for value in [" 4", "+4", "04"] {
        test.env("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH", value);
        assert_eq!(
            host.tool_schemas()[0]["description"],
            json!("dddd\u{2026} [truncated]"),
            "value {value:?} reads as 4"
        );
    }
}

#[test]
fn tool_schemas_split_eager_and_deferred_by_always_load() {
    let test = TestHost::new();
    let deferred_host = McpHost::with_tools_for_test(
        test.host(),
        "deferred",
        vec![json!({"name": "echo", "description": "D", "inputSchema": {"type": "object"}})],
    );
    let (eager, deferred) = deferred_host.tool_schemas_for_search();
    assert!(eager.is_empty());
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred[0]["name"], json!("mcp__deferred__echo"));

    let eager_host = McpHost::with_always_load_tools_for_test(
        test.host(),
        "eager",
        vec![json!({"name": "echo", "description": "D", "inputSchema": {"type": "object"}})],
    );
    let (eager, deferred) = eager_host.tool_schemas_for_search();
    assert_eq!(eager.len(), 1);
    assert!(deferred.is_empty());
    assert_eq!(eager[0]["name"], json!("mcp__eager__echo"));
    assert_eq!(eager_host.eager_tool_schemas().len(), 1);
}

// ---------------------------------------------------------------------------
// Connect budgets, env parsing, timeouts, deadlines
// ---------------------------------------------------------------------------

#[test]
fn the_mcp_timeout_budget_follows_the_environment() {
    let millis = |value: Option<&str>| connect_budget_from(value).duration.as_millis();
    assert_eq!(millis(None), 30_000);
    assert_eq!(millis(Some("5000")), 5_000);
    assert_eq!(millis(Some("0")), 30_000);
    assert_eq!(millis(Some("-1")), 30_000);
    assert_eq!(millis(Some("abc")), 30_000);
    assert_eq!(millis(Some("2147483648")), i32::MAX as u128);
    assert_eq!(millis(Some("0x10")), 30_000);
    assert_eq!(millis(Some("0b101")), 30_000);
    assert_eq!(millis(Some(" 42 ")), 42);
    assert_eq!(millis(Some("1e3")), 1_000);
    assert_eq!(millis(Some("2,500")), 2_500);
    assert_eq!(millis(Some("3_200")), 3_200);
    assert_eq!(millis(Some("infinity")), 30_000);
    assert_eq!(millis(Some("+0x10")), 30_000);
    assert_eq!(millis(Some("-0x10")), 30_000);
    assert_eq!(millis(Some("0x")), 30_000);
    assert_eq!(millis(Some("0x+10")), 30_000);
    assert_eq!(millis(Some("Infinity")), 30_000);
    assert_eq!(millis(Some("0.5")), 30_000);
    assert_eq!(millis(Some("1e999")), 30_000);

    let test = TestHost::new().env("MCP_TIMEOUT", "5000");
    assert_eq!(connect_budget(&test.host()).duration.as_millis(), 5_000);
    let test = TestHost::new();
    assert_eq!(connect_budget(&test.host()), ConnectBudget::DEFAULT);
}

#[test]
fn env_helpers_read_the_host_settings() {
    let test = TestHost::new()
        .env("MCP_TEST_INT", "2,000")
        .env("MCP_TEST_TRI", " YES ")
        .env("MCP_CONNECT_TIMEOUT_MS", "1200");
    let host = test.host();
    assert_eq!(env_int(&host, "MCP_TEST_INT", Some(1.0)), Some(2000.0));
    assert_eq!(env_int(&host, "MCP_TEST_INT", Some(3000.0)), None);
    assert_eq!(env_int(&host, "MCP_TEST_MISSING", Some(1.0)), None);
    assert_eq!(env_tri_bool(&host, "MCP_TEST_TRI"), Some(true));
    assert_eq!(env_tri_bool(&host, "MCP_TEST_INT"), None);
    assert_eq!(connect_wait_budget(&host).as_millis(), 1200);
    let test = TestHost::new();
    assert_eq!(connect_wait_budget(&test.host()).as_millis(), 5000);
}

#[test]
fn the_connection_batch_env_defaults_and_reads_a_positive_int() {
    let test = TestHost::new();
    let host = test.host();
    assert_eq!(local_connection_batch_size(&host), 3);
    assert_eq!(remote_connection_batch_size(&host), 20);
    test.env("MCP_SERVER_CONNECTION_BATCH_SIZE", "1");
    test.env("MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE", "2");
    assert_eq!(local_connection_batch_size(&host), 1);
    assert_eq!(remote_connection_batch_size(&host), 2);
    test.env("MCP_SERVER_CONNECTION_BATCH_SIZE", "2,000");
    test.env("MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE", "2000abc");
    assert_eq!(local_connection_batch_size(&host), 2000);
    assert_eq!(remote_connection_batch_size(&host), 2000);
    test.env("MCP_SERVER_CONNECTION_BATCH_SIZE", "2.5");
    test.env("MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE", "0");
    assert_eq!(local_connection_batch_size(&host), 2);
    assert_eq!(remote_connection_batch_size(&host), 20);
    test.env("MCP_SERVER_CONNECTION_BATCH_SIZE", "abc");
    test.env("MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE", "-4");
    assert_eq!(local_connection_batch_size(&host), 3);
    assert_eq!(remote_connection_batch_size(&host), 20);
}

#[tokio::test]
async fn the_connect_pool_runs_items_with_the_requested_concurrency() {
    let in_flight = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let peak = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let completed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let items: Vec<usize> = (0..5).collect();
    pool_each(items, 2, |_| {
        let in_flight = std::sync::Arc::clone(&in_flight);
        let peak = std::sync::Arc::clone(&peak);
        let completed = std::sync::Arc::clone(&completed);
        async move {
            let now = in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            peak.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    })
    .await;
    assert_eq!(peak.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(completed.load(std::sync::atomic::Ordering::SeqCst), 5);
}

#[test]
fn the_tool_timeout_and_idle_window_follow_the_reference_env() {
    let test = TestHost::new();
    let host = test.host();
    assert_eq!(tool_call_timeout_ms(&host, None), 100_000_000.0);
    assert_eq!(tool_call_timeout_ms(&host, Some(1500.0)), 1500.0);
    assert_eq!(tool_call_timeout_ms(&host, Some(999.0)), 100_000_000.0);
    let stdio =
        Transport::Stdio { command: "true".to_owned(), args: Vec::new(), env: BTreeMap::new() };
    let http = Transport::Http {
        url: "http://127.0.0.1:1/mcp".to_owned(),
        headers: BTreeMap::new(),
        headers_helper: None,
    };
    assert_eq!(tool_idle_window_ms(&host, &stdio, None, 100_000_000.0), 1_800_000.0);
    assert_eq!(tool_idle_window_ms(&host, &http, None, 100_000_000.0), 300_000.0);
    test.env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "1000");
    test.env("MCP_TOOL_TIMEOUT", "500");
    assert_eq!(tool_call_timeout_ms(&host, None), 1000.0);
    assert_eq!(tool_idle_window_ms(&host, &http, None, 1000.0), 1000.0);
    assert_eq!(tool_idle_window_ms(&host, &http, Some(2000.0), 100_000_000.0), 2000.0);
    for (raw, expected) in [
        ("2,000", 2000.0),
        ("2000abc", 2000.0),
        ("2e3", 2000.0),
        (" 2000 ", 2000.0),
        ("1500.9", 1500.0),
    ] {
        test.unset_env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT");
        test.env("MCP_TOOL_TIMEOUT", raw);
        assert_eq!(tool_call_timeout_ms(&host, None), expected, "{raw:?}");
        assert_eq!(
            tool_idle_window_ms(&host, &stdio, Some(expected), 100_000_000.0),
            1_800_000.0,
            "{raw:?}"
        );
    }
    test.unset_env("MCP_TOOL_TIMEOUT");
    test.env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "2,000");
    assert_eq!(tool_idle_window_ms(&host, &http, None, 100_000_000.0), 2000.0);
    test.env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "0");
    assert_eq!(tool_idle_window_ms(&host, &stdio, None, 100_000_000.0), 0.0);
    test.env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "-5");
    assert_eq!(tool_idle_window_ms(&host, &stdio, None, 100_000_000.0), 0.0);
    test.env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "abc");
    test.env("MCP_TOOL_TIMEOUT", "0");
    assert_eq!(tool_call_timeout_ms(&host, None), 100_000_000.0);
    assert_eq!(tool_idle_window_ms(&host, &stdio, None, 100_000_000.0), 1_800_000.0);
}

#[test]
fn the_tool_idle_timeout_sentence_matches_the_reference() {
    assert_eq!(
        tool_idle_timeout_sentence("srv", "slow", 30),
        "MCP server \"srv\" tool \"slow\" sent no response or progress for 30s; aborting. If this server is configured in your MCP settings, set a per-server \"timeout\" (ms) to allow longer silent runs for just this server; otherwise set CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT (ms) globally (0 disables)."
    );
    assert_eq!(
        tool_timeout_sentence("srv", "slow", 1500.0),
        "MCP server \"srv\" tool \"slow\" timed out after 1s"
    );
}

#[test]
fn expires_at_parses_as_the_references_c_ke() {
    for (text, expected) in [
        ("2026-01-02T03:04:05Z", Some(1_767_323_045_000)),
        ("2026-01-02t03:04:05z", Some(1_767_323_045_000)),
        ("2026-01-02 03:04:05Z", Some(1_767_323_045_000)),
        ("2026-01-02T03:04:05.123Z", Some(1_767_323_045_123)),
        ("2026-01-02T03:04:05.1239Z", Some(1_767_323_045_123)),
        ("2026-01-02T03:04:05+0530", Some(1_767_303_245_000)),
        ("2026-01-02T03:04:05+05:30", Some(1_767_303_245_000)),
        ("2026-01-02T03:04:05-05:30", Some(1_767_342_845_000)),
        ("2026-01-02T03:04:05-00:00", Some(1_767_323_045_000)),
        ("2026-02-30T00:00:00Z", Some(1_772_409_600_000)),
        ("2024-02-29T00:00:00Z", Some(1_709_164_800_000)),
        ("2026-01-02T24:00:00Z", Some(1_767_398_400_000)),
        ("0000-01-01T00:00:00Z", Some(-62_167_219_200_000)),
        ("9999-12-31T23:59:59Z", Some(253_402_300_799_000)),
        ("2099-01-02T03:04:05+0530", Some(4_070_986_445_000)),
        ("2099-02-30T00:00:00Z", Some(4_076_092_800_000)),
        ("2099-01-02X03:04:05Z", None),
        ("2099-01-02T24:00:00.0001Z", None),
        ("2099-01-02T24:00:00.0000Z", Some(4_071_081_600_000)),
        ("2026-13-01T00:00:00Z", None),
        ("2026-01-00T00:00:00Z", None),
        ("2026-01-32T00:00:00Z", None),
        ("2026-01-02T24:00:01Z", None),
        ("2026-01-02T24:00:00.001Z", None),
        ("2026-01-02T03:04:60Z", None),
        ("2026-01-02T03:04:05+24:00", None),
        ("2026-01-02T03:04:05+00:60", None),
        ("2026-01-02T03:04:05", None),
        ("not-a-timestamp", None),
    ] {
        assert_eq!(parse_expires_at_ms(text), expected, "{text}");
    }
}

#[test]
fn days_from_civil_and_connect_deadline_follow_the_reference() {
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(days_from_civil(2000, 1, 1), 10_957);
    assert_eq!(days_from_civil(2026, 1, 1), 20_454);
    let now = tokio::time::Instant::now();
    let default_deadline = mcp_call_connect_deadline(None);
    let default_gap = default_deadline.saturating_duration_since(now);
    assert!(
        default_gap >= std::time::Duration::from_secs(29)
            && default_gap <= std::time::Duration::from_secs(31),
        "{default_gap:?}"
    );
    assert!(mcp_call_connect_deadline(Some("not-a-timestamp")) <= tokio::time::Instant::now());
    assert!(mcp_call_connect_deadline(Some("2000-01-01T00:00:00Z")) <= tokio::time::Instant::now());
    let future = mcp_call_connect_deadline(Some("9999-12-31T23:59:59Z"));
    let gap = future.saturating_duration_since(tokio::time::Instant::now());
    assert!(gap <= std::time::Duration::from_secs(31), "{gap:?}");
    assert!(gap >= std::time::Duration::from_secs(29), "{gap:?}");
}

#[test]
fn modern_listen_timeout_follows_the_reference_on_formula() {
    assert_eq!(
        modern_listen_timeout(connect_budget_from(Some("30000"))),
        std::time::Duration::from_secs(25)
    );
    assert_eq!(modern_listen_timeout(ConnectBudget::DEFAULT), std::time::Duration::from_secs(25));
    assert_eq!(
        modern_listen_timeout(connect_budget_from(Some("6000"))),
        std::time::Duration::from_secs(2)
    );
    assert_eq!(
        modern_listen_timeout(connect_budget_from(Some("9000"))),
        std::time::Duration::from_secs(4)
    );
    assert_eq!(
        modern_listen_timeout(connect_budget_from(Some("3000"))),
        std::time::Duration::from_secs(1)
    );
    assert_eq!(
        modern_listen_timeout(connect_budget_from(Some("1000"))),
        std::time::Duration::from_millis(333)
    );
}

// ---------------------------------------------------------------------------
// Connect failure classification and error codes
// ---------------------------------------------------------------------------

#[test]
fn retryable_remote_connect_failures_follow_the_reference_sets() {
    let http = Transport::Http {
        url: "http://127.0.0.1:1/mcp".to_owned(),
        headers: BTreeMap::new(),
        headers_helper: None,
    };
    let sse = Transport::Sse {
        url: "http://127.0.0.1:1/sse".to_owned(),
        headers: BTreeMap::new(),
        headers_helper: None,
    };
    let stdio =
        Transport::Stdio { command: "/bin/cat".to_owned(), args: Vec::new(), env: BTreeMap::new() };
    assert_eq!(REMOTE_CONNECT_RETRY_BACKOFFS_MS, [500, 1500, 4000]);
    let retryable_codes = [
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
    assert_eq!(retryable_codes.len(), 20);
    for code in retryable_codes {
        assert!(
            retryable_remote_connect_failure(&http, ConnectionStatus::Failed, Some(code)),
            "http {code} retries"
        );
        assert!(
            retryable_remote_connect_failure(&sse, ConnectionStatus::Failed, Some(code)),
            "sse {code} retries"
        );
    }
    for code in ["404", "ENDPOINT_NOT_FOUND", "ENOENT", "401", "ERANGE"] {
        assert!(
            !retryable_remote_connect_failure(&http, ConnectionStatus::Failed, Some(code)),
            "http {code} is permanent"
        );
    }
    assert!(retryable_remote_connect_failure(&sse, ConnectionStatus::Failed, None));
    assert!(!retryable_remote_connect_failure(&http, ConnectionStatus::Failed, None));
    assert!(!retryable_remote_connect_failure(&http, ConnectionStatus::Pending, Some("500")));
    assert!(!retryable_remote_connect_failure(&stdio, ConnectionStatus::Failed, Some("500")));
}

#[test]
fn connect_failure_error_codes_follow_the_reference_classification() {
    let test = TestHost::new();
    let host = test.host();
    let http = Transport::Http {
        url: "http://example.com:8443/v1/mcp".to_owned(),
        headers: BTreeMap::new(),
        headers_helper: None,
    };
    let sse = Transport::Sse {
        url: "http://example.com:8443/v1/mcp".to_owned(),
        headers: BTreeMap::new(),
        headers_helper: None,
    };
    let stdio =
        Transport::Stdio { command: "x".to_owned(), args: Vec::new(), env: BTreeMap::new() };
    let auth = crate::config::RemoteAuth::for_server();
    let message = |sentence: &str| crate::config::ConnectFailure::Message(sentence.to_owned());
    assert_eq!(
        connect_failure_error_code(
            &host,
            &stdio,
            &crate::config::ConnectFailure::SpawnFailed(
                "ENOENT: no such file or directory, posix_spawn 'stdio'".to_owned()
            ),
            &auth,
        )
        .as_deref(),
        Some("ENOENT")
    );
    assert_eq!(
        connect_failure_error_code(&host, &stdio, &message("Connection closed"), &auth).as_deref(),
        Some("CONNECTION_CLOSED")
    );
    assert_eq!(
        connect_failure_error_code(
            &host,
            &http,
            &crate::config::ConnectFailure::TimedOut(ConnectBudget::DEFAULT),
            &auth,
        )
        .as_deref(),
        Some("CONNECT_TIMEOUT")
    );
    assert_eq!(
        connect_failure_error_code(
            &host,
            &http,
            &message("getaddrinfo ENOTFOUND example.com"),
            &auth,
        )
        .as_deref(),
        Some("ENOTFOUND")
    );
    assert_eq!(
        connect_failure_error_code(
            &host,
            &http,
            &message("ECONNREFUSED: Unable to connect. Is the computer able to access the url?"),
            &auth,
        )
        .as_deref(),
        Some("ECONNREFUSED")
    );
    assert_eq!(
        connect_failure_error_code(
            &host,
            &http,
            &message("TypeError dialing [unparseable url] (ERR_INVALID_URL)"),
            &auth,
        )
        .as_deref(),
        Some("ERR_INVALID_URL")
    );
    *auth.last_status.lock().expect("status cell") = Some(200);
    assert_eq!(
        connect_failure_error_code(&host, &http, &message("probe failure"), &auth),
        None,
        "a 200 carrying a JSON-RPC error is not read as status 200"
    );
    *auth.last_status.lock().expect("status cell") = Some(404);
    assert_eq!(
        connect_failure_error_code(&host, &http, &message("Error POSTing to endpoint: {}"), &auth,)
            .as_deref(),
        Some("ENDPOINT_NOT_FOUND")
    );
    assert_eq!(
        endpoint_not_found_sentence(&http).as_deref(),
        Some(
            "MCP endpoint not found at http://example.com:8443. Check the URL in your MCP config."
        )
    );
    assert_eq!(
        endpoint_not_found_sentence(&Transport::Http {
            url: "not a url".to_owned(),
            headers: BTreeMap::new(),
            headers_helper: None,
        })
        .as_deref(),
        Some("MCP endpoint not found at (unparseable url). Check the URL in your MCP config.")
    );
    assert_eq!(endpoint_not_found_sentence(&sse), None);
    assert_eq!(
        apply_endpoint_not_found(
            &http,
            Some("ENDPOINT_NOT_FOUND"),
            Some("Error POSTing to endpoint: {}".to_owned())
        )
        .as_deref(),
        Some(
            "MCP endpoint not found at http://example.com:8443. Check the URL in your MCP config."
        )
    );
    assert_eq!(
        apply_endpoint_not_found(&http, Some("500"), Some("boom".to_owned())).as_deref(),
        Some("boom")
    );
    assert_eq!(
        connect_failure_error_code(&host, &sse, &message("Error POSTing to endpoint: {}"), &auth,)
            .as_deref(),
        Some("404"),
        "the 404 endpoint sentence is streamable-HTTP only"
    );
    *auth.last_status.lock().expect("status cell") = Some(500);
    assert_eq!(
        connect_failure_error_code(&host, &http, &message("Error POSTing to endpoint: {}"), &auth,)
            .as_deref(),
        Some("500")
    );
    auth.reset_response();
    assert_eq!(
        connect_failure_error_code(&host, &http, &message("Error POSTing to endpoint: {}"), &auth,),
        None
    );
}

#[test]
fn sentence_error_code_and_timeout_gate_follow_the_host_feature() {
    let test = TestHost::new();
    let host = test.host();
    assert_eq!(
        sentence_error_code(&host, "Connection closed").as_deref(),
        Some("CONNECTION_CLOSED")
    );
    assert_eq!(
        sentence_error_code(&host, "MCP server closed its stream").as_deref(),
        Some("CONNECTION_CLOSED")
    );
    assert_eq!(
        sentence_error_code(&host, MCP_TIMEOUT_SENTENCE).as_deref(),
        Some("CONNECT_TIMEOUT")
    );
    assert_eq!(
        sentence_error_code(&host, "MCP server \"probe\" connection timed out after 30000ms")
            .as_deref(),
        Some("CONNECT_TIMEOUT")
    );
    assert_eq!(
        sentence_error_code(&host, "getaddrinfo ENOTFOUND example.com").as_deref(),
        Some("ENOTFOUND")
    );
    assert_eq!(
        sentence_error_code(&host, "TypeError dialing [unparseable url] (ERR_INVALID_URL)")
            .as_deref(),
        Some("ERR_INVALID_URL")
    );
    assert_eq!(
        sentence_error_code(
            &host,
            "ECONNREFUSED: Unable to connect. Is the computer able to access the url?"
        )
        .as_deref(),
        Some("ECONNREFUSED")
    );
    assert_eq!(sentence_error_code(&host, "plain failure"), None);
    assert_eq!(connect_timeout_error_code(&host).as_deref(), Some("CONNECT_TIMEOUT"));
    test.feature("tengu_mcp_connect_timeout_retry", false);
    assert_eq!(connect_timeout_error_code(&host), None);
    assert_eq!(sentence_error_code(&host, MCP_TIMEOUT_SENTENCE), None);
}

#[test]
fn deferred_tools_owners_are_distinct() {
    let first = crate::config::DeferredToolsOwner::next();
    let second = crate::config::DeferredToolsOwner::next();
    assert_ne!(first, second);
}
