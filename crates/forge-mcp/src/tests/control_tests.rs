//! Ported unit tests for `control.rs` and the staged/control sanitizers:
//! control text sanitization, display names, headersHelper environment
//! scrubbing and index URL sanitization, the trailing XML strip, tool wire
//! names, tool display metadata and hook attribution.

use serde_json::{Value, json};

use crate::config::{HeadersHelper, McpHost};
use crate::control::staged::{
    control_display_name, control_sanitize, display_forbidden, utf16_prefix,
};
use crate::control::{
    INDEX_INVALID, IndexSanitized, IndexText, SCRUBBED_ENV_NAMES, call_arguments, collapse_spaces,
    decode_uri_component, derived_index_origin, display_text, equals_url_prefix, has_scheme,
    helper_answer, helper_env_from, helper_env_from_os, helper_headers, helper_scrubbed,
    index_derivative, index_family, index_target_set, index_url_text,
    mcp_trailing_xml_strip_enabled, sanitize_index_value, split_keeping_separators, strip_format,
    strip_trailing_xml_tags,
};
use crate::resources::{
    RESOURCE_TOOL_NAMES, refresh_mcp_tools_schema, wait_for_mcp_servers_schema,
};
use crate::transport::ConnectionStatus;

use super::it_support::{stdio_spec, wait_within};
use super::{TempDir, TestHost, test_server, write_python_server};

fn helper(command: &str) -> HeadersHelper {
    HeadersHelper { command: command.to_owned(), scrub: true, refusal: None }
}

/// A stdio MCP server that reads its `tools/list` answer from
/// `MCP_TEST_TOOLS_FILE` on every call, so a refresh sees changed tools.
const STDIO_REFRESH_SERVER: &str = r#"import json
import os
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


tools_file = os.environ["MCP_TEST_TOOLS_FILE"]

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "refreshmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        with open(tools_file, encoding="utf-8") as handle:
            tools = json.load(handle)
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": tools}})
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio MCP server whose first `tools/list` lists two tools and whose
/// second `tools/list` fails with a JSON-RPC error, for the refresh failure
/// path.
const STDIO_REFRESH_FAIL_SERVER: &str = r#"import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


calls = 0

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "refreshfailmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        calls += 1
        if calls == 1:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "tools": [
                            {
                                "name": "alpha",
                                "description": "Alpha",
                                "inputSchema": {"type": "object"},
                            },
                            {
                                "name": "gone",
                                "description": "Gone",
                                "inputSchema": {"type": "object"},
                            },
                        ]
                    },
                }
            )
        else:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "error": {
                        "code": -32601,
                        "message": "tools/list failed on refresh",
                    },
                }
            )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

#[test]
fn control_sanitize_and_display_name_follow_qt_and_dr() {
    assert_eq!(control_sanitize("a\u{200b}b\nc"), "abc");
    assert_eq!(control_sanitize(&"x".repeat(1100)).encode_utf16().count(), 1024);
    assert_eq!(control_display_name("x<y>\"z;'q"), "x y z q");
    assert_eq!(control_display_name(&"a".repeat(70)), format!("{}\u{2026}", "a".repeat(64)));
    assert_eq!(control_display_name("probe"), "probe");
    assert_eq!(crate::call::cancelled_message("a\u{200b}b"), "mcp_call cancelled by client: ab");
    assert_eq!(utf16_prefix("abc", 2), "ab");
    assert_eq!(utf16_prefix("\u{1F600}", 1), "");
    assert_eq!(utf16_prefix("a\u{1F600}b", 3), "a\u{1F600}");
    assert!(display_forbidden('<'));
    assert!(!display_forbidden('a'));
    assert!(!display_forbidden('\u{200b}'), "invisible glyphs are handled separately");
}

#[test]
fn display_text_strips_unassigned_code_points() {
    assert_eq!(display_text("a\u{0378}b"), "ab");
    assert_eq!(display_text("a\u{fdd0}b"), "ab");
    assert_eq!(display_text("  a\u{0378}\u{200b}\u{e000}  b  "), "a b");
    assert_eq!(display_text("caf\u{e9}  \u{4e2d}"), "caf\u{e9} \u{4e2d}");
    assert_eq!(strip_format("a\u{200b}b"), "ab");
    assert_eq!(collapse_spaces("  a \n b  "), "a b");
}

#[test]
fn the_headers_helper_environment_is_scrubbed_and_respelled() {
    let base = vec![
        ("ANTHROPIC_API_KEY".to_owned(), "sk".to_owned()),
        ("MY_RANDOM_TOKEN".to_owned(), "tok".to_owned()),
        ("AWS_SECRET_ACCESS_KEY".to_owned(), "aws".to_owned()),
        ("DB_PASSWORD".to_owned(), "pw".to_owned()),
        ("INPUT_ANTHROPIC_API_KEY".to_owned(), "iak".to_owned()),
        ("ALL_INPUTS".to_owned(), "ai".to_owned()),
        ("SHORT_SECRET".to_owned(), "ab".to_owned()),
        ("LONG_SECRET".to_owned(), "abc".to_owned()),
        ("AUTH0_DOMAIN".to_owned(), "ad".to_owned()),
        ("NORMAL_VAR".to_owned(), "normal".to_owned()),
        ("INPUT_SOMETHING".to_owned(), "input".to_owned()),
        ("HTTPS_PROXY".to_owned(), "http://user:pass@proxy:8080".to_owned()),
        ("PIP_EXTRA_INDEX_URL".to_owned(), "https://user:pass@example.com/simple".to_owned()),
        ("NPM_CONFIG_REGISTRY".to_owned(), "https://user:pass@npm.example".to_owned()),
    ];
    let env: std::collections::BTreeMap<String, String> =
        helper_env_from(base, "abcab", "http://127.0.0.1:1/mcp", true).into_iter().collect();
    for scrubbed in [
        "ANTHROPIC_API_KEY",
        "MY_RANDOM_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "DB_PASSWORD",
        "INPUT_ANTHROPIC_API_KEY",
        "ALL_INPUTS",
    ] {
        assert!(!env.contains_key(scrubbed), "{scrubbed} is scrubbed");
    }
    for kept in ["AUTH0_DOMAIN", "NORMAL_VAR", "INPUT_SOMETHING"] {
        assert!(env.contains_key(kept), "{kept} stays");
    }
    assert_eq!(env["HTTPS_PROXY"], "http://user:pass@proxy:8080");
    assert_eq!(env["PIP_EXTRA_INDEX_URL"], "https://example.com/simple");
    assert_eq!(env["PIP_INDEX_URL"], "https://example.com/");
    assert_eq!(env["NPM_CONFIG_REGISTRY"], "https://npm.example/");
    assert_eq!(env["CLAUDE_CODE_MCP_SERVER_NAME"], "REDACTEDREDACTED");
    assert_eq!(env["CLAUDE_CODE_MCP_SERVER_URL"], "http://127.0.0.1:1/mcp");
}

#[test]
fn helper_scrubbing_names_follow_the_reference_list() {
    assert_eq!(SCRUBBED_ENV_NAMES.len(), 15);
    for name in [
        "ANTHROPIC_API_KEY",
        "MY_RANDOM_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "DB_PASSWORD",
        "SESSION_KEY",
        "INPUT_ANTHROPIC_API_KEY",
        "INPUT_GH_TOKEN",
        "ALL_INPUTS",
    ] {
        assert!(helper_scrubbed(name), "{name} is scrubbed");
    }
    for name in ["NORMAL_VAR", "INPUT_SOMETHING", "AUTH0_DOMAIN", "HTTPS_PROXY"] {
        assert!(!helper_scrubbed(name), "{name} stays");
    }
    assert!(helper_scrubbed("GITHUB_TOKEN"), "an explicitly listed credential name is scrubbed");
}

#[test]
fn helper_env_from_os_applies_child_entries_and_markers() {
    let test = TestHost::new()
        .process_env("ANTHROPIC_API_KEY", "sk")
        .process_env("NORMAL", "value")
        .child_env("ONLY_CHILD", "child")
        .child_env("MARKED", "marker")
        .child_marker("MARKED");
    let host = test.host();
    let scrubbed: std::collections::BTreeMap<String, String> =
        helper_env_from_os(&host, "srv", "http://x/mcp", true).into_iter().collect();
    assert!(!scrubbed.contains_key("ANTHROPIC_API_KEY"));
    assert!(!scrubbed.contains_key("MARKED"), "a child-only marker is excluded");
    assert_eq!(scrubbed["ONLY_CHILD"], "child");
    assert_eq!(scrubbed["NORMAL"], "value");
    assert_eq!(scrubbed["CLAUDE_CODE_MCP_SERVER_NAME"], "srv");
    let kept: std::collections::BTreeMap<String, String> =
        helper_env_from_os(&host, "srv", "http://x/mcp", false).into_iter().collect();
    assert_eq!(kept["ANTHROPIC_API_KEY"], "sk");
    assert_eq!(kept["ONLY_CHILD"], "child");
    assert!(!kept.contains_key("MARKED"), "the marker filter applies regardless of scrub");
}

#[test]
fn the_index_sanitizer_matches_the_measured_cells() {
    let cases = [
        (
            "PIP_INDEX_URL",
            "https://user:pass@example.com/simple",
            "https://example.com/simple",
            false,
        ),
        (
            "PIP_EXTRA_INDEX_URL",
            "https://user:pass@extra.example/simple",
            "https://extra.example/simple",
            true,
        ),
        (
            "PIP_FIND_LINKS",
            "https://user:pass@links.example/simple",
            "https://links.example/simple",
            true,
        ),
        (
            "NPM_CONFIG_REGISTRY",
            "https://user:pass@registry.example/",
            "https://registry.example/",
            false,
        ),
        ("YARN_REGISTRY", "https://user:pass@yarn.example/", "https://yarn.example/", false),
        ("UV_INDEX", "https://user:pass@uv.example/simple", "https://uv.example/simple", true),
        (
            "UV_DEFAULT_INDEX",
            "https://user:pass@uv2.example/simple",
            "https://uv2.example/simple",
            false,
        ),
        (
            "CARGO_REGISTRIES_MYREG_INDEX",
            "https://user:pass@crates.example/index",
            "https://crates.example/index",
            false,
        ),
        (
            "POETRY_REPOSITORIES_INTERNAL_URL",
            "https://user:pass@poetry.example/simple",
            "https://poetry.example/simple",
            false,
        ),
        ("GOPROXY", "https://user:pass@proxy.example,direct", "off", true),
        ("GOPROXY", "https://proxy.example,direct", "https://proxy.example/,direct", false),
        ("PIP_INDEX_URL", "https://example.com/simple", "https://example.com/simple", false),
    ];
    for (name, raw, expected, cut) in cases {
        let sanitized = sanitize_index_value(name, raw);
        assert_eq!(sanitized.value, expected, "{name} {raw}");
        assert_eq!(sanitized.cut, cut, "{name} {raw}");
    }
    assert_eq!(derived_index_origin("https://extra.example/simple"), "https://extra.example/");
    assert!(index_family("CARGO_REGISTRIES_X_INDEX"));
    assert!(index_family("NPM_CONFIG_@SCOPE:REGISTRY"));
    assert!(index_family("INPUT_PIP_INDEX_URL"));
    assert!(!index_family("RANDOM_URL"));
    assert_eq!(index_derivative("PIP_EXTRA_INDEX_URL"), Some("PIP_INDEX_URL"));
    assert_eq!(index_derivative("UV_INDEX"), Some("UV_DEFAULT_INDEX"));
    assert_eq!(index_derivative("PIP_INDEX_URL"), None);
    assert!(index_target_set(&["PIP_INDEX_URL".to_owned()], "PIP_INDEX_URL"));
    assert!(index_target_set(&["UV_INDEX_URL".to_owned()], "UV_DEFAULT_INDEX"));
    assert!(!index_target_set(&["OTHER".to_owned()], "PIP_INDEX_URL"));
}

#[test]
fn index_url_and_uri_helpers_follow_the_reference() {
    let sanitized: IndexSanitized = sanitize_index_value("PIP_INDEX_URL", "  ");
    assert_eq!(sanitized.value, "  ");
    assert!(!sanitized.cut);
    let text: IndexText = index_url_text("https://user:pass@example.com/simple");
    assert_eq!(text.text, "https://example.com/simple");
    assert!(text.stripped);
    assert!(!text.cut);
    let cut = index_url_text("https://example.com/simple?redirect=https://user:pass@example.com");
    assert!(cut.cut);
    assert_eq!(cut.text, "https://example.com/simple");
    assert_eq!(decode_uri_component("a%20b"), "a b");
    assert_eq!(decode_uri_component("%ZZ"), "%ZZ");
    assert_eq!(decode_uri_component("%E9"), "%E9");
    assert_eq!(equals_url_prefix("NAME=https://x"), "NAME=");
    assert_eq!(equals_url_prefix("https://x"), "");
    assert!(has_scheme("https://x"));
    assert!(has_scheme("git+https://x"));
    assert!(!has_scheme("//x"));
    assert_eq!(split_keeping_separators("a, b|c", r"\s*[,|]\s*"), vec!["a", ", ", "b", "|", "c"]);
    assert_eq!(INDEX_INVALID, "http://index.invalid/");
}

#[test]
fn helper_answer_accepts_only_a_string_map_and_reports_a_too_deep_refusal() {
    let test = TestHost::new();
    let host = test.host();
    assert!(helper_answer(&host, "srv", b"").is_none());
    assert_eq!(helper_answer(&host, "srv", b"{}"), Some(json!({})));
    assert_eq!(helper_answer(&host, "srv", b"{\"X\":\"y\"}"), Some(json!({"X": "y"})));
    assert!(helper_answer(&host, "srv", b"{\"X\":1}").is_none());
    assert!(helper_answer(&host, "srv", b"{\"X\":\"y\",\"Z\":null}").is_none());
    assert!(helper_answer(&host, "srv", b"not json").is_none());
    assert!(helper_answer(&host, "srv", b"[]").is_none());
    assert!(test.stderr_lines().is_empty());
    let deep = format!("{{\"header\":{}{}}}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(helper_answer(&host, "srv", deep.as_bytes()).is_none());
    assert_eq!(
        test.stderr_lines(),
        vec![format!(
            "MCP server srv: dropped a JSON payload nested deeper than {} levels",
            crate::support::JSON_MAX_DEPTH
        )]
    );
}

#[tokio::test]
async fn helper_headers_refuses_user_config_references_and_refused_sources() {
    let static_headers = std::collections::BTreeMap::from([("A".to_owned(), "b".to_owned())]);
    let test = TestHost::new();
    let host = test.host();
    let headers = helper_headers(
        &host,
        "srv",
        "http://x/mcp",
        &static_headers,
        Some(&helper("node helper.mjs ${user_config.token}")),
    )
    .await;
    assert_eq!(headers.expect("the connect continues"), static_headers);
    let refused = HeadersHelper {
        refusal: Some("this workspace has no persisted trust".to_owned()),
        ..helper("printf '{\"X\": \"y\"}'")
    };
    let headers =
        helper_headers(&host, "srv", "http://x/mcp", &static_headers, Some(&refused)).await;
    assert_eq!(headers.expect("a refused helper does not run"), static_headers);
    assert_eq!(test.stderr_lines(), vec!["this workspace has no persisted trust".to_owned()]);
    let base = vec![("ANTHROPIC_API_KEY".to_owned(), "sk".to_owned())];
    let scrubbed: std::collections::BTreeMap<String, String> =
        helper_env_from(base.clone(), "srv", "u", true).into_iter().collect();
    assert!(!scrubbed.contains_key("ANTHROPIC_API_KEY"));
    let kept: std::collections::BTreeMap<String, String> =
        helper_env_from(base, "srv", "u", false).into_iter().collect();
    assert_eq!(kept["ANTHROPIC_API_KEY"], "sk", "a user-source helper is not scrubbed");
}

#[tokio::test]
async fn helper_headers_runs_a_script_helper_and_a_failing_script_keeps_static_headers() {
    let temp = TempDir::new("headers-helper");
    let working = temp.write("headers.sh", "printf '{\"X\":\"1\"}'\n");
    let failing = temp.write("fail.sh", "echo helper-failed >&2\nexit 1\n");
    let static_headers = std::collections::BTreeMap::from([
        ("X".to_owned(), "static".to_owned()),
        ("Y".to_owned(), "kept".to_owned()),
    ]);
    let test = TestHost::new();
    let host = test.host();
    let headers = helper_headers(
        &host,
        "srv",
        "http://x/mcp",
        &static_headers,
        Some(&helper(&format!("sh '{}'", working.display()))),
    )
    .await
    .expect("the helper answer merges");
    assert_eq!(
        headers,
        std::collections::BTreeMap::from([
            ("X".to_owned(), "1".to_owned()),
            ("Y".to_owned(), "kept".to_owned()),
        ]),
        "the helper value wins over the static header and the other static header stays"
    );
    let headers = helper_headers(
        &host,
        "srv",
        "http://x/mcp",
        &static_headers,
        Some(&helper(&format!("sh '{}'", failing.display()))),
    )
    .await
    .expect("a fast helper failure connects on the static headers");
    assert_eq!(headers, static_headers);
    assert!(
        test.stderr_lines().is_empty(),
        "a failed helper stays silent: {:?}",
        test.stderr_lines()
    );
}

#[test]
fn the_glue_tool_schemas_pin_their_names_and_shapes() {
    let without_resources = McpHost::new(TestHost::new().host());
    assert!(without_resources.resource_tool_schemas().is_empty());
    let tools_only = McpHost::with_tools_for_test(
        TestHost::new().host(),
        "tools",
        vec![json!({"name": "echo", "description": "Echo"})],
    );
    assert!(!tools_only.resources_available(), "a tools-only server has no resources capability");
    assert!(
        tools_only.resource_tool_schemas().is_empty(),
        "a tools-only server does not advertise the resource tool schemas"
    );
    assert!(tools_only.resource_tool_names().is_empty());
    let with_resources = McpHost::with_resources_for_test(TestHost::new().host(), "res");
    let schemas = with_resources.resource_tool_schemas();
    let names: Vec<&str> =
        schemas.iter().filter_map(|schema| schema.get("name").and_then(Value::as_str)).collect();
    assert_eq!(names, RESOURCE_TOOL_NAMES);
    let property_shapes: Vec<Value> = schemas
        .iter()
        .map(|schema| {
            let input = &schema["input_schema"];
            let mut properties = serde_json::Map::new();
            for (name, property) in input["properties"].as_object().expect("properties object") {
                properties.insert(name.clone(), json!({"type": property["type"]}));
            }
            json!({
                "type": input["type"],
                "properties": properties,
                "required": input.get("required").cloned().unwrap_or(Value::Null),
                "additionalProperties": input["additionalProperties"],
            })
        })
        .collect();
    assert_eq!(
        property_shapes,
        vec![
            json!({
                "type": "object",
                "properties": {"server": {"type": "string"}},
                "required": null,
                "additionalProperties": false,
            }),
            json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string"},
                    "uri": {"type": "string"},
                },
                "required": ["server", "uri"],
                "additionalProperties": false,
            }),
            json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string"},
                    "uri": {"type": "string"},
                },
                "required": ["server", "uri"],
                "additionalProperties": false,
            }),
        ]
    );
    let refresh = refresh_mcp_tools_schema();
    assert_eq!(refresh["name"], json!("RefreshMcpTools"));
    assert_eq!(refresh["input_schema"]["type"], json!("object"));
    assert_eq!(refresh["input_schema"]["properties"]["server"]["type"], json!("string"));
    let wait = wait_for_mcp_servers_schema();
    assert_eq!(wait["name"], json!("WaitForMcpServers"));
    assert_eq!(wait["input_schema"]["type"], json!("object"));
    assert_eq!(wait["input_schema"]["properties"]["servers"]["type"], json!("array"));
    assert_eq!(wait["input_schema"]["properties"]["servers"]["items"]["type"], json!("string"));
}

#[test]
fn glue_tool_advertisement_excludes_resource_tools_for_pending_and_failed_servers() {
    let refresh_gate = TestHost::new().env("CLAUDE_CODE_ENABLE_REFRESH_MCP_TOOLS", "1");
    let pending = McpHost::with_pending_server_for_test(refresh_gate.host(), "slow");
    {
        let mut servers = pending.write_servers();
        let row = servers.iter_mut().find(|server| server.name == "slow").expect("the pending row");
        row.resources = true;
    }
    assert!(!pending.wait_for_servers_advertised());
    assert_eq!(pending.pending_server_names(), vec!["slow".to_owned()]);
    assert!(pending.refresh_tools_advertised());
    assert_eq!(pending.launch_tool_names(), vec!["RefreshMcpTools".to_owned()]);
    assert!(
        !pending.resources_available(),
        "a pending row advertising resources is not yet resources-capable"
    );
    assert!(pending.resource_tool_schemas().is_empty());

    let failed_test = TestHost::new().env("CLAUDE_CODE_ENABLE_REFRESH_MCP_TOOLS", "1");
    let failed = McpHost::new(failed_test.host());
    {
        let mut servers = failed.write_servers();
        let mut row = test_server("dead", "project", ConnectionStatus::Failed, Vec::new());
        row.resources = true;
        servers.push(row);
    }
    assert!(!failed.wait_for_servers_advertised());
    assert!(failed.refresh_tools_advertised());
    assert_eq!(failed.launch_tool_names(), vec!["RefreshMcpTools".to_owned()]);
    assert!(
        !failed.resources_available(),
        "a failed row advertising resources is not resources-capable"
    );
    assert!(failed.resource_tool_schemas().is_empty());

    let empty_test = TestHost::new().env("CLAUDE_CODE_ENABLE_REFRESH_MCP_TOOLS", "1");
    let empty = McpHost::new(empty_test.host());
    assert!(!empty.refresh_tools_advertised(), "no registered server advertises no refresh tool");
    assert!(empty.launch_tool_names().is_empty());
    assert!(!empty.wait_for_servers_advertised());

    let off_test = TestHost::new();
    let off = McpHost::with_tools_for_test(off_test.host(), "probe", Vec::new());
    assert!(!off.refresh_tools_advertised(), "the env switch gates RefreshMcpTools");
    assert!(off.launch_tool_names().is_empty());
    assert!(!off.wait_for_servers_advertised());
}

#[tokio::test(start_paused = true)]
async fn wait_for_mcp_servers_groups_status_buckets_and_selects_defaults() {
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    {
        let mut servers = host.write_servers();
        servers.push(test_server("conn", "project", ConnectionStatus::Connected, Vec::new()));
        servers.push(test_server("cach", "project", ConnectionStatus::Cached, Vec::new()));
        servers.push(test_server("bad", "project", ConnectionStatus::Failed, Vec::new()));
        servers.push(test_server("slow", "project", ConnectionStatus::Pending, Vec::new()));
        servers.push(test_server("auth", "project", ConnectionStatus::NeedsAuth, Vec::new()));
        servers.push(test_server("off", "project", ConnectionStatus::Disabled, Vec::new()));
        servers.push(test_server(
            "plugin:nested:one",
            "plugin",
            ConnectionStatus::Failed,
            Vec::new(),
        ));
    }
    let grouped = host
        .wait_for_mcp_servers(&json!({
            "servers": [
                "conn",
                "cach",
                "bad",
                "slow",
                "auth",
                "off",
                "plugin_nested_one",
                "ghost",
            ],
        }))
        .await;
    assert_eq!(
        grouped,
        json!({
            "ready": false,
            "connected": ["conn"],
            "cached": ["cach"],
            "failed": ["bad", "plugin:nested:one"],
            "stillPending": ["slow"],
            "needsAuth": ["auth"],
            "disabled": ["off"],
            "unconfigured": [],
            "unknown": ["ghost"],
        })
    );

    let only_ready = host.wait_for_mcp_servers(&json!({"servers": ["conn"]})).await;
    assert_eq!(only_ready["ready"], json!(true));
    assert_eq!(only_ready["connected"], json!(["conn"]));
    assert_eq!(only_ready["failed"], json!([]));
    assert_eq!(only_ready["unknown"], json!([]));

    let pending_default = host.wait_for_mcp_servers(&json!({})).await;
    assert_eq!(pending_default["ready"], json!(false));
    assert_eq!(pending_default["connected"], json!([]));
    assert_eq!(pending_default["stillPending"], json!(["slow"]));
    assert_eq!(pending_default["failed"], json!([]));

    let failed_test = TestHost::new();
    let failed = McpHost::new(failed_test.host());
    {
        let mut servers = failed.write_servers();
        servers.push(test_server("good", "project", ConnectionStatus::Connected, Vec::new()));
        servers.push(test_server("dead", "project", ConnectionStatus::Failed, Vec::new()));
    }
    let failed_default = failed.wait_for_mcp_servers(&json!({})).await;
    assert_eq!(failed_default["ready"], json!(false));
    assert_eq!(failed_default["connected"], json!([]));
    assert_eq!(failed_default["failed"], json!(["dead"]));
    assert_eq!(failed_default["unknown"], json!([]));
}

#[tokio::test]
async fn refresh_mcp_tools_reports_failed_rows_and_refuses_unknown_names() {
    let state_error = "server connection state is \"failed\" \u{2014} this tool only re-reads tool lists over live connections and never dials";
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    {
        let mut servers = host.write_servers();
        servers.push(test_server("probe", "project", ConnectionStatus::Failed, Vec::new()));
        servers.push(test_server("my:server", "project", ConnectionStatus::Failed, Vec::new()));
    }
    let alias =
        host.refresh_mcp_tools(&json!({"server": "my_server"})).await.expect("alias resolves");
    assert_eq!(
        alias,
        json!([{"server": "my:server", "status": "not_connected", "error": state_error}])
    );
    assert_eq!(
        host.refresh_mcp_tools(&json!({"server": "nope"})).await,
        Err("Server \"nope\" not found. Available servers: probe, my:server".to_owned())
    );
    let all =
        host.refresh_mcp_tools(&json!({"server": ""})).await.expect("empty name refreshes all");
    assert_eq!(
        all,
        json!([
            {"server": "probe", "status": "not_connected", "error": state_error},
            {"server": "my:server", "status": "not_connected", "error": state_error},
        ])
    );
}

#[tokio::test]
async fn refresh_mcp_tools_reports_the_added_and_removed_tool_diff() {
    let temp = TempDir::new("refresh-diff");
    let tools_file = temp.write(
        "tools.json",
        json!([
            {"name": "alpha", "description": "Alpha", "inputSchema": {"type": "object"}},
            {"name": "gone", "description": "Gone", "inputSchema": {"type": "object"}},
        ])
        .to_string(),
    );
    let script = write_python_server(temp.path(), STDIO_REFRESH_SERVER);
    let tools_path = tools_file.to_string_lossy().into_owned();
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[("MCP_TEST_TOOLS_FILE", tools_path.as_str())]);
    let host =
        Box::pin(wait_within("refresh connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    assert_eq!(host.tool_names(), vec!["mcp__srv__alpha".to_owned(), "mcp__srv__gone".to_owned()]);
    temp.write(
        "tools.json",
        json!([
            {"name": "alpha", "description": "Alpha", "inputSchema": {"type": "object"}},
            {"name": "beta", "description": "Beta", "inputSchema": {"type": "object"}},
        ])
        .to_string(),
    );
    let report = host.refresh_mcp_tools(&json!({"server": "srv"})).await.expect("refresh");
    assert_eq!(
        report,
        json!([{
            "server": "srv",
            "status": "refreshed",
            "toolCount": 2,
            "added": ["mcp__srv__beta"],
            "removed": ["mcp__srv__gone"],
        }])
    );
    assert_eq!(host.tool_names(), vec!["mcp__srv__alpha".to_owned(), "mcp__srv__beta".to_owned()]);
}

#[tokio::test]
async fn refresh_mcp_tools_reports_a_tools_list_failure_and_keeps_the_previous_tools() {
    let temp = TempDir::new("refresh-fail");
    let script = write_python_server(temp.path(), STDIO_REFRESH_FAIL_SERVER);
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[]);
    let host = Box::pin(wait_within(
        "refresh fail connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    assert_eq!(host.tool_names(), vec!["mcp__srv__alpha".to_owned(), "mcp__srv__gone".to_owned()]);
    let report = Box::pin(wait_within(
        "refresh fail report",
        host.refresh_mcp_tools(&json!({"server": "srv"})),
    ))
    .await
    .expect("refresh");
    assert_eq!(
        report,
        json!([{
            "server": "srv",
            "status": "error",
            "error": "tools/list failed on refresh",
        }])
    );
    assert_eq!(
        host.tool_names(),
        vec!["mcp__srv__alpha".to_owned(), "mcp__srv__gone".to_owned()],
        "a failed refresh keeps the previous tool set"
    );
}

#[test]
fn the_trailing_xml_strip_strips_the_measured_gate_on_shapes() {
    let cases = [
        (json!({"message": "hello</message></invoke>"}), json!({"message": "hello"})),
        (json!({"message": "hello</MESSAGE></invoke>  \n"}), json!({"message": "hello"})),
        (
            json!({
                "message": "hi</message></invoke>",
                "note": "keep</note></invoke>",
                "count": 3,
            }),
            json!({"message": "hi", "note": "keep", "count": 3}),
        ),
        (json!({"message": "hello</message>  </invoke>"}), json!({"message": "hello"})),
    ];
    for (input, expected) in cases {
        assert_eq!(strip_trailing_xml_tags(&input, true).value(), &expected, "{input}");
    }
}

#[test]
fn the_trailing_xml_strip_leaves_guarded_and_non_string_arguments_verbatim() {
    let verbatim = [
        json!({"message": "<message>hi</message></invoke>"}),
        json!({"message": "<message hi</message></invoke>"}),
        json!({"message": "<message/hi</message></invoke>"}),
        json!({"message": "<MESSAGE>hi</message></invoke>"}),
        json!({"message": "hello</invoke>"}),
        json!({"message": "hello</invoke></message>"}),
        json!({"message": "hello</note></invoke>"}),
        json!({"message": "hello</message>"}),
        json!({"message": "hello</message></invoke> tail"}),
        json!({"a.b": "<a.b>hi</a.b></invoke>"}),
    ];
    for input in verbatim {
        assert_eq!(strip_trailing_xml_tags(&input, true).value(), &input, "{input}");
        assert_eq!(strip_trailing_xml_tags(&input, false).value(), &input, "{input}");
    }
    let stripped = [
        (json!({"message": "<messageX>hi</message></invoke>"}), json!({"message": "<messageX>hi"})),
        (json!({"a.b": "hi</a.b></invoke>"}), json!({"a.b": "hi"})),
        (json!({"a.b": "<aXb>hi</a.b></invoke>"}), json!({"a.b": "<aXb>hi"})),
    ];
    for (input, expected) in stripped {
        assert_eq!(strip_trailing_xml_tags(&input, true).value(), &expected, "{input}");
    }
    let mixed = json!({
        "message": "hi</message></invoke>",
        "count": 3,
        "flag": true,
        "none": null,
        "list": ["hi</message></invoke>"],
        "object": {"message": "hi</message></invoke>"},
    });
    assert_eq!(
        strip_trailing_xml_tags(&mixed, true).value(),
        &json!({
            "message": "hi",
            "count": 3,
            "flag": true,
            "none": null,
            "list": ["hi</message></invoke>"],
            "object": {"message": "hi</message></invoke>"},
        })
    );
    for non_object in [json!(null), json!("hi</message></invoke>"), json!([1, 2])] {
        assert_eq!(strip_trailing_xml_tags(&non_object, true).value(), &non_object, "{non_object}");
    }
}

#[test]
fn call_arguments_strips_only_for_model_issued_calls() {
    let input = json!({"message": "hello</message></invoke>"});
    assert_eq!(call_arguments(&input, true, true).value(), &json!({"message": "hello"}));
    assert_eq!(call_arguments(&input, true, false).value(), &input);
    assert_eq!(call_arguments(&input, false, true).value(), &input);
    assert_eq!(call_arguments(&input, false, false).value(), &input);
}

#[test]
fn call_arguments_and_the_xml_strip_clone_deep_arguments_iteratively() {
    let mut nested = json!(0);
    for _ in 0..19_999 {
        nested = Value::Array(vec![nested]);
    }
    let mut map = serde_json::Map::new();
    map.insert("nested".to_owned(), nested);
    map.insert("message".to_owned(), json!("hello</message></invoke>"));
    let arguments = Value::Object(map);
    assert!(crate::support::value_depth(&arguments) >= 20_000);
    let model = call_arguments(&arguments, true, true);
    assert_eq!(model.get("message"), Some(&json!("hello")));
    assert!(crate::support::value_depth(model.value()) >= 20_000);
    drop(model);
    let stripped = strip_trailing_xml_tags(&arguments, true);
    assert_eq!(stripped.get("message"), Some(&json!("hello")));
    assert!(crate::support::value_depth(stripped.value()) >= 20_000);
    drop(stripped);
    let verbatim = call_arguments(&arguments, false, true);
    assert!(crate::support::value_depth(verbatim.value()) >= 20_000);
    drop(verbatim);
    crate::support::drop_deep(arguments);
}

#[test]
fn the_mcp_trailing_xml_strip_gate_reads_js_truthiness() {
    let test = TestHost::new();
    let host = test.host();
    assert!(!mcp_trailing_xml_strip_enabled(&host), "an absent gate is off");
    let cases: [(Value, bool); 6] = [
        (json!(false), false),
        (json!(0), false),
        (json!(""), false),
        (json!(true), true),
        (json!("false"), true),
        (json!({"any": 1}), true),
    ];
    for (value, enabled) in cases {
        test.growth("tengu_mcp_strip_trailing_xml_tags", value.clone());
        assert_eq!(mcp_trailing_xml_strip_enabled(&host), enabled, "{value}");
        let input = json!({"message": "hello</message></invoke>"});
        let expected = if enabled { json!({"message": "hello"}) } else { input.clone() };
        assert_eq!(
            strip_trailing_xml_tags(&input, mcp_trailing_xml_strip_enabled(&host)).value(),
            &expected,
            "{value}"
        );
    }
}

#[test]
fn tool_names_split_and_join() {
    assert_eq!(McpHost::split_tool_name("mcp__test__echo"), Some(("test", "echo")));
    assert_eq!(McpHost::split_tool_name("Read"), None);
    assert_eq!(McpHost::split_tool_name("mcp__test"), None);
    assert_eq!(McpHost::split_tool_name("mcp____x"), None);
    let test = TestHost::new();
    let host = McpHost::with_tools_for_test(
        test.host(),
        "s",
        vec![
            json!({"name": "t", "description": "D", "inputSchema": {"type": "object"}}),
            json!({"name": "u"}),
        ],
    );
    assert_eq!(
        host.tool_schemas(),
        vec![
            json!({"name": "mcp__s__t", "description": "D", "input_schema": {"type": "object"}}),
            json!({"name": "mcp__s__u", "description": "", "input_schema": {}}),
        ]
    );
    assert_eq!(host.tool_names(), vec!["mcp__s__t".to_owned(), "mcp__s__u".to_owned()]);
    assert_eq!(host.rule_tool_name("a:b", "x.y"), "mcp__a_b__x_y");
    assert!(host.has_tool("mcp__s__t"));
    assert!(!host.has_tool("mcp__s__missing"));
    host.retain_tools(|name| name.ends_with("__t"));
    assert_eq!(host.tool_names(), vec!["mcp__s__t".to_owned()]);
}

#[test]
fn a_tool_hooks_attribution_names_its_registered_server() {
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    {
        let mut servers = host.write_servers();
        servers.push(test_server(
            "probe",
            "dynamic",
            ConnectionStatus::Connected,
            vec![json!({"name": "echo"})],
        ));
        servers.push(test_server(
            "plugin:nested:one",
            "plugin",
            ConnectionStatus::Connected,
            vec![json!({"name": "echo"})],
        ));
        servers.push(test_server(
            "down",
            "project",
            ConnectionStatus::Failed,
            vec![json!({"name": "echo"})],
        ));
    }
    assert_eq!(
        host.tool_hook_attribution("mcp__probe__echo"),
        Some(json!({"name": "probe", "source": "dynamic"}))
    );
    assert_eq!(
        serde_json::to_string(
            &host.tool_hook_attribution("mcp__probe__echo").expect("attribution")
        )
        .expect("json"),
        r#"{"name":"probe","source":"dynamic"}"#
    );
    assert_eq!(
        host.tool_hook_attribution("mcp__plugin_nested_one__echo"),
        Some(json!({"name": "plugin:nested:one", "source": "plugin"}))
    );
    assert_eq!(host.tool_hook_attribution("mcp__down__echo"), None);
    assert_eq!(host.tool_hook_attribution("mcp__probe__missing"), None);
    assert_eq!(host.tool_hook_attribution("Read"), None);
}

#[test]
fn tool_display_reads_title_server_name_and_icon() {
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    {
        let mut servers = host.write_servers();
        let mut server = test_server(
            "srv",
            "dynamic",
            ConnectionStatus::Connected,
            vec![json!({
                "name": "echo",
                "description": "d",
                "annotations": {"title": "  Echo   Tool ", "readOnlyHint": true},
                "_meta": {"anthropic/requiresUserInteraction": true},
            })],
        );
        server.display_name = Some(json!("My Server"));
        server.icon_url = Some(json!("https://icon.test/i.png"));
        servers.push(server);
        let mut fallback = test_server(
            "fallback",
            "dynamic",
            ConnectionStatus::Connected,
            vec![json!({"name": "echo", "description": "d"})],
        );
        fallback.server_info = Some(json!({"name": "Server  Info"}));
        servers.push(fallback);
        servers.push(test_server(
            "plain",
            "dynamic",
            ConnectionStatus::Connected,
            vec![json!({"name": "echo", "description": "d"})],
        ));
    }
    let display = host.tool_display("mcp__srv__echo").expect("the tool resolves");
    assert_eq!(display.title.as_deref(), Some("Echo Tool"));
    assert_eq!(display.server_display_name, Some(json!("My Server")));
    assert_eq!(display.icon_url, Some(json!("https://icon.test/i.png")));
    let fallback = host.tool_display("mcp__fallback__echo").expect("the tool resolves");
    assert_eq!(fallback.title, None);
    assert_eq!(fallback.server_display_name, Some(json!("Server Info")));
    let plain = host.tool_display("mcp__plain__echo").expect("the tool resolves");
    assert_eq!(plain.server_display_name, Some(json!("plain")));
    assert!(host.tool_display("mcp__nope__echo").is_none());
    assert!(host.tool_display("Read").is_none());
    assert!(host.tool_read_only("mcp__srv__echo"));
    assert!(!host.tool_read_only("mcp__plain__echo"));
    assert!(host.tool_requires_user_interaction("mcp__srv__echo"));
    assert!(!host.tool_requires_user_interaction("mcp__plain__echo"));
}

#[test]
fn tool_transport_and_status_helpers_resolve_on_the_registry() {
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    {
        let mut servers = host.write_servers();
        servers.push(test_server(
            "ready",
            "dynamic",
            ConnectionStatus::Connected,
            vec![json!({"name": "echo"})],
        ));
        servers.push(test_server("quiet", "project", ConnectionStatus::Pending, Vec::new()));
        let mut failed = test_server("down", "dynamic", ConnectionStatus::Failed, Vec::new());
        failed.error = Some("connection refused".to_owned());
        failed.error_code = Some("ECONNREFUSED".to_owned());
        servers.push(failed);
        servers.push(test_server("silent", "dynamic", ConnectionStatus::Failed, Vec::new()));
    }
    assert_eq!(host.status_of("ready"), Some("connected"));
    assert_eq!(host.pending_tool_search_names(), vec!["quiet".to_owned()]);
    assert_eq!(
        host.failed_tool_search_rows(),
        vec![
            json!({"name": "down", "errorCode": "ECONNREFUSED", "error": "connection refused"}),
            json!({"name": "silent"}),
        ]
    );
    assert_eq!(
        host.read_servers().iter().find(|s| s.name == "down").and_then(|s| s.error_code()),
        Some("ECONNREFUSED")
    );
}
