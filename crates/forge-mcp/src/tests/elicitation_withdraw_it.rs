//! End-to-end withdrawal tests for pending server elicitation dialogs across
//! the remote transports: the HTTP GET stream, legacy SSE and ws fixtures
//! implement `WithdrawServer` so each test drives the server side after the
//! elicitation ask opens, and the POST response-stream and JSON-array bodies
//! use the shared mock-server start helper (`start_ac6b_server`).

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

use crate::call::ConnectionActivity;
use crate::config::McpHost;
use crate::host::{BoxFuture, HookEvent};

use super::it_support::{
    HttpRequest, MockResponse, MockServer, accept_ws_connection, connect_remote_withdraw,
    encode_server_frame, http_spec, install_withdraw_context, read_client_frame, read_http_request,
    spawn_mock_server, sse_spec, start_remote_withdraw, wait_until, wait_within,
    write_http_response, ws_spec,
};
use super::{RecordingControlChannel, TestHost, control_success, hook_run_elicitation, sse_frame};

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
                {"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}},
                {"name": "quiet", "description": "Reply quietly", "inputSchema": {"type": "object"}}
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

/// The path part of one parsed request, without its query string.
fn request_path(request: &HttpRequest) -> &str {
    request.path.split('?').next().unwrap_or_default()
}

async fn wait_for_stream(
    stream: &tokio::sync::Mutex<Option<TcpStream>>,
    ready: &tokio::sync::Notify,
) {
    loop {
        let notified = ready.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if stream.lock().await.is_some() {
            return;
        }
        notified.await;
    }
}

async fn write_stream_frame(stream: &tokio::sync::Mutex<Option<TcpStream>>, frame: &str) {
    let mut stream = stream.lock().await;
    if let Some(socket) = stream.as_mut() {
        let _ = socket.write_all(frame.as_bytes()).await;
        let _ = socket.flush().await;
    }
}

async fn write_stream_message(
    stream: &tokio::sync::Mutex<Option<TcpStream>>,
    ready: &tokio::sync::Notify,
    message: &Value,
) {
    wait_for_stream(stream, ready).await;
    let frame = sse_frame(Some("message"), &message.to_string());
    write_stream_frame(stream, &frame).await;
}

/// Drives the server side of one coordinated remote fixture after the
/// elicitation ask opens.
trait WithdrawServer {
    fn send_cancel(&self) -> BoxFuture<'_, ()>;
    fn answer(&self, text: &str) -> BoxFuture<'_, ()>;
    fn replies(&self) -> Vec<Value>;
    fn barrier<'a>(&'a self, host: &'a McpHost) -> BoxFuture<'a, ()>;
}

async fn wait_for_ask(name: &str, channel: &RecordingControlChannel) {
    wait_until(&format!("the {name} elicitation ask opens"), || channel.asks().len() == 1).await;
    assert_eq!(
        channel.asks()[0]["subtype"],
        json!("elicitation"),
        "{name}: the ask is an elicitation"
    );
}

async fn withdraw_on_server_cancel(
    name: &str,
    host: &McpHost,
    fixture: &impl WithdrawServer,
    channel: &RecordingControlChannel,
    activity: &ConnectionActivity,
    call: tokio::task::JoinHandle<Result<Value, String>>,
) {
    wait_for_ask(name, channel).await;
    fixture.send_cancel().await;
    wait_until(&format!("the {name} server cancel withdraws the ask"), || {
        channel.cancel_count() == 1
    })
    .await;
    fixture.answer("after-cancel").await;
    let result = wait_within(&format!("the cancelled {name} call"), call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-cancel"));
    wait_until(&format!("the {name} pending elicitation count clears"), || {
        activity.pending_elicitations() == 0
    })
    .await;
    wait_until(&format!("the {name} handler latch clears"), || {
        activity.pending_server_requests() == 0
    })
    .await;
    fixture.barrier(host).await;
    let replies = fixture.replies();
    assert!(
        replies.iter().all(|reply| reply.get("id") != Some(&json!(900))),
        "{name}: no reply for id 900 was sent: {replies:?}"
    );
}

async fn withdraw_on_call_settle(
    name: &str,
    fixture: &impl WithdrawServer,
    channel: &RecordingControlChannel,
    call: tokio::task::JoinHandle<Result<Value, String>>,
) {
    wait_for_ask(name, channel).await;
    fixture.answer("after-stale").await;
    let result = wait_within(&format!("the settled {name} call"), call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    assert_eq!(
        channel.cancel_count(),
        1,
        "{name}: the call settle withdraws the ask before the result returns"
    );
    wait_until(&format!("the {name} cancel reply reaches the server"), || {
        fixture.replies().iter().any(|reply| {
            reply.get("id") == Some(&json!(900)) && reply["result"]["action"] == json!("cancel")
        })
    })
    .await;
}

async fn withdraw_on_host_answer(
    name: &str,
    fixture: &impl WithdrawServer,
    channel: &RecordingControlChannel,
    call: tokio::task::JoinHandle<Result<Value, String>>,
) {
    wait_for_ask(name, channel).await;
    wait_until(&format!("the {name} accept reply reaches the server"), || {
        fixture.replies().iter().any(|reply| {
            reply.get("id") == Some(&json!(900))
                && reply["result"]["action"] == json!("accept")
                && reply["result"]["content"]["name"] == json!("Ved")
        })
    })
    .await;
    fixture.answer("after-answer").await;
    let result = wait_within(&format!("the answered {name} call"), call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-answer"));
    assert_eq!(channel.cancel_count(), 0, "{name}: the host answer never cancels the ask");
}

// ---------------------------------------------------------------------------
// Streamable-HTTP GET SSE stream fixture
// ---------------------------------------------------------------------------

struct HttpGetFixture {
    get_stream: Arc<tokio::sync::Mutex<Option<TcpStream>>>,
    get_ready: Arc<tokio::sync::Notify>,
    replies: Arc<Mutex<Vec<Value>>>,
    call: Arc<tokio::sync::Mutex<Option<(u64, TcpStream)>>>,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for HttpGetFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_http_get_connection(
    socket: TcpStream,
    get_stream: Arc<tokio::sync::Mutex<Option<TcpStream>>>,
    get_ready: Arc<tokio::sync::Notify>,
    replies: Arc<Mutex<Vec<Value>>>,
    call: Arc<tokio::sync::Mutex<Option<(u64, TcpStream)>>>,
) {
    let Some((mut socket, request)) = read_http_request(socket).await else {
        return;
    };
    let path = request_path(&request);
    if request.method == "GET" && path == "/mcp" {
        let head =
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n";
        let _ = socket.write_all(head.as_bytes()).await;
        let _ = socket.flush().await;
        *get_stream.lock().await = Some(socket);
        get_ready.notify_waiters();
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
            *call.lock().await = Some((id, socket));
            write_stream_message(&get_stream, &get_ready, &elicitation_request()).await;
        }
        None => {
            if body.get("id") == Some(&json!(900)) {
                replies.lock().expect("replies").push(body);
            }
            write_http_response(&mut socket, 202, None, "").await;
        }
        Some(_) => {
            write_http_response(&mut socket, 202, None, "").await;
        }
    }
}

impl WithdrawServer for HttpGetFixture {
    fn send_cancel(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            write_stream_message(&self.get_stream, &self.get_ready, &cancel_notification()).await;
        })
    }

    fn answer(&self, text: &str) -> BoxFuture<'_, ()> {
        let text = text.to_owned();
        Box::pin(async move {
            let (id, mut socket) =
                self.call.lock().await.take().expect("the held tools/call POST socket");
            let body = call_result(&json!(id), &text).to_string();
            write_http_response(&mut socket, 200, Some("application/json"), &body).await;
        })
    }

    fn replies(&self) -> Vec<Value> {
        self.replies.lock().expect("replies").clone()
    }

    fn barrier<'a>(&'a self, _host: &'a McpHost) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

impl HttpGetFixture {
    /// Writes the idle `elicitation/create` id 900 on the GET stream.
    async fn send_idle_elicitation(&self) {
        write_stream_message(&self.get_stream, &self.get_ready, &elicitation_request()).await;
    }

    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http get fixture");
        let address = listener.local_addr().expect("http get fixture address");
        let get_stream = Arc::new(tokio::sync::Mutex::new(None));
        let get_ready = Arc::new(tokio::sync::Notify::new());
        let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let call = Arc::new(tokio::sync::Mutex::new(None));
        let task = tokio::spawn({
            let get_stream = Arc::clone(&get_stream);
            let get_ready = Arc::clone(&get_ready);
            let replies = Arc::clone(&replies);
            let call = Arc::clone(&call);
            async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(serve_http_get_connection(
                        socket,
                        Arc::clone(&get_stream),
                        Arc::clone(&get_ready),
                        Arc::clone(&replies),
                        Arc::clone(&call),
                    ));
                }
            }
        });
        Self { get_stream, get_ready, replies, call, task, url: format!("http://{address}/mcp") }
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
    // Kept alive for the test; dropping the host closes the connection.
    let (host, activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_server_cancel("http", &host, &fixture, &channel, &activity, call).await;
}

#[tokio::test]
async fn http_get_stream_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let fixture = HttpGetFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_call_settle("http", &fixture, &channel, call).await;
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
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_host_answer("http", &fixture, &channel, call).await;
}

#[tokio::test]
async fn dropping_the_get_stream_client_withdraws_a_pending_elicitation() {
    let fixture = HttpGetFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &fixture.url);
    let (host, activity) = connect_remote_withdraw(&test, spec).await;
    fixture.send_idle_elicitation().await;
    wait_for_ask("http", &channel).await;
    assert_eq!(channel.cancel_count(), 0, "the idle ask is still pending");
    drop(host);
    wait_until("the dropped get-stream client withdraws the idle ask", || {
        channel.cancel_count() == 1
    })
    .await;
    wait_until("the handler latch clears", || activity.pending_server_requests() == 0).await;
}

/// A streamable-HTTP fixture whose first GET answers an event stream that
/// sends the idle elicitation and then ends, and whose later GETs answer 500
/// once the test releases them, so the reconnect ladder exhausts and the
/// dispatcher stops naturally.
struct ReconnectExhaustionFixture {
    release: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for ReconnectExhaustionFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_reconnect_exhaustion_connection(
    socket: TcpStream,
    gets: Arc<std::sync::atomic::AtomicUsize>,
    mut release: tokio::sync::watch::Receiver<bool>,
) {
    let Some((mut socket, request)) = read_http_request(socket).await else {
        return;
    };
    let path = request_path(&request);
    if request.method == "GET" && path == "/mcp" {
        if gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";
            let _ = socket.write_all(head.as_bytes()).await;
            let frame = format!("retry: 0\n\nevent: message\ndata: {}\n\n", elicitation_request());
            let _ = socket.write_all(frame.as_bytes()).await;
            let _ = socket.flush().await;
            let _ = socket.shutdown().await;
        } else {
            while !*release.borrow() {
                if release.changed().await.is_err() {
                    return;
                }
            }
            write_http_response(&mut socket, 500, None, "").await;
        }
        return;
    }
    if request.method != "POST" || path != "/mcp" {
        return;
    }
    let body = request.json().unwrap_or(Value::Null);
    match body.get("method").and_then(Value::as_str) {
        Some("initialize") => {
            let reply = initialize_result(&body["id"]).to_string();
            write_http_response(&mut socket, 200, Some("application/json"), &reply).await;
        }
        Some("tools/list") => {
            let reply = tools_list_result(&body["id"]).to_string();
            write_http_response(&mut socket, 200, Some("application/json"), &reply).await;
        }
        _ => {
            write_http_response(&mut socket, 202, None, "").await;
        }
    }
}

impl ReconnectExhaustionFixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind reconnect fixture");
        let address = listener.local_addr().expect("reconnect fixture address");
        let gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (release, release_rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn({
            let gets = Arc::clone(&gets);
            async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(serve_reconnect_exhaustion_connection(
                        socket,
                        Arc::clone(&gets),
                        release_rx.clone(),
                    ));
                }
            }
        });
        Self { release, task, url: format!("http://{address}/mcp") }
    }

    /// Lets the later GETs answer 500 so the reconnect ladder can exhaust.
    fn release_reconnects(&self) {
        let _ = self.release.send(true);
    }
}

#[tokio::test]
async fn get_stream_reconnect_exhaustion_withdraws_an_idle_pending_elicitation() {
    let fixture = ReconnectExhaustionFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &fixture.url);
    let (host, activity) = connect_remote_withdraw(&test, spec).await;
    wait_for_ask("reconnect", &channel).await;
    assert_eq!(channel.cancel_count(), 0, "the idle ask is still pending");
    fixture.release_reconnects();
    wait_until("the exhausted reconnect ladder withdraws the idle ask", || {
        channel.cancel_count() == 1
    })
    .await;
    wait_until("the dispatcher's natural exit clears the handler latch", || {
        activity.pending_server_requests() == 0
    })
    .await;
    drop(host);
}

// ---------------------------------------------------------------------------
// Legacy HTTP+SSE fixture
// ---------------------------------------------------------------------------

struct LegacySseFixture {
    stream: Arc<tokio::sync::Mutex<Option<TcpStream>>>,
    stream_ready: Arc<tokio::sync::Notify>,
    replies: Arc<Mutex<Vec<Value>>>,
    call_id: Arc<Mutex<Option<Value>>>,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for LegacySseFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_legacy_sse_connection(
    socket: TcpStream,
    stream: Arc<tokio::sync::Mutex<Option<TcpStream>>>,
    stream_ready: Arc<tokio::sync::Notify>,
    replies: Arc<Mutex<Vec<Value>>>,
    call_id: Arc<Mutex<Option<Value>>>,
) {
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
        *stream.lock().await = Some(socket);
        stream_ready.notify_waiters();
        return;
    }
    if request.method != "POST" || path != "/messages" {
        return;
    }
    let body = request.json().unwrap_or(Value::Null);
    let method = body.get("method").and_then(Value::as_str);
    match method {
        Some("initialize") => {
            write_stream_message(&stream, &stream_ready, &initialize_result(&body["id"])).await;
            write_http_response(&mut socket, 202, None, "").await;
        }
        Some("tools/list") => {
            write_stream_message(&stream, &stream_ready, &tools_list_result(&body["id"])).await;
            write_http_response(&mut socket, 202, None, "").await;
        }
        Some("tools/call") => {
            *call_id.lock().expect("call_id") = Some(body["id"].clone());
            write_stream_message(&stream, &stream_ready, &elicitation_request()).await;
            write_http_response(&mut socket, 202, None, "").await;
        }
        None => {
            if body.get("id") == Some(&json!(900)) {
                replies.lock().expect("replies").push(body);
            }
            write_http_response(&mut socket, 202, None, "").await;
        }
        Some(_) => {
            write_http_response(&mut socket, 202, None, "").await;
        }
    }
}

impl WithdrawServer for LegacySseFixture {
    fn send_cancel(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            write_stream_message(&self.stream, &self.stream_ready, &cancel_notification()).await;
        })
    }

    fn answer(&self, text: &str) -> BoxFuture<'_, ()> {
        let text = text.to_owned();
        Box::pin(async move {
            let id = self.call_id.lock().expect("call_id").clone().expect("the tools/call id");
            write_stream_message(&self.stream, &self.stream_ready, &call_result(&id, &text)).await;
        })
    }

    fn replies(&self) -> Vec<Value> {
        self.replies.lock().expect("replies").clone()
    }

    fn barrier<'a>(&'a self, _host: &'a McpHost) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

impl LegacySseFixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind sse fixture");
        let address = listener.local_addr().expect("sse fixture address");
        let stream = Arc::new(tokio::sync::Mutex::new(None));
        let stream_ready = Arc::new(tokio::sync::Notify::new());
        let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let call_id = Arc::new(Mutex::new(None));
        let task = tokio::spawn({
            let stream = Arc::clone(&stream);
            let stream_ready = Arc::clone(&stream_ready);
            let replies = Arc::clone(&replies);
            let call_id = Arc::clone(&call_id);
            async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(serve_legacy_sse_connection(
                        socket,
                        Arc::clone(&stream),
                        Arc::clone(&stream_ready),
                        Arc::clone(&replies),
                        Arc::clone(&call_id),
                    ));
                }
            }
        });
        Self { stream, stream_ready, replies, call_id, task, url: format!("http://{address}/sse") }
    }
}

#[tokio::test]
async fn legacy_sse_server_cancel_withdraws_the_pending_elicitation_and_suppresses_the_reply() {
    let fixture = LegacySseFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = sse_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (host, activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_server_cancel("sse", &host, &fixture, &channel, &activity, call).await;
}

#[tokio::test]
async fn legacy_sse_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let fixture = LegacySseFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = sse_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_call_settle("sse", &fixture, &channel, call).await;
}

#[tokio::test]
async fn legacy_sse_host_answer_is_delivered_without_a_cancel() {
    let fixture = LegacySseFixture::start().await;
    let channel = RecordingControlChannel::new()
        .with_ask_answer(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    let test = TestHost::new().recording_control(channel.clone());
    let spec = sse_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_host_answer("sse", &fixture, &channel, call).await;
}

#[tokio::test]
async fn legacy_sse_invalid_endpoint_fails_the_in_flight_call_with_the_endpoint_sentence() {
    let fixture = LegacySseFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = sse_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_for_ask("sse", &channel).await;
    write_stream_frame(&fixture.stream, "event: endpoint\ndata: http://evil.invalid/messages\n\n")
        .await;
    let failure = wait_within("the invalid-endpoint call", call)
        .await
        .expect("the call task")
        .expect_err("the in-flight call fails when the reader stops on the invalid endpoint");
    assert_eq!(
        failure, "Endpoint origin does not match connection origin: http://evil.invalid",
        "the dispatcher's natural exit closes the router with the recorded endpoint sentence"
    );
}

/// A raw legacy SSE server that cancels an elicitation inside the initialize
/// handshake window: the initialize POST answers 202 and the stream sends the
/// elicitation, its cancel notification, then the initialize result; the
/// tools/list POST writes the tools/list result on the stream. Every client
/// reply POST is recorded.
struct HandshakeSseFixture {
    replies: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for HandshakeSseFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_handshake_sse_connection(
    socket: TcpStream,
    stream: Arc<tokio::sync::Mutex<Option<TcpStream>>>,
    stream_ready: Arc<tokio::sync::Notify>,
    replies: Arc<Mutex<Vec<Value>>>,
) {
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
        *stream.lock().await = Some(socket);
        stream_ready.notify_waiters();
        return;
    }
    if request.method != "POST" || path != "/messages" {
        return;
    }
    let body = request.json().unwrap_or(Value::Null);
    match body.get("method").and_then(Value::as_str) {
        Some("initialize") => {
            write_http_response(&mut socket, 202, None, "").await;
            write_stream_message(&stream, &stream_ready, &elicitation_request()).await;
            write_stream_message(&stream, &stream_ready, &cancel_notification()).await;
            write_stream_message(&stream, &stream_ready, &initialize_result(&body["id"])).await;
        }
        Some("tools/list") => {
            write_http_response(&mut socket, 202, None, "").await;
            write_stream_message(&stream, &stream_ready, &tools_list_result(&body["id"])).await;
        }
        Some(_) => {
            write_http_response(&mut socket, 202, None, "").await;
        }
        None => {
            replies.lock().expect("replies").push(body);
            write_http_response(&mut socket, 202, None, "").await;
        }
    }
}

impl HandshakeSseFixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind handshake sse fixture");
        let address = listener.local_addr().expect("handshake sse fixture address");
        let stream = Arc::new(tokio::sync::Mutex::new(None));
        let stream_ready = Arc::new(tokio::sync::Notify::new());
        let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let task = tokio::spawn({
            let stream = Arc::clone(&stream);
            let stream_ready = Arc::clone(&stream_ready);
            let replies = Arc::clone(&replies);
            async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(serve_handshake_sse_connection(
                        socket,
                        Arc::clone(&stream),
                        Arc::clone(&stream_ready),
                        Arc::clone(&replies),
                    ));
                }
            }
        });
        Self { replies, task, url: format!("http://{address}/sse") }
    }

    fn replies(&self) -> Vec<Value> {
        self.replies.lock().expect("replies").clone()
    }
}

#[tokio::test]
async fn legacy_sse_handshake_window_cancel_withdraws_the_pending_elicitation() {
    let fixture = HandshakeSseFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = sse_spec("srv", "user", &fixture.url);
    let seam_host = install_withdraw_context(&test);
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
    wait_until("the handshake-window handler finishes", || activity.pending_server_requests() == 0)
        .await;
    assert_eq!(channel.cancel_count(), 1, "the handshake-window cancel withdraws the ask");
    assert_eq!(channel.asks().len(), 1, "the handshake-window ask opened once");
    let replies = fixture.replies();
    assert!(
        replies.iter().all(|reply| reply.get("id") != Some(&json!(900))),
        "no reply for id 900 was POSTed: {replies:?}"
    );
}

// ---------------------------------------------------------------------------
// Raw RFC6455 WebSocket fixture
// ---------------------------------------------------------------------------

enum WsCommand {
    Cancel,
    Answer(String),
    IdleElicitation,
    Close,
}

struct WsFixture {
    commands: tokio::sync::mpsc::UnboundedSender<WsCommand>,
    received: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for WsFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl WithdrawServer for WsFixture {
    fn send_cancel(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let _ = self.commands.send(WsCommand::Cancel);
        })
    }

    fn answer(&self, text: &str) -> BoxFuture<'_, ()> {
        let text = text.to_owned();
        Box::pin(async move {
            let _ = self.commands.send(WsCommand::Answer(text));
        })
    }

    fn replies(&self) -> Vec<Value> {
        self.received
            .lock()
            .expect("received")
            .iter()
            .filter(|reply| reply.get("id") == Some(&json!(900)) && reply.get("method").is_none())
            .cloned()
            .collect()
    }

    fn barrier<'a>(&'a self, host: &'a McpHost) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = host.call("srv", "quiet", &json!({}), "toolu-quiet").await;
            wait_until("the ws fixture records the quiet reply", || {
                self.received.lock().expect("received").iter().any(|reply| {
                    reply.get("method").is_none()
                        && reply.get("id").is_some()
                        && reply["result"]["content"][0]["text"] == json!("quiet")
                })
            })
            .await;
        })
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
                    Some(WsCommand::IdleElicitation) => {
                        send_ws_json(&mut socket, &elicitation_request()).await;
                    }
                    Some(WsCommand::Close) => {
                        let close = encode_server_frame(0x8, &[]);
                        let _ = socket.write_all(&close).await;
                        return;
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
                        if message["params"]["name"].as_str() == Some("quiet") {
                            let reply = call_result(&message["id"], "quiet");
                            received.lock().expect("received").push(reply.clone());
                            Some(reply)
                        } else {
                            call_id = Some(message["id"].clone());
                            Some(elicitation_request())
                        }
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
    fn send_idle_elicitation(&self) {
        let _ = self.commands.send(WsCommand::IdleElicitation);
    }

    fn close(&self) {
        let _ = self.commands.send(WsCommand::Close);
    }

    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws fixture");
        let address = listener.local_addr().expect("ws fixture address");
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let task = tokio::spawn({
            let seen = Arc::clone(&seen);
            async move {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                serve_ws_withdraw(socket, receiver, seen).await;
            }
        });
        Self { commands: sender, received: seen, task, url: format!("ws://{address}/mcp") }
    }
}

#[tokio::test]
async fn ws_server_cancel_withdraws_the_pending_elicitation_and_suppresses_the_reply() {
    let fixture = WsFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = ws_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (host, activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_server_cancel("ws", &host, &fixture, &channel, &activity, call).await;
}

#[tokio::test]
async fn ws_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let fixture = WsFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = ws_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_call_settle("ws", &fixture, &channel, call).await;
}

#[tokio::test]
async fn ws_host_answer_is_delivered_without_a_cancel() {
    let fixture = WsFixture::start().await;
    let channel = RecordingControlChannel::new()
        .with_ask_answer(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    let test = TestHost::new().recording_control(channel.clone());
    let spec = ws_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    withdraw_on_host_answer("ws", &fixture, &channel, call).await;
}

#[tokio::test]
async fn ws_close_withdraws_an_idle_pending_elicitation() {
    let fixture = WsFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = ws_spec("srv", "user", &fixture.url);
    let (host, activity) = connect_remote_withdraw(&test, spec).await;
    fixture.send_idle_elicitation();
    wait_for_ask("ws", &channel).await;
    assert_eq!(channel.cancel_count(), 0, "the idle ask is still pending");
    fixture.close();
    wait_until("the ws close withdraws the idle ask", || channel.cancel_count() == 1).await;
    wait_until("the handler latch clears", || activity.pending_server_requests() == 0).await;
    drop(host);
}

#[tokio::test]
async fn dropping_the_ws_client_withdraws_an_idle_pending_elicitation() {
    let fixture = WsFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let spec = ws_spec("srv", "user", &fixture.url);
    let (host, activity) = connect_remote_withdraw(&test, spec).await;
    fixture.send_idle_elicitation();
    wait_for_ask("ws", &channel).await;
    assert_eq!(channel.cancel_count(), 0, "the idle ask is still pending");
    drop(host);
    wait_until("the dropped ws client withdraws the idle ask", || channel.cancel_count() == 1)
        .await;
    wait_until("the handler latch clears", || activity.pending_server_requests() == 0).await;
}

// ---------------------------------------------------------------------------
// Folded POST response-stream and JSON-array paths (AC6b)
// ---------------------------------------------------------------------------

/// Starts the AC6b mock server: GET answers an empty keep-open event stream,
/// initialize and tools/list use the shared result builders, replies for id
/// 900 are recorded and answered 202, and other POSTs answer 202.
async fn start_ac6b_server(
    tools_call: impl Fn(&Value) -> MockResponse + Send + Sync + 'static,
) -> (MockServer, Arc<Mutex<Vec<Value>>>) {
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
            Some("tools/call") => tools_call(&body),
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
    (server, replies)
}

#[tokio::test]
async fn http_response_stream_server_cancel_withdraws_the_pending_elicitation_and_suppresses_the_reply()
 {
    let (server, replies) = start_ac6b_server(|body| {
        let id = body["id"].clone();
        let frames = vec![
            sse_frame(Some("message"), &elicitation_request().to_string()),
            sse_frame(Some("message"), &cancel_notification().to_string()),
            sse_frame(Some("message"), &call_result(&id, "after-cancel").to_string()),
        ];
        MockResponse::EventStream { frames, keep_open: false }
    })
    .await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &server.url("/mcp"));
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the response-stream elicitation ask opens", || channel.asks().len() == 1).await;
    let result = wait_within("the response-stream cancel call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-cancel"));
    wait_until("the server cancel withdraws the ask", || channel.cancel_count() == 1).await;
    wait_until("the pending server-request latch clears", || {
        activity.pending_server_requests() == 0
    })
    .await;
    let replies = replies.lock().expect("replies").clone();
    assert!(
        replies.iter().all(|reply| reply.get("id") != Some(&json!(900))),
        "no reply for id 900 was POSTed: {replies:?}"
    );
}

#[tokio::test]
async fn http_json_array_call_settle_withdraws_the_pending_elicitation_and_answers_cancel() {
    let (server, replies) = start_ac6b_server(|body| {
        let entries = json!([elicitation_request(), call_result(&body["id"], "after-stale")]);
        MockResponse::Json { status: 200, body: entries.to_string() }
    })
    .await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &server.url("/mcp"));
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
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

#[tokio::test]
async fn reopening_the_stream_retires_the_handshake_window_ask() {
    let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&replies);
    let server = spawn_mock_server(move |request| {
        if request.method == "GET" {
            return MockResponse::EventStream { frames: Vec::new(), keep_open: true };
        }
        let body = request.json().unwrap_or(Value::Null);
        match body.get("method").and_then(Value::as_str) {
            Some("initialize") => {
                let entries = json!([elicitation_request(), initialize_result(&body["id"])]);
                MockResponse::Json { status: 200, body: entries.to_string() }
            }
            Some("tools/list") => {
                MockResponse::Json { status: 200, body: tools_list_result(&body["id"]).to_string() }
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
    let (host, activity) = connect_remote_withdraw(&test, spec).await;
    wait_until("the handshake-window ask opens", || channel.asks().len() == 1).await;
    assert_eq!(
        channel.cancel_count(),
        0,
        "the first start_reader does not sweep the handshake-window ask"
    );
    assert_eq!(
        activity.pending_server_requests(),
        1,
        "the handshake-window handler latch stays claimed"
    );
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    {
        let mut guard = client.lock().await;
        match &mut *guard {
            crate::client::Client::Remote(remote) => remote.open_stream().await,
            _ => panic!("srv is a remote client"),
        }
    }
    wait_until("the retired dispatcher sweeps the handshake-window ask", || {
        channel.cancel_count() == 1
    })
    .await;
    wait_until("the retired handler latch clears", || activity.pending_server_requests() == 0)
        .await;
    let replies = replies.lock().expect("replies").clone();
    assert!(
        replies.iter().all(|reply| reply.get("id") != Some(&json!(900))),
        "no reply for id 900 was POSTed: {replies:?}"
    );
}

#[tokio::test]
async fn a_cancelled_stream_reopen_still_retires_and_sweeps() {
    let gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&gets);
    let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&replies);
    let server = spawn_mock_server(move |request| {
        if request.method == "GET" {
            let first = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            let frames = if first {
                Vec::new()
            } else {
                vec![sse_frame(Some("message"), &elicitation_request().to_string())]
            };
            return MockResponse::EventStream { frames, keep_open: true };
        }
        let body = request.json().unwrap_or(Value::Null);
        match body.get("method").and_then(Value::as_str) {
            Some("initialize") => {
                let entries = json!([elicitation_request(), initialize_result(&body["id"])]);
                MockResponse::Json { status: 200, body: entries.to_string() }
            }
            Some("tools/list") => {
                MockResponse::Json { status: 200, body: tools_list_result(&body["id"]).to_string() }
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
    let channel = RecordingControlChannel::new().with_ask_pending().with_ask_pending();
    let test = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("srv", "user", &server.url("/mcp"));
    let (host, activity) = connect_remote_withdraw(&test, spec).await;
    wait_until("the handshake-window ask opens", || channel.asks().len() == 1).await;
    assert_eq!(channel.cancel_count(), 0, "the handshake-window ask is still pending");
    assert_eq!(
        activity.pending_server_requests(),
        1,
        "the handshake-window handler latch stays claimed"
    );
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    {
        let mut guard = client.lock().await;
        match &mut *guard {
            crate::client::Client::Remote(remote) => {
                let mut re_open = Box::pin(remote.open_stream());
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(
                    re_open.as_mut().poll(&mut cx).is_pending(),
                    "the re-open suspends at its first yield"
                );
                assert!(
                    re_open.as_mut().poll(&mut cx).is_pending(),
                    "the re-open parks on the retired dispatcher's completion"
                );
                drop(re_open);
            }
            _ => panic!("srv is a remote client"),
        }
    }
    assert_eq!(
        channel.cancel_count(),
        0,
        "the aborted dispatcher has not been polled yet, so its sweep is still pending"
    );
    {
        let mut guard = client.lock().await;
        match &mut *guard {
            crate::client::Client::Remote(remote) => remote.open_stream().await,
            _ => panic!("srv is a remote client"),
        }
    }
    wait_until("the second re-open retires the handshake-window ask", || {
        channel.cancel_count() == 1
    })
    .await;
    wait_until("the retired handler latch clears", || activity.pending_server_requests() == 0)
        .await;
    let replies = replies.lock().expect("replies").clone();
    assert!(
        replies.iter().all(|reply| reply.get("id") != Some(&json!(900))),
        "no reply for id 900 was POSTed: {replies:?}"
    );
    wait_until("the new stream opens a second ask", || channel.asks().len() == 2).await;
    assert_eq!(
        channel.cancel_count(),
        1,
        "the old retirement does not sweep the new-generation ask"
    );
    drop(client);
    drop(host);
    wait_until("dropping the client withdraws the new-generation ask", || {
        channel.cancel_count() == 2
    })
    .await;
}

#[tokio::test]
async fn http_response_stream_pre_aborted_hook_discards_the_accept_and_answers_cancel() {
    let (server, replies) = start_ac6b_server(|body| {
        let id = body["id"].clone();
        let frames = vec![
            sse_frame(Some("message"), &elicitation_request().to_string()),
            sse_frame(Some("message"), &call_result(&id, "after-stale").to_string()),
        ];
        MockResponse::EventStream { frames, keep_open: false }
    })
    .await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let base = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let (test, gate) = base.hook_event_gated(
        HookEvent::Elicitation,
        vec![hook_run_elicitation("accept", Some(json!({"name": "Hook"})))],
    );
    let spec = http_spec("srv", "user", &server.url("/mcp"));
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, activity, call) = start_remote_withdraw(&test, spec).await;
    let result = wait_within("the pre-aborted hook response-stream call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    gate.send(()).expect("release the hook gate");
    wait_until("the server receives the cancel reply", || {
        replies.lock().expect("replies").iter().any(|reply| {
            reply.get("id") == Some(&json!(900)) && reply["result"]["action"] == json!("cancel")
        })
    })
    .await;
    wait_until("the pending server-request latch clears", || {
        activity.pending_server_requests() == 0
    })
    .await;
    let hook_runs: Vec<_> = test
        .hook_runs()
        .into_iter()
        .filter(|run| {
            run.event == HookEvent::Elicitation && run.input["mcp_server_name"] == json!("srv")
        })
        .collect();
    assert_eq!(hook_runs.len(), 1, "the Elicitation hook ran once for srv");
    assert!(
        channel.asks().is_empty(),
        "no dialog ask opened because the settle abort discards the hook answer"
    );
    assert_eq!(
        channel.cancel_count(),
        0,
        "the hook branch opens no dialog ask, so no ask canceller fires"
    );
    let replies = replies.lock().expect("replies").clone();
    let reply = replies
        .iter()
        .find(|reply| reply.get("id") == Some(&json!(900)))
        .expect("the pre-aborted hook answers the server");
    assert_eq!(
        reply["result"]["action"],
        json!("cancel"),
        "the pre-aborted hook answer is discarded, not accepted"
    );
    assert!(
        !test.hook_runs().iter().any(|run| run.event == HookEvent::ElicitationResult),
        "the discarded hook answer runs no ElicitationResult hook"
    );
}

#[tokio::test]
async fn hook_pending_at_settle_discards_the_accept_and_answers_cancel() {
    let fixture = HttpGetFixture::start().await;
    let channel = RecordingControlChannel::new().with_ask_pending();
    let base = TestHost::new()
        .recording_control(channel.clone())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let (test, gate) = base.hook_event_gated(
        HookEvent::Elicitation,
        vec![hook_run_elicitation("accept", Some(json!({"name": "Hook"})))],
    );
    let spec = http_spec("srv", "user", &fixture.url);
    // Kept alive for the test; dropping the host closes the connection.
    let (_keep_host, _activity, call) = start_remote_withdraw(&test, spec).await;
    wait_until("the Elicitation hook run for srv", || {
        test.hook_runs().iter().any(|run| {
            run.event == HookEvent::Elicitation && run.input["mcp_server_name"] == json!("srv")
        })
    })
    .await;
    fixture.answer("after-stale").await;
    let result = wait_within("the settled hook call", call)
        .await
        .expect("the call task")
        .expect("the call result");
    assert_eq!(result["content"][0]["text"], json!("after-stale"));
    // The call settled while the hook was gated, so the settle latch fired
    // before the gate releases and the handler discards the hook's answer.
    gate.send(()).expect("release the hook gate");
    wait_until("the server receives the cancel reply", || {
        fixture.replies().iter().any(|reply| {
            reply.get("id") == Some(&json!(900)) && reply["result"]["action"] == json!("cancel")
        })
    })
    .await;
    assert!(channel.asks().is_empty(), "no dialog ask opened while the hook was pending");
    assert_eq!(
        channel.cancel_count(),
        0,
        "the hook branch opens no dialog ask, so no ask canceller fires"
    );
    assert!(
        !test.hook_runs().iter().any(|run| run.event == HookEvent::ElicitationResult),
        "the discarded hook answer runs no ElicitationResult hook"
    );
}
