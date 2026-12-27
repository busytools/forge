//! `Glob` and `Grep`: file pattern matching and content search.
//!
//! The module owns both tools' descriptions, schemas, validation, execution
//! and result formatting; the connector keeps the permission gate
//! ([`FileHost::search_gate`]), the read deny filter
//! ([`FileHost::read_deny_matches`]), the env reads and the working
//! directory.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, Value, json};

use super::{
    FileGate, FileHost, FileOutcome, FileResult, js_boolean_string, js_numeric_string,
    node_et_spelling, node_normalized_display, resolve_path, search_root_defense_skip,
    wrap_tool_error,
};
use crate::native::{NativeInvalid, NativeTool};

/// The Glob tool's advertisement: its captured name, description and input
/// schema.
pub fn glob_tool() -> NativeTool {
    NativeTool {
        name: "Glob".to_owned(),
        description: GLOB_DESCRIPTION.to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "pattern": {
                    "description": "The glob pattern to match files against",
                    "type": "string"
                },
                "path": {
                    "description": "The directory to search in. If not specified, the current working directory will be used. IMPORTANT: Omit this field to use the default directory. DO NOT enter \"undefined\" or \"null\" - simply omit it for the default behavior. Must be a valid directory path if provided.",
                    "type": "string"
                }
            },
            "required": [
                "pattern"
            ],
            "additionalProperties": false
        }),
    }
}

const GLOB_DESCRIPTION: &str = "Fast file pattern matching. Supports glob patterns like \"**/*.js\" or \"src/**/*.ts\". Returns matching file paths sorted by modification time.";

/// The Grep tool's advertisement: its captured name, description and input
/// schema.
pub fn grep_tool() -> NativeTool {
    NativeTool {
        name: "Grep".to_owned(),
        description: GREP_DESCRIPTION.to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "pattern": {
                    "description": "The regular expression pattern to search for in file contents",
                    "type": "string"
                },
                "path": {
                    "description": "File or directory to search in (rg PATH). Defaults to current working directory.",
                    "type": "string"
                },
                "glob": {
                    "description": "Glob pattern to filter files (e.g. \"*.js\", \"*.{ts,tsx}\") - maps to rg --glob",
                    "type": "string"
                },
                "output_mode": {
                    "description": "Output mode: \"content\" shows matching lines (supports -A/-B/-C context, -n line numbers, head_limit), \"files_with_matches\" shows file paths (supports head_limit), \"count\" shows match counts (supports head_limit). Defaults to \"files_with_matches\".",
                    "type": "string",
                    "enum": [
                        "content",
                        "files_with_matches",
                        "count"
                    ]
                },
                "-B": {
                    "description": "Number of lines to show before each match (rg -B). Requires output_mode: \"content\", ignored otherwise.",
                    "type": "number"
                },
                "-A": {
                    "description": "Number of lines to show after each match (rg -A). Requires output_mode: \"content\", ignored otherwise.",
                    "type": "number"
                },
                "-C": {
                    "description": "Alias for context.",
                    "type": "number"
                },
                "context": {
                    "description": "Number of lines to show before and after each match (rg -C). Requires output_mode: \"content\", ignored otherwise.",
                    "type": "number"
                },
                "-n": {
                    "description": "Show line numbers in output (rg -n). Requires output_mode: \"content\", ignored otherwise. Defaults to true.",
                    "type": "boolean"
                },
                "-i": {
                    "description": "Case insensitive search (rg -i)",
                    "type": "boolean"
                },
                "-o": {
                    "description": "Print only the matched (non-empty) parts of each matching line, one match per output line (rg -o / --only-matching). Requires output_mode: \"content\", ignored otherwise. Defaults to false.",
                    "type": "boolean"
                },
                "type": {
                    "description": "File type to search (rg --type). Common types: js, py, rust, go, java, etc. More efficient than include for standard file types.",
                    "type": "string"
                },
                "head_limit": {
                    "description": "Limit output to first N lines/entries, equivalent to \"| head -N\". Works across all output modes: content (limits output lines), files_with_matches (limits file paths), count (limits count entries). Defaults to 250 when unspecified. Pass 0 for unlimited (use sparingly \u{2014} large result sets waste context).",
                    "type": "number"
                },
                "offset": {
                    "description": "Skip first N lines/entries before applying head_limit, equivalent to \"| tail -n +N | head -N\". Works across all output modes. Defaults to 0.",
                    "type": "number"
                },
                "multiline": {
                    "description": "Enable multiline mode where . matches newlines and patterns can span lines (rg -U --multiline-dotall). Default: false.",
                    "type": "boolean"
                }
            },
            "required": [
                "pattern"
            ],
            "additionalProperties": false
        }),
    }
}

const GREP_DESCRIPTION: &str = "Content search built on ripgrep. Prefer this over `grep`/`rg` via Bash \u{2014} results integrate with the permission UI and file links.\n\n- Full regex syntax (e.g. \"log.*Error\", \"function\\s+\\w+\"). Ripgrep, not grep \u{2014} escape literal braces (`interface\\{\\}`).\n- Filter with `glob` (e.g. \"**/*.tsx\") or `type` (e.g. \"js\", \"py\", \"rust\").\n- `output_mode`: \"content\" (matching lines), \"files_with_matches\" (paths only, default), or \"count\".\n- `multiline: true` for patterns that span lines.";

/// The accepted input properties of the Glob and Grep schemas: the static
/// strict set, identical to the advertised schema's property names.
const GLOB_FIELDS: &[&str] = &["pattern", "path"];
const GREP_FIELDS: &[&str] = &[
    "pattern",
    "path",
    "glob",
    "output_mode",
    "-B",
    "-A",
    "-C",
    "context",
    "-n",
    "-i",
    "-o",
    "type",
    "head_limit",
    "offset",
    "multiline",
];

/// The Glob and Grep input schemas: strict zod objects. Grep's `GA` wrappers
/// coerce an exact `"true"`/`"false"` string and its `p0` wrappers a numeric
/// string; every other value of a declared type is the schema's type issue,
/// and a key the schema does not declare is the unrecognized-key issue.
/// Measured 2026-12-01: the message leads with the unexpected keys, while the
/// issue array keeps the schema's property order and puts the
/// unrecognized-keys entry last.
pub fn validate_search(name: &str, input: &Value) -> Option<NativeInvalid> {
    enum Field {
        RequiredString,
        OptionalString,
        Number,
        Boolean,
        Enum(&'static [&'static str]),
    }
    let Value::Object(fields) = input else {
        return None;
    };
    let (schema, accepted): (&[(&str, Field)], &[&str]) = match name {
        "Glob" => {
            (&[("pattern", Field::RequiredString), ("path", Field::OptionalString)], GLOB_FIELDS)
        }
        "Grep" => (
            &[
                ("pattern", Field::RequiredString),
                ("path", Field::OptionalString),
                ("glob", Field::OptionalString),
                ("output_mode", Field::Enum(&["content", "files_with_matches", "count"])),
                ("-B", Field::Number),
                ("-A", Field::Number),
                ("-C", Field::Number),
                ("context", Field::Number),
                ("-n", Field::Boolean),
                ("-i", Field::Boolean),
                ("-o", Field::Boolean),
                ("type", Field::OptionalString),
                ("head_limit", Field::Number),
                ("offset", Field::Number),
                ("multiline", Field::Boolean),
            ],
            GREP_FIELDS,
        ),
        _ => return None,
    };
    let mut details: Vec<Value> = Vec::new();
    let mut type_lines: Vec<String> = Vec::new();
    for (field, kind) in schema {
        let value = fields.get(*field);
        let (expected, fails) = match kind {
            Field::RequiredString => ("string", !matches!(value, Some(Value::String(_)))),
            Field::OptionalString => ("string", value.is_some_and(|value| !value.is_string())),
            // `p0` coerces a numeric string and passes anything else to the
            // number schema.
            Field::Number => (
                "number",
                value.is_some_and(|value| {
                    !value.is_number()
                        && value.as_str().is_none_or(|text| js_numeric_string(text).is_none())
                }),
            ),
            // `GA` coerces only the exact strings `"true"` and `"false"`.
            Field::Boolean => (
                "boolean",
                value.is_some_and(|value| {
                    !value.is_boolean() && !matches!(value.as_str(), Some("true" | "false"))
                }),
            ),
            Field::Enum(values) => {
                if let Some(value) = value
                    && !value.as_str().is_some_and(|text| values.contains(&text))
                {
                    details.push(json!({
                        "code": "invalid_value",
                        "values": values,
                        "path": [field],
                        "message": "Invalid input",
                    }));
                }
                continue;
            }
        };
        if fails {
            type_lines.push(format!(
                "The parameter `{field}` type is expected as `{expected}` but provided as `unknown`"
            ));
            details.push(json!({
                "expected": expected,
                "code": "invalid_type",
                "path": [field],
                "message": "Invalid input",
            }));
        }
    }
    let unrecognized = unexpected_search_parameters(fields, accepted);
    let mut lines: Vec<String> = unrecognized
        .iter()
        .map(|key| format!("An unexpected parameter `{key}` was provided"))
        .collect();
    lines.extend(type_lines);
    if !unrecognized.is_empty() {
        details.push(json!({
            "code": "unrecognized_keys",
            "keys": unrecognized,
            "path": [],
            "message": "Invalid input",
        }));
    }
    if lines.is_empty() && details.is_empty() {
        return None;
    }
    let pretty = serde_json::to_string_pretty(&Value::Array(details)).unwrap_or_default();
    let tool_use_result = format!("InputValidationError: {pretty}");
    let content = if lines.is_empty() {
        format!("<tool_use_error>InputValidationError: {pretty}</tool_use_error>")
    } else {
        let plural = if lines.len() > 1 { "issues" } else { "issue" };
        format!(
            "<tool_use_error>InputValidationError: {name} failed due to the following {plural}:\n{}</tool_use_error>",
            lines.join("\n")
        )
    };
    Some(NativeInvalid { content, tool_use_result })
}

/// The input's keys the accepted field list does not declare, in input order.
fn unexpected_search_parameters(fields: &Map<String, Value>, accepted: &[&str]) -> Vec<String> {
    fields.keys().filter(|key| !accepted.iter().any(|entry| entry == *key)).cloned().collect()
}

/// The VCS directories the reference's Grep excludes: its ripgrep invocation
/// passes `--glob !<dir>` for each.
const GREP_WALK_SKIP: &[&str] = &[".git", ".svn", ".hg", ".bzr", ".jj", ".sl"];

/// The reference's Glob env boolean: `De(process.env.<name> || "true")` -
/// an unset or empty variable takes the default `"true"`, then the string is
/// trimmed and lowercased against `1`, `true`, `yes`, `on` (measured
/// 2026-12-22, hp-glob-ignore-hidden-env-probe).
fn glob_env_flag(name: &str, host: &dyn FileHost) -> bool {
    let raw = host.env_value(name).unwrap_or_default();
    let value = if raw.is_empty() { "true" } else { raw.as_str() };
    js_boolean_string(value)
}

/// Whether this host is WSL, which moves the reference's default ripgrep
/// timeout from 20 to 60 seconds.
fn is_wsl() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some()
}

/// The ripgrep timeout sentence Glob and Grep answer when a search times out
/// with no collected output. The reference formats the platform default here
/// (`wsl ? 60 : 20`), not the configured timeout.
fn ripgrep_timeout_message(wsl: bool) -> String {
    let seconds = if wsl { 60 } else { 20 };
    format!(
        "Ripgrep search timed out after {seconds} seconds. The search may have matched files but did not complete in time. Try searching a more specific path or pattern."
    )
}

/// Whether an expired ripgrep deadline answers the timeout error. The
/// reference's helper raises the error only when no output was produced, so
/// matches collected before expiry come back as the partial result.
fn grep_timeout_is_error(expired: bool, collected: bool) -> bool {
    expired && !collected
}

/// The reference's Glob timeout read: `CLAUDE_CODE_GLOB_TIMEOUT_SECONDS`
/// through the env int schema (`lc`, min 1), in seconds; an absent or
/// out-of-range value falls back to the 20-second default (60 under WSL).
fn glob_timeout_seconds_from(raw: Option<f64>, wsl: bool) -> f64 {
    match raw.filter(|seconds| *seconds >= 1.0) {
        Some(seconds) => seconds,
        None if wsl => 60.0,
        None => 20.0,
    }
}

fn glob_timeout(host: &dyn FileHost) -> Duration {
    let seconds =
        glob_timeout_seconds_from(host.env_number("CLAUDE_CODE_GLOB_TIMEOUT_SECONDS"), is_wsl());
    // Clamp before the duration constructor: a model-supplied environment
    // cannot make `Duration::from_secs_f64` overflow.
    Duration::from_secs_f64(seconds.clamp(1.0, 86_400.0))
}

/// The Glob walk under `root` for `pattern`: the reference's `rg --files
/// --null --glob <pattern> --sort=modified`, passing `--hidden` when
/// `CLAUDE_CODE_GLOB_HIDDEN` parses true and `--no-ignore` when
/// `CLAUDE_CODE_GLOB_NO_IGNORE` parses true (both default true). The ignore
/// crate's walker is ripgrep's, so its ignore/hidden filters and glob
/// whitelist overrides (which let a positive pattern override them for a
/// matching file) match the reference; the port's [`GlobMatcher`] still
/// decides the final list. `.git` files are listed under the default
/// `--hidden`.
fn walk_files_matching_until(
    root: &Path,
    pattern: &str,
    out: &mut Vec<String>,
    deadline: Option<Instant>,
    host: &dyn FileHost,
) -> bool {
    let hidden = glob_env_flag("CLAUDE_CODE_GLOB_HIDDEN", host);
    let no_ignore = glob_env_flag("CLAUDE_CODE_GLOB_NO_IGNORE", host);
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(!hidden)
        .follow_links(false)
        .ignore(!no_ignore)
        .git_ignore(!no_ignore)
        .git_global(!no_ignore)
        .git_exclude(!no_ignore)
        .parents(!no_ignore);
    if !no_ignore {
        // ripgrep reads `.rgignore` above every other ignore source.
        builder.add_custom_ignore_filename(".rgignore");
    }
    if !hidden || !no_ignore {
        let mut overrides = ignore::overrides::OverrideBuilder::new(root);
        let mut any = false;
        for entry in split_glob_list(pattern) {
            if overrides.add(entry).is_ok() {
                any = true;
            }
        }
        if any && let Ok(overrides) = overrides.build() {
            builder.overrides(overrides);
        }
    }
    let mut timed_out = false;
    for result in builder.build() {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            timed_out = true;
            break;
        }
        let Ok(entry) = result else {
            continue;
        };
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        if relative.as_os_str().is_empty() {
            continue;
        }
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    timed_out
}

/// The Grep walk: the reference's ripgrep walk honours the standard ignore
/// stack (`.ignore`, `.gitignore` inside a git repository, and `.rgignore`,
/// which takes precedence) while still listing hidden files (`--hidden`), and
/// skips every VCS directory its `--glob !<dir>` arguments exclude. Bounded by
/// the ripgrep timeout deadline; returns true when the deadline stopped the
/// walk early, leaving files already collected in `out`. An unreadable
/// directory is skipped silently, as ripgrep does.
fn walk_files_grep(root: &Path, out: &mut Vec<String>, deadline: Option<Instant>) -> bool {
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .follow_links(false)
        .ignore(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .filter_entry(|entry| {
            entry.depth() == 0
                || !GREP_WALK_SKIP.contains(&entry.file_name().to_string_lossy().as_ref())
        });
    // ripgrep reads `.rgignore` above every other ignore source.
    builder.add_custom_ignore_filename(".rgignore");
    let mut timed_out = false;
    for result in builder.build() {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            timed_out = true;
            break;
        }
        let Ok(entry) = result else {
            continue;
        };
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        if relative.as_os_str().is_empty() {
            continue;
        }
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    timed_out
}

/// The bundled ripgrep's `--type` table (`rg --type-list`, 14.1.1), embedded
/// verbatim so `type` names resolve exactly as the reference's `rg` does.
const RG_TYPES: &str = include_str!("rg-types.txt");

/// The `--type` patterns for a kind, or `None` when ripgrep does not know it.
fn rg_type_patterns(kind: &str) -> Option<Vec<&'static str>> {
    RG_TYPES.lines().find_map(|line| {
        let (name, patterns) = line.split_once(": ")?;
        (name == kind).then(|| patterns.split(", ").collect())
    })
}

/// The reference's rejection envelope: rg refused the pattern, glob, or file
/// type without searching, and the tool result leads with this sentence
/// before rg's own diagnostic. Copied byte for byte from the reference.
const SEARCH_FAILED_REJECTED: &str =
    "Search failed \u{2014} ripgrep rejected the pattern, glob, or file type without searching:";

/// A rejected search's message: the reference's sentence, a newline, then
/// rg's diagnostic.
fn search_failed(diagnostic: &str) -> String {
    format!("{SEARCH_FAILED_REJECTED}\n{diagnostic}")
}

/// rg's own PCRE2 suggestion: when its Rust regex engine rejects a pattern
/// for a feature PCRE2 can handle, the diagnostic gains this trailing
/// paragraph. The condition and the text are rg 14.1.1's `suggest_pcre2`,
/// with the `pcre2` feature enabled as the reference ships it.
fn suggest_pcre2(diagnostic: String) -> String {
    if !diagnostic.contains("backreferences") && !diagnostic.contains("look-around") {
        return diagnostic;
    }
    format!(
        "{diagnostic}\n\nConsider enabling PCRE2 with the --pcre2 flag, which can handle backreferences\nand look-around."
    )
}

/// One match token of a compiled glob.
enum GlobToken {
    /// A literal character.
    Literal(char),
    /// `?`: one byte inside a path component.
    AnyChar,
    /// `*`: a run inside a path component.
    Star,
    /// `**` alone in a component: zero or more whole components. Parsing
    /// consumes the `/` that follows it.
    DoubleStar,
    /// `[...]`: one byte in, or outside when negated, the class.
    Class { negated: bool, ranges: Vec<(char, char)> },
}

/// One expanded alternative of one glob entry.
struct GlobRule {
    tokens: Vec<GlobToken>,
    /// A pattern with a `/` matches the whole relative path; a pattern
    /// without one matches the file name at any depth, as rg does.
    whole_path: bool,
    /// A leading `!` excludes what the pattern matches.
    negated: bool,
}

/// Splits a glob input the way the reference passes it to rg: whitespace
/// separates entries, and a top-level comma separates entries too. A comma
/// inside a brace list or a character class, or one escaped, stays in its
/// entry; an unclosed group keeps the rest of the token whole so the parser's
/// error names the entry as it was given.
fn split_glob_list(pattern: &str) -> Vec<&str> {
    let mut entries = Vec::new();
    for token in pattern.split_whitespace() {
        let mut start = 0usize;
        let mut depth = 0usize;
        let mut in_class = false;
        let mut escaped = false;
        for (offset, character) in token.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match character {
                '\\' => escaped = true,
                '[' if !in_class => in_class = true,
                ']' if in_class => in_class = false,
                '{' if !in_class => depth += 1,
                '}' if !in_class => depth = depth.saturating_sub(1),
                ',' if !in_class && depth == 0 => {
                    let entry = &token[start..offset];
                    if !entry.is_empty() {
                        entries.push(entry);
                    }
                    start = offset + 1;
                }
                _ => {}
            }
        }
        let entry = &token[start..];
        if !entry.is_empty() {
            entries.push(entry);
        }
    }
    entries
}

/// The index after the `]` closing the class that starts at `open`, or the
/// end of the pattern when it is unclosed (the token parser reports that).
fn skip_glob_class(characters: &[char], open: usize) -> usize {
    let mut index = open + 1;
    if matches!(characters.get(index), Some(&'!' | &'^')) {
        index += 1;
    }
    while index < characters.len() {
        match characters[index] {
            '\\' => index += 2,
            ']' => return index + 1,
            _ => index += 1,
        }
    }
    characters.len()
}

/// Parses the `{...}` group that starts at `open` into its alternatives and
/// returns the index of the closing `}`, or rg's parse error. A `{` inside
/// the group is rg's nested-alternate rejection, and a comma inside a
/// character class stays in its alternative.
fn parse_glob_alternates(characters: &[char], open: usize) -> Result<(usize, Vec<String>), String> {
    let mut alternatives = Vec::new();
    let mut current = String::new();
    let mut index = open + 1;
    while index < characters.len() {
        match characters[index] {
            '\\' => {
                current.push('\\');
                if let Some(&escaped) = characters.get(index + 1) {
                    current.push(escaped);
                }
                index += 2;
            }
            '[' => {
                let next = skip_glob_class(characters, index);
                current.extend(&characters[index..next]);
                index = next;
            }
            '{' => return Err("nested alternate groups are not allowed".to_owned()),
            ',' => {
                alternatives.push(std::mem::take(&mut current));
                index += 1;
            }
            '}' => {
                alternatives.push(current);
                return Ok((index, alternatives));
            }
            character => {
                current.push(character);
                index += 1;
            }
        }
    }
    Err("unclosed alternate group; missing '}' (maybe escape '{' with '[{]'?)".to_owned())
}

/// Expands every `{a,b}` group into a concrete pattern, as rg does: sibling
/// groups form a cartesian product, while a group nested inside another is
/// refused. The pattern is walked once and the product is built iteratively,
/// so a long chain of sibling groups costs no recursion depth.
fn expand_glob_braces(pattern: &str, out: &mut Vec<String>) -> Result<(), String> {
    let characters: Vec<char> = pattern.chars().collect();
    let mut sections: Vec<Vec<String>> = Vec::new();
    let mut literal = String::new();
    let mut index = 0usize;
    while index < characters.len() {
        match characters[index] {
            '\\' => {
                literal.push('\\');
                if let Some(&escaped) = characters.get(index + 1) {
                    literal.push(escaped);
                }
                index += 2;
            }
            '[' => {
                let next = skip_glob_class(&characters, index);
                literal.extend(&characters[index..next]);
                index = next;
            }
            '{' => {
                if !literal.is_empty() {
                    sections.push(vec![std::mem::take(&mut literal)]);
                }
                let (close, alternatives) = parse_glob_alternates(&characters, index)?;
                sections.push(alternatives);
                index = close + 1;
            }
            '}' => {
                return Err("unopened alternate group; missing '{' (maybe escape '}' with '[}]'?)"
                    .to_owned());
            }
            character => {
                literal.push(character);
                index += 1;
            }
        }
    }
    if !literal.is_empty() {
        sections.push(vec![literal]);
    }
    if sections.is_empty() {
        out.push(String::new());
        return Ok(());
    }
    let mut expanded = vec![String::new()];
    for section in sections {
        let mut next = Vec::with_capacity(expanded.len().saturating_mul(section.len()));
        for prefix in &expanded {
            for part in &section {
                next.push(format!("{prefix}{part}"));
            }
        }
        expanded = next;
    }
    out.extend(expanded);
    Ok(())
}

/// Parses one expanded pattern into tokens.
fn parse_glob_tokens(pattern: &str) -> Result<Vec<GlobToken>, String> {
    let characters: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < characters.len() {
        match characters[index] {
            '\\' => {
                let Some(&literal) = characters.get(index + 1) else {
                    return Err("dangling '\\'".to_owned());
                };
                tokens.push(GlobToken::Literal(literal));
                index += 2;
            }
            '*' => {
                let star_start = index;
                while characters.get(index) == Some(&'*') {
                    index += 1;
                }
                let star_count = index - star_start;
                let component_start = star_start == 0 || characters[star_start - 1] == '/';
                let followed_by_slash = characters.get(index) == Some(&'/');
                if star_count == 2
                    && component_start
                    && (followed_by_slash || index == characters.len())
                {
                    tokens.push(GlobToken::DoubleStar);
                    if followed_by_slash {
                        index += 1;
                    }
                } else {
                    tokens.push(GlobToken::Star);
                }
            }
            '?' => {
                tokens.push(GlobToken::AnyChar);
                index += 1;
            }
            '[' => {
                let (class, next) = parse_glob_class(&characters, index)?;
                tokens.push(class);
                index = next;
            }
            other => {
                tokens.push(GlobToken::Literal(other));
                index += 1;
            }
        }
    }
    Ok(tokens)
}

/// Parses the `[...]` class that starts at `open`.
fn parse_glob_class(characters: &[char], open: usize) -> Result<(GlobToken, usize), String> {
    let mut index = open + 1;
    let mut negated = false;
    if matches!(characters.get(index), Some(&'!' | &'^')) {
        negated = true;
        index += 1;
    }
    let mut ranges = Vec::new();
    let mut first = true;
    while index < characters.len() {
        if characters[index] == ']' {
            if !first {
                return Ok((GlobToken::Class { negated, ranges }, index + 1));
            }
            // A `]` in the first position is a literal member.
            ranges.push((']', ']'));
            first = false;
            index += 1;
            continue;
        }
        let low = match characters[index] {
            '\\' => {
                let Some(&escaped) = characters.get(index + 1) else {
                    return Err("dangling '\\'".to_owned());
                };
                index += 2;
                escaped
            }
            character => {
                index += 1;
                character
            }
        };
        first = false;
        if characters.get(index) == Some(&'-')
            && characters.get(index + 1).is_some_and(|next| *next != ']')
        {
            let high = match characters[index + 1] {
                '\\' => {
                    let Some(&escaped) = characters.get(index + 2) else {
                        return Err("dangling '\\'".to_owned());
                    };
                    index += 3;
                    escaped
                }
                character => {
                    index += 2;
                    character
                }
            };
            if low > high {
                return Err(format!("invalid range; '{low}' > '{high}'"));
            }
            ranges.push((low, high));
        } else {
            ranges.push((low, low));
        }
    }
    Err("unclosed character class; missing ']'".to_owned())
}

/// Whether a character class accepts a byte, as globset compiles it: every
/// member is escaped into the byte regex as its UTF-8 bytes, so a member
/// contributes one single-byte alternative per byte, and a range spans its
/// bounds' last and first bytes with their other bytes as single alternatives.
fn glob_class_accepts(byte: u8, ranges: &[(char, char)]) -> bool {
    ranges.iter().any(|(low, high)| {
        let mut low_buffer = [0u8; 4];
        let low = low.encode_utf8(&mut low_buffer).as_bytes();
        let mut high_buffer = [0u8; 4];
        let high = high.encode_utf8(&mut high_buffer).as_bytes();
        if low == high {
            low.contains(&byte)
        } else {
            low[..low.len() - 1].contains(&byte)
                || high[1..].contains(&byte)
                || (low[low.len() - 1]..=high[0]).contains(&byte)
        }
    })
}

/// A token match over the `/`-separated bytes of a path.
///
/// Memoised on (token index, path index): each pair is decided once, so a
/// star-alternating pattern is O(pattern length * path length) instead of
/// exponential. The memo bounds the work; the reference applies no pattern
/// length cap, so neither does the matcher.
fn glob_tokens_match(
    tokens: &[GlobToken],
    path: &[u8],
    ti: usize,
    si: usize,
    memo: &mut std::collections::HashMap<(usize, usize), bool>,
) -> bool {
    if let Some(decided) = memo.get(&(ti, si)) {
        return *decided;
    }
    let decided = if ti == tokens.len() {
        si == path.len()
    } else {
        match &tokens[ti] {
            GlobToken::Literal(expected) => {
                let mut buffer = [0u8; 4];
                let bytes = expected.encode_utf8(&mut buffer).as_bytes();
                path.len() >= si + bytes.len()
                    && &path[si..si + bytes.len()] == bytes
                    && glob_tokens_match(tokens, path, ti + 1, si + bytes.len(), memo)
            }
            GlobToken::AnyChar => {
                // The reference's glob regex is a byte regex: '?' is one byte,
                // not one code point.
                si < path.len()
                    && path[si] != b'/'
                    && glob_tokens_match(tokens, path, ti + 1, si + 1, memo)
            }
            GlobToken::Star => {
                let mut skip = si;
                loop {
                    if glob_tokens_match(tokens, path, ti + 1, skip, memo) {
                        break true;
                    }
                    if path.get(skip) == Some(&b'/') || skip == path.len() {
                        break false;
                    }
                    skip += 1;
                }
            }
            GlobToken::DoubleStar => {
                // Every stop is a component boundary, so `**` consumes whole
                // components and never part of one.
                let mut skip = si;
                loop {
                    if glob_tokens_match(tokens, path, ti + 1, skip, memo) {
                        break true;
                    }
                    if skip >= path.len() {
                        break false;
                    }
                    match path[skip..].iter().position(|byte| *byte == b'/') {
                        Some(offset) => skip += offset + 1,
                        None => skip = path.len(),
                    }
                }
            }
            GlobToken::Class { negated, ranges } => {
                // A class is one byte of the reference's byte regex; under
                // `literal_separator` both signs exclude the separator.
                let accepts = si < path.len()
                    && path[si] != b'/'
                    && (glob_class_accepts(path[si], ranges) != *negated);
                accepts && glob_tokens_match(tokens, path, ti + 1, si + 1, memo)
            }
        }
    };
    memo.insert((ti, si), decided);
    decided
}

/// A compiled glob: the entries are split and each brace alternative parsed
/// once, and the memo allocation is reused across paths.
struct GlobMatcher {
    rules: Vec<GlobRule>,
    has_positive: bool,
    memo: std::collections::HashMap<(usize, usize), bool>,
}

impl GlobMatcher {
    fn new(pattern: &str) -> Result<Self, String> {
        let mut rules = Vec::new();
        let mut has_positive = false;
        for entry in split_glob_list(pattern) {
            let (negated, body) = match entry.strip_prefix('!') {
                Some(body) => (true, body),
                None => (false, entry),
            };
            if !negated {
                has_positive = true;
            }
            let anchored = body.starts_with('/');
            let body = body.strip_prefix('/').unwrap_or(body);
            let whole_path = anchored || body.contains('/');
            let mut alternatives = Vec::new();
            expand_glob_braces(body, &mut alternatives)
                .map_err(|reason| format!("rg: error parsing glob '{entry}': {reason}"))?;
            for alternative in alternatives {
                let tokens = parse_glob_tokens(&alternative)
                    .map_err(|reason| format!("rg: error parsing glob '{entry}': {reason}"))?;
                rules.push(GlobRule { tokens, whole_path, negated });
            }
        }
        Ok(Self { rules, has_positive, memo: std::collections::HashMap::new() })
    }

    /// No entry survived the split, so the caller has no filter at all.
    fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    fn is_match(&mut self, path: &str) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let full: &[u8] = path.as_bytes();
        let name: &[u8] = match full.iter().rposition(|byte| *byte == b'/') {
            Some(slash) => &full[slash + 1..],
            None => full,
        };
        let mut decision = !self.has_positive;
        let Self { rules, memo, .. } = self;
        for rule in rules.iter() {
            let candidate = if rule.whole_path { full } else { name };
            memo.clear();
            if glob_tokens_match(&rule.tokens, candidate, 0, 0, memo) {
                decision = !rule.negated;
            }
        }
        decision
    }
}

/// The file's modification time, or `None` when it cannot be read: the sorts
/// place an entry they cannot stat after every entry that has a time, as the
/// reference's `Option<SystemTime>` comparator does.
fn modified_or_none(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|metadata| metadata.modified()).ok()
}

/// The reference's `Option<SystemTime>` comparator, ascending: an entry whose
/// stat failed sorts after every entry that has a time.
fn stat_time_order(left: Option<SystemTime>, right: Option<SystemTime>) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// The newest-first twin: times descend, and a failed stat still sorts after
/// every entry that has a time.
fn stat_time_order_newest_first(
    left: Option<SystemTime>,
    right: Option<SystemTime>,
) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => right.cmp(&left),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// The reference's default `maxResults` for `Glob`. The harness can raise
/// it; the port has no such input, so 100 is the cap.
const GLOB_RESULT_LIMIT: usize = 100;

/// The reference Glob's `getPath`: `Z_e`'s static search directory for an
/// absolute pattern, then the `path` input, then the cwd.
fn glob_read_path(input: &Value, cwd: &Path) -> PathBuf {
    if let Some(dir) = input["pattern"].as_str().and_then(glob_search_dir) {
        return resolve_path(&dir, cwd);
    }
    match input["path"].as_str() {
        Some(path) => resolve_path(path, cwd),
        None => cwd.to_path_buf(),
    }
}

/// `Z_e`/`vMn`: a glob pattern's static search directory and the pattern
/// searched inside it. `path.isAbsolute` gates the split; a wildcard cuts
/// the pattern at the last separator before it and no separator means no
/// directory, while a literal pattern takes Node's `dirname`/`basename`,
/// which ignore trailing separators first (`/net/` is directory `/`,
/// basename `net`).
fn glob_pattern_split(pattern: &str) -> Option<(String, String)> {
    if !Path::new(pattern).is_absolute() {
        return None;
    }
    // Node's `path.sep`: Windows splits on either separator, every other
    // platform only on `/`.
    let windows = cfg!(windows);
    let separator = |text: &str| {
        if windows { text.rfind(['/', '\\']) } else { text.rfind('/') }
    };
    let (base, relative) = if let Some(index) = pattern.find(['*', '?', '[', '{']) {
        let head = &pattern[..index];
        let cut = separator(head)?;
        let base = &head[..cut];
        let base = if base.is_empty() { "/" } else { base };
        (base.to_owned(), pattern[cut + 1..].to_owned())
    } else {
        let trimmed = if windows {
            pattern.trim_end_matches(['/', '\\'])
        } else {
            pattern.trim_end_matches('/')
        };
        let trimmed = if trimmed.is_empty() { "/" } else { trimmed };
        match separator(trimmed) {
            Some(0) => ("/".to_owned(), trimmed[1..].to_owned()),
            Some(cut) => (trimmed[..cut].to_owned(), trimmed[cut + 1..].to_owned()),
            None => return None,
        }
    };
    // `vMn` gives a bare Windows drive root its separator back.
    let base = if windows && base.len() == 2 && base.as_bytes()[1] == b':' {
        format!("{base}{}", std::path::MAIN_SEPARATOR)
    } else {
        base
    };
    Some((base, relative))
}

/// The static search directory alone, for the read gate and the ask's
/// display path. The connector's gate root display (`search_root_display`)
/// calls this so the pattern's static search directory keeps its own
/// spelling, trailing separator included.
pub fn glob_search_dir(pattern: &str) -> Option<String> {
    glob_pattern_split(pattern).map(|(base, _)| base)
}

/// `Glob`: file paths matching a pattern, oldest first, under the cwd or a
/// given directory. The list is capped at [`GLOB_RESULT_LIMIT`] and the total
/// behind the cut is reported.
pub fn glob_execute(input: &Value, host: &dyn FileHost) -> FileOutcome {
    let started = Instant::now();
    let pattern = input["pattern"].as_str().unwrap_or_default();
    // `vMn`/`Z_e`: an absolute pattern names its own search directory and
    // the pattern searched inside it is relative to that directory.
    let split = glob_pattern_split(pattern);
    let relative_pattern = split.as_ref().map_or(pattern, |(_, relative)| relative.as_str());
    // `checkPermissions` and the walk both run over the reference Glob's
    // `getPath`: an absolute pattern's static search directory first, then
    // the `path` input, then the cwd.
    let read_path = glob_read_path(input, host.cwd());
    if let FileGate::Stop(stop) = host.search_gate("Glob", input, pattern, &read_path) {
        return FileOutcome::Gate(stop);
    }
    // `OMn`: the reference stats the `path` input only when it is the root
    // `getPath` chose (`w === et(path)`), and never stats a UNC, automount or
    // browse-surface shape.
    if let Some(raw) = input["path"].as_str() {
        let input_spelling = node_et_spelling(raw, host.cwd());
        let root_spelling = match &split {
            Some((base, _)) => node_normalized_display(base),
            None => input_spelling.clone(),
        };
        if root_spelling == input_spelling && !search_root_defense_skip(&input_spelling) {
            let path_root = resolve_path(raw, host.cwd());
            if !path_root.exists() {
                return FileOutcome::Failed {
                    message: format!(
                        "Directory does not exist: {raw}. Note: your current working directory is {}.",
                        std::fs::canonicalize(host.cwd())
                            .unwrap_or_else(|_| host.cwd().to_path_buf())
                            .display()
                    ),
                };
            }
            if !path_root.is_dir() {
                return FileOutcome::Failed { message: format!("Path is not a directory: {raw}") };
            }
        }
    }
    // An empty pattern matches every file, as ripgrep's `--glob ''` does
    // (measured 2026-12-16, hp-tool-edge-values-probe).
    let matcher_pattern = if relative_pattern.is_empty() { "*" } else { relative_pattern };
    let mut matcher = match GlobMatcher::new(matcher_pattern) {
        Ok(matcher) => matcher,
        Err(message) => {
            return FileOutcome::Failed { message: search_failed(&message) };
        }
    };
    let mut files = Vec::new();
    let deadline = Some(Instant::now() + glob_timeout(host));
    let timed_out =
        walk_files_matching_until(&read_path, matcher_pattern, &mut files, deadline, host);
    if timed_out {
        // The reference's `rg --sort=modified` buffers every result until the
        // walk completes, so a timeout emits nothing and answers the timeout
        // sentence as an error.
        return FileOutcome::Failed { message: ripgrep_timeout_message(is_wsl()) };
    }
    let mut hits: Vec<(String, Option<SystemTime>)> = files
        .into_iter()
        .filter(|file| matcher.is_match(file))
        .map(|file| {
            let modified = modified_or_none(&read_path.join(&file));
            (file, modified)
        })
        .collect();
    // The reference's `rg --sort=modified` is a stable mtime sort, so equal
    // mtimes keep the walk (readdir) order; a name tiebreak diverges on ties,
    // and an entry whose stat failed sorts after every entry that has a time.
    hits.sort_by(|left, right| stat_time_order(left.1, right.1));
    let total_matches = hits.len();
    // The reference's `truncated` is the result-limit cut alone: its walk
    // silently skips what it cannot read, so the match count is complete.
    let truncated = total_matches > GLOB_RESULT_LIMIT;
    hits.truncate(GLOB_RESULT_LIMIT);
    // The walked hits print under the root's own spelling: an absolute
    // pattern's directory wins over the `path` input, and the default root is
    // `None` (the relative arm).
    let root_spelling: Option<&str> = match &split {
        Some((base, _)) => Some(base.as_str()),
        None => input["path"].as_str(),
    };
    let display: Vec<String> = hits
        .iter()
        .map(|(file, _)| search_display_path(root_spelling, &read_path.join(file), host.cwd()))
        .collect();
    let names: Vec<Value> = display.iter().cloned().map(Value::String).collect();
    let count = names.len();
    let joined = display.join("\n");
    let content = if names.is_empty() {
        "No files found".to_owned()
    } else if !truncated {
        joined
    } else {
        format!(
            "{joined}\n(Showing {count} of {total_matches} matching files; {} more are not listed. Narrow the pattern or path to see the rest.)",
            total_matches - count
        )
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    FileOutcome::Answered(FileResult {
        content: Value::String(content),
        tool_use_result: json!({
            "filenames": names,
            "durationMs": duration_ms,
            "numFiles": count,
            "truncated": truncated,
            "totalMatches": total_matches,
            "countIsComplete": true,
        }),
        lines_added: 0,
        lines_removed: 0,
    })
}

/// The path a Glob/Grep hit shows (measured 2026-11-28):
/// - the default root (or `.`) prints hits relative to the working
///   directory (`alpha.txt`);
/// - a relative root prints cwd-relative hits while the hit is inside the
///   cwd (`sub` -> `sub/nested.txt`), and its absolute form when it is not
///   (`../outside` -> the outside file's absolute path);
/// - an absolute root always prints absolute hits, even below the cwd
///   (`<cwd>/sub` -> `<cwd>/sub/nested.txt`).
fn search_display_path(root: Option<&str>, absolute: &Path, cwd: &Path) -> String {
    let shown = |path: &Path| path.to_string_lossy().replace('\\', "/");
    let root_relative = root.is_none_or(|root| !Path::new(root).is_absolute());
    if root_relative {
        if let Ok(relative_to_cwd) = absolute.strip_prefix(cwd) {
            return shown(relative_to_cwd);
        }
        // A symlinked temp root differs in spelling between the working
        // directory and the walked path on macOS (/var against /private/var),
        // so compare once more with both sides resolved before falling back.
        if let (Ok(base), Ok(resolved)) =
            (std::fs::canonicalize(cwd), std::fs::canonicalize(absolute))
            && let Ok(relative_to_cwd) = resolved.strip_prefix(&base)
        {
            return shown(relative_to_cwd);
        }
    }
    shown(absolute)
}

/// One Grep match: the 1-based line range it covers. A single-line match has
/// `line == end_line`; a multiline match spans every line it covers. In
/// multiline `-o` mode the matched text is kept per line, because the
/// reference emits one entry for each line a match spans.
struct GrepMatch {
    line: usize,
    end_line: usize,
    pieces: Option<Vec<(usize, String)>>,
}

/// One file's Grep matches and the counts the output modes report.
struct GrepFile {
    relative: String,
    absolute: PathBuf,
    matches: Vec<GrepMatch>,
    line_count: usize,
    match_count: usize,
    /// Emitted `-o` entries before pagination.
    emitted_total: usize,
    /// The first NUL byte's offset when the file is binary and was named
    /// explicitly; the content output ends with the `binary file matches`
    /// note in that case.
    binary_offset: Option<u64>,
    /// A multiline search whose matches cross a line terminator: the
    /// reference numbers every event by newline-delimited lines and drops
    /// each emitted line that itself holds a NUL byte.
    line_blocks: bool,
}

/// Strips a leading `<line-number><separator>` from `Grep` output.
fn strip_grep_line_number(text: &str) -> &str {
    let digits = text.find(|character: char| !character.is_ascii_digit()).unwrap_or(text.len());
    if digits > 0 && text[digits..].starts_with([':', '-']) { &text[digits + 1..] } else { text }
}

/// Renders one stored content line (`file\0numbered line`) as the reference
/// prints it: a single-file search drops the file name, and `-n:false` drops
/// the line number while keeping the file name and its match/context
/// separator.
fn render_grep_content_line(line: &str, single_file: bool, show_numbers: bool) -> String {
    let Some((file, rest)) = line.split_once('\u{0}') else {
        return if show_numbers {
            line.to_owned()
        } else {
            strip_grep_line_number(line).to_owned()
        };
    };
    let digits = rest.find(|character: char| !character.is_ascii_digit()).unwrap_or(rest.len());
    let numbered = (digits > 0).then_some(digits).and_then(|digits| {
        let separator = rest[digits..].chars().next()?;
        matches!(separator, ':' | '-')
            .then_some((separator, &rest[digits + separator.len_utf8()..]))
    });
    match (numbered, single_file, show_numbers) {
        (Some((_separator, text)), true, false) => text.to_owned(),
        (Some(_), true, true) | (None, true, _) => rest.to_owned(),
        (Some((separator, text)), false, false) => format!("{file}{separator}{text}"),
        (Some((separator, _)), false, true) => format!("{file}{separator}{rest}"),
        (None, false, _) => format!("{file}:{rest}"),
    }
}

/// The reference's pagination tag: `limit: N, offset: N`, either half alone
/// when only one of them applied.
fn pagination_tag(applied_limit: Option<usize>, offset: usize) -> String {
    match (applied_limit, offset > 0) {
        (Some(limit), true) => format!("limit: {limit}, offset: {offset}"),
        (Some(limit), false) => format!("limit: {limit}"),
        (None, true) => format!("offset: {offset}"),
        (None, false) => String::new(),
    }
}

/// The most a Grep line may occupy. A newline-free multi-hundred-MB file
/// would otherwise become one allocation; a longer line is searched through
/// its retained prefix only.
const MAX_GREP_LINE: usize = 8 * 1024 * 1024;

/// The most match positions one Grep keeps, even with `head_limit: 0`: each
/// stored match is a line range, and an unbounded file would grow the list
/// without limit. The reference has no such cap, so this bound is the port's
/// own.
const MAX_GREP_MATCHES: usize = 100_000;

/// The reference searches multiline patterns as one buffer; past this bound
/// the file is skipped rather than held whole.
const MAX_GREP_MULTILINE_BYTES: usize = 64 * 1024 * 1024;

/// The reference's `--max-columns 500` (UTF-16 code units, its JS string
/// length): a longer rendered line is replaced by the omission marker naming
/// whether it matched or was context. Callers render the line with its
/// trailing `\r` removed, which the reference does not count either.
const MAX_GREP_COLUMNS: usize = 500;

/// The reference matches a line with its trailing `\r` kept and removes it
/// only when rendering, so a CRLF line's `$` sits after the carriage return
/// while the displayed line drops it.
fn strip_grep_carriage_return(text: &str) -> &str {
    text.strip_suffix('\r').unwrap_or(text)
}

fn omit_grep_line(line: &str, matching: bool) -> &str {
    if line.encode_utf16().count() > MAX_GREP_COLUMNS {
        if matching { "[Omitted long matching line]" } else { "[Omitted long context line]" }
    } else {
        line
    }
}

/// Whether a match inside a cut line's retained prefix is a match of the
/// whole line. A match that reaches the cut is dropped: it cannot be told
/// apart from `$` or `\b` matching the truncation rather than the line.
fn grep_retained_match_holds(line: &str, found: &regex::Match<'_>) -> bool {
    found.end() < line.len()
}

/// The merged line ranges the matches cover. Matches arrive in line order, so
/// one pass suffices.
fn grep_match_ranges(matches: &[GrepMatch]) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(matches.len());
    for found in matches {
        match ranges.last_mut() {
            Some(last) if found.line <= last.1.saturating_add(1) => {
                last.1 = last.1.max(found.end_line);
            }
            _ => ranges.push((found.line, found.end_line)),
        }
    }
    ranges
}

/// Whether a multiline file's content stream renders raw newline-delimited
/// line blocks and drops every emitted line that still holds a NUL byte, the
/// reference's shape once a match crosses a line terminator.
fn grep_line_blocks_binary(file: &GrepFile) -> bool {
    file.line_blocks && file.binary_offset.is_some()
}

/// The merged line ranges the content mode emits: every match and its context,
/// clamped to the file. A model-supplied `-B`/`-C` of a billion is one range,
/// not a billion set entries.
fn grep_wanted_ranges(
    matches: &[GrepMatch],
    line_count: usize,
    before: usize,
    after: usize,
) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(matches.len());
    for found in matches {
        let start = found.line.saturating_sub(before).max(1);
        let end = found.end_line.saturating_add(after).min(line_count);
        match ranges.last_mut() {
            Some(last) if start <= last.1.saturating_add(1) => {
                last.1 = last.1.max(end);
            }
            _ => ranges.push((start, end)),
        }
    }
    ranges
}

/// Whether `index` falls in `ranges`, advancing `cursor` past ranges that end
/// before it. Ranges are sorted and disjoint.
fn grep_in_ranges(ranges: &[(usize, usize)], cursor: &mut usize, index: usize) -> bool {
    while *cursor < ranges.len() && ranges[*cursor].1 < index {
        *cursor += 1;
    }
    *cursor < ranges.len() && index >= ranges[*cursor].0
}

/// Streams one emitted entry through the pagination window. Only the
/// `head_limit` window is retained, so storage does not grow with `offset`.
fn grep_window_entry(
    seen: &mut usize,
    offset: usize,
    limit: usize,
    kept: &mut Vec<String>,
    entry: String,
) {
    if *seen >= offset && kept.len() < limit {
        kept.push(entry);
    }
    *seen += 1;
}

/// Visits each line of `reader` with its 1-based number and whether the line
/// was cut at [`MAX_GREP_LINE`], in chunks so no single line is materialised
/// past that bound. A cut line is visited with its retained prefix: a match
/// inside the prefix is a real match of the whole line, so the caller can
/// record the omission against the right index without inventing one. A
/// trailing `\r` is kept, so a CRLF line matches as the reference's does;
/// callers strip it when rendering. With `nul_terminates`, a NUL byte is a
/// line terminator as ripgrep's JSON search does, and the first NUL's byte
/// offset is recorded in `binary_offset`. A read error is returned after the
/// lines already visited.
fn scan_lines(
    mut reader: impl std::io::Read,
    binary_offset: &mut Option<u64>,
    nul_terminates: bool,
    mut visit: impl FnMut(usize, &str, bool) -> bool,
) -> Option<std::io::Error> {
    let mut chunk = vec![0u8; 64 * 1024];
    let mut line: Vec<u8> = Vec::new();
    let mut index = 0usize;
    let mut over = false;
    let mut consumed = 0u64;
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => return Some(error),
        };
        let bytes = &chunk[..read];
        let mut start = 0usize;
        for at in 0..bytes.len() {
            let byte = bytes[at];
            if byte != b'\n' && !(nul_terminates && byte == 0) {
                continue;
            }
            if byte == 0 && binary_offset.is_none() {
                *binary_offset = Some(consumed + at as u64);
            }
            if !over {
                line.extend_from_slice(&bytes[start..at]);
            }
            let text = String::from_utf8_lossy(&line);
            if !visit(index + 1, &text, over) {
                return None;
            }
            index += 1;
            line.clear();
            over = false;
            start = at + 1;
        }
        let tail = &bytes[start..];
        if !tail.is_empty() && !over {
            if line.len() + tail.len() > MAX_GREP_LINE {
                over = true;
            } else {
                line.extend_from_slice(tail);
            }
        }
        consumed += read as u64;
    }
    if over || !line.is_empty() {
        let text = String::from_utf8_lossy(&line);
        let _ = visit(index + 1, &text, over);
    }
    None
}

/// Opens `path` and streams its lines. Returns the first NUL byte's offset
/// when the file is binary.
fn scan_grep_file(path: &Path, visit: impl FnMut(usize, &str, bool) -> bool) -> Option<u64> {
    let Ok(file) = std::fs::File::open(path) else {
        return None;
    };
    let mut binary_offset = None;
    let _ = scan_lines(std::io::BufReader::new(file), &mut binary_offset, true, visit);
    binary_offset
}

/// Visits each newline-delimited line of `path`, keeping any NUL byte inside
/// its line. A multiline search with a crossing match renders its events from
/// these lines, dropping the lines that still hold a NUL.
fn scan_newline_lines(path: &Path, visit: impl FnMut(usize, &str, bool) -> bool) {
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let mut ignored = None;
    let _ = scan_lines(std::io::BufReader::new(file), &mut ignored, false, visit);
}

/// One multiline file's scan: its matches, line and match counts, `-o` entry
/// count and the first NUL byte's offset when the file is binary.
struct MultilineScan {
    matches: Vec<GrepMatch>,
    line_count: usize,
    match_count: usize,
    emitted_total: usize,
    binary_offset: Option<u64>,
    line_blocks: bool,
}

/// Scans `path` as one buffer for a multiline pattern.
fn scan_multiline(
    path: &Path,
    regex: &regex::Regex,
    match_cap: usize,
    only_matching: bool,
) -> Option<MultilineScan> {
    // The size is checked before the read so an oversized file is never held.
    let size = match std::fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(_) => return None,
    };
    if size > MAX_GREP_MULTILINE_BYTES as u64 {
        return None;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return None;
    };
    if bytes.len() > MAX_GREP_MULTILINE_BYTES {
        return None;
    }
    let binary_offset = bytes.iter().position(|byte| *byte == 0).map(|at| at as u64);
    let text = String::from_utf8_lossy(&bytes);
    let text = &*text;
    // Once any match crosses a line terminator the reference's ripgrep reports
    // every event as raw newline-delimited line blocks counted by newlines
    // alone. With no crossing match a single-line event is bounded by either
    // a newline or a NUL and counts both as terminators.
    let line_blocks = regex.find_iter(text).any(|found| found.as_str().contains(['\n', '\0']));
    let terminator = |character: char| character == '\n' || character == '\0';
    let line_count = if line_blocks {
        if text.is_empty() {
            0
        } else if text.ends_with('\n') {
            text.matches('\n').count()
        } else {
            text.matches('\n').count() + 1
        }
    } else if text.is_empty() {
        0
    } else if text.ends_with(terminator) {
        text.matches(terminator).count()
    } else {
        text.matches(terminator).count() + 1
    };
    let mut matches = Vec::new();
    let mut match_count = 0usize;
    let mut emitted = 0usize;
    let mut scanned = 0usize;
    let mut newlines = 0usize;
    let mut terminators = 0usize;
    for found in regex.find_iter(text) {
        let prefix = &text[scanned..found.start()];
        newlines += prefix.matches('\n').count();
        terminators += prefix.matches(terminator).count();
        scanned = found.start();
        let found_text = found.as_str();
        if only_matching && found_text.is_empty() {
            continue;
        }
        // An end-of-text match after the final newline names a line that does
        // not exist, and an empty buffer's end match names line 1 of none.
        let (start_line, end_line, piece_line) = if line_blocks {
            let start = found.start();
            let block_start = text[..start].rfind('\n').map_or(0, |at| at + 1);
            // The anchor is the last matched character's start: always a char
            // boundary, even when the match ends on a multi-byte character.
            let anchor =
                found_text.char_indices().next_back().map_or(start, |(index, _)| start + index);
            let block_end =
                text[anchor..].find('\n').map_or(text.len(), |offset| anchor + offset + 1);
            let start_line = newlines + 1;
            if start_line > line_count {
                continue;
            }
            // The reference strips one trailing newline before splitting the
            // event's lines, and numbers them from its starting line.
            let block = &text[block_start..block_end];
            let extra_lines =
                block.matches('\n').count().saturating_sub(usize::from(block.ends_with('\n')));
            (start_line, start_line + extra_lines, start_line)
        } else {
            let start_line = terminators + 1;
            if start_line > line_count {
                continue;
            }
            (start_line, start_line, start_line)
        };
        match_count += 1;
        // The reference strips one line terminator before splitting the
        // matched text into its per-line pieces.
        let pieces = if only_matching {
            let trimmed = found_text
                .strip_suffix("\r\n")
                .or_else(|| found_text.strip_suffix('\n'))
                .unwrap_or(found_text);
            let pieces: Vec<(usize, String)> = trimmed
                .split('\n')
                .enumerate()
                .filter(|(_, piece)| binary_offset.is_none() || !piece.contains('\0'))
                .map(|(offset, piece)| {
                    (piece_line + offset, piece.strip_suffix('\r').unwrap_or(piece).to_owned())
                })
                .collect();
            emitted += pieces.len();
            Some(pieces)
        } else {
            None
        };
        if matches.len() < match_cap {
            matches.push(GrepMatch { line: start_line, end_line, pieces });
        }
    }
    Some(MultilineScan {
        matches,
        line_count,
        match_count,
        emitted_total: emitted,
        binary_offset,
        line_blocks,
    })
}

/// A model-supplied pagination value as a whole number: a JSON integer or a
/// numeric string, as the reference's numeric schema accepts.
fn grep_whole_number(value: &Value) -> Option<f64> {
    let number = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => js_numeric_string(text)?,
        _ => return None,
    };
    (number.is_finite() && number >= 0.0 && number.fract() == 0.0).then_some(number)
}

/// A value as the reference's validation message interpolates it.
fn grep_value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        _ => value.to_string(),
    }
}

/// `Grep`: a ripgrep-style content search over the cwd or a given path.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the reference reads pagination counts through JavaScript number arithmetic"
)]
pub fn grep_execute(input: &Value, host: &dyn FileHost) -> FileOutcome {
    // `validateInput` refuses an invalid pagination value before the search.
    for (field, unlimited) in [("head_limit", true), ("offset", false)] {
        if let Some(value) = input.get(field).filter(|value| !value.is_null())
            && grep_whole_number(value).is_none()
        {
            let suffix = if unlimited { " Pass 0 for unlimited." } else { "" };
            return FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "{field} must be a whole number of 0 or more, got {}.{suffix}",
                    grep_value_text(value)
                )),
            };
        }
    }
    let head_limit = match input.get("head_limit").filter(|value| !value.is_null()) {
        Some(value) => match grep_whole_number(value) {
            Some(limit) if limit > 0.0 => Some(limit as usize),
            _ => None,
        },
        None => Some(250),
    };
    let offset = input
        .get("offset")
        .filter(|value| !value.is_null())
        .and_then(grep_whole_number)
        .map_or(0, |offset| offset as usize);

    let pattern = input["pattern"].as_str().unwrap_or_default();
    let case_insensitive = input["-i"].as_bool().unwrap_or(false);
    let multiline = input["multiline"].as_bool().unwrap_or(false);
    let root = match input["path"].as_str() {
        Some(path) => resolve_path(path, host.cwd()),
        None => host.cwd().to_path_buf(),
    };
    // `checkPermissions` is the read decision for the searched root: the path
    // deny rule, the `--restricted` confinement and the read fence refuse
    // before the search starts.
    if let FileGate::Stop(stop) = host.search_gate("Grep", input, pattern, &root) {
        return FileOutcome::Gate(stop);
    }
    // The reference stats a supplied path before spawning the search and
    // answers this sentence bare when it is missing (is_error true).
    // `WMn` skips the stat for a UNC, automount or browse-surface shape
    // (`Hd`), so a missing `/net` root answers the search's own "No files
    // found".
    if let Some(raw) = input["path"].as_str()
        && !raw.is_empty()
        && !search_root_defense_skip(&node_et_spelling(raw, host.cwd()))
        && !root.exists()
    {
        return FileOutcome::Failed {
            message: format!(
                "Path does not exist: {raw}. Note: your current working directory is {}.",
                std::fs::canonicalize(host.cwd())
                    .unwrap_or_else(|_| host.cwd().to_path_buf())
                    .display()
            ),
        };
    }
    // rg compiles the pattern wrapped in `(?:...)`, which is also how its
    // parse-error diagnostic renders the pattern and the caret. Compiling the
    // same form lets the error's own rendering match rg's byte for byte.
    let wrapped = format!("(?:{pattern})");
    let regex = match regex::RegexBuilder::new(&wrapped)
        .case_insensitive(case_insensitive)
        .multi_line(multiline)
        .dot_matches_new_line(multiline)
        .build()
    {
        Ok(regex) => regex,
        // An invalid pattern is reported as the search failing without
        // searching, then rg's full multi-line diagnostic.
        Err(error) => {
            return FileOutcome::Failed {
                message: search_failed(&format!("rg: {}", suggest_pcre2(error.to_string()))),
            };
        }
    };
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    // The reference's shared ripgrep spawn helper bounds Grep with the same
    // `CLAUDE_CODE_GLOB_TIMEOUT_SECONDS` deadline it uses for Glob.
    let deadline = Some(Instant::now() + glob_timeout(host));
    if root.is_file() {
        files.push((
            root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
            root.clone(),
        ));
    } else if root.is_dir() {
        let mut walked = Vec::new();
        if walk_files_grep(&root, &mut walked, deadline) {
            return FileOutcome::Failed { message: ripgrep_timeout_message(is_wsl()) };
        }
        for relative in walked {
            files.push((relative.clone(), root.join(relative)));
        }
    }
    let mut glob_filter = match input["glob"].as_str().map(GlobMatcher::new) {
        None => None,
        Some(Ok(matcher)) if matcher.is_empty() => None,
        Some(Ok(matcher)) => Some(matcher),
        Some(Err(message)) => {
            return FileOutcome::Failed { message: search_failed(&message) };
        }
    };
    // rg filters `--type` by the globs in its type table, matching the file
    // name; an unknown type is refused by name before searching.
    let mut type_matcher = match input["type"].as_str() {
        Some(kind) => {
            let Some(patterns) = rg_type_patterns(kind) else {
                return FileOutcome::Failed {
                    message: search_failed(&format!("rg: unrecognized file type: {kind}")),
                };
            };
            match GlobMatcher::new(&patterns.join(", ")) {
                Ok(matcher) => Some(matcher),
                Err(message) => {
                    return FileOutcome::Failed { message: search_failed(&message) };
                }
            }
        }
        None => None,
    };
    let mode = input["output_mode"].as_str().unwrap_or("files_with_matches");
    let show_numbers = input["-n"].as_bool().unwrap_or(true);
    // The reference adds `-o` only in content mode.
    let only_matching = input["-o"].as_bool().unwrap_or(false) && mode == "content";
    let shared_context = input["context"].as_u64().or(input["-C"].as_u64());
    let before = input["-B"].as_u64().or(shared_context).unwrap_or(0) as usize;
    let after = input["-A"].as_u64().or(shared_context).unwrap_or(0) as usize;

    // The retained line window is `head_limit` regardless of `offset`; this
    // cap only bounds the per-file stored match ranges.
    let budget =
        head_limit.map_or(usize::MAX, |limit| offset.min(MAX_GREP_MATCHES).saturating_add(limit));
    let match_cap = if budget == usize::MAX {
        MAX_GREP_MATCHES
    } else {
        budget.saturating_add(before).saturating_add(after).saturating_add(1).min(MAX_GREP_MATCHES)
    };
    let mut matched_files: Vec<GrepFile> = Vec::new();
    let mut timed_out = false;
    for (relative, absolute) in &files {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            if grep_timeout_is_error(true, !matched_files.is_empty()) {
                return FileOutcome::Failed { message: ripgrep_timeout_message(is_wsl()) };
            }
            break;
        }
        // `tXt`: a path a read deny rule covers is dropped from the results,
        // as the reference judges every result through the read permissions.
        if host.read_deny_matches(absolute) {
            continue;
        }
        if let Some(glob) = glob_filter.as_mut()
            && !glob.is_match(relative)
        {
            continue;
        }
        if let Some(matcher) = type_matcher.as_mut()
            && !matcher.is_match(relative)
        {
            continue;
        }
        let (matches, line_count, match_count, emitted_total, binary_offset, line_blocks) =
            if multiline {
                match scan_multiline(absolute, &regex, match_cap, only_matching) {
                    Some(MultilineScan {
                        matches,
                        line_count,
                        match_count,
                        emitted_total,
                        binary_offset,
                        line_blocks,
                    }) => (
                        matches,
                        line_count,
                        match_count,
                        emitted_total,
                        binary_offset,
                        line_blocks,
                    ),
                    None => continue,
                }
            } else {
                // The scan streams the file: only matching line ranges are kept, so
                // a multi-hundred-MB match cannot materialise its text here.
                let mut matches = Vec::new();
                let mut match_count = 0usize;
                let mut line_count = 0usize;
                let mut emitted_total = 0usize;
                let mut scanned_lines = 0usize;
                let binary_offset = scan_grep_file(absolute, |index, line, over| {
                    scanned_lines += 1;
                    if scanned_lines.is_multiple_of(1024)
                        && deadline.is_some_and(|deadline| Instant::now() >= deadline)
                    {
                        timed_out = true;
                        return false;
                    }
                    line_count = index;
                    let hit = if over {
                        regex.find_iter(line).any(|part| grep_retained_match_holds(line, &part))
                    } else {
                        regex.is_match(line)
                    };
                    if hit {
                        match_count += 1;
                        if only_matching {
                            emitted_total += regex
                                .find_iter(line)
                                .filter(|part| {
                                    !part.as_str().is_empty()
                                        && (!over || grep_retained_match_holds(line, part))
                                })
                                .count();
                        }
                        if matches.len() < match_cap {
                            matches.push(GrepMatch { line: index, end_line: index, pieces: None });
                        }
                    }
                    true
                });
                (matches, line_count, match_count, emitted_total, binary_offset, false)
            };
        // ripgrep's directory walk skips a binary file altogether.
        if root.is_dir() && binary_offset.is_some() {
            continue;
        }
        let expired = timed_out || deadline.is_some_and(|deadline| Instant::now() >= deadline);
        // Lines collected before the deadline (this file's included) answer
        // as the partial result.
        if grep_timeout_is_error(expired, !matched_files.is_empty() || match_count > 0) {
            return FileOutcome::Failed { message: ripgrep_timeout_message(is_wsl()) };
        }
        // The stored positions can be fewer than the file's matches for two
        // reasons: the port-only match cap, or a smaller `head_limit` window.
        // Only the cap is a silent omission, because the window is reported
        // through the pagination tag.
        if match_count > 0 {
            matched_files.push(GrepFile {
                relative: search_display_path(input["path"].as_str(), absolute, host.cwd()),
                absolute: absolute.clone(),
                matches,
                line_count,
                match_count,
                emitted_total,
                binary_offset,
                line_blocks,
            });
        }
        if expired {
            break;
        }
    }
    match mode {
        "content" => {
            // The reference renders ripgrep's `--json` events: every emitted
            // line is stored file-prefixed, a `--` marker appears only when a
            // context flag is on and two emitted lines are not adjacent in the
            // same file, and a single-file search prints no file prefix.
            let context_breaks = before > 0 || after > 0;
            let single_file = !root.is_dir();
            // The emitted sequence's full length before pagination. Without a
            // context flag each file contributes its match count (`-o` its
            // match parts); with one, the merged line ranges and the same
            // adjacency rule the emission below uses give the exact count
            // without holding text.
            let mut total_lines = 0usize;
            if context_breaks {
                let mut last: Option<(String, usize)> = None;
                for file in &matched_files {
                    let wanted = grep_wanted_ranges(&file.matches, file.line_count, before, after);
                    if wanted.is_empty() {
                        // A binary file's suppressed matches leave only its note.
                        if file.binary_offset.is_some() {
                            total_lines += 1;
                        }
                        continue;
                    }
                    let match_ranges = grep_match_ranges(&file.matches);
                    let pieces: Vec<(usize, &str)> = file
                        .matches
                        .iter()
                        .filter_map(|found| found.pieces.as_ref())
                        .flat_map(|pieces| pieces.iter().map(|(line, text)| (*line, text.as_str())))
                        .collect();
                    let mut wanted_index = 0usize;
                    let mut match_index = 0usize;
                    let mut piece_index = 0usize;
                    if grep_line_blocks_binary(file) {
                        scan_newline_lines(&file.absolute, |index, line, _over| {
                            if !grep_in_ranges(&wanted, &mut wanted_index, index) {
                                return wanted_index < wanted.len();
                            }
                            if last.as_ref().is_some_and(|(previous_file, previous_index)| {
                                *previous_file != file.relative || index > previous_index + 1
                            }) {
                                total_lines += 1;
                            }
                            last = Some((file.relative.clone(), index));
                            let matching = grep_in_ranges(&match_ranges, &mut match_index, index);
                            if only_matching && matching {
                                while piece_index < pieces.len() && pieces[piece_index].0 < index {
                                    piece_index += 1;
                                }
                                while piece_index < pieces.len() && pieces[piece_index].0 == index {
                                    total_lines += 1;
                                    piece_index += 1;
                                }
                            } else if !line.contains('\0') {
                                total_lines += 1;
                            }
                            true
                        });
                        total_lines += 1;
                        continue;
                    }
                    let _ = scan_grep_file(&file.absolute, |index, line, over| {
                        if !grep_in_ranges(&wanted, &mut wanted_index, index) {
                            return wanted_index < wanted.len();
                        }
                        let matching = grep_in_ranges(&match_ranges, &mut match_index, index);
                        let mut emitted = 1usize;
                        if only_matching && matching {
                            if multiline {
                                while piece_index < pieces.len() && pieces[piece_index].0 < index {
                                    piece_index += 1;
                                }
                                let first = piece_index;
                                while piece_index < pieces.len() && pieces[piece_index].0 == index {
                                    piece_index += 1;
                                }
                                emitted = piece_index - first;
                            } else {
                                emitted = regex
                                    .find_iter(line)
                                    .filter(|part| {
                                        !part.as_str().is_empty()
                                            && (!over || grep_retained_match_holds(line, part))
                                    })
                                    .count();
                            }
                        }
                        if emitted == 0 {
                            return true;
                        }
                        if last.as_ref().is_some_and(|(previous_file, previous_index)| {
                            *previous_file != file.relative || index > previous_index + 1
                        }) {
                            total_lines += 1;
                        }
                        total_lines += emitted;
                        last = Some((file.relative.clone(), index));
                        true
                    });
                    if file.binary_offset.is_some() {
                        total_lines += 1;
                    }
                }
            } else {
                for file in &matched_files {
                    if grep_line_blocks_binary(file) {
                        if only_matching {
                            total_lines += file.emitted_total;
                        } else {
                            let ranges = grep_match_ranges(&file.matches);
                            let mut range_index = 0usize;
                            scan_newline_lines(&file.absolute, |index, line, _over| {
                                if !grep_in_ranges(&ranges, &mut range_index, index) {
                                    return range_index < ranges.len();
                                }
                                if !line.contains('\0') {
                                    total_lines += 1;
                                }
                                true
                            });
                        }
                        total_lines += 1;
                        continue;
                    }
                    total_lines += if only_matching {
                        file.emitted_total
                    } else if multiline {
                        grep_match_ranges(&file.matches)
                            .iter()
                            .map(|(start, end)| end - start + 1)
                            .sum()
                    } else {
                        file.match_count
                    };
                    if file.binary_offset.is_some() {
                        total_lines += 1;
                    }
                }
            }
            // Entries stream through the pagination window: only the head
            // limit is retained, so a huge offset cannot grow the result.
            let limit = head_limit.unwrap_or(usize::MAX);
            let mut kept: Vec<String> = Vec::new();
            let mut seen = 0usize;
            let mut last: Option<(String, usize)> = None;
            // An offset past every emitted entry cannot retain anything, so
            // the files are not read at all.
            if offset < total_lines {
                'files: for file in &matched_files {
                    if kept.len() >= limit {
                        break;
                    }
                    let wanted = grep_wanted_ranges(&file.matches, file.line_count, before, after);
                    if wanted.is_empty() {
                        // A binary file's suppressed matches leave only its note.
                        if let Some(binary_offset) = file.binary_offset {
                            let note = format!(
                                "{}\u{0}binary file matches (found \"\\0\" byte around offset {binary_offset})",
                                file.relative
                            );
                            grep_window_entry(&mut seen, offset, limit, &mut kept, note);
                        }
                        continue;
                    }
                    let match_ranges = grep_match_ranges(&file.matches);
                    let pieces: Vec<(usize, &str)> = file
                        .matches
                        .iter()
                        .filter_map(|found| found.pieces.as_ref())
                        .flat_map(|pieces| pieces.iter().map(|(line, text)| (*line, text.as_str())))
                        .collect();
                    let mut wanted_index = 0usize;
                    let mut match_index = 0usize;
                    let mut piece_index = 0usize;
                    if grep_line_blocks_binary(file) {
                        scan_newline_lines(&file.absolute, |index, line, _over| {
                            if !grep_in_ranges(&wanted, &mut wanted_index, index) {
                                return wanted_index < wanted.len();
                            }
                            let matching = grep_in_ranges(&match_ranges, &mut match_index, index);
                            let mut entries: Vec<String> = Vec::new();
                            if only_matching && matching {
                                while piece_index < pieces.len() && pieces[piece_index].0 < index {
                                    piece_index += 1;
                                }
                                while piece_index < pieces.len() && pieces[piece_index].0 == index {
                                    let (line_number, text) = pieces[piece_index];
                                    entries.push(format!(
                                        "{}\u{0}{line_number}:{}",
                                        file.relative,
                                        omit_grep_line(text, true)
                                    ));
                                    piece_index += 1;
                                }
                            } else if !line.contains('\0') {
                                let separator = if matching { ':' } else { '-' };
                                entries.push(format!(
                                    "{}\u{0}{index}{separator}{}",
                                    file.relative,
                                    omit_grep_line(strip_grep_carriage_return(line), matching)
                                ));
                            }
                            if context_breaks
                                && last.as_ref().is_some_and(|(previous_file, previous_index)| {
                                    *previous_file != file.relative || index > previous_index + 1
                                })
                            {
                                grep_window_entry(
                                    &mut seen,
                                    offset,
                                    limit,
                                    &mut kept,
                                    "--".to_owned(),
                                );
                            }
                            for entry in entries {
                                grep_window_entry(&mut seen, offset, limit, &mut kept, entry);
                            }
                            last = Some((file.relative.clone(), index));
                            kept.len() < limit
                        });
                        if let Some(binary_offset) = file.binary_offset {
                            let note = format!(
                                "{}\u{0}binary file matches (found \"\\0\" byte around offset {binary_offset})",
                                file.relative
                            );
                            grep_window_entry(&mut seen, offset, limit, &mut kept, note);
                        }
                        if kept.len() >= limit {
                            break 'files;
                        }
                        continue;
                    }
                    let _ = scan_grep_file(&file.absolute, |index, line, over| {
                        if !grep_in_ranges(&wanted, &mut wanted_index, index) {
                            return wanted_index < wanted.len();
                        }
                        let matching = grep_in_ranges(&match_ranges, &mut match_index, index);
                        let mut entries: Vec<String> = Vec::new();
                        if only_matching && matching {
                            if multiline {
                                while piece_index < pieces.len() && pieces[piece_index].0 < index {
                                    piece_index += 1;
                                }
                                while piece_index < pieces.len() && pieces[piece_index].0 == index {
                                    let (_, text) = pieces[piece_index];
                                    entries.push(format!(
                                        "{}\u{0}{index}:{}",
                                        file.relative,
                                        omit_grep_line(text, true)
                                    ));
                                    piece_index += 1;
                                }
                            } else {
                                for part in regex.find_iter(line) {
                                    if part.as_str().is_empty()
                                        || (over && !grep_retained_match_holds(line, &part))
                                    {
                                        continue;
                                    }
                                    entries.push(format!(
                                        "{}\u{0}{index}:{}",
                                        file.relative,
                                        omit_grep_line(
                                            strip_grep_carriage_return(part.as_str()),
                                            true
                                        )
                                    ));
                                }
                            }
                        } else {
                            let separator = if matching { ':' } else { '-' };
                            entries.push(format!(
                                "{}\u{0}{index}{separator}{}",
                                file.relative,
                                omit_grep_line(strip_grep_carriage_return(line), matching)
                            ));
                        }
                        if entries.is_empty() {
                            return true;
                        }
                        if context_breaks
                            && last.as_ref().is_some_and(|(previous_file, previous_index)| {
                                *previous_file != file.relative || index > previous_index + 1
                            })
                        {
                            grep_window_entry(&mut seen, offset, limit, &mut kept, "--".to_owned());
                        }
                        for entry in entries {
                            grep_window_entry(&mut seen, offset, limit, &mut kept, entry);
                        }
                        last = Some((file.relative.clone(), index));
                        kept.len() < limit
                    });
                    if let Some(binary_offset) = file.binary_offset {
                        let note = format!(
                            "{}\u{0}binary file matches (found \"\\0\" byte around offset {binary_offset})",
                            file.relative
                        );
                        grep_window_entry(&mut seen, offset, limit, &mut kept, note);
                    }
                    if kept.len() >= limit {
                        break 'files;
                    }
                }
            }
            let applied_limit =
                head_limit.filter(|limit| *limit > 0 && total_lines > offset + kept.len());
            let num_lines = kept.len();
            let lines: Vec<String> = kept
                .iter()
                .map(|line| render_grep_content_line(line, single_file, show_numbers))
                .collect();
            let joined = lines.join("\n");
            let tag = pagination_tag(applied_limit, offset);
            let content = if joined.is_empty() {
                // The reference's own sentences for an empty page.
                let sentence = if offset > 0 && total_lines > 0 {
                    "No entries at this offset"
                } else {
                    "No matches found"
                };
                if tag.is_empty() {
                    sentence.to_owned()
                } else {
                    format!("{sentence}\n\n[Showing results with pagination = {tag}]")
                }
            } else if tag.is_empty() {
                joined.clone()
            } else {
                format!("{joined}\n\n[Showing results with pagination = {tag}]")
            };
            let mut structured = json!({
                "mode": "content",
                "numFiles": 0,
                "filenames": [],
                "content": joined,
                "numLines": num_lines,
                "totalLines": total_lines,
            });
            if let Some(limit) = applied_limit {
                structured["appliedLimit"] = json!(limit);
            }
            if offset > 0 {
                structured["appliedOffset"] = json!(offset);
            }
            FileOutcome::Answered(FileResult {
                content: Value::String(content),
                tool_use_result: structured,
                lines_added: 0,
                lines_removed: 0,
            })
        }
        "count" => {
            let lines: Vec<String> = matched_files
                .iter()
                .skip(offset)
                .take(head_limit.unwrap_or(usize::MAX))
                .map(|file| format!("{}:{}", file.relative, file.match_count))
                .collect();
            let emitted = lines.len();
            let total_files = matched_files.len();
            let total: usize = matched_files.iter().map(|file| file.match_count).sum();
            let applied_limit =
                head_limit.filter(|limit| *limit > 0 && total_files > offset + emitted);
            let tag = pagination_tag(applied_limit, offset);
            let summary = format!(
                "Found {total} total occurrence{} across {total_files} file{}.",
                if total == 1 { "" } else { "s" },
                if total_files == 1 { "" } else { "s" }
            );
            let content = if lines.is_empty() {
                let sentence =
                    if total > 0 { "No entries at this offset" } else { "No matches found" };
                if tag.is_empty() {
                    format!("{sentence}\n\n{summary}")
                } else {
                    format!("{sentence}\n\n{summary} with pagination = {tag}")
                }
            } else if tag.is_empty() {
                format!("{}\n\n{summary}", lines.join("\n"))
            } else {
                format!("{}\n\n{summary} with pagination = {tag}", lines.join("\n"))
            };
            let mut structured = json!({
                "mode": "count",
                "numFiles": total_files,
                "filenames": [],
                "content": lines.join("\n"),
                "numMatches": total,
            });
            if let Some(limit) = applied_limit {
                structured["appliedLimit"] = json!(limit);
            }
            if offset > 0 {
                structured["appliedOffset"] = json!(offset);
            }
            FileOutcome::Answered(FileResult {
                content: Value::String(content),
                tool_use_result: structured,
                lines_added: 0,
                lines_removed: 0,
            })
        }
        _ => {
            // The reference stats every matched file once and sorts by
            // modification time, newest first, with the path as the tie-break,
            // then paginates.
            let mut ordered: Vec<(&GrepFile, Option<SystemTime>)> = matched_files
                .iter()
                .map(|file| {
                    let modified = modified_or_none(&file.absolute);
                    (file, modified)
                })
                .collect();
            ordered.sort_by(|left, right| {
                stat_time_order_newest_first(left.1, right.1)
                    .then_with(|| left.0.relative.cmp(&right.0.relative))
            });
            let total_files = ordered.len();
            let selected: Vec<&GrepFile> = ordered
                .iter()
                .skip(offset)
                .take(head_limit.unwrap_or(usize::MAX))
                .map(|(file, _)| *file)
                .collect();
            let names: Vec<Value> =
                selected.iter().map(|file| Value::String(file.relative.clone())).collect();
            let files = names.len();
            let applied_limit =
                head_limit.filter(|limit| *limit > 0 && total_files > offset + files);
            let tag = pagination_tag(applied_limit, offset);
            let content = if names.is_empty() {
                if offset > 0 && total_files > 0 {
                    format!("No entries at this offset. [Showing results with pagination = {tag}]")
                } else {
                    "No files found".to_owned()
                }
            } else {
                format!(
                    "Found {files} file{}{}\n{}",
                    if files == 1 { "" } else { "s" },
                    if tag.is_empty() { String::new() } else { format!(" {tag}") },
                    selected
                        .iter()
                        .map(|file| file.relative.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            };
            let mut structured = json!({
                "mode": "files_with_matches",
                "filenames": names,
                "numFiles": files,
                "totalFiles": total_files,
            });
            if let Some(limit) = applied_limit {
                structured["appliedLimit"] = json!(limit);
            }
            if offset > 0 {
                structured["appliedOffset"] = json!(offset);
            }
            FileOutcome::Answered(FileResult {
                content: Value::String(content),
                tool_use_result: structured,
                lines_added: 0,
                lines_removed: 0,
            })
        }
    }
}

#[cfg(test)]
mod tests;
