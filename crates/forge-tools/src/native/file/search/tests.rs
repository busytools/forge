//! The Glob and Grep tests: the moved matcher, validation and search
//! behaviour against the file seam's mock host.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use super::*;
use crate::native::file::FileStop;
use crate::native::file::tests::{MockHost, ModeRestore, mock_host, sandbox, set_modified};

fn glob_match(pattern: &str, path: &str) -> bool {
    GlobMatcher::new(pattern).expect("the test pattern is a valid glob").is_match(path)
}

fn walk_files_matching(root: &Path, pattern: &str, out: &mut Vec<String>, host: &dyn FileHost) {
    walk_files_matching_until(root, pattern, out, None, host);
}

fn walk_files(root: &Path, out: &mut Vec<String>, host: &dyn FileHost) {
    walk_files_matching(root, "*", out, host);
}

/// The type-table test's matcher: `**` crosses directories, `*` and `?` do
/// not, and `[...]` is a character class.
fn wild_match(pattern: &str, text: &str) -> bool {
    fn matches(pattern: &[char], text: &[char]) -> bool {
        let Some(&head) = pattern.first() else {
            return text.is_empty();
        };
        match head {
            '*' => {
                if pattern.get(1) == Some(&'*') {
                    let rest =
                        if pattern.get(2) == Some(&'/') { &pattern[3..] } else { &pattern[2..] };
                    (0..=text.len()).any(|skip| matches(rest, &text[skip..]))
                } else {
                    for skip in 0..=text.len() {
                        if matches(&pattern[1..], &text[skip..]) {
                            return true;
                        }
                        if text.get(skip) == Some(&'/') {
                            break;
                        }
                    }
                    false
                }
            }
            '?' => !text.is_empty() && text[0] != '/' && matches(&pattern[1..], &text[1..]),
            '[' => {
                let mut at = 1;
                let negate = matches!(pattern.get(1), Some('!' | '^'));
                if negate {
                    at += 1;
                }
                let Some(close) = pattern[at..].iter().position(|c| *c == ']').map(|x| x + at)
                else {
                    return text.first() == Some(&'[') && matches(&pattern[1..], &text[1..]);
                };
                if text.is_empty() {
                    return false;
                }
                let character = text[0];
                let mut hit = false;
                let mut index = at;
                while index < close {
                    if index + 2 < close && pattern[index + 1] == '-' {
                        if pattern[index] <= character && character <= pattern[index + 2] {
                            hit = true;
                        }
                        index += 3;
                    } else {
                        if pattern[index] == character {
                            hit = true;
                        }
                        index += 1;
                    }
                }
                hit != negate && matches(&pattern[close + 1..], &text[1..])
            }
            other => text.first() == Some(&other) && matches(&pattern[1..], &text[1..]),
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    matches(&pattern, &text)
}

// ---------------------------------------------------------------------------
// Tool advertisements and validation
// ---------------------------------------------------------------------------

#[test]
fn the_glob_and_grep_schemas_pin_their_names_and_fields() {
    let glob = glob_tool();
    assert_eq!(glob.name, "Glob");
    assert_eq!(
        glob.description,
        "Fast file pattern matching. Supports glob patterns like \"**/*.js\" or \"src/**/*.ts\". Returns matching file paths sorted by modification time."
    );
    assert_eq!(glob.input_schema["required"], json!(["pattern"]));
    assert_eq!(glob.input_schema["additionalProperties"], json!(false));
    assert_eq!(glob.input_schema["properties"]["path"]["type"], json!("string"));
    assert_eq!(glob.input_schema["properties"].as_object().map(serde_json::Map::len), Some(2));

    let grep = grep_tool();
    assert_eq!(grep.name, "Grep");
    assert_eq!(
        grep.description,
        "Content search built on ripgrep. Prefer this over `grep`/`rg` via Bash \u{2014} results integrate with the permission UI and file links.\n\n- Full regex syntax (e.g. \"log.*Error\", \"function\\s+\\w+\"). Ripgrep, not grep \u{2014} escape literal braces (`interface\\{\\}`).\n- Filter with `glob` (e.g. \"**/*.tsx\") or `type` (e.g. \"js\", \"py\", \"rust\").\n- `output_mode`: \"content\" (matching lines), \"files_with_matches\" (paths only, default), or \"count\".\n- `multiline: true` for patterns that span lines."
    );
    assert_eq!(grep.input_schema["required"], json!(["pattern"]));
    assert_eq!(grep.input_schema["additionalProperties"], json!(false));
    assert_eq!(
        grep.input_schema["properties"]["output_mode"]["enum"],
        json!(["content", "files_with_matches", "count"])
    );
    assert_eq!(grep.input_schema["properties"].as_object().map(serde_json::Map::len), Some(15));
    assert!(
        grep.input_schema["properties"]["head_limit"]["description"]
            .as_str()
            .is_some_and(|description| description.contains("Pass 0 for unlimited"))
    );
}

/// Glob is a strict zod object (measured 2026-12-01): an undeclared key
/// and a wrong-typed or missing required field each render the
/// reference's sentence over the same issue array, with the
/// unexpected-key line leading and the issue array keeping the schema's
/// property order.
#[test]
fn glob_validates_its_strict_schema() {
    let NativeInvalid { content, tool_use_result } =
        validate_search("Glob", &json!({"pattern": "*.rs", "type": "rust"}))
            .expect("Glob refuses the undeclared `type`");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Glob failed due to the following issue:\nAn unexpected parameter `type` was provided</tool_use_error>"
    );
    assert_eq!(
        tool_use_result,
        "InputValidationError: [\n  {\n    \"code\": \"unrecognized_keys\",\n    \"keys\": [\n      \"type\"\n    ],\n    \"path\": [],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    let NativeInvalid { content, .. } =
        validate_search("Glob", &json!({"pattern": 7})).expect("Glob refuses a non-string pattern");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Glob failed due to the following issue:\nThe parameter `pattern` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    // The unexpected-key line leads the message while its issue stays
    // last in the array.
    let NativeInvalid { content, tool_use_result } =
        validate_search("Glob", &json!({"bogus": 1})).expect("both issues are reported");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Glob failed due to the following issues:\nAn unexpected parameter `bogus` was provided\nThe parameter `pattern` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        tool_use_result,
        "InputValidationError: [\n  {\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"pattern\"\n    ],\n    \"message\": \"Invalid input\"\n  },\n  {\n    \"code\": \"unrecognized_keys\",\n    \"keys\": [\n      \"bogus\"\n    ],\n    \"path\": [],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    assert!(validate_search("Glob", &json!({"pattern": "*.rs", "path": "."})).is_none());
}

/// Grep is a strict zod object too (measured 2026-12-01): a key its
/// schema does not declare is the unrecognized-key issue, and the
/// declared keys it carries are not.
#[test]
fn grep_rejects_an_undeclared_parameter() {
    let NativeInvalid { content, tool_use_result } =
        validate_search("Grep", &json!({"pattern": "hi", "bogus": 1}))
            .expect("Grep refuses an undeclared key");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Grep failed due to the following issue:\nAn unexpected parameter `bogus` was provided</tool_use_error>"
    );
    assert_eq!(
        tool_use_result,
        "InputValidationError: [\n  {\n    \"code\": \"unrecognized_keys\",\n    \"keys\": [\n      \"bogus\"\n    ],\n    \"path\": [],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    // The unexpected-key line leads the message while its issue stays
    // last in the array.
    let NativeInvalid { content, tool_use_result } =
        validate_search("Grep", &json!({"bogus": 1})).expect("both issues are reported");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Grep failed due to the following issues:\nAn unexpected parameter `bogus` was provided\nThe parameter `pattern` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        tool_use_result,
        "InputValidationError: [\n  {\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"pattern\"\n    ],\n    \"message\": \"Invalid input\"\n  },\n  {\n    \"code\": \"unrecognized_keys\",\n    \"keys\": [\n      \"bogus\"\n    ],\n    \"path\": [],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    // Every property the Grep schema declares is accepted.
    assert!(
        validate_search(
            "Grep",
            &json!({
                "pattern": "hi",
                "path": ".",
                "glob": "*.rs",
                "output_mode": "content",
                "-B": 1,
                "-A": 1,
                "-C": 1,
                "context": 1,
                "-n": true,
                "-i": true,
                "-o": true,
                "type": "rust",
                "head_limit": 2,
                "offset": 1,
                "multiline": true,
            })
        )
        .is_none()
    );
}

/// Grep's declared field types (measured 2026-12-01): only the exact
/// strings `"true"`/`"false"` reach its booleans and only a `p0` numeric
/// string reaches its numbers; a null is present and fails its type; the
/// enum's invalid_value issue adds no message line.
#[test]
fn grep_validates_its_declared_field_types() {
    let NativeInvalid { content, tool_use_result } =
        validate_search("Grep", &json!({"pattern": "hi", "-i": "yes"}))
            .expect("Grep refuses a non-boolean -i");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Grep failed due to the following issue:\nThe parameter `-i` type is expected as `boolean` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        tool_use_result,
        "InputValidationError: [\n  {\n    \"expected\": \"boolean\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"-i\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    // A non-numeric string and null both reach the number schema; the
    // whole-number sentence belongs to `validateInput`, after the schema.
    for value in [json!("x"), Value::Null] {
        let NativeInvalid { content, .. } =
            validate_search("Grep", &json!({"pattern": "hi", "-A": value}))
                .expect("Grep refuses a non-number -A");
        assert_eq!(
            content,
            "<tool_use_error>InputValidationError: Grep failed due to the following issue:\nThe parameter `-A` type is expected as `number` but provided as `unknown`</tool_use_error>"
        );
    }
    let NativeInvalid { content, .. } =
        validate_search("Grep", &json!({"pattern": "hi", "head_limit": "x"}))
            .expect("the schema refuses a non-numeric head_limit");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Grep failed due to the following issue:\nThe parameter `head_limit` type is expected as `number` but provided as `unknown`</tool_use_error>"
    );
    let NativeInvalid { content, .. } =
        validate_search("Grep", &json!({})).expect("pattern is required");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Grep failed due to the following issue:\nThe parameter `pattern` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    // The enum's invalid_value issue adds no message line, so the content
    // is the raw issue array; no declared type but the enum's.
    for value in [json!("bogus"), json!(5)] {
        let NativeInvalid { content, tool_use_result } =
            validate_search("Grep", &json!({"pattern": "hi", "output_mode": value}))
                .expect("Grep refuses an unknown output_mode");
        assert_eq!(
            content,
            "<tool_use_error>InputValidationError: [\n  {\n    \"code\": \"invalid_value\",\n    \"values\": [\n      \"content\",\n      \"files_with_matches\",\n      \"count\"\n    ],\n    \"path\": [\n      \"output_mode\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]</tool_use_error>"
        );
        assert_eq!(
            tool_use_result,
            "InputValidationError: [\n  {\n    \"code\": \"invalid_value\",\n    \"values\": [\n      \"content\",\n      \"files_with_matches\",\n      \"count\"\n    ],\n    \"path\": [\n      \"output_mode\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]"
        );
    }
    // The unexpected-key line leads the message while its issue stays
    // last in the array.
    let NativeInvalid { content, tool_use_result } =
        validate_search("Grep", &json!({"pattern": "hi", "bogus": 1, "-i": "yes"}))
            .expect("both issues are reported");
    assert_eq!(
        content,
        "<tool_use_error>InputValidationError: Grep failed due to the following issues:\nAn unexpected parameter `bogus` was provided\nThe parameter `-i` type is expected as `boolean` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        tool_use_result,
        "InputValidationError: [\n  {\n    \"expected\": \"boolean\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"-i\"\n    ],\n    \"message\": \"Invalid input\"\n  },\n  {\n    \"code\": \"unrecognized_keys\",\n    \"keys\": [\n      \"bogus\"\n    ],\n    \"path\": [],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    // A coercible string passes the schema.
    assert!(
        validate_search(
            "Grep",
            &json!({
                "pattern": "hi",
                "-i": "true",
                "-n": "false",
                "-A": "1",
                "head_limit": "2",
                "output_mode": "content",
            })
        )
        .is_none()
    );
}

#[test]
fn js_numeric_string_follows_the_reference_grammar() {
    assert_eq!(js_numeric_string("1."), None);
    assert_eq!(js_numeric_string(".5"), None);
    assert_eq!(js_numeric_string("1.2.3"), None);
    assert_eq!(js_numeric_string("1e3"), None);
    assert_eq!(js_numeric_string(" 2"), Some(2.0));
    assert_eq!(js_numeric_string("+3"), Some(3.0));
    assert_eq!(js_numeric_string("-1.5"), Some(-1.5));
    // `Uke` trims with JavaScript's whitespace set: NBSP and BOM trim,
    // NEL stays and fails the grammar, and an overflowing digit string is
    // not a finite number.
    assert_eq!(js_numeric_string("\u{a0}2"), Some(2.0));
    assert_eq!(js_numeric_string("\u{feff}2"), Some(2.0));
    assert_eq!(js_numeric_string("\u{85}2"), None);
    assert_eq!(js_numeric_string(&"9".repeat(400)), None);
}

// ---------------------------------------------------------------------------
// Glob matcher and pattern split
// ---------------------------------------------------------------------------

// Unix expectations: on Windows the backslash is a separator and a bare
// `C:\...` literal has no `/`, so the test would fail rather than skip.
#[cfg(not(windows))]
#[test]
fn the_glob_search_dir_uses_the_platform_separator() {
    // Node's `path.sep`: Unix splits on `/` alone, so a backslash stays
    // in the base name; Windows matches the backslash too.
    assert_eq!(glob_search_dir("/tmp/x\\y*"), Some("/tmp".to_owned()));
    assert_eq!(glob_search_dir("/etc/**"), Some("/etc".to_owned()));
    assert_eq!(glob_search_dir("/etc/*"), Some("/etc".to_owned()));
    assert_eq!(glob_search_dir("/etc/passwd"), Some("/etc".to_owned()));
    // The connector's gate root display reads the static directory through
    // the root export and keeps the pattern's own spelling.
    assert_eq!(
        crate::native::file::glob_search_dir("/tmp/dir//*.txt"),
        Some("/tmp/dir/".to_owned())
    );
    // A relative pattern is not `path.isAbsolute` and has no base.
    assert_eq!(glob_search_dir("src/**/*.ts"), None);
    assert_eq!(glob_search_dir("*.js"), None);
}

#[cfg(not(windows))]
#[test]
fn the_glob_pattern_split_splits_the_static_directory() {
    assert_eq!(glob_pattern_split("/etc/passwd"), Some(("/etc".to_owned(), "passwd".to_owned())));
    assert_eq!(glob_pattern_split("/etc/**"), Some(("/etc".to_owned(), "**".to_owned())));
    assert_eq!(glob_pattern_split("/net/"), Some(("/".to_owned(), "net".to_owned())));
    assert_eq!(glob_pattern_split("/tmp/x\\y*"), Some(("/tmp".to_owned(), "x\\y*".to_owned())));
    assert_eq!(glob_pattern_split("src/**/*.ts"), None);
}

/// The memo decides each (pattern, path) pair once. Without it this
/// star-alternating pattern backtracks exponentially and never returns.
#[test]
fn the_glob_matcher_bounds_star_alternation() {
    let pattern = format!("{}b", "*a".repeat(40));
    let path = format!("{}c", "a".repeat(200));
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        let matched = glob_match(&pattern, &path);
        let _ = sender.send((matched, started.elapsed()));
    });
    let (matched, elapsed) = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("the star-alternating match returns within the deadline");
    assert!(!matched, "the path does not end in b");
    assert!(elapsed < Duration::from_secs(5), "the match finished in {elapsed:?}");
}

/// `**` includes the zero-width arm: `a**` matches `a` and `a**b` matches
/// `ab`, as globset does. The memo rewrite made `skip` an absolute index,
/// and the old zero test `skip == 0` broke every `**` after a prefix.
#[test]
fn a_double_star_matches_zero_characters() {
    for (pattern, path) in [("a**", "a"), ("a**b", "ab"), ("ab**", "ab"), ("*a**", "a"), ("**", "")]
    {
        assert!(glob_match(pattern, path), "{pattern} matches {path}");
    }
    // The globset-valid directory forms keep crossing and zero-width.
    assert!(glob_match("**/x", "x"));
    assert!(glob_match("a/**", "a/b"));
    assert!(glob_match("**/*.rs", "src/main.rs"));
    assert!(glob_match("**/*.rs", "main.rs"));
    assert!(!glob_match("a/**", "a"), "a trailing /** needs the slash");
}

/// `**/` starts at a component boundary: a literal prefix in the same
/// component is not skipped over, as globset matches it.
#[test]
fn a_double_star_directory_form_starts_at_a_component() {
    assert!(glob_match("**/package.json", "package.json"));
    assert!(glob_match("**/package.json", "a/package.json"));
    assert!(glob_match("**/package.json", "a/b/package.json"));
    assert!(!glob_match("**/package.json", "mypackage.json"));
    assert!(!glob_match("**/x", "abx"));
    assert!(glob_match("**/x", "a/x"));
    assert!(!glob_match("**/x", "a/ax"));
    assert!(glob_match("a/**/b", "a/x/b"));
    assert!(!glob_match("a/**/b", "a/xb"));
}

/// A bare `**` inside a component is a `*`: it consumes characters there
/// and never crosses a `/`, as globset treats it.
#[test]
fn a_bare_double_star_expands_inside_a_component() {
    assert!(glob_match("a**b", "axxb"), "a**b matches axxb");
    assert!(glob_match("a**", "ab"), "a** matches ab");
    assert!(glob_match("a**/b", "ax/b"), "a**/b matches ax/b");
    assert!(!glob_match("a**/b", "a/x/b"), "the mid-component ** cannot cross a slash");
}

/// The matcher follows rg's glob forms: braces, classes, escapes, `!`
/// exclusions, and comma or whitespace separated lists.
#[test]
fn the_glob_matcher_supports_rg_glob_forms() {
    // Brace alternation, the advertised `*.{ts,tsx}` form.
    assert!(glob_match("*.{ts,tsx}", "a.ts"));
    assert!(glob_match("*.{ts,tsx}", "a.tsx"));
    assert!(!glob_match("*.{ts,tsx}", "a.js"));
    assert!(glob_match("src/*.{ts,tsx}", "src/a.tsx"));
    assert!(!glob_match("src/*.{ts,tsx}", "lib/a.tsx"));
    // Character classes and their negation.
    assert!(glob_match("[a-c].txt", "b.txt"));
    assert!(!glob_match("[a-c].txt", "d.txt"));
    assert!(glob_match("[!a-c].txt", "d.txt"));
    assert!(!glob_match("[!a-c].txt", "b.txt"));
    // A backslash escapes the character that follows it.
    assert!(glob_match("\\*.rs", "*.rs"));
    assert!(!glob_match("\\*.rs", "a.rs"));
    // A leading `!` excludes; entries without one stay included.
    assert!(!glob_match("!*.md", "a.md"));
    assert!(glob_match("!*.md", "a.rs"));
    assert!(glob_match("*.rs,!test.rs", "main.rs"));
    assert!(!glob_match("*.rs,!test.rs", "test.rs"));
    // A comma or whitespace can separate a list of globs.
    assert!(glob_match("*.ts,*.tsx", "a.tsx"));
    assert!(glob_match("*.ts *.tsx", "a.ts"));
    assert!(!glob_match("*.ts,*.tsx", "a.js"));
    // An invalid form is an error naming the glob, as rg reports it.
    let unclosed_class = GlobMatcher::new("[").err();
    assert_eq!(
        unclosed_class.as_deref(),
        Some("rg: error parsing glob '[': unclosed character class; missing ']'")
    );
    let unclosed_alternate = GlobMatcher::new("*.{ts,tsx").err();
    assert_eq!(
        unclosed_alternate.as_deref(),
        Some(
            "rg: error parsing glob '*.{ts,tsx': unclosed alternate group; missing '}' (maybe escape '{' with '[{]'?)"
        )
    );
    let dangling_escape = GlobMatcher::new("foo\\").err();
    assert_eq!(dangling_escape.as_deref(), Some("rg: error parsing glob 'foo\\': dangling '\\'"));
}

/// The measured wildcard matrix (row 4cc5fde5): the reference's glob is a
/// byte regex, so `?` and a character class each match one BYTE, not one
/// code point, and a multi-byte member in a class is one alternative per
/// byte. The fixture set is aXb.txt, aéb.txt (U+00E9, two bytes) and
/// a😀b.txt (U+1F600, four bytes).
#[test]
fn the_question_and_class_wildcards_match_one_byte() {
    assert!(glob_match("a?b.txt", "aXb.txt"));
    assert!(!glob_match("a?b.txt", "aéb.txt"));
    assert!(!glob_match("a?b.txt", "a\u{1F600}b.txt"));
    assert!(glob_match("a??b.txt", "aéb.txt"));
    assert!(!glob_match("a??b.txt", "aXb.txt"));
    assert!(!glob_match("a??b.txt", "a\u{1F600}b.txt"));
    assert!(glob_match("a????b.txt", "a\u{1F600}b.txt"));
    assert!(!glob_match("a[\u{1F600}]b.txt", "a\u{1F600}b.txt"));
    assert!(glob_match("a[!x]b.txt", "aXb.txt"));
    assert!(!glob_match("a[!x]b.txt", "aéb.txt"));
    assert!(!glob_match("a[!x]b.txt", "a\u{1F600}b.txt"));
    assert!(glob_match("a[X]b.txt", "aXb.txt"));
    assert!(glob_match("aX*.txt", "aXb.txt"));
    // Both class signs exclude the separator under literal_separator.
    assert!(!glob_match("[!x]/b", "/b"));
}

/// The compiled matcher decides a fixture of measured cases, and its
/// reused memo is cleared between paths.
#[test]
fn the_compiled_glob_matches_the_measured_cases() {
    for (pattern, path, expected) in [
        // A pattern without `/` matches the file name at any depth.
        ("*.rs", "a.rs", true),
        ("*.rs", "dir/a.rs", true),
        ("*.rs", "dir/a.txt", false),
        // A pattern with `/` matches the whole relative path.
        ("src/*.rs", "src/a.rs", true),
        ("src/*.rs", "a.rs", false),
        // `**/` is a whole component and `**` inside one is a `*`.
        ("**/*.rs", "dir/a.rs", true),
        ("**/*.rs", "a.rs", true),
        ("**/package.json", "mypackage.json", false),
        ("**/x", "abx", false),
        ("a**b", "axxb", true),
        ("a**/b", "a/x/b", false),
        ("a/**/b", "a/x/b", true),
        // A run of three stars is not the recursive form.
        ("***/x", "a/x", true),
        ("***/x", "a/b/x", false),
        // rg glob forms.
        ("*.{ts,tsx}", "a.tsx", true),
        ("[a-c].txt", "b.txt", true),
        ("[!a-c].txt", "b.txt", false),
        ("\\*.rs", "*.rs", true),
        ("!*.md", "a.md", false),
        ("!*.md", "a.rs", true),
    ] {
        let mut compiled = GlobMatcher::new(pattern).expect("the fixture pattern is valid");
        assert_eq!(compiled.is_match(path), expected, "{pattern} {path}");
    }
    let mut compiled = GlobMatcher::new("*.rs").expect("valid");
    assert!(compiled.is_match("a.rs"));
    assert!(!compiled.is_match("a.txt"), "the memo is cleared per path");
    assert!(compiled.is_match("b.rs"));
}

/// The reference applies no pattern-length or alternate-count caps: a
/// 2000-char entry and a 300-alternative brace list both search.
#[test]
fn long_and_wide_patterns_are_accepted() {
    let long = "a".repeat(2000);
    assert!(glob_match(&format!("{long}.txt"), &format!("{long}.txt")));
    let alternatives: Vec<String> = (1..=300).map(|index| format!("a{index}.txt")).collect();
    let pattern = format!("{{{}}}", alternatives.join(","));
    let mut compiled = GlobMatcher::new(&pattern).expect("300 alternatives compile");
    assert!(compiled.is_match("a1.txt"));
    assert!(compiled.is_match("a300.txt"));
    assert!(!compiled.is_match("a301.txt"));
}

/// rg refuses a brace group nested inside another by name; sibling groups
/// are an ordinary cartesian product.
#[test]
fn a_nested_alternate_group_is_refused() {
    let error = GlobMatcher::new("{a.txt,{a.txt,b.txt}}")
        .err()
        .expect("a nested alternate group is refused");
    assert_eq!(
        error,
        "rg: error parsing glob '{a.txt,{a.txt,b.txt}}': nested alternate groups are not allowed"
    );
    let mut compiled =
        GlobMatcher::new("{a,b,c,d,e,f}{a,b,c,d,e,f}").expect("sibling groups expand");
    assert!(compiled.is_match("af"));
    assert!(!compiled.is_match("ag"));
}

/// A long chain of sibling groups expands iteratively: 20,000 `{a}`
/// groups must not descend the expander once per group.
#[test]
fn a_long_brace_chain_expands_iteratively() {
    let chain = "{a}".repeat(20_000);
    let mut expanded = Vec::new();
    expand_glob_braces(&chain, &mut expanded).expect("the chain expands");
    assert_eq!(expanded, vec!["a".repeat(20_000)]);
}

/// The glob list split keeps a comma inside a class and one escaped, and
/// splits a top-level comma into separate entries.
#[test]
fn the_glob_list_split_respects_classes_and_escapes() {
    assert_eq!(split_glob_list("[a,b].txt"), ["[a,b].txt"]);
    assert_eq!(split_glob_list("a\\,b"), ["a\\,b"]);
    assert_eq!(split_glob_list("a,b"), ["a", "b"]);
    // Each form compiles as one entry: the class comma is a class member
    // and the escaped comma a literal, while a top-level comma is a list.
    assert!(glob_match("[a,b].txt", ",.txt"));
    assert!(glob_match("a\\,b", "a,b"));
    assert!(!glob_match("a\\,b", "ab"));
    assert!(glob_match("a,b", "a"));
    assert!(glob_match("a,b", "b"));
}

/// The display path follows the root's spelling (measured 2026-11-28).
#[cfg(not(windows))]
#[test]
fn the_display_path_follows_the_root_spelling() {
    let root = sandbox("glob-display");
    let outside_root = sandbox("glob-display-outside");
    let cwd = root.path();
    std::fs::create_dir_all(cwd.join("sub")).expect("sub");
    let inside = cwd.join("sub/nested.txt");
    std::fs::write(&inside, "x").expect("inside");
    let outside = outside_root.path().join("outside.txt");
    std::fs::write(&outside, "x").expect("outside");
    let shown = |path: &Path| path.to_string_lossy().replace('\\', "/");
    assert_eq!(search_display_path(None, &inside, cwd), "sub/nested.txt");
    assert_eq!(search_display_path(Some("."), &inside, cwd), "sub/nested.txt");
    assert_eq!(search_display_path(Some("sub"), &inside, cwd), "sub/nested.txt");
    assert_eq!(search_display_path(Some("sub"), &outside, cwd), shown(&outside));
    let absolute_root = cwd.to_str().expect("cwd spelling");
    assert_eq!(search_display_path(Some(absolute_root), &inside, cwd), shown(&inside));
}

// ---------------------------------------------------------------------------
// Glob walk, ordering and result shapes
// ---------------------------------------------------------------------------

fn answered_content(outcome: FileOutcome) -> String {
    match outcome {
        FileOutcome::Answered(result) => result.content.as_str().unwrap_or_default().to_owned(),
        other => panic!("expected a result: {other:?}"),
    }
}

#[test]
fn glob_and_grep_answer_the_measured_result_shapes() {
    let root = sandbox("globgrep-shapes");
    std::fs::create_dir_all(root.path().join("src")).expect("dir");
    std::fs::write(root.path().join("alpha.txt"), "hello world\nsecond hello line\nthird\n")
        .expect("alpha");
    std::fs::write(root.path().join("beta.md"), "hello markdown\n").expect("beta");
    std::fs::write(root.path().join("src/main.rs"), "fn main() { hello }\n").expect("main");
    let host = mock_host(root.path());
    let content = answered_content;
    let glob = |input: Value| content(glob_execute(&input, &host));
    let grep = |input: Value| content(grep_execute(&input, &host));
    // Glob: matching paths, oldest first; a miss is "No files found".
    assert_eq!(glob(json!({"pattern": "*.txt"})), "alpha.txt");
    assert_eq!(glob(json!({"pattern": "**/*.txt"})), "alpha.txt");
    assert_eq!(glob(json!({"pattern": "*.nope"})), "No files found");
    // An empty pattern matches every file, as ripgrep's `--glob ''` does
    // (measured 2026-12-16, hp-tool-edge-values-probe).
    let star = glob(json!({"pattern": "*"}));
    let empty = glob(json!({"pattern": ""}));
    assert_eq!(empty, star);
    assert!(empty.contains("alpha.txt"), "{empty}");
    // Grep: the three measured output modes.
    let files = grep(json!({"pattern": "hello", "path": "beta.md"}));
    assert_eq!(files, "Found 1 file\nbeta.md");
    let content_mode =
        grep(json!({"pattern": "hello", "path": "alpha.txt", "output_mode": "content"}));
    // A single-file search prints no file name, as the reference does.
    assert_eq!(content_mode, "1:hello world\n2:second hello line");
    let with_context =
        grep(json!({"pattern": "hello", "path": "alpha.txt", "output_mode": "content", "-A": 1}));
    assert_eq!(with_context, "1:hello world\n2:second hello line\n3-third");
    let counts = grep(json!({"pattern": "hello", "path": "alpha.txt", "output_mode": "count"}));
    assert_eq!(counts, "alpha.txt:2\n\nFound 2 total occurrences across 1 file.");
    // The count summary names every matching file, not only the emitted
    // page, and the pagination tag follows the reference's wording.
    let limited_counts =
        grep(json!({"pattern": "hello", "path": ".", "output_mode": "count", "head_limit": 1}));
    let (emitted, summary) = limited_counts.split_once("\n\n").expect("a count summary");
    assert_eq!(emitted.lines().count(), 1, "{limited_counts}");
    assert_eq!(summary, "Found 4 total occurrences across 3 files. with pagination = limit: 1");
    // Offset pagination carries both halves in the footer.
    let offset = grep(
        json!({"pattern": "hello", "path": "alpha.txt", "output_mode": "content", "head_limit": 1, "offset": 1}),
    );
    assert_eq!(
        offset, "2:second hello line\n\n[Showing results with pagination = offset: 1]",
        "the limit tag appears only when it actually truncated"
    );
    let miss = grep(json!({"pattern": "zzz", "path": "."}));
    assert_eq!(miss, "No files found");
}

/// The reference's walk silently skips a directory it cannot read: the
/// unreadable subtree is omitted with no cut, so `Glob` reports the
/// shorter list as complete and appends no "more matches" note, and Grep
/// invents no truncation output either.
#[test]
fn an_unreadable_directory_is_skipped_silently() {
    use std::os::unix::fs::PermissionsExt;
    let root = sandbox("walk-skip");
    std::fs::create_dir_all(root.path().join("closed")).expect("dir");
    std::fs::write(root.path().join("closed/hidden.txt"), "needle").expect("file");
    std::fs::write(root.path().join("visible.txt"), "needle").expect("visible file");
    let closed = root.path().join("closed");
    let _restore = ModeRestore::new(&closed, 0o755);
    let mut permissions = std::fs::metadata(&closed).expect("metadata").permissions();
    permissions.set_mode(0o000);
    std::fs::set_permissions(&closed, permissions).expect("unreadable dir");
    let host = mock_host(root.path());
    let mut walked = Vec::new();
    walk_files(root.path(), &mut walked, &host);
    assert!(
        !walked.iter().any(|file| file.ends_with("hidden.txt")),
        "the unreadable directory is omitted: {walked:?}"
    );
    let FileOutcome::Answered(result) = glob_execute(&json!({"pattern": "**/*.txt"}), &host) else {
        panic!("the glob returns a result");
    };
    assert_eq!(result.tool_use_result["numFiles"], 1, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["truncated"], false, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["countIsComplete"], true, "{}", result.tool_use_result);
    assert_eq!(
        result.content.as_str().unwrap_or_default(),
        "visible.txt",
        "the skipped directory adds no note"
    );
    let grep = |mode: &str| -> (String, Value) {
        let input = if mode.is_empty() {
            json!({"pattern": "needle", "path": "."})
        } else {
            json!({"pattern": "needle", "path": ".", "output_mode": mode})
        };
        let FileOutcome::Answered(result) = grep_execute(&input, &host) else {
            panic!("the grep returns a result");
        };
        (result.content.as_str().unwrap_or_default().to_owned(), result.tool_use_result)
    };
    let (files, structured) = grep("");
    assert_eq!(files, "Found 1 file\nvisible.txt", "{structured}");
    assert_eq!(structured["numFiles"], 1, "{structured}");
    assert!(structured["truncated"].is_null(), "{structured}");
    assert!(structured["countIsComplete"].is_null(), "{structured}");
    let (content, structured) = grep("content");
    assert_eq!(content, "visible.txt:1:needle", "{structured}");
    assert!(!content.contains("more than"), "{content}");
    let (counted, structured) = grep("count");
    assert_eq!(counted, "visible.txt:1\n\nFound 1 total occurrence across 1 file.", "{structured}");
}

/// `Glob` keeps the first 100 matches and reports the exact total behind
/// the cut with the reference's sentence.
#[test]
fn glob_caps_its_result_set_and_reports_the_total() {
    let root = sandbox("glob-cap");
    for index in 0..102 {
        std::fs::write(root.path().join(format!("file{index:03}.txt")), "x").expect("file");
    }
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = glob_execute(&json!({"pattern": "*.txt"}), &host) else {
        panic!("the glob returns a result");
    };
    assert_eq!(result.tool_use_result["numFiles"], GLOB_RESULT_LIMIT, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["totalMatches"], 102, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["truncated"], true, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["countIsComplete"], true, "{}", result.tool_use_result);
    assert_eq!(
        result.tool_use_result["filenames"].as_array().map(Vec::len),
        Some(GLOB_RESULT_LIMIT),
        "{}",
        result.tool_use_result
    );
    let content = result.content.as_str().unwrap_or_default();
    let mut lines = content.lines();
    assert_eq!(lines.clone().count(), GLOB_RESULT_LIMIT + 1, "{content}");
    assert_eq!(
        lines.nth(GLOB_RESULT_LIMIT),
        Some(
            "(Showing 100 of 102 matching files; 2 more are not listed. Narrow the pattern or path to see the rest.)"
        ),
        "{content}"
    );
}

/// Glob lists matches oldest first, as `rg --files --sort=modified` does;
/// with the cap, the retained subset is the oldest.
#[test]
fn glob_sorts_matches_oldest_first() {
    let root = sandbox("glob-order");
    let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    // 102 files whose mtime order is the reverse of their name order, so
    // both a name-sorted listing and a newest-first cap fail the checks.
    // Excluding two newest files makes a truncate-before-sort slip need
    // the exact two-entry readdir order, not one.
    for index in 0..102u64 {
        let path = root.path().join(format!("file{index:03}.txt"));
        std::fs::write(&path, "x").expect("file");
        set_modified(&path, base + Duration::from_secs(102 - index));
    }
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = glob_execute(&json!({"pattern": "*.txt"}), &host) else {
        panic!("the glob returns a result");
    };
    let oldest: Vec<String> = (2..=101).rev().map(|index| format!("file{index:03}.txt")).collect();
    assert_eq!(
        result.tool_use_result["filenames"],
        json!(oldest),
        "the retained subset is the oldest 100, oldest first: {}",
        result.tool_use_result
    );
    assert_eq!(result.tool_use_result["numFiles"], GLOB_RESULT_LIMIT, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["totalMatches"], 102, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["truncated"], true, "{}", result.tool_use_result);
    let content = result.content.as_str().unwrap_or_default();
    assert!(
        content.ends_with(
            "(Showing 100 of 102 matching files; 2 more are not listed. Narrow the pattern or path to see the rest.)"
        ),
        "{content}"
    );
}

/// The reference's `rg --sort=modified` is a stable mtime sort, so equal
/// mtimes keep its walk order, and that walk order is the directory's
/// readdir order rather than any name comparator; a name tiebreak
/// diverges from the reference on ties (row 38fc7d34).
#[test]
fn glob_keeps_the_walk_order_on_equal_mtimes() {
    let root = sandbox("glob-tie");
    let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    for name in ["a.txt", "b.txt", "c.txt"] {
        let path = root.path().join(name);
        std::fs::write(&path, "x").expect("file");
        set_modified(&path, mtime);
    }
    // The rule under test: equal mtimes keep the walk order, and the
    // walk order is the directory's own readdir order.
    let mut expected = Vec::new();
    for entry in std::fs::read_dir(root.path()).expect("dir") {
        let entry = entry.expect("entry");
        if entry.file_type().expect("type").is_file() {
            expected.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    assert_eq!(expected.len(), 3, "the walk lists all three files");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = glob_execute(&json!({"pattern": "*.txt"}), &host) else {
        panic!("the glob returns a result");
    };
    assert_eq!(
        result.tool_use_result["filenames"],
        json!(expected),
        "equal mtimes keep the walk order: {}",
        result.tool_use_result
    );
}

/// The reference's comparator places an entry whose stat failed after
/// every entry that has a time, so the unstatable `d/x.txt` (a mode-0444
/// subdirectory: listable, not traversable) comes back last (row 858da7f8).
#[test]
fn glob_sorts_a_failed_stat_last() {
    use std::os::unix::fs::PermissionsExt;
    let root = sandbox("glob-statfail");
    std::fs::create_dir_all(root.path().join("d")).expect("dir");
    let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    for name in ["a.txt", "d/x.txt"] {
        let path = root.path().join(name);
        std::fs::write(&path, "x").expect("file");
        set_modified(&path, mtime);
    }
    let unstatable = root.path().join("d");
    let _restore = ModeRestore::new(&unstatable, 0o755);
    std::fs::set_permissions(&unstatable, std::fs::Permissions::from_mode(0o444))
        .expect("unstatable dir");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = glob_execute(&json!({"pattern": "**/*.txt"}), &host) else {
        panic!("the glob returns a result");
    };
    assert_eq!(
        result.tool_use_result["filenames"],
        json!(["a.txt", "d/x.txt"]),
        "a failed stat sorts after every entry that has a time: {}",
        result.tool_use_result
    );
    assert_eq!(result.content, "a.txt\nd/x.txt");
}

/// `CLAUDE_CODE_GLOB_TIMEOUT_SECONDS` follows the env int schema (`lc`,
/// min 1), with the 20-second default (60 under WSL), and a past deadline
/// stops the walk with no collected files.
#[test]
fn glob_timeout_reads_the_env_int_schema_and_walks_to_the_deadline() {
    let mut host = mock_host(Path::new("/"));
    for value in ["1", " 1 ", "01", "1.0", "+1", "1e0"] {
        host.set_env("CLAUDE_CODE_GLOB_TIMEOUT_SECONDS", value);
        assert_eq!(
            glob_timeout_seconds_from(host.env_number("CLAUDE_CODE_GLOB_TIMEOUT_SECONDS"), false),
            1.0,
            "{value}"
        );
    }
    for value in [Some("0"), Some("0.5"), Some("abc"), Some("-5"), None] {
        match value {
            Some(value) => host.set_env("CLAUDE_CODE_GLOB_TIMEOUT_SECONDS", value),
            None => host.clear_env("CLAUDE_CODE_GLOB_TIMEOUT_SECONDS"),
        }
        let raw = host.env_number("CLAUDE_CODE_GLOB_TIMEOUT_SECONDS");
        assert_eq!(glob_timeout_seconds_from(raw, false), 20.0, "{value:?}");
        assert_eq!(glob_timeout_seconds_from(raw, true), 60.0, "{value:?}");
    }
    let root = sandbox("glob-timeout-walk");
    std::fs::write(root.path().join("alpha.txt"), "x").expect("file");
    let host = mock_host(root.path());
    let mut files = Vec::new();
    assert!(walk_files_matching_until(
        root.path(),
        "**/*.txt",
        &mut files,
        Some(Instant::now()),
        &host,
    ));
    assert!(files.is_empty());
}

/// The ripgrep timeout sentence states the platform default: 20 seconds,
/// or 60 on WSL, regardless of the configured timeout.
#[test]
fn ripgrep_timeout_message_formats_the_wsl_default() {
    assert_eq!(
        ripgrep_timeout_message(false),
        "Ripgrep search timed out after 20 seconds. The search may have matched files but did not complete in time. Try searching a more specific path or pattern."
    );
    assert_eq!(
        ripgrep_timeout_message(true),
        "Ripgrep search timed out after 60 seconds. The search may have matched files but did not complete in time. Try searching a more specific path or pattern."
    );
}

/// `CLAUDE_CODE_GLOB_HIDDEN` off prunes a hidden directory while the
/// glob's positive pattern still whitelists a hidden file; the parser
/// follows the reference's `De(env || "true")` spellings (measured
/// 2026-12-22, hp-glob-ignore-hidden-env-probe).
#[test]
fn glob_honors_the_hidden_env_toggle() {
    for (value, expected) in [
        (None, true),
        (Some(""), true),
        (Some(" TRUE "), true),
        (Some("1"), true),
        (Some("yes"), true),
        (Some("on"), true),
        (Some("false"), false),
        (Some("0"), false),
        (Some("no"), false),
        (Some("off"), false),
        (Some("FALSE"), false),
        (Some("2"), false),
        (Some(" false "), false),
        (Some(" "), false),
    ] {
        let mut host = mock_host(Path::new("/"));
        if let Some(value) = value {
            host.set_env("CLAUDE_CODE_GLOB_HIDDEN", value);
        }
        assert_eq!(glob_env_flag("CLAUDE_CODE_GLOB_HIDDEN", &host), expected, "{value:?}");
    }
    let root = sandbox("glob-hidden");
    std::fs::create_dir_all(root.path().join(".hidden-dir")).expect("hidden dir");
    std::fs::create_dir_all(root.path().join("ignored-dir")).expect("ignored dir");
    for file in [
        "visible.txt",
        ".hidden.txt",
        ".hidden-dir/inside.txt",
        "ignored.txt",
        "ignored-dir/inside.txt",
    ] {
        std::fs::write(root.path().join(file), "x\n").expect("file");
    }
    std::fs::write(root.path().join(".ignore"), "ignored.txt\nignored-dir/\n").expect("ignore");
    let mut host = mock_host(root.path());
    host.set_env("CLAUDE_CODE_GLOB_HIDDEN", "false");
    let FileOutcome::Answered(result) = glob_execute(&json!({"pattern": "**/*.txt"}), &host) else {
        panic!("the glob returns a result");
    };
    let mut names: Vec<&str> = result.tool_use_result["filenames"]
        .as_array()
        .expect("filenames")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [".hidden.txt", "ignored-dir/inside.txt", "ignored.txt", "visible.txt"],
        "{}",
        result.tool_use_result
    );
}

/// `CLAUDE_CODE_GLOB_NO_IGNORE` off honors `.ignore` and `.rgignore`
/// (pruning ignored directories while the positive glob whitelists an
/// ignored file); the parser follows the reference's `De(env || "true")`
/// spellings (measured 2026-12-22, hp-glob-ignore-hidden-env-probe).
#[test]
fn glob_honors_the_no_ignore_env_toggle() {
    for (value, expected) in [
        (None, true),
        (Some(""), true),
        (Some(" TRUE "), true),
        (Some("1"), true),
        (Some("yes"), true),
        (Some("on"), true),
        (Some("false"), false),
        (Some("0"), false),
        (Some("no"), false),
        (Some("off"), false),
        (Some("FALSE"), false),
        (Some("2"), false),
        (Some(" false "), false),
        (Some(" "), false),
    ] {
        let mut host = mock_host(Path::new("/"));
        if let Some(value) = value {
            host.set_env("CLAUDE_CODE_GLOB_NO_IGNORE", value);
        }
        assert_eq!(glob_env_flag("CLAUDE_CODE_GLOB_NO_IGNORE", &host), expected, "{value:?}");
    }
    let root = sandbox("glob-ignore");
    std::fs::create_dir_all(root.path().join("ignored-dir")).expect("ignored dir");
    std::fs::create_dir_all(root.path().join("rgdir")).expect("rg ignored dir");
    for file in [
        "visible.txt",
        "ignored.txt",
        "ignored-dir/inside.txt",
        "rg-ignored.txt",
        "rgdir/inside.txt",
    ] {
        std::fs::write(root.path().join(file), "x\n").expect("file");
    }
    std::fs::write(root.path().join(".ignore"), "ignored.txt\nignored-dir/\n").expect("ignore");
    std::fs::write(root.path().join(".rgignore"), "rg-ignored.txt\nrgdir/\n").expect("rgignore");
    let glob = |host: &MockHost| -> Vec<String> {
        let FileOutcome::Answered(result) = glob_execute(&json!({"pattern": "**/*.txt"}), host)
        else {
            panic!("the glob returns a result");
        };
        let mut names: Vec<String> = result.tool_use_result["filenames"]
            .as_array()
            .expect("filenames")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        names.sort_unstable();
        names
    };
    let mut host = mock_host(root.path());
    assert_eq!(
        glob(&host),
        [
            "ignored-dir/inside.txt",
            "ignored.txt",
            "rg-ignored.txt",
            "rgdir/inside.txt",
            "visible.txt"
        ],
        "the default --no-ignore lists everything"
    );
    host.set_env("CLAUDE_CODE_GLOB_NO_IGNORE", "false");
    let filtered = glob(&host);
    host.clear_env("CLAUDE_CODE_GLOB_NO_IGNORE");
    assert_eq!(
        filtered,
        ["ignored.txt", "rg-ignored.txt", "visible.txt"],
        "both directory lists pruned and the whitelisted files kept"
    );
}

/// Glob's walk has no VCS exclusion: the reference's `rg --files --hidden
/// --no-ignore` lists `.git` contents too.
#[test]
fn glob_lists_git_directory_files() {
    let root = sandbox("glob-git");
    std::fs::create_dir_all(root.path().join(".git")).expect("git dir");
    std::fs::write(root.path().join(".git/keep.txt"), "x").expect("git file");
    std::fs::write(root.path().join("top.txt"), "x").expect("top file");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = glob_execute(&json!({"pattern": "**/*.txt"}), &host) else {
        panic!("the glob returns a result");
    };
    let names = result.tool_use_result["filenames"]
        .as_array()
        .expect("filenames")
        .iter()
        .filter_map(|name| name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&".git/keep.txt"), "the .git file is listed: {names:?}");
}

/// A path that exists but is not a directory gets the reference's own
/// sentence; only the missing-path message carries the cwd note.
#[test]
fn glob_reports_a_non_directory_path() {
    let root = sandbox("glob-path");
    std::fs::write(root.path().join("plain.txt"), "x").expect("file");
    let host = mock_host(root.path());
    let FileOutcome::Failed { message } =
        glob_execute(&json!({"pattern": "*", "path": "plain.txt"}), &host)
    else {
        panic!("a file path is refused");
    };
    assert_eq!(message, "Path is not a directory: plain.txt");
    let FileOutcome::Failed { message } =
        glob_execute(&json!({"pattern": "*", "path": "missing"}), &host)
    else {
        panic!("a missing path is refused");
    };
    assert!(
        message.starts_with(
            "Directory does not exist: missing. Note: your current working directory is "
        ),
        "{message}"
    );
}

/// A pattern rg rejects is answered with the reference's rejection
/// envelope: its sentence, a newline, then rg's own diagnostic. Covers
/// Glob's invalid glob and Grep's three arms (regex, glob, file type).
#[test]
fn a_rejected_search_reports_the_reference_envelope() {
    let root = sandbox("glob-bad");
    let host = mock_host(root.path());
    let rejected = |tool: &str, input: Value| -> String {
        let outcome = match tool {
            "Glob" => glob_execute(&input, &host),
            "Grep" => grep_execute(&input, &host),
            other => panic!("unexpected tool {other}"),
        };
        let FileOutcome::Failed { message } = outcome else {
            panic!("the {tool} call is refused");
        };
        message
    };
    assert_eq!(
        rejected("Glob", json!({"pattern": "["})),
        "Search failed \u{2014} ripgrep rejected the pattern, glob, or file type without searching:\nrg: error parsing glob '[': unclosed character class; missing ']'"
    );
    assert_eq!(
        rejected("Grep", json!({"pattern": "[abc"})),
        "Search failed \u{2014} ripgrep rejected the pattern, glob, or file type without searching:\nrg: regex parse error:\n    (?:[abc)\n       ^\nerror: unclosed character class"
    );
    assert_eq!(
        rejected("Grep", json!({"pattern": "(?=ab)a"})),
        "Search failed \u{2014} ripgrep rejected the pattern, glob, or file type without searching:\nrg: regex parse error:\n    (?:(?=ab)a)\n       ^^^\nerror: look-around, including look-ahead and look-behind, is not supported\n\nConsider enabling PCRE2 with the --pcre2 flag, which can handle backreferences\nand look-around."
    );
    assert_eq!(
        rejected("Grep", json!({"pattern": "(a)\\1"})),
        "Search failed \u{2014} ripgrep rejected the pattern, glob, or file type without searching:\nrg: regex parse error:\n    (?:(a)\\1)\n          ^^\nerror: backreferences are not supported\n\nConsider enabling PCRE2 with the --pcre2 flag, which can handle backreferences\nand look-around."
    );
    assert_eq!(
        rejected("Grep", json!({"pattern": "x", "glob": "[abc"})),
        "Search failed \u{2014} ripgrep rejected the pattern, glob, or file type without searching:\nrg: error parsing glob '[abc': unclosed character class; missing ']'"
    );
    assert_eq!(
        rejected("Grep", json!({"pattern": "x", "type": "nosuchtype"})),
        "Search failed \u{2014} ripgrep rejected the pattern, glob, or file type without searching:\nrg: unrecognized file type: nosuchtype"
    );
}

// ---------------------------------------------------------------------------
// Grep content, context, pagination and filters
// ---------------------------------------------------------------------------

/// `-o` emits one entry per regex match, so the total (and the pagination
/// marker) counts matches, not matching lines.
#[test]
fn grep_only_matching_counts_emitted_matches() {
    let root = sandbox("grep-only");
    std::fs::write(root.path().join("a.txt"), "foo foo\n").expect("file");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = grep_execute(
        &json!({"pattern": "foo", "path": "a.txt", "output_mode": "content", "-o": true, "head_limit": 1}),
        &host,
    ) else {
        panic!("the -o search returns a result");
    };
    assert_eq!(result.tool_use_result["numLines"], 1, "{}", result.tool_use_result);
    assert_eq!(
        result.tool_use_result["totalLines"], 2,
        "both matches are counted: {}",
        result.tool_use_result
    );
    let content = result.content.as_str().unwrap_or_default();
    assert!(
        content.contains("[Showing results with pagination = limit: 1]"),
        "the second match is not dropped silently: {content}"
    );
    // The default limit over one line of many matches keeps the marker.
    std::fs::write(root.path().join("b.txt"), "foo ".repeat(300)).expect("long file");
    let FileOutcome::Answered(result) = grep_execute(
        &json!({"pattern": "foo", "path": "b.txt", "output_mode": "content", "-o": true}),
        &host,
    ) else {
        panic!("the long -o search returns a result");
    };
    assert_eq!(result.tool_use_result["numLines"], 250, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["totalLines"], 300);
    assert_eq!(result.tool_use_result["appliedLimit"], 250);
}

/// An unvalidated trailing-context count is bounded by the file's own
/// end: `-A 100000000` must not build a hundred-million-entry set.
#[test]
fn grep_bounds_the_after_context_set() {
    let root = sandbox("grep-after");
    std::fs::write(root.path().join("a.txt"), "foo\nbar\n").expect("file");
    let host = mock_host(root.path());
    let started = Instant::now();
    let FileOutcome::Answered(result) = grep_execute(
        &json!({"pattern": "foo", "path": "a.txt", "output_mode": "content", "-A": 100_000_000}),
        &host,
    ) else {
        panic!("the bounded context search returns a result");
    };
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the huge -A returned in {:?}",
        started.elapsed()
    );
    assert_eq!(
        result.content.as_str().unwrap_or_default(),
        "1:foo\n2-bar",
        "only the file's own trailing line is context"
    );
}

/// The reference's empty-page sentences, in all three modes.
#[test]
fn grep_empty_pages_use_the_reference_sentences() {
    let root = sandbox("grep-empty");
    std::fs::write(root.path().join("a.txt"), "foo\n").expect("file");
    let host = mock_host(root.path());
    let content = answered_content;
    assert_eq!(
        content(grep_execute(
            &json!({"pattern": "zzz", "path": "a.txt", "output_mode": "content"}),
            &host,
        )),
        "No matches found"
    );
    assert_eq!(
        content(grep_execute(
            &json!({"pattern": "foo", "path": "a.txt", "output_mode": "content", "offset": 5}),
            &host,
        )),
        "No entries at this offset\n\n[Showing results with pagination = offset: 5]"
    );
    let counted = content(grep_execute(
        &json!({"pattern": "zzz", "path": "a.txt", "output_mode": "count"}),
        &host,
    ));
    assert_eq!(counted, "No matches found\n\nFound 0 total occurrences across 0 files.");
    assert_eq!(
        content(grep_execute(&json!({"pattern": "foo", "path": ".", "offset": 5}), &host,)),
        "No entries at this offset. [Showing results with pagination = offset: 5]"
    );
}

/// A newline-free file larger than the line cap is scanned through its
/// retained prefix rather than becoming one allocation, and an unlimited
/// `head_limit: 0` still bounds its stored match set.
#[test]
fn grep_bounds_a_newline_free_file_and_its_match_cap() {
    let root = sandbox("grep-caps");
    std::fs::write(root.path().join("huge.txt"), "needle".repeat(2_800_000)).expect("huge file");
    let host = mock_host(root.path());
    let started = Instant::now();
    let FileOutcome::Answered(result) =
        grep_execute(&json!({"pattern": "needle", "path": "huge.txt"}), &host)
    else {
        panic!("the bounded scan returns a result");
    };
    assert_eq!(
        result.content.as_str().unwrap_or_default(),
        "Found 1 file\nhuge.txt",
        "the match in the retained prefix still counts"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the newline-free file was scanned in {:?}",
        started.elapsed()
    );
    let mut many = String::with_capacity((MAX_GREP_MATCHES + 1) * 2);
    for _ in 0..=MAX_GREP_MATCHES {
        many.push_str("x\n");
    }
    std::fs::write(root.path().join("many.txt"), many).expect("many");
    let FileOutcome::Answered(result) = grep_execute(
        &json!({"pattern": "x", "path": "many.txt", "output_mode": "content", "head_limit": 0}),
        &host,
    ) else {
        panic!("the match-capped search returns a result");
    };
    assert!(result.tool_use_result["truncated"].is_null(), "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["numLines"], MAX_GREP_MATCHES);
}

/// A densely matching large file reports the exact emitted total while
/// retaining only the head-limit window, rather than materialising the
/// whole file.
#[test]
fn grep_bounds_its_work_before_the_head_limit() {
    let root = sandbox("grep-bound");
    let mut text = String::with_capacity(2_000_000 * 7);
    for _ in 0..2_000_000 {
        text.push_str("needle\n");
    }
    std::fs::write(root.path().join("big.txt"), &text).expect("big file");
    drop(text);
    let host = mock_host(root.path());
    let started = Instant::now();
    let FileOutcome::Answered(result) = grep_execute(
        &json!({"pattern": "needle", "path": "big.txt", "output_mode": "content", "head_limit": 10}),
        &host,
    ) else {
        panic!("the bounded search returns a result");
    };
    assert_eq!(result.tool_use_result["numLines"], 10, "{}", result.tool_use_result);
    assert_eq!(
        result.tool_use_result["totalLines"], 2_000_000,
        "the full emitted length is counted exactly: {}",
        result.tool_use_result
    );
    let content = result.content.as_str().unwrap_or_default();
    let emitted = content.lines().filter(|line| !line.is_empty() && !line.starts_with('[')).count();
    assert_eq!(emitted, 10, "{content}");
    // A machine tolerance, not the behaviour: the counts above are what
    // pin the bounded search. A loaded box has measured 11.3 s on this
    // 14 MB fixture, so the bound is wide enough that only a real hang
    // or a full materialisation trips it.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "bounded work took {:?}",
        started.elapsed()
    );
}

/// The reference's `validateInput` refuses a negative or fractional
/// pagination value instead of defaulting it.
#[test]
fn grep_refuses_invalid_pagination_values() {
    let root = sandbox("grep-page");
    std::fs::write(root.path().join("a.txt"), "foo\n").expect("file");
    let host = mock_host(root.path());
    let refused = |input: Value| -> String {
        match grep_execute(&input, &host) {
            FileOutcome::Failed { message } => message,
            other => panic!("expected a refusal: {other:?}"),
        }
    };
    assert_eq!(
        refused(json!({"pattern": "foo", "head_limit": -1})),
        "<tool_use_error>head_limit must be a whole number of 0 or more, got -1. Pass 0 for unlimited.</tool_use_error>"
    );
    assert_eq!(
        refused(json!({"pattern": "foo", "offset": -2})),
        "<tool_use_error>offset must be a whole number of 0 or more, got -2.</tool_use_error>"
    );
    assert_eq!(
        refused(json!({"pattern": "foo", "head_limit": 1.5})),
        "<tool_use_error>head_limit must be a whole number of 0 or more, got 1.5. Pass 0 for unlimited.</tool_use_error>"
    );
}

/// A supplied path that does not exist is the reference's bare error
/// sentence, not an empty "No files found" result.
#[test]
fn grep_reports_a_missing_path_with_the_reference_sentence() {
    let root = sandbox("grep-missing");
    let host = mock_host(root.path());
    let FileOutcome::Failed { message } =
        grep_execute(&json!({"pattern": "foo", "path": "missing.txt"}), &host)
    else {
        panic!("the missing path is a failed tool result");
    };
    let cwd = std::fs::canonicalize(root.path()).expect("cwd");
    assert_eq!(
        message,
        format!(
            "Path does not exist: missing.txt. Note: your current working directory is {}.",
            cwd.display()
        )
    );
}

/// A `type` filter matches ripgrep's `--type-list` globs over the file
/// name: filename patterns, bracket/case classes and full extension sets,
/// with an unknown type refused by name.
#[test]
fn grep_type_filter_uses_the_registry() {
    let root = sandbox("grep-type");
    let files = [
        "j1/a.js",
        "j2/a.mjs",
        "j3/a.vue",
        "j4/a.jsx",
        "j5/a.cjs",
        "r1/a.rs",
        "t1/a.ts",
        "t2/a.tsx",
        "t3/a.cts",
        "t4/a.mts",
        "p1/a.pyi",
        "md1/a.md",
        "ja1/a.jsp",
        "d1/Dockerfile",
        "d2/Dockerfile.dev",
        "d3/foo.dockerfile",
        "m1/Makefile",
        "m2/makefile",
        "m3/GNUmakefile",
        "m4/BSDmakefile",
        "m5/foo.mk",
        "m6/foo.mak",
        "m7/foo.make",
        "cm1/CMakeLists.txt",
        "cm2/foo.cmake",
        "me1/meson.build",
        "me2/meson_options.txt",
        "ba1/BUILD",
        "ba2/WORKSPACE",
        "ba3/foo.BUILD",
        "ba4/foo.bzl",
        "ru1/Gemfile",
        "ru2/Rakefile",
        "ru3/config.ru",
        "ru4/a.rb",
        "ru5/a.rbw",
        "ru6/foo.erb",
        "li1/LICENSE",
        "li2/COPYING",
        "li3/LICENSE.md",
        "li4/COPYRIGHT",
        "ju1/a.ipynb",
        "ju2/b.jpynb",
        "sy1/a.service",
        "sy2/a.socket",
        "vi1/vimrc",
        "vi2/a.vim",
        "vi3/.vimrc",
        "pe1/a.pl",
        "pe2/a.pm",
        "pe3/a.pm6",
        "pe4/a.PL",
        "pe5/a.pod",
        "pe6/a.t",
        "ra1/a.p6",
        "ra2/a.pm6",
        "ra3/a.raku",
        "c1/a.c",
        "c2/b.h",
        "c3/d.H",
        "c4/e.h.in",
        "c5/f.cats",
        "x1/a.xml",
        "x2/b.xml.dist",
        "x3/c.XML",
        "cl1/a.clj",
        "cl2/a.edn",
        "cl3/a.cljscm",
        "cl4/a.cljx",
        "ph1/a.php",
        "ph2/a.php8",
        "ph3/a.pht",
        "ph4/a.php7",
        "to1/a.toml",
        "to2/Cargo.lock",
        "js1/a.json",
        "js2/composer.lock",
        "js3/a.sarif",
        "sh1/a.sh",
        "sh2/.bashrc",
        "sh3/a.bash",
        "sh4/a.fish",
    ];
    for file in files {
        let path = root.path().join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(&path, "needle").expect("file");
    }
    for line in RG_TYPES.lines() {
        let Some((kind, patterns)) = line.split_once(": ") else {
            continue;
        };
        assert!(GlobMatcher::new(patterns).is_ok(), "rg type {kind} must compile: {patterns}");
    }
    let host = mock_host(root.path());
    let names = |kind: &str| -> Vec<String> {
        let FileOutcome::Answered(result) =
            grep_execute(&json!({"pattern": "needle", "path": ".", "type": kind}), &host)
        else {
            panic!("the typed search returns a result");
        };
        let mut found: Vec<String> = result.tool_use_result["filenames"]
            .as_array()
            .expect("filenames")
            .iter()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect();
        found.sort();
        found
    };
    let cases: &[(&str, &[&str])] = &[
        ("js", &["j1/a.js", "j2/a.mjs", "j3/a.vue", "j4/a.jsx", "j5/a.cjs"]),
        ("rust", &["r1/a.rs"]),
        ("ts", &["t1/a.ts", "t2/a.tsx", "t3/a.cts", "t4/a.mts"]),
        ("py", &["p1/a.pyi"]),
        ("markdown", &["li3/LICENSE.md", "md1/a.md"]),
        ("java", &["ja1/a.jsp"]),
        ("docker", &["d1/Dockerfile", "d2/Dockerfile.dev"]),
        ("make", &["m1/Makefile", "m2/makefile", "m3/GNUmakefile", "m5/foo.mk", "m6/foo.mak"]),
        ("cmake", &["cm1/CMakeLists.txt", "cm2/foo.cmake"]),
        ("meson", &["me1/meson.build", "me2/meson_options.txt"]),
        ("bazel", &["ba1/BUILD", "ba2/WORKSPACE", "ba3/foo.BUILD", "ba4/foo.bzl"]),
        ("ruby", &["ru1/Gemfile", "ru2/Rakefile", "ru3/config.ru", "ru4/a.rb", "ru5/a.rbw"]),
        ("license", &["li1/LICENSE", "li2/COPYING", "li3/LICENSE.md", "li4/COPYRIGHT"]),
        ("jupyter", &["ju1/a.ipynb", "ju2/b.jpynb"]),
        ("systemd", &["sy1/a.service", "sy2/a.socket"]),
        ("vim", &["vi1/vimrc", "vi2/a.vim", "vi3/.vimrc"]),
        ("perl", &["pe1/a.pl", "pe2/a.pm", "pe4/a.PL", "pe6/a.t"]),
        ("raku", &["pe3/a.pm6", "ra1/a.p6", "ra2/a.pm6", "ra3/a.raku"]),
        ("c", &["c1/a.c", "c2/b.h", "c3/d.H", "c4/e.h.in", "c5/f.cats"]),
        ("xml", &["x1/a.xml", "x2/b.xml.dist"]),
        ("clojure", &["cl1/a.clj", "cl4/a.cljx"]),
        ("php", &["ph1/a.php", "ph2/a.php8", "ph3/a.pht", "ph4/a.php7"]),
        ("toml", &["to1/a.toml", "to2/Cargo.lock"]),
        ("json", &["js1/a.json", "js2/composer.lock", "js3/a.sarif"]),
        ("sh", &["sh1/a.sh", "sh2/.bashrc", "sh3/a.bash"]),
    ];
    for (kind, expected) in cases {
        let expected: Vec<String> = expected.iter().map(|name| (*name).to_owned()).collect();
        assert_eq!(names(kind), expected, "{kind}");
    }
    let FileOutcome::Failed { message } =
        grep_execute(&json!({"pattern": "needle", "path": ".", "type": "nosuchtype"}), &host)
    else {
        panic!("an unknown type is refused");
    };
    assert_eq!(
        message,
        format!("{SEARCH_FAILED_REJECTED}\nrg: unrecognized file type: nosuchtype")
    );
}

/// `multiline` makes `.` cross newlines and lets a pattern span lines, in
/// every output mode.
#[test]
fn grep_multiline_matches_across_lines() {
    let root = sandbox("grep-multi");
    std::fs::write(root.path().join("a.txt"), "alpha\nbeta\ngamma\n").expect("file");
    let host = mock_host(root.path());
    let content = |input: Value| answered_content(grep_execute(&input, &host));
    assert_eq!(
        content(json!({
            "pattern": "alpha\nbeta",
            "path": "a.txt",
            "output_mode": "content",
            "multiline": true
        })),
        "1:alpha\n2:beta"
    );
    assert_eq!(
        content(json!({
            "pattern": "alpha\nbeta",
            "path": "a.txt",
            "output_mode": "content"
        })),
        "No matches found",
        "without the flag the newline cannot be crossed"
    );
    assert_eq!(
        content(json!({"pattern": "alpha\nbeta", "path": ".", "multiline": true})),
        "Found 1 file\na.txt"
    );
    assert_eq!(
        content(json!({
            "pattern": "alpha\nbeta",
            "path": "a.txt",
            "output_mode": "count",
            "multiline": true
        })),
        "a.txt:1\n\nFound 1 total occurrence across 1 file."
    );
    // `-o` prints the matched text split across the lines it spans.
    assert_eq!(
        content(json!({
            "pattern": "pha\nbe",
            "path": "a.txt",
            "output_mode": "content",
            "multiline": true,
            "-o": true
        })),
        "1:pha\n2:be"
    );
}

/// A multiline match ending on a multi-byte character anchors its closing
/// line on a character boundary: the match spans both lines without
/// panicking inside the final character's bytes.
#[test]
fn grep_multiline_multibyte_match_tail() {
    let root = sandbox("grep-multiline-multibyte");
    std::fs::write(root.path().join("accent.txt"), "a\né").expect("file");
    let host = mock_host(root.path());
    let content = |input: Value| answered_content(grep_execute(&input, &host));
    for pattern in ["a..", "\\n.", "a\né"] {
        assert_eq!(
            content(json!({
                "pattern": pattern,
                "path": "accent.txt",
                "output_mode": "content",
                "multiline": true
            })),
            "1:a\n2:é",
            "{pattern}"
        );
    }
    assert_eq!(
        content(json!({
            "pattern": "\\n.",
            "path": "accent.txt",
            "output_mode": "content",
            "multiline": true,
            "-o": true
        })),
        "1:\n2:é",
        "only-matching keeps the newline-led first piece"
    );
}

/// A CRLF line is matched with its trailing carriage return and rendered
/// without it, so `$` sits after the `\r` while the displayed line drops
/// it.
#[test]
fn grep_matches_crlf_lines_with_their_carriage_return() {
    let root = sandbox("grep-crlf");
    std::fs::write(root.path().join("crlf.txt"), "one\r\ntwo\r\n").expect("file");
    let host = mock_host(root.path());
    let content = |input: Value| answered_content(grep_execute(&input, &host));
    assert_eq!(
        content(json!({
            "pattern": "one$",
            "path": "crlf.txt",
            "output_mode": "content"
        })),
        "No matches found"
    );
    assert_eq!(
        content(json!({
            "pattern": "one\\r$",
            "path": "crlf.txt",
            "output_mode": "content"
        })),
        "1:one"
    );
    assert_eq!(
        content(json!({
            "pattern": "two",
            "path": "crlf.txt",
            "output_mode": "content"
        })),
        "2:two"
    );
}

/// The reference's `--max-columns 500`: a longer matching or context line
/// is replaced by the marker that names its role.
#[test]
fn grep_omits_lines_past_500_columns() {
    let root = sandbox("grep-columns");
    let long_match = format!("needle{}", "x".repeat(500));
    let long_context = "y".repeat(501);
    std::fs::write(root.path().join("a.txt"), format!("{long_match}\n{long_context}\n"))
        .expect("file");
    let host = mock_host(root.path());
    let content = |input: Value| answered_content(grep_execute(&input, &host));
    assert_eq!(
        content(json!({
            "pattern": "needle",
            "path": "a.txt",
            "output_mode": "content"
        })),
        "1:[Omitted long matching line]"
    );
    assert_eq!(
        content(json!({
            "pattern": "needle",
            "path": "a.txt",
            "output_mode": "content",
            "-A": 1
        })),
        "1:[Omitted long matching line]\n2-[Omitted long context line]"
    );
}

/// The reference's 500-column omission counts UTF-16 code units on the
/// rendered line (a JS string length), not UTF-8 bytes or code points:
/// multibyte content at or under 500 units is shown, astral content past
/// 500 units is omitted, and a trailing CR is not counted.
#[test]
fn grep_counts_omission_in_utf16_code_units() {
    let root = sandbox("grep-utf16");
    std::fs::write(root.path().join("u500.txt"), format!("needle{}\n", "é".repeat(494)))
        .expect("file");
    std::fs::write(root.path().join("u501.txt"), format!("needle{}\n", "é".repeat(495)))
        .expect("file");
    std::fs::write(
        root.path().join("astral136.txt"),
        format!("needle{}\n", "\u{1F600}".repeat(130)),
    )
    .expect("file");
    std::fs::write(
        root.path().join("astral514.txt"),
        format!("needle{}\n", "\u{1F600}".repeat(254)),
    )
    .expect("file");
    std::fs::write(root.path().join("ctx.txt"), format!("needle\n{}\n", "é".repeat(260)))
        .expect("file");
    std::fs::write(root.path().join("crlf500.txt"), format!("needle{}\r\n", "é".repeat(494)))
        .expect("file");
    std::fs::write(root.path().join("crlf501.txt"), format!("needle{}\r\n", "é".repeat(495)))
        .expect("file");
    let host = mock_host(root.path());
    let content = |input: Value| answered_content(grep_execute(&input, &host));
    assert_eq!(
        content(json!({"pattern": "needle", "path": "u500.txt", "output_mode": "content"})),
        format!("1:needle{}", "é".repeat(494))
    );
    assert_eq!(
        content(json!({"pattern": "needle", "path": "u501.txt", "output_mode": "content"})),
        "1:[Omitted long matching line]"
    );
    assert_eq!(
        content(json!({"pattern": "needle", "path": "astral136.txt", "output_mode": "content"})),
        format!("1:needle{}", "\u{1F600}".repeat(130))
    );
    assert_eq!(
        content(json!({"pattern": "needle", "path": "astral514.txt", "output_mode": "content"})),
        "1:[Omitted long matching line]"
    );
    assert_eq!(
        content(json!({
            "pattern": "needle",
            "path": "ctx.txt",
            "output_mode": "content",
            "-A": 1
        })),
        format!("1:needle\n2-{}", "é".repeat(260))
    );
    assert_eq!(
        content(json!({"pattern": "needle", "path": "crlf500.txt", "output_mode": "content"})),
        format!("1:needle{}", "é".repeat(494))
    );
    assert_eq!(
        content(json!({"pattern": "needle", "path": "crlf501.txt", "output_mode": "content"})),
        "1:[Omitted long matching line]"
    );
}

/// A line past the 8 MiB per-line cap still reports a match in its
/// retained prefix with the omission marker instead of the whole line
/// disappearing.
#[test]
fn grep_truncates_a_line_past_the_per_line_cap() {
    let root = sandbox("grep-long");
    let mut matching = "needle".to_owned();
    matching.push_str(&"x".repeat(MAX_GREP_LINE + 128 * 1024));
    std::fs::write(root.path().join("long.txt"), &matching).expect("file");
    let mut quiet = "y".repeat(MAX_GREP_LINE + 128 * 1024);
    quiet.push_str("needle");
    std::fs::write(root.path().join("quiet.txt"), quiet).expect("file");
    let host = mock_host(root.path());
    let content = |path: &str, pattern: &str| {
        answered_content(grep_execute(
            &json!({"pattern": pattern, "path": path, "output_mode": "content"}),
            &host,
        ))
    };
    assert_eq!(content("long.txt", "needle"), "1:[Omitted long matching line]");
    assert_eq!(
        content("quiet.txt", "needle"),
        "No matches found",
        "a match past the retained prefix is not invented"
    );
    assert_eq!(
        content("quiet.txt", "$"),
        "No matches found",
        "an end anchor at the cut is a truncation artifact, not a match"
    );
}

/// `-o` skips empty matches, as ripgrep does, instead of emitting an entry
/// for every zero-width position.
#[test]
fn grep_only_matching_skips_empty_matches() {
    let root = sandbox("grep-empty-match");
    std::fs::write(root.path().join("b.txt"), "bbb\n").expect("file");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = grep_execute(
        &json!({"pattern": "a*", "path": "b.txt", "output_mode": "content", "-o": true}),
        &host,
    ) else {
        panic!("the empty-match search returns a result");
    };
    assert_eq!(result.content.as_str().unwrap_or_default(), "No matches found");
    assert_eq!(result.tool_use_result["numLines"], 0, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["totalLines"], 0, "{}", result.tool_use_result);
}

/// A zero-width multiline match after the final newline names no line:
/// `$` on "foo\n" is one line, not two.
#[test]
fn a_multiline_end_of_text_match_is_not_a_new_line() {
    let root = sandbox("grep-eof");
    std::fs::write(root.path().join("a.txt"), "foo\n").expect("file");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = grep_execute(
        &json!({
            "pattern": "$",
            "path": "a.txt",
            "output_mode": "content",
            "multiline": true,
        }),
        &host,
    ) else {
        panic!("the search returns a result");
    };
    assert_eq!(result.content, "1:foo");
    assert_eq!(result.tool_use_result["totalLines"], 1, "{}", result.tool_use_result);
    assert_eq!(result.tool_use_result["numLines"], 1, "{}", result.tool_use_result);
}

/// Multiline `-o` splits the trimmed match, so a match ending in a newline
/// adds no empty trailing piece and no bogus line.
#[test]
fn a_multiline_only_matching_match_drops_its_trailing_newline_piece() {
    let root = sandbox("grep-piece");
    std::fs::write(root.path().join("a.txt"), "alpha\nbeta\n").expect("file");
    let host = mock_host(root.path());
    let query = |input: Value| -> (Value, Value) {
        let FileOutcome::Answered(result) = grep_execute(&input, &host) else {
            panic!("expected a result");
        };
        (result.content, result.tool_use_result)
    };
    let (content, tool_use_result) = query(json!({
        "pattern": "alpha\n",
        "path": "a.txt",
        "output_mode": "content",
        "-o": true,
        "multiline": true,
    }));
    assert_eq!(content, "1:alpha");
    assert_eq!(tool_use_result["totalLines"], 1, "{tool_use_result}");
    let (content, tool_use_result) = query(json!({
        "pattern": "(alpha\n|beta)",
        "path": "a.txt",
        "output_mode": "content",
        "-o": true,
        "multiline": true,
    }));
    assert_eq!(content, "1:alpha\n2:beta");
    assert_eq!(tool_use_result["totalLines"], 2, "{tool_use_result}");
}

/// `files_with_matches` sorts by modification time, newest first, with the
/// path as the tie-break.
#[test]
fn grep_files_with_matches_sorts_by_mtime_then_path() {
    let root = sandbox("grep-order");
    for (name, seconds) in [("a.txt", 100u64), ("b.txt", 200), ("c.txt", 300), ("d.txt", 200)] {
        let path = root.path().join(name);
        std::fs::write(&path, "needle").expect("file");
        set_modified(&path, SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    }
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) =
        grep_execute(&json!({"pattern": "needle", "path": "."}), &host)
    else {
        panic!("the ordered search returns a result");
    };
    let found: Vec<&str> = result.tool_use_result["filenames"]
        .as_array()
        .expect("filenames")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(found, ["c.txt", "b.txt", "d.txt", "a.txt"]);
}

/// A path whose metadata cannot be read sorts after every entry that has
/// a time instead of receiving a silent ordering key, which is the
/// ordering both Glob and the `files_with_matches` sort use.
#[test]
fn an_unstattable_path_is_sorted_last() {
    let root = sandbox("stat-missing");
    let missing = root.path().join("missing");
    assert!(
        modified_or_none(&missing).is_none(),
        "a stat failure sorts after every entry that has a time"
    );
}

/// The Grep walk excludes every VCS directory the reference's `--glob`
/// arguments exclude.
#[test]
fn grep_skips_vcs_directories() {
    let root = sandbox("grep-vcs");
    for directory in [".git", ".svn", ".hg", ".bzr", ".jj", ".sl"] {
        let path = root.path().join(directory);
        std::fs::create_dir_all(&path).expect("vcs dir");
        std::fs::write(path.join("hidden.txt"), "needle").expect("file");
    }
    std::fs::write(root.path().join("visible.txt"), "needle").expect("file");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) =
        grep_execute(&json!({"pattern": "needle", "path": "."}), &host)
    else {
        panic!("the vcs search returns a result");
    };
    assert_eq!(result.content.as_str().unwrap_or_default(), "Found 1 file\nvisible.txt");
}

/// The Grep walk honours the ignore stack while still listing hidden files:
/// the reference's ripgrep walk passes `--hidden` without `--no-ignore`.
#[test]
fn grep_honours_ignore_files_while_listing_hidden_files() {
    let root = sandbox("grep-ignore-walk");
    for file in [
        "visible.txt",
        ".hidden.txt",
        ".hidden-dir/inside.txt",
        "ignored.txt",
        "ignored-dir/inside.txt",
    ] {
        let path = root.path().join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(&path, "needle").expect("file");
    }
    let host = mock_host(root.path());
    let found = || -> Vec<String> {
        let FileOutcome::Answered(result) =
            grep_execute(&json!({"pattern": "needle", "path": "."}), &host)
        else {
            panic!("the grep returns a result");
        };
        let mut names: Vec<String> = result.tool_use_result["filenames"]
            .as_array()
            .expect("filenames")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        found(),
        [
            ".hidden-dir/inside.txt",
            ".hidden.txt",
            "ignored-dir/inside.txt",
            "ignored.txt",
            "visible.txt",
        ]
    );
    std::fs::write(root.path().join(".ignore"), "ignored.txt\nignored-dir/\n").expect("ignore");
    assert_eq!(found(), [".hidden-dir/inside.txt", ".hidden.txt", "visible.txt"]);
}

/// `.gitignore` rules apply only inside a git repository; outside one the
/// file is just another file in the walk.
#[test]
fn grep_gitignore_applies_only_inside_a_git_repository() {
    let root = sandbox("grep-gitignore");
    std::fs::write(root.path().join("giti.txt"), "needle").expect("file");
    std::fs::write(root.path().join(".gitignore"), "giti.txt\n").expect("gitignore");
    let host = mock_host(root.path());
    let found = || -> Vec<String> {
        let FileOutcome::Answered(result) =
            grep_execute(&json!({"pattern": "needle", "path": "."}), &host)
        else {
            panic!("the grep returns a result");
        };
        result.tool_use_result["filenames"]
            .as_array()
            .expect("filenames")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(found(), ["giti.txt"]);
    std::fs::create_dir_all(root.path().join(".git")).expect("git dir");
    assert!(found().is_empty());
}

/// `.rgignore` is read above every other ignore source, so its whitelist
/// overrides a `.ignore` exclusion.
#[test]
fn grep_rgignore_takes_precedence_over_ignore() {
    let root = sandbox("grep-rgignore");
    std::fs::write(root.path().join("rg.txt"), "needle").expect("file");
    std::fs::write(root.path().join(".ignore"), "rg.txt\n").expect("ignore");
    std::fs::write(root.path().join(".rgignore"), "!rg.txt\n").expect("rgignore");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) =
        grep_execute(&json!({"pattern": "needle", "path": "."}), &host)
    else {
        panic!("the grep returns a result");
    };
    let found: Vec<&str> = result.tool_use_result["filenames"]
        .as_array()
        .expect("filenames")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(found, ["rg.txt"]);
}

/// A file containing a NUL byte is binary: a directory walk skips it,
/// while an explicitly named binary file in content mode prints its
/// matches (NUL splitting lines) and ends with the offset note.
#[test]
fn grep_skips_binary_files_in_a_walk_and_notes_an_explicit_one() {
    let root = sandbox("grep-binary");
    std::fs::write(root.path().join("visible.txt"), "MARK\n").expect("file");
    std::fs::write(root.path().join("bin.dat"), "MARK\0MARK\n").expect("binary");
    let host = mock_host(root.path());
    let run = |input: Value| -> String {
        let FileOutcome::Answered(result) = grep_execute(&input, &host) else {
            panic!("the grep returns a result");
        };
        result.content.as_str().unwrap_or_default().to_owned()
    };
    assert_eq!(
        run(json!({"pattern": "MARK", "path": ".", "output_mode": "files_with_matches"})),
        "Found 1 file\nvisible.txt"
    );
    assert_eq!(
        run(json!({"pattern": "MARK", "path": ".", "output_mode": "content"})),
        "visible.txt:1:MARK"
    );
    assert_eq!(
        run(json!({"pattern": "MARK", "path": "bin.dat", "output_mode": "content"})),
        "1:MARK\n2:MARK\nbinary file matches (found \"\\0\" byte around offset 4)"
    );
}

/// A multiline pattern never matches across a newline that is absent: the
/// searched bytes keep the NUL, and a match whose block still holds it
/// leaves only the binary note, as the reference does.
#[test]
fn grep_multiline_does_not_match_across_a_nul_byte() {
    let root = sandbox("grep-multiline-binary");
    std::fs::write(root.path().join("bin.dat"), "MARK\0MARK\n").expect("binary");
    let host = mock_host(root.path());
    let content = |input: Value| answered_content(grep_execute(&input, &host));
    assert_eq!(
        content(json!({
            "pattern": "MARK\nMARK",
            "path": "bin.dat",
            "output_mode": "content",
            "multiline": true
        })),
        "No matches found"
    );
    assert_eq!(
        content(json!({
            "pattern": "MARK.MARK",
            "path": "bin.dat",
            "output_mode": "content",
            "multiline": true
        })),
        "binary file matches (found \"\\0\" byte around offset 4)"
    );
}

/// A crossing multiline match over a binary file keeps every line of its
/// newline-delimited block except the line holding the NUL, numbered by
/// newlines as the reference renders it.
#[test]
fn grep_multiline_binary_drops_only_the_nul_line() {
    let root = sandbox("grep-multiline-binary-lines");
    std::fs::write(root.path().join("bin.dat"), "alpha\n\0beta\nMARK\n").expect("binary");
    let host = mock_host(root.path());
    let content = |pattern: &str| {
        answered_content(grep_execute(
            &json!({
                "pattern": pattern,
                "path": "bin.dat",
                "output_mode": "content",
                "multiline": true
            }),
            &host,
        ))
    };
    assert_eq!(
        content("alpha\n[\\s\\S]*MARK"),
        "1:alpha\n3:MARK\nbinary file matches (found \"\\0\" byte around offset 6)"
    );
    assert_eq!(
        content("beta\nMARK"),
        "3:MARK\nbinary file matches (found \"\\0\" byte around offset 6)"
    );
}

/// The Grep walk shares `CLAUDE_CODE_GLOB_TIMEOUT_SECONDS`'s deadline: a
/// past deadline stops the walk and reports it, like the Glob walk.
#[test]
fn grep_walk_honors_the_ripgrep_deadline() {
    let root = sandbox("grep-timeout-walk");
    std::fs::write(root.path().join("alpha.txt"), "needle").expect("file");
    let mut files = Vec::new();
    assert!(walk_files_grep(root.path(), &mut files, Some(Instant::now())));
    assert!(files.is_empty());
}

/// A deadline that expires after matches were collected answers the
/// partial result; the timeout error is reserved for an empty search.
#[test]
fn grep_timeout_only_errors_when_no_output_was_collected() {
    assert!(grep_timeout_is_error(true, false));
    assert!(!grep_timeout_is_error(true, true));
    assert!(!grep_timeout_is_error(false, false));
}

/// An unvalidated leading-context count is one merged range, not a range
/// union per match: `-B 100000000` must not build a huge set.
#[test]
fn grep_bounds_the_before_context_set() {
    let root = sandbox("grep-before");
    let mut text = String::with_capacity(50_000 * 4);
    for _ in 0..50_000 {
        text.push_str("foo\n");
    }
    std::fs::write(root.path().join("a.txt"), text).expect("file");
    let host = mock_host(root.path());
    let started = Instant::now();
    let FileOutcome::Answered(result) = grep_execute(
        &json!({
            "pattern": "foo",
            "path": "a.txt",
            "output_mode": "content",
            "-B": 100_000_000u64,
            "head_limit": 5
        }),
        &host,
    ) else {
        panic!("the bounded context search returns a result");
    };
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the huge -B returned in {:?}",
        started.elapsed()
    );
    assert_eq!(
        result.content.as_str().unwrap_or_default(),
        "1:foo\n2:foo\n3:foo\n4:foo\n5:foo\n\n[Showing results with pagination = limit: 5]"
    );
}

/// Storage is the `head_limit` window regardless of `offset`; a huge
/// offset retains nothing while the stream is still counted.
#[test]
fn grep_window_entry_keeps_storage_independent_of_offset() {
    let mut seen = 0usize;
    let mut kept = Vec::new();
    for index in 0..5_000 {
        grep_window_entry(&mut seen, 1_000_000_000, 10, &mut kept, index.to_string());
    }
    assert!(kept.is_empty(), "an offset past the end retains nothing");
    assert_eq!(seen, 5_000);
    let mut seen = 0usize;
    let mut kept = Vec::new();
    for index in 0..100 {
        grep_window_entry(&mut seen, 90, 10, &mut kept, index.to_string());
    }
    assert_eq!(kept, (90..100).map(|index| index.to_string()).collect::<Vec<_>>());
}

#[test]
fn grep_counts_match_lines_not_group_separators() {
    let root = sandbox("grep-separators");
    std::fs::write(root.path().join("a.txt"), "hit one\n").expect("a");
    std::fs::write(root.path().join("b.txt"), "hit two\n").expect("b");
    let host = mock_host(root.path());
    let FileOutcome::Answered(result) = grep_execute(
        &json!({
            "pattern": "hit",
            "path": root.path().to_string_lossy(),
            "output_mode": "content",
            "head_limit": 1,
        }),
        &host,
    ) else {
        panic!("grep runs");
    };
    assert_eq!(result.tool_use_result["totalLines"], 2);
    assert_eq!(result.tool_use_result["numLines"], 1);
    assert_eq!(result.tool_use_result["appliedLimit"], 1);
    assert!(
        !result.content.as_str().unwrap_or_default().contains("--"),
        "a one-line selection carries no separator"
    );
}

/// Measured 2026-11-22: ripgrep's type table is the reference's `rg`
/// 14.1.1 list, and a type matches every extension it names.
#[test]
fn the_grep_type_table_is_the_reference_ripgreps() {
    let js = rg_type_patterns("js").expect("js");
    for name in ["app.js", "app.jsx", "app.mjs", "app.cjs", "app.vue"] {
        assert!(js.iter().any(|pattern| wild_match(pattern, name)), "{name} is a js file");
    }
    assert!(rg_type_patterns("rust").expect("rust").contains(&"*.rs"));
    assert!(
        rg_type_patterns("markdown")
            .expect("markdown")
            .iter()
            .any(|pattern| wild_match(pattern, "notes.md"))
    );
    assert!(rg_type_patterns("not-a-real-type").is_none());
    assert!(wild_match("*.[chH]", "a.c"));
    assert!(wild_match("*.[chH]", "a.H"));
    assert!(!wild_match("*.[chH]", "a.rs"));
    assert!(wild_match("[Mm]akefile", "Makefile"));
}

// ---------------------------------------------------------------------------
// The seam's host calls
// ---------------------------------------------------------------------------

#[test]
fn a_search_gate_stop_returns_the_gate_outcome_and_receives_the_tool_arguments() {
    let root = sandbox("search-gate");
    let mut host = mock_host(root.path());
    let expected = FileStop::DeniedHard {
        message: "<tool_use_error>denied by the search gate</tool_use_error>".to_owned(),
    };
    host.set_search_gate(FileGate::Stop(expected.clone()));
    assert_eq!(
        glob_execute(&json!({"pattern": "*.txt", "path": "sub"}), &host),
        FileOutcome::Gate(expected.clone())
    );
    assert_eq!(
        grep_execute(&json!({"pattern": "hi", "path": "sub"}), &host),
        FileOutcome::Gate(expected)
    );
    let expected_root = resolve_path("sub", root.path());
    assert_eq!(
        host.search_gate_calls(),
        vec![
            ("Glob".to_owned(), "*.txt".to_owned(), expected_root.clone()),
            ("Grep".to_owned(), "hi".to_owned(), expected_root),
        ]
    );
    assert!(!root.path().join("sub").exists());
}

#[test]
fn grep_drops_a_file_its_read_deny_context_matches() {
    let root = sandbox("grep-deny");
    std::fs::write(root.path().join("a.txt"), "needle").expect("a");
    std::fs::write(root.path().join("b.txt"), "needle").expect("b");
    let mut host = mock_host(root.path());
    let walked_root = resolve_path(".", root.path());
    host.deny_read(&walked_root.join("b.txt"));
    let FileOutcome::Answered(result) =
        grep_execute(&json!({"pattern": "needle", "path": "."}), &host)
    else {
        panic!("the deny-filtered search answers");
    };
    assert_eq!(result.content, "Found 1 file\na.txt", "{}", result.tool_use_result);
}
