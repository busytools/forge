//! Ported unit tests for `client.rs`: the modern `input_required` decode and
//! replay helpers, the cancellation lines, the malformed-result sentences and
//! the tool-argument depth bound. Client-driving tests need a live transport
//! and are left to the integration slice.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::call::{CallActivity, ConnectionActivity, TIMEOUT_CANCEL_REASON, abort_cancel_reason};
use crate::client::{
    DecodedModernResult, InputRequiredError, apply_input_required_params, call_params_with_replay,
    cancelled_notification, cancelled_params, decode_modern_input_required_result,
    fulfil_input_request, fulfil_input_required, input_required_max_rounds_sentence,
    invalid_input_request, malformed_tool_result_sentence, mcp_arguments_over_stack_limit,
    params_with_replay, stdio_cancelled_line,
};
use crate::config::DISCOVER_VERSION;
use crate::host::AbortReason;

use super::TestHost;

#[test]
fn a_modern_result_decodes_input_required_and_rejects_an_empty_one() {
    let invalid =
        |method: &str, value: Value| match decode_modern_input_required_result(method, value) {
            DecodedModernResult::Invalid(message) => Some(message),
            _ => None,
        };
    assert_eq!(
        invalid("tools/call", json!({"resultType": "input_required"})).expect("neither is invalid"),
        "Invalid result for tools/call: input_required carries neither inputRequests nor requestState (every input_required result must include at least one of the two)"
    );
    assert_eq!(
        invalid("prompts/get", json!({"resultType": "input_required"})),
        Some(
            "Invalid result for prompts/get: input_required carries neither inputRequests nor requestState (every input_required result must include at least one of the two)".to_owned()
        )
    );
    assert!(
        invalid("resources/read", json!({"resultType": "input_required", "inputRequests": {}}))
            .is_some_and(|message| message.contains("carries neither")),
        "an empty inputRequests and no string requestState is invalid"
    );
    match decode_modern_input_required_result(
        "prompts/get",
        json!({"resultType": "input_required", "requestState": "st-x"}),
    ) {
        DecodedModernResult::InputRequired { input_requests, request_state } => {
            assert!(input_requests.is_empty());
            assert_eq!(request_state.as_deref(), Some("st-x"));
        }
        _ => panic!("a string requestState is input_required"),
    }
    match decode_modern_input_required_result(
        "resources/read",
        json!({
            "resultType": "input_required",
            "inputRequests": {"k1": {"method": "roots/list"}},
            "requestState": 7,
        }),
    ) {
        DecodedModernResult::InputRequired { input_requests, request_state } => {
            assert_eq!(input_requests.len(), 1);
            assert_eq!(request_state, None);
        }
        _ => panic!("inputRequests alone is input_required"),
    }
    match decode_modern_input_required_result(
        "tools/call",
        json!({"resultType": "complete", "content": []}),
    ) {
        DecodedModernResult::Complete(result) => {
            assert_eq!(result, json!({"resultType": "complete", "content": []}));
        }
        _ => panic!("a complete result passes through"),
    }
}

#[tokio::test(start_paused = true)]
async fn an_input_required_replay_adds_only_the_present_fields() {
    let test = TestHost::new().installed_cwd(Path::new("/work"));
    let host = test.host();
    let activity = CallActivity::new(Arc::new(ConnectionActivity::default()));
    let mut input_requests = Map::new();
    input_requests.insert("r1".to_owned(), json!({"method": "roots/list"}));
    let replay =
        fulfil_input_required(&host, "srv", &input_requests, Some("st-1".to_owned()), &activity)
            .await
            .expect("roots are fulfilled");
    let params =
        call_params_with_replay("echo", &json!({"q": "hi"}), Some("toolu_1"), 2, Some(&replay));
    assert_eq!(
        params,
        json!({
            "name": "echo",
            "arguments": {"q": "hi"},
            "_meta": {"claudecode/toolUseId": "toolu_1", "progressToken": 2},
            "inputResponses": {"r1": {"roots": [{"uri": "file:///work"}]}},
            "requestState": "st-1",
        })
    );
    let mut applied = Map::new();
    applied.insert("name".to_owned(), json!("echo"));
    apply_input_required_params(&mut applied, Some(&replay));
    assert_eq!(applied["name"], json!("echo"));
    assert!(applied.contains_key("inputResponses"));
    assert_eq!(applied["requestState"], json!("st-1"));
    let mut untouched = Map::new();
    apply_input_required_params(&mut untouched, None);
    assert!(untouched.is_empty());

    let state_only =
        fulfil_input_required(&host, "srv", &Map::new(), Some("st-x".to_owned()), &activity)
            .await
            .expect("state-only replay");
    let params = call_params_with_replay("echo", &json!({}), None, 3, Some(&state_only));
    assert_eq!(params.get("requestState"), Some(&json!("st-x")));
    assert!(params.get("inputResponses").is_none());
    let responses_only = fulfil_input_required(&host, "srv", &input_requests, None, &activity)
        .await
        .expect("responses-only replay");
    let params = call_params_with_replay("echo", &json!({}), None, 4, Some(&responses_only));
    assert_eq!(
        params.get("inputResponses"),
        Some(&json!({"r1": {"roots": [{"uri": "file:///work"}]}}))
    );
    assert!(params.get("requestState").is_none());
    assert_eq!(
        params_with_replay(Some(&json!({"name": "review"})), Some(&state_only)),
        Some(json!({"name": "review", "requestState": "st-x"}))
    );
    assert_eq!(params_with_replay(None, Some(&state_only)), Some(json!({"requestState": "st-x"})));
    assert_eq!(params_with_replay(None, None), None);
    assert_eq!(
        params_with_replay(Some(&json!({"name": "review"})), None),
        Some(json!({"name": "review"}))
    );
}

#[tokio::test]
async fn fulfil_input_required_fulfils_roots_and_rejects_malformed_entries() {
    let test = TestHost::new().installed_cwd(Path::new("/work"));
    let host = test.host();
    let activity = CallActivity::new(Arc::new(ConnectionActivity::default()));
    let invalid = |result: Result<Value, InputRequiredError>| match result {
        Err(InputRequiredError::InvalidResult(message)) => Some(message),
        other => panic!("expected InvalidResult, got {other:?}"),
    };
    assert_eq!(
        invalid(fulfil_input_request(&host, "srv", "k", &json!({}), &activity).await),
        Some(invalid_input_request(
            "k",
            "each inputRequests entry must be an embedded request object with a method",
        ))
    );
    assert_eq!(
        invalid(fulfil_input_request(&host, "srv", "k", &json!([]), &activity).await),
        Some(invalid_input_request(
            "k",
            "each inputRequests entry must be an embedded request object with a method",
        ))
    );
    assert_eq!(
        invalid(
            fulfil_input_request(&host, "srv", "k", &json!({"method": "other"}), &activity).await
        ),
        Some(invalid_input_request(
            "k",
            "'other' is not an embedded request the 2026-07-28 revision defines (expected elicitation/create, sampling/createMessage, or roots/list)",
        ))
    );
    let sampling = fulfil_input_request(
        &host,
        "srv",
        "k",
        &json!({"method": "sampling/createMessage"}),
        &activity,
    )
    .await;
    assert!(
        matches!(
            sampling,
            Err(InputRequiredError::Sdk(message))
                if message == "Cannot fulfil input request 'k': no handler is registered for 'sampling/createMessage' on this client. Declare the corresponding capability and register a handler, or handle input_required results manually."
        ),
        "unexpected sampling reply"
    );
    assert_eq!(
        fulfil_input_request(&host, "srv", "k", &json!({"method": "roots/list"}), &activity)
            .await
            .expect("roots are fulfilled"),
        json!({"roots": [{"uri": "file:///work"}]})
    );
}

#[test]
fn cancelled_params_and_lines_follow_the_reference() {
    assert_eq!(
        cancelled_params(1, TIMEOUT_CANCEL_REASON),
        json!({
            "requestId": 1,
            "reason": "SdkError: Request timed out",
        })
    );
    assert_eq!(
        cancelled_notification(&cancelled_params(1, TIMEOUT_CANCEL_REASON)),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 1, "reason": "SdkError: Request timed out"},
        })
    );
    assert_eq!(
        stdio_cancelled_line(1, TIMEOUT_CANCEL_REASON, None),
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1,"reason":"SdkError: Request timed out"}}"#
    );
    assert_eq!(
        stdio_cancelled_line(1, TIMEOUT_CANCEL_REASON, Some(DISCOVER_VERSION)),
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1,"reason":"SdkError: Request timed out","_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"forge","title":"Forge","version":""},"io.modelcontextprotocol/clientCapabilities":{"roots":{"listChanged":true},"elicitation":{}}}}}"#
    );
    assert_eq!(abort_cancel_reason(AbortReason::Cancelled), "AbortError: remote-cancel");
}

#[test]
fn input_required_sentences_match_the_reference() {
    assert_eq!(
        malformed_tool_result_sentence("probe", "Invalid result for tools/call: bad"),
        "MCP server \"probe\" returned a malformed result that failed schema validation: Invalid result for tools/call: bad"
    );
    assert_eq!(invalid_input_request("key", "detail"), "Invalid input request 'key': detail");
    assert_eq!(
        input_required_max_rounds_sentence("prompts/get"),
        "Multi-round-trip request 'prompts/get' still required input after 10 rounds (inputRequired.maxRounds)"
    );
    assert_eq!(InputRequiredError::Timeout.into_message(), "Request timed out");
    assert_eq!(InputRequiredError::Request("boom".to_owned()).into_message(), "boom");
    assert_eq!(InputRequiredError::InvalidResult("bad".to_owned()).into_message(), "bad");
    assert_eq!(InputRequiredError::Protocol("protocol".to_owned()).into_message(), "protocol");
    assert_eq!(InputRequiredError::Sdk("sdk".to_owned()).into_message(), "sdk");
}

#[test]
fn mcp_arguments_over_stack_limit_pins_the_reference_depth_boundary() {
    let arguments = |depth: usize| {
        let mut nested = json!(0);
        for _ in 0..depth {
            nested = Value::Array(vec![nested]);
        }
        let mut map = Map::new();
        map.insert("a".to_owned(), nested);
        Value::Object(map)
    };
    let within = arguments(39_997);
    let within_depth = crate::support::value_depth(&within);
    let within_over = mcp_arguments_over_stack_limit(&within);
    crate::support::drop_deep(within);
    assert_eq!(within_depth, 39_999);
    assert!(!within_over);
    let over = arguments(39_998);
    let over_depth = crate::support::value_depth(&over);
    let over_over = mcp_arguments_over_stack_limit(&over);
    crate::support::drop_deep(over);
    assert_eq!(over_depth, 40_000);
    assert!(over_over);
}

#[tokio::test]
async fn send_whole_frame_tracks_its_task_on_the_connection_activity() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use crate::client::send_whole_frame;

    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let connection = Arc::new(ConnectionActivity::default());
    let writer = Arc::new(tokio::sync::Mutex::new(()));
    let started = Arc::new(AtomicBool::new(false));
    let started_flag = Arc::clone(&started);
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&dropped);
    let tracker = Arc::clone(&connection);
    let open_connection = Arc::clone(&connection);
    send_whole_frame(
        Arc::clone(&writer),
        tokio::time::Instant::now() + Duration::from_secs(5),
        move || !open_connection.is_closed(),
        move |guard| async move {
            let _guard = guard;
            started_flag.store(true, Ordering::SeqCst);
            let _drop = SetOnDrop(flag);
            std::future::pending::<Result<(), String>>().await
        },
        move |abort| tracker.track_abort_handle(abort),
    )
    .await
    .expect("the frame is queued");
    let parked = tokio::time::Instant::now() + Duration::from_secs(2);
    while !started.load(Ordering::SeqCst) && tokio::time::Instant::now() < parked {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(started.load(Ordering::SeqCst), "the write task starts and parks");
    assert!(!dropped.load(Ordering::SeqCst), "the write task parks holding the writer guard");
    assert!(writer.try_lock().is_err(), "the parked write holds the writer guard");
    connection.close();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !dropped.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(dropped.load(Ordering::SeqCst), "closing the connection aborts the write task");
    let released = tokio::time::Instant::now() + Duration::from_secs(2);
    while writer.try_lock().is_err() && tokio::time::Instant::now() < released {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(writer.try_lock().is_ok(), "the aborted write task releases the writer guard");
}

#[tokio::test]
async fn send_whole_frame_writes_nothing_when_closed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use crate::client::send_whole_frame;

    let writer = Arc::new(tokio::sync::Mutex::new(()));
    let wrote = Arc::new(AtomicBool::new(false));
    let wrote_flag = Arc::clone(&wrote);
    let open = Arc::new(AtomicBool::new(false));
    let open_flag = Arc::clone(&open);
    // Hold the writer across the call: a frame that tried to acquire it before
    // checking liveness would answer the busy-writer sentence at its deadline
    // instead of the connection-closed sentence.
    let held = Arc::clone(&writer).lock_owned().await;
    let result = send_whole_frame(
        Arc::clone(&writer),
        tokio::time::Instant::now() + Duration::from_millis(100),
        move || open_flag.load(Ordering::SeqCst),
        move |guard| async move {
            let _guard = guard;
            wrote_flag.store(true, Ordering::SeqCst);
            Ok(())
        },
        |_| {},
    )
    .await;
    assert_eq!(result, Err("Connection closed".to_owned()));
    assert!(!wrote.load(Ordering::SeqCst), "a closed connection never starts the write");
    drop(held);
}

#[tokio::test]
async fn send_whole_frame_checks_open_before_writing_at_task_entry() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use crate::client::send_whole_frame;

    let writer = Arc::new(tokio::sync::Mutex::new(()));
    let wrote = Arc::new(AtomicBool::new(false));
    let wrote_flag = Arc::clone(&wrote);
    let open = Arc::new(AtomicBool::new(true));
    let open_flag = Arc::clone(&open);
    let result = send_whole_frame(
        Arc::clone(&writer),
        tokio::time::Instant::now() + Duration::from_secs(5),
        move || open_flag.load(Ordering::SeqCst),
        move |guard| async move {
            let _guard = guard;
            wrote_flag.store(true, Ordering::SeqCst);
            Ok(())
        },
        |_| {},
    )
    .await;
    assert_eq!(result, Ok(()));
    open.store(false, Ordering::SeqCst);
    tokio::task::yield_now().await;
    assert!(!wrote.load(Ordering::SeqCst), "the task rechecks liveness before writing");
    assert!(writer.try_lock().is_ok(), "the task did not hold the writer");
}

#[tokio::test(start_paused = true)]
async fn list_all_tools_walk_retry_sleep_returns_the_timeout_at_the_deadline() {
    use std::time::Duration;

    use crate::client::list_all_tools_walk;
    use crate::config::MCP_TIMEOUT_SENTENCE;
    use crate::list::ListFailureKind;
    use crate::transport::schema::ListPageFailure;

    let failure = || {
        Err(ListPageFailure { kind: ListFailureKind::Schema, message: Some("bad page".to_owned()) })
    };
    let mut source = super::ScriptedListSource::new(vec![failure(), failure(), failure()]);
    let started = tokio::time::Instant::now();
    let deadline = started + Duration::from_millis(300);
    let result = list_all_tools_walk(&mut source, Some(deadline)).await;
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    assert_eq!(
        source.requests.len(),
        2,
        "the second retry wait is clamped to the deadline instead of sleeping the full delay"
    );
    assert!(started.elapsed() >= Duration::from_millis(300), "the retry wait ran to the deadline");
}
