//! Frontmatter readers for SKILL.md and skill-command files: the leading
//! `---` block's body split, typed value classification, the description,
//! when-to-use, fork and argument helpers.

use serde_json::Value;

use super::js::js_trim;
use super::yaml;

/// The leading `---` block's lines, without the fences.
pub(super) fn frontmatter_block(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut block: Vec<&str> = Vec::new();
    for line in lines {
        if line.trim() == "---" {
            return Some(block.join("\n"));
        }
        block.push(line);
    }
    None
}

/// The body of a `SKILL.md` or command file: everything after the YAML
/// frontmatter block, when one opens the file. The reference's `gB` is
/// `/^---\s*\n([\s\S]*?)---\s*\n?/`: the opening run of whitespace ends at its
/// last newline, the closing `---` is the first one after that (not
/// necessarily a whole line), and all whitespace after it belongs to neither
/// block nor body.
pub fn body_after_frontmatter(text: &str) -> &str {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text.strip_prefix("---") else {
        return text;
    };
    let run: &str = &rest[..rest
        .char_indices()
        .find(|(_, character)| !character.is_whitespace())
        .map_or(rest.len(), |(index, _)| index)];
    let Some(last_newline) = run.rfind('\n') else {
        return text;
    };
    let capture = &rest[last_newline + 1..];
    let Some(close) = capture.find("---") else {
        return text;
    };
    let after = &capture[close + 3..];
    let skip: usize =
        after.chars().take_while(|character| character.is_whitespace()).map(char::len_utf8).sum();
    &after[skip..]
}

/// The parsed shape of a frontmatter value, as Bun's YAML reader would give
/// it to the loaders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    Null,
    /// The array's elements as JS `String(value)` would render them.
    Array(Vec<String>),
    Object,
    Str(String),
}

/// A frontmatter key's typed value from the shared YAML document parser:
/// null, array, object and scalar shapes are classified, and scalars render
/// the way JS `String(value)` does.
pub fn typed_frontmatter(text: &str, key: &str) -> Typed {
    let Some(document) = yaml::parse_frontmatter(text) else {
        return Typed::Null;
    };
    let Some(value) = yaml::map_get(&document, key) else {
        return Typed::Null;
    };
    match value {
        Value::Null => Typed::Null,
        Value::Array(items) => Typed::Array(items.iter().map(yaml::js_string).collect()),
        Value::Object(_) => Typed::Object,
        Value::Bool(_) | Value::Number(_) => Typed::Str(yaml::js_string(value)),
        Value::String(text) => Typed::Str(text.clone()),
    }
}

/// `_V`: the description string trimmed with JavaScript's
/// `String.prototype.trim` (BOM stripped, NEL kept, NBSP stripped; measured
/// 2026-12-21), or `None` when YAML reads the value as null, an array or an
/// object (or an empty string). A quoted scalar is a string whatever it
/// contains (`"[BETA] x"`, `"null"`).
pub fn declared_description(text: &str) -> Option<String> {
    match typed_frontmatter(text, "description") {
        Typed::Str(value) => {
            let trimmed = js_trim(&value);
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        _ => None,
    }
}

/// The frontmatter `context` a skill or command declares: the reference's
/// loader maps `context === "fork"` to `executionContext: "fork"`, forking the
/// launch into a general-purpose subagent. The comparison is strict, so
/// another case, value or shape stays inline.
pub fn declared_fork_context(text: &str) -> bool {
    matches!(typed_frontmatter(text, "context"), Typed::Str(value) if value == "fork")
}

/// The frontmatter `agent` a forked skill runs as: a non-empty trimmed string
/// names the agent type (`Explore`, `general-purpose`, a custom definition);
/// any other shape keeps the general-purpose default.
pub fn declared_fork_agent(text: &str) -> Option<String> {
    match typed_frontmatter(text, "agent") {
        Typed::Str(value) => {
            let trimmed = js_trim(&value);
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        _ => None,
    }
}

/// The frontmatter `effort` a forked skill declares (`UO`): a scalar matches
/// the five levels case-insensitively, with `med` aliasing `medium`. Any
/// other shape keeps the fork's inherited effort.
///
/// Residual: the reference also accepts a positive integer or numeric string
/// and keeps it as an explicit internal-only effort (no `output_config.effort`,
/// inherited level suppressed). The effort plumbing is a level string
/// throughout, so these values are treated as absent and the fork inherits its
/// level.
pub fn declared_fork_effort(text: &str) -> Option<String> {
    let Typed::Str(value) = typed_frontmatter(text, "effort") else {
        return None;
    };
    let lower = value.to_lowercase();
    let level = if lower == "med" { "medium" } else { lower.as_str() };
    ["low", "medium", "high", "xhigh", "max"].contains(&level).then(|| level.to_owned())
}

/// The skill/command/listing surface's `when_to_use`: null is absent; an
/// array joins every element the way `String(array)` does; an object renders
/// `[object Object]`; the rendered string must be non-empty (`[""]` is
/// absent).
pub fn typed_when_to_use(text: &str) -> Option<String> {
    let typed = typed_frontmatter(text, "when_to_use");
    let typed = match typed {
        Typed::Null => typed_frontmatter(text, "when-to-use"),
        other => other,
    };
    let rendered = match typed {
        Typed::Str(value) => value,
        Typed::Array(items) => items.join(","),
        // `String({})` on the registry surface.
        Typed::Object => "[object Object]".to_owned(),
        Typed::Null => return None,
    };
    (!rendered.is_empty()).then_some(rendered)
}

/// The agent fallback's `when_to_use`: `_V` on the key, so arrays and
/// objects are absent; the kebab spelling is its own fallback.
pub fn declared_when_to_use(text: &str) -> Option<String> {
    let scalar = |key: &str| match typed_frontmatter(text, key) {
        Typed::Str(value) if !value.trim().is_empty() => Some(value),
        _ => None,
    };
    scalar("when_to_use").or_else(|| scalar("when-to-use"))
}

/// A key's value as a string list, or `None` when YAML reads it as null. A
/// non-null non-string scalar (a number, boolean or object) is an empty list;
/// an empty quoted string is an empty list and still wins a `??`.
pub fn typed_string_list(text: &str, key: &str) -> Option<Vec<String>> {
    let document = yaml::parse_frontmatter(text)?;
    let value = yaml::map_get(&document, key)?;
    match value {
        Value::Null => None,
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(text) => Some(text.clone()),
                    _ => None,
                })
                .collect(),
        ),
        Value::String(text) => {
            if text.is_empty() {
                Some(Vec::new())
            } else {
                Some(vec![text.clone()])
            }
        }
        Value::Bool(_) | Value::Number(_) | Value::Object(_) => Some(Vec::new()),
    }
}

/// `hhe`: a description derived from the body's first non-empty line, with a
/// Markdown heading marker stripped, capped at 100 UTF-16 units (97 plus
/// "..."), else the caller's default.
pub fn derived_description(text: &str, default: &str) -> String {
    for line in body_after_frontmatter(text).lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let candidate = heading_text(line).unwrap_or(line);
        let length = candidate.encode_utf16().count();
        if length > 100 {
            let mut out = String::new();
            let mut units = 0;
            for character in candidate.chars() {
                let size = character.len_utf16();
                if units + size > 97 {
                    break;
                }
                units += size;
                out.push(character);
            }
            out.push_str("...");
            return out;
        }
        return candidate.to_owned();
    }
    default.to_owned()
}

/// `/^#+\s+(.+)$/`'s capture: a heading's text, when the marker is followed
/// by whitespace.
fn heading_text(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|character| *character == '#').count();
    if hashes == 0 {
        return None;
    }
    let rest = &line[hashes..];
    let content = rest.trim_start();
    (content.len() != rest.len() && !content.is_empty()).then_some(content)
}

/// The frontmatter `arguments` names (`wY`): a YAML array (`[target, path]`
/// or `- target` lines) keeps its entries whole; a scalar splits on
/// whitespace only (so `a,b` is one name). Empty and numeric entries drop.
pub(super) fn argument_names(text: &str) -> Vec<String> {
    let keep =
        |name: &str| !name.is_empty() && !name.chars().all(|character| character.is_ascii_digit());
    let Some(document) = yaml::parse_frontmatter(text) else {
        return Vec::new();
    };
    let Some(value) = yaml::map_get(&document, "arguments") else {
        return Vec::new();
    };
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.clone()),
                _ => None,
            })
            .filter(|name| keep(name))
            .collect(),
        Value::String(scalar) => {
            scalar.split_whitespace().filter(|name| keep(name)).map(str::to_owned).collect()
        }
        Value::Bool(_) | Value::Number(_) => yaml::js_string(value)
            .split_whitespace()
            .filter(|name| keep(name))
            .map(str::to_owned)
            .collect(),
        Value::Null | Value::Object(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_description_resolves_an_anchor_alias() {
        assert_eq!(
            declared_description("---\nbase: &b The anchored text\ndescription: *b\n---\nBody\n"),
            Some("The anchored text".to_owned())
        );
    }

    #[test]
    fn a_multi_line_quoted_description_folds_its_lines() {
        // Measured 2026-11-25 on the abstract plugin's `plugin-review` row:
        // the double-quoted scalar spans four lines and folds with spaces.
        assert_eq!(
            declared_description(
                "---\nname: plugin-review\ndescription: \"Tiered review: branch (quick gates),\n  pr (quality), release (audit).\n  Detects affected plugins.\"\n---\nBody\n"
            ),
            Some(
                "Tiered review: branch (quick gates), pr (quality), release (audit). Detects affected plugins."
                    .to_owned()
            )
        );
        assert_eq!(
            declared_description("---\ndescription: \"Alpha: beta\" # gamma\n---\n"),
            Some("Alpha: beta".to_owned()),
            "a quoted scalar keeps a colon and loses a comment past its close"
        );
    }

    #[test]
    fn a_quoted_value_off_a_failing_block_keeps_its_raw_text() {
        // Measured 2026-11-25: a sibling that throws the strict parse makes
        // the rewrite quote the whole raw value, its own quotes and comment
        // included; a block that parses strips the comment past the close.
        assert_eq!(
            declared_description(
                "---\ndescription: \"Title: x\" # note\nwhen_to_use: Use when: reviewing\n---\n"
            ),
            Some("\"Title: x\" # note".to_owned())
        );
        assert_eq!(
            declared_description("---\ndescription: \"Title: x\" # note\n---\n"),
            Some("Title: x".to_owned())
        );
    }

    #[test]
    fn a_repeated_single_quote_is_the_scalars_escape() {
        // Measured 2026-11-25: the marker inside `'Daisy''s #1 rule'` stays.
        assert_eq!(
            declared_description("---\ndescription: 'Daisy''s #1 rule'\n---\n"),
            Some("Daisy's #1 rule".to_owned())
        );
    }

    #[test]
    fn a_hash_opening_a_value_is_null() {
        // Measured 2026-11-25: `# intentionally blank` and `#note` are both
        // comments with an empty value.
        assert_eq!(declared_description("---\ndescription: # intentionally blank\n---\n"), None);
        assert_eq!(declared_description("---\ndescription: #note\n---\n"), None);
    }

    #[test]
    fn a_comment_line_and_a_flow_collection_do_not_fail_the_block() {
        // Measured 2026-11-25: a whole-line comment carrying `: ` and a valid
        // flow mapping leave the block parsing, so the plain value's own
        // comment still strips.
        assert_eq!(
            declared_description(
                "---\n# Example: description: x\nflow: {a: b}\ndescription: Alpha # beta\n---\n"
            ),
            Some("Alpha".to_owned())
        );
    }

    #[test]
    fn a_hash_led_value_with_a_colon_is_null() {
        // Measured 2026-11-25: the `: ` inside the comment does not fail the
        // block; a `#`-led value is a null.
        assert_eq!(declared_description("---\ndescription: # TODO: fill\n---\n"), None);
    }

    #[test]
    fn an_undefined_alias_fails_the_block_and_keeps_the_raw_value() {
        // Measured 2026-11-25: an undefined alias throws the strict parse, so
        // the lossy rewrite keeps the sibling's raw text.
        assert_eq!(
            declared_description("---\ndescription: Alpha # beta\nother: *undefined\n---\n"),
            Some("Alpha # beta".to_owned())
        );
        // A defined alias resolves normally.
        assert_eq!(
            declared_description("---\nbase: &b The text\ndescription: *b\n---\n"),
            Some("The text".to_owned())
        );
    }

    #[test]
    fn a_failing_block_folds_a_quoted_value_normally() {
        // Measured 2026-11-25: a quoted value without a lossy character is
        // read normally even off a failing block; its `#` continuation is
        // content.
        assert_eq!(
            declared_description(
                "---\ndescription: \"Line one of it\n  # not a comment\n  line two.\"\nother: *undefined\n---\n"
            ),
            Some("Line one of it # not a comment line two.".to_owned())
        );
    }

    #[test]
    fn an_unclosed_flow_collection_fails_the_block() {
        // Measured 2026-11-25: `{a: b` fails and keeps its raw text, while a
        // closed collection is an object.
        assert_eq!(
            declared_description("---\ndescription: {a: b\n---\n"),
            Some("{a: b".to_owned())
        );
        assert_eq!(declared_description("---\ndescription: {a: b}\n---\n"), None);
    }

    #[test]
    fn flow_indicators_and_anchors_match_the_measured_cells() {
        // Measured 2026-11-25 on the pinned reference (plugin agent and
        // command listings). A valid multi-line or quoted-bracket flow
        // collection is an object, so the description is absent; a value led
        // by `-` or `?` throws and the rewrite cannot rescue it, so it is
        // absent too; `,` and `:` led values, an extra closer, and an
        // undefined alias are rescued and keep their raw text.
        let cells: &[(&str, Option<&str>)] = &[
            ("{a: b,\n  c: d}\n", None),
            ("{\"k\": \"{\"}\n", None),
            ("- item\n", None),
            ("? foo\n", None),
            (", foo\n", Some(", foo")),
            (": foo\n", Some(": foo")),
            (",foo\n", Some(",foo")),
            ("-item\n", Some("-item")),
            ("{a: b}}\n", Some("{a: b}}")),
            // The flow scanner: a comment ends the scan, a mismatched
            // closer, trailing text, two collections and a comment-opened
            // collection all throw, and an apostrophe inside a plain scalar
            // is text.
            ("{a: b} # uses {curly}\n", None),
            ("{a: b]\n", Some("{a: b]")),
            ("{a]\n", Some("{a]")),
            ("{a: b} junk\n", Some("{a: b} junk")),
            ("[a][b]\n", Some("[a][b]")),
            ("{note: don't}\n", None),
            ("{a: b # } tail\n", Some("{a: b # } tail")),
        ];
        for (value, expected) in cells {
            let text = format!("---\nname: probe\ndescription: {value}---\nBody\n");
            assert_eq!(declared_description(&text).as_deref(), *expected, "{value:?}");
        }
        // An anchor on a comment line is not defined, and a forward anchor is
        // not either; a backward anchor resolves.
        assert_eq!(
            declared_description("---\n# note: &a hello\ndescription: *a\n---\n").as_deref(),
            Some("*a"),
            "a comment-line anchor is undefined"
        );
        assert_eq!(
            declared_description("---\ndescription: *a\nother: &a hello\n---\n").as_deref(),
            Some("*a"),
            "a forward anchor is undefined"
        );
        assert_eq!(
            declared_description("---\nbase: &b The anchored text\ndescription: *b\n---\n")
                .as_deref(),
            Some("The anchored text"),
            "a backward anchor resolves"
        );
        // A non-lossy failing sibling voids the description too (measured
        // 2026-11-25: `other: - item` beside a valid description leaves it
        // absent).
        assert_eq!(declared_description("---\ndescription: Hello\nother: - item\n---\n"), None);
        // A flow sequence that spans continuation lines collects before its
        // elements are parsed.
        assert_eq!(
            typed_when_to_use("---\nwhen_to_use: [a,\n  b]\n---\nBody\n").as_deref(),
            Some("a,b")
        );
    }

    #[test]
    fn a_quoted_continuation_keeps_lines_starting_with_a_hash() {
        // Measured 2026-11-25: inside a quoted scalar a continuation line
        // starting `#` is content.
        assert_eq!(
            declared_description(
                "---\ndescription: \"Line one of it\n  # not a comment\n  line three.\"\n---\n"
            ),
            Some("Line one of it # not a comment line three.".to_owned())
        );
    }

    #[test]
    fn a_block_that_fails_its_strict_parse_keeps_inline_comments() {
        // Measured 2026-11-25: Bun.YAML's strict parse throws on `: ` in a
        // plain value, and the reference's quote-lossy rewrite then keeps the
        // whole raw text - the silent-failure agent's description has its
        // `: ` before the ` #` and keeps ` #1234`.
        assert_eq!(
            declared_description(
                "---\nname: probe\ndescription: Review: PR #1234 - Context: Daisy.\n---\nBody\n"
            ),
            Some("Review: PR #1234 - Context: Daisy.".to_owned())
        );
        assert_eq!(
            declared_description(
                "---\ndescription: Review PR #1234 - Context: Daisy.\n---\nBody\n"
            ),
            Some("Review PR".to_owned()),
            "a colon only inside the comment does not fail the parse"
        );
        assert_eq!(
            declared_description(
                "---\ndescription: Use this when reviewing PR #1234 carefully.\n---\n"
            ),
            Some("Use this when reviewing PR".to_owned()),
            "a block that parses loses the plain value's comment text"
        );
        assert_eq!(
            declared_description("---\ndescription: Alpha # gamma: delta\n---\n"),
            Some("Alpha".to_owned()),
            "a colon inside the comment does not fail the parse"
        );
    }

    #[test]
    fn a_frontmatter_context_forks_only_on_the_exact_value() {
        assert!(declared_fork_context("---\nname: x\ncontext: fork\n---\nBody\n"));
        assert!(declared_fork_context("---\nname: x\ncontext: \"fork\"\n---\nBody\n"));
        assert!(declared_fork_context("---\ncontext: fork # comment\n---\nBody\n"));
        assert!(declared_fork_context("\u{feff}---\ncontext: fork\n---\nBody\n"));
        assert!(!declared_fork_context("---\nname: x\n---\nBody\n"));
        assert!(!declared_fork_context("---\ncontext: FORK\n---\nBody\n"));
        assert!(!declared_fork_context("---\ncontext: Fork\n---\nBody\n"));
        assert!(!declared_fork_context("---\ncontext: \" fork\"\n---\nBody\n"));
        assert!(!declared_fork_context("---\ncontext: inline\n---\nBody\n"));
        assert!(!declared_fork_context("---\ncontext: [fork]\n---\nBody\n"));
        assert!(!declared_fork_context("---\ncontext: true\n---\nBody\n"));
        assert!(!declared_fork_context("---\ncontext:\n---\nBody\n"));
    }

    #[test]
    fn the_fork_effort_reader_accepts_the_five_levels_and_the_med_alias() {
        assert_eq!(
            declared_fork_effort("---\name: x\neffort: low\n---\nBody\n").as_deref(),
            Some("low")
        );
        assert_eq!(
            declared_fork_effort("---\neffort: MED\n---\nBody\n").as_deref(),
            Some("medium")
        );
        assert_eq!(
            declared_fork_effort("---\neffort: xhigh\n---\nBody\n").as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            declared_fork_effort("---\neffort: \" max \"\n---\nBody\n"),
            None,
            "the parser does not trim a quoted value"
        );
        assert_eq!(declared_fork_effort("---\neffort: [low]\n---\nBody\n"), None);
        assert_eq!(declared_fork_effort("---\nname: x\n---\nBody\n"), None);
    }

    #[test]
    fn the_two_when_to_use_readers_split() {
        assert_eq!(
            typed_when_to_use("---\nwhen_to_use: [a, 1, true, null, b]\n---\n"),
            Some("a,1,true,,b".to_owned()),
            "the registry surface joins String(value) for every element"
        );
        assert_eq!(
            typed_when_to_use("---\nwhen_to_use: [{}]\n---\n"),
            Some("[object Object]".to_owned())
        );
        assert_eq!(
            typed_when_to_use("---\nwhen_to_use: [\"\"]\n---\n"),
            None,
            "an empty joined string is absent"
        );
        assert_eq!(
            typed_when_to_use("---\nwhen_to_use: {}\n---\n"),
            Some("[object Object]".to_owned()),
            "a mapping renders String(value)"
        );
        assert_eq!(
            declared_when_to_use("---\nwhen_to_use: [a, b]\n---\n"),
            None,
            "_V rejects an array on the agent surface"
        );
        assert_eq!(
            declared_when_to_use("---\nwhen-to-use: kebab\n---\n"),
            Some("kebab".to_owned())
        );
    }

    #[test]
    fn the_derived_description_matches_hhe() {
        assert_eq!(
            derived_description(&format!("---\n---\n{}\n", "x".repeat(100)), "Skill"),
            "x".repeat(100),
            "exactly 100 units is kept"
        );
        assert_eq!(
            derived_description(&format!("---\n---\n{}\n", "x".repeat(101)), "Skill"),
            format!("{}...", "x".repeat(97)),
            "past 100 units cuts to 97 plus an ellipsis"
        );
        assert_eq!(
            derived_description("---\n---\n###\n", "Skill"),
            "###",
            "a heading marker with no text is content"
        );
        assert_eq!(derived_description("---\n---\n# Heading\n", "Skill"), "Heading");
        assert_eq!(
            derived_description("\u{feff}---\n---\nBody\n", "Skill"),
            "Body",
            "a BOM does not hide the opener"
        );
        assert_eq!(
            derived_description("---\n---\n\n", "Skill"),
            "Skill",
            "an empty body takes the default"
        );
    }

    #[test]
    fn a_frontmatter_body_starts_after_the_closing_fence() {
        assert_eq!(
            body_after_frontmatter("---\nname: x\n---\n\nBody\n"),
            "Body\n",
            "the reference strips all whitespace after the closing fence"
        );
        assert_eq!(body_after_frontmatter("no frontmatter"), "no frontmatter");
        assert_eq!(body_after_frontmatter("---\nname: x\n---"), "");
    }

    #[test]
    fn argument_names_read_yaml_arrays_and_scalar_whitespace() {
        assert_eq!(
            argument_names("---\narguments: [target, path]\n---\n"),
            vec!["target", "path"],
            "an inline array keeps its entries"
        );
        assert_eq!(
            argument_names("---\narguments:\n  - target\n  - path\n---\n"),
            vec!["target", "path"],
            "a block list keeps its entries"
        );
        assert_eq!(
            argument_names("---\narguments: target path\n---\n"),
            vec!["target", "path"],
            "a scalar splits on whitespace only"
        );
        assert_eq!(
            argument_names("---\narguments: a,b\n---\n"),
            vec!["a,b"],
            "a scalar comma is not a separator"
        );
        assert_eq!(
            argument_names("---\narguments: [\"target path\", other]\n---\n"),
            vec!["target path", "other"],
            "an array entry with a space stays whole"
        );
        assert_eq!(
            argument_names("---\narguments: |\n  - target\n---\n"),
            vec!["-", "target"],
            "a block scalar is a string split on whitespace"
        );
        assert!(
            argument_names("---\narguments:\n  target: x\n---\n").is_empty(),
            "an indented mapping is not a name list"
        );
        assert_eq!(
            argument_names("\u{feff}---\narguments:\n  - target\n---\n"),
            vec!["target"],
            "a BOM does not hide the block list"
        );
    }

    #[test]
    fn the_frontmatter_corpus_matches_the_measured_reference() {
        // The committed corpus holds every shape measured against the pinned
        // reference (its agent and command listings agree); the filler
        // entries encode their repeated word count instead of the long text.
        let corpus: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../tests/fixtures/frontmatter-cases.json"))
                .expect("the fixture is JSON");
        assert!(corpus.len() >= 50, "the corpus carries every measured shape");
        for case in corpus {
            let name = case["name"].as_str().expect("name");
            let (description, expected) = if let Some(words) = case["words"].as_u64() {
                let filler = "word ".repeat(usize::try_from(words).expect("word count"));
                (
                    format!("Use this when reviewing {filler}PR #1234 carefully.\n"),
                    Some(format!("Use this when reviewing {filler}PR")),
                )
            } else {
                (
                    case["description"].as_str().expect("description").to_owned(),
                    case["expected"].as_str().map(str::to_owned),
                )
            };
            let before = case["before"].as_str().unwrap_or_default();
            let extra = case["extra"].as_str().unwrap_or_default();
            let text =
                format!("---\nname: {name}\n{before}description: {description}{extra}---\nBody\n");
            assert_eq!(declared_description(&text), expected, "{name}");
        }
    }
}
