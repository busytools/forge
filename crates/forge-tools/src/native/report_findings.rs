//! `ReportFindings`: the findings-reporting tool's body and schema validation.
//!
//! Moved from the claude-headless port's `tools.rs`: the reference's
//! non-strict finding parse ([`report_finding`]), the tool's answer with its
//! count/level/findings `tool_use_result` ([`execute`]) and the schema
//! validation with the reference's zod issue order and message builder
//! ([`validate_input`]). The tool reads no host state: it parses one input
//! value and answers content and `tool_use_result`.

use serde_json::{Map, Value, json};

use crate::native::js::spread_input_fields;
use crate::native::{NativeInvalid, NativeOutcome, NativeResult};

/// One finding as the reference's non-strict zod object parses it: the
/// declared properties kept in the input's key order, unknown keys stripped
/// and absent optionals omitted.
pub fn report_finding(input: &Value) -> Value {
    const DECLARED: [&str; 8] = [
        "file",
        "line",
        "summary",
        "short_summary",
        "failure_scenario",
        "category",
        "verdict",
        "outcome",
    ];
    let mut parsed = Map::new();
    if let Some(fields) = input.as_object() {
        for (key, value) in fields {
            if DECLARED.contains(&key.as_str()) {
                parsed.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(parsed)
}

/// The reference's ReportFindings execute body: the parsed findings, the
/// count sentence, and the count/level/findings `tool_use_result`.
pub fn execute(input: &Value) -> NativeOutcome {
    let findings: Vec<Value> = input["findings"]
        .as_array()
        .map(|items| items.iter().map(report_finding).collect())
        .unwrap_or_default();
    let content = if findings.is_empty() {
        "No findings reported.".to_owned()
    } else {
        let plural = if findings.len() == 1 { "finding" } else { "findings" };
        format!("{} {plural} reported.", findings.len())
    };
    let mut tool_use_result = Map::new();
    tool_use_result.insert("count".to_owned(), json!(findings.len()));
    if let Some(level) = input.get("level") {
        tool_use_result.insert("level".to_owned(), level.clone());
    }
    tool_use_result.insert("findings".to_owned(), json!(findings));
    NativeOutcome::Answered(NativeResult::ok(content, Value::Object(tool_use_result)))
}

/// ReportFindings' schema: a required array of at most 32 findings, each
/// validated in the schema's property order (file, line, summary,
/// short_summary, failure_scenario, category, verdict, outcome) with the
/// reference's length and enum bounds, plus the top-level `level` enum. The
/// issues follow the reference's zod parse order: the top-level `level` enum
/// first, then the findings array's items, then the array's length bound.
/// The details paths carry the array index; the bounds and enum issues add
/// no formatted line, so a failure with none of them renders the bare issue
/// array. A fractional `line` is zod's `safeint` issue, whose `continue:
/// false` aborts the array parse before its `.max(32)` check.
pub fn validate_input(input: &Value) -> Option<NativeInvalid> {
    const FINDINGS_MAX: usize = 32;
    const SHORT_SUMMARY_MAX: usize = 60;
    const CATEGORY_MAX: usize = 40;
    const VERDICTS: &[&str] = &["CONFIRMED", "PLAUSIBLE"];
    const OUTCOMES: &[&str] = &["fixed", "skipped", "no_change_needed"];
    const LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
    // A non-object input spreads into an object before the schema sees it.
    let spread;
    let fields: &Map<String, Value> = if let Value::Object(fields) = input {
        fields
    } else {
        spread = spread_input_fields(input);
        &spread
    };
    let mut lines: Vec<String> = Vec::new();
    let mut unexpected_lines: Vec<String> = Vec::new();
    let mut issues: Vec<Value> = Vec::new();
    let mut safeint_aborted = false;
    if let Some(value) = fields.get("level")
        && !value.as_str().is_some_and(|text| LEVELS.contains(&text))
    {
        issues.push(json!({
            "code": "invalid_value",
            "values": LEVELS,
            "path": ["level"],
            "message": "Invalid input",
        }));
    }
    match fields.get("findings").and_then(Value::as_array) {
        None => {
            lines.push(
                "The parameter `findings` type is expected as `array` but provided as `unknown`"
                    .to_owned(),
            );
            issues.push(json!({
                "expected": "array",
                "code": "invalid_type",
                "path": ["findings"],
                "message": "Invalid input",
            }));
        }
        Some(items) => {
            for (index, item) in items.iter().enumerate() {
                let Some(finding) = item.as_object() else {
                    lines.push(format!(
                        "The parameter `findings[{index}]` type is expected as `object` but provided as `unknown`"
                    ));
                    issues.push(json!({
                        "expected": "object",
                        "code": "invalid_type",
                        "path": ["findings", index],
                        "message": "Invalid input",
                    }));
                    continue;
                };
                if !finding.get("file").is_some_and(Value::is_string) {
                    lines.push(format!(
                        "The parameter `findings[{index}].file` type is expected as `string` but provided as `unknown`"
                    ));
                    issues.push(json!({
                        "expected": "string",
                        "code": "invalid_type",
                        "path": ["findings", index, "file"],
                        "message": "Invalid input",
                    }));
                }
                if let Some(line) = finding.get("line") {
                    if !line.is_number() {
                        lines.push(format!(
                            "The parameter `findings[{index}].line` type is expected as `number` but provided as `unknown`"
                        ));
                        issues.push(json!({
                            "expected": "number",
                            "code": "invalid_type",
                            "path": ["findings", index, "line"],
                            "message": "Invalid input",
                        }));
                    } else if !is_safe_integer(line) {
                        // Zod's int check: a fractional value is the `int` type
                        // mismatch (`safeint` format); an integral value beyond
                        // the safe range is a bound issue.
                        match line.as_f64().filter(|number| number.fract() == 0.0) {
                            Some(number) if number > 0.0 => issues.push(json!({
                                "code": "too_big",
                                "maximum": 9_007_199_254_740_991u64,
                                "note": "Integers must be within the safe integer range.",
                                "origin": "int",
                                "inclusive": true,
                                "path": ["findings", index, "line"],
                                "message": "Invalid input",
                            })),
                            Some(_) => issues.push(json!({
                                "code": "too_small",
                                "minimum": -9_007_199_254_740_991i64,
                                "note": "Integers must be within the safe integer range.",
                                "origin": "int",
                                "inclusive": true,
                                "path": ["findings", index, "line"],
                                "message": "Invalid input",
                            })),
                            None => {
                                lines.push(format!(
                                    "The parameter `findings[{index}].line` type is expected as `int` but provided as `unknown`"
                                ));
                                issues.push(json!({
                                    "expected": "int",
                                    "format": "safeint",
                                    "code": "invalid_type",
                                    "path": ["findings", index, "line"],
                                    "message": "Invalid input",
                                }));
                                safeint_aborted = true;
                            }
                        }
                    }
                }
                if !finding.get("summary").is_some_and(Value::is_string) {
                    lines.push(format!(
                        "The parameter `findings[{index}].summary` type is expected as `string` but provided as `unknown`"
                    ));
                    issues.push(json!({
                        "expected": "string",
                        "code": "invalid_type",
                        "path": ["findings", index, "summary"],
                        "message": "Invalid input",
                    }));
                }
                match finding.get("short_summary") {
                    None => {}
                    Some(Value::String(text)) => {
                        if text.encode_utf16().count() > SHORT_SUMMARY_MAX {
                            issues.push(json!({
                                "origin": "string",
                                "code": "too_big",
                                "maximum": SHORT_SUMMARY_MAX,
                                "inclusive": true,
                                "path": ["findings", index, "short_summary"],
                                "message": "Invalid input",
                            }));
                        }
                    }
                    Some(_) => {
                        lines.push(format!(
                            "The parameter `findings[{index}].short_summary` type is expected as `string` but provided as `unknown`"
                        ));
                        issues.push(json!({
                            "expected": "string",
                            "code": "invalid_type",
                            "path": ["findings", index, "short_summary"],
                            "message": "Invalid input",
                        }));
                    }
                }
                if !finding.get("failure_scenario").is_some_and(Value::is_string) {
                    lines.push(format!(
                        "The parameter `findings[{index}].failure_scenario` type is expected as `string` but provided as `unknown`"
                    ));
                    issues.push(json!({
                        "expected": "string",
                        "code": "invalid_type",
                        "path": ["findings", index, "failure_scenario"],
                        "message": "Invalid input",
                    }));
                }
                match finding.get("category") {
                    None => {}
                    Some(Value::String(text)) => {
                        if text.encode_utf16().count() > CATEGORY_MAX {
                            issues.push(json!({
                                "origin": "string",
                                "code": "too_big",
                                "maximum": CATEGORY_MAX,
                                "inclusive": true,
                                "path": ["findings", index, "category"],
                                "message": "Invalid input",
                            }));
                        }
                    }
                    Some(_) => {
                        lines.push(format!(
                            "The parameter `findings[{index}].category` type is expected as `string` but provided as `unknown`"
                        ));
                        issues.push(json!({
                            "expected": "string",
                            "code": "invalid_type",
                            "path": ["findings", index, "category"],
                            "message": "Invalid input",
                        }));
                    }
                }
                if let Some(value) = finding.get("verdict")
                    && !value.as_str().is_some_and(|text| VERDICTS.contains(&text))
                {
                    issues.push(json!({
                        "code": "invalid_value",
                        "values": VERDICTS,
                        "path": ["findings", index, "verdict"],
                        "message": "Invalid input",
                    }));
                }
                if let Some(value) = finding.get("outcome")
                    && !value.as_str().is_some_and(|text| OUTCOMES.contains(&text))
                {
                    issues.push(json!({
                        "code": "invalid_value",
                        "values": OUTCOMES,
                        "path": ["findings", index, "outcome"],
                        "message": "Invalid input",
                    }));
                }
            }
            if items.len() > FINDINGS_MAX && !safeint_aborted {
                issues.push(json!({
                    "origin": "array",
                    "code": "too_big",
                    "maximum": FINDINGS_MAX,
                    "inclusive": true,
                    "path": ["findings"],
                    "message": "Invalid input",
                }));
            }
        }
    }
    let unexpected: Vec<String> = fields
        .keys()
        .filter(|key| !matches!(key.as_str(), "findings" | "level"))
        .cloned()
        .collect();
    if !unexpected.is_empty() {
        for key in &unexpected {
            unexpected_lines.push(format!("An unexpected parameter `{key}` was provided"));
        }
        issues.push(json!({
            "code": "unrecognized_keys",
            "keys": unexpected,
            "path": [],
            "message": "Invalid input",
        }));
    }
    if issues.is_empty() {
        return None;
    }
    // The reference's message builder prints the unrecognized-key lines ahead
    // of the property type lines, while the issue array keeps schema order.
    let mut formatted_lines = unexpected_lines;
    formatted_lines.append(&mut lines);
    let pretty = serde_json::to_string_pretty(&Value::Array(issues)).unwrap_or_default();
    let tool_use_result = format!("InputValidationError: {pretty}");
    let content = if formatted_lines.is_empty() {
        format!("<tool_use_error>InputValidationError: {pretty}</tool_use_error>")
    } else {
        let plural = if formatted_lines.len() > 1 { "issues" } else { "issue" };
        format!(
            "<tool_use_error>InputValidationError: ReportFindings failed due to the following {plural}:\n{}</tool_use_error>",
            formatted_lines.join("\n")
        )
    };
    Some(NativeInvalid { content, tool_use_result })
}

/// A JSON number inside JavaScript's safe-integer range.
fn is_safe_integer(value: &Value) -> bool {
    const MAX: u64 = 9_007_199_254_740_991;
    // `MAX` as the f64 the safe-integer bound compares against.
    const MAX_F: f64 = 9_007_199_254_740_991.0;
    value.as_i64().map_or_else(
        || {
            value.as_u64().map_or_else(
                || {
                    value
                        .as_f64()
                        .is_some_and(|number| number.fract() == 0.0 && number.abs() <= MAX_F)
                },
                |number| number <= MAX,
            )
        },
        |number| number.unsigned_abs() <= MAX,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The issue array a validation refusal's `tool_use_result` carries, when
    /// it has the `InputValidationError: <json>` shape.
    fn validation_issues(tool_use_result: &str) -> Option<Vec<Value>> {
        let json = tool_use_result.strip_prefix("InputValidationError: ")?;
        let value: Value = serde_json::from_str(json).ok()?;
        value.as_array().cloned()
    }

    #[test]
    fn report_finding_keeps_the_input_key_order() {
        let parsed = report_finding(&json!({
            "summary": "s",
            "file": "f",
            "bogus": 1,
            "short_summary": "x",
        }));
        assert_eq!(
            serde_json::to_string(&parsed).expect("the parsed finding serializes"),
            r#"{"summary":"s","file":"f","short_summary":"x"}"#
        );
        assert_eq!(report_finding(&json!(5)), json!({}));
    }

    /// ReportFindings' issue order follows the reference's zod parse: the
    /// top-level `level` enum is checked before the findings array, and the
    /// array's length bound is checked after its items.
    #[test]
    fn report_findings_orders_its_issues_as_zod_parses_them() {
        let invalid = validate_input(&json!({"level": "bogus", "findings": "x"}))
            .expect("the level enum and the findings type are refused");
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0]["path"], json!(["level"]));
        assert_eq!(issues[0]["code"], json!("invalid_value"));
        assert_eq!(issues[1]["path"], json!(["findings"]));
        assert_eq!(issues[1]["code"], json!("invalid_type"));

        let mut findings: Vec<Value> = (0..33)
            .map(|index| {
                json!({
                    "file": format!("a{index}.js"),
                    "summary": "s",
                    "failure_scenario": "f",
                })
            })
            .collect();
        findings[0] = json!({"file": "a0.js", "summary": "s"});
        let invalid = validate_input(&json!({"findings": findings}))
            .expect("the missing field and the length bound are refused");
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0]["path"], json!(["findings", 0, "failure_scenario"]));
        assert_eq!(issues[0]["code"], json!("invalid_type"));
        assert_eq!(issues[1]["path"], json!(["findings"]));
        assert_eq!(issues[1]["code"], json!("too_big"));
    }

    /// A fractional `line` is zod's `safeint` `int` type failure, whose
    /// `continue: false` aborts the findings array parse: the `.max(32)`
    /// bound is skipped, so a 33-item list reports only the line issue. An
    /// integral out-of-range line is a bound issue and keeps the array bound.
    #[test]
    fn report_findings_skips_the_length_bound_after_a_safeint_issue() {
        let findings = |line: Value| -> Value {
            let mut items: Vec<Value> = (0..33)
                .map(|index| {
                    json!({
                        "file": format!("a{index}.js"),
                        "summary": "s",
                        "failure_scenario": "f",
                    })
                })
                .collect();
            items[0]["line"] = line;
            json!({"findings": items})
        };
        let invalid =
            validate_input(&findings(json!(1.5))).expect("the fractional line is refused");
        assert_eq!(
            invalid.content,
            "<tool_use_error>InputValidationError: ReportFindings failed due to the following issue:\nThe parameter `findings[0].line` type is expected as `int` but provided as `unknown`</tool_use_error>"
        );
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 1, "{}", invalid.tool_use_result);
        assert_eq!(issues[0]["format"], json!("safeint"));
        assert_eq!(issues[0]["path"], json!(["findings", 0, "line"]));

        let invalid =
            validate_input(&findings(json!(1e20))).expect("the unsafe integer is refused");
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 2, "{}", invalid.tool_use_result);
        assert_eq!(issues[0]["origin"], json!("int"));
        assert_eq!(issues[0]["code"], json!("too_big"));
        assert_eq!(issues[1]["path"], json!(["findings"]));
        assert_eq!(issues[1]["code"], json!("too_big"));
    }

    /// A non-object ReportFindings input spreads like the generic validation
    /// path before the schema parses it: `[]`, `5` and `true` become an empty
    /// object (findings missing), and a string's characters become indexed
    /// keys (findings missing plus unrecognized_keys). The unrecognized-key
    /// lines lead the message, as in the generic path.
    #[test]
    fn report_findings_spreads_a_non_object_input() {
        let findings_issue = json!({
            "expected": "array",
            "code": "invalid_type",
            "path": ["findings"],
            "message": "Invalid input",
        });
        for input in [json!([]), json!(5), json!(true)] {
            let invalid = validate_input(&input)
                .expect("a non-object input reports the missing findings array");
            assert_eq!(
                invalid.content,
                "<tool_use_error>InputValidationError: ReportFindings failed due to the following issue:\nThe parameter `findings` type is expected as `array` but provided as `unknown`</tool_use_error>",
                "{input}"
            );
            let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
            assert_eq!(issues.len(), 1, "{input}");
            assert_eq!(issues[0], findings_issue, "{input}");
        }
        let invalid = validate_input(&json!("x")).expect("the spread key is unrecognized");
        assert_eq!(
            invalid.content,
            "<tool_use_error>InputValidationError: ReportFindings failed due to the following issues:\nAn unexpected parameter `0` was provided\nThe parameter `findings` type is expected as `array` but provided as `unknown`</tool_use_error>"
        );
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0], findings_issue);
        assert_eq!(issues[1]["code"], json!("unrecognized_keys"));
        assert_eq!(issues[1]["keys"], json!(["0"]));
        let invalid = validate_input(&json!(["a", "b"])).expect("two spread keys");
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[1]["keys"], json!(["0", "1"]));
    }

    #[test]
    fn report_findings_refuses_the_field_bounds_and_enums() {
        let finding = |field: &str, value: Value| -> Value {
            let mut item = json!({
                "file": "a.rs",
                "summary": "s",
                "failure_scenario": "f",
            });
            item[field] = value;
            json!({"findings": [item]})
        };
        let invalid = validate_input(&finding("short_summary", json!("x".repeat(61))))
            .expect("a 61-unit short_summary is refused");
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["origin"], json!("string"));
        assert_eq!(issues[0]["code"], json!("too_big"));
        assert_eq!(issues[0]["maximum"], json!(60));
        assert_eq!(issues[0]["path"], json!(["findings", 0, "short_summary"]));
        assert_eq!(
            validate_input(&finding("short_summary", json!("x".repeat(60)))),
            None,
            "60 units is within the bound"
        );

        let invalid = validate_input(&finding("category", json!("x".repeat(41))))
            .expect("a 41-unit category is refused");
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues[0]["code"], json!("too_big"));
        assert_eq!(issues[0]["maximum"], json!(40));
        assert_eq!(issues[0]["path"], json!(["findings", 0, "category"]));

        let invalid = validate_input(&finding("verdict", json!("MAYBE")))
            .expect("an unknown verdict is refused");
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues[0]["code"], json!("invalid_value"));
        assert_eq!(issues[0]["values"], json!(["CONFIRMED", "PLAUSIBLE"]));
        assert_eq!(issues[0]["path"], json!(["findings", 0, "verdict"]));

        let invalid = validate_input(&finding("outcome", json!("done")))
            .expect("an unknown outcome is refused");
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues[0]["code"], json!("invalid_value"));
        assert_eq!(issues[0]["values"], json!(["fixed", "skipped", "no_change_needed"]));
        assert_eq!(issues[0]["path"], json!(["findings", 0, "outcome"]));
    }

    #[test]
    fn report_findings_refuses_a_non_object_finding_and_a_non_number_line() {
        let invalid =
            validate_input(&json!({"findings": ["x"]})).expect("a non-object finding is refused");
        assert_eq!(
            invalid.content,
            "<tool_use_error>InputValidationError: ReportFindings failed due to the following issue:\nThe parameter `findings[0]` type is expected as `object` but provided as `unknown`</tool_use_error>"
        );
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["expected"], json!("object"));
        assert_eq!(issues[0]["path"], json!(["findings", 0]));

        let invalid = validate_input(&json!({
            "findings": [{
                "file": "a.rs",
                "line": "abc",
                "summary": "s",
                "failure_scenario": "f",
            }],
        }))
        .expect("a non-number line is refused");
        assert_eq!(
            invalid.content,
            "<tool_use_error>InputValidationError: ReportFindings failed due to the following issue:\nThe parameter `findings[0].line` type is expected as `number` but provided as `unknown`</tool_use_error>"
        );
        let issues = validation_issues(&invalid.tool_use_result).expect("the issue array");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["expected"], json!("number"));
        assert_eq!(issues[0]["path"], json!(["findings", 0, "line"]));
    }
}
