//! A minimal WebSocket client the ws transport uses: the HTTP/1.1
//! upgrade handshake, masked client frames and the server frame decoder.
//! Each caller layers its own protocol on top; the Monitor tool's `ws`
//! source will share it once the claude-headless port adopts the crate.
//! Unlike a general client this follows no redirects and honours no proxy.

use std::fmt::Write as _;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::support::base64_encode;

/// A byte stream the client reads and writes: plain TCP or TLS.
pub(crate) trait Stream:
    tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send
{
}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Stream for T {}

/// The index of the upgrade response's header terminator.
pub(crate) fn header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

/// The largest WebSocket payload or reassembled message the MCP reader
/// accepts, matching the sibling transports' 16 MiB buffer cap and the
/// reference ws client's payload bound. The shared parser takes its cap per
/// caller, leaving the shared `Connection` reader to its own finite ceiling
/// below.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// The largest frame the shared `Connection` reader (the path a host's ws
/// source will take) accepts: above the measured 17.8 MB Monitor frame and
/// finite so a declared multi-gigabyte frame is refused rather than buffered.
/// The MCP reader passes its own `MAX_MESSAGE_BYTES` through `split`.
const CONNECTION_MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// The maximum frame header: a 2-byte prefix, an 8-byte length and a 4-byte
/// mask.
const MAX_FRAME_HEADER: usize = 14;

/// One parsed WebSocket frame from the front of a read buffer.
enum ParsedFrame {
    Complete(u8, bool, Vec<u8>, usize),
    Incomplete,
    TooLarge,
}

/// Parses one frame from the front of `buffer` without trusting its lengths:
/// a declared payload over the caller's `max_bytes` or any offset overflow is
/// `TooLarge`, a frame that is still arriving is `Incomplete`.
fn parse_frame(buffer: &[u8], max_bytes: usize) -> ParsedFrame {
    if buffer.len() < 2 {
        return ParsedFrame::Incomplete;
    }
    let fin = buffer[0] & 0x80 != 0;
    let opcode = buffer[0] & 0x0f;
    let masked = buffer[1] & 0x80 != 0;
    let mut length = usize::from(buffer[1] & 0x7f);
    let mut offset: usize = 2;
    if length == 126 {
        if buffer.len() < 4 {
            return ParsedFrame::Incomplete;
        }
        length = usize::from(u16::from_be_bytes([buffer[2], buffer[3]]));
        offset = 4;
    } else if length == 127 {
        if buffer.len() < 10 {
            return ParsedFrame::Incomplete;
        }
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&buffer[2..10]);
        let Ok(declared) = usize::try_from(u64::from_be_bytes(bytes)) else {
            return ParsedFrame::TooLarge;
        };
        length = declared;
        offset = 10;
    }
    if length > max_bytes {
        return ParsedFrame::TooLarge;
    }
    let mask = if masked {
        let Some(mask_end) = offset.checked_add(4) else {
            return ParsedFrame::TooLarge;
        };
        if buffer.len() < mask_end {
            return ParsedFrame::Incomplete;
        }
        let mask = buffer[offset..mask_end].to_vec();
        offset = mask_end;
        Some(mask)
    } else {
        None
    };
    let Some(end) = offset.checked_add(length) else {
        return ParsedFrame::TooLarge;
    };
    if buffer.len() < end {
        return ParsedFrame::Incomplete;
    }
    let mut payload = buffer[offset..end].to_vec();
    if let Some(mask) = mask {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
    }
    ParsedFrame::Complete(opcode, fin, payload, end)
}

/// One WebSocket frame from `buffer`: `(opcode, fin, payload, consumed)` when
/// a whole frame is present.
#[cfg(test)]
pub(crate) fn frame(buffer: &[u8]) -> Option<(u8, bool, Vec<u8>, usize)> {
    match parse_frame(buffer, usize::MAX) {
        ParsedFrame::Complete(opcode, fin, payload, consumed) => {
            Some((opcode, fin, payload, consumed))
        }
        ParsedFrame::Incomplete | ParsedFrame::TooLarge => None,
    }
}

/// `ws://host[:port]/path[?query]` or `wss://...` split for a raw dial.
/// Returns `(tls, host, port, path_and_query)`; a host or path carrying a
/// control character or a space is rejected.
pub(crate) fn endpoint(url: &str) -> Result<(bool, String, u16, String), ()> {
    let (tls, rest) = match url.split_once("://") {
        Some(("ws", rest)) => (false, rest),
        Some(("wss", rest)) => (true, rest),
        _ => return Err(()),
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/".to_owned()),
    };
    if authority.is_empty() {
        return Err(());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            (host.to_owned(), port.parse::<u16>().map_err(|_| ())?)
        }
        _ => (authority.to_owned(), if tls { 443 } else { 80 }),
    };
    if has_control_or_space(&host) || has_control_or_space(&path) {
        return Err(());
    }
    Ok((tls, host, port, path))
}

/// Whether `text` carries a control character or a space, which could alter
/// a request line or host header if interpolated into one.
fn has_control_or_space(text: &str) -> bool {
    text.chars().any(|c| c.is_control() || c == ' ')
}

/// The TLS client config for a `wss://` dial, the same roots the raw API
/// client trusts plus any host extra DER roots (`NODE_EXTRA_CA_CERTS` /
/// `SSL_CERT_FILE`). The provider is named rather than taken from the process
/// default: the workspace builds with more than one rustls provider feature,
/// so the process default can be unset when no TLS client has run yet.
pub(crate) fn tls_config(extra_ca_certs: &[Vec<u8>]) -> Result<rustls::ClientConfig, String> {
    let mut store = rustls::RootCertStore::empty();
    store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for certificate in extra_ca_certs {
        store
            .add(rustls::pki_types::CertificateDer::from(certificate.clone()))
            .map_err(|error| error.to_string())?;
    }
    rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| error.to_string())
    .map(|builder| builder.with_root_certificates(store).with_no_client_auth())
}

/// Whether `name` is a non-empty HTTP token (`tchar`, RFC 7230): a configured
/// header name cannot inject a new header line.
fn header_name_is_valid(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            matches!(
                byte,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
                    | b'0'..=b'9'
                    | b'A'..=b'Z'
                    | b'a'..=b'z'
            )
        })
}

/// Whether `value` is a safe HTTP field value: printable ASCII and HTAB are
/// accepted, while controls and non-ASCII bytes are rejected. The predicate
/// matches `http::HeaderValue::from_str` (`is_valid_ascii` accepts bytes
/// `>= 0x20 && < 0x7f` and HTAB); the obs-text range `0x80..=0xFF` is
/// rejected by `from_str` and admitted only through http 1.6.0's
/// byte-oriented constructors (`HeaderValue::from_bytes`, `from_maybe_shared`
/// and the `TryFrom<&[u8]>` / `TryFrom<Vec<u8>>` impls), so a configured
/// value cannot end the header line or inject another.
fn header_value_is_valid(value: &str) -> bool {
    value.bytes().all(|byte| byte == b'\t' || (0x20..0x7f).contains(&byte))
}

/// Why a dial failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialError {
    /// The transport never opened: DNS or TCP, or a malformed url.
    Connect,
    /// The TLS handshake failed on a `wss://` dial. The reference reports it
    /// as `TLS handshake failed` with close 1015, not as a generic connect
    /// failure (measured 2026-12-02 on the wss-tls case).
    Tls,
    /// The server answered the upgrade with a non-101 status.
    Upgrade(u16),
    /// The server selected a subprotocol the client did not request.
    ProtocolMismatch,
}

/// Crate diagnostics for a failed dial, except `Tls` (`TLS handshake failed`
/// is the reference's); this crate's sole caller maps every variant to the
/// transport's connect sentence, and a caller wanting per-variant close or
/// connect sentences maps `DialError` itself.
impl std::fmt::Display for DialError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect => formatter.write_str("WebSocket connect failed"),
            Self::Tls => formatter.write_str("TLS handshake failed"),
            Self::Upgrade(status) => {
                write!(formatter, "WebSocket upgrade failed with status {status}")
            }
            Self::ProtocolMismatch => formatter.write_str("WebSocket protocol mismatch"),
        }
    }
}

impl std::error::Error for DialError {}

/// A server-selected subprotocol fails the handshake unless the client
/// offered it; a selection when nothing was offered mismatches too, and the
/// reference's client closes those with 1002 "Mismatch client protocol"
/// (measured on the bad-protocol case).
fn protocol_mismatch(offered: &[&str], selected: Option<&str>) -> bool {
    selected.is_some_and(|selected| !offered.contains(&selected))
}

/// A dialed WebSocket: the byte stream and any bytes that followed the
/// upgrade response.
pub struct Connection {
    stream: Box<dyn Stream>,
    buffer: Vec<u8>,
}

/// The read half of a split connection, carrying any bytes that followed the
/// upgrade response.
pub struct Reader {
    stream: tokio::io::ReadHalf<Box<dyn Stream>>,
    buffer: Vec<u8>,
    max_bytes: usize,
}

impl Reader {
    /// The next whole frame, reading more bytes when the buffer holds none.
    /// `Ok(None)` is the stream ending with no further frame: each caller
    /// decides how an end without a close frame reads.
    pub async fn read(&mut self) -> Result<Option<(u8, bool, Vec<u8>)>, String> {
        next_frame(&mut self.stream, &mut self.buffer, self.max_bytes).await
    }
}

/// The write half of a split connection.
pub struct Writer {
    stream: tokio::io::WriteHalf<Box<dyn Stream>>,
}

impl Writer {
    /// One masked client frame. A client must mask every frame it sends.
    pub async fn send(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        self.stream
            .write_all(&masked_frame(opcode, payload))
            .await
            .map_err(|error| error.to_string())
    }
}

/// One masked client frame: a client must mask every frame it sends.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the payload length is checked against 126 and u16::MAX before each narrowing cast"
)]
fn masked_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mask = uuid::Uuid::new_v4();
    let mask = &mask.as_bytes()[..4];
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | (opcode & 0x0f));
    if payload.len() < 126 {
        frame.push(0x80 | payload.len() as u8);
    } else if u16::try_from(payload.len()).is_ok() {
        frame.push(0x80 | 0x7e);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 0x7f);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    frame
}

/// The next whole frame from `stream`, reading more bytes when `buffer` holds
/// none. `Ok(None)` is the stream ending with no further frame.
async fn next_frame<R: tokio::io::AsyncRead + Unpin>(
    stream: &mut R,
    buffer: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<Option<(u8, bool, Vec<u8>)>, String> {
    loop {
        match parse_frame(buffer, max_bytes) {
            ParsedFrame::Complete(opcode, fin, payload, consumed) => {
                buffer.drain(..consumed);
                return Ok(Some((opcode, fin, payload)));
            }
            ParsedFrame::TooLarge => {
                return Err("WebSocket frame exceeds the maximum size".to_owned());
            }
            ParsedFrame::Incomplete => {
                if buffer.len() > max_bytes.saturating_add(MAX_FRAME_HEADER) {
                    return Err("WebSocket frame exceeds the maximum size".to_owned());
                }
                let mut chunk = [0u8; 4096];
                let read = stream.read(&mut chunk).await.map_err(|error| error.to_string())?;
                if read == 0 {
                    return Ok(None);
                }
                buffer.extend_from_slice(&chunk[..read]);
            }
        }
    }
}

impl Connection {
    /// Dials the WebSocket and completes the upgrade. `extra` are the request
    /// headers beyond the standard upgrade set, in order; a `Host` there
    /// replaces the derived one. An invalid header name or value, a url host
    /// or path with controls or spaces, or a `Host` header with controls or
    /// spaces fails the dial with [`DialError::Connect`] before any request
    /// is written.
    pub async fn dial(url: &str, extra: &[(String, String)]) -> Result<Connection, DialError> {
        Self::dial_with_extra_ca_certs(url, extra, &[]).await
    }

    /// [`Self::dial`] with extra DER trust anchors trusted for a `wss://`
    /// dial, beside the bundled webpki roots.
    pub async fn dial_with_extra_ca_certs(
        url: &str,
        extra: &[(String, String)],
        extra_ca_certs: &[Vec<u8>],
    ) -> Result<Connection, DialError> {
        if extra
            .iter()
            .any(|(name, value)| !header_name_is_valid(name) || !header_value_is_valid(value))
        {
            return Err(DialError::Connect);
        }
        let (tls, host, port, path) = endpoint(url).map_err(|()| DialError::Connect)?;
        let host_header =
            extra.iter().find(|(name, _)| name.eq_ignore_ascii_case("host")).map_or_else(
                || {
                    if (tls && port == 443) || (!tls && port == 80) {
                        host.clone()
                    } else {
                        format!("{host}:{port}")
                    }
                },
                |(_, value)| value.clone(),
            );
        if has_control_or_space(&host_header) {
            return Err(DialError::Connect);
        }
        let tcp = tokio::net::TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|_| DialError::Connect)?;
        let mut stream: Box<dyn Stream> = if tls {
            let config = tls_config(extra_ca_certs).map_err(|_| DialError::Connect)?;
            let name = rustls::pki_types::ServerName::try_from(host.clone())
                .map_err(|_| DialError::Connect)?;
            let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
            Box::new(connector.connect(name, tcp).await.map_err(|_| DialError::Tls)?)
        } else {
            Box::new(tcp)
        };
        let key_bytes = uuid::Uuid::new_v4();
        let key = base64_encode(&key_bytes.as_bytes()[..16]);
        let mut request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
        );
        for (name, value) in extra {
            if name.eq_ignore_ascii_case("host") {
                continue;
            }
            let _ = write!(request, "{name}: {value}\r\n");
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await.map_err(|_| DialError::Connect)?;
        // The server's response head, up to the blank line.
        let mut head = Vec::new();
        loop {
            if let Some(end) = header_end(&head)
                && head.len() >= end + 4
            {
                break;
            }
            let mut chunk = [0u8; 1024];
            let read = stream.read(&mut chunk).await.map_err(|_| DialError::Connect)?;
            if read == 0 {
                return Err(DialError::Connect);
            }
            head.extend_from_slice(&chunk[..read]);
            if head.len() > 64 * 1024 {
                return Err(DialError::Connect);
            }
        }
        let end = header_end(&head).ok_or(DialError::Connect)?;
        let text = String::from_utf8_lossy(&head[..end]).to_string();
        let mut lines = text.lines();
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or(DialError::Connect)?;
        if status != 101 {
            return Err(DialError::Upgrade(status));
        }
        let mut accept = None;
        let mut selected_protocol = None;
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("sec-websocket-accept") {
                    accept = Some(value.trim().to_owned());
                } else if name.eq_ignore_ascii_case("sec-websocket-protocol") {
                    selected_protocol = Some(value.trim().to_owned());
                }
            }
        }
        // A server may pick one of the offered subprotocols or none; a value
        // outside the offer fails the handshake, as the reference's client
        // closes with 1002 "Mismatch client protocol".
        let offered: Vec<&str> = extra
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("sec-websocket-protocol"))
            .flat_map(|(_, value)| value.split(','))
            .map(str::trim)
            .filter(|protocol| !protocol.is_empty())
            .collect();
        if protocol_mismatch(&offered, selected_protocol.as_deref()) {
            return Err(DialError::ProtocolMismatch);
        }
        let expected = {
            use sha1::Digest as _;
            let mut hasher = sha1::Sha1::new();
            hasher.update(key.as_bytes());
            hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
            base64_encode(&hasher.finalize())
        };
        if accept.as_deref() != Some(expected.as_str()) {
            return Err(DialError::Connect);
        }
        let mut connection = Connection { stream, buffer: Vec::new() };
        connection.buffer.extend_from_slice(&head[end + 4..]);
        Ok(connection)
    }

    /// One masked client frame. A client must mask every frame it sends.
    pub async fn send(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        self.stream
            .write_all(&masked_frame(opcode, payload))
            .await
            .map_err(|error| error.to_string())
    }

    /// The next whole frame, reading more bytes when the buffer holds none.
    /// `Ok(None)` is the stream ending with no further frame: each caller
    /// decides how an end without a close frame reads. This reader applies
    /// the shared finite ceiling, so a declared frame over it is an error
    /// rather than an endless read.
    pub async fn read(&mut self) -> Result<Option<(u8, bool, Vec<u8>)>, String> {
        next_frame(&mut self.stream, &mut self.buffer, CONNECTION_MAX_FRAME_BYTES).await
    }

    /// Splits the dialed connection into its read and write halves so a
    /// reader task and request writers can use the socket at once. Bytes
    /// that followed the upgrade response stay with the reader, which applies
    /// `max_bytes` to every frame it parses.
    pub fn split(self, max_bytes: usize) -> (Reader, Writer) {
        let (stream, write) = tokio::io::split(self.stream);
        (Reader { stream, buffer: self.buffer, max_bytes }, Writer { stream: write })
    }
}

#[cfg(test)]
mod tests {
    use super::{Connection, protocol_mismatch};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn a_server_selected_protocol_must_be_one_the_client_offered() {
        assert!(protocol_mismatch(&[], Some("zzz")));
        assert!(protocol_mismatch(&["v1", "v2"], Some("zzz")));
        assert!(!protocol_mismatch(&["v1", "v2"], Some("v2")));
        assert!(!protocol_mismatch(&["v1"], None));
        assert!(!protocol_mismatch(&[], None));
    }

    #[test]
    fn endpoint_rejects_control_characters_and_spaces_in_host_and_path() {
        assert!(super::endpoint("ws://example.test/mcp\r\nEvil: 1").is_err());
        assert!(super::endpoint("ws://exa mple.test/mcp").is_err());
        assert!(super::endpoint("ws://example.test/mcp?q=a b").is_err());
        assert!(super::endpoint("ws://example.test/mcp?q=1").is_ok());
    }

    /// A declared payload length over the cap is an error, not an overflow
    /// panic, and the connection reader rejects the frame.
    #[tokio::test]
    async fn an_oversized_frame_length_is_an_error_not_a_panic() {
        let header = [0x81, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        assert!(matches!(
            super::parse_frame(&header, super::MAX_MESSAGE_BYTES),
            super::ParsedFrame::TooLarge
        ));
        assert_eq!(super::frame(&header), None);
        let (client, mut server) = tokio::io::duplex(64);
        server.write_all(&header).await.expect("write");
        let mut conn = Connection { stream: Box::new(client), buffer: Vec::new() };
        assert_eq!(conn.read().await, Err("WebSocket frame exceeds the maximum size".to_owned()));
    }

    /// A declared length that does not overflow when offset is added still
    /// exceeds the shared connection reader's finite ceiling, so it errors
    /// instead of reading and buffering the body forever.
    #[tokio::test]
    async fn a_huge_declared_frame_length_is_refused_by_the_shared_connection_reader() {
        let header = [0x81, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xf5];
        assert!(matches!(
            super::parse_frame(&header, super::CONNECTION_MAX_FRAME_BYTES),
            super::ParsedFrame::TooLarge
        ));
        let (client, mut server) = tokio::io::duplex(64);
        server.write_all(&header).await.expect("write");
        drop(server);
        let mut conn = Connection { stream: Box::new(client), buffer: Vec::new() };
        assert_eq!(conn.read().await, Err("WebSocket frame exceeds the maximum size".to_owned()));
    }

    /// The parser rejects a frame larger than the caller's own limit and
    /// accepts the same frame when the limit allows it.
    #[test]
    fn parse_frame_honours_the_callers_limit() {
        let mut declared_twenty = vec![0x81, 20];
        declared_twenty.extend_from_slice(&[b'x'; 20]);
        assert!(matches!(super::parse_frame(&declared_twenty, 10), super::ParsedFrame::TooLarge));
        assert!(matches!(
            super::parse_frame(&declared_twenty, 20),
            super::ParsedFrame::Complete(0x1, true, _, 22)
        ));
    }

    /// A frame split across reads still assembles once every byte arrives.
    #[tokio::test]
    async fn read_assembles_a_frame_split_across_reads() {
        let (client, mut server) = tokio::io::duplex(4);
        let writer = tokio::spawn(async move {
            server.write_all(&[0x81, 0x7e, 0x00, 0x04]).await.expect("header");
            server.write_all(b"ping").await.expect("payload");
        });
        let mut conn = Connection { stream: Box::new(client), buffer: Vec::new() };
        assert_eq!(conn.read().await.expect("frame"), Some((0x1, true, b"ping".to_vec())));
        writer.await.expect("writer task");
    }

    #[tokio::test]
    async fn read_reports_frames_then_the_stream_end() {
        let (client, mut server) = tokio::io::duplex(64);
        server.write_all(&[0x81, 0x02, b'h', b'i']).await.expect("write");
        let mut conn = Connection { stream: Box::new(client), buffer: Vec::new() };
        assert_eq!(conn.read().await.expect("frame"), Some((0x1, true, b"hi".to_vec())));
        server.write_all(&[0x01, 0x02, b'h', b'i']).await.expect("write");
        assert_eq!(conn.read().await.expect("fragment"), Some((0x1, false, b"hi".to_vec())));
        drop(server);
        assert_eq!(conn.read().await.expect("end"), None);
    }

    #[tokio::test]
    async fn split_keeps_buffered_bytes_and_writes_masked_frames() {
        let (client, mut server) = tokio::io::duplex(64);
        server.write_all(&[0x81, 0x02, b'h', b'i']).await.expect("write");
        let conn = Connection { stream: Box::new(client), buffer: b"\x81\x02ab".to_vec() };
        let (mut reader, mut writer) = conn.split(super::MAX_MESSAGE_BYTES);
        assert_eq!(reader.read().await.expect("buffered frame"), Some((0x1, true, b"ab".to_vec())));
        assert_eq!(reader.read().await.expect("stream frame"), Some((0x1, true, b"hi".to_vec())));
        let sent = tokio::spawn(async move {
            writer.send(0x1, b"out").await.expect("send");
        });
        let mut received = Vec::new();
        let mut chunk = [0u8; 64];
        loop {
            let read = server.read(&mut chunk).await.expect("read");
            received.extend_from_slice(&chunk[..read]);
            if let Some((opcode, fin, payload, _)) = super::frame(&received) {
                assert_eq!((opcode, fin, payload.as_slice()), (0x1, true, b"out".as_slice()));
                break;
            }
        }
        sent.await.expect("writer task");
    }
}
