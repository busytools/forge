//! Shared helpers for the integration test slices: stdio server specs, the
//! bounded waits, and a raw in-process HTTP mock server the remote transport
//! tests drive.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::call::ConnectionActivity;
use crate::config::McpHost;
use crate::elicitation::{ElicitationContext, install_elicitation_context};
use crate::host::{Host, LiveSession, LiveSessionCell};
use crate::transport::{ServerSpec, Transport};

use super::{TestHost, python_server_command};

/// A stdio `ServerSpec` running a python3 `script` with `env`.
pub fn stdio_spec(
    name: &str,
    source: &'static str,
    script: &Path,
    env: &[(&str, &str)],
) -> ServerSpec {
    let (command, args) = python_server_command(script);
    ServerSpec {
        name: name.to_owned(),
        source,
        transport: Transport::Stdio {
            command,
            args,
            env: env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect(),
        },
        config: None,
        raw_config: None,
        display_name: None,
        icon_url: None,
        config_type: None,
        timeout: None,
        always_load: false,
    }
}

/// A streamable-HTTP `ServerSpec` pointing at `url`.
pub fn http_spec(name: &str, source: &'static str, url: &str) -> ServerSpec {
    ServerSpec {
        name: name.to_owned(),
        source,
        transport: Transport::Http {
            url: url.to_owned(),
            headers: BTreeMap::new(),
            headers_helper: None,
        },
        config: Some(crate::support::DeepJson::new(
            serde_json::json!({"type": "http", "url": url}),
        )),
        raw_config: None,
        display_name: None,
        icon_url: None,
        config_type: Some("http".to_owned()),
        timeout: None,
        always_load: false,
    }
}

/// A legacy HTTP+SSE `ServerSpec` pointing at `url`.
pub fn sse_spec(name: &str, source: &'static str, url: &str) -> ServerSpec {
    ServerSpec {
        name: name.to_owned(),
        source,
        transport: Transport::Sse {
            url: url.to_owned(),
            headers: BTreeMap::new(),
            headers_helper: None,
        },
        config: Some(crate::support::DeepJson::new(serde_json::json!({"type": "sse", "url": url}))),
        raw_config: None,
        display_name: None,
        icon_url: None,
        config_type: Some("sse".to_owned()),
        timeout: None,
        always_load: false,
    }
}

/// A WebSocket `ServerSpec` pointing at `url`.
pub fn ws_spec(name: &str, source: &'static str, url: &str) -> ServerSpec {
    ServerSpec {
        name: name.to_owned(),
        source,
        transport: Transport::Ws { url: url.to_owned(), headers: BTreeMap::new() },
        config: Some(crate::support::DeepJson::new(serde_json::json!({"type": "ws", "url": url}))),
        raw_config: None,
        display_name: None,
        icon_url: None,
        config_type: Some("ws".to_owned()),
        timeout: None,
        always_load: false,
    }
}

/// Installs the withdrawal tests' elicitation context on `test`'s host and
/// returns the seam host it speaks through.
pub(super) fn install_withdraw_context(test: &TestHost) -> Host {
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

/// Connects `spec` as server `srv` over the withdrawal context without
/// spawning a call, returning the host and its connection activity.
pub(super) async fn connect_remote_withdraw(
    test: &TestHost,
    spec: ServerSpec,
) -> (Arc<McpHost>, Arc<ConnectionActivity>) {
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
    (host, activity)
}

/// Connects `spec` as server `srv` over the withdrawal context, spawns its
/// `echo` call, and returns the host, its connection activity and the call
/// task.
pub(super) async fn start_remote_withdraw(
    test: &TestHost,
    spec: ServerSpec,
) -> (Arc<McpHost>, Arc<ConnectionActivity>, tokio::task::JoinHandle<Result<Value, String>>) {
    let (host, activity) = connect_remote_withdraw(test, spec).await;
    let call_host = Arc::clone(&host);
    let call =
        tokio::spawn(async move { call_host.call("srv", "echo", &json!({}), "toolu-1").await });
    (host, activity, call)
}

/// Awaits `future`, failing with a named panic when it exceeds ten seconds.
pub async fn wait_within<F: std::future::Future>(what: &str, future: F) -> F::Output {
    match tokio::time::timeout(Duration::from_secs(10), future).await {
        Ok(value) => value,
        Err(error) => panic!("{what} did not settle within 10s: {error}"),
    }
}

/// Polls `condition` until it holds, failing after five seconds.
pub async fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// One parsed HTTP request read from a test socket.
#[derive(Clone)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpRequest {
    /// The first header named `name`, case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The body parsed as a JSON value.
    pub fn json(&self) -> Option<Value> {
        serde_json::from_str(&self.body).ok()
    }
}

/// One mock HTTP response the test server can write back.
pub enum MockResponse {
    /// An HTTP status answered with `body` as `application/json`.
    Json { status: u16, body: String },
    /// A status code with an empty body.
    Status(u16),
    /// An HTTP 200 `text/event-stream` body carrying `frames`; `keep_open`
    /// holds the socket open until the server shuts down.
    EventStream { frames: Vec<String>, keep_open: bool },
}

/// An in-process HTTP mock server on an ephemeral loopback port. The handler
/// runs per connection; the server shuts down when dropped.
pub struct MockServer {
    pub address: SocketAddr,
    shutdown: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    /// The URL for `path` on this server.
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.address, path)
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
    }
}

/// Starts a mock HTTP server answering every connection with `handler`.
pub async fn spawn_mock_server(
    handler: impl Fn(HttpRequest) -> MockResponse + Send + Sync + 'static,
) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock server");
    let address = listener.local_addr().expect("mock server address");
    let (shutdown, shutdown_rx) = tokio::sync::watch::channel(false);
    let handler = std::sync::Arc::new(handler);
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let handler = std::sync::Arc::clone(&handler);
            let mut shutdown_watch = shutdown_rx.clone();
            tokio::spawn(async move {
                let Some((mut socket, request)) = read_http_request(socket).await else {
                    return;
                };
                let response = handler(request);
                write_mock_response(&mut socket, response, &mut shutdown_watch).await;
            });
        }
    });
    MockServer { address, shutdown, task }
}

/// Reads one HTTP request off `socket`, returning the socket and request.
pub async fn read_http_request(mut socket: TcpStream) -> Option<(TcpStream, HttpRequest)> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let head_end = loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut request_line = lines.next()?.split_whitespace();
    let method = request_line.next()?.to_owned();
    let path = request_line.next()?.to_owned();
    let mut headers = Vec::new();
    let mut content_length = 0_usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_owned();
        let value = value.trim().to_owned();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse().unwrap_or(0);
        }
        headers.push((name, value));
    }
    while buffer.len() < head_end + content_length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body = String::from_utf8_lossy(&buffer[head_end..]).into_owned();
    Some((socket, HttpRequest { method, path, headers, body }))
}

async fn write_mock_response(
    socket: &mut TcpStream,
    response: MockResponse,
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
) {
    match response {
        MockResponse::Json { status, body } => {
            let head = format!(
                "HTTP/1.1 {status} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                status_text(status),
                body.len(),
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(body.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
        MockResponse::Status(status) => {
            let head = format!(
                "HTTP/1.1 {status} {}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                status_text(status),
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
        MockResponse::EventStream { frames, keep_open } => {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";
            let _ = socket.write_all(head.as_bytes()).await;
            for frame in frames {
                let _ = socket.write_all(frame.as_bytes()).await;
            }
            let _ = socket.flush().await;
            if keep_open {
                while !*shutdown.borrow() {
                    if shutdown.changed().await.is_err() {
                        break;
                    }
                }
            }
            let _ = socket.shutdown().await;
        }
    }
}

/// Writes one HTTP response and closes the connection.
pub(super) async fn write_http_response(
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

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

/// The RFC 6455 `Sec-WebSocket-Accept` token for a client's `key`.
pub(crate) fn ws_accept(key: &str) -> String {
    use sha1::Digest as _;
    let mut hasher = sha1::Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    crate::support::base64_encode(&hasher.finalize())
}

/// Encodes one unmasked server-to-client RFC 6455 frame.
pub(crate) fn encode_server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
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

/// Reads one RFC 6455 frame from a client socket, returning its opcode, FIN
/// flag, payload and the bytes consumed from `buffer`.
pub(crate) async fn read_client_frame(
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
pub(crate) async fn accept_ws_connection(socket: &mut TcpStream) -> Option<Vec<u8>> {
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
