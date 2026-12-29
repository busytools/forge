//! The reference's status-error sanitizer (`Zl`, backed by `kqr`): a failed
//! server's sentence is redacted against the server config's secret-bearing
//! values before it reaches the status row.
//!
//! Measured 2026-12-08: the connector URL
//! `https://claude.ai/mcp/probe` contributes the path
//! segment `probe`, so `Version negotiation probe timed out after 5000ms`
//! reads `Version negotiation [redacted] timed out after 5000ms`. The same
//! measurement pins the rest of the contract:
//!
//! - the config's URL string is replaced by its origin, and its pathname,
//!   each path segment, the search string, each query parameter name/value,
//!   its username/password, every header value, every env value and its
//!   `authToken` are replaced by `[redacted]`;
//! - values shorter than four characters are skipped;
//! - matches are case-insensitive and applied longest first (an overlapping
//!   shorter match never overrides the longer one's replacement);
//! - the reference does NOT apply the neighbouring `nh`/`ma` scrub here: a
//!   measured sentence carrying `token=abc12345`, `password: hunter2xyz`,
//!   `Authorization: Bearer abcdefgh12345678` and `x-api-key=key12345678`
//!   keeps every one of them, and a header value `probe` redacts inside
//!   `xprobex` (no word boundary). Those patterns and the word-boundary flag
//!   belong to the reference's other scrub surfaces, not the status row.
//!
//! The reference also percent-decodes and Unicode-normalizes the sentence and
//! each value before matching, and skips a value that reads as a credential
//! key name; none of that is reachable on the measured ASCII arms, so this
//! crate matches the raw strings. The config's schema drops `authToken` for
//! every transport this crate models (`ws-ide` carries it in the reference and
//! is not modelled here), so the field is carried here for completeness only.

use fancy_regex::Regex;

/// The replacement the reference writes over a matched value.
const REDACTED: &str = "[redacted]";

/// Values shorter than this are skipped (`Le`: `mn.length < 4`).
const MIN_VALUE_LEN: usize = 4;

/// The server-config values a status-error sentence is redacted against.
#[derive(Default)]
pub struct RedactionSource<'a> {
    /// The config's `url`; its parts are redacted.
    pub url: Option<&'a str>,
    /// The config's `type` as written (the base-URL fallback when the url has
    /// no origin).
    pub kind: Option<&'a str>,
    /// The config's header values.
    pub headers: Vec<&'a str>,
    /// The config's env values.
    pub env: Vec<&'a str>,
    /// The config's `authToken`.
    pub auth_token: Option<&'a str>,
}

/// One redaction: the value to match and what replaces it.
struct Entry {
    value: String,
    replacement: String,
}

/// `Zl(name, config, text)`: redact `text` against the server's config.
pub fn sanitize_status_error(source: &RedactionSource<'_>, text: &str) -> String {
    let mut entries = Vec::new();
    collect(source, &mut entries);
    apply(text, &entries)
}

fn collect(source: &RedactionSource<'_>, entries: &mut Vec<Entry>) {
    let replacement = base_replacement(source);
    if let Some(url) = source.url {
        // `Be`: the raw string first, then each parsed URL part. The guard in
        // `push_entry` drops the origin/host/hostname entries, whose
        // replacement contains them.
        push_entry(url, &replacement, entries);
        if let Ok(parsed) = reqwest::Url::parse(url) {
            let origin = parsed.origin().ascii_serialization();
            if origin != "null" {
                push_entry(&origin, &replacement, entries);
            }
            if let Some(host) = parsed.host_str() {
                push_entry(host, &replacement, entries);
                let bare = host.trim_start_matches('[').trim_end_matches(']');
                if bare != host {
                    push_entry(bare, &replacement, entries);
                }
            }
            push_guarded(parsed.path(), &replacement, entries);
            for segment in parsed.path().split('/') {
                push_guarded(segment, &replacement, entries);
            }
            if let Some(query) = parsed.query() {
                push_guarded(&format!("?{query}"), &replacement, entries);
                for (name, value) in parsed.query_pairs() {
                    push_guarded(&name, &replacement, entries);
                    push_guarded(&value, &replacement, entries);
                }
                for part in query.split('&') {
                    match part.split_once('=') {
                        Some((name, value)) => {
                            push_guarded(name, &replacement, entries);
                            push_guarded(value, &replacement, entries);
                        }
                        None => push_guarded(part, &replacement, entries),
                    }
                }
            }
            if !parsed.username().is_empty() {
                push_guarded(parsed.username(), &replacement, entries);
            }
            if let Some(password) = parsed.password() {
                push_guarded(password, &replacement, entries);
            }
        }
    }
    for value in source.headers.iter().chain(source.env.iter()) {
        push_value(value, &replacement, entries);
    }
    if let Some(token) = source.auth_token {
        push_value(token, &replacement, entries);
    }
}

/// The replacement for the whole URL: its origin, else the config's transport
/// type (`Men` falling back to `w9`).
fn base_replacement(source: &RedactionSource<'_>) -> String {
    if let Some(url) = source.url
        && let Ok(parsed) = reqwest::Url::parse(url)
    {
        let origin = parsed.origin().ascii_serialization();
        if origin != "null" {
            return origin;
        }
    }
    source.kind.unwrap_or("unknown").to_owned()
}

/// `Le`: add a value with its replacement, skipping short values and a value
/// the replacement already contains.
fn push_entry(value: &str, replacement: &str, entries: &mut Vec<Entry>) {
    if value.chars().count() < MIN_VALUE_LEN {
        return;
    }
    if replacement != REDACTED && replacement.contains(value) {
        return;
    }
    entries.push(Entry { value: value.to_owned(), replacement: replacement.to_owned() });
}

/// `He`: add a value as `[redacted]` unless the base URL already contains it.
fn push_guarded(value: &str, guard: &str, entries: &mut Vec<Entry>) {
    if value.is_empty() || guard.contains(value) {
        return;
    }
    push_entry(value, REDACTED, entries);
}

/// `Ue`: the value, its `+`/space spellings, and each whitespace token.
fn push_value(value: &str, guard: &str, entries: &mut Vec<Entry>) {
    if value.is_empty() {
        return;
    }
    push_guarded(value, guard, entries);
    let spaced = value.replace('+', " ");
    let plussed = value.replace(' ', "+");
    if value.contains('+') {
        push_guarded(&spaced, guard, entries);
    }
    if value.contains(' ') {
        push_guarded(&plussed, guard, entries);
    }
    for variant in [value, spaced.as_str()] {
        let parts: Vec<&str> = variant.split_whitespace().collect();
        if parts.len() > 1 {
            for part in parts {
                push_guarded(part, guard, entries);
            }
        }
    }
}

/// One match's span in the sentence and the replacement that covers it.
struct Span<'a> {
    start: usize,
    end: usize,
    replacement: &'a str,
}

fn apply(text: &str, entries: &[Entry]) -> String {
    if entries.is_empty() {
        return text.to_owned();
    }
    // Longest first; the stable sort keeps duplicate values in insertion
    // order, and the first one (the reference's `Map`) wins.
    let mut ordered: Vec<&Entry> = entries.iter().collect();
    ordered.sort_by_key(|entry| std::cmp::Reverse(entry.value.chars().count()));
    let mut seen = std::collections::HashSet::new();
    let mut spans: Vec<Span<'_>> = Vec::new();
    for entry in ordered {
        if !seen.insert(entry.value.as_str()) {
            continue;
        }
        let pattern = format!("(?i){}", regex::escape(&entry.value));
        let Ok(regex) = Regex::new(&pattern) else {
            continue;
        };
        // The reference re-searches from one character past each match, so
        // overlapping occurrences are all found; the merge below keeps the
        // longest replacement over an overlapping shorter one.
        let mut start = 0;
        while start <= text.len() {
            let Ok(Some(found)) = regex.find_from_pos(text, start) else {
                break;
            };
            spans.push(Span {
                start: found.start(),
                end: found.end(),
                replacement: &entry.replacement,
            });
            start = next_boundary(text, found.start() + 1);
        }
    }
    if spans.is_empty() {
        return text.to_owned();
    }
    // Left to right, longest first at the same start; an overlapping later
    // span extends the earlier one without changing its replacement.
    spans.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    let mut merged: Vec<Span<'_>> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start < last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for span in merged {
        out.push_str(&text[cursor..span.start]);
        out.push_str(span.replacement);
        cursor = span.end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn next_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source<'a>(url: Option<&'a str>, kind: &'a str) -> RedactionSource<'a> {
        RedactionSource { url, kind: Some(kind), ..RedactionSource::default() }
    }

    /// The measured case: the connector's path segment `probe` is redacted.
    #[test]
    fn a_url_path_segment_is_redacted() {
        let source = source(Some("https://claude.ai/mcp/probe"), "http");
        assert_eq!(
            sanitize_status_error(&source, "Version negotiation probe timed out after 5000ms"),
            "Version negotiation [redacted] timed out after 5000ms"
        );
    }

    /// The measured URL arm: the whole URL becomes its origin and a standalone
    /// path segment becomes `[redacted]`.
    #[test]
    fn the_url_is_replaced_by_its_origin() {
        let source = source(Some("https://claude.ai/mcp/probe"), "http");
        assert_eq!(
            sanitize_status_error(
                &source,
                "Error POSTing to endpoint: \"https://claude.ai/mcp/probe probe\""
            ),
            "Error POSTing to endpoint: \"https://claude.ai [redacted]\""
        );
    }

    /// The measured header arm: case-insensitive substring matching, with no
    /// word boundary.
    #[test]
    fn header_values_redact_inside_longer_words() {
        let source = RedactionSource {
            url: Some("https://claude.ai/mcp/probe"),
            kind: Some("http"),
            headers: vec!["probe", "abcd"],
            ..RedactionSource::default()
        };
        assert_eq!(
            sanitize_status_error(&source, "xprobex probe PROBE abcd abc"),
            "x[redacted]x [redacted] [redacted] [redacted] abc"
        );
    }

    /// The measured env arm and the four-character floor.
    #[test]
    fn env_values_redact_and_short_values_are_skipped() {
        let source = RedactionSource {
            kind: Some("stdio"),
            env: vec!["env-secret-value", "abc"],
            ..RedactionSource::default()
        };
        assert_eq!(
            sanitize_status_error(&source, "env is env-secret-value and probe and abc"),
            "env is [redacted] and probe and abc"
        );
    }

    /// The measured credential patterns are NOT part of the row's scrub.
    #[test]
    fn credential_assignments_are_left_alone() {
        let source = source(Some("https://claude.ai/mcp/probe"), "http");
        let text = "token=abc12345 password: hunter2xyz Authorization: Bearer abcdefgh12345678 x-api-key=key12345678";
        assert_eq!(sanitize_status_error(&source, text), text);
    }

    /// No config values: the sentence is unchanged.
    #[test]
    fn an_empty_source_leaves_the_sentence_alone() {
        let source = RedactionSource::default();
        assert_eq!(
            sanitize_status_error(&source, "Version negotiation probe timed out after 5000ms"),
            "Version negotiation probe timed out after 5000ms"
        );
    }

    /// The query string and its parameter values are redacted; a three-letter
    /// parameter name is below the floor.
    #[test]
    fn query_parameters_are_redacted() {
        let source = source(Some("https://claude.ai/mcp/probe?org=probe-org"), "http");
        assert_eq!(
            sanitize_status_error(&source, "org probe-org ?org=probe-org"),
            "org [redacted] [redacted]"
        );
    }
}
