//! End-to-end integration tests over the modern-era (2026-07-28) wire: the
//! `server/discover` negotiation over HTTP and stdio, modern list schemas,
//! and the `input_required` auto-fulfil/replay loop including its 10-round
//! cap.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::config::McpHost;

use super::it_support::{
    HttpRequest, MockResponse, http_spec, spawn_mock_server, stdio_spec, wait_within,
};
use super::{TempDir, TestHost, write_python_server};

fn modern_tool_calls(recorded: &[HttpRequest], name: &str) -> Vec<Value> {
    recorded
        .iter()
        .filter_map(HttpRequest::json)
        .filter(|body| {
            body["method"] == json!("tools/call") && body["params"]["name"] == json!(name)
        })
        .filter_map(|body| body["params"].as_object().cloned().map(Value::Object))
        .collect()
}

#[tokio::test]
async fn modern_http_connect_fulfils_input_required_and_caps_the_rounds() {
    let recorded: Arc<Mutex<Vec<HttpRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_handler = Arc::clone(&recorded);
    let server = spawn_mock_server(move |request| {
        recorded_handler.lock().expect("recorded").push(request.clone());
        let body = request.json().unwrap_or(Value::Null);
        let method = body.get("method").and_then(Value::as_str).unwrap_or_default();
        let id = body.get("id").cloned().unwrap_or(Value::Null);
        match method {
            "server/discover" => MockResponse::Json {
                status: 200,
                body: json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "supportedVersions": ["2026-07-28"],
                        "capabilities": {"tools": {}},
                        "resultType": "complete",
                        "ttlMs": 0,
                        "cacheScope": "private",
                        "_meta": {
                            "io.modelcontextprotocol/serverInfo": {
                                "name": "modernmock",
                                "version": "1.0.0",
                            },
                        },
                    },
                })
                .to_string(),
            },
            "initialize" => MockResponse::Json {
                status: 200,
                body: json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2026-07-28",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "modernmock", "version": "1.0.0"},
                    },
                })
                .to_string(),
            },
            "tools/list" => MockResponse::Json {
                status: 200,
                body: json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "resultType": "complete",
                        "ttlMs": 0,
                        "cacheScope": "private",
                        "tools": [
                            {"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}},
                            {"name": "state_only", "description": "State", "inputSchema": {"type": "object"}},
                            {"name": "roots_only", "description": "Roots", "inputSchema": {"type": "object"}},
                            {"name": "always", "description": "Always", "inputSchema": {"type": "object"}},
                        ],
                    },
                })
                .to_string(),
            },
            "tools/call" => {
                let params = body.get("params").cloned().unwrap_or(Value::Null);
                let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
                let has_responses = params.get("inputResponses").is_some();
                let has_state = params.get("requestState").is_some();
                let result = match name {
                    "echo" if !has_responses && !has_state => json!({
                        "resultType": "input_required",
                        "inputRequests": {"r1": {"method": "roots/list"}},
                        "requestState": "st-1",
                    }),
                    "state_only" if !has_state => json!({
                        "resultType": "input_required",
                        "requestState": "st-2",
                    }),
                    "roots_only" if !has_responses => json!({
                        "resultType": "input_required",
                        "inputRequests": {"r1": {"method": "roots/list"}},
                    }),
                    "always" => json!({
                        "resultType": "input_required",
                        "inputRequests": {"r1": {"method": "roots/list"}},
                        "requestState": "st-loop",
                    }),
                    _ => json!({
                        "resultType": "complete",
                        "content": [{"type": "text", "text": format!("{name} done")}],
                    }),
                };
                MockResponse::Json {
                    status: 200,
                    body: json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
                }
            }
            _ => MockResponse::Status(202),
        }
    })
    .await;

    let test = TestHost::new().installed_cwd(Path::new("/work"));
    let spec = http_spec("modern", "user", &server.url("/mcp"));
    let host =
        Box::pin(wait_within("modern connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("modern"), Some("connected"));
    assert_eq!(
        host.tool_names(),
        vec![
            "mcp__modern__always".to_owned(),
            "mcp__modern__echo".to_owned(),
            "mcp__modern__roots_only".to_owned(),
            "mcp__modern__state_only".to_owned(),
        ]
    );
    let live = host.status_rows_live();
    assert_eq!(live[0]["serverInfo"]["name"], json!("modernmock"));

    let echoed = Box::pin(wait_within(
        "modern echo call",
        host.call("modern", "echo", &json!({"text": "hi"}), "toolu-modern"),
    ))
    .await
    .expect("the input_required replay completes");
    assert_eq!(echoed["resultType"], json!("complete"));
    assert_eq!(echoed["content"][0]["text"], json!("echo done"));

    let state_only = Box::pin(wait_within(
        "state-only replay",
        host.call("modern", "state_only", &json!({}), "toolu-state"),
    ))
    .await
    .expect("the state-only replay completes");
    assert_eq!(state_only["resultType"], json!("complete"));
    assert_eq!(state_only["content"][0]["text"], json!("state_only done"));

    let roots_only = Box::pin(wait_within(
        "roots-only replay",
        host.call("modern", "roots_only", &json!({}), "toolu-roots"),
    ))
    .await
    .expect("the roots-only replay completes");
    assert_eq!(roots_only["resultType"], json!("complete"));
    assert_eq!(roots_only["content"][0]["text"], json!("roots_only done"));

    let exhausted = Box::pin(wait_within(
        "always input_required",
        host.call("modern", "always", &json!({}), "toolu-always"),
    ))
    .await
    .expect_err("a server always answering input_required exhausts the cap");
    assert_eq!(
        exhausted,
        "Multi-round-trip request 'tools/call' still required input after 10 rounds (inputRequired.maxRounds)"
    );

    let recorded = recorded.lock().expect("recorded").clone();
    let first = recorded.first().expect("the probe is the first request");
    assert_eq!(first.json().expect("probe body")["method"], json!("server/discover"));
    assert_eq!(first.header("mcp-protocol-version"), Some("2026-07-28"));
    assert!(
        recorded
            .iter()
            .all(|request| request.json().is_none_or(|body| body["method"] != json!("initialize"))),
        "the modern discover handshake replaces initialize"
    );

    let echo_calls = modern_tool_calls(&recorded, "echo");
    assert_eq!(echo_calls.len(), 2, "one input_required round then the replay");
    assert!(echo_calls[0].get("inputResponses").is_none());
    assert!(echo_calls[0].get("requestState").is_none());
    let echo_replay = &echo_calls[1];
    assert_eq!(echo_replay["name"], json!("echo"));
    assert_eq!(echo_replay["arguments"], json!({"text": "hi"}));
    assert_eq!(echo_replay["inputResponses"], json!({"r1": {"roots": [{"uri": "file:///work"}]}}));
    assert_eq!(echo_replay["requestState"], json!("st-1"));
    assert_eq!(
        echo_replay["_meta"]["io.modelcontextprotocol/protocolVersion"],
        json!("2026-07-28")
    );

    let state_calls = modern_tool_calls(&recorded, "state_only");
    assert_eq!(state_calls.len(), 2);
    let state_replay = &state_calls[1];
    assert_eq!(state_replay["requestState"], json!("st-2"));
    assert!(state_replay.get("inputResponses").is_none());

    let roots_calls = modern_tool_calls(&recorded, "roots_only");
    assert_eq!(roots_calls.len(), 2);
    let roots_replay = &roots_calls[1];
    assert_eq!(roots_replay["inputResponses"], json!({"r1": {"roots": [{"uri": "file:///work"}]}}));
    assert!(roots_replay.get("requestState").is_none());

    let always_calls = modern_tool_calls(&recorded, "always");
    assert_eq!(always_calls.len(), 11, "ten fulfilled rounds and the failed eleventh");
    let always_replay = &always_calls[10];
    assert_eq!(always_replay["requestState"], json!("st-loop"));
    assert_eq!(
        always_replay["inputResponses"],
        json!({"r1": {"roots": [{"uri": "file:///work"}]}})
    );
}

/// A stdio MCP server (python3) answering the modern-era `server/discover`
/// probe with `2026-07-28`, the modern `tools/list` result and a complete
/// modern `tools/call` result. Every request message is appended to the
/// `MCP_TEST_REQUEST_LOG` file so the test can assert the modern envelope and
/// the absent legacy handshake.
const MODERN_STDIO_SERVER: &str = r#"import json
import os
import sys

log_path = os.environ.get("MCP_TEST_REQUEST_LOG", "")


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    if log_path:
        with open(log_path, "a") as handle:
            handle.write(json.dumps(message) + "\n")
    method = message.get("method")
    request_id = message.get("id")
    if method == "server/discover":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}},
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                    "_meta": {
                        "io.modelcontextprotocol/serverInfo": {
                            "name": "modernstdio",
                            "version": "1.0.0",
                        },
                    },
                },
            }
        )
    elif method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2026-07-28",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "modernstdio", "version": "1.0.0"},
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
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                    "tools": [
                        {
                            "name": "echo",
                            "description": "Echo",
                            "inputSchema": {"type": "object"},
                        }
                    ],
                },
            }
        )
    elif method == "tools/call":
        params = message.get("params") or {}
        name = params.get("name", "")
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "resultType": "complete",
                    "content": [{"type": "text", "text": f"{name} done"}],
                },
            }
        )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A modern stdio MCP server whose first `tools/call` answers a `-32020`
/// HeaderMismatch, whose `tools/list` is answered only at connect and
/// ignored afterwards, and whose later `tools/call` succeeds, so a refresh
/// that outlives its deadline is observable.
const MODERN_STDIO_HEADER_MISMATCH_SERVER: &str = r#"import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


tools_listed = False
mismatch_sent = False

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
    if method == "server/discover":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}},
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                    "_meta": {
                        "io.modelcontextprotocol/serverInfo": {
                            "name": "modernmismatch",
                            "version": "1.0.0",
                        },
                    },
                },
            }
        )
    elif method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2026-07-28",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "modernmismatch", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        if tools_listed:
            continue
        tools_listed = True
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "resultType": "complete",
                    "ttlMs": 0,
                    "cacheScope": "private",
                    "tools": [
                        {
                            "name": "echo",
                            "description": "Echo",
                            "inputSchema": {"type": "object"},
                        }
                    ],
                },
            }
        )
    elif method == "tools/call":
        if not mismatch_sent:
            mismatch_sent = True
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "error": {"code": -32020, "message": "Header mismatch"},
                }
            )
        else:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "resultType": "complete",
                        "content": [{"type": "text", "text": "refreshed echo"}],
                    },
                }
            )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

#[tokio::test]
async fn modern_header_mismatch_refresh_is_bounded_when_tools_list_is_silent() {
    let temp = TempDir::new("modern-header-mismatch-it");
    let script = write_python_server(temp.path(), MODERN_STDIO_HEADER_MISMATCH_SERVER);
    let test = TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "auto");
    let spec = stdio_spec("modern", "user", &script, &[]);
    let host = Box::pin(wait_within(
        "modern mismatch connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("modern"), Some("connected"));
    test.env("MCP_TIMEOUT", "300");
    let started = std::time::Instant::now();
    let echoed = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        host.call("modern", "echo", &json!({"text": "hi"}), "toolu-modern-mismatch"),
    )
    .await
    .expect("the silent tools/list refresh is bounded")
    .expect("the retried call succeeds after the bounded refresh");
    assert_eq!(echoed["content"][0]["text"], json!("refreshed echo"));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "the refresh settled at the connect budget"
    );
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        host.call("modern", "echo", &json!({"text": "again"}), "toolu-modern-mismatch-2"),
    )
    .await
    .expect("a later call is bounded")
    .expect("the client lock is released after the timed-out refresh");
    assert_eq!(second["content"][0]["text"], json!("refreshed echo"));
}

#[tokio::test]
async fn modern_stdio_connect_lists_tools_and_calls_without_initialize() {
    let temp = TempDir::new("modern-stdio-it");
    let script = write_python_server(temp.path(), MODERN_STDIO_SERVER);
    let log = temp.join("requests.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let test = TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "auto");
    let spec =
        stdio_spec("modern", "user", &script, &[("MCP_TEST_REQUEST_LOG", log_text.as_str())]);
    let host = Box::pin(wait_within(
        "modern stdio connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("modern"), Some("connected"));
    assert_eq!(host.tool_names(), vec!["mcp__modern__echo".to_owned()]);
    let live = host.status_rows_live();
    assert_eq!(live[0]["serverInfo"]["name"], json!("modernstdio"));

    let echoed = Box::pin(wait_within(
        "modern stdio echo call",
        host.call("modern", "echo", &json!({"text": "hi"}), "toolu-modern-stdio"),
    ))
    .await
    .expect("the modern stdio call completes");
    assert_eq!(echoed["resultType"], json!("complete"));
    assert_eq!(echoed["content"][0]["text"], json!("echo done"));

    let recorded: Vec<Value> = std::fs::read_to_string(&log)
        .expect("the request log exists")
        .lines()
        .map(|line| serde_json::from_str(line).expect("a logged request is JSON"))
        .collect();
    let methods: Vec<&str> = recorded
        .iter()
        .filter_map(|message| message.get("method").and_then(Value::as_str))
        .collect();
    assert_eq!(
        methods,
        vec!["server/discover", "tools/list", "tools/call"],
        "the modern discover handshake replaces initialize over stdio too"
    );
    let discover = &recorded[0];
    assert_eq!(discover["id"], json!("server-discover-probe-1"));
    assert_eq!(
        discover["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        json!("2026-07-28")
    );
    assert_eq!(
        recorded[1]["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        json!("2026-07-28")
    );
    let call = &recorded[2];
    assert_eq!(call["params"]["name"], json!("echo"));
    assert_eq!(call["params"]["arguments"], json!({"text": "hi"}));
    assert_eq!(
        call["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        json!("2026-07-28")
    );
}

#[tokio::test]
async fn an_answered_error_clears_the_call_before_the_header_mismatch_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::call::{CallActivity, send_cancelled_notification};
    use crate::client::{CancelHandle, run_input_required_loop, run_modern_tool_call};
    use crate::control::STAGED_TIMEOUT_CANCEL_REASON;
    use crate::transport::stdio::ToolCallError;

    let temp = TempDir::new("modern-answered-error-retry-it");
    let script = write_python_server(temp.path(), MODERN_STDIO_SERVER);
    let test = TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "auto");
    let spec = stdio_spec("modern", "user", &script, &[]);
    let host = Box::pin(wait_within(
        "modern stdio connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("modern"), Some("connected"));
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "modern")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let connection = {
        let guard = client.lock().await;
        guard.connection_activity()
    };
    let activity = CallActivity::new(connection);
    let sent: Arc<Mutex<Vec<(u64, &'static str)>>> = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    let result = run_modern_tool_call(host.host(), &client, "echo", None, || {
        let host = host.host();
        let client = Arc::clone(&client);
        let activity = Arc::clone(&activity);
        let sent = Arc::clone(&sent);
        let attempts = Arc::clone(&attempts);
        async move {
            let first = attempts.fetch_add(1, Ordering::SeqCst) == 0;
            let round_activity = Arc::clone(&activity);
            run_input_required_loop(
                host,
                "modern",
                "tools/call",
                &client,
                &activity,
                move |_replay| {
                    let activity = Arc::clone(&round_activity);
                    let sent = Arc::clone(&sent);
                    async move {
                        if first {
                            activity.set_request_id(43);
                            activity.set_cancel_handle(CancelHandle::new(
                                move |id, reason, _deadline| async move {
                                    sent.lock().expect("sent").push((id, reason));
                                    Ok(())
                                },
                            ));
                            Err(ToolCallError::from_rpc_error(
                                &json!({"code": -32020, "message": "Header mismatch"}),
                            ))
                        } else {
                            assert_eq!(
                                activity.request_id(),
                                None,
                                "the answered round's request id is cleared before the retry"
                            );
                            assert!(
                                activity.take_cancel_handle().is_none(),
                                "the answered round's cancel handle is taken before the retry"
                            );
                            send_cancelled_notification(&activity, STAGED_TIMEOUT_CANCEL_REASON);
                            assert!(
                                sent.lock().expect("sent").is_empty(),
                                "no cancellation posts for the answered round before the retry"
                            );
                            Ok(json!({
                                "resultType": "complete",
                                "content": [{"type": "text", "text": "retried"}],
                            }))
                        }
                    }
                },
            )
            .await
        }
    })
    .await
    .expect("the header mismatch retry completes");
    assert_eq!(result["content"][0]["text"], json!("retried"));
    assert!(sent.lock().expect("sent").is_empty(), "no cancellation posts for the answered round");
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "the header mismatch retried once");
}
