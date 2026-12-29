//! Unit tests for `Connection::dial`'s upgrade failures against a local TCP
//! double: a non-101 status, a wrong accept token and an unoffered
//! subprotocol.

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
