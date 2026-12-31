//! End-to-end control-plane integration tests: `control_call` and
//! `control_read_resource` gates over a connected stdio fixture, the MCP
//! skills extension through `McpHost::connect`, the staged `mcp_call`
//! envelope outcomes, and a real `.mcp.json` feeding a live connection.

use std::time::Duration;

use serde_json::json;

use crate::config::{McpHost, ProjectMcpFilters};
use crate::host::AbortHandle;

use super::TestHost;
use super::it_support::{stdio_spec, wait_until, wait_within};
use super::stdio_it::STDIO_SERVER_IT;
use super::{TempDir, python_program, write_python_server};

/// A stdio MCP server advertising the `io.modelcontextprotocol/skills`
/// extension over a resources capability, serving one `skills/list` entry
/// whose `SKILL.md` is read through `resources/read`.
pub const STDIO_SKILLS_SERVER: &str = r#"import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


SKILL_URI = "skill://srv/probe-skill/SKILL.md"
SKILL = """---
name: probe-skill
description: Probe MCP skill
arguments: who
when-to-use: when testing this skill
argument-hint: Who to greet
---
Hello $who from MCP.
"""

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
                    "capabilities": {
                        "tools": {},
                        "resources": {},
                        "extensions": {
                            "io.modelcontextprotocol/skills": {}
                        },
                    },
                    "serverInfo": {"name": "skillsmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": []}})
    elif method == "resources/list":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"resources": []}})
    elif method == "skills/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "skills": [
                        {
                            "frontmatter": {
                                "name": "probe-skill",
                                "description": "Probe MCP skill",
                            },
                            "uri": SKILL_URI,
                        }
                    ]
                },
            }
        )
    elif method == "resources/read":
        params = message.get("params") or {}
        uri = params.get("uri", "")
        text = SKILL if uri == SKILL_URI else ""
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "contents": [
                        {
                            "uri": uri,
                            "mimeType": "text/markdown",
                            "text": text,
                        }
                    ]
                },
            }
        )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio MCP server that completes the handshake and then records every
/// later line to `MCP_TEST_RECORD` without answering `tools/call`, so a staged
/// timeout's cancellation notification is observable on its stdin.
const STAGED_HANG_SERVER: &str = r#"import json
import os
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


record = os.environ.get("MCP_TEST_RECORD", "")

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
    if record:
        with open(record, "a") as handle:
            handle.write(json.dumps(message, sort_keys=True) + "\n")
            handle.flush()
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "hangmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "tools": [
                        {"name": "hang", "description": "Hang", "inputSchema": {"type": "object"}}
                    ]
                },
            }
        )
    elif method == "tools/call" or method == "notifications/cancelled":
        continue
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio MCP server that answers the handshake and then stops reading stdin,
/// so a large staged request stalls the pipe write.
const STAGED_STALL_SERVER: &str = r#"import json
import os
import sys
import time


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


with open(os.environ["MCP_TEST_PID_FILE"], "w") as handle:
    handle.write(str(os.getpid()))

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
                    "serverInfo": {"name": "stallmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "tools": [
                        {"name": "hang", "description": "Hang", "inputSchema": {"type": "object"}}
                    ]
                },
            }
        )
        break
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
time.sleep(60)
"#;

/// A stdio MCP server that completes the handshake and then holds its
/// `tools/call` answer until the test writes `release` beside the `received`
/// marker, so a test can queue a lock waiter while the call's round holds the
/// client lock.
const STAGED_GATE_SERVER: &str = r#"import json
import os
import sys
import time


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


gate = os.environ["MCP_TEST_GATE_DIR"]
received = os.path.join(gate, "received")
release = os.path.join(gate, "release")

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
                    "serverInfo": {"name": "gatemock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "tools": [
                        {"name": "gated", "description": "Gated", "inputSchema": {"type": "object"}}
                    ]
                },
            }
        )
    elif method == "tools/call":
        with open(received, "w") as handle:
            handle.write("1")
        while not os.path.exists(release):
            time.sleep(0.005)
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {"content": [{"type": "text", "text": "gated done"}]},
            }
        )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

fn echo_tools() -> String {
    json!([{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}]).to_string()
}

#[tokio::test]
async fn control_read_resource_and_control_call_enforce_the_gates() {
    let temp = TempDir::new("control-gates-it");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = echo_tools();
    let resources = json!([
        {
            "name": "notes",
            "uri": "file:///notes.txt",
            "description": "Notes",
            "mimeType": "text/plain",
        }
    ])
    .to_string();
    let capabilities = json!({"tools": {}, "resources": {}}).to_string();
    let test = TestHost::new();
    let mut spec = stdio_spec(
        "srv",
        "project",
        &script,
        &[
            ("MCP_TEST_TOOLS", tools.as_str()),
            ("MCP_TEST_RESOURCES", resources.as_str()),
            ("MCP_TEST_RESOURCE_TEXT", "hello resource"),
            ("MCP_TEST_CAPABILITIES", capabilities.as_str()),
        ],
    );
    spec.config = Some(crate::support::DeepJson::new(json!({
        "type": "stdio",
        "command": python_program(),
        "args": ["-u", script.to_string_lossy().into_owned()],
    })));
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    let cwd = temp.path();
    let filters =
        ProjectMcpFilters { user_source_enabled: true, source_enabled: true, disabled: Vec::new() };

    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let error = host
        .control_call("ghost", "echo", &json!({}), abort, deadline)
        .await
        .expect_err("unknown server");
    assert_eq!(error.message(), "MCP server not connected: ghost");
    let error = host
        .control_read_resource("ghost", "file:///x", cwd, cwd, None, &filters, false)
        .await
        .expect_err("unknown server read");
    assert_eq!(error, "Server not found: ghost");

    test.settings_value(json!({"deniedMcpServers": [{"serverName": "srv"}]}));
    let error = host
        .control_read_resource("srv", "file:///notes.txt", cwd, cwd, None, &filters, false)
        .await
        .expect_err("policy block");
    assert_eq!(error, "MCP server srv is blocked by enterprise managed policy");
    test.settings_value(json!({}));

    test.disabled(["srv"]);
    let error = host
        .control_read_resource("srv", "file:///notes.txt", cwd, cwd, None, &filters, false)
        .await
        .expect_err("disabled server");
    assert_eq!(error, "MCP server srv is disabled \u{2014} enable it (mcp_toggle) before reading");
    test.disabled(Vec::<String>::new());

    test.project_approved(false);
    let error = host
        .control_read_resource("srv", "file:///notes.txt", cwd, cwd, None, &filters, false)
        .await
        .expect_err("unapproved project server");
    assert_eq!(
        error,
        "MCP server srv is not approved for this project \u{2014} approve it in /mcp before reading"
    );
    test.project_approved(true);

    let read = host
        .control_read_resource("srv", "file:///notes.txt", cwd, cwd, None, &filters, false)
        .await
        .expect("read resource");
    assert_eq!(
        read,
        json!({
            "contents": [{
                "uri": "file:///notes.txt",
                "mimeType": "text/plain",
                "text": "hello resource",
            }]
        })
    );

    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let result = host
        .control_call("srv", "echo", &json!({"text": "via control"}), abort, deadline)
        .await
        .expect("control call");
    assert_eq!(result["structuredContent"], json!({"text": "via control"}));

    let (setter, abort) = AbortHandle::pair();
    setter.cancel();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let error = host
        .control_call("srv", "echo", &json!({}), abort, deadline)
        .await
        .expect_err("pre-cancelled control call");
    assert_eq!(error.message(), "mcp_call cancelled by client: srv");
}

#[tokio::test]
async fn staged_control_call_returns_the_control_error_type() {
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let error: crate::control::ControlCallError =
        match host.control_call_staged(&json!({}), "ghost", "echo", abort, deadline).await {
            Ok(_) => panic!("an unknown server is refused"),
            Err(error) => error,
        };
    assert_eq!(error.message(), "MCP server not connected: ghost");
    // A refusal before any tool call carries only the message; the error
    // code and data carriage is covered by the from_tool_call case below.
    assert!(!error.is_url_elicitation());
}

#[test]
fn control_call_error_from_tool_call_keeps_code_and_data() {
    use crate::control::ControlCallError;
    use crate::transport::stdio::ToolCallError;

    let error = ControlCallError::from_tool_call(ToolCallError::from_rpc_error(&json!({
        "code": -32001,
        "message": "tool exploded",
        "data": {"detail": "kept"},
    })));
    assert_eq!(error.message(), "tool exploded");
    assert_eq!(error.code(), Some(-32001));
    assert_eq!(error.data(), Some(&json!({"detail": "kept"})));
    assert!(!error.is_url_elicitation());
}

#[tokio::test]
async fn skills_extension_loads_skill_commands_and_renders_prompt() {
    let temp = TempDir::new("skills-on-it");
    let script = write_python_server(temp.path(), STDIO_SKILLS_SERVER);
    let test = TestHost::new().feature("tengu_mcp_skills", true);
    let host =
        McpHost::connect(test.host(), vec![stdio_spec("srv", "user", &script, &[])], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));

    let commands = host.prompt_commands();
    assert_eq!(commands.len(), 1);
    let row = &commands[0];
    assert_eq!(row["name"], json!("srv:probe-skill"));
    assert_eq!(row["description"], json!("Probe MCP skill"));
    assert_eq!(row["source"], json!("mcp"));
    assert_eq!(row["userInvocable"], json!(true));
    assert_eq!(row["isHidden"], json!(false));
    assert_eq!(row["argNames"], json!(["who"]));
    assert_eq!(row["arguments"], json!([{"name": "who"}]));
    assert_eq!(row["whenToUse"], json!("when testing this skill"));
    assert_eq!(row["argumentHint"], json!("Who to greet"));
    assert_eq!(
        row["mcpResourceRoot"],
        json!({
            "server": "srv",
            "uri": "skill://srv/probe-skill",
            "directoryRead": false,
        })
    );
    assert_eq!(host.prompt_command_names(), vec!["srv:probe-skill".to_owned()]);
    let resolved = host.prompt_command("srv:probe-skill").expect("resolved skill command");
    assert!(resolved.is_skill);
    assert_eq!(resolved.server, "srv");
    assert_eq!(resolved.prompt, "srv:probe-skill");
    assert_eq!(resolved.arguments, vec![json!({"name": "who"})]);

    let skill = host.mcp_skill("srv:probe-skill").expect("MCP skill");
    assert_eq!(skill.name, "srv:probe-skill");
    assert_eq!(skill.description, "Probe MCP skill");
    assert_eq!(skill.argument_names, vec!["who".to_owned()]);
    assert!(skill.user_invocable);
    assert!(!skill.disable_model_invocation);
    assert_eq!(
        row["contentLength"],
        json!(crate::support::utf16_len(skill.markdown_content.as_str()))
    );
    let rendered = skill.render_prompt("Ved");
    assert!(
        rendered
            .starts_with("This skill is served by MCP server \"srv\" at skill://srv/probe-skill."),
        "{rendered}"
    );
    assert!(rendered.contains("Hello Ved from MCP."), "{rendered}");
    assert!(!rendered.contains("$who"), "{rendered}");

    let prompt = host.get_skill_prompt("srv", "srv:probe-skill", "Ved").expect("skill prompt");
    assert_eq!(prompt.len(), 1);
    assert_eq!(prompt[0]["role"], json!("user"));
    assert_eq!(prompt[0]["content"][0]["type"], json!("text"));
    assert_eq!(prompt[0]["content"][0]["text"], json!(rendered));
    assert!(host.get_skill_prompt("ghost", "srv:probe-skill", "Ved").is_err());
}

#[tokio::test]
async fn skills_extension_is_hidden_when_the_feature_gate_is_off() {
    let temp = TempDir::new("skills-off-it");
    let script = write_python_server(temp.path(), STDIO_SKILLS_SERVER);
    let test = TestHost::new();
    let host =
        McpHost::connect(test.host(), vec![stdio_spec("srv", "user", &script, &[])], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    assert!(host.prompt_commands().is_empty());
    assert!(host.prompt_command_names().is_empty());
    assert!(host.mcp_skill("srv:probe-skill").is_none());
    assert!(host.prompt_command("srv:probe-skill").is_none());
    assert!(host.resources_available(), "the resources capability still advertises");
    assert_eq!(host.list_resources_value(None).await.expect("resources list"), json!([]));
}

#[tokio::test]
async fn staged_control_call_maps_success_content_and_rejects_unmapped_results() {
    let temp = TempDir::new("staged-success-it");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = echo_tools();
    let capabilities = json!({"tools": {}}).to_string();
    let test = TestHost::new()
        .temp_root(temp.path())
        .control_content(Some(json!([{"type": "text", "text": "mapped content"}])));
    let spec = stdio_spec(
        "srv",
        "user",
        &script,
        &[("MCP_TEST_TOOLS", tools.as_str()), ("MCP_TEST_CAPABILITIES", capabilities.as_str())],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));

    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let outcome = wait_within(
        "staged success call",
        host.control_call_staged(
            &json!({"arguments": {"text": "staged"}}),
            "srv",
            "echo",
            abort,
            deadline,
        ),
    )
    .await
    .expect("staged call");
    assert_eq!(outcome.staging, json!({"ok": true, "outputs": [], "inputs_used": []}));
    let tool = outcome.tool.expect("mapped tool result");
    assert_eq!(tool["content"], json!([{"type": "text", "text": "mapped content"}]));
    assert_eq!(tool["structuredContent"], json!({"text": "staged"}));
    assert!(tool.get("_meta").is_none());

    test.control_content(None);
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let outcome = wait_within(
        "unmapped staged call",
        host.control_call_staged(&json!({}), "srv", "echo", abort, deadline),
    )
    .await
    .expect("staged call outcome");
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "tool_error",
            "detail": "tool call failed: MCP server \"srv\" tool \"echo\": unexpected response format",
        })
    );
    assert!(outcome.tool.is_none());
}

#[tokio::test]
async fn staged_call_failures_map_is_error_timeout_and_cancel() {
    let temp = TempDir::new("staged-failures-it");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = json!([
        {"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}},
        {"name": "fail", "description": "Fail", "inputSchema": {"type": "object"}},
        {"name": "slow", "description": "Slow", "inputSchema": {"type": "object"}},
    ])
    .to_string();
    let capabilities = json!({"tools": {}}).to_string();
    let test = TestHost::new()
        .temp_root(temp.path())
        .control_content(Some(json!([{"type": "text", "text": "never"}])));
    let spec = stdio_spec(
        "srv",
        "user",
        &script,
        &[
            ("MCP_TEST_TOOLS", tools.as_str()),
            ("MCP_TEST_CAPABILITIES", capabilities.as_str()),
            ("MCP_TEST_DELAY_MS", "10000"),
        ],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));

    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let outcome = wait_within(
        "isError staged call",
        host.control_call_staged(&json!({}), "srv", "fail", abort, deadline),
    )
    .await
    .expect("staged outcome");
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "tool_error", "detail": "tool call failed: boom"})
    );
    assert!(outcome.tool.is_none());

    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let outcome = wait_within(
        "timed-out staged call",
        host.control_call_staged(&json!({"timeout_ms": 1000}), "srv", "slow", abort, deadline),
    )
    .await
    .expect("staged outcome");
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "timeout", "detail": "tool call exceeded 1000ms"})
    );
    assert!(outcome.tool.is_none());

    let (setter, abort) = AbortHandle::pair();
    setter.cancel();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let outcome = wait_within(
        "cancelled staged call",
        host.control_call_staged(&json!({}), "srv", "echo", abort, deadline),
    )
    .await
    .expect("staged outcome");
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "tool_error", "detail": "cancelled by client"})
    );
    assert!(outcome.tool.is_none());
}

#[tokio::test]
async fn a_staged_timeout_posts_the_cancelled_notification_with_the_staged_reason() {
    use crate::control::staged::STAGED_TIMEOUT_CANCEL_REASON;

    let temp = TempDir::new("staged-timeout-cancel-it");
    let script = write_python_server(temp.path(), STAGED_HANG_SERVER);
    let record = temp.join("record.jsonl");
    let record_text = record.to_string_lossy().into_owned();
    let test = TestHost::new()
        .temp_root(temp.path())
        .control_content(Some(json!([{"type": "text", "text": "mapped"}])));
    let spec = stdio_spec("srv", "user", &script, &[("MCP_TEST_RECORD", record_text.as_str())]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let outcome = wait_within(
        "timed-out staged call",
        host.control_call_staged(&json!({"timeout_ms": 1000}), "srv", "hang", abort, deadline),
    )
    .await
    .expect("staged outcome");
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "timeout", "detail": "tool call exceeded 1000ms"})
    );
    assert!(outcome.tool.is_none());
    wait_until("the staged cancellation notification", || {
        std::fs::read_to_string(&record).is_ok_and(|text| {
            text.lines().any(|line| {
                let message: serde_json::Value =
                    serde_json::from_str(line).unwrap_or(serde_json::Value::Null);
                message.get("method") == Some(&json!("notifications/cancelled"))
                    && message["params"]["reason"] == json!(STAGED_TIMEOUT_CANCEL_REASON)
            })
        })
    })
    .await;
    let recorded = std::fs::read_to_string(&record).expect("recorded messages");
    let messages: Vec<serde_json::Value> =
        recorded.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    let call_id = messages
        .iter()
        .find(|message| message.get("method") == Some(&json!("tools/call")))
        .and_then(|message| message.get("id"))
        .cloned()
        .expect("the recorded tools/call request id");
    let cancelled = messages
        .iter()
        .find(|message| {
            message.get("method") == Some(&json!("notifications/cancelled"))
                && message["params"]["reason"] == json!(STAGED_TIMEOUT_CANCEL_REASON)
        })
        .expect("the staged cancellation notification");
    assert_eq!(
        cancelled["params"]["requestId"], call_id,
        "the cancellation names the timed-out tools/call request"
    );
}

#[tokio::test]
async fn a_staged_timeout_with_a_stalled_stdio_write_tears_the_connection_down() {
    let temp = TempDir::new("staged-timeout-stall-it");
    let script = write_python_server(temp.path(), STAGED_STALL_SERVER);
    let pid_file = temp.join("pid");
    let pid_text = pid_file.to_string_lossy().into_owned();
    let test = TestHost::new()
        .temp_root(temp.path())
        .control_content(Some(json!([{"type": "text", "text": "mapped"}])));
    let spec = stdio_spec("srv", "user", &script, &[("MCP_TEST_PID_FILE", pid_text.as_str())]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    let padding = "x".repeat(1024 * 1024);
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let started = std::time::Instant::now();
    let outcome = wait_within(
        "stalled staged call",
        host.control_call_staged(
            &json!({"timeout_ms": 1000, "arguments": {"padding": padding}}),
            "srv",
            "hang",
            abort,
            deadline,
        ),
    )
    .await
    .expect("staged outcome");
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "timeout", "detail": "tool call exceeded 1000ms"})
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the staged timeout bounds the stalled write"
    );
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let activity = {
        let guard = client.lock().await;
        guard.connection_activity()
    };
    assert!(
        activity.is_closed(),
        "the timed-out staged write tears the connection down instead of wedging the stdin guard"
    );
    wait_until("the killed server is reaped", || rustix::process::test_kill_process(pid).is_err())
        .await;
}

#[tokio::test]
async fn a_staged_call_with_a_held_client_lock_waits_for_its_staged_deadline() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let temp = TempDir::new("staged-held-lock-it");
    let script = write_python_server(temp.path(), STAGED_GATE_SERVER);
    let gate = temp.join("gate");
    std::fs::create_dir_all(&gate).expect("gate dir");
    let gate_text = gate.to_string_lossy().into_owned();
    let test = TestHost::new()
        .temp_root(temp.path())
        .control_content(Some(json!([{"type": "text", "text": "mapped"}])))
        .env("MCP_TOOL_TIMEOUT", "100");
    let spec = stdio_spec("srv", "user", &script, &[("MCP_TEST_GATE_DIR", gate_text.as_str())]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let received = gate.join("received");
    let release = gate.join("release");
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let call_done = tokio::sync::Notify::new();
    let held_while_settling = AtomicBool::new(false);
    let staged = async {
        let outcome = host
            .control_call_staged(&json!({"timeout_ms": 2000}), "srv", "gated", abort, deadline)
            .await;
        held_while_settling.store(client.try_lock().is_err(), Ordering::SeqCst);
        call_done.notify_one();
        outcome
    };
    let lock_holder = async {
        wait_until("the gate server to receive the call", || received.exists()).await;
        let release_path = release.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            std::fs::write(&release_path, "1").expect("release the gated answer");
        });
        let guard = client.lock().await;
        call_done.notified().await;
        drop(guard);
    };
    let joined =
        wait_within("the held-lock staged call", async { tokio::join!(staged, lock_holder) }).await;
    let (outcome, ()) = joined;
    let outcome = outcome.expect("the staged call settles");
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "timeout", "detail": "tool call exceeded 2000ms"}),
        "the held client lock waits for the staged deadline, not the tool timeout"
    );
    assert!(
        held_while_settling.load(Ordering::SeqCst),
        "the test lock stayed held when the staged call settled"
    );
}

#[tokio::test]
async fn config_file_load_feeds_a_live_connection_and_status_rows() {
    let temp = TempDir::new("config-file-it");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = echo_tools();
    let mcp_json = json!({
        "mcpServers": {
            "proj": {
                "type": "stdio",
                "command": python_program(),
                "args": ["-u", script.to_string_lossy().into_owned()],
                "env": {
                    "MCP_TEST_TOOLS": tools,
                    "MCP_TEST_CAPABILITIES": "{\"tools\": {}}",
                },
            }
        }
    });
    temp.write(".mcp.json", serde_json::to_string_pretty(&mcp_json).expect("render config"));
    let test = TestHost::new();
    let filters =
        ProjectMcpFilters { user_source_enabled: true, source_enabled: true, disabled: Vec::new() };
    let host = test.host();
    let rows = crate::config::status_rows(&host, temp.path(), &filters);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], json!("proj"));
    assert_eq!(rows[0]["status"], json!("pending"));
    assert_eq!(rows[0]["source"], json!("project"));

    let specs = crate::config::load(&host, temp.path(), temp.path(), None, &[], false, &filters)
        .expect("load config");
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "proj");
    assert_eq!(specs[0].source, "project");
    let mcp = McpHost::connect(host.clone(), specs, "ua").await;
    assert_eq!(mcp.status_of("proj"), Some("connected"));
    assert_eq!(mcp.tool_names(), vec!["mcp__proj__echo".to_owned()]);
    let live = mcp.status_rows_live();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0]["status"], json!("connected"));
    assert_eq!(live[0]["source"], json!("project"));
}
