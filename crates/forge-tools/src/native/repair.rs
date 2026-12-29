//! The reference's streamed tool-input repair (`Vie`/`QYr`): a top-level
//! string field the tool schema declares as a typed value is repaired to that
//! value before validation.
//!
//! The repair reads one thing from its host: the JSON parse that turns the
//! field's string into a value ([`RepairHost::parse_lenient_json`]). It strips
//! one leading BOM, then `serde_json::from_str` (the port's in-module repair
//! parse); `None` when not JSON. The type table and schema walk stay
//! host-free.

use serde_json::{Map, Value};

/// What the streamed-input repair needs from its host: the JSON parse the
/// reference runs on a string field before its type check. Implemented by the
/// connector.
pub trait RepairHost: Send + Sync {
    /// Strips one leading BOM, then `serde_json::from_str` (the port's
    /// in-module repair parse); `None` when not JSON.
    fn parse_lenient_json(&self, text: &str) -> Option<Value>;
}

/// The reference's `aYt`: the types `QYr` repairs from a JSON-encoded string.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldType {
    Number,
    Integer,
    Boolean,
    Array,
    Object,
    Any,
}

/// The top-level field types the reference's zod schema declares for one
/// native tool. Only the repaired types are listed: a field the reference
/// wraps in a pipe (`GA`, `Ni`) unwraps through `e6r` to a type `aYt` does not
/// repair (for the boolean pipes, `transform`), so it coerces only the exact
/// `"true"`/`"false"` spellings inside the schema parse.
fn native_fields(name: &str) -> &'static [(&'static str, FieldType)] {
    match name {
        "Bash" => &[("allowed_domains", FieldType::Array)],
        "Agent" | "Task" => &[("run_in_background", FieldType::Boolean)],
        "ExitWorktree" => &[("discard_changes", FieldType::Boolean)],
        "ReportFindings" => &[("findings", FieldType::Array)],
        "WebSearch" => {
            &[("allowed_domains", FieldType::Array), ("blocked_domains", FieldType::Array)]
        }
        "WaitForMcpServers" => &[("servers", FieldType::Array)],
        "AskUserQuestion" => &[("questions", FieldType::Array), ("metadata", FieldType::Object)],
        "ExitPlanMode" => &[("allowedPrompts", FieldType::Array)],
        "Monitor" => &[("timeout_ms", FieldType::Number), ("ws", FieldType::Object)],
        "ToolSearch" => &[("max_results", FieldType::Number)],
        "LSP" => &[("line", FieldType::Number), ("character", FieldType::Number)],
        _ => &[],
    }
}

/// The repaired input for one native tool call: the reference's `QYr` walks
/// the tool's top-level shape only, repairing a string field whose parsed
/// JSON value has the field's schema type.
pub fn repair_streamed_input(host: &dyn RepairHost, name: &str, input: &Value) -> Value {
    let Value::Object(fields) = input else {
        return input.clone();
    };
    let specs = native_fields(name);
    if specs.is_empty() {
        return input.clone();
    }
    let mut repaired: Option<Map<String, Value>> = None;
    for (key, field_type) in specs {
        let Some(Value::String(text)) = fields.get(*key) else {
            continue;
        };
        let Some(parsed) = host.parse_lenient_json(text) else {
            continue;
        };
        if !matches_type(*field_type, &parsed, text) {
            continue;
        }
        let map = repaired.get_or_insert_with(|| fields.clone());
        map.insert((*key).to_owned(), parsed);
    }
    repaired.map_or_else(|| input.clone(), Value::Object)
}

/// The reference's JSON-schema keywords that alone describe an untyped
/// (`any`) field.
const ANNOTATION_KEYS: [&str; 8] = [
    "$comment",
    "default",
    "deprecated",
    "description",
    "examples",
    "readOnly",
    "title",
    "writeOnly",
];

/// The repaired input for an MCP tool call, using the tool's JSON schema: the
/// JSON-schema branch of `QYr`, which walks the top-level `properties` and
/// resolves each property's type through `$defs`/`definitions`, `type`
/// arrays and `anyOf`/`oneOf`.
pub fn repair_json_schema_input(
    host: &dyn RepairHost,
    schema: Option<&Value>,
    input: &Value,
) -> Value {
    let Value::Object(fields) = input else {
        return input.clone();
    };
    let Some(schema) = schema else {
        return input.clone();
    };
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return input.clone();
    };
    let defs =
        schema.get("$defs").filter(|value| !value.is_null()).or_else(|| schema.get("definitions"));
    let mut repaired: Option<Map<String, Value>> = None;
    for (key, property) in properties {
        let Some(Value::String(text)) = fields.get(key) else {
            continue;
        };
        let resolved = resolve_json_type(property, defs, &mut Vec::new());
        let field_type = match resolved {
            Some(name) => json_type_field(name.as_str()),
            None if is_annotation_only(property) => Some(FieldType::Any),
            None => None,
        };
        let Some(field_type) = field_type else {
            continue;
        };
        let Some(parsed) = host.parse_lenient_json(text) else {
            continue;
        };
        if !matches_type(field_type, &parsed, text) {
            continue;
        }
        let map = repaired.get_or_insert_with(|| fields.clone());
        map.insert(key.clone(), parsed);
    }
    repaired.map_or_else(|| input.clone(), Value::Object)
}

fn json_type_field(name: &str) -> Option<FieldType> {
    match name {
        "array" => Some(FieldType::Array),
        "object" => Some(FieldType::Object),
        "boolean" => Some(FieldType::Boolean),
        "number" => Some(FieldType::Number),
        "integer" => Some(FieldType::Integer),
        _ => None,
    }
}

/// The reference's `ZYr`: an object whose only keys are JSON-schema
/// annotations has no declared type, so it takes the `any` arm.
fn is_annotation_only(schema: &Value) -> bool {
    let Value::Object(fields) = schema else {
        return false;
    };
    fields.keys().all(|key| ANNOTATION_KEYS.contains(&key.as_str()))
}

/// The reference's `B$e`: the schema's type, resolving `type` arrays,
/// `$defs`/`definitions` references and `anyOf`/`oneOf` branches.
fn resolve_json_type(
    schema: &Value,
    defs: Option<&Value>,
    visited: &mut Vec<usize>,
) -> Option<String> {
    if visited.len() > 64 {
        return None;
    }
    let pointer = std::ptr::from_ref(schema) as usize;
    if visited.contains(&pointer) {
        return None;
    }
    visited.push(pointer);
    let Value::Object(fields) = schema else {
        return None;
    };
    if let Some(name) = fields.get("type").and_then(Value::as_str) {
        return Some(name.to_owned());
    }
    if let Some(Value::Array(types)) = fields.get("type") {
        let resolved =
            choose_type(types.iter().filter_map(Value::as_str).map(|name| Some(name.to_owned())));
        if let Some(name) = resolved {
            return Some(name);
        }
    }
    if let Some(reference) = fields.get("$ref").and_then(Value::as_str)
        && let Some(definitions) = defs
    {
        let target = reference
            .strip_prefix("#/$defs/")
            .or_else(|| reference.strip_prefix("#/definitions/"))
            .filter(|name| !name.is_empty() && !name.contains('/'));
        if let Some(name) = target
            && let Some(definition) = definitions.get(name)
        {
            return resolve_json_type(definition, defs, visited);
        }
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(branches)) = fields.get(key) {
            let resolved =
                choose_type(branches.iter().map(|branch| resolve_json_type(branch, defs, visited)));
            if let Some(name) = resolved {
                return Some(name);
            }
        }
    }
    None
}

/// The reference's type preference: an `array` or `object` first, then
/// `string`, then the first other non-null type.
fn choose_type(options: impl Iterator<Item = Option<String>>) -> Option<String> {
    let mut container: Option<String> = None;
    let mut other: Option<String> = None;
    let mut has_string = false;
    for option in options.flatten() {
        if option == "array" || option == "object" {
            if container.is_none() {
                container = Some(option);
            }
        } else if option == "string" {
            has_string = true;
        } else if option != "null" && other.is_none() {
            other = Some(option);
        }
    }
    container.or_else(|| if has_string { Some("string".to_owned()) } else { other })
}

fn matches_type(field_type: FieldType, parsed: &Value, original: &str) -> bool {
    match field_type {
        FieldType::Number => number_matches(parsed, original, false),
        FieldType::Integer => number_matches(parsed, original, true),
        FieldType::Boolean => parsed.is_boolean(),
        FieldType::Array => parsed.is_array(),
        FieldType::Object => parsed.is_object(),
        FieldType::Any => {
            parsed.is_boolean()
                || parsed.is_array()
                || parsed.is_object()
                || number_matches(parsed, original, false)
        }
    }
}

/// The number arm: a finite parsed number whose spelling equals the original
/// text (an integer field also requires an integral value). Native `f64`
/// Display matches JavaScript's `String(value)` for `1e-6 <= |x| < 1e21` and
/// differs where JavaScript uses exponential notation (below `1e-6`, at or
/// above `1e21`); zero is spelled `"0"`, so `-0.0` matches `String(-0)`.
fn number_matches(parsed: &Value, original: &str, integer: bool) -> bool {
    let Some(number) = parsed.as_f64() else {
        return false;
    };
    if !number.is_finite() {
        return false;
    }
    if integer && number.fract() != 0.0 {
        return false;
    }
    let spelling = if number == 0.0 { "0".to_owned() } else { number.to_string() };
    spelling == original
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use serde_json::json;

    /// The test host's parse over the plain-JSON cases the moved tests use:
    /// one leading BOM stripped, then a strict parse.
    struct TestRepairHost;

    impl RepairHost for TestRepairHost {
        fn parse_lenient_json(&self, text: &str) -> Option<Value> {
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            serde_json::from_str(text).ok()
        }
    }

    /// A host that records the exact text it was asked to parse, so a test
    /// can prove the repair hands over the original BOM-prefixed string.
    #[derive(Default)]
    struct RecordingRepairHost {
        seen: Mutex<Vec<String>>,
    }

    impl RecordingRepairHost {
        fn seen(&self) -> Vec<String> {
            self.seen.lock().expect("the seen texts").clone()
        }
    }

    impl RepairHost for RecordingRepairHost {
        fn parse_lenient_json(&self, text: &str) -> Option<Value> {
            self.seen.lock().expect("the seen texts").push(text.to_owned());
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            serde_json::from_str(text).ok()
        }
    }

    #[test]
    fn exit_worktree_discard_changes_boolean_strings_repair() {
        let host = TestRepairHost;
        for (text, expected) in [("true", true), ("false", false), (" true ", true)] {
            let repaired = repair_streamed_input(
                &host,
                "ExitWorktree",
                &json!({"action": "keep", "discard_changes": text}),
            );
            assert_eq!(repaired["discard_changes"], json!(expected), "{text:?}");
        }
        for text in ["\"true\"", "1", "TRUE"] {
            let kept = repair_streamed_input(
                &host,
                "ExitWorktree",
                &json!({"action": "keep", "discard_changes": text}),
            );
            assert_eq!(kept["discard_changes"], json!(text));
        }
    }

    #[test]
    fn the_native_field_table_lists_the_repaired_top_level_fields() {
        for (tool, key, expected) in [
            ("Bash", "allowed_domains", FieldType::Array),
            ("Agent", "run_in_background", FieldType::Boolean),
            ("Task", "run_in_background", FieldType::Boolean),
            ("WaitForMcpServers", "servers", FieldType::Array),
            ("ToolSearch", "max_results", FieldType::Number),
        ] {
            assert!(native_fields(tool).contains(&(key, expected)), "{tool}.{key}");
        }
        assert!(native_fields("UnknownTool").is_empty());
    }

    #[test]
    fn pipe_boolean_fields_stay_strings_in_the_streamed_repair() {
        // The reference's `e6r` unwraps the `GA`/`Ni` pipe to `transform`, so
        // `QYr` leaves these fields alone; only the schema parse's exact
        // `"true"`/`"false"` coercion accepts them.
        let host = TestRepairHost;
        let bash = json!({"command": "printf hi", "run_in_background": " true "});
        assert_eq!(
            repair_streamed_input(&host, "Bash", &bash)["run_in_background"],
            json!(" true ")
        );
        let exact = json!({"command": "printf hi", "run_in_background": "true"});
        assert_eq!(
            repair_streamed_input(&host, "Bash", &exact)["run_in_background"],
            json!("true")
        );
        let edit = json!({
            "file_path": "a",
            "old_string": "x",
            "new_string": "y",
            "replace_all": " true "
        });
        assert_eq!(repair_streamed_input(&host, "Edit", &edit)["replace_all"], json!(" true "));
        let grep = json!({"pattern": "x", "-i": " true "});
        assert_eq!(repair_streamed_input(&host, "Grep", &grep)["-i"], json!(" true "));
        let send = json!({"to": "nobody", "message": "hi", "notify_when_idle": " true "});
        assert_eq!(
            repair_streamed_input(&host, "SendMessage", &send)["notify_when_idle"],
            json!(" true ")
        );
    }

    #[test]
    fn a_bom_stripping_host_lets_the_type_checks_see_the_value() {
        let host = RecordingRepairHost::default();
        for (text, expected) in [("\u{feff}true", true), ("\u{feff} true ", true)] {
            let repaired = repair_streamed_input(
                &host,
                "ExitWorktree",
                &json!({"action": "keep", "discard_changes": text}),
            );
            assert_eq!(repaired["discard_changes"], json!(expected), "{text:?}");
        }
        let repaired =
            repair_streamed_input(&host, "ReportFindings", &json!({"findings": "\u{feff}[]"}));
        assert_eq!(repaired["findings"], json!([]));
        let repaired = repair_json_schema_input(
            &host,
            Some(&json!({"type": "object", "properties": {"items": {"type": "array"}}})),
            &json!({"items": "\u{feff}[1,2]"}),
        );
        assert_eq!(repaired["items"], json!([1, 2]));
        // The number arm compares the native `f64` `Display` spelling against
        // the original text, so a BOM'd spelling is not a canonical number.
        let kept = repair_streamed_input(
            &host,
            "LSP",
            &json!({"operation": "hover", "filePath": "a.rs", "line": "\u{feff}10"}),
        );
        assert_eq!(kept["line"], json!("\u{feff}10"));
        assert_eq!(
            host.seen(),
            vec![
                "\u{feff}true".to_owned(),
                "\u{feff} true ".to_owned(),
                "\u{feff}[]".to_owned(),
                "\u{feff}[1,2]".to_owned(),
                "\u{feff}10".to_owned(),
            ],
            "the repair hands the host the original BOM-prefixed text"
        );
    }

    #[test]
    fn resolve_json_type_handles_depth_cycles_and_untyped_schemas() {
        // A 60-level chain still resolves; the walk stops past its 64-level
        // bound.
        let mut shallow = json!({"type": "string"});
        for _ in 0..60 {
            shallow = json!({"anyOf": [shallow]});
        }
        assert_eq!(resolve_json_type(&shallow, None, &mut Vec::new()), Some("string".to_owned()));
        let mut deep = json!({"type": "string"});
        for _ in 0..70 {
            deep = json!({"anyOf": [deep]});
        }
        assert_eq!(resolve_json_type(&deep, None, &mut Vec::new()), None);

        // A self-referencing `$defs` chain resolves to nothing rather than
        // recursing forever.
        let defs = json!({"Loop": {"$ref": "#/$defs/Loop"}});
        assert_eq!(
            resolve_json_type(&json!({"$ref": "#/$defs/Loop"}), Some(&defs), &mut Vec::new()),
            None
        );

        // An empty `type` array and a null-only one declare no repairable type.
        assert_eq!(resolve_json_type(&json!({"type": []}), None, &mut Vec::new()), None);
        assert_eq!(resolve_json_type(&json!({"type": ["null"]}), None, &mut Vec::new()), None);

        // A null `$defs` falls back to `definitions`.
        let host = TestRepairHost;
        let schema = json!({
            "type": "object",
            "properties": {"flag": {"$ref": "#/definitions/Flag"}},
            "$defs": null,
            "definitions": {"Flag": {"type": "boolean"}}
        });
        let repaired = repair_json_schema_input(&host, Some(&schema), &json!({"flag": "true"}));
        assert_eq!(repaired["flag"], json!(true));
    }

    #[test]
    fn mcp_json_schema_repairs_top_level_fields_by_resolved_type() {
        let host = TestRepairHost;
        let schema = json!({
            "type": "object",
            "properties": {
                "text": {"type": "string"},
                "count": {"type": "number"},
                "flag": {"type": "boolean"},
                "ints": {"type": "integer"},
                "items": {"type": "array"},
                "opts": {"type": "object"},
                "anything": {"description": "free form"},
                "titled": {"title": "T", "description": "d"},
                "viaRef": {"$ref": "#/$defs/Flag"},
                "choice": {"type": "string", "enum": ["a", "b"]},
                "multi": {"anyOf": [{"type": "string"}, {"type": "number"}]},
                "mix": {"anyOf": [{"type": "string"}, {"type": "object"}]},
                "nullish": {"type": ["string", "number"]},
                "maybe": {"type": ["null", "boolean"]}
            },
            "$defs": {"Flag": {"type": "boolean"}}
        });
        let input = json!({
            "text": "hi",
            "count": "42",
            "flag": " true ",
            "ints": "7",
            "items": " [1,2] ",
            "opts": "{\"a\":1}",
            "anything": "true",
            "titled": "{\"a\":1}",
            "viaRef": "true",
            "choice": "c",
            "multi": "42",
            "mix": "{\"a\":1}",
            "nullish": "42",
            "maybe": "true"
        });
        let repaired = repair_json_schema_input(&host, Some(&schema), &input);
        assert_eq!(repaired["count"], json!(42));
        assert_eq!(repaired["flag"], json!(true));
        assert_eq!(repaired["ints"], json!(7));
        assert_eq!(repaired["items"], json!([1, 2]));
        assert_eq!(repaired["opts"], json!({"a": 1}));
        assert_eq!(repaired["anything"], json!(true));
        assert_eq!(repaired["titled"], json!({"a": 1}));
        assert_eq!(repaired["viaRef"], json!(true));
        assert_eq!(repaired["mix"], json!({"a": 1}));
        assert_eq!(repaired["maybe"], json!(true));
        assert_eq!(repaired["text"], json!("hi"));
        assert_eq!(repaired["multi"], json!("42"));
        assert_eq!(repaired["nullish"], json!("42"));

        let defs_schema = json!({
            "type": "object",
            "properties": {
                "refd": {"$ref": "#/definitions/B"},
                "arr": {"$ref": "#/definitions/Arr"},
                "oneOfMix": {"oneOf": [{"type": "string"}, {"type": "array"}]}
            },
            "definitions": {"B": {"type": "boolean"}, "Arr": {"type": "array"}}
        });
        let defs_input = json!({"refd": "true", "arr": "[1]", "oneOfMix": "[1]"});
        let repaired = repair_json_schema_input(&host, Some(&defs_schema), &defs_input);
        assert_eq!(repaired["refd"], json!(true));
        assert_eq!(repaired["arr"], json!([1]));
        assert_eq!(repaired["oneOfMix"], json!([1]));

        let controls = json!({
            "count": " 42 ",
            "flag": "1",
            "ints": "7.5",
            "items": "{\"a\":1}",
            "opts": "[1,2]",
            "anything": "\"hi\"",
            "nullish": "42"
        });
        let repaired = repair_json_schema_input(&host, Some(&schema), &controls);
        assert_eq!(repaired["count"], json!(" 42 "));
        assert_eq!(repaired["flag"], json!("1"));
        assert_eq!(repaired["ints"], json!("7.5"));
        assert_eq!(repaired["items"], json!("{\"a\":1}"));
        assert_eq!(repaired["opts"], json!("[1,2]"));
        assert_eq!(repaired["anything"], json!("\"hi\""));
        let null_any = repair_json_schema_input(
            &host,
            Some(&schema),
            &json!({"anything": "null", "titled": "ok"}),
        );
        assert_eq!(null_any["anything"], json!("null"));
        assert_eq!(null_any["titled"], json!("ok"));
    }

    #[test]
    fn exit_plan_mode_allowed_prompts_array_strings_repair() {
        let host = TestRepairHost;
        let prompts = json!([{"tool": "Bash", "prompt": "run tests"}]);
        for text in [prompts.to_string(), format!(" {prompts} "), "[]".to_owned()] {
            let repaired =
                repair_streamed_input(&host, "ExitPlanMode", &json!({"allowedPrompts": text}));
            if text.trim() == "[]" {
                assert_eq!(repaired["allowedPrompts"], json!([]));
            } else {
                assert_eq!(repaired["allowedPrompts"], prompts);
            }
        }
        for text in ["notjson", "{\"a\":1}"] {
            let kept =
                repair_streamed_input(&host, "ExitPlanMode", &json!({"allowedPrompts": text}));
            assert_eq!(kept["allowedPrompts"], json!(text));
        }
    }

    #[test]
    fn ask_user_question_repairs_questions_array_and_metadata_object() {
        let host = TestRepairHost;
        let question = json!({
            "question": "Q?",
            "header": "H",
            "options": [{"label": "A", "description": "d"}, {"label": "B", "description": "e"}],
            "multiSelect": false
        });
        let qs = json!([question]);
        for text in [qs.to_string(), format!(" {qs} ")] {
            let repaired =
                repair_streamed_input(&host, "AskUserQuestion", &json!({"questions": text}));
            assert_eq!(repaired["questions"], qs);
        }
        for (text, expected) in
            [("{}", json!({})), ("{\"source\":\"probe\"}", json!({"source": "probe"}))]
        {
            let repaired = repair_streamed_input(
                &host,
                "AskUserQuestion",
                &json!({"questions": [question], "metadata": text}),
            );
            assert_eq!(repaired["metadata"], expected);
        }
        let kept =
            repair_streamed_input(&host, "AskUserQuestion", &json!({"questions": "{\"a\":1}"}));
        assert_eq!(kept["questions"], json!("{\"a\":1}"));
        let answers = repair_streamed_input(
            &host,
            "AskUserQuestion",
            &json!({"questions": [], "answers": "{}"}),
        );
        assert_eq!(answers["answers"], json!("{}"));
    }

    #[test]
    fn monitor_timeout_numeric_strings_repair_only_canonically() {
        let host = TestRepairHost;
        for (text, expected) in [("60000", json!(60000)), ("600000", json!(600_000))] {
            let repaired = repair_streamed_input(
                &host,
                "Monitor",
                &json!({"description": "probe", "command": "true", "timeout_ms": text}),
            );
            assert_eq!(repaired["timeout_ms"], expected, "{text:?}");
        }
        for text in [" 60000 ", "60000.0", "6e4", "abc", "true"] {
            let kept = repair_streamed_input(
                &host,
                "Monitor",
                &json!({"description": "probe", "command": "true", "timeout_ms": text}),
            );
            assert_eq!(kept["timeout_ms"], json!(text), "{text:?}");
        }
    }

    #[test]
    fn monitor_ws_object_strings_repair() {
        let host = TestRepairHost;
        let ws = json!({"url": "wss://example.com/stream", "protocols": ["v1"]});
        for text in [ws.to_string(), format!(" {ws} ")] {
            let repaired = repair_streamed_input(
                &host,
                "Monitor",
                &json!({"description": "probe", "ws": text}),
            );
            assert_eq!(repaired["ws"], ws, "{text:?}");
        }
        for text in ["notjson", "[1,2]", "true"] {
            let kept = repair_streamed_input(
                &host,
                "Monitor",
                &json!({"description": "probe", "ws": text}),
            );
            assert_eq!(kept["ws"], json!(text), "{text:?}");
        }
    }

    #[test]
    fn array_strings_repair_for_findings_and_web_search_domains() {
        let host = TestRepairHost;
        let finding = json!({"file": "a.rs", "line": 1, "summary": "s", "failure_scenario": "f"});
        let repaired = repair_streamed_input(
            &host,
            "ReportFindings",
            &json!({"findings": json!([finding]).to_string()}),
        );
        assert_eq!(repaired["findings"], json!([finding]));
        assert_eq!(
            repair_streamed_input(&host, "ReportFindings", &json!({"findings": "[]"}))["findings"],
            json!([])
        );
        assert_eq!(
            repair_streamed_input(&host, "ReportFindings", &json!({"findings": "{}"}))["findings"],
            json!("{}")
        );
        for (key, text, expected) in [
            ("allowed_domains", "[\"example.com\"]", json!(["example.com"])),
            ("blocked_domains", " [\"bad.example\"] ", json!(["bad.example"])),
            ("allowed_domains", "[]", json!([])),
        ] {
            let mut input = Map::new();
            input.insert(key.to_owned(), json!(text));
            let repaired = repair_streamed_input(&host, "WebSearch", &Value::Object(input));
            assert_eq!(repaired.get(key), Some(&expected), "{key} {text:?}");
        }
        assert_eq!(
            repair_streamed_input(&host, "WebSearch", &json!({"allowed_domains": "notjson"}))["allowed_domains"],
            json!("notjson")
        );
    }

    #[test]
    fn the_number_arm_spells_through_native_f64_display() {
        for (parsed, original, expected) in [
            (json!(5), "5", true),
            (json!(0), "0", true),
            (json!(-0.0), "-0", false),
            (json!(1e21), "1e+21", false),
            (json!(1e21), "1e21", false),
            (json!(1e21), "1000000000000000000000", true),
        ] {
            assert_eq!(number_matches(&parsed, original, false), expected, "{original:?}");
        }
        // An integer field still requires an integral value.
        assert!(!number_matches(&json!(2.5), "2.5", true));
    }

    #[test]
    fn lsp_numeric_strings_repair_only_canonical_spellings() {
        let host = TestRepairHost;
        let repaired = repair_streamed_input(
            &host,
            "LSP",
            &json!({"operation": "goToDefinition", "filePath": "a.rs", "line": "10", "character": "3"}),
        );
        assert_eq!(repaired["line"], json!(10));
        assert_eq!(repaired["character"], json!(3));

        let fractional = repair_streamed_input(
            &host,
            "LSP",
            &json!({"operation": "hover", "filePath": "a.rs", "line": "2.5", "character": "-1"}),
        );
        assert_eq!(fractional["line"], json!(2.5));
        assert_eq!(fractional["character"], json!(-1));

        for spelling in
            ["02", "+2", " 2 ", "2.0", "2.50", "2.", ".5", "-0", "1e1", "0x2", "", "Infinity"]
        {
            let kept = repair_streamed_input(
                &host,
                "LSP",
                &json!({"operation": "hover", "filePath": "a.rs", "line": spelling, "character": 1}),
            );
            assert_eq!(kept["line"], json!(spelling), "spelling {spelling:?}");
        }
    }
}
