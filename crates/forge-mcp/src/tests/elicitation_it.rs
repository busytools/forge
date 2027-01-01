//! End-to-end elicitation integration tests: the server-initiated
//! `elicitation/create` form and `roots/list` requests over stdio with the
//! installed elicitation context, the URL-elicitation `-32042` retry loop,
//! hook decline, and the long-URL control refusal.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::call::ConnectionActivity;
use crate::config::McpHost;
use crate::elicitation::{
    ELICITATION_URL_TOO_LONG, ElicitationContext, install_elicitation_context, set_workspace_roots,
};
use crate::host::{AbortHandle, HookEvent, LiveSession, LiveSessionCell};

use super::it_support::{
    connect_remote_withdraw, start_remote_withdraw, stdio_spec, wait_until, wait_within,
};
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

/// A stdio MCP server whose `echo` tool sends an `elicitation/create` request
/// (id 900) mid-call and follows `MCP_TEST_MODE`: `cancel` waits for
/// `MCP_TEST_GO`, sends `notifications/cancelled` for id 900, waits for
/// `MCP_TEST_GO2` and answers the call `after-cancel`; `stale` waits for
/// `MCP_TEST_GO` and answers `after-stale`; `exit` waits for `MCP_TEST_GO`,
/// logs `{"exiting":true}` and exits; `answered-cancel` sends
/// `notifications/cancelled` and `after-answered-cancel` once a reply for id
/// 900 arrives. The idle modes send an `elicitation/create` id 900 when
/// `notifications/initialized` arrives, with no tool call active:
/// `idle-exit` holds a `tools/call` silently until `MCP_TEST_GO`, then logs
/// `{"exiting":true}` and exits; `idle` logs incoming messages and answers
/// nothing else; `overflow` waits for `MCP_TEST_GO` on a background thread and
/// writes a 17,000,000-byte line to stdout. A `quiet` tool replies immediately
/// with `quiet` for its id and logs the reply frame. Every received message is
/// appended as one JSON line to `MCP_TEST_LOG`, carrying only the `method`,
/// `id` and `result` fields it has.
pub const STDIO_WITHDRAW_SERVER: &str = r#"import json
import os
import sys
import threading
import time

log_path = os.environ["MCP_TEST_LOG"]
mode = os.environ.get("MCP_TEST_MODE", "")
go = os.environ.get("MCP_TEST_GO", "")
go2 = os.environ.get("MCP_TEST_GO2", "")


def log_entry(entry):
    with open(log_path, "a") as handle:
        handle.write(json.dumps(entry) + "\n")
        handle.flush()


def log_message(message):
    log_entry({key: message[key] for key in ("method", "id", "result") if key in message})


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def send_result(request_id, result):
    send({"jsonrpc": "2.0", "id": request_id, "result": result})


def send_cancel():
    send(
        {
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 900, "reason": "probe cancel"},
        }
    )


def send_elicitation():
    send(
        {
            "jsonrpc": "2.0",
            "id": 900,
            "method": "elicitation/create",
            "params": {
                "message": "Q?",
                "requestedSchema": {
                    "type": "object",
                    "properties": {"name": {"type": "string"}},
                },
            },
        }
    )


def text_result(text):
    return {"content": [{"type": "text", "text": text}]}


def wait_for(path):
    deadline = time.time() + 10
    while time.time() < deadline:
        if os.path.exists(path):
            return
        time.sleep(0.01)


def overflow_after_go():
    wait_for(go)
    try:
        sys.stdout.write("x" * 17000000)
        sys.stdout.flush()
    except Exception:
        pass
    time.sleep(30)


call_id = None

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    log_message(message)
    method = message.get("method")
    request_id = message.get("id")
    if method is None:
        if request_id == 900 and mode == "answered-cancel" and call_id is not None:
            send_cancel()
            send_result(call_id, text_result("after-answered-cancel"))
        continue
    if method == "initialize":
        send_result(
            request_id,
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "withdrawmock", "version": "1.0.0"},
            },
        )
    elif method == "notifications/initialized":
        if mode in ("idle-exit", "idle", "overflow"):
            send_elicitation()
        if mode == "overflow":
            threading.Thread(target=overflow_after_go, daemon=True).start()
        continue
    elif method == "tools/list":
        send_result(
            request_id,
            {
                "tools": [
                    {"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}},
                    {
                        "name": "quiet",
                        "description": "Reply quietly",
                        "inputSchema": {"type": "object"},
                    },
                ]
            },
        )
    elif method == "tools/call":
        call_id = request_id
        params = message.get("params") or {}
        if params.get("name") == "quiet":
            reply = text_result("quiet")
            log_entry({"id": call_id, "result": reply})
            send_result(call_id, reply)
            continue
        if mode == "idle-exit":
            wait_for(go)
            log_entry({"exiting": True})
            os._exit(0)
        if mode in ("idle", "overflow"):
            continue
        send_elicitation()
        if mode == "cancel":
            wait_for(go)
            send_cancel()
            wait_for(go2)
            send_result(call_id, text_result("after-cancel"))
        elif mode == "stale":
            wait_for(go)
            send_result(call_id, text_result("after-stale"))
        elif mode == "exit":
            wait_for(go)
            log_entry({"exiting": True})
            os._exit(0)
    elif request_id is not None:
        send_result(request_id, {})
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
    let test = TestHost::new().recording_control(channel.clone());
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
    assert_eq!(channel.cancel_count(), 1, "the dropped stdio client withdraws the pending ask");
}

struct StdioWithdraw {
    _temp: TempDir,
    go: std::path::PathBuf,
    go2: std::path::PathBuf,
    log: std::path::PathBuf,
    channel: RecordingControlChannel,
    /// Kept alive for the test duration; dropping the host closes the connection.
    host: Arc<McpHost>,
    activity: Arc<ConnectionActivity>,
    call: tokio::task::JoinHandle<Result<Value, String>>,
}

async fn start_stdio_withdraw(mode: &str, channel: RecordingControlChannel) -> StdioWithdraw {
    let temp = TempDir::new("stdio-withdraw-it");
    let script = write_python_server(temp.path(), STDIO_WITHDRAW_SERVER);
    let go = temp.join("go");
    let go2 = temp.join("go2");
    let log = temp.join("log.jsonl");
    let test = TestHost::new().recording_control(channel.clone());
    let first_go = go.to_string_lossy().into_owned();
    let second_go = go2.to_string_lossy().into_owned();
    let log_text = log.to_string_lossy().into_owned();
    let spec = stdio_spec(
        "srv",
        "user",
        &script,
        &[
            ("MCP_TEST_MODE", mode),
            ("MCP_TEST_LOG", log_text.as_str()),
            ("MCP_TEST_GO", first_go.as_str()),
            ("MCP_TEST_GO2", second_go.as_str()),
        ],
    );
    let (host, activity, call) = start_remote_withdraw(&test, spec).await;
    StdioWithdraw { _temp: temp, go, go2, log, channel, host, activity, call }
}

struct StdioIdleWithdraw {
    _temp: TempDir,
    go: std::path::PathBuf,
    log: std::path::PathBuf,
    channel: RecordingControlChannel,
    /// Kept alive for the test duration; dropping the host closes the connection.
    host: Arc<McpHost>,
    activity: Arc<ConnectionActivity>,
}

async fn start_stdio_idle_withdraw(
    mode: &str,
    channel: RecordingControlChannel,
) -> StdioIdleWithdraw {
    let temp = TempDir::new("stdio-idle-withdraw-it");
    let script = write_python_server(temp.path(), STDIO_WITHDRAW_SERVER);
    let go = temp.join("go");
    let log = temp.join("log.jsonl");
    let test = TestHost::new().recording_control(channel.clone());
    let first_go = go.to_string_lossy().into_owned();
    let log_text = log.to_string_lossy().into_owned();
    let spec = stdio_spec(
        "srv",
        "user",
        &script,
        &[
            ("MCP_TEST_MODE", mode),
            ("MCP_TEST_LOG", log_text.as_str()),
            ("MCP_TEST_GO", first_go.as_str()),
        ],
    );
    let (host, activity) = connect_remote_withdraw(&test, spec).await;
    StdioIdleWithdraw { _temp: temp, go, log, channel, host, activity }
}

fn log_entries(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn reply_frames(entries: &[Value], id: u64) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| {
            entry.get("id").and_then(Value::as_u64) == Some(id) && entry.get("method").is_none()
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn stdio_server_cancel_withdraws_the_pending_elicitation_and_suppresses_the_reply() {
    let fixture =
        start_stdio_withdraw("cancel", RecordingControlChannel::new().with_ask_pending()).await;
    wait_until("the stdio elicitation ask opens", || fixture.channel.asks().len() == 1).await;
    assert_eq!(fixture.channel.asks()[0]["subtype"], json!("elicitation"));
    std::fs::write(&fixture.go, "").expect("write the go file");
    wait_until("the server cancel withdraws the ask", || fixture.channel.cancel_count() == 1).await;
    std::fs::write(&fixture.go2, "").expect("write the go2 file");
    let result = wait_within("the cancelled stdio call", fixture.call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-cancel"));
    wait_until("the pending elicitation count clears", || {
        fixture.activity.pending_elicitations() == 0
    })
    .await;
    wait_until("the stdio handler latch clears", || {
        fixture.activity.pending_server_requests() == 0
    })
    .await;
    let quiet = fixture
        .host
        .call("srv", "quiet", &json!({}), "toolu-quiet")
        .await
        .expect("the quiet call answers");
    assert_eq!(quiet["content"][0]["text"], json!("quiet"));
    wait_until("the quiet reply is logged", || {
        log_entries(&fixture.log).iter().any(|entry| {
            entry.get("method").is_none()
                && entry.get("id").is_some()
                && entry["result"]["content"][0]["text"] == json!("quiet")
        })
    })
    .await;
    let entries = log_entries(&fixture.log);
    assert!(
        reply_frames(&entries, 900).is_empty(),
        "no reply frame for id 900 reaches the server: {entries:?}"
    );
}

#[tokio::test]
async fn stdio_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let fixture =
        start_stdio_withdraw("stale", RecordingControlChannel::new().with_ask_pending()).await;
    wait_until("the stdio elicitation ask opens", || fixture.channel.asks().len() == 1).await;
    std::fs::write(&fixture.go, "").expect("write the go file");
    let result = wait_within("the settled stdio call", fixture.call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    assert_eq!(
        fixture.channel.cancel_count(),
        1,
        "the call settle withdraws the ask before the result returns"
    );
    wait_until("the cancel reply reaches the server", || {
        reply_frames(&log_entries(&fixture.log), 900)
            .iter()
            .any(|reply| reply["result"]["action"] == json!("cancel"))
    })
    .await;
}

#[tokio::test]
async fn stdio_connection_close_withdraws_the_pending_elicitation() {
    let fixture =
        start_stdio_idle_withdraw("idle-exit", RecordingControlChannel::new().with_ask_pending())
            .await;
    wait_until("the stdio elicitation ask opens", || fixture.channel.asks().len() == 1).await;
    assert_eq!(fixture.channel.asks()[0]["subtype"], json!("elicitation"));
    assert_eq!(fixture.channel.cancel_count(), 0, "the idle ask is still pending");
    let call_host = Arc::clone(&fixture.host);
    let call =
        tokio::spawn(async move { call_host.call("srv", "echo", &json!({}), "toolu-1").await });
    wait_until("the server logs the echo call", || {
        log_entries(&fixture.log)
            .iter()
            .any(|entry| entry.get("method") == Some(&json!("tools/call")))
    })
    .await;
    std::fs::write(&fixture.go, "").expect("write the go file");
    let error = wait_within("the closed stdio call", call)
        .await
        .expect("the call task")
        .expect_err("the closed connection fails the call");
    assert_eq!(error, "Connection closed");
    assert_eq!(
        fixture.channel.cancel_count(),
        1,
        "connection close withdraws the idle ask before the call settles"
    );
    wait_until("the stdio handler latch clears", || {
        fixture.activity.pending_server_requests() == 0
    })
    .await;
    let entries = log_entries(&fixture.log);
    assert!(
        entries.iter().any(|entry| entry.get("exiting") == Some(&json!(true))),
        "the server logged its exit: {entries:?}"
    );
    // The server has exited before any client write can reach it, so this
    // test cannot observe a stray reply; the no-reply suppression is covered
    // by the cancel test's barrier.
}

#[tokio::test]
async fn dropping_the_stdio_client_withdraws_an_idle_pending_elicitation() {
    let fixture =
        start_stdio_idle_withdraw("idle", RecordingControlChannel::new().with_ask_pending()).await;
    wait_until("the stdio elicitation ask opens", || fixture.channel.asks().len() == 1).await;
    assert_eq!(fixture.channel.asks()[0]["subtype"], json!("elicitation"));
    assert_eq!(fixture.channel.cancel_count(), 0, "the idle ask is still pending");
    drop(fixture.host);
    wait_until("the dropped stdio client withdraws the idle ask", || {
        fixture.channel.cancel_count() == 1
    })
    .await;
    wait_until("the stdio handler latch clears", || {
        fixture.activity.pending_server_requests() == 0
    })
    .await;
}

#[tokio::test]
async fn stdio_reader_read_error_withdraws_an_idle_pending_elicitation() {
    let fixture =
        start_stdio_idle_withdraw("overflow", RecordingControlChannel::new().with_ask_pending())
            .await;
    wait_until("the stdio elicitation ask opens", || fixture.channel.asks().len() == 1).await;
    assert_eq!(fixture.channel.asks()[0]["subtype"], json!("elicitation"));
    assert_eq!(fixture.channel.cancel_count(), 0, "the idle ask is still pending");
    std::fs::write(&fixture.go, "").expect("write the go file");
    wait_until("the reader read error withdraws the idle ask", || {
        fixture.channel.cancel_count() == 1
    })
    .await;
    wait_until("the stdio handler latch clears", || {
        fixture.activity.pending_server_requests() == 0
    })
    .await;
}

#[tokio::test]
async fn stdio_host_answer_is_delivered_and_a_late_cancel_is_silent() {
    let channel = RecordingControlChannel::new()
        .with_ask_answer(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    let fixture = start_stdio_withdraw("answered-cancel", channel).await;
    let result = wait_within("the answered stdio call", fixture.call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-answered-cancel"));
    wait_until("the accept reply reaches the server", || {
        reply_frames(&log_entries(&fixture.log), 900)
            .iter()
            .any(|reply| reply["result"]["action"] == json!("accept"))
    })
    .await;
    assert_eq!(
        fixture.channel.cancel_count(),
        0,
        "the late cancel never withdraws the answered ask"
    );
    let replies = reply_frames(&log_entries(&fixture.log), 900);
    assert_eq!(replies.len(), 1, "exactly one reply frame for id 900: {replies:?}");
    assert_eq!(replies[0]["result"]["content"]["name"], json!("Ved"));
}
