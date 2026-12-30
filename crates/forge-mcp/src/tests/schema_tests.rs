//! Ported unit tests for schema validation and config wire schemas:
//! `transport/schema.rs`, the `transport/stdio.rs` result validators, the
//! modern-era list/prompt/resource schemas, the probe classification and the
//! modern output-schema compiler/validator.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::client::InputRequiredError;
use crate::config::DISCOVER_VERSION;
use crate::control::staged::CONTROL_RESOURCE_MAX_CHARS;
use crate::list::list_page_entries;
use crate::tools::modern_listen_filter;
use crate::transport::remote::{
    exclude_invalid_x_mcp_header_tools, x_mcp_header_scan, x_mcp_param_headers,
};
use crate::transport::schema::{
    ApiRejection, JSON_SCHEMA_2020_12_SCHEMA, JSON_SCHEMA_2020_12_SCHEMA_HTTP, ListPageFailure,
    RootCombinators, analyze_root_combinators, api_schema_rejection, classify_probe_body,
    classify_probe_message, classify_probe_sse, compile_output_schema, enveloped_params,
    gate_hostnames_match, initialize_result_failure, invalid_type, modern_list_result_failure,
    output_validator_for_tool, parse_tools_page, prompt_entry_valid, resource_entry_valid,
    resource_list_result_failure, retryable_error_code, safe_int_issue, tool_annotations_valid,
    tool_execution_valid, tool_schema_gate_matches, validate_modern_tool_output,
};
use crate::transport::stdio::{
    PromptTransport, Schema, SchemaIssue, ZOD_ISO_DATETIME_WITH_OFFSET_PATTERN,
    content_block_schema, iso_datetime_with_offset_valid, meta_schema, prompt_connection_sentence,
    prompt_request_failure_sentence, prompt_result_failure, read_control_resource_result,
    request_round_within_deadline, schema_issues, validate_tool_call_result,
};
use crate::transport::stream::{json_parse_sentence, probe_timeout_sentence};
use crate::transport::{ConnectionStatus, NegotiatedEra, Transport};

use super::{ScriptedListSource, TestHost};

fn stdio_transport() -> Transport {
    Transport::Stdio { command: "node".to_owned(), args: Vec::new(), env: BTreeMap::new() }
}

fn http_transport(url: &str) -> Transport {
    Transport::Http { url: url.to_owned(), headers: BTreeMap::new(), headers_helper: None }
}

fn output_errors(schema: &Value, value: &Value) -> Option<String> {
    compile_output_schema(schema).expect("the test schema compiles").error_message(value)
}

// ---------------------------------------------------------------------------
// Schema issue construction
// ---------------------------------------------------------------------------

#[test]
fn meta_schema_progress_token_requires_a_safe_integer() {
    let issues =
        |token: Value| schema_issues(&meta_schema(), Some(&json!({"progressToken": token})));
    for token in [json!("s"), json!(9_007_199_254_740_991_i64), json!(1.0)] {
        assert!(issues(token.clone()).is_empty(), "a valid progressToken passes: {token}");
    }
    for (token, expected, continues) in [
        (
            json!(1.5),
            r#"{"code":"invalid_union","errors":[[{"expected":"string","code":"invalid_type","path":[],"message":"Invalid input"}],[{"expected":"int","format":"safeint","code":"invalid_type","path":[],"message":"Invalid input"}]],"path":["progressToken"],"message":"Invalid input"}"#,
            false,
        ),
        (
            json!(9_007_199_254_740_992_u64),
            r#"{"code":"too_big","maximum":9007199254740991,"note":"Integers must be within the safe integer range.","origin":"int","inclusive":true,"path":["progressToken"],"message":"Invalid input"}"#,
            true,
        ),
        (
            json!(-9_007_199_254_740_993_i64),
            r#"{"code":"too_small","minimum":-9007199254740991,"note":"Integers must be within the safe integer range.","origin":"int","inclusive":true,"path":["progressToken"],"message":"Invalid input"}"#,
            true,
        ),
        (
            json!(true),
            r#"{"code":"invalid_union","errors":[[{"expected":"string","code":"invalid_type","path":[],"message":"Invalid input"}],[{"expected":"number","code":"invalid_type","path":[],"message":"Invalid input"}]],"path":["progressToken"],"message":"Invalid input"}"#,
            false,
        ),
    ] {
        let found = issues(token.clone());
        assert_eq!(found.len(), 1, "{token}");
        assert_eq!(crate::support::json_text(&found[0].value), expected, "{token}");
        assert_eq!(found[0].continues, continues, "{token}");
    }
}

#[test]
fn initialize_result_failure_rejects_the_sdk_schema_violations() {
    let base = || {
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "serverInfo": {"name": "probe", "version": "1.0.0"},
        })
    };
    let server_info = |info: Value| {
        let mut result = base();
        result["serverInfo"] = info;
        result
    };
    let capabilities = |caps: Value| {
        let mut result = base();
        result["capabilities"] = caps;
        result
    };
    let valid = json!({
        "_meta": {
            "progressToken": 7,
            "io.modelcontextprotocol/related-task": {"taskId": "task-1"},
        },
        "protocolVersion": "2025-11-25",
        "capabilities": {
            "experimental": {"probe": {"enabled": true}},
            "logging": {},
            "completions": {},
            "prompts": {"listChanged": true},
            "resources": {"subscribe": true, "listChanged": false},
            "tools": {"listChanged": true},
            "tasks": {
                "list": {},
                "cancel": {},
                "requests": {"tools": {"call": {}}},
            },
            "extensions": {"io.modelcontextprotocol/skills": {"directoryRead": true}},
        },
        "serverInfo": {
            "name": "probe",
            "title": "Probe Server",
            "icons": [{
                "src": "icon.png",
                "mimeType": "image/png",
                "sizes": ["48x48"],
                "theme": "light",
            }],
            "version": "1.0.0",
            "websiteUrl": "https://example.com",
            "description": "A probe server",
        },
        "instructions": "Use the probe.",
    });
    assert_eq!(initialize_result_failure(&valid), None, "a valid full result passes");
    let unknown = json!({
        "_meta": {
            "progressToken": "tok",
            "io.modelcontextprotocol/related-task": {"taskId": "task-1", "extra": true},
            "extra": "meta",
        },
        "protocolVersion": "2025-11-25",
        "capabilities": {
            "experimental": {"probe": {"enabled": true, "nested": [1, 2]}},
            "logging": {"unknown": true},
            "completions": {"unknown": true},
            "prompts": {"listChanged": false, "extra": 1},
            "resources": {"subscribe": false, "listChanged": true, "extra": 1},
            "tools": {"listChanged": true, "extra": 1},
            "tasks": {
                "list": {},
                "cancel": {},
                "requests": {"tools": {"call": {}}, "extra": 1},
                "extra": 1,
            },
            "extensions": {"io.modelcontextprotocol/skills": {"directoryRead": true, "extra": 1}},
            "extra": 1,
        },
        "serverInfo": {
            "name": "probe",
            "title": "Probe",
            "icons": [{
                "src": "i",
                "mimeType": "image/png",
                "sizes": ["1x1"],
                "theme": "dark",
                "extra": 1,
            }],
            "version": "1.0.0",
            "websiteUrl": "https://example.com",
            "description": "probe",
            "extra": 1,
        },
        "instructions": "hi",
        "extra": 1,
    });
    assert_eq!(initialize_result_failure(&unknown), None, "unknown keys pass everywhere");
    let title_sentence = initialize_result_failure(&server_info(json!({
        "name": "probe",
        "version": "1.0.0",
        "title": 5,
    })))
    .expect("title: 5 fails");
    assert_eq!(
        title_sentence,
        "Invalid result for initialize: [\n  {\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"serverInfo\",\n      \"title\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    let mut instructions = base();
    instructions["instructions"] = json!(5);
    let mut meta = base();
    meta["_meta"] = json!({"progressToken": true});
    let cases: Vec<(&str, Value, Value)> = vec![
        (
            "title wrong type",
            server_info(json!({"name": "probe", "version": "1.0.0", "title": 5})),
            json!([{
                "expected": "string",
                "code": "invalid_type",
                "path": ["serverInfo", "title"],
                "message": "Invalid input",
            }]),
        ),
        (
            "icons not array",
            server_info(json!({"name": "probe", "version": "1.0.0", "icons": 5})),
            json!([{
                "expected": "array",
                "code": "invalid_type",
                "path": ["serverInfo", "icons"],
                "message": "Invalid input",
            }]),
        ),
        (
            "icon src missing",
            server_info(json!({"name": "probe", "version": "1.0.0", "icons": [{}]})),
            json!([{
                "expected": "string",
                "code": "invalid_type",
                "path": ["serverInfo", "icons", 0, "src"],
                "message": "Invalid input",
            }]),
        ),
        (
            "sizes not array",
            server_info(json!({
                "name": "probe",
                "version": "1.0.0",
                "icons": [{"src": "i", "sizes": "48x48"}],
            })),
            json!([{
                "expected": "array",
                "code": "invalid_type",
                "path": ["serverInfo", "icons", 0, "sizes"],
                "message": "Invalid input",
            }]),
        ),
        (
            "sizes element bad",
            server_info(json!({
                "name": "probe",
                "version": "1.0.0",
                "icons": [{"src": "i", "sizes": ["48x48", 5]}],
            })),
            json!([{
                "expected": "string",
                "code": "invalid_type",
                "path": ["serverInfo", "icons", 0, "sizes", 1],
                "message": "Invalid input",
            }]),
        ),
        (
            "theme invalid value",
            server_info(json!({
                "name": "probe",
                "version": "1.0.0",
                "icons": [{"src": "i", "theme": "blue"}],
            })),
            json!([{
                "code": "invalid_value",
                "values": ["light", "dark"],
                "path": ["serverInfo", "icons", 0, "theme"],
                "message": "Invalid input",
            }]),
        ),
        (
            "capabilities.tools null",
            capabilities(json!({"tools": null})),
            json!([{
                "expected": "object",
                "code": "invalid_type",
                "path": ["capabilities", "tools"],
                "message": "Invalid input",
            }]),
        ),
        (
            "capabilities.experimental not object",
            capabilities(json!({"experimental": 5})),
            json!([{
                "expected": "record",
                "code": "invalid_type",
                "path": ["capabilities", "experimental"],
                "message": "Invalid input",
            }]),
        ),
        (
            "capabilities.experimental bad value",
            capabilities(json!({"experimental": {"a": 1}})),
            json!([{
                "expected": "record",
                "code": "invalid_type",
                "path": ["capabilities", "experimental", "a"],
                "message": "Invalid input",
            }]),
        ),
        (
            "instructions wrong type",
            instructions,
            json!([{
                "expected": "string",
                "code": "invalid_type",
                "path": ["instructions"],
                "message": "Invalid input",
            }]),
        ),
        (
            "_meta.progressToken true",
            meta,
            json!([{
                "code": "invalid_union",
                "errors": [
                    [{
                        "expected": "string",
                        "code": "invalid_type",
                        "path": [],
                        "message": "Invalid input",
                    }],
                    [{
                        "expected": "number",
                        "code": "invalid_type",
                        "path": [],
                        "message": "Invalid input",
                    }],
                ],
                "path": ["_meta", "progressToken"],
                "message": "Invalid input",
            }]),
        ),
    ];
    for (name, result, expected) in cases {
        let sentence = initialize_result_failure(&result)
            .unwrap_or_else(|| panic!("{name}: expected an initialize result failure"));
        let issues: Value = serde_json::from_str(
            sentence
                .strip_prefix("Invalid result for initialize: ")
                .unwrap_or_else(|| panic!("{name}: missing the failure prefix: {sentence}")),
        )
        .unwrap_or_else(|error| panic!("{name}: issues do not parse: {error}: {sentence}"));
        assert_eq!(issues, expected, "{name}");
    }
    let multi = json!({
        "protocolVersion": 5,
        "capabilities": "x",
        "serverInfo": {"name": 5, "version": 5},
        "instructions": 5,
        "_meta": {"progressToken": true},
    });
    let sentence = initialize_result_failure(&multi).expect("the multi-issue result fails");
    let issues: Value = serde_json::from_str(
        sentence
            .strip_prefix("Invalid result for initialize: ")
            .expect("the multi-issue sentence carries the prefix"),
    )
    .expect("the multi-issue sentence parses");
    let paths: Vec<Value> = issues
        .as_array()
        .expect("an issue array")
        .iter()
        .map(|issue| issue["path"].clone())
        .collect();
    assert_eq!(
        paths,
        vec![
            json!(["_meta", "progressToken"]),
            json!(["protocolVersion"]),
            json!(["capabilities"]),
            json!(["serverInfo", "name"]),
            json!(["serverInfo", "version"]),
            json!(["instructions"]),
        ]
    );
}

#[test]
fn record_schema_issues_follow_insertion_order_and_skip_proto() {
    let result = json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {"experimental": {"b": 1, "0": 2}},
        "serverInfo": {"name": "probe", "version": "1.0.0"},
    });
    let sentence = initialize_result_failure(&result)
        .expect("non-record experimental values fail the record schema");
    let issues: Value = serde_json::from_str(
        sentence
            .strip_prefix("Invalid result for initialize: ")
            .expect("the failure sentence carries the prefix"),
    )
    .expect("the issue array parses");
    let paths: Vec<Value> = issues
        .as_array()
        .expect("an issue array")
        .iter()
        .map(|issue| issue["path"].clone())
        .collect();
    assert_eq!(
        paths,
        vec![
            json!(["capabilities", "experimental", "b"]),
            json!(["capabilities", "experimental", "0"])
        ]
    );
    let proto = json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {"experimental": {"__proto__": 1}},
        "serverInfo": {"name": "probe", "version": "1.0.0"},
    });
    assert_eq!(initialize_result_failure(&proto), None);
}

#[test]
fn out_of_range_annotation_priority_collapses_the_content_union() {
    let issues = |priority: Value| {
        schema_issues(
            &content_block_schema(),
            Some(&json!({"type": "text", "text": "OK", "annotations": {"priority": priority}})),
        )
    };
    for (priority, expected) in [
        (
            json!(2),
            r#"{"origin":"number","code":"too_big","maximum":1,"inclusive":true,"path":["annotations","priority"],"message":"Invalid input"}"#,
        ),
        (
            json!(-1),
            r#"{"origin":"number","code":"too_small","minimum":0,"inclusive":true,"path":["annotations","priority"],"message":"Invalid input"}"#,
        ),
    ] {
        let found = issues(priority.clone());
        assert_eq!(found.len(), 1, "{priority}");
        assert_eq!(crate::support::json_text(&found[0].value), expected, "{priority}");
        assert!(found[0].continues, "{priority}");
    }
    let found = issues(json!(true));
    assert_eq!(found.len(), 1);
    assert!(!found[0].continues);
    assert_eq!(found[0].value["code"], "invalid_union");
    assert_eq!(found[0].value["errors"].as_array().map(Vec::len), Some(5));
}

#[test]
fn iso_datetime_annotation_issue_uses_the_zod_pattern_and_message() {
    let pattern = r"/^(?:(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|(?:02)-(?:0[1-9]|1\d|2[0-8])))T(?:(?:[01]\d|2[0-3]):[0-5]\d(?::[0-5]\d(?:\.\d+)?)?(?:Z|([+-](?:[01]\d|2[0-3]):[0-5]\d)))$/";
    let escaped = pattern.replace('\\', "\\\\");
    let expected = format!(
        r#"{{"origin":"string","code":"invalid_format","format":"datetime","pattern":"{escaped}","path":["annotations","lastModified"],"message":"Invalid input"}}"#
    );
    let found = schema_issues(
        &content_block_schema(),
        Some(&json!({"type": "text", "text": "OK", "annotations": {"lastModified": "nope"}})),
    );
    assert_eq!(found.len(), 1);
    assert!(found[0].continues);
    assert_eq!(crate::support::json_text(&found[0].value), expected);
    assert_eq!(ZOD_ISO_DATETIME_WITH_OFFSET_PATTERN, pattern);
    for valid in ["2026-01-01T00:00:00Z", "2026-01-01T00:00:00.5+05:30"] {
        assert!(iso_datetime_with_offset_valid(valid), "{valid}");
    }
    for invalid in ["not-a-date", "2026-01-01", "2026-01-01T00:00:00"] {
        assert!(!iso_datetime_with_offset_valid(invalid), "{invalid}");
    }
}

#[test]
fn non_negative_int_range_checks_are_non_aborting() {
    let negative_int_range = r#"{"code":"too_small","minimum":-9007199254740991,"note":"Integers must be within the safe integer range.","origin":"int","inclusive":true,"path":[],"message":"Invalid input"}"#;
    let min_zero = r#"{"origin":"number","code":"too_small","minimum":0,"inclusive":true,"path":[],"message":"Invalid input"}"#;
    for (value, expected, continues) in [
        (json!(-1), vec![min_zero], vec![true]),
        (
            json!(9_007_199_254_740_992_u64),
            vec![
                r#"{"code":"too_big","maximum":9007199254740991,"note":"Integers must be within the safe integer range.","origin":"int","inclusive":true,"path":[],"message":"Invalid input"}"#,
            ],
            vec![true],
        ),
        (json!(-9_007_199_254_740_993_i64), vec![negative_int_range, min_zero], vec![true, true]),
        (
            json!(1.5),
            vec![
                r#"{"expected":"int","format":"safeint","code":"invalid_type","path":[],"message":"Invalid input"}"#,
            ],
            vec![false],
        ),
        (
            json!(-1.5),
            vec![
                r#"{"expected":"int","format":"safeint","code":"invalid_type","path":[],"message":"Invalid input"}"#,
            ],
            vec![false],
        ),
        (json!(0), Vec::new(), Vec::new()),
        (json!(9_007_199_254_740_991_i64), Vec::new(), Vec::new()),
    ] {
        let found = schema_issues(&Schema::NonNegativeInt, Some(&value));
        assert_eq!(found.len(), expected.len(), "{value}");
        for (issue, (rendered, continues)) in found.iter().zip(expected.iter().zip(continues)) {
            assert_eq!(crate::support::json_text(&issue.value), *rendered, "{value}");
            assert_eq!(issue.continues, continues, "{value}");
        }
    }
}

// ---------------------------------------------------------------------------
// Message union dumps and result validation
// ---------------------------------------------------------------------------

#[test]
fn a_message_matching_no_union_branch_renders_the_sdks_dump() {
    let message = json!({"jsonrpc": "2.0", "id": 0, "error": {"code": -32603}});
    assert_eq!(
        crate::transport::stream::message_union_dump(&message).expect("the union fails"),
        r#"[
  {
    "code": "invalid_union",
    "errors": [
      [
        {
          "expected": "string",
          "code": "invalid_type",
          "path": [
            "method"
          ],
          "message": "Invalid input"
        },
        {
          "code": "unrecognized_keys",
          "keys": [
            "error"
          ],
          "path": [],
          "message": "Invalid input"
        }
      ],
      [
        {
          "expected": "string",
          "code": "invalid_type",
          "path": [
            "method"
          ],
          "message": "Invalid input"
        },
        {
          "code": "unrecognized_keys",
          "keys": [
            "id",
            "error"
          ],
          "path": [],
          "message": "Invalid input"
        }
      ],
      [
        {
          "expected": "object",
          "code": "invalid_type",
          "path": [
            "result"
          ],
          "message": "Invalid input"
        },
        {
          "code": "unrecognized_keys",
          "keys": [
            "error"
          ],
          "path": [],
          "message": "Invalid input"
        }
      ],
      [
        {
          "expected": "string",
          "code": "invalid_type",
          "path": [
            "error",
            "message"
          ],
          "message": "Invalid input"
        }
      ]
    ],
    "path": [],
    "message": "Invalid input"
  }
]"#
    );
    assert!(
        crate::transport::stream::message_union_dump(
            &json!({"jsonrpc": "2.0", "id": 0, "error": {"code": -32602, "message": "probe failure"}})
        )
        .is_none()
    );
    assert!(
        crate::transport::stream::message_union_dump(
            &json!({"jsonrpc": "2.0", "id": 0, "result": {}})
        )
        .is_none()
    );
}

#[test]
fn the_union_dump_carries_the_measured_type_and_literal_issues() {
    let branch = |dump: &str, index: usize| -> Value {
        serde_json::from_str::<Value>(dump).expect("dump json")[0]["errors"][index].clone()
    };
    let dump = crate::transport::stream::message_union_dump(
        &json!({"jsonrpc": "2.0", "id": 0, "error": {"code": -32603, "message": 123}}),
    )
    .expect("the numeric message fails the union");
    assert_eq!(branch(&dump, 3), json!([invalid_type("string", &["error", "message"])]));
    let dump = crate::transport::stream::message_union_dump(
        &json!({"jsonrpc": "1.0", "id": 0, "result": {}}),
    )
    .expect("the wrong literal fails the union");
    for index in 0..4 {
        assert_eq!(
            branch(&dump, index)[0],
            json!({
                "code": "invalid_value",
                "values": ["2.0"],
                "path": ["jsonrpc"],
                "message": "Invalid input",
            }),
            "branch {index} reports the literal first"
        );
    }
    let dump = crate::transport::stream::message_union_dump(
        &json!({"jsonrpc": "2.0", "id": true, "result": {}}),
    )
    .expect("the boolean id fails the union");
    assert_eq!(
        branch(&dump, 2)[0],
        json!({
            "code": "invalid_union",
            "errors": [
                [invalid_type("string", &[])],
                [invalid_type("number", &[])],
            ],
            "path": ["id"],
            "message": "Invalid input",
        })
    );
    let dump = crate::transport::stream::message_union_dump(
        &json!({"jsonrpc": "2.0", "id": 0, "error": {"code": 1.5, "message": "boom"}}),
    )
    .expect("the fractional code fails the union");
    assert_eq!(branch(&dump, 3), json!([safe_int_issue(&["error", "code"])]));
    assert!(crate::transport::stream::message_union_dump(&json!({})).is_some());
    for value in [json!(42), json!(null), json!("x"), json!([])] {
        let dump = crate::transport::stream::message_union_dump(&value)
            .expect("a non-object fails the union");
        let expected = crate::support::json_pretty(&json!([{
            "code": "invalid_union",
            "errors": vec![vec![invalid_type("object", &[])]; 4],
            "path": [],
            "message": "Invalid input",
        }]))
        .expect("the expected dump");
        assert_eq!(dump, expected, "{value}");
    }
}

#[test]
fn a_malformed_tool_result_reports_the_schema_error_and_bridges_missing_content() {
    let bridged = validate_tool_call_result("svc", json!({})).expect("bridges");
    assert_eq!(bridged, json!({"content": []}));
    assert_eq!(
        validate_tool_call_result("svc", json!({"content": "oops"}))
            .expect_err("the string content fails the array schema"),
        "MCP server \"svc\" returned a malformed result that failed schema validation: Invalid result for tools/call: [\n  {\n    \"expected\": \"array\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"content\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    assert_eq!(
        validate_tool_call_result(
            "svc",
            json!({"content": [{"type": "image", "data": "not base64!!", "mimeType": "image/png"}]}),
        )
        .expect_err("the invalid base64 fails the image branch"),
        "MCP server \"svc\" returned a malformed result that failed schema validation: Invalid result for tools/call: [\n  {\n    \"code\": \"custom\",\n    \"path\": [\n      \"content\",\n      0,\n      \"data\"\n    ],\n    \"message\": \"Invalid Base64 string\"\n  }\n]"
    );
    for family in ["task", "inputRequests", "requestState"] {
        let error = validate_tool_call_result("svc", json!({family: {}}))
            .expect_err("another result family cannot default content");
        assert!(error.contains("content is required when the body carries"), "{error}");
    }
}

#[test]
fn tool_result_annotations_require_an_iso_datetime_with_offset() {
    let content = |last_modified: &str| {
        json!({"content": [{
            "type": "text",
            "text": "ok",
            "annotations": {"lastModified": last_modified},
        }]})
    };
    for valid in
        ["2026-01-01T00:00:00Z", "2026-01-01T00:00:00.5+05:30", "2024-02-29T23:59:59-08:00"]
    {
        assert!(validate_tool_call_result("svc", content(valid)).is_ok(), "{valid} is accepted");
    }
    for invalid in [
        "not-a-date",
        "2026-01-01",
        "2026-01-01T00:00:00",
        "2026-01-01T00:00:00+25:00",
        "2026-02-29T00:00:00Z",
    ] {
        let error = validate_tool_call_result("svc", content(invalid))
            .expect_err("the malformed date fails");
        assert!(error.contains("Invalid input"), "{error}");
        assert!(
            error.contains(&ZOD_ISO_DATETIME_WITH_OFFSET_PATTERN.replace('\\', "\\\\")),
            "{error}"
        );
    }
}

#[test]
fn control_read_resource_result_projects_and_validates() {
    let text = json!({"contents": [{
        "uri": "ui://probe/app.html",
        "mimeType": "text/html",
        "text": "<h1>hi</h1>",
        "_meta": {"csp": {}},
        "extra": "drop-me",
    }]});
    let projected = read_control_resource_result(&text).expect("a text content");
    assert_eq!(
        crate::support::json_text(&projected),
        r#"{"contents":[{"uri":"ui://probe/app.html","mimeType":"text/html","text":"<h1>hi</h1>","_meta":{"csp":{}}}]}"#
    );
    let multi = json!({"contents": [
        {
            "uri": "ui://probe/a.bin",
            "mimeType": "application/octet-stream",
            "blob": "aGk=",
            "_meta": {"k": 1},
            "extra": "drop-me",
        },
        {"uri": "ui://probe/b.txt", "text": "B", "extra": 2},
    ]});
    let projected = read_control_resource_result(&multi).expect("multi content");
    assert_eq!(
        crate::support::json_text(&projected),
        r#"{"contents":[{"uri":"ui://probe/a.bin","mimeType":"application/octet-stream","blob":"aGk=","_meta":{"k":1}},{"uri":"ui://probe/b.txt","text":"B"}]}"#
    );
    assert_eq!(read_control_resource_result(&json!({"contents": []})), Ok(json!({"contents": []})));
    let missing = read_control_resource_result(&json!({})).expect_err("a result without contents");
    assert!(
        missing.starts_with("mcp_read_resource: Invalid result for resources/read: "),
        "{missing}"
    );
    assert!(missing.contains("\"contents\""), "{missing}");
    let huge = "a".repeat(CONTROL_RESOURCE_MAX_CHARS + 1);
    let oversized = read_control_resource_result(&json!({
        "contents": [{"uri": "ui://probe/big.txt", "text": huge}]
    }))
    .expect_err("a resource over the limit");
    assert_eq!(oversized, "mcp_read_resource: the resource exceeds the 10485760-character limit");
}

#[test]
fn prompt_request_failure_sentence_carries_the_sdk_error_class() {
    for (transport, error, expected) in [
        (PromptTransport::Stdio, "Connection closed", "SdkError: Connection closed"),
        (PromptTransport::Ws, "Connection closed", "SdkError: Connection closed"),
        (
            PromptTransport::StreamableHttp,
            "Error POSTing to endpoint: boom upstream",
            "SdkHttpError: Error POSTing to endpoint: boom upstream",
        ),
        (
            PromptTransport::Sse,
            "Error POSTing to endpoint (HTTP 500): boom upstream",
            "Error: Error POSTing to endpoint (HTTP 500): boom upstream",
        ),
        (PromptTransport::StreamableHttp, "some other failure", "some other failure"),
    ] {
        assert_eq!(
            prompt_request_failure_sentence(transport, error.to_owned()),
            expected,
            "{transport:?} {error:?}"
        );
    }
}

#[test]
fn prompt_connection_sentence_names_the_server_and_status() {
    for (status, expected) in [
        (None, "TelemetrySafeError: MCP server \"probe\" is not connected"),
        (
            Some(ConnectionStatus::Failed),
            "TelemetrySafeError: MCP server \"probe\" is not connected",
        ),
        (
            Some(ConnectionStatus::NeedsAuth),
            "TelemetrySafeError: MCP server \"probe\" needs authentication",
        ),
        (
            Some(ConnectionStatus::Disabled),
            "TelemetrySafeError: MCP server \"probe\" is disabled \u{2014} re-enable it via /mcp to use its tools",
        ),
    ] {
        assert_eq!(prompt_connection_sentence("probe", status), expected, "{status:?}");
    }
}

#[tokio::test]
async fn a_request_round_past_its_deadline_answers_the_sdk_timeout_class() {
    let timed_out = request_round_within_deadline::<Value>(
        tokio::time::Instant::now() + std::time::Duration::from_millis(10),
        std::future::pending(),
    )
    .await;
    assert!(matches!(&timed_out, Err(InputRequiredError::Timeout)), "{timed_out:?}");
    assert_eq!(timed_out.expect_err("the round times out").into_message(), "Request timed out");
    let ready = request_round_within_deadline::<Value>(
        tokio::time::Instant::now() + std::time::Duration::from_millis(10),
        async { Ok(json!({})) },
    )
    .await;
    assert_eq!(ready.expect("the ready round passes"), json!({}));
}

// ---------------------------------------------------------------------------
// List page parsing and schemas
// ---------------------------------------------------------------------------

#[test]
fn the_tools_list_parse_rebuilds_the_top_level_schema_in_canonical_order() {
    let tools = parse_tools_page(&[json!({
        "name": "scrambled",
        "description": "d",
        "inputSchema": {
            "required": ["a"],
            "description": "root",
            "properties": {
                "a": {"description": "nested", "type": "string", "title": "A"},
            },
            "type": "object",
        },
    })])
    .expect("a valid tool");
    assert_eq!(
        serde_json::to_string(&tools[0]["inputSchema"]).expect("json"),
        r#"{"type":"object","properties":{"a":{"description":"nested","type":"string","title":"A"}},"required":["a"],"description":"root"}"#
    );
}

#[test]
fn the_tools_list_parse_fails_the_page_on_a_malformed_schema() {
    let plain = json!({"name": "plain", "inputSchema": {"type": "object"}});
    for malformed in [
        json!({"name": "top-string", "inputSchema": "not a schema"}),
        json!({"name": "bad-required-type", "inputSchema": {"type": "object", "required": "a"}}),
        json!({"name": "bad-properties-type", "inputSchema": {"type": "object", "properties": []}}),
        json!({"name": "no-type", "inputSchema": {"properties": {"a": {"type": "string"}}}}),
    ] {
        assert!(parse_tools_page(&[plain.clone(), malformed.clone()]).is_err(), "{malformed}");
    }
    assert!(parse_tools_page(&[plain]).is_ok());
}

#[tokio::test]
async fn a_malformed_list_page_fails_the_page_schema() {
    let tool = json!({"name": "t", "inputSchema": {"type": "object"}});
    assert!(list_page_entries("tools/list", &json!({"tools": [tool]}), false).is_ok());
    assert!(list_page_entries("tools/list", &json!({"tools": []}), false).is_ok());
    for page in [
        json!({}),
        json!({"tools": "x"}),
        json!({"tools": [{"name": 5, "inputSchema": {"type": "object"}}]}),
        json!({"tools": [tool], "nextCursor": 7}),
        json!({"tools": [tool], "nextCursor": null}),
        json!({"tools": [tool], "_meta": 5}),
    ] {
        assert!(list_page_entries("tools/list", &page, false).is_err(), "{page}");
    }
    for page in
        [json!({}), json!({"prompts": {}}), json!({"prompts": [{"name": "p"}], "nextCursor": 7})]
    {
        assert!(list_page_entries("prompts/list", &page, false).is_err(), "{page}");
    }
    assert!(list_page_entries("prompts/list", &json!({"prompts": [{"name": "p"}]}), false).is_ok());
    let mut source = ScriptedListSource::new(vec![Ok(json!({"result": {"prompts": "x"}}))]);
    let failure = crate::list::list_walk_checked(&mut source, "prompts/list", None)
        .await
        .expect_err("a malformed page fails the walk");
    assert!(failure.retryable(), "a malformed page is retried");
    assert!(matches!(failure.kind, crate::list::ListFailureKind::Schema));
}

#[test]
fn legacy_list_element_schemas_reject_malformed_entries() {
    let valid_tool = json!({
        "name": "t1",
        "title": "Title",
        "icons": [{"src": "https://example.com/i.png", "mimeType": "image/png", "sizes": ["48x48"], "theme": "light"}],
        "description": "tool",
        "inputSchema": {"type": "object", "properties": {"message": {"type": "string"}}, "required": ["message"], "additionalProperties": false},
        "outputSchema": {"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "object"},
        "annotations": {"title": "Ann", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        "execution": {"taskSupport": "optional"},
        "_meta": {"trace": 1},
        "x-extra": {"a": 1},
    });
    assert!(list_page_entries("tools/list", &json!({"tools": [valid_tool]}), false).is_ok());
    for bad in [
        json!({"inputSchema": {"type": "object"}}),
        json!({"name": 5, "inputSchema": {"type": "object"}}),
        json!({"name": "t", "title": 5, "inputSchema": {"type": "object"}}),
        json!({"name": "t", "description": 5, "inputSchema": {"type": "object"}}),
        json!({"name": "t", "icons": [{"src": 5}], "inputSchema": {"type": "object"}}),
        json!({"name": "t", "annotations": {"readOnlyHint": "yes"}, "inputSchema": {"type": "object"}}),
        json!({"name": "t", "execution": {"taskSupport": "sometimes"}, "inputSchema": {"type": "object"}}),
        json!({"name": "t", "outputSchema": {"$schema": 5}, "inputSchema": {"type": "object"}}),
        json!({"name": "t", "_meta": null, "inputSchema": {"type": "object"}}),
    ] {
        assert!(
            list_page_entries(
                "tools/list",
                &json!({"tools": [valid_tool.clone(), bad.clone()]}),
                false
            )
            .is_err(),
            "{bad}"
        );
    }
    let valid_prompt = json!({
        "name": "p1",
        "title": "P",
        "icons": [{"src": "https://example.com/p.png"}],
        "description": "prompt",
        "arguments": [{"name": "arg", "description": "d", "required": true}],
        "_meta": {"trace": 2},
        "x-extra": 1,
    });
    assert!(
        list_page_entries(
            "prompts/list",
            &json!({"prompts": [{"name": "keep_prompt"}, valid_prompt]}),
            false
        )
        .is_ok()
    );
    for bad in [
        json!({"description": "no name"}),
        json!({"name": "p", "description": 5}),
        json!({"name": "p", "title": 5}),
        json!({"name": "p", "icons": [{"src": 5}]}),
        json!({"name": "p", "arguments": [{"name": "a", "required": "yes"}]}),
        json!({"name": "p", "arguments": "x"}),
        json!({"name": "p", "arguments": [{"description": "d"}]}),
        json!({"name": "p", "_meta": null}),
    ] {
        assert!(
            list_page_entries(
                "prompts/list",
                &json!({"prompts": [{"name": "keep_prompt"}, bad.clone()]}),
                false
            )
            .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn modern_list_results_require_the_cache_pair() {
    let valid = json!({
        "resultType": "complete",
        "ttlMs": 0,
        "cacheScope": "private",
        "tools": [],
    });
    assert_eq!(modern_list_result_failure("tools/list", &valid), None);
    let mut missing_ttl = valid.clone();
    missing_ttl.as_object_mut().expect("object").remove("ttlMs");
    assert!(modern_list_result_failure("tools/list", &missing_ttl).is_some());
    let mut missing_scope = valid.clone();
    missing_scope.as_object_mut().expect("object").remove("cacheScope");
    assert!(modern_list_result_failure("tools/list", &missing_scope).is_some());
    let mut bad_scope = valid.clone();
    bad_scope["cacheScope"] = json!("shared");
    assert!(modern_list_result_failure("tools/list", &bad_scope).is_some());
    let mut negative = valid.clone();
    negative["ttlMs"] = json!(-1);
    assert!(modern_list_result_failure("tools/list", &negative).is_some());
    let mut fractional = valid.clone();
    fractional["ttlMs"] = json!(1.5);
    assert!(modern_list_result_failure("tools/list", &fractional).is_some());
    let mut no_array = valid.clone();
    no_array.as_object_mut().expect("object").remove("tools");
    assert!(modern_list_result_failure("tools/list", &no_array).is_some());
    let mut bad_type = valid.clone();
    bad_type["resultType"] = json!(3);
    assert!(modern_list_result_failure("tools/list", &bad_type).is_some());
    let mut bad_cursor = valid.clone();
    bad_cursor["nextCursor"] = json!(7);
    assert!(modern_list_result_failure("tools/list", &bad_cursor).is_some());
    let mut null_meta = valid.clone();
    null_meta["_meta"] = Value::Null;
    assert!(modern_list_result_failure("tools/list", &null_meta).is_some());
    assert_eq!(
        modern_list_result_failure(
            "prompts/list",
            &json!({"ttlMs": 0, "cacheScope": "public", "prompts": []})
        ),
        None
    );
    assert!(modern_list_result_failure("prompts/list", &valid).is_some());
}

#[test]
fn modern_list_schemas_validate_elements_and_relax_the_tool_input_schema() {
    let modern = |entries: Value, key: &str| json!({"resultType": "complete", "ttlMs": 0, "cacheScope": "private", key: entries});
    for relaxed in [
        json!({"name": "t1", "inputSchema": {"type": "object", "properties": "x"}}),
        json!({"name": "t1", "inputSchema": {"type": "object", "required": 7}}),
        json!({"name": "t1", "inputSchema": {"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "object", "properties": "x", "required": [1, "a"], "additionalProperties": false}}),
        json!({"name": "t1", "inputSchema": {"type": "object"}, "execution": {"taskSupport": "sometimes"}}),
        json!({"name": "t1", "inputSchema": {"type": "object"}, "x-extra": 1}),
    ] {
        assert_eq!(
            modern_list_result_failure("tools/list", &modern(json!([relaxed]), "tools")),
            None
        );
    }
    for invalid in [
        json!({"inputSchema": {"type": "object"}}),
        json!({"name": 5, "inputSchema": {"type": "object"}}),
        json!({"name": "t", "description": 5, "inputSchema": {"type": "object"}}),
        json!({"name": "t", "inputSchema": {}}),
        json!({"name": "t", "inputSchema": "x"}),
        json!({"name": "t", "inputSchema": {"type": "object", "$schema": 5}}),
        json!({"name": "t", "inputSchema": {"type": "object"}, "outputSchema": {"$schema": 5}}),
        json!({"name": "t", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": "yes"}}),
        json!({"name": "t", "inputSchema": {"type": "object"}, "icons": [{"src": 5}]}),
    ] {
        assert!(
            modern_list_result_failure("tools/list", &modern(json!([invalid.clone()]), "tools"))
                .is_some(),
            "{invalid}"
        );
    }
    assert_eq!(
        modern_list_result_failure(
            "prompts/list",
            &modern(
                json!([{"name": "p1", "description": "d", "arguments": [{"name": "a", "required": true}]}]),
                "prompts"
            )
        ),
        None
    );
    for invalid in [
        json!({"description": "x"}),
        json!({"name": "p", "description": 5}),
        json!({"name": "p", "arguments": [{"name": "a", "required": "yes"}]}),
    ] {
        assert!(
            modern_list_result_failure(
                "prompts/list",
                &modern(json!([invalid.clone()]), "prompts")
            )
            .is_some(),
            "{invalid}"
        );
    }
    assert_eq!(
        modern_list_result_failure(
            "resources/list",
            &modern(json!([{"uri": "file:///a", "name": "a", "size": 3}]), "resources")
        ),
        None
    );
    for invalid in [
        json!({"name": "a"}),
        json!({"uri": "file:///a", "name": "a", "size": "3"}),
        json!({"uri": "file:///a", "name": "a", "annotations": {"priority": 2}}),
    ] {
        assert!(
            modern_list_result_failure(
                "resources/list",
                &modern(json!([invalid.clone()]), "resources")
            )
            .is_some(),
            "{invalid}"
        );
    }
    let page = modern(
        json!([{"name": "t1", "inputSchema": {"type": "object", "properties": "x"}}]),
        "tools",
    );
    let entries = list_page_entries("tools/list", &page, true).expect("the relaxed tool");
    assert_eq!(entries[0]["inputSchema"]["properties"], json!("x"));
    assert!(
        list_page_entries(
            "resources/list",
            &json!({"resources": [{"uri": "file:///a", "name": "a"}]}),
            true
        )
        .is_err()
    );
}

#[test]
fn modern_prompt_results_decode_result_type_before_the_schema() {
    let messages = json!([{"role": "user", "content": {"type": "text", "text": "SERVED"}}]);
    let result = |result_type: Option<Value>| {
        let mut value = json!({"description": "P", "messages": messages.clone()});
        if let Some(result_type) = result_type {
            value["resultType"] = result_type;
        }
        value
    };
    assert_eq!(prompt_result_failure(&result(Some(json!("complete"))), true), None);
    assert_eq!(
        prompt_result_failure(&result(None), true),
        Some(
            "Invalid result for prompts/get: missing required resultType \u{2014} servers implementing protocol revision 2026-07-28 MUST include it (the absent-means-complete bridge applies only to earlier-revision servers)".to_owned()
        )
    );
    assert_eq!(
        prompt_result_failure(&result(Some(json!(3))), true),
        Some("Invalid result for prompts/get: non-string resultType".to_owned())
    );
    assert_eq!(
        prompt_result_failure(&result(Some(json!("weird"))), true),
        Some("Unsupported result type 'weird' for prompts/get".to_owned())
    );
    assert_eq!(
        prompt_result_failure(&result(Some(json!("task"))), true),
        Some("Unsupported result type 'task' for prompts/get".to_owned())
    );
    let input_required = "Invalid result for prompts/get: input_required carries neither inputRequests nor requestState (every input_required result must include at least one of the two)";
    let unsupported_input_required = "Unsupported result type 'input_required' for prompts/get";
    let input_required_with = |extra: Value| {
        let mut value = result(Some(json!("input_required")));
        for (key, replacement) in extra.as_object().expect("extra object") {
            value[key] = replacement.clone();
        }
        value
    };
    assert_eq!(
        prompt_result_failure(&input_required_with(json!({})), true),
        Some(input_required.to_owned())
    );
    assert_eq!(
        prompt_result_failure(&input_required_with(json!({"inputRequests": {}})), true),
        Some(input_required.to_owned())
    );
    assert_eq!(
        prompt_result_failure(&input_required_with(json!({"inputRequests": 5})), true),
        Some(input_required.to_owned())
    );
    assert_eq!(
        prompt_result_failure(&input_required_with(json!({"requestState": "st-1"})), true),
        Some(unsupported_input_required.to_owned())
    );
    assert_eq!(
        prompt_result_failure(&input_required_with(json!({"inputRequests": {"k1": {}}})), true),
        Some(unsupported_input_required.to_owned())
    );
    let bad_role = json!({
        "resultType": "complete",
        "messages": [{"role": "bogus", "content": {"type": "text", "text": "x"}}],
    });
    let failure = prompt_result_failure(&bad_role, true).expect("a bad role fails");
    assert!(failure.starts_with("Invalid result for prompts/get: "), "{failure}");
    assert!(failure.contains("\"invalid_value\""), "{failure}");
    assert!(failure.contains("\"role\""), "{failure}");
    assert_eq!(
        prompt_result_failure(&json!({"resultType": "weird", "messages": messages}), false),
        None
    );
    assert!(prompt_entry_valid(&json!({"name": "p"})));
    assert!(!prompt_entry_valid(&json!({"name": 5})));
    assert!(tool_annotations_valid(&json!({"readOnlyHint": true})));
    assert!(!tool_annotations_valid(&json!({"readOnlyHint": "yes"})));
    assert!(tool_execution_valid(&json!({"taskSupport": "optional"})));
    assert!(!tool_execution_valid(&json!({"taskSupport": "sometimes"})));
    assert!(resource_entry_valid(&json!({"uri": "file:///a", "name": "a"})));
    assert!(!resource_entry_valid(&json!({"uri": "file:///a"})));
}

#[test]
fn resources_read_results_validate_the_era_schema_and_contents_union() {
    let contents = json!([{"uri": "file:///r.txt", "mimeType": "text/plain", "text": "hello"}]);
    let test = TestHost::new();
    let host = test.host();
    let read = |result: Value, modern: bool| {
        crate::config::McpHost::read_resource_data(
            &host,
            &result,
            modern,
            "probe",
            Path::new("/tmp"),
            "s",
        )
    };
    let modern_result = |result_type: Option<Value>, extra: Value| {
        let mut value = json!({
            "ttlMs": 0,
            "cacheScope": "private",
            "contents": contents.clone(),
        });
        if let Some(result_type) = result_type {
            value["resultType"] = result_type;
        }
        for (key, replacement) in extra.as_object().expect("extra object") {
            value[key] = replacement.clone();
        }
        value
    };
    let missing_result_type = "Invalid result for resources/read: missing required resultType \u{2014} servers implementing protocol revision 2026-07-28 MUST include it (the absent-means-complete bridge applies only to earlier-revision servers)";
    assert_eq!(
        read(modern_result(None, json!({})), true).expect_err("missing resultType"),
        missing_result_type
    );
    assert_eq!(
        read(modern_result(Some(json!(3)), json!({})), true).expect_err("non-string resultType"),
        "Invalid result for resources/read: non-string resultType"
    );
    assert_eq!(
        read(modern_result(Some(json!("weird")), json!({})), true).expect_err("unknown resultType"),
        "Unsupported result type 'weird' for resources/read"
    );
    assert_eq!(
        read(modern_result(Some(json!("input_required")), json!({})), true)
            .expect_err("input_required without inputs or state"),
        "Invalid result for resources/read: input_required carries neither inputRequests nor requestState (every input_required result must include at least one of the two)"
    );
    assert_eq!(
        read(modern_result(Some(json!("input_required")), json!({"requestState": "st-x"})), true)
            .expect_err("conformant input_required is unsupported"),
        "Unsupported result type 'input_required' for resources/read"
    );
    let ok = read(modern_result(Some(json!("complete")), json!({})), true)
        .expect("the modern read result");
    assert_eq!(ok, json!({"contents": contents.clone()}));
    let missing_envelope =
        read(json!({"resultType": "complete", "contents": contents.clone()}), true)
            .expect_err("the cache envelope is required");
    assert!(
        missing_envelope.starts_with("Invalid result for resources/read: "),
        "{missing_envelope}"
    );
    assert!(missing_envelope.contains("\"ttlMs\""), "{missing_envelope}");
    assert!(missing_envelope.contains("\"cacheScope\""), "{missing_envelope}");
    let ttl = missing_envelope.find("\"ttlMs\"").expect("ttlMs issue");
    let scope = missing_envelope.find("\"cacheScope\"").expect("cacheScope issue");
    assert!(ttl < scope, "{missing_envelope}");
    let negative_ttl = read(modern_result(Some(json!("complete")), json!({"ttlMs": -1})), true)
        .expect_err("a negative ttl fails");
    assert!(negative_ttl.contains("\"too_small\""), "{negative_ttl}");
    let bad_scope =
        read(modern_result(Some(json!("complete")), json!({"cacheScope": "shared"})), true)
            .expect_err("a bad cacheScope fails");
    assert!(bad_scope.contains("\"invalid_value\""), "{bad_scope}");
    let bad_content = read(
        modern_result(Some(json!("complete")), json!({"contents": [{"uri": "file:///r.txt"}]})),
        true,
    )
    .expect_err("a content with neither text nor blob fails");
    assert!(bad_content.contains("\"invalid_union\""), "{bad_content}");
    let bad_text = read(
        modern_result(
            Some(json!("complete")),
            json!({"contents": [{"uri": "file:///r.txt", "mimeType": "text/plain", "text": 5}]}),
        ),
        true,
    )
    .expect_err("a non-string text fails the union");
    assert!(bad_text.contains("\"invalid_union\""), "{bad_text}");
    let legacy_bad = read(json!({"contents": [{"uri": "file:///r.txt"}]}), false)
        .expect_err("a legacy content with neither text nor blob fails");
    assert!(legacy_bad.contains("\"invalid_union\""), "{legacy_bad}");
    let legacy_ok =
        read(json!({"contents": contents.clone()}), false).expect("the legacy read result");
    assert_eq!(legacy_ok, json!({"contents": contents.clone()}));
    assert_eq!(
        read(json!({}), false).expect_err("missing contents"),
        "Invalid result for resources/read: [\n  {\n    \"expected\": \"array\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"contents\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    let legacy_extra = read(json!({"resultType": "weird", "contents": contents.clone()}), false)
        .expect("a legacy resultType is ignored");
    assert_eq!(legacy_extra, json!({"contents": contents}));
}

// ---------------------------------------------------------------------------
// Root combinators, API schema validator and x-mcp headers
// ---------------------------------------------------------------------------

#[test]
fn the_tool_schema_gate_matches_the_config_url_hostname() {
    let stdio = stdio_transport();
    assert!(gate_hostnames_match(&[json!("*")], &stdio));
    assert!(!gate_hostnames_match(&[json!("srv")], &stdio));
    assert!(!gate_hostnames_match(&[], &stdio));
    let http = http_transport("http://127.0.0.1:1234/mcp");
    assert!(gate_hostnames_match(&[json!("127.0.0.1")], &http));
    assert!(gate_hostnames_match(
        &[json!("EXAMPLE.com")],
        &http_transport("https://api.example.com/mcp")
    ));
    assert!(!gate_hostnames_match(&[json!("other.example")], &http));

    let test = TestHost::new().growth("gate_hosts", json!(["127.0.0.1"]));
    let host = test.host();
    assert!(tool_schema_gate_matches(&host, "gate_hosts", &http));
    assert!(!tool_schema_gate_matches(&host, "gate_hosts", &stdio));
    assert!(!tool_schema_gate_matches(&host, "missing_gate", &http));
}

#[test]
fn the_root_combinator_normalizer_flattens_every_measured_shape() {
    let shapes = [
        (
            json!({"type":"object","anyOf":[{"type":"object","properties":{"a":{"type":"string"}}}]}),
            json!({"type":"object","properties":{"a":{"type":"string"}},"required":[]}),
        ),
        (
            json!({"type":"object","anyOf":[{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},{"type":"object","properties":{"b":{"type":"number"}}}]}),
            json!({"type":"object","properties":{"a":{"type":"string"},"b":{"type":"number"}},"required":[]}),
        ),
        (
            json!({"type":"object","oneOf":[{"type":"object","properties":{"c":{"type":"string"}}}]}),
            json!({"type":"object","properties":{"c":{"type":"string"}},"required":[]}),
        ),
        (
            json!({"type":"object","allOf":[{"type":"object","properties":{"d":{"type":"boolean"}}}]}),
            json!({"type":"object","properties":{"d":{"type":"boolean"}},"required":[]}),
        ),
        (
            json!({"type":"object","anyOf":[{"type":"object","properties":{"e":{"type":"string"}}}],"properties":{"f":{"type":"number"}}}),
            json!({"type":"object","properties":{"f":{"type":"number"},"e":{"type":"string"}},"required":[]}),
        ),
        (
            json!({"type":"object","anyOf":[{"type":"object","anyOf":[{"type":"object","properties":{"g":{"type":"string"}}}]}]}),
            json!({"type":"object","properties":{},"required":[]}),
        ),
    ];
    for (input, expected) in shapes {
        match analyze_root_combinators(&input) {
            RootCombinators::Normalized { schema, .. } => assert_eq!(schema, expected, "{input}"),
            _ => panic!("expected a normalization for {input}"),
        }
    }
}

#[test]
fn the_root_combinator_normalizer_carries_the_measured_constraint_notes() {
    let cases = [
        (
            json!({"type":"object","anyOf":[{"type":"object","properties":{"a":{"type":"string"}}}]}),
            "Input constraint: Provide parameters for at least one of: (a).",
        ),
        (
            json!({"type":"object","oneOf":[{"type":"object","properties":{"c":{"type":"string"}}}]}),
            "Input constraint: Provide parameters for exactly one of: (c).",
        ),
        (
            json!({"type":"object","allOf":[{"type":"object","properties":{"d":{"type":"boolean"}}}]}),
            "Input constraint: all listed parameters apply together (flattened from a JSON Schema allOf).",
        ),
        (
            json!({"type":"object","anyOf":[{"type":"object","anyOf":[]}]}),
            "Input constraint: Provide parameters for at least one of the documented parameter groups (flattened from a JSON Schema anyOf).",
        ),
    ];
    for (input, expected) in cases {
        match analyze_root_combinators(&input) {
            RootCombinators::Normalized { note, .. } => assert_eq!(note, expected, "{input}"),
            _ => panic!("expected a normalization for {input}"),
        }
    }
}

#[test]
fn a_non_array_root_combinator_is_unsupported() {
    assert!(matches!(
        analyze_root_combinators(&json!({"type":"object","anyOf":"x"})),
        RootCombinators::Drop
    ));
    assert!(matches!(
        analyze_root_combinators(&json!({"type":"object"})),
        RootCombinators::Unchanged
    ));
}

#[test]
fn the_api_schema_validator_matches_the_measured_boundary() {
    let rejected = [
        json!({"type":"object","properties":{"a":{"type":"bogus"}}}),
        json!({"type":"object","properties":{"a":{"type":"string","enum":"x"}}}),
        json!({"type":"object","properties":{"a":{"type":5}}}),
        json!({"type":"object","properties":{"a":{"type":"array","items":"x"}}}),
        json!({"type":"object","properties":{"a":{"anyOf":"x"}}}),
        json!({"type":"object","properties":{"a":{"anyOf":[]}}}),
        json!({"type":"object","properties":{"a":{"type":"number","minimum":"5"}}}),
        json!({"type":"object","required":["a","a"],"properties":{"a":{"type":"string"}}}),
        json!({"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":"yes"}),
        json!({"type":"object","properties":{"a":{"type":"number","exclusiveMinimum":true}}}),
    ];
    for schema in rejected {
        assert!(api_schema_rejection(&schema).is_some(), "{schema}");
    }
    let valid = [
        json!({"type":"object","properties":{"a":{"type":"string"}}}),
        json!({"type":"object","required":["a"],"properties":{"a":{"type":"string"}}}),
        json!({"type":"object","properties":{"a":{"type":"string","pattern":"^[a-z]+$"}}}),
        json!({"type":"object","properties":{"a":{"$ref":"#/definitions/x"}},"definitions":{"x":{"type":"string"}}}),
        json!({"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false}),
    ];
    for schema in valid {
        assert!(api_schema_rejection(&schema).is_none(), "{schema}");
    }
}

#[test]
fn the_api_schema_validator_skips_other_drafts_and_rejects_bad_property_keys() {
    assert!(
        api_schema_rejection(&json!({"type":"object","$schema":"http://json-schema.org/draft-07/schema#","properties":{"a":{"type":"bogus"}}}))
            .is_none()
    );
    assert!(api_schema_rejection(&json!({"type":"object","properties":null})).is_none());
    assert!(matches!(
        api_schema_rejection(&json!({"type":"object","properties":{"bad key":{"type":"string"}}})),
        Some(ApiRejection::PropertyKey)
    ));
}

#[test]
fn x_mcp_header_scan_accepts_valid_declarations() {
    let declarations = |schema: &Value| -> Vec<(Vec<String>, String)> {
        x_mcp_header_scan(schema)
            .expect("a valid schema")
            .into_iter()
            .map(|declaration| (declaration.path, declaration.header_name))
            .collect()
    };
    assert_eq!(
        declarations(&json!({
            "type": "object",
            "properties": {"q": {"type": "string", "x-mcp-header": "Probe-Q"}},
        })),
        vec![(vec!["q".to_owned()], "Probe-Q".to_owned())]
    );
    assert_eq!(
        declarations(&json!({
            "type": "object",
            "properties": {
                "config": {"type": "object", "properties": {"tenant": {"type": "string", "x-mcp-header": "Probe-Tenant"}}},
            },
        })),
        vec![(vec!["config".to_owned(), "tenant".to_owned()], "Probe-Tenant".to_owned())]
    );
    assert_eq!(
        declarations(
            &json!({"type": "object", "properties": {"f": {"type": "number", "x-mcp-header": "Probe-F"}}})
        ),
        vec![(vec!["f".to_owned()], "Probe-F".to_owned())]
    );
    assert!(
        declarations(&json!({"type": "object", "properties": {"q": {"type": "string"}}}))
            .is_empty()
    );
}

#[test]
fn x_mcp_header_scan_rejects_invalid_declarations_with_the_reference_reasons() {
    let not_primitive =
        "x-mcp-header is only permitted on primitive-typed properties (string, integer, boolean)";
    let not_reachable = "x-mcp-header is only permitted on properties statically reachable via a chain of 'properties' keys (not under items, additionalProperties, oneOf/anyOf/allOf/not, if/then/else, or $ref)";
    let cases = [
        (
            json!({"type": "object", "properties": {"tag": {"type": "object", "x-mcp-header": "Probe-O"}}}),
            format!("tag: {not_primitive}; got object"),
        ),
        (
            json!({"type": "object", "properties": {"q": {"x-mcp-header": "Probe-Q"}}}),
            format!("q: {not_primitive}; got <none>"),
        ),
        (
            json!({"type": "object", "properties": {"q": {"type": ["string", "null"], "x-mcp-header": "Probe-Q"}}}),
            format!("q: {not_primitive}; got <none>"),
        ),
        (
            json!({"type": "object", "properties": {"q": {"type": "string", "x-mcp-header": ""}}}),
            "q: x-mcp-header MUST be a non-empty string".to_owned(),
        ),
        (
            json!({"type": "object", "properties": {"q": {"type": "string", "x-mcp-header": "Probe Q"}}}),
            "q: x-mcp-header 'Probe Q' is not a valid RFC 9110 token (no spaces, control characters or HTTP delimiters)".to_owned(),
        ),
        (
            json!({"type": "object", "properties": {"list": {"type": "array", "items": {"type": "string", "x-mcp-header": "Probe-I"}}}}),
            format!("list.<items>: {not_reachable}"),
        ),
        (
            json!({"type": "object", "properties": {
                "a": {"type": "string", "x-mcp-header": "Foo"},
                "b": {"type": "string", "x-mcp-header": "foo"},
            }}),
            "x-mcp-header 'foo' is not case-insensitively unique (also declared as 'Foo')".to_owned(),
        ),
        (
            json!({"type": "object", "x-mcp-header": "Probe-Root"}),
            format!("<root>: {not_reachable}"),
        ),
    ];
    for (schema, expected) in cases {
        assert_eq!(
            x_mcp_header_scan(&schema).err().as_deref(),
            Some(expected.as_str()),
            "{schema}"
        );
    }
}

#[test]
fn exclude_invalid_x_mcp_header_tools_drops_only_invalid_entries_in_order() {
    let tools = vec![
        json!({"name": "first", "inputSchema": {"type": "object", "properties": {"q": {"type": "string", "x-mcp-header": "Probe-Q"}}}}),
        json!({"name": "object", "inputSchema": {"type": "object", "properties": {"tag": {"type": "object", "x-mcp-header": "Probe-O"}}}}),
        json!({"name": "bare"}),
        json!({"name": "items", "inputSchema": {"type": "object", "properties": {"list": {"type": "array", "items": {"type": "string", "x-mcp-header": "Probe-I"}}}}}),
        json!({"name": "last", "inputSchema": {"type": "object"}}),
    ];
    let filtered = exclude_invalid_x_mcp_header_tools(tools);
    let names: Vec<&str> =
        filtered.iter().filter_map(|tool| tool.get("name").and_then(Value::as_str)).collect();
    assert_eq!(names, ["first", "bare", "last"]);
}

#[test]
fn x_mcp_param_headers_derives_headers_from_arguments() {
    let derive = |schema: Value, arguments: &Value| -> Vec<(String, String)> {
        let tools = vec![json!({"name": "echo", "inputSchema": schema})];
        x_mcp_param_headers(&tools, "echo", arguments)
    };
    let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert_eq!(
        derive(
            json!({"type": "object", "properties": {"q": {"type": "string", "x-mcp-header": "Probe-Q"}}}),
            &json!({"q": "hi"}),
        ),
        vec![pair("Mcp-Param-Probe-Q", "hi")]
    );
    assert_eq!(
        derive(
            json!({"type": "object", "properties": {
                "a": {"type": "integer", "x-mcp-header": "Probe-N"},
                "b": {"type": "boolean", "x-mcp-header": "Probe-B"},
                "c": {"type": "number", "x-mcp-header": "Probe-F"},
            }}),
            &json!({"a": 42, "b": true, "c": 1.5}),
        ),
        vec![
            pair("Mcp-Param-Probe-N", "42"),
            pair("Mcp-Param-Probe-B", "true"),
            pair("Mcp-Param-Probe-F", "1.5"),
        ]
    );
    assert_eq!(
        derive(
            json!({"type": "object", "properties": {
                "u": {"type": "string", "x-mcp-header": "Probe-U"},
                "s": {"type": "string", "x-mcp-header": "Probe-S"},
                "e": {"type": "string", "x-mcp-header": "Probe-E"},
            }}),
            &json!({"u": "h\u{e9}llo", "s": " x", "e": ""}),
        ),
        vec![
            pair("Mcp-Param-Probe-U", "=?base64?aMOpbGxv?="),
            pair("Mcp-Param-Probe-S", "=?base64?IHg=?="),
            pair("Mcp-Param-Probe-E", "=?base64??="),
        ]
    );
    assert_eq!(
        derive(
            json!({"type": "object", "properties": {"config": {"type": "object", "properties": {"tenant": {"type": "string", "x-mcp-header": "Probe-Tenant"}}}}}),
            &json!({"config": {"tenant": "acme"}}),
        ),
        vec![pair("Mcp-Param-Probe-Tenant", "acme")]
    );
}

#[test]
fn x_mcp_param_headers_skips_absent_null_and_unsupported_values() {
    let tools = vec![json!({
        "name": "echo",
        "inputSchema": {
            "type": "object",
            "properties": {
                "q": {"type": "string", "x-mcp-header": "Probe-Q"},
                "n": {"type": "integer", "x-mcp-header": "Probe-N"},
            },
        },
    })];
    assert!(x_mcp_param_headers(&tools, "echo", &json!({})).is_empty());
    assert!(x_mcp_param_headers(&tools, "echo", &json!({"q": null})).is_empty());
    assert!(x_mcp_param_headers(&tools, "echo", &json!({"q": {"nested": 1}})).is_empty());
    assert!(
        x_mcp_param_headers(&tools, "echo", &json!({"n": 9_007_199_254_740_992_i64})).is_empty()
    );
    assert_eq!(
        x_mcp_param_headers(&tools, "echo", &json!({"q": "ok", "n": 9_007_199_254_740_992_i64})),
        vec![("Mcp-Param-Probe-Q".to_owned(), "ok".to_owned())]
    );
    assert_eq!(
        x_mcp_param_headers(&tools, "echo", &json!({"n": 9_007_199_254_740_991_i64})),
        vec![("Mcp-Param-Probe-N".to_owned(), "9007199254740991".to_owned())]
    );
    let no_declarations = vec![json!({
        "name": "echo",
        "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
    })];
    assert!(x_mcp_param_headers(&no_declarations, "echo", &json!({"q": "hi"})).is_empty());
    assert!(x_mcp_param_headers(&tools, "other", &json!({"q": "hi"})).is_empty());
    let newest = vec![
        json!({"name": "echo", "inputSchema": {"type": "object", "properties": {"q": {"type": "string", "x-mcp-header": "Probe-Old"}}}}),
        json!({"name": "echo", "inputSchema": {"type": "object", "properties": {"q": {"type": "string", "x-mcp-header": "Probe-New"}}}}),
    ];
    assert_eq!(
        x_mcp_param_headers(&newest, "echo", &json!({"q": "hi"})),
        vec![("Mcp-Param-Probe-New".to_owned(), "hi".to_owned())]
    );
}

#[test]
fn x_mcp_param_headers_encodes_whitespace_edges_but_not_an_interior_tab() {
    let tools = vec![json!({
        "name": "echo",
        "inputSchema": {
            "type": "object",
            "properties": {
                "t": {"type": "string", "x-mcp-header": "Probe-T"},
                "w": {"type": "string", "x-mcp-header": "Probe-W"},
            },
        },
    })];
    assert_eq!(
        x_mcp_param_headers(&tools, "echo", &json!({"t": "a\tb"})),
        vec![("Mcp-Param-Probe-T".to_owned(), "a\tb".to_owned())]
    );
    assert_eq!(
        x_mcp_param_headers(&tools, "echo", &json!({"w": " a"})),
        vec![("Mcp-Param-Probe-W".to_owned(), "=?base64?IGE=?=".to_owned())]
    );
    assert_eq!(
        x_mcp_param_headers(&tools, "echo", &json!({"w": "a "})),
        vec![("Mcp-Param-Probe-W".to_owned(), "=?base64?YSA=?=".to_owned())]
    );
}

// ---------------------------------------------------------------------------
// Probe, era envelope and output validator
// ---------------------------------------------------------------------------

#[test]
fn probe_classification_follows_the_measured_arms() {
    let discover = |versions: Value, id: Value| {
        json!({"jsonrpc": "2.0", "id": id, "result": {
            "supportedVersions": versions,
            "capabilities": {"tools": {}},
            "resultType": "complete",
        }})
    };
    assert!(matches!(
        classify_probe_message(&discover(json!(["2026-07-28"]), json!(crate::config::DISCOVER_PROBE_ID))),
        NegotiatedEra::Modern { version, .. } if version == DISCOVER_VERSION
    ));
    assert!(matches!(
        classify_probe_message(&discover(json!(["2026-07-28"]), json!("other-id"))),
        NegotiatedEra::Legacy
    ));
    assert!(matches!(
        classify_probe_message(&discover(
            json!(["2025-11-25"]),
            json!(crate::config::DISCOVER_PROBE_ID)
        )),
        NegotiatedEra::Legacy
    ));
    let host = TestHost::new().host();
    assert!(matches!(classify_probe_body(&host, "srv", "not json"), NegotiatedEra::Legacy));
    assert!(matches!(
        classify_probe_message(&json!({
            "jsonrpc": "2.0",
            "id": crate::config::DISCOVER_PROBE_ID,
            "error": {"code": -32000, "message": "discover refused"},
        })),
        NegotiatedEra::Legacy
    ));
    assert!(matches!(classify_probe_sse(&host, "srv", ""), NegotiatedEra::Legacy));
    assert_eq!(probe_timeout_sentence(5000.0), "Version negotiation probe timed out after 5000ms");
}

#[test]
fn the_modern_envelope_keeps_request_meta() {
    let params = enveloped_params(
        DISCOVER_VERSION,
        json!({"_meta": {"claudecode/toolUseId": "id-1"}, "name": "echo"}),
    );
    assert_eq!(params["_meta"]["io.modelcontextprotocol/protocolVersion"], json!(DISCOVER_VERSION));
    assert_eq!(params["_meta"]["claudecode/toolUseId"], json!("id-1"));
    assert_eq!(params["name"], json!("echo"));
    let empty = enveloped_params(DISCOVER_VERSION, json!({}));
    assert_eq!(empty["_meta"]["io.modelcontextprotocol/clientInfo"]["name"], json!("forge"));
    assert_eq!(
        empty["_meta"]["io.modelcontextprotocol/clientCapabilities"],
        json!({"roots": {"listChanged": true}, "elicitation": {}})
    );
}

#[test]
fn modern_listen_filter_follows_the_advertised_list_changed_flags() {
    assert_eq!(
        modern_listen_filter(&json!({
            "tools": {"listChanged": true},
            "prompts": {"listChanged": true},
            "resources": {"listChanged": true},
        })),
        Some(json!({
            "toolsListChanged": true,
            "promptsListChanged": true,
            "resourcesListChanged": true,
        }))
    );
    assert_eq!(
        modern_listen_filter(&json!({
            "tools": {"listChanged": true},
            "prompts": {},
            "resources": {"listChanged": false},
        })),
        Some(json!({"toolsListChanged": true}))
    );
    assert_eq!(
        modern_listen_filter(&json!({
            "prompts": {"listChanged": true},
            "resources": {"listChanged": true},
        })),
        Some(json!({"promptsListChanged": true, "resourcesListChanged": true}))
    );
    assert_eq!(modern_listen_filter(&json!({"tools": {}})), None);
    assert_eq!(modern_listen_filter(&json!({})), None);
    assert_eq!(
        modern_listen_filter(&json!({"tools": {"listChanged": 1}})),
        Some(json!({"toolsListChanged": true}))
    );
}

#[test]
fn output_schema_compile_errors_match_the_reference_validator() {
    let cases = [
        (json!({"type": "object", "required": "nope"}), "required value must be [\"array\"]"),
        (json!({"type": 42}), "type must be JSONType or JSONType[]: 42"),
        (json!({"type": ["string", "bogus"]}), "type must be JSONType or JSONType[]: string,bogus"),
        (json!({"properties": 42}), "properties value must be [\"object\"]"),
        (
            json!({"additionalProperties": 5}),
            "additionalProperties value must be [\"boolean\",\"object\"]",
        ),
        (json!({"items": [{"type": "string"}]}), "items value must be [\"object\",\"boolean\"]"),
        (json!({"prefixItems": {}}), "prefixItems value must be [\"array\"]"),
        (json!({"enum": []}), "enum must have non-empty array"),
        (json!({"enum": "x"}), "enum value must be [\"array\"]"),
        (json!({"pattern": "("}), "Invalid regular expression: missing )"),
        (json!({"pattern": ")"}), "Invalid regular expression: unmatched parentheses"),
        (
            json!({"pattern": "["}),
            "Invalid regular expression: missing terminating ] for character class",
        ),
        (
            json!({"pattern": "[a-"}),
            "Invalid regular expression: missing terminating ] for character class",
        ),
        (json!({"pattern": "\\"}), "Invalid regular expression: \\ at end of pattern"),
        (json!({"pattern": "*"}), "Invalid regular expression: nothing to repeat"),
        (json!({"pattern": "a**"}), "Invalid regular expression: nothing to repeat"),
        (
            json!({"pattern": "a{2,1}"}),
            "Invalid regular expression: numbers out of order in {} quantifier",
        ),
        (
            json!({"pattern": "[z-a]"}),
            "Invalid regular expression: range out of order in character class",
        ),
        (json!({"pattern": "(?"}), "Invalid regular expression: unrecognized character after (?"),
        (
            json!({"pattern": "\\k"}),
            "Invalid regular expression: invalid escaped character for Unicode pattern",
        ),
        (
            json!({"pattern": "\\u{110000}"}),
            "Invalid regular expression: invalid Unicode code point \\u{} escape",
        ),
        (
            json!({"type": "string", "maxLength": "x", "format": 5}),
            "format value must be [\"string\"]",
        ),
        (
            json!({"type": "array", "items": 5, "prefixItems": 5}),
            "prefixItems value must be [\"array\"]",
        ),
        (
            json!({"$schema": "https://example.com/schema"}),
            "JSON Schema declares an unsupported dialect (\"$schema\": \"https://example.com/schema\"). The default validator supports JSON Schema 2020-12 only; pass a pre-configured Ajv instance to AjvJsonSchemaValidator(ajv) to validate other dialects.",
        ),
        (json!({"type": "string", "nullable": "x"}), "nullable value must be [\"boolean\"]"),
        (
            json!({"dependentRequired": {"b": 5}}),
            "y.join is not a function. (In 'y.join(\", \")', 'y.join' is undefined)",
        ),
        (json!({"nullable": true}), "\"nullable\" cannot be used without \"type\""),
        (
            json!({"if": {"required": "x"}, "then": {"type": "string"}}),
            "required value must be [\"array\"]",
        ),
        (
            json!({"if": {"required": "x"}, "else": {"type": "number"}}),
            "required value must be [\"array\"]",
        ),
        (json!({"if": {"required": "x"}, "then": false}), "required value must be [\"array\"]"),
        (
            json!({"if": {"type": "string"}, "then": {"required": "x"}}),
            "required value must be [\"array\"]",
        ),
        (json!({"then": 5}), "then value must be [\"object\",\"boolean\"]"),
        (json!({"else": 5}), "else value must be [\"object\",\"boolean\"]"),
        (
            json!({"if": {"type": "string"}, "then": 5}),
            "then value must be [\"object\",\"boolean\"]",
        ),
        (
            json!({"if": {"type": "string"}, "else": 5}),
            "else value must be [\"object\",\"boolean\"]",
        ),
        (
            json!({"if": {"type": "string"}, "then": 5, "else": {"required": "x"}}),
            "required value must be [\"array\"]",
        ),
        (
            json!({"if": {"required": "x"}, "then": {"type": "string"}, "else": 5}),
            "required value must be [\"array\"]",
        ),
    ];
    for (schema, expected) in cases {
        assert_eq!(compile_output_schema(&schema).err().as_deref(), Some(expected), "{schema}");
    }
}

#[test]
fn output_schema_accepts_legacy_dialects() {
    for dialect in [
        "http://json-schema.org/draft-04/schema",
        "https://json-schema.org/draft-04/schema",
        "http://json-schema.org/draft-06/schema",
        "https://json-schema.org/draft-06/schema",
        "http://json-schema.org/draft-07/schema",
        "https://json-schema.org/draft-07/schema",
        "http://json-schema.org/draft/2019-09/schema",
        "https://json-schema.org/draft/2019-09/schema",
        "http://json-schema.org/schema",
        "https://json-schema.org/schema",
    ] {
        for declared in [dialect.to_owned(), format!("{dialect}#")] {
            let schema = json!({
                "$schema": declared,
                "type": "object",
                "properties": {"value": {"type": "string"}},
                "required": ["value"],
            });
            assert_eq!(
                output_errors(&schema, &json!({"value": 5})).as_deref(),
                Some("data/value must be string"),
                "{declared}"
            );
        }
    }
    for dialect in [JSON_SCHEMA_2020_12_SCHEMA, JSON_SCHEMA_2020_12_SCHEMA_HTTP] {
        let schema = json!({"$schema": dialect, "type": "string"});
        assert_eq!(
            output_errors(&schema, &json!(5)).as_deref(),
            Some("data must be string"),
            "{dialect}"
        );
    }
    assert!(
        compile_output_schema(
            &json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "string"})
        )
        .is_ok()
    );
}

#[test]
fn output_schema_if_then_else_compiles_only_active_branches() {
    for schema in [
        json!({"if": {"required": "x"}}),
        json!({"if": {"required": "x"}, "then": true}),
        json!({"if": {"required": "x"}, "then": {}}),
        json!({"if": {"required": "x"}, "then": {"foo": 1}}),
        json!({"if": {"required": "x"}, "then": {"title": 5}}),
        json!({"then": {"required": "x"}}),
        json!({"else": {"required": "x"}}),
    ] {
        assert!(compile_output_schema(&schema).is_ok(), "{schema}");
    }
}

#[test]
fn output_schema_null_subschemas_throw_or_fail_the_shape_check() {
    let object_keys = "null is not an object (evaluating 'Object.keys(S)')";
    for schema in [
        json!({"properties": {"a": null}}),
        json!({"patternProperties": {"^a": null}}),
        json!({"anyOf": [null]}),
        json!({"oneOf": [null]}),
        json!({"allOf": [null]}),
        json!({"prefixItems": [null]}),
        json!({"dependencies": {"b": null}}),
        json!({"dependentSchemas": {"b": null}}),
        json!({"if": {}, "then": null}),
        json!({"if": {}, "else": null}),
    ] {
        assert_eq!(compile_output_schema(&schema).err().as_deref(), Some(object_keys), "{schema}");
    }
    let shape_cases = [
        (json!({"not": null}), "not value must be [\"object\",\"boolean\"]"),
        (json!({"items": null}), "items value must be [\"object\",\"boolean\"]"),
        (json!({"contains": null}), "contains value must be [\"object\",\"boolean\"]"),
        (json!({"propertyNames": null}), "propertyNames value must be [\"object\",\"boolean\"]"),
        (
            json!({"additionalProperties": null}),
            "additionalProperties value must be [\"boolean\",\"object\"]",
        ),
        (
            json!({"unevaluatedProperties": null}),
            "unevaluatedProperties value must be [\"boolean\",\"object\"]",
        ),
        (
            json!({"if": null, "then": {"type": "string"}}),
            "if value must be [\"object\",\"boolean\"]",
        ),
        (json!({"then": null}), "then value must be [\"object\",\"boolean\"]"),
    ];
    for (schema, expected) in shape_cases {
        assert_eq!(compile_output_schema(&schema).err().as_deref(), Some(expected), "{schema}");
    }
    for schema in [
        json!({"properties": {"a": 42}}),
        json!({"anyOf": [42]}),
        json!({"dependencies": {"b": 42}}),
    ] {
        assert!(compile_output_schema(&schema).is_ok(), "{schema}");
    }
}

#[test]
fn output_schema_dependent_required_compile_edges() {
    for schema in [json!({"dependentRequired": {"b": ""}}), json!({"dependentRequired": {"b": []}})]
    {
        assert!(compile_output_schema(&schema).is_ok(), "{schema}");
    }
    assert_eq!(
        compile_output_schema(&json!({"dependentRequired": {"b": null}})).err().as_deref(),
        Some("null is not an object (evaluating 'y.length')")
    );
    let join_error = "y.join is not a function. (In 'y.join(\", \")', 'y.join' is undefined)";
    for schema in [
        json!({"dependentRequired": {"b": "x"}}),
        json!({"dependentRequired": {"b": 5}}),
        json!({"dependentRequired": {"b": true}}),
        json!({"dependentRequired": {"b": {}}}),
    ] {
        assert_eq!(compile_output_schema(&schema).err().as_deref(), Some(join_error), "{schema}");
    }
}

#[test]
fn output_schema_validation_errors_match_the_reference_validator() {
    let core = json!({
        "type": "object",
        "properties": {"value": {"type": "string"}},
        "required": ["value"],
    });
    assert_eq!(output_errors(&core, &json!({"value": "ok"})), None);
    assert_eq!(
        output_errors(&core, &json!({"value": 5})).as_deref(),
        Some("data/value must be string")
    );
    assert_eq!(
        output_errors(&core, &json!({})).as_deref(),
        Some("data must have required property 'value'")
    );
    let cases: [(Value, Value, &str); 30] = [
        (
            json!({"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "number"}}}),
            json!({"a": 5, "b": "x"}),
            "data/a must be string, data/b must be number",
        ),
        (
            json!({"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": false}),
            json!({"a": 5, "x": 1, "y": 2}),
            "data must NOT have additional properties, data must NOT have additional properties, data/a must be string",
        ),
        (
            json!({"type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "number"}}),
            json!([5, "a", "b"]),
            "data/0 must be string, data/1 must be number, data/2 must be number",
        ),
        (
            json!({"type": "string", "minLength": 5, "maxLength": 2}),
            json!("abc"),
            "data must NOT have more than 2 characters, data must NOT have fewer than 5 characters",
        ),
        (
            json!({"type": "number", "minimum": 5, "maximum": 2}),
            json!(3),
            "data must be <= 2, data must be >= 5",
        ),
        (
            json!({"anyOf": [{"type": "string"}, {"type": "number"}]}),
            json!(true),
            "data must be string, data must be number, data must match a schema in anyOf",
        ),
        (
            json!({"oneOf": [{"type": "string"}, {"type": "number"}]}),
            json!(true),
            "data must be string, data must be number, data must match exactly one schema in oneOf",
        ),
        (
            json!({"type": "array", "uniqueItems": true}),
            json!([1, 1, 1]),
            "data must NOT have duplicate items (items ## 1 and 2 are identical)",
        ),
        (
            json!({"type": "array", "uniqueItems": true}),
            json!([1, 2, 1, 2]),
            "data must NOT have duplicate items (items ## 1 and 3 are identical)",
        ),
        (
            json!({"type": "array", "contains": {"type": "string"}, "minContains": 2}),
            json!(["a", 1]),
            "data/1 must be string, data must contain at least 2 valid item(s)",
        ),
        (
            json!({"type": "array", "contains": {"type": "string"}, "maxContains": 1}),
            json!(["a", "b", 1]),
            "data must contain at least 1 and no more than 1 valid item(s)",
        ),
        (
            json!({"type": "object", "propertyNames": {"pattern": "^[a-z]+$"}}),
            json!({"B": 1, "C": 2}),
            "data must match pattern \"^[a-z]+$\", data property name must be valid, data must match pattern \"^[a-z]+$\", data property name must be valid",
        ),
        (
            json!({"type": "object", "dependentRequired": {"b": ["c", "d"]}}),
            json!({"b": 1}),
            "data must have properties c, d when property b is present, data must have properties c, d when property b is present",
        ),
        (
            json!({"type": "object", "properties": {"a/b": {"type": "string"}, "a~b": {"type": "string"}}}),
            json!({"a/b": 1, "a~b": 2}),
            "data/a~1b must be string, data/a~0b must be string",
        ),
        (
            json!({"oneOf": [{"type": "boolean"}, {"type": "number"}, {"type": "integer"}]}),
            json!(1),
            "data must be boolean, data must match exactly one schema in oneOf",
        ),
        (
            json!({"oneOf": [{"type": "number"}, {"type": "boolean"}, {"type": "integer"}]}),
            json!(1),
            "data must be boolean, data must match exactly one schema in oneOf",
        ),
        (
            json!({"oneOf": [{"type": "number"}, {"type": "integer"}, {"type": "boolean"}]}),
            json!(1),
            "data must match exactly one schema in oneOf",
        ),
        (
            json!({"oneOf": [{"type": "number"}, {"type": "string"}, {"type": "integer"}, {"type": "boolean"}]}),
            json!(1),
            "data must be string, data must match exactly one schema in oneOf",
        ),
        (
            json!({"oneOf": [{"type": "number"}, {"type": "string"}, {"type": "boolean"}, {"type": "integer"}]}),
            json!(1),
            "data must be string, data must be boolean, data must match exactly one schema in oneOf",
        ),
        (
            json!({"type": "string", "minLength": 5, "enum": ["x"]}),
            json!(2),
            "data must be equal to one of the allowed values, data must be string",
        ),
        (
            json!({"type": "string", "minLength": 5, "minimum": 5}),
            json!(1),
            "data must be >= 5, data must be string",
        ),
        (
            json!({"type": "string", "minLength": 5, "enum": ["x"]}),
            json!("ab"),
            "data must be equal to one of the allowed values, data must NOT have fewer than 5 characters",
        ),
        (
            json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"], "enum": [{}]}),
            json!([]),
            "data must be equal to one of the allowed values, data must be object",
        ),
        (
            json!({"type": ["string"], "enum": ["x"]}),
            json!(2),
            "data must be string, data must be equal to one of the allowed values",
        ),
        (
            json!({"type": "string", "enum": ["x"]}),
            json!(2),
            "data must be string, data must be equal to one of the allowed values",
        ),
        (
            json!({"type": "string", "nullable": true, "minLength": 5}),
            json!(5),
            "data must be string",
        ),
        (
            json!({"type": "array", "prefixItems": [{"type": "number"}], "items": false}),
            json!([1, 2, 3]),
            "data must NOT have more than 1 items",
        ),
        (
            json!({"type": "array", "prefixItems": [{"type": "number"}], "items": false}),
            json!(["x", "y"]),
            "data/0 must be number, data must NOT have more than 1 items",
        ),
        (
            json!({"type": "array", "prefixItems": [{"type": "number"}, {"type": "number"}], "items": false}),
            json!([1, 2, 3]),
            "data must NOT have more than 2 items",
        ),
        (
            json!({"type": "array", "items": false}),
            json!([1, 2]),
            "data/0 boolean schema is false, data/1 boolean schema is false",
        ),
    ];
    for (schema, value, expected) in cases {
        assert_eq!(
            output_errors(&schema, &value).as_deref(),
            Some(expected),
            "{schema} on {value}"
        );
    }
    assert_eq!(
        output_errors(
            &json!({"if": {"minLength": 1}, "then": {"type": "string", "minLength": 5}}),
            &json!("abc"),
        )
        .as_deref(),
        Some("data must NOT have fewer than 5 characters, data must match \"then\" schema")
    );
    assert_eq!(
        output_errors(&json!({"type": "number", "multipleOf": 0.1}), &json!(0.3)).as_deref(),
        Some("data must be multiple of 0.1")
    );
    assert_eq!(
        output_errors(
            &json!({"type": "array", "contains": {"type": "string"}, "minContains": 0}),
            &json!([1, 2]),
        ),
        None
    );
    assert_eq!(output_errors(&json!({"type": "string", "nullable": true}), &json!(null)), None);
    assert_eq!(
        output_errors(&json!({"type": "string", "maxLength": 1}), &json!("\u{1F600}")),
        None
    );
    assert_eq!(
        output_errors(&json!({"type": "string", "minLength": 2}), &json!("\u{1F600}")).as_deref(),
        Some("data must NOT have fewer than 2 characters")
    );
    assert_eq!(
        output_errors(&json!({"type": "string", "nullable": true, "minLength": 5}), &json!(null),),
        None
    );
    assert_eq!(
        output_errors(&json!({"type": "string", "nullable": true, "minLength": 5}), &json!("ab"),)
            .as_deref(),
        Some("data must NOT have fewer than 5 characters")
    );
}

#[test]
fn output_schema_unique_items_takes_the_typed_items_fast_path() {
    let schema = |items: Value| json!({"type": "array", "items": items, "uniqueItems": true});
    assert_eq!(
        output_errors(&schema(json!({"type": "string"})), &json!(["a", "a"])).as_deref(),
        Some("data must NOT have duplicate items (items ## 1 and 0 are identical)")
    );
    assert_eq!(output_errors(&schema(json!({"type": "string"})), &json!(["a", "b"])), None);
    assert_eq!(
        output_errors(&schema(json!({"type": "string"})), &json!(["a", "a", "a"])).as_deref(),
        Some("data must NOT have duplicate items (items ## 2 and 1 are identical)")
    );
    for items in [json!({"type": ["string", "null"]}), json!({"type": "string", "nullable": true})]
    {
        assert_eq!(
            output_errors(&schema(items.clone()), &json!(["a", "a"])).as_deref(),
            Some("data must NOT have duplicate items (items ## 1 and 0 are identical)"),
            "{items}"
        );
        assert_eq!(
            output_errors(&schema(items.clone()), &json!([null, null])).as_deref(),
            Some("data must NOT have duplicate items (items ## 1 and 0 are identical)"),
            "{items}"
        );
    }
    assert_eq!(
        output_errors(&schema(json!({"type": "string"})), &json!([1, 1])).as_deref(),
        Some("data/0 must be string, data/1 must be string")
    );
    assert_eq!(
        output_errors(&json!({"type": "array", "uniqueItems": true}), &json!([1, 1])).as_deref(),
        Some("data must NOT have duplicate items (items ## 0 and 1 are identical)")
    );
    assert_eq!(
        output_errors(&schema(json!({})), &json!([1, 1])).as_deref(),
        Some("data must NOT have duplicate items (items ## 0 and 1 are identical)")
    );
    assert_eq!(
        output_errors(
            &schema(json!({"type": ["object", "string"]})),
            &json!([{"a": 1}, {"a": 1}]),
        )
        .as_deref(),
        Some("data must NOT have duplicate items (items ## 0 and 1 are identical)")
    );
}

#[test]
fn output_schema_object_key_order_follows_insertion_order() {
    assert_eq!(
        output_errors(
            &json!({"type": "object", "properties": {"10": {"type": "string"}, "2": {"type": "string"}}}),
            &json!({"10": 1, "2": 1}),
        )
        .as_deref(),
        Some("data/10 must be string, data/2 must be string")
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "additionalProperties": {"type": "string"}}),
            &json!({"10": 1, "2": 1}),
        )
        .as_deref(),
        Some("data/10 must be string, data/2 must be string")
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "patternProperties": {"^[0-9]+$": {"type": "string"}}}),
            &json!({"10": 1, "2": 1}),
        )
        .as_deref(),
        Some("data/10 must be string, data/2 must be string")
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "dependencies": {
                "10": {"properties": {"a": {"type": "string"}}},
                "2": {"properties": {"b": {"type": "string"}}},
            }}),
            &json!({"10": 1, "2": 1, "a": 1, "b": 1}),
        )
        .as_deref(),
        Some("data/a must be string, data/b must be string")
    );
    let compile_cases = [
        json!({"properties": {"2": {"required": "x"}, "10": {"pattern": "("}}}),
        json!({"patternProperties": {"2": {"required": "x"}, "10": {"pattern": "("}}}),
        json!({"dependencies": {"2": {"required": "x"}, "10": {"pattern": "("}}}),
        json!({"dependentSchemas": {"2": {"required": "x"}, "10": {"pattern": "("}}}),
    ];
    for schema in compile_cases {
        assert_eq!(
            compile_output_schema(&schema).err().as_deref(),
            Some("required value must be [\"array\"]"),
            "{schema}"
        );
    }
    assert_eq!(
        x_mcp_header_scan(&json!({
            "type": "object",
            "properties": {
                "2": {"type": "string", "x-mcp-header": "Bad Name"},
                "10": {"type": "string", "x-mcp-header": ""},
            },
        }))
        .err()
        .as_deref(),
        Some(
            "2: x-mcp-header 'Bad Name' is not a valid RFC 9110 token (no spaces, control characters or HTTP delimiters)"
        )
    );
}

#[test]
fn output_schema_property_presence_and_proto_parity() {
    for name in [
        "constructor",
        "__defineGetter__",
        "__defineSetter__",
        "hasOwnProperty",
        "__lookupGetter__",
        "__lookupSetter__",
        "isPrototypeOf",
        "propertyIsEnumerable",
        "toLocaleString",
        "toString",
        "valueOf",
        "__proto__",
    ] {
        assert_eq!(
            output_errors(&json!({"type": "object", "required": [name]}), &json!({})),
            None,
            "{name}"
        );
    }
    let with_schema = |subschema: Value| {
        output_errors(&json!({"type": "object", "properties": {"toString": subschema}}), &json!({}))
    };
    assert_eq!(
        with_schema(json!({"type": "string"})).as_deref(),
        Some("data/toString must be string")
    );
    assert_eq!(with_schema(json!({})), None);
    assert_eq!(with_schema(json!({"type": []})), None);
    assert_eq!(
        with_schema(json!({"type": "string", "minLength": 5})).as_deref(),
        Some("data/toString must be string")
    );
    assert_eq!(
        with_schema(json!({"const": null})).as_deref(),
        Some("data/toString must be equal to constant")
    );
    assert_eq!(
        with_schema(json!({"enum": ["x"]})).as_deref(),
        Some("data/toString must be equal to one of the allowed values")
    );
    assert_eq!(
        with_schema(json!({"enum": ["x"], "type": "string", "minLength": 5})).as_deref(),
        Some(
            "data/toString must be equal to one of the allowed values, data/toString must be string"
        )
    );
    assert_eq!(with_schema(json!({"not": {"type": "string"}})), None);
    assert_eq!(with_schema(json!({"not": {}})).as_deref(), Some("data/toString must NOT be valid"));
    assert_eq!(
        with_schema(json!({"anyOf": [{"type": "string"}, {"type": "number"}]})).as_deref(),
        Some(
            "data/toString must be string, data/toString must be number, data/toString must match a schema in anyOf"
        )
    );
    assert_eq!(
        with_schema(json!({"oneOf": [{"type": "string"}, {"type": "number"}]})).as_deref(),
        Some(
            "data/toString must be string, data/toString must be number, data/toString must match exactly one schema in oneOf"
        )
    );
    assert_eq!(
        with_schema(json!({"allOf": [{"type": "string"}, {"type": "number"}]})).as_deref(),
        Some("data/toString must be string, data/toString must be number")
    );
    assert_eq!(
        with_schema(
            json!({"if": {"type": "string"}, "then": {"const": null}, "else": {"type": "number"}})
        )
        .as_deref(),
        Some("data/toString must be number, data/toString must match \"else\" schema")
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "properties": {"toString": {"type": "string"}}}),
            &json!({"toString": "ok"}),
        ),
        None
    );
    for schema in [
        json!({"properties": {"__proto__": {"required": "nope"}}}),
        json!({"patternProperties": {"__proto__": {"required": "nope"}}}),
    ] {
        assert!(compile_output_schema(&schema).is_ok(), "{schema}");
    }
    let proto_instance: Value =
        serde_json::from_str(r#"{"__proto__":5}"#).expect("a __proto__ own key");
    assert_eq!(
        output_errors(
            &json!({"type": "object", "properties": {"__proto__": {"type": "string"}}}),
            &proto_instance
        ),
        None
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "patternProperties": {"__proto__": {"type": "string"}}}),
            &proto_instance
        ),
        None
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "properties": {"__proto__": {"type": "string"}}, "additionalProperties": false}),
            &proto_instance,
        )
        .as_deref(),
        Some("data must NOT have additional properties")
    );
    assert_eq!(
        output_errors(&json!({"type": "object", "dependencies": {"toString": ["x"]}}), &json!({}))
            .as_deref(),
        Some("data must have property x when property toString is present")
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "dependentRequired": {"toString": ["x"]}}),
            &json!({})
        )
        .as_deref(),
        Some("data must have property x when property toString is present")
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "dependentRequired": {"b": ["toString"]}}),
            &json!({"b": 1})
        ),
        None
    );
    assert_eq!(
        output_errors(
            &json!({"type": "object", "dependentSchemas": {"toString": {"required": ["missing"]}}}),
            &json!({}),
        )
        .as_deref(),
        Some("data must have required property 'missing'")
    );
}

#[test]
fn output_validator_for_tool_compiles_and_validates_structured_content() {
    let tools = vec![
        json!({"name": "echo", "outputSchema": {"type": "object", "required": "nope"}}),
        json!({
            "name": "echo",
            "outputSchema": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]},
        }),
    ];
    let validator = output_validator_for_tool(&tools, "echo")
        .expect("the newest entry compiles")
        .expect("the tool declares a schema");
    assert_eq!(
        validate_modern_tool_output(
            "echo",
            &json!({"structuredContent": {"value": "ok"}}),
            Some(&validator)
        ),
        Ok(())
    );
    assert_eq!(
        validate_modern_tool_output(
            "echo",
            &json!({"structuredContent": {"value": 5}}),
            Some(&validator)
        )
        .expect_err("bad output"),
        "Structured content does not match the tool's output schema: data/value must be string"
    );
    assert_eq!(
        validate_modern_tool_output("echo", &json!({"content": []}), Some(&validator))
            .expect_err("missing structured content"),
        "Tool echo has an output schema but did not return structured content"
    );
    assert_eq!(
        validate_modern_tool_output(
            "echo",
            &json!({"isError": true, "structuredContent": {"value": 5}}),
            Some(&validator)
        ),
        Ok(())
    );
    assert_eq!(
        validate_modern_tool_output("echo", &json!({"isError": true}), Some(&validator)),
        Ok(())
    );
    assert_eq!(validate_modern_tool_output("echo", &json!({}), None), Ok(()));
    let invalid =
        vec![json!({"name": "echo", "outputSchema": {"type": "object", "required": "nope"}})];
    assert_eq!(
        output_validator_for_tool(&invalid, "echo").err().as_deref(),
        Some("Tool 'echo' has an invalid outputSchema: required value must be [\"array\"]")
    );
    assert!(
        output_validator_for_tool(&[json!({"name": "echo"})], "echo").expect("no schema").is_none()
    );
    assert!(
        output_validator_for_tool(&[json!({"name": "other"})], "echo").expect("missing").is_none()
    );
}

#[test]
fn output_validator_for_tool_keeps_the_newest_truthy_output_schema() {
    let valid = json!({
        "type": "object",
        "properties": {"value": {"type": "string"}},
        "required": ["value"],
    });
    let kept =
        vec![json!({"name": "echo", "outputSchema": valid.clone()}), json!({"name": "echo"})];
    let validator = output_validator_for_tool(&kept, "echo")
        .expect("the earlier schema still compiles")
        .expect("the earlier validator is kept");
    assert_eq!(
        validate_modern_tool_output(
            "echo",
            &json!({"structuredContent": {"value": 5}}),
            Some(&validator)
        )
        .expect_err("bad output"),
        "Structured content does not match the tool's output schema: data/value must be string"
    );
    let invalid_kept = vec![
        json!({"name": "echo", "outputSchema": {"type": "object", "required": "nope"}}),
        json!({"name": "echo"}),
    ];
    assert_eq!(
        output_validator_for_tool(&invalid_kept, "echo").err().as_deref(),
        Some("Tool 'echo' has an invalid outputSchema: required value must be [\"array\"]")
    );
    let replaced = vec![
        json!({"name": "echo", "outputSchema": valid.clone()}),
        json!({
            "name": "echo",
            "outputSchema": {"type": "object", "properties": {"other": {"type": "number"}}, "required": ["other"]},
        }),
    ];
    let validator = output_validator_for_tool(&replaced, "echo")
        .expect("the newest schema compiles")
        .expect("the tool declares a schema");
    assert_eq!(
        validate_modern_tool_output(
            "echo",
            &json!({"structuredContent": {"value": "ok"}}),
            Some(&validator)
        )
        .expect_err("bad output"),
        "Structured content does not match the tool's output schema: data must have required property 'other'"
    );
    assert_eq!(
        validate_modern_tool_output(
            "echo",
            &json!({"structuredContent": {"other": 1}}),
            Some(&validator)
        ),
        Ok(())
    );
    let falsy = vec![
        json!({"name": "echo", "outputSchema": valid}),
        json!({"name": "echo", "outputSchema": null}),
    ];
    assert!(
        output_validator_for_tool(&falsy, "echo").expect("the earlier schema compiles").is_some()
    );
}

#[test]
fn json_parse_sentence_and_schema_issue_helpers() {
    let test = TestHost::new().parse_error_text("Unexpected identifier \"not\"");
    let host = test.host();
    assert_eq!(
        json_parse_sentence(&host, "srv", "not json"),
        "JSON Parse error: Unexpected identifier \"not\""
    );
    assert_eq!(json_parse_sentence(&host, "srv", "{}"), "JSON Parse error");
    let issue = SchemaIssue::invalid_type("string", &[json!("a")]);
    assert_eq!(
        crate::support::json_text(&issue.value),
        r#"{"expected":"string","code":"invalid_type","path":["a"],"message":"Invalid input"}"#
    );
    assert_eq!(
        crate::support::json_text(&safe_int_range_issue_for_test()),
        r#"{"code":"too_big","maximum":9007199254740991,"note":"Integers must be within the safe integer range.","origin":"int","inclusive":true,"path":[],"message":"Invalid input"}"#
    );
    assert!(retryable_error_code(-32020));
    assert!(!retryable_error_code(-32001));
}

fn safe_int_range_issue_for_test() -> Value {
    crate::transport::stdio::safe_int_range_issue("too_big", "maximum", 9_007_199_254_740_991).value
}

#[test]
fn list_failure_and_request_failure_helpers_are_classified() {
    assert!(crate::list::ListFailureKind::Transport.retryable());
    assert!(!crate::list::ListFailureKind::Timeout.retryable());
    assert!(!crate::list::ListFailureKind::Http(400).retryable());
    assert!(crate::list::ListFailureKind::Http(500).retryable());
    assert!(crate::list::ListFailureKind::Schema.retryable());
    assert!(!crate::list::ListFailureKind::Closed.retryable());
    assert!(!crate::list::ListFailureKind::PaginationExceeded.retryable());
    assert!(crate::list::ListFailureKind::JsonRpc(Some(-32020)).retryable());
    assert!(!crate::list::ListFailureKind::JsonRpc(Some(-32001)).retryable());
    assert_eq!(
        crate::list::classify_transport_error(crate::config::MCP_TIMEOUT_SENTENCE),
        crate::list::ListFailureKind::Timeout
    );
    assert_eq!(
        crate::list::classify_transport_error("other"),
        crate::list::ListFailureKind::Transport
    );
    assert_eq!(
        crate::list::ws_list_failure(crate::transport::WS_CONNECTION_CLOSED),
        crate::list::ListFailureKind::Closed
    );
    assert_eq!(crate::list::ws_list_failure("other"), crate::list::ListFailureKind::Transport);
    let failure = crate::list::response_request_failure("boom".to_owned());
    assert_eq!(failure.kind, crate::list::ListFailureKind::Transport);
    assert_eq!(failure.message(), "boom");
    let page = ListPageFailure {
        kind: crate::list::ListFailureKind::JsonRpc(Some(-32603)),
        message: Some("failure".to_owned()),
    };
    assert!(page.retryable());
    assert_eq!(page.sentence(), "failure");
    assert_eq!(
        ListPageFailure { kind: crate::list::ListFailureKind::Transport, message: None }.sentence(),
        "tools/list failed the reply parse"
    );
    assert!(resource_list_result_failure(&json!({"resources": []})).is_none());
    assert!(resource_list_result_failure(&json!({})).is_some());
}
