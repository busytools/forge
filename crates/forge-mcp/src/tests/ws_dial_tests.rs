//! Unit tests for `Connection::dial`'s upgrade failures against a local TCP
//! double: a non-101 status, a wrong accept token, an unoffered subprotocol,
//! invalid upgrade headers and the extra CA roots a `wss://` dial trusts.

use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::websocket::{Connection, DialError};

async fn dial_against(
    response: impl FnOnce(&str) -> String + Send + 'static,
) -> Result<Connection, DialError> {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp double");
    let address = listener.local_addr().expect("tcp double address");
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept dial");
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let read = socket.read(&mut chunk).await.expect("read dial request");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&request).into_owned();
        let response = response(&request);
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
    });
    let result = Connection::dial(&format!("ws://{address}/mcp"), &[]).await;
    let _ = task.await;
    result
}

#[tokio::test]
async fn dial_reports_a_non_101_upgrade_status() {
    let result = dial_against(|_| {
        "HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned()
    })
    .await;
    let error = result.err();
    assert_eq!(error, Some(DialError::Upgrade(403)));
}

#[tokio::test]
async fn dial_rejects_a_wrong_accept_token() {
    let result = dial_against(|_| {
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: wrong-token\r\n\r\n"
            .to_owned()
    })
    .await;
    let error = result.err();
    assert_eq!(error, Some(DialError::Connect));
}

#[tokio::test]
async fn dial_rejects_an_unoffered_subprotocol() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp double");
    let address = listener.local_addr().expect("tcp double address");
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept dial");
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let read = socket.read(&mut chunk).await.expect("read dial request");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&request);
        let key = request
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("sec-websocket-key")
                    .then(|| value.trim().to_owned())
            })
            .expect("the dial sends a websocket key");
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\nSec-WebSocket-Protocol: nope\r\n\r\n",
            accept_for(&key)
        );
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
    });
    let extra = vec![("Sec-WebSocket-Protocol".to_owned(), "mcp".to_owned())];
    let result = Connection::dial(&format!("ws://{address}/mcp"), &extra).await;
    let _ = task.await;
    let error = result.err();
    assert_eq!(error, Some(DialError::ProtocolMismatch));
}

fn accept_for(key: &str) -> String {
    use sha1::Digest as _;
    let mut hasher = sha1::Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    crate::support::base64_encode(&hasher.finalize())
}

async fn dial_capturing_request(
    path: &str,
    extra: &[(String, String)],
) -> (Result<Connection, DialError>, Option<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp double");
    let address = listener.local_addr().expect("tcp double address");
    let server = tokio::spawn(async move {
        let (mut socket, _) =
            tokio::time::timeout(std::time::Duration::from_millis(250), listener.accept())
                .await
                .ok()?
                .ok()?;
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let Ok(Ok(read)) = tokio::time::timeout(
                std::time::Duration::from_millis(250),
                socket.read(&mut chunk),
            )
            .await
            else {
                break;
            };
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&request).into_owned();
        if let Some(key) = request.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim().eq_ignore_ascii_case("sec-websocket-key").then(|| value.trim().to_owned())
        }) {
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept_for(&key)
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
        let _ = socket.shutdown().await;
        Some(request)
    });
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        Connection::dial(&format!("ws://{address}{path}"), extra),
    )
    .await
    .expect("the dial settles");
    let captured = server.await.expect("server task");
    (result, captured)
}

#[tokio::test]
async fn dial_refuses_header_names_or_values_that_could_inject_lines() {
    let cases = [
        ("X-Inject\r\nEvil: 1".to_owned(), "ok".to_owned()),
        ("X-Ok".to_owned(), "ok\r\nEvil: 1".to_owned()),
        ("Host".to_owned(), "example.test\r\nEvil: 1".to_owned()),
        ("Host".to_owned(), "example.test bad".to_owned()),
        ("Bad Name".to_owned(), "ok".to_owned()),
        ("X-Ok".to_owned(), "bad\0value".to_owned()),
    ];
    for (name, value) in cases {
        let (result, captured) = dial_capturing_request("/mcp", &[(name, value)]).await;
        assert_eq!(result.err(), Some(DialError::Connect));
        assert!(
            captured.as_deref().is_none_or(|request| !request.contains("Evil:")),
            "no injected header reaches the wire: {captured:?}"
        );
    }
}

#[tokio::test]
async fn dial_accepts_a_tab_in_a_header_value() {
    let extra = vec![("X-Note".to_owned(), "a\tb".to_owned())];
    let (result, captured) = dial_capturing_request("/mcp", &extra).await;
    if let Err(error) = result {
        panic!("a tab is valid in an HTTP header value: {error:?}");
    }
    let request = captured.expect("the dial sends a request");
    assert!(request.contains("\r\nX-Note: a\tb\r\n"), "the tab reaches the wire: {request:?}");
}

#[tokio::test]
async fn dial_refuses_a_url_path_carrying_control_characters() {
    let (result, captured) = dial_capturing_request("/mcp\r\nEvil: 1", &[]).await;
    assert_eq!(result.err(), Some(DialError::Connect));
    assert!(captured.is_none(), "a refused url path sends no request: {captured:?}");
}

#[tokio::test]
async fn dial_sends_an_ordinary_path_and_query() {
    let (result, captured) = dial_capturing_request("/mcp?session=1", &[]).await;
    if let Err(error) = result {
        panic!("an ordinary path and query completes the upgrade: {error:?}");
    }
    let request = captured.expect("the dial sends a request");
    assert!(
        request.starts_with("GET /mcp?session=1 HTTP/1.1\r\n"),
        "the query reaches the request line: {request:?}"
    );
}

#[tokio::test]
async fn dial_keeps_a_valid_host_override_and_ordinary_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp double");
    let address = listener.local_addr().expect("tcp double address");
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept dial");
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let read = socket.read(&mut chunk).await.expect("read dial request");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&request).into_owned();
        let key = request
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("sec-websocket-key")
                    .then(|| value.trim().to_owned())
            })
            .expect("the dial sends a websocket key");
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            accept_for(&key)
        );
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
        request
    });
    let extra = vec![
        ("Host".to_owned(), "custom.example.test".to_owned()),
        ("X-Ok".to_owned(), "value".to_owned()),
    ];
    let result = Connection::dial(&format!("ws://{address}/mcp"), &extra).await;
    let request = server.await.expect("server task");
    if let Err(error) = result {
        panic!("a valid header set completes the upgrade: {error:?}");
    }
    assert!(request.contains("\r\nHost: custom.example.test\r\n"));
    assert!(request.contains("\r\nX-Ok: value\r\n"));
}

fn fixture_der(name: &str) -> Vec<u8> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/fixtures").join(name);
    let pem = std::fs::read_to_string(path).expect("read the TLS fixture");
    let encoded: String = pem.lines().filter(|line| !line.starts_with("-----")).collect();
    crate::support::base64_decode(&encoded).expect("decode the fixture PEM")
}

async fn spawn_tls_ws_server() -> (String, tokio::task::JoinHandle<()>) {
    let certs = vec![rustls::pki_types::CertificateDer::from(fixture_der("server.pem"))];
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
        fixture_der("server-key.pem"),
    ));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("the protocol versions")
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .expect("the server config");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tls double");
    let address = listener.local_addr().expect("tls double address");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let task = tokio::spawn(async move {
        let Ok((socket, _)) = listener.accept().await else { return };
        let Ok(mut stream) = acceptor.accept(socket).await else { return };
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let Ok(read) = stream.read(&mut chunk).await else { return };
            if read == 0 {
                return;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&request).into_owned();
        let Some(key) = request.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim().eq_ignore_ascii_case("sec-websocket-key").then(|| value.trim().to_owned())
        }) else {
            return;
        };
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            accept_for(&key)
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
    });
    (format!("wss://{address}/mcp"), task)
}

#[tokio::test]
async fn dial_with_extra_ca_certs_trusts_the_extra_root_for_wss() {
    let root = fixture_der("extra-root.pem");
    let (url, server) = spawn_tls_ws_server().await;
    let result = Connection::dial_with_extra_ca_certs(&url, &[], &[root]).await;
    if let Err(error) = result {
        panic!("the extra root is trusted for a wss dial: {error:?}");
    }
    server.await.expect("tls server task");

    let (url, server) = spawn_tls_ws_server().await;
    let result = Connection::dial(&url, &[]).await;
    assert_eq!(
        result.err(),
        Some(DialError::Tls),
        "without the extra root the private chain is rejected"
    );
    let _ = server.await;
}

#[tokio::test]
async fn dial_ws_passes_the_host_extra_ca_certs_to_the_wss_dial() {
    use std::collections::BTreeMap;

    use crate::call::ConnectionActivity;

    use super::TestHost;

    let test = TestHost::new().extra_ca_cert(fixture_der("extra-root.pem"));
    let host = test.host();
    let (url, server) = spawn_tls_ws_server().await;
    let activity = Arc::new(ConnectionActivity::default());
    let generation =
        crate::transport::dial_ws(&host, &url, &BTreeMap::new(), "ua", "wsrv", activity, None)
            .await;
    if let Err(error) = generation {
        panic!("dial_ws trusts the host's extra CA certs: {error}");
    }
    server.await.expect("tls server task");
}
