//! End-to-end withdrawal tests for pending server elicitation dialogs across
//! the remote transports: a legacy streamable-HTTP server delivering
//! `elicitation/create` on its GET SSE stream, a legacy HTTP+SSE server
//! delivering it on its stream, a raw RFC6455 WebSocket server, and the
//! streamable-HTTP POST response-stream and JSON-array bodies. Each fixture
//! exposes `send_cancel()`/`answer(text)` so the test drives the server side
//! after the elicitation ask opens.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

use crate::call::ConnectionActivity;
use crate::config::McpHost;
use crate::elicitation::{ElicitationContext, install_elicitation_context};
use crate::host::{Host, LiveSession, LiveSessionCell};
use crate::transport::ServerSpec;

use super::it_support::{
    MockResponse, accept_ws_connection, encode_server_frame, http_spec, read_client_frame,
    read_http_request, spawn_mock_server, sse_spec, wait_until, wait_within, ws_spec,
};
use super::{RecordingControlChannel, TestHost, control_success, sse_frame};

fn install_withdraw_context(test: &TestHost) -> Host {
    let seam_host = test.host();
    let live_session: LiveSessionCell =
        Arc::new(Mutex::new(LiveSession::new("sess-it", "/tmp/withdraw-it.jsonl")));
    install_elicitation_context(ElicitationContext {
        host: seam_host.clone(),
        live_session,
        live_cwd: Arc::new(Mutex::new(std::path::PathBuf::from("/work"))),
        prompt_id: Arc::new(Mutex::new(String::new())),
    });
    seam_host
}

async fn start_remote_withdraw(
    test: &TestHost,
    spec: ServerSpec,
) -> (Arc<McpHost>, Arc<ConnectionActivity>, tokio::task::JoinHandle<Result<Value, String>>) {
    let seam_host = install_withdraw_context(test);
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
        tokio::spawn(async move { call_host.call("srv", "echo", &json!({}), "toolu-1").await });
    (host, activity, call)
}

fn initialize_result(id: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "withdrawmock", "version": "1.0.0"},
        },
    })
}

fn tools_list_result(id: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "tools": [
                {"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}
            ]
        },
    })
}

fn call_result(id: &Value, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {"content": [{"type": "text", "text": text}]},
    })
}

fn elicitation_request() -> Value {
    json!({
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
    })
}

fn cancel_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 900, "reason": "probe cancel"},
    })
}

/// Writes one HTTP response and closes the connection.
async fn write_http_response(
    socket: &mut TcpStream,
    status: u16,
    content_type: Option<&str>,
    body: &str,
) {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        _ => "Status",
    };
    let head = match content_type {
        Some(kind) => format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        ),
        None => format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        ),
    };
    let _ = socket.write_all(head.as_bytes()).await;
    if !body.is_empty() {
        let _ = socket.write_all(body.as_bytes()).await;
    }
    let _ = socket.shutdown().await;
}

/// The path part of one parsed request, without its query string.
fn request_path(request: &super::it_support::HttpRequest) -> &str {
    request.path.split('?').next().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Streamable-HTTP GET SSE stream fixture
// ---------------------------------------------------------------------------

struct HttpGetState {
    get_stream: tokio::sync::Mutex<Option<TcpStream>>,
    get_ready: tokio::sync::Notify,
    get_count: AtomicUsize,
    replies: Mutex<Vec<Value>>,
    call: tokio::sync::Mutex<Option<(u64, TcpStream)>>,
}

#[derive(Clone)]
struct HttpGetHandle {
    state: Arc<HttpGetState>,
}

struct HttpGetFixture {
    handle: HttpGetHandle,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for HttpGetFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn wait_for_get_stream(state: &HttpGetState) {
    loop {
        let notified = state.get_ready.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if state.get_stream.lock().await.is_some() {
            return;
        }
        notified.await;
    }
}

async fn write_get_frame(state: &HttpGetState, frame: &str) {
    let mut stream = state.get_stream.lock().await;
    if let Some(socket) = stream.as_mut() {
        let _ = socket.write_all(frame.as_bytes()).await;
        let _ = socket.flush().await;
    }
}

async fn serve_http_get_connection(socket: TcpStream, state: Arc<HttpGetState>) {
    let Some((mut socket, request)) = read_http_request(socket).await else {
        return;
    };
    let path = request_path(&request);
    if request.method == "GET" && path == "/mcp" {
        let head =
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n";
        let _ = socket.write_all(head.as_bytes()).await;
        let _ = socket.flush().await;
        state.get_count.fetch_add(1, Ordering::SeqCst);
        *state.get_stream.lock().await = Some(socket);
        state.get_ready.notify_waiters();
        return;
    }
    if request.method != "POST" || path != "/mcp" {
        return;
    }
    let body = request.json().unwrap_or(Value::Null);
    let method = body.get("method").and_then(Value::as_str);
    match method {
        Some("initialize") => {
            let reply = initialize_result(&body["id"]).to_string();
            write_http_response(&mut socket, 200, Some("application/json"), &reply).await;
        }
        Some("tools/list") => {
            let reply = tools_list_result(&body["id"]).to_string();
            write_http_response(&mut socket, 200, Some("application/json"), &reply).await;
        }
        Some("tools/call") => {
            let id = body["id"].as_u64().unwrap_or_default();
            *state.call.lock().await = Some((id, socket));
            wait_for_get_stream(&state).await;
            let frame = sse_frame(Some("message"), &elicitation_request().to_string());
            write_get_frame(&state, &frame).await;
        }
        None => {
            if body.get("id") == Some(&json!(900)) {
                state.replies.lock().expect("replies").push(body);
            }
            write_http_response(&mut socket, 202, None, "").await;
        }
        Some(_) => {
            write_http_response(&mut socket, 202, None, "").await;
        }
    }
}

impl HttpGetFixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http get fixture");
        let address = listener.local_addr().expect("http get fixture address");
        let state = Arc::new(HttpGetState {
            get_stream: tokio::sync::Mutex::new(None),
            get_ready: tokio::sync::Notify::new(),
            get_count: AtomicUsize::new(0),
            replies: Mutex::new(Vec::new()),
            call: tokio::sync::Mutex::new(None),
        });
        let handle = HttpGetHandle { state: Arc::clone(&state) };
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move { serve_http_get_connection(socket, state).await });
            }
        });
        Self { handle, task, url: format!("http://{address}/mcp") }
    }
}

impl HttpGetHandle {
    async fn send_cancel(&self) {
        let frame = sse_frame(Some("message"), &cancel_notification().to_string());
        write_get_frame(&self.state, &frame).await;
    }

    async fn answer(&self, text: &str) {
        let (id, mut socket) =
            self.state.call.lock().await.take().expect("the held tools/call POST socket");
        let body = call_result(&json!(id), text).to_string();
        write_http_response(&mut socket, 200, Some("application/json"), &body).await;
    }

    fn get_count(&self) -> usize {
        self.state.get_count.load(Ordering::SeqCst)
    }

    fn replies(&self) -> Vec<Value> {
        self.state.replies.lock().expect("replies").clone()
    }
}

#[tokio::test]
async fn http_get_stream_server_cancel_withdraws_the_pending_elicitation_and_suppresses_the_reply()
{
    let fixture = HttpGetFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &fixture.url);
    let (_host, activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the http elicitation ask opens", || channel.asks().len() == 1).await;
    fixture.handle.send_cancel().await;
    wait_until("the server cancel withdraws the ask", || channel.cancel_count() == 1).await;
    fixture.handle.answer("after-cancel").await;
    let result = wait_within("the cancelled http call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-cancel"));
    wait_until("the pending elicitation count clears", || activity.pending_elicitations() == 0)
        .await;
    let replies = fixture.handle.replies();
    assert!(
        replies.iter().all(|reply| reply.get("id") != Some(&json!(900))),
        "no reply for id 900 was POSTed: {replies:?}"
    );
    assert_eq!(fixture.handle.get_count(), 1, "exactly one GET stream");
}

#[tokio::test]
async fn http_get_stream_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let fixture = HttpGetFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &fixture.url);
    let (_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the http elicitation ask opens", || channel.asks().len() == 1).await;
    fixture.handle.answer("after-stale").await;
    let result = wait_within("the settled http call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    assert_eq!(
        channel.cancel_count(),
        1,
        "the call settle withdraws the ask before the result returns"
    );
    wait_until("the cancel reply is POSTed", || {
        fixture.handle.replies().iter().any(|reply| {
            reply.get("id") == Some(&json!(900)) && reply["result"]["action"] == json!("cancel")
        })
    })
    .await;
}

#[tokio::test]
async fn http_get_stream_host_answer_is_delivered_without_a_cancel() {
    let fixture = HttpGetFixture::start().await;
    let channel = RecordingControlChannel::new()
        .with_ask_answer(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &fixture.url);
    let (_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the http elicitation ask opens", || channel.asks().len() == 1).await;
    wait_until("the accept reply is POSTed", || {
        fixture.handle.replies().iter().any(|reply| {
            reply.get("id") == Some(&json!(900))
                && reply["result"]["action"] == json!("accept")
                && reply["result"]["content"]["name"] == json!("Ved")
        })
    })
    .await;
    fixture.handle.answer("after-answer").await;
    let result = wait_within("the answered http call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-answer"));
    assert_eq!(channel.cancel_count(), 0, "the host answer never cancels the ask");
}

// ---------------------------------------------------------------------------
// Legacy HTTP+SSE fixture
// ---------------------------------------------------------------------------

struct LegacySseState {
    stream: tokio::sync::Mutex<Option<TcpStream>>,
    stream_ready: tokio::sync::Notify,
    replies: Mutex<Vec<Value>>,
    call_id: Mutex<Option<Value>>,
}

#[derive(Clone)]
struct LegacySseHandle {
    state: Arc<LegacySseState>,
}

struct LegacySseFixture {
    handle: LegacySseHandle,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for LegacySseFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn wait_for_sse_stream(state: &LegacySseState) {
    loop {
        let notified = state.stream_ready.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if state.stream.lock().await.is_some() {
            return;
        }
        notified.await;
    }
}

async fn write_sse_message(state: &LegacySseState, message: &Value) {
    wait_for_sse_stream(state).await;
    let frame = sse_frame(Some("message"), &message.to_string());
    let mut stream = state.stream.lock().await;
    if let Some(socket) = stream.as_mut() {
        let _ = socket.write_all(frame.as_bytes()).await;
        let _ = socket.flush().await;
    }
}

async fn serve_legacy_sse_connection(socket: TcpStream, state: Arc<LegacySseState>) {
    let Some((mut socket, request)) = read_http_request(socket).await else {
        return;
    };
    let path = request_path(&request);
    if request.method == "GET" && path == "/sse" {
        let head =
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n";
        let _ = socket.write_all(head.as_bytes()).await;
        let endpoint = "event: endpoint\ndata: /messages?session=it-1\n\n";
        let _ = socket.write_all(endpoint.as_bytes()).await;
        let _ = socket.flush().await;
        *state.stream.lock().await = Some(socket);
        state.stream_ready.notify_waiters();
        return;
    }
    if request.method != "POST" || path != "/messages" {
        return;
    }
    let body = request.json().unwrap_or(Value::Null);
    let method = body.get("method").and_then(Value::as_str);
    match method {
        Some("initialize") => {
            write_sse_message(&state, &initialize_result(&body["id"])).await;
            write_http_response(&mut socket, 202, None, "").await;
        }
        Some("tools/list") => {
            write_sse_message(&state, &tools_list_result(&body["id"])).await;
            write_http_response(&mut socket, 202, None, "").await;
        }
        Some("tools/call") => {
            *state.call_id.lock().expect("call_id") = Some(body["id"].clone());
            write_sse_message(&state, &elicitation_request()).await;
            write_http_response(&mut socket, 202, None, "").await;
        }
        None => {
            if body.get("id") == Some(&json!(900)) {
                state.replies.lock().expect("replies").push(body);
            }
            write_http_response(&mut socket, 202, None, "").await;
        }
        Some(_) => {
            write_http_response(&mut socket, 202, None, "").await;
        }
    }
}

impl LegacySseFixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind sse fixture");
        let address = listener.local_addr().expect("sse fixture address");
        let state = Arc::new(LegacySseState {
            stream: tokio::sync::Mutex::new(None),
            stream_ready: tokio::sync::Notify::new(),
            replies: Mutex::new(Vec::new()),
            call_id: Mutex::new(None),
        });
        let handle = LegacySseHandle { state: Arc::clone(&state) };
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move { serve_legacy_sse_connection(socket, state).await });
            }
        });
        Self { handle, task, url: format!("http://{address}/sse") }
    }
}

impl LegacySseHandle {
    async fn send_cancel(&self) {
        write_sse_message(&self.state, &cancel_notification()).await;
    }

    async fn answer(&self, text: &str) {
        let id = self.state.call_id.lock().expect("call_id").clone().expect("the tools/call id");
        write_sse_message(&self.state, &call_result(&id, text)).await;
    }

    fn replies(&self) -> Vec<Value> {
        self.state.replies.lock().expect("replies").clone()
    }
}

#[tokio::test]
async fn legacy_sse_server_cancel_withdraws_the_pending_elicitation_and_suppresses_the_reply() {
    let fixture = LegacySseFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = sse_spec("srv", "user", &fixture.url);
    let (_host, activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the sse elicitation ask opens", || channel.asks().len() == 1).await;
    fixture.handle.send_cancel().await;
    wait_until("the server cancel withdraws the ask", || channel.cancel_count() == 1).await;
    fixture.handle.answer("after-cancel").await;
    let result = wait_within("the cancelled sse call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-cancel"));
    wait_until("the pending elicitation count clears", || activity.pending_elicitations() == 0)
        .await;
    let replies = fixture.handle.replies();
    assert!(
        replies.iter().all(|reply| reply.get("id") != Some(&json!(900))),
        "no reply for id 900 was POSTed: {replies:?}"
    );
}

#[tokio::test]
async fn legacy_sse_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let fixture = LegacySseFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = sse_spec("srv", "user", &fixture.url);
    let (_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the sse elicitation ask opens", || channel.asks().len() == 1).await;
    fixture.handle.answer("after-stale").await;
    let result = wait_within("the settled sse call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    assert_eq!(
        channel.cancel_count(),
        1,
        "the call settle withdraws the ask before the result returns"
    );
    wait_until("the cancel reply reaches the server", || {
        fixture.handle.replies().iter().any(|reply| {
            reply.get("id") == Some(&json!(900)) && reply["result"]["action"] == json!("cancel")
        })
    })
    .await;
}

#[tokio::test]
async fn legacy_sse_host_answer_is_delivered_without_a_cancel() {
    let fixture = LegacySseFixture::start().await;
    let channel = RecordingControlChannel::new()
        .with_ask_answer(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    let test = TestHost::new().recording_control(channel.clone());
    let spec = sse_spec("srv", "user", &fixture.url);
    let (_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the sse elicitation ask opens", || channel.asks().len() == 1).await;
    wait_until("the accept reply reaches the server", || {
        fixture.handle.replies().iter().any(|reply| {
            reply.get("id") == Some(&json!(900))
                && reply["result"]["action"] == json!("accept")
                && reply["result"]["content"]["name"] == json!("Ved")
        })
    })
    .await;
    fixture.handle.answer("after-answer").await;
    let result = wait_within("the answered sse call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-answer"));
    assert_eq!(channel.cancel_count(), 0, "the host answer never cancels the ask");
}

// ---------------------------------------------------------------------------
// Raw RFC6455 WebSocket fixture
// ---------------------------------------------------------------------------

enum WsCommand {
    Cancel,
    Answer(String),
}

#[derive(Clone)]
struct WsHandle {
    commands: tokio::sync::mpsc::UnboundedSender<WsCommand>,
    received: Arc<Mutex<Vec<Value>>>,
}

struct WsFixture {
    handle: WsHandle,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for WsFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl WsHandle {
    fn send_cancel(&self) {
        let _ = self.commands.send(WsCommand::Cancel);
    }

    fn answer(&self, text: &str) {
        let _ = self.commands.send(WsCommand::Answer(text.to_owned()));
    }

    fn received(&self) -> Vec<Value> {
        self.received.lock().expect("received").clone()
    }
}

async fn send_ws_json(socket: &mut TcpStream, message: &Value) {
    let frame = encode_server_frame(0x1, message.to_string().as_bytes());
    let _ = socket.write_all(&frame).await;
}

async fn serve_ws_withdraw(
    mut socket: TcpStream,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<WsCommand>,
    received: Arc<Mutex<Vec<Value>>>,
) {
    let Some(mut frames) = accept_ws_connection(&mut socket).await else {
        return;
    };
    let mut call_id: Option<Value> = None;
    loop {
        let event = tokio::select! {
            biased;
            command = commands.recv() => {
                match command {
                    Some(WsCommand::Cancel) => send_ws_json(&mut socket, &cancel_notification()).await,
                    Some(WsCommand::Answer(text)) => {
                        if let Some(id) = call_id.as_ref() {
                            send_ws_json(&mut socket, &call_result(id, &text)).await;
                        }
                    }
                    None => return,
                }
                continue;
            }
            frame = read_client_frame(&mut socket, &mut frames) => frame,
        };
        let Some((opcode, _fin, payload, consumed)) = event else {
            return;
        };
        frames.drain(..consumed);
        match opcode {
            0x1 => {
                let Ok(message) = serde_json::from_slice::<Value>(&payload) else {
                    continue;
                };
                received.lock().expect("received").push(message.clone());
                let outgoing = match message.get("method").and_then(Value::as_str) {
                    Some("initialize") => Some(initialize_result(&message["id"])),
                    Some("tools/list") => Some(tools_list_result(&message["id"])),
                    Some("tools/call") => {
                        call_id = Some(message["id"].clone());
                        Some(elicitation_request())
                    }
                    _ => None,
                };
                if let Some(outgoing) = outgoing {
                    send_ws_json(&mut socket, &outgoing).await;
                }
            }
            0x8 => {
                let close = encode_server_frame(0x8, &[]);
                let _ = socket.write_all(&close).await;
                return;
            }
            0x9 => {
                let _ = socket.write_all(&encode_server_frame(0xA, &payload)).await;
            }
            _ => {}
        }
    }
}

impl WsFixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws fixture");
        let address = listener.local_addr().expect("ws fixture address");
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let messages: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let handle = WsHandle { commands: sender, received: Arc::clone(&messages) };
        let task = tokio::spawn(async move {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            serve_ws_withdraw(socket, receiver, messages).await;
        });
        Self { handle, task, url: format!("ws://{address}/mcp") }
    }
}

fn ws_reply_frame(messages: &[Value], id: u64) -> Option<&Value> {
    messages
        .iter()
        .find(|message| message.get("id") == Some(&json!(id)) && message.get("method").is_none())
}

#[tokio::test]
async fn ws_server_cancel_withdraws_the_pending_elicitation_and_suppresses_the_reply() {
    let fixture = WsFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = ws_spec("srv", "user", &fixture.url);
    let (_host, activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the ws elicitation ask opens", || channel.asks().len() == 1).await;
    fixture.handle.send_cancel();
    wait_until("the server cancel withdraws the ask", || channel.cancel_count() == 1).await;
    fixture.handle.answer("after-cancel");
    let result = wait_within("the cancelled ws call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-cancel"));
    wait_until("the pending elicitation count clears", || activity.pending_elicitations() == 0)
        .await;
    let received = fixture.handle.received();
    assert!(
        ws_reply_frame(&received, 900).is_none(),
        "no reply frame for id 900 reached the server: {received:?}"
    );
}

#[tokio::test]
async fn ws_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let fixture = WsFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = ws_spec("srv", "user", &fixture.url);
    let (_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the ws elicitation ask opens", || channel.asks().len() == 1).await;
    fixture.handle.answer("after-stale");
    let result = wait_within("the settled ws call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    assert_eq!(
        channel.cancel_count(),
        1,
        "the call settle withdraws the ask before the result returns"
    );
    wait_until("the cancel reply reaches the server", || {
        fixture.handle.received().iter().any(|reply| {
            reply.get("id") == Some(&json!(900)) && reply["result"]["action"] == json!("cancel")
        })
    })
    .await;
}

#[tokio::test]
async fn ws_host_answer_is_delivered_without_a_cancel() {
    let fixture = WsFixture::start().await;
    let channel = RecordingControlChannel::new()
        .with_ask_answer(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    let test = TestHost::new().recording_control(channel.clone());
    let spec = ws_spec("srv", "user", &fixture.url);
    let (_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the ws elicitation ask opens", || channel.asks().len() == 1).await;
    wait_until("the accept reply reaches the server", || {
        fixture.handle.received().iter().any(|reply| {
            reply.get("id") == Some(&json!(900))
                && reply["result"]["action"] == json!("accept")
                && reply["result"]["content"]["name"] == json!("Ved")
        })
    })
    .await;
    fixture.handle.answer("after-answer");
    let result = wait_within("the answered ws call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-answer"));
    assert_eq!(channel.cancel_count(), 0, "the host answer never cancels the ask");
}

// ---------------------------------------------------------------------------
// Folded POST response-stream and JSON-array paths (AC6b)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_response_stream_server_cancel_withdraws_the_pending_elicitation_and_suppresses_the_reply()
 {
    let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&replies);
    let server = spawn_mock_server(move |request| {
        if request.method == "GET" {
            return MockResponse::EventStream { frames: Vec::new(), keep_open: true };
        }
        let body = request.json().unwrap_or(Value::Null);
        match body.get("method").and_then(Value::as_str) {
            Some("initialize") => {
                MockResponse::Json { status: 200, body: initialize_result(&body["id"]).to_string() }
            }
            Some("tools/list") => {
                MockResponse::Json { status: 200, body: tools_list_result(&body["id"]).to_string() }
            }
            Some("tools/call") => {
                let id = body["id"].clone();
                let frames = vec![
                    sse_frame(Some("message"), &elicitation_request().to_string()),
                    sse_frame(Some("message"), &cancel_notification().to_string()),
                    sse_frame(Some("message"), &call_result(&id, "after-cancel").to_string()),
                ];
                MockResponse::EventStream { frames, keep_open: false }
            }
            None => {
                if body.get("id") == Some(&json!(900)) {
                    recorded.lock().expect("replies").push(body);
                }
                MockResponse::Status(202)
            }
            Some(_) => MockResponse::Status(202),
        }
    })
    .await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &server.url("/mcp"));
    let (_host, activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the response-stream elicitation ask opens", || channel.asks().len() == 1).await;
    let result = wait_within("the response-stream cancel call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-cancel"));
    wait_until("the server cancel withdraws the ask", || channel.cancel_count() == 1).await;
    wait_until("the pending elicitation count clears", || activity.pending_elicitations() == 0)
        .await;
    let replies = replies.lock().expect("replies").clone();
    assert!(
        replies.iter().all(|reply| reply.get("id") != Some(&json!(900))),
        "no reply for id 900 was POSTed: {replies:?}"
    );
}

#[tokio::test]
async fn http_response_stream_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&replies);
    let server = spawn_mock_server(move |request| {
        if request.method == "GET" {
            return MockResponse::EventStream { frames: Vec::new(), keep_open: true };
        }
        let body = request.json().unwrap_or(Value::Null);
        match body.get("method").and_then(Value::as_str) {
            Some("initialize") => {
                MockResponse::Json { status: 200, body: initialize_result(&body["id"]).to_string() }
            }
            Some("tools/list") => {
                MockResponse::Json { status: 200, body: tools_list_result(&body["id"]).to_string() }
            }
            Some("tools/call") => {
                let id = body["id"].clone();
                let frames = vec![
                    sse_frame(Some("message"), &elicitation_request().to_string()),
                    sse_frame(Some("message"), &call_result(&id, "after-stale").to_string()),
                ];
                MockResponse::EventStream { frames, keep_open: false }
            }
            None => {
                if body.get("id") == Some(&json!(900)) {
                    recorded.lock().expect("replies").push(body);
                }
                MockResponse::Status(202)
            }
            Some(_) => MockResponse::Status(202),
        }
    })
    .await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &server.url("/mcp"));
    let (_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the response-stream elicitation ask opens", || channel.asks().len() == 1).await;
    let result = wait_within("the response-stream settle call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    wait_until("the call settle withdraws the ask", || channel.cancel_count() == 1).await;
    wait_until("the cancel reply is POSTed", || {
        replies.lock().expect("replies").iter().any(|reply| {
            reply.get("id") == Some(&json!(900)) && reply["result"]["action"] == json!("cancel")
        })
    })
    .await;
}

#[tokio::test]
async fn http_json_array_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&replies);
    let server = spawn_mock_server(move |request| {
        if request.method == "GET" {
            return MockResponse::EventStream { frames: Vec::new(), keep_open: true };
        }
        let body = request.json().unwrap_or(Value::Null);
        match body.get("method").and_then(Value::as_str) {
            Some("initialize") => {
                MockResponse::Json { status: 200, body: initialize_result(&body["id"]).to_string() }
            }
            Some("tools/list") => {
                MockResponse::Json { status: 200, body: tools_list_result(&body["id"]).to_string() }
            }
            Some("tools/call") => {
                let id = body["id"].clone();
                let entries = json!([elicitation_request(), call_result(&id, "after-stale")]);
                MockResponse::Json { status: 200, body: entries.to_string() }
            }
            None => {
                if body.get("id") == Some(&json!(900)) {
                    recorded.lock().expect("replies").push(body);
                }
                MockResponse::Status(202)
            }
            Some(_) => MockResponse::Status(202),
        }
    })
    .await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &server.url("/mcp"));
    let (_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the json-array elicitation ask opens", || channel.asks().len() == 1).await;
    let result = wait_within("the json-array settle call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    wait_until("the call settle withdraws the ask", || channel.cancel_count() == 1).await;
    wait_until("the cancel reply is POSTed", || {
        replies.lock().expect("replies").iter().any(|reply| {
            reply.get("id") == Some(&json!(900)) && reply["result"]["action"] == json!("cancel")
        })
    })
    .await;
}
