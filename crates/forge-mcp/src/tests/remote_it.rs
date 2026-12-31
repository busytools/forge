//! End-to-end integration tests over the remote transports: a streamable-HTTP
//! mock session (JSON answers plus an SSE response stream carrying a
//! notification, server requests and the result), a legacy HTTP+SSE server,
//! the HTTP connect failure sentences, and a minimal RFC6455 WebSocket server
//! driven through `WsClient`, including the connect's retry-once on a closed
//! handshake.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::call::ConnectionActivity;
use crate::config::{ConnectBudget, ConnectFailure, HeadersHelper, McpHost, RemoteAuth};
use crate::host::AbortHandle;
use crate::transport::{ServerSpec, Transport, WsClient, connect_transport_within};

use super::it_support::{
    HttpRequest, MockResponse, http_spec, read_http_request, spawn_mock_server, sse_spec,
    wait_until, wait_within, ws_spec,
};
use super::{TempDir, TestHost, spawn_json_server, sse_frame};

async fn connect_and_status_row(test: &TestHost, spec: ServerSpec) -> (McpHost, Value) {
    let host =
        Box::pin(wait_within("remote connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    let rows = host.status_rows_live();
    assert_eq!(rows.len(), 1);
    (host, rows[0].clone())
}

#[tokio::test]
async fn streamable_http_connect_lists_calls_and_serves_a_response_stream_request() {
    let recorded: Arc<Mutex<Vec<HttpRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_handler = Arc::clone(&recorded);
    let replies_handler = Arc::clone(&replies);
    let server = spawn_mock_server(move |request| {
        recorded_handler.lock().expect("recorded").push(request.clone());
        if request.method == "GET" {
            return MockResponse::EventStream { frames: Vec::new(), keep_open: true };
        }
        let body = request.json().unwrap_or(Value::Null);
        let method = body.get("method").and_then(Value::as_str).map(str::to_owned);
        let id = body.get("id").cloned().unwrap_or(Value::Null);
        match method.as_deref() {
            Some("initialize") => MockResponse::Json {
                status: 200,
                body: json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "httpmock", "version": "1.0.0"},
                    },
                })
                .to_string(),
            },
            Some("tools/list") => MockResponse::Json {
                status: 200,
                body: json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [
                            {
                                "name": "echo",
                                "description": "Echo HTTP",
                                "inputSchema": {"type": "object"},
                            },
                            {
                                "name": "sse",
                                "description": "SSE call",
                                "inputSchema": {"type": "object"},
                            },
                        ]
                    },
                })
                .to_string(),
            },
            Some("tools/call") => {
                let name = body["params"]["name"].as_str().unwrap_or_default();
                if name == "sse" {
                    let mut frames = Vec::new();
                    frames.push(sse_frame(
                        Some("message"),
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/progress",
                            "params": {"progressToken": id, "progress": 1},
                        })
                        .to_string(),
                    ));
                    frames.push(sse_frame(
                        Some("message"),
                        &json!({
                            "jsonrpc": "2.0",
                            "id": "srv-ping-1",
                            "method": "ping",
                            "params": {},
                        })
                        .to_string(),
                    ));
                    frames.push(sse_frame(
                        Some("message"),
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{"type": "text", "text": "sse result"}]
                            },
                        })
                        .to_string(),
                    ));
                    frames.push(sse_frame(
                        Some("message"),
                        &json!({
                            "jsonrpc": "2.0",
                            "id": "srv-ping-2",
                            "method": "ping",
                            "params": {},
                        })
                        .to_string(),
                    ));
                    MockResponse::EventStream { frames, keep_open: false }
                } else {
                    MockResponse::Json {
                        status: 200,
                        body: json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{"type": "text", "text": "http echo"}]
                            },
                        })
                        .to_string(),
                    }
                }
            }
            None => {
                if body.get("id").is_some() {
                    replies_handler.lock().expect("replies").push(body);
                }
                MockResponse::Status(202)
            }
            Some(_) => MockResponse::Status(202),
        }
    })
    .await;

    let test = TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("http", "user", &server.url("/mcp"));
    let host =
        Box::pin(wait_within("http connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("http"), Some("connected"));
    assert_eq!(host.tool_names(), vec!["mcp__http__echo".to_owned(), "mcp__http__sse".to_owned()]);

    let echoed = host.call("http", "echo", &json!({}), "toolu-http-echo").await.expect("echo call");
    assert_eq!(echoed["content"][0]["text"], json!("http echo"));

    let streamed = Box::pin(wait_within(
        "sse tool call",
        host.call("http", "sse", &json!({}), "toolu-http-sse"),
    ))
    .await
    .expect("sse call");
    assert_eq!(streamed["content"][0]["text"], json!("sse result"));

    wait_until("both ping replies", || replies.lock().expect("replies").len() >= 2).await;
    let replies = replies.lock().expect("replies").clone();
    let mut ping_ids: Vec<String> = replies
        .iter()
        .filter_map(|reply| reply.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    ping_ids.sort();
    assert_eq!(ping_ids, vec!["srv-ping-1".to_owned(), "srv-ping-2".to_owned()]);
    for reply in &replies {
        assert_eq!(reply["jsonrpc"], json!("2.0"));
        assert_eq!(reply["result"], json!({}));
    }

    let recorded = recorded.lock().expect("recorded").clone();
    assert!(recorded.iter().any(|request| request.method == "GET"));
    assert!(recorded.iter().all(|request| request.path == "/mcp"));
    let call_request = recorded
        .iter()
        .find(|request| {
            request.json().is_some_and(|body| {
                body["method"] == json!("tools/call") && body["params"]["name"] == json!("sse")
            })
        })
        .expect("the sse tools/call request reaches the server");
    let parsed = call_request.json().expect("tools/call body json");
    assert_eq!(parsed["params"]["name"], json!("sse"));
    assert_eq!(call_request.header("mcp-method"), Some("tools/call"));
    assert_eq!(call_request.header("user-agent"), Some("ua"));
}

struct SseServerState {
    writer: tokio::sync::Mutex<Option<tokio::net::tcp::OwnedWriteHalf>>,
}

async fn serve_sse_connection(socket: TcpStream, state: Arc<SseServerState>) {
    let Some((mut socket, request)) = read_http_request(socket).await else {
        return;
    };
    if request.method == "GET" {
        let (mut read_half, mut write_half) = socket.into_split();
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";
        let endpoint = sse_frame(Some("endpoint"), "/messages?session=it-1");
        {
            let mut slot = state.writer.lock().await;
            let _ = write_half.write_all(head.as_bytes()).await;
            let _ = write_half.write_all(endpoint.as_bytes()).await;
            let _ = write_half.flush().await;
            *slot = Some(write_half);
        }
        let mut buffer = [0_u8; 64];
        loop {
            match read_half.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        return;
    }
    let body = request.json().unwrap_or(Value::Null);
    let method = body.get("method").and_then(Value::as_str).unwrap_or_default();
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let frame = match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "ssemock", "version": "1.0.0"},
            },
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [{
                    "name": "sse_echo",
                    "description": "Echo SSE",
                    "inputSchema": {"type": "object"},
                }]
            },
        })),
        "tools/call" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{"type": "text", "text": "sse echo result"}]
            },
        })),
        _ => None,
    };
    if let Some(frame) = frame {
        let mut slot = state.writer.lock().await;
        if let Some(write_half) = slot.as_mut() {
            let text = sse_frame(Some("message"), &frame.to_string());
            let _ = write_half.write_all(text.as_bytes()).await;
            let _ = write_half.flush().await;
        }
    }
    let head = "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.shutdown().await;
}

#[tokio::test]
async fn legacy_sse_connect_lists_tools_and_calls_a_tool() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind sse server");
    let address = listener.local_addr().expect("sse server address");
    let state = Arc::new(SseServerState { writer: tokio::sync::Mutex::new(None) });
    let accept_state = Arc::clone(&state);
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let state = Arc::clone(&accept_state);
            tokio::spawn(async move { serve_sse_connection(socket, state).await });
        }
    });

    let test = TestHost::new();
    let spec = sse_spec("sse", "user", &format!("http://{address}/sse"));
    let host =
        Box::pin(wait_within("sse connect", McpHost::connect(test.host(), vec![spec], "ua"))).await;
    assert_eq!(host.status_of("sse"), Some("connected"));
    assert_eq!(host.tool_names(), vec!["mcp__sse__sse_echo".to_owned()]);
    let result = Box::pin(wait_within(
        "sse tool call",
        host.call("sse", "sse_echo", &json!({"text": "hi"}), "toolu-sse"),
    ))
    .await
    .expect("sse tool call");
    assert_eq!(result["content"][0]["text"], json!("sse echo result"));
    task.abort();
}

#[tokio::test]
async fn http_connect_reports_a_non_200_json_error() {
    let (address, task) = spawn_json_server(500, json!({"error": "boom"}).to_string()).await;
    let test = TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("err", "user", &format!("http://{address}/mcp"));
    let (host, row) = Box::pin(connect_and_status_row(&test, spec)).await;
    assert_eq!(host.status_of("err"), Some("failed"));
    assert_eq!(row["status"], json!("failed"));
    assert_eq!(row["error"], json!("Error POSTing to endpoint: {\"error\":\"boom\"}"));
    assert_eq!(host.failed_tool_search_rows()[0]["errorCode"], json!("500"));
    task.abort();
}

#[tokio::test]
async fn http_connect_reports_a_json_parse_error_sentence() {
    let (address, task) = spawn_json_server(200, "not json".to_owned()).await;
    let test = TestHost::new()
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        .parse_error_text("Unexpected identifier \"not\"");
    let spec = http_spec("bad", "user", &format!("http://{address}/mcp"));
    let (host, row) = Box::pin(connect_and_status_row(&test, spec)).await;
    assert_eq!(host.status_of("bad"), Some("failed"));
    assert_eq!(row["status"], json!("failed"));
    assert_eq!(row["error"], json!("JSON Parse error: Unexpected identifier \"not\""));
    task.abort();
}

#[tokio::test]
async fn http_connect_reports_a_too_deep_json_body_once_with_the_depth_sentence() {
    let deep = format!(
        "{}0{}",
        "[".repeat(crate::support::JSON_MAX_DEPTH + 1),
        "]".repeat(crate::support::JSON_MAX_DEPTH + 1)
    );
    let (address, task) = spawn_json_server(200, deep).await;
    let test = TestHost::new()
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        .parse_error_text("serde recursion limit exceeded");
    let spec = http_spec("deep", "user", &format!("http://{address}/mcp"));
    let (host, row) = Box::pin(connect_and_status_row(&test, spec)).await;
    assert_eq!(host.status_of("deep"), Some("failed"));
    assert_eq!(row["status"], json!("failed"));
    assert_eq!(
        row["error"],
        json!(format!(
            "JSON Parse error: response nested deeper than {} levels",
            crate::support::JSON_MAX_DEPTH
        ))
    );
    assert_eq!(
        test.stderr_lines(),
        vec![format!(
            "MCP server deep: dropped a JSON payload nested deeper than {} levels",
            crate::support::JSON_MAX_DEPTH
        )]
    );
    task.abort();
}

#[tokio::test]
async fn http_connect_redacts_headers_helper_values_from_the_failure_sentence() {
    let temp = TempDir::new("helper-redaction");
    let helper = temp.write("helper.sh", "printf '{\"X-Api-Key\":\"helper-secret-0001\"}'\n");
    let server = spawn_mock_server(|request| {
        let echoed = request.header("x-api-key").unwrap_or("missing").to_owned();
        MockResponse::Json { status: 500, body: json!({"error": echoed}).to_string() }
    })
    .await;
    let test = TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let mut spec = http_spec("redact", "user", &server.url("/mcp"));
    if let Transport::Http { headers_helper, .. } = &mut spec.transport {
        *headers_helper = Some(HeadersHelper::configured(format!("sh '{}'", helper.display())));
    }
    let (host, row) = Box::pin(connect_and_status_row(&test, spec)).await;
    assert_eq!(host.status_of("redact"), Some("failed"));
    assert_eq!(
        row["error"],
        json!("Error POSTing to endpoint: {\"error\":\"[redacted]\"}"),
        "a headersHelper header value in the failure sentence is redacted"
    );
    let servers = host.read_servers();
    let stored = servers.iter().find(|entry| entry.name == "redact").expect("the row lands");
    match &stored.transport {
        Transport::Http { headers, headers_helper, .. } => {
            assert!(headers.is_empty(), "helper output is not cached on the row's transport");
            assert!(headers_helper.is_some(), "reconnect still runs the helper again");
        }
        other => panic!("unexpected transport: {other:?}"),
    }
}

#[tokio::test]
async fn http_connect_reports_a_404_endpoint_not_found() {
    let (address, task) = spawn_json_server(404, "Not Found".to_owned()).await;
    let test = TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("gone", "user", &format!("http://{address}/mcp"));
    let (host, row) = Box::pin(connect_and_status_row(&test, spec)).await;
    assert_eq!(host.status_of("gone"), Some("failed"));
    assert_eq!(row["status"], json!("failed"));
    assert_eq!(
        row["error"],
        json!(format!(
            "MCP endpoint not found at http://127.0.0.1:{}. Check the URL in your MCP config.",
            address.port()
        ))
    );
    assert_eq!(host.failed_tool_search_rows()[0]["errorCode"], json!("ENDPOINT_NOT_FOUND"));
    task.abort();
}

#[tokio::test]
async fn http_connect_refusal_reports_the_dial_sentence() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("reserve a port");
    let address = listener.local_addr().expect("reserved address");
    drop(listener);
    let test = TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("down", "user", &format!("http://{address}/mcp"));
    let (host, row) = Box::pin(connect_and_status_row(&test, spec)).await;
    assert_eq!(host.status_of("down"), Some("failed"));
    assert_eq!(row["status"], json!("failed"));
    assert_eq!(
        row["error"],
        json!("ECONNREFUSED: Unable to connect. Is the computer able to access the url?")
    );
    assert_eq!(host.failed_tool_search_rows()[0]["errorCode"], json!("ECONNREFUSED"));
}

struct WsAction {
    messages: Vec<Value>,
    close_after: bool,
}

fn ws_reply(id: &Value, result: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn handle_ws_message(message: &Value) -> WsAction {
    let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => WsAction {
            messages: vec![ws_reply(
                &id,
                &json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "wsmock", "version": "1.0.0"},
                }),
            )],
            close_after: false,
        },
        "tools/list" => WsAction {
            messages: vec![ws_reply(
                &id,
                &json!({"tools": [
                    {"name": "echo", "description": "Echo WS", "inputSchema": {"type": "object"}},
                    {"name": "close_now", "description": "Close now", "inputSchema": {"type": "object"}},
                ]}),
            )],
            close_after: false,
        },
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            if name == "echo" {
                WsAction {
                    messages: vec![
                        json!({
                            "jsonrpc": "2.0",
                            "id": "srv-ws-1",
                            "method": "ping",
                            "params": {},
                        }),
                        ws_reply(&id, &json!({"content": [{"type": "text", "text": "ws echo"}]})),
                    ],
                    close_after: false,
                }
            } else if name == "close_now" {
                WsAction {
                    messages: vec![ws_reply(
                        &id,
                        &json!({"content": [{"type": "text", "text": "closing"}]}),
                    )],
                    close_after: true,
                }
            } else {
                WsAction {
                    messages: vec![ws_reply(
                        &id,
                        &json!({"content": [{"type": "text", "text": "ok"}]}),
                    )],
                    close_after: false,
                }
            }
        }
        _ => WsAction { messages: Vec::new(), close_after: false },
    }
}

fn ws_accept(key: &str) -> String {
    use sha1::Digest as _;
    let mut hasher = sha1::Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    crate::support::base64_encode(&hasher.finalize())
}

fn encode_server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x80 | (opcode & 0x0f));
    if let Ok(len) = u8::try_from(payload.len()) {
        if len < 126 {
            frame.push(len);
        } else {
            frame.push(126);
            frame.extend_from_slice(&u16::from(len).to_be_bytes());
        }
    } else if let Ok(len) = u16::try_from(payload.len()) {
        frame.push(126);
        frame.extend_from_slice(&len.to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

async fn read_client_frame(
    socket: &mut TcpStream,
    buffer: &mut Vec<u8>,
) -> Option<(u8, bool, Vec<u8>, usize)> {
    loop {
        if let Some(frame) = crate::websocket::frame(buffer) {
            return Some(frame);
        }
        let mut chunk = [0_u8; 4096];
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// Completes the WebSocket upgrade on `socket`, returning the bytes read past
/// the request head.
async fn accept_ws_connection(socket: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let head_end = loop {
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                    break position + 4;
                }
            }
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let key = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("sec-websocket-key").then(|| value.trim().to_owned())
    })?;
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\nSec-WebSocket-Protocol: mcp\r\n\r\n",
        ws_accept(&key)
    );
    if socket.write_all(response.as_bytes()).await.is_err() {
        return None;
    }
    Some(buffer.split_off(head_end))
}

async fn serve_ws_connection(
    mut socket: TcpStream,
    received: &Arc<Mutex<Vec<Value>>>,
    close_after_first_message: bool,
    extra_after_initialize: &[String],
) {
    let Some(mut frames) = accept_ws_connection(&mut socket).await else {
        return;
    };
    let mut first_message = true;
    loop {
        let Some((opcode, _fin, payload, consumed)) =
            read_client_frame(&mut socket, &mut frames).await
        else {
            return;
        };
        frames.drain(..consumed);
        match opcode {
            0x1 => {
                let Ok(message) = serde_json::from_slice::<Value>(&payload) else {
                    continue;
                };
                received.lock().expect("received").push(message.clone());
                let close_handshake = close_after_first_message && first_message;
                first_message = false;
                if close_handshake {
                    let close = encode_server_frame(0x8, &[]);
                    let _ = socket.write_all(&close).await;
                    let _ = socket.shutdown().await;
                    return;
                }
                let action = handle_ws_message(&message);
                for outgoing in action.messages {
                    let frame = encode_server_frame(0x1, outgoing.to_string().as_bytes());
                    if socket.write_all(&frame).await.is_err() {
                        return;
                    }
                }
                if message.get("method") == Some(&json!("initialize")) {
                    for extra in extra_after_initialize {
                        let frame = encode_server_frame(0x1, extra.as_bytes());
                        if socket.write_all(&frame).await.is_err() {
                            return;
                        }
                    }
                }
                if action.close_after {
                    let close = encode_server_frame(0x8, &[]);
                    let _ = socket.write_all(&close).await;
                    let _ = socket.shutdown().await;
                    return;
                }
            }
            0x8 => {
                let close = encode_server_frame(0x8, &[]);
                let _ = socket.write_all(&close).await;
                let _ = socket.shutdown().await;
                return;
            }
            0x9 => {
                let pong = encode_server_frame(0xA, &payload);
                let _ = socket.write_all(&pong).await;
            }
            _ => {}
        }
    }
}

async fn serve_ws_silent(mut socket: TcpStream) {
    let Some(mut frames) = accept_ws_connection(&mut socket).await else {
        return;
    };
    loop {
        let Some((opcode, _fin, _payload, consumed)) =
            read_client_frame(&mut socket, &mut frames).await
        else {
            return;
        };
        frames.drain(..consumed);
        if opcode == 0x8 {
            return;
        }
    }
}

/// A ws server whose first connection answers the three handshake frames and
/// then stops reading while keeping the socket open, so a later large write
/// blocks, and whose later connections serve normally.
async fn spawn_ws_server_stalling_after_handshake()
-> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let server = tokio::spawn(async move {
        let mut connections = 0_usize;
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let index = connections;
            connections += 1;
            tokio::spawn(async move {
                if index == 0 {
                    serve_ws_stall_after_handshake(socket).await;
                } else {
                    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
                    serve_ws_connection(socket, &received, false, &[]).await;
                }
            });
        }
    });
    (address, server)
}

async fn serve_ws_stall_after_handshake(mut socket: TcpStream) {
    let Some(mut frames) = accept_ws_connection(&mut socket).await else {
        return;
    };
    let mut handshake_frames = 0;
    while handshake_frames < 3 {
        let Some((opcode, _fin, payload, consumed)) =
            read_client_frame(&mut socket, &mut frames).await
        else {
            return;
        };
        frames.drain(..consumed);
        if opcode != 0x1 {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&payload) else {
            continue;
        };
        let action = handle_ws_message(&message);
        for outgoing in action.messages {
            let frame = encode_server_frame(0x1, outgoing.to_string().as_bytes());
            if socket.write_all(&frame).await.is_err() {
                return;
            }
        }
        handshake_frames += 1;
    }
    // Hold the socket open without reading so the client's next large frame
    // fills the kernel buffers and its write blocks.
    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
}

/// A ws server that serves the first and third connections normally, while
/// accepting the second without answering any frame, so a rebuild handshake
/// times out once and a later rebuild can still succeed.
async fn spawn_ws_server_silent_once_on_reconnect()
-> (std::net::SocketAddr, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let accept_received = Arc::clone(&received);
    let server = tokio::spawn(async move {
        let mut connections = 0_usize;
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let index = connections;
            connections += 1;
            let received = Arc::clone(&accept_received);
            tokio::spawn(async move {
                if index == 1 {
                    serve_ws_silent(socket).await;
                } else {
                    serve_ws_connection(socket, &received, false, &[]).await;
                }
            });
        }
    });
    (address, received, server)
}

/// A ws server that serves the first connection normally and accepts later
/// connections without answering any frame, as a server that wakes a rebuild
/// and then stays silent does.
async fn spawn_ws_server_silent_on_reconnect()
-> (std::net::SocketAddr, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let accept_received = Arc::clone(&received);
    let server = tokio::spawn(async move {
        let mut connections = 0_usize;
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let index = connections;
            connections += 1;
            let received = Arc::clone(&accept_received);
            tokio::spawn(async move {
                if index == 0 {
                    serve_ws_connection(socket, &received, false, &[]).await;
                } else {
                    serve_ws_silent(socket).await;
                }
            });
        }
    });
    (address, received, server)
}

async fn spawn_ws_server()
-> (std::net::SocketAddr, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let accept_received = Arc::clone(&received);
    let server = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let received = Arc::clone(&accept_received);
            tokio::spawn(async move { serve_ws_connection(socket, &received, false, &[]).await });
        }
    });
    (address, received, server)
}

/// A ws server that sends `frames` as unsolicited text frames right after the
/// initialize answer, before later client messages are handled.
async fn spawn_ws_server_sending_after_initialize(
    frames: Vec<String>,
) -> (std::net::SocketAddr, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let accept_received = Arc::clone(&received);
    let frames = Arc::new(frames);
    let server = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let received = Arc::clone(&accept_received);
            let frames = Arc::clone(&frames);
            tokio::spawn(async move {
                serve_ws_connection(socket, &received, false, frames.as_slice()).await;
            });
        }
    });
    (address, received, server)
}

/// A ws server whose first `closing_connections` accepted sockets close right
/// after reading their first client message (the initialize request), as a
/// server whose connection dies during the MCP handshake does. Later
/// connections serve the normal [`handle_ws_message`] replies. The connection
/// counter lets a test assert the client retried exactly once.
async fn spawn_ws_server_closing_handshakes(
    closing_connections: usize,
) -> (std::net::SocketAddr, Arc<Mutex<Vec<Value>>>, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(AtomicUsize::new(0));
    let accept_received = Arc::clone(&received);
    let accept_connections = Arc::clone(&connections);
    let server = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let received = Arc::clone(&accept_received);
            let index = accept_connections.fetch_add(1, Ordering::SeqCst);
            let close = index < closing_connections;
            tokio::spawn(async move {
                serve_ws_connection(socket, &received, close, &[]).await;
            });
        }
    });
    (address, received, connections, server)
}

fn initialize_count(received: &Arc<Mutex<Vec<Value>>>) -> usize {
    received
        .lock()
        .expect("received")
        .iter()
        .filter(|message| message.get("method") == Some(&json!("initialize")))
        .count()
}

#[tokio::test]
async fn websocket_client_handshakes_lists_calls_and_handles_close() {
    let (address, received, server) = spawn_ws_server().await;

    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    let handshake = wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    assert_eq!(handshake.tools.len(), 2);
    assert_eq!(handshake.protocol_version.as_deref(), Some("2024-11-05"));

    let listed = client.list_all("tools/list").await;
    assert_eq!(listed.len(), 2);
    let echoed = wait_within(
        "ws echo call",
        client.call_tool("echo", &json!({"text": "hi"}), Some("toolu-ws"), None, None),
    )
    .await
    .expect("ws echo");
    assert_eq!(echoed["content"][0]["text"], json!("ws echo"));

    wait_until("the ws ping reply", || {
        received
            .lock()
            .expect("received")
            .iter()
            .any(|message| message.get("id") == Some(&json!("srv-ws-1")))
    })
    .await;
    let reply = received
        .lock()
        .expect("received")
        .iter()
        .find(|message| message.get("id") == Some(&json!("srv-ws-1")))
        .cloned()
        .expect("ping reply");
    assert!(reply.get("method").is_none());
    assert_eq!(reply["result"], json!({}));

    let closing = wait_within(
        "ws close_now call",
        client.call_tool("close_now", &json!({}), None, None, None),
    )
    .await
    .expect("close_now result");
    assert_eq!(closing["content"][0]["text"], json!("closing"));
    let second = wait_within("post-close request", client.request("tools/list", json!({}))).await;
    assert_eq!(second, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    server.abort();
}

#[tokio::test]
async fn ws_spec_connect_lists_and_calls_tools() {
    let (address, _received, server) = spawn_ws_server().await;
    let test = TestHost::new();
    let spec = ws_spec("wshost", "user", &format!("ws://{address}/mcp"));
    let host =
        Box::pin(wait_within("ws host connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("wshost"), Some("connected"));
    assert_eq!(
        host.tool_names(),
        vec!["mcp__wshost__close_now".to_owned(), "mcp__wshost__echo".to_owned()]
    );
    let echoed = Box::pin(wait_within(
        "ws host call",
        host.call("wshost", "echo", &json!({"text": "hi"}), "toolu-wshost"),
    ))
    .await
    .expect("ws host echo");
    assert_eq!(echoed["content"][0]["text"], json!("ws echo"));
    server.abort();
}

#[tokio::test]
async fn websocket_too_deep_frame_is_reported_once_and_the_connection_keeps_serving() {
    let deep = format!(
        "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{{\"deep\":{}0{}}}}}",
        "[".repeat(crate::support::JSON_MAX_DEPTH + 1),
        "]".repeat(crate::support::JSON_MAX_DEPTH + 1),
    );
    let (address, _received, server) =
        spawn_ws_server_sending_after_initialize(vec![deep.clone(), deep]).await;
    let test = TestHost::new();
    let spec = ws_spec("wsdeep", "user", &format!("ws://{address}/mcp"));
    let host =
        Box::pin(wait_within("ws deep connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("wsdeep"), Some("connected"));
    let echoed = Box::pin(wait_within(
        "ws too-deep host call",
        host.call("wsdeep", "echo", &json!({"text": "hi"}), "toolu-ws-deep"),
    ))
    .await
    .expect("the connection keeps serving calls after a dropped too-deep frame");
    assert_eq!(echoed["content"][0]["text"], json!("ws echo"));
    assert_eq!(
        test.stderr_lines(),
        vec![format!(
            "MCP server wsdeep: dropped a JSON payload nested deeper than {} levels",
            crate::support::JSON_MAX_DEPTH
        )],
        "exactly one too-deep report per connection"
    );
    server.abort();
}

#[tokio::test]
async fn ws_spec_connect_to_a_refused_port_reports_the_dial_sentence() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("reserve a port");
    let address = listener.local_addr().expect("reserved address");
    drop(listener);
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let spec = ws_spec("down", "user", &url);
    let (host, row) = Box::pin(connect_and_status_row(&test, spec)).await;
    assert_eq!(host.status_of("down"), Some("failed"));
    assert_eq!(row["status"], json!("failed"));
    assert_eq!(
        row["error"],
        json!(format!("WebSocket connection to 'ws://{address}' failed: Failed to connect"))
    );
}

#[tokio::test]
async fn websocket_connect_retries_a_closed_handshake_once_and_succeeds() {
    let (address, received, connections, server) = spawn_ws_server_closing_handshakes(1).await;
    let test = TestHost::new();
    let spec = ws_spec("flaky", "user", &format!("ws://{address}/mcp"));
    let host =
        Box::pin(wait_within("ws retry connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("flaky"), Some("connected"));
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "the closed handshake is retried exactly once"
    );
    assert_eq!(
        initialize_count(&received),
        2,
        "the initialize is re-sent on the rebuilt connection"
    );
    assert_eq!(
        host.tool_names(),
        vec!["mcp__flaky__close_now".to_owned(), "mcp__flaky__echo".to_owned()]
    );
    let echoed = Box::pin(wait_within(
        "ws retried host call",
        host.call("flaky", "echo", &json!({"text": "hi"}), "toolu-ws-retry"),
    ))
    .await
    .expect("the rebuilt connection serves calls");
    assert_eq!(echoed["content"][0]["text"], json!("ws echo"));
    server.abort();
}

#[tokio::test]
async fn websocket_connect_abandons_when_both_handshake_attempts_close() {
    let (address, received, connections, server) = spawn_ws_server_closing_handshakes(2).await;
    let test = TestHost::new();
    let spec = ws_spec("flaky", "user", &format!("ws://{address}/mcp"));
    let host = Box::pin(wait_within(
        "ws abandoned connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("flaky"), Some("pending"), "Abandoned leaves the row pending");
    let rows = host.status_rows_live();
    assert_eq!(rows[0]["status"], json!("pending"));
    assert!(rows[0].get("error").is_none(), "Abandoned carries no error sentence");
    assert_eq!(connections.load(Ordering::SeqCst), 2, "the handshake is retried once, not looped");
    assert_eq!(initialize_count(&received), 2);
    server.abort();

    let (address, _received, connections, server) = spawn_ws_server_closing_handshakes(2).await;
    let transport = crate::transport::Transport::Ws {
        url: format!("ws://{address}/mcp"),
        headers: BTreeMap::new(),
    };
    let result = connect_transport_within(
        &test.host(),
        &transport,
        "ua",
        "flaky",
        &RemoteAuth::default(),
        ConnectBudget::DEFAULT,
    )
    .await;
    let failure = result.err().expect("a second closed handshake abandons the connect");
    assert!(matches!(failure, ConnectFailure::Abandoned), "{failure:?}");
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn ws_request_is_bounded_when_the_server_never_answers() {
    let (address, _received, server) = spawn_ws_server().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    test.env("MCP_TIMEOUT", "200");
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.request("never/answers", json!({})),
    )
    .await
    .expect("the silent ws request is bounded");
    assert_eq!(result, Err(crate::config::MCP_TIMEOUT_SENTENCE.to_owned()));
    server.abort();
}

#[tokio::test]
async fn websocket_rebuild_is_bounded_when_the_reconnected_server_never_answers() {
    let (address, _received, server) = spawn_ws_server_silent_on_reconnect().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    test.env("MCP_TIMEOUT", "200");
    let closing = wait_within(
        "ws close_now call",
        client.call_tool("close_now", &json!({}), None, None, None),
    )
    .await
    .expect("close_now result");
    assert_eq!(closing["content"][0]["text"], json!("closing"));
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the silent rebuild is bounded");
    assert_eq!(result, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    server.abort();
}

#[tokio::test]
async fn a_timed_out_ws_rebuild_is_recovered_by_the_next_request() {
    let (address, _received, server) = spawn_ws_server_silent_once_on_reconnect().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    test.env("MCP_TIMEOUT", "200");
    let closing = wait_within(
        "ws close_now call",
        client.call_tool("close_now", &json!({}), None, None, None),
    )
    .await
    .expect("close_now result");
    assert_eq!(closing["content"][0]["text"], json!("closing"));
    let first = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the silent rebuild is bounded");
    assert_eq!(first, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the retried rebuild is bounded");
    assert_eq!(second, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    let third = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the recovered connection answers");
    let third = third.expect("the rebuilt connection serves tools/list");
    assert_eq!(third["result"]["tools"].as_array().map(Vec::len), Some(2));
    server.abort();
}

#[tokio::test]
async fn ws_request_rebuild_is_bounded_by_the_caller_deadline() {
    let (address, _received, server) = spawn_ws_server_silent_on_reconnect().await;
    let test = TestHost::new().env("MCP_TIMEOUT", "5000");
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    let closing = wait_within(
        "ws close_now call",
        client.call_tool("close_now", &json!({}), None, None, None),
    )
    .await
    .expect("close_now result");
    assert_eq!(closing["content"][0]["text"], json!("closing"));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(150);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.request_within("tools/list", json!({}), Some(deadline)),
    )
    .await
    .expect("the rebuild respects the caller deadline");
    assert_eq!(result, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the rebuild ended at the caller deadline, took {:?}",
        started.elapsed()
    );
    server.abort();
}

#[tokio::test]
async fn ws_write_deadline_abandons_the_stalled_generation_and_rebuild_recovers() {
    let (address, server) = spawn_ws_server_stalling_after_handshake().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    test.env("MCP_TIMEOUT", "800");
    let big = "x".repeat(8 * 1024 * 1024);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(200);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request_within("tools/list", json!({"padding": big}), Some(deadline)),
    )
    .await
    .expect("the stalled frame write is bounded");
    assert_eq!(result, Err(crate::config::MCP_TIMEOUT_SENTENCE.to_owned()));
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the rebuild after the stalled write is bounded");
    assert_eq!(second, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    let third = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the rebuilt connection answers");
    let third = third.expect("tools/list on the rebuilt connection");
    assert_eq!(third["result"]["tools"].as_array().map(Vec::len), Some(2));
    server.abort();
}

#[tokio::test]
async fn dropping_a_stalled_ws_write_abandons_the_generation_and_rebuild_recovers() {
    let (address, server) = spawn_ws_server_stalling_after_handshake().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    test.env("MCP_TIMEOUT", "800");
    let big = "x".repeat(8 * 1024 * 1024);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let dropped = tokio::time::timeout(
        Duration::from_millis(150),
        client.request_within("tools/list", json!({"padding": big}), Some(deadline)),
    )
    .await;
    assert!(dropped.is_err(), "the caller times out and drops the stalled write future");
    assert!(
        client.test_cancel_handle().is_none(),
        "dropping a stalled write abandons the socket generation"
    );
    let second =
        tokio::time::timeout(Duration::from_secs(3), client.request("tools/list", json!({})))
            .await
            .expect("the rebuild after the dropped write is bounded");
    assert_eq!(second, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    let third =
        tokio::time::timeout(Duration::from_secs(3), client.request("tools/list", json!({})))
            .await
            .expect("the rebuilt connection answers");
    let third = third.expect("tools/list on the rebuilt connection");
    assert_eq!(third["result"]["tools"].as_array().map(Vec::len), Some(2));
    server.abort();
}

#[tokio::test]
async fn dropping_a_completed_ws_write_leaves_the_generation_live() {
    use std::future::Future;
    use std::task::Poll;

    let (address, received, server) = spawn_ws_server().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let notification = json!({
        "jsonrpc": "2.0",
        "method": "notifications/message",
        "params": {"level": "info", "data": "dropped-after-complete"},
    });
    let mut write = Box::pin(client.send(&notification, Some(deadline)));
    futures_util::future::poll_fn(|cx| {
        assert!(write.as_mut().poll(cx).is_pending(), "the write suspends on the spawned task");
        Poll::Ready(())
    })
    .await;
    wait_until("the server to receive the completed ws notification", || {
        received.lock().expect("received").iter().any(|message| {
            message.get("method") == Some(&json!("notifications/message"))
                && message["params"]["data"] == json!("dropped-after-complete")
        })
    })
    .await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    // The spawned task sent the whole frame before the outer drop; the
    // generation stays live and can still carry another request.
    drop(write);
    assert!(
        client.test_cancel_handle().is_some(),
        "a completed write dropped at the caller deadline leaves the generation live"
    );
    assert!(
        !client.activity.is_closed(),
        "a completed write dropped at the caller deadline leaves the connection open"
    );
    let listed = wait_within(
        "tools/list after the dropped completed write",
        client.request("tools/list", json!({})),
    )
    .await
    .expect("tools/list on the live ws generation");
    assert_eq!(listed["result"]["tools"].as_array().map(Vec::len), Some(2));
    server.abort();
}

#[tokio::test]
async fn an_abandoned_ws_generation_cancel_is_a_noop() {
    let (address, server) = spawn_ws_server_stalling_after_handshake().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    let cancel = client.test_cancel_handle().expect("a live generation cancel handle");
    let big = "x".repeat(8 * 1024 * 1024);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(200);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request_within("tools/list", json!({"padding": big}), Some(deadline)),
    )
    .await
    .expect("the stalled frame write is bounded");
    assert_eq!(result, Err(crate::config::MCP_TIMEOUT_SENTENCE.to_owned()));
    let cancel_deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(200);
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        cancel.send(7, "SdkError: Request timed out", cancel_deadline),
    )
    .await
    .expect("the abandoned cancel settles at once");
    assert_eq!(outcome, Err("Connection closed".to_owned()));
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    server.abort();
}

#[tokio::test]
async fn failed_ws_rebuild_candidate_aborts_its_writes_and_closes_its_activity() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::tools::ToolsChanged;

    struct DropLatch(Arc<AtomicBool>);
    impl Drop for DropLatch {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let (address, server) = spawn_ws_server_advertising_then_closing_on_reconnect().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let server_name = "wsrv-rebuild-candidate";
    let (notice_tx, _notice_rx) = tokio::sync::mpsc::unbounded_channel();
    let tools_changed = ToolsChanged::new(notice_tx);
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(
            test.host(),
            &url,
            &BTreeMap::new(),
            "ua",
            server_name,
            Some(tools_changed),
        ),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    let live_activity = Arc::clone(&client.activity);
    let candidate_activity: Arc<Mutex<Option<Arc<crate::call::ConnectionActivity>>>> =
        Arc::new(Mutex::new(None));
    let parked_task_dropped = Arc::new(AtomicBool::new(false));
    let activity_slot = Arc::clone(&candidate_activity);
    let dropped_flag = Arc::clone(&parked_task_dropped);
    let _probe = crate::transport::rebuild_candidate_probe::arm(
        server_name,
        move |activity, write_tasks| {
            let _ = activity_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .replace(Arc::clone(&activity));
            let latch = DropLatch(dropped_flag);
            let task = tokio::spawn(async move {
                let _latch = latch;
                std::future::pending::<()>().await;
            });
            let abort = task.abort_handle();
            activity.track_abort_handle(abort.clone());
            write_tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(abort);
        },
    )
    .await;
    let closing = wait_within(
        "ws close_now call",
        client.call_tool("close_now", &json!({}), None, None, None),
    )
    .await
    .expect("close_now result");
    assert_eq!(closing["content"][0]["text"], json!("closing"));
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the failed rebuild is bounded");
    assert_eq!(result, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    wait_until("the parked candidate write task to abort", || {
        parked_task_dropped.load(Ordering::SeqCst)
    })
    .await;
    let candidate_activity = candidate_activity
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .expect("the rebuild candidate was observed");
    assert!(candidate_activity.is_closed(), "the failed candidate closes its own activity");
    assert!(!live_activity.is_closed(), "the live connection's activity stays untouched");
    server.abort();
}

#[tokio::test]
async fn failed_ws_rebuild_does_not_advertise_the_live_gate() {
    use crate::tools::ToolsChanged;

    let (address, server) = spawn_ws_server_advertising_then_closing_on_reconnect().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let (notice_tx, _notice_rx) = tokio::sync::mpsc::unbounded_channel();
    let tools_changed = ToolsChanged::new(notice_tx);
    let live = tools_changed.clone();
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", Some(tools_changed)),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    assert!(!live.is_advertised(), "the live connection advertised no tools-changed capability");
    let closing = wait_within(
        "ws close_now call",
        client.call_tool("close_now", &json!({}), None, None, None),
    )
    .await
    .expect("close_now result");
    assert_eq!(closing["content"][0]["text"], json!("closing"));
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the failed rebuild is bounded");
    assert_eq!(result, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    assert!(!live.is_advertised(), "a failed rebuild does not advertise the live gate");
    server.abort();
}

#[tokio::test]
async fn a_ws_rebuild_swaps_the_tools_changed_gate_and_activity() {
    use crate::tools::ToolsChanged;

    let (address, server) = spawn_ws_server_rebuilding_with_tools_changed().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let (notice_tx, mut notice_rx) = tokio::sync::mpsc::unbounded_channel();
    let tools_changed = ToolsChanged::new(notice_tx);
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", Some(tools_changed)),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    assert!(!client.tools_changed.as_ref().expect("tools changed").is_advertised());
    let old_activity = Arc::clone(&client.activity);
    let pre_rebuild_cancel = client.test_cancel_handle().expect("a live generation cancel handle");
    let closing = wait_within(
        "ws close_now call",
        client.call_tool("close_now", &json!({}), None, None, None),
    )
    .await
    .expect("close_now result");
    assert_eq!(closing["content"][0]["text"], json!("closing"));
    let rebuilt = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the rebuild is bounded");
    assert_eq!(rebuilt, Err(crate::transport::WS_CONNECTION_CLOSED.to_owned()));
    assert!(old_activity.is_closed(), "the swapped-out activity is closed");
    assert!(!client.activity.is_closed(), "the rebuilt activity stays open");
    assert!(client.tools_changed.as_ref().expect("tools changed").is_advertised());
    let rebuilt_gate = client.tools_changed.as_ref().expect("tools changed").gate();
    let notice = tokio::time::timeout(std::time::Duration::from_secs(2), notice_rx.recv())
        .await
        .expect("a tools-changed notice arrives from the rebuilt connection")
        .expect("a notice");
    assert_eq!(notice.server, "wsrv");
    assert!(
        Arc::ptr_eq(&notice.gate, &rebuilt_gate),
        "the notice carries the rebuilt connection's gate"
    );
    let cancel_deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        pre_rebuild_cancel.send(7, "SdkError: Request timed out", cancel_deadline),
    )
    .await
    .expect("the pre-rebuild cancel settles at once");
    assert_eq!(outcome, Err("Connection closed".to_owned()));
    let listed = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.request("tools/list", json!({})),
    )
    .await
    .expect("the rebuilt connection answers the next request")
    .expect("tools/list on the rebuilt connection");
    assert_eq!(listed["result"]["tools"].as_array().map(Vec::len), Some(1));
    server.abort();
}

/// A ws server whose first connection handshakes without tools-changed and
/// serves `close_now`; later connections advertise tools-changed and stay
/// open, sending `notifications/tools/list_changed` after each `tools/list`.
async fn spawn_ws_server_rebuilding_with_tools_changed()
-> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let server = tokio::spawn(async move {
        let mut connections = 0_usize;
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let index = connections;
            connections += 1;
            tokio::spawn(async move {
                if index == 0 {
                    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
                    serve_ws_connection(socket, &received, false, &[]).await;
                } else {
                    serve_ws_rebuilt_advertising_tools_changed(socket).await;
                }
            });
        }
    });
    (address, server)
}

async fn serve_ws_rebuilt_advertising_tools_changed(mut socket: TcpStream) {
    let Some(mut frames) = accept_ws_connection(&mut socket).await else {
        return;
    };
    loop {
        let Some((opcode, _fin, payload, consumed)) =
            read_client_frame(&mut socket, &mut frames).await
        else {
            return;
        };
        frames.drain(..consumed);
        match opcode {
            0x1 => {
                let Ok(message) = serde_json::from_slice::<Value>(&payload) else {
                    continue;
                };
                let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
                let id = message.get("id").cloned().unwrap_or(Value::Null);
                match method {
                    "initialize" => {
                        let reply = ws_reply(
                            &id,
                            &json!({
                                "protocolVersion": "2024-11-05",
                                "capabilities": {"tools": {"listChanged": true}},
                                "serverInfo": {"name": "wsmock", "version": "1.0.0"},
                            }),
                        );
                        let frame = encode_server_frame(0x1, reply.to_string().as_bytes());
                        if socket.write_all(&frame).await.is_err() {
                            return;
                        }
                    }
                    "tools/list" => {
                        let reply = ws_reply(
                            &id,
                            &json!({"tools": [
                                {"name": "echo", "description": "Echo WS", "inputSchema": {"type": "object"}},
                            ]}),
                        );
                        let frame = encode_server_frame(0x1, reply.to_string().as_bytes());
                        if socket.write_all(&frame).await.is_err() {
                            return;
                        }
                        let notice = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/tools/list_changed",
                            "params": {},
                        });
                        let frame = encode_server_frame(0x1, notice.to_string().as_bytes());
                        if socket.write_all(&frame).await.is_err() {
                            return;
                        }
                    }
                    _ => {
                        let action = handle_ws_message(&message);
                        for outgoing in action.messages {
                            let frame = encode_server_frame(0x1, outgoing.to_string().as_bytes());
                            if socket.write_all(&frame).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
            0x8 => {
                let close = encode_server_frame(0x8, &[]);
                let _ = socket.write_all(&close).await;
                let _ = socket.shutdown().await;
                return;
            }
            0x9 => {
                let pong = encode_server_frame(0xA, &payload);
                let _ = socket.write_all(&pong).await;
            }
            _ => {}
        }
    }
}

/// A ws server whose first connection handshakes without tools-changed and
/// serves `close_now`; later connections advertise tools-changed and then
/// close during the handshake so a rebuild candidate fails after advertising.
async fn spawn_ws_server_advertising_then_closing_on_reconnect()
-> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let server = tokio::spawn(async move {
        let mut connections = 0_usize;
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let index = connections;
            connections += 1;
            tokio::spawn(async move {
                if index == 0 {
                    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
                    serve_ws_connection(socket, &received, false, &[]).await;
                } else {
                    serve_ws_advertising_then_closing(socket).await;
                }
            });
        }
    });
    (address, server)
}

async fn serve_ws_advertising_then_closing(mut socket: TcpStream) {
    let Some(mut frames) = accept_ws_connection(&mut socket).await else {
        return;
    };
    loop {
        let Some((opcode, _fin, payload, consumed)) =
            read_client_frame(&mut socket, &mut frames).await
        else {
            return;
        };
        frames.drain(..consumed);
        if opcode != 0x1 {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&payload) else {
            continue;
        };
        if message.get("method").and_then(Value::as_str) != Some("initialize") {
            continue;
        }
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let reply = ws_reply(
            &id,
            &json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "wsmock", "version": "1.0.0"},
            }),
        );
        let frame = encode_server_frame(0x1, reply.to_string().as_bytes());
        if socket.write_all(&frame).await.is_err() {
            return;
        }
        let close = encode_server_frame(0x8, &[]);
        let _ = socket.write_all(&close).await;
        let _ = socket.shutdown().await;
        return;
    }
}

async fn spawn_ws_delayed_request_server(
    delay: std::time::Duration,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
    let address = listener.local_addr().expect("ws server address");
    let server = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(serve_ws_delayed_requests(socket, delay));
        }
    });
    (address, server)
}

async fn serve_ws_delayed_requests(mut socket: TcpStream, delay: std::time::Duration) {
    let Some(mut frames) = accept_ws_connection(&mut socket).await else {
        return;
    };
    loop {
        let Some((opcode, _fin, payload, consumed)) =
            read_client_frame(&mut socket, &mut frames).await
        else {
            return;
        };
        frames.drain(..consumed);
        match opcode {
            0x1 => {
                let Ok(message) = serde_json::from_slice::<Value>(&payload) else {
                    continue;
                };
                let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
                let id = message.get("id").cloned().unwrap_or(Value::Null);
                let result = match method {
                    "initialize" => Some(json!({
                        "protocolVersion": "2024-11-05",
                        "capabilities": {"tools": {}, "prompts": {}, "resources": {}},
                        "serverInfo": {"name": "wsdelay", "version": "1.0.0"},
                    })),
                    "tools/list" => Some(json!({"tools": [
                        {"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}},
                    ]})),
                    "prompts/list" => Some(json!({"prompts": [
                        {"name": "greet", "description": "Greet", "arguments": []},
                    ]})),
                    "resources/list" => Some(json!({"resources": [
                        {
                            "name": "notes",
                            "uri": "file:///notes.txt",
                            "description": "Notes",
                            "mimeType": "text/plain",
                        },
                    ]})),
                    "prompts/get" => {
                        tokio::time::sleep(delay).await;
                        Some(json!({"messages": [{
                            "role": "user",
                            "content": {"type": "text", "text": "delayed prompt"},
                        }]}))
                    }
                    "resources/read" => {
                        tokio::time::sleep(delay).await;
                        Some(json!({"contents": [{
                            "uri": "file:///notes.txt",
                            "mimeType": "text/plain",
                            "text": "delayed resource",
                        }]}))
                    }
                    "tools/call" => {
                        tokio::time::sleep(delay).await;
                        Some(json!({"content": [{"type": "text", "text": "delayed tool"}]}))
                    }
                    _ => None,
                };
                if let Some(result) = result {
                    let reply = ws_reply(&id, &result);
                    let frame = encode_server_frame(0x1, reply.to_string().as_bytes());
                    if socket.write_all(&frame).await.is_err() {
                        return;
                    }
                }
            }
            0x8 => {
                let close = encode_server_frame(0x8, &[]);
                let _ = socket.write_all(&close).await;
                let _ = socket.shutdown().await;
                return;
            }
            0x9 => {
                let pong = encode_server_frame(0xA, &payload);
                let _ = socket.write_all(&pong).await;
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn a_ws_staged_call_uses_its_staged_deadline_not_the_connect_budget() {
    let delay = std::time::Duration::from_millis(600);
    let (address, server) = spawn_ws_delayed_request_server(delay).await;
    let temp = TempDir::new("ws-staged-deadline-it");
    let test = TestHost::new()
        .temp_root(temp.path())
        .control_content(Some(json!([{"type": "text", "text": "mapped delayed tool"}])));
    let spec = ws_spec("wsdelay", "user", &format!("ws://{address}/mcp"));
    let host = Box::pin(wait_within(
        "ws delayed connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("wsdelay"), Some("connected"));
    // The connect budget expires before the delayed answer; the staged
    // call's timeout_ms must govern its tool call instead.
    test.env("MCP_TIMEOUT", "300");
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let outcome = wait_within(
        "ws staged call",
        host.control_call_staged(&json!({"timeout_ms": 1500}), "wsdelay", "echo", abort, deadline),
    )
    .await
    .expect("staged call");
    assert_eq!(outcome.staging, json!({"ok": true, "outputs": [], "inputs_used": []}));
    let tool = outcome.tool.expect("mapped tool result");
    assert_eq!(tool["content"], json!([{"type": "text", "text": "mapped delayed tool"}]));
    server.abort();
}

#[tokio::test]
async fn ws_prompt_and_resource_requests_use_the_round_timeout_not_the_connect_budget() {
    let delay = std::time::Duration::from_millis(400);
    let (address, server) = spawn_ws_delayed_request_server(delay).await;
    let test = TestHost::new();
    let spec = ws_spec("wsdelay", "user", &format!("ws://{address}/mcp"));
    let host = Box::pin(wait_within(
        "ws delayed connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("wsdelay"), Some("connected"));
    test.env("MCP_TIMEOUT", "200");
    let prompt = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        host.get_prompt("wsdelay", "greet", json!({})),
    )
    .await
    .expect("the ws prompt is bounded by the round timeout")
    .expect("the delayed prompt answers");
    assert_eq!(prompt[0]["content"]["text"], json!("delayed prompt"));
    let temp = TempDir::new("ws-resource-delay-it");
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        host.read_resource_value("wsdelay", "file:///notes.txt", temp.path(), "sess-1"),
    )
    .await
    .expect("the ws resource read is bounded by the round timeout")
    .expect("the delayed resource answers");
    assert_eq!(read["contents"][0]["text"], json!("delayed resource"));
    let client = host
        .read_servers()
        .iter()
        .find(|entry| entry.name == "wsdelay")
        .and_then(|entry| entry.client.clone())
        .expect("the connected client");
    let result = crate::client::request_full_with_input_required(
        host.host(),
        &client,
        "wsdelay",
        "prompts/get",
        Some(json!({"name": "greet", "arguments": {}})),
        std::time::Duration::from_millis(150),
    )
    .await;
    assert!(
        matches!(result, Err(crate::client::InputRequiredError::Timeout)),
        "a ws round timeout keeps the SDK timeout class: {result:?}"
    );
    server.abort();
}

fn legacy_initialize_response(request: &HttpRequest) -> MockResponse {
    let body = request.json().unwrap_or(Value::Null);
    match body.get("method").and_then(Value::as_str) {
        Some("initialize") => {
            let id = body.get("id").cloned().unwrap_or(Value::Null);
            MockResponse::Json {
                status: 200,
                body: json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "serverInfo": {"name": "getmock", "version": "1.0.0"},
                    },
                })
                .to_string(),
            }
        }
        _ => MockResponse::Status(202),
    }
}

async fn connect_streamable_legacy(
    test: &TestHost,
    url: &str,
    reconnect: tokio::sync::mpsc::UnboundedSender<String>,
) -> crate::transport::remote::RemoteClient {
    let deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
    crate::transport::remote::RemoteClient::connect(
        &test.host(),
        crate::transport::remote::RemoteKind::Http,
        "probe",
        url,
        &BTreeMap::new(),
        "ua",
        &RemoteAuth::default(),
        deadline,
        Some(reconnect),
        None,
        true,
        crate::transport::Negotiation::Http { probe: false },
    )
    .await
    .map(|(client, _handshake)| client)
    .expect("the streamable-HTTP connect completes")
}

#[tokio::test]
async fn get_stream_reconnect_exhaustion_signals_the_host_reconnect_queue() {
    let gets = Arc::new(AtomicUsize::new(0));
    let gets_handler = Arc::clone(&gets);
    let server = spawn_mock_server(move |request| {
        if request.method == "GET" {
            let attempt = gets_handler.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                return MockResponse::EventStream {
                    frames: vec!["retry: 0\n\n".to_owned()],
                    keep_open: false,
                };
            }
            return MockResponse::Status(500);
        }
        legacy_initialize_response(&request)
    })
    .await;
    let test = TestHost::new();
    let (reconnect, mut signals) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = connect_streamable_legacy(&test, &server.url("/mcp"), reconnect).await;
    let signal = Box::pin(wait_within("reconnect signal", signals.recv())).await;
    assert_eq!(signal, Some("probe".to_owned()));
    assert_eq!(gets.load(Ordering::SeqCst), 3, "the initial GET plus the two reconnect attempts");
    drop(client);
}

#[tokio::test]
async fn an_initial_get_stream_failure_does_not_retry_or_signal_reconnect() {
    let gets = Arc::new(AtomicUsize::new(0));
    let gets_handler = Arc::clone(&gets);
    let server = spawn_mock_server(move |request| {
        if request.method == "GET" {
            gets_handler.fetch_add(1, Ordering::SeqCst);
            return MockResponse::Status(500);
        }
        legacy_initialize_response(&request)
    })
    .await;
    let test = TestHost::new();
    let (reconnect, mut signals) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = connect_streamable_legacy(&test, &server.url("/mcp"), reconnect).await;
    wait_until("the initial GET reaches the server", || gets.load(Ordering::SeqCst) >= 1).await;
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(gets.load(Ordering::SeqCst), 1, "the initial GET is never retried");
    assert!(signals.try_recv().is_err(), "an initial GET failure signals no reconnect");
    drop(client);
}

#[tokio::test]
async fn a_closed_connection_aborts_the_legacy_exchange_task_with_the_closed_sentence() {
    let server = spawn_mock_server(|request| {
        if request.method == "GET" {
            return MockResponse::Status(500);
        }
        let body = request.json().unwrap_or(Value::Null);
        if body["method"] == json!("tools/call") {
            let id = body.get("id").cloned().unwrap_or(Value::Null);
            return MockResponse::Json {
                status: 200,
                body: json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"content": [{"type": "text", "text": "ok"}]},
                })
                .to_string(),
            };
        }
        legacy_initialize_response(&request)
    })
    .await;
    let test = TestHost::new();
    let (reconnect, _signals) = tokio::sync::mpsc::unbounded_channel::<String>();
    let mut remote = connect_streamable_legacy(&test, &server.url("/mcp"), reconnect).await;
    remote.activity.close();
    let error = remote
        .call_tool("slow", &json!({}), None, None, None)
        .await
        .expect_err("a closed connection fails the legacy HTTP call");
    assert_eq!(error.into_message(), "MCP server closed its stream");
}

#[tokio::test]
async fn a_panicking_exchange_resumes_in_the_caller() {
    let deep = format!(
        "{}0{}",
        "[".repeat(crate::support::JSON_MAX_DEPTH + 1),
        "]".repeat(crate::support::JSON_MAX_DEPTH + 1)
    );
    let server = spawn_mock_server(move |request| {
        if request.method == "GET" {
            return MockResponse::Status(500);
        }
        if request.json().is_some_and(|body| body["method"] == json!("tools/call")) {
            return MockResponse::Json { status: 200, body: deep.clone() };
        }
        legacy_initialize_response(&request)
    })
    .await;
    let test = TestHost::new().stderr_panics(true);
    let (reconnect, _signals) = tokio::sync::mpsc::unbounded_channel::<String>();
    let mut remote = connect_streamable_legacy(&test, &server.url("/mcp"), reconnect).await;
    let joined =
        tokio::spawn(async move { remote.call_tool("slow", &json!({}), None, None, None).await })
            .await;
    assert!(
        joined.expect_err("the exchange panic resumes in the caller").is_panic(),
        "a panic inside the exchange task is not reported as a closed stream"
    );
}

/// Spawns a parked task tracked on `activity`; the returned receiver fires
/// when the task's future is dropped, so an abort is observed by a latch
/// rather than a polled timeout.
pub(super) async fn track_parked_task(
    activity: &Arc<ConnectionActivity>,
) -> tokio::sync::oneshot::Receiver<()> {
    struct DropLatch(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for DropLatch {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }

    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        let _latch = DropLatch(Some(dropped_tx));
        let _ = started_tx.send(());
        std::future::pending::<()>().await;
    });
    activity.track_task(handle);
    started_rx.await.expect("the tracked task starts and parks");
    dropped_rx
}

#[tokio::test]
async fn dropping_a_ws_client_aborts_its_tracked_tasks() {
    let (address, _received, server) = spawn_ws_server().await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    let activity = Arc::clone(&client.activity);
    let dropped = track_parked_task(&activity).await;
    assert!(!activity.is_closed(), "the connection stays live while the client is held");
    drop(client);
    assert!(activity.is_closed(), "dropping the ws client closes its connection activity");
    tokio::time::timeout(Duration::from_secs(2), dropped)
        .await
        .expect("the tracked task is aborted by the drop")
        .expect("the drop latch fires");
    server.abort();
}

#[tokio::test]
async fn dropping_a_remote_client_aborts_its_tracked_tasks() {
    let server = spawn_mock_server(|request| {
        if request.method == "GET" {
            return MockResponse::EventStream { frames: Vec::new(), keep_open: true };
        }
        legacy_initialize_response(&request)
    })
    .await;
    let test = TestHost::new();
    let (reconnect, _signals) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = connect_streamable_legacy(&test, &server.url("/mcp"), reconnect).await;
    let activity = Arc::clone(&client.activity);
    let dropped = track_parked_task(&activity).await;
    assert!(!activity.is_closed(), "the connection stays live while the client is held");
    drop(client);
    assert!(activity.is_closed(), "dropping the remote client closes its connection activity");
    tokio::time::timeout(Duration::from_secs(2), dropped)
        .await
        .expect("the tracked task is aborted by the drop")
        .expect("the drop latch fires");
}

#[tokio::test]
async fn a_ws_request_after_a_deadline_timeout_still_succeeds() {
    let delay = Duration::from_millis(400);
    let (address, server) = spawn_ws_delayed_request_server(delay).await;
    let test = TestHost::new();
    let url = format!("ws://{address}/mcp");
    let mut client = wait_within(
        "ws connect",
        WsClient::connect(test.host(), &url, &BTreeMap::new(), "ua", "wsrv", None),
    )
    .await
    .expect("ws dial");
    wait_within("ws handshake", client.handshake()).await.expect("ws handshake");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    let started = std::time::Instant::now();
    let first = tokio::time::timeout(
        Duration::from_secs(2),
        client.request_within(
            "prompts/get",
            json!({"name": "greet", "arguments": {}}),
            Some(deadline),
        ),
    )
    .await
    .expect("the delayed prompt is bounded by its deadline");
    assert_eq!(first, Err(crate::config::MCP_TIMEOUT_SENTENCE.to_owned()));
    assert!(started.elapsed() < Duration::from_secs(1), "the request settles at its deadline");
    assert!(!client.activity.is_closed(), "a deadline timeout leaves the connection open");
    let second =
        tokio::time::timeout(Duration::from_secs(3), client.request("tools/list", json!({})))
            .await
            .expect("the request after the timeout is bounded")
            .expect("the connection stays open after a deadline timeout");
    assert_eq!(second["result"]["tools"].as_array().map(Vec::len), Some(1));
    server.abort();
}

/// The first re-initialization `initialize`: the server signals `arrived` and
/// waits on `release` before refusing.
struct SessionExpiredHolds {
    arrived: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

/// A raw streamable-HTTP server for one session-expired `tools/call`: the
/// first `initialize` answers a session id so the call carries it, `tools/call`
/// answers 400 naming the missing session, and every later `initialize` answers
/// a JSON-RPC error so the recovery stops at re-initialization, with the first
/// recovery `initialize` held until the test releases it. The
/// `notifications/initialized` answer picks the call path: `202` opens the GET
/// stream and gives the connection a response router (detached calls), while
/// `200` leaves the calls locked under the client.
async fn spawn_session_expired_server(
    initialized_status: u16,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>, SessionExpiredHolds) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind session-expired server");
    let address = listener.local_addr().expect("session-expired server address");
    let initializes = Arc::new(AtomicUsize::new(0));
    let holds = SessionExpiredHolds {
        arrived: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    };
    let held_arrived = Arc::clone(&holds.arrived);
    let held_release = Arc::clone(&holds.release);
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let initializes = Arc::clone(&initializes);
            let arrived = Arc::clone(&held_arrived);
            let release = Arc::clone(&held_release);
            tokio::spawn(async move {
                let Some((mut socket, request)) = read_http_request(socket).await else {
                    return;
                };
                if request.method == "GET" {
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.flush().await;
                    let mut buffer = [0_u8; 64];
                    loop {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    return;
                }
                let body = request.json().unwrap_or(Value::Null);
                let method = body.get("method").and_then(Value::as_str).unwrap_or_default();
                let id = body.get("id").cloned().unwrap_or(Value::Null);
                let (status, headers, payload) = match method {
                    "initialize" => {
                        let count = initializes.fetch_add(1, Ordering::SeqCst);
                        if count == 0 {
                            (
                                200,
                                "mcp-session-id: s1\r\n",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "protocolVersion": "2024-11-05",
                                        "capabilities": {"tools": {}},
                                        "serverInfo": {"name": "expiredmock", "version": "1.0.0"},
                                    },
                                })
                                .to_string(),
                            )
                        } else {
                            if count == 1 {
                                arrived.notify_one();
                                release.notified().await;
                            }
                            (
                                200,
                                "",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": {"code": -32603, "message": "reinitialize refused"},
                                })
                                .to_string(),
                            )
                        }
                    }
                    "notifications/initialized" => (
                        initialized_status,
                        "",
                        if initialized_status == 200 { "{}" } else { "" }.to_owned(),
                    ),
                    "tools/list" => (
                        200,
                        "",
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "echo",
                                    "description": "Echo",
                                    "inputSchema": {"type": "object"},
                                }],
                            },
                        })
                        .to_string(),
                    ),
                    "tools/call" => (400, "", "Bad Request: No valid session id".to_owned()),
                    _ => (200, "", "{}".to_owned()),
                };
                let head = format!(
                    "HTTP/1.1 {status} {}\r\ncontent-type: application/json\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
                    if status == 200 { "OK" } else { "Status" },
                    payload.len(),
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(payload.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (address, task, holds)
}

async fn run_session_expired_recovery(initialized_status: u16) -> (String, Option<u64>, bool) {
    use crate::call::CallActivity;
    use crate::client::Client;

    let (address, server, holds) = spawn_session_expired_server(initialized_status).await;
    let test = TestHost::new();
    let (reconnect, _signals) = tokio::sync::mpsc::unbounded_channel::<String>();
    let remote =
        connect_streamable_legacy(&test, &format!("http://{address}/mcp"), reconnect).await;
    assert_eq!(
        remote.responses.is_some(),
        initialized_status == 202,
        "202 opens the response router for detached calls; 200 leaves the calls locked"
    );
    let client = Arc::new(tokio::sync::Mutex::new(Client::Remote(remote)));
    let connection = {
        let guard = client.lock().await;
        guard.connection_activity()
    };
    let activity = CallActivity::new(connection);
    let call = tokio::spawn(Client::call_tool_recovering(
        test.host(),
        &client,
        "probe",
        "echo",
        &json!({"text": "hi"}),
        Some("toolu-expired"),
        Arc::clone(&activity),
    ));
    wait_within("the re-initialization initialize arrives", holds.arrived.notified()).await;
    let request_id = activity.request_id();
    let handle_taken = activity.take_cancel_handle().is_none();
    holds.release.notify_one();
    let error = wait_within("the session-expired call", call)
        .await
        .expect("the call task completes")
        .expect_err("the refused reinitialization fails the call");
    server.abort();
    (error.into_message(), request_id, handle_taken)
}

#[tokio::test]
async fn session_expired_recovery_in_a_detached_call_clears_the_answered_round() {
    let (message, request_id, handle_taken) = run_session_expired_recovery(202).await;
    assert_eq!(message, "reinitialize refused");
    assert_eq!(
        request_id, None,
        "the expired round's request id is cleared before the reinitialization"
    );
    assert!(handle_taken, "the expired round's cancel handle is taken before the reinitialization");
}

#[tokio::test]
async fn session_expired_recovery_in_a_locked_call_clears_the_answered_round() {
    let (message, request_id, handle_taken) = run_session_expired_recovery(200).await;
    assert_eq!(message, "reinitialize refused");
    assert_eq!(
        request_id, None,
        "the expired round's request id is cleared before the reinitialization"
    );
    assert!(handle_taken, "the expired round's cancel handle is taken before the reinitialization");
}

/// A raw streamable-HTTP server for the stale-expiry regression: the first
/// `initialize` answers a session id, `tools/list` answers 404 while the call
/// carries it, and `tools/call` drops the socket with no response so the call
/// fails at transport level with no JSON-RPC code. Every later `initialize`
/// refuses, so a re-initialization the call should not start shows up in the
/// counters. `notifications/initialized` answers 200, keeping the connection
/// on the locked path.
async fn spawn_stale_expiry_server() -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    Arc<Mutex<Option<u64>>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stale-expiry server");
    let address = listener.local_addr().expect("stale-expiry server address");
    let initializes = Arc::new(AtomicUsize::new(0));
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let tool_call_id = Arc::new(Mutex::new(None));
    let initializes_task = Arc::clone(&initializes);
    let tool_calls_task = Arc::clone(&tool_calls);
    let tool_call_id_task = Arc::clone(&tool_call_id);
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let initializes = Arc::clone(&initializes_task);
            let tool_calls = Arc::clone(&tool_calls_task);
            let tool_call_id = Arc::clone(&tool_call_id_task);
            tokio::spawn(async move {
                let Some((mut socket, request)) = read_http_request(socket).await else {
                    return;
                };
                if request.method == "GET" {
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.flush().await;
                    let mut buffer = [0_u8; 64];
                    loop {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    return;
                }
                let body = request.json().unwrap_or(Value::Null);
                let method = body.get("method").and_then(Value::as_str).unwrap_or_default();
                let id = body.get("id").cloned().unwrap_or(Value::Null);
                let (status, headers, payload) = match method {
                    "initialize" => {
                        if initializes.fetch_add(1, Ordering::SeqCst) == 0 {
                            (
                                200,
                                "mcp-session-id: s1\r\n",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "protocolVersion": "2024-11-05",
                                        "capabilities": {"tools": {}},
                                        "serverInfo": {"name": "staleexpirymock", "version": "1.0.0"},
                                    },
                                })
                                .to_string(),
                            )
                        } else {
                            (
                                200,
                                "",
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": {"code": -32603, "message": "reinitialize refused"},
                                })
                                .to_string(),
                            )
                        }
                    }
                    "tools/list" => (404, "", "session not found".to_owned()),
                    "tools/call" => {
                        tool_calls.fetch_add(1, Ordering::SeqCst);
                        if let Some(id) = id.as_u64() {
                            *tool_call_id.lock().expect("tool call id") = Some(id);
                        }
                        // No response and a dropped socket: the call fails at
                        // transport level with no JSON-RPC code.
                        return;
                    }
                    _ => (200, "", "{}".to_owned()),
                };
                let head = format!(
                    "HTTP/1.1 {status} {}\r\ncontent-type: application/json\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
                    if status == 200 { "OK" } else { "Status" },
                    payload.len(),
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(payload.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (address, task, initializes, tool_calls, tool_call_id)
}

#[tokio::test]
async fn a_stale_session_expiry_does_not_retry_a_transport_failed_locked_call() {
    use crate::call::CallActivity;
    use crate::client::Client;

    let (address, server, initializes, tool_calls, tool_call_id) =
        spawn_stale_expiry_server().await;
    let test = TestHost::new();
    let (reconnect, _signals) = tokio::sync::mpsc::unbounded_channel::<String>();
    let remote =
        connect_streamable_legacy(&test, &format!("http://{address}/mcp"), reconnect).await;
    assert!(remote.responses.is_none(), "a 200 notifications/initialized leaves the calls locked");
    let client = Arc::new(tokio::sync::Mutex::new(Client::Remote(remote)));
    let stale = {
        let mut guard = client.lock().await;
        guard
            .request("tools/list", Some(json!({})), None)
            .await
            .expect_err("the 404 answers the listing request as an error")
    };
    assert_eq!(stale, "Error POSTing to endpoint: session not found");
    let connection = {
        let guard = client.lock().await;
        guard.connection_activity()
    };
    let activity = CallActivity::new(connection);
    let error = wait_within(
        "the transport-failed locked call",
        Client::call_tool_recovering(
            test.host(),
            &client,
            "probe",
            "echo",
            &json!({"text": "hi"}),
            Some("toolu-stale"),
            Arc::clone(&activity),
        ),
    )
    .await
    .expect_err("the dropped socket fails the call");
    let message = error.into_message();
    assert_ne!(
        message, "reinitialize refused",
        "the stale expiry starts no re-initialization for the failed round: {message}"
    );
    assert_eq!(
        initializes.load(Ordering::SeqCst),
        1,
        "the stale expiry starts no re-initialization"
    );
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1, "the failed call is not retried");
    assert_eq!(
        activity.request_id(),
        *tool_call_id.lock().expect("tool call id"),
        "the transport-failed round's request id stays live"
    );
    assert!(
        activity.take_cancel_handle().is_some(),
        "the transport-failed round's cancel handle stays live"
    );
    server.abort();
}
