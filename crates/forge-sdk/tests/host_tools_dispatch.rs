//! End-to-end tests of the host-native tool wire: the `hostTools`
//! declaration on the initialize request, `host_tool_call` requests
//! answered through the real `Client`, an interleaved call during the init
//! handshake, and cancellation of a dispatch task.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forge_sdk::host_tools::{
    HostToolContentBlock, HostToolDecl, HostToolProvider, HostToolReply, HostToolsDeclaration,
    reply_error, reply_text,
};
use forge_sdk::{Client, OptionsBuilder};
use serde_json::{Value, json};

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

struct ProbeHostTools {
    seen: Mutex<Vec<(String, Value)>>,
    declaration: HostToolsDeclaration,
}

impl ProbeHostTools {
    fn new() -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            declaration: HostToolsDeclaration {
                instructions: Some("use the probe host tools".to_owned()),
                tools: vec![
                    HostToolDecl {
                        name: "echo__text".to_owned(),
                        description: "Echo text".to_owned(),
                        input_schema: json!({
                            "type": "object",
                            "properties": {"message": {"type": "string"}}
                        }),
                        deferred: false,
                    },
                    HostToolDecl {
                        name: "echo__image".to_owned(),
                        description: "Echo an image".to_owned(),
                        input_schema: json!({"type": "object"}),
                        deferred: false,
                    },
                    HostToolDecl {
                        name: "fails__always".to_owned(),
                        description: "Always fails".to_owned(),
                        input_schema: json!({"type": "object"}),
                        deferred: true,
                    },
                ],
            },
        }
    }
}

#[async_trait::async_trait]
impl HostToolProvider for ProbeHostTools {
    fn declaration(&self) -> &HostToolsDeclaration {
        &self.declaration
    }

    async fn call(&self, name: &str, input: Value) -> HostToolReply {
        self.seen.lock().expect("seen lock").push((name.to_owned(), input.clone()));
        match name {
            "echo__text" => {
                reply_text(format!("echo: {}", input["message"].as_str().unwrap_or("")))
            }
            "echo__image" => HostToolReply {
                content: vec![
                    HostToolContentBlock::Text { text: "image follows".to_owned() },
                    HostToolContentBlock::Image {
                        data: "AP8Q".to_owned(),
                        mime_type: "image/png".to_owned(),
                    },
                ],
                is_error: false,
            },
            "fails__always" => reply_error("provider failure: boom"),
            other => reply_error(format!("host tool `{other}` is not declared by this host")),
        }
    }
}

/// The real Client wire carries every host tool reply shape: the declared
/// catalogue in initialize, a text reply, an image block, an unadvertised
/// tool's error reply, and a provider failure reply.
#[tokio::test]
async fn host_tool_calls_round_trip_through_the_client_wire() {
    let dir = tempfile::tempdir().expect("tempdir");
    let init_capture = dir.path().join("init.json");
    let responses = dir.path().join("responses.jsonl");
    let provider = Arc::new(ProbeHostTools::new());
    let opts = OptionsBuilder::new()
        .binary(fixture("mock_claude_host_tool.sh"))
        .env("FORGE_TEST_INIT_CAPTURE", init_capture.to_string_lossy().as_ref())
        .env("FORGE_TEST_RESPONSE_LOG", responses.to_string_lossy().as_ref())
        .host_tools(provider.clone())
        .build();
    let (client, mut events) = Client::spawn(opts).await.expect("spawn");

    // (a) the initialize request declares hostTools with instructions and tools.
    let init_raw = std::fs::read_to_string(&init_capture).expect("the init request is captured");
    let init: Value = serde_json::from_str(&init_raw).expect("the init request decodes");
    let host_tools = &init["request"]["hostTools"];
    assert_eq!(host_tools["instructions"], "use the probe host tools");
    let tools = host_tools["tools"].as_array().expect("a declared tools array");
    assert_eq!(tools.len(), 3, "every declared tool rides the declaration: {tools:?}");
    assert_eq!(tools[0]["name"], "echo__text");
    assert_eq!(
        tools[0]["input_schema"]["properties"]["message"]["type"], "string",
        "the input schema rides the declaration: {tools:?}"
    );
    assert_eq!(tools[2]["name"], "fails__always");
    assert_eq!(tools[2]["deferred"], true, "the deferred flag rides the declaration");

    client.send_user_message("run the host tool probes").await.expect("send");
    let msg = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .expect("the fixture finishes its host tool calls")
        .expect("the event stream stays open")
        .expect("the assistant frame decodes");
    assert!(
        matches!(msg, forge_primitives::Message::Assistant { .. }),
        "the completion frame after the tool calls is the assistant message, got {msg:?}"
    );
    client.disconnect().await.expect("disconnect");

    let log = std::fs::read_to_string(&responses).expect("the response log is written");
    let lines: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).expect("a response line decodes"))
        .collect();
    assert_eq!(lines.len(), 4, "one control_response per host tool call: {lines:?}");

    // (b) a declared tool's text reply, matched to its request_id.
    assert_eq!(lines[0]["type"], "control_response");
    assert_eq!(lines[0]["response"]["subtype"], "success");
    assert_eq!(lines[0]["response"]["request_id"], "req_host_text");
    assert_eq!(
        lines[0]["response"]["response"],
        json!({
            "content": [{"type": "text", "text": "echo: hi"}],
            "is_error": false
        })
    );

    // (c) an image content block round-trips with the wire's camelCase mimeType.
    assert_eq!(lines[1]["response"]["request_id"], "req_host_image");
    assert_eq!(
        lines[1]["response"]["response"],
        json!({
            "content": [
                {"type": "text", "text": "image follows"},
                {"type": "image", "data": "AP8Q", "mimeType": "image/png"}
            ],
            "is_error": false
        })
    );

    // (d) an unknown/unadvertised tool name gets an is_error true reply.
    assert_eq!(lines[2]["response"]["request_id"], "req_host_unknown");
    assert_eq!(lines[2]["response"]["subtype"], "success");
    assert_eq!(lines[2]["response"]["response"]["is_error"], true);
    let unknown_text = lines[2]["response"]["response"]["content"][0]["text"]
        .as_str()
        .expect("the unknown-tool reply carries a text block");
    assert!(
        unknown_text.contains("not__declared"),
        "the error reply names the unadvertised tool: {unknown_text}"
    );

    // (e) a provider error reply round-trips with is_error true.
    assert_eq!(lines[3]["response"]["request_id"], "req_host_error");
    assert_eq!(
        lines[3]["response"]["response"],
        json!({
            "content": [{"type": "text", "text": "provider failure: boom"}],
            "is_error": true
        })
    );

    let seen = provider.seen.lock().expect("seen lock").clone();
    assert_eq!(seen.len(), 4, "every host tool call reached the provider: {seen:?}");
    assert_eq!(seen[0], ("echo__text".to_owned(), json!({"message": "hi"})));
    assert_eq!(seen[1], ("echo__image".to_owned(), json!({"mime": "image/png"})));
    assert_eq!(seen[2], ("not__declared".to_owned(), json!({})));
    assert_eq!(seen[3], ("fails__always".to_owned(), json!({"reason": "boom"})));
}

/// A provider that records its start and then waits forever; dropping its
/// future (the abort) flips the shared flag.
struct SlowHostTools {
    started: tokio::sync::mpsc::UnboundedSender<()>,
    dropped: Arc<AtomicBool>,
    started_file: PathBuf,
    declaration: HostToolsDeclaration,
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn single_tool_declaration(name: &str, description: &str) -> HostToolsDeclaration {
    HostToolsDeclaration {
        instructions: None,
        tools: vec![HostToolDecl {
            name: name.to_owned(),
            description: description.to_owned(),
            input_schema: json!({"type": "object"}),
            deferred: false,
        }],
    }
}

#[async_trait::async_trait]
impl HostToolProvider for SlowHostTools {
    fn declaration(&self) -> &HostToolsDeclaration {
        &self.declaration
    }

    async fn call(&self, _name: &str, _input: Value) -> HostToolReply {
        let _guard = DropFlag(Arc::clone(&self.dropped));
        std::fs::write(&self.started_file, b"started").expect("write the start marker");
        let _ = self.started.send(());
        std::future::pending::<HostToolReply>().await
    }
}

/// A provider whose call parks on a gate the test opens after the handshake
/// completes; dropping its future flips the shared flag.
struct GatedHostTools {
    started: tokio::sync::mpsc::UnboundedSender<()>,
    gate: Arc<tokio::sync::Semaphore>,
    dropped: Arc<AtomicBool>,
    declaration: HostToolsDeclaration,
}

#[async_trait::async_trait]
impl HostToolProvider for GatedHostTools {
    fn declaration(&self) -> &HostToolsDeclaration {
        &self.declaration
    }

    async fn call(&self, _name: &str, _input: Value) -> HostToolReply {
        let _guard = DropFlag(Arc::clone(&self.dropped));
        let _ = self.started.send(());
        let _permit = self.gate.acquire().await.expect("the test's gate opens");
        reply_text("held call answered")
    }
}

/// A host_tool_call arriving before the initialize control_response must not
/// block the handshake, and a control_cancel_request during init must abort
/// its dispatch task (dropping the provider's future).
#[tokio::test]
async fn a_host_tool_call_interleaved_during_init_does_not_block_and_a_cancel_aborts_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let started_file = dir.path().join("provider-started");
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let dropped = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(SlowHostTools {
        started: started_tx,
        dropped: Arc::clone(&dropped),
        started_file: started_file.clone(),
        declaration: single_tool_declaration("slow__wait", "Waits forever"),
    });
    let opts = OptionsBuilder::new()
        .binary(fixture("mock_claude_host_tool_init.sh"))
        .env("FORGE_TEST_PROVIDER_STARTED", started_file.to_string_lossy().as_ref())
        .host_tools(provider)
        .build();

    let (client, _events) = tokio::time::timeout(Duration::from_secs(10), Client::spawn(opts))
        .await
        .expect("the init handshake must not wait on an interleaved host_tool_call")
        .expect("spawn succeeds");

    tokio::time::timeout(Duration::from_secs(10), started_rx.recv())
        .await
        .expect("the provider call started during init")
        .expect("a start signal reached the test");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the control_cancel_request during init aborted the dispatch task");

    client.disconnect().await.expect("disconnect");
}

/// A dispatch task that started during a handshake that then fails must be
/// aborted with the failed spawn, not left parked for a seat that never
/// connected: the provider's future is dropped when `Client::spawn` returns
/// `Err`.
#[tokio::test]
async fn a_failed_init_handshake_aborts_a_host_tool_call_started_during_init() {
    let dir = tempfile::tempdir().expect("tempdir");
    let started_file = dir.path().join("provider-started");
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let dropped = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(SlowHostTools {
        started: started_tx,
        dropped: Arc::clone(&dropped),
        started_file: started_file.clone(),
        declaration: single_tool_declaration("slow__wait", "Waits forever"),
    });
    let opts = OptionsBuilder::new()
        .binary(fixture("mock_claude_host_tool_init_error.sh"))
        .env("FORGE_TEST_PROVIDER_STARTED", started_file.to_string_lossy().as_ref())
        .host_tools(provider)
        .build();

    let err = tokio::time::timeout(Duration::from_secs(10), Client::spawn(opts))
        .await
        .expect("the refused handshake settles")
        .expect_err("an initialize error fails the spawn");
    assert!(
        err.to_string().contains("initialize failed"),
        "the spawn surfaces the initialize error: {err}",
    );
    started_rx
        .try_recv()
        .expect("the interleaved host tool call started the provider before initialize failed");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the failed handshake aborted the dispatch task that started during init");
}

/// A host_tool_call started during a handshake that succeeds must keep
/// running after `Client::spawn` returns: the handshake guard disarms so a
/// held call is not aborted as if the spawn had failed, and its reply is
/// still written once the provider answers.
#[tokio::test]
async fn a_host_tool_call_held_across_a_completed_handshake_survives_the_guard_disarm() {
    let dir = tempfile::tempdir().expect("tempdir");
    let response_log = dir.path().join("responses.jsonl");
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(GatedHostTools {
        started: started_tx,
        gate: Arc::clone(&gate),
        dropped: Arc::clone(&dropped),
        declaration: single_tool_declaration("slow__held", "Held until the test opens the gate"),
    });
    let opts = OptionsBuilder::new()
        .binary(fixture("mock_claude_host_tool_init_held.sh"))
        .env("FORGE_TEST_RESPONSE_LOG", response_log.to_string_lossy().as_ref())
        .host_tools(provider)
        .build();

    let (client, _events) = tokio::time::timeout(Duration::from_secs(10), Client::spawn(opts))
        .await
        .expect("the handshake does not wait on the held host_tool_call")
        .expect("spawn succeeds");
    tokio::time::timeout(Duration::from_secs(10), started_rx.recv())
        .await
        .expect("the provider call started during init")
        .expect("a start signal reached the test");
    // The guard's Drop requests the abort on the current-thread runtime; yield
    // once so a regressed disarm drops the provider future before the assert
    // rather than surfacing as a response timeout later.
    tokio::task::yield_now().await;
    assert!(
        !dropped.load(Ordering::SeqCst),
        "the held dispatch survived the handshake guard disarming when spawn returned"
    );

    gate.add_permits(1);
    let logged = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let logged = std::fs::read_to_string(&response_log).unwrap_or_default();
            if logged.contains("req_init_held") {
                return logged;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the held call's control_response is written after the handshake completed");
    let reply: Value =
        serde_json::from_str(logged.lines().next().expect("one logged response line"))
            .expect("the logged response decodes");
    assert_eq!(reply["type"], "control_response");
    assert_eq!(reply["response"]["subtype"], "success");
    assert_eq!(reply["response"]["request_id"], "req_init_held");
    assert_eq!(
        reply["response"]["response"],
        json!({
            "content": [{"type": "text", "text": "held call answered"}],
            "is_error": false
        }),
    );
    client.disconnect().await.expect("disconnect");
}

/// One captured tracing record: its level, target and recorded fields.
#[derive(Clone, Debug)]
struct CapturedRecord {
    level: tracing::Level,
    target: String,
    fields: Vec<(String, String)>,
}

impl CapturedRecord {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Default)]
struct CaptureLogs(Arc<Mutex<Vec<CapturedRecord>>>);

struct RecordedFields(Vec<(String, String)>);

impl tracing::field::Visit for RecordedFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push((field.name().to_owned(), value.to_owned()));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLogs {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = RecordedFields(Vec::new());
        event.record(&mut fields);
        self.0.lock().expect("capture").push(CapturedRecord {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            fields: fields.0,
        });
    }
}

/// A pre-init `control_cancel_request` carrying no request_id leaves a
/// readable debug record on the SDK reader target naming its event.
#[tokio::test]
async fn a_pre_init_cancel_without_a_request_id_logs_its_record() {
    use tracing_subscriber::layer::SubscriberExt as _;

    let capture = CaptureLogs::default();
    let subscriber = tracing_subscriber::registry()
        .with(capture.clone())
        .with(tracing_subscriber::filter::LevelFilter::TRACE);
    let _default = tracing::subscriber::set_default(subscriber);

    let opts =
        OptionsBuilder::new().binary(fixture("mock_claude_cancel_without_id_init.sh")).build();
    let (client, _events) = Client::spawn(opts).await.expect("spawn");
    let record = capture
        .0
        .lock()
        .expect("capture")
        .iter()
        .find(|record| record.field("event_name") == Some("control_cancel_without_request_id"))
        .cloned()
        .expect("the pre-init cancel without a request_id leaves its debug record");
    assert_eq!(record.level, tracing::Level::DEBUG, "the record is a debug breadcrumb");
    assert_eq!(record.target, "sdk.reader", "the record sits on the SDK reader target");
    client.disconnect().await.expect("disconnect");
}
