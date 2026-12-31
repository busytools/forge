//! Ported unit tests for `list.rs`: the retryable code set, the resources
//! listing loop, the legacy and modern list walks, page entry validation and
//! the failure classification helpers.

use std::collections::VecDeque;

use serde_json::{Value, json};

use crate::list::{
    ListFailureKind, RequestFailure, classify_transport_error, fetch_resource_rows,
    fetch_resource_rows_attempt, list_all_walk, list_key, list_modern_tools_checked,
    list_page_entries, list_walk_checked, response_request_failure, ws_list_failure,
};
use crate::transport::schema::{
    ListPageFailure, resource_list_result_failure, retryable_error_code,
};

use super::{ScriptedListSource, ScriptedResourceSource};

fn scripted_list_page(rows: Value, next: Option<&str>) -> Result<Value, ListFailureKind> {
    let mut result = serde_json::Map::new();
    result.insert("resources".to_owned(), rows);
    if let Some(next) = next {
        result.insert("nextCursor".to_owned(), json!(next));
    }
    Ok(json!({"jsonrpc": "2.0", "id": 1, "result": Value::Object(result)}))
}

fn scripted_list_error(code: i64) -> Result<Value, ListFailureKind> {
    Ok(json!({"jsonrpc": "2.0", "id": 1, "error": {"code": code, "message": "e"}}))
}

fn modern_list_response(
    method: &str,
    entries: Vec<Value>,
    next: Option<&str>,
) -> Result<Value, ListPageFailure> {
    let key = list_key(method);
    let mut result = json!({"resultType": "complete", "ttlMs": 0, "cacheScope": "private"});
    result[key] = Value::Array(entries);
    if let Some(next) = next {
        result["nextCursor"] = json!(next);
    }
    Ok(json!({"jsonrpc": "2.0", "id": 0, "result": result}))
}

fn modern_list_tool(name: &str) -> Value {
    json!({"name": name, "inputSchema": {"type": "object"}})
}

#[test]
fn retryable_error_codes_match_the_measured_reference_set() {
    for code in [-32020, -32000, -32002, -32603, -32700, 0] {
        assert!(retryable_error_code(code), "{code} retries");
    }
    for code in [-32001, -32021, -32022, -32600, -32601, -32602] {
        assert!(!retryable_error_code(code), "{code} is terminal");
    }
}

#[test]
fn resource_list_schema_rejects_malformed_pages() {
    assert!(resource_list_result_failure(&json!({"resources": []})).is_none());
    assert!(
        resource_list_result_failure(&json!({
            "resources": [{
                "uri": "file:///x",
                "name": "x",
                "title": "T",
                "description": "d",
                "mimeType": "text/plain",
                "size": 5,
                "icons": [{"src": "data:x", "mimeType": "image/png", "sizes": ["16x16"], "theme": "light"}],
                "annotations": {"audience": ["user"], "priority": 0.5, "lastModified": "2026-01-01T00:00:00Z"},
                "_meta": {"a": 1},
                "custom": "kept-stripped"
            }],
            "nextCursor": "c",
            "_meta": {},
            "ttlMs": 100,
            "cacheScope": "public"
        }))
        .is_none()
    );
    for last_modified in
        ["2026-01-01T00:00:00Z", "2026-01-01T00:00:00.5+05:30", "2024-02-29T23:59:59-08:00"]
    {
        assert!(
            resource_list_result_failure(&json!({
                "resources": [{
                    "uri": "file:///x",
                    "name": "x",
                    "annotations": {"lastModified": last_modified},
                }],
            }))
            .is_none(),
            "the schema accepts {last_modified}"
        );
    }
    for page in [
        json!({"resources": [{"uri": "file:///x"}]}),
        json!({"resources": [{"name": "x"}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "description": 5}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "mimeType": 5}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "size": "big"}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "title": 5}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "icons": [{}]}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "annotations": {"audience": ["other"]}}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "annotations": {"priority": 2}}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "annotations": {"lastModified": "not-a-date"}}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "annotations": {"lastModified": "2026-01-01"}}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "annotations": {"lastModified": "2026-01-01T00:00:00"}}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "annotations": {"lastModified": "2026-01-01T00:00:00+25:00"}}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "annotations": {"lastModified": "2026-02-29T00:00:00Z"}}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x", "_meta": 5}]}),
        json!({"resources": [{"uri": "file:///x", "name": "x"}], "nextCursor": 5}),
        json!({"resources": [{"uri": "file:///x", "name": "x"}], "nextCursor": null}),
        json!({"resources": "no"}),
        json!({}),
        json!({"resources": [], "_meta": 5}),
    ] {
        assert!(resource_list_result_failure(&page).is_some(), "the schema rejects {page}");
    }
}

#[tokio::test]
async fn fetch_resource_rows_retries_and_caps_pages() {
    let mut responses = VecDeque::new();
    for index in 0..30 {
        let next = format!("c{index}");
        responses.push_back(scripted_list_page(
            json!([{"name": format!("p{index}"), "uri": format!("file:///p{index}")}]),
            Some(&next),
        ));
    }
    let mut source = ScriptedResourceSource::new(responses.into_iter().collect());
    let rows = fetch_resource_rows(&mut source, None).await.expect("the capped listing");
    assert_eq!(rows.len(), 20);
    assert_eq!(source.requests.len(), 20);
    assert_eq!(source.requests[0], None);
    assert_eq!(source.requests[1].as_deref(), Some("c0"));

    let mut source = ScriptedResourceSource::new(vec![
        scripted_list_error(-32603),
        scripted_list_page(json!([{"name": "ok", "uri": "file:///ok"}]), None),
    ]);
    let started = std::time::Instant::now();
    let rows = fetch_resource_rows(&mut source, None).await.expect("the retried listing");
    assert_eq!(rows, vec![json!({"name": "ok", "uri": "file:///ok"})]);
    assert_eq!(source.requests.len(), 2);
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(200),
        "the retry waits the first 250 ms rung"
    );
    for code in [-32001, -32601] {
        let mut source = ScriptedResourceSource::new(vec![scripted_list_error(code)]);
        assert!(fetch_resource_rows(&mut source, None).await.is_none(), "code {code} is terminal");
        assert_eq!(source.requests.len(), 1, "code {code} does not retry");
    }
}

#[tokio::test]
async fn fetch_resource_rows_retry_predicate_matches_the_reference() {
    let ok_rows = json!([{"name": "ok", "uri": "file:///ok"}]);
    for kind in [
        ListFailureKind::Transport,
        ListFailureKind::Http(503),
        ListFailureKind::Http(500),
        ListFailureKind::Schema,
    ] {
        let mut source =
            ScriptedResourceSource::new(vec![Err(kind), scripted_list_page(ok_rows.clone(), None)]);
        let rows = fetch_resource_rows(&mut source, None).await;
        assert_eq!(rows, Some(ok_rows.as_array().cloned().unwrap_or_default()));
        assert_eq!(source.requests.len(), 2, "{kind:?} retries once");
    }
    let mut source = ScriptedResourceSource::new(vec![
        scripted_list_error(-32020),
        scripted_list_page(ok_rows.clone(), None),
    ]);
    assert!(fetch_resource_rows(&mut source, None).await.is_some());
    assert_eq!(source.requests.len(), 2, "-32020 is retryable");
    let mut source = ScriptedResourceSource::new(vec![
        scripted_list_page(json!([{"uri": "file:///bad"}]), None),
        scripted_list_page(json!([{"name": "ok", "uri": "file:///ok"}]), None),
    ]);
    assert!(fetch_resource_rows(&mut source, None).await.is_some());
    assert_eq!(source.requests.len(), 2, "a schema failure retries");
    for kind in [
        ListFailureKind::Timeout,
        ListFailureKind::Http(400),
        ListFailureKind::Http(404),
        ListFailureKind::Http(499),
    ] {
        let mut source = ScriptedResourceSource::new(vec![Err(kind), Err(kind)]);
        assert!(fetch_resource_rows(&mut source, None).await.is_none(), "{kind:?} is terminal");
        assert_eq!(source.requests.len(), 1, "{kind:?} does not retry");
    }
    for code in [-32001, -32021, -32022, -32600, -32601, -32602] {
        let mut source = ScriptedResourceSource::new(vec![scripted_list_error(code)]);
        assert!(fetch_resource_rows(&mut source, None).await.is_none(), "code {code} is terminal");
        assert_eq!(source.requests.len(), 1, "code {code} does not retry");
    }
}

#[tokio::test]
async fn a_mid_walk_error_retries_the_whole_list_or_stops_on_a_terminal_code() {
    let first_page = || {
        Ok(json!({"result": {
            "tools": [{"name": "first", "inputSchema": {"type": "object"}}],
            "nextCursor": "t2",
        }}))
    };
    let retryable = || Ok(json!({"error": {"code": -32603, "message": "boom"}}));
    let terminal = || Ok(json!({"error": {"code": -32001, "message": "timeout"}}));
    let mut source = ScriptedListSource::new(vec![
        first_page(),
        retryable(),
        first_page(),
        retryable(),
        first_page(),
        retryable(),
        first_page(),
        retryable(),
    ]);
    let entries = list_all_walk(&mut source, "tools/list", None).await;
    assert!(entries.is_empty(), "a failed walk keeps no entries: {entries:?}");
    assert_eq!(source.requests.len(), 8, "four walks of two pages");
    let cursors: Vec<Option<&str>> =
        source.requests.iter().map(|(_, cursor)| cursor.as_deref()).collect();
    assert_eq!(cursors, [None, Some("t2"), None, Some("t2"), None, Some("t2"), None, Some("t2")]);
    let mut terminal_source = ScriptedListSource::new(vec![first_page(), terminal()]);
    let entries = list_all_walk(&mut terminal_source, "tools/list", None).await;
    assert!(entries.is_empty());
    assert_eq!(terminal_source.requests.len(), 2, "a terminal code walks once");
}

#[tokio::test]
async fn modern_tools_walk_follows_twenty_five_pages() {
    let pages: VecDeque<_> = (1..=25_usize)
        .map(|index| {
            let next = (index < 25).then(|| format!("p{}", index + 1));
            modern_list_response(
                "tools/list",
                vec![modern_list_tool(&format!("t{index}"))],
                next.as_deref(),
            )
        })
        .collect();
    let mut source = ScriptedListSource::new(pages.into_iter().collect()).modern(true);
    let entries = list_modern_tools_checked(&mut source, None)
        .await
        .expect("25 pages stay under the modern cap");
    assert_eq!(source.requests.len(), 25);
    let cursors: Vec<Option<String>> =
        source.requests.iter().map(|(_, cursor)| cursor.clone()).collect();
    let expected_cursors: Vec<Option<String>> = std::iter::once(None)
        .chain((2..=25_usize).map(|index| Some(format!("p{index}"))))
        .collect();
    assert_eq!(cursors, expected_cursors);
    assert!(source.requests.iter().all(|(method, _)| method == "tools/list"));
    let expected_tools: Vec<Value> =
        (1..=25_usize).map(|index| modern_list_tool(&format!("t{index}"))).collect();
    assert_eq!(entries, expected_tools);
    assert_eq!(source.noted_tools, vec![expected_tools]);
}

#[tokio::test]
async fn modern_tools_walk_throws_at_sixty_four_pages() {
    let pages: VecDeque<_> = (1..=70_usize)
        .map(|index| {
            let next = format!("p{}", index + 1);
            modern_list_response(
                "tools/list",
                vec![modern_list_tool(&format!("t{index}"))],
                Some(&next),
            )
        })
        .collect();
    let mut source = ScriptedListSource::new(pages.into_iter().collect()).modern(true);
    let failure = list_modern_tools_checked(&mut source, None)
        .await
        .expect_err("the 65th page is never fetched");
    assert_eq!(failure.kind, ListFailureKind::PaginationExceeded);
    assert!(!failure.retryable(), "the pagination cap is terminal");
    assert_eq!(
        failure.sentence(),
        "tools/list: exceeded listMaxPages (64); server pagination did not terminate"
    );
    assert_eq!(source.requests.len(), 64);
    assert!(source.noted_tools.is_empty(), "a failed walk records no tools");
}

#[tokio::test]
async fn modern_tools_walk_keeps_the_listing_when_page_sixty_four_repeats_a_cursor() {
    let pages: VecDeque<_> = (1..=64_usize)
        .map(|index| {
            let next = if index == 64 { "p2".to_owned() } else { format!("p{}", index + 1) };
            modern_list_response(
                "tools/list",
                vec![modern_list_tool(&format!("t{index}"))],
                Some(&next),
            )
        })
        .collect();
    let mut source = ScriptedListSource::new(pages.into_iter().collect()).modern(true);
    let entries = list_modern_tools_checked(&mut source, None)
        .await
        .expect("a repeated cursor ends the walk before the cap throws");
    let expected_tools: Vec<Value> =
        (1..=64_usize).map(|index| modern_list_tool(&format!("t{index}"))).collect();
    assert_eq!(entries, expected_tools);
    assert_eq!(source.requests.len(), 64);
    assert_eq!(source.noted_tools, vec![expected_tools]);
}

#[tokio::test]
async fn modern_tools_walk_stops_silently_on_a_repeated_cursor() {
    let mut source = ScriptedListSource::new(vec![
        modern_list_response("tools/list", vec![modern_list_tool("t1")], Some("loop")),
        modern_list_response("tools/list", vec![modern_list_tool("t2")], Some("loop")),
    ])
    .modern(true);
    let entries = list_modern_tools_checked(&mut source, None)
        .await
        .expect("a repeated cursor ends the walk without an error");
    let expected = vec![modern_list_tool("t1"), modern_list_tool("t2")];
    assert_eq!(entries, expected);
    assert_eq!(
        source.requests,
        vec![("tools/list".to_owned(), None), ("tools/list".to_owned(), Some("loop".to_owned())),]
    );
    assert_eq!(source.noted_tools, vec![expected]);
}

#[tokio::test]
async fn modern_tools_walk_follows_an_empty_string_cursor() {
    let mut source = ScriptedListSource::new(vec![
        modern_list_response("tools/list", vec![modern_list_tool("t1")], Some("")),
        modern_list_response("tools/list", vec![modern_list_tool("t2")], Some("")),
    ])
    .modern(true);
    let entries = list_modern_tools_checked(&mut source, None)
        .await
        .expect("an empty-string cursor is followed, then ends on the repeat");
    let expected = vec![modern_list_tool("t1"), modern_list_tool("t2")];
    assert_eq!(entries, expected);
    assert_eq!(
        source.requests,
        vec![("tools/list".to_owned(), None), ("tools/list".to_owned(), Some(String::new())),]
    );
    assert_eq!(source.noted_tools, vec![expected]);
}

#[tokio::test]
async fn legacy_list_walk_keeps_the_prompt_page_cap_and_empty_cursor_stop() {
    let pages: VecDeque<_> = (1..=25_usize)
        .map(|index| {
            let next = (index < 25).then(|| format!("p{}", index + 1));
            modern_list_response(
                "prompts/list",
                vec![json!({"name": format!("pr{index}")})],
                next.as_deref(),
            )
        })
        .collect();
    let mut source = ScriptedListSource::new(pages.into_iter().collect()).modern(true);
    let entries = list_walk_checked(&mut source, "prompts/list", None)
        .await
        .expect("the legacy walk keeps its 20-page cap");
    assert_eq!(source.requests.len(), 20, "the legacy cap stops at 20");
    let cursors: Vec<Option<String>> =
        source.requests.iter().map(|(_, cursor)| cursor.clone()).collect();
    let expected_cursors: Vec<Option<String>> = std::iter::once(None)
        .chain((2..=20_usize).map(|index| Some(format!("p{index}"))))
        .collect();
    assert_eq!(cursors, expected_cursors);
    assert_eq!(entries.len(), 20);
    assert_eq!(entries[0]["name"], json!("pr1"));
    assert_eq!(entries[19]["name"], json!("pr20"));

    let mut empty_cursor = ScriptedListSource::new(vec![
        modern_list_response("prompts/list", vec![json!({"name": "only"})], Some("")),
        modern_list_response("prompts/list", vec![json!({"name": "never"})], None),
    ])
    .modern(true);
    let entries = list_walk_checked(&mut empty_cursor, "prompts/list", None)
        .await
        .expect("the empty cursor ends the page walk");
    assert_eq!(entries, vec![json!({"name": "only"})]);
    assert_eq!(empty_cursor.requests.len(), 1);
}

#[tokio::test]
async fn modern_resource_refetch_validates_the_modern_page_schema() {
    let mut source = ScriptedResourceSource::new(vec![Ok(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"resources": []},
    }))])
    .modern(true);
    let failure = fetch_resource_rows_attempt(&mut source, None)
        .await
        .expect_err("a page without the modern envelope fails");
    assert_eq!(failure.kind, ListFailureKind::Schema);
    assert_eq!(source.requests.len(), 1);
}

#[test]
fn response_request_failure_classification_follows_the_timeout_sentence() {
    let timeout = response_request_failure(crate::config::MCP_TIMEOUT_SENTENCE.to_owned());
    assert_eq!(timeout.kind, ListFailureKind::Timeout);
    assert_eq!(timeout.message(), crate::config::MCP_TIMEOUT_SENTENCE);
    let transport = response_request_failure("boom".to_owned());
    assert_eq!(transport.kind, ListFailureKind::Transport);
    assert_eq!(
        classify_transport_error(crate::config::MCP_TIMEOUT_SENTENCE),
        ListFailureKind::Timeout
    );
    assert_eq!(classify_transport_error("other"), ListFailureKind::Transport);
    assert_eq!(ws_list_failure(crate::transport::WS_CONNECTION_CLOSED), ListFailureKind::Closed);
    assert_eq!(ws_list_failure(crate::config::MCP_TIMEOUT_SENTENCE), ListFailureKind::Timeout);
    assert_eq!(ws_list_failure("other"), ListFailureKind::Transport);
    let request = RequestFailure::http_with_body(400, "body".to_owned(), "failure");
    assert_eq!(request.kind, ListFailureKind::Http(400));
    assert_eq!(request.message(), "failure");
    assert_eq!(RequestFailure::timeout("late").kind, ListFailureKind::Timeout);
    assert_eq!(RequestFailure::transport("x").kind, ListFailureKind::Transport);
}

#[test]
fn list_page_failure_retryable_and_sentence_follow_the_classification() {
    let retryable = ListPageFailure {
        kind: ListFailureKind::JsonRpc(Some(-32603)),
        message: Some("failure".to_owned()),
    };
    assert!(retryable.retryable());
    assert_eq!(retryable.sentence(), "failure");
    let terminal = ListPageFailure {
        kind: ListFailureKind::JsonRpc(Some(-32001)),
        message: Some("timeout".to_owned()),
    };
    assert!(!terminal.retryable());
    assert_eq!(terminal.sentence(), "timeout");
    let schema = ListPageFailure { kind: ListFailureKind::Schema, message: None };
    assert!(schema.retryable());
    assert_eq!(schema.sentence(), "tools/list failed the reply parse");
    for (kind, expected) in [
        (ListFailureKind::Transport, true),
        (ListFailureKind::Schema, true),
        (ListFailureKind::Timeout, false),
        (ListFailureKind::Closed, false),
        (ListFailureKind::PaginationExceeded, false),
        (ListFailureKind::Http(503), true),
        (ListFailureKind::Http(400), false),
        (ListFailureKind::JsonRpc(None), true),
    ] {
        assert_eq!(kind.retryable(), expected, "{kind:?}");
    }
}

#[test]
fn list_keys_and_page_entries_validation() {
    assert_eq!(list_key("tools/list"), "tools");
    assert_eq!(list_key("prompts/list"), "prompts");
    assert_eq!(list_key("resources/list"), "resources");
    let tool = json!({"name": "t", "inputSchema": {"type": "object"}});
    let entries =
        list_page_entries("tools/list", &json!({"tools": [tool]}), false).expect("a valid page");
    assert_eq!(entries.len(), 1);
    let error = list_page_entries("tools/list", &json!({"tools": [{"name": 5}]}), false)
        .expect_err("a malformed tool fails the page");
    assert!(error.starts_with("Invalid result for tools/list: "), "{error}");
}
