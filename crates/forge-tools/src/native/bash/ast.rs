//! The Bash analyzer's AST walk (`chunk-16qng880.js`).
//!
//! The reference parses a command into a tree-sitter AST and walks it for
//! shapes the guard cannot reason about. `analyze` is `ZSe`; `classify` is
//! `Tre`. The walk combines the raw source bytes with node offsets, so the
//! functions here take the source and the parsed `Node` together.

use std::sync::LazyLock;

use regex::Regex;

use super::parser::{Node, PARSER_WORKER, ParserUnavailable, ParserWorker};

/// A compiled constant regex pattern. A literal that fails to compile leaves
/// the pattern unset, so matching degrades to no match (fail-open); the
/// module's construction test compiles every module-level pattern literal,
/// and `Pattern::new` asserts any other literal a test constructs.
struct Pattern(Option<Regex>);

impl Pattern {
    fn new(pattern: &str) -> Self {
        let compiled = Regex::new(pattern);
        debug_assert!(compiled.is_ok(), "bad pattern literal: {pattern}");
        Self(compiled.ok())
    }

    #[cfg(test)]
    fn is_valid(&self) -> bool {
        self.0.is_some()
    }

    fn is_match(&self, text: &str) -> bool {
        self.0.as_ref().is_some_and(|pattern| pattern.is_match(text))
    }

    fn replace_all<'h>(&self, haystack: &'h str, replacement: &str) -> std::borrow::Cow<'h, str> {
        match &self.0 {
            Some(pattern) => pattern.replace_all(haystack, replacement),
            None => std::borrow::Cow::Borrowed(haystack),
        }
    }
}

/// A command the walk understood: its argv, the environment prefixes, the
/// redirects and whether any word carried an unquoted glob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleCommand {
    pub argv: Vec<String>,
    pub env_vars: Vec<(String, String)>,
    pub redirects: Vec<Redirect>,
    pub text: String,
    /// Leading entries of `redirects` that `text` already spells (the verbatim
    /// source branch of `command_text`); the rest sit outside `text` and are
    /// appended when a caller rebuilds the command text.
    pub embedded_redirects: usize,
    pub has_unquoted_glob: bool,
    /// `kt`'s output fields. Only a `command` node carries them; the
    /// statement-level shapes (declarations, tests, `unset`) omit them, as the
    /// reference's corresponding objects do.
    pub argv_source_literal: Option<bool>,
    pub carve_out_may_desync_quote_scan: Option<bool>,
    pub argv_unquoted_glob: Option<Vec<bool>>,
}

/// A redirect operand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub operator: String,
    pub fd: Option<u32>,
    pub target: String,
    /// `se`: the target's source text was not rewritten by a substitution or
    /// a cat-heredoc body.
    pub target_source_literal: bool,
}

/// `R`/`Q`/`M`: the analyzer's module counters. They are read only by `kt`
/// (`argvSourceLiteral`, `carveOutMayDesyncQuoteScan`) and `se`
/// (`targetSourceLiteral`). The reference keeps them module-level; a
/// thread-local is the Rust analogue.
#[derive(Debug, Default, Clone, Copy)]
struct Counters {
    r: usize,
    q: usize,
    m: usize,
}

thread_local! {
    static COUNTERS: std::cell::RefCell<Counters> = std::cell::RefCell::new(Counters::default());
}

fn counter_snapshot() -> Counters {
    COUNTERS.with(|counters| *counters.borrow())
}

fn bump_r() {
    COUNTERS.with(|counters| counters.borrow_mut().r += 1);
}

fn bump_q() {
    COUNTERS.with(|counters| counters.borrow_mut().q += 1);
}

fn bump_m() {
    COUNTERS.with(|counters| counters.borrow_mut().m += 1);
}

/// `ZSe`'s answer: either a simple command list or a too-complex reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Complexity {
    Simple { commands: Vec<SimpleCommand>, bare_assignment_names: Vec<String> },
    TooComplex { reason: String, differential: bool, node_type: Option<String> },
}

impl Complexity {
    pub fn too_complex(reason: impl Into<String>) -> Self {
        Self::TooComplex { reason: reason.into(), differential: false, node_type: None }
    }

    pub fn differential(reason: impl Into<String>) -> Self {
        Self::TooComplex { reason: reason.into(), differential: true, node_type: None }
    }
}

/// `w`: the command-substitution placeholder.
pub const CMDSUB_OUTPUT: &str = "__CMDSUB_OUTPUT__";
/// `x`: the tracked-variable placeholder.
pub const TRACKED_VAR: &str = "__TRACKED_VAR__";

/// `g0n`: a lone UTF-16 surrogate. A Rust `&str` cannot hold one, but the
/// reference's UTF-16 source can; the check stays for the conversion path.
fn has_lone_surrogate(source: &str) -> bool {
    let units: Vec<u16> = source.encode_utf16().collect();
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if (0xD800..=0xDBFF).contains(&unit) {
            if units.get(index + 1).is_some_and(|next| (0xDC00..=0xDFFF).contains(next)) {
                index += 2;
                continue;
            }
            return true;
        }
        if (0xDC00..=0xDFFF).contains(&unit) {
            return true;
        }
        index += 1;
    }
    false
}
/// `Met`: control characters.
static CONTROL: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[\x00-\x08\x0B-\x1F\x7F]"));
/// `jXt`: Unicode whitespace.
static UNICODE_WS: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"[\u{00A0}\u{1680}\u{2000}-\u{200B}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]",
    )
});
/// `h0n`: a backslash before a space or tab.
#[allow(dead_code, reason = "reference h0n kept beside the combined BACKSLASH_WS pattern")]
static BACKSLASH_SPACE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\\[ \t]"));
/// `y0n`: a line continuation (escaped newline).
#[allow(dead_code, reason = "reference y0n kept beside the combined BACKSLASH_WS pattern")]
static LINE_CONTINUATION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:^|[^ \t\\])(?:\\\\)*\\\n|[ \t](?:\\\\)+\\\n"));
/// `rt`: `h0n|y0n`.
static BACKSLASH_WS: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\\[ \t]|(?:^|[^ \t\\])(?:\\\\)*\\\n|[ \t](?:\\\\)+\\\n"));
/// `WXt`: zsh's `~[` dynamic directory syntax.
static ZSH_DYNAMIC_DIR: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"~\["));
/// `GXt`: zsh's `=cmd` equals expansion.
static ZSH_EQUALS: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"(?:^|[\s;&|])=[a-zA-Z_]"));
/// `_0n`: zsh's `<N-M>` numeric-range glob.
static ZSH_RANGE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"<\d*-\d*>"));
/// `st`: a brace group holding a quote character.
static BRACE_QUOTE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r#"\{[^}]*['\"]"#));
/// `F`: a brace expression with a comma or `..`.
static BRACE_EXPR: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\{[^\s]*(,|\.\.)[^\s]*\}"));
/// `te`: a brace body holding a backslash-brace.
static BRACE_ESCAPED: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\{[^{]*\\}"));
/// `ne`: a brace body holding a backslash-open.
static BRACE_OPEN_ESCAPED: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\{[^}]*\\\{"));
/// `IAt`: a backslash-unescaped backtick or dollar.
static BACKTICK_DOLLAR: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:^|[^\\])(?:\\\\)*[`$]"));
/// `HAt`: a backslash-unescaped quote.
static QUOTE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r#"(?:^|[^\\])(?:\\\\)*['\"]"#));
/// `Ke`: a quote, backtick or backslash in a command substitution's source.
static QUOTE_BACKTICK_SLASH: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r#"["`\\]"#));
/// `ue`: reads another process's environment.
static PROC_ENVIRON: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"/proc/.*/environ"));
/// `Net`'s `system(` check. The lookbehind is spelled as a consumed prefix.
static AWK_SYSTEM: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:^|[^A-Za-z_])system[\s\\]*\("));
/// `Net`'s command-pipe checks (`| "cmd"` or `| getline`).
static AWK_PIPE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r#"(?:^|[^|])\|&?[^/|%";#{}]*""#));
static AWK_GETLINE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:^|[^|])\|&?[\s\\]*getline\b"));
/// `Net`'s `@load`/`@include`/indirect-call checks.
static AWK_AT: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"@[\s\\]*(?:load|include)\b|@[\s\\]*[A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)?(?:\[[^\]]*\])*[\s\\]*\(",
    )
});
/// `Net`'s legacy `extension(` check.
static AWK_EXTENSION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:^|[^A-Za-z_])extension[\s\\]*\("));
/// `Net`'s gawk `/inet/` socket check.
static AWK_INET: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r#""/inet[46]?/"#));
/// The awk flags that read the program from a file, load extensions or
/// supply program fragments.
static AWK_PROGRAM_FLAG: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^-[bcCghIkMnNOPrsStV]*[fEileDW]|^--(?:fil|e|i|lo|s|de)"));
/// A cat-heredoc body that would turn the string into an option.
static OPTION_LEAD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^--?[A-Za-z0-9]"));
/// zsh's `$name:mod` suffix.
static ZSH_MOD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^:[a-zA-Z&]"));
/// zsh's `$name[expr]` / `$name:mod` after a special variable.
static ZSH_MOD_SPECIAL: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^[A-Za-z0-9_]*(\[|:[a-zA-Z&])"));
/// A word's backslash escape.
static WORD_ESCAPE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\\(.)"));
/// The `$'`/`$"` prefix `command_head` strips.
static COMMAND_HEAD_DOLLAR_QUOTE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r#" \$(['"])"#));
/// A plain variable name.
static PLAIN_NAME: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[A-Za-z_][A-Za-z0-9_]*$"));
/// An extended variable name (`:` and `-` allowed).
static EXTENDED_NAME: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[A-Za-z_][\w.:-]*$"));
/// A backslash-escaped identifier start.
static BACKSLASH_NAME_START: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^\\[A-Za-z_]"));
/// A command substitution or process substitution inside a word.
static SUSPICIOUS_PAREN: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\$\(\(?|[<>]\( "));
/// A declaration operand's extended name, optionally quoted.
static DECLARATION_EXTENDED_NAME: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r#"^[A-Za-z_][\w.:-]*['"]?$"#));
/// A declaration operand's plain name, optionally quoted.
static DECLARATION_PLAIN_NAME: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r#"^[A-Za-z_]\w*['"]?$"#));
/// Only spaces, tabs and escaped newlines between two offsets.
static INERT_GAP: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^(?:[ \t]|\\\n)*$"));
/// An array name carrying a `[`.
static ARRAY_NAME_BRACKET: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[^=]*\["));
/// A declaration flag that reads the value from a file (`-f`/`-F`).
static MINUS_F_FLAG: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-[A-Za-z]*[fF]"));
/// A declaration flag that reads the value from a file (`-f`/`-F`), with `+`.
static PLUS_MINUS_F_FLAG: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[-+][A-Za-z]*[fF]"));
/// A `$` starting a variable name.
static DOLLAR_VARIABLE_START: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\$[A-Za-z_]"));
/// An assignment word in a command.
static ASSIGNMENT_WORD: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^[A-Za-z_]\w*(\[[^\]]*\])?\+?="));
/// An assignment name.
static ASSIGNMENT_NAME: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[A-Za-z_]\w*$"));
/// A braced variable expansion in a value.
static BRACED_VARIABLE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\$\{[A-Za-z_][A-Za-z0-9_]*\}"));
/// A statically-known value word over the safe character set.
static PLAIN_VALUE_TEXT: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^[A-Za-z0-9 _+:./=\[\]-]*$"));
/// A leading `NAME=` assignment prefix.
static ASSIGNMENT_PREFIX: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r#"^['"]?[A-Za-z_]\w*="#));
/// A quote or backslash in a declaration operand.
static QUOTE_OR_BACKSLASH: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"['\\]"));
/// The `command -v`/`-V` flag.
static COMMAND_FLAG_PRINT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-[pP]*[vV]"));
/// The `exec -a` flag run.
static EXEC_FLAG_A: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-[cl]*a$"));
/// A backslash, quote or apostrophe in a declaration word.
static ESCAPE_OR_QUOTE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r#"[\\'"]"#));
/// A declaration flag carrying `m`.
static FLAG_M: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[+-].*m"));
/// A declaration flag carrying `f`.
static FLAG_F: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[+-].*f"));
/// A declaration flag carrying `u`/`U`.
static FLAG_UPPER_U: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[+-].*[uU]"));
/// A declaration flag carrying attribute `a` beside no `iEF`.
static FLAG_ATTRIBUTE_A: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^[+-][^iEF]*[aA][^iEF]*$"));
/// A declaration flag carrying an integer or lowercase attribute.
static FLAG_INTEGER_LOWER: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[+-].*[iluEFLRZ]"));
/// A declaration flag carrying `T`.
static FLAG_TRACE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[+-].*T"));
/// A parameter expansion subscript or modifier after a special variable.
static OPERAND_SUBSCRIPT_OR_MOD: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^\w*(\[|:[a-zA-Z&])"));
/// A `]]` conditional closer followed by a command separator.
static CONDITIONAL_TAIL: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"(?s)]].*[;\n&|<>]"));
/// A safe redirect target word.
static REDIRECT_TARGET_SAFE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^[A-Za-z0-9./_-]+$"));
/// A newline followed by a comment.
static NEWLINE_COMMENT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\n\s*#"));
/// A plain integer literal within the parser's bound.
static INTEGER_LITERAL: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^(0|[1-9][0-9]{0,17})$"));

/// `O`: a node's text with a word's backslash escapes removed.
pub(crate) fn unquote(e: &Node) -> String {
    if e.kind == "word" {
        return WORD_ESCAPE.replace_all(&e.text, "$1").into_owned();
    }
    unquote_text(&e.text)
}

/// `Ve`: the text with matching outer quotes removed.
pub(crate) fn unquote_text(text: &str) -> String {
    let bytes = text.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        return text[1..text.len() - 1].to_owned();
    }
    text.to_owned()
}

/// JavaScript's `text.slice(1, -1)` over UTF-16 code units: drops the first
/// and last code unit, clamped to empty for two code units or fewer. Used
/// where the reference slices a quoted token's outer characters without
/// requiring a closing quote, so a lone quote or an unclosed multi-byte
/// token lands on a character boundary instead of a Rust byte-slice panic.
fn js_slice_inner(text: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= 2 {
        return String::new();
    }
    String::from_utf16_lossy(&units[1..units.len() - 1])
}

/// `z`: the two placeholders substituted with the visible ellipsis forms.
pub fn spot(text: &str) -> String {
    text.replace(CMDSUB_OUTPUT, "$(\u{2026})").replace(TRACKED_VAR, "${\u{2026}}")
}

/// `Xe`: the node at `n` is preceded by a newline.
#[allow(
    dead_code,
    reason = "reference analyzer helper transcribed with the module; forge calls none yet"
)]
pub(crate) fn preceded_by_newline(text: &[u8], n: usize) -> bool {
    n > 0 && text[n - 1] == b'\n'
}

/// `Ae`: does the tree hold a node of this type?
pub(crate) fn contains_kind(e: &Node, kind: &str) -> bool {
    if e.kind == kind {
        return true;
    }
    e.children.iter().any(|child| contains_kind(child, kind))
}

/// `B`: does the tree hold an ANSI-C string?
pub(crate) fn has_ansi_c_string(e: &Node) -> bool {
    e.kind == "ansi_c_string" || e.children.iter().any(has_ansi_c_string)
}

/// `Y`: the command head with `$'` and quotes/backslashes removed.
pub(crate) fn command_head(text: &str) -> String {
    COMMAND_HEAD_DOLLAR_QUOTE.replace_all(text, "$1").replace(['"', '\'', '\\'], "")
}

/// `Pe`: does the tree hold a comment?
pub(crate) fn has_comment(e: &Node) -> bool {
    e.children.iter().any(|child| child.kind == "comment" || has_comment(child))
}

/// `_e`: is the operand a plain variable name?
pub(crate) fn plain_variable_name(text: &str, extended: bool, strip_subscript: bool) -> bool {
    let name_re = if extended { &EXTENDED_NAME } else { &PLAIN_NAME };
    let mut value = unquote_text(text);
    let first = text.as_bytes().first().copied();
    let leading_quote = match first {
        Some(byte @ (b'\'' | b'"')) => Some(char::from(byte)),
        _ => None,
    };
    if let Some(quote) = leading_quote {
        value = value.strip_prefix(quote).unwrap_or(&value).to_owned();
        if value.ends_with(quote) {
            value.pop();
        }
    } else if BACKSLASH_NAME_START.is_match(&value) {
        value = value[1..].to_owned();
    }
    if strip_subscript
        && let Some(quote) = leading_quote
        && let Some(bracket) = text.find('[')
        && let Some(quote_index) = text[1..].find(quote)
        && bracket > 0
        && quote_index + 1 > bracket
        && let Some(cut) = value.find('[')
    {
        value.truncate(cut);
    }
    let value = value.strip_suffix('+').unwrap_or(&value);
    name_re.is_match(value)
}

/// `N`: the text before the first top-level `=`.
pub(crate) fn before_equals(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut depth = 0;
    let mut quote: Option<u8> = None;
    let first = match bytes.first() {
        Some(b'\'') => Some(b'\''),
        Some(b'"') => Some(b'"'),
        _ => None,
    };
    let start = usize::from(first.is_some());
    for i in start..bytes.len() {
        let c = bytes[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'\'' | b'"' => {
                    if Some(c) != first {
                        quote = Some(c);
                    }
                }
                b'[' => depth += 1,
                b']' if depth > 0 => depth -= 1,
                b'=' if depth == 0 => return &text[..i],
                _ => {}
            },
        }
    }
    text
}

/// `E`: a flag word's inner value.
pub(crate) fn flag_value(text: &str) -> &str {
    let bytes = text.as_bytes();
    let start = usize::from(bytes.first() == Some(&b'$'));
    if let Some(&quote) = bytes.get(start)
        && (quote == b'\'' || quote == b'"')
        && text.len() >= start + 2
        && bytes[text.len() - 1] == quote
    {
        let inner = &text[start + 1..text.len() - 1];
        if (inner.starts_with('-') || inner.starts_with('+')) && !inner.contains(['\'', '"']) {
            return inner;
        }
    }
    if let Some(rest) = text.strip_prefix("\\")
        && (rest.starts_with('-') || rest.starts_with('+'))
    {
        return rest;
    }
    text
}

/// `C`: does the declaration command hold only inert assignment operands?
pub(crate) fn declaration_is_inert(e: &Node) -> bool {
    let flags: String = e
        .children
        .iter()
        .map(|child| flag_value(&child.text))
        .filter(|value| value.starts_with('-') || value.starts_with('+'))
        .collect();
    let numeric = flags.contains('i') || flags.contains('E') || flags.contains('F');
    e.children.iter().enumerate().all(|(index, child)| {
        if index == 0 || child.text.starts_with('-') || child.text.starts_with('+') {
            return true;
        }
        if numeric { numeric_assignment(&child.text) } else { inert_assignment(&child.text) }
    })
}

fn numeric_assignment(text: &str) -> bool {
    let Some((name, value)) = text.split_once('=') else {
        return false;
    };
    if !NAME_DOT.is_match(name.trim_end_matches('+')) {
        return false;
    }
    let parenthesized = value.starts_with('(') && value.ends_with(')');
    let quoted = value.len() >= 2
        && ((value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"')));
    let inner = if parenthesized || quoted { &value[1..value.len() - 1] } else { value };
    inner.chars().all(|c| c.is_ascii_digit() || "+-*/% ().".contains(c))
}

fn inert_assignment(text: &str) -> bool {
    let Some((name, value)) = text.split_once('=') else {
        return NAME_DOT.is_match(text);
    };
    if !NAME_DOT.is_match(name.trim_end_matches('+')) {
        return false;
    }
    let parenthesized = value.starts_with('(') && value.ends_with(')');
    let quoted = value.len() >= 2
        && ((value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"')));
    let inner = if parenthesized || quoted { &value[1..value.len() - 1] } else { value };
    inner
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '/' || c == '-' || c == ' ')
}

static NAME_DOT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[A-Za-z_][\w.-]*$"));

/// `dt`: only spaces, tabs and escaped newlines between the two offsets.
pub(crate) fn inert_gap(source: &[u8], start: usize, end: usize) -> bool {
    let mut i = start;
    while i < end {
        match source.get(i) {
            Some(b' ' | b'\t') => i += 1,
            Some(b'\\') if source.get(i + 1) == Some(&b'\n') => i += 2,
            _ => return false,
        }
    }
    true
}

/// `ht`: the source between two nodes, with line continuations removed,
/// contains a newline.
pub fn gap_has_newline(source: &[u8], start: usize, end: usize) -> bool {
    let slice = &source[start..end];
    let text = String::from_utf8_lossy(slice);
    text.replace("\\\r\n", "").replace("\\\n", "").contains('\n')
}

/// `Se`: mask brace contents so a brace body cannot be read as an operand.
pub(crate) fn mask_braces(text: &str) -> String {
    if !text.contains('{') {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut in_comment = false;
    let mut word_start = true;
    for &c in bytes {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
                out.push(c as char);
            } else if c == b'\\' {
                escaped = true;
                out.push(c as char);
            } else if c == q {
                quote = None;
                out.push(c as char);
            } else {
                out.push(if c == b'{' { ' ' } else { c as char });
            }
            continue;
        }
        if c == b'\\' {
            out.push('\\');
            word_start = false;
            continue;
        }
        if in_comment {
            out.push(c as char);
            if c == b'\n' {
                in_comment = false;
                word_start = true;
            }
            continue;
        }
        if c == b'#' && word_start {
            in_comment = true;
            out.push('#');
            continue;
        }
        if c == b'\'' || c == b'"' {
            quote = Some(c);
            out.push(c as char);
            word_start = false;
            continue;
        }
        if c == b'`' {
            quote = Some(b'`');
            out.push('`');
            word_start = false;
            continue;
        }
        out.push(if c == b'{' { ' ' } else { c as char });
        word_start =
            matches!(c, b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>');
    }
    out
}

/// `T`: does the text contain a glob character outside quotes and comments?
/// `Gwr`'s compound structure: a subshell anywhere in the command is the
/// reference's shell-operators ask, before any rule or redirect analysis.
pub fn has_subshell(tree: &Node) -> bool {
    let mut stack = vec![tree];
    while let Some(node) = stack.pop() {
        if node.kind == "subshell" {
            return true;
        }
        stack.extend(node.children.iter());
    }
    false
}

/// A command group (`{ ...; }`) is the reference's generic compound-statement
/// refusal, read after the subshell check.
pub fn has_compound_statement(tree: &Node) -> bool {
    let mut stack = vec![tree];
    while let Some(node) = stack.pop() {
        if node.kind == "compound_statement" {
            return true;
        }
        stack.extend(node.children.iter());
    }
    false
}

pub fn has_glob(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut word_start = true;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if in_backtick {
            if c == b'\\' && matches!(bytes.get(i + 1), Some(b'`' | b'\\' | b'$')) {
                i += 2;
                continue;
            }
            if c == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if in_single {
            if c == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == b'\\' && matches!(bytes.get(i + 1), Some(b'"' | b'\\' | b'`')) {
                i += 2;
                continue;
            }
            if c == b'`' {
                in_backtick = true;
                i += 1;
                continue;
            }
            if c == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if c == b'\\' && i + 1 < bytes.len() {
            if bytes[i + 1] != b'\n' {
                word_start = false;
            }
            i += 2;
            continue;
        }
        if c == b'#' && word_start {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            word_start = true;
            continue;
        }
        if c == b'`' {
            in_backtick = true;
            word_start = false;
            i += 1;
            continue;
        }
        if matches!(c, b'*' | b'?' | b'[') {
            return true;
        }
        if c == b'\'' {
            in_single = true;
        } else if c == b'"' {
            in_double = true;
        }
        word_start =
            matches!(c, b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>');
        i += 1;
    }
    false
}

/// `ve`: is there a `(` inside an expansion by `zsh`'s reading?
pub(crate) fn has_suspicious_paren(e: &Node) -> bool {
    if e.kind == "expansion" && SUSPICIOUS_PAREN.replace_all(&e.text, "").contains('(') {
        return true;
    }
    e.children.iter().any(has_suspicious_paren)
}

/// `qe`: a command's leading variable assignments.
#[allow(
    dead_code,
    reason = "reference analyzer helper transcribed with the module; forge calls none yet"
)]
pub(crate) fn leading_assignments(e: &Node) -> Vec<String> {
    if e.kind != "command" {
        return Vec::new();
    }
    let mut assignments = Vec::new();
    for child in &e.children {
        if child.kind == "variable_assignment" {
            assignments.push(child.text.clone());
        } else if child.kind == "command_name" || child.kind == "word" {
            break;
        }
    }
    assignments
}

/// `H`: is the operand a plain declaration name with an inert value?
pub(crate) fn declaration_operand_is_plain(e: &Node, function_flag: bool) -> bool {
    if e.kind == "number" || e.text.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let masked = mask_braces(&shell_word_text(e));
    if e.kind != "raw_string" && e.kind != "string" && BRACE_EXPR.is_match(&masked) {
        return false;
    }
    let stripped = if masked.starts_with('\'') || masked.starts_with('"') {
        &masked[1..]
    } else {
        &masked[..]
    };
    let equals = stripped.find('=').unwrap_or(stripped.len());
    let name = stripped[..equals].trim_end_matches('+');
    let name_re = if function_flag { &DECLARATION_EXTENDED_NAME } else { &DECLARATION_PLAIN_NAME };
    if !name_re.is_match(name) {
        return false;
    }
    if equals == stripped.len() {
        return true;
    }
    if e.children.iter().skip(2).any(|child| child.kind == "array") {
        return true;
    }
    if has_ansi_c_string(e) || masked.contains("$'") {
        return false;
    }
    if has_suspicious_paren(e) {
        return false;
    }
    let value = &stripped[equals + 1..];
    let mut value = value;
    loop {
        if value.starts_with('\\') || value.starts_with('\'') || value.starts_with('"') {
            value = &value[1..];
        } else if value.starts_with("$'") || value.starts_with("$\"") {
            value = &value[2..];
        } else if value.starts_with(CMDSUB_OUTPUT) {
            value = &value[CMDSUB_OUTPUT.len()..];
        } else {
            break;
        }
    }
    !value.starts_with('(')
}

/// The text a word-level node carries (`ft`'s substitution masking).
fn shell_word_text(e: &Node) -> String {
    let mut ranges = Vec::new();
    collect_substitutions(e, e.start, &mut ranges);
    if ranges.is_empty() {
        return e.text.clone();
    }
    ranges.sort_by_key(|(start, _)| *start);
    let bytes = e.text.as_bytes();
    let mut out = String::with_capacity(e.text.len());
    let mut cursor = 0;
    for (start, end) in ranges {
        if start < cursor || end > bytes.len() {
            return e.text.clone();
        }
        out.push_str(&String::from_utf8_lossy(&bytes[cursor..start]));
        out.push_str(CMDSUB_OUTPUT);
        cursor = end;
    }
    out.push_str(&String::from_utf8_lossy(&bytes[cursor..]));
    out
}

fn collect_substitutions(e: &Node, base: usize, out: &mut Vec<(usize, usize)>) {
    for child in &e.children {
        if matches!(
            child.kind.as_str(),
            "command_substitution"
                | "process_substitution"
                | "arithmetic_expansion"
                | "expansion"
                | "simple_expansion"
        ) {
            out.push((child.start.saturating_sub(base), child.end.saturating_sub(base)));
        } else {
            collect_substitutions(child, base, out);
        }
    }
}

/// `mt`: the statement-level node kinds.
static STATEMENT_KINDS: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "command",
        "variable_assignment",
        "variable_assignments",
        "list",
        "pipeline",
        "redirected_statement",
        "negated_command",
        "declaration_command",
        "unset_command",
        "test_command",
        "subshell",
        "compound_statement",
        "if_statement",
        "while_statement",
        "for_statement",
        "case_statement",
        "function_definition",
        "ERROR",
    ]
    .into_iter()
    .collect()
});

/// `fe`: the kinds `zXt` unwraps while looking for the previous statement.
static UNWRAP_KINDS: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["program", "list", "pipeline", "redirected_statement"].into_iter().collect());

/// `gt`: the kinds that trigger the glued-statement check.
static GLUED_KINDS: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    ["negated_command", "if_statement", "while_statement", "for_statement", "subshell"]
        .into_iter()
        .collect()
});

/// `it`: the keywords `Te` checks for a glued paren.
static KEYWORDS: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["if", "elif", "else", "while", "until", "case"].into_iter().collect());

/// `Tre`: parse and classify a command, treating an unavailable parser
/// worker as a parse abort. Safety gates that must fail closed call
/// `try_classify`.
pub fn classify(source: &str) -> (Complexity, Option<Node>) {
    classify_with(&PARSER_WORKER, source)
}

/// [`classify`] on an explicit parser worker.
pub(crate) fn classify_with(worker: &ParserWorker, source: &str) -> (Complexity, Option<Node>) {
    try_classify_with(worker, source).unwrap_or_else(|_| (parse_aborted(), None))
}

/// `Tre`: parse and classify a command, returning [`ParserUnavailable`] when
/// the parser worker cannot run the job.
pub fn try_classify(source: &str) -> Result<(Complexity, Option<Node>), ParserUnavailable> {
    try_classify_with(&PARSER_WORKER, source)
}

/// [`try_classify`] on an explicit parser worker.
pub(crate) fn try_classify_with(
    worker: &ParserWorker,
    source: &str,
) -> Result<(Complexity, Option<Node>), ParserUnavailable> {
    if let Some(result) = source_gate(source) {
        return Ok((result, None));
    }
    // `Let`'s length ceiling is `me` UTF-16 units; a longer command never
    // reaches the parser and answers the abort sentence.
    if source.encode_utf16().count() > 10_000 {
        return Ok((parse_aborted(), None));
    }
    // The parse and the tree walk are both recursive; they run on the
    // persistent parser worker's depth budget so deeply nested commands
    // classify the way the reference classifies them. A panic in the job
    // answers the same parse-abort classification as a reference parser
    // throw; an unavailable worker is returned so a safety gate fails closed.
    let source = source.to_owned();
    super::parser::with_parser_stack_on(worker, (parse_aborted(), None), move || {
        classify_inner(&source)
    })
}

fn classify_inner(source: &str) -> (Complexity, Option<Node>) {
    let tree = super::parser::Parser::parse_inner(source);
    let Some(tree) = tree else {
        return (parse_aborted(), None);
    };
    let result = analyze(source, &tree);
    (result, Some(tree))
}

/// `xV`: the parse-abort answer.
fn parse_aborted() -> Complexity {
    Complexity::TooComplex {
        reason: "Parser aborted (timeout, resource limit, or over-length)".to_owned(),
        differential: false,
        node_type: Some("PARSE_ABORT".to_owned()),
    }
}

/// `ZSe`'s source-only gates: the checks that answer before the tree is read.
fn source_gate(source: &str) -> Option<Complexity> {
    if has_lone_surrogate(source) {
        return Some(Complexity::differential("Contains lone surrogate"));
    }
    if CONTROL.is_match(source) {
        return Some(Complexity::differential("Contains control characters"));
    }
    if UNICODE_WS.is_match(source) {
        return Some(Complexity::differential("Contains Unicode whitespace"));
    }
    if BACKSLASH_WS.is_match(source) {
        return Some(Complexity::differential("Contains backslash-escaped whitespace"));
    }
    if ZSH_DYNAMIC_DIR.is_match(source) {
        return Some(Complexity::differential("Contains zsh ~[ dynamic directory syntax"));
    }
    if ZSH_EQUALS.is_match(source) {
        return Some(Complexity::differential("Contains zsh =cmd equals expansion"));
    }
    if ZSH_RANGE.is_match(source) {
        return Some(Complexity::differential("Contains zsh <N-M> numeric-range glob"));
    }
    if BRACE_QUOTE.is_match(&mask_braces(source)) {
        return Some(Complexity::differential(
            "Contains brace with quote character (expansion obfuscation)",
        ));
    }
    if source.trim().is_empty() {
        return Some(Complexity::Simple {
            commands: Vec::new(),
            bare_assignment_names: Vec::new(),
        });
    }
    None
}

/// `ZSe`: the analyzer over the source text and its parsed tree.
pub(crate) fn analyze(source: &str, tree: &Node) -> Complexity {
    if let Some(result) = source_gate(source) {
        return result;
    }
    for kind in ["backtick_body_empty", "backtick_body_overrun", "backtick_escape_unsupported"] {
        if contains_kind(tree, kind) {
            let reason = if kind == "backtick_body_empty" {
                "empty backtick substitution \u{2014} bash joins the surrounding words, so the parsed command boundaries cannot be trusted".to_owned()
            } else {
                format!(
                    "backtick substitution scan could not be trusted ({kind}) \u{2014} the parsed bytes may differ from what bash executes"
                )
            };
            return Complexity::TooComplex { reason, differential: true, node_type: None };
        }
    }
    if let Some(result) = glued_statement(tree, source.as_bytes(), 0) {
        return result;
    }
    if let Some(result) = declaration_and_command(tree) {
        return result;
    }
    let bytes = source.as_bytes();
    let is_separator = |unit: u8| matches!(unit, b' ' | b'\t' | b'\n' | b'\r' | b';' | b'&');
    let skip_separators = |mut at: usize, limit: usize| {
        while at < limit {
            let unit = bytes[at];
            if is_separator(unit) {
                at += 1;
            } else if unit == b'\\'
                && (bytes.get(at + 1) == Some(&b'\n')
                    || (bytes.get(at + 1) == Some(&b'\r') && bytes.get(at + 2) == Some(&b'\n')))
            {
                at += if bytes.get(at + 1) == Some(&b'\r') { 3 } else { 2 };
            } else {
                break;
            }
        }
        at
    };
    let mut children: Vec<(usize, usize)> =
        tree.children.iter().map(|child| (child.start, child.end)).collect();
    children.sort_by_key(|(start, _)| *start);
    let mut consumed = 0;
    for (start, end) in children {
        if skip_separators(consumed, start) < start {
            return Complexity::too_complex("Parser skipped input between top-level statements");
        }
        if end > consumed {
            consumed = end;
        }
    }
    if skip_separators(consumed, bytes.len()) < bytes.len() {
        return Complexity::too_complex("Parser did not consume trailing input");
    }
    if let Some(result) = redirect_check(tree) {
        return result;
    }
    let result = trailer(tree);
    if let Complexity::TooComplex { reason, .. } = &result
        && !matches!(&result, Complexity::TooComplex { node_type: Some(kind), .. } if kind == "ERROR")
        && error_expansion(tree)
    {
        return Complexity::TooComplex {
            reason: reason.clone(),
            differential: false,
            node_type: Some("ERROR".to_owned()),
        };
    }
    result
}

/// `$e`: does the tree hold an `ERROR` node starting with `${`?
fn error_expansion(e: &Node) -> bool {
    if e.kind == "ERROR" && e.text.starts_with("${") {
        return true;
    }
    e.children.iter().any(error_expansion)
}

/// `Te`: the glued-keyword and glued-comment checks.
fn glued_statement(e: &Node, source: &[u8], offset: usize) -> Option<Complexity> {
    for child in &e.children {
        let before = child.start.saturating_sub(1 + offset);
        if child.kind == "comment"
            && child.start > offset
            && matches!(source.get(before), Some(b')' | b'('))
        {
            return Some(Complexity::differential(
                "comment glued to a paren \u{2014} bash reads `)#\u{2026}` and `(#\u{2026}` as a comment, but zsh reads a keyword- or word-glued `(\u{2026})` as a glob group whose `#\u{2026}` text is word content that executes",
            ));
        }
        if let Some(result) = glued_statement(child, source, offset) {
            return Some(result);
        }
    }
    for child in &e.children {
        if child.kind == "case_item"
            && !child.children.iter().any(|item| item.kind == ")")
            && has_comment(child)
        {
            return Some(Complexity::differential(
                "`case` pattern group holds a comment \u{2014} bash reads no comment inside a pattern list, but zsh reads the group as one glob word and expands its contents",
            ));
        }
        if child.kind == "function" && !e.children.iter().any(|item| item.kind == "(") {
            let body = e.children.get(1);
            let redirected = e
                .children
                .iter()
                .find(|item| item.kind == "redirected_statement")
                .and_then(|item| item.children.first());
            let subshell = e
                .children
                .iter()
                .find(|item| item.kind == "subshell")
                .or_else(|| redirected.filter(|item| item.kind == "subshell"));
            if let (Some(body), Some(subshell)) = (body, subshell)
                && inert_gap(
                    source,
                    body.end.saturating_sub(offset),
                    subshell.start.saturating_sub(offset),
                )
            {
                return Some(Complexity::differential(
                    "`function` with a parenthesised body and no `()` \u{2014} bash reads a subshell body, but zsh reads one glob-group word and expands its contents",
                ));
            }
        }
        if KEYWORDS.contains(child.kind.as_str())
            && source.get(child.end.saturating_sub(offset)) == Some(&b'(')
        {
            return Some(Complexity::differential(format!(
                "`{}` glued to a paren \u{2014} bash reads a keyword and a subshell, but zsh reads one glob-group word and expands its contents",
                child.kind
            )));
        }
    }
    None
}

/// `zXt`: does a statement directly follow another on the same line?
pub(crate) fn glued_statement_pair(e: &Node) -> Option<Complexity> {
    let mut previous: Option<&Node> = None;
    for child in &e.children {
        if STATEMENT_KINDS.contains(child.kind.as_str()) {
            if let Some(previous) = previous {
                let mut current = child;
                while UNWRAP_KINDS.contains(current.kind.as_str()) {
                    let Some(next) = current.children.first() else {
                        break;
                    };
                    current = next;
                }
                if GLUED_KINDS.contains(current.kind.as_str())
                    && gap_has_newline(
                        e.text.as_bytes(),
                        previous.end.saturating_sub(e.start),
                        current.start.saturating_sub(e.start),
                    )
                {
                    let reason = if current.kind == "subshell" {
                        "`(\u{2026})` group directly follows a statement or word on the same line \u{2014} bash rejects the line, but zsh reads the glued `(\u{2026})` as a glob-group word and expands what follows it"
                    } else {
                        "statement directly follows another statement on the same line \u{2014} bash reads the text as one command (`!` and shell keywords are plain words after an assignment), not two statements"
                    };
                    return Some(Complexity::differential(reason));
                }
            }
            previous = Some(child);
        } else {
            previous = None;
        }
        if let Some(result) = glued_statement_pair(child) {
            return Some(result);
        }
    }
    None
}

/// `pt`: the trailer after the glued-statement and declaration checks.
fn trailer(e: &Node) -> Complexity {
    if let Some(result) = glued_statement_pair(e) {
        return result;
    }
    let mut commands = Vec::new();
    let mut assignments = Vec::new();
    let mut env = EnvMap::new();
    if let Some(result) = command_walk(e, &mut commands, &mut env, &mut assignments) {
        return result;
    }
    Complexity::Simple { commands, bare_assignment_names: assignments }
}

/// `De`: a file redirection's validation.
fn redirect_check(e: &Node) -> Option<Complexity> {
    if e.kind == "file_redirect"
        && let Some(result) = redirect_node(e)
    {
        return Some(result);
    }
    for child in &e.children {
        if let Some(result) = redirect_check(child) {
            return Some(result);
        }
    }
    None
}

/// `Le`: the file-redirect operand check.
fn redirect_node(e: &Node) -> Option<Complexity> {
    let bytes = e.text.as_bytes();
    let gap_re = &INERT_GAP;
    let mut cursor = e.start;
    for child in &e.children {
        if child.start > cursor {
            let gap = &bytes[cursor - e.start..child.start - e.start];
            let text = String::from_utf8_lossy(gap);
            if !gap_re.is_match(&text) {
                return Some(Complexity::too_complex(
                    "Redirect has unparsed bytes between children \u{2014} parser dropped content that shell will see",
                ));
            }
        }
        cursor = child.end;
    }
    if cursor < e.end {
        let gap = &bytes[cursor - e.start..];
        let text = String::from_utf8_lossy(gap);
        if !gap_re.is_match(&text) {
            return Some(Complexity::too_complex(
                "Redirect has unparsed trailing bytes \u{2014} parser dropped content that shell will see",
            ));
        }
    }
    let mut operator: Option<String> = None;
    let mut targets = 0;
    for child in &e.children {
        if child.kind == "variable_name" {
            return Some(Complexity::too_complex(format!(
                "Redirect uses {} fd-variable assignment \u{2014} modifies shell variable as side effect",
                child.text
            )));
        }
        if child.kind == "file_descriptor" {
            continue;
        }
        if child.kind == ">&-" || child.kind == "<&-" {
            operator = Some(child.kind.clone());
            continue;
        }
        if EE_OPERATORS.contains_key(child.kind.as_str()) {
            operator = Some(child.kind.clone());
            continue;
        }
        if matches!(operator.as_deref(), Some(">&" | "<&")) && child.text.starts_with('-') {
            return Some(Complexity::too_complex(
                "Redirect target after >& or <& starts with - \u{2014} bash treats the dash as close-fd and passes the rest to the command as a hidden argument",
            ));
        }
        if matches!(operator.as_deref(), Some(">&-" | "<&-")) {
            return Some(Complexity::too_complex(
                "Close-fd redirect is followed by a word \u{2014} bash passes it to the command as a hidden argument",
            ));
        }
        targets += 1;
        operator = None;
    }
    if targets > 1 {
        return Some(Complexity::too_complex(
            "Redirect has multiple targets \u{2014} post-redirect args swallowed",
        ));
    }
    None
}

/// The environment the walk tracks: a variable's statically known value, or
/// `TRACKED_VAR` when it lost its literal.
type EnvMap = std::collections::HashMap<String, String>;

/// `le`'s answer: the assignment's name, value and append flag.
struct Assignment {
    name: String,
    value: String,
    is_append: bool,
}

/// `kt`'s answer.
enum Value {
    Text(String),
    TooComplex(Complexity),
}

impl Value {
    fn text(self) -> Result<String, Complexity> {
        match self {
            Self::Text(text) => Ok(text),
            Self::TooComplex(complexity) => Err(complexity),
        }
    }
}

/// `b`: the statement walk.
fn command_walk(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &mut EnvMap,
    bare: &mut Vec<String>,
) -> Option<Complexity> {
    match e.kind.as_str() {
        "command" => {
            let result = command_node(e, commands, env, bare);
            match result {
                Ok(mut found) => {
                    commands.append(&mut found);
                    None
                }
                Err(complexity) => Some(complexity),
            }
        }
        "redirected_statement" => redirected_statement(e, commands, env, bare),
        "comment" => None,
        _ if UNWRAP_KINDS.contains(e.kind.as_str()) => {
            let pipeline = e.kind == "pipeline";
            let before = commands.len();
            let branch =
                !pipeline && e.children.iter().any(|child| child.kind == "||" || child.kind == "&");
            let condition = branch.then(|| env.clone());
            let mut scope = env.clone();
            let mut short_circuit: Option<Vec<String>> = None;
            for child in &e.children {
                if D_SEPARATORS.contains(child.kind.as_str()) {
                    if matches!(child.kind.as_str(), "||" | "|" | "|&" | "&") {
                        if child.kind == "||" {
                            let keys = short_circuit.get_or_insert_with(Vec::new);
                            for key in env.keys() {
                                if !keys.contains(key) {
                                    keys.push(key.clone());
                                }
                            }
                            let fallback = condition.as_ref().unwrap_or(env);
                            scope = fallback.clone();
                            for (key, value) in env.iter() {
                                if fallback.get(key) != Some(value) {
                                    scope.insert(key.clone(), TRACKED_VAR.to_owned());
                                }
                            }
                            for key in fallback.keys() {
                                if !env.contains_key(key) {
                                    scope.insert(key.clone(), TRACKED_VAR.to_owned());
                                }
                            }
                        } else {
                            scope = condition.clone().unwrap_or_else(|| env.clone());
                        }
                    } else if let Some(keys) = short_circuit.take() {
                        for key in keys {
                            env.insert(key, TRACKED_VAR.to_owned());
                        }
                        scope = env.clone();
                    }
                    continue;
                }
                if let Some(result) = command_walk(child, commands, &mut scope, bare) {
                    return Some(result);
                }
            }
            if let Some(keys) = short_circuit.take() {
                for key in keys {
                    env.insert(key, TRACKED_VAR.to_owned());
                }
            }
            if pipeline {
                env_merge(env, &scope);
                if commands.len() == before {
                    push_true(commands, e);
                }
            }
            None
        }
        "negated_command" => {
            let before = commands.len();
            for child in &e.children {
                if child.kind == "!" {
                    continue;
                }
                if let Some(result) = command_walk(child, commands, env, bare) {
                    return Some(result);
                }
            }
            if commands.len() == before {
                push_true(commands, e);
            }
            None
        }
        "declaration_command" => {
            let before = commands.len();
            let mut scope = env.clone();
            let mut function_flag = false;
            let mut unset_flag = false;
            let mut words: Vec<String> = Vec::new();
            let mut previous_end: Option<usize> = None;
            for child in &e.children {
                let glued = child.start == previous_end.unwrap_or(usize::MAX);
                previous_end = Some(child.end);
                match child.kind.as_str() {
                    "export" | "local" | "readonly" | "declare" | "typeset" => {
                        words.push(child.text.clone());
                    }
                    "word" | "number" | "raw_string" | "string" | "concatenation" => {
                        if glued {
                            return Some(Complexity::differential(format!(
                                "{} operand is split across adjacent quoted segments \u{2014} the shell joins them into one word the analyzer cannot verify",
                                words.first().cloned().unwrap_or_else(|| "declaration".to_owned())
                            )));
                        }
                        let value = match word_value(child, commands, env, bare).text() {
                            Ok(value) => value,
                            Err(complexity) => return Some(complexity),
                        };
                        if let Some(result) = declaration_flag_check(
                            &value,
                            &words,
                            child,
                            e,
                            &mut function_flag,
                            &mut unset_flag,
                        ) {
                            return Some(result);
                        }
                        if !value.starts_with('-')
                            && let Some((name, assigned)) = split_assignment(&value)
                        {
                            env_set(
                                &mut scope,
                                Assignment {
                                    name: name.to_owned(),
                                    value: assigned.to_owned(),
                                    is_append: false,
                                },
                                before > 0,
                            );
                            bare.push(name.to_owned());
                        }
                        words.push(value);
                    }
                    "variable_assignment" => {
                        if (words.first().map(String::as_str) == Some("declare")
                            || words.first().map(String::as_str) == Some("typeset")
                            || words.first().map(String::as_str) == Some("local"))
                            && !declaration_operand_is_plain(
                                child,
                                words
                                    .iter()
                                    .any(|word| word.starts_with('-') && word.contains(['f', 'F'])),
                            )
                        {
                            return Some(Complexity::differential(format!(
                                "{} operand '{}' is not a plain NAME with an inert value \u{2014} the shell may re-parse it as a subscript, an expanded name or a compound assignment",
                                words.first().cloned().unwrap_or_default(),
                                child.text
                            )));
                        }
                        let assignment = assignment_value(child, commands, env, bare);
                        let assignment = match assignment {
                            Ok(assignment) => assignment,
                            Err(complexity) => return Some(complexity),
                        };
                        let word = format!("{}={}", assignment.name, assignment.value);
                        let bare_name = assignment.name.clone();
                        env_set(&mut scope, assignment, before > 0);
                        bare.push(bare_name);
                        words.push(word);
                    }
                    "variable_name" => {
                        let name = &child.text;
                        if (words.first().map(String::as_str) == Some("declare")
                            || words.first().map(String::as_str) == Some("typeset")
                            || words.first().map(String::as_str) == Some("local")
                            || words.first().map(String::as_str) == Some("export"))
                            && !name.starts_with('-')
                            && ARRAY_NAME_BRACKET.is_match(name)
                        {
                            return Some(Complexity::differential(format!(
                                "{} positional '{}' contains array subscript \u{2014} bash and zsh evaluate $(cmd) in subscripts",
                                words.first().cloned().unwrap_or_default(),
                                name
                            )));
                        }
                        let function_flag = words.iter().any(|word| MINUS_F_FLAG.is_match(word));
                        let plain = PLAIN_NAME.is_match(name);
                        let extended = EXTENDED_NAME.is_match(name);
                        if !(plain || function_flag && extended) {
                            return Some(Complexity::differential(format!(
                                "{} operand '{}' is not a plain variable name \u{2014} the shell may turn it into an assignment the parser did not see",
                                words.first().cloned().unwrap_or_default(),
                                name
                            )));
                        }
                        words.push(name.clone());
                    }
                    _ => return Some(node_too_complex(child)),
                }
            }
            commands.push(SimpleCommand {
                argv: words,
                env_vars: Vec::new(),
                redirects: Vec::new(),
                text: e.text.clone(),
                embedded_redirects: 0,
                has_unquoted_glob: has_glob(&e.text),
                argv_source_literal: None,
                carve_out_may_desync_quote_scan: None,
                argv_unquoted_glob: None,
            });
            None
        }
        "variable_assignment" => {
            let before = commands.len();
            let assignment = match assignment_value(e, commands, env, bare) {
                Ok(assignment) => assignment,
                Err(complexity) => return Some(complexity),
            };
            if assignment_sensitive_name(&assignment.name) {
                return Some(Complexity::TooComplex {
                    reason: format!(
                        "{} assignment alters command lookup/execution for subsequent commands",
                        assignment.name
                    ),
                    differential: false,
                    node_type: Some("variable_assignment".to_owned()),
                });
            }
            if integer_attr(&assignment.name, &assignment.value) {
                return Some(Complexity::TooComplex {
                    reason: format!(
                        "{} has integer attribute \u{2014} assignment arith-evals RHS, which can execute subscript command substitution or abort/diverge at runtime",
                        assignment.name
                    ),
                    differential: false,
                    node_type: Some("variable_assignment".to_owned()),
                });
            }
            let bare_name = assignment.name.clone();
            env_set(env, assignment, before > 0);
            bare.push(bare_name);
            if commands.len() == before && has_arith(e) {
                push_true(commands, e);
            }
            None
        }
        "for_statement" => for_statement(e, commands, env, bare),
        "if_statement" | "while_statement" => {
            if e.kind == "while_statement" && no_unwind() {
                return Some(node_too_complex(e));
            }
            let snapshot =
                if e.kind == "while_statement" { Some((env.clone(), env.clone())) } else { None };
            let mut after_then = false;
            for child in &e.children {
                if matches!(
                    child.kind.as_str(),
                    "if" | "fi" | "else" | "elif" | "while" | "until" | ";"
                ) {
                    continue;
                }
                if child.kind == "then" {
                    after_then = true;
                    continue;
                }
                if child.kind == "do_group" {
                    let mut inner = env.clone();
                    env_merge(&mut inner, env);
                    for item in &child.children {
                        if matches!(item.kind.as_str(), "do" | "done" | ";") {
                            continue;
                        }
                        if let Some(result) = command_walk(item, commands, &mut inner, bare) {
                            return Some(result);
                        }
                    }
                    env_merge(env, &inner);
                    continue;
                }
                if matches!(child.kind.as_str(), "elif_clause" | "else_clause") {
                    let mut inner = env.clone();
                    for item in &child.children {
                        if matches!(item.kind.as_str(), "elif" | "else" | "then" | ";") {
                            continue;
                        }
                        if let Some(result) = command_walk(item, commands, &mut inner, bare) {
                            return Some(result);
                        }
                    }
                    env_merge(env, &inner);
                    continue;
                }
                let mut condition = env.clone();
                let before = commands.len();
                if let Some(result) = command_walk(child, commands, &mut condition, bare) {
                    return Some(result);
                }
                if after_then {
                    env_merge(env, &condition);
                    continue;
                }
                let prior = snapshot.as_ref().map_or_else(|| env.clone(), |(base, _)| base.clone());
                let updates: Vec<(String, String)> =
                    condition.iter().map(|(key, value)| (key.clone(), value.clone())).collect();
                for (key, value) in updates {
                    if let Some(known) = prior.get(&key)
                        && !is_dynamic(known)
                        && &value != known
                    {
                        return Some(Complexity::TooComplex {
                            reason: format!(
                                "'{key}' was tracked as literal '{known}' but condition may modify it (||/pipeline/unset/&&-short-circuit) \u{2014} cannot prove downstream value"
                            ),
                            differential: false,
                            node_type: Some(e.kind.clone()),
                        });
                    }
                    env.insert(key, value);
                }
                let keys: Vec<String> = env.keys().cloned().collect();
                for key in keys {
                    if !condition.contains_key(&key) {
                        let known =
                            snapshot.as_ref().map_or_else(|| env.clone(), |(_, map)| map.clone());
                        if let Some(value) = known.get(&key)
                            && !is_dynamic(value)
                        {
                            return Some(Complexity::TooComplex {
                                reason: format!(
                                    "'{key}' was tracked as literal '{value}' but condition may unset it (&&-short-circuit) \u{2014} cannot prove downstream value"
                                ),
                                differential: false,
                                node_type: Some(e.kind.clone()),
                            });
                        }
                        env.insert(key.clone(), TRACKED_VAR.to_owned());
                    }
                }
                let _ = before;
            }
            if let Some((base, _)) = snapshot {
                let keys: Vec<String> =
                    env.keys().filter(|key| !base.contains_key(*key)).cloned().collect();
                for key in keys {
                    env.remove(&key);
                }
            }
            None
        }
        "subshell" => {
            let mut inner = env.clone();
            let before = commands.len();
            let mut saw = false;
            for child in &e.children {
                if matches!(child.kind.as_str(), "(" | ")") {
                    continue;
                }
                if child.kind != "comment" {
                    saw = true;
                }
                if let Some(result) = command_walk(child, commands, &mut inner, bare) {
                    return Some(result);
                }
            }
            if saw && commands.len() == before {
                push_true(commands, e);
            }
            None
        }
        "test_command" => {
            let quoted = e.children.iter().any(|child| child.kind == "[[");
            let mut argv = vec!["[[".to_owned()];
            for child in &e.children {
                if matches!(child.kind.as_str(), "[[" | "]]" | "[" | "]") {
                    if child.text.is_empty() {
                        return Some(Complexity::differential(
                            "test_command early-close (quote in operator position)",
                        ));
                    }
                    continue;
                }
                if let Some(result) = test_operand(child, commands, &mut argv, env, bare, quoted) {
                    return Some(result);
                }
            }
            commands.push(SimpleCommand {
                argv,
                env_vars: Vec::new(),
                redirects: Vec::new(),
                text: e.text.clone(),
                embedded_redirects: 0,
                has_unquoted_glob: has_glob(&e.text),
                argv_source_literal: None,
                carve_out_may_desync_quote_scan: None,
                argv_unquoted_glob: None,
            });
            None
        }
        "unset_command" => unset_command(e, commands, env, bare),
        _ => Some(node_too_complex(e)),
    }
}

/// `kt`'s command text: the source text when it carries no variable
/// reference and no newline, else a re-quoted reconstruction.
fn command_text(source: &str, env_vars: &[(String, String)], argv: &[String]) -> String {
    if command_text_is_verbatim(source) {
        return source.to_owned();
    }
    let mut parts: Vec<String> = env_vars
        .iter()
        .map(|(name, value)| format!("{name}={}", quote_word(value, None)))
        .collect();
    parts.extend(argv.iter().enumerate().map(|(index, word)| quote_word(word, Some(index))));
    parts.join(" ")
}

/// Whether `command_text` keeps the source verbatim (and so keeps any
/// redirect tokens the source node already spells).
fn command_text_is_verbatim(source: &str) -> bool {
    !DOLLAR_VARIABLE_START.is_match(source) && !source.contains('\n')
}

/// The reference's `d`: a word quoted with single quotes when it is empty or
/// carries whitespace or a shell-significant character (a rejected `=` as the
/// command name is quoted too).
pub fn quote_word(word: &str, index: Option<usize>) -> String {
    let special = word.is_empty()
        || word.chars().any(|c| {
            matches!(
                c,
                '"' | '\''
                    | '\\'
                    | ' '
                    | '\t'
                    | '\n'
                    | '$'
                    | '`'
                    | ';'
                    | '|'
                    | '&'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '{'
                    | '}'
                    | '#'
            )
        });
    if special || (index == Some(0) && word.contains('=')) {
        format!("'{}'", word.replace('\'', "'\\''"))
    } else {
        word.to_owned()
    }
}

/// `kt`: a command's argv, env prefixes and redirects.
fn command_node(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &mut EnvMap,
    bare: &mut Vec<String>,
) -> Result<Vec<SimpleCommand>, Complexity> {
    let start = counter_snapshot();
    let mut argv = Vec::new();
    let mut globs = Vec::new();
    let mut prefix: Vec<(String, String)> = Vec::new();
    let mut redirects = Vec::new();
    for child in &e.children {
        match child.kind.as_str() {
            "variable_assignment" => {
                if !prefix.is_empty() {
                    let names: std::collections::HashSet<String> =
                        prefix.iter().map(|(name, _)| name.clone()).collect();
                    if let Some(reference) = references_env(child, &names) {
                        return Err(Complexity::TooComplex {
                            reason: format!(
                                "Env-prefix value references `${reference}` assigned by an earlier env-prefix in the same command \u{2014} runtime sees the earlier assignment, static analysis does not"
                            ),
                            differential: false,
                            node_type: Some("variable_assignment".to_owned()),
                        });
                    }
                }
                let assignment = assignment_value(child, commands, env, bare)?;
                if integer_attr(&assignment.name, &assignment.value) {
                    return Err(Complexity::TooComplex {
                        reason: format!(
                            "{} has integer attribute \u{2014} env-prefix arith-evals value, which can execute subscript command substitution or abort/diverge at runtime",
                            assignment.name
                        ),
                        differential: false,
                        node_type: Some("variable_assignment".to_owned()),
                    });
                }
                prefix.push((assignment.name, assignment.value));
            }
            "command_name" => {
                let head = child.children.first().unwrap_or(child);
                if no_unwind() {
                    if matches!(head.kind.as_str(), "simple_expansion" | "expansion") {
                        return Err(node_too_complex(head));
                    }
                    if matches!(head.kind.as_str(), "string" | "concatenation")
                        && has_expansion(head)
                    {
                        return Err(node_too_complex(head));
                    }
                }
                let value = word_value(head, commands, env, bare).text()?;
                argv.push(value);
                globs.push(has_glob(&head.text));
            }
            "word"
            | "number"
            | "raw_string"
            | "string"
            | "concatenation"
            | "arithmetic_expansion" => {
                let value = word_value(child, commands, env, bare).text()?;
                if value.starts_with('-')
                    && value.len() > 1
                    && value[1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                    && is_dynamic(&value)
                {
                    return Err(Complexity::TooComplex {
                        reason: "Argument starting with `-` contains runtime-determined content"
                            .to_owned(),
                        differential: false,
                        node_type: Some(child.kind.clone()),
                    });
                }
                argv.push(value);
                globs.push(has_glob(&child.text));
            }
            "simple_expansion" => {
                let value = simple_expansion(child, env, false)?;
                argv.push(value);
                globs.push(true);
            }
            "file_redirect" => {
                redirects.push(redirect_target(child, commands, env, bare)?);
            }
            "herestring_redirect" => {
                bump_r();
                herestring_check(child, commands, env, bare)?;
            }
            _ => return Err(node_too_complex(child)),
        }
    }
    command_writes(&argv, &prefix, env, bare)?;
    let text = command_text(&e.text, &prefix, &argv);
    // A verbatim text still carries the node's own leading redirects, so
    // they must not be appended again; the rebuilt form has dropped them.
    let embedded_redirects = if command_text_is_verbatim(&e.text) { redirects.len() } else { 0 };
    let end = counter_snapshot();
    let command = SimpleCommand {
        argv,
        env_vars: prefix,
        redirects,
        text,
        embedded_redirects,
        has_unquoted_glob: globs.iter().any(|glob| *glob),
        argv_source_literal: Some(end.r == start.r),
        carve_out_may_desync_quote_scan: Some(end.q != start.q),
        argv_unquoted_glob: Some(globs),
    };
    Ok(vec![command])
}

/// `bt`: the variables a command writes, which the environment must forget.
fn command_writes(
    argv: &[String],
    prefix: &[(String, String)],
    env: &mut EnvMap,
    bare: &mut Vec<String>,
) -> Result<(), Complexity> {
    let mut words = argv.to_vec();
    let mut written: Vec<String> = Vec::new();
    let mut bare_names: Vec<String> = Vec::new();
    let mut wrapped: Option<String> = None;
    let mut wrapper_verbose = false;
    while let Some(head) = words.first().cloned() {
        if WRAPPERS.contains(head.as_str()) {
            if matches!(wrapped.as_deref(), Some("builtin" | "command"))
                && head != "builtin"
                && head != "command"
            {
                if head == "noglob" && !wrapper_verbose {
                    return Err(Complexity::TooComplex {
                        reason: format!(
                            "'{} noglob' runs the wrapped command on zsh (for 'command', under POSIX_BUILTINS) but not bash \u{2014} cannot statically model whether it executes",
                            wrapped.unwrap_or_default()
                        ),
                        differential: false,
                        node_type: Some("command".to_owned()),
                    });
                }
                wrapper_verbose = true;
            }
            let mut index = 1;
            while index < words.len()
                && words[index].starts_with('-')
                && words[index][1..].chars().all(|c| c == '-' || c == 'p' || c == 'v' || c == 'V')
            {
                if words[index].contains(['v', 'V']) {
                    wrapper_verbose = true;
                }
                index += 1;
            }
            words.drain(..index);
            wrapped = Some(head);
        } else if head == "!" {
            if matches!(wrapped.as_deref(), Some("builtin" | "command")) {
                wrapper_verbose = true;
            }
            words.remove(0);
            wrapped = None;
        } else if is_assignment_word(&head) {
            if let Some(name) = assignment_name(&head) {
                written.push(name.clone());
                bare_names.push(name);
            }
            words.remove(0);
            wrapped = None;
        } else {
            break;
        }
    }
    let command = words.first().cloned();
    let tail = words.get(1..).unwrap_or(&[]);
    match command.as_deref() {
        None => {
            for (name, _) in prefix {
                record_name(&mut written, &mut bare_names, name);
            }
        }
        Some("declare" | "typeset" | "local" | "export" | "readonly") => {
            let command = command.as_deref().unwrap_or_default();
            for arg in tail {
                if arg.starts_with('-') && arg.contains('m') {
                    return Err(Complexity::TooComplex {
                        reason: format!(
                            "'{command} {arg}' (wrapped form) \u{2014} zsh -m/+m pattern-assigns every matching variable; cannot statically model target set"
                        ),
                        differential: false,
                        node_type: Some("command".to_owned()),
                    });
                }
                if let Some((name, _)) = arg.split_once('=')
                    && !arg.starts_with('-')
                {
                    record_name(&mut written, &mut bare_names, name.trim_end_matches('+'));
                }
            }
        }
        Some("read") => {
            let mut index = 0;
            let mut end_of_flags = false;
            let mut named = false;
            while index < tail.len() {
                let arg = &tail[index];
                if !end_of_flags && arg == "--" {
                    end_of_flags = true;
                    index += 1;
                    continue;
                }
                if !end_of_flags && arg.starts_with('-') {
                    if is_read_flag_word(arg) {
                        index += 2;
                        continue;
                    }
                    let mut step = 1;
                    for (offset, letter) in arg.char_indices().skip(1) {
                        if matches!(letter, 'a' | 'A') {
                            let rest = arg.get(offset + 1..).unwrap_or("");
                            let candidate = if rest.is_empty() {
                                tail.get(index + 1).map_or("", String::as_str)
                            } else {
                                rest
                            };
                            if !candidate.is_empty() {
                                if let Some(name) = leading_identifier(candidate) {
                                    record_name(&mut written, &mut bare_names, name);
                                }
                                named = true;
                            }
                            if offset + 1 == arg.len() {
                                step = 2;
                            }
                            break;
                        }
                        if READ_FLAG_LETTERS.contains(&letter) {
                            if offset + 1 == arg.len() {
                                step = 2;
                            }
                            break;
                        }
                    }
                    index += step;
                    continue;
                }
                if let Some(name) = leading_identifier(arg) {
                    record_name(&mut written, &mut bare_names, name);
                }
                named = true;
                index += 1;
            }
            if !named {
                written.push("REPLY".to_owned());
            }
        }
        Some("printf") => {
            let mut index = 0;
            while index < tail.len() {
                let arg = &tail[index];
                if arg == "--" || !arg.starts_with('-') {
                    break;
                }
                if arg == "-v" {
                    if let Some(name) = tail.get(index + 1) {
                        record_name(&mut written, &mut bare_names, name);
                    }
                    index += 2;
                    continue;
                }
                if let Some(name) = arg.strip_prefix("-v") {
                    record_name(&mut written, &mut bare_names, name);
                }
                index += 1;
            }
        }
        Some("getopts") => {
            if let Some(name) = tail.get(2) {
                record_name(&mut written, &mut bare_names, name);
            }
            record_name(&mut written, &mut bare_names, "OPTARG");
            env.insert("OPTIND".to_owned(), TRACKED_VAR.to_owned());
        }
        Some("wait") => {
            for arg in tail {
                if arg == "--" || !arg.starts_with('-') {
                    break;
                }
                if let Some(name) = arg.strip_prefix("-p") {
                    record_name(&mut written, &mut bare_names, name);
                }
            }
        }
        Some("unset" | "unsetenv") => {
            let unsetenv = command.as_deref() == Some("unsetenv");
            for arg in tail {
                if arg.starts_with('-') {
                    continue;
                }
                if !PLAIN_NAME.is_match(arg) {
                    return Err(Complexity::TooComplex {
                        reason: format!(
                            "'unset {arg}' (wrapped form) \u{2014} non-identifier operand may pathname-expand; cannot statically know which var is unset"
                        ),
                        differential: false,
                        node_type: Some("command".to_owned()),
                    });
                }
                if unsetenv {
                    continue;
                }
                if sensitive_name(arg) {
                    return Err(Complexity::TooComplex {
                        reason: format!(
                            "'unset' targets shell variable {arg} (exec-influencing / integer-attr / IFS / PS4)"
                        ),
                        differential: false,
                        node_type: Some("command".to_owned()),
                    });
                }
                env.insert(arg.clone(), String::new());
            }
        }
        Some("print") => {
            let mut index = 0;
            while index < tail.len() {
                let arg = &tail[index];
                if arg == "--" || arg == "-" || !arg.starts_with('-') {
                    break;
                }
                if let Some(name) = arg.strip_prefix("-v") {
                    record_name(&mut written, &mut bare_names, name);
                }
                index += 1;
            }
        }
        Some("set") => {
            for arg in tail {
                if arg == "--" || !arg.starts_with('-') {
                    break;
                }
                if let Some(name) = arg.strip_prefix("-A") {
                    record_name(&mut written, &mut bare_names, name);
                }
            }
        }
        Some("mapfile" | "readarray") => {
            let mut named = false;
            for arg in tail {
                if arg.starts_with('-') {
                    continue;
                }
                record_name(&mut written, &mut bare_names, arg);
                named = true;
            }
            if !named {
                record_name(&mut written, &mut bare_names, "MAPFILE");
            }
        }
        Some("cd" | "chdir" | "pushd" | "popd") => {
            env.insert("PWD".to_owned(), TRACKED_VAR.to_owned());
            env.insert("OLDPWD".to_owned(), TRACKED_VAR.to_owned());
        }
        _ => {}
    }
    if let Some(command) = command.as_deref()
        && !prefix.is_empty()
        && VXT_COMMANDS.contains(command)
    {
        for (name, _) in prefix {
            record_name(&mut written, &mut bare_names, name);
        }
    }
    for name in &written {
        if sensitive_name(name) {
            return Err(Complexity::TooComplex {
                reason: format!(
                    "'{}' writes shell variable {name} (exec-influencing / integer-attr / IFS) \u{2014} value cannot be statically verified",
                    command
                        .as_deref()
                        .or_else(|| prefix.first().map(|(name, _)| name.as_str()))
                        .unwrap_or("")
                ),
                differential: false,
                node_type: Some("command".to_owned()),
            });
        }
        env.insert(name.clone(), TRACKED_VAR.to_owned());
    }
    bare.extend(bare_names);
    Ok(())
}

/// The reference `f` match: the leading identifier `/^[A-Za-z_][A-Za-z0-9_]*/`.
fn leading_identifier(text: &str) -> Option<&str> {
    let mut bytes = text.bytes();
    let first = bytes.next()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let length = 1 + bytes.take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').count();
    text.get(..length)
}

/// Record one written name into the written list and the bare-name list.
fn record_name(written: &mut Vec<String>, bare_names: &mut Vec<String>, name: &str) {
    if !name.is_empty() {
        written.push(name.to_owned());
        bare_names.push(name.to_owned());
    }
}

/// `ebe`: the read flags that take a separate operand.
const READ_FLAG_LETTERS: [char; 7] = ['p', 'd', 'n', 'N', 't', 'u', 'i'];

/// `ebe.has(word)`: an exact single-letter read flag word.
fn is_read_flag_word(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next() == Some('-')
        && chars.next().is_some_and(|letter| READ_FLAG_LETTERS.contains(&letter))
        && chars.next().is_none()
}

fn is_assignment_word(text: &str) -> bool {
    ASSIGNMENT_WORD.is_match(text)
}

fn assignment_name(text: &str) -> Option<String> {
    let equals = text.find('=')?;
    let name = text[..equals].trim_end_matches('+');
    let name = name.split('[').next().unwrap_or(name);
    ASSIGNMENT_NAME.is_match(name).then(|| name.to_owned())
}

static WRAPPERS: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["command", "builtin", "noglob", "nocorrect", "time"].into_iter().collect());
#[allow(dead_code, reason = "reference print-flag set kept beside the transcribed loop")]
static PRINT_FLAGS: LazyLock<std::collections::HashSet<char>> =
    LazyLock::new(|| ['f', 'C', 'x', 'X', 'u'].into_iter().collect());
static VXT_COMMANDS: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        ":", "break", "continue", "return", "exit", "shift", "times", "set", "export", "readonly",
        "unset",
    ]
    .into_iter()
    .collect()
});

/// `xt`: a redirected statement.
fn redirected_statement(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &mut EnvMap,
    bare: &mut Vec<String>,
) -> Option<Complexity> {
    let mut redirects = Vec::new();
    let mut body = None;
    let mut had_heredoc = false;
    for child in &e.children {
        match child.kind.as_str() {
            "file_redirect" => match redirect_target(child, commands, env, bare) {
                Ok(redirect) => redirects.push(redirect),
                Err(complexity) => return Some(complexity),
            },
            "heredoc_redirect" => {
                had_heredoc = true;
                if let Err(complexity) = heredoc_check(child) {
                    return Some(complexity);
                }
            }
            _ if EE_KINDS.contains(child.kind.as_str()) => {
                if matches!(child.kind.as_str(), "list" | "negated_command")
                    && let Some(inner) = list_tail(child)
                {
                    return Some(node_too_complex(inner));
                }
                body = Some(child);
            }
            _ => return Some(node_too_complex(child)),
        }
    }
    let Some(body) = body else {
        let embedded_redirects = redirects.len();
        commands.push(SimpleCommand {
            argv: Vec::new(),
            env_vars: Vec::new(),
            redirects,
            text: e.text.clone(),
            embedded_redirects,
            has_unquoted_glob: has_glob(&e.text),
            argv_source_literal: None,
            carve_out_may_desync_quote_scan: None,
            argv_unquoted_glob: None,
        });
        return None;
    };
    let before = commands.len();
    let mut scope = env.clone();
    match body.kind.as_str() {
        "list" => {
            if body.children.len() == 3
                && body.children[0].kind != "&&"
                && body.children[1].kind == "&&"
            {
                if let Some(result) = command_walk(&body.children[0], commands, &mut scope, bare) {
                    return Some(result);
                }
                scope.clone_from(env);
                if let Some(result) = command_walk(&body.children[2], commands, &mut scope, bare) {
                    return Some(result);
                }
            } else {
                if let Some(result) = command_walk(body, commands, &mut scope, bare) {
                    return Some(result);
                }
                scope.clone_from(env);
            }
        }
        _ if UNWRAP_KINDS.contains(body.kind.as_str()) => {
            if let Some(result) = command_walk(body, commands, &mut scope, bare) {
                return Some(result);
            }
            scope.clone_from(env);
        }
        _ => {
            if let Some(result) = command_walk(body, commands, &mut scope, bare) {
                return Some(result);
            }
        }
    }
    if had_heredoc {
        for command in &mut commands[before..] {
            command.argv_source_literal = Some(false);
        }
    }
    if redirects.is_empty() {
        return None;
    }
    if commands.len() > before {
        if let Some(last) = commands.last_mut() {
            last.redirects.extend(redirects);
        }
    } else {
        let embedded_redirects = redirects.len();
        commands.push(SimpleCommand {
            argv: Vec::new(),
            env_vars: Vec::new(),
            redirects,
            text: e.text.clone(),
            embedded_redirects,
            has_unquoted_glob: has_glob(&e.text),
            argv_source_literal: None,
            carve_out_may_desync_quote_scan: None,
            argv_unquoted_glob: None,
        });
    }
    None
}

/// `A`: a word's analysis.
fn word_value(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &EnvMap,
    bare: &mut Vec<String>,
) -> Value {
    match e.kind.as_str() {
        "word" => {
            if BRACE_EXPR.is_match(&e.text) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Word contains brace expansion syntax".to_owned(),
                    differential: true,
                    node_type: Some("word".to_owned()),
                });
            }
            if BRACE_ESCAPED.is_match(&e.text) || BRACE_OPEN_ESCAPED.is_match(&e.text) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Brace body contains backslash-escaped brace".to_owned(),
                    differential: true,
                    node_type: Some("word".to_owned()),
                });
            }
            if BACKTICK_DOLLAR.is_match(&e.text) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Word contains unescaped ` or $ \u{2014} parser missed expansion"
                        .to_owned(),
                    differential: true,
                    node_type: Some("word".to_owned()),
                });
            }
            if QUOTE.is_match(&e.text) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Word contains unescaped quote \u{2014} parser absorbed quote into brace-body word"
                        .to_owned(),
                    differential: false,
                    node_type: Some("word".to_owned()),
                });
            }
            Value::Text(unquote(e))
        }
        "number" => {
            if !e.children.is_empty() {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Number node contains expansion (NN# arithmetic base syntax)"
                        .to_owned(),
                    differential: false,
                    node_type: Some(e.children[0].kind.clone()),
                });
            }
            Value::Text(e.text.clone())
        }
        "raw_string" => Value::Text(js_slice_inner(&e.text)),
        "string" => string_value(e, commands, env, bare),
        "concatenation" => {
            if BRACE_EXPR.is_match(&e.text) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Brace expansion".to_owned(),
                    differential: true,
                    node_type: Some("concatenation".to_owned()),
                });
            }
            if BRACE_ESCAPED.is_match(&e.text) || BRACE_OPEN_ESCAPED.is_match(&e.text) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Brace body contains backslash-escaped brace".to_owned(),
                    differential: true,
                    node_type: Some("concatenation".to_owned()),
                });
            }
            let mut text = String::new();
            let mut unquoted_brace = false;
            let mut cursor = e.start;
            for (index, child) in e.children.iter().enumerate() {
                if child.start > cursor {
                    return Value::TooComplex(Complexity::TooComplex {
                        reason: "Concatenation has unparsed bytes between children \u{2014} parser dropped content that shell will see".to_owned(),
                        differential: false,
                        node_type: Some("concatenation".to_owned()),
                    });
                }
                cursor = child.end;
                if child.kind == "word" && child.text.contains('{') {
                    unquoted_brace = true;
                }
                if (child.kind == "simple_expansion" || child.kind == "expansion")
                    && e.children.get(index + 1).is_some_and(|next| {
                        next.text.starts_with('[') || ZSH_MOD.is_match(&next.text)
                    })
                {
                    return Value::TooComplex(Complexity::TooComplex {
                        reason:
                            "zsh $name[expr] / $name:mod in bare concatenation \u{2014} recursive eval"
                                .to_owned(),
                        differential: true,
                        node_type: Some("concatenation".to_owned()),
                    });
                }
                let value = word_value(child, commands, env, bare);
                let Value::Text(part) = value else {
                    return value;
                };
                text.push_str(&part);
            }
            if unquoted_brace && (text.contains(',') || text.contains("..")) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Brace expansion (unquoted `{` in concatenation with `,`/`..`)"
                        .to_owned(),
                    differential: false,
                    node_type: Some("concatenation".to_owned()),
                });
            }
            if ZSH_DYNAMIC_DIR.is_match(&text) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "zsh ~[ dynamic directory syntax (post-collapse)".to_owned(),
                    differential: true,
                    node_type: Some("concatenation".to_owned()),
                });
            }
            if ZSH_EQUALS.is_match(&text) {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "zsh =cmd expansion (post-collapse)".to_owned(),
                    differential: true,
                    node_type: Some("concatenation".to_owned()),
                });
            }
            Value::Text(text)
        }
        "simple_expansion" | "expansion" => {
            bump_r();
            match simple_expansion(e, env, false) {
                Ok(text) => Value::Text(text),
                Err(complexity) => Value::TooComplex(complexity),
            }
        }
        "arithmetic_expansion" => {
            bump_r();
            if let Some(result) = arithmetic_check(e) {
                Value::TooComplex(result)
            } else {
                Value::Text(TRACKED_VAR.to_owned())
            }
        }
        _ => Value::TooComplex(node_too_complex(e)),
    }
}

/// `he`: an arithmetic expansion's leaves are literals and operators.
fn arithmetic_check(e: &Node) -> Option<Complexity> {
    for child in &e.children {
        if child.children.is_empty() {
            if !WT.is_match(&child.text) {
                return Some(Complexity::TooComplex {
                    reason: format!(
                        "Arithmetic expansion references variable or non-literal: {}",
                        child.text
                    ),
                    differential: false,
                    node_type: Some("arithmetic_expansion".to_owned()),
                });
            }
            continue;
        }
        match child.kind.as_str() {
            "binary_expression"
            | "unary_expression"
            | "ternary_expression"
            | "parenthesized_expression" => {
                if let Some(result) = arithmetic_check(child) {
                    return Some(result);
                }
            }
            _ => return Some(node_too_complex(child)),
        }
    }
    None
}

/// `Fe`: a double-quoted string's analysis.
fn string_value(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &EnvMap,
    bare: &mut Vec<String>,
) -> Value {
    let mut text = String::new();
    let mut previous_end: Option<usize> = None;
    let mut content = false;
    let mut dynamic = false;
    let mut empty_expansion = false;
    let bytes = e.text.as_bytes();
    for (index, child) in e.children.iter().enumerate() {
        if let Some(end) = previous_end
            && child.start > end
        {
            let start = end.saturating_sub(e.start);
            let stop = child.start.saturating_sub(e.start);
            let gap = if stop > start {
                String::from_utf8_lossy(&bytes[start..stop]).into_owned()
            } else {
                String::new()
            };
            if gap.contains('`') {
                return Value::TooComplex(Complexity::TooComplex {
                    reason: "Unanalyzable backtick body in double-quoted string gap \u{2014} shell-evaluated value unknown".to_owned(),
                    differential: true,
                    node_type: Some("string".to_owned()),
                });
            }
            if !gap.is_empty() {
                text.push_str(&gap);
                content = true;
            }
        }
        previous_end = Some(child.end);
        match child.kind.as_str() {
            "\"" => {
                previous_end = Some(child.end);
            }
            "string_content" => {
                text.push_str(&unescape_string_content(&child.text));
                content = true;
            }
            "$" => {
                if let Some(next) = e.children.get(index + 1)
                    && next.kind == "string_content"
                {
                    if next.text.starts_with('[') {
                        return Value::TooComplex(Complexity::TooComplex {
                            reason:
                                "Legacy $[...] arithmetic inside double-quotes \u{2014} recursive subscript eval"
                                    .to_owned(),
                            differential: true,
                            node_type: Some("string".to_owned()),
                        });
                    }
                    if matches!(next.text.chars().next(), Some('+' | '^' | '=' | '~')) {
                        return Value::TooComplex(Complexity::TooComplex {
                            reason: "zsh $+/$^/$=/$~ prefix-flag expansion \u{2014} value defeats downstream content checks".to_owned(),
                            differential: true,
                            node_type: Some("string".to_owned()),
                        });
                    }
                }
                text.push('$');
                content = true;
            }
            "command_substitution" => match cat_heredoc_body(child) {
                CatHeredoc::Dangerous => return Value::TooComplex(node_too_complex(child)),
                CatHeredoc::Body(body) => {
                    if QUOTE_BACKTICK_SLASH.is_match(&child.text) {
                        bump_q();
                    }
                    let body = body.trim_end_matches('\n').to_owned();
                    if body.contains('\n') {
                        let candidate = format!("{text}{body}");
                        if OPTION_LEAD.is_match(&candidate) {
                            return Value::TooComplex(Complexity::TooComplex {
                                reason: "cat-heredoc body would make the argument start with option syntax".to_owned(),
                                differential: false,
                                node_type: Some("command_substitution".to_owned()),
                            });
                        }
                        bump_m();
                        text.push('\n');
                        text.push_str(CMDSUB_OUTPUT);
                        content = true;
                    } else {
                        bump_m();
                        text.push_str(&body);
                        content = true;
                    }
                }
                CatHeredoc::NotCat => {
                    if let Some(result) = substitution_block(child, commands, env, bare) {
                        return Value::TooComplex(result);
                    }
                    bump_r();
                    text.push_str(CMDSUB_OUTPUT);
                    dynamic = true;
                }
            },
            "simple_expansion" => {
                bump_r();
                let value = match simple_expansion(child, env, true) {
                    Ok(value) => value,
                    Err(complexity) => return Value::TooComplex(complexity),
                };
                if let Some(next) = e.children.get(index + 1) {
                    let special =
                        child.children.iter().any(|item| item.kind == "special_variable_name");
                    if next.kind == "string_content"
                        && (next.text.starts_with('[')
                            || ZSH_MOD.is_match(&next.text)
                            || (special && ZSH_MOD_SPECIAL.is_match(&next.text)))
                    {
                        return Value::TooComplex(Complexity::TooComplex {
                            reason: "zsh \"$name[expr]\" / \"$name:mod\" inside double-quotes \u{2014} recursive eval".to_owned(),
                            differential: true,
                            node_type: Some("string".to_owned()),
                        });
                    }
                }
                if is_dynamic(&value) {
                    dynamic = true;
                } else if !value.is_empty() {
                    content = true;
                } else {
                    empty_expansion = true;
                }
                text.push_str(&value);
            }
            "arithmetic_expansion" => {
                if let Some(result) = arithmetic_check(child) {
                    return Value::TooComplex(result);
                }
                bump_r();
                text.push_str(TRACKED_VAR);
                dynamic = true;
            }
            _ => return Value::TooComplex(node_too_complex(child)),
        }
    }
    if dynamic {
        let collapsed = text.replace(CMDSUB_OUTPUT, "").replace(TRACKED_VAR, "");
        if collapsed.chars().count() <= 1 {
            return Value::TooComplex(node_too_complex(e));
        }
    }
    if !content && !dynamic && !empty_expansion && e.text.chars().count() > 2 {
        let first = e.text.chars().next().map_or(0, char::len_utf8);
        let last = e.text.chars().next_back().map_or(0, char::len_utf8);
        let inner: String = e.text[first..e.text.len().saturating_sub(last)].to_owned();
        if inner.contains('`') || inner.contains("$(") {
            return Value::TooComplex(Complexity::TooComplex {
                reason: "Delimiters-only string node contains unparsed command substitution"
                    .to_owned(),
                differential: true,
                node_type: Some("string".to_owned()),
            });
        }
        return Value::Text(inner);
    }
    Value::Text(text)
}

/// `le`: a variable assignment's name, value and append flag.
fn assignment_value(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &EnvMap,
    bare: &mut Vec<String>,
) -> Result<Assignment, Complexity> {
    let mut name = None;
    let mut value = String::new();
    let mut is_append = false;
    for child in &e.children {
        match child.kind.as_str() {
            "variable_name" => name = Some(child.text.clone()),
            "=" => is_append = false,
            "+=" => is_append = true,
            "command_substitution" => {
                if let Some(complexity) = substitution_block(child, commands, env, bare) {
                    return Err(complexity);
                }
                CMDSUB_OUTPUT.clone_into(&mut value);
            }
            "simple_expansion" => {
                let text = simple_expansion(child, env, true)?;
                value = text;
            }
            _ => {
                let text = word_value(child, commands, env, bare).text()?;
                value = text;
            }
        }
    }
    let Some(name) = name else {
        return Err(Complexity::TooComplex {
            reason: "Variable assignment without name".to_owned(),
            differential: false,
            node_type: Some("variable_assignment".to_owned()),
        });
    };
    if !PLAIN_NAME.is_match(&name) {
        return Err(Complexity::TooComplex {
            reason: format!("Invalid variable name (bash treats as command): {name}"),
            differential: false,
            node_type: Some("variable_assignment".to_owned()),
        });
    }
    if name == "IFS" {
        return Err(Complexity::TooComplex {
            reason: "IFS assignment changes word-splitting \u{2014} cannot model statically"
                .to_owned(),
            differential: false,
            node_type: Some("variable_assignment".to_owned()),
        });
    }
    if name == "PS4" || name == "PROMPT4" {
        if is_append {
            return Err(Complexity::TooComplex {
                reason: "PS4 += cannot be statically verified \u{2014} combine into a single PS4= assignment"
                    .to_owned(),
                differential: false,
                node_type: Some("variable_assignment".to_owned()),
            });
        }
        if is_dynamic(&value) {
            return Err(Complexity::TooComplex {
                reason: "PS4 value derived from cmdsub/variable \u{2014} runtime unknowable"
                    .to_owned(),
                differential: false,
                node_type: Some("variable_assignment".to_owned()),
            });
        }
        let stripped = BRACED_VARIABLE.replace_all(&value, "");
        if !PLAIN_VALUE_TEXT.is_match(&stripped) {
            return Err(Complexity::TooComplex {
                reason: "PS4 value outside safe charset \u{2014} only ${VAR} refs and [A-Za-z0-9 _+:.=/[]-] allowed"
                    .to_owned(),
                differential: false,
                node_type: Some("variable_assignment".to_owned()),
            });
        }
    }
    if value.contains('~') {
        return Err(Complexity::TooComplex {
            reason: "Tilde in assignment value \u{2014} bash may expand at assignment time"
                .to_owned(),
            differential: false,
            node_type: Some("variable_assignment".to_owned()),
        });
    }
    Ok(Assignment { name, value, is_append })
}

/// `Ne`: the declaration/command spellings the walk cannot trust.
fn declaration_and_command(e: &Node) -> Option<Complexity> {
    if e.kind == "declaration_command" || e.kind == "unset_command" {
        if e.kind == "declaration_command"
            && e.children.iter().any(|child| {
                if child.text.is_empty() {
                    return false;
                }
                let first = e.children.first().map_or("", |first| first.text.as_str());
                let flag_re = if first == "export" || first == "readonly" { &*LT } else { &*DE };
                flag_re.is_match(flag_value(&child.text))
            })
            && !declaration_is_inert(e)
        {
            return Some(Complexity::differential(format!(
                "{} with a flag that changes assignment semantics and an operand it would evaluate",
                e.children.first().map_or("declare", |child| child.text.as_str())
            )));
        }
        let unset = e.kind == "unset_command";
        let first = e.children.first().map_or("", |child| child.text.as_str());
        let name_context = unset || matches!(first, "declare" | "typeset" | "local" | "export");
        let declare_context = matches!(first, "declare" | "typeset" | "local");
        let function_flag =
            e.children.iter().any(|child| PLUS_MINUS_F_FLAG.is_match(flag_value(&child.text)));
        let mut previous: Option<&Node> = None;
        for (index, child) in e.children.iter().enumerate() {
            if index > 1
                && let Some(previous) = previous
                && child.kind != "variable_assignment"
                && child.start == previous.end
            {
                return Some(Complexity::differential(format!(
                    "{} operand '{}{}' is split across adjacent quoted segments \u{2014} the shell joins them into one word the analyzer cannot verify",
                    first, previous.text, child.text
                )));
            }
            if index > 0
                && child.kind == "ansi_c_string"
                && child.text.starts_with("$'")
                && child.text.chars().nth(2).is_some_and(|c| c == '-' || c == '+')
            {
                return Some(Complexity::differential(format!(
                    "{} flag {} \u{2014} a $'\u{2026}' flag word the shell decodes",
                    first, child.text
                )));
            }
            if index > 0 && !child.text.starts_with('-') {
                let word_like = matches!(
                    child.kind.as_str(),
                    "word" | "raw_string" | "concatenation" | "variable_name" | "number"
                );
                if child.kind == "ansi_c_string" && (name_context || first == "readonly") {
                    return Some(Complexity::differential(format!(
                        "{} operand {} \u{2014} a $'…' word the shell decodes, which may carry a subscript the parser cannot read",
                        first, child.text
                    )));
                }
                if declare_context {
                    if !declaration_operand_is_plain(child, function_flag) {
                        return Some(Complexity::differential(format!(
                            "{} operand '{}' is not a plain NAME with an inert value \u{2014} the shell may re-parse it as a subscript, an expanded name or a compound assignment",
                            first, child.text
                        )));
                    }
                    previous = Some(child);
                    continue;
                }
                let name = before_equals(&child.text);
                let assignment = ASSIGNMENT_PREFIX.is_match(&child.text);
                let dynamic = if word_like {
                    name_context && name.contains('[')
                        || if assignment {
                            name[1..].contains('\\')
                        } else {
                            child.text[1..].contains('\\')
                        }
                } else {
                    child.kind == "string"
                        && if assignment { name.contains('\\') } else { child.text.contains('\\') }
                };
                let escaped = child.kind == "variable_assignment"
                    && QUOTE_OR_BACKSLASH.is_match(before_equals(&child.text));
                let dollar = word_like
                    && name_context
                    && name.starts_with('$')
                    && child.text.contains(['[', '`', '\'', '"']);
                if dynamic || escaped || dollar {
                    return Some(Complexity::differential(format!(
                        "{} operand '{}' carries a subscript or escape the shell evaluates \u{2014} the parser read it as literal text",
                        first, child.text
                    )));
                }
                let plain = if child.kind == "variable_name" {
                    PLAIN_NAME.is_match(&child.text)
                        || function_flag && EXTENDED_NAME.is_match(&child.text)
                } else {
                    matches!(child.kind.as_str(), "word" | "concatenation" | "raw_string")
                        || child.kind == "string" && before_equals(&child.text) != child.text
                };
                if plain && !plain_variable_name(&child.text, function_flag, first == "readonly") {
                    return Some(Complexity::differential(format!(
                        "{} operand '{}' is not a plain variable name \u{2014} the shell expands or matches it before assigning",
                        first, child.text
                    )));
                }
            }
            previous = Some(child);
        }
    }
    if e.kind == "command" {
        let head = e.children.iter().find(|child| child.kind == "command_name");
        let head_index = head.and_then(|head| e.children.iter().position(|child| child == head));
        let args: Vec<&Node> = e
            .children
            .iter()
            .enumerate()
            .filter(|(index, child)| {
                head_index.is_none_or(|head_index| *index > head_index)
                    && child.kind != "command_name"
            })
            .map(|(_, child)| child)
            .collect();
        if let Some(head) = head {
            if has_ansi_c_string(head) && args.iter().any(|child| !child.text.starts_with('-')) {
                return Some(Complexity::differential(format!(
                    "command head {} \u{2014} a $'…' word the shell decodes before looking the command up",
                    head.text
                )));
            }
            let mut name = command_head(&head.text);
            let mut rest = args.clone();
            let mut saw_wrapper = false;
            let mut command_v = false;
            while AT.is_match(&name) && !rest.is_empty() {
                saw_wrapper = true;
                while !rest.is_empty() && rest[0].text.starts_with('-') {
                    let flag = flag_value(&rest[0].text);
                    if name == "command" && COMMAND_FLAG_PRINT.is_match(flag) {
                        command_v = true;
                    }
                    let skip = if name == "exec" && EXEC_FLAG_A.is_match(flag) { 2 } else { 1 };
                    rest = rest.get(skip..).unwrap_or(&[]).to_vec();
                }
                if !command_v
                    && !rest.is_empty()
                    && has_ansi_c_string(rest[0])
                    && rest.iter().skip(1).any(|child| !child.text.starts_with('-'))
                {
                    return Some(Complexity::differential(format!(
                        "command head {} after {} \u{2014} a $'…' word the shell decodes before looking the command up",
                        rest[0].text, name
                    )));
                }
                name = rest.first().map(|child| command_head(&child.text)).unwrap_or_default();
                rest = rest.get(1..).unwrap_or(&[]).to_vec();
            }
            let declaration =
                saw_wrapper || command_head(&head.text) != head.text || XE.is_match(&head.text);
            if !command_v && declaration && XE.is_match(&name) {
                let integer = name == "integer" || name == "float";
                let children: Vec<Node> = head
                    .children
                    .clone()
                    .into_iter()
                    .chain(integer.then(|| Node {
                        kind: head.kind.clone(),
                        text: "-i".to_owned(),
                        start: head.start,
                        end: head.end,
                        children: head.children.clone(),
                    }))
                    .chain(rest.iter().map(|child| (*child).clone()))
                    .collect();
                let adapted = Node {
                    kind: e.kind.clone(),
                    text: e.text.clone(),
                    start: e.start,
                    end: e.end,
                    children,
                };
                let flags: String = rest
                    .iter()
                    .map(|child| flag_value(&child.text))
                    .filter(|value| value.starts_with('-') || value.starts_with('+'))
                    .collect();
                let operand_context = integer
                    || matches!(name.as_str(), "declare" | "typeset" | "local" | "private")
                        && OT.is_match(&flags)
                    || matches!(name.as_str(), "export" | "readonly") && CT.is_match(&flags);
                let operands: Vec<&Node> =
                    rest.iter().filter(|child| !child.text.starts_with('-')).copied().collect();
                let function = flags.contains(['f', 'F']);
                let mut suspect = operand_context && !declaration_is_inert(&adapted)
                    || rest.iter().any(|child| {
                        child.kind == "ansi_c_string"
                            && child.text.starts_with("$'")
                            && child.text.chars().nth(2).is_some_and(|c| c == '-' || c == '+')
                    });
                if matches!(
                    name.as_str(),
                    "declare" | "typeset" | "local" | "integer" | "float" | "private"
                ) {
                    suspect |=
                        operands.iter().any(|child| !declaration_operand_is_plain(child, function));
                } else {
                    suspect |= operands.iter().any(|child| {
                        if child.kind == "ansi_c_string" {
                            return true;
                        }
                        let name = before_equals(&child.text);
                        ESCAPE_OR_QUOTE.is_match(
                            name.trim_start_matches(['\'', '"']).trim_end_matches(['\'', '"']),
                        ) || name != "readonly" && name.contains('[')
                            || name.starts_with('$')
                            || (matches!(
                                child.kind.as_str(),
                                "word" | "concatenation" | "raw_string"
                            ) || child.kind == "string"
                                && before_equals(&child.text) != child.text)
                                && !plain_variable_name(&child.text, function, name == "readonly")
                    });
                }
                if suspect {
                    return Some(Complexity::differential(format!(
                        "{} spelled '{}' with an operand the shell would evaluate \u{2014} the parser did not read this as a declaration",
                        name,
                        if saw_wrapper {
                            format!("{} \u{2026}", head.text)
                        } else {
                            head.text.clone()
                        }
                    )));
                }
            }
        }
    }
    for child in &e.children {
        if let Some(result) = declaration_and_command(child) {
            return Some(result);
        }
    }
    None
}

fn declaration_flag_check(
    value: &str,
    words: &[String],
    child: &Node,
    e: &Node,
    function_flag: &mut bool,
    unset_flag: &mut bool,
) -> Option<Complexity> {
    let first = words.first().map_or("", String::as_str);
    if FLAG_M.is_match(value) {
        return Some(Complexity::TooComplex {
            reason: format!(
                "{first} flag {value} \u{2014} zsh -m/+m pattern-assigns every matching variable; cannot statically model target set"
            ),
            differential: false,
            node_type: Some("declaration_command".to_owned()),
        });
    }
    if matches!(first, "declare" | "typeset" | "local" | "readonly") {
        if FLAG_F.is_match(value) {
            *function_flag = true;
        }
        if FLAG_UPPER_U.is_match(value) {
            *unset_flag = true;
        }
        if *function_flag && *unset_flag {
            return Some(Complexity::TooComplex {
                reason: format!(
                    "{first} with both -f and -u/-U flags \u{2014} zsh marks a function for autoload (synonym of 'autoload'), creating a function from file contents at call time"
                ),
                differential: false,
                node_type: Some("declaration_command".to_owned()),
            });
        }
    }
    if matches!(first, "declare" | "typeset" | "local") && DE.is_match(value) {
        return Some(if declaration_is_inert(e) {
            Complexity::TooComplex {
                reason: format!(
                    "declare flag {value} changes assignment semantics (nameref/integer/float/array/width-truncation/case-conversion)"
                ),
                differential: false,
                node_type: Some("declaration_command".to_owned()),
            }
        } else {
            Complexity::differential(format!(
                "declare flag {value} changes assignment semantics (nameref/integer/float/array/width-truncation/case-conversion)"
            ))
        });
    }
    if matches!(first, "export" | "readonly")
        && FLAG_ATTRIBUTE_A.is_match(value)
        && !declaration_is_inert(e)
    {
        return Some(Complexity::differential(format!(
            "{first} flag {value} with an operand bash would evaluate as a compound array assignment"
        )));
    }
    if matches!(first, "export" | "readonly") && FLAG_INTEGER_LOWER.is_match(value) {
        return Some(if declaration_is_inert(e) {
            Complexity::TooComplex {
                reason: format!(
                    "{first} flag {value} \u{2014} zsh bin_typeset mathevals (-i/-E/-F), width-truncates (-L/-R/-Z), or case-converts (-l/-u) the assigned value"
                ),
                differential: false,
                node_type: Some("declaration_command".to_owned()),
            }
        } else {
            Complexity::differential(format!(
                "{first} flag {value} \u{2014} zsh bin_typeset mathevals (-i/-E/-F), width-truncates (-L/-R/-Z), or case-converts (-l/-u) the assigned value"
            ))
        });
    }
    if FLAG_TRACE.is_match(value) {
        return Some(Complexity::TooComplex {
            reason: format!(
                "{first} -T creates a user-defined zsh tied pair \u{2014} tracked literals for its operands are unreliable"
            ),
            differential: false,
            node_type: Some("declaration_command".to_owned()),
        });
    }
    if matches!(first, "declare" | "typeset" | "local" | "export")
        && !value.starts_with('-')
        && ARRAY_NAME_BRACKET.is_match(value)
    {
        return Some(Complexity::differential(format!(
            "{first} positional '{value}' contains array subscript \u{2014} zsh/bash evaluate $(cmd) in subscripts"
        )));
    }
    if matches!(first, "declare" | "typeset" | "local")
        && !value.starts_with('-')
        && !value.starts_with('+')
        && !declaration_operand_is_plain(
            child,
            words.iter().any(|word| PLUS_MINUS_F_FLAG.is_match(word)),
        )
    {
        return Some(Complexity::differential(format!(
            "{first} operand '{}' is not a plain NAME with an inert value \u{2014} the shell may re-parse it as a subscript, an expanded name or a compound assignment",
            child.text
        )));
    }
    None
}

fn node_too_complex(e: &Node) -> Complexity {
    let reason = if e.kind == "ERROR" {
        "Parse error".to_owned()
    } else if RE_SET.contains(e.kind.as_str()) {
        format!("Contains {}", e.kind)
    } else {
        format!("Contains shell syntax ({}) that cannot be statically analyzed", e.kind)
    };
    Complexity::TooComplex { reason, differential: false, node_type: Some(e.kind.clone()) }
}

fn split_assignment(value: &str) -> Option<(&str, &str)> {
    let (name, rest) = value.split_once('=')?;
    let name = name.trim_end_matches('+');
    PLAIN_NAME.is_match(name).then_some((name, rest))
}

fn env_set(env: &mut EnvMap, assignment: Assignment, prefix: bool) {
    if prefix {
        env.insert(assignment.name, TRACKED_VAR.to_owned());
        return;
    }
    if assignment.is_append && !env.contains_key(&assignment.name) {
        return;
    }
    let existing = env.get(&assignment.name).cloned();
    if let Some(existing) = &existing
        && !assignment.is_append
        && existing != &assignment.value
        && !is_dynamic(&assignment.value)
    {
        env.insert(assignment.name, TRACKED_VAR.to_owned());
        return;
    }
    let value = if assignment.is_append {
        format!("{}{}", existing.unwrap_or_default(), assignment.value)
    } else {
        assignment.value
    };
    env.insert(assignment.name, value);
}

fn env_merge(env: &mut EnvMap, other: &EnvMap) {
    let updates: Vec<(String, String)> = other
        .iter()
        .filter(|(key, value)| env.get(*key).is_some_and(|existing| existing != *value))
        .map(|(key, _)| (key.clone(), TRACKED_VAR.to_owned()))
        .collect();
    for (key, value) in updates {
        env.insert(key, value);
    }
    let missing: Vec<String> =
        env.keys().filter(|key| !other.contains_key(*key)).cloned().collect();
    for key in missing {
        env.insert(key, TRACKED_VAR.to_owned());
    }
}

fn push_true(commands: &mut Vec<SimpleCommand>, e: &Node) {
    commands.push(SimpleCommand {
        argv: vec!["true".to_owned()],
        env_vars: Vec::new(),
        redirects: Vec::new(),
        text: e.text.clone(),
        embedded_redirects: 0,
        has_unquoted_glob: has_glob(&e.text),
        argv_source_literal: None,
        carve_out_may_desync_quote_scan: None,
        argv_unquoted_glob: None,
    });
}

/// `Net`'s first refusal for an awk program, with its sentence, in the
/// reference's order.
pub fn awk_program_refusal(text: &str) -> Option<&'static str> {
    if AWK_SYSTEM.is_match(text) {
        return Some("awk program contains system() which executes arbitrary commands");
    }
    if AWK_PIPE.is_match(text) || AWK_GETLINE.is_match(text) {
        return Some(
            "awk program contains a command pipe (| \"cmd\" or | getline) which executes arbitrary commands",
        );
    }
    if AWK_AT.is_match(text) {
        return Some(
            "awk program contains @load/@include or an @indirect call which can execute arbitrary code",
        );
    }
    if AWK_EXTENSION.is_match(text) {
        return Some(
            "awk program contains extension() which loads arbitrary native code (legacy gawk)",
        );
    }
    if AWK_INET.is_match(text) {
        return Some("awk program opens a gawk /inet/ network socket which can exfiltrate data");
    }
    None
}

/// `Net`: an awk program carrying a construct that executes or exfiltrates.
fn awk_program_dangerous(text: &str) -> bool {
    awk_program_refusal(text).is_some()
}

/// Whether one awk argument is a flag that reads the program from a file,
/// loads extensions or supplies program fragments.
pub fn awk_program_flag(argument: &str) -> bool {
    AWK_PROGRAM_FLAG.is_match(argument)
}

/// `Et`'s answer for a command substitution node.
enum CatHeredoc {
    /// Not the `cat <<DELIM` shape, so the walk treats it as a normal
    /// substitution.
    NotCat,
    /// The body reads the environment or runs an awk program.
    Dangerous,
    /// The literal body, which the shell passes to `cat` unchanged.
    Body(String),
}

/// `Et`: `cat` fed by one quoted-delimiter heredoc has a statically known
/// output, so the walk can use the body instead of a placeholder.
fn cat_heredoc_body(e: &Node) -> CatHeredoc {
    let mut redirect = None;
    for child in &e.children {
        if matches!(child.kind.as_str(), "$(" | ")") {
            continue;
        }
        if child.kind == "redirected_statement" && redirect.is_none() {
            redirect = Some(child);
        } else {
            return CatHeredoc::NotCat;
        }
    }
    let Some(redirect) = redirect else {
        return CatHeredoc::NotCat;
    };
    let mut saw_cat = false;
    let mut body = None;
    for child in &redirect.children {
        if child.kind == "command" {
            if child.children.len() != 1 {
                return CatHeredoc::NotCat;
            }
            let head = &child.children[0];
            if head.kind != "command_name" || head.text != "cat" {
                return CatHeredoc::NotCat;
            }
            saw_cat = true;
        } else if child.kind == "heredoc_redirect" {
            if heredoc_check(child).is_err() {
                return CatHeredoc::NotCat;
            }
            for item in &child.children {
                if item.kind == "<<-" {
                    return CatHeredoc::NotCat;
                }
                if item.kind == "heredoc_body" {
                    body = Some(item.text.clone());
                }
            }
        } else {
            return CatHeredoc::NotCat;
        }
    }
    if !saw_cat {
        return CatHeredoc::NotCat;
    }
    let Some(body) = body else {
        return CatHeredoc::NotCat;
    };
    if PROC_ENVIRON.is_match(&body) || awk_program_dangerous(&body) {
        return CatHeredoc::Dangerous;
    }
    CatHeredoc::Body(body)
}

/// `pe`: walk a command substitution's statements in a subshell scope.
fn substitution_block(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &EnvMap,
    bare: &mut Vec<String>,
) -> Option<Complexity> {
    let mut scope = env.clone();
    let bytes = e.text.as_bytes();
    let mut accounted = 0usize;
    for child in &e.children {
        let start = child.start.saturating_sub(e.start);
        if !substitution_gap_ok(bytes, accounted, start) {
            return Some(Complexity::too_complex(
                "command substitution contains bytes no parsed node accounts for",
            ));
        }
        accounted = child.end.saturating_sub(e.start);
    }
    if !substitution_gap_ok(bytes, accounted, bytes.len()) {
        return Some(Complexity::too_complex(
            "command substitution contains bytes no parsed node accounts for",
        ));
    }
    let before = commands.len();
    let mut dynamic = false;
    for child in &e.children {
        if matches!(child.kind.as_str(), "$(" | "`" | ")") {
            continue;
        }
        if child.kind != "comment" {
            dynamic = true;
        }
        if let Some(result) = command_walk(child, commands, &mut scope, bare) {
            return Some(result);
        }
    }
    if dynamic && commands.len() == before {
        push_true(commands, e);
    }
    None
}

/// The byte holes between a substitution's children: only separators and
/// escaped newlines may go unaccounted for.
fn substitution_gap_ok(bytes: &[u8], mut at: usize, end: usize) -> bool {
    while at < end {
        match bytes.get(at) {
            Some(b' ' | b'\t' | b'\n' | b'\r' | b';' | b'&') => at += 1,
            Some(b'\\') if bytes.get(at + 1) == Some(&b'\n') => at += 2,
            Some(b'\\')
                if bytes.get(at + 1) == Some(&b'\r') && bytes.get(at + 2) == Some(&b'\n') =>
            {
                at += 3;
            }
            _ => return false,
        }
    }
    true
}

/// `string_content`'s unescaping: drop `\\`+newline, then unescape a single
/// `\\([$`"\\])` in one left-to-right pass.
fn unescape_string_content(text: &str) -> String {
    let mut stage = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'\n') {
            chars.next();
            continue;
        }
        stage.push(c);
    }
    let mut out = String::with_capacity(stage.len());
    let mut chars = stage.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.clone().next() {
                Some(next @ ('$' | '`' | '"' | '\\')) => {
                    out.push(next);
                    chars.next();
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn simple_expansion(e: &Node, env: &EnvMap, safe_only: bool) -> Result<String, Complexity> {
    let mut name = None;
    let mut special = false;
    for child in &e.children {
        if child.kind == "variable_name" {
            name = Some(child.text.clone());
            break;
        }
        if child.kind == "special_variable_name" {
            name = Some(child.text.clone());
            special = true;
            break;
        }
    }
    let Some(name) = name else {
        return Err(node_too_complex(e));
    };
    if let Some(value) = env.get(&name) {
        if SPECIAL_NAMES.contains(name.as_str()) {
            return if safe_only && J_SET.contains(name.as_str()) && name != "BASHPID" {
                Ok(TRACKED_VAR.to_owned())
            } else {
                Err(node_too_complex(e))
            };
        }
        if is_dynamic(value) {
            if !safe_only {
                return Err(node_too_complex(e));
            }
            return Ok(value.clone());
        }
        if !safe_only && (value.is_empty() || GE.is_match(value)) {
            return Err(node_too_complex(e));
        }
        return Ok(value.clone());
    }
    if name == "HOME" {
        let home = std::env::var("HOME").unwrap_or_default();
        if !safe_only && (home.is_empty() || GE.is_match(&home)) {
            return Err(node_too_complex(e));
        }
        return Ok(home);
    }
    if safe_only {
        if J_SET.contains(name.as_str()) {
            return Ok(TRACKED_VAR.to_owned());
        }
        if special && (TT_SET.contains(name.as_str()) || name.chars().all(|c| c.is_ascii_digit())) {
            return Ok(TRACKED_VAR.to_owned());
        }
    }
    Err(node_too_complex(e))
}

fn test_operand(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    argv: &mut Vec<String>,
    env: &EnvMap,
    bare: &mut Vec<String>,
    quoted: bool,
) -> Option<Complexity> {
    if IE_SET.contains(e.kind.as_str()) {
        for (index, child) in e.children.iter().enumerate() {
            if matches!(child.kind.as_str(), "simple_expansion" | "expansion") {
                let next = e.children.get(index + 1).map_or("", |next| next.text.as_str());
                let special =
                    child.children.iter().any(|item| item.kind == "special_variable_name");
                if next.starts_with('[')
                    || (next.starts_with(':')
                        && next.chars().nth(1).is_some_and(|c| c.is_ascii_alphabetic() || c == '&'))
                    || (special && OPERAND_SUBSCRIPT_OR_MOD.is_match(next))
                {
                    return Some(Complexity::differential(
                        "zsh $name[expr] / $name:mod in [[ ]] operand \u{2014} recursive eval",
                    ));
                }
            }
            if let Some(result) = test_operand(child, commands, argv, env, bare, quoted) {
                return Some(result);
            }
        }
        return None;
    }
    match e.kind.as_str() {
        "test_operator" | "!" | "(" | ")" | "&&" | "||" | "==" | "=" | "!=" | "<" | ">" | "=~" => {
            if e.text.is_empty() {
                return Some(Complexity::differential(
                    "Test command has a synthesized zero-width token \u{2014} parser diverged from shell",
                ));
            }
            argv.push(e.text.clone());
            None
        }
        "regex" | "extglob_pattern" => {
            if REGEX_EXPANSION.is_match(&e.text) {
                return Some(Complexity::differential(format!(
                    "[[ ]] {} contains expansion / command / process substitution",
                    e.kind
                )));
            }
            if e.text.starts_with("=(") {
                let name = if e.kind == "extglob_pattern" { "pattern" } else { &e.kind };
                return Some(Complexity::differential(format!(
                    "[[ ]] {name} contains zsh =(CMD) process substitution"
                )));
            }
            if e.kind == "regex" && zsh_process_sub(&e.text) {
                return Some(Complexity::differential(
                    "[[ ]] regex contains zsh =(CMD) process substitution",
                ));
            }
            if e.kind == "extglob_pattern" && has_unquoted_amp(&e.text) {
                return Some(Complexity::differential(
                    "[[ ]] pattern contains unquoted & (zsh splits the word at & at any depth)",
                ));
            }
            if e.kind == "regex" {
                if has_glued_or(&e.text) {
                    return Some(Complexity::differential(
                        "[[ ]] regex contains glued || (zsh splits it as a cond operator)",
                    ));
                }
                if has_unquoted_amp(&e.text) {
                    return Some(Complexity::differential(
                        "[[ ]] regex contains unquoted & (zsh splits the word at & at any depth)",
                    ));
                }
                if unbalanced_parens(&e.text) {
                    return Some(Complexity::differential(
                        "[[ ]] regex has unbalanced parentheses (parser desync)",
                    ));
                }
            }
            if e.text.contains("&&") {
                return Some(Complexity::differential(
                    "[[ ]] pattern leaf contains `&&` \u{2014} shell cond-lexer divergence (zsh splits the word there)",
                ));
            }
            if has_cond_closer(&e.text) {
                return Some(Complexity::differential(
                    "[[ ]] pattern leaf contains a potential standalone `]]` closer \u{2014} shell cond-lexer divergence (zsh may close the conditional early)",
                ));
            }
            argv.push(e.text.clone());
            None
        }
        "test_rhs_missing" => Some(Complexity::too_complex(
            "Test command comparison is missing its right-hand side \u{2014} parser dropped consumed bytes",
        )),
        _ => {
            let value = word_value(e, commands, env, bare).text();
            match value {
                Ok(text) => {
                    if (quoted && (has_cond_closer(&text) || has_cond_closer(&e.text)))
                        || CONDITIONAL_TAIL.is_match(&text)
                    {
                        return Some(Complexity::differential(if quoted {
                            "[[ ]] quoted operand contains `]]` closer or `]]`+separator bytes \u{2014} possible parser quote-state desync"
                        } else {
                            "test command quoted operand contains `]]`+separator bytes \u{2014} possible parser quote-state desync"
                        }));
                    }
                    argv.push(text);
                    None
                }
                Err(complexity) => {
                    if quoted && let Complexity::TooComplex { reason, .. } = complexity.clone() {
                        return Some(Complexity::TooComplex {
                            reason,
                            differential: true,
                            node_type: None,
                        });
                    }
                    Some(complexity)
                }
            }
        }
    }
}

fn zsh_process_sub(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut single = false;
    let mut double = false;
    let mut alt = false;
    let mut depth = 0;
    let mut previous: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if !single && c == '\\' {
            index += 2;
            continue;
        }
        if !double && c == '\'' {
            single = !single;
            index += 1;
            continue;
        }
        if !single && c == '"' {
            double = !double;
            index += 1;
            continue;
        }
        if !single && !double {
            if c == '='
                && chars.get(index + 1) == Some(&'(')
                && (alt || previous.is_none() || previous == Some('|'))
            {
                return true;
            }
            if c == '(' {
                depth += 1;
            } else if c == ')' {
                depth = (depth - 1).max(0);
            } else if depth == 0 && (c == '|' || c == '&') && previous == Some(c) {
                alt = true;
            }
            previous = Some(c);
        }
        index += 1;
    }
    false
}

fn has_unquoted_amp(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' {
            index += 2;
            continue;
        }
        if chars[index] == '&' {
            return true;
        }
        index += 1;
    }
    false
}

fn has_glued_or(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' {
            index += 2;
            continue;
        }
        if chars[index] == '|' && chars.get(index + 1) == Some(&'|') {
            return true;
        }
        index += 1;
    }
    false
}

fn unbalanced_parens(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut depth = 0_i64;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '\\' {
            index += 2;
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            index += 1;
            while index < chars.len() && chars[index] != quote {
                if quote == '"' && chars[index] == '\\' {
                    index += 1;
                }
                index += 1;
            }
            index += 1;
            continue;
        }
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth < 0 {
                return true;
            }
        }
        index += 1;
    }
    depth != 0
}

fn has_cond_closer(text: &str) -> bool {
    let replaced = COND_CLOSER.replace_all(text, "\0");
    let bytes = replaced.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == b']' && bytes[index + 1] == b']' {
            let before = if index > 0 { bytes[index - 1] } else { 0 };
            let after = if index + 2 < bytes.len() { bytes[index + 2] } else { 0 };
            let word = |unit: u8| unit.is_ascii_alphanumeric() || unit == b'_';
            if !(word(before) && word(after)) {
                return true;
            }
        }
        index += 1;
    }
    false
}

static IE_SET: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    ["unary_expression", "binary_expression", "negated_expression", "parenthesized_expression"]
        .into_iter()
        .collect()
});
static REGEX_EXPANSION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r#"\$[\(\{\[\w#?!*@$'"+~^=\-]|`|[<>]\("#));
static COND_CLOSER: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"\[(?::[a-zA-Z]+:|=[A-Za-z0-9-]*=|\.[A-Za-z0-9-]*\.|[!^]?)\]\]")
});

fn for_statement(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &mut EnvMap,
    bare: &mut Vec<String>,
) -> Option<Complexity> {
    if no_unwind() {
        return Some(node_too_complex(e));
    }
    let mut variable = None;
    let mut body = None;
    let before = commands.len();
    let mut saw_arith = false;
    for child in &e.children {
        match child.kind.as_str() {
            "variable_name" => variable = Some(child.text.clone()),
            "do_group" => body = Some(child),
            "select" => {
                return Some(Complexity::TooComplex {
                    reason: "select statement reads stdin into $REPLY; cannot statically model"
                        .to_owned(),
                    differential: false,
                    node_type: Some("for_statement".to_owned()),
                });
            }
            "for" | "in" | ";" => {}
            "command_substitution" => {
                if let Some(result) = substitution_block(child, commands, env, bare) {
                    return Some(result);
                }
            }
            _ => {
                if let Err(complexity) = word_value(child, commands, env, bare).text() {
                    return Some(complexity);
                }
                if has_arith(child) {
                    saw_arith = true;
                }
            }
        }
    }
    let (Some(variable), Some(body)) = (variable, body) else {
        return Some(node_too_complex(e));
    };
    if matches!(
        variable.as_str(),
        "PS4" | "IFS" | "SHELLOPTS" | "BASHOPTS" | "BASH_VERSINFO" | "BASH_ARGV0"
    ) || sensitive_name(&variable)
        || FET_SET.contains(variable.as_str())
        || J_SET.contains(variable.as_str())
        || QXT_SET.contains(variable.as_str())
    {
        return Some(Complexity::TooComplex {
            reason: format!("{variable} as loop variable bypasses assignment validation"),
            differential: false,
            node_type: Some("for_statement".to_owned()),
        });
    }
    if let Some(value) = env.get(&variable)
        && !is_dynamic(value)
    {
        return Some(Complexity::TooComplex {
            reason: format!(
                "for-loop variable '{variable}' would overwrite tracked literal \"{}\"; post-loop value cannot be statically determined",
                &value[..value.len().min(40)]
            ),
            differential: false,
            node_type: Some("for_statement".to_owned()),
        });
    }
    env.remove(&variable);
    bare.push(variable.clone());
    let mut inner = env.clone();
    for child in &body.children {
        if matches!(child.kind.as_str(), "do" | "done" | ";") {
            continue;
        }
        if let Some(result) = command_walk(child, commands, &mut inner, bare) {
            return Some(result);
        }
    }
    env_merge(env, &inner);
    if saw_arith && commands.len() == before {
        push_true(commands, e);
    }
    None
}

fn unset_command(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &mut EnvMap,
    bare: &mut Vec<String>,
) -> Option<Complexity> {
    let mut argv = Vec::new();
    let mut variable_mode = false;
    let mut function_mode = false;
    let mut unsetenv = false;
    for child in &e.children {
        match child.kind.as_str() {
            "unset" => {
                argv.push(child.text.clone());
                unsetenv = child.text == "unsetenv";
            }
            "variable_name" => {
                let plain = PLAIN_NAME.is_match(&child.text)
                    || function_mode && EXTENDED_NAME.is_match(&child.text);
                if !plain {
                    return Some(Complexity::differential(format!(
                        "{} operand '{}' is not a plain variable name \u{2014} the shell may expand or evaluate it",
                        argv.first().cloned().unwrap_or_else(|| "unset".to_owned()),
                        child.text
                    )));
                }
                argv.push(child.text.clone());
                variable_mode = true;
                if function_mode || unsetenv {
                    if let Some(value) = env.get(&child.text)
                        && is_dynamic(value)
                    {
                        return Some(Complexity::TooComplex {
                            reason: format!(
                                "'{}' no longer has a statically known value at this unset \u{2014} cannot verify what the command leaves behind",
                                child.text
                            ),
                            differential: false,
                            node_type: Some("unset_command".to_owned()),
                        });
                    }
                    break;
                }
                if sensitive_name(&child.text) {
                    return Some(Complexity::TooComplex {
                        reason: format!(
                            "'unset' targets shell variable {} (exec-influencing / integer-attr / IFS / PS4)",
                            child.text
                        ),
                        differential: false,
                        node_type: Some("unset_command".to_owned()),
                    });
                }
                env.insert(child.text.clone(), String::new());
            }
            "word" => {
                let value = match word_value(child, commands, env, bare) {
                    Value::Text(value) => value,
                    Value::TooComplex(complexity) => return Some(complexity),
                };
                if value.starts_with('-') {
                    if variable_mode {
                        return Some(node_too_complex(child));
                    }
                    if value != "-f" && value != "-v" {
                        return Some(node_too_complex(child));
                    }
                    if value == "-f" {
                        function_mode = true;
                    }
                    argv.push(value);
                    continue;
                }
                if !PLAIN_NAME.is_match(&value) {
                    return Some(node_too_complex(child));
                }
                argv.push(value.clone());
                variable_mode = true;
                if function_mode || unsetenv {
                    if let Some(known) = env.get(&value)
                        && is_dynamic(known)
                    {
                        return Some(Complexity::TooComplex {
                            reason: format!(
                                "'{value}' no longer has a statically known value at this unset \u{2014} cannot verify what the command leaves behind"
                            ),
                            differential: false,
                            node_type: Some("unset_command".to_owned()),
                        });
                    }
                    break;
                }
                if sensitive_name(&value) {
                    return Some(Complexity::TooComplex {
                        reason: format!(
                            "'unset' targets shell variable {value} (exec-influencing / integer-attr / IFS / PS4)"
                        ),
                        differential: false,
                        node_type: Some("unset_command".to_owned()),
                    });
                }
                env.insert(value, String::new());
            }
            "ansi_c_string" | "raw_string" | "string" | "concatenation" => {
                if child.text.contains('[') || child.kind == "ansi_c_string" {
                    return Some(Complexity::differential(format!(
                        "{} operand {} carries a subscript \u{2014} bash and zsh evaluate $(cmd) inside it",
                        argv.first().cloned().unwrap_or_else(|| "unset".to_owned()),
                        child.text
                    )));
                }
                return Some(node_too_complex(child));
            }
            _ => return Some(node_too_complex(child)),
        }
    }
    commands.push(SimpleCommand {
        argv,
        env_vars: Vec::new(),
        redirects: Vec::new(),
        text: e.text.clone(),
        embedded_redirects: 0,
        has_unquoted_glob: has_glob(&e.text),
        argv_source_literal: None,
        carve_out_may_desync_quote_scan: None,
        argv_unquoted_glob: None,
    });
    None
}

fn redirect_target(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &EnvMap,
    bare: &mut Vec<String>,
) -> Result<Redirect, Complexity> {
    let start = counter_snapshot();
    if let Some(result) = redirect_node(e) {
        return Err(result);
    }
    let mut operator: Option<String> = None;
    let mut fd = None;
    let mut target: Option<String> = None;
    for (index, child) in e.children.iter().enumerate() {
        match child.kind.as_str() {
            "file_descriptor" => fd = child.text.parse().ok(),
            "variable_name" => {
                return Err(Complexity::too_complex(format!(
                    "Redirect uses {} fd-variable assignment \u{2014} modifies shell variable as side effect",
                    child.text
                )));
            }
            _ if EE_OPERATORS.contains_key(child.kind.as_str()) => {
                operator = Some(EE_OPERATORS[child.kind.as_str()].to_owned());
            }
            ">&-" | "<&-" => {
                if e.children.iter().enumerate().any(|(other_index, other)| {
                    other_index != index && other.kind != "file_descriptor"
                }) {
                    return Err(Complexity::too_complex(
                        "Close-fd redirect is followed by a word \u{2014} bash passes it to the command as a hidden argument",
                    ));
                }
                return Err(node_too_complex(child));
            }
            _ if target.is_some() => {
                return Err(Complexity::too_complex(
                    "Redirect has multiple targets \u{2014} post-redirect args swallowed",
                ));
            }
            _ if matches!(operator.as_deref(), Some(">&" | "<&"))
                && child.text.starts_with('-') =>
            {
                return Err(Complexity::too_complex(
                    "Redirect target after >& or <& starts with - \u{2014} bash treats the dash as close-fd and passes the rest to the command as a hidden argument",
                ));
            }
            "word" | "number" => {
                if !child.children.is_empty()
                    || BRACE_EXPR.is_match(&child.text)
                    || BRACE_ESCAPED.is_match(&child.text)
                    || BRACE_OPEN_ESCAPED.is_match(&child.text)
                    || BACKTICK_DOLLAR.is_match(&child.text)
                {
                    return Err(node_too_complex(child));
                }
                target = Some(unescape_redirect_word(&child.text));
            }
            "raw_string" => target = Some(unquote_text(&child.text)),
            "string" => {
                let value = match string_value(child, commands, env, bare) {
                    Value::Text(value) => value,
                    Value::TooComplex(complexity) => return Err(complexity),
                };
                target = Some(value);
            }
            "concatenation" => {
                let value = word_value(child, commands, env, bare).text()?;
                if BACKTICK_DOLLAR.is_match(&child.text) {
                    return Err(Complexity::TooComplex {
                        reason: "Redirect target concatenation contains $/` \u{2014} unanalyzable gap or substitution".to_owned(),
                        differential: false,
                        node_type: Some("concatenation".to_owned()),
                    });
                }
                target = Some(value);
            }
            _ => return Err(node_too_complex(child)),
        }
    }
    let Some(operator) = operator else {
        return Err(Complexity::too_complex("Unrecognized redirect shape"));
    };
    let Some(target) = target else {
        return Err(Complexity::too_complex("Unrecognized redirect shape"));
    };
    // A dynamic marker inside a concatenation is just as runtime-determined
    // as a marker that stands alone: `"$PWD/../x"` resolves to an absolute
    // path in the shell, so a literal reading of the marker's segment would
    // let a following `..` pop it and stay in-tree.
    if is_dynamic(&target) || target.contains(TRACKED_VAR) || target.contains(CMDSUB_OUTPUT) {
        return Err(Complexity::TooComplex {
            reason: "Redirect target contains $(cmd) output \u{2014} path is runtime-determined"
                .to_owned(),
            differential: false,
            node_type: Some(e.kind.clone()),
        });
    }
    if target.contains('\n') {
        return Err(Complexity::TooComplex {
            reason: "Redirect target contains newline \u{2014} potential path traversal".to_owned(),
            differential: false,
            node_type: Some(e.kind.clone()),
        });
    }
    if target.starts_with('!') {
        return Err(Complexity::TooComplex {
            reason: "Redirect target starts with ! \u{2014} zsh clobber or history expansion"
                .to_owned(),
            differential: false,
            node_type: Some(e.kind.clone()),
        });
    }
    if target.starts_with('=') {
        return Err(Complexity::TooComplex {
            reason: "Redirect target starts with = \u{2014} zsh expands to PATH binary".to_owned(),
            differential: false,
            node_type: Some(e.kind.clone()),
        });
    }
    if matches!(operator.as_str(), ">&" | "<&") && target.starts_with('-') {
        return Err(Complexity::differential(
            "Redirect target after >& or <& starts with - \u{2014} bash treats the dash as close-fd and passes the rest to the command as a hidden argument",
        ));
    }
    if operator == ">&" && !REDIRECT_TARGET_SAFE.is_match(&target) {
        return Err(Complexity::TooComplex {
            reason: "bash `>&` applies a second word-expansion pass to its target \u{2014} path cannot be statically validated"
                .to_owned(),
            differential: false,
            node_type: Some(e.kind.clone()),
        });
    }
    let end = counter_snapshot();
    Ok(Redirect {
        operator,
        fd,
        target,
        target_source_literal: end.r == start.r && end.m == start.m,
    })
}

/// `se`'s word unescape: `\\([\s\S])` drops an escaped newline and keeps
/// every other escaped character.
fn unescape_redirect_word(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\n') => {}
                Some(next) => out.push(next),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn heredoc_check(e: &Node) -> Result<(), Complexity> {
    let mut start = None;
    let mut body = None;
    let mut tabs = false;
    for child in &e.children {
        match child.kind.as_str() {
            "heredoc_start" => start = Some(child.text.clone()),
            "heredoc_body" => body = Some(child),
            "<<-" => tabs = true,
            "<<" | "heredoc_end" | "file_descriptor" => {}
            _ => return Err(node_too_complex(child)),
        }
    }
    let Some(body) = body else {
        return Err(Complexity::TooComplex {
            reason: "Heredoc body was not scanned by the parser".to_owned(),
            differential: false,
            node_type: Some("heredoc_redirect".to_owned()),
        });
    };
    let Some(start) = start else {
        return Ok(());
    };
    let quoted = (start.starts_with('\'') && start.ends_with('\''))
        || (start.starts_with('"') && start.ends_with('"'))
        || start.starts_with('\\');
    if !quoted {
        return Err(Complexity::TooComplex {
            reason: "Heredoc with unquoted delimiter undergoes shell expansion".to_owned(),
            differential: true,
            node_type: Some("heredoc_redirect".to_owned()),
        });
    }
    if (start.starts_with('\'') || start.starts_with('"')) && js_slice_inner(&start).contains('\\')
    {
        return Err(Complexity::TooComplex {
            reason: "Quoted heredoc delimiter contains backslash".to_owned(),
            differential: false,
            node_type: Some("heredoc_redirect".to_owned()),
        });
    }
    for child in &body.children {
        if child.kind != "heredoc_content" {
            return Err(node_too_complex(child));
        }
    }
    let delimiter = if let Some(rest) = start.strip_prefix('\\') {
        rest.to_owned()
    } else {
        js_slice_inner(&start)
    };
    if delimiter.is_empty() {
        return Ok(());
    }
    if tabs && delimiter.starts_with('\t') {
        return Err(Complexity::TooComplex {
            reason: "Heredoc uses <<- with a tab-prefixed delimiter".to_owned(),
            differential: false,
            node_type: Some("heredoc_redirect".to_owned()),
        });
    }
    for line in body.text.split('\n') {
        let line = if tabs { line.trim_start_matches('\t') } else { line };
        if !line.starts_with(delimiter.as_str()) {
            continue;
        }
        let rest = &line[delimiter.len()..];
        if rest.contains([')', '`', '}', ']']) {
            return Err(Complexity::TooComplex {
                reason: "Heredoc body line starts with the delimiter and contains a shell metacharacter bash may treat as a terminator"
                    .to_owned(),
                differential: false,
                node_type: Some("heredoc_redirect".to_owned()),
            });
        }
    }
    Ok(())
}

/// `_t`: a here-string operand's check.
fn herestring_check(
    e: &Node,
    commands: &mut Vec<SimpleCommand>,
    env: &EnvMap,
    bare: &mut Vec<String>,
) -> Result<(), Complexity> {
    for child in &e.children {
        if child.kind == "<<<" {
            continue;
        }
        let value = word_value(child, commands, env, bare).text()?;
        if NEWLINE_COMMENT.is_match(&value) {
            return Err(node_too_complex(child));
        }
    }
    Ok(())
}

/// The reference `jue` predicate: assignment-sensitive names (`UAt`, matched
/// case-insensitively plus the `ld_`, `dyld_` and `bash_func_` prefixes),
/// `IFS`, `PS4`, `PROMPT4` and the special-variables `FET` set. `REPLY` is
/// not part of it; `QXT_SET` stays only for the for-loop variable check.
fn sensitive_name(name: &str) -> bool {
    assignment_sensitive_name(name)
        || matches!(name, "IFS" | "PS4" | "PROMPT4")
        || FET_SET.contains(name)
}

/// `UAt`: the assignment-time sensitive names, matched case-insensitively.
/// The reference allows a plain literal assignment to the other shell
/// variables (PWD, OLDPWD, TMOUT, USER, ...); only these names alter command
/// lookup or execution, plus the `ld_`, `dyld_` and `bash_func_` prefixes.
fn assignment_sensitive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ASSIGNMENT_SENSITIVE_NAMES.contains(lower.as_str())
        || lower.starts_with("ld_")
        || lower.starts_with("dyld_")
        || lower.starts_with("bash_func_")
}

/// A single plain assignment command with no command word after it, as the
/// reference's analyzer treats it (`PWD=/tmp`, `FOO=bar`): the permission gate
/// allows it when the assignment itself is valid and not sensitive.
pub fn is_standalone_assignment(command: &str) -> bool {
    matches!(
        classify(command).0,
        Complexity::Simple {
            ref commands,
            ref bare_assignment_names,
        } if commands.is_empty() && !bare_assignment_names.is_empty()
    )
}

fn integer_attr(name: &str, value: &str) -> bool {
    if !INTEGER_ATTR.contains(name) {
        return false;
    }
    value.contains('[')
        || value.contains('`')
        || value.contains("$(")
        || is_dynamic(value)
        || !INTEGER_LITERAL.is_match(value)
}

fn is_dynamic(value: &str) -> bool {
    value == TRACKED_VAR || value == CMDSUB_OUTPUT
}

fn has_expansion(e: &Node) -> bool {
    e.children.iter().any(|child| {
        matches!(child.kind.as_str(), "simple_expansion" | "expansion") || has_expansion(child)
    })
}

fn has_arith(e: &Node) -> bool {
    e.kind == "arithmetic_expansion" || e.children.iter().any(has_arith)
}

fn references_env(e: &Node, names: &std::collections::HashSet<String>) -> Option<String> {
    for child in &e.children {
        if child.kind == "variable_name" && names.contains(&child.text) {
            return Some(child.text.clone());
        }
        if child.kind == "word"
            && let Some(name) = literal_assignment_name(&child.text)
            && names.contains(&name)
        {
            return Some(name);
        }
        if let Some(reference) = references_env(child, names) {
            return Some(reference);
        }
    }
    None
}

fn literal_assignment_name(text: &str) -> Option<String> {
    let name = before_equals(text);
    if name.len() < text.len() && !name.is_empty() { Some(name.to_owned()) } else { None }
}

fn list_tail(e: &Node) -> Option<&Node> {
    let mut tail = None;
    for child in &e.children {
        if matches!(child.kind.as_str(), "!" | "comment")
            || D_SEPARATORS.contains(child.kind.as_str())
        {
            continue;
        }
        tail = Some(child);
    }
    let tail = tail?;
    if matches!(tail.kind.as_str(), "list" | "negated_command") {
        return list_tail(tail);
    }
    if !EE_KINDS.contains(tail.kind.as_str())
        && !matches!(tail.kind.as_str(), "test_command" | "redirected_statement")
    {
        return Some(tail);
    }
    None
}

fn no_unwind() -> bool {
    false
}

/// `Xe`: a flag word's value with its outer quotes removed.
#[allow(dead_code, reason = "reference Xe helper kept with the transcribed module")]
fn flag_word(text: &str) -> String {
    flag_value(text).to_owned()
}

/// `de`/`lt`: the declaration flags that change assignment semantics.
static DE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[-+].*[nialuAEFLRZ]"));
static LT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[-+].*[aAiluEFLRZ]"));
static OT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[nialuAEFLRZ]"));
static CT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[aAiluEFLRZ]"));
static AT: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^(?:builtin|command|exec|time|coproc|noglob|nocorrect|-)$"));
static XE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r"^(?:declare|typeset|local|export|readonly|unset|integer|float|private)$")
});
static GE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r#"["'`$]"#));
static WT: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"^(?:[0-9]+|0[xX][0-9a-fA-F]+|[0-9]+#[0-9a-zA-Z]+|[-+*/%^&|~!<>=?:(),]+|<<|>>|\*\*|&&|\|\||[<>=!]=|\$\(\(|\)\))$",
    )
});

static D_SEPARATORS: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["&&", "||", "|", ";", "&", "|&", " "].into_iter().collect());
static EE_KINDS: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    ["command", "pipeline", "list", "negated_command", "declaration_command", "unset_command"]
        .into_iter()
        .collect()
});
static EE_OPERATORS: LazyLock<std::collections::HashMap<&'static str, &'static str>> =
    LazyLock::new(|| {
        [
            (">", ">"),
            (">>", ">>"),
            ("<", "<"),
            (">&", ">&"),
            ("<&", "<&"),
            (">|", ">|"),
            ("&>", "&>"),
            ("&>>", "&>>"),
            ("<<<", "<<<"),
        ]
        .into_iter()
        .collect()
    });
static FET_SET: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "RANDOM",
        "SECONDS",
        "LINENO",
        "OPTIND",
        "MAILCHECK",
        "HISTCMD",
        "SRANDOM",
        "EPOCHSECONDS",
        "EPOCHREALTIME",
        "BASH_MONOSECONDS",
        "BASH_TRAPSIG",
        "COLUMNS",
        "LINES",
        "SHLVL",
        "ERRNO",
        "TMOUT",
        "HISTSIZE",
        "SAVEHIST",
        "TRY_BLOCK_ERROR",
        "TRY_BLOCK_INTERRUPT",
        "KEYTIMEOUT",
        "LISTMAX",
        "LOGCHECK",
        "PERIOD",
        "FUNCNEST",
        "UID",
        "EUID",
        "GID",
        "EGID",
        "REPORTTIME",
        "REPORTMEMORY",
        "DIRSTACKSIZE",
        "BAUD",
        "ZLE_RPROMPT_INDENT",
        "MBEGIN",
        "MEND",
        "PPID",
        "ARGC",
        "ZSH_SUBSHELL",
        "TTYIDLE",
        "status",
    ]
    .into_iter()
    .collect()
});
/// `Re`: node kinds the walk reports by name rather than as generic syntax.
static RE_SET: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "command_substitution",
        "process_substitution",
        "expansion",
        "simple_expansion",
        "brace_expression",
        "subshell",
        "compound_statement",
        "for_statement",
        "while_statement",
        "until_statement",
        "if_statement",
        "case_statement",
        "function_definition",
        "test_command",
        "ansi_c_string",
        "translated_string",
        "herestring_redirect",
        "heredoc_redirect",
    ]
    .into_iter()
    .collect()
});
static J_SET: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "HOME",
        "PWD",
        "OLDPWD",
        "USER",
        "LOGNAME",
        "SHELL",
        "PATH",
        "HOSTNAME",
        "UID",
        "EUID",
        "PPID",
        "RANDOM",
        "SECONDS",
        "LINENO",
        "TMPDIR",
        "BASH_VERSION",
        "BASHPID",
        "SHLVL",
        "HISTFILE",
        "IFS",
    ]
    .into_iter()
    .collect()
});
static QXT_SET: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "_",
        "RANDOM",
        "SECONDS",
        "LINENO",
        "BASH_COMMAND",
        "FUNCNAME",
        "EPOCHSECONDS",
        "EPOCHREALTIME",
        "SRANDOM",
        "BASHPID",
        "BASH_MONOSECONDS",
        "BASH_TRAPSIG",
        "HISTCMD",
        "ERRNO",
        "REPLY",
        "reply",
        "PIPESTATUS",
        "pipestatus",
        "BASH_SOURCE",
        "DIRSTACK",
        "GROUPS",
        "BASH_ARGV",
        "BASH_ARGC",
        "BASH_SUBSHELL",
        "BASH_LINENO",
        "BASH_REMATCH",
        "MATCH",
        "match",
        "MBEGIN",
        "MEND",
        "mbegin",
        "mend",
        "OPTARG",
        "OPTIND",
        "argv",
        "FIGNORE",
        "fignore",
        "PSVAR",
        "psvar",
        "WATCH",
        "watch",
        "HISTCHARS",
        "histchars",
        "PS1",
        "PROMPT",
        "prompt",
        "PS2",
        "PROMPT2",
        "PS3",
        "PROMPT3",
        "PS4",
        "PROMPT4",
        "RPS1",
        "RPROMPT",
        "RPS2",
        "RPROMPT2",
    ]
    .into_iter()
    .collect()
});
static ASSIGNMENT_SENSITIVE_NAMES: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| {
        [
            "path",
            "home",
            "tmpprefix",
            "bash_env",
            "env",
            "cdpath",
            "globignore",
            "shell",
            "fpath",
            "bash_loadables_path",
            "module_path",
            "manpath",
            "mailpath",
            "readnullcmd",
            "nullcmd",
            "histfile",
            "zdotdir",
            "functions",
            "commands",
            "aliases",
            "galiases",
            "saliases",
            "bash_cmds",
            "bash_aliases",
            "execignore",
            "bash_source_path",
            "lang",
            "language",
            "lc_all",
            "lc_ctype",
            "lc_collate",
            "lc_messages",
            "lc_numeric",
            "lc_time",
            "histchars",
            "textdomain",
            "textdomaindir",
        ]
        .into_iter()
        .collect()
    });
static SPECIAL_NAMES: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "RANDOM",
        "SECONDS",
        "LINENO",
        "BASHPID",
        "EPOCHSECONDS",
        "EPOCHREALTIME",
        "SRANDOM",
        "BASH_MONOSECONDS",
        "BASH_TRAPSIG",
        "HISTCMD",
        "ERRNO",
        "REPLY",
        "PIPESTATUS",
        "BASH_SOURCE",
        "FUNCNAME",
        "BASH_COMMAND",
    ]
    .into_iter()
    .collect()
});
static TT_SET: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["?", "$", "!", "#", "0", "-"].into_iter().collect());
static INTEGER_ATTR: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "RANDOM",
        "SECONDS",
        "LINENO",
        "OPTIND",
        "MAILCHECK",
        "HISTCMD",
        "SRANDOM",
        "EPOCHSECONDS",
        "EPOCHREALTIME",
        "BASH_MONOSECONDS",
        "BASH_TRAPSIG",
        "COLUMNS",
        "LINES",
        "SHLVL",
        "ERRNO",
        "TMOUT",
        "HISTSIZE",
        "SAVEHIST",
    ]
    .into_iter()
    .collect()
});

#[cfg(test)]
mod tests {
    use super::*;

    const INCIDENT_TRIGGER: &str = r#"ssh hub-ext 'grep -n "^## Subliminal\|^## Soulmask\|^## Scrap Mechanic\|^## Sandwich Simulator\|^## Pro Cycling Manager 26\|^## Last Epoch" /var/hub/data/steward/game_queue.md; echo ---; ssh hub-ext 'grep -in "subliminal\|soulmask\|sandwich simulator\|pro cycling manager\|last epoch" /var/hub/data/steward/game_queue.md | cut -c1-220 | head -30'"#;

    #[test]
    fn classify_with_treats_an_unavailable_worker_as_a_parse_abort() {
        let dead = ParserWorker::new(|| None);
        assert!(try_classify_with(&dead, "echo hi").is_err());
        let (classification, tree) = classify_with(&dead, "echo hi");
        assert!(tree.is_none());
        assert_eq!(classification, parse_aborted());
    }

    fn simple_commands(command: &str) -> Vec<Vec<String>> {
        let (classification, tree) = classify(command);
        assert!(tree.is_some(), "the parse tree for {command:?}");
        match classification {
            Complexity::Simple { commands, .. } => {
                commands.into_iter().map(|command| command.argv).collect()
            }
            Complexity::TooComplex { reason, .. } => {
                panic!("{command:?} was too complex: {reason}")
            }
        }
    }

    #[test]
    fn plain_literal_assignments_to_special_variables_are_allowed() {
        for command in [
            "PWD=/tmp",
            "OLDPWD=/tmp",
            "TMOUT=10",
            "POSIXLY_CORRECT=1",
            "BASH_COMPAT=5.0",
            "GLOBSORT=x",
            "LOCPATH=/tmp",
            "PATH_LOCALE=/tmp",
            "NLSPATH=/tmp",
            "TMP=/tmp",
            "TEMP=/tmp",
            "TMPDIR=/tmp",
            "HOSTNAME=x",
            "USER=x",
            "SHELLOPTS=xtrace",
            "BASHOPTS=x",
            "PS4=x",
            "GCONV_PATH=/tmp",
        ] {
            let (classification, tree) = classify(command);
            assert!(tree.is_some(), "{command}");
            assert!(
                matches!(classification, Complexity::Simple { .. }),
                "{command}: {classification:?}"
            );
        }
        for command in [
            "PATH=/tmp",
            "path=/tmp",
            "HOME=/tmp",
            "BASH_ENV=/tmp/x",
            "LD_PRELOAD=x",
            "IFS=x",
            "SHELL=/bin/sh",
            "HISTFILE=/tmp/h",
            "LANG=C",
            "CDPATH=/tmp",
            "ENV=/tmp/e",
            "LD_LIBRARY_PATH=/tmp",
        ] {
            let (classification, _) = classify(command);
            assert!(
                matches!(classification, Complexity::TooComplex { .. }),
                "{command}: {classification:?}"
            );
        }
        // Compound, export and loop forms stay guarded even for an allowed
        // assignment name: the export form keeps its bare assignment name for
        // the permission gate, and the loop form is too complex.
        let (classification, _) = classify("export PWD=/tmp");
        match classification {
            Complexity::Simple { bare_assignment_names, .. } => {
                assert_eq!(bare_assignment_names, vec!["PWD".to_owned()]);
            }
            other @ Complexity::TooComplex { .. } => panic!("export PWD=/tmp: {other:?}"),
        }
        let (classification, _) = classify("for OLDPWD in /tmp; do true; done");
        assert!(
            matches!(classification, Complexity::TooComplex { .. }),
            "for OLDPWD in /tmp: {classification:?}"
        );
    }

    #[test]
    fn a_lone_unclosed_single_quote_word_does_not_panic() {
        assert_eq!(simple_commands("echo '"), vec![vec!["echo".to_owned(), String::new()]]);
        assert_eq!(simple_commands("echo ''"), vec![vec!["echo".to_owned(), String::new()]]);
        assert_eq!(simple_commands("echo 'abc"), vec![vec!["echo".to_owned(), "ab".to_owned()]]);
        assert_eq!(simple_commands("echo '😀'"), vec![vec!["echo".to_owned(), "😀".to_owned()]]);
    }

    #[test]
    fn an_unclosed_multibyte_raw_string_does_not_panic() {
        assert_eq!(
            simple_commands("echo '😀"),
            vec![vec!["echo".to_owned(), "\u{FFFD}".to_owned()]]
        );
    }

    #[test]
    fn the_incident_trigger_classifies_without_panicking() {
        let commands = simple_commands(INCIDENT_TRIGGER);
        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0][0], "ssh");
        assert_eq!(commands[1], vec!["cut".to_owned(), "-c1-220".to_owned()]);
        assert_eq!(commands[2], vec!["head".to_owned(), "-30".to_owned()]);
    }

    #[test]
    fn quoted_alternation_and_chaining_parse_as_simple_commands() {
        assert_eq!(
            simple_commands("echo 'x\\|y'"),
            vec![vec!["echo".to_owned(), "x\\|y".to_owned()]]
        );
        let commands = simple_commands("echo ---; echo 'done'");
        assert_eq!(
            commands,
            vec![
                vec!["echo".to_owned(), "---".to_owned()],
                vec!["echo".to_owned(), "done".to_owned()],
            ]
        );
    }

    #[test]
    fn an_unclosed_quoted_heredoc_delimiter_does_not_panic() {
        for command in ["cat <<'", "cat <<\"", "cat <<-'"] {
            let (_, tree) = classify(command);
            assert!(tree.is_some(), "the parse tree for {command:?}");
        }
    }

    /// Every module-level pattern literal must compile: a bad literal would
    /// silently degrade the analyzer's matching to no match.
    #[test]
    fn every_pattern_literal_compiles() {
        for (name, valid) in [
            ("CONTROL", CONTROL.is_valid()),
            ("UNICODE_WS", UNICODE_WS.is_valid()),
            ("BACKSLASH_SPACE", BACKSLASH_SPACE.is_valid()),
            ("LINE_CONTINUATION", LINE_CONTINUATION.is_valid()),
            ("BACKSLASH_WS", BACKSLASH_WS.is_valid()),
            ("ZSH_DYNAMIC_DIR", ZSH_DYNAMIC_DIR.is_valid()),
            ("ZSH_EQUALS", ZSH_EQUALS.is_valid()),
            ("ZSH_RANGE", ZSH_RANGE.is_valid()),
            ("BRACE_QUOTE", BRACE_QUOTE.is_valid()),
            ("BRACE_EXPR", BRACE_EXPR.is_valid()),
            ("BRACE_ESCAPED", BRACE_ESCAPED.is_valid()),
            ("BRACE_OPEN_ESCAPED", BRACE_OPEN_ESCAPED.is_valid()),
            ("BACKTICK_DOLLAR", BACKTICK_DOLLAR.is_valid()),
            ("QUOTE", QUOTE.is_valid()),
            ("QUOTE_BACKTICK_SLASH", QUOTE_BACKTICK_SLASH.is_valid()),
            ("PROC_ENVIRON", PROC_ENVIRON.is_valid()),
            ("AWK_SYSTEM", AWK_SYSTEM.is_valid()),
            ("AWK_PIPE", AWK_PIPE.is_valid()),
            ("AWK_GETLINE", AWK_GETLINE.is_valid()),
            ("AWK_AT", AWK_AT.is_valid()),
            ("AWK_EXTENSION", AWK_EXTENSION.is_valid()),
            ("AWK_INET", AWK_INET.is_valid()),
            ("AWK_PROGRAM_FLAG", AWK_PROGRAM_FLAG.is_valid()),
            ("OPTION_LEAD", OPTION_LEAD.is_valid()),
            ("ZSH_MOD", ZSH_MOD.is_valid()),
            ("ZSH_MOD_SPECIAL", ZSH_MOD_SPECIAL.is_valid()),
            ("NAME_DOT", NAME_DOT.is_valid()),
            ("REGEX_EXPANSION", REGEX_EXPANSION.is_valid()),
            ("COND_CLOSER", COND_CLOSER.is_valid()),
            ("DE", DE.is_valid()),
            ("LT", LT.is_valid()),
            ("OT", OT.is_valid()),
            ("CT", CT.is_valid()),
            ("AT", AT.is_valid()),
            ("XE", XE.is_valid()),
            ("GE", GE.is_valid()),
            ("WT", WT.is_valid()),
            ("WORD_ESCAPE", WORD_ESCAPE.is_valid()),
            ("COMMAND_HEAD_DOLLAR_QUOTE", COMMAND_HEAD_DOLLAR_QUOTE.is_valid()),
            ("PLAIN_NAME", PLAIN_NAME.is_valid()),
            ("EXTENDED_NAME", EXTENDED_NAME.is_valid()),
            ("BACKSLASH_NAME_START", BACKSLASH_NAME_START.is_valid()),
            ("SUSPICIOUS_PAREN", SUSPICIOUS_PAREN.is_valid()),
            ("DECLARATION_EXTENDED_NAME", DECLARATION_EXTENDED_NAME.is_valid()),
            ("DECLARATION_PLAIN_NAME", DECLARATION_PLAIN_NAME.is_valid()),
            ("INERT_GAP", INERT_GAP.is_valid()),
            ("ARRAY_NAME_BRACKET", ARRAY_NAME_BRACKET.is_valid()),
            ("MINUS_F_FLAG", MINUS_F_FLAG.is_valid()),
            ("PLUS_MINUS_F_FLAG", PLUS_MINUS_F_FLAG.is_valid()),
            ("DOLLAR_VARIABLE_START", DOLLAR_VARIABLE_START.is_valid()),
            ("ASSIGNMENT_WORD", ASSIGNMENT_WORD.is_valid()),
            ("ASSIGNMENT_NAME", ASSIGNMENT_NAME.is_valid()),
            ("BRACED_VARIABLE", BRACED_VARIABLE.is_valid()),
            ("PLAIN_VALUE_TEXT", PLAIN_VALUE_TEXT.is_valid()),
            ("ASSIGNMENT_PREFIX", ASSIGNMENT_PREFIX.is_valid()),
            ("QUOTE_OR_BACKSLASH", QUOTE_OR_BACKSLASH.is_valid()),
            ("COMMAND_FLAG_PRINT", COMMAND_FLAG_PRINT.is_valid()),
            ("EXEC_FLAG_A", EXEC_FLAG_A.is_valid()),
            ("ESCAPE_OR_QUOTE", ESCAPE_OR_QUOTE.is_valid()),
            ("FLAG_M", FLAG_M.is_valid()),
            ("FLAG_F", FLAG_F.is_valid()),
            ("FLAG_UPPER_U", FLAG_UPPER_U.is_valid()),
            ("FLAG_ATTRIBUTE_A", FLAG_ATTRIBUTE_A.is_valid()),
            ("FLAG_INTEGER_LOWER", FLAG_INTEGER_LOWER.is_valid()),
            ("FLAG_TRACE", FLAG_TRACE.is_valid()),
            ("OPERAND_SUBSCRIPT_OR_MOD", OPERAND_SUBSCRIPT_OR_MOD.is_valid()),
            ("CONDITIONAL_TAIL", CONDITIONAL_TAIL.is_valid()),
            ("REDIRECT_TARGET_SAFE", REDIRECT_TARGET_SAFE.is_valid()),
            ("NEWLINE_COMMENT", NEWLINE_COMMENT.is_valid()),
            ("INTEGER_LITERAL", INTEGER_LITERAL.is_valid()),
        ] {
            assert!(valid, "pattern {name} compiles");
        }
    }

    #[test]
    fn read_without_positional_operands_passes_through() {
        for (command, argv) in [
            ("read", vec!["read"]),
            ("read -t foo", vec!["read", "-t", "foo"]),
            ("read -p 'a[0]'", vec!["read", "-p", "a[0]"]),
            ("read -pa[0]", vec!["read", "-pa[0]"]),
            ("read -t foo x", vec!["read", "-t", "foo", "x"]),
            ("read -p 'a[0]' x", vec!["read", "-p", "a[0]", "x"]),
            ("read -pa[0] x", vec!["read", "-pa[0]", "x"]),
        ] {
            let (classification, tree) = classify(command);
            assert!(tree.is_some(), "the parse tree for {command:?}");
            assert!(
                matches!(classification, Complexity::Simple { .. }),
                "{command}: {classification:?}"
            );
            let want = vec![argv.into_iter().map(str::to_owned).collect::<Vec<_>>()];
            assert_eq!(simple_commands(command), want, "{command} keeps its argv");
        }
        assert_eq!(
            simple_commands("read x"),
            vec![vec!["read".to_owned(), "x".to_owned()]],
            "read x keeps its argv"
        );
    }

    #[test]
    fn sensitive_name_matches_the_reference_jue_predicate() {
        for name in [
            "IFS",
            "PS4",
            "PROMPT4",
            "UID",
            "EUID",
            "GID",
            "EGID",
            "REPORTTIME",
            "REPORTMEMORY",
            "DIRSTACKSIZE",
            "BAUD",
            "ZLE_RPROMPT_INDENT",
            "MBEGIN",
            "MEND",
            "PPID",
            "ARGC",
            "ZSH_SUBSHELL",
            "TTYIDLE",
            "status",
            "RANDOM",
            "HOME",
            "LD_PRELOAD",
            "bash_env",
            "ld_preload",
            "dyld_insert_libraries",
            "bash_func_x",
        ] {
            assert!(sensitive_name(name), "{name} must be sensitive");
        }
        for name in ["REPLY", "reply", "FOO", "PWD", "PIPESTATUS"] {
            assert!(!sensitive_name(name), "{name} must not be sensitive");
        }
    }

    #[test]
    fn unset_follows_jue_and_for_loop_keeps_qxt_reply() {
        for (command, expected_reason) in [
            ("unset PS4", Some("'unset' targets shell variable PS4")),
            ("unset IFS", Some("'unset' targets shell variable IFS")),
            ("unset REPLY", None),
            (
                "for REPLY in a; do true; done",
                Some("REPLY as loop variable bypasses assignment validation"),
            ),
        ] {
            let (classification, tree) = classify(command);
            assert!(tree.is_some(), "the parse tree for {command:?}");
            match (classification, expected_reason) {
                (Complexity::Simple { .. }, None) => {}
                (Complexity::TooComplex { reason, .. }, Some(want)) => {
                    assert!(reason.contains(want), "{command}: {reason}");
                }
                (other, expected) => {
                    panic!("{command}: {other:?} (expected refusal {expected:?})")
                }
            }
        }
    }

    #[test]
    fn for_loop_refuses_every_reference_qxt_variable() {
        for name in [
            "_",
            "RANDOM",
            "SECONDS",
            "LINENO",
            "BASH_COMMAND",
            "FUNCNAME",
            "EPOCHSECONDS",
            "EPOCHREALTIME",
            "SRANDOM",
            "BASHPID",
            "BASH_MONOSECONDS",
            "BASH_TRAPSIG",
            "HISTCMD",
            "ERRNO",
            "REPLY",
            "reply",
            "PIPESTATUS",
            "pipestatus",
            "BASH_SOURCE",
            "DIRSTACK",
            "GROUPS",
            "BASH_ARGV",
            "BASH_ARGC",
            "BASH_SUBSHELL",
            "BASH_LINENO",
            "BASH_REMATCH",
            "MATCH",
            "match",
            "MBEGIN",
            "MEND",
            "mbegin",
            "mend",
            "OPTARG",
            "OPTIND",
            "argv",
            "FIGNORE",
            "fignore",
            "PSVAR",
            "psvar",
            "WATCH",
            "watch",
            "HISTCHARS",
            "histchars",
            "PS1",
            "PROMPT",
            "prompt",
            "PS2",
            "PROMPT2",
            "PS3",
            "PROMPT3",
            "PS4",
            "PROMPT4",
            "RPS1",
            "RPROMPT",
            "RPS2",
            "RPROMPT2",
        ] {
            let command = format!("for {name} in x; do true; done");
            let (classification, tree) = classify(&command);
            assert!(tree.is_some(), "the parse tree for {command:?}");
            match classification {
                Complexity::TooComplex { reason, .. } => assert!(
                    reason.contains(&format!(
                        "{name} as loop variable bypasses assignment validation"
                    )),
                    "{command}: {reason}"
                ),
                other @ Complexity::Simple { .. } => {
                    panic!("{command} was not refused: {other:?}")
                }
            }
        }
        for name in ["FOO", "BAR", "ITEMS", "my_var"] {
            let command = format!("for {name} in x; do true; done");
            let (classification, tree) = classify(&command);
            assert!(tree.is_some(), "the parse tree for {command:?}");
            assert!(
                matches!(classification, Complexity::Simple { .. }),
                "{command}: {classification:?}"
            );
        }
    }

    fn read_classification(command: &str) -> Complexity {
        let (classification, tree) = classify(command);
        assert!(tree.is_some(), "the parse tree for {command:?}");
        classification
    }

    #[test]
    fn read_arm_records_the_reference_written_variables() {
        for (command, bare) in [
            ("read -aarr", vec!["arr"]),
            ("read -A arr", vec!["arr"]),
            ("read -Aarr x", vec!["arr", "x"]),
            ("read -aarr x", vec!["arr", "x"]),
            ("read -a x", vec!["x"]),
            ("read x[0]", vec!["x"]),
            ("read -a", vec![]),
            ("read -- -x", vec![]),
            ("read 1abc", vec![]),
            ("read -a1abc", vec![]),
            ("read -t IFS", vec![]),
            ("read -mp IFS", vec![]),
            ("read -pa[0]", vec![]),
            ("read -paIFS", vec![]),
            ("read -pt foo", vec!["foo"]),
            ("read -x foo", vec!["foo"]),
            ("read -pa[0] x", vec!["x"]),
            ("read v1_2 x", vec!["v1_2", "x"]),
            ("read _x", vec!["_x"]),
            ("read x x", vec!["x", "x"]),
        ] {
            match read_classification(command) {
                Complexity::Simple { bare_assignment_names, .. } => {
                    let want: Vec<String> = bare.into_iter().map(str::to_owned).collect();
                    assert_eq!(bare_assignment_names, want, "bare_assignment_names for {command}");
                }
                other @ Complexity::TooComplex { .. } => {
                    panic!("{command} was refused: {other:?}")
                }
            }
        }
        for (command, name) in [
            ("read -aIFS", "IFS"),
            ("read -AIFS x", "IFS"),
            ("read -a IFS x", "IFS"),
            ("read -aIFS[0] x", "IFS"),
            ("read -- IFS", "IFS"),
            ("read -- -p IFS", "IFS"),
            ("read -p -- IFS", "IFS"),
            ("read -a -- IFS", "IFS"),
            ("read -xaIFS", "IFS"),
            ("read PATH[0]", "PATH"),
            ("read -pt IFS", "IFS"),
            ("read -pI IFS", "IFS"),
            ("read -x IFS", "IFS"),
            ("read LD_PRELOAD", "LD_PRELOAD"),
            ("read IFS[0]", "IFS"),
        ] {
            match read_classification(command) {
                Complexity::TooComplex { reason, .. } => assert!(
                    reason.contains(&format!("'read' writes shell variable {name}")),
                    "{command}: {reason}"
                ),
                other @ Complexity::Simple { .. } => {
                    panic!("{command} was not refused: {other:?}")
                }
            }
        }
        for (command, name) in [
            ("read -a; unset -f REPLY", "REPLY"),
            ("read x; unset -f x", "x"),
            ("read -aarr; unset -f arr", "arr"),
        ] {
            match read_classification(command) {
                Complexity::TooComplex { reason, .. } => assert!(
                    reason.contains(&format!(
                        "'{name}' no longer has a statically known value at this unset"
                    )),
                    "{command}: {reason}"
                ),
                other @ Complexity::Simple { .. } => {
                    panic!("{command} was not refused: {other:?}")
                }
            }
        }
        for command in [
            "read x; unset -f REPLY",
            "read -aarr; unset -f REPLY",
            "read -a1abc; unset -f REPLY",
            "read -- --; unset -f REPLY",
        ] {
            match read_classification(command) {
                Complexity::Simple { .. } => {}
                other @ Complexity::TooComplex { .. } => {
                    panic!("{command} was refused: {other:?}")
                }
            }
        }
        for letter in ('a'..='z').chain('A'..='Z') {
            let command = format!("read -{letter} IFS");
            let classification = read_classification(&command);
            if matches!(letter, 'p' | 'd' | 'n' | 'N' | 't' | 'u' | 'i') {
                match classification {
                    Complexity::Simple { bare_assignment_names, .. } => {
                        assert!(
                            bare_assignment_names.is_empty(),
                            "{command}: {bare_assignment_names:?}"
                        );
                    }
                    other @ Complexity::TooComplex { .. } => {
                        panic!("{command} was refused: {other:?}")
                    }
                }
            } else {
                match classification {
                    Complexity::TooComplex { reason, .. } => assert!(
                        reason.contains("'read' writes shell variable IFS"),
                        "{command}: {reason}"
                    ),
                    other @ Complexity::Simple { .. } => {
                        panic!("{command} was not refused: {other:?}")
                    }
                }
            }
        }
        for letter in ['p', 'd', 'n', 'N', 't', 'u', 'i'] {
            let command = format!("read -m{letter} IFS");
            match read_classification(&command) {
                Complexity::Simple { bare_assignment_names, .. } => {
                    assert!(
                        bare_assignment_names.is_empty(),
                        "{command}: {bare_assignment_names:?}"
                    );
                }
                other @ Complexity::TooComplex { .. } => {
                    panic!("{command} was refused: {other:?}")
                }
            }
        }
    }
}
