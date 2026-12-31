//! The external MCP client's control surface: the control-channel sanitizers
//! and the staged `mcp_call` envelope (request validation, staged file tokens,
//! lane-path checks, output collection and the success content mapping).
//!
//! A staged `mcp_call` control request carries `input_files` and
//! `output_files` beside the tool arguments: the arguments' `{{in:NAME}}`
//! tokens substitute the staged input file's path and the `{{out:NAME}}` tokens
//! the output file's path. Each file's `lane_path` is its path on the local
//! filesystem, which must normalize under the staged lane root (production's
//! root is the `/working` sync root); the reference's synced-file lane and
//! its `if_match` compare-and-swap are not ported, so the files are read and
//! written directly under that root.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

use crate::call::{StagedStop, StagedStopSignal, parse_expires_at_ms};
use crate::client::Client;
use crate::config::js_number_string;
use crate::elicitation::{
    ELICITATION_URL_TOO_LONG, UrlElicitationDialog, UrlElicitationStep, sanitize_elicitation_url,
    url_elicitation_step,
};
use crate::host::{AbortHandle, Host};
use crate::support::{
    DeepJson, clone_deep, clone_deep_map, invisible_glyph_pattern, js_truthy, json_pretty,
    mcp_error_text, utf16_len,
};
use crate::transport::stdio::validate_tool_call_result;

/// The largest projected `contents` JSON an `mcp_read_resource` answers,
/// counted in UTF-16 code units (the reference's cap).
pub(crate) const CONTROL_RESOURCE_MAX_CHARS: usize = 10_485_760;

/// The reference's control sanitizer: strips invisible glyphs to a fixed point
/// (at most 64 rounds, empty on a failure to settle) after a 4096-unit cap,
/// then caps the result at 1024 UTF-16 units.
pub fn control_sanitize(text: &str) -> String {
    let mut current = utf16_prefix(text, 4096);
    let mut settled = false;
    for _ in 0..64 {
        let next = invisible_glyph_pattern().replace_all(&current, "").into_owned();
        if next == current {
            current = next;
            settled = true;
            break;
        }
        current = next;
    }
    if !settled {
        return String::new();
    }
    utf16_prefix(&current, 1024)
}

/// The reference's display-name sanitizer at its default 64-unit limit:
/// NFKC-normalise, replace `'` and backticks with spaces, cap at 4096 UTF-16
/// units, replace invisible glyphs and the reference's quoting/bracket set
/// with spaces, collapse JS whitespace runs, trim, then cut past 64 UTF-16
/// units with an ellipsis.
pub(crate) fn control_display_name(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let normalized: String = text.nfkc().collect();
    let unquoted: String = normalized
        .chars()
        .map(|character| if matches!(character, '\'' | '`') { ' ' } else { character })
        .collect();
    let capped = utf16_prefix(&unquoted, 4096);
    let invisible = invisible_glyph_pattern().replace_all(&capped, " ");
    let spaced: String = invisible
        .chars()
        .map(|character| if display_forbidden(character) { ' ' } else { character })
        .collect();
    let mut collapsed = String::with_capacity(spaced.len());
    let mut pending_space = false;
    for character in spaced.chars() {
        if js_whitespace(character) {
            if !collapsed.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            collapsed.push(' ');
            pending_space = false;
        }
        collapsed.push(character);
    }
    if collapsed.encode_utf16().count() > 64 {
        let mut truncated = utf16_prefix(&collapsed, 64);
        truncated.push('\u{2026}');
        truncated
    } else {
        collapsed
    }
}

/// The first `units` UTF-16 code units of `text`, whole characters only: a
/// Rust string has no lone surrogates to leave at the boundary.
pub(crate) fn utf16_prefix(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if used + width > units {
            break;
        }
        out.push(character);
        used += width;
    }
    out
}

/// The reference's quoting and bracket set replaced with spaces.
pub(crate) fn display_forbidden(character: char) -> bool {
    matches!(
        character,
        '<' | '>'
            | '"'
            | ';'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{201A}'
            | '\u{201C}'
            | '\u{201D}'
            | '\u{201E}'
            | '\u{00AB}'
            | '\u{00BB}'
            | '\u{2039}'
            | '\u{203A}'
            | '\u{2329}'
            | '\u{232A}'
            | '\u{27E8}'
            | '\u{27E9}'
            | '\u{27EA}'
            | '\u{27EB}'
            | '\u{3008}'
            | '\u{3009}'
            | '\u{300A}'
            | '\u{300B}'
    )
}

/// The reference's `tengu_mcp_strip_trailing_xml_tags` gate: JS truthiness
/// over the cached GrowthBook value, false when the disk cache is shut or the
/// feature is absent.
pub(crate) fn mcp_trailing_xml_strip_enabled(host: &Host) -> bool {
    host.settings()
        .cached_growth_book_value("tengu_mcp_strip_trailing_xml_tags")
        .is_some_and(|value| js_truthy(&value))
}

/// The model-facing call's argument transform: the trailing-XML-tag strip runs
/// only for a model-issued call; a hook's `mcp_tool` call and the
/// permission-prompt tool keep their arguments verbatim even with the gate on.
/// The result is a [`DeepJson`] because the arguments may nest as deep as the
/// reference's [`crate::client::MCP_TOOL_ARGUMENTS_MAX_DEPTH`] (39,999-level)
/// stack boundary, where a plain `Value::clone` would overflow the caller's
/// stack.
pub(crate) fn call_arguments(
    arguments: &Value,
    model_issued: bool,
    strip_enabled: bool,
) -> DeepJson {
    if model_issued {
        strip_trailing_xml_tags(arguments, strip_enabled)
    } else {
        DeepJson::new(clone_deep(arguments))
    }
}

/// The reference's `</invoke>` strip: a model sometimes emits a
/// trailing `</paramName></invoke>` suffix inside an MCP tool argument string.
/// With the gate on, each string argument whose trimmed end carries that
/// suffix is stripped, unless the original string holds an opening
/// `<paramName` tag, which marks a real XML body. Non-string values and
/// arguments without the suffix pass through unchanged. Clones walk
/// iteratively through [`clone_deep`] / [`clone_deep_map`], never a recursive
/// `Value::clone` over the deep arguments.
pub(crate) fn strip_trailing_xml_tags(arguments: &Value, gate_on: bool) -> DeepJson {
    let Value::Object(entries) = arguments else {
        return DeepJson::new(clone_deep(arguments));
    };
    if !gate_on {
        return DeepJson::new(clone_deep(arguments));
    }
    let mut stripped: Option<Map<String, Value>> = None;
    for (name, value) in entries {
        let Value::String(original) = value else {
            continue;
        };
        let Some(without_invoke) = strip_suffix_ignore_case(js_trim_end(original), "</invoke>")
        else {
            continue;
        };
        let rest = js_trim_end(without_invoke);
        let closing = format!("</{name}>");
        let Some(without_closing) = strip_suffix_ignore_case(rest, &closing) else {
            continue;
        };
        if opening_tag_matches(original, name) {
            continue;
        }
        let target = stripped.get_or_insert_with(|| clone_deep_map(entries));
        target.insert(name.clone(), Value::String(js_trim_end(without_closing).to_owned()));
    }
    stripped.map_or_else(
        || DeepJson::new(clone_deep(arguments)),
        |map| DeepJson::new(Value::Object(map)),
    )
}

/// The tail of `text` before `suffix` when it ends with `suffix`
/// case-insensitively, else `None`.
pub(crate) fn strip_suffix_ignore_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let mut characters = text.char_indices().rev();
    let mut start = text.len();
    for expected in suffix.chars().rev() {
        let (index, actual) = characters.next()?;
        if !actual.to_lowercase().eq(expected.to_lowercase()) {
            return None;
        }
        start = index;
    }
    Some(&text[..start])
}

/// The reference's opening-tag guard: `/<paramName[\s>/]/i` over the original
/// argument string, with the name's regex metacharacters escaped. The
/// whitespace class is ECMAScript `\s`, not Unicode White_Space.
pub(crate) fn opening_tag_matches(original: &str, name: &str) -> bool {
    const JS_WHITESPACE_CLASS: &str = r"\x{0009}-\x{000D}\x{0020}\x{00A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
    let pattern = format!(r"(?i)<{}[{JS_WHITESPACE_CLASS}>/]", regex::escape(name));
    regex::Regex::new(&pattern).is_ok_and(|pattern| pattern.is_match(original))
}

/// `String.prototype.trimEnd`'s ECMAScript whitespace set.
pub(crate) fn js_trim_end(text: &str) -> &str {
    text.trim_end_matches(|character: char| {
        matches!(
            character,
            '\u{0009}'..='\u{000D}'
                | '\u{0020}'
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
        )
    })
}

/// JavaScript's `\s`.
pub(crate) fn js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// A staged `mcp_call`'s outcome: the `staging` object the reference answers
/// with, and the success answer's `content` (through the reference's content
/// mapping) with the raw `structuredContent`/`_meta` beside it (absent on
/// every staging failure).
pub struct StagedOutcome {
    pub staging: Value,
    pub tool: Option<Value>,
}

/// The staged-file token `{{in:NAME}}` / `{{out:NAME}}`; whole-string only,
/// as the reference's `/^\{\{(in|out):([A-Za-z0-9_-]{1,64})\}\}$/`.
pub(crate) fn staged_token(value: &str) -> Option<(&str, &str)> {
    let rest = value.strip_prefix("{{")?.strip_suffix("}}")?;
    let (kind, name) = rest.split_once(':')?;
    if !matches!(kind, "in" | "out") {
        return None;
    }
    if name.is_empty()
        || name.len() > 64
        || !name.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
    {
        return None;
    }
    Some((kind, name))
}

/// Every whole-string staged token in a value, in traversal order. The walk
/// keeps an explicit stack, because the arguments arrive at untrusted depth
/// and recursion would abort.
pub(crate) fn collect_staged_tokens(value: &Value, tokens: &mut Vec<String>) {
    let mut stack = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            Value::String(text) => {
                if staged_token(text).is_some() && !tokens.iter().any(|token| token == text) {
                    tokens.push(text.clone());
                }
            }
            Value::Array(items) => stack.extend(items.iter().rev()),
            Value::Object(fields) => stack.extend(fields.values().rev()),
            _ => {}
        }
    }
}

/// Replace each whole-string staged token with its staged path. The copy walks
/// iteratively, mirroring `clone_deep`, so a deep arguments value never
/// recurses on the control worker thread.
pub(crate) fn substitute_staged_tokens(value: &Value, paths: &HashMap<String, String>) -> Value {
    enum Job<'a> {
        Value(&'a Value),
        Array(usize),
        Object(Vec<&'a str>, usize),
    }
    let mut stack = vec![Job::Value(value)];
    let mut built: Vec<Value> = Vec::new();
    while let Some(job) = stack.pop() {
        match job {
            Job::Value(Value::String(text)) => {
                built.push(Value::String(paths.get(text).cloned().unwrap_or_else(|| text.clone())));
            }
            Job::Value(Value::Array(items)) => {
                stack.push(Job::Array(items.len()));
                stack.extend(items.iter().rev().map(Job::Value));
            }
            Job::Value(Value::Object(fields)) => {
                let keys: Vec<&str> = fields.keys().map(String::as_str).collect();
                stack.push(Job::Object(keys, fields.len()));
                stack.extend(fields.values().rev().map(Job::Value));
            }
            Job::Value(other) => built.push(other.clone()),
            Job::Array(count) => {
                let start = built.len() - count;
                let items = built.split_off(start);
                built.push(Value::Array(items));
            }
            Job::Object(keys, count) => {
                let start = built.len() - count;
                let values = built.split_off(start);
                let mut map = Map::new();
                for (key, item) in keys.into_iter().zip(values) {
                    map.insert(key.to_owned(), item);
                }
                built.push(Value::Object(map));
            }
        }
    }
    built.pop().unwrap_or(Value::Null)
}

/// The reference's staging failure object. `retryable` is present only when
/// the reference supplies one (it is absent for `tool_error`).
pub(crate) fn staged_failure(code: &str, detail: &str) -> Value {
    let detail: String = detail.chars().take(2000).collect();
    json!({"ok": false, "error_code": code, "detail": detail})
}

pub(crate) fn staged_failure_outcome(code: &str, detail: &str) -> StagedOutcome {
    StagedOutcome { staging: staged_failure(code, detail), tool: None }
}

/// The name handle pattern's source as the reference reports it in its
/// `invalid_format` issue.
pub(crate) const STAGED_NAME_PATTERN: &str = "/^[A-Za-z0-9_-]{1,64}$/";

/// The staged `mcp_call` request's validated fields. `subtype` (the dispatch
/// arm's `"mcp_call"`) and `tool` (a string by the time the worker sees the
/// request) are not rechecked.
pub(crate) struct StagedRequest {
    arguments: DeepJson,
    expires_at: Option<String>,
    timeout_ms: Option<f64>,
    input_files: Vec<StagedFile>,
    output_files: Vec<StagedFile>,
}

/// One declared staged input or output file. The schema's `if_match` is
/// validated but its CAS use is unported, so it is not kept.
pub(crate) struct StagedFile {
    name: String,
    lane_path: String,
}

/// One zod `invalid_type` issue with the reference's default message.
pub(crate) fn staged_invalid_type(expected: &str, path: &[Value]) -> Value {
    json!({
        "expected": expected,
        "code": "invalid_type",
        "path": path,
        "message": "Invalid input",
    })
}

/// One zod `invalid_format` issue for the staged name handle pattern.
pub(crate) fn staged_invalid_name(path: &[Value]) -> Value {
    json!({
        "origin": "string",
        "code": "invalid_format",
        "format": "regex",
        "pattern": STAGED_NAME_PATTERN,
        "path": path,
        "message": "Invalid input",
    })
}

/// The string `min(1)` schema's too-small issue (`if_match`), named for the
/// origin of the value it checked.
pub(crate) fn staged_short_if_match(path: &[Value], origin: &str) -> Value {
    json!({
        "origin": origin,
        "code": "too_small",
        "minimum": 1,
        "inclusive": true,
        "path": path,
        "message": "Invalid input",
    })
}

/// The array `max(64)` schema's issue, which zod appends after any element
/// issues because checks run after the parse.
pub(crate) fn staged_too_many_files(path: &[Value], origin: &str) -> Value {
    json!({
        "origin": origin,
        "code": "too_big",
        "maximum": 64,
        "inclusive": true,
        "path": path,
        "message": "Invalid input",
    })
}

/// JS `value.length` as the number zod's max/min-length checks compare when
/// the property is not `undefined`: a string's UTF-16 code units, an array's
/// item count, or an object's own `length` property coerced with ToNumber.
/// `Ok(None)` is the check's `when` false - the value is null or its `length`
/// is undefined. `Err` carries the JS conversion throw's message. A string's
/// length counts UTF-16 code units, so an astral character counts twice.
#[allow(
    clippy::cast_precision_loss,
    reason = "zod's length checks compare the length as a JavaScript f64 number"
)]
pub(crate) fn staged_js_length(value: &Value) -> Result<Option<f64>, &'static str> {
    match value {
        Value::String(text) => Ok(Some(utf16_len(text) as f64)),
        Value::Array(items) => Ok(Some(items.len() as f64)),
        Value::Object(fields) => match fields.get("length") {
            Some(length) => staged_js_to_number(length).map(Some),
            None => Ok(None),
        },
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(None),
    }
}

/// The origin a zod length check names for the value it inspected.
pub(crate) fn staged_js_length_origin(value: &Value) -> &'static str {
    match value {
        Value::Array(_) => "array",
        Value::String(_) => "string",
        _ => "unknown",
    }
}

/// JS `ToNumber` over a JSON value: numbers pass through, `null` is 0, a
/// boolean is 0/1, a string parses through `Number(text)`, an array through
/// its `join(",")` string, and an object is `NaN`. An object with an own
/// `toString` key throws instead: no JSON value is callable, so JS
/// ToPrimitive finds no callable `toString` and raises `"No default value"`,
/// the reference's measured message for that throw.
pub(crate) fn staged_js_to_number(value: &Value) -> Result<f64, &'static str> {
    match value {
        Value::Number(number) => Ok(number.as_f64().unwrap_or(f64::NAN)),
        Value::Null | Value::Bool(false) => Ok(0.0),
        Value::Bool(true) => Ok(1.0),
        Value::String(text) => Ok(crate::config::js_number(text).unwrap_or(f64::NAN)),
        Value::Array(items) => {
            let joined = staged_js_array_string(items)?;
            Ok(crate::config::js_number(&joined).unwrap_or(f64::NAN))
        }
        Value::Object(fields) => {
            if fields.contains_key("toString") {
                Err("No default value")
            } else {
                Ok(f64::NAN)
            }
        }
    }
}

/// The pinned reference's `Array.prototype.join` recursion limit, measured
/// 2026-12-27: a `length` array nested 4,311 deep still answers its
/// `invalid_type` issue, while 4,312 deep throws `Maximum call stack size
/// exceeded.`.
pub(crate) const STAGED_JOIN_MAX_DEPTH: usize = 4311;

/// JS `Array.prototype.join(",")` over a JSON array's elements: `null` is
/// the empty string, booleans render `true`/`false`, numbers use JS `String`,
/// a string is itself, a nested array joins in place, and an object is
/// `[object Object]`. An object with an own `toString` key throws in JS
/// ToString with the same `"No default value"` message. The walk keeps an
/// explicit stack of array frames, because the nesting arrives at untrusted
/// depth and recursion would abort; a push past the reference's measured
/// stack depth throws as its join does.
pub(crate) fn staged_js_array_string(items: &[Value]) -> Result<String, &'static str> {
    let mut out = String::new();
    let mut stack: Vec<(&[Value], usize)> = vec![(items, 0)];
    while let Some(&(frame, index)) = stack.last() {
        if index >= frame.len() {
            stack.pop();
            continue;
        }
        let element = &frame[index];
        if let Some((_, next)) = stack.last_mut() {
            *next = index + 1;
        }
        if index > 0 {
            out.push(',');
        }
        match element {
            Value::Null => {}
            Value::Bool(true) => out.push_str("true"),
            Value::Bool(false) => out.push_str("false"),
            Value::Number(number) => {
                out.push_str(&js_number_string(number.as_f64().unwrap_or(f64::NAN)));
            }
            Value::String(text) => out.push_str(text),
            Value::Array(nested) => {
                if stack.len() >= STAGED_JOIN_MAX_DEPTH {
                    return Err("Maximum call stack size exceeded.");
                }
                stack.push((nested.as_slice(), 0));
            }
            Value::Object(fields) => {
                if fields.contains_key("toString") {
                    return Err("No default value");
                }
                out.push_str("[object Object]");
            }
        }
    }
    Ok(out)
}

/// One required string field of a staged-file object.
pub(crate) fn staged_required_string(
    entries: &Map<String, Value>,
    key: &str,
    prefix: &[Value],
    issues: &mut Vec<Value>,
) -> Option<String> {
    match entries.get(key) {
        Some(value) if value.is_string() => value.as_str().map(str::to_owned),
        _ => {
            let mut path = prefix.to_vec();
            path.push(json!(key));
            issues.push(staged_invalid_type("string", &path));
            None
        }
    }
}

/// The `name` regex: 1 to 64 ASCII handle characters.
pub(crate) fn staged_name_valid(name: &str) -> bool {
    (1..=64).contains(&name.chars().count())
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

/// One `input_files` / `output_files` field's parse: each item validates as
/// the staged-file object (`output_files` adds the optional `if_match`),
/// then a list longer than 64 appends the array's `too_big` issue. A
/// wrong-typed value that still has a JS `length` past the cap gets the same
/// `too_big` issue appended after its `invalid_type`. A JS conversion throw
/// aborts the parse (`Err`), discarding issues already collected.
pub(crate) fn staged_files(
    value: &Value,
    field: &str,
    outputs: bool,
    issues: &mut Vec<Value>,
) -> Result<Vec<StagedFile>, &'static str> {
    let Value::Array(items) = value else {
        issues.push(staged_invalid_type("array", &[json!(field)]));
        // Zod compares `!(length <= 64)`, so a NaN length fails the cap too.
        if let Some(length) = staged_js_length(value)?
            && (length.is_nan() || length > 64.0)
        {
            issues.push(staged_too_many_files(&[json!(field)], staged_js_length_origin(value)));
        }
        return Ok(Vec::new());
    };
    let mut files = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let prefix = vec![json!(field), json!(index)];
        let Some(entries) = item.as_object() else {
            issues.push(staged_invalid_type("object", &prefix));
            continue;
        };
        let name = staged_required_string(entries, "name", &prefix, issues);
        if let Some(name) = &name
            && !staged_name_valid(name)
        {
            let mut path = prefix.clone();
            path.push(json!("name"));
            issues.push(staged_invalid_name(&path));
        }
        let lane_path = staged_required_string(entries, "lane_path", &prefix, issues);
        if outputs && let Some(if_match) = entries.get("if_match") {
            match if_match {
                Value::String(if_match) if if_match.is_empty() => {
                    let mut path = prefix.clone();
                    path.push(json!("if_match"));
                    issues.push(staged_short_if_match(&path, "string"));
                }
                Value::String(_) => {}
                other => {
                    let mut path = prefix.clone();
                    path.push(json!("if_match"));
                    issues.push(staged_invalid_type("string", &path));
                    // Zod compares `!(length >= 1)`, so a NaN length fails too.
                    if let Some(length) = staged_js_length(other)?
                        && (length.is_nan() || length < 1.0)
                    {
                        issues.push(staged_short_if_match(&path, staged_js_length_origin(other)));
                    }
                }
            }
        }
        if let (Some(name), Some(lane_path)) = (name, lane_path) {
            files.push(StagedFile { name, lane_path });
        }
    }
    if items.len() > 64 {
        issues.push(staged_too_many_files(&[json!(field)], "array"));
    }
    Ok(files)
}

/// The parse of a staged `mcp_call` request: fields validate in schema order,
/// accumulating every zod issue; a string field's pattern check runs
/// only when its type parsed, while the array and `min(1)` length checks run
/// whenever the value has a JS `length`, even after a type failure. Unknown
/// keys are stripped. Any issue is the reference's `invalid request: <pretty
/// JSON issues>` detail. A JS length conversion throw aborts the parse at
/// once with `unexpected failure: <message>`, discarding the issues so far,
/// as the reference's wrapper reports the throw safeParse never catches.
pub(crate) fn parse_staged_request(request: &Value) -> Result<StagedRequest, String> {
    let Some(fields) = request.as_object() else {
        return Err(staged_invalid_request(vec![staged_invalid_type("object", &[])]));
    };
    let mut issues: Vec<Value> = Vec::new();
    let arguments = match fields.get("arguments") {
        None => DeepJson::new(json!({})),
        Some(value @ Value::Object(_)) => DeepJson::new(clone_deep(value)),
        Some(_) => {
            issues.push(staged_invalid_type("record", &[json!("arguments")]));
            DeepJson::new(json!({}))
        }
    };
    let expires_at = match fields.get("expires_at") {
        None => None,
        Some(value) if value.is_string() => value.as_str().map(str::to_owned),
        Some(_) => {
            issues.push(staged_invalid_type("string", &[json!("expires_at")]));
            None
        }
    };
    let timeout_ms = match fields.get("timeout_ms") {
        None => None,
        Some(Value::Number(number)) => {
            if let Some(value) = number.as_f64() {
                Some(value)
            } else {
                issues.push(staged_invalid_type("number", &[json!("timeout_ms")]));
                None
            }
        }
        Some(_) => {
            issues.push(staged_invalid_type("number", &[json!("timeout_ms")]));
            None
        }
    };
    let input_files = match fields.get("input_files") {
        None => Vec::new(),
        Some(value) => match staged_files(value, "input_files", false, &mut issues) {
            Ok(files) => files,
            Err(message) => return Err(format!("unexpected failure: {message}")),
        },
    };
    let output_files = match fields.get("output_files") {
        None => Vec::new(),
        Some(value) => match staged_files(value, "output_files", true, &mut issues) {
            Ok(files) => files,
            Err(message) => return Err(format!("unexpected failure: {message}")),
        },
    };
    if !issues.is_empty() {
        return Err(staged_invalid_request(issues));
    }
    Ok(StagedRequest { arguments, expires_at, timeout_ms, input_files, output_files })
}

/// The reference's `invalid request: <pretty JSON issues>` detail.
pub(crate) fn staged_invalid_request(issues: Vec<Value>) -> String {
    let pretty = json_pretty(&Value::Array(issues)).unwrap_or_else(|| "[]".to_owned());
    format!("invalid request: {pretty}")
}

/// The staged `timeout_ms`: the 120000 default, clamped to [1000, 600000].
pub(crate) fn staged_timeout_ms(timeout_ms: Option<f64>) -> f64 {
    timeout_ms.unwrap_or(120_000.0).clamp(1_000.0, 600_000.0)
}

/// The reference's working sync dir.
pub(crate) const STAGED_WORKING_DIR: &str = "/working";

/// The directory-sync tree reserved inside the working sync dir.
pub(crate) const STAGED_RESERVED_DIR: &str = "/.ccr-seed";

/// The refusal detail for a lane path on the reserved tree.
pub(crate) const STAGED_LANE_RESERVED: &str = "/working/.ccr-seed is reserved for directory sync";

/// The staged output collection cap (25 MiB).
pub(crate) const STAGED_OUTPUT_CAP: u64 = 26_214_400;

/// The staged input cap, matching the output cap so an input file cannot be
/// read unbounded into memory.
pub(crate) const STAGED_INPUT_CAP: u64 = STAGED_OUTPUT_CAP;

/// Stale staging directories older than two days are swept at staging start,
/// mirroring the shadow-repo stale sweep.
const STAGED_STALE_SECS: u64 = 2 * 24 * 60 * 60;

/// The staging directory name prefix; only directories carrying it are swept.
const STAGED_DIR_PREFIX: &str = "hp-mcp-staging-";

/// `path.posix.normalize`: lexical `.`/`..` resolution and repeated-slash
/// collapse, keeping a trailing slash except for the root `/`; an absolute
/// path clamps `..` at the root.
pub(crate) fn staged_posix_normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let absolute = path.starts_with('/');
    let trailing_separator = path.ends_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => match segments.last() {
                Some(last) if *last != ".." => {
                    segments.pop();
                }
                Some(_) | None if !absolute => segments.push(".."),
                Some(_) | None => {}
            },
            segment => segments.push(segment),
        }
    }
    let joined = segments.join("/");
    if absolute {
        if joined.is_empty() {
            "/".to_owned()
        } else if trailing_separator {
            format!("/{joined}/")
        } else {
            format!("/{joined}")
        }
    } else if joined.is_empty() {
        if trailing_separator { "./".to_owned() } else { ".".to_owned() }
    } else if trailing_separator {
        format!("{joined}/")
    } else {
        joined
    }
}

/// A relative lane path whose normalized form (backslashes read as separators,
/// as the reference's join does) sits on the reserved `/.ccr-seed` tree.
pub(crate) fn staged_lane_reserved(relative: &str) -> bool {
    let joined = staged_posix_normalize(&format!("/{}", relative.replace('\\', "/")));
    let trimmed = joined.strip_suffix('/').unwrap_or(&joined);
    match trimmed.strip_prefix(STAGED_RESERVED_DIR) {
        Some(rest) => rest.is_empty() || rest.starts_with('/'),
        None => false,
    }
}

/// Validates a staged file's `lane_path` against `lane_root` (production's
/// root is [`STAGED_WORKING_DIR`]), answering its normalized relative path
/// under that root (the duplicate-output key) or the reference's staging
/// `tool_error` detail.
pub(crate) fn staged_lane_path(
    kind: &str,
    lane_path: &str,
    lane_root: &Path,
) -> Result<String, String> {
    let quoted = serde_json::to_string(lane_path).unwrap_or_default();
    let invalid = |message: &str| format!("invalid {kind} lane_path {quoted}: {message}");
    if lane_path.contains('\0') {
        return Err(invalid("path contains null bytes"));
    }
    if !lane_path.starts_with('/') {
        return Err(invalid("path must be absolute"));
    }
    let normalized = staged_posix_normalize(lane_path);
    let trimmed = if normalized == "/" {
        normalized.as_str()
    } else {
        normalized.strip_suffix('/').unwrap_or(&normalized)
    };
    let root_text = lane_root.to_string_lossy();
    let normalized_root = staged_posix_normalize(&root_text);
    let root_trimmed = if normalized_root == "/" {
        normalized_root.as_str()
    } else {
        normalized_root.strip_suffix('/').unwrap_or(&normalized_root)
    };
    let relative = if root_trimmed == "/" {
        trimmed.strip_prefix('/')
    } else {
        trimmed.strip_prefix(root_trimmed).and_then(|rest| rest.strip_prefix('/'))
    };
    let Some(relative) = relative else {
        return Err(invalid("path must be under the working sync dir"));
    };
    if relative.is_empty()
        || relative == "."
        || relative.starts_with('/')
        || relative.split('/').any(|segment| segment == "..")
    {
        return Err(invalid("path must be under the working sync dir"));
    }
    if staged_lane_reserved(relative) {
        return Err(invalid(STAGED_LANE_RESERVED));
    }
    Ok(relative.to_owned())
}

/// A Rust error's raw OS error as the libuv errno name the reference reads
/// from `error.code`; an errno libuv does not name answers `UNKNOWN`,
/// and an error without a raw OS error answers nothing.
pub(crate) fn staged_io_code(error: &std::io::Error) -> Option<&'static str> {
    Some(match error.raw_os_error()? {
        libc::EPERM => "EPERM",
        libc::ENOENT => "ENOENT",
        libc::EIO => "EIO",
        libc::EACCES => "EACCES",
        libc::EBUSY => "EBUSY",
        libc::EEXIST => "EEXIST",
        libc::ENOTDIR => "ENOTDIR",
        libc::EISDIR => "EISDIR",
        libc::EINVAL => "EINVAL",
        libc::ENFILE => "ENFILE",
        libc::EMFILE => "EMFILE",
        libc::EFBIG => "EFBIG",
        libc::ENOSPC => "ENOSPC",
        libc::EROFS => "EROFS",
        libc::ENAMETOOLONG => "ENAMETOOLONG",
        libc::ELOOP => "ELOOP",
        libc::EOVERFLOW => "EOVERFLOW",
        libc::ETXTBSY => "ETXTBSY",
        libc::EBADF => "EBADF",
        libc::ENOMEM => "ENOMEM",
        libc::EAGAIN => "EAGAIN",
        libc::ENODEV => "ENODEV",
        libc::ENXIO => "ENXIO",
        libc::ENOTEMPTY => "ENOTEMPTY",
        libc::ESTALE => "ESTALE",
        libc::EDQUOT => "EDQUOT",
        _ => "UNKNOWN",
    })
}

/// Removes `hp-mcp-staging-*` directories under `staging_base` older than two
/// days, mirroring the shadow-repo stale sweep. Best effort: foreign names,
/// fresh entries, symlinks and entries whose real path escapes the base are
/// skipped, and the base itself is kept.
pub(crate) fn sweep_stale_staging_dirs(staging_base: &Path) {
    let Ok(root_meta) = std::fs::symlink_metadata(staging_base) else {
        return;
    };
    if !root_meta.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(staging_base) else {
        return;
    };
    let Ok(real_base) = std::fs::canonicalize(staging_base) else {
        return;
    };
    let Some(cutoff) =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(STAGED_STALE_SECS))
    else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !name.starts_with(STAGED_DIR_PREFIX) {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if modified >= cutoff {
            continue;
        }
        let Ok(current_root) = std::fs::symlink_metadata(staging_base) else {
            continue;
        };
        if current_root.dev() != root_meta.dev() || current_root.ino() != root_meta.ino() {
            continue;
        }
        let Ok(real_path) = std::fs::canonicalize(&path) else {
            continue;
        };
        if real_path != real_base.join(name) {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

/// A staged failure as its error code and detail, so blocking helpers return
/// the same staged failure shape the async path answers.
struct StagedFailure {
    code: &'static str,
    detail: String,
}

impl StagedFailure {
    fn new(code: &'static str, detail: String) -> Self {
        Self { code, detail }
    }

    fn tool_error(detail: String) -> Self {
        Self::new("tool_error", detail)
    }

    fn into_outcome(self) -> StagedOutcome {
        staged_failure_outcome(self.code, &self.detail)
    }
}

/// The staged output read failure detail for an open, metadata or canonicalize
/// error on a staged output.
fn staged_output_failure(name: &str, error: &std::io::Error) -> StagedFailure {
    if error.kind() == std::io::ErrorKind::NotFound {
        StagedFailure::tool_error(format!("tool did not produce output: {name}"))
    } else {
        StagedFailure::tool_error(format!(
            "output read failed for {name}: {}",
            staged_io_code(error).unwrap_or("unknown")
        ))
    }
}

/// Reads one lane input off the async worker, refusing a symlink target that
/// escapes the canonical lane root and capping the read at
/// [`STAGED_INPUT_CAP`]. Writes the bounded bytes to `staged` and answers the
/// input's content hash.
fn stage_input_file(
    resolved: &Path,
    name: &str,
    lane_path: &str,
    canonical_lane_root: &Result<PathBuf, String>,
    staged: &Path,
) -> Result<String, StagedFailure> {
    #[cfg(test)]
    offload_probe::fire(name);
    let resolved_real = match std::fs::canonicalize(resolved) {
        Ok(real) => real,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(StagedFailure::new(
                "input_missing",
                format!("input not found: {lane_path}"),
            ));
        }
        Err(error) => {
            return Err(StagedFailure::tool_error(format!(
                "input fetch failed for {lane_path}: {error}"
            )));
        }
    };
    let canonical_root = match canonical_lane_root {
        Ok(root) => root,
        Err(error) => {
            return Err(StagedFailure::tool_error(format!(
                "input fetch failed for {lane_path}: {error}"
            )));
        }
    };
    if !resolved_real.starts_with(canonical_root) {
        return Err(StagedFailure::tool_error(format!(
            "input path escapes the lane root: {lane_path}"
        )));
    }
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&resolved_real)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(StagedFailure::new(
                "input_missing",
                format!("input not found: {lane_path}"),
            ));
        }
        Err(error) => {
            return Err(StagedFailure::tool_error(format!(
                "input fetch failed for {lane_path}: {error}"
            )));
        }
    };
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            return Err(StagedFailure::tool_error(format!(
                "input fetch failed for {lane_path}: {error}"
            )));
        }
    };
    if metadata.len() > STAGED_INPUT_CAP {
        return Err(StagedFailure::new(
            "input_too_large",
            format!("input {name} is {} bytes (cap {STAGED_INPUT_CAP})", metadata.len()),
        ));
    }
    let mut bytes = Vec::new();
    let mut limited = (&file).take(STAGED_INPUT_CAP + 1);
    if let Err(error) = limited.read_to_end(&mut bytes) {
        return Err(StagedFailure::tool_error(format!(
            "input fetch failed for {lane_path}: {error}"
        )));
    }
    if bytes.len() as u64 > STAGED_INPUT_CAP {
        return Err(StagedFailure::new(
            "input_too_large",
            format!("input {name} is {} bytes (cap {STAGED_INPUT_CAP})", bytes.len()),
        ));
    }
    if let Err(error) = std::fs::write(staged, &bytes) {
        return Err(StagedFailure::tool_error(format!("input stage failed: {error}")));
    }
    Ok(content_sha256(&bytes))
}

/// Collects one staged output off the async worker and writes it into the
/// lane after canonical containment checks. Symlink targets are refused and
/// the resolved parent must stay under the canonical lane root.
fn collect_staged_output(
    staged: &Path,
    staging_real: &Path,
    name: &str,
    lane_path: &str,
    relative: &str,
    canonical_lane_root: &Result<PathBuf, String>,
    lane_root: &Path,
    abort: &AbortHandle,
    scope: &StagingScope,
) -> Result<(usize, String), StagedFailure> {
    #[cfg(test)]
    offload_probe::fire(name);
    let resolved = match std::fs::canonicalize(staged) {
        Ok(resolved) => resolved,
        Err(error) => return Err(staged_output_failure(name, &error)),
    };
    if resolved == staging_real || !resolved.starts_with(staging_real) {
        return Err(StagedFailure::tool_error(format!(
            "output path escapes the staging dir: {name}"
        )));
    }
    let handle = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&resolved)
    {
        Ok(handle) => handle,
        Err(error) => return Err(staged_output_failure(name, &error)),
    };
    let metadata = match handle.metadata() {
        Ok(metadata) => metadata,
        Err(error) => return Err(staged_output_failure(name, &error)),
    };
    if !metadata.is_file() {
        return Err(StagedFailure::tool_error(format!("output is not a regular file: {name}")));
    }
    if metadata.nlink() > 1 {
        return Err(StagedFailure::tool_error(format!("output has multiple hard links: {name}")));
    }
    if metadata.len() > STAGED_OUTPUT_CAP {
        return Err(StagedFailure::new(
            "output_too_large",
            format!("output {name} is {} bytes (cap {STAGED_OUTPUT_CAP})", metadata.len()),
        ));
    }
    let mut bytes = Vec::new();
    let mut limited = (&handle).take(metadata.len() + 1);
    if let Err(error) = limited.read_to_end(&mut bytes) {
        return Err(StagedFailure::tool_error(format!(
            "output read failed for {name}: {}",
            staged_io_code(&error).unwrap_or("unknown")
        )));
    }
    if bytes.len() as u64 != metadata.len() {
        return Err(StagedFailure::tool_error(format!("output changed during collection: {name}")));
    }
    let lane_resolved = lane_root.join(relative);
    let canonical_root = match canonical_lane_root {
        Ok(root) => root,
        Err(error) => {
            return Err(StagedFailure::tool_error(format!(
                "output write failed for {lane_path}: {error}"
            )));
        }
    };
    let Some(parent) = lane_resolved.parent() else {
        return Err(StagedFailure::tool_error(format!(
            "output write failed for {lane_path}: no parent directory"
        )));
    };
    let parent_real = match std::fs::canonicalize(parent) {
        Ok(parent) => parent,
        Err(error) => {
            return Err(StagedFailure::tool_error(format!(
                "output write failed for {lane_path}: {error}"
            )));
        }
    };
    if !parent_real.starts_with(canonical_root) {
        return Err(StagedFailure::tool_error(format!(
            "output path escapes the lane root: {lane_path}"
        )));
    }
    let Some(file_name) = lane_resolved.file_name() else {
        return Err(StagedFailure::tool_error(format!(
            "output write failed for {lane_path}: no file name"
        )));
    };
    let target = parent_real.join(file_name);
    match std::fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(StagedFailure::tool_error(format!(
                "output target is a symlink: {lane_path}"
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(StagedFailure::tool_error(format!(
                "output write failed for {lane_path}: {error}"
            )));
        }
    }
    #[cfg(test)]
    run_staged_collect_hook(name);
    if abort.is_aborted() || scope.is_cancelled() {
        return Err(StagedFailure::tool_error(STAGED_CANCELLED_DETAIL.to_owned()));
    }
    let write_result = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&target)
        .and_then(|mut file| file.write_all(&bytes));
    if let Err(error) = write_result {
        if error.raw_os_error() == Some(libc::ELOOP) {
            return Err(StagedFailure::tool_error(format!(
                "output target is a symlink: {lane_path}"
            )));
        }
        return Err(StagedFailure::tool_error(format!(
            "output write failed for {lane_path}: {error}"
        )));
    }
    Ok((bytes.len(), content_sha256(&bytes)))
}

/// A test hook called by output collection just before the lane commit,
/// keyed by output file name, so a test can cancel or drop the call while
/// the blocking collection task is in flight.
#[cfg(test)]
pub(crate) type StagedCollectHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(test)]
pub(crate) static STAGED_COLLECT_HOOK: std::sync::Mutex<Option<(String, StagedCollectHook)>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
fn run_staged_collect_hook(name: &str) {
    let hook = STAGED_COLLECT_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .filter(|(key, _)| key == name)
        .map(|(_, hook)| Arc::clone(hook));
    if let Some(hook) = hook {
        hook(name);
    }
}

/// Shared state between a staged call's guard and its offloaded filesystem
/// tasks: records cancellation and counts in-flight tasks so cleanup waits
/// for them to finish before removing the staging root.
pub(crate) struct StagingScope {
    cancelled: AtomicBool,
    active: std::sync::Mutex<usize>,
    idle: std::sync::Condvar,
}

impl StagingScope {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            active: std::sync::Mutex::new(0),
            idle: std::sync::Condvar::new(),
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub(crate) fn begin_task(self: &Arc<Self>) -> StagingLease {
        {
            let mut active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *active += 1;
        }
        StagingLease { scope: Arc::clone(self) }
    }

    fn wait_until_idle(&self) {
        let mut active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while *active > 0 {
            active = self.idle.wait(active).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn is_idle(&self) -> bool {
        *self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner) == 0
    }
}

/// One offloaded staged filesystem task's hold on the staging scope: cleanup
/// waits until every lease is released before removing the root.
pub(crate) struct StagingLease {
    scope: Arc<StagingScope>,
}

impl Drop for StagingLease {
    fn drop(&mut self) {
        let idle = {
            let mut active =
                self.scope.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *active = active.saturating_sub(1);
            if *active == 0 {
                self.scope.idle.notify_all();
                true
            } else {
                false
            }
        };
        if idle {
            wake_cleanup_owner();
        }
    }
}

/// One cleanup job for the dedicated staging cleanup thread.
struct CleanupJob {
    path: PathBuf,
    scope: Arc<StagingScope>,
    done: Option<tokio::sync::oneshot::Sender<()>>,
}

/// The dedicated staging cleanup thread's shared queue and wake. Removal runs
/// off the async runtime on a thread that does not depend on a runtime's
/// blocking pool, which may be shut down or unable to spawn a worker when
/// cleanup is requested. Jobs whose scope still has in-flight leases stay
/// pending while every other ready job runs, so one long task's cleanup never
/// blocks another call's; the thread sleeps until a job arrives or a scope's
/// last lease drops.
struct CleanupOwner {
    state: std::sync::Mutex<CleanupState>,
    wake: std::sync::Condvar,
}

struct CleanupState {
    jobs: Vec<CleanupJob>,
}

impl CleanupOwner {
    /// Queues a job and wakes the owner thread.
    fn enqueue(&self, job: CleanupJob) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.jobs.push(job);
        self.wake.notify_all();
    }

    /// Processes every pending job whose scope is idle, then sleeps until a
    /// job arrives or a lease release wakes it.
    fn run(&self) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let mut index = 0;
            while index < state.jobs.len() {
                if !state.jobs[index].scope.is_idle() {
                    index += 1;
                    continue;
                }
                let job = state.jobs.swap_remove(index);
                drop(state);
                let _ = std::fs::remove_dir_all(&job.path);
                if let Some(done) = job.done {
                    let _ = done.send(());
                }
                state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                index = 0;
            }
            state = self.wake.wait(state).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

static CLEANUP_OWNER: std::sync::OnceLock<Option<Arc<CleanupOwner>>> = std::sync::OnceLock::new();

fn cleanup_owner() -> Option<Arc<CleanupOwner>> {
    CLEANUP_OWNER
        .get_or_init(|| {
            let owner = Arc::new(CleanupOwner {
                state: std::sync::Mutex::new(CleanupState { jobs: Vec::new() }),
                wake: std::sync::Condvar::new(),
            });
            let thread_owner = Arc::clone(&owner);
            std::thread::Builder::new()
                .name("mcp-staging-cleanup".to_owned())
                .spawn(move || thread_owner.run())
                .ok()
                .map(|_| owner)
        })
        .clone()
}

/// Wakes the cleanup owner when a scope's last lease drops. Skips the wake
/// when the owner thread was never started, since no cleanup job can be
/// pending before it is. The state lock is taken before notifying so a lease
/// release racing the owner's idle check cannot be lost between that check
/// and its wait.
fn wake_cleanup_owner() {
    let Some(owner) = CLEANUP_OWNER.get().and_then(Option::as_ref) else {
        return;
    };
    let _state = owner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    owner.wake.notify_all();
}

/// A staged `mcp_call`'s temp directory: removed when the guard drops, on
/// every exit path including a dropped future (the reference's `finally`).
/// Removal always goes through the dedicated cleanup thread after any
/// in-flight filesystem task releases its lease, with a direct synchronous
/// fallback when that thread is unavailable.
pub(crate) struct StagedDir {
    path: PathBuf,
    scope: Arc<StagingScope>,
    armed: bool,
}

impl StagedDir {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, scope: Arc::new(StagingScope::new()), armed: true }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn scope(&self) -> Arc<StagingScope> {
        Arc::clone(&self.scope)
    }

    pub(crate) fn begin_task(&self) -> StagingLease {
        self.scope.begin_task()
    }

    pub(crate) async fn cleanup(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        self.scope.cancel();
        let path = std::mem::take(&mut self.path);
        let scope = Arc::clone(&self.scope);
        let Some(owner) = cleanup_owner() else {
            scope.wait_until_idle();
            let _ = std::fs::remove_dir_all(&path);
            return;
        };
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let fallback = path.clone();
        let fallback_scope = Arc::clone(&scope);
        owner.enqueue(CleanupJob { path, scope, done: Some(done_tx) });
        // The owner sends after removing and drops the sender if it cannot
        // finish, so this await always settles.
        if done_rx.await.is_err() {
            fallback_scope.wait_until_idle();
            let _ = std::fs::remove_dir_all(&fallback);
        }
    }
}

impl Drop for StagedDir {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        self.scope.cancel();
        let path = std::mem::take(&mut self.path);
        let scope = Arc::clone(&self.scope);
        if let Some(owner) = cleanup_owner() {
            owner.enqueue(CleanupJob { path, scope, done: None });
        } else {
            scope.wait_until_idle();
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// The reference's staged `cancelled by client` detail for a call the client
/// aborted.
pub(crate) const STAGED_CANCELLED_DETAIL: &str = "cancelled by client";

/// The staged outcome for a latched stop: the reference's `timeout` failure
/// for its timer, the cancelled `tool_error` for the client's abort.
pub(crate) fn staged_stop_outcome(stop: StagedStop, timeout_detail: &str) -> StagedOutcome {
    match stop {
        StagedStop::Timeout => staged_failure_outcome("timeout", timeout_detail),
        StagedStop::Abort(_) => staged_failure_outcome("tool_error", STAGED_CANCELLED_DETAIL),
    }
}

/// The reference's `notifications/cancelled` reason when a staged call's
/// single deadline expires: the `Error("staged mcp_call timed out")` the
/// staged timer aborts its controller with, stringified.
pub(crate) const STAGED_TIMEOUT_CANCEL_REASON: &str = "Error: staged mcp_call timed out";

/// The staged call's whole envelope (`runStagedMcpCall`). The schema parse
/// and request checks follow the reference; lane-path validation, the
/// duplicate-output `lane_path` check and the collected output checks (the
/// escape, regular-file, hard-link, 25 MiB cap and changed-during-collection
/// arms) are ported, while the synced-file lane's fetch/put, its traffic gate
/// and the `if_match` CAS use stay unported, so a validated lane path is still
/// read and written on the local filesystem.
pub(crate) async fn run_staged_call(
    request: &Value,
    server: &str,
    tool: &str,
    client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
    host: &Host,
    abort: AbortHandle,
) -> StagedOutcome {
    let temp_root = host.session().temp_root();
    run_staged_call_in(
        request,
        server,
        tool,
        client,
        host,
        abort,
        &temp_root,
        Path::new(STAGED_WORKING_DIR),
    )
    .await
}

/// [`run_staged_call`] with the staging base the reference's temp root
/// supplies and the lane root lane paths resolve under (production's root is
/// [`STAGED_WORKING_DIR`]): a testable seam that needs no process-wide
/// temp-dir mutation and lets tests keep lane files inside a temp directory.
pub(crate) async fn run_staged_call_in(
    request: &Value,
    server: &str,
    tool: &str,
    client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
    host: &Host,
    abort: AbortHandle,
    staging_base: &Path,
    lane_root: &Path,
) -> StagedOutcome {
    let parsed = match parse_staged_request(request) {
        Ok(parsed) => parsed,
        Err(detail) => return staged_failure_outcome("tool_error", &detail),
    };
    let outputs_declared = request.get("output_files").is_some();
    if outputs_declared && parsed.expires_at.is_none() {
        return staged_failure_outcome(
            "tool_error",
            "invalid request: expires_at is required when output_files are declared",
        );
    }
    if let Some(expires) = &parsed.expires_at {
        // The reference validates the staged `expires_at` with the same
        // timestamp parser its connect deadline uses.
        let Some(expires_ms) = parse_expires_at_ms(expires) else {
            return staged_failure_outcome(
                "expired",
                &format!("expires_at is not an RFC3339 timestamp with a zone: {expires}"),
            );
        };
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "the epoch millisecond count fits an i64 for any representable system clock"
        )]
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as i64);
        if now_ms > expires_ms {
            return staged_failure_outcome("expired", &format!("request expired at {expires}"));
        }
    }
    let mut input_lanes = Vec::with_capacity(parsed.input_files.len());
    for file in &parsed.input_files {
        match staged_lane_path("input", &file.lane_path, lane_root) {
            Ok(relative) => input_lanes.push(relative),
            Err(detail) => return staged_failure_outcome("tool_error", &detail),
        }
    }
    let mut output_lanes: HashMap<String, &str> = HashMap::new();
    let mut output_relatives = Vec::with_capacity(parsed.output_files.len());
    for file in &parsed.output_files {
        let relative = match staged_lane_path("output", &file.lane_path, lane_root) {
            Ok(relative) => relative,
            Err(detail) => return staged_failure_outcome("tool_error", &detail),
        };
        if let Some(previous) = output_lanes.get(&relative) {
            return staged_failure_outcome(
                "tool_error",
                &format!("duplicate output lane_path: {} collides with {previous}", file.lane_path),
            );
        }
        output_lanes.insert(relative.clone(), file.lane_path.as_str());
        output_relatives.push(relative);
    }
    for (kind, files) in [("input", &parsed.input_files), ("output", &parsed.output_files)] {
        let mut seen = HashSet::new();
        for file in files {
            if !seen.insert(file.name.as_str()) {
                return staged_failure_outcome(
                    "tool_error",
                    &format!("duplicate {kind} name: {}", file.name),
                );
            }
        }
    }
    let has_files = request.get("input_files").is_some() || outputs_declared;
    // Token validation runs only when a file list is declared.
    let paths: HashMap<String, String> = HashMap::new();
    if has_files {
        let mut declared: Vec<String> = Vec::new();
        for file in &parsed.input_files {
            declared.push(format!("{{{{in:{}}}}}", file.name));
        }
        for file in &parsed.output_files {
            declared.push(format!("{{{{out:{}}}}}", file.name));
        }
        let mut found = Vec::new();
        collect_staged_tokens(parsed.arguments.value(), &mut found);
        let undeclared: Vec<&str> =
            found.iter().filter(|token| !declared.contains(token)).map(String::as_str).collect();
        if !undeclared.is_empty() {
            return staged_failure_outcome(
                "tool_error",
                &format!(
                    "invalid request: args token names no declared file: {}",
                    undeclared.join(", ")
                ),
            );
        }
        let unreferenced: Vec<&str> = parsed
            .output_files
            .iter()
            .filter(|file| !found.contains(&format!("{{{{out:{}}}}}", file.name)))
            .map(|file| file.name.as_str())
            .collect();
        if !unreferenced.is_empty() {
            return staged_failure_outcome(
                "tool_error",
                &format!(
                    "invalid request: declared output not referenced by any {{{{out:NAME}}}} token in arguments: {}",
                    unreferenced.join(", ")
                ),
            );
        }
    }
    // A staging directory with `in/` and `out/` subdirectories; stale
    // staging directories are swept at staging start.
    let staging_root = staging_base.join(format!("hp-mcp-staging-{}", uuid::Uuid::new_v4()));
    let mut staging = StagedDir::new(staging_root);
    let outcome = run_staged_call_body(
        &parsed,
        server,
        tool,
        client,
        host,
        abort,
        &staging,
        staging_base,
        lane_root,
        &input_lanes,
        &output_relatives,
        has_files,
        paths,
    )
    .await;
    staging.cleanup().await;
    outcome
}

/// The staged call body once every request check passed, with the staging
/// directory at `staging_root` removed by the caller afterward.
#[allow(
    clippy::too_many_arguments,
    reason = "the staged body carries the validated request, client, host, abort handle, staging root, lane root and lane paths as one flat call"
)]
async fn run_staged_call_body(
    parsed: &StagedRequest,
    server: &str,
    tool: &str,
    client: &std::sync::Arc<tokio::sync::Mutex<Client>>,
    host: &Host,
    abort: AbortHandle,
    staging: &StagedDir,
    staging_base: &Path,
    lane_root: &Path,
    input_lanes: &[String],
    output_relatives: &[String],
    has_files: bool,
    mut paths: HashMap<String, String>,
) -> StagedOutcome {
    let staging_root = staging.path();
    let scope = staging.scope();
    let staged_dir = |sub: &str, index: usize, lane_path: &str| {
        let extension = Path::new(lane_path)
            .extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| {
                extension.len() <= 8
                    && !extension.is_empty()
                    && extension.chars().all(|character| character.is_ascii_alphanumeric())
            })
            .map(|extension| format!(".{extension}"))
            .unwrap_or_default();
        staging_root.join(sub).join(format!("{index}{extension}"))
    };
    let prepare_lease = staging.begin_task();
    let prepare_root = staging_root.to_path_buf();
    let prepare_base = staging_base.to_path_buf();
    let canonical_lane_input = lane_root.to_path_buf();
    let prepared = tokio::task::spawn_blocking(move || {
        let _lease = prepare_lease;
        sweep_stale_staging_dirs(&prepare_base);
        let dirs_ok = std::fs::create_dir_all(prepare_root.join("in")).is_ok()
            && std::fs::create_dir_all(prepare_root.join("out")).is_ok();
        let canonical_lane_root =
            std::fs::canonicalize(&canonical_lane_input).map_err(|error| error.to_string());
        (dirs_ok, canonical_lane_root)
    })
    .await;
    let (dirs_ok, canonical_lane_root) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            return staged_failure_outcome("tool_error", &format!("unexpected failure: {error}"));
        }
    };
    if !dirs_ok {
        return staged_failure_outcome("tool_error", "staging unavailable: temp_dir_refused");
    }
    let mut inputs_used = Vec::new();
    for (index, (file, relative)) in parsed.input_files.iter().zip(input_lanes).enumerate() {
        if abort.is_aborted() {
            return staged_failure_outcome("tool_error", STAGED_CANCELLED_DETAIL);
        }
        let staged = staged_dir("in", index, &file.lane_path);
        let resolved = lane_root.join(relative);
        let name = file.name.clone();
        let lane_path = file.lane_path.clone();
        let canonical_root = canonical_lane_root.clone();
        let staged_for_write = staged.clone();
        let lease = staging.begin_task();
        let staged_result = tokio::task::spawn_blocking(move || {
            let _lease = lease;
            stage_input_file(&resolved, &name, &lane_path, &canonical_root, &staged_for_write)
        })
        .await;
        let etag = match staged_result {
            Ok(Ok(etag)) => etag,
            Ok(Err(failure)) => return failure.into_outcome(),
            Err(error) => {
                return staged_failure_outcome(
                    "tool_error",
                    &format!("unexpected failure: {error}"),
                );
            }
        };
        paths.insert(format!("{{{{in:{}}}}}", file.name), staged.to_string_lossy().into_owned());
        inputs_used.push(json!({
            "lane_path": file.lane_path,
            "etag": etag,
        }));
    }
    for (index, file) in parsed.output_files.iter().enumerate() {
        let staged = staged_dir("out", index, &file.lane_path);
        paths.insert(format!("{{{{out:{}}}}}", file.name), staged.to_string_lossy().into_owned());
    }
    let arguments = if has_files {
        DeepJson::new(substitute_staged_tokens(parsed.arguments.value(), &paths))
    } else {
        parsed.arguments.clone()
    };
    let timeout_ms = staged_timeout_ms(parsed.timeout_ms);
    let timeout_detail = format!("tool call exceeded {}ms", js_number_string(timeout_ms));
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "staged_timeout_ms clamps the deadline to a positive [1000, 600000] millisecond count"
    )]
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
    let stop = StagedStopSignal::new(Some(abort.clone()), Some(deadline));
    let _stop_monitor = stop.monitor();
    let mut retries = 0usize;
    let result = loop {
        // The reference's staged timer and the abort signal race, and the
        // first to fire wins: the timer callback returns without setting its
        // timeout flag when the controller is already aborted, and a timer
        // that fired first stays the timeout.
        if let Some(kind) = stop.poll_stop() {
            return staged_stop_outcome(kind, &timeout_detail);
        }
        let call = Client::call_tool_staged(
            host.clone(),
            client,
            server,
            tool,
            arguments.value(),
            None,
            Some(&stop),
        )
        .await;
        match call {
            Ok(result) => break result,
            // The reference's aborting timer resolves the call as an isError
            // result, so the staged timeout sentence is the `tool call
            // exceeded` branch, not the unreachable `did not complete
            // within` catch.
            Err(error) if error.timeout => {
                return staged_failure_outcome("timeout", &timeout_detail);
            }
            Err(error) if error.aborted => {
                stop.cancel().fire();
                return staged_failure_outcome("tool_error", STAGED_CANCELLED_DETAIL);
            }
            Err(error) => {
                if let Some(kind) = stop.poll_stop() {
                    return staged_stop_outcome(kind, &timeout_detail);
                }
                // Erase the step future's type so the staged timeout block's
                // Send chain stays shallow. The step internally races the
                // request's stop signal and kills a running hook on stop, so
                // it is awaited directly rather than dropped by an outer
                // select.
                let url_step: std::pin::Pin<
                    Box<dyn std::future::Future<Output = UrlElicitationStep> + Send + '_>,
                > = Box::pin(url_elicitation_step(
                    host,
                    server,
                    tool,
                    UrlElicitationDialog::None,
                    Some(&stop),
                    error,
                    &mut retries,
                ));
                let url_step = url_step.await;
                if let Some(kind) = stop.poll_stop() {
                    return staged_stop_outcome(kind, &timeout_detail);
                }
                match url_step {
                    UrlElicitationStep::Retry => {}
                    UrlElicitationStep::Declined(result) => break result,
                    UrlElicitationStep::Throw(error) => {
                        return staged_failure_outcome(
                            "tool_error",
                            &format!("tool call failed: {}", error.into_message()),
                        );
                    }
                }
            }
        }
    };
    if result.get("urlElicitationDeclined").is_some() {
        let url = result
            .get("urlElicitationDeclined")
            .and_then(|declined| declined.get("url"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let shown =
            sanitize_elicitation_url(url).unwrap_or_else(|| ELICITATION_URL_TOO_LONG.to_owned());
        return staged_failure_outcome(
            "tool_error",
            &format!("URL elicitation required (open URL, then retry): {shown}"),
        );
    }
    let result = match validate_tool_call_result(server, result) {
        Ok(result) => result,
        Err(error) => {
            return staged_failure_outcome("tool_error", &format!("tool call failed: {error}"));
        }
    };
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        if let Some(kind) = stop.poll_stop() {
            return staged_stop_outcome(kind, &timeout_detail);
        }
        // The reference's staged callback throws the error's message on an
        // isError result and the staged catch wraps it as a failed call.
        return staged_failure_outcome(
            "tool_error",
            &format!("tool call failed: {}", mcp_error_text(&result)),
        );
    }
    // The reference maps the result inside the staged `call` callback (through
    // the same content mapping) reading the live cwd, session id and model at
    // mapping time (the host resolves them), so a result that maps no content
    // fails as a staging error before any output is collected.
    // The host's control channel closing silences the request while the
    // result is shaped; a silenced abort skips the shaping wait and answers
    // the staged cancelled outcome (the worker suppresses the response because
    // the request is silenced).
    let shaped = {
        let silenced = abort.silenced();
        tokio::pin!(silenced);
        tokio::select! {
            biased;
            content = host.control().map_control_content(server, tool, &result) => Some(content),
            () = &mut silenced => None,
        }
    };
    let Some(content) = shaped else {
        return staged_failure_outcome("tool_error", STAGED_CANCELLED_DETAIL);
    };
    let Some(content) = content else {
        return staged_failure_outcome(
            "tool_error",
            &format!(
                "tool call failed: MCP server \"{server}\" tool \"{tool}\": unexpected response format"
            ),
        );
    };
    let canonicalize_lease = staging.begin_task();
    let staging_root_real = staging_root.to_path_buf();
    let staging_real = match tokio::task::spawn_blocking(move || {
        let _lease = canonicalize_lease;
        std::fs::canonicalize(&staging_root_real)
    })
    .await
    {
        Ok(Ok(real)) => real,
        Ok(Err(error)) => {
            return staged_failure_outcome(
                "tool_error",
                &format!(
                    "unexpected failure: {}",
                    staged_io_code(&error).map_or_else(|| error.to_string(), str::to_owned)
                ),
            );
        }
        Err(error) => {
            return staged_failure_outcome("tool_error", &format!("unexpected failure: {error}"));
        }
    };
    let mut produced = Vec::new();
    for (index, (file, relative)) in parsed.output_files.iter().zip(output_relatives).enumerate() {
        if abort.is_aborted() {
            return staged_failure_outcome("tool_error", STAGED_CANCELLED_DETAIL);
        }
        let staged = staged_dir("out", index, &file.lane_path);
        let staging_real = staging_real.clone();
        let name = file.name.clone();
        let lane_path = file.lane_path.clone();
        let relative = relative.clone();
        let canonical_root = canonical_lane_root.clone();
        let lane_root_for_collect = lane_root.to_path_buf();
        let lease = staging.begin_task();
        let abort_for_collect = abort.clone();
        let scope_for_collect = Arc::clone(&scope);
        let collected = tokio::task::spawn_blocking(move || {
            let _lease = lease;
            collect_staged_output(
                &staged,
                &staging_real,
                &name,
                &lane_path,
                &relative,
                &canonical_root,
                &lane_root_for_collect,
                &abort_for_collect,
                &scope_for_collect,
            )
        })
        .await;
        let (bytes, etag) = match collected {
            Ok(Ok(collected)) => collected,
            Ok(Err(failure)) => return failure.into_outcome(),
            Err(error) => {
                return staged_failure_outcome(
                    "tool_error",
                    &format!("unexpected failure: {error}"),
                );
            }
        };
        if abort.is_aborted() || scope.is_cancelled() {
            return staged_failure_outcome("tool_error", STAGED_CANCELLED_DETAIL);
        }
        produced.push(json!({
            "lane_path": file.lane_path,
            "etag": etag,
            "bytes": bytes,
        }));
    }
    let mut mapped = Map::new();
    mapped.insert("content".to_owned(), content);
    for key in ["structuredContent", "_meta"] {
        if let Some(value) = result.get(key) {
            mapped.insert(key.to_owned(), value.clone());
        }
    }
    StagedOutcome {
        staging: json!({"ok": true, "outputs": produced, "inputs_used": inputs_used}),
        tool: Some(Value::Object(mapped)),
    }
}

/// The lane's content hash for a staged input or output.
pub(crate) fn content_sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(bytes);
    digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// A test seam that observes the thread running one filesystem task which
/// production offloads with `spawn_blocking`: armed with a key, the task
/// signals entry and waits for the test to release a gate. An async watcher
/// can only run and release the gate if the filesystem work is off the async
/// worker, so a regression that runs it inline lets the gate wait time out
/// and fails the test instead of hanging it.
#[cfg(test)]
pub(crate) mod offload_probe {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    /// The armed probe's async-side handle.
    pub(crate) struct Armed {
        pub(crate) entered: tokio::sync::mpsc::UnboundedReceiver<()>,
        pub(crate) gate: std::sync::mpsc::Sender<()>,
        pub(crate) released_while_gated: Arc<AtomicBool>,
        _guard: SlotGuard,
    }

    struct Entry {
        key: String,
        entered: tokio::sync::mpsc::UnboundedSender<()>,
        gate: std::sync::mpsc::Receiver<()>,
        released: Arc<AtomicBool>,
    }

    static SLOT: Mutex<Option<Entry>> = Mutex::new(None);

    /// Serializes tests that arm the process-wide slot so they cannot overwrite
    /// each other while running in parallel.
    static ARM_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Holds the serial lock for the armed lifetime and restores the previous
    /// slot on drop, so a panicking test leaves the slot clean.
    struct SlotGuard {
        _serial: tokio::sync::MutexGuard<'static, ()>,
        previous: Option<Entry>,
    }

    impl Drop for SlotGuard {
        fn drop(&mut self) {
            *SLOT.lock().unwrap_or_else(PoisonError::into_inner) = self.previous.take();
        }
    }

    /// The longest a filesystem task waits for the async watcher's gate
    /// release before assuming the work ran inline; a regression fails after
    /// this bound rather than hanging.
    const GATE_WAIT: Duration = Duration::from_secs(2);

    pub(crate) async fn arm(key: &str) -> Armed {
        let serial = ARM_SERIAL.lock().await;
        let (entered_tx, entered_rx) = tokio::sync::mpsc::unbounded_channel();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel();
        let released = Arc::new(AtomicBool::new(false));
        let previous = SLOT.lock().unwrap_or_else(PoisonError::into_inner).replace(Entry {
            key: key.to_owned(),
            entered: entered_tx,
            gate: gate_rx,
            released: Arc::clone(&released),
        });
        Armed {
            entered: entered_rx,
            gate: gate_tx,
            released_while_gated: released,
            _guard: SlotGuard { _serial: serial, previous },
        }
    }

    pub(crate) fn fire(key: &str) {
        let entry = {
            let mut slot = SLOT.lock().unwrap_or_else(PoisonError::into_inner);
            match slot.as_ref() {
                Some(entry) if entry.key == key => slot.take(),
                _ => None,
            }
        };
        let Some(entry) = entry else { return };
        let _ = entry.entered.send(());
        if entry.gate.recv_timeout(GATE_WAIT).is_ok() {
            entry.released.store(true, Ordering::SeqCst);
        }
    }
}
