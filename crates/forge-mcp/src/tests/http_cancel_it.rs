//! Streamable-HTTP `mcp_call` cancel and timeout behaviour across protocol
//! eras. The reference (2.1.280, `_requestWithSchemaViaCodec`) creates a
//! per-request AbortController only in the modern era over a transport with a
//! per-request stream (Streamable HTTP): cancel and timeout abort that POST
//! and post no `notifications/cancelled`. The legacy era posts
//! `notifications/cancelled` and leaves the in-flight POST running until the
//! session closes.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::config::McpHost;
use crate::host::AbortHandle;

use super::it_support::{http_spec, read_http_request, wait_until, wait_within};
use super::{TempDir, TestHost};

/// The r748 probe's bound for the held POST closing after the control reply
/// (the reference closes at +1 ms).
const CALL_CLOSE_BOUND: Duration = Duration::from_millis(1500);
/// Window after the cancel reply in which a notification POST would land, and
/// in which the legacy-era held POST is observed to stay open.
const SETTLE_WINDOW: Duration = Duration::from_millis(300);

#[derive(Clone, Copy)]
enum Era {
    Modern,
    Legacy,
    LegacyModern,
}

/// A streamable-HTTP MCP server in either era: answers the handshake and
/// `tools/list`, answers `echo` with `ok`, and holds `slow`'s response open
/// until the client closes the connection, recording the close.
struct HeldHttpServer {
    url: String,
    posts: Arc<Mutex<Vec<Value>>>,
    closed: watch::Sender<bool>,
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl HeldHttpServer {
    async fn start(era: Era) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind held MCP server");
        let address = listener.local_addr().expect("held MCP server address");
        let posts: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let (closed, _) = watch::channel(false);
        let (shutdown, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn({
            let posts = Arc::clone(&posts);
            let closed = closed.clone();
            async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(serve_held(
                        socket,
                        era,
                        Arc::clone(&posts),
                        closed.clone(),
                        shutdown_rx.clone(),
                    ));
                }
            }
        });
        Self { url: format!("http://{address}/mcp"), posts, closed, shutdown, task }
    }

    fn methods(&self) -> Vec<String> {
        self.posts
            .lock()
            .expect("posts")
            .iter()
            .filter_map(|body| body["method"].as_str().map(str::to_owned))
            .collect()
    }

    fn posted(&self, method: &str) -> Option<Value> {
        self.posts
            .lock()
            .expect("posts")
            .iter()
            .find(|body| body["method"] == json!(method))
            .cloned()
    }

    async fn wait_posted(&self, method: &str) -> Value {
        wait_until("a recorded server method", || self.posted(method).is_some()).await;
        self.posted(method).expect("the recorded method")
    }

    async fn wait_closed(&self, within: Duration) -> bool {
        let mut receiver = self.closed.subscribe();
        if *receiver.borrow() {
            return true;
        }
        tokio::time::timeout(within, receiver.wait_for(|closed| *closed)).await.is_ok()
    }
}

impl Drop for HeldHttpServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
    }
}

fn tools() -> Value {
    json!([
        {"name": "slow", "description": "Slow tool", "inputSchema": {"type": "object", "properties": {}}},
        {"name": "echo", "description": "Echo tool", "inputSchema": {"type": "object", "properties": {}}},
    ])
}

async fn serve_held(
    socket: TcpStream,
    era: Era,
    posts: Arc<Mutex<Vec<Value>>>,
    closed: watch::Sender<bool>,
    mut shutdown: watch::Receiver<bool>,
) {
    let Some((mut socket, request)) = read_http_request(socket).await else {
        return;
    };
    if request.method == "GET" {
        // The modern client opens no GET stream; the legacy stream GET is
        // answered 404 while the response router still comes up after
        // connect (the r748 probe's fixture does the same).
        write_status(&mut socket, 404, "Not Found").await;
        return;
    }
    let body = request.json().unwrap_or(Value::Null);
    posts.lock().expect("posts").push(body.clone());
    let method = body.get("method").and_then(Value::as_str).unwrap_or_default();
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let name = body["params"]["name"].as_str().unwrap_or_default();
    let result = match (era, method) {
        (Era::Modern, "server/discover") => Some(json!({
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}},
            "ttlMs": 0,
            "cacheScope": "private",
            "resultType": "complete",
        })),
        (Era::Modern, "tools/list") => Some(json!({
            "resultType": "complete",
            "ttlMs": 0,
            "cacheScope": "private",
            "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "probe", "version": "1"}},
            "tools": tools(),
        })),
        (Era::Legacy, "initialize") => Some(json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "probe", "version": "1"},
        })),
        (Era::Legacy, "tools/list") => Some(json!({"tools": tools()})),
        (Era::LegacyModern, "initialize") => Some(json!({
            "protocolVersion": "2026-07-28",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "probe", "version": "1"},
        })),
        (Era::LegacyModern, "tools/list") => Some(json!({
            "resultType": "complete",
            "ttlMs": 0,
            "cacheScope": "private",
            "tools": tools(),
        })),
        (Era::Modern, "tools/call") if name == "echo" => Some(json!({
            "resultType": "complete",
            "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "probe", "version": "1"}},
            "content": [{"type": "text", "text": "ok"}],
        })),
        (Era::Legacy, "tools/call") if name == "echo" => {
            Some(json!({"content": [{"type": "text", "text": "ok"}]}))
        }
        (_, "tools/call") => {
            // Hold the response open until the client closes the connection
            // (or the fixture shuts down), then record the close.
            let mut buffer = [0_u8; 64];
            tokio::select! {
                () = async {
                    loop {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                } => {
                    let _ = closed.send_replace(true);
                }
                () = async {
                    while !*shutdown.borrow() {
                        if shutdown.changed().await.is_err() {
                            break;
                        }
                    }
                } => {}
            }
            return;
        }
        _ => None,
    };
    match result {
        Some(result) => {
            let body = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
            write_json(&mut socket, &body).await;
        }
        None => write_status(&mut socket, 202, "Accepted").await,
    }
}

async fn write_status(socket: &mut TcpStream, status: u16, text: &str) {
    let head =
        format!("HTTP/1.1 {status} {text}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.shutdown().await;
}

async fn write_json(socket: &mut TcpStream, body: &str) {
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(body.as_bytes()).await;
    let _ = socket.shutdown().await;
}

async fn connect_http(era: Era, server: &HeldHttpServer, timeout_ms: Option<f64>) -> McpHost {
    let test = match era {
        Era::Modern => TestHost::new(),
        Era::Legacy | Era::LegacyModern => {
            TestHost::new().env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        }
    };
    let mut spec = http_spec("probe", "user", &server.url);
    spec.timeout = timeout_ms;
    let host =
        Box::pin(wait_within("http connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("probe"), Some("connected"));
    host
}

#[tokio::test]
async fn modern_streamable_http_cancel_aborts_the_post_and_posts_no_cancelled_notification() {
    let server = HeldHttpServer::start(Era::Modern).await;
    let host = connect_http(Era::Modern, &server, None).await;
    let (setter, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let arguments = json!({});
    let call = host.control_call("probe", "slow", &arguments, abort, deadline);
    let cancel = async {
        server.wait_posted("tools/call").await;
        setter.cancel();
    };
    let (result, ()) =
        Box::pin(wait_within("cancelled modern call", async { tokio::join!(call, cancel) })).await;
    let error = result.expect_err("the in-flight call is cancelled");
    assert_eq!(error.message(), "mcp_call cancelled by client: probe");
    assert!(
        server.wait_closed(CALL_CLOSE_BOUND).await,
        "the modern-era cancel aborts the held tools/call POST"
    );
    tokio::time::sleep(SETTLE_WINDOW).await;
    assert_eq!(server.methods(), vec!["server/discover", "tools/list", "tools/call"]);
}

#[tokio::test]
async fn modern_streamable_http_timeout_aborts_the_post_and_posts_no_cancelled_notification() {
    let server = HeldHttpServer::start(Era::Modern).await;
    let host = connect_http(Era::Modern, &server, Some(1000.0)).await;
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let result = Box::pin(wait_within(
        "timed-out modern call",
        host.control_call("probe", "slow", &json!({}), abort, deadline),
    ))
    .await;
    let error = result.expect_err("the held call times out");
    assert_eq!(error.message(), "MCP server \"probe\" tool \"slow\" timed out after 1s");
    assert!(
        server.wait_closed(CALL_CLOSE_BOUND).await,
        "the modern-era timeout aborts the held tools/call POST"
    );
    tokio::time::sleep(SETTLE_WINDOW).await;
    assert_eq!(server.methods(), vec!["server/discover", "tools/list", "tools/call"]);
}

#[tokio::test]
async fn staged_modern_http_cancel_aborts_the_post_and_posts_no_cancelled_notification() {
    let temp = TempDir::new("mcp-staged-modern-cancel");
    let server = HeldHttpServer::start(Era::Modern).await;
    let test = TestHost::new().temp_root(temp.path());
    let spec = http_spec("probe", "user", &server.url);
    let host = Box::pin(wait_within(
        "staged modern connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("probe"), Some("connected"));
    let (setter, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let request = json!({});
    let call = host.control_call_staged(&request, "probe", "slow", abort, deadline);
    let cancel = async {
        server.wait_posted("tools/call").await;
        setter.cancel();
    };
    let (outcome, ()) =
        Box::pin(wait_within("cancelled staged modern call", async { tokio::join!(call, cancel) }))
            .await;
    let outcome = outcome.expect("staged outcome");
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "tool_error", "detail": "cancelled by client"})
    );
    assert!(outcome.tool.is_none());
    assert!(
        server.wait_closed(CALL_CLOSE_BOUND).await,
        "the staged modern cancel aborts the held tools/call POST"
    );
    tokio::time::sleep(SETTLE_WINDOW).await;
    assert_eq!(server.methods(), vec!["server/discover", "tools/list", "tools/call"]);
}

#[tokio::test]
async fn modern_streamable_http_answer_settles_without_a_cancelled_notification() {
    let server = HeldHttpServer::start(Era::Modern).await;
    let host = connect_http(Era::Modern, &server, None).await;
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let result = Box::pin(wait_within(
        "answered modern call",
        host.control_call("probe", "echo", &json!({}), abort, deadline),
    ))
    .await
    .expect("the echo call answers");
    assert_eq!(result["content"][0]["text"], json!("ok"));
    assert_eq!(server.methods(), vec!["server/discover", "tools/list", "tools/call"]);
}

#[tokio::test]
async fn legacy_streamable_http_answer_settles_without_a_cancelled_notification() {
    let server = HeldHttpServer::start(Era::Legacy).await;
    let host = connect_http(Era::Legacy, &server, None).await;
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let result = Box::pin(wait_within(
        "answered legacy call",
        host.control_call("probe", "echo", &json!({}), abort, deadline),
    ))
    .await
    .expect("the echo call answers");
    assert_eq!(result["content"][0]["text"], json!("ok"));
    assert_eq!(
        server.methods(),
        vec!["initialize", "notifications/initialized", "tools/list", "tools/call"]
    );
}

impl HeldHttpServer {
    fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }
}

#[tokio::test]
async fn legacy_streamable_http_cancel_posts_the_notification_and_keeps_the_post_open() {
    let server = HeldHttpServer::start(Era::Legacy).await;
    let host = connect_http(Era::Legacy, &server, None).await;
    let (setter, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let arguments = json!({});
    let call = host.control_call("probe", "slow", &arguments, abort, deadline);
    let cancel = async {
        server.wait_posted("tools/call").await;
        setter.cancel();
    };
    let (result, ()) =
        Box::pin(wait_within("cancelled legacy call", async { tokio::join!(call, cancel) })).await;
    let error = result.expect_err("the in-flight call is cancelled");
    assert_eq!(error.message(), "mcp_call cancelled by client: probe");
    let cancelled = server.wait_posted("notifications/cancelled").await;
    let call_id = server.posted("tools/call").expect("tools/call body")["id"].clone();
    assert_eq!(cancelled["params"]["requestId"], call_id);
    assert_eq!(cancelled["params"]["reason"], json!("AbortError: remote-cancel"));
    assert_eq!(
        server.methods(),
        vec![
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call",
            "notifications/cancelled"
        ]
    );
    tokio::time::sleep(SETTLE_WINDOW).await;
    assert!(!server.is_closed(), "the legacy-era cancel leaves the held tools/call POST open");
    drop(host);
    assert!(
        server.wait_closed(CALL_CLOSE_BOUND).await,
        "the held POST closes when the client is dropped"
    );
}

#[tokio::test]
async fn legacy_streamable_http_timeout_posts_the_notification_and_keeps_the_post_open() {
    let server = HeldHttpServer::start(Era::Legacy).await;
    let host = connect_http(Era::Legacy, &server, Some(1000.0)).await;
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let result = Box::pin(wait_within(
        "timed-out legacy call",
        host.control_call("probe", "slow", &json!({}), abort, deadline),
    ))
    .await;
    let error = result.expect_err("the held call times out");
    assert_eq!(error.message(), "MCP server \"probe\" tool \"slow\" timed out after 1s");
    let cancelled = server.wait_posted("notifications/cancelled").await;
    let call_id = server.posted("tools/call").expect("tools/call body")["id"].clone();
    assert_eq!(cancelled["params"]["requestId"], call_id);
    assert_eq!(cancelled["params"]["reason"], json!("SdkError: Request timed out"));
    tokio::time::sleep(SETTLE_WINDOW).await;
    assert!(!server.is_closed(), "the legacy-era timeout leaves the held tools/call POST open");
    drop(host);
    assert!(
        server.wait_closed(CALL_CLOSE_BOUND).await,
        "the held POST closes when the client is dropped"
    );
}

#[tokio::test]
async fn staged_legacy_http_cancel_posts_the_notification_and_keeps_the_post_open() {
    let temp = TempDir::new("mcp-staged-legacy-cancel");
    let server = HeldHttpServer::start(Era::Legacy).await;
    let test = TestHost::new().temp_root(temp.path()).env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let spec = http_spec("probe", "user", &server.url);
    let host = Box::pin(wait_within(
        "staged legacy connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("probe"), Some("connected"));
    let (setter, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let request = json!({});
    let call = host.control_call_staged(&request, "probe", "slow", abort, deadline);
    let cancel = async {
        server.wait_posted("tools/call").await;
        setter.cancel();
    };
    let (outcome, ()) =
        Box::pin(wait_within("cancelled staged legacy call", async { tokio::join!(call, cancel) }))
            .await;
    let outcome = outcome.expect("staged outcome");
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "tool_error", "detail": "cancelled by client"})
    );
    assert!(outcome.tool.is_none());
    let cancelled = server.wait_posted("notifications/cancelled").await;
    let call_id = server.posted("tools/call").expect("tools/call body")["id"].clone();
    assert_eq!(cancelled["params"]["requestId"], call_id);
    assert_eq!(cancelled["params"]["reason"], json!("AbortError: remote-cancel"));
    tokio::time::sleep(SETTLE_WINDOW).await;
    assert!(!server.is_closed(), "the staged legacy cancel leaves the held tools/call POST open");
    drop(host);
    assert!(
        server.wait_closed(CALL_CLOSE_BOUND).await,
        "the held POST closes when the client is dropped"
    );
}

#[tokio::test]
async fn staged_legacy_http_answer_returns_the_tool_result() {
    let temp = TempDir::new("mcp-staged-legacy-answer");
    let server = HeldHttpServer::start(Era::Legacy).await;
    let test = TestHost::new()
        .temp_root(temp.path())
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        .control_content(Some(json!([{"type": "text", "text": "mapped content"}])));
    let spec = http_spec("probe", "user", &server.url);
    let host = Box::pin(wait_within(
        "staged legacy connect",
        McpHost::connect(test.host(), vec![spec], "ua"),
    ))
    .await;
    assert_eq!(host.status_of("probe"), Some("connected"));
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let outcome = Box::pin(wait_within(
        "answered staged legacy call",
        host.control_call_staged(&json!({}), "probe", "echo", abort, deadline),
    ))
    .await
    .expect("staged outcome");
    assert_eq!(outcome.staging, json!({"ok": true, "outputs": [], "inputs_used": []}));
    let tool = outcome.tool.expect("mapped tool result");
    assert_eq!(tool["content"], json!([{"type": "text", "text": "mapped content"}]));
    assert_eq!(
        server.methods(),
        vec!["initialize", "notifications/initialized", "tools/list", "tools/call"]
    );
}

#[tokio::test]
async fn modern_protocol_http_with_a_router_aborts_the_post_and_posts_no_cancelled_notification() {
    let server = HeldHttpServer::start(Era::LegacyModern).await;
    let host = connect_http(Era::LegacyModern, &server, None).await;
    let (setter, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let arguments = json!({});
    let call = host.control_call("probe", "slow", &arguments, abort, deadline);
    let cancel = async {
        server.wait_posted("tools/call").await;
        setter.cancel();
    };
    let (result, ()) = Box::pin(wait_within("cancelled router-backed modern call", async {
        tokio::join!(call, cancel)
    }))
    .await;
    let error = result.expect_err("the in-flight call is cancelled");
    assert_eq!(error.message(), "mcp_call cancelled by client: probe");
    assert!(
        server.wait_closed(CALL_CLOSE_BOUND).await,
        "the router-backed modern cancel aborts the held tools/call POST"
    );
    tokio::time::sleep(SETTLE_WINDOW).await;
    assert_eq!(
        server.methods(),
        vec!["initialize", "notifications/initialized", "tools/list", "tools/call"]
    );
}
