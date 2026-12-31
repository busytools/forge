//! Ported unit tests for the staged `mcp_call` validator and helpers in
//! `control/staged.rs`: tokens, request parsing, lane paths, JS coercion
//! helpers, the timeout clamp, hashing and staged failure shapes.

use serde_json::{Map, Value, json};

use crate::call::StagedStop;
use crate::control::staged::{
    STAGED_CANCELLED_DETAIL, STAGED_JOIN_MAX_DEPTH, STAGED_NAME_PATTERN,
    STAGED_TIMEOUT_CANCEL_REASON, STAGED_WORKING_DIR, StagedDir, collect_staged_tokens,
    content_sha256, parse_staged_request, staged_failure, staged_failure_outcome, staged_files,
    staged_invalid_name, staged_invalid_type, staged_io_code, staged_js_array_string,
    staged_js_length, staged_js_length_origin, staged_js_to_number, staged_lane_path,
    staged_lane_reserved, staged_name_valid, staged_posix_normalize, staged_required_string,
    staged_short_if_match, staged_stop_outcome, staged_timeout_ms, staged_token,
    staged_too_many_files, substitute_staged_tokens, sweep_stale_staging_dirs,
};
use crate::host::AbortReason;
use crate::support::DeepJson;

#[test]
fn staged_tokens_are_whole_string_in_out_names() {
    assert_eq!(staged_token("{{in:a}}"), Some(("in", "a")));
    assert_eq!(staged_token("{{out:b-1}}"), Some(("out", "b-1")));
    assert_eq!(staged_token("x{{in:a}}"), None);
    assert_eq!(staged_token("{{in:a}}x"), None);
    assert_eq!(staged_token("{{in:}}"), None);
    assert_eq!(staged_token("{{in:a b}}"), None);
    assert_eq!(staged_token("{{other:a}}"), None);
    assert_eq!(staged_token(&format!("{{{{in:{}}}}}", "a".repeat(65))), None);
    let mut tokens = Vec::new();
    collect_staged_tokens(
        &json!({"a": "{{in:x}}", "b": ["{{out:y}}", "nope"], "c": 3}),
        &mut tokens,
    );
    assert_eq!(tokens, vec!["{{in:x}}".to_owned(), "{{out:y}}".to_owned()]);
}

#[test]
fn substitute_staged_tokens_replaces_whole_strings_only() {
    let paths = std::collections::HashMap::from([
        ("{{in:x}}".to_owned(), "/staged/in/x.txt".to_owned()),
        ("{{out:y}}".to_owned(), "/staged/out/y.txt".to_owned()),
    ]);
    let value = json!({
        "a": "{{in:x}}",
        "b": ["{{out:y}}", "prefix {{in:x}}"],
        "c": 3,
        "d": {"e": "{{in:missing}}"},
    });
    assert_eq!(
        substitute_staged_tokens(&value, &paths),
        json!({
            "a": "/staged/in/x.txt",
            "b": ["/staged/out/y.txt", "prefix {{in:x}}"],
            "c": 3,
            "d": {"e": "{{in:missing}}"},
        })
    );
}

#[test]
fn staged_lane_paths_match_the_reference_rules() {
    let under = "path must be under the working sync dir";
    let reserved = "/working/.ccr-seed is reserved for directory sync";
    let cases: &[(&str, &str, Result<&str, &str>)] = &[
        ("input", "/working/out.txt", Ok("out.txt")),
        ("input", "/working/a/../b.txt", Ok("b.txt")),
        ("input", "/working/dir/", Ok("dir")),
        ("output", "/working//dir//out.txt", Ok("dir/out.txt")),
        ("input", "/working/", Err(under)),
        ("input", "/working", Err(under)),
        ("input", "/working/../etc/passwd", Err(under)),
        ("input", "/work/out.txt", Err(under)),
        ("output", "/tmp/lane.txt", Err(under)),
        ("input", "rel.txt", Err("path must be absolute")),
        ("input", "/working/.ccr-seed", Err(reserved)),
        ("input", "/working/.ccr-seed/x.txt", Err(reserved)),
        ("output", "/working/.ccr-seed/out.txt", Err(reserved)),
        ("input", "/working/.ccr-seed\\x.txt", Err(reserved)),
        ("input", "/working/a\u{0}.txt", Err("path contains null bytes")),
        ("input", "rel\u{0}.txt", Err("path contains null bytes")),
    ];
    let working_root = std::path::Path::new(STAGED_WORKING_DIR);
    for (kind, lane_path, expected) in cases {
        let actual = staged_lane_path(kind, lane_path, working_root);
        match expected {
            Ok(relative) => {
                assert_eq!(actual.as_deref().ok(), Some(*relative), "lane {kind} {lane_path:?}");
            }
            Err(message) => {
                let quoted = serde_json::to_string(lane_path).expect("a lane path serializes");
                assert_eq!(
                    actual,
                    Err(format!("invalid {kind} lane_path {quoted}: {message}")),
                    "lane {kind} {lane_path:?}"
                );
            }
        }
    }
    let temp_root = std::path::Path::new("/tmp/lane-root");
    assert_eq!(
        staged_lane_path("input", "/tmp/lane-root/a/b.txt", temp_root),
        Ok("a/b.txt".to_owned())
    );
    assert_eq!(
        staged_lane_path("output", "/tmp/lane-root/dir/../a//b.txt", temp_root),
        Ok("a/b.txt".to_owned()),
        "the accepted path equals the normalized relative path"
    );
    assert!(staged_lane_path("input", "/working/a.txt", temp_root).is_err());
}

#[test]
fn staged_posix_normalize_and_reserved_tree_follow_the_reference() {
    for (input, expected) in [
        ("", "."),
        ("/", "/"),
        ("/a/../b", "/b"),
        ("/working//dir//out.txt", "/working/dir/out.txt"),
        ("dir/", "dir/"),
        ("/working/dir/", "/working/dir/"),
        ("../../a", "../../a"),
        ("/../a", "/a"),
        ("a/./b", "a/b"),
        ("./", "./"),
    ] {
        assert_eq!(staged_posix_normalize(input), expected, "{input}");
    }
    assert!(staged_lane_reserved(".ccr-seed"));
    assert!(staged_lane_reserved(".ccr-seed/x.txt"));
    assert!(staged_lane_reserved(".ccr-seed\\x.txt"));
    assert!(!staged_lane_reserved("a/.ccr-seed"));
    assert!(!staged_lane_reserved("x.ccr-seed"));
}

#[test]
fn staged_io_codes_match_the_reference_errno_names() {
    assert_eq!(staged_io_code(&std::io::Error::from_raw_os_error(libc::ELOOP)), Some("ELOOP"));
    assert_eq!(staged_io_code(&std::io::Error::from_raw_os_error(libc::EACCES)), Some("EACCES"));
    assert_eq!(staged_io_code(&std::io::Error::from_raw_os_error(libc::ENOTDIR)), Some("ENOTDIR"));
    assert_eq!(staged_io_code(&std::io::Error::from_raw_os_error(libc::ENOENT)), Some("ENOENT"));
    assert_eq!(staged_io_code(&std::io::Error::from_raw_os_error(libc::EISDIR)), Some("EISDIR"));
    assert_eq!(staged_io_code(&std::io::Error::from_raw_os_error(9999)), Some("UNKNOWN"));
    assert_eq!(staged_io_code(&std::io::Error::other("x")), None);
}

fn staged_request(extra: Value) -> Value {
    let mut value = json!({"subtype": "mcp_call", "tool": "mcp__callstub__tool", "arguments": {}});
    if let Value::Object(extra_fields) = extra
        && let Some(fields) = value.as_object_mut()
    {
        for (key, field) in extra_fields {
            fields.insert(key, field);
        }
    }
    value
}

fn expected_issues(issues: Value) -> String {
    let pretty = serde_json::to_string_pretty(&issues).expect("pretty issues");
    drop(issues);
    format!("invalid request: {pretty}")
}

#[test]
fn parse_staged_request_answers_the_reference_zod_detail() {
    assert_eq!(
        parse_staged_request(&staged_request(json!({"timeout_ms": "abc"}))).err(),
        Some(expected_issues(json!([{
            "expected": "number",
            "code": "invalid_type",
            "path": ["timeout_ms"],
            "message": "Invalid input",
        }])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"expires_at": 123}))).err(),
        Some(expected_issues(json!([{
            "expected": "string",
            "code": "invalid_type",
            "path": ["expires_at"],
            "message": "Invalid input",
        }])))
    );
    assert!(
        parse_staged_request(&staged_request(
            json!({"timeout_ms": 5000, "expires_at": "2099-01-01T00:00:00Z"})
        ))
        .is_ok(),
        "a valid staged request parses"
    );
    assert!(parse_staged_request(&json!([1])).is_err());
}

#[test]
fn parse_staged_request_appends_zod_length_issues_after_a_type_failure() {
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": "x".repeat(65)}))).err(),
        Some(expected_issues(json!([
            {
                "expected": "array",
                "code": "invalid_type",
                "path": ["input_files"],
                "message": "Invalid input",
            },
            {
                "origin": "string",
                "code": "too_big",
                "maximum": 64,
                "inclusive": true,
                "path": ["input_files"],
                "message": "Invalid input",
            },
        ])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": 65}))).err(),
        Some(expected_issues(json!([{
            "expected": "array",
            "code": "invalid_type",
            "path": ["input_files"],
            "message": "Invalid input",
        }])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({
            "output_files": [{"name": "o", "lane_path": "/tmp/x", "if_match": []}],
        })))
        .err(),
        Some(expected_issues(json!([
            {
                "expected": "string",
                "code": "invalid_type",
                "path": ["output_files", 0, "if_match"],
                "message": "Invalid input",
            },
            {
                "origin": "array",
                "code": "too_small",
                "minimum": 1,
                "inclusive": true,
                "path": ["output_files", 0, "if_match"],
                "message": "Invalid input",
            },
        ])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": {"length": 100}}))).err(),
        Some(expected_issues(json!([
            {
                "expected": "array",
                "code": "invalid_type",
                "path": ["input_files"],
                "message": "Invalid input",
            },
            {
                "origin": "unknown",
                "code": "too_big",
                "maximum": 64,
                "inclusive": true,
                "path": ["input_files"],
                "message": "Invalid input",
            },
        ])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": {"length": 5}}))).err(),
        Some(expected_issues(json!([{
            "expected": "array",
            "code": "invalid_type",
            "path": ["input_files"],
            "message": "Invalid input",
        }])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": {"length": "\u{feff}5"}})))
            .err(),
        Some(expected_issues(json!([{
            "expected": "array",
            "code": "invalid_type",
            "path": ["input_files"],
            "message": "Invalid input",
        }])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": {"length": "\u{85}5"}}))).err(),
        Some(expected_issues(json!([
            {
                "expected": "array",
                "code": "invalid_type",
                "path": ["input_files"],
                "message": "Invalid input",
            },
            {
                "origin": "unknown",
                "code": "too_big",
                "maximum": 64,
                "inclusive": true,
                "path": ["input_files"],
                "message": "Invalid input",
            },
        ])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": {"length": {"toString": 1}}})))
            .err(),
        Some("unexpected failure: No default value".to_owned())
    );
    assert_eq!(
        parse_staged_request(&staged_request(
            json!({"input_files": {"length": [{"toString": 1}]}})
        ))
        .err(),
        Some("unexpected failure: No default value".to_owned())
    );
}

#[test]
fn parse_staged_request_covers_the_length_check_branches() {
    let invalid_type_array = || {
        json!({
            "expected": "array",
            "code": "invalid_type",
            "path": ["input_files"],
            "message": "Invalid input",
        })
    };
    let too_big_input_files = |origin: &str| {
        json!({
            "origin": origin,
            "code": "too_big",
            "maximum": 64,
            "inclusive": true,
            "path": ["input_files"],
            "message": "Invalid input",
        })
    };
    for length in [json!("abc"), json!(["1", "2"]), json!(["70"])] {
        assert_eq!(
            parse_staged_request(&staged_request(json!({"input_files": {"length": length}}))).err(),
            Some(expected_issues(json!([invalid_type_array(), too_big_input_files("unknown")]))),
            "{length}"
        );
    }
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": {"length": ["5"]}}))).err(),
        Some(expected_issues(json!([invalid_type_array()])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": "x".repeat(64)}))).err(),
        Some(expected_issues(json!([invalid_type_array()])))
    );
    assert_eq!(
        parse_staged_request(&staged_request(json!({"input_files": "x".repeat(65)}))).err(),
        Some(expected_issues(json!([invalid_type_array(), too_big_input_files("string")])))
    );
    let if_match_issues = || {
        json!([
            {
                "expected": "string",
                "code": "invalid_type",
                "path": ["output_files", 0, "if_match"],
                "message": "Invalid input",
            },
            {
                "origin": "unknown",
                "code": "too_small",
                "minimum": 1,
                "inclusive": true,
                "path": ["output_files", 0, "if_match"],
                "message": "Invalid input",
            },
        ])
    };
    for if_match in [json!({"length": "abc"}), json!({"length": null})] {
        assert_eq!(
            parse_staged_request(&staged_request(json!({
                "expires_at": "2099-01-01T00:00:00Z",
                "output_files": [{"name": "o", "lane_path": "/tmp/x", "if_match": if_match}],
            })))
            .err(),
            Some(expected_issues(if_match_issues())),
            "{if_match}"
        );
    }
}

#[test]
fn parse_staged_request_coerces_a_deep_length_array_without_recursing() {
    let deep_request = |depth: usize| {
        let mut deep = json!("7");
        for _ in 0..depth {
            deep = Value::Array(vec![deep]);
        }
        let mut input_files = Map::new();
        input_files.insert("length".to_owned(), deep);
        let mut request = Map::new();
        request.insert("input_files".to_owned(), Value::Object(input_files));
        Value::Object(request)
    };
    let depth = STAGED_JOIN_MAX_DEPTH + 1;
    let request = deep_request(depth);
    let result = parse_staged_request(&request).err();
    crate::support::drop_deep(request);
    assert_eq!(
        result,
        Some("unexpected failure: Maximum call stack size exceeded.".to_owned()),
        "{depth}"
    );
    let request = deep_request(STAGED_JOIN_MAX_DEPTH);
    let result = parse_staged_request(&request).err();
    crate::support::drop_deep(request);
    assert_eq!(
        result,
        Some(expected_issues(json!([staged_invalid_type("array", &[json!("input_files")])])))
    );
    let request = deep_request(100_000);
    let result = parse_staged_request(&request).err();
    crate::support::drop_deep(request);
    assert_eq!(result, Some("unexpected failure: Maximum call stack size exceeded.".to_owned()));
}

#[test]
fn staged_js_array_string_preserves_nested_join_commas() {
    let joined = |value: &Value| {
        value
            .as_array()
            .map(|items| staged_js_array_string(items).expect("a join"))
            .expect("an array")
    };
    assert_eq!(joined(&json!([1, [2, 3], 4])), "1,2,3,4");
    assert_eq!(joined(&json!([1, [], 2])), "1,,2");
    assert_eq!(joined(&json!([[1], []])), "1,");
    assert_eq!(
        joined(&json!([null, true, false, "x", {}, 1.5])),
        ",true,false,x,[object Object],1.5"
    );
    assert_eq!(staged_js_array_string(&[json!({"toString": 1})]).err(), Some("No default value"));
    let deep = {
        let mut value = json!("x");
        for _ in 0..STAGED_JOIN_MAX_DEPTH {
            value = Value::Array(vec![value]);
        }
        value
    };
    assert_eq!(staged_js_array_string(&[deep]).err(), Some("Maximum call stack size exceeded."));
}

#[test]
fn staged_js_length_and_number_coercions_follow_the_reference() {
    assert_eq!(staged_js_length(&json!("a\u{1F600}")), Ok(Some(3.0)));
    assert_eq!(staged_js_length(&json!([1, 2, 3])), Ok(Some(3.0)));
    assert_eq!(staged_js_length(&json!({"length": 100})), Ok(Some(100.0)));
    assert_eq!(staged_js_length(&json!({})), Ok(None));
    assert_eq!(staged_js_length(&json!(null)), Ok(None));
    assert_eq!(staged_js_length(&json!(true)), Ok(None));
    assert_eq!(staged_js_length(&json!(5)), Ok(None));
    assert_eq!(
        staged_js_length(&json!({"length": "abc"})).map(|length| length.is_some_and(f64::is_nan)),
        Ok(true)
    );
    assert_eq!(staged_js_length(&json!({"length": {"toString": 1}})), Err("No default value"));
    assert_eq!(staged_js_length_origin(&json!([])), "array");
    assert_eq!(staged_js_length_origin(&json!("")), "string");
    assert_eq!(staged_js_length_origin(&json!({})), "unknown");
    assert_eq!(staged_js_to_number(&json!(1.5)), Ok(1.5));
    assert_eq!(staged_js_to_number(&json!(null)), Ok(0.0));
    assert_eq!(staged_js_to_number(&json!(false)), Ok(0.0));
    assert_eq!(staged_js_to_number(&json!(true)), Ok(1.0));
    assert_eq!(staged_js_to_number(&json!("42")), Ok(42.0));
    assert_eq!(staged_js_to_number(&json!("0x10")), Ok(16.0));
    assert!(staged_js_to_number(&json!("abc")).expect("number").is_nan());
    assert_eq!(staged_js_to_number(&json!([5])), Ok(5.0));
    assert!(staged_js_to_number(&json!(["1", "2"])).expect("number").is_nan());
    assert_eq!(staged_js_to_number(&json!({"toString": 1})), Err("No default value"));
    assert!(staged_js_to_number(&json!({})).expect("number").is_nan());
}

#[test]
fn staged_file_validation_helpers_check_names_and_fields() {
    assert!(staged_name_valid("a"));
    assert!(staged_name_valid(&"a".repeat(64)));
    assert!(!staged_name_valid(&"a".repeat(65)));
    assert!(!staged_name_valid(""));
    assert!(!staged_name_valid("a b"));
    assert!(!staged_name_valid("a\u{e9}"));
    assert!(staged_name_valid("a-b_9"));
    assert_eq!(STAGED_NAME_PATTERN, "/^[A-Za-z0-9_-]{1,64}$/");

    let mut issues = Vec::new();
    let entries = json!({"name": "in", "lane_path": "/working/a"});
    let entries = entries.as_object().expect("object");
    assert_eq!(
        staged_required_string(entries, "name", &[json!("input_files"), json!(0)], &mut issues),
        Some("in".to_owned())
    );
    assert!(issues.is_empty());
    let mut issues = Vec::new();
    assert_eq!(
        staged_required_string(entries, "missing", &[json!("input_files"), json!(0)], &mut issues),
        None
    );
    assert_eq!(
        issues,
        vec![staged_invalid_type("string", &[json!("input_files"), json!(0), json!("missing")])]
    );
    let mut issues = Vec::new();
    let files = staged_files(
        &json!([
            {"name": "ok", "lane_path": "/working/a"},
            {"name": "bad name", "lane_path": 5},
        ]),
        "input_files",
        false,
        &mut issues,
    )
    .expect("files parse");
    assert_eq!(files.len(), 1, "the valid entry is kept");
    assert_eq!(issues.len(), 2, "the invalid name and lane_path are reported: {issues:?}");
    assert_eq!(issues[0], staged_invalid_name(&[json!("input_files"), json!(1), json!("name")]));
    let mut issues = Vec::new();
    let files = staged_files(&json!("x".repeat(65)), "input_files", false, &mut issues)
        .expect("type issue");
    assert!(files.is_empty());
    assert_eq!(
        issues,
        vec![
            staged_invalid_type("array", &[json!("input_files")]),
            staged_too_many_files(&[json!("input_files")], "string"),
        ]
    );
    let mut issues = Vec::new();
    let files = staged_files(
        &json!([{"name": "o", "lane_path": "/working/o", "if_match": ""}]),
        "output_files",
        true,
        &mut issues,
    )
    .expect("output files parse");
    assert_eq!(files.len(), 1);
    assert_eq!(
        issues,
        vec![staged_short_if_match(
            &[json!("output_files"), json!(0), json!("if_match")],
            "string"
        )]
    );
    let many: Vec<Value> = (0..65)
        .map(|index| json!({"name": format!("f{index}"), "lane_path": "/working/f"}))
        .collect();
    let mut issues = Vec::new();
    let files = staged_files(&Value::Array(many), "input_files", false, &mut issues)
        .expect("too many files parse issues");
    assert_eq!(files.len(), 65);
    assert_eq!(issues, vec![staged_too_many_files(&[json!("input_files")], "array")]);
}

#[test]
fn deep_value_clones_and_drops_iteratively() {
    let mut value = json!(0);
    for _ in 0..50_000 {
        value = Value::Array(vec![value]);
    }
    let deep = DeepJson::new(value);
    let cloned = deep.clone();
    assert!(crate::support::value_depth(cloned.value()) >= 50_000);
    assert!(crate::support::value_depth(deep.value()) >= 50_000);
}

#[test]
fn staged_timeout_ms_clamps_to_the_reference_bounds() {
    assert_eq!(staged_timeout_ms(None), 120_000.0);
    assert_eq!(staged_timeout_ms(Some(-5.0)), 1_000.0);
    assert_eq!(staged_timeout_ms(Some(700_000.0)), 600_000.0);
    assert_eq!(staged_timeout_ms(Some(5_000.0)), 5_000.0);
}

#[test]
fn content_sha256_and_staged_failures_follow_the_reference() {
    assert_eq!(
        content_sha256(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        content_sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let detail = "x".repeat(2500);
    let failure = staged_failure("tool_error", &detail);
    assert_eq!(failure["ok"], json!(false));
    assert_eq!(failure["error_code"], json!("tool_error"));
    assert_eq!(failure["detail"].as_str().map(str::len), Some(2000));
    let outcome = staged_failure_outcome("tool_error", "boom");
    assert_eq!(outcome.tool, None);
    assert_eq!(outcome.staging["detail"], json!("boom"));

    let timeout = staged_stop_outcome(StagedStop::Timeout, "expired detail");
    assert_eq!(timeout.staging["error_code"], json!("timeout"));
    assert_eq!(timeout.staging["detail"], json!("expired detail"));
    for reason in [AbortReason::Cancelled, AbortReason::Silenced] {
        let aborted = staged_stop_outcome(StagedStop::Abort(reason), "ignored");
        assert_eq!(aborted.staging["error_code"], json!("tool_error"));
        assert_eq!(aborted.staging["detail"], json!(STAGED_CANCELLED_DETAIL));
    }
    assert_eq!(STAGED_TIMEOUT_CANCEL_REASON, "Error: staged mcp_call timed out");
}

#[test]
fn stale_staging_sweep_removes_only_old_staging_directories() {
    fn set_mtime(path: &std::path::Path, time: std::time::SystemTime) {
        let file = std::fs::File::open(path).expect("open path for mtime");
        file.set_modified(time).expect("set mtime");
    }
    let temp = super::TempDir::new("staged-sweep");
    let old = temp.join("hp-mcp-staging-stale");
    let fresh = temp.join("hp-mcp-staging-fresh");
    let foreign = temp.join("other-dir");
    let target = temp.join("symlink-target");
    std::fs::create_dir_all(&old).expect("old staging dir");
    std::fs::create_dir_all(&fresh).expect("fresh staging dir");
    std::fs::create_dir_all(&foreign).expect("foreign dir");
    std::fs::create_dir_all(&target).expect("symlink target");
    let link = temp.join("hp-mcp-staging-link");
    std::os::unix::fs::symlink(&target, &link).expect("staging symlink");
    let old_time = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(3 * 24 * 60 * 60))
        .expect("three days ago");
    set_mtime(&old, old_time);
    set_mtime(&foreign, old_time);
    set_mtime(&target, old_time);
    sweep_stale_staging_dirs(temp.path());
    assert!(!old.exists(), "old staging directory must be swept");
    assert!(fresh.exists(), "fresh staging directory must remain");
    assert!(foreign.exists(), "foreign-named directory must remain");
    assert!(
        std::fs::symlink_metadata(&link).is_ok_and(|meta| meta.file_type().is_symlink()),
        "symlinked staging entry must remain"
    );
    assert!(target.exists(), "the symlink target must remain");
}

fn wait_removed(path: &std::path::Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!path.exists(), "staging dir {} was not removed", path.display());
}

#[test]
fn staged_dir_drop_after_runtime_shutdown_still_removes_the_directory() {
    let temp = super::TempDir::new("staged-drop-shutdown");
    let path = temp.join("hp-mcp-staging-drop");
    std::fs::create_dir_all(path.join("in")).expect("staging dir");
    std::fs::write(path.join("in").join("0.txt"), "staged").expect("staged file");
    let runtime =
        tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let handle = runtime.handle().clone();
    runtime.shutdown_background();
    {
        let _entered = handle.enter();
        drop(StagedDir::new(path.clone()));
    }
    wait_removed(&path);
}

#[tokio::test]
async fn staged_dir_cleanup_after_runtime_shutdown_still_removes_the_directory() {
    use std::time::Duration;

    let temp = super::TempDir::new("staged-cleanup-shutdown");
    let path = temp.join("hp-mcp-staging-cleanup");
    std::fs::create_dir_all(path.join("out")).expect("staging dir");
    std::fs::write(path.join("out").join("0.txt"), "staged").expect("staged file");
    let dead = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let dead_handle = dead.handle().clone();
    dead.shutdown_background();
    let mut staged = StagedDir::new(path.clone());
    let cleanup = tokio::time::timeout(Duration::from_secs(2), staged.cleanup());
    let entered = dead_handle.enter();
    let outcome = cleanup.await;
    drop(entered);
    assert!(outcome.is_ok(), "cleanup must not hang on a shut-down runtime");
    assert!(!path.exists(), "cleanup removes the staging dir");
}

#[tokio::test]
async fn staging_cleanup_waits_for_an_in_flight_task_before_removing_the_root() {
    use std::time::Duration;

    let temp = super::TempDir::new("staged-cleanup-in-flight");
    let root = temp.join("hp-mcp-staging-in-flight");
    std::fs::create_dir_all(root.join("in")).expect("staging root");
    std::fs::write(root.join("in").join("0.txt"), "in flight").expect("staged input");
    let mut dir = StagedDir::new(root.clone());
    let lease = dir.begin_task();
    let mut cleanup = tokio::spawn(async move {
        dir.cleanup().await;
    });
    let early = tokio::time::timeout(Duration::from_millis(200), &mut cleanup).await;
    assert!(early.is_err(), "cleanup must wait for the in-flight task");
    assert!(root.exists(), "the staging root stays while the task is in flight");
    drop(lease);
    tokio::time::timeout(Duration::from_secs(5), cleanup)
        .await
        .expect("cleanup finishes after the task")
        .expect("cleanup task succeeds");
    assert!(!root.exists(), "cleanup removes the root after the task releases its lease");
}

#[tokio::test]
async fn staging_cleanup_of_a_held_scope_does_not_block_another_scope() {
    use std::time::Duration;

    let temp = super::TempDir::new("staged-cleanup-head-of-line");
    let held_root = temp.join("hp-mcp-staging-held");
    let other_root = temp.join("hp-mcp-staging-other");
    std::fs::create_dir_all(held_root.join("in")).expect("held root");
    std::fs::write(held_root.join("in").join("0.txt"), "held").expect("held input");
    std::fs::create_dir_all(other_root.join("out")).expect("other root");
    std::fs::write(other_root.join("out").join("0.txt"), "other").expect("other output");
    let mut held = StagedDir::new(held_root.clone());
    let lease = held.begin_task();
    let mut other = StagedDir::new(other_root.clone());
    let mut blocked = tokio::spawn(async move {
        held.cleanup().await;
    });
    let early = tokio::time::timeout(Duration::from_millis(200), &mut blocked).await;
    assert!(early.is_err(), "the held scope's cleanup waits for its lease");
    let cleared = tokio::time::timeout(Duration::from_secs(2), other.cleanup()).await;
    assert!(cleared.is_ok(), "another scope's cleanup completes while the held scope's job waits");
    assert!(!other_root.exists(), "the other staging root is removed");
    assert!(held_root.exists(), "the held staging root stays while its task is in flight");
    drop(lease);
    tokio::time::timeout(Duration::from_secs(5), blocked)
        .await
        .expect("the held cleanup finishes after its lease drops")
        .expect("the held cleanup task succeeds");
    assert!(!held_root.exists(), "the held root is removed after the lease drops");
}
