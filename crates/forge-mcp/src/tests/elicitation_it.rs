//! End-to-end elicitation integration tests: the server-initiated
//! `elicitation/create` form and `roots/list` requests over stdio with the
//! installed elicitation context, the URL-elicitation `-32042` retry loop,
//! hook decline, and the long-URL control refusal.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::McpHost;
use crate::elicitation::{
    ELICITATION_URL_TOO_LONG, ElicitationContext, install_elicitation_context, set_workspace_roots,
};
use crate::host::{AbortHandle, HookEvent, LiveSession, LiveSessionCell};

use super::it_support::{stdio_spec, wait_until, wait_within};
use super::{
    RecordingControlChannel, TempDir, TestHost, control_success, hook_run_elicitation,
    write_python_server,
};

/// A stdio MCP server with three tools: `elicit` asks the client an
/// `elicitation/create` form request mid-call and reports the client's reply,
/// `roots` asks `roots/list` and reports the reply, and `url` fails the first
/// call with a `-32042` URL elicitation error before succeeding on the retry.
pub const STDIO_ELICIT_SERVER: &str = r#"import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


pending = {}
url_calls = 0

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
    if method is None and request_id is not None:
        original = pending.pop(request_id, None)
        if original is not None:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": original,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": json.dumps(message, sort_keys=True),
                            }
                        ],
                        "structuredContent": message,
                    },
                }
            )
        continue
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "elicitmock", "version": "1.0.0"},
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
                        {
                            "name": "elicit",
                            "description": "Elicit a form",
                            "inputSchema": {"type": "object"},
                        },
                        {
                            "name": "roots",
                            "description": "List roots",
                            "inputSchema": {"type": "object"},
                        },
                        {
                            "name": "url",
                            "description": "Needs a URL",
                            "inputSchema": {"type": "object"},
                        },
                    ]
                },
            }
        )
    elif method == "tools/call":
        params = message.get("params") or {}
        name = params.get("name")
        if name == "elicit":
            pending["srv-elicit-1"] = request_id
            send(
                {
                    "jsonrpc": "2.0",
                    "id": "srv-elicit-1",
                    "method": "elicitation/create",
                    "params": {
                        "message": "Your name?",
                        "requestedSchema": {
                            "type": "object",
                            "properties": {"name": {"type": "string"}},
                            "required": ["name"],
                        },
                    },
                }
            )
        elif name == "roots":
            pending["srv-roots-1"] = request_id
            send(
                {
                    "jsonrpc": "2.0",
                    "id": "srv-roots-1",
                    "method": "roots/list",
                    "params": {},
                }
            )
        elif name == "url":
            url_calls += 1
            if url_calls == 1:
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "error": {
                            "code": -32042,
                            "message": "URL elicitation required",
                            "data": {
                                "elicitations": [
                                    {
                                        "mode": "url",
                                        "elicitationId": "el-1",
                                        "url": "https://example.test/auth",
                                        "message": "Open the auth page",
                                    }
                                ]
                            },
                        },
                    }
                )
            else:
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {
                            "content": [
                                {
                                    "type": "text",
                                    "text": "completed after url",
                                }
                            ]
                        },
                    }
                )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio MCP server whose `needs_url` tool fails the first call with a
/// `-32042` URL elicitation carrying `MCP_TEST_URL` before succeeding.
pub const STDIO_URL_SERVER: &str = r#"import json
import os
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


url = os.environ.get("MCP_TEST_URL", "https://example.test/auth")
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
                    "serverInfo": {"name": "urlmock", "version": "1.0.0"},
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
                        {
                            "name": "needs_url",
                            "description": "Needs a URL",
                            "inputSchema": {"type": "object"},
                        }
                    ]
                },
            }
        )
    elif method == "tools/call":
        calls += 1
        if calls == 1:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "error": {
                        "code": -32042,
                        "message": "URL elicitation required",
                        "data": {
                            "elicitations": [
                                {
                                    "mode": "url",
                                    "elicitationId": "el-1",
                                    "url": url,
                                    "message": "Open the auth page",
                                }
                            ]
                        },
                    },
                }
            )
        else:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "content": [
                            {"type": "text", "text": "completed after url"}
                        ]
                    },
                }
            )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

fn json_text_block(result: &Value) -> Value {
    let text = result["content"][0]["text"].as_str().expect("text content block");
    serde_json::from_str(text).expect("content block carries JSON")
}

#[tokio::test]
async fn elicitation_context_serves_form_requests_roots_and_url_hook_decline() {
    let temp = TempDir::new("elicit-context-it");
    let script = write_python_server(temp.path(), STDIO_ELICIT_SERVER);
    let cwd_dir = TempDir::new("elicit-cwd");
    let extra_dir = TempDir::new("elicit-extra");
    let channel = RecordingControlChannel::new()
        .with_ask_answer(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    let test = TestHost::new().recording_control(channel.clone());
    test.installed_cwd(cwd_dir.path());
    let seam_host = test.host();
    let live_session: LiveSessionCell =
        Arc::new(Mutex::new(LiveSession::new("sess-it", "/tmp/transcript-it.jsonl")));
    install_elicitation_context(ElicitationContext {
        host: seam_host.clone(),
        live_session,
        live_cwd: Arc::new(Mutex::new(cwd_dir.path().to_path_buf())),
        prompt_id: Arc::new(Mutex::new(String::new())),
    });
    set_workspace_roots(&seam_host, &[extra_dir.path().to_path_buf()]);

    let host =
        McpHost::connect(seam_host.clone(), vec![stdio_spec("srv", "user", &script, &[])], "ua")
            .await;
    assert_eq!(host.status_of("srv"), Some("connected"));

    let elicited =
        host.call("srv", "elicit", &json!({}), "toolu-elicit").await.expect("elicit call");
    let reply = &elicited["structuredContent"];
    assert_eq!(reply["id"], json!("srv-elicit-1"));
    assert_eq!(reply["result"]["action"], json!("accept"));
    assert_eq!(reply["result"]["content"], json!({"name": "Ved"}));
    assert_eq!(json_text_block(&elicited), *reply);
    let asks = channel.asks();
    assert_eq!(asks.len(), 1);
    let ask = &asks[0];
    assert_eq!(ask["subtype"], json!("elicitation"));
    assert_eq!(ask["mcp_server_name"], json!("srv"));
    assert_eq!(ask["message"], json!("Your name?"));
    assert_eq!(ask["mode"], json!("form"));
    assert_eq!(
        ask["requested_schema"],
        json!({
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "required": ["name"],
        })
    );
    assert!(ask.get("url").is_none(), "a form ask carries no url");
    assert!(ask.get("elicitation_id").is_none(), "no id was sent, so no ask id");

    let roots = host.call("srv", "roots", &json!({}), "toolu-roots").await.expect("roots call");
    set_workspace_roots(&seam_host, &[]);
    let reply = &roots["structuredContent"];
    assert_eq!(reply["id"], json!("srv-roots-1"));
    assert_eq!(
        reply["result"]["roots"],
        json!([
            {"uri": crate::support::file_uri(cwd_dir.path())},
            {"uri": crate::support::file_uri(extra_dir.path())},
        ])
    );
    assert_eq!(json_text_block(&roots), *reply);

    test.hook_event(HookEvent::Elicitation, vec![hook_run_elicitation("decline", None)]);
    let declined =
        host.call("srv", "url", &json!({}), "toolu-url").await.expect("declined wrapper");
    assert_eq!(declined["isError"], json!(true));
    assert_eq!(declined["urlElicitationDeclined"], json!({"url": "https://example.test/auth"}));
    assert_eq!(
        declined["content"],
        json!(
            "URL elicitation was declined by a hook. The tool \"url\" could not complete because it requires the user to open a URL."
        )
    );
    assert_eq!(channel.asks().len(), 1, "the hook decline opens no dialog ask");
    let runs = test.hook_runs();
    assert_eq!(
        runs.len(),
        2,
        "the form flow recorded ElicitationResult, then the URL decline recorded Elicitation"
    );
    let form_result = runs
        .iter()
        .find(|run| run.event == HookEvent::ElicitationResult)
        .expect("the form flow's ElicitationResult run");
    assert_eq!(form_result.input["hook_event_name"], json!("ElicitationResult"));
    assert_eq!(form_result.input["mcp_server_name"], json!("srv"));
    assert_eq!(form_result.input["mode"], json!("form"));
    assert_eq!(form_result.input["action"], json!("accept"));
    assert_eq!(form_result.input["content"], json!({"name": "Ved"}));
    assert_eq!(form_result.input["session_id"], json!("sess-it"));
    let hook_run = runs
        .iter()
        .find(|run| run.event == HookEvent::Elicitation)
        .expect("the URL elicitation's Elicitation run");
    assert_eq!(hook_run.input["hook_event_name"], json!("Elicitation"));
    assert_eq!(hook_run.input["mcp_server_name"], json!("srv"));
    assert_eq!(hook_run.input["mode"], json!("url"));
    assert_eq!(hook_run.input["url"], json!("https://example.test/auth"));
    assert_eq!(hook_run.input["elicitation_id"], json!("el-1"));
    assert_eq!(hook_run.input["message"], json!("Open the auth page"));
    assert_eq!(hook_run.input["session_id"], json!("sess-it"));
}

#[tokio::test]
async fn url_elicitation_retry_asks_the_host_and_succeeds() {
    let temp = TempDir::new("url-accept-it");
    let script = write_python_server(temp.path(), STDIO_URL_SERVER);
    let channel = RecordingControlChannel::new()
        .with_ask_answer(control_success(json!({"action": "accept"})));
    let test = TestHost::new().recording_control(channel.clone());
    let spec = stdio_spec("srv", "user", &script, &[("MCP_TEST_URL", "https://example.test/auth")]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));

    let result = host
        .call("srv", "needs_url", &json!({"x": 1}), "toolu-url")
        .await
        .expect("the retried call succeeds");
    assert_eq!(result["content"][0]["text"], json!("completed after url"));
    let asks = channel.asks();
    assert_eq!(asks.len(), 1);
    let ask = &asks[0];
    assert_eq!(ask["subtype"], json!("elicitation"));
    assert_eq!(ask["mcp_server_name"], json!("srv"));
    assert_eq!(ask["message"], json!("Open the auth page"));
    assert_eq!(ask["mode"], json!("url"));
    assert_eq!(ask["url"], json!("https://example.test/auth"));
    assert_eq!(ask["elicitation_id"], json!("el-1"));
}

#[tokio::test]
async fn control_call_reports_a_long_url_without_opening_a_dialog() {
    let temp = TempDir::new("url-long-it");
    let script = write_python_server(temp.path(), STDIO_URL_SERVER);
    let long_url = format!("https://example.test/{}", "a".repeat(9000));
    let channel = RecordingControlChannel::new();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = stdio_spec("srv", "user", &script, &[("MCP_TEST_URL", long_url.as_str())]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));

    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let error = wait_within(
        "long-url control call",
        host.control_call("srv", "needs_url", &json!({}), abort, deadline),
    )
    .await
    .expect_err("a declined URL elicitation is a control error");
    assert!(error.is_url_elicitation());
    assert_eq!(error.code(), None);
    assert_eq!(
        error.message(),
        format!(
            "URL elicitation required (open URL, then retry mcp_call): {ELICITATION_URL_TOO_LONG} \u{2014} URL elicitation was canceled by the user. The tool \"needs_url\" could not complete because it requires the user to open a URL."
        )
    );
    assert!(channel.asks().is_empty(), "the control path runs no host dialog ask");
}

#[tokio::test]
async fn dropping_the_stdio_client_aborts_a_pending_server_request_handler() {
    let temp = TempDir::new("stdio-handler-drop-it");
    let script = write_python_server(temp.path(), STDIO_ELICIT_SERVER);
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel);
    let seam_host = test.host();
    let live_session: LiveSessionCell =
        Arc::new(Mutex::new(LiveSession::new("sess-it", "/tmp/handler-drop-it.jsonl")));
    install_elicitation_context(ElicitationContext {
        host: seam_host.clone(),
        live_session,
        live_cwd: Arc::new(Mutex::new(std::path::PathBuf::from("/work"))),
        prompt_id: Arc::new(Mutex::new(String::new())),
    });
    let spec = stdio_spec("srv", "user", &script, &[]);
    let host = Arc::new(McpHost::connect(seam_host, vec![spec], "ua").await);
    assert_eq!(host.status_of("srv"), Some("connected"));
    let activity = {
        let client = host
            .read_servers()
            .iter()
            .find(|server| server.name == "srv")
            .and_then(|server| server.client.clone())
            .expect("the connected client");
        let guard = client.lock().await;
        guard.connection_activity()
    };
    let call_host = Arc::clone(&host);
    let call =
        tokio::spawn(
            async move { call_host.call("srv", "elicit", &json!({}), "toolu-elicit").await },
        );
    wait_until("the stdio handler opens the elicitation", || activity.pending_elicitations() == 1)
        .await;
    call.abort();
    let _ = call.await;
    drop(host);
    wait_until("the dropped stdio client aborts the handler", || {
        activity.pending_elicitations() == 0
    })
    .await;
}
