//! The small native modules' root exports, read from outside the crate.
//!
//! A descendant test inside the crate still compiles if a re-export narrows
//! to `pub(crate)`, so these import the names through
//! `forge_tools::native::{repair, report_findings, result_persist}` the way a
//! host crate does.

use std::path::{Path, PathBuf};

use forge_tools::native::{NativeOutcome, repair, report_findings, result_persist};
use serde_json::{Value, json};

/// The connector's lenient parse over the plain-JSON test inputs: one
/// leading BOM stripped, then a strict parse.
struct TestRepairHost;

impl repair::RepairHost for TestRepairHost {
    fn parse_lenient_json(&self, text: &str) -> Option<Value> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        serde_json::from_str(text).ok()
    }
}

/// A host whose only configured value is `BASH_MAX_OUTPUT_LENGTH` unless a
/// test supplies a tool-results directory, so the persist seam is exercised
/// without touching the process environment.
struct TestResultPersistHost {
    tool_results_dir: Option<PathBuf>,
}

impl TestResultPersistHost {
    fn new() -> Self {
        Self { tool_results_dir: None }
    }

    fn with_tool_results_dir(dir: PathBuf) -> Self {
        Self { tool_results_dir: Some(dir) }
    }
}

impl result_persist::ResultPersistHost for TestResultPersistHost {
    fn env_value(&self, name: &str) -> Option<String> {
        if name == "BASH_MAX_OUTPUT_LENGTH" { Some("2,500".to_owned()) } else { None }
    }

    fn configured_bash_chars(&self, _cwd: &Path) -> Option<f64> {
        None
    }

    fn tool_results_dir(&self, _cwd: &Path, _session_id: &str) -> Option<PathBuf> {
        self.tool_results_dir.clone()
    }

    fn to_string_pretty_js(&self, value: &Value) -> Option<String> {
        serde_json::to_string_pretty(value).ok()
    }
}

#[test]
fn report_findings_executes_and_validates_through_the_root_export() {
    let NativeOutcome::Answered(empty) = report_findings::execute(&json!({"findings": []})) else {
        panic!("ReportFindings answers");
    };
    assert_eq!(empty.text(), "No findings reported.");
    assert_eq!(
        serde_json::to_string(empty.tool_use_result.as_ref().expect("tool_use_result"))
            .expect("serializes"),
        r#"{"count":0,"findings":[]}"#
    );

    let one = json!({
        "level": "high",
        "findings": [{
            "file": "src/lib.rs",
            "line": 12,
            "summary": "s",
            "failure_scenario": "f",
            "unknown_field": true,
        }],
    });
    let NativeOutcome::Answered(result) = report_findings::execute(&one) else {
        panic!("ReportFindings answers one finding");
    };
    assert_eq!(result.text(), "1 finding reported.");
    assert_eq!(
        serde_json::to_string(result.tool_use_result.as_ref().expect("tool_use_result"))
            .expect("serializes"),
        r#"{"count":1,"level":"high","findings":[{"file":"src/lib.rs","line":12,"summary":"s","failure_scenario":"f"}]}"#
    );

    let two = json!({
        "findings": [
            {"file": "a.rs", "summary": "s", "failure_scenario": "f"},
            {"file": "b.rs", "summary": "s", "failure_scenario": "f"},
        ],
    });
    let NativeOutcome::Answered(result) = report_findings::execute(&two) else {
        panic!("ReportFindings answers two findings");
    };
    assert_eq!(result.text(), "2 findings reported.");

    assert!(report_findings::validate_input(&json!({"findings": []})).is_none());
    let invalid = report_findings::validate_input(&json!({"level": "bogus", "findings": "x"}))
        .expect("the level enum and the findings type are refused");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: ReportFindings failed due to the following issue:\nThe parameter `findings` type is expected as `array` but provided as `unknown`</tool_use_error>"
    );
    let issues: Value = serde_json::from_str(
        invalid
            .tool_use_result
            .strip_prefix("InputValidationError: ")
            .expect("the issue array prefix"),
    )
    .expect("the issue array parses");
    assert_eq!(issues[0]["path"], json!(["level"]));
    assert_eq!(issues[1]["path"], json!(["findings"]));
}

#[test]
fn repair_repairs_encoded_values_and_keeps_plain_input() {
    let host = TestRepairHost;
    let repaired = repair::repair_streamed_input(
        &host,
        "ExitWorktree",
        &json!({"action": "keep", "discard_changes": "true"}),
    );
    assert_eq!(repaired["discard_changes"], json!(true));
    let repaired = repair::repair_streamed_input(
        &host,
        "LSP",
        &json!({"operation": "hover", "filePath": "a.rs", "line": "10", "character": "3"}),
    );
    assert_eq!(repaired["line"], json!(10));
    assert_eq!(repaired["character"], json!(3));

    let plain = json!({"action": "keep", "discard_changes": "notjson"});
    assert_eq!(repair::repair_streamed_input(&host, "ExitWorktree", &plain), plain);

    let schema = json!({
        "type": "object",
        "properties": {"count": {"type": "number"}},
    });
    let schema_repaired =
        repair::repair_json_schema_input(&host, Some(&schema), &json!({"count": "42"}));
    assert_eq!(schema_repaired["count"], json!(42));
    let schema_plain = json!({"count": " 42 "});
    assert_eq!(repair::repair_json_schema_input(&host, Some(&schema), &schema_plain), schema_plain);
}

#[test]
fn result_persist_reaches_its_values_through_a_host() {
    let host = TestResultPersistHost::new();
    let cwd = Path::new("/tmp");
    assert_eq!(result_persist::lc_number("2,500"), 2_500.0);
    assert_eq!(result_persist::lc_number("1.5e1"), 15.0);
    assert!(result_persist::lc_number("abc").is_nan());
    assert_eq!(result_persist::threshold(&host, "ReportFindings", false, cwd, None), 256.0);
    assert_eq!(result_persist::threshold(&host, "Bash", false, cwd, None), 30_000.0);
    assert_eq!(
        result_persist::threshold(&host, "mcp__srv__tool", true, cwd, Some(600_000.0)),
        500_000.0
    );
    assert_eq!(result_persist::bash_read_window(&host, cwd), 2_500);
}

#[test]
fn result_persist_preview_stops_before_a_split_astral_character_through_the_root() {
    let dir = tempfile::tempdir().expect("the temp results dir");
    let host = TestResultPersistHost::with_tool_results_dir(dir.path().to_path_buf());
    let text = format!("a\u{1f600}{}{}", "b".repeat(2_000), "c".repeat(10));
    let mut block = json!({
        "type": "tool_result",
        "content": text,
        "tool_use_id": "toolu_astral",
    });
    assert!(result_persist::apply(
        &host,
        "ReportFindings",
        false,
        false,
        None,
        &mut block,
        Path::new("/tmp"),
        "session"
    ));
    let content = block["content"].as_str().expect("string content");
    let preview = format!("a\u{1f600}{}", "b".repeat(1_997));
    assert!(
        content.contains(&format!("Preview (first 2KB):\n{preview}\n...\n</persisted-output>")),
        "{content}"
    );

    let split = format!("{}\u{1f600}{}", "a".repeat(1_999), "b".repeat(10));
    let mut block = json!({
        "type": "tool_result",
        "content": split,
        "tool_use_id": "toolu_split",
    });
    assert!(result_persist::apply(
        &host,
        "ReportFindings",
        false,
        false,
        None,
        &mut block,
        Path::new("/tmp"),
        "session"
    ));
    let content = block["content"].as_str().expect("string content");
    let head = "a".repeat(1_999);
    assert!(
        content.contains(&format!("Preview (first 2KB):\n{head}\n...\n</persisted-output>")),
        "{content}"
    );
}

#[test]
fn report_finding_and_result_persist_apply_are_reachable_through_the_root() {
    let parsed = report_findings::report_finding(&json!({
        "file": "src/lib.rs",
        "short_summary": "short",
        "unknown_field": true,
    }));
    assert_eq!(
        serde_json::to_string(&parsed).expect("the parsed finding serializes"),
        r#"{"file":"src/lib.rs","short_summary":"short"}"#
    );
    let ordered = report_findings::report_finding(&json!({
        "summary": "s",
        "file": "f",
        "bogus": 1,
        "short_summary": "x",
    }));
    assert_eq!(
        serde_json::to_string(&ordered).expect("the parsed finding serializes"),
        r#"{"summary":"s","file":"f","short_summary":"x"}"#
    );

    let host = TestResultPersistHost::new();
    let mut block = json!({
        "type": "tool_result",
        "content": "short",
        "tool_use_id": "toolu_1",
    });
    let original = block.clone();
    assert!(
        !result_persist::apply(
            &host,
            "ReportFindings",
            false,
            false,
            None,
            &mut block,
            Path::new("/tmp"),
            "session"
        ),
        "a short result stays inline"
    );
    assert_eq!(block, original);
}
