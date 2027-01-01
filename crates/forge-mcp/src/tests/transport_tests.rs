//! Ported unit tests for the transport layer: SSE framing and parsing, stream
//! BOM handling, the modern listen classification, the era denylists and
//! negotiation gates, the connect budget race and the response-frame reader.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::call::{CLIENT_CANCEL_REASON, ConnectionActivity};
use crate::client::remote_cancel_handle;
use crate::config::{ConnectBudget, ConnectFailure, DISCOVER_VERSION, RemoteAuth};
use crate::host::Host;
use crate::tools::{ToolsChanged, ToolsChangedNotice};
use crate::transport::remote::{
    LegacySseReader, LegacySseState, RemoteKind, RemoteWire, SharedCell,
};
use crate::transport::schema::{classify_probe_body, classify_probe_message, classify_probe_sse};
use crate::transport::stream::{
    ListenMessage, MAX_MCP_EVENTS, SseFrameScanner, dispatch_response_frame, frame_boundary,
    json_parse_sentence, listen_message, listen_park_delay_ms, listen_park_factor,
    listen_reopen_park_enabled, listen_reopen_park_tuning, parse_frame, probe_timeout_sentence,
    read_response_frames, read_sse_stream, sse_event_data, strip_stream_bom,
};
use crate::transport::{
    NegotiatedEra, Transport, connect_transport_within, denylist_matches, http_negotiates,
    listen_denylisted, negotiation_denylisted, negotiation_env, report_json_parser_unavailable_for,
    stdio_negotiates, within_connect_budget,
};

use super::it_support::{HttpRequest, MockResponse, spawn_mock_server, wait_until};
use super::{TestHost, spawn_http_responder, spawn_sse_server, sse_frame};

fn scan_sse_chunks(chunks: &[&[u8]]) -> Vec<String> {
    let mut scanner = SseFrameScanner::new();
    let mut buffer: Vec<u8> = Vec::new();
    let mut frames = Vec::new();
    for chunk in chunks {
        buffer.extend_from_slice(chunk);
        while let Some((end, length)) = scanner.next_frame(&buffer) {
            frames.push(String::from_utf8_lossy(&buffer[..end]).into_owned());
            buffer.drain(..end + length);
        }
    }
    frames
}

#[test]
fn sse_frames_split_on_both_line_endings() {
    assert_eq!(frame_boundary(b"data: a\n\n"), Some((7, 2)));
    assert_eq!(frame_boundary(b"data: a\r\n\r\n"), Some((7, 4)));
    assert_eq!(frame_boundary(b"x\r\n\r\ny\n\n"), Some((1, 4)));
    assert_eq!(frame_boundary(b"no terminator"), None);
    assert_eq!(frame_boundary(b"event: message\rdata: x\r\rx"), Some((22, 2)));
    assert_eq!(frame_boundary(b"data: a\n\r\n"), Some((7, 3)));
    assert_eq!(frame_boundary(b"data: a\r\r"), None);
    assert_eq!(frame_boundary(b"data: a\r\rx"), Some((7, 2)));
}

#[test]
fn sse_frame_scanner_carries_state_across_chunks() {
    let frames = scan_sse_chunks(&[b"event: endpoint\nda", b"ta: /messages?session=1\n\n"]);
    assert_eq!(frames.len(), 1, "the endpoint event is one frame: {frames:?}");
    let event = parse_frame(&frames[0]).event.expect("endpoint event");
    assert_eq!(event.event, "endpoint");
    assert_eq!(event.data, "/messages?session=1");
    let frames = scan_sse_chunks(&[b"data: a\n", b"\n"]);
    assert_eq!(frames.len(), 1, "one frame: {frames:?}");
    assert_eq!(parse_frame(&frames[0]).event.expect("frame").data, "a");
    let frames = scan_sse_chunks(&[b"data: a", b"bc\n\n"]);
    assert_eq!(frames.len(), 1, "one frame: {frames:?}");
    assert_eq!(parse_frame(&frames[0]).event.expect("frame").data, "abc");
}

#[test]
fn sse_frames_split_into_events() {
    let event = parse_frame("event: endpoint\ndata: /messages?session=0").event.expect("event");
    assert_eq!(event.event, "endpoint");
    assert_eq!(event.data, "/messages?session=0");
    let message = parse_frame("data: {\"id\":1}\ndata: {\"x\":2}").event.expect("message");
    assert_eq!(message.event, "message");
    assert_eq!(message.data, "{\"id\":1}\n{\"x\":2}");
    assert!(parse_frame(": comment only").event.is_none());
    let cr_only = parse_frame("event: message\rdata: x").event.expect("CR-only lines");
    assert_eq!(cr_only.event, "message");
    assert_eq!(cr_only.data, "x");
}

#[test]
fn sse_event_field_strips_at_most_one_space() {
    let empty = parse_frame("event:\ndata: x").event.expect("empty event");
    assert_eq!(empty.event, "message");
    assert_eq!(empty.data, "x");
    let spaced = parse_frame("event:  message\ndata: x").event.expect("two-space event");
    assert_eq!(spaced.event, " message");
    let single = parse_frame("event: message\ndata: x").event.expect("one-space event");
    assert_eq!(single.event, "message");
}

#[test]
fn sse_retry_field_parses_only_digit_values() {
    assert_eq!(parse_frame("retry: 50").retry, Some(50));
    assert_eq!(parse_frame("retry:50").retry, Some(50));
    assert_eq!(parse_frame("retry:  50").retry, None);
    assert_eq!(parse_frame("retry: x").retry, None);
    assert_eq!(parse_frame("retry: 50\nretry: 20").retry, Some(20));
    let retry_only = parse_frame("retry: 50");
    assert!(retry_only.event.is_none(), "a retry-only frame carries no event");
    assert_eq!(retry_only.retry, Some(50));
}

#[test]
fn sse_event_data_collects_multiline_events() {
    assert_eq!(
        sse_event_data("event: x\ndata: a\ndata: b\n\ndata:c\n\ndata: last"),
        vec!["a\nb".to_owned(), "c".to_owned(), "last".to_owned()]
    );
    assert_eq!(
        sse_event_data("data:  two spaces\ndata:\n\n: ignored\n"),
        vec![" two spaces\n".to_owned()]
    );
    assert!(sse_event_data("event: no data\n\n").is_empty());
}

#[test]
fn strip_stream_bom_strips_once_at_stream_start() {
    let mut buffer = vec![0xEF, 0xBB, 0xBF, b'd', b'a'];
    let mut at_start = true;
    assert!(strip_stream_bom(&mut buffer, &mut at_start));
    assert_eq!(buffer, b"da");
    assert!(!at_start);
    let mut second = vec![0xEF, 0xBB, 0xBF, b'x'];
    assert!(!strip_stream_bom(&mut second, &mut at_start));
    assert_eq!(second, vec![0xEF, 0xBB, 0xBF, b'x']);

    let mut partial = vec![0xEF, 0xBB];
    let mut at_start = true;
    assert!(!strip_stream_bom(&mut partial, &mut at_start));
    assert!(at_start, "a partial BOM keeps waiting for more bytes");
    partial.push(0xBF);
    partial.extend_from_slice(b"data");
    assert!(strip_stream_bom(&mut partial, &mut at_start));
    assert_eq!(partial, b"data");

    let mut plain = b"data".to_vec();
    let mut at_start = true;
    assert!(!strip_stream_bom(&mut plain, &mut at_start));
    assert!(!at_start);
}

#[test]
fn json_parse_sentence_formats_the_host_parse_error() {
    let test = TestHost::new().parse_error_text("Unexpected identifier \"not\"");
    let host = test.host();
    assert_eq!(
        json_parse_sentence(&host, "srv", "not json"),
        "JSON Parse error: Unexpected identifier \"not\""
    );
    assert_eq!(json_parse_sentence(&host, "srv", "{}"), "JSON Parse error");

    let default = TestHost::new();
    let host = default.host();
    let sentence = json_parse_sentence(&host, "srv", "not json");
    assert!(sentence.starts_with("JSON Parse error: not json: "), "{sentence}");
    assert!(sentence.contains("expected ident"), "{sentence}");
}

#[test]
fn json_parse_sentence_reports_the_syntax_error_of_a_malformed_nested_body() {
    let test = TestHost::new();
    let host = test.host();
    let malformed = format!("{}x{}", "[".repeat(200), "]".repeat(200));
    let sentence = json_parse_sentence(&host, "srv", &malformed);
    assert!(sentence.starts_with("JSON Parse error: "), "{sentence}");
    assert!(
        !sentence.contains("recursion limit exceeded"),
        "malformed deep JSON reports its syntax error, not serde's recursion limit: {sentence}"
    );
    assert!(sentence.contains("expected value at line 1 column 201"), "{sentence}");
}

#[test]
fn parser_unavailable_reports_name_the_server_once_per_connection_activity() {
    let unavailable = |server: &str| {
        format!(
            "MCP server {server}: JSON parser unavailable; dropped a JSON payload nested between {} and {} levels",
            crate::support::INLINE_PARSE_MAX_DEPTH + 1,
            crate::support::JSON_MAX_DEPTH
        )
    };
    let test = TestHost::new();
    let host = test.host();
    let first = ConnectionActivity::default();
    let second = ConnectionActivity::default();
    report_json_parser_unavailable_for(&host, "alpha", Some(&first));
    report_json_parser_unavailable_for(&host, "alpha", Some(&first));
    assert_eq!(test.stderr_lines(), vec![unavailable("alpha")]);
    report_json_parser_unavailable_for(&host, "beta", Some(&second));
    assert_eq!(test.stderr_lines(), vec![unavailable("alpha"), unavailable("beta")]);
    report_json_parser_unavailable_for(&host, "gamma", None);
    report_json_parser_unavailable_for(&host, "gamma", None);
    assert_eq!(
        test.stderr_lines(),
        vec![unavailable("alpha"), unavailable("beta"), unavailable("gamma"), unavailable("gamma"),]
    );
}

#[test]
fn json_parse_sentence_refuses_a_too_deep_body_without_serdes_sentence() {
    let test = TestHost::new().parse_error_text("serde recursion limit exceeded");
    let host = test.host();
    let deep = format!(
        "{}0{}",
        "[".repeat(crate::support::JSON_MAX_DEPTH + 1),
        "]".repeat(crate::support::JSON_MAX_DEPTH + 1)
    );
    assert_eq!(
        json_parse_sentence(&host, "srv", &deep),
        format!(
            "JSON Parse error: response nested deeper than {} levels",
            crate::support::JSON_MAX_DEPTH
        )
    );
    assert_eq!(
        test.stderr_lines(),
        vec![format!(
            "MCP server srv: dropped a JSON payload nested deeper than {} levels",
            crate::support::JSON_MAX_DEPTH
        )]
    );
}

#[tokio::test]
async fn sse_reader_carries_the_frame_scan_across_chunks() {
    let chunks = [
        Ok::<bytes::Bytes, String>(bytes::Bytes::from_static(b"event: endpoint\nda")),
        Ok(bytes::Bytes::from_static(b"ta: /messages?session=1\n\n")),
    ];
    let stream = futures_util::stream::iter(chunks);
    let (sender, mut receiver) = tokio::sync::mpsc::channel(MAX_MCP_EVENTS);
    let mut last_event_id = None;
    let mut server_retry_ms = None;
    let ended =
        read_sse_stream(stream, sender, &mut last_event_id, &mut server_retry_ms, None).await;
    assert!(ended.is_ok(), "the stream ends cleanly: {ended:?}");
    let event = receiver.recv().await.expect("one event");
    assert_eq!(event.event, "endpoint");
    assert_eq!(event.data, "/messages?session=1");
    assert!(receiver.try_recv().is_err(), "the frame is not split on the chunk boundary");
}

#[tokio::test]
async fn a_dropped_sse_stream_keeps_its_last_event_id() {
    let chunks = [
        Ok::<bytes::Bytes, String>(bytes::Bytes::from_static(
            b"id: evt-7\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\n",
        )),
        Err("dropped connection".to_owned()),
    ];
    let stream = futures_util::stream::iter(chunks);
    let (sender, _receiver) = tokio::sync::mpsc::channel(MAX_MCP_EVENTS);
    let mut last_event_id = None;
    let mut server_retry_ms = None;
    let ended =
        read_sse_stream(stream, sender, &mut last_event_id, &mut server_retry_ms, None).await;
    assert!(ended.is_err(), "the dropped stream is a read error");
    assert_eq!(last_event_id.as_deref(), Some("evt-7"));
}

#[tokio::test]
async fn a_busy_legacy_sse_read_flushes_its_withheld_events() {
    let message =
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":1}}";
    let chunks = [
        Ok::<bytes::Bytes, String>(bytes::Bytes::from(format!(
            "event: endpoint\ndata: /messages?sessionId=s1\n\nevent: message\ndata: {message}\n\n"
        ))),
        Ok(bytes::Bytes::from_static(b"event: endpoint\ndata: http://[::1\n\n")),
    ];
    let stream = futures_util::stream::iter(chunks);
    let (sender, mut receiver) = tokio::sync::mpsc::channel(MAX_MCP_EVENTS);
    let mut last_event_id = None;
    let mut server_retry_ms = None;
    let mut legacy = LegacySseReader {
        stream_url: "http://127.0.0.1:1/sse".to_owned(),
        endpoint: SharedCell::new(String::new()),
        seen: false,
        error: None,
        legacy_state: SharedCell::new(LegacySseState::default()),
    };
    let ended = read_sse_stream(
        stream,
        sender,
        &mut last_event_id,
        &mut server_retry_ms,
        Some(&mut legacy),
    )
    .await;
    assert!(ended.is_ok(), "the invalid endpoint ends the read: {ended:?}");
    assert_eq!(legacy.error.as_deref(), Some("Invalid URL"));
    assert_eq!(legacy.endpoint.get(), "http://127.0.0.1:1/messages?sessionId=s1");
    let event = receiver.try_recv().expect("the withheld message event is delivered");
    assert_eq!(event.event, "message");
    assert_eq!(event.data, message);
    assert!(receiver.try_recv().is_err(), "the withheld endpoint events never reach the loop");
}

async fn post_sse_body_response(body: Vec<u8>) -> reqwest::Response {
    let text = String::from_utf8(body).expect("utf8 body");
    let (address, _task) = spawn_http_responder(move |_request| vec![text.clone()]).await;
    reqwest::Client::new()
        .get(format!("http://{address}/mcp"))
        .header("accept", "text/event-stream")
        .send()
        .await
        .expect("response")
}

async fn read_post_sse_body_response(body: Vec<u8>) -> Result<Value, String> {
    let host = TestHost::new().host();
    let response = post_sse_body_response(body).await;
    read_response_frames(
        &host,
        "srv",
        response,
        0,
        None,
        Some(tokio::time::Instant::now() + std::time::Duration::from_secs(5)),
    )
    .await
}

#[tokio::test]
async fn a_post_sse_response_strips_a_stream_bom() {
    let mut body = vec![0xEF, 0xBB, 0xBF];
    body.extend_from_slice(b"data: {\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}\n\n");
    let message = read_post_sse_body_response(body)
        .await
        .expect("the BOM-prefixed frame delivers the response");
    assert_eq!(message["id"], json!(0));
}

#[tokio::test]
async fn a_post_sse_response_splits_cr_only_lines() {
    let body =
        b"event: message\rdata: {\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}\r\r:end".to_vec();
    let message =
        read_post_sse_body_response(body).await.expect("the CR-only frame delivers the response");
    assert_eq!(message["id"], json!(0));
}

#[tokio::test]
async fn a_post_sse_response_ending_without_the_message_stays_pending() {
    let host = TestHost::new().host();
    let response = post_sse_body_response(b"data: {\"jsonrpc\":\"2.0\",\n\n".to_vec()).await;
    let pending = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        read_response_frames(&host, "srv", response, 0, None, None),
    )
    .await;
    assert!(pending.is_err(), "the request stays pending when the stream ends: {pending:?}");
}

#[tokio::test]
async fn a_post_sse_response_ending_without_the_message_settles_at_the_deadline() {
    let host = TestHost::new().host();
    let response = post_sse_body_response(b"data: {\"jsonrpc\":\"2.0\",\n\n".to_vec()).await;
    let result = read_response_frames(
        &host,
        "srv",
        response,
        0,
        None,
        Some(tokio::time::Instant::now() + std::time::Duration::from_millis(30)),
    )
    .await;
    assert_eq!(result, Err("MCP server timed out".to_owned()));
}

#[test]
fn the_era_denylist_matches_a_hostname_or_a_dot_suffix() {
    let entries = vec!["127.0.0.1".to_owned(), "example.com".to_owned()];
    assert!(denylist_matches(&entries, Some("http://127.0.0.1:3000/mcp")));
    assert!(denylist_matches(&entries, Some("https://mcp.example.com/x")));
    assert!(denylist_matches(&entries, Some("https://EXAMPLE.com/x")));
    assert!(denylist_matches(&entries, Some("https://example.com/x")));
    assert!(!denylist_matches(&entries, Some("https://badexample.com/x")));
    assert!(!denylist_matches(&entries, Some("https://example.org/x")));
    assert!(!denylist_matches(&entries, None));
    assert!(!denylist_matches(&[], Some("http://127.0.0.1/mcp")));
    assert!(!denylist_matches(&entries, Some("not a url")));
    assert!(denylist_matches(&["*".to_owned()], None));
    assert!(denylist_matches(&["*".to_owned()], Some("http://x/mcp")));
    assert!(!denylist_matches(&[String::new()], Some("http://x/mcp")));
}

#[test]
fn negotiation_env_and_transport_gates_follow_the_host_settings() {
    let test = TestHost::new();
    let host = test.host();
    assert_eq!(negotiation_env(&host), None);
    assert!(http_negotiates(&host), "the HTTP gate defaults on");
    assert!(!stdio_negotiates(&host), "the stdio gate defaults off");

    test.env("MCP_PROTOCOL_NEGOTIATION", " legacy ");
    assert_eq!(negotiation_env(&host), Some(false));
    assert!(!http_negotiates(&host));
    assert!(!stdio_negotiates(&host));
    test.env("MCP_PROTOCOL_NEGOTIATION", "auto");
    assert_eq!(negotiation_env(&host), Some(true));
    assert!(http_negotiates(&host));
    assert!(stdio_negotiates(&host));
    test.env("MCP_PROTOCOL_NEGOTIATION", "bogus");
    assert_eq!(negotiation_env(&host), None);
    test.unset_env("MCP_PROTOCOL_NEGOTIATION");
    test.feature("tengu_mcp_protocol_negotiation_http", false);
    assert!(!http_negotiates(&host));
    test.feature("tengu_mcp_protocol_negotiation_stdio", true);
    assert!(stdio_negotiates(&host));

    test.feature_array("tengu_mcp_negotiation_server_denylist", vec!["example.com"]);
    assert!(negotiation_denylisted(&host, Some("https://api.example.com/mcp")));
    assert!(!negotiation_denylisted(&host, Some("https://other.test/mcp")));
    test.feature_array("tengu_mcp_listen_server_denylist", vec!["*"]);
    assert!(listen_denylisted(&host, None));
    assert!(listen_denylisted(&host, Some("http://anything/mcp")));
}

#[test]
fn modern_listen_timeout_and_park_tuning_follow_the_reference() {
    assert_eq!(
        crate::config::modern_listen_timeout(crate::config::connect_budget_from(Some("30000"))),
        std::time::Duration::from_secs(25)
    );
    let test = TestHost::new();
    let host = test.host();
    assert!(listen_reopen_park_enabled(&host));
    assert_eq!(listen_reopen_park_tuning(&host, None), (5, 360.0));
    assert_eq!(listen_reopen_park_tuning(&host, Some(&json!({}))), (5, 360.0));
    assert_eq!(
        listen_reopen_park_tuning(&host, Some(&json!({"windowMax": 2, "parkDelayMinutes": 1.5}))),
        (2, 1.5)
    );
    assert_eq!(
        listen_reopen_park_tuning(&host, Some(&json!({"windowMax": 1, "parkDelayMinutes": 1}))),
        (1, 1.0)
    );
    assert_eq!(
        listen_reopen_park_tuning(
            &host,
            Some(&json!({"windowMax": 100, "parkDelayMinutes": 1440}))
        ),
        (100, 1440.0)
    );
    assert_eq!(
        listen_reopen_park_tuning(&host, Some(&json!({"windowMax": 2, "extra": 1}))),
        (2, 360.0)
    );
    assert_eq!(listen_reopen_park_tuning(&host, Some(&json!({"windowMax": 5.0}))), (5, 360.0));
    for value in [
        json!({"windowMax": 0}),
        json!({"windowMax": 101}),
        json!({"windowMax": 2.5}),
        json!({"windowMax": "2"}),
        json!({"windowMax": null}),
        json!({"windowMax": 2, "parkDelayMinutes": 0.9}),
        json!({"parkDelayMinutes": 1440.1}),
        json!({"parkDelayMinutes": "60"}),
        json!(null),
        json!([]),
        json!("x"),
        json!(5),
    ] {
        assert_eq!(listen_reopen_park_tuning(&host, Some(&value)), (5, 360.0), "{value}");
    }
    assert_eq!(listen_park_delay_ms(21_600_000, 0.8), 17_280_000);
    assert_eq!(listen_park_delay_ms(21_600_000, 1.2), 25_920_000);
    assert_eq!(listen_park_delay_ms(21_600_000, 1.0), 21_600_000);
    for _ in 0..100 {
        let factor = listen_park_factor(&host);
        assert!((0.8..1.2).contains(&factor), "the jitter factor stays in [0.8, 1.2): {factor}");
    }
}

fn test_remote_wire(host: Host, endpoint: &str, kind: RemoteKind) -> RemoteWire {
    RemoteWire {
        host,
        http: reqwest::Client::builder().build().expect("client"),
        endpoint: SharedCell::new(endpoint.to_owned()),
        headers: BTreeMap::new(),
        user_agent: "ua".to_owned(),
        server: "probe".to_owned(),
        protocol: None,
        legacy_state: SharedCell::new(LegacySseState::default()),
        kind,
        session_id: Arc::new(Mutex::new(None)),
        last_status: Arc::new(Mutex::new(None)),
        activity: Arc::new(ConnectionActivity::default()),
        streamable: kind == RemoteKind::Http,
    }
}

#[tokio::test]
async fn remote_cancel_handle_posts_the_notification_only_without_a_per_request_stream() {
    let recorded: Arc<Mutex<Vec<HttpRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_handler = Arc::clone(&recorded);
    let server = spawn_mock_server(move |request| {
        recorded_handler.lock().expect("recorded").push(request);
        MockResponse::Status(202)
    })
    .await;
    let test = TestHost::new();
    let modern_wire = |kind: RemoteKind| {
        let mut wire = test_remote_wire(test.host(), &server.url("/mcp"), kind);
        wire.protocol = Some(DISCOVER_VERSION.to_owned());
        wire
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    assert!(
        remote_cancel_handle(modern_wire(RemoteKind::Http)).is_none(),
        "modern Streamable HTTP registers no cancellation handle"
    );
    remote_cancel_handle(modern_wire(RemoteKind::Sse))
        .expect("the modern non-streamable wire carries a cancel handle")
        .send(7, CLIENT_CANCEL_REASON, deadline)
        .await
        .expect("the modern non-streamable handle posts the notification");
    wait_until("the cancelled notification POST", || {
        !recorded.lock().expect("recorded").is_empty()
    })
    .await;
    let bodies: Vec<Value> =
        recorded.lock().expect("recorded").iter().filter_map(HttpRequest::json).collect();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["method"], json!("notifications/cancelled"));
    assert_eq!(bodies[0]["params"]["requestId"], json!(7));
    assert_eq!(bodies[0]["params"]["reason"], json!(CLIENT_CANCEL_REASON));
    assert_eq!(
        bodies[0]["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        json!(DISCOVER_VERSION)
    );
}

#[tokio::test]
async fn listen_message_classifies_ack_cancel_close_and_other() {
    let test = TestHost::new();
    let host = test.host();
    let wire = test_remote_wire(host.clone(), "http://127.0.0.1:1/mcp", RemoteKind::Http);
    let ack = json!({
        "jsonrpc": "2.0",
        "method": "notifications/subscriptions/acknowledged",
        "params": {"_meta": {"io.modelcontextprotocol/subscriptionId": "listen:0"}},
    });
    assert!(matches!(
        listen_message(&host, &ack, "listen:0", &wire, None),
        ListenMessage::Acknowledged
    ));
    assert!(matches!(listen_message(&host, &ack, "listen:7", &wire, None), ListenMessage::Other));
    let cancelled = json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": "listen:0"},
    });
    assert!(matches!(
        listen_message(&host, &cancelled, "listen:0", &wire, None),
        ListenMessage::Cancelled
    ));
    assert!(matches!(
        listen_message(&host, &cancelled, "listen:7", &wire, None),
        ListenMessage::Other
    ));
    let graceful = json!({"jsonrpc": "2.0", "id": "listen:0", "result": {}});
    assert!(matches!(
        listen_message(&host, &graceful, "listen:0", &wire, None),
        ListenMessage::Closed { graceful: true }
    ));
    let remote =
        json!({"jsonrpc": "2.0", "id": "listen:0", "error": {"code": -32000, "message": "closed"}});
    assert!(matches!(
        listen_message(&host, &remote, "listen:0", &wire, None),
        ListenMessage::Closed { graceful: false }
    ));
    let other = json!({"jsonrpc": "2.0", "id": 9, "result": {}});
    assert!(matches!(listen_message(&host, &other, "listen:0", &wire, None), ListenMessage::Other));

    let (notice_tx, mut notice_rx) = tokio::sync::mpsc::unbounded_channel::<ToolsChangedNotice>();
    let tools_changed = ToolsChanged::new(notice_tx);
    tools_changed.advertise(&json!({"tools": {"listChanged": true}}));
    let changed =
        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed", "params": {}});
    assert!(matches!(
        listen_message(&host, &changed, "listen:0", &wire, Some(&tools_changed)),
        ListenMessage::Other
    ));
    let notice = notice_rx.try_recv().expect("the tools change is forwarded");
    assert_eq!(notice.server, "probe");
}

#[test]
fn a_modern_listen_stream_drops_a_server_request() {
    let test = TestHost::new();
    let host = test.host();
    let mut wire = test_remote_wire(host.clone(), "http://127.0.0.1:1/mcp", RemoteKind::Http);
    wire.protocol = Some(DISCOVER_VERSION.to_owned());
    let ping = json!({"jsonrpc": "2.0", "id": 900, "method": "ping"});
    assert!(matches!(listen_message(&host, &ping, "listen:0", &wire, None), ListenMessage::Other));
    let elicitation = json!({
        "jsonrpc": "2.0",
        "id": 901,
        "method": "elicitation/create",
        "params": {"message": "proceed?", "requestedSchema": {"type": "object"}},
    });
    assert!(matches!(
        listen_message(&host, &elicitation, "listen:0", &wire, None),
        ListenMessage::Other
    ));
    assert_eq!(wire.activity.pending_elicitations(), 0);
}

#[test]
fn probe_classification_arms_report_the_negotiated_era() {
    let discover = |versions: Value, id: Value| {
        json!({"jsonrpc": "2.0", "id": id, "result": {
            "supportedVersions": versions,
            "capabilities": {"tools": {}},
            "resultType": "complete",
        }})
    };
    assert!(matches!(
        classify_probe_message(&discover(json!(["2026-07-28"]), json!("server-discover-probe-1"))),
        NegotiatedEra::Modern { version, .. } if version == DISCOVER_VERSION
    ));
    assert!(matches!(
        classify_probe_message(&discover(json!(["2026-07-28"]), json!("other-id"))),
        NegotiatedEra::Legacy
    ));
    let host = TestHost::new().host();
    assert!(matches!(classify_probe_body(&host, "srv", "not json"), NegotiatedEra::Legacy));
    assert!(matches!(classify_probe_sse(&host, "srv", ""), NegotiatedEra::Legacy));
    assert_eq!(probe_timeout_sentence(5000.0), "Version negotiation probe timed out after 5000ms");
}

#[test]
fn a_too_deep_probe_body_and_sse_frame_are_reported_and_fall_back_to_legacy() {
    let deep = format!(
        "{}0{}",
        "[".repeat(crate::support::JSON_MAX_DEPTH + 1),
        "]".repeat(crate::support::JSON_MAX_DEPTH + 1)
    );
    let expected = format!(
        "MCP server srv: dropped a JSON payload nested deeper than {} levels",
        crate::support::JSON_MAX_DEPTH
    );

    let body_test = TestHost::new();
    let body_host = body_test.host();
    assert!(matches!(classify_probe_body(&body_host, "srv", &deep), NegotiatedEra::Legacy));
    assert_eq!(body_test.stderr_lines(), vec![expected.clone()]);

    let sse_test = TestHost::new();
    let sse_host = sse_test.host();
    assert!(matches!(
        classify_probe_sse(&sse_host, "srv", &format!("data: {deep}\n\n")),
        NegotiatedEra::Legacy
    ));
    assert_eq!(sse_test.stderr_lines(), vec![expected]);
}

#[tokio::test]
async fn spawn_sse_server_serves_the_scripted_frames() {
    let body = sse_frame(Some("message"), r#"{"jsonrpc":"2.0","id":0,"result":{}}"#);
    assert!(body.ends_with("\n\n"));
    let (address, task) = spawn_sse_server(vec![body]).await;
    let response = reqwest::Client::new()
        .get(format!("http://{address}/mcp"))
        .header("accept", "text/event-stream")
        .send()
        .await
        .expect("response");
    let host = TestHost::new().host();
    let message = read_response_frames(
        &host,
        "srv",
        response,
        0,
        None,
        Some(tokio::time::Instant::now() + std::time::Duration::from_secs(5)),
    )
    .await
    .expect("the scripted frame delivers the response");
    assert_eq!(message["id"], json!(0));
    task.abort();
}

#[tokio::test]
async fn connect_transport_within_reports_a_stdio_spawn_failure() {
    let host = TestHost::new().host();
    let transport = Transport::Stdio {
        command: "/nonexistent/probe-command".to_owned(),
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let failure = connect_transport_within(
        &host,
        &transport,
        "ua",
        "probe",
        &RemoteAuth::default(),
        ConnectBudget::DEFAULT,
    )
    .await
    .err()
    .expect("the spawn fails");
    assert!(
        matches!(&failure, ConnectFailure::SpawnFailed(sentence) if sentence.starts_with("ENOENT") && sentence.contains("posix_spawn 'stdio'")),
        "{failure:?}"
    );
}

#[tokio::test]
async fn within_connect_budget_bounds_a_phase_and_returns_ready_values() {
    let budget = ConnectBudget { duration: std::time::Duration::from_millis(10), millis: 10.0 };
    let ready = within_connect_budget::<Value, _>(budget, async { Ok(json!({"ok": true})) }).await;
    assert_eq!(ready.expect("the ready future passes"), json!({"ok": true}));
    let timed_out = within_connect_budget::<Value, _>(budget, async {
        std::future::pending::<Result<Value, crate::config::ConnectFailure>>().await
    })
    .await;
    assert!(matches!(timed_out, Err(crate::config::ConnectFailure::TimedOut(_))), "{timed_out:?}");
}

#[test]
fn an_sse_response_frame_deeper_than_the_default_recursion_limit_is_delivered() {
    let host = TestHost::new().host();
    let mut deep = json!(0);
    for _ in 0..300 {
        deep = Value::Array(vec![deep]);
    }
    let message = json!({"jsonrpc": "2.0", "id": 7, "result": {"deep": deep}});
    let frame = format!("event: message\ndata: {}", crate::support::json_text(&message));
    let response = dispatch_response_frame(&host, "srv", &frame, 7, None)
        .expect("the deep response frame is delivered");
    assert_eq!(crate::support::value_depth(&response["result"]["deep"]), 301);
    crate::support::drop_deep(response);
    crate::support::drop_deep(message);
}

#[test]
fn a_too_deep_response_frame_is_refused_and_reported_once() {
    let test = TestHost::new();
    let host = test.host();
    let deep = format!(
        "{}0{}",
        "[".repeat(crate::support::JSON_MAX_DEPTH + 1),
        "]".repeat(crate::support::JSON_MAX_DEPTH + 1)
    );
    let frame = format!(
        "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{{\"deep\":{deep}}}}}"
    );
    assert!(dispatch_response_frame(&host, "srv", &frame, 7, None).is_none());
    assert_eq!(
        test.stderr_lines(),
        vec![format!(
            "MCP server srv: dropped a JSON payload nested deeper than {} levels",
            crate::support::JSON_MAX_DEPTH
        )]
    );
}

#[tokio::test]
async fn dropping_a_connected_stdio_guard_closes_off_the_dropping_thread() {
    use super::it_support::wait_until;
    let temp = super::TempDir::new("guard-close");
    let marker = temp.join("ready");
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("trap '' INT TERM; printf ready > \"$MCP_GUARD_MARKER\"; while :; do sleep 1; done")
        .env("MCP_GUARD_MARKER", &marker)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    let child = command.spawn().expect("spawn the trapped shell");
    let raw_pid = child.id().expect("the child pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(raw_pid).expect("the pid fits in i32"))
        .expect("a valid pid");
    wait_until("the shell to install its signal traps", || marker.exists()).await;
    let mut guard = crate::transport::stdio::GroupGuard::new(raw_pid, child);
    guard.mark_connected("srv");
    let started = std::time::Instant::now();
    drop(guard);
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "the close protocol must not run on the dropping thread, took {elapsed:?}"
    );
    wait_until("the closed guard's process to exit", || {
        rustix::process::test_kill_process(pid).is_err()
    })
    .await;
}

#[tokio::test]
async fn dropping_a_connected_stdio_guard_sends_sigint_to_the_leader_first() {
    use super::it_support::wait_until;
    let temp = super::TempDir::new("guard-sigint-close");
    let marker = temp.join("ready");
    let signals = temp.join("signals");
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(
            "trap 'printf INT > \"$MCP_GUARD_SIGNALS\"; exit 0' INT; \
             trap 'printf TERM > \"$MCP_GUARD_SIGNALS\"; exit 0' TERM; \
             printf ready > \"$MCP_GUARD_MARKER\"; while :; do :; done",
        )
        .env("MCP_GUARD_MARKER", &marker)
        .env("MCP_GUARD_SIGNALS", &signals)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    let child = command.spawn().expect("spawn the trapped shell");
    let raw_pid = child.id().expect("the child pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(raw_pid).expect("the pid fits in i32"))
        .expect("a valid pid");
    wait_until("the shell to install its signal traps", || marker.exists()).await;
    let mut guard = crate::transport::stdio::GroupGuard::new(raw_pid, child);
    guard.mark_connected("srv");
    let started = std::time::Instant::now();
    drop(guard);
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "the close ladder must not run on the dropping thread, took {elapsed:?}"
    );
    crate::transport::stdio::join_close_threads(std::time::Duration::from_secs(2));
    assert_eq!(
        std::fs::read_to_string(&signals).expect("the signal record"),
        "INT",
        "the connected guard's first rung is SIGINT to the leader"
    );
    assert!(
        rustix::process::test_kill_process(pid).is_err(),
        "the child exited cleanly on SIGINT and was reaped"
    );
}

#[tokio::test]
async fn dropping_a_connected_stdio_guard_runs_the_signal_ladder() {
    use super::it_support::wait_until;
    const LADDER_SERVER: &str = r#"import os
import signal
import subprocess
import time

signals = os.environ["MCP_GUARD_SIGNALS"]


def record(name):
    with open(signals, "a") as handle:
        handle.write(f"{name} {time.monotonic()}\n")
        handle.flush()


signal.signal(signal.SIGINT, lambda signum, frame: record("INT"))
signal.signal(signal.SIGTERM, lambda signum, frame: record("TERM"))
grandchild = subprocess.Popen(["/bin/sleep", "60"])
with open(os.environ["MCP_GUARD_GRANDCHILD"], "w") as handle:
    handle.write(str(grandchild.pid))
with open(os.environ["MCP_GUARD_MARKER"], "w") as handle:
    handle.write("ready")
while True:
    time.sleep(1)
"#;
    let temp = super::TempDir::new("guard-ladder-close");
    let marker = temp.join("ready");
    let signals = temp.join("signals");
    let grandchild_file = temp.join("grandchild");
    let script = super::write_python_server(temp.path(), LADDER_SERVER);
    let mut command = tokio::process::Command::new(super::python_program());
    command
        .arg("-u")
        .arg(&script)
        .env("MCP_GUARD_MARKER", &marker)
        .env("MCP_GUARD_SIGNALS", &signals)
        .env("MCP_GUARD_GRANDCHILD", &grandchild_file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    let child = command.spawn().expect("spawn the recording server");
    let raw_pid = child.id().expect("the child pid");
    wait_until("the server to install its handlers and spawn its grandchild", || {
        marker.exists()
            && std::fs::read_to_string(&grandchild_file).is_ok_and(|text| !text.trim().is_empty())
    })
    .await;
    let grandchild_pid = std::fs::read_to_string(&grandchild_file)
        .expect("grandchild pid file")
        .trim()
        .parse::<u32>()
        .expect("grandchild pid");
    let grandchild =
        rustix::process::Pid::from_raw(i32::try_from(grandchild_pid).expect("the pid fits in i32"))
            .expect("a valid pid");
    let leader =
        rustix::process::Pid::from_raw(i32::try_from(raw_pid).expect("the pid fits in i32"))
            .expect("a valid pid");
    let mut guard = crate::transport::stdio::GroupGuard::new(raw_pid, child);
    guard.mark_connected("srv");
    let started = std::time::Instant::now();
    drop(guard);
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "the close ladder must not run on the dropping thread, took {elapsed:?}"
    );
    let mut gone_at = None;
    while started.elapsed() < std::time::Duration::from_secs(3) {
        if rustix::process::test_kill_process(leader).is_err() {
            gone_at = Some(started.elapsed());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let gone_at = gone_at.expect("the ignored signals end at SIGKILL");
    assert!(
        gone_at >= std::time::Duration::from_millis(450),
        "SIGKILL must wait out the 100 ms SIGINT and 400 ms SIGTERM windows, died at {gone_at:?}"
    );
    crate::transport::stdio::join_close_threads(std::time::Duration::from_secs(2));
    let records = std::fs::read_to_string(&signals).expect("the signal records");
    let mut lines = records.lines();
    let int_line = lines.next().expect("the SIGINT record");
    let term_line = lines.next().expect("the SIGTERM record");
    assert!(int_line.starts_with("INT "), "{records}");
    assert!(term_line.starts_with("TERM "), "{records}");
    assert!(lines.next().is_none(), "only INT and TERM arrive before SIGKILL: {records}");
    let int_at: f64 =
        int_line.strip_prefix("INT ").expect("the INT prefix").parse().expect("INT timestamp");
    let term_at: f64 =
        term_line.strip_prefix("TERM ").expect("the TERM prefix").parse().expect("TERM timestamp");
    // The handler's own recording can be delayed by a saturated runner, so
    // only the record ordering is asserted here; the SIGKILL wait below is the
    // timing bound.
    assert!(term_at >= int_at, "SIGTERM is recorded after SIGINT, INT {int_at}, TERM {term_at}");
    wait_until("the process-group SIGKILL to take the grandchild", || {
        rustix::process::test_kill_process(grandchild).is_err()
    })
    .await;
}

/// Serializes the tests that install a process-wide `PROBE_OVERRIDE` hook so
/// concurrent tests cannot overwrite each other's hook.
static PROBE_OVERRIDE_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Installs a `PROBE_OVERRIDE` hook for one server name and restores the
/// previous slot when dropped, so a panicking test leaves the slot clean.
struct ProbeOverrideGuard {
    _serial: tokio::sync::MutexGuard<'static, ()>,
    previous: Option<(String, crate::transport::ProbeHook)>,
}

impl ProbeOverrideGuard {
    async fn install(server: &str, hook: crate::transport::ProbeHook) -> Self {
        let serial = PROBE_OVERRIDE_SERIAL.lock().await;
        let previous = crate::transport::PROBE_OVERRIDE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace((server.to_owned(), hook));
        Self { _serial: serial, previous }
    }
}

impl Drop for ProbeOverrideGuard {
    fn drop(&mut self) {
        *crate::transport::PROBE_OVERRIDE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.previous.take();
    }
}

#[tokio::test]
async fn a_connect_probe_waits_without_blocking_the_runtime() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::transport::{ProbeHook, connect_failure_within};

    let server = "slow-probe-test";
    let flag = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&flag);
    let hook: ProbeHook = Arc::new(move |_, _, _| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while !seen.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Some(
            if seen.load(Ordering::SeqCst) { "ran concurrently" } else { "blocked the runtime" }
                .to_owned(),
        )
    });
    let _override = ProbeOverrideGuard::install(server, hook).await;
    let watcher = tokio::spawn({
        let flag = Arc::clone(&flag);
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            flag.store(true, Ordering::SeqCst);
        }
    });
    let budget = ConnectBudget { duration: std::time::Duration::from_secs(5), millis: 5000.0 };
    let result = connect_failure_within(server, "http://127.0.0.1:1/", budget).await;
    let _ = watcher.await;
    assert_eq!(result.as_deref(), Some("ran concurrently"));
}

#[test]
fn the_probe_queue_capacity_covers_the_default_remote_connect_batch() {
    use crate::transport::PROBE_QUEUE_CAPACITY;

    let test = TestHost::new();
    let host = test.host();
    let batch = crate::config::remote_connection_batch_size(&host);
    assert!(
        PROBE_QUEUE_CAPACITY > batch,
        "the probe queue covers a whole remote connect batch with margin: {PROBE_QUEUE_CAPACITY} vs {batch}"
    );
}

#[tokio::test]
async fn a_wedged_probe_worker_bounds_its_pending_queue() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::transport::{PROBE_QUEUE_CAPACITY, ProbeHook, connect_failure_within};

    let server = "bounded-probe-test";
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let calls_hook = Arc::clone(&calls);
    let release_hook = Arc::clone(&release);
    let started_hook = Arc::clone(&started);
    let hook: ProbeHook = Arc::new(move |_, _, _| {
        calls_hook.fetch_add(1, Ordering::SeqCst);
        started_hook.store(true, Ordering::SeqCst);
        while !release_hook.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        None
    });
    let _override = ProbeOverrideGuard::install(server, hook).await;
    let seed_budget = ConnectBudget { duration: Duration::from_secs(5), millis: 5000.0 };
    let waiting_budget = ConnectBudget { duration: Duration::from_millis(500), millis: 500.0 };
    let (results_tx, mut results_rx) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
    // Seed the worker with one probe and wait until it is inside the hook, so
    // the first job is dequeued and every queue slot is free before the
    // remaining probes race for capacity.
    let first_results = results_tx.clone();
    tokio::spawn(async move {
        let outcome = connect_failure_within(server, "http://127.0.0.1:1/", seed_budget).await;
        let _ = first_results.send(outcome);
    });
    let started_wait = tokio::time::timeout(Duration::from_secs(5), async {
        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert!(started_wait.is_ok(), "the probe worker reached the hook");
    let remaining = PROBE_QUEUE_CAPACITY + 6;
    for _ in 0..remaining {
        let results = results_tx.clone();
        tokio::spawn(async move {
            let outcome =
                connect_failure_within(server, "http://127.0.0.1:1/", waiting_budget).await;
            let _ = results.send(outcome);
        });
    }
    drop(results_tx);
    // Every probe spawned while the worker is wedged answers the timeout
    // sentence at its own budget: the queued slots wait for the worker, and
    // the callers past the bound wait for a slot.
    for _ in 0..remaining {
        let result = tokio::time::timeout(Duration::from_secs(2), results_rx.recv())
            .await
            .expect("a probe behind the wedged worker answers at its budget")
            .expect("a probe result");
        assert_eq!(
            result,
            Some(format!("MCP server \"{server}\" connection timed out after 500ms")),
            "a probe behind the wedged worker answers the timeout sentence"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the wedged worker ran only the seed probe");
    release.store(true, Ordering::SeqCst);
    let first = tokio::time::timeout(Duration::from_secs(2), results_rx.recv())
        .await
        .expect("the seed probe settles after release")
        .expect("the seed probe result");
    assert_eq!(first, None, "the seed probe finishes after the worker is released");
    // The trailing probe is sent while the queue drains and runs only after
    // every accepted queued job: the channel is FIFO and the permit it
    // acquires is released only when the worker dequeues a queued job. Its
    // completion is therefore a deterministic drain point for counting the
    // exact accepted bound.
    let after = tokio::time::timeout(
        Duration::from_secs(5),
        connect_failure_within(server, "http://127.0.0.1:1/", seed_budget),
    )
    .await
    .expect("a probe after the queue drains is bounded");
    assert_eq!(after, None, "the probe queue serves again after draining");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        PROBE_QUEUE_CAPACITY + 2,
        "the wedged worker ran the seed probe, the bounded queue and the trailing probe only"
    );
}

#[tokio::test]
async fn probes_past_the_queue_bound_wait_for_a_slot_within_their_budget() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::transport::{PROBE_QUEUE_CAPACITY, ProbeHook, connect_failure_within};

    let server = "waiting-probe-test";
    let release = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let release_hook = Arc::clone(&release);
    let started_hook = Arc::clone(&started);
    let hook: ProbeHook = Arc::new(move |_, _, _| {
        started_hook.store(true, Ordering::SeqCst);
        while !release_hook.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        None
    });
    let _override = ProbeOverrideGuard::install(server, hook).await;
    let budget = ConnectBudget { duration: Duration::from_secs(5), millis: 5000.0 };
    let (results_tx, mut results_rx) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
    let seeded = results_tx.clone();
    tokio::spawn(async move {
        let outcome = connect_failure_within(server, "http://127.0.0.1:1/", budget).await;
        let _ = seeded.send(outcome);
    });
    let started_wait = tokio::time::timeout(Duration::from_secs(5), async {
        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert!(started_wait.is_ok(), "the probe worker reached the hook");
    let remaining = PROBE_QUEUE_CAPACITY + 6;
    let entered = Arc::new(AtomicUsize::new(0));
    for _ in 0..remaining {
        let results = results_tx.clone();
        let entered = Arc::clone(&entered);
        tokio::spawn(async move {
            entered.fetch_add(1, Ordering::SeqCst);
            let outcome = connect_failure_within(server, "http://127.0.0.1:1/", budget).await;
            let _ = results.send(outcome);
        });
    }
    drop(results_tx);
    // Wait until every spawned probe has entered and the queue holds all its
    // permits, so the no-early-timeout assertion below runs against a full
    // queue rather than a scheduler gap.
    let synced = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if entered.load(Ordering::SeqCst) == remaining
                && crate::transport::probe_worker().available_permits() == 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert!(synced.is_ok(), "every probe reached the queue or its slot wait");
    assert!(
        results_rx.try_recv().is_err(),
        "probes past the queue bound wait for a slot instead of answering a timeout"
    );
    release.store(true, Ordering::SeqCst);
    let mut results = Vec::new();
    for _ in 0..=remaining {
        let result = tokio::time::timeout(Duration::from_secs(5), results_rx.recv())
            .await
            .expect("every probe settles after the worker is released")
            .expect("a probe result");
        results.push(result);
    }
    assert!(
        results.iter().all(Option::is_none),
        "every probe waits for a slot and completes after the worker drains: {results:?}"
    );
}

#[tokio::test]
async fn a_response_tail_reader_spawned_after_close_is_aborted() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};

    use futures_util::Stream;

    use crate::transport::stream::{ResponseStreamDispatch, spawn_response_tail_reader};

    struct PendingStream(Arc<AtomicBool>);
    impl Drop for PendingStream {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    impl Stream for PendingStream {
        type Item = Result<Vec<u8>, reqwest::Error>;

        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }

    let test = TestHost::new();
    let host = test.host();
    let wire = test_remote_wire(host.clone(), "http://127.0.0.1:1/mcp", RemoteKind::Http);
    let activity = Arc::clone(&wire.activity);
    activity.close();
    let dropped = Arc::new(AtomicBool::new(false));
    spawn_response_tail_reader(
        host,
        PendingStream(Arc::clone(&dropped)),
        Vec::new(),
        SseFrameScanner::new(),
        true,
        ResponseStreamDispatch { wire, tools_changed: None, notice_owner: None },
        1,
        &activity,
    );
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while !dropped.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        dropped.load(Ordering::SeqCst),
        "the late tail reader is aborted and its stream dropped"
    );
}

#[tokio::test]
async fn closing_a_connection_aborts_a_pending_server_request_handler() {
    use crate::elicitation::{
        ElicitationContext, install_elicitation_context, spawn_answer_server_request_later,
    };
    use crate::host::{LiveSession, LiveSessionCell};

    use super::RecordingControlChannel;

    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let seam_host = test.host();
    let live_session: LiveSessionCell =
        Arc::new(Mutex::new(LiveSession::new("sess-it", "/tmp/transcript-it.jsonl")));
    install_elicitation_context(ElicitationContext {
        host: seam_host.clone(),
        live_session,
        live_cwd: Arc::new(Mutex::new(std::path::PathBuf::from("/work"))),
        prompt_id: Arc::new(Mutex::new(String::new())),
    });
    let wire = test_remote_wire(seam_host.clone(), "http://127.0.0.1:1/mcp", RemoteKind::Http);
    spawn_answer_server_request_later(
        &seam_host,
        wire.clone(),
        "elicitation/create".to_owned(),
        json!({"message": "Proceed?", "requestedSchema": {"type": "object"}}),
        json!(7),
    );
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while wire.activity.pending_elicitations() == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(wire.activity.pending_elicitations(), 1, "the handler opened the elicitation");

    wire.activity.close();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while wire.activity.pending_elicitations() != 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(
        wire.activity.pending_elicitations(),
        0,
        "closing the connection aborts the detached handler"
    );
    assert_eq!(channel.cancel_count(), 1, "closing the connection withdraws the pending ask");
}

#[tokio::test]
async fn spawn_reply_skips_closed_and_modern_connections() {
    use crate::elicitation::{
        ElicitationContext, install_elicitation_context, spawn_answer_server_request_later,
    };
    use crate::host::{LiveSession, LiveSessionCell};

    use super::RecordingControlChannel;

    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let seam_host = test.host();
    let live_session: LiveSessionCell =
        Arc::new(Mutex::new(LiveSession::new("sess-it", "/tmp/transcript-it.jsonl")));
    install_elicitation_context(ElicitationContext {
        host: seam_host.clone(),
        live_session,
        live_cwd: Arc::new(Mutex::new(std::path::PathBuf::from("/work"))),
        prompt_id: Arc::new(Mutex::new(String::new())),
    });
    let params = json!({"message": "Proceed?", "requestedSchema": {"type": "object"}});

    let closed = test_remote_wire(seam_host.clone(), "http://127.0.0.1:1/mcp", RemoteKind::Http);
    closed.activity.close();
    spawn_answer_server_request_later(
        &seam_host,
        closed.clone(),
        "elicitation/create".to_owned(),
        params.clone(),
        json!(900),
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(closed.activity.pending_server_requests(), 0, "a closed connection claims no latch");
    assert!(channel.asks().is_empty(), "a closed connection opens no dialog ask");

    let mut modern =
        test_remote_wire(seam_host.clone(), "http://127.0.0.1:1/mcp", RemoteKind::Http);
    modern.protocol = Some(DISCOVER_VERSION.to_owned());
    spawn_answer_server_request_later(
        &seam_host,
        modern.clone(),
        "elicitation/create".to_owned(),
        params,
        json!(901),
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(modern.activity.pending_server_requests(), 0, "a modern connection claims no latch");
    assert!(channel.asks().is_empty(), "a modern connection opens no dialog ask");
}

#[tokio::test]
async fn ws_reply_skips_the_frame_when_the_handler_aborts_while_the_writer_lock_is_held() {
    use std::time::Duration;

    use tokio::net::TcpListener;

    use crate::transport::answer_server_request_ws;
    use crate::websocket::{Connection, MAX_MESSAGE_BYTES};

    use super::it_support::{accept_ws_connection, install_withdraw_context, read_client_frame};
    use super::{RecordingControlChannel, control_success};

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws acceptor");
    let address = listener.local_addr().expect("ws acceptor address");
    let acceptor = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept ws dial");
        let Some(mut frames) = accept_ws_connection(&mut socket).await else {
            return Vec::new();
        };
        let mut received = Vec::new();
        while let Some((opcode, _fin, payload, consumed)) =
            read_client_frame(&mut socket, &mut frames).await
        {
            frames.drain(..consumed);
            if opcode == 0x1 {
                received.push(payload);
            }
        }
        received
    });

    let channel = RecordingControlChannel::new().with_ask_pending();
    let test = TestHost::new().recording_control(channel.clone());
    let host = install_withdraw_context(&test);

    let connection = Connection::dial(
        &format!("ws://{address}/mcp"),
        &[("Sec-WebSocket-Protocol".to_owned(), "mcp".to_owned())],
    )
    .await
    .expect("dial the ws acceptor");
    let (reader, writer) = connection.split(MAX_MESSAGE_BYTES);
    let writer = Arc::new(tokio::sync::Mutex::new(writer));
    let activity = Arc::new(ConnectionActivity::default());
    let guard = writer.lock().await;
    let mut handler = answer_server_request_ws(
        host,
        "srv".to_owned(),
        Arc::clone(&writer),
        Arc::clone(&activity),
        "elicitation/create".to_owned(),
        json!({"message": "Proceed?", "requestedSchema": {"type": "object"}}),
        json!(900),
    );
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(handler.as_mut().poll(&mut cx).is_pending(), "the handler waits on the pending ask");
    assert_eq!(channel.asks().len(), 1, "the handler opened the dialog ask");
    channel
        .answer_pending(control_success(json!({"action": "accept", "content": {"name": "Ved"}})));
    assert!(
        handler.as_mut().poll(&mut cx).is_pending(),
        "the answered handler parks on the held writer"
    );
    activity.cancel_server_request("900");
    drop(guard);
    tokio::time::timeout(Duration::from_secs(2), handler)
        .await
        .expect("the aborted handler returns");
    drop(writer);
    drop(reader);
    let received = tokio::time::timeout(Duration::from_secs(2), acceptor)
        .await
        .expect("the acceptor finishes")
        .expect("the acceptor task returns");
    assert!(received.is_empty(), "an aborted reply sends no frame");
}

#[tokio::test]
async fn stop_reader_withdraws_pending_asks_before_closing_the_router() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::host::AskCanceller;
    use crate::transport::stdio::{ResponseRouter, stop_reader};

    struct CountingCanceller {
        fires: Arc<AtomicUsize>,
        router: Arc<ResponseRouter>,
        router_closed_at_cancel: Arc<AtomicBool>,
    }

    impl AskCanceller for CountingCanceller {
        fn cancel(&self) {
            self.fires.fetch_add(1, Ordering::SeqCst);
            self.router_closed_at_cancel.store(self.router.is_closed(), Ordering::SeqCst);
        }
    }

    let activity = Arc::new(ConnectionActivity::default());
    let router = Arc::new(ResponseRouter::new());
    let claim = activity.begin_server_request("900");
    let fires = Arc::new(AtomicUsize::new(0));
    let closed_at_cancel = Arc::new(AtomicBool::new(false));
    claim.entry().attach(Arc::new(CountingCanceller {
        fires: Arc::clone(&fires),
        router: Arc::clone(&router),
        router_closed_at_cancel: Arc::clone(&closed_at_cancel),
    }));
    stop_reader(&activity, &router, Some("boom".to_owned()));
    assert_eq!(fires.load(Ordering::SeqCst), 1, "stop_reader aborts the pending handler once");
    assert!(
        !closed_at_cancel.load(Ordering::SeqCst),
        "the abort runs before the router reports the close"
    );
    assert_eq!(
        router.wait("900", None).await,
        Err("boom".to_owned()),
        "the closed router reports the read error"
    );
}

#[test]
fn claim_ws_server_request_checks_the_closed_activity_and_elicitation_abort() {
    use crate::transport::claim_ws_server_request;

    let closed = Arc::new(ConnectionActivity::default());
    closed.close();
    assert!(
        claim_ws_server_request(&closed, "elicitation/create", &json!(900)).is_none(),
        "a closed activity claims no ws server-request latch"
    );
    assert_eq!(
        closed.pending_server_requests(),
        0,
        "no claim is registered on the closed activity"
    );

    let open = Arc::new(ConnectionActivity::default());
    let (claim, abort) = claim_ws_server_request(&open, "elicitation/create", &json!(900))
        .expect("an open activity claims the ws server-request latch");
    assert!(abort.is_some(), "elicitation/create carries an elicitation abort");
    assert_eq!(open.pending_server_requests(), 1, "the open activity registers the claim");
    drop(claim);
    assert_eq!(open.pending_server_requests(), 0, "dropping the claim removes the latch");
}

#[tokio::test]
async fn response_tail_readers_beyond_the_cap_abort_the_oldest() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};

    use futures_util::Stream;

    use crate::call::MAX_CONNECTION_TASKS;
    use crate::transport::stream::{ResponseStreamDispatch, spawn_response_tail_reader};

    struct PendingStream(Arc<AtomicBool>);
    impl Drop for PendingStream {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    impl Stream for PendingStream {
        type Item = Result<Vec<u8>, reqwest::Error>;

        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }

    let test = TestHost::new();
    let host = test.host();
    let wire = test_remote_wire(host.clone(), "http://127.0.0.1:1/mcp", RemoteKind::Http);
    let activity = Arc::clone(&wire.activity);
    let flags: Vec<Arc<AtomicBool>> =
        (0..=MAX_CONNECTION_TASKS).map(|_| Arc::new(AtomicBool::new(false))).collect();
    for flag in &flags {
        spawn_response_tail_reader(
            host.clone(),
            PendingStream(Arc::clone(flag)),
            Vec::new(),
            SseFrameScanner::new(),
            true,
            ResponseStreamDispatch { wire: wire.clone(), tools_changed: None, notice_owner: None },
            1,
            &activity,
        );
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !flags[0].load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(flags[0].load(Ordering::SeqCst), "the oldest tail reader is aborted at the cap");
    assert!(
        !flags[MAX_CONNECTION_TASKS].load(Ordering::SeqCst),
        "the newest tail reader stays live"
    );
    activity.close();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !flags[MAX_CONNECTION_TASKS].load(Ordering::SeqCst)
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        flags[MAX_CONNECTION_TASKS].load(Ordering::SeqCst),
        "closing the connection aborts the remaining tail reader"
    );
}

#[tokio::test]
async fn a_server_reply_post_is_bounded_by_the_connection_timeout() {
    use crate::elicitation::post_server_reply;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind silent reply server");
    let address = listener.local_addr().expect("silent server address");
    let server = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let _socket = socket;
                std::future::pending::<()>().await;
            });
        }
    });
    let test = TestHost::new().env("MCP_TIMEOUT", "100");
    let wire = test_remote_wire(test.host(), &format!("http://{address}/mcp"), RemoteKind::Http);
    let reply = json!({"jsonrpc": "2.0", "id": 7, "result": {}});
    tokio::time::timeout(std::time::Duration::from_secs(2), post_server_reply(&wire, reply))
        .await
        .expect("the reply POST settles inside the connection timeout");
    server.abort();
}
