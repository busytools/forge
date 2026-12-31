//! Pure helpers for the external MCP client: the JavaScript-shaped
//! coercions, base64, the Node error vocabulary, image headers and
//! dimensions, byte sizes, file URIs, URL locale ordering, control-error
//! truncation, deep-value safety, JSON helpers, the `${NAME}` environment
//! expansion and the permission name matcher.
//!
//! JSON text uses standard `serde_json` semantics (with `preserve_order` for
//! object key insertion order); serialization and deep release walk an
//! explicit stack, while parsing refuses text nested deeper than
//! [`JSON_MAX_DEPTH`]. That cap applies to JSON text this crate parses;
//! host-supplied values (engine-parsed tool-call arguments, `mcp_set_servers`
//! configs, staged requests) bypass the cap and are why [`DeepJson`],
//! [`clone_deep`] and [`drop_deep`] exist. The remaining JavaScript-shaped
//! helpers are coercion semantics (`Number(value)`, `String(value)`,
//! `String.prototype.trim`, truthiness, UTF-16 lengths) and the exact
//! ECMAScript `Number::toString` spelling in [`js_number_text`], not
//! formatting emulation.

mod scrub;

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

/// The reference's numeric-reader result: a scientific literal that is not an
/// integer is `NaN` there and must not fall through to the `parseInt` arm.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Numeric {
    /// A parsed number.
    Value(f64),
    /// The text did not read as a number.
    Invalid,
}

/// The reference's numeric reader: a scientific literal or a
/// thousands-separated integer reads exactly; anything else goes through
/// `parseInt`'s leading-integer rule. Coercion semantics, not formatting
/// emulation.
pub fn numeric_value(value: &str) -> Numeric {
    let trimmed = js_trim(value);
    // The exact forms are read only for a value of at most 32 units; a longer
    // one falls through to `parseInt`, as the reference does.
    if trimmed.chars().count() <= 32 {
        if is_scientific(trimmed) {
            let Ok(number) = trimmed.parse::<f64>() else {
                return Numeric::Invalid;
            };
            return if number.is_finite() && number.fract() == 0.0 {
                Numeric::Value(number)
            } else {
                Numeric::Invalid
            };
        }
        if let Some(number) = thousands_separated(trimmed) {
            return Numeric::Value(number);
        }
    }
    match leading_integer(trimmed) {
        Some(number) => Numeric::Value(number),
        None => Numeric::Invalid,
    }
}

/// The scientific-literal check of the numeric reader: a decimal literal
/// with an exponent.
fn is_scientific(value: &str) -> bool {
    let Some(index) = value.find(['e', 'E']) else {
        return false;
    };
    let (mantissa, exponent) = (&value[..index], &value[index + 1..]);
    if exponent.contains(['e', 'E']) {
        return false;
    }
    let mantissa = mantissa.strip_prefix(['+', '-']).unwrap_or(mantissa);
    let digits = |part: &str| part.chars().all(|character| character.is_ascii_digit());
    let valid_mantissa = match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            (!whole.is_empty() && digits(whole) && digits(fraction))
                || (whole.is_empty() && !fraction.is_empty() && digits(fraction))
        }
        None => !mantissa.is_empty() && digits(mantissa),
    };
    let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    valid_mantissa && !exponent.is_empty() && digits(exponent)
}

/// The thousands-separated check of the numeric reader: `+123_456` with one
/// repeated separator.
fn thousands_separated(value: &str) -> Option<f64> {
    let body = value.strip_prefix(['+', '-']).unwrap_or(value);
    let mut characters = body.chars();
    let mut whole = String::new();
    for _ in 0..3 {
        let Some(character) = characters.clone().next() else {
            break;
        };
        if !character.is_ascii_digit() {
            break;
        }
        whole.push(character);
        characters.next();
    }
    if whole.is_empty() {
        return None;
    }
    let separator = characters.next()?;
    if !matches!(separator, '_' | ',' | '\u{a0}' | '\u{202f}' | ' ') {
        return None;
    }
    let rest: String = characters.collect();
    let groups: Vec<&str> = rest.split(separator).collect();
    if groups.is_empty()
        || groups.iter().any(|group| group.len() != 3 || !group.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let digits: String = groups.concat();
    let number = format!("{whole}{digits}").parse::<f64>().ok()?;
    Some(if value.starts_with('-') { -number } else { number })
}

/// JavaScript `parseInt(value, 10)`: optional sign, then leading digits.
fn leading_integer(value: &str) -> Option<f64> {
    let (negative, digits) = match value.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let length = digits
        .char_indices()
        .take_while(|(_, character)| character.is_ascii_digit())
        .map(|(index, character)| index + character.len_utf8())
        .last()?;
    let number = digits[..length].parse::<f64>().ok()?;
    Some(if negative { -number } else { number })
}

/// A JSON value's truthiness: false for `null`, `false`, zero and the empty
/// string. Coercion semantics, not formatting emulation.
pub fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// ECMAScript's WhiteSpace + LineTerminator set: unlike Rust's `trim`, it
/// includes U+FEFF and excludes U+0085.
pub fn js_whitespace(character: char) -> bool {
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
}

/// `String.prototype.trim` over the ECMAScript whitespace set. Coercion
/// semantics, not formatting emulation.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(js_whitespace)
}

/// `String.prototype.trimStart` over the ECMAScript whitespace set.
pub fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(js_whitespace)
}

/// Standard base64 decoding, stopping at the first padding character.
#[allow(
    clippy::cast_possible_truncation,
    clippy::result_unit_err,
    reason = "a sextet fits 6 bits, the low eight bits of the buffer are the decoded byte, and the reference's decode signature returns the unit error"
)]
pub fn base64_decode(text: &str) -> Result<Vec<u8>, ()> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        if byte == b'=' {
            break;
        }
        let Some(value) = TABLE.iter().position(|entry| *entry == byte) else {
            return Err(());
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Ok(out)
}

/// Standard base64 with padding, as Node's `Buffer.toString("base64")`.
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = u32::from(chunk[0]);
        let b = u32::from(chunk.get(1).copied().unwrap_or(0));
        let c = u32::from(chunk.get(2).copied().unwrap_or(0));
        let packed = (a << 16) | (b << 8) | c;
        out.push(ALPHABET[((packed >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((packed >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((packed >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 { ALPHABET[(packed & 63) as usize] as char } else { '=' });
    }
    out
}

/// A filesystem error as Node reports it.
pub fn node_error(error: &std::io::Error, syscall: &str, path: &str) -> String {
    node_error_code(error).map_or_else(
        || error.to_string(),
        |(code, message)| format!("{code}: {message}, {syscall} '{path}'"),
    )
}

/// A filesystem error as Node reports it for a descriptor operation, which
/// names no path: `ENOSPC: no space left on device, write`.
pub fn node_error_no_path(error: &std::io::Error, syscall: &str) -> String {
    node_error_code(error).map_or_else(
        || error.to_string(),
        |(code, message)| format!("{code}: {message}, {syscall}"),
    )
}

/// The errno vocabulary Node reports.
fn node_error_code(error: &std::io::Error) -> Option<(&'static str, &'static str)> {
    match error.raw_os_error() {
        Some(libc::EPERM) => Some(("EPERM", "operation not permitted")),
        Some(libc::ENOENT) => Some(("ENOENT", "no such file or directory")),
        Some(libc::EACCES) => Some(("EACCES", "permission denied")),
        Some(libc::ENOTDIR) => Some(("ENOTDIR", "not a directory")),
        Some(libc::EISDIR) => Some(("EISDIR", "illegal operation on a directory")),
        Some(libc::ENAMETOOLONG) => Some(("ENAMETOOLONG", "name too long")),
        Some(libc::ELOOP) => Some(("ELOOP", "too many symbolic links encountered")),
        Some(libc::ENOSPC) => Some(("ENOSPC", "no space left on device")),
        Some(libc::EIO) => Some(("EIO", "i/o error")),
        Some(libc::EROFS) => Some(("EROFS", "read-only file system")),
        Some(libc::EFBIG) => Some(("EFBIG", "file too large")),
        Some(libc::EDQUOT) => Some(("EDQUOT", "disk quota exceeded")),
        Some(libc::EBUSY) => Some(("EBUSY", "resource busy or locked")),
        Some(libc::ENFILE) => Some(("ENFILE", "file table overflow")),
        Some(libc::EMFILE) => Some(("EMFILE", "too many open files")),
        _ => None,
    }
}

/// The image media type the content's magic names, if any.
pub fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 4 {
        return None;
    }
    if bytes[0] == 0x89 && bytes[1] == b'P' && bytes[2] == b'N' && bytes[3] == b'G' {
        return Some("image/png");
    }
    if bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6
        && bytes[0] == b'G'
        && bytes[1] == b'I'
        && bytes[2] == b'F'
        && bytes[3] == b'8'
        && (bytes[4] == b'7' || bytes[4] == b'9')
        && bytes[5] == b'a'
    {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// An image's pixel dimensions from its header.
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 {
        return None;
    }
    if bytes.starts_with(b"\x89PNG") && bytes.len() >= 24 {
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((width, height));
    }
    if bytes.starts_with(b"GIF") {
        let width = u32::from(u16::from_le_bytes(bytes[6..8].try_into().ok()?));
        let height = u32::from(u16::from_le_bytes(bytes[8..10].try_into().ok()?));
        return Some((width, height));
    }
    if let Some(offset) = jpeg_sof_offset(bytes) {
        let height =
            u32::from(u16::from_be_bytes(bytes.get(offset + 5..offset + 7)?.try_into().ok()?));
        let width =
            u32::from(u16::from_be_bytes(bytes.get(offset + 7..offset + 9)?.try_into().ok()?));
        return Some((width, height));
    }
    if bytes.starts_with(b"RIFF") && bytes.len() >= 30 && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8 " => {
                let width = u32::from(u16::from_le_bytes(bytes[26..28].try_into().ok()?)) & 16383;
                let height = u32::from(u16::from_le_bytes(bytes[28..30].try_into().ok()?)) & 16383;
                return Some((width, height));
            }
            b"VP8L" => {
                let bits = u32::from_le_bytes(bytes[21..25].try_into().ok()?);
                let width = (bits & 16383) + 1;
                let height = ((bits >> 14) & 16383) + 1;
                return Some((width, height));
            }
            b"VP8X" => {
                let width = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
                let height = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
                return Some((width, height));
            }
            _ => {}
        }
    }
    None
}

/// The offset of the JPEG SOF marker whose height and width follow it.
fn jpeg_sof_offset(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut at = 2;
    while at + 9 < bytes.len() {
        if bytes[at] != 0xff {
            at += 1;
            continue;
        }
        let marker = bytes[at + 1];
        if marker == 0xff {
            at += 1;
            continue;
        }
        if (192..=207).contains(&marker) && marker != 196 && marker != 200 && marker != 204 {
            return Some(at);
        }
        if (208..=217).contains(&marker) || marker == 1 {
            at += 2;
            continue;
        }
        let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if length < 2 {
            return None;
        }
        at += 2 + length;
    }
    None
}

/// A byte count in the reference's units. The one-decimal step is the
/// JavaScript `toFixed(1)` rule (ties pick the larger digit), not Rust's
/// banker's rounding: 1280 bytes is 1.3KB, where `{:.1}` alone would say 1.2.
#[allow(
    clippy::cast_precision_loss,
    reason = "the byte count renders as a JavaScript f64 for its toFixed(1) sizing"
)]
pub fn byte_size(bytes: u64) -> String {
    let kilobytes = bytes as f64 / 1024.0;
    let trimmed = |value: f64| {
        // f64::round is half away from zero, which for these positives is
        // toFixed's larger-n tie rule. Parse back through the fixed format so
        // the text is exactly one decimal (or none after the strip).
        let tied = (value * 10.0).round() / 10.0;
        let text = format!("{tied:.1}");
        text.strip_suffix(".0").unwrap_or(text.as_str()).to_owned()
    };
    if kilobytes < 1.0 {
        return format!("{bytes} bytes");
    }
    if kilobytes < 1024.0 {
        return format!("{}KB", trimmed(kilobytes));
    }
    let megabytes = kilobytes / 1024.0;
    if megabytes < 1024.0 {
        return format!("{}MB", trimmed(megabytes));
    }
    format!("{}GB", trimmed(megabytes / 1024.0))
}

/// The reference's persisted-name suffix: `Math.random().toString(36).slice(2,8)`,
/// six lowercase base-36 characters of a uniform random fraction.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the reference's Math.random fraction arithmetic is IEEE-754 f64 over a 53-bit seed"
)]
pub fn persisted_suffix() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let seed = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]) >> 11;
    let mut fraction = seed as f64 / (1u64 << 53) as f64;
    let mut suffix = String::new();
    for _ in 0..6 {
        fraction *= 36.0;
        let digit = fraction.floor() as usize;
        suffix.push(ALPHABET[digit.min(35)] as char);
        fraction -= digit as f64;
    }
    suffix
}

/// The persisted file's extension by content type.
pub fn persisted_extension(content_type: &str) -> &'static str {
    let value = content_type.split(';').next().unwrap_or_default().trim().to_lowercase();
    match value.as_str() {
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/csv" => "csv",
        "text/plain" => "txt",
        "text/html" => "html",
        "text/markdown" => "md",
        "application/zip" => "zip",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "audio/ogg" => "ogg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => "bin",
    }
}

/// `pathToFileURL(resolve(path)).href` for the ordinary case: percent-encode
/// everything outside the URI path-safe set. A `%` in the path is encoded,
/// and spaces become `%20`; Node additionally leaves `!$&'()*+,;=:@` alone.
/// The caller passes an absolute path.
pub fn file_uri(path: &Path) -> String {
    encode_file_uri(&path.to_string_lossy())
}

fn encode_file_uri(path: &str) -> String {
    let mut encoded = String::from("file://");
    for byte in path.bytes() {
        let safe = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'/'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            );
        if safe {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// The documented ASCII approximation of ICU's default collation
/// (`localeCompare`) the reference uses for agent-name ordering: order by
/// Unicode-lowercased code points, lowercase before uppercase at the first
/// case difference, then code-point order.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    match a.to_lowercase().cmp(&b.to_lowercase()) {
        Ordering::Equal => {}
        order => return order,
    }
    for (a_char, b_char) in a.chars().zip(b.chars()) {
        if a_char != b_char {
            let a_upper = a_char.is_uppercase();
            let b_upper = b_char.is_uppercase();
            if a_upper != b_upper {
                return a_upper.cmp(&b_upper);
            }
            return a_char.cmp(&b_char);
        }
    }
    a.cmp(b)
}

/// A compiled constant regex pattern. A literal that fails to compile leaves
/// the pattern unset, so matching degrades to no match; the constant patterns
/// here are exercised by tests.
pub struct StaticPattern(Option<regex::Regex>);

impl StaticPattern {
    fn new(pattern: &str) -> Self {
        let compiled = regex::Regex::new(pattern);
        debug_assert!(compiled.is_ok(), "bad pattern literal: {pattern}");
        Self(compiled.ok())
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.0.as_ref().is_some_and(|pattern| pattern.is_match(text))
    }

    pub fn replace_all<'h>(
        &self,
        haystack: &'h str,
        replacement: &str,
    ) -> std::borrow::Cow<'h, str> {
        match &self.0 {
            Some(pattern) => pattern.replace_all(haystack, replacement),
            None => std::borrow::Cow::Borrowed(haystack),
        }
    }
}

/// The reference's invisible-glyph class: control, format, line and
/// paragraph separators, default-ignorable code points, U+2800, and every
/// space except U+0020.
pub fn invisible_glyph_pattern() -> &'static StaticPattern {
    static PATTERN: OnceLock<StaticPattern> = OnceLock::new();
    PATTERN.get_or_init(|| {
        StaticPattern::new(
            r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}\u{2800}]|[\p{Zs}&&[^\x20]]",
        )
    })
}

/// The reference truncates a control-channel tool error with
/// `slice(0, 2000).replace(/[\uD800-\uDBFF]$/, "")`: 2000 UTF-16 code units,
/// with a trailing lone high surrogate dropped. A Rust string cannot hold a
/// lone surrogate, so the same cut stops before a character that would cross
/// the 2000-unit boundary and drops that astral character whole.
pub fn truncate_control_error(message: &str) -> String {
    let mut units = 0usize;
    let mut cut = String::new();
    for character in message.chars() {
        let width = character.len_utf16();
        if units + width > 2000 {
            break;
        }
        units += width;
        cut.push(character);
    }
    cut
}

/// JavaScript `Number(text)` for a StringNumericLiteral: plain whitespace and
/// `\u{feff}` trimmed, empty is 0, only the exact spellings `Infinity`,
/// `+Infinity` and `-Infinity` are infinite, radix literals accumulate the
/// approximate double (overflowing to infinity), and the decimal grammar is
/// the exact one (so `"inf"`, `"infinity"`, `"NaN"` and `"1_000"` are NaN).
fn js_to_number(text: &str) -> f64 {
    let trimmed =
        text.trim_matches(|character: char| character.is_whitespace() || character == '\u{feff}');
    if trimmed.is_empty() {
        return 0.0;
    }
    match trimmed {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0b", 2), ("0B", 2), ("0o", 8), ("0O", 8)] {
        if let Some(digits) = trimmed.strip_prefix(prefix) {
            return radix_to_f64(digits, radix);
        }
    }
    if !is_js_decimal_literal(trimmed) {
        return f64::NAN;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

fn radix_to_f64(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let mut value = 0.0_f64;
    for character in digits.chars() {
        let Some(digit) = character.to_digit(radix) else {
            return f64::NAN;
        };
        value = value * f64::from(radix) + f64::from(digit);
        if value.is_infinite() {
            return f64::INFINITY;
        }
    }
    value
}

fn is_js_decimal_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        at += 1;
    }
    let integer_start = at;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        at += 1;
    }
    let integer_digits = at - integer_start;
    let mut fraction_digits = 0;
    if at < bytes.len() && bytes[at] == b'.' {
        at += 1;
        let fraction_start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        fraction_digits = at - fraction_start;
    }
    if integer_digits == 0 && fraction_digits == 0 {
        return false;
    }
    if at < bytes.len() && matches!(bytes[at], b'e' | b'E') {
        at += 1;
        if at < bytes.len() && matches!(bytes[at], b'+' | b'-') {
            at += 1;
        }
        let exponent_start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        if at == exponent_start {
            return false;
        }
    }
    at == bytes.len()
}

/// One job on the iterative JS `String(value)` walk.
enum JsTextJob<'a> {
    /// `String(value)` for a whole value.
    Value(&'a Value),
    /// An `Array.prototype.join` element: `null` contributes the empty string
    /// and every other value goes through `String(element)`.
    Element(&'a Value),
    /// A literal separator copied into the output.
    Text(&'static str),
}

/// Pushes the `Array.prototype.join` jobs for `items` onto `stack` in reverse
/// order, so popping visits them in order.
fn push_js_array_join_jobs<'a>(stack: &mut Vec<JsTextJob<'a>>, items: &'a [Value]) {
    for (index, item) in items.iter().enumerate().rev() {
        stack.push(JsTextJob::Element(item));
        if index > 0 {
            stack.push(JsTextJob::Text(","));
        }
    }
}

/// Runs the JS `String(value)` walk on an explicit stack: a deeply nested
/// array cannot overflow the caller's stack.
fn run_js_text_jobs(mut stack: Vec<JsTextJob<'_>>) -> String {
    let mut output = String::new();
    while let Some(job) = stack.pop() {
        match job {
            JsTextJob::Text(text) => output.push_str(text),
            JsTextJob::Element(Value::Null) => {}
            JsTextJob::Element(other) | JsTextJob::Value(other) => match other {
                Value::Array(items) => push_js_array_join_jobs(&mut stack, items),
                Value::String(text) => output.push_str(text),
                Value::Number(number) => {
                    output.push_str(&number.as_f64().unwrap_or(0.0).to_string());
                }
                Value::Bool(flag) => {
                    output.push_str(if *flag { "true" } else { "false" });
                }
                Value::Null => output.push_str("null"),
                Value::Object(_) => output.push_str("[object Object]"),
            },
        }
    }
    output
}

/// `String(value)` for an array element joining: numbers use native number
/// text, null elements join empty, objects stringify as `[object Object]`,
/// and nested arrays join recursively (walked on an explicit stack).
/// Coercion semantics, not formatting emulation.
pub fn js_value_text(value: &Value) -> String {
    run_js_text_jobs(vec![JsTextJob::Value(value)])
}

fn js_array_join(items: &[Value]) -> String {
    let mut stack = Vec::with_capacity(items.len().saturating_mul(2));
    push_js_array_join_jobs(&mut stack, items);
    run_js_text_jobs(stack)
}

/// JavaScript `Number(value)`: the ToNumber coercion pricing multiplies by.
/// Booleans are 1/0, null is 0, arrays go through their joined string, and
/// plain objects are NaN. Coercion semantics, not formatting emulation.
pub fn js_to_number_value(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        Value::String(text) => js_to_number(text),
        Value::Bool(flag) => {
            if *flag {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Array(items) => js_to_number(&js_array_join(items)),
        Value::Object(_) => f64::NAN,
    }
}

/// A JSON number for a finite `f64`: the integer form for an exact integer
/// that fits `i64`/`u64`, the float form otherwise. A non-finite value
/// cannot be represented in JSON and becomes zero. Coercion semantics, not
/// formatting emulation.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "the value is checked to be an exact integer inside the target range before the cast; the range bounds themselves lose precision as f64"
)]
pub fn js_number(value: f64) -> serde_json::Number {
    if value.is_finite() && value.fract() == 0.0 {
        if value >= i64::MIN as f64 && value < i64::MAX as f64 {
            return serde_json::Number::from(value as i64);
        }
        if value >= 0.0 && value < u64::MAX as f64 {
            return serde_json::Number::from(value as u64);
        }
    }
    serde_json::Number::from_f64(value).unwrap_or_else(|| serde_json::Number::from(0))
}

/// ECMAScript `Number::toString`: the `ToString` of a Number. The shortest
/// round-trip digits come from serde_json's float formatting, so exact
/// decimal midpoint ties follow ECMAScript's round-half-to-even; the decimal
/// and exponential layout is ECMA-262 `Number::toString`, decimal in
/// [1e-6, 1e21) and exponential outside it, so `1e-6` spells `0.000001` and
/// `1e21` spells `1e+21`.
pub fn js_number_text(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity".to_owned() } else { "-Infinity".to_owned() };
    }
    let text = serde_json::Number::from_f64(value.abs())
        .map(|number| number.to_string())
        .unwrap_or_default();
    let (digits, n) = if let Some((mantissa, exponent)) = text.split_once('e') {
        let digits: String = mantissa.chars().filter(|character| *character != '.').collect();
        let exponent: i32 = exponent.parse().unwrap_or(0);
        (digits, exponent + 1)
    } else {
        let digits: String = text.chars().filter(|character| *character != '.').collect();
        let point = text.find('.').unwrap_or(text.len());
        (digits, i32::try_from(point).unwrap_or(i32::MAX))
    };
    let leading = digits.bytes().take_while(|byte| *byte == b'0').count();
    let digits = digits.trim_start_matches('0').trim_end_matches('0');
    // value = s x 10^(n-k), with the decimal point sitting before digit n.
    let n = n - i32::try_from(leading).unwrap_or(0);
    // An f64's shortest round-trip mantissa carries at most 17 digits.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "an f64's shortest round-trip mantissa carries at most 17 digits"
    )]
    let k = digits.len() as i32;
    let mut out = String::new();
    if value.is_sign_negative() {
        out.push('-');
    }
    if k <= n && n <= 21 {
        out.push_str(digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 && n < k {
        let split = usize::try_from(n).unwrap_or(digits.len());
        out.push_str(&digits[..split]);
        out.push('.');
        out.push_str(&digits[split..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let power = n - 1;
        out.push_str(if power >= 0 { "e+" } else { "e-" });
        let _ = write!(out, "{}", power.unsigned_abs());
    }
    out
}

/// A text's length in UTF-16 code units, the unit the reference's size caps
/// use. Coercion semantics, not formatting emulation.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// A value's nesting depth, counted iteratively.
pub fn value_depth(value: &Value) -> usize {
    let mut deepest = 0_usize;
    let mut stack: Vec<(&Value, usize)> = vec![(value, 1)];
    while let Some((value, depth)) = stack.pop() {
        deepest = deepest.max(depth);
        match value {
            Value::Array(items) => stack.extend(items.iter().map(|item| (item, depth + 1))),
            Value::Object(map) => stack.extend(map.values().map(|item| (item, depth + 1))),
            _ => {}
        }
    }
    deepest
}

/// A deep clone of a JSON object map whose values are copied one at a time
/// through [`clone_deep`], so a map holding a deeply nested value is copied
/// without growing the caller's stack.
pub fn clone_deep_map(map: &serde_json::Map<String, Value>) -> serde_json::Map<String, Value> {
    map.iter().map(|(key, value)| (key.clone(), clone_deep(value))).collect()
}

/// A deep clone whose walk is iterative, so a deeply nested value is copied
/// without growing the caller's stack.
pub fn clone_deep(value: &Value) -> Value {
    enum Job<'a> {
        Value(&'a Value),
        Array(usize),
        Object(Vec<&'a str>, usize),
    }
    let mut stack = vec![Job::Value(value)];
    let mut built: Vec<Value> = Vec::new();
    while let Some(job) = stack.pop() {
        match job {
            Job::Value(Value::Array(items)) => {
                stack.push(Job::Array(items.len()));
                stack.extend(items.iter().rev().map(Job::Value));
            }
            Job::Value(Value::Object(map)) => {
                let keys: Vec<&str> = map.keys().map(String::as_str).collect();
                stack.push(Job::Object(keys, map.len()));
                stack.extend(map.values().rev().map(Job::Value));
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
                let mut map = serde_json::Map::new();
                for (key, item) in keys.into_iter().zip(values) {
                    map.insert(key.to_owned(), item);
                }
                built.push(Value::Object(map));
            }
        }
    }
    built.pop().unwrap_or(Value::Null)
}

/// Releases a value without serde's recursive `Drop`: a deeply nested value
/// dropped on an ordinary thread overflows its stack.
pub fn drop_deep(value: Value) {
    let mut stack = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            Value::Array(mut items) => stack.append(&mut items),
            Value::Object(mut map) => stack.extend(std::mem::take(&mut map).into_values()),
            _ => {}
        }
    }
}

/// A JSON value whose copy, release and debug rendering walk an explicit
/// stack: a deeply nested stored config (a `mcp_set_servers` entry can carry
/// an unknown key tens of thousands of levels deep) would otherwise recurse
/// through serde's derived `Clone`/`Drop` or `Value`'s `Debug` on a 2 MiB
/// tokio worker thread's stack.
/// `Deref` exposes the value for reads; [`DeepJson::into_value`] hands
/// ownership back to a caller that will release it with [`drop_deep`].
pub struct DeepJson(Value);

impl DeepJson {
    /// Wraps an owned value; its release is iterative from here on.
    pub fn new(value: Value) -> Self {
        Self(value)
    }

    /// The wrapped value.
    pub fn value(&self) -> &Value {
        &self.0
    }

    /// Hands the value out; the wrapper no longer releases it.
    pub fn into_value(mut self) -> Value {
        std::mem::replace(&mut self.0, Value::Null)
    }
}

impl Clone for DeepJson {
    fn clone(&self) -> Self {
        Self(clone_deep(&self.0))
    }
}

impl std::ops::Deref for DeepJson {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.0
    }
}

impl Drop for DeepJson {
    fn drop(&mut self) {
        drop_deep(std::mem::replace(&mut self.0, Value::Null));
    }
}

impl std::fmt::Debug for DeepJson {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Iterative image of serde_json's `Value` Debug (std's `debug_list`
        // and `debug_map`): a container at depth d is formatted under d
        // `PadAdapter` layers, so each line it opens is indented four spaces
        // per enclosing container. Leaves are single-line, so only the
        // indentation of their first token matters.
        enum Frame<'a> {
            Array { items: std::slice::Iter<'a, Value>, first: bool },
            Object { entries: serde_json::map::Iter<'a>, first: bool },
        }

        enum Advance<'a> {
            Next(&'a Value),
            Close(&'static str),
        }

        struct Writer<'a, 'b> {
            formatter: &'a mut std::fmt::Formatter<'b>,
            pretty: bool,
            line_start: bool,
        }

        impl Writer<'_, '_> {
            fn write_spaces(&mut self, count: usize) -> std::fmt::Result {
                const SPACES: &str = concat!(
                    "        ", "        ", "        ", "        ", "        ", "        ",
                    "        ", "        ",
                );
                let mut remaining = count;
                while remaining > 0 {
                    let take = remaining.min(SPACES.len());
                    let Some(chunk) = SPACES.get(..take) else {
                        return Err(std::fmt::Error);
                    };
                    self.formatter.write_str(chunk)?;
                    remaining -= take;
                }
                Ok(())
            }

            fn begin_formatted(&mut self, depth: usize) -> std::fmt::Result {
                if self.pretty && self.line_start {
                    self.write_spaces(4 * depth)?;
                }
                Ok(())
            }

            fn write_token(&mut self, depth: usize, token: &str) -> std::fmt::Result {
                self.begin_formatted(depth)?;
                self.formatter.write_str(token)?;
                self.line_start = token.ends_with('\n');
                Ok(())
            }
        }

        let pretty = formatter.alternate();
        let mut writer = Writer { formatter, pretty, line_start: false };
        let mut frames: Vec<Frame<'_>> = Vec::new();
        let mut pending: Option<&Value> = Some(&self.0);
        let mut completed = false;

        loop {
            if let Some(value) = pending.take() {
                let depth = frames.len();
                match value {
                    Value::Null => {
                        writer.begin_formatted(depth)?;
                        writer.formatter.write_str("Null")?;
                        writer.line_start = false;
                        completed = true;
                    }
                    Value::Bool(boolean) => {
                        writer.begin_formatted(depth)?;
                        write!(writer.formatter, "Bool({boolean})")?;
                        writer.line_start = false;
                        completed = true;
                    }
                    Value::Number(number) => {
                        writer.begin_formatted(depth)?;
                        std::fmt::Debug::fmt(number, writer.formatter)?;
                        writer.line_start = false;
                        completed = true;
                    }
                    Value::String(string) => {
                        writer.begin_formatted(depth)?;
                        write!(writer.formatter, "String({string:?})")?;
                        writer.line_start = false;
                        completed = true;
                    }
                    Value::Array(items) => {
                        writer.write_token(depth, "Array ")?;
                        writer.write_token(depth, "[")?;
                        if items.is_empty() {
                            writer.write_token(depth, "]")?;
                            completed = true;
                        } else {
                            frames.push(Frame::Array { items: items.iter(), first: true });
                            completed = false;
                        }
                    }
                    Value::Object(map) => {
                        writer.write_token(depth, "Object ")?;
                        writer.write_token(depth, "{")?;
                        if map.is_empty() {
                            writer.write_token(depth, "}")?;
                            completed = true;
                        } else {
                            frames.push(Frame::Object { entries: map.iter(), first: true });
                            completed = false;
                        }
                    }
                }
                continue;
            }

            if completed {
                if frames.is_empty() {
                    return Ok(());
                }
                if writer.pretty {
                    writer.write_token(frames.len(), ",\n")?;
                }
                completed = false;
            }

            let entry_depth = frames.len();
            let Some(frame) = frames.last_mut() else {
                return Ok(());
            };
            let frame_depth = entry_depth - 1;
            let advance = match frame {
                Frame::Array { items, first } => match items.next() {
                    Some(item) => {
                        if writer.pretty {
                            if *first {
                                writer.write_token(frame_depth, "\n")?;
                            }
                        } else if !*first {
                            writer.write_token(frame_depth, ", ")?;
                        }
                        *first = false;
                        Advance::Next(item)
                    }
                    None => Advance::Close("]"),
                },
                Frame::Object { entries, first } => match entries.next() {
                    Some((key, value)) => {
                        if writer.pretty {
                            if *first {
                                writer.write_token(frame_depth, "\n")?;
                            }
                        } else if !*first {
                            writer.write_token(frame_depth, ", ")?;
                        }
                        *first = false;
                        writer.begin_formatted(entry_depth)?;
                        write!(writer.formatter, "{key:?}")?;
                        writer.line_start = false;
                        writer.write_token(entry_depth, ": ")?;
                        Advance::Next(value)
                    }
                    None => Advance::Close("}"),
                },
            };
            match advance {
                Advance::Next(value) => pending = Some(value),
                Advance::Close(close) => {
                    writer.write_token(frame_depth, close)?;
                    frames.pop();
                    completed = true;
                }
            }
        }
    }
}

/// The deepest container nesting any parsed JSON document or frame may
/// reach. Measured on a 2 MiB thread: a debug build aborts inside
/// serde_json's recursive `Value::clone` at about 1,900 levels and its
/// recursive `Drop` at about 8,000-10,000; a release build aborts at about
/// 7,900 for clone and 27,000-35,000 for drop. 512 leaves about 3.7x headroom
/// below the tightest measured abort, so a parsed value at or below the cap
/// is safe to clone and drop as a plain `serde_json::Value` at every
/// consumer. Text nested deeper is refused with [`ParseFailure::TooDeep`].
pub const JSON_MAX_DEPTH: usize = 512;

/// The inline parse threshold: serde_json's default recursion limit accepts
/// 127 nested containers. Depth at or below this parses on the caller's
/// stack; depth 128 through [`JSON_MAX_DEPTH`] parses on the shared worker;
/// anything deeper is refused as [`ParseFailure::TooDeep`]. Pinning the
/// threshold to 127 keeps the boundary monotonic, since serde_json refuses
/// depth 128 inline.
pub(crate) const INLINE_PARSE_MAX_DEPTH: usize = 127;

/// The deep-parse worker's stack: serde_json's recursive `Deserialize` walk
/// costs about 2.5 KiB per nesting level in a debug build (measured: 512
/// levels need about 1.3 MiB), so 16 MiB leaves about 12x headroom. Pages
/// commit only as the parse touches them.
const DEEP_PARSE_STACK_SIZE: usize = 16 * 1024 * 1024;

/// The bounded queue between callers and the deep-parse worker. The
/// `parse_json*` functions block the calling thread until the worker replies;
/// this bound caps the queued jobs (not the number of callers), and
/// [`DEEP_PARSE_MAX_QUEUED_BYTES`] caps the queued text they hold. A caller
/// whose job cannot be queued answers [`ParseFailure::Unavailable`] at once.
const DEEP_PARSE_QUEUE: usize = 16;

/// The most queued deep-parse text bytes allowed across the shared worker; a
/// job that would push the queued bytes past this bound is refused as
/// [`ParseFailure::Unavailable`]. The worker decrements a job's bytes once it
/// finishes parsing it.
const DEEP_PARSE_MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;

/// The queued text bytes currently held by the deep-parse worker's queue.
static DEEP_PARSE_QUEUED_BYTES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// One deep parse job for the shared worker: the owned text, its byte count
/// for the queue bound, and the reply channel the worker sends its result on.
struct ParseJob {
    text: String,
    bytes: usize,
    reply: std::sync::mpsc::Sender<Option<Value>>,
}

/// The one lazily started deep-parse worker. A `None` inside means the thread
/// could not start, cached so every later deep parse is refused rather than
/// respawning per frame.
static PARSE_WORKER: OnceLock<Option<std::sync::mpsc::SyncSender<ParseJob>>> = OnceLock::new();

#[cfg(test)]
static PARSE_WORKER_STARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The deep-parse worker sender, starting the worker on first use; `None` when
/// the worker failed to start.
fn parse_worker() -> Option<&'static std::sync::mpsc::SyncSender<ParseJob>> {
    PARSE_WORKER.get_or_init(start_parse_worker).as_ref()
}

/// Starts the named deep-parse worker: one thread for the process, receiving
/// jobs from a bounded queue and parsing each with serde_json's recursion
/// limit disabled, never spawning per frame. A spawn failure returns `None`
/// and is cached by [`PARSE_WORKER`].
fn start_parse_worker() -> Option<std::sync::mpsc::SyncSender<ParseJob>> {
    let (sender, receiver) = std::sync::mpsc::sync_channel::<ParseJob>(DEEP_PARSE_QUEUE);
    let started = std::thread::Builder::new()
        .name("mcp-json-parse".to_owned())
        .stack_size(DEEP_PARSE_STACK_SIZE)
        .spawn(move || {
            #[cfg(test)]
            PARSE_WORKER_STARTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            while let Ok(job) = receiver.recv() {
                let parsed = parse_unbounded(&job.text);
                DEEP_PARSE_QUEUED_BYTES.fetch_sub(job.bytes, std::sync::atomic::Ordering::SeqCst);
                let _ = job.reply.send(parsed);
            }
        })
        .ok()?;
    drop(started);
    Some(sender)
}

/// Counts container nesting outside strings, stopping as soon as the text
/// exceeds `limit`; `None` when the text nests deeper than `limit`.
fn nesting_depth(text: &str, limit: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut deepest = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for character in text.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' | '[' => {
                depth += 1;
                if depth > limit {
                    return None;
                }
                deepest = deepest.max(depth);
            }
            '}' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Some(deepest)
}

/// One strict JSON parse with serde_json's recursion limit disabled.
fn parse_unbounded(text: &str) -> Option<Value> {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let mut stream = deserializer.into_iter::<Value>();
    let value = stream.next()?.ok()?;
    match stream.next() {
        None => Some(value),
        Some(_) => None,
    }
}

/// The scoped stack the syntax-error shaper parses on: serde_json's recursive
/// `Deserialize` walk costs about 2.5 KiB per nesting level in a debug build,
/// so 16 MiB keeps a depth-512 malformed body's walk well below an ordinary
/// thread's stack.
const INVALID_JSON_STACK_SIZE: usize = 16 * 1024 * 1024;

/// The serde syntax error for `text`, parsed with serde_json's recursion
/// limit disabled on a bounded scoped thread so a body nested 128 through
/// [`JSON_MAX_DEPTH`] levels answers its real syntax error instead of serde's
/// recursion-limit sentence. `None` when `text` is one complete JSON value or
/// the scratch thread cannot run.
pub(crate) fn invalid_json_error(text: &str) -> Option<serde_json::Error> {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("mcp-json-syntax".to_owned())
            .stack_size(INVALID_JSON_STACK_SIZE)
            .spawn_scoped(scope, || syntax_error(text))
            .ok()?;
        handle.join().ok().flatten()
    })
}

/// One parse of `text` shaped as its syntax error, ignoring the parsed value;
/// `None` when `text` is one complete JSON value. A shallow text keeps
/// `serde_json::from_str`'s exact error (trailing characters included); text
/// nested past [`INLINE_PARSE_MAX_DEPTH`] parses with the recursion limit
/// disabled so it reports its real syntax error.
fn syntax_error(text: &str) -> Option<serde_json::Error> {
    if nesting_depth(text, INLINE_PARSE_MAX_DEPTH).is_some() {
        return serde_json::from_str::<Value>(text).err();
    }
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    match <Value as serde::Deserialize>::deserialize(&mut deserializer) {
        Err(error) => Some(error),
        Ok(value) => {
            drop_deep(value);
            deserializer.end().err()
        }
    }
}

/// Reserves `bytes` of the deep-parse queue's byte budget: false when the
/// bound would be exceeded.
fn reserve_deep_parse_bytes(bytes: usize) -> bool {
    let mut current = DEEP_PARSE_QUEUED_BYTES.load(std::sync::atomic::Ordering::SeqCst);
    loop {
        let Some(next) = current.checked_add(bytes) else {
            return false;
        };
        if next > DEEP_PARSE_MAX_QUEUED_BYTES {
            return false;
        }
        match DEEP_PARSE_QUEUED_BYTES.compare_exchange(
            current,
            next,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        ) {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
}

/// Runs the recursive walk on the shared deep-parse worker, blocking the
/// calling thread until the reply arrives. `Ok(Some(value))` is the parsed
/// value, `Ok(None)` is text that is not one complete JSON value, and `Err(())`
/// means the worker could not take the job: it failed to start, is gone, or
/// its queue or queued-byte bound refused the job.
fn parse_unbounded_deep(text: &str) -> Result<Option<Value>, ()> {
    let worker = parse_worker().ok_or(())?;
    let bytes = text.len();
    if !reserve_deep_parse_bytes(bytes) {
        return Err(());
    }
    let (reply, response) = std::sync::mpsc::channel();
    let job = ParseJob { text: text.to_owned(), bytes, reply };
    if worker.try_send(job).is_err() {
        DEEP_PARSE_QUEUED_BYTES.fetch_sub(bytes, std::sync::atomic::Ordering::SeqCst);
        return Err(());
    }
    response.recv().map_err(|_| ())
}

/// Why a strict JSON parse refused its text: malformed JSON, nesting past
/// [`JSON_MAX_DEPTH`], or an unavailable shared deep-parse worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseFailure {
    /// The text is not one complete JSON value.
    Invalid,
    /// The text nests deeper than [`JSON_MAX_DEPTH`] containers.
    TooDeep,
    /// The shared deep-parse worker could not take the job: it failed to
    /// start, is gone, or its queue or queued-byte bound refused the job.
    Unavailable,
}

/// Crate diagnostics, not reference sentences. [`ParseFailure::TooDeep`]'s
/// Display string is a standalone diagnostic distinct from the response
/// refusal sentence in `transport::stream::json_depth_refusal_sentence`;
/// [`ParseFailure::Unavailable`]'s string is what `json_parse_sentence` places
/// after its `JSON Parse error:` prefix.
impl std::fmt::Display for ParseFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid => formatter.write_str("invalid JSON"),
            Self::TooDeep => {
                write!(formatter, "JSON nested deeper than {JSON_MAX_DEPTH} levels")
            }
            Self::Unavailable => formatter.write_str("JSON parser unavailable"),
        }
    }
}

impl std::error::Error for ParseFailure {}

fn parse_with_cap(text: &str, cap: usize) -> Result<Value, ParseFailure> {
    let depth = nesting_depth(text, cap).ok_or(ParseFailure::TooDeep)?;
    if depth <= INLINE_PARSE_MAX_DEPTH {
        return serde_json::from_str(text).map_err(|_| ParseFailure::Invalid);
    }
    match parse_unbounded_deep(text) {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Err(ParseFailure::Invalid),
        Err(()) => Err(ParseFailure::Unavailable),
    }
}

/// Parses JSON after stripping one leading UTF-8 BOM; no JS number folding.
/// Text nested past [`JSON_MAX_DEPTH`] is refused with
/// [`ParseFailure::TooDeep`], malformed text with [`ParseFailure::Invalid`],
/// and a document between depth 128 and the cap parses on the shared
/// deep-parse worker, answering [`ParseFailure::Unavailable`] when that worker
/// cannot take the job.
pub fn parse_json_checked(text: &str) -> Result<Value, ParseFailure> {
    parse_with_cap(text.strip_prefix('\u{feff}').unwrap_or(text), JSON_MAX_DEPTH)
}

/// [`parse_json_checked`] for callers that do not log the refusal reason.
pub fn parse_json(text: &str) -> Option<Value> {
    parse_json_checked(text).ok()
}

/// Parses one raw JSON text (no BOM stripping) under the [`JSON_MAX_DEPTH`]
/// cap; deeper text is [`ParseFailure::TooDeep`], and depth between 128 and
/// the cap answers [`ParseFailure::Unavailable`] when the shared worker cannot
/// take the job.
pub fn parse_json_raw_checked(text: &str) -> Result<Value, ParseFailure> {
    parse_with_cap(text, JSON_MAX_DEPTH)
}

/// [`parse_json_raw_checked`] for callers that do not log the refusal reason.
pub fn parse_json_raw(text: &str) -> Option<Value> {
    parse_json_raw_checked(text).ok()
}

/// Parses one SSE `data:` frame's JSON text after stripping one leading UTF-8
/// BOM, under the [`JSON_MAX_DEPTH`] cap; deeper text is
/// [`ParseFailure::TooDeep`], and depth between 128 and the cap answers
/// [`ParseFailure::Unavailable`] when the shared worker cannot take the job.
pub fn parse_json_frame_checked(text: &str) -> Result<Value, ParseFailure> {
    parse_with_cap(text.strip_prefix('\u{feff}').unwrap_or(text), JSON_MAX_DEPTH)
}

/// [`parse_json_frame_checked`] for callers that do not log the refusal
/// reason.
pub fn parse_json_frame(text: &str) -> Option<Value> {
    parse_json_frame_checked(text).ok()
}

/// Parses one JSON frame from raw bytes (a WebSocket text frame) under the
/// [`JSON_MAX_DEPTH`] cap; non-UTF-8 bytes are [`ParseFailure::Invalid`],
/// deeper text is [`ParseFailure::TooDeep`], and depth between 128 and the cap
/// answers [`ParseFailure::Unavailable`] when the shared worker cannot take
/// the job.
pub fn parse_json_bytes_checked(bytes: &[u8]) -> Result<Value, ParseFailure> {
    let text = std::str::from_utf8(bytes).map_err(|_| ParseFailure::Invalid)?;
    parse_with_cap(text, JSON_MAX_DEPTH)
}

/// [`parse_json_bytes_checked`] for callers that do not log the refusal
/// reason.
pub fn parse_json_bytes(bytes: &[u8]) -> Option<Value> {
    parse_json_bytes_checked(bytes).ok()
}

/// One job in the compact writer's explicit stack.
enum CompactJob<'a> {
    Value(&'a Value),
    Key(&'a str),
    Punctuation(&'static str),
}

/// Writes compact JSON identical to `serde_json::to_string` without growing
/// the caller's stack with the value's nesting.
fn write_compact(value: &Value, out: &mut String) {
    let mut stack = vec![CompactJob::Value(value)];
    while let Some(job) = stack.pop() {
        match job {
            CompactJob::Punctuation(text) => out.push_str(text),
            CompactJob::Key(key) => {
                write_json_string(out, key);
                out.push(':');
            }
            CompactJob::Value(Value::Null) => out.push_str("null"),
            CompactJob::Value(Value::Bool(true)) => out.push_str("true"),
            CompactJob::Value(Value::Bool(false)) => out.push_str("false"),
            CompactJob::Value(Value::Number(number)) => out.push_str(&number.to_string()),
            CompactJob::Value(Value::String(text)) => write_json_string(out, text),
            CompactJob::Value(Value::Array(items)) => {
                out.push('[');
                if items.is_empty() {
                    out.push(']');
                    continue;
                }
                stack.push(CompactJob::Punctuation("]"));
                for (index, item) in items.iter().enumerate().rev() {
                    stack.push(CompactJob::Value(item));
                    if index > 0 {
                        stack.push(CompactJob::Punctuation(","));
                    }
                }
            }
            CompactJob::Value(Value::Object(map)) => {
                out.push('{');
                if map.is_empty() {
                    out.push('}');
                    continue;
                }
                stack.push(CompactJob::Punctuation("}"));
                for (index, (key, item)) in map.iter().enumerate().rev() {
                    stack.push(CompactJob::Value(item));
                    stack.push(CompactJob::Key(key));
                    if index > 0 {
                        stack.push(CompactJob::Punctuation(","));
                    }
                }
            }
        }
    }
}

/// Writes one JSON string literal (quotes and escapes) with serde_json's own
/// escaping.
fn write_json_string(out: &mut String, text: &str) {
    if let Ok(quoted) = serde_json::to_string(text) {
        out.push_str(&quoted);
    }
}

/// One job in the pretty writer's explicit stack.
enum PrettyJob<'a> {
    Value(&'a Value, usize),
    Key(&'a str),
    Text(String),
}

fn indent(level: usize) -> String {
    "  ".repeat(level)
}

/// Writes two-space pretty JSON identical to
/// `serde_json::to_string_pretty` without growing the caller's stack with the
/// value's nesting.
fn write_pretty(value: &Value, out: &mut String) {
    let mut stack = vec![PrettyJob::Value(value, 0)];
    while let Some(job) = stack.pop() {
        match job {
            PrettyJob::Text(text) => out.push_str(&text),
            PrettyJob::Key(key) => {
                write_json_string(out, key);
                out.push_str(": ");
            }
            PrettyJob::Value(Value::Null, _) => out.push_str("null"),
            PrettyJob::Value(Value::Bool(true), _) => out.push_str("true"),
            PrettyJob::Value(Value::Bool(false), _) => out.push_str("false"),
            PrettyJob::Value(Value::Number(number), _) => out.push_str(&number.to_string()),
            PrettyJob::Value(Value::String(text), _) => write_json_string(out, text),
            PrettyJob::Value(Value::Array(items), level) => {
                out.push('[');
                if items.is_empty() {
                    out.push(']');
                    continue;
                }
                stack.push(PrettyJob::Text(format!("\n{}]", indent(level))));
                for (index, item) in items.iter().enumerate().rev() {
                    stack.push(PrettyJob::Value(item, level + 1));
                    let separator = if index == 0 { "\n" } else { ",\n" };
                    stack.push(PrettyJob::Text(format!("{separator}{}", indent(level + 1))));
                }
            }
            PrettyJob::Value(Value::Object(map), level) => {
                out.push('{');
                if map.is_empty() {
                    out.push('}');
                    continue;
                }
                stack.push(PrettyJob::Text(format!("\n{}}}", indent(level))));
                for (index, (key, item)) in map.iter().enumerate().rev() {
                    stack.push(PrettyJob::Value(item, level + 1));
                    stack.push(PrettyJob::Key(key));
                    let separator = if index == 0 { "\n" } else { ",\n" };
                    stack.push(PrettyJob::Text(format!("{separator}{}", indent(level + 1))));
                }
            }
        }
    }
}

/// The compact JSON text of a value, written on an explicit stack so a
/// deeply nested value cannot overflow the caller's stack.
pub fn json_text(value: &Value) -> String {
    let mut out = String::new();
    write_compact(value, &mut out);
    out
}

/// The compact JSON text of an array written from its slice elements, with
/// the same bytes as `serde_json::to_string` of `Value::Array(values)` and
/// each element written on an explicit stack so a deeply nested element
/// cannot overflow the caller's stack.
pub fn json_array_text(values: &[Value]) -> String {
    let mut out = String::new();
    out.push('[');
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_compact(value, &mut out);
    }
    out.push(']');
    out
}

/// The compact JSON bytes of a value.
pub fn json_bytes(value: &Value) -> Vec<u8> {
    json_text(value).into_bytes()
}

/// The pretty JSON text of a value, written on an explicit stack.
pub fn json_pretty(value: &Value) -> Option<String> {
    let mut out = String::new();
    write_pretty(value, &mut out);
    Some(out)
}

/// The names a server config may never receive, whatever the environment
/// holds: the reference's credential list, the OTEL names, the artifact
/// base-URL names and the memory API pair. A referenced name in
/// this set expands to the empty string rather than handing the value to a
/// spawned process (measured 2026-11-20: `${CLAUDE_CODE_OAUTH_TOKEN}` arrives
/// empty while `${ANTHROPIC_API_KEY}` and `${GITHUB_TOKEN}` expand).
const BLANKED_ENV_NAMES: [&str; 19] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_WEBSOCKET_AUTH_FILE_DESCRIPTOR",
    "CLAUDE_CODE_ARTIFACTS_API_TOKEN",
    "CLAUDE_CODE_SLACK_TAG_TOKEN",
    "CLAUDE_CODE_HFI_BEARER_TOKEN",
    "CLAUDE_BRIDGE_OAUTH_TOKEN",
    "CLAUDE_TRUSTED_DEVICE_TOKEN",
    "AGENT_PROXY_AUTH_TOKEN",
    "CLAUDE_CODE_MCP_SERVE_AUTH_TOKEN",
    "CLAUDE_BG_AUTH_SNAPSHOT_PATH",
    "CLAUDE_BG_SOCKET_TOKENS_PATH",
    "CLAUDE_BG_RV_AUTH",
    "CLAUDE_BG_PTY_AUTH",
    "CLAUDE_BG_CLAIM_AUTH",
    "CLAUDE_CODE_MEMORY_API_BASE_URL",
    "CLAUDE_CODE_MEMORY_API_TOKEN",
];

/// The reference's always-blank set, each with its `INPUT_` form. These are
/// always-on blanks in the expansion set, so a config never receives them
/// however the environment is gated.
const PEN_ENV_NAMES: [&str; 9] = [
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_SESSION_INGRESS_TOKEN_FILE",
    "CLAUDE_CODE_HOST_CREDS_FILE",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "MCP_CLIENT_SECRET",
    "MCP_XAA_IDP_CLIENT_SECRET",
    "ENVIRONMENT_SERVICE_KEY",
    "SELF_HOSTED_RUNNER_POOL_SECRET",
    "SELF_HOSTED_RUNNER_ENVIRONMENT_SECRET",
];

/// Whether the reference blanks a referenced name instead of expanding it.
fn blanks_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    // The reference strips the `INPUT_` prefix before its checks, so the
    // dynamic env-key scan reaches the artifact, memory-API and OTEL names in
    // both spellings. The always-blank set carries its own `INPUT_` forms.
    let bare = upper.strip_prefix("INPUT_").unwrap_or(&upper);
    BLANKED_ENV_NAMES.contains(&upper.as_str())
        || PEN_ENV_NAMES.contains(&upper.as_str())
        || PEN_ENV_NAMES.contains(&bare)
        || matches!(bare, "CLAUDE_CODE_MEMORY_API_BASE_URL" | "CLAUDE_CODE_MEMORY_API_TOKEN")
        || (bare.starts_with("CLAUDE_CODE_ARTIFACT") && bare.ends_with("_BASE_URL"))
        || bare.starts_with("OTEL_")
        || bare == "CLAUDE_CODE_OTEL_DIAG_STDERR"
}

/// The reference's explicit-off test, `/^(?:0|false|no|off)$/i` on the
/// trimmed string. The regex is non-Unicode, so it never folds a non-ASCII
/// character onto an ASCII one.
fn explicitly_off(value: &str) -> bool {
    matches!(js_trim(value).to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
}

/// The reference's explicit-true spelling, the counterpart of [`explicitly_off`].
fn de_bool(value: &str) -> bool {
    matches!(js_trim(value).to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// The scrub truth table, separated from the process environment so the gate
/// shape is testable without racing other tests' variables.
fn scrub_enabled_from(scrub: Option<&str>, entrypoint: Option<&str>) -> bool {
    match scrub {
        Some(value) if de_bool(value) => true,
        Some(value) if explicitly_off(value) => false,
        _ => entrypoint == Some("local-agent"),
    }
}

/// The scrub gate: `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` true, or the
/// `local-agent` entrypoint when the variable is not explicitly off.
fn scrub_enabled(lookup: &dyn Fn(&str) -> Option<String>) -> bool {
    scrub_enabled_from(
        lookup("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB").as_deref(),
        lookup("CLAUDE_CODE_ENTRYPOINT").as_deref(),
    )
}

/// The proxy and git-config names the value scan leaves alone. The
/// git-config half is case-sensitive; the proxy half is case-insensitive.
fn proxy_or_git_config_name(name: &str) -> bool {
    static GIT_CONFIG: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static PROXY: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let git_config = GIT_CONFIG.get_or_init(|| {
        regex::Regex::new(r"^GIT_CONFIG_(?:COUNT|PARAMETERS|(?:KEY|VALUE)_[0-9]+)$").ok()
    });
    let proxy = PROXY.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^(?:(?:https?|ftp|all|no)_proxy|npm_config_(?:https?_)?proxy|npm_config_noproxy|yarn_proxy|(?:yarn|global_agent|docker|claude_code)_(?:https?|no)_proxy|cloudsdk_proxy_[a-z]+|electron_get_use_proxy)$",
        )
        .ok()
    });
    git_config.as_ref().is_some_and(|regex| regex.is_match(name))
        || proxy.as_ref().is_some_and(|regex| regex.is_match(name))
}

/// A value that is a URL carrying `user:password@` in its authority.
pub fn credential_url(value: &str) -> bool {
    let mut rest = value;
    while let Some(at) = rest.find("://") {
        let after = &rest[at + 3..];
        let authority = after.split(['/', '?', '#', ' ']).next().unwrap_or("");
        if let Some((userinfo, _)) = authority.rsplit_once('@')
            && userinfo.contains(':')
        {
            return true;
        }
        rest = after;
    }
    false
}

/// The value-scan half: under the scrub gate, a value the reference's scanners
/// flag is blanked whatever its name, unless the name is a proxy or git-config
/// one.
fn blanks_value_with(name: &str, value: &str, scrub: bool) -> bool {
    scrub && !proxy_or_git_config_name(name) && scrub::blanks_value(name, value)
}

/// The value-scan half over the environment lookup.
fn blanks_value(name: &str, value: &str, lookup: &dyn Fn(&str) -> Option<String>) -> bool {
    blanks_value_with(name, value, scrub_enabled(lookup))
}

/// The expansion scrub gate: the environment switch, or `GITHUB_ACTIONS` when
/// the switch is not explicitly off.
fn scrub_gate(lookup: &dyn Fn(&str) -> Option<String>) -> bool {
    scrub_gate_from(
        lookup("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB").as_deref(),
        lookup("GITHUB_ACTIONS").as_deref(),
    )
}

/// The expansion scrub gate's truth table: the switch, or `GITHUB_ACTIONS`
/// when the switch is not explicitly off.
fn scrub_gate_from(scrub: Option<&str>, github_actions: Option<&str>) -> bool {
    if scrub.is_some_and(de_bool) {
        return true;
    }
    !scrub.is_some_and(explicitly_off) && github_actions.is_some_and(de_bool)
}

const SECRET_WORDS: &[&str] = &[
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "KEY",
    "AUTH",
    "COOKIE",
    "PAT",
    "DSN",
    "WEBHOOK",
    "CREDENTIAL",
    "CREDENTIALS",
    "CREDS",
    "APIKEY",
    "ACCESSKEY",
    "SECRETKEY",
    "ACCOUNTKEY",
    "PRIVATEKEY",
    "AUTHKEY",
    "SSHKEY",
    "SIGNINGKEY",
    "MASTERKEY",
    "DEPLOYKEY",
    "ENCRYPTIONKEY",
    "PGPASSWORD",
    "SSHPASS",
];
const SECRET_SHORT_WORDS: &[&str] = &["PWD", "PASS", "JWT"];
const SECRET_LONG_WORDS: &[&str] = &["TOKEN", "SECRET", "PASSWORD", "PASSWD", "PASSPHRASE"];
const SECRET_PLURAL_BASES: &[&str] = &["KEY", "SECRET", "PASSWORD", "CREDENTIAL"];

/// The reference's CamelCase split, with the OAuth spellings folded first.
fn secret_snake_case(name: &str) -> String {
    let normalized = name.replace("OAuth", "Oauth").replace("NextAuth", "Nextauth");
    let chars: Vec<char> = normalized.chars().collect();
    let mut out = String::with_capacity(chars.len() + 8);
    for (index, ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() && index > 0 {
            let previous = chars[index - 1];
            let next = chars.get(index + 1).copied();
            let boundary = previous.is_ascii_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_ascii_uppercase()
                    && next.is_some_and(|next| next.is_ascii_lowercase()));
            if boundary {
                out.push('_');
            }
        }
        out.push(*ch);
    }
    out
}

/// The secret-name heuristic (the secret-name pattern, the CONN_STR pattern,
/// or a bundle pair), excluding the git-config key names.
fn secret_word(name: &str) -> bool {
    static WORD: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static CONN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static FI: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let word = WORD.get_or_init(|| {
        regex::Regex::new(&format!(
            r"(?i)((^|_)({}|({})S)|_({})|({}))($|[_0-9])",
            SECRET_WORDS.join("|"),
            SECRET_PLURAL_BASES.join("|"),
            SECRET_SHORT_WORDS.join("|"),
            SECRET_LONG_WORDS.join("|"),
        ))
        .ok()
    });
    let conn =
        CONN.get_or_init(|| regex::Regex::new(r"(?i)CONN(ECT(ION)?)?_?STR(ING)?S?($|[_0-9])").ok());
    // `/^AUTH0_/i` is a prefix match on the original string; a byte slice here
    // would panic on a name whose sixth byte falls inside a multibyte
    // character.
    let stripped = name
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("AUTH0_"))
        .and_then(|_| name.get(6..))
        .unwrap_or(name);
    let underscored = stripped.replace('-', "_");
    let snake = secret_snake_case(&underscored);
    // A git-config key index is excluded outright. The reference tests the
    // original name (no `i` flag, no dash replacement), so a hyphenated
    // spelling is not excluded.
    let fi = FI.get_or_init(|| regex::Regex::new(r"^GIT_CONFIG_KEY_[0-9][A-Za-z0-9_]*$").ok());
    if fi.as_ref().is_some_and(|regex| regex.is_match(name)) {
        return false;
    }
    word.as_ref().is_some_and(|regex| regex.is_match(&underscored))
        || word.as_ref().is_some_and(|regex| regex.is_match(&snake))
        || conn.as_ref().is_some_and(|regex| regex.is_match(&underscored))
        || conn.as_ref().is_some_and(|regex| regex.is_match(&snake))
        || bundle_pair(&underscored)
}

/// An `INPUT_`-optional `BUNDLE_<name>__<pair>` names a secret unless the name
/// segment is a build-shape word whose pair does not match the bundle-pair
/// pattern.
fn bundle_pair(name: &str) -> bool {
    static MI: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let mi = MI.get_or_init(|| {
        regex::Regex::new(r"^(?:[A-Za-z0-9]+(?:___[A-Za-z0-9]+)*__)+[A-Za-z]{2,}$").ok()
    });
    let upper = name.to_ascii_uppercase();
    let rest = upper.strip_prefix("INPUT_").unwrap_or(&upper);
    let Some(rest) = rest.strip_prefix("BUNDLE_") else {
        return false;
    };
    let Some((segment, pair)) = rest.split_once("__") else {
        return false;
    };
    if !segment.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
        return false;
    }
    if ["BUILD", "LOCAL", "MIRROR", "PATH", "WITH", "WITHOUT", "CACHE", "DISABLE", "IGNORE", "ONLY"]
        .contains(&segment)
    {
        return mi.as_ref().is_some_and(|regex| regex.is_match(pair));
    }
    true
}

/// The GitHub tokens the dynamic name decision excludes from the secret-word
/// heuristic.
const GITHUB_TOKENS: [&str; 4] =
    ["GITHUB_TOKEN", "GH_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"];

/// The names the reference's secret heuristic leaves alone.
fn jen(name: &str) -> bool {
    const NAMES: [&str; 9] = [
        "CLAUDE_CODE_CLIENT_KEY",
        "CLAUDE_CODE_API_KEY_HELPER_TTL_MS",
        "CLAUDE_CODE_PROXY_AUTH_HELPER_TTL_MS",
        "CLAUDE_CODE_ENABLE_PROXY_AUTH_HELPER",
        "CLAUDE_CODE_AUTH_FAIL_EXIT_MS",
        "CLAUDE_CODE_ENABLE_TOKEN_USAGE_ATTACHMENT",
        "CLAUDE_CODE_IDLE_TOKEN_THRESHOLD",
        "CLAUDE_CODE_RESUME_TOKEN_THRESHOLD",
        "CLAUDE_CODE_ARG_KEY_SHAPE",
    ];
    static SKIP_AUTH: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let skip_auth =
        SKIP_AUTH.get_or_init(|| regex::Regex::new(r"^CLAUDE_CODE_SKIP_[A-Z0-9_]+_AUTH$").ok());
    let upper = name.to_ascii_uppercase();
    NAMES.contains(&upper.as_str())
        || skip_auth.as_ref().is_some_and(|regex| regex.is_match(&upper))
}

/// The expansion's dynamic name decision. Unlike the child-env set, only the
/// secret-word heuristic counts here, and the proxy/git-config names, the
/// GitHub tokens and the exempt names are excluded.
fn a_nn(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    !proxy_or_git_config_name(name)
        && secret_word(name)
        && !GITHUB_TOKENS.contains(&upper.as_str())
        && !jen(name)
}

/// The reference's `${NAME}` / `${NAME:-default}` expansion over an injected
/// environment lookup: a set variable expands, a blanked credential expands
/// to nothing, an unset name takes its `:-` default or keeps its placeholder
/// and records the miss in `missing` for the caller's log. `remote` is the
/// reference's remote-sink mode (an MCP url or header): a blanked credential
/// there expands to nothing even when the variable is unset.
pub fn expand_env_vars_with(
    value: &str,
    remote: bool,
    missing: &mut Vec<String>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        let Some(offset) = value[index..].find("${") else {
            out.push_str(&value[index..]);
            break;
        };
        let start = index + offset;
        out.push_str(&value[index..start]);
        let Some(end) = value[start + 2..].find('}') else {
            out.push_str(&value[start..]);
            break;
        };
        let inner = &value[start + 2..start + 2 + end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        let valid = name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && name.chars().all(|character| character.is_ascii_alphanumeric() || character == '_');
        let token_end = start + 2 + end + 1;
        if !valid {
            // Not an environment reference: a placeholder this pass leaves
            // alone.
            out.push_str(&value[start..token_end]);
            index = token_end;
            continue;
        }
        // The reference's dynamic arm needs the scrub arming AND the name
        // gate, and its name half is the dynamic name decision, not the
        // child-env set.
        let blanked =
            blanks_env_name(name) || (scrub_enabled(lookup) && scrub_gate(lookup) && a_nn(name));
        match lookup(name) {
            Some(_) if blanked => {}
            Some(found) => {
                if !blanks_value(name, &found, lookup) {
                    out.push_str(&found);
                }
            }
            None if blanked && remote => {}
            None => {
                if let Some(default) = default {
                    out.push_str(default);
                } else {
                    if !missing.iter().any(|seen| seen == name) {
                        missing.push(name.to_owned());
                    }
                    out.push_str(&value[start..token_end]);
                }
            }
        }
        index = token_end;
    }
    out
}

/// [`expand_env_vars_with`] under its plain name.
pub fn expand_env_vars(
    value: &str,
    remote: bool,
    missing: &mut Vec<String>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> String {
    expand_env_vars_with(value, remote, missing, lookup)
}

/// Whether one rule names this tool (for tools with no path, such as an MCP
/// tool). A `*` in the rule's tool position is a glob; a rule that carries a
/// specifier never matches a bare name.
fn tool_name_rule_matches(rule: &forge_primitives::permissions::AllowRule, name: &str) -> bool {
    // A rule naming only `mcp__<server>` covers every tool on that server.
    let server_form = name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .map(|(server, _)| format!("mcp__{server}"));
    rule.specifier.is_none()
        && if rule.tool.contains('*') {
            regex::Regex::new(&glob_regex(&rule.tool)).is_ok_and(|pattern| pattern.is_match(name))
        } else {
            rule.tool == name || server_form.as_deref() == Some(rule.tool.as_str())
        }
}

/// Whether any rule names this bare tool name.
pub fn tool_name_matches(rules: &[forge_primitives::permissions::AllowRule], name: &str) -> bool {
    rules.iter().any(|rule| tool_name_rule_matches(rule, name))
}

/// The glob-to-regex conversion the host sandbox uses: `*` stays within a
/// path segment, `**` crosses them, and escaped literals are restored.
fn glob_regex(path: &str) -> String {
    let mut literals: Vec<(String, char)> = Vec::new();
    let mut prepared = String::with_capacity(path.len());
    let mut characters = path.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\'
            && let Some(next) = characters.next()
        {
            let token = format!("\u{1}{}\u{2}", literals.len());
            literals.push((token.clone(), next));
            prepared.push_str(&token);
            continue;
        }
        prepared.push(character);
    }
    let mut escaped = String::with_capacity(prepared.len() + 8);
    for character in prepared.chars() {
        if matches!(character, '.' | '^' | '$' | '+' | '{' | '}' | '(' | ')' | '|' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    if let Some(index) = escaped.rfind('[')
        && !escaped[index..].contains(']')
    {
        escaped.insert(index, '\\');
    }
    let mut escaped = escaped
        .replace("**/", "__GLOBSTAR_SLASH__")
        .replace("**", "__GLOBSTAR__")
        .replace('*', "[^/]*")
        .replace('?', "[^/]")
        .replace("__GLOBSTAR_SLASH__", "(.*/)?")
        .replace("__GLOBSTAR__", ".*");
    for (token, literal) in literals {
        let replacement = if matches!(
            literal,
            '.' | '^' | '$' | '+' | '{' | '}' | '(' | ')' | '|' | '\\' | '*' | '?' | '[' | ']'
        ) {
            format!("\\{literal}")
        } else {
            literal.to_string()
        };
        escaped = escaped.replace(&token, &replacement);
    }
    format!("^{escaped}$")
}

/// The error text of a failed MCP tool result: its text blocks joined, a
/// resource link described, or its `error` value stringified.
pub fn mcp_error_text(result: &Value) -> String {
    let js_string = |value: &Value| value.as_str().map_or_else(|| json_text(value), str::to_owned);
    if let Some(blocks) =
        result.get("content").and_then(Value::as_array).filter(|blocks| !blocks.is_empty())
    {
        let lines: Vec<String> = blocks
            .iter()
            .flat_map(|block| {
                if !block.is_object() {
                    return Vec::new();
                }
                if let Some(text) = block.get("text") {
                    return vec![js_string(text)];
                }
                if block["type"].as_str() == Some("resource_link") {
                    let mut line = format!(
                        "[Resource link: {}] {}",
                        block["name"].as_str().unwrap_or_default(),
                        block["uri"].as_str().unwrap_or_default()
                    );
                    if let Some(description) = block["description"].as_str() {
                        let _ = write!(line, " ({description})");
                    }
                    return vec![line];
                }
                Vec::new()
            })
            .collect();
        if !lines.is_empty() {
            return lines.join("\n");
        }
        return "Unknown error".to_owned();
    }
    result.get("error").map_or_else(|| "Unknown error".to_owned(), js_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn base64_round_trips_and_rejects_bad_text() {
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_decode("aGVsbG8=").expect("decode"), b"hello");
        assert_eq!(base64_decode("Zm9vYmFy").expect("decode"), b"foobar");
        assert_eq!(base64_decode("YQ==trailing").expect("decode"), b"a");
        assert!(base64_decode("not base64!").is_err());
    }

    #[test]
    fn image_headers_and_dimensions_follow_the_reference() {
        let png = [
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
            0, 0, 2, 0, 0, 0, 3,
        ];
        assert_eq!(image_mime(&png), Some("image/png"));
        assert_eq!(image_dimensions(&png), Some((2, 3)));
        let gif = b"GIF89a\x05\x00\x06\x00";
        assert_eq!(image_mime(gif), Some("image/gif"));
        assert_eq!(image_dimensions(gif), Some((5, 6)));
        assert_eq!(image_mime(b"%PDF-1.4"), None);
        assert_eq!(image_dimensions(b"%PDF-1.4"), None);
    }

    #[test]
    fn node_errors_use_the_uv_vocabulary() {
        let too_large = std::io::Error::from_raw_os_error(libc::EFBIG);
        assert_eq!(
            node_error(&too_large, "write", "/tmp/x"),
            "EFBIG: file too large, write '/tmp/x'"
        );
        assert_eq!(node_error_no_path(&too_large, "write"), "EFBIG: file too large, write");
        let full = std::io::Error::from_raw_os_error(libc::ENOSPC);
        assert_eq!(node_error_no_path(&full, "write"), "ENOSPC: no space left on device, write");
    }

    #[test]
    fn byte_sizes_and_extensions_follow_the_reference() {
        assert_eq!(byte_size(500), "500 bytes");
        assert_eq!(byte_size(1024), "1KB");
        assert_eq!(byte_size(1279), "1.2KB");
        assert_eq!(byte_size(1280), "1.3KB");
        assert_eq!(byte_size(1536), "1.5KB");
        assert_eq!(byte_size(1024 * 1024), "1MB");
        assert_eq!(byte_size(1024 * 1024 * 1024), "1GB");
        assert_eq!(persisted_extension("application/pdf"), "pdf");
        assert_eq!(persisted_extension("image/jpeg; q=1"), "jpg");
        assert_eq!(persisted_extension("application/octet-stream"), "bin");
        let suffix = persisted_suffix();
        assert_eq!(suffix.len(), 6);
        assert!(suffix.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    }

    #[test]
    fn file_uris_encode_specials() {
        assert_eq!(file_uri(Path::new("/work/a b.rs")), "file:///work/a%20b.rs");
        assert_eq!(file_uri(Path::new("/work/a%20b.rs")), "file:///work/a%2520b.rs");
    }

    #[test]
    fn parse_json_strips_one_bom_and_rejects_garbage() {
        assert_eq!(parse_json("\u{feff}{\"a\":1}"), Some(json!({"a": 1})));
        assert_eq!(parse_json("{\"a\":1}"), Some(json!({"a": 1})));
        assert_eq!(parse_json("not json"), None);
        assert_eq!(json_text(&json!({"a": 1})), "{\"a\":1}");
        assert_eq!(json_bytes(&json!([1])), b"[1]".to_vec());
        assert!(json_pretty(&json!({"a": 1})).is_some_and(|text| text.contains('\n')));
    }

    #[test]
    fn json_text_and_pretty_match_serde_json_in_insertion_order() {
        let cases = [
            json!({"b": 1, "10": 2, "2": 3, "a": 4, "0": 5}),
            json!({"nested": {"z": [1, true, null, "x"], "a": {}}, "empty": []}),
            json!({"escaped": "quote\" slash/ backslash\\ newline\n tab\t unicode\u{e9}\u{1F600}"}),
            json!([0.5, -5, 1e-7, 1e21, 123_456_789, 0, 1e20]),
            Value::Null,
            json!(true),
            json!(1),
            json!("text"),
            json!([]),
            json!({}),
            json!([[{}], []]),
        ];
        for value in &cases {
            assert_eq!(json_text(value), serde_json::to_string(value).expect("compact"), "{value}");
            assert_eq!(json_bytes(value), serde_json::to_vec(value).expect("bytes"), "{value}");
            assert_eq!(json_pretty(value), serde_json::to_string_pretty(value).ok(), "{value}");
        }
        let mut map = serde_json::Map::new();
        for key in ["b", "10", "2", "a", "0"] {
            map.insert(key.to_owned(), json!(key));
        }
        let keys: Vec<&str> = map.keys().map(String::as_str).collect();
        assert_eq!(keys, ["b", "10", "2", "a", "0"]);
        assert_eq!(
            json_text(&Value::Object(map)),
            r#"{"b":"b","10":"10","2":"2","a":"a","0":"0"}"#
        );
    }

    #[test]
    fn a_deep_value_serializes_at_39999_on_an_ordinary_thread() {
        let _lock = budget_test_lock();
        let mut nested = json!(0);
        for _ in 0..39_997 {
            nested = Value::Array(vec![nested]);
        }
        let mut map = serde_json::Map::new();
        map.insert("a".to_owned(), nested);
        let value = Value::Object(map);
        assert_eq!(value_depth(&value), 39_999);
        let text = json_text(&value);
        assert_eq!(json_bytes(&value), text.as_bytes());
        assert_eq!(parse_json_checked(&text), Err(ParseFailure::TooDeep));
        drop_deep(value);
    }

    #[test]
    fn parse_json_parses_up_to_the_cap_and_refuses_past_it() {
        let _lock = budget_test_lock();
        for depth in [300, JSON_MAX_DEPTH] {
            let deep = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
            let parsed = parse_json_checked(&deep).expect("deep text parses");
            assert_eq!(value_depth(&parsed), depth + 1);
            drop(parsed);

            let frame = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
            let parsed = parse_json_frame(&frame).expect("deep frame parses");
            assert_eq!(value_depth(&parsed), depth + 1);
            drop(parsed);

            let parsed = parse_json_raw(&deep).expect("raw deep text parses");
            assert_eq!(value_depth(&parsed), depth + 1);
            drop(parsed);

            let parsed = parse_json_bytes(deep.as_bytes()).expect("deep bytes parse");
            assert_eq!(value_depth(&parsed), depth + 1);
            drop(parsed);
        }

        let past = format!("{}0{}", "[".repeat(JSON_MAX_DEPTH + 1), "]".repeat(JSON_MAX_DEPTH + 1));
        assert_eq!(parse_json_checked(&past), Err(ParseFailure::TooDeep));
        assert_eq!(parse_json_raw_checked(&past), Err(ParseFailure::TooDeep));
        assert_eq!(parse_json_frame_checked(&past), Err(ParseFailure::TooDeep));
        assert_eq!(parse_json_bytes_checked(past.as_bytes()), Err(ParseFailure::TooDeep));
        assert_eq!(parse_json(&past), None);
        assert_eq!(parse_json_raw(&past), None);
        assert_eq!(parse_json_frame(&past), None);
        assert_eq!(parse_json_bytes(past.as_bytes()), None);
        // Braces inside strings do not count toward the nesting depth.
        let in_string = format!("\"{}\"", "[".repeat(JSON_MAX_DEPTH + 1));
        assert_eq!(
            parse_json_frame(&in_string),
            Some(Value::String("[".repeat(JSON_MAX_DEPTH + 1)))
        );
    }

    #[test]
    fn parse_failure_distinguishes_malformed_json_from_too_deep() {
        let _lock = budget_test_lock();
        assert_eq!(parse_json_checked("not json"), Err(ParseFailure::Invalid));
        assert_eq!(parse_json_checked("{\"a\":1} trailing"), Err(ParseFailure::Invalid));
        assert_eq!(parse_json_bytes_checked(&[0xff, 0xfe]), Err(ParseFailure::Invalid));
        let past = format!("{}0{}", "[".repeat(JSON_MAX_DEPTH + 1), "]".repeat(JSON_MAX_DEPTH + 1));
        assert_eq!(parse_json_checked(&past), Err(ParseFailure::TooDeep));
        assert_eq!(parse_json_raw_checked(&past), Err(ParseFailure::TooDeep));
        assert_eq!(parse_json_frame_checked(&past), Err(ParseFailure::TooDeep));
        assert_eq!(parse_json_bytes_checked(past.as_bytes()), Err(ParseFailure::TooDeep));
    }

    #[test]
    fn parse_failure_unavailable_shapes_the_parser_issue_sentence() {
        let _lock = budget_test_lock();
        let test = crate::tests::TestHost::new();
        let host = test.host();
        let depth_200 = format!("{}0", "[".repeat(200));
        let _reservation = Reservation::fill_to(DEEP_PARSE_MAX_QUEUED_BYTES);
        assert_eq!(parse_json_checked(&depth_200), Err(ParseFailure::Unavailable));
        assert_eq!(
            crate::transport::stream::json_parse_sentence(&host, "srv", &depth_200),
            "JSON Parse error: JSON parser unavailable"
        );
        assert_eq!(
            test.stderr_lines(),
            vec![format!(
                "MCP server srv: JSON parser unavailable; dropped a JSON payload nested between {} and {JSON_MAX_DEPTH} levels",
                INLINE_PARSE_MAX_DEPTH + 1
            )]
        );
    }

    #[test]
    fn json_array_text_matches_serde_json_and_serializes_deep_elements() {
        let values = [
            json!({"b": 1, "10": 2, "a": 3}),
            json!([1, true, null, "x"]),
            json!("escaped \" \\ \n"),
            Value::Null,
            json!([]),
        ];
        let expected = serde_json::to_string(&Value::Array(values.to_vec())).expect("array");
        assert_eq!(json_array_text(&values), expected);
        assert_eq!(json_array_text(&[]), "[]");

        let mut nested = json!(0);
        for _ in 0..39_998 {
            nested = Value::Array(vec![nested]);
        }
        assert_eq!(value_depth(&nested), 39_999);
        let text = json_array_text(std::slice::from_ref(&nested));
        assert_eq!(text, format!("[{}]", json_text(&nested)));
        drop_deep(nested);
    }

    #[test]
    fn invalid_json_error_matches_serde_and_shapes_a_deep_malformed_body() {
        let _lock = budget_test_lock();
        for text in ["not json", "{\"a\":1} trailing"] {
            let shallow = serde_json::from_str::<Value>(text).expect_err("invalid text");
            let shaped = invalid_json_error(text).expect("the syntax error");
            assert_eq!(shaped.to_string(), shallow.to_string(), "{text}");
        }
        let deep = format!("{}0", "[".repeat(200));
        let error = invalid_json_error(&deep).expect("the deep malformed body has a syntax error");
        let message = error.to_string();
        assert!(!message.contains("recursion limit"), "{message}");
        assert!(message.contains("EOF while parsing"), "{message}");
    }

    #[test]
    fn invalid_json_error_reports_trailing_characters_after_a_deep_value() {
        let _lock = budget_test_lock();
        let first = format!("{}0{}", "[".repeat(200), "]".repeat(200));
        let two_values = format!("{first} {first}");
        let error = invalid_json_error(&two_values).expect("the trailing value is a syntax error");
        let shallow = serde_json::from_str::<Value>("[] []").expect_err("shallow trailing text");
        assert_eq!(
            error.to_string(),
            format!("trailing characters at line 1 column {}", first.len() + 2),
            "the deep branch reports the shallow path's detail: {shallow}"
        );
    }

    #[test]
    fn invalid_json_error_accepts_one_complete_deep_value() {
        let _lock = budget_test_lock();
        let deep = format!("{}0{}", "[".repeat(200), "]".repeat(200));
        assert!(invalid_json_error(&deep).is_none());
    }

    #[test]
    fn deep_parse_budget_enforces_the_bound_and_overflow() {
        let _lock = budget_test_lock();
        let near = Reservation::fill_to(DEEP_PARSE_MAX_QUEUED_BYTES - 10);
        assert!(reserve_deep_parse_bytes(10));
        let last = Reservation(10);
        assert!(!reserve_deep_parse_bytes(1));
        assert!(!reserve_deep_parse_bytes(usize::MAX));
        drop(last);
        drop(near);
    }

    #[test]
    fn full_parse_budget_refuses_a_deep_parse_until_released() {
        let _lock = budget_test_lock();
        let valid = format!("{}0{}", "[".repeat(200), "]".repeat(200));
        {
            let _reservation = Reservation::fill_to(DEEP_PARSE_MAX_QUEUED_BYTES);
            assert_eq!(parse_json_checked(&valid), Err(ParseFailure::Unavailable));
        }
        let parsed = parse_json_checked(&valid).expect("the parse succeeds after release");
        assert_eq!(value_depth(&parsed), 201);
        drop(parsed);
    }

    /// One reservation in the shared deep-parse byte budget, restoring its
    /// bytes on drop (including a panic unwind) so parallel tests never leak
    /// the counter.
    struct Reservation(usize);

    impl Reservation {
        /// Reserves bytes until the counter reaches `target`, retrying past
        /// a concurrent test's transient reservation.
        fn fill_to(target: usize) -> Self {
            let mut reserved = 0;
            while reserved < target {
                let want = target - reserved;
                if reserve_deep_parse_bytes(want) {
                    reserved += want;
                } else {
                    std::thread::yield_now();
                }
            }
            Self(reserved)
        }
    }

    impl Drop for Reservation {
        fn drop(&mut self) {
            DEEP_PARSE_QUEUED_BYTES.fetch_sub(self.0, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Serializes every deep-parse test in `support::tests`, whose reservations
    /// and shared deep-parse worker are process-wide; the isolation is complete
    /// for this module, and the project's mandated runner is
    /// `cargo nextest run`, which gives each test its own process.
    fn budget_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static BUDGET_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        BUDGET_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn parse_depth_boundaries_are_monotonic_at_127_128_512_513() {
        let _lock = budget_test_lock();
        for depth in [127, 128, 512] {
            let text = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
            assert_eq!(nesting_depth(&text, JSON_MAX_DEPTH), Some(depth));
            let parsed = parse_json_checked(&text).expect("the boundary depth parses");
            assert_eq!(value_depth(&parsed), depth + 1);
            drop(parsed);
        }
        let over = format!("{}0{}", "[".repeat(513), "]".repeat(513));
        assert_eq!(parse_json_checked(&over), Err(ParseFailure::TooDeep));
    }

    #[test]
    fn two_deep_parses_share_one_worker_start() {
        let _lock = budget_test_lock();
        let before = PARSE_WORKER_STARTS.load(std::sync::atomic::Ordering::SeqCst);
        let first = parse_json_checked(&format!("{}0{}", "[".repeat(200), "]".repeat(200)))
            .expect("the first deep parse");
        let second = parse_json_checked(&format!("{}0{}", "[".repeat(201), "]".repeat(201)))
            .expect("the second deep parse");
        drop(first);
        drop(second);
        let after = PARSE_WORKER_STARTS.load(std::sync::atomic::Ordering::SeqCst);
        assert!(after >= 1, "the deep-parse worker started");
        assert!(after - before <= 1, "two deep parses share one worker start");
    }

    #[test]
    fn a_parsed_frame_at_the_cap_clones_and_drops_on_a_two_mib_thread() {
        let _lock = budget_test_lock();
        let text = format!("{}0{}", "[".repeat(JSON_MAX_DEPTH), "]".repeat(JSON_MAX_DEPTH));
        let handle = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let parsed = parse_json_frame_checked(&text).expect("the cap-deep frame parses");
                assert_eq!(value_depth(&parsed), JSON_MAX_DEPTH + 1);
                let copy = parsed.clone();
                drop(parsed);
                drop(copy);
            })
            .expect("spawn the 2 MiB thread");
        handle.join().unwrap_or_else(|payload| std::panic::resume_unwind(payload));
    }

    #[test]
    fn nesting_depth_is_bounded_at_the_cap() {
        let at_cap = format!("{}0{}", "[".repeat(JSON_MAX_DEPTH), "]".repeat(JSON_MAX_DEPTH));
        assert_eq!(nesting_depth(&at_cap, JSON_MAX_DEPTH), Some(JSON_MAX_DEPTH));
        let past_cap =
            format!("{}0{}", "[".repeat(JSON_MAX_DEPTH + 1), "]".repeat(JSON_MAX_DEPTH + 1));
        assert_eq!(nesting_depth(&past_cap, JSON_MAX_DEPTH), None);
        assert_eq!(nesting_depth("\"[[[\"", 2), Some(0));
        assert_eq!(nesting_depth("{\"a\":[1]}", 2), Some(2));
        assert_eq!(nesting_depth("{\"a\":[[1]]}", 2), None);
    }

    #[test]
    fn utf16_len_counts_code_units() {
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("a\u{1F600}"), 3);
        assert_eq!(utf16_len(""), 0);
    }

    #[test]
    fn deep_values_clone_and_drop_iteratively() {
        let mut deep = json!(7);
        for _ in 0..50_000 {
            deep = Value::Array(vec![deep]);
        }
        assert_eq!(value_depth(&deep), 50_001);
        let copy = clone_deep(&deep);
        assert_eq!(value_depth(&copy), 50_001);
        drop_deep(deep);
        drop_deep(copy);
        assert_eq!(value_depth(&json!({"a": [1]})), 3);
    }

    #[test]
    fn deep_json_debug_matches_serde_json_value_debug() {
        #[derive(Debug)]
        struct Wrapped<T>(T);
        #[derive(Debug)]
        struct Field<T> {
            config: Option<T>,
        }

        let cases = [
            Value::Null,
            json!(true),
            json!(false),
            json!(0),
            json!(-17),
            json!(1.5),
            json!("quoted \" slash \\ newline\n tab\t unicode \u{e9} \u{1F600}"),
            json!([]),
            json!({}),
            json!([1, true, null, "x", [], {}]),
            json!({"b": 1, "10": 2, "a": [true, {"nested": null}], "empty": {}}),
            json!({"array": [[{}], []], "text": "line\nbreak"}),
        ];
        for value in &cases {
            let deep = DeepJson::new(clone_deep(value));
            assert_eq!(format!("{deep:?}"), format!("{value:?}"), "compact {value:?}");
            assert_eq!(format!("{deep:#?}"), format!("{value:#?}"), "alternate {value:?}");

            let wrapped_value = Wrapped(clone_deep(value));
            let wrapped_deep = Wrapped(DeepJson::new(clone_deep(value)));
            assert_eq!(&wrapped_value.0, value);
            assert_eq!(wrapped_deep.0.value(), value);
            assert_eq!(format!("{wrapped_deep:?}"), format!("{wrapped_value:?}"));
            assert_eq!(format!("{wrapped_deep:#?}"), format!("{wrapped_value:#?}"));

            let field_value = Field { config: Some(clone_deep(value)) };
            let field_deep = Field { config: Some(DeepJson::new(clone_deep(value))) };
            assert_eq!(field_value.config.as_ref(), Some(value));
            assert!(field_deep.config.is_some());
            assert_eq!(format!("{field_deep:?}"), format!("{field_value:?}"));
            assert_eq!(format!("{field_deep:#?}"), format!("{field_value:#?}"));
        }
        let none_value: Field<Value> = Field { config: None };
        let none_deep: Field<DeepJson> = Field { config: None };
        assert!(none_value.config.is_none());
        assert!(none_deep.config.is_none());
        assert_eq!(format!("{none_deep:?}"), format!("{none_value:?}"));
        assert_eq!(format!("{none_deep:#?}"), format!("{none_value:#?}"));
    }

    #[test]
    fn deep_json_debug_formats_on_a_two_mib_thread() {
        use std::fmt::Write as _;

        fn nested(depth: usize, leaf: Value) -> Value {
            let mut value = leaf;
            for _ in 0..depth {
                value = Value::Array(vec![value]);
            }
            value
        }
        let handle = std::thread::Builder::new()
            .name("deep-json-debug".to_owned())
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let compact_depth = 50_000;
                let deep = DeepJson::new(nested(compact_depth, json!(0)));
                let compact = format!("{deep:?}");
                let expected = format!(
                    "{}Number(0){}",
                    "Array [".repeat(compact_depth),
                    "]".repeat(compact_depth)
                );
                assert_eq!(compact, expected);
                drop(deep);

                let alternate_depth = 3_000;
                let deep = DeepJson::new(nested(alternate_depth, json!(1)));
                let mut alternate = String::with_capacity(
                    4 * alternate_depth * alternate_depth + 11 * alternate_depth + 9,
                );
                write!(&mut alternate, "{deep:#?}").expect("pretty debug format");
                assert!(
                    alternate
                        .starts_with("Array [\n    Array [\n        Array [\n            Array ["),
                    "prefix: {:?}",
                    &alternate[..alternate.len().min(120)]
                );
                assert!(alternate.ends_with("    ],\n]"), "ending");
                assert!(
                    alternate.contains(&format!(
                        "Number(1),\n{}]",
                        " ".repeat(4 * (alternate_depth - 1))
                    )),
                    "the leaf closes at the innermost container's indentation"
                );
                assert_eq!(
                    alternate.len(),
                    4 * alternate_depth * alternate_depth + 11 * alternate_depth + 9
                );
            })
            .expect("spawn the 2 MiB thread");
        handle.join().unwrap_or_else(|payload| std::panic::resume_unwind(payload));
    }

    #[test]
    fn js_truthy_and_trim_follow_javascript() {
        assert!(!js_truthy(&Value::Null));
        assert!(!js_truthy(&json!(false)));
        assert!(!js_truthy(&json!(0)));
        assert!(!js_truthy(&json!("")));
        assert!(js_truthy(&json!([])));
        assert!(js_truthy(&json!({})));
        assert!(js_truthy(&json!("0")));
        assert_eq!(js_trim("\u{feff} hi \u{00a0}"), "hi");
        assert_eq!(js_trim("\u{0085}hi"), "\u{0085}hi", "NEL is not JavaScript whitespace");
        assert_eq!(js_trim_start("\u{feff} hi"), "hi");
    }

    #[test]
    fn numeric_value_trims_with_js_whitespace() {
        assert!(matches!(
            numeric_value("\u{feff}1024"),
            Numeric::Value(value) if (value - 1024.0).abs() < f64::EPSILON
        ));
        assert!(matches!(numeric_value("\u{85}1024"), Numeric::Invalid));
        assert_eq!(numeric_value("1e3"), Numeric::Value(1000.0));
        assert_eq!(numeric_value("1,234"), Numeric::Value(1234.0));
        assert_eq!(numeric_value("12.5"), Numeric::Value(12.0));
        assert_eq!(numeric_value("abc"), Numeric::Invalid);
    }

    #[test]
    fn locale_compare_is_the_documented_ascii_approximation() {
        use std::cmp::Ordering;
        assert_eq!(locale_compare("explore", "Explore"), Ordering::Less);
        assert_eq!(locale_compare("Explore", "EXPLORE"), Ordering::Less);
        assert_eq!(locale_compare("explore", "explore"), Ordering::Equal);
        assert_eq!(locale_compare("b", "ä"), Ordering::Less);
        assert_eq!(locale_compare("a-b", "a_b"), Ordering::Less);
        let mut names = ["b", "ä", "a", "a-b", "a_b"];
        names.sort_by(|left, right| locale_compare(left, right));
        assert_eq!(names, ["a", "a-b", "a_b", "b", "ä"]);
    }

    #[test]
    fn js_to_number_and_text_coerce_like_javascript() {
        fn nested(depth: usize, leaf: Value) -> Value {
            let mut value = leaf;
            for _ in 0..depth {
                value = Value::Array(vec![value]);
            }
            value
        }
        let five = nested(50_000, json!(5));
        assert_eq!(js_to_number_value(&five), 5.0);
        assert_eq!(js_value_text(&five), "5");
        drop_deep(five);
        let null = nested(50_000, Value::Null);
        assert_eq!(js_to_number_value(&null), 0.0);
        assert_eq!(js_value_text(&null), "");
        drop_deep(null);
        assert_eq!(js_value_text(&Value::Null), "null");
        assert_eq!(js_value_text(&json!([1, null])), "1,");
        assert_eq!(js_value_text(&json!([[1, null], 2])), "1,,2");
        assert_eq!(js_value_text(&json!({})), "[object Object]");
        let items = json!([1, null, [2, null], true, {}, "x", null]);
        assert_eq!(
            js_array_join(items.as_array().expect("an array")),
            "1,,2,,true,[object Object],x,"
        );
        assert!(js_to_number("inf").is_nan());
        assert!(js_to_number("NaN").is_nan());
        assert!(js_to_number("1_000").is_nan());
        assert_eq!(js_to_number("Infinity"), f64::INFINITY);
        assert_eq!(js_to_number("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(js_to_number(" 1. "), 1.0);
        assert_eq!(js_to_number(".5"), 0.5);
        assert_eq!(js_to_number("1.e2"), 100.0);
        assert_eq!(js_to_number("0x10"), 16.0);
        assert_eq!(js_to_number("0b101"), 5.0);
        assert_eq!(js_to_number("0o10"), 8.0);
        assert_eq!(js_to_number(""), 0.0);
        assert_eq!(js_to_number_value(&json!(true)), 1.0);
        assert_eq!(js_to_number_value(&json!(null)), 0.0);
        assert!(js_to_number_value(&json!({})).is_nan());
    }

    #[test]
    fn js_number_renders_as_plain_json_number_text() {
        assert_eq!(js_number(0.0).to_string(), "0");
        assert_eq!(js_number(-5.0).to_string(), "-5");
        assert_eq!(js_number(5.5).to_string(), "5.5");
        assert_eq!(js_number(1e-7).to_string(), "1e-7");
        assert_eq!(js_number(1e21).to_string(), "1e+21");
        assert_eq!(js_number(123_456_789.0).to_string(), "123456789");
        assert_eq!(js_number(5.0), serde_json::Number::from(5));
        assert_eq!(js_number(5.5).as_f64(), Some(5.5));
        assert_eq!(js_number(f64::NAN).as_f64(), Some(0.0));
    }

    #[test]
    fn js_number_text_matches_javascript_string_number() {
        // Values confirmed against node's `String(x)` on this machine.
        let cases: [(f64, &str); 37] = [
            (1e-7, "1e-7"),
            (-1e-7, "-1e-7"),
            (1e-6, "0.000001"),
            (9.999_999_999_999_999e-6, "0.000009999999999999999"),
            (1e-5, "0.00001"),
            (1e-4, "0.0001"),
            (0.1, "0.1"),
            (0.300_000_000_000_000_04, "0.30000000000000004"),
            (5.0, "5"),
            (5.5, "5.5"),
            (-1.0, "-1"),
            (-0.0, "0"),
            (100.0, "100"),
            (123_456_789.0, "123456789"),
            (1e16, "10000000000000000"),
            (1e19, "10000000000000000000"),
            (1.844_674_407_370_955_2e19, "18446744073709552000"),
            (1e20, "100000000000000000000"),
            (9.999_999_999_999_999e20, "999999999999999900000"),
            (1e21, "1e+21"),
            (-1e21, "-1e+21"),
            (1e22, "1e+22"),
            (1.797_693_134_862_315_7e308, "1.7976931348623157e+308"),
            (5e-324, "5e-324"),
            (2.225_073_858_507_201_4e-308, "2.2250738585072014e-308"),
            (123_456_789_012_345_680_000.0, "123456789012345680000"),
            (1.23e-6, "0.00000123"),
            (1.23e-5, "0.0000123"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            // Exact decimal midpoint ties: the shortest round-trip digit
            // picks the even last digit, as ECMAScript does.
            (f64::from_bits(0x4300_0000_0000_0002), "562949953421312.2"),
            (f64::from_bits(0x3e60_0000_0000_0000), "2.9802322387695312e-8"),
            (f64::from_bits(0x4313_d27d_a8ac_08c1), "1394865425023536.2"),
            (f64::from_bits(0x42ee_7717_8229_0d54), "267974754781290.62"),
            (f64::from_bits(0xc302_0a19_a02f_6f22), "-634706844839396.2"),
            (f64::from_bits(0x42d8_9c44_afd1_5c88), "108237785351538.12"),
        ];
        for (value, expected) in cases {
            assert_eq!(js_number_text(value), expected, "{value:?}");
        }
    }

    #[test]
    fn truncate_control_error_caps_at_2000_utf16_units() {
        assert_eq!(truncate_control_error(&"X".repeat(2500)), "X".repeat(2000));
        let astral = truncate_control_error(&format!("E{}", "\u{1F600}".repeat(1000)));
        assert_eq!(astral, format!("E{}", "\u{1F600}".repeat(999)));
        assert_eq!(astral.encode_utf16().count(), 1999);
        assert_eq!(astral.chars().count(), 1000);
    }

    #[test]
    fn invisible_glyphs_match_the_reference_class() {
        assert!(invisible_glyph_pattern().is_match("\u{200b}"));
        assert!(invisible_glyph_pattern().is_match("\u{00a0}"));
        assert!(!invisible_glyph_pattern().is_match("plain / path.txt"));
        assert!(!invisible_glyph_pattern().is_match(" "));
    }

    #[test]
    fn mcp_error_text_reads_content_and_error_shapes() {
        assert_eq!(
            mcp_error_text(&json!({
                "content": [{"type": "text", "text": "bad"}],
                "isError": true,
            })),
            "bad"
        );
        assert_eq!(
            mcp_error_text(&json!({
                "content": [{
                    "type": "resource_link",
                    "name": "n",
                    "uri": "file:///x",
                    "description": "d",
                }],
            })),
            "[Resource link: n] file:///x (d)"
        );
        assert_eq!(mcp_error_text(&json!({"content": [], "error": {"code": 1}})), "{\"code\":1}");
        assert_eq!(mcp_error_text(&json!({})), "Unknown error");
    }

    #[test]
    fn tool_name_matches_glob_and_server_rules() {
        use forge_primitives::permissions::{AllowRule, RuleSource};
        let rule = |tool: &str, specifier: Option<&str>| AllowRule {
            tool: tool.to_owned(),
            specifier: specifier.map(str::to_owned),
            source: RuleSource::UserSettings,
        };
        assert!(tool_name_matches(&[rule("mcp__srv__tool", None)], "mcp__srv__tool"));
        assert!(tool_name_matches(&[rule("mcp__srv", None)], "mcp__srv__tool"));
        assert!(!tool_name_matches(&[rule("mcp__other", None)], "mcp__srv__tool"));
        assert!(tool_name_matches(&[rule("mcp__srv*", None)], "mcp__srv__tool"));
        assert!(!tool_name_matches(&[rule("mcp__srv__tool", Some("x"))], "mcp__srv__tool"));
        assert!(tool_name_matches(&[rule("Read", None)], "Read"));
    }

    #[test]
    fn credential_url_detects_userinfo_passwords() {
        assert!(credential_url("https://user:pass@example.com/x"));
        assert!(credential_url("prefix postgres://admin:abc@db/x"));
        assert!(!credential_url("https://example.com/x"));
        assert!(!credential_url("https://user@example.com/x"));
    }

    #[test]
    fn the_value_scan_is_gated_and_skips_proxy_names() {
        assert!(blanks_value_with("R35_URL", "https://user:secret@example.com/path", true));
        assert!(!blanks_value_with("R35_URL", "https://user:secret@example.com/path", false));
        assert!(!blanks_value_with("R35_BASE_URL_CLEAN", "https://example.com/path", true));
        assert!(!blanks_value_with("HTTPS_PROXY", "http://user:secret@proxy.example:8080", true));
        assert!(!blanks_value_with("GIT_CONFIG_KEY_0", "https://a:b@h/x", true));
        assert!(proxy_or_git_config_name("all_proxy"));
        assert!(proxy_or_git_config_name("GIT_CONFIG_VALUE_2"));
        assert!(!proxy_or_git_config_name("GIT_CONFIG_VALUE_X"));
    }

    #[test]
    fn the_scrub_gate_needs_both_the_arm_and_the_name_gate() {
        assert!(scrub_gate_from(None, Some("true")));
        assert!(scrub_gate_from(Some("1"), None));
        assert!(!scrub_gate_from(Some("0"), Some("true")));
        assert!(!scrub_gate_from(None, None));
        assert!(scrub_enabled_from(None, Some("local-agent")));
        assert!(!scrub_enabled_from(None, Some("sdk-cli")));
        assert!(!scrub_enabled_from(None, None));
        assert!(!scrub_enabled_from(Some("0"), Some("local-agent")));
        assert!(scrub_enabled_from(Some("1"), Some("sdk-cli")));
        assert!(
            !(scrub_enabled_from(None, Some("sdk-cli")) && scrub_gate_from(None, Some("true"))),
            "GITHUB_ACTIONS without oNn must not arm the dynamic names"
        );
        assert!(
            scrub_enabled_from(None, Some("local-agent")) && scrub_gate_from(None, Some("true")),
            "local-agent with GITHUB_ACTIONS arms both gates"
        );
        assert!(scrub_enabled_from(Some("1"), Some("sdk-cli")) && scrub_gate_from(Some("1"), None));
    }

    #[test]
    fn the_explicit_off_test_folds_ascii_case_only() {
        assert!(explicitly_off("0"));
        assert!(explicitly_off(" false "));
        assert!(explicitly_off("OFF"));
        assert!(explicitly_off("No"));
        assert!(!explicitly_off("falſe"));
        assert!(!explicitly_off("1"));
        assert!(!explicitly_off("true"));
        assert!(!explicitly_off(""));
    }

    #[test]
    fn the_pen_names_are_always_on() {
        for name in PEN_ENV_NAMES {
            assert!(blanks_env_name(name), "{name}");
            assert!(blanks_env_name(&format!("INPUT_{name}")), "INPUT_{name}");
        }
        assert!(!blanks_env_name("KUBECONFIG"));
        assert!(!blanks_env_name("TWINE_USERNAME"));
        assert!(!blanks_env_name("GITHUB_TOKEN"));
        assert!(a_nn("CARGO_REGISTRIES_MYREG_TOKEN"));
        assert!(a_nn("R35_PROXY_PASSWORD"));
        assert!(!a_nn("GITHUB_TOKEN"));
        assert!(!a_nn("KUBECONFIG"));
        assert!(!a_nn("TWINE_USERNAME"));
        assert!(!a_nn("OTEL_EXPORTER_OTLP_ENDPOINT"));
    }

    #[test]
    fn the_jxt_names_blank_with_the_input_prefix() {
        assert!(blanks_env_name("INPUT_CLAUDE_CODE_MEMORY_API_TOKEN"));
        assert!(blanks_env_name("INPUT_CLAUDE_CODE_MEMORY_API_BASE_URL"));
        assert!(blanks_env_name("INPUT_CLAUDE_CODE_ARTIFACT_FOO_BASE_URL"));
        assert!(blanks_env_name("INPUT_OTEL_EXPORTER_OTLP_ENDPOINT"));
        assert!(!blanks_env_name("INPUT_ANTHROPIC_API_KEY"));
    }

    #[test]
    fn the_bundle_pair_matches_the_reference_lookahead() {
        assert!(bundle_pair("BUNDLE_BUILD__XX__YY"));
        assert!(bundle_pair("BUNDLE_FOO__"));
        assert!(bundle_pair("INPUT_BUNDLE_foo__"));
        assert!(!bundle_pair("BUNDLE_BUILD__"));
        assert!(!bundle_pair("BUNDLE_BUILD__XX_YY"));
        assert!(!bundle_pair("BUNDLE_BUILD"));
        assert!(bundle_pair("BUNDLE_LOCAL__AB__CD"));
    }

    #[test]
    fn the_git_config_key_exclusion_uses_the_original_name() {
        assert!(!secret_word("GIT_CONFIG_KEY_0"));
        assert!(!secret_word("GIT_CONFIG_KEY_0_SECRET"));
        assert!(secret_word("GIT-CONFIG-KEY-0"));
    }

    #[test]
    fn a_lossily_decoded_env_value_counts_as_set() {
        let lookup = |name: &str| (name == "HP_PLUGIN_NON_UTF8").then(|| "a\u{FFFD}b".to_owned());
        let mut missing = Vec::new();
        assert_eq!(
            expand_env_vars_with("x${HP_PLUGIN_NON_UTF8}y", false, &mut missing, &lookup),
            "xa\u{FFFD}by"
        );
        assert!(missing.is_empty(), "a set variable is not recorded missing");
        assert_eq!(
            expand_env_vars_with(
                "${HP_PLUGIN_NON_UTF8:-http://default}",
                false,
                &mut missing,
                &lookup
            ),
            "a\u{FFFD}b",
            "the value wins over the default"
        );
    }

    #[test]
    fn expand_env_vars_resolves_defaults_and_missing_names() {
        let lookup = |name: &str| match name {
            "PMNV_SET" => Some("value".to_owned()),
            "CLAUDE_CODE_OAUTH_TOKEN" => Some("secret".to_owned()),
            _ => None,
        };
        let mut missing = Vec::new();
        assert_eq!(
            expand_env_vars_with(
                "${PMNV_SET}/${PMNV_UNSET:-fallback}",
                false,
                &mut missing,
                &lookup
            ),
            "value/fallback"
        );
        assert!(missing.is_empty());
        assert_eq!(
            expand_env_vars_with("${PMNV_UNSET}", false, &mut missing, &lookup),
            "${PMNV_UNSET}"
        );
        assert_eq!(missing, vec!["PMNV_UNSET".to_owned()]);
        assert_eq!(expand_env_vars("${PMNV_UNSET}", false, &mut missing, &lookup), "${PMNV_UNSET}");
        assert_eq!(missing, vec!["PMNV_UNSET".to_owned()], "a repeat records the name once");
        assert_eq!(
            expand_env_vars_with("${CLAUDE_CODE_OAUTH_TOKEN}", false, &mut missing, &lookup),
            "",
            "a blanked credential expands to nothing"
        );
        assert_eq!(
            expand_env_vars_with("${CLAUDE_CODE_OAUTH_TOKEN}", true, &mut missing, &lookup),
            ""
        );
        assert_eq!(
            expand_env_vars_with("${NOT A NAME}", false, &mut missing, &lookup),
            "${NOT A NAME}"
        );
        assert_eq!(expand_env_vars_with("$PMNV_SET", false, &mut missing, &lookup), "$PMNV_SET");
        let empty = |_: &str| None;
        let mut missing = Vec::new();
        assert_eq!(
            expand_env_vars_with("${CLAUDE_CODE_OAUTH_TOKEN}", true, &mut missing, &empty),
            ""
        );
        assert_eq!(
            expand_env_vars_with("${CLAUDE_CODE_OAUTH_TOKEN}", false, &mut missing, &empty),
            "${CLAUDE_CODE_OAUTH_TOKEN}"
        );
    }
}
