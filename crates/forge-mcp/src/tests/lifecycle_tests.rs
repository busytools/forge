//! Host-level lifecycle tests for `McpHost`: enabling/disabling, the toggle
//! and reconnect refusals, the clear-auth row statuses, project relocation and
//! the readiness/wait helpers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{McpHost, ProjectMcpFilters, relocate_load_outcome};
use crate::transport::{ConnectionStatus, McpServer, Transport};

use super::it_support::{stdio_spec, wait_until, wait_within};
use super::stdio_it::{BARRIER_STDIO_SERVER, GATED_INITIALIZE_STDIO_SERVER, STDIO_SERVER_IT};
use super::{TempDir, TestHost, python_server_command, test_server, write_python_server};

fn filters() -> ProjectMcpFilters {
    ProjectMcpFilters { user_source_enabled: false, source_enabled: true, disabled: Vec::new() }
}

fn remote_row(
    name: &str,
    source: &'static str,
    status: ConnectionStatus,
    config: Value,
) -> McpServer {
    let url =
        config.get("url").and_then(Value::as_str).unwrap_or("http://127.0.0.1:1/mcp").to_owned();
    let mut row = test_server(name, source, status, Vec::new());
    row.transport = Transport::Http { url, headers: BTreeMap::new(), headers_helper: None };
    row.dynamic_config = Some(crate::support::DeepJson::new(config.clone()));
    row.equality_config = Some(crate::support::DeepJson::new(config));
    row.config_type = Some("http".to_owned());
    row
}

fn row_error(host: &McpHost, name: &str) -> Option<String> {
    host.read_servers().iter().find(|row| row.name == name).and_then(|row| row.error.clone())
}

#[tokio::test]
async fn set_enabled_drops_tools_and_enable_reconnects() {
    let temp = TempDir::new("set-enabled");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = json!([{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}])
        .to_string();
    let test = TestHost::new();
    let spec = stdio_spec(
        "srv",
        "user",
        &script,
        &[("MCP_TEST_TOOLS", tools.as_str()), ("MCP_TEST_CAPABILITIES", "{\"tools\": {}}")],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    assert!(host.has_tool("mcp__srv__echo"));

    host.set_enabled("srv", false, "ua").await.expect("disable the server");
    assert_eq!(host.status_of("srv"), Some("disabled"));
    assert!(!host.has_tool("mcp__srv__echo"));
    assert!(host.tool_names().is_empty());

    Box::pin(wait_within("enable reconnect", host.set_enabled("srv", true, "ua")))
        .await
        .expect("enable the server");
    assert_eq!(host.status_of("srv"), Some("connected"));
    assert!(host.has_tool("mcp__srv__echo"));
    assert_eq!(
        host.set_enabled("ghost", false, "ua").await,
        Err("Server not found: ghost".to_owned())
    );
    assert_eq!(
        host.set_enabled("ghost", true, "ua").await,
        Err("Server not found: ghost".to_owned())
    );
}

#[test]
fn toggle_enable_refusal_checks_unknown_owner_config_and_policy() {
    let temp = TempDir::new("toggle-refusal");
    let cwd = temp.path().to_path_buf();
    temp.write(
        ".mcp.json",
        json!({"mcpServers": {
            "blocked": {"type": "http", "url": "http://blocked.example/mcp"},
            "unapproved": {"type": "http", "url": "http://unapproved.example/mcp"},
            "ok": {"type": "http", "url": "http://ok.example/mcp"},
        }})
        .to_string(),
    );
    let test =
        TestHost::new().settings_value(json!({"deniedMcpServers": [{"serverName": "blocked"}]}));
    let host = McpHost::new(test.host());
    let refusal = |name: &str| host.toggle_enable_refusal(name, &cwd, &cwd, None, &filters());
    assert_eq!(refusal("ghost"), Some("Server not found: ghost".to_owned()));
    assert_eq!(
        refusal("blocked"),
        Some("MCP server blocked is blocked by enterprise managed policy".to_owned())
    );
    assert_eq!(refusal("ok"), None);
    test.project_approved_for(&cwd, false);
    assert_eq!(
        refusal("unapproved"),
        Some("Server not found: unapproved".to_owned()),
        "an unapproved project entry resolves no owner config"
    );

    let live_test =
        TestHost::new().settings_value(json!({"deniedMcpServers": [{"serverName": "dyn"}]}));
    let live_host = McpHost::new(live_test.host());
    live_host.write_servers().push(remote_row(
        "dyn",
        "dynamic",
        ConnectionStatus::Connected,
        json!({"type": "http", "url": "http://dyn.example/mcp"}),
    ));
    assert_eq!(
        live_host.toggle_enable_refusal("dyn", &cwd, &cwd, None, &filters()),
        Some("MCP server dyn is blocked by enterprise managed policy".to_owned())
    );
}

#[test]
fn reconnect_refusal_orders_policy_disabled_and_project_approval() {
    let temp = TempDir::new("reconnect-refusal");
    let cwd = temp.path().to_path_buf();
    temp.write(
        ".mcp.json",
        json!({"mcpServers": {
            "configured": {"type": "http", "url": "http://configured.example/mcp"},
            "appr": {"type": "http", "url": "http://appr.example/mcp"},
        }})
        .to_string(),
    );
    let test = TestHost::new()
        .settings_value(json!({"deniedMcpServers": [{"serverName": "blocked"}]}))
        .disabled(["off"]);
    let host = McpHost::new(test.host());
    {
        let mut servers = host.write_servers();
        servers.push(remote_row(
            "blocked",
            "project",
            ConnectionStatus::Connected,
            json!({"type": "http", "url": "http://blocked.example/mcp"}),
        ));
        servers.push(remote_row(
            "off",
            "project",
            ConnectionStatus::Connected,
            json!({"type": "http", "url": "http://off.example/mcp"}),
        ));
        servers.push(remote_row(
            "appr",
            "project",
            ConnectionStatus::Connected,
            json!({"type": "http", "url": "http://appr.example/mcp"}),
        ));
    }
    let refusal = |name: &str| host.reconnect_refusal(name, &cwd, &cwd, None, &filters());
    assert_eq!(refusal("ghost"), None);
    assert_eq!(
        refusal("blocked"),
        Some("MCP server blocked is blocked by enterprise managed policy".to_owned())
    );
    assert_eq!(
        refusal("off"),
        Some(
            "MCP server off is disabled \u{2014} enable it (mcp_toggle) before reconnecting"
                .to_owned()
        )
    );
    let configured = host.reconnect_refusal("configured", &cwd, &cwd, None, &filters());
    assert_eq!(configured, None, "an approved unblocked configured server may reconnect");
    test.project_approved_for(&cwd, false);
    assert_eq!(
        refusal("appr"),
        Some(
            "MCP server appr is not approved for this project \u{2014} approve it in /mcp before reconnecting"
                .to_owned()
        )
    );

    let blocked_configured =
        TestHost::new().settings_value(json!({"deniedMcpServers": [{"serverName": "configured"}]}));
    let blocked_host = McpHost::new(blocked_configured.host());
    assert_eq!(
        blocked_host.reconnect_refusal("configured", &cwd, &cwd, None, &filters()),
        Some("MCP server configured is blocked by enterprise managed policy".to_owned())
    );
}

#[tokio::test]
async fn control_clear_auth_lands_failed_and_disabled_rows() {
    let temp = TempDir::new("clear-auth");
    let cwd = temp.path().to_path_buf();
    temp.write(
        ".mcp.json",
        json!({"mcpServers": {
            "blocked": {"type": "http", "url": "http://blocked.example/mcp"},
            "off": {"type": "http", "url": "http://off.example/mcp"},
            "appr": {"type": "http", "url": "http://appr.example/mcp"},
            "already-off": {"type": "http", "url": "http://already-off.example/mcp"},
        }})
        .to_string(),
    );
    let test = TestHost::new()
        .settings_value(json!({"deniedMcpServers": [{"serverName": "blocked"}]}))
        .disabled(["off"]);
    let host = McpHost::new(test.host());
    {
        let mut servers = host.write_servers();
        servers.push(remote_row(
            "blocked",
            "project",
            ConnectionStatus::Connected,
            json!({"type": "http", "url": "http://blocked.example/mcp"}),
        ));
        servers.push(remote_row(
            "off",
            "project",
            ConnectionStatus::Connected,
            json!({"type": "http", "url": "http://off.example/mcp"}),
        ));
        servers.push(remote_row(
            "appr",
            "project",
            ConnectionStatus::Connected,
            json!({"type": "http", "url": "http://appr.example/mcp"}),
        ));
        servers.push(remote_row(
            "gone",
            "project",
            ConnectionStatus::Connected,
            json!({"type": "http", "url": "http://gone.example/mcp"}),
        ));
        servers.push(remote_row(
            "already-off",
            "project",
            ConnectionStatus::Disabled,
            json!({"type": "http", "url": "http://already-off.example/mcp"}),
        ));
        servers.push(remote_row(
            "stdio-row",
            "dynamic",
            ConnectionStatus::Connected,
            json!({"type": "stdio", "command": "true"}),
        ));
        servers.push(remote_row(
            "untyped",
            "dynamic",
            ConnectionStatus::Connected,
            json!({"command": "true"}),
        ));
    }
    assert_eq!(
        host.control_clear_auth("ghost", &cwd, &cwd, None, &filters(), "ua").await,
        Err("Server not found: ghost".to_owned())
    );
    assert_eq!(
        host.control_clear_auth("stdio-row", &cwd, &cwd, None, &filters(), "ua").await,
        Err("Cannot clear auth for server type \"stdio\"".to_owned())
    );
    assert_eq!(
        host.control_clear_auth("untyped", &cwd, &cwd, None, &filters(), "ua").await,
        Err("Cannot clear auth for server type \"undefined\"".to_owned())
    );

    host.control_clear_auth("blocked", &cwd, &cwd, None, &filters(), "ua")
        .await
        .expect("blocked clear-auth lands a failed row");
    assert_eq!(host.status_of("blocked"), Some("failed"));
    assert_eq!(
        row_error(&host, "blocked").as_deref(),
        Some("Blocked by enterprise managed policy")
    );
    let failed = host.failed_tool_search_rows();
    assert_eq!(
        failed.iter().find(|row| row["name"] == json!("blocked")),
        Some(
            &json!({"name": "blocked", "errorCode": "POLICY_BLOCKED", "error": "Blocked by enterprise managed policy"})
        )
    );

    host.control_clear_auth("off", &cwd, &cwd, None, &filters(), "ua")
        .await
        .expect("disabled clear-auth lands a disabled row");
    assert_eq!(host.status_of("off"), Some("disabled"));
    assert_eq!(row_error(&host, "off"), None);

    host.control_clear_auth("already-off", &cwd, &cwd, None, &filters(), "ua")
        .await
        .expect("an already-disabled row stays disabled");
    assert_eq!(host.status_of("already-off"), Some("disabled"));
    assert_eq!(row_error(&host, "already-off"), None);

    host.control_clear_auth("gone", &cwd, &cwd, None, &filters(), "ua")
        .await
        .expect("an ownerless live row clears its auth");
    assert_eq!(host.status_of("gone"), Some("failed"));
    assert_eq!(row_error(&host, "gone").as_deref(), Some("Authentication cleared"));
    assert_eq!(
        host.failed_tool_search_rows().iter().find(|row| row["name"] == json!("gone")),
        Some(&json!({"name": "gone", "error": "Authentication cleared"}))
    );

    test.project_approved_for(&cwd, false);
    host.control_clear_auth("appr", &cwd, &cwd, None, &filters(), "ua")
        .await
        .expect("an unapproved project clear-auth lands a failed row");
    assert_eq!(host.status_of("appr"), Some("failed"));
    assert_eq!(
        row_error(&host, "appr").as_deref(),
        Some("Not approved for this project - approve it via /mcp first")
    );
    assert_eq!(
        host.failed_tool_search_rows().iter().find(|row| row["name"] == json!("appr")),
        Some(
            &json!({"name": "appr", "errorCode": "APPROVAL_REQUIRED", "error": "Not approved for this project - approve it via /mcp first"})
        )
    );
}

#[tokio::test]
async fn relocate_project_servers_drops_stale_project_and_previous_dynamic_rows() {
    let temp = TempDir::new("relocate-project");
    let new_cwd = temp.join("next");
    temp.write(
        "next/.mcp.json",
        json!({"mcpServers": {"merged": {"command": "false"}}}).to_string(),
    );
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    {
        let mut servers = host.write_servers();
        servers.push(test_server(
            "old-proj",
            "project",
            ConnectionStatus::Connected,
            vec![json!({"name": "x"})],
        ));
        servers.push(test_server(
            "prev-dyn",
            "dynamic",
            ConnectionStatus::Connected,
            vec![json!({"name": "y"})],
        ));
        servers.push(test_server(
            "stay-dyn",
            "dynamic",
            ConnectionStatus::Connected,
            vec![json!({"name": "z"})],
        ));
        servers.push(test_server(
            "keep-user",
            "user",
            ConnectionStatus::Connected,
            vec![json!({"name": "u"})],
        ));
    }
    let registered = host
        .relocate_project_servers(&new_cwd, None, &filters(), &["prev-dyn".to_owned()], "ua")
        .await;
    assert_eq!(registered, vec!["merged".to_owned()]);
    assert_eq!(host.status_of("old-proj"), None);
    assert_eq!(host.status_of("prev-dyn"), None);
    assert_eq!(host.status_of("stay-dyn"), Some("connected"));
    assert_eq!(host.status_of("keep-user"), Some("connected"));
    {
        let servers = host.read_servers();
        let merged = servers
            .iter()
            .find(|row| row.name == "merged")
            .expect("the new project server registers");
        assert_eq!(merged.source, "dynamic");
        assert_eq!(merged.status, ConnectionStatus::Failed);
        assert_eq!(merged.error.as_deref(), Some("Connection closed"));
        assert!(servers.iter().all(|row| row.name != "old-proj"));
    }
}

#[test]
fn startup_wait_budget_parses_the_env() {
    let absent = TestHost::new();
    assert_eq!(McpHost::startup_wait_budget(&absent.host()), None);
    let zero = TestHost::new().env("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", "0");
    assert_eq!(McpHost::startup_wait_budget(&zero.host()), Some(Duration::ZERO));
    let budget = TestHost::new().env("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", " 250 ");
    assert_eq!(McpHost::startup_wait_budget(&budget.host()), Some(Duration::from_millis(250)));
    let negative = TestHost::new().env("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", "-1");
    assert_eq!(McpHost::startup_wait_budget(&negative.host()), None);
    let text = TestHost::new().env("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", "abc");
    assert_eq!(McpHost::startup_wait_budget(&text.host()), None);
    let huge = TestHost::new().env("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", "1e300");
    assert_eq!(
        McpHost::startup_wait_budget(&huge.host()),
        Some(Duration::from_millis(u64::try_from(i32::MAX).expect("i32::MAX fits in u64")))
    );
    let infinite = TestHost::new().env("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", "inf");
    assert_eq!(McpHost::startup_wait_budget(&infinite.host()), None);
}

#[tokio::test]
async fn wait_ready_keeps_a_notify_that_lands_after_the_connected_check() {
    let test = TestHost::new();
    let host = Arc::new(McpHost::new(test.host()));
    let weak = Arc::downgrade(&host);
    *host.ready_wait_hook.lock().expect("hook lock") = Some(Box::new(move || {
        if let Some(host) = weak.upgrade() {
            host.connected.store(true, Ordering::SeqCst);
            host.ready.notify_waiters();
        }
    }));
    tokio::time::timeout(Duration::from_secs(2), host.wait_ready())
        .await
        .expect("a mark_connected after the check must still wake the waiter");
}

#[tokio::test]
async fn wait_first_turn_ready_keeps_a_notify_that_lands_after_the_connected_check() {
    let test = TestHost::new().env("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", "5000");
    let host = Arc::new(McpHost::new(test.host()));
    let weak = Arc::downgrade(&host);
    *host.ready_wait_hook.lock().expect("hook lock") = Some(Box::new(move || {
        if let Some(host) = weak.upgrade() {
            host.connected.store(true, Ordering::SeqCst);
            host.ready.notify_waiters();
        }
    }));
    tokio::time::timeout(Duration::from_secs(2), host.wait_first_turn_ready())
        .await
        .expect("a mark_connected after the check must still wake the waiter");
}

#[tokio::test]
async fn wait_first_turn_ready_does_not_overflow_on_an_extreme_startup_wait() {
    let test = TestHost::new().env("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", "1e300");
    let host = McpHost::new(test.host());
    host.connected.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(1), host.wait_first_turn_ready())
        .await
        .expect("an extreme startup wait must not overflow the deadline");
    let deadline = *host.prewait_deadline.get().expect("the prewait deadline is fixed");
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let clamped = Duration::from_millis(u64::try_from(i32::MAX).expect("i32::MAX fits in u64"));
    assert!(remaining <= clamped, "the deadline must use the clamped budget, {remaining:?} left");
}

#[tokio::test]
async fn relocate_project_servers_does_not_dial_unapproved_project_servers() {
    let temp = TempDir::new("relocate-unapproved");
    let cwd = temp.join("next");
    let marker = temp.join("spawned");
    let project_text = json!({"mcpServers": {
        "proj": {
            "type": "stdio",
            "command": "/bin/sh",
            "args": ["-c", format!("touch '{}'", marker.display())],
        }
    }})
    .to_string();
    let test = TestHost::new()
        .project_approved_for(&cwd, false)
        .config_text(&cwd.join(".mcp.json"), &project_text);
    let host = McpHost::new(test.host());
    let registered = Box::pin(wait_within(
        "relocate unapproved",
        host.relocate_project_servers(&cwd, None, &filters(), &[], "ua"),
    ))
    .await;
    assert!(registered.is_empty(), "no unapproved project server registers");
    assert_eq!(host.status_of("proj"), None, "no unapproved project server is dialled");
    assert!(!marker.exists(), "the unapproved project command is never spawned");
    test.project_approved_for(&cwd, true);
    let registered = Box::pin(wait_within(
        "relocate approved",
        host.relocate_project_servers(&cwd, None, &filters(), &[], "ua"),
    ))
    .await;
    assert_eq!(registered, vec!["proj".to_owned()]);
    assert!(host.status_of("proj").is_some(), "the approved project server is dialled");
    assert!(marker.exists(), "the approved project command is spawned");
}

#[tokio::test]
async fn relocate_project_servers_dials_project_servers_concurrently() {
    let temp = TempDir::new("relocate-concurrent");
    let script = write_python_server(temp.path(), BARRIER_STDIO_SERVER);
    let (command, args) = python_server_command(&script);
    let marker_alpha = temp.join("alpha.ready");
    let marker_beta = temp.join("beta.ready");
    let config = |marker: &std::path::Path, peer: &std::path::Path| {
        json!({
            "type": "stdio",
            "command": command.clone(),
            "args": args.clone(),
            "env": {
                "MCP_TEST_BARRIER_MARKER": marker.to_string_lossy(),
                "MCP_TEST_BARRIER_PEER": peer.to_string_lossy(),
            },
        })
    };
    temp.write(
        ".mcp.json",
        json!({"mcpServers": {
            "alpha": config(&marker_alpha, &marker_beta),
            "beta": config(&marker_beta, &marker_alpha),
        }})
        .to_string(),
    );
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    let cwd = temp.path().to_path_buf();
    let started = std::time::Instant::now();
    let registered = Box::pin(wait_within(
        "concurrent relocate",
        host.relocate_project_servers(&cwd, None, &filters(), &[], "ua"),
    ))
    .await;
    let elapsed = started.elapsed();
    assert_eq!(registered, vec!["alpha".to_owned(), "beta".to_owned()]);
    assert_eq!(host.status_of("alpha"), Some("connected"));
    assert_eq!(host.status_of("beta"), Some("connected"));
    assert!(
        elapsed < Duration::from_secs(4),
        "the barrier servers must dial concurrently, took {elapsed:?}"
    );
}

#[tokio::test]
async fn relocate_project_servers_lands_each_row_as_its_dial_settles() {
    let temp = TempDir::new("relocate-incremental");
    let slow_script = write_python_server(temp.path(), GATED_INITIALIZE_STDIO_SERVER);
    let fast_script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let (slow_command, slow_args) = python_server_command(&slow_script);
    let (fast_command, fast_args) = python_server_command(&fast_script);
    let release = temp.join("release-slow");
    let tools = json!([{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}])
        .to_string();
    let fast = json!({
        "type": "stdio",
        "command": fast_command,
        "args": fast_args,
        "env": {
            "MCP_TEST_TOOLS": tools,
            "MCP_TEST_CAPABILITIES": "{\"tools\": {}}",
        },
    });
    let slow = json!({
        "type": "stdio",
        "command": slow_command,
        "args": slow_args,
        "env": {
            "MCP_TEST_RELEASE_FILE": release.to_string_lossy(),
            "MCP_TEST_RELEASE_TIMEOUT_MS": "10000",
        },
    });
    temp.write(".mcp.json", json!({"mcpServers": {"a-slow": slow, "b-fast": fast}}).to_string());
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    let cwd = temp.path().to_path_buf();
    let filters = filters();
    let (registered, ()) =
        tokio::join!(host.relocate_project_servers(&cwd, None, &filters, &[], "ua"), async {
            wait_until("the later server row before the earlier slow dial settles", || {
                host.status_of("b-fast") == Some("connected")
            })
            .await;
            assert_eq!(host.status_of("a-slow"), None, "the slow row waits for its dial");
            assert!(host.has_tool("mcp__b-fast__echo"), "the fast tools are advertised already");
            assert!(host.is_connecting("a-slow"), "the slow dial is still in flight");
            assert!(!host.is_connecting("b-fast"), "the fast connect mark drops with its row");
            std::fs::write(&release, "go").expect("release the slow dial");
        },);
    assert_eq!(registered, vec!["a-slow".to_owned(), "b-fast".to_owned()]);
    assert_eq!(host.status_of("a-slow"), Some("connected"));
    assert_eq!(host.status_of("b-fast"), Some("connected"));
    let names: Vec<String> = host.read_servers().iter().map(|server| server.name.clone()).collect();
    assert_eq!(names, vec!["a-slow".to_owned(), "b-fast".to_owned()]);
}

#[tokio::test]
async fn relocate_load_failures_report_the_cwd_and_cause_to_stderr() {
    let temp = TempDir::new("relocate-stderr");
    let cwd = temp.path().to_path_buf();
    let test = TestHost::new();
    let host = test.host();
    assert!(relocate_load_outcome(&host, &cwd, Ok(Ok(Vec::new()))).is_some());
    assert!(test.stderr_lines().is_empty(), "a clean load writes no stderr line");

    assert!(relocate_load_outcome(&host, &cwd, Ok(Err("broken load".to_owned()))).is_none());
    let task = tokio::spawn(async {
        std::future::pending::<()>().await;
    });
    task.abort();
    let join_error = task.await.expect_err("an aborted load task yields a JoinError");
    let join_cause = join_error.to_string();
    assert!(relocate_load_outcome(&host, &cwd, Err(join_error)).is_none());

    let lines = test.stderr_lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let shown = cwd.display().to_string();
    assert!(lines[0].contains(&shown), "{:?} names the cwd", lines[0]);
    assert!(lines[0].contains("broken load"), "{:?} names the load cause", lines[0]);
    assert!(lines[1].contains(&shown), "{:?} names the cwd", lines[1]);
    assert!(lines[1].contains(&join_cause), "{:?} names the join cause {join_cause:?}", lines[1]);
}

fn launch_server(
    label: &str,
    env: Option<(&str, &str)>,
    always_load: bool,
) -> (TempDir, Arc<McpHost>, Arc<AtomicBool>) {
    let temp = TempDir::new(label);
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = json!([{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}])
        .to_string();
    let test = TestHost::new();
    if let Some((name, value)) = env {
        test.env(name, value);
    }
    let mut spec = stdio_spec(
        "srv",
        "project",
        &script,
        &[("MCP_TEST_TOOLS", tools.as_str()), ("MCP_TEST_CAPABILITIES", "{\"tools\": {}}")],
    );
    spec.always_load = always_load;
    let ready = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ready);
    let host = McpHost::launch(test.host(), vec![spec], "ua", Vec::new(), move || {
        flag.store(true, Ordering::SeqCst);
    });
    (temp, host, ready)
}

#[tokio::test]
async fn wait_first_turn_ready_skips_a_deferrable_server_and_wait_ready_awaits_it() {
    let (_temp, host, ready) = launch_server("wait-ready", None, false);
    assert_eq!(host.status_of("srv"), Some("pending"));
    assert!(!ready.load(Ordering::SeqCst));
    host.begin_startup_connects();
    host.wait_first_turn_ready().await;
    assert_eq!(host.status_of("srv"), Some("pending"));
    assert!(!ready.load(Ordering::SeqCst));
    Box::pin(wait_within("wait_ready", host.wait_ready())).await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    assert!(ready.load(Ordering::SeqCst));
    assert_eq!(host.tool_names(), vec!["mcp__srv__echo".to_owned()]);
}

#[tokio::test]
async fn wait_first_turn_ready_awaits_blocking_always_load_and_startup_wait_servers() {
    for (label, env, always_load) in [
        ("first-turn-blocking", Some(("MCP_CONNECTION_NONBLOCKING", "false")), false),
        ("first-turn-always-load", None, true),
        ("first-turn-startup-wait", Some(("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", "5000")), false),
    ] {
        let (_temp, host, ready) = launch_server(label, env, always_load);
        host.begin_startup_connects();
        Box::pin(wait_within(label, host.wait_first_turn_ready())).await;
        assert_eq!(host.status_of("srv"), Some("connected"), "{label}");
        assert!(ready.load(Ordering::SeqCst), "{label}");
        assert_eq!(host.tool_names(), vec!["mcp__srv__echo".to_owned()], "{label}");
    }
}
