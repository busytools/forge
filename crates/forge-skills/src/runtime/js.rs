//! The JavaScript string coercions the reference's frontmatter and listing
//! rules depend on.

/// ECMAScript's WhiteSpace + LineTerminator set: unlike Rust's `trim`, it
/// includes U+FEFF and excludes U+0085.
pub(super) fn js_trim(text: &str) -> &str {
    text.trim_matches(js_whitespace)
}

pub(super) fn js_whitespace(character: char) -> bool {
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

/// JS `Number.prototype.toString()` for a finite f64: scientific notation
/// outside `[1e-6, 1e21)` and plain decimal inside it.
pub(super) fn js_float_string(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let scientific = format!("{value:e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return value.to_string();
    };
    let Ok(exponent) = exponent.parse::<i32>() else {
        return value.to_string();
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
            let zeros = usize::try_from(-point).unwrap_or(0);
            format!("0.{}{}", "0".repeat(zeros), digits)
        } else {
            let point = usize::try_from(point).unwrap_or(0);
            if point >= digits.len() {
                format!("{}{}", digits, "0".repeat(point - digits.len()))
            } else {
                format!("{}.{}", &digits[..point], &digits[point..])
            }
        }
    };
    if negative { format!("-{body}") } else { body }
}

/// The UTF-16 length JS `.length` reports.
pub(super) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}
