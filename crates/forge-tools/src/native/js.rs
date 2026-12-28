//! The JavaScript-shaped helpers the native tool families share. Moved with
//! the tools so their output matches the reference byte for byte.

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

/// Node's `path.posix.join`: joins the segments with `/` and normalizes the
/// result, so an absolute segment stays under the base, `..` pops a normal
/// segment (or stays leading when none is left to pop), `.` segments drop and
/// an empty result is `.` (the port precedent is `sandbox::js_normalize`).
pub(crate) fn js_join(base: &str, leaf: &str) -> String {
    let joined = match (base.is_empty(), leaf.is_empty()) {
        (true, true) => return ".".to_owned(),
        (true, false) => leaf.to_owned(),
        (false, true) => base.to_owned(),
        (false, false) => format!("{base}/{leaf}"),
    };
    js_normalize(&joined)
}

fn js_normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let mut parts: Vec<Component<'_>> = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    parts.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => parts.push(Component::ParentDir),
            },
            other => parts.push(other),
        }
    }
    let mut out: PathBuf = parts.iter().collect();
    if out.as_os_str().is_empty() {
        out = PathBuf::from(".");
    }
    out.to_string_lossy().into_owned()
}

/// JavaScript's `\s`: the ECMAScript whitespace and line-terminator set.
/// `String.prototype.trim` uses this set, not Rust's Unicode `White_Space`.
pub(crate) fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'
            | '\u{000a}'
            | '\u{000b}'
            | '\u{000c}'
            | '\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `String.prototype.trim` over [`is_js_space`].
pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// JavaScript's `String(number)`: a finite value formats through
/// [`js_float_string`] (ECMAScript `Number::toString`), and a non-finite
/// value names itself (`NaN`, `Infinity`, `-Infinity`).
pub(crate) fn number_text(value: f64) -> String {
    if value.is_finite() {
        js_float_string(value)
    } else if value.is_nan() {
        "NaN".to_owned()
    } else if value > 0.0 {
        "Infinity".to_owned()
    } else {
        "-Infinity".to_owned()
    }
}

/// ECMAScript `Number::toString`: decimal notation for
/// `1e-6 <= |x| < 1e21`, exponential otherwise with a signed exponent. A
/// non-finite value prints `null`, as `JSON.stringify` does.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "ECMAScript Number::toString places digits over the f64 mantissa and signed exponent"
)]
pub(crate) fn js_float_string(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let scientific = format!("{value:e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let Ok(exponent) = exponent.parse::<i32>() else {
        return scientific;
    };
    let negative = mantissa.starts_with('-');
    let digits: String =
        mantissa.trim_start_matches('-').replace('.', "").trim_end_matches('0').to_owned();
    let digits = if digits.is_empty() { "0".to_owned() } else { digits };
    let magnitude = value.abs();
    let body = if magnitude < 1e-6 || magnitude >= 1e21 {
        let mut out = String::new();
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exponent >= 0 {
            out.push('+');
        }
        out.push_str(&exponent.to_string());
        out
    } else {
        let point = 1 + exponent;
        if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point as usize >= digits.len() {
            format!("{}{}", digits, "0".repeat(point as usize - digits.len()))
        } else {
            format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
        }
    };
    if negative { format!("-{body}") } else { body }
}

/// Spreads a non-object input into the object shape zod sees: a string
/// spreads its UTF-16 code units keyed `"0"`, `"1"`, ..., an array its
/// elements keyed by index, and any other value no keys.
pub(crate) fn spread_input_fields(input: &Value) -> Map<String, Value> {
    match input {
        Value::String(text) => text
            .encode_utf16()
            .enumerate()
            .map(|(index, unit)| {
                let character = String::from_utf16(&[unit]).unwrap_or_default();
                (index.to_string(), Value::String(character))
            })
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, value)| (index.to_string(), value.clone()))
            .collect(),
        _ => Map::new(),
    }
}

/// `de_bool`: the reference's environment boolean. Only an explicit true
/// spelling counts, after a JavaScript trim and case fold.
pub fn js_boolean_string(value: &str) -> bool {
    matches!(js_trim(value).to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// `de_false`: the reference's explicit-false environment spelling, the
/// counterpart of [`js_boolean_string`].
pub fn js_false_string(value: &str) -> bool {
    matches!(js_trim(value).to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
}

/// `Uke` through `p0`: a numeric string (`"2"`, `" 2"`, `"-1.5"`, `"+2"`) as
/// its number. The reference's grammar is `^[-+]?\d+(\.\d+)?$` over the text
/// trimmed with JavaScript's whitespace set (BOM and NBSP trimmed, NEL not),
/// and only a finite number is returned, so a leading or trailing dot, an
/// exponent, an overflowing digit string or any other character stays a
/// string for the schema to refuse.
pub fn js_numeric_string(text: &str) -> Option<f64> {
    let trimmed = js_trim(text);
    let bytes = trimmed.as_bytes();
    let digits = match bytes.first() {
        Some(b'+' | b'-') => &bytes[1..],
        _ => bytes,
    };
    let (whole, fraction) = match digits.iter().position(|byte| *byte == b'.') {
        Some(at) => (&digits[..at], Some(&digits[at + 1..])),
        None => (digits, None),
    };
    let fraction_ok = match fraction {
        Some(fraction) => !fraction.is_empty() && fraction.iter().all(u8::is_ascii_digit),
        None => true,
    };
    if whole.is_empty() || !whole.iter().all(u8::is_ascii_digit) || !fraction_ok {
        return None;
    }
    trimmed.parse::<f64>().ok().filter(|number| number.is_finite())
}

/// A deep clone whose walk is iterative, so a value at a parser's depth bound
/// is copied without growing the caller's stack (moved from js_json's
/// `clone_deep`).
pub(crate) fn clone_deep(value: &serde_json::Value) -> serde_json::Value {
    enum Job<'a> {
        Value(&'a serde_json::Value),
        Array(usize),
        Object(Vec<&'a str>, usize),
    }
    let mut stack = vec![Job::Value(value)];
    let mut built: Vec<serde_json::Value> = Vec::new();
    while let Some(job) = stack.pop() {
        match job {
            Job::Value(serde_json::Value::Array(items)) => {
                stack.push(Job::Array(items.len()));
                stack.extend(items.iter().rev().map(Job::Value));
            }
            Job::Value(serde_json::Value::Object(map)) => {
                let keys: Vec<&str> = map.keys().map(String::as_str).collect();
                stack.push(Job::Object(keys, map.len()));
                stack.extend(map.values().rev().map(Job::Value));
            }
            Job::Value(other) => built.push(other.clone()),
            Job::Array(count) => {
                let start = built.len() - count;
                let items = built.split_off(start);
                built.push(serde_json::Value::Array(items));
            }
            Job::Object(keys, count) => {
                let start = built.len() - count;
                let values = built.split_off(start);
                let mut map = serde_json::Map::new();
                for (key, item) in keys.into_iter().zip(values) {
                    map.insert(key.to_owned(), item);
                }
                built.push(serde_json::Value::Object(map));
            }
        }
    }
    built.pop().unwrap_or(serde_json::Value::Null)
}
