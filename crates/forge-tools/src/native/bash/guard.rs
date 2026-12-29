//! The Bash command guard's text and parse half (`chunk-dt8bvbsd.js`).
//!
//! The reference runs a static removal guard over a Bash command before the
//! permission gate: split the command, find `rm`/`rmdir` invocations, and
//! refuse a target that a variable expansion could turn into the filesystem
//! root. This module is the transcription of that half, from `WIt` (the
//! comment/quote mask) through `iMe`/`nMe` (the removal scan) and `sMe`/`gx`
//! (the ask it builds). `jOt` is the sync entry; the command-policy table
//! (`$k`/`eF`) it consults sits in the `permissions` module.

use std::sync::LazyLock;

use regex::Regex;

use super::ast;
use super::parser::{Node, PARSER_WORKER, Parser, ParserUnavailable, ParserWorker};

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

    fn find<'t>(&self, text: &'t str) -> Option<regex::Match<'t>> {
        self.0.as_ref()?.find(text)
    }

    fn find_iter<'r, 't>(&'r self, text: &'t str) -> impl Iterator<Item = regex::Match<'t>> + 'r
    where
        't: 'r,
    {
        self.0.iter().flat_map(move |pattern| pattern.find_iter(text))
    }

    fn split<'t>(&self, text: &'t str) -> Vec<&'t str> {
        match &self.0 {
            Some(pattern) => pattern.split(text).collect(),
            None => vec![text],
        }
    }

    fn replace<'h, R: regex::Replacer>(
        &self,
        haystack: &'h str,
        replacement: R,
    ) -> std::borrow::Cow<'h, str> {
        match &self.0 {
            Some(pattern) => pattern.replace(haystack, replacement),
            None => std::borrow::Cow::Borrowed(haystack),
        }
    }

    fn replace_all<'h, R: regex::Replacer>(
        &self,
        haystack: &'h str,
        replacement: R,
    ) -> std::borrow::Cow<'h, str> {
        match &self.0 {
            Some(pattern) => pattern.replace_all(haystack, replacement),
            None => std::borrow::Cow::Borrowed(haystack),
        }
    }
}

/// `yp`: the command text ceiling (UTF-16 units in the reference).
const YP: usize = 10_000;
/// `ain`: the substitution walk's text budget.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
const AIN: usize = 65_536;
/// `ZPe`: the invocation excerpt ceiling.
const ZPE: usize = 120;
/// `Obr`: the sub-scan recursion depth.
const OBR: usize = 2;

/// `vpe`: the command separators.
static VPE: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["&&", "||", "|", ";", "&", "|&", "\n"].into_iter().collect());
/// `SY`: the node kinds `Hl` unwraps.
static SY: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["program", "list", "pipeline"].into_iter().collect());
/// `V`: the node kinds `Are` treats as a command.
static V: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["command", "declaration_command"].into_iter().collect());
/// `Ze`: the declaration command words.
static ZE: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    ["export", "declare", "typeset", "readonly", "local", "unset", "unsetenv"].into_iter().collect()
});
/// `q`: the substitution kinds.
static Q: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["command_substitution", "process_substitution"].into_iter().collect());
/// `Ge`: the word-shaped kinds.
static GE: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["word", "string", "raw_string", "number"].into_iter().collect());
/// `_in`: the kinds that make a command unquotable.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
static IN_SET: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    ["command_substitution", "process_substitution", "arithmetic_expansion", "subshell"]
        .into_iter()
        .collect()
});
/// `hin`: the children a well-formed `>&`/`<&` redirect may hold.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
static HIN: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["file_descriptor", "number", ">&", "<&"].into_iter().collect());
/// `Lbr`: the keywords `jIt` skips before a command word.
static LBR: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    ["do", "then", "else", "elif", "if", "while", "until", "!", "{", "coproc"].into_iter().collect()
});
/// `$br`: the wrapper commands `jIt` unwraps.
static WRAPPERS: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "sudo", "doas", "exec", "command", "env", "nice", "nohup", "busybox", "time", "timeout",
        "stdbuf", "setsid", "ionice", "pkexec", "runuser", "eval", "xargs",
    ]
    .into_iter()
    .collect()
});
/// `vF`: the environment variables `im` drops from a wrapper prefix.
static VF: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "GOEXPERIMENT",
        "GOOS",
        "GOARCH",
        "CGO_ENABLED",
        "GO111MODULE",
        "RUST_BACKTRACE",
        "RUST_LOG",
        "NODE_ENV",
        "PYTHONUNBUFFERED",
        "PYTHONDONTWRITEBYTECODE",
        "PYTEST_DISABLE_PLUGIN_AUTOLOAD",
        "PYTEST_DEBUG",
        "ANTHROPIC_API_KEY",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "LC_TIME",
        "CHARSET",
        "TERM",
        "COLORTERM",
        "NO_COLOR",
        "FORCE_COLOR",
        "TZ",
        "LS_COLORS",
        "LSCOLORS",
        "GREP_COLOR",
        "GREP_COLORS",
        "GCC_COLORS",
        "TIME_STYLE",
        "BLOCK_SIZE",
        "BLOCKSIZE",
        "COLUMNS",
        "LINES",
        "CLICOLOR",
        "CLICOLOR_FORCE",
        "CI",
        "DEBIAN_FRONTEND",
        "GIT_TERMINAL_PROMPT",
    ]
    .into_iter()
    .collect()
});
/// `Wk`: a wrapper-prefix assignment is safe only when its name is in the
/// `vF` allowlist.
pub fn assignment_allowed(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| VF.contains(name))
}

/// `xbr`: the environment variables a guard cannot protect.
static XBR: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "HOME",
        "USERPROFILE",
        "HOMEPATH",
        "HOMEDRIVE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "SYSTEMDRIVE",
        "SYSTEMROOT",
        "WINDIR",
        "PROGRAMFILES",
        "PROGRAMW6432",
        "PROGRAMDATA",
        "ALLUSERSPROFILE",
        "PUBLIC",
        "HOMESHARE",
        "XDG_RUNTIME_DIR",
        "PWD",
        "OLDPWD",
        "TMPDIR",
        "TMP",
        "TEMP",
    ]
    .into_iter()
    .collect()
});

/// `bG`: the private-use code point the reference's escape encoder starts at.
const BG: u32 = 0xE001;
/// `ire`: the characters `Wbr`/`aMe` encode.
const IRE: &str = ";|&\n\r()` \t";
/// `sre`: the substitution placeholder character.
const SRE: char = '\u{E020}';
/// `nre`: the escaped-dollar placeholder character.
const NRE: char = '\u{E010}';

/// `bVe`: is the brace at `index` unquoted, or an escaped-dollar brace?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn brace_opens(text: &str, index: usize) -> bool {
    if text.as_bytes().get(index) != Some(&b'{') {
        return false;
    }
    let before = &text[..index];
    match before.chars().next_back() {
        Some('$') => matches!(before[..before.len() - 1].chars().next_back(), Some('$' | '\\')),
        None | Some(_) => true,
    }
}

/// `bVe`: does the word hold an unquoted or escaped-dollar brace?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn bve_match(text: &str) -> bool {
    text.contains("$'")
        || text.contains("$\"")
        || text.char_indices().any(|(index, c)| c == '{' && brace_opens(text, index))
}
/// `bVe`'s first match position.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn bve_position(text: &str) -> Option<usize> {
    text.char_indices()
        .find(|(index, c)| *c == '{' && brace_opens(text, *index))
        .map(|(index, _)| index)
}
/// `cin`: a command separator inside a candidate word.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
static CIN: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[;&|<>\n]"));
/// `uin`: a parenthesis inside a candidate word.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
static UIN: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[()]"));
/// `din`: a spaced dash or slash.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
static DIN: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"(?:^|[ \t])[-/]"));
/// `min`: an expansion the guard cannot follow.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
static MIN: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\$\(|`|<\(|>\(|\$\[|\$\{[ \t\n|]"));
/// `Abr`: a function definition before the removal.
static ABR: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"(?:^|[;&|(\n])[ \t]*(?:function[ \t]+[A-Za-z_][A-Za-z0-9_]*|[A-Za-z_][A-Za-z0-9_]*[ \t]*\([ \t]*\))",
    )
});
/// `Pbr`: a `set --` before the removal whose operand is not empty or a
/// variable.
fn pbr_match(text: &str) -> bool {
    let pattern = &SET_DASH_DASH;
    for found in pattern.find_iter(text) {
        let rest = &text[found.end()..];
        let mut chars = rest.chars();
        let first = chars.next();
        let second = chars.next();
        let two_quotes = matches!(first, Some('"' | '\''))
            && matches!(second, Some('"' | '\''))
            && chars.next().is_none_or(|c| c.is_whitespace() || matches!(c, ';' | '&' | '|'));
        let variable = match first {
            Some('$') => true,
            Some('"' | '\'') => second == Some('$'),
            _ => false,
        };
        if two_quotes || variable {
            continue;
        }
        if first.is_some_and(|c| !c.is_whitespace() && !matches!(c, ';' | '&' | '|')) {
            return true;
        }
    }
    false
}
/// `Hbr`: a find expression flag after which the target stops.
static HBR: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"^-(?:exec|execdir|ok|okdir|name|iname|path|ipath|regex|prune|type|maxdepth|mindepth|newer|mtime|mmin|size|print0?|delete|o|a|not|and|or)$",
    )
});
/// `Cbr`: a whole-token variable path with a slash.
static CBR: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r#"^["']*\$(?:\{[A-Za-z_][A-Za-z0-9_]*(?::?-(?:["']{2}|"?\$\{?[A-Za-z_][A-Za-z0-9_]*\}?"?)?)?\}|[A-Za-z_][A-Za-z0-9_]*)["']*\\?/(?:[*?\[\{]|\$|/|["']||$)"#,
    )
});
/// `Rbr`: the same for a positional/special parameter.
static RBR: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r#"^["']*\$(?:\{(?:[0-9]+|[@*!])(?::?-(?:["']{2}|"?\$\{?[A-Za-z_][A-Za-z0-9_]*\}?"?)?)?\}|[0-9@*!])["']*\\?/(?:[*?\[\{]|\$|/|["']||$)"#,
    )
});
/// `Ibr`: a shell `-c` script that is pasted text.
static IBR: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r#"(?:^|[\s;&|(])(?:[^\s=]*/)?(?:busybox\s+)?(?:bash|sh|zsh|dash|ksh|mksh|ash|hush|rbash)\s+(?:(?:--?|\+)[A-Za-z][A-Za-z0-9_-]*(?:\s+[A-Za-z0-9_][A-Za-z0-9_-]*)?\s+)*-[A-Za-z]*c[A-Za-z]*\s+(?:--\s+)?\$?(["'])"#,
    )
});
/// `jbr`: the encoded characters `aMe` decodes.
#[allow(dead_code, reason = "reference jbr kept beside the transcribed decoder")]
static JBR: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[-]"));
/// A `set --` before a removal in the guard's strict check.
static SET_DASH_DASH: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:^|[;&|(\n])[ \t]*set[ \t]+--[ \t]+"));
/// The start of a `${ ... }`-style expansion script.
static BRACE_EXPANSION_START: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^\$\{[ \t\n|]"));
/// A quote or backslash in a candidate word.
static QUOTE_OR_BACKSLASH: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r#"['"\\]"#));
/// A backslash before a space or tab.
static BACKSLASH_SPACE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\\[ \t]"));
/// Trailing close-parens without a backslash escape.
static TRAILING_CLOSE_PARENS: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"(^|[^\\])\)+$"));
/// Whitespace runs.
static WHITESPACE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\s+"));
/// A redirect operator and everything after it.
static REDIRECT_TAIL: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[<>].*$"));
/// A leading path prefix on a command word.
static LEADING_PATH_PREFIX: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[^\s=]*/"));
/// A leading `NAME=` assignment prefix.
static ASSIGNMENT_PREFIX: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^[A-Za-z_][A-Za-z0-9_]*\+?="));
/// A dollar sign or substitution marker at the start of a word.
static DOLLAR_OR_MARKER: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[$\u{E020}]"));
/// A word that starts like a redirect.
static REDIRECT_WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[\d&]*[<>]"));
/// A bare redirect operator word.
static REDIRECT_OPERATOR: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^(?:[0-9]+|&)?(?:>>?[|&]?|<<?<?|<>)$"));
/// A word starting with a digit.
static LEADING_DIGIT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^\d"));
/// A single-quoted word holding a variable expansion.
static SINGLE_QUOTED_DOLLAR: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^'[^']*\$"));
/// An escaped newline.
static ESCAPED_LINE_BREAK: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\\\r?\n"));
/// A simple `$(...)` command substitution.
static SIMPLE_COMMAND_SUBSTITUTION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\$\([^()]*\)"));
/// A command fragment separator.
static FRAGMENT_SEPARATOR: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[;|\n\r]|&&"));
/// Leading whitespace and substitution markers.
static LEADING_WHITESPACE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[\s\u{E020}]+"));
/// A `find` `-exec`/`-ok` flag and its following whitespace.
static FIND_EXEC_FLAG: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:^|\s)-(?:exec|ok)(?:dir)?\s+"));
/// A backslash escape inside a double-quoted body.
static DOUBLE_QUOTE_ESCAPE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r#"\\(["\\$`])"#));
/// An escaped space.
static ESCAPED_SPACE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\\ "));
/// A redirect target word after a separator.
static REDIRECT_TARGET: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:^|\s)[\d&]*(?:>>?[|&]?|<<?<?|<>|&>)(?:\S+|\s+\S+)"));
/// A trailing `find` expression terminator.
static TRAILING_FIND_TERMINATOR: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"\s*(?:\\;|\\|\+)\s*$"));
/// A whole single-quoted body.
static SINGLE_QUOTED_BODY: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^'([\s\S]*)'$"));
/// `rm` or `rmdir` as a word, case-insensitively.
static RM_WORD_INSENSITIVE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)\brm(?:dir)?\b"));
/// A private-use marker character.
static PRIVATE_USE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[\u{E000}-\u{F8FF}]"));
/// `rm` or `rmdir` as a word.
static RM_WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\brm(?:dir)?\b"));
/// A trailing closing brace.
static TRAILING_BRACE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r";?\s*\}$"));
/// A trailing closing brace or paren.
static TRAILING_CLOSE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r";?\s*[)}]$"));
/// A backtick command substitution.
static BACKTICK_SUBSTITUTION: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"`[^`]*`"));
/// The `__CMDSUB__` marker at the end of a word.
static CMDSUB_MARKER_TAIL: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r".__CMDSUB__/?\*?$"));
/// The character before a trailing `__CMDSUB__` marker.
static CMDSUB_MARKER_CAPTURE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(.)__CMDSUB__/?\*?$"));
/// A variable expansion in a removal target.
static VARIABLE_REWRITE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r#"\$(?:\{([A-Za-z_][A-Za-z0-9_]*|[0-9]+|[@*!])(?::?-(?:["']{2}|"?\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?"?)?)?\}|([A-Za-z_][A-Za-z0-9_]*|[0-9]+|[@*!]))"#,
    )
});
/// A positional or special parameter name.
static POSITIONAL_PARAMETER: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^(?:[0-9]+|[@*!])$"));
/// The basename of a path word.
static PATH_BASENAME: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^.*[\\/]"));
/// A `timeout` duration.
static TIMEOUT_DURATION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^\d+(?:\.\d+)?[smhd]?$"));
/// A signed integer.
static SIGNED_INTEGER: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-?\d+$"));
/// A negative integer.
static NEGATIVE_INTEGER: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-\d+$"));
/// The `command -p` flag.
static COMMAND_P_FLAG: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-p+$"));
/// A plain word value.
static TIMEOUT_WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[A-Za-z0-9_.+-]+$"));
/// A `timeout --kill-after=...`/`--signal=...` long option.
static TIMEOUT_LONG_VALUE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^--(?:kill-after|signal)=[A-Za-z0-9_.+-]+$"));
/// A `timeout -k...`/`-s...` short option.
static TIMEOUT_SHORT_VALUE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^-[ks][A-Za-z0-9_.+-]+$"));
/// A `stdbuf -i`/`-o`/`-e` flag.
static STDBUF_FLAG: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-[ioe]$"));
/// An attached `stdbuf` flag value.
static STDBUF_FLAG_ATTACHED: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-[ioe]."));
/// A `stdbuf --input=`/`--output=`/`--error=` option.
static STDBUF_LONG_FLAG: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^--(input|output|error)="));

/// The reference's string length is UTF-16 units.
fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `lre`: is the backslash at `index` an escape of the next character?
/// The callers walk a `Vec<char>`, so `index` is a character index into
/// `chars`, never a byte offset into the source string.
fn lre(chars: &[char], index: usize, quote: Option<char>) -> bool {
    if quote == Some('\'') {
        return false;
    }
    if quote.is_none() {
        return true;
    }
    matches!(chars.get(index + 1), Some('"' | '\\' | '$' | '`'))
}

/// `l_().parse`: parse a command on an explicit parser worker, `Ok(None)`
/// when the parser aborts, and `Err(ParserUnavailable)` when the worker
/// cannot run. The parser has no wall-clock limit: a load-induced deadline
/// abort dropped the removal guard (fail-open, measured 2026-11-16).
fn parse_with(worker: &ParserWorker, source: &str) -> Result<Option<Node>, ParserUnavailable> {
    Parser::try_parse_with(worker, source)
}

/// `WIt`: mask comments and quoted-text runs, optionally collapsing the
/// quoted runs to spaces.
fn mask_command(text: &str, blank_quoted: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut comment = false;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if comment {
            if c == '\n' {
                comment = false;
                out.push(c);
            } else {
                out.push(' ');
            }
            index += 1;
            continue;
        }
        if quote.is_none() {
            if c == '\\' {
                out.push(c);
                if let Some(next) = chars.get(index + 1) {
                    out.push(*next);
                }
                index += 2;
                continue;
            }
            if c == '#'
                && (index == 0
                    || matches!(
                        chars[index - 1],
                        ' ' | '\t' | '\n' | '\r' | ';' | '&' | '|' | '(' | ')'
                    ))
            {
                comment = true;
                out.push(' ');
                index += 1;
                continue;
            }
            if c == '"' || c == '\'' {
                quote = Some(c);
            }
            out.push(c);
            index += 1;
            continue;
        }
        // Inside a quote: a backslash that escapes the next character.
        let Some(q) = quote else {
            index += 1;
            continue;
        };
        let escaped = if q == '\'' {
            false
        } else {
            matches!(chars.get(index + 1), Some('"' | '\\' | '$' | '`'))
        };
        if c == '\\' && escaped {
            if blank_quoted {
                out.push(' ');
                out.push(' ');
            } else {
                out.push(c);
                if let Some(next) = chars.get(index + 1) {
                    out.push(*next);
                }
            }
            index += 2;
            continue;
        }
        if Some(c) == quote {
            quote = None;
            out.push(c);
            index += 1;
            continue;
        }
        out.push(if blank_quoted { ' ' } else { c });
        index += 1;
    }
    out
}

/// `sO`: does the tree contain a parse error?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn has_error(e: &Node) -> bool {
    e.kind == "ERROR" || e.children.iter().any(has_error)
}

/// `Hl`: split a command into its command texts on an explicit parser worker,
/// failing closed when the worker is unavailable.
fn split_guard_commands_checked(
    worker: &ParserWorker,
    source: &str,
) -> Result<Vec<String>, ParserUnavailable> {
    fn walk(node: &Node, out: &mut Vec<String>) {
        if VPE.contains(node.kind.as_str()) || node.kind == "comment" {
            return;
        }
        if node.kind == "redirected_statement" {
            for child in &node.children {
                if !child.kind.ends_with("_redirect") {
                    walk(child, out);
                }
            }
            return;
        }
        if SY.contains(node.kind.as_str()) {
            for child in &node.children {
                walk(child, out);
            }
            return;
        }
        out.push(node.text.clone());
    }
    if source.is_empty() {
        return Ok(Vec::new());
    }
    if js_len(source) > YP {
        return Ok(vec![source.to_owned()]);
    }
    let Some(tree) = parse_with(worker, source)? else {
        return Ok(vec![source.to_owned()]);
    };
    let mut out = Vec::new();
    let root = if tree.kind == "ERROR" {
        tree.children.first().filter(|child| child.kind == "program").unwrap_or(&tree)
    } else {
        &tree
    };
    walk(root, &mut out);
    Ok(out)
}

/// `Hl`: split a command into its command texts. This is the textual
/// fallback: it returns the unsplit source when the parser worker is
/// unavailable or the parse aborts, so callers that gate each part must use
/// [`try_split_guard_commands`].
pub fn split_guard_commands(source: &str) -> Vec<String> {
    split_guard_commands_with(&PARSER_WORKER, source)
}

/// [`split_guard_commands`] on an explicit parser worker.
pub(crate) fn split_guard_commands_with(worker: &ParserWorker, source: &str) -> Vec<String> {
    split_guard_commands_checked(worker, source).unwrap_or_else(|_| vec![source.to_owned()])
}

/// `Hl`: split a command into its command texts, returning
/// [`ParserUnavailable`] when the parser worker cannot run the job.
pub fn try_split_guard_commands(source: &str) -> Result<Vec<String>, ParserUnavailable> {
    try_split_guard_commands_with(&PARSER_WORKER, source)
}

/// [`try_split_guard_commands`] on an explicit parser worker.
pub(crate) fn try_split_guard_commands_with(
    worker: &ParserWorker,
    source: &str,
) -> Result<Vec<String>, ParserUnavailable> {
    split_guard_commands_checked(worker, source)
}

/// `TVe`: is the command one trailing command (no earlier statement)?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn single_trailing_command(source: &str) -> bool {
    if js_len(source) > YP {
        return true;
    }
    let Ok(Some(tree)) = Parser::try_parse(source) else {
        return true;
    };
    if tree.kind != "program" {
        return true;
    }
    let mut node: &Node = &tree;
    loop {
        if !(SY.contains(node.kind.as_str()) || node.kind == "redirected_statement") {
            break;
        }
        let Some(index) = node.children.iter().rposition(|child| {
            !VPE.contains(child.kind.as_str())
                && child.kind != "comment"
                && !child.kind.ends_with("_redirect")
        }) else {
            return true;
        };
        if node.kind == "list"
            && index > 0
            && node.children.get(index - 1).is_some_and(|child| child.kind == "&&")
        {
            return true;
        }
        node = &node.children[index];
    }
    false
}

/// `kY`: the substitution scripts a command carries.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn substitution_scripts(source: &str) -> Vec<String> {
    if source.is_empty() || js_len(source) > YP {
        return Vec::new();
    }
    let Ok(Some(tree)) = Parser::try_parse(source) else {
        return Vec::new();
    };
    expansion_scripts(&tree)
}

/// `Epe`: walk a tree for command-substitution bodies under the budgets.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn expansion_scripts(tree: &Node) -> Vec<String> {
    fn walk(
        node: &Node,
        out: &mut Vec<String>,
        text_budget: &mut isize,
        count_budget: &mut isize,
        stop: &mut bool,
    ) {
        if *stop {
            return;
        }
        if node.kind == "command" {
            out.push(node.text.clone());
            *text_budget -= js_len(&node.text).cast_signed();
        }
        let expansion = expansion_script(node);
        if let Some(script) = &expansion {
            *count_budget -= 1;
            *text_budget -= js_len(script).cast_signed();
        }
        if *text_budget < 0 || *count_budget < 0 {
            *stop = true;
            return;
        }
        if let Some(script) = expansion {
            if let Ok(Some(inner)) = Parser::try_parse(&script) {
                walk(&inner, out, text_budget, count_budget, stop);
            }
            return;
        }
        for child in &node.children {
            walk(child, out, text_budget, count_budget, stop);
        }
    }
    let mut out = Vec::new();
    let mut text_budget = AIN.cast_signed();
    let mut count_budget: isize = 16;
    let mut stop = false;
    walk(tree, &mut out, &mut text_budget, &mut count_budget, &mut stop);
    if stop { Vec::new() } else { out }
}

/// `xpe`: the script text inside a `${ ... }`-style expansion node.
fn expansion_script(e: &Node) -> Option<String> {
    if e.kind != "expansion" && e.kind != "ERROR" {
        return None;
    }
    let text = &e.text;
    if !BRACE_EXPANSION_START.is_match(text) {
        return None;
    }
    let end = if text.ends_with('}') { text.len() - 1 } else { text.len() };
    let inner = text[2..end].trim();
    let inner = inner.strip_prefix('|').unwrap_or(inner);
    let inner = inner.strip_suffix(';').unwrap_or(inner);
    Some(inner.trim().to_owned())
}

/// `PVe`: the simple commands a tree holds, or `None` when a shape defeats it.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn simple_command_texts(tree: &Node) -> Option<Vec<String>> {
    fn walk(node: &Node, out: &mut Vec<String>, ok: &mut bool) {
        if !*ok {
            return;
        }
        if VPE.contains(node.kind.as_str()) || node.kind == "comment" {
            return;
        }
        if node.kind == "redirected_statement" {
            for child in &node.children {
                if child.kind.ends_with("_redirect") {
                    if has_subshell(child) {
                        *ok = false;
                        return;
                    }
                    continue;
                }
                walk(child, out, ok);
            }
            return;
        }
        if SY.contains(node.kind.as_str()) {
            for child in &node.children {
                walk(child, out, ok);
            }
            return;
        }
        if node.kind == "negated_command" {
            for child in &node.children {
                if child.kind != "!" {
                    walk(child, out, ok);
                }
            }
            return;
        }
        if node.kind == "command" || node.kind == "variable_assignment" {
            if has_subshell(node) {
                *ok = false;
                return;
            }
            out.push(node.text.clone());
            return;
        }
        *ok = false;
    }
    let mut out = Vec::new();
    let mut ok = true;
    walk(tree, &mut out, &mut ok);
    if ok { Some(out) } else { None }
}

/// `_pe`: does a command or assignment hold a subshell child?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn has_subshell(e: &Node) -> bool {
    let commandish = e.kind == "command" || e.kind == "variable_assignment";
    for child in &e.children {
        if child.kind == "subshell" && commandish {
            return true;
        }
        if has_subshell(child) {
            return true;
        }
    }
    false
}

/// `OVe`: does any node carry a subsetting path?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn has_subset_kind(e: &Node) -> bool {
    if IN_SET.contains(e.kind.as_str()) {
        return true;
    }
    e.children.iter().any(has_subset_kind)
}

/// `yin`: is the redirect a well-formed fd operator?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn clean_redirect(e: &Node) -> bool {
    let kinds: Vec<&str> = e.children.iter().map(|child| child.kind.as_str()).collect();
    let shape = (kinds.len() == 2 && kinds[0] != "file_descriptor")
        || (kinds.len() == 3 && kinds[0] == "file_descriptor");
    if !shape {
        return false;
    }
    e.children.iter().all(|child| {
        if !HIN.contains(child.kind.as_str()) || !child.children.is_empty() {
            return false;
        }
        if child.kind == "number" || child.kind == "file_descriptor" {
            return child.text.chars().all(|c| c.is_ascii_digit());
        }
        true
    })
}

/// `CVe`: does any redirect hold an ill-formed fd operator?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn has_bad_redirect(e: &Node) -> bool {
    if e.kind.ends_with("_redirect") && !clean_redirect(e) {
        return true;
    }
    e.children.iter().any(has_bad_redirect)
}

/// `Rpe`: does an expansion carry a parenthesized body?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn expansion_with_parens(source: &str) -> bool {
    fn walk(node: &Node) -> bool {
        if node.kind == "expansion" && node.text.contains('(') {
            return true;
        }
        node.children.iter().any(walk)
    }
    if source.is_empty() {
        return false;
    }
    if js_len(source) > YP {
        return true;
    }
    let Ok(Some(tree)) = Parser::try_parse(source) else {
        return true;
    };
    walk(&tree)
}

/// `dB`: the simple command texts after the shape checks, or `None`.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn guarded_commands(source: &str) -> Option<Vec<String>> {
    if source.is_empty() || js_len(source) > YP {
        return None;
    }
    let Ok(Some(tree)) = Parser::try_parse(source) else {
        return None;
    };
    simple_command_texts(&tree)
}

/// `Cpe`: the simple command texts, or `None` when any guard shape refutes
/// static analysis.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn candidate_commands(source: &str) -> Option<Vec<String>> {
    if source.is_empty() || js_len(source) > YP {
        return None;
    }
    let Ok(Some(tree)) = Parser::try_parse(source) else {
        return None;
    };
    if has_error(&tree)
        || ast::glued_statement_pair(&tree).is_some()
        || has_subset_kind(&tree)
        || has_bad_redirect(&tree)
        || expansion_with_parens(source)
    {
        return None;
    }
    if source.contains('`') {
        return None;
    }
    let commands = simple_command_texts(&tree)?;
    if commands.iter().any(|command| needs_guard(command)) {
        return None;
    }
    Some(commands)
}

/// `Fpe`: does a word carry an expansion, glob or brace sequence?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn word_needs_guard(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut quote: Option<char> = None;
    let mut brace = false;
    let mut brace_comma = false;
    for index in 0..chars.len() {
        let c = chars[index];
        if quote == Some('\'') {
            if c == '\'' {
                quote = None;
            }
            continue;
        }
        if quote == Some('"') {
            if c == '\\' && index + 1 < chars.len() && "$`\"\\".contains(chars[index + 1]) {
                continue;
            }
            if c == '`' {
                return true;
            }
            if c == '$'
                && chars.get(index + 1).is_some_and(|next| {
                    next.is_ascii_alphanumeric() || "_ {(@*#?$!-".contains(*next)
                })
            {
                return true;
            }
            if c == '"' {
                quote = None;
            }
            continue;
        }
        if c == '\\' {
            continue;
        }
        if c == '`' {
            return true;
        }
        if c == '$' && (chars.get(index + 1) == Some(&'"') || chars.get(index + 1) == Some(&'\'')) {
            return true;
        }
        if c == '$'
            && chars
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_alphanumeric() || "_{(@*#?$!-".contains(*next))
        {
            return true;
        }
        if c == '=' && chars.get(index + 1) == Some(&'(') {
            return true;
        }
        if c == '*' || c == '?' || c == '[' {
            return true;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            continue;
        }
        if c == '\n' {
            return false;
        }
        if c == ' ' || c == '\t' {
            brace = false;
            brace_comma = false;
            continue;
        }
        if c == '{' {
            brace = true;
            continue;
        }
        if brace && (c == ',' || (c == '.' && chars.get(index + 1) == Some(&'.'))) {
            brace_comma = true;
            continue;
        }
        if c == '}' && brace && brace_comma {
            return true;
        }
    }
    quote.is_some()
}

/// `GIe`: the text with quoted runs removed.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn unquoted_text(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if quote == Some('\'') {
            if c == '\'' {
                quote = None;
            }
            index += 1;
            continue;
        }
        if quote == Some('"') {
            if c == '\\' {
                index += 2;
            } else if c == '"' {
                quote = None;
                index += 1;
            } else {
                index += 1;
            }
            continue;
        }
        if c == '\\' {
            index += 2;
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            index += 1;
            continue;
        }
        out.push(c);
        index += 1;
    }
    out
}

/// `fin`: the brace search is inside a quoted or escaped run.
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn brace_is_escaped(text: &str) -> bool {
    let Some(index) = bve_position(text) else {
        return true;
    };
    QUOTE_OR_BACKSLASH.is_match(&text[index..])
}

/// `gin`: does the word hold a `$"` expansion?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn dollar_dquote(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut quote: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if let Some(active) = quote {
            if active == '"' && c == '\\' {
                index += 2;
                continue;
            }
            if c == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if c == '\\' {
            index += 2;
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            index += 1;
            continue;
        }
        if c == '$' && chars.get(index + 1) == Some(&'"') {
            return true;
        }
        index += 1;
    }
    false
}

/// `pin`: does this command word defeat the guard's static target?
#[allow(dead_code, reason = "guard helper exercised by the committed corpus reference test")]
fn needs_guard(text: &str) -> bool {
    if bve_match(text) && word_needs_guard(text) {
        return true;
    }
    let unquoted = unquoted_text(text);
    let stripped: String = text.chars().filter(|c| !matches!(c, '\'' | '"' | '\\')).collect();
    if bve_match(&unquoted)
        && (CIN.is_match(&unquoted)
            || UIN.is_match(&unquoted)
            || (DIN.is_match(&stripped) && brace_is_escaped(text)))
    {
        return true;
    }
    MIN.is_match(text) || dollar_dquote(text)
}

/// `Are`: the first command node in a tree.
fn first_command<'a>(e: &'a Node, parent: Option<&'a Node>) -> Option<&'a Node> {
    if V.contains(e.kind.as_str()) {
        return Some(e);
    }
    if e.kind == "variable_assignment"
        && let Some(parent) = parent
    {
        return parent
            .children
            .iter()
            .find(|child| V.contains(child.kind.as_str()) && child.start > e.start);
    }
    if e.kind == "pipeline" {
        for child in &e.children {
            if let Some(found) = first_command(child, Some(e)) {
                return Some(found);
            }
        }
        return None;
    }
    if e.kind == "redirected_statement" {
        return e.children.iter().find(|child| V.contains(child.kind.as_str()));
    }
    for child in &e.children {
        if let Some(found) = first_command(child, Some(e)) {
            return Some(found);
        }
    }
    None
}

/// `IWe`: the command words of a command node.
fn command_words(e: &Node) -> Vec<String> {
    if e.kind == "declaration_command" {
        let Some(first) = e.children.first() else {
            return Vec::new();
        };
        if ZE.contains(first.text.as_str()) {
            return vec![first.text.clone()];
        }
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut saw_command = false;
    for child in &e.children {
        if child.kind == "variable_assignment" {
            continue;
        }
        if child.kind == "command_name" || (!saw_command && child.kind == "word") {
            saw_command = true;
            let node = child.children.first().unwrap_or(child);
            if node.kind == "concatenation" {
                if node.children.iter().any(|item| Q.contains(item.kind.as_str())) {
                    out.push(node.text.clone());
                } else {
                    out.push(node.children.iter().map(ast::unquote).collect::<String>());
                }
            } else {
                out.push(ast::unquote(node));
            }
            continue;
        }
        if GE.contains(child.kind.as_str()) {
            out.push(ast::unquote(child));
        } else if child.kind == "concatenation" {
            if child.children.iter().any(|item| Q.contains(item.kind.as_str())) {
                break;
            }
            out.push(child.children.iter().map(ast::unquote).collect::<String>());
        } else if Q.contains(child.kind.as_str()) {
            break;
        }
    }
    out
}

/// `Fc`: the command words of the first command in the source.
fn command_head_words(
    worker: &ParserWorker,
    source: &str,
) -> Result<Vec<String>, ParserUnavailable> {
    if source.is_empty() || js_len(source) > YP {
        return Ok(Vec::new());
    }
    let Some(tree) = parse_with(worker, source)? else {
        return Ok(Vec::new());
    };
    let Some(command) = first_command(&tree, None) else {
        return Ok(Vec::new());
    };
    Ok(command_words(command))
}

/// `Kk`: does the source change directory?
fn changes_directory(worker: &ParserWorker, source: &str) -> Result<bool, ParserUnavailable> {
    let cleaned = drop_comment_lines(source);
    let head = command_head_words(worker, &cleaned)?;
    Ok(matches!(head.first().map(String::as_str), Some("cd" | "pushd" | "popd" | "chdir")))
}

/// `lP`: does the command (or any part of it) change directory, failing
/// closed when the parser worker is unavailable?
fn has_directory_change_checked(
    worker: &ParserWorker,
    source: &str,
) -> Result<bool, ParserUnavailable> {
    for part in split_guard_commands_checked(worker, source)? {
        if changes_directory(worker, part.trim())? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `lP`: does the command (or any part of it) change directory? An
/// unavailable parser answers `true`, which keeps textual callers
/// conservative; the removal path uses [`has_directory_change_checked`].
#[cfg(test)]
fn has_directory_change(source: &str) -> bool {
    has_directory_change_checked(&PARSER_WORKER, source).unwrap_or(true)
}

/// `Cre`: drop whole-line comments.
fn drop_comment_lines(text: &str) -> String {
    let lines: Vec<&str> =
        text.split('\n').filter(|line| !line.trim_start().starts_with('#')).collect();
    if lines.is_empty() { text.to_owned() } else { lines.join("\n") }
}

/// Mask unescaped backtick runs with the substitution marker.
fn mask_backticks(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '`'
            && !(index > 0 && chars[index - 1] == '\\')
            && let Some(close) = (index + 1..chars.len()).find(|at| chars[*at] == '`')
        {
            out.push(SRE);
            index = close + 1;
            continue;
        }
        out.push(c);
        index += 1;
    }
    out
}

/// Mask unescaped parenthesised runs with the substitution marker.
fn mask_parens(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        let escaped = index > 0 && (chars[index - 1] == '$' || chars[index - 1] == '\\');
        if c == '(' && !escaped {
            let mut cursor = index + 1;
            let mut close = None;
            while cursor < chars.len() {
                if chars[cursor] == ')' && chars[cursor - 1] != '\\' {
                    close = Some(cursor);
                    break;
                }
                if chars[cursor] == '(' {
                    break;
                }
                cursor += 1;
            }
            if let Some(close) = close {
                out.push(SRE);
                index = close + 1;
                continue;
            }
        }
        out.push(c);
        index += 1;
    }
    out
}

/// Replace a stand-alone `&` with `;`.
fn replace_ampersand(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    chars
        .iter()
        .enumerate()
        .map(|(index, c)| {
            if *c == '&' {
                let before = index.checked_sub(1).and_then(|at| chars.get(at));
                let after = chars.get(index + 1);
                if !matches!(before, Some('<' | '>' | '&'))
                    && !matches!(after, Some('<' | '>' | '&'))
                {
                    return ';';
                }
            }
            *c
        })
        .collect()
}

/// Turn the escaped-dollar marker back into `$` when it starts a variable.
fn unescape_encoded_dollar(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == NRE {
            let rest = &chars[index + 1..];
            let starts = rest.first().is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
                || (rest.first() == Some(&'{')
                    && rest.get(1).is_some_and(|c| c.is_ascii_alphabetic() || *c == '_'));
            if starts {
                out.push('$');
                index += 1;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// Remove backslash runs that sit immediately before a dollar sign.
fn strip_backslashes_before_dollar(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' {
            let mut end = index;
            while end < chars.len() && chars[end] == '\\' {
                end += 1;
            }
            if chars.get(end) == Some(&'$') {
                index = end;
                continue;
            }
            out.extend(&chars[index..end]);
            index = end;
            continue;
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// `xargs` at the end of the pasted text with no disallowed flag.
fn xargs_tail(text: &str) -> bool {
    let bytes: Vec<char> = text.chars().collect();
    let mut start = 0;
    while start < bytes.len() {
        let at_boundary = start == 0 || bytes[start - 1].is_whitespace();
        if at_boundary
            && bytes[start..].iter().take(5).collect::<String>() == "xargs"
            && bytes.get(start + 5).is_none_or(|c| c.is_whitespace())
        {
            let mut index = start + 5;
            loop {
                let mut cursor = index;
                while cursor < bytes.len() && bytes[cursor].is_whitespace() {
                    cursor += 1;
                }
                if cursor >= bytes.len() {
                    return true;
                }
                if cursor == index {
                    break;
                }
                let token_start = cursor;
                while cursor < bytes.len() && !bytes[cursor].is_whitespace() {
                    cursor += 1;
                }
                let token: String = bytes[token_start..cursor].iter().collect();
                let disallowed = (token.starts_with("-I") || token.starts_with("-n"))
                    && token
                        .chars()
                        .nth(2)
                        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
                if disallowed {
                    break;
                }
                index = cursor;
                if cursor >= bytes.len() {
                    return true;
                }
            }
        }
        start += 1;
    }
    false
}

/// `are`: the quote left open after scanning `n` characters.
fn open_quote(text: &str, n: usize) -> Option<char> {
    let chars: Vec<char> = text.chars().collect();
    let mut quote: Option<char> = None;
    let mut index = 0;
    while index < n.min(chars.len()) {
        let c = chars[index];
        if c == '\\' && lre(&chars, index, quote) {
            index += 2;
            continue;
        }
        match quote {
            None => {
                if c == '"' || c == '\'' {
                    quote = Some(c);
                }
            }
            Some(active) if c == active => quote = None,
            Some(_) => {}
        }
        index += 1;
    }
    quote
}

/// `Wbr`: encode escaped marker characters so later steps can tell them
/// apart from quoting.
fn encode_escapes(text: &str) -> String {
    if !text.contains('"') && !text.contains('\'') && !BACKSLASH_SPACE.is_match(text) {
        return text.to_owned();
    }
    if open_quote(text, js_len(text)).is_some() {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '\\' && lre(&chars, index, quote) {
            let next = chars.get(index + 1).copied().unwrap_or('\0');
            let mapped =
                if quote.is_none() { IRE.chars().position(|item| item == next) } else { None };
            out.push(c);
            if let Some(position) = mapped {
                if next == ' ' || next == '\t' {
                    out.push(
                        u32::try_from(position)
                            .ok()
                            .and_then(|offset| char::from_u32(BG + offset))
                            .unwrap_or(next),
                    );
                } else {
                    out.push(next);
                }
            } else {
                out.push(next);
            }
            index += 2;
            continue;
        }
        if quote.is_none() {
            if c == '"' || c == '\'' {
                quote = Some(c);
            }
            out.push(c);
            index += 1;
            continue;
        }
        if Some(c) == quote {
            quote = None;
            out.push(c);
            index += 1;
            continue;
        }
        match IRE.chars().position(|item| item == c) {
            Some(position) => out.push(
                u32::try_from(position)
                    .ok()
                    .and_then(|offset| char::from_u32(BG + offset))
                    .unwrap_or(c),
            ),
            None => out.push(c),
        }
        index += 1;
    }
    out
}

/// `aMe`: decode the private-use marker characters back to their bytes.
fn decode_markers(text: &str) -> String {
    let count = u32::try_from(IRE.chars().count()).unwrap_or(0);
    text.chars()
        .map(|c| {
            let code = c as u32;
            if (BG..BG + count).contains(&code) {
                IRE.chars().nth((code - BG) as usize).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

/// `QIt`: a comparison token with its quotes removed and markers decoded.
fn comparison_token(text: &str) -> String {
    let stripped: String = text.chars().filter(|c| *c != '\'' && *c != '"').collect();
    decode_markers(&stripped)
}

/// `XIt`: drop trailing close-parens from a token.
fn trim_close_parens(text: &str) -> String {
    TRAILING_CLOSE_PARENS.replace(text, "$1").into_owned()
}

/// `re`: truncate to `n` UTF-16 units without splitting a surrogate pair.
fn truncate_units(text: &str, n: usize) -> String {
    if n == 0 {
        return String::new();
    }
    if js_len(text) <= n {
        return text.to_owned();
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut cut = n;
    if cut > 0 && (0xD800..=0xDBFF).contains(&units[cut - 1]) {
        cut -= 1;
    }
    String::from_utf16_lossy(&units[..cut])
}

/// `eMe`: a token list joined, decoded and collapsed.
fn invocation_text(tokens: &[String]) -> String {
    let joined = decode_markers(&tokens.join(" "));
    let joined = joined.replace(SRE, "$(\u{2026})");
    WHITESPACE.replace_all(&joined, " ").into_owned()
}

/// `tre`: the removal verb a word spells, if any.
fn removal_verb(word: &str) -> Option<&'static str> {
    let mut text = word.to_owned();
    if let Some(found) = REDIRECT_TAIL.find(&text) {
        text.truncate(found.start());
    }
    let text = text.strip_prefix('\\').unwrap_or(&text).to_owned();
    let text = LEADING_PATH_PREFIX.replace(&text, "").to_lowercase();
    match text.as_str() {
        "rm" => Some("rm"),
        "rmdir" => Some("rmdir"),
        _ => None,
    }
}

/// A removal invocation found in the command.
struct Removal {
    command: &'static str,
    word: String,
    tokens: Vec<String>,
    reparsed: bool,
}

/// `Ubr`'s answer: one variable removal target.
struct VariableTarget {
    command: &'static str,
    target: String,
    invocation: String,
    reparsed: bool,
}

/// `jIt`: find a wrapper-stripped `rm`/`rmdir` invocation.
fn removal_invocation(text: &str) -> Option<Removal> {
    let words: Vec<String> = WHITESPACE
        .split(text)
        .into_iter()
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        if removal_verb(word).is_some() {
            break;
        }
        if LBR.contains(word.to_lowercase().as_str())
            || ASSIGNMENT_PREFIX.is_match(word)
            || DOLLAR_OR_MARKER.is_match(word)
        {
            index += 1;
        } else if REDIRECT_WORD.is_match(word) {
            index += 1;
            if REDIRECT_OPERATOR.is_match(word) {
                index += 1;
            }
        } else {
            break;
        }
    }
    let plain = |word: &str| -> String {
        let text = word.strip_prefix('\\').unwrap_or(word).to_owned();
        LEADING_PATH_PREFIX.replace(&text, "").to_lowercase()
    };
    let is_wrapper = |word: &str| WRAPPERS.contains(plain(word).as_str());
    let mut reparsed = false;
    while index < words.len() && is_wrapper(&words[index]) {
        reparsed |= plain(&words[index]) == "eval";
        index += 1;
        while index < words.len() {
            let word = &words[index];
            if removal_verb(word).is_some() || is_wrapper(word) {
                break;
            }
            if REDIRECT_WORD.is_match(word) {
                index += 1;
                if REDIRECT_OPERATOR.is_match(word) {
                    index += 1;
                }
                continue;
            }
            if word.starts_with('-') {
                index += 1;
                if let Some(next) = words.get(index)
                    && !next.starts_with('-')
                    && !next.contains('=')
                    && removal_verb(next).is_none()
                    && !is_wrapper(next)
                {
                    index += 1;
                }
                continue;
            }
            if ASSIGNMENT_PREFIX.is_match(word)
                || LEADING_DIGIT.is_match(word)
                || DOLLAR_OR_MARKER.is_match(word)
            {
                index += 1;
                continue;
            }
            break;
        }
    }
    let command = words.get(index).and_then(|word| removal_verb(word))?;
    Some(Removal {
        command,
        word: words[index].clone(),
        tokens: words[index + 1..].to_vec(),
        reparsed,
    })
}

/// `Ubr`: the target of one invocation when it is a variable expansion.
fn variable_target(
    invocation: &Removal,
    foreign: bool,
    allow: bool,
    reparsed: bool,
) -> Option<VariableTarget> {
    let tokens = &invocation.tokens;
    let mut index = 0;
    while index < tokens.len() {
        let word = trim_close_parens(&tokens[index]);
        if word.is_empty()
            || word.starts_with('-')
            || (!allow && SINGLE_QUOTED_DOLLAR.is_match(&word))
        {
            index += 1;
            continue;
        }
        if REDIRECT_WORD.is_match(&word) {
            if REDIRECT_OPERATOR.is_match(&word) {
                index += 1;
            }
            index += 1;
            continue;
        }
        if CBR.is_match(&word) || (foreign && RBR.is_match(&word)) {
            let target = invocation_text(&[trim_close_parens(&tokens[index])]);
            let mut parts: Vec<String> = vec![invocation.word.clone()];
            parts.extend(tokens[..tokens.len().saturating_sub(1)].iter().cloned());
            if let Some(last) = tokens.last() {
                parts.push(trim_close_parens(last));
            }
            let mut shown = invocation_text(&parts);
            if js_len(&shown) > ZPE {
                let head = truncate_units(&shown, ZPE);
                shown = if js_len(&invocation_text(&parts[..(index + 2).min(parts.len())])) <= ZPE {
                    format!("{head}\u{2026}")
                } else {
                    format!("{head}\u{2026} {target}")
                };
            }
            return Some(VariableTarget {
                command: invocation.command,
                target,
                invocation: shown,
                reparsed: reparsed || invocation.reparsed,
            });
        }
        index += 1;
    }
    None
}

/// `nMe`: scan one command fragment for a variable removal target.
fn scan_fragment(
    text: &str,
    foreign: bool,
    depth: usize,
    recursive: bool,
    quoted: bool,
) -> Option<VariableTarget> {
    let collapsed = ESCAPED_LINE_BREAK.replace_all(text, " ").into_owned();
    let masked = if recursive { encode_escapes(&collapsed) } else { collapsed };
    let mut work = mask_backticks(&masked);
    work = work.trim_start().to_owned();
    while work.starts_with('(') || work.starts_with('{') {
        work = work[1..].trim_start().to_owned();
    }
    loop {
        let previous = work.clone();
        work = SIMPLE_COMMAND_SUBSTITUTION.replace_all(&work, SRE.to_string()).into_owned();
        work = mask_parens(&work);
        if work == previous {
            break;
        }
    }
    work = replace_ampersand(&work);
    for fragment in FRAGMENT_SEPARATOR.split(&work) {
        let fragment = LEADING_WHITESPACE.replace(fragment, "").into_owned();
        let base = removal_invocation(&fragment);
        let mut invocations: Vec<Removal> = base.into_iter().collect();
        for found in FIND_EXEC_FLAG.find_iter(&fragment) {
            if invocations.len() >= 8 {
                break;
            }
            let script = &fragment[found.start() + found.as_str().len()..];
            if let Some(mut invocation) = removal_invocation(script) {
                let mut past_separator = false;
                let mut stop = None;
                for (index, token) in invocation.tokens.iter().enumerate() {
                    let value = comparison_token(token);
                    if value == "--" {
                        past_separator = true;
                    }
                    if value == "\\;"
                        || value == ";"
                        || value == "\\"
                        || (value == "+"
                            && invocation
                                .tokens
                                .get(index.wrapping_sub(1))
                                .is_some_and(|previous| comparison_token(previous) == "{}"))
                        || (!past_separator && HBR.is_match(&value))
                    {
                        stop = Some(index);
                        break;
                    }
                }
                if let Some(stop) = stop {
                    invocation.tokens.truncate(stop);
                }
                invocations.push(invocation);
            }
        }
        for invocation in &invocations {
            if let Some(found) =
                variable_target(invocation, foreign, recursive || quoted, !recursive || quoted)
            {
                return Some(found);
            }
        }
        if recursive
            && depth < OBR
            && let Some(found) = pasted_script(&fragment, depth == 0 || foreign, depth + 1)
        {
            return Some(found);
        }
    }
    None
}

/// `zbr`: a pasted `sh -c` script's own removal targets.
fn pasted_script(text: &str, foreign: bool, depth: usize) -> Option<VariableTarget> {
    let chars: Vec<char> = text.chars().collect();
    let bare = open_quote(text, js_len(text)).is_none();
    for found in IBR.find_iter(text) {
        // `found.start()` is a byte offset; the walks below index `chars`.
        let start_chars = text[..found.start()].chars().count();
        if bare && open_quote(text, start_chars).is_some() {
            continue;
        }
        let quote = found.as_str().chars().last().unwrap_or('"');
        let mut index = start_chars + found.as_str().chars().count() - 1;
        let mut active: Option<char> = None;
        let mut parts: Vec<(Option<char>, String)> = Vec::new();
        let mut current = String::new();
        while index < chars.len() {
            let c = chars[index];
            if c == '\\' && lre(&chars, index, active) {
                current.push(c);
                if let Some(next) = chars.get(index + 1) {
                    current.push(*next);
                }
                index += 2;
                continue;
            }
            if active.is_none() {
                if c.is_whitespace() {
                    break;
                }
                if c == '"' || c == '\'' {
                    if !current.is_empty() {
                        parts.push((active, std::mem::take(&mut current)));
                    }
                    active = Some(c);
                    index += 1;
                    continue;
                }
            } else if Some(c) == active {
                parts.push((active, std::mem::take(&mut current)));
                active = None;
                index += 1;
                continue;
            }
            current.push(c);
            index += 1;
        }
        if !current.is_empty() {
            parts.push((active, current));
        }
        let decoded: String = parts
            .iter()
            .map(|(quote, body)| match quote {
                Some('"') => {
                    let escaped = DOUBLE_QUOTE_ESCAPE
                        .replace_all(body, |captures: &regex::Captures| {
                            let item = captures.get(1).map_or("", |m| m.as_str());
                            if item == "$" { NRE.to_string() } else { item.to_owned() }
                        })
                        .into_owned();
                    let encoded = unescape_encoded_dollar(&escaped);
                    strip_backslashes_before_dollar(&encoded)
                }
                Some('\'') => format!("'{body}'"),
                _ => body.clone(),
            })
            .collect();
        let decoded = decode_markers(&decoded);
        let trailing = &chars[index..].iter().collect::<String>();
        let trailing = ESCAPED_SPACE.replace_all(trailing, "\u{E022}").into_owned();
        let trailing = REDIRECT_TARGET.replace_all(&trailing, " ").into_owned();
        let trailing = TRAILING_FIND_TERMINATOR.replace_all(&trailing, "").into_owned();
        let trailing = trailing.trim();
        let multiword = !trailing.is_empty() && trailing.split_whitespace().count() >= 2;
        let argument = multiword || xargs_tail(&text[..found.start()]);
        let (script, resolved) = if quote == '"' {
            let script = if argument { decoded.clone() } else { decoded.replace(NRE, "$") };
            (script, foreign || !argument)
        } else {
            let script = SINGLE_QUOTED_BODY.replace(&decoded, "$1").into_owned();
            (script, !argument)
        };
        if let Some(found) = scan_fragment(&script, resolved, depth, true, quote == '"') {
            return Some(VariableTarget {
                command: found.command,
                target: found.target.replace(NRE, "\\$"),
                invocation: found.invocation.replace(NRE, "\\$"),
                reparsed: found.reparsed,
            });
        }
    }
    None
}

/// `iMe`: the guard's variable-target removal scan over a whole command.
fn variable_removal(
    worker: &ParserWorker,
    source: &str,
    _inside_substitution: bool,
) -> Result<Option<VariableTarget>, ParserUnavailable> {
    if !source.contains('$') || !RM_WORD_INSENSITIVE.is_match(source) {
        return Ok(None);
    }
    let cleaned = PRIVATE_USE.replace_all(source, "").into_owned();
    let strict =
        !ABR.is_match(&mask_command(&cleaned, true)) && !pbr_match(&mask_command(&cleaned, false));
    let parts = split_guard_commands_checked(worker, &cleaned)?;
    for part in &parts {
        if let Some(found) = scan_fragment(part, strict, 0, true, false) {
            return Ok(Some(found));
        }
    }
    for part in &parts {
        if let Some(found) = scan_fragment(part, false, 0, false, false) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// `Nvr`'s standalone `iMe` call: the guard's variable-target scan over a
/// command whose parse aborted (the reference still runs it before `jOt`).
/// The `$`-plus-`rm` prefilter returns before any parse; the unavailable
/// parser ask applies only when the scan actually parses, in which case it
/// answers the fail-closed ask instead of skipping. The standalone
/// fail-closed entry is [`removal_guard_for_command`].
pub fn variable_removal_guard(command: &str) -> Option<GuardAsk> {
    variable_removal_guard_with(&PARSER_WORKER, command)
}

/// [`variable_removal_guard`] on an explicit parser worker.
pub(crate) fn variable_removal_guard_with(
    worker: &ParserWorker,
    command: &str,
) -> Option<GuardAsk> {
    match variable_removal(worker, command, true) {
        Ok(found) => found.map(|found| variable_removal_ask(&found, false)),
        Err(_) => Some(unavailable_guard_ask()),
    }
}

/// `gx`: the ask the guard returns for a dangerous removal.
pub(crate) fn guard_ask(kind: &str, message: String, detail: &str) -> GuardAsk {
    GuardAsk { behavior: "ask", message, reason: format!("Dangerous {kind} operation {detail}") }
}

/// The ask the guard answers when the parser worker is unavailable: no parse
/// or variable scan could run, so the command's removals cannot be analyzed
/// and the call must be approved explicitly instead of skipping the guard.
fn unavailable_guard_ask() -> GuardAsk {
    guard_ask(
        "rm",
        "The command parser could not run, so this command's removals cannot be analyzed. This requires explicit approval.".to_owned(),
        "could not be analyzed because the command parser is unavailable",
    )
}

/// The connector's removal-guard entry: parse the command and run the static
/// guard, failing closed with an ask when the parser worker is unavailable.
pub fn removal_guard_for_command(
    command: &str,
    cwd: &str,
    workspace: &[String],
) -> Option<GuardAsk> {
    removal_guard_for_command_with(&PARSER_WORKER, command, cwd, workspace)
}

/// [`removal_guard_for_command`] on an explicit parser worker.
pub(crate) fn removal_guard_for_command_with(
    worker: &ParserWorker,
    command: &str,
    cwd: &str,
    workspace: &[String],
) -> Option<GuardAsk> {
    removal_guard_decision(worker, Parser::try_parse_with(worker, command), command, cwd, workspace)
}

/// The entry's decision over the parse outcome, factored out so tests can
/// drive the unavailable path without failing thread spawns.
fn removal_guard_decision(
    worker: &ParserWorker,
    parsed: Result<Option<Node>, ParserUnavailable>,
    command: &str,
    cwd: &str,
    workspace: &[String],
) -> Option<GuardAsk> {
    match parsed {
        Ok(Some(tree)) => removal_guard_with(worker, &tree, cwd, workspace),
        Ok(None) => variable_removal_guard_with(worker, command),
        Err(_) => Some(unavailable_guard_ask()),
    }
}

/// The guard's ask.
pub struct GuardAsk {
    pub behavior: &'static str,
    pub message: String,
    pub reason: String,
}

impl GuardAsk {
    /// `gx`'s ask object: a safetyCheck reason carrying the dangerousRemoval
    /// circuit breaker and no suggestions. This is the shape the reference's
    /// internal permission result has, and what the committed corpus pins.
    #[cfg(test)]
    pub(crate) fn to_value(&self) -> serde_json::Value {
        serde_json::json!({
            "behavior": self.behavior,
            "message": self.message,
            "decisionReason": {
                "type": "safetyCheck",
                "reason": self.reason,
                "classifierApprovable": false,
                "circuitBreaker": "dangerousRemoval",
            },
            "suggestions": [],
        })
    }
}

/// `jOt`: the guard's entry over a parsed command.
pub fn removal_guard(tree: &Node, cwd: &str, workspace: &[String]) -> Option<GuardAsk> {
    removal_guard_with(&PARSER_WORKER, tree, cwd, workspace)
}

/// [`removal_guard`] on an explicit parser worker.
pub(crate) fn removal_guard_with(
    worker: &ParserWorker,
    tree: &Node,
    cwd: &str,
    workspace: &[String],
) -> Option<GuardAsk> {
    let mut scripts = Vec::new();
    collect_scripts(tree, &mut scripts);
    if scripts.len() > 64 {
        if RM_WORD.is_match(&tree.text) {
            return Some(guard_ask(
                "rm",
                format!(
                    "This command contains {} command substitutions \u{2014} too many to analyze for catastrophic removals. This requires explicit approval.",
                    scripts.len()
                ),
                &format!("\u{2014} too many command substitutions to analyze ({})", scripts.len()),
            ));
        }
        return None;
    }
    let Ok(mut changed) = has_directory_change_checked(worker, &tree.text) else {
        return Some(unavailable_guard_ask());
    };
    if !changed {
        for script in &scripts {
            match has_directory_change_checked(worker, script) {
                Ok(true) => {
                    changed = true;
                    break;
                }
                Ok(false) => {}
                Err(_) => return Some(unavailable_guard_ask()),
            }
        }
    }
    let mut sources: Vec<String> = vec![tree.text.clone()];
    sources.extend(scripts);
    for source in sources {
        let Ok(parts) = split_guard_commands_checked(worker, &source) else {
            return Some(unavailable_guard_ask());
        };
        for part in parts {
            let mut command = part.trim().to_owned();
            let braced = command.starts_with('{') && TRAILING_BRACE.is_match(&command);
            let parenthesised = command.starts_with('(') && command.ends_with(')');
            if braced || parenthesised {
                command = command[1..].to_owned();
                command = TRAILING_CLOSE.replace(&command, "").into_owned();
                command = command.trim().to_owned();
            }
            match variable_removal(worker, &command, true) {
                Ok(Some(found)) => return Some(variable_removal_ask(&found, true)),
                Ok(None) => {}
                Err(_) => return Some(unavailable_guard_ask()),
            }
            let mut masked = BACKTICK_SUBSTITUTION.replace_all(&command, "__CMDSUB__").into_owned();
            let mut previous = String::new();
            for _ in 0..16 {
                if previous == masked {
                    break;
                }
                previous.clone_from(&masked);
                masked =
                    SIMPLE_COMMAND_SUBSTITUTION.replace_all(&masked, "__CMDSUB__").into_owned();
            }
            let reparsed = masked != command;
            let Ok((classification, _)) = ast::try_classify_with(worker, &masked) else {
                return Some(unavailable_guard_ask());
            };
            let ast::Complexity::Simple { commands, .. } = classification else {
                continue;
            };
            for command in commands {
                let words = unwrap_argv(&command.argv);
                let Some(head) = words.first() else {
                    continue;
                };
                let name = command_name(head);
                if name != "rm" && name != "rmdir" {
                    continue;
                }
                let args: Vec<String> = words[1..].to_vec();
                if let super::permissions::RemovalDecision::Ask(ask) =
                    super::permissions::removal_policy(&name, &args, cwd, workspace, changed)
                {
                    return Some(ask);
                }
                if reparsed && args.iter().any(|arg| CMDSUB_MARKER_TAIL.is_match(arg)) {
                    let stripped: Vec<String> = args
                        .iter()
                        .map(|arg| CMDSUB_MARKER_CAPTURE.replace(arg, "$1").into_owned())
                        .collect();
                    if let super::permissions::RemovalDecision::Ask(ask) =
                        super::permissions::removal_policy(
                            &name, &stripped, cwd, workspace, changed,
                        )
                    {
                        return Some(ask);
                    }
                }
            }
        }
    }
    None
}

/// `g`: the substitution scripts a tree carries.
fn collect_scripts(tree: &Node, out: &mut Vec<String>) {
    let mut stack = vec![tree];
    while let Some(node) = stack.pop() {
        let script = expansion_script(node);
        let substitution =
            matches!(node.kind.as_str(), "command_substitution" | "process_substitution");
        if substitution || script.is_some() {
            let text = &node.text;
            let start =
                if text.starts_with("$(") || text.starts_with("<(") || text.starts_with(">(") {
                    2
                } else {
                    usize::from(text.starts_with('`'))
                };
            let end = if text.ends_with(')') || text.ends_with('`') {
                text.len() - 1
            } else {
                text.len()
            };
            let body = script.unwrap_or_else(|| {
                if end > start { text[start..end].trim().to_owned() } else { String::new() }
            });
            out.push(body);
        }
        stack.extend(node.children.iter().rev());
    }
}

/// A variable rewrite the ask message records.
struct Rewrite {
    name: String,
    written: String,
    guarded: String,
}

/// `sMe`: the ask a variable removal target produces.
fn variable_removal_ask(found: &VariableTarget, inside_substitution: bool) -> GuardAsk {
    let command = found.command;
    let target = found.target.as_str();
    let invocation = found.invocation.clone();
    let mut names: Vec<String> = Vec::new();
    let mut rewrites: Vec<Rewrite> = Vec::new();
    let rewritten = VARIABLE_REWRITE
        .replace_all(target, |captures: &regex::Captures| {
            let braced = captures.get(1).map(|m| m.as_str());
            let defaulted = captures.get(2).map(|m| m.as_str());
            let bare = captures.get(3).map(|m| m.as_str());
            let name = braced.or(bare).unwrap_or("VAR").to_owned();
            let whole = captures.get(0).map_or("", |m| m.as_str()).to_owned();
            // `m.start()` is a byte offset; `open_quote` counts characters.
            let position = captures.get(0).map_or(0, |m| target[..m.start()].chars().count());
            names.push(name.clone());
            let mut guarded = format!("${{{name}:?}}");
            if let Some(defaulted) = defaulted {
                names.push(defaulted.to_owned());
                guarded = format!("${{{name}:-${{{defaulted}:?}}}}");
            }
            if open_quote(target, position).is_none() {
                guarded = format!("\"{guarded}\"");
            }
            rewrites.push(Rewrite { name: name.clone(), written: whole, guarded: guarded.clone() });
            guarded
        })
        .into_owned();
    let mut unique: Vec<String> = Vec::new();
    for name in &names {
        if !unique.contains(name) {
            unique.push(name.clone());
        }
    }
    let names = if unique.is_empty() { vec!["VAR".to_owned()] } else { unique };
    let bound = names.iter().map(|name| format!("${name}")).collect::<Vec<_>>().join(" or ");
    let advice = |loud: bool| -> String {
        let tick = if loud { "`" } else { "" };
        let normal: Vec<&String> =
            names.iter().filter(|name| XBR.contains(name.to_uppercase().as_str())).collect();
        if !normal.is_empty() {
            let list =
                normal.iter().map(|name| format!("${name}")).collect::<Vec<_>>().join(" or ");
            return if loud {
                format!(
                    "use a literal absolute path: {list} is normally set, so a guard on it would not stop this {command}"
                )
            } else {
                format!(
                    "use a literal path: {list} is normally set, so a guard would not stop this"
                )
            };
        }
        let positional: Vec<&String> =
            names.iter().filter(|name| POSITIONAL_PARAMETER.is_match(name)).collect();
        if !positional.is_empty() {
            let bound =
                positional.iter().map(|name| format!("${name}")).collect::<Vec<_>>().join(" or ");
            let rewrites = rewrites
                .iter()
                .filter(|rewrite| !POSITIONAL_PARAMETER.is_match(&rewrite.name) && !found.reparsed)
                .map(|rewrite| {
                    format!("{tick}{}{tick} as {tick}{}{tick}", rewrite.written, rewrite.guarded)
                })
                .collect::<Vec<_>>()
                .join(" and ");
            let lead = format!(
                "bind {bound}{}",
                if rewrites.is_empty() {
                    String::new()
                } else {
                    format!(" and rewrite its {rewrites}")
                }
            );
            return if loud {
                format!(
                    "{lead} (in an inline `sh -c` script, single-quote the script so this shell does not expand the positional) or use a literal absolute path"
                )
            } else {
                format!("{lead} or use a literal path")
            };
        }
        if found.reparsed {
            return if loud {
                format!(
                    "use a literal absolute path: this {command} is parsed again before it runs (it is inside a quoted string or after eval), so a pasted guard's quotes would not protect it"
                )
            } else {
                format!("use a literal path: the {command} is parsed again before it runs")
            };
        }
        let mut left = rewritten.clone();
        for rewrite in &rewrites {
            left = left.replace(&rewrite.guarded, "");
        }
        if rewrites.is_empty() || left.contains('$') {
            return if loud {
                "use a literal absolute path: this check cannot verify part of this target"
                    .to_owned()
            } else {
                "use a literal path: this check cannot verify part of this target".to_owned()
            };
        }
        if loud {
            format!(
                "rewrite it as {tick}{rewritten}{tick}, which makes the shell stop with an error instead of running {command} when {bound} is unset or empty, or use a literal absolute path"
            )
        } else {
            format!("rewrite it as {rewritten} or use a literal path")
        }
    };
    let substitution = if inside_substitution { " (inside a command substitution)" } else { "" };
    let reason_substitution = if inside_substitution { " inside command substitution" } else { "" };
    let detail = format!(
        "on possibly-empty variable path{reason_substitution}: {target} in `{invocation}` ({})",
        advice(false)
    );
    let message = format!(
        "Dangerous {command} operation detected in `{invocation}`{substitution}. The target '{target}' is a shell variable expansion: when {bound} is unset or empty it becomes `/`, `/*` or a top-level path. This requires explicit approval and cannot be auto-allowed by permission rules.\n\nThis check does not fire on a target that cannot expand to the filesystem root: {}.",
        advice(true)
    );
    guard_ask(command, message, &detail)
}

/// `Ip`: strip wrapper prefixes from the argv.
fn unwrap_argv(argv: &[String]) -> Vec<String> {
    let mut words = argv.to_vec();
    loop {
        let head = words
            .first()
            .map(|word| PATH_BASENAME.replace(word, "").into_owned())
            .unwrap_or_default();
        let wrapper = if ["time", "nohup", "timeout", "nice", "stdbuf", "env", "command"]
            .contains(&head.as_str())
        {
            head.as_str()
        } else {
            words.first().map_or("", String::as_str)
        };
        match wrapper {
            "time" | "nohup" => {
                let skip = if words.get(1).map(String::as_str) == Some("--") { 2 } else { 1 };
                words = words.get(skip..).unwrap_or(&[]).to_vec();
            }
            "timeout" => {
                let index = timeout_head(&words);
                if index < 0
                    || !words
                        .get(index.cast_unsigned())
                        .is_some_and(|word| TIMEOUT_DURATION.is_match(word))
                {
                    return words;
                }
                words = words[(index.cast_unsigned() + 1).min(words.len())..].to_vec();
            }
            "nice" => {
                if words.get(1).map(String::as_str) == Some("-n")
                    && words.get(2).is_some_and(|word| SIGNED_INTEGER.is_match(word))
                {
                    let skip = if words.get(3).map(String::as_str) == Some("--") { 4 } else { 3 };
                    words = words.get(skip..).unwrap_or(&[]).to_vec();
                } else if words.get(1).is_some_and(|word| NEGATIVE_INTEGER.is_match(word)) {
                    let skip = if words.get(2).map(String::as_str) == Some("--") { 3 } else { 2 };
                    words = words.get(skip..).unwrap_or(&[]).to_vec();
                } else {
                    let skip = if words.get(1).map(String::as_str) == Some("--") { 2 } else { 1 };
                    words = words.get(skip..).unwrap_or(&[]).to_vec();
                }
            }
            "stdbuf" => {
                let index = stdbuf_head(&words);
                if index < 0 {
                    return words;
                }
                words = words.get(index.cast_unsigned()..).unwrap_or(&[]).to_vec();
            }
            "env" => {
                let index = env_head(&words);
                if index < 0 {
                    return words;
                }
                words = words.get(index.cast_unsigned()..).unwrap_or(&[]).to_vec();
            }
            "command" => {
                let mut index = 1;
                while words.get(index).is_some_and(|word| COMMAND_P_FLAG.is_match(word)) {
                    index += 1;
                }
                if words.get(index).map(String::as_str) == Some("--") {
                    index += 1;
                }
                if index >= words.len() || words[index].starts_with('-') {
                    return words;
                }
                words = words[index..].to_vec();
            }
            _ if words.first().map(String::as_str) == Some("builtin") => {
                let index = if words.get(1).map(String::as_str) == Some("--") { 2 } else { 1 };
                if index >= words.len() {
                    return words;
                }
                words = words[index..].to_vec();
            }
            _ if words.first().map(String::as_str) == Some("noglob") => {
                if words.len() <= 1 {
                    return words;
                }
                words = words[1..].to_vec();
            }
            _ => return words,
        }
    }
}

/// `dMe`: the word index after `timeout`'s flags, or -1.
fn timeout_head(words: &[String]) -> isize {
    let value = |word: &String| TIMEOUT_WORD.is_match(word);
    let mut index = 1usize;
    while index < words.len() {
        let word = &words[index];
        let next = words.get(index + 1);
        if word == "--foreground"
            || word == "--preserve-status"
            || word == "--verbose"
            || TIMEOUT_LONG_VALUE.is_match(word)
        {
            index += 1;
        } else if (word == "--kill-after" || word == "--signal") && next.is_some_and(value) {
            index += 2;
        } else if word == "--" {
            index += 1;
            break;
        } else if word.starts_with("--") {
            return -1;
        } else if word == "-v" {
            index += 1;
        } else if (word == "-k" || word == "-s") && next.is_some_and(value) {
            index += 2;
        } else if TIMEOUT_SHORT_VALUE.is_match(word) {
            index += 1;
        } else if word.starts_with('-') {
            return -1;
        } else {
            break;
        }
    }
    index.cast_signed()
}

/// `dwr`: the word index after `stdbuf`'s flags, or -1.
fn stdbuf_head(words: &[String]) -> isize {
    let mut index = 1usize;
    while index < words.len() {
        let word = &words[index];
        if STDBUF_FLAG.is_match(word) && words.get(index + 1).is_some() {
            index += 2;
        } else if STDBUF_FLAG_ATTACHED.is_match(word) || STDBUF_LONG_FLAG.is_match(word) {
            index += 1;
        } else if word.starts_with('-') {
            return -1;
        } else {
            break;
        }
    }
    if index > 1 && index < words.len() { index.cast_signed() } else { -1 }
}

/// `uwr`: the word index after `env`'s flags, or -1.
fn env_head(words: &[String]) -> isize {
    let mut index = 1usize;
    while index < words.len() {
        let word = &words[index];
        if (word.contains('=') && !word.starts_with('-'))
            || word == "-i"
            || word == "-0"
            || word == "-v"
        {
            index += 1;
        } else if word == "-u" && words.get(index + 1).is_some() {
            index += 2;
        } else if word.starts_with('-') {
            return -1;
        } else {
            break;
        }
    }
    if index < words.len() { index.cast_signed() } else { -1 }
}

/// `Qw`: the command name the guard compares against `rm`.
fn command_name(word: &str) -> String {
    if word.is_empty() {
        return word.to_owned();
    }
    let base = PATH_BASENAME.replace(word, "").into_owned();
    if ["rm", "rmdir", "tee"].contains(&base.as_str()) {
        return base;
    }
    let lower = base.to_lowercase();
    if lower.strip_suffix(".exe").unwrap_or(&lower) == "tee" {
        return "tee".to_owned();
    }
    word.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// The one known parser residual: a leading redirect before a command
    /// (recorded in FINDINGS, the compound/leading-redirect parser family).
    const PARSER_RESIDUAL: &str = "> \"a b\" rm -rf /";
    const PARSER_KEYS: [&str; 4] = ["split", "trailing", "commands", "scripts"];
    const KEYS: [&str; 12] = [
        "masked",
        "split",
        "trailing",
        "scripts",
        "commands",
        "candidates",
        "directoryChange",
        "removal",
        "invocation",
        "verbs",
        "ask",
        "askInSub",
    ];

    /// JavaScript's `text.split(/\s+/)`, which keeps a trailing empty part.
    fn js_split_whitespace(text: &str) -> Vec<String> {
        if text.is_empty() {
            return vec![String::new()];
        }
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut in_space = false;
        for character in text.chars() {
            if character.is_whitespace() {
                if !in_space {
                    parts.push(std::mem::take(&mut current));
                    in_space = true;
                }
            } else {
                current.push(character);
                in_space = false;
            }
        }
        parts.push(current);
        parts
    }

    /// One corpus row, in the extracted probe's field set.
    fn answer(input: &str) -> Value {
        let mut out = json!({
            "input": input,
            "masked": [mask_command(input, true), mask_command(input, false)],
            "split": split_guard_commands(input),
            "trailing": single_trailing_command(input),
            "scripts": substitution_scripts(input),
            "commands": guarded_commands(input),
            "candidates": candidate_commands(input),
            "directoryChange": has_directory_change(input),
        });
        out["removal"] = variable_removal(&PARSER_WORKER, input, false).ok().flatten().map_or(
            Value::Null,
            |found| {
                json!({
                    "command": found.command,
                    "target": found.target,
                    "invocation": found.invocation,
                    "reparsed": found.reparsed,
                })
            },
        );
        out["invocation"] = removal_invocation(input).map_or(Value::Null, |found| {
            json!({
                "command": found.command,
                "word": found.word,
                "tokens": found.tokens,
                "reparsed": found.reparsed,
            })
        });
        out["verbs"] = Value::Array(
            js_split_whitespace(input)
                .iter()
                .map(|word| match removal_verb(word) {
                    Some(verb) => json!(verb),
                    None => Value::Null,
                })
                .collect(),
        );
        if let Ok(Some(found)) = variable_removal(&PARSER_WORKER, input, false) {
            out["ask"] = variable_removal_ask(&found, false).to_value();
            out["askInSub"] = variable_removal_ask(&found, true).to_value();
        }
        out
    }

    /// A non-ASCII character before a backslash inside a quote (the live
    /// crash a Bash command carrying a tag character hit): the escape scan
    /// indexes the character slice, never the byte string, and the byte
    /// offsets of regex matches are converted before char-indexed scans.
    #[test]
    fn non_ascii_before_escapes_and_matches_indexes_characters() {
        // Pre-fix this sliced the byte string at a char index and panicked.
        assert_eq!(open_quote("\"é\\\"", 4), Some('"'));
        assert_eq!(
            encode_escapes("\"éé\\\"").chars().count(),
            encode_escapes("\"aa\\\"").chars().count()
        );
        let ascii_pasted = pasted_script("aa bash -c \"rm -rf $X/*\"", true, 0);
        let non_ascii_pasted = pasted_script("éé bash -c \"rm -rf $X/*\"", true, 0);
        assert!(ascii_pasted.is_some());
        assert_eq!(
            non_ascii_pasted.as_ref().map(|found| found.target.clone()),
            ascii_pasted.as_ref().map(|found| found.target.clone())
        );
        // The expansion rewrite's `open_quote` check converts the byte
        // position to a character index: beyond the closing quote the guard
        // is wrapped in double quotes despite the multi-byte prefix.
        let ask = |target: &str| {
            variable_removal_ask(
                &VariableTarget {
                    command: "rm",
                    target: target.to_owned(),
                    invocation: "rm -rf".to_owned(),
                    reparsed: false,
                },
                false,
            )
        };
        let ascii = ask("\"aa\"$\"X\"/*");
        let non_ascii = ask("\"éé\"$\"X\"/*");
        assert_eq!(
            non_ascii.message.replace("éé", "aa"),
            ascii.message,
            "the byte-offset position must not change the quote state"
        );
    }

    /// The multi-byte-before-backslash command shapes `hp-bash-guard-lre-probe`
    /// pins: none panics the analysis, and the removal asks fire where the
    /// reference asks (the safe analysis here never runs a command).
    #[test]
    fn multibyte_backslash_commands_do_not_panic_the_guard() {
        let dangerous = [
            "rm -rf \"$HOME\"",
            "rm -rf \"$HOME\" && echo \"😀\\n\"",
            "echo \"😀\\n\" && rm -rf \"$HOME\"",
            "rm -rf \"$HOME\" \"😀abcdefgh\\n\"",
        ];
        let benign = [
            "echo \"a\\n\"",
            "echo \"😀\\n\"",
            "rm -rf \"\u{e006}\\n$HOME\"",
            "sh -c 'echo 😀\\n; rm -rf \"$HOME\"'",
            "rm -rf \"😀\\n$HOME\"",
            "rm -rf \"é\\n$HOME\"",
            "rm -rf \"中\\n$HOME\"",
            "rm -rf \"😀\\\"$HOME\"",
            "sh -c \"echo 😀\\n; rm -rf \\\"$HOME\\\"\"",
            "sh -c \"echo é\\n; rm -rf \\\"$HOME\\\"\"",
        ];
        let extended = ["rm -rf \"$HOME\" \"😀\\n\"", "rm -rf \"$HOME\" \"😀\\"];
        let ask = |command: &str| removal_guard_for_command(command, "/tmp", &[]);
        for command in dangerous.iter().chain(&extended) {
            let _ = answer(command);
            assert!(ask(command).is_some(), "the removal ask fires: {command:?}");
        }
        for command in benign {
            let _ = answer(command);
            let _ = ask(command);
        }
        for command in extended {
            let _ = answer(command);
        }
    }

    /// The committed reference answers come from the extracted guard
    /// (`tools/guard-oracle.mjs`); this test re-runs the port's transcription
    /// over the same corpus and compares every field, the ask object included.
    #[test]
    fn the_guard_matches_the_committed_reference_corpus() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bash_guard");
        let corpus: Vec<String> = serde_json::from_str(
            &std::fs::read_to_string(dir.join("corpus.json")).expect("corpus"),
        )
        .expect("corpus json");
        let reference: Vec<Value> = std::fs::read_to_string(dir.join("reference.jsonl"))
            .expect("reference")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("reference row"))
            .collect();
        assert_eq!(corpus.len(), reference.len(), "the corpus and the reference agree in size");
        // The denominator: an empty corpus would otherwise pass vacuously.
        assert_eq!(corpus.len(), 81, "the committed guard corpus size");
        let mut differences = Vec::new();
        for (input, expected) in corpus.iter().zip(reference.iter()) {
            assert_eq!(expected["input"], json!(input), "row order");
            let actual = answer(input);
            let mut differing: Vec<&str> = KEYS
                .iter()
                .copied()
                .filter(|key| {
                    expected.get(*key).cloned().unwrap_or(Value::Null)
                        != actual.get(*key).cloned().unwrap_or(Value::Null)
                })
                .collect();
            if input == PARSER_RESIDUAL {
                differing.retain(|key| !PARSER_KEYS.contains(key));
                assert!(
                    differing.is_empty(),
                    "the parser residual differs only in the recorded fields"
                );
                continue;
            }
            if !differing.is_empty() {
                differences.push((input.clone(), differing.join(",")));
            }
        }
        assert!(
            differences.is_empty(),
            "{} rows differ: {:?}",
            differences.len(),
            &differences[..differences.len().min(8)]
        );
    }

    /// The guard walks the parsed tree on the caller's stack; forge's workers
    /// run on a 2 MiB stack, so a deeply nested command must not overflow it.
    /// The tree's drop is iterative, so it can drop on that same small stack.
    #[test]
    fn removal_guard_walks_a_deeply_nested_command_without_overflowing() {
        let command = format!("{}rm -rf /{}", "(".repeat(13_500), ")".repeat(13_500));
        let tree = Parser::parse(&command).expect("the nested command parses");
        let answer = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("removal-guard-nested".to_owned())
                .stack_size(2 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let answer = removal_guard(&tree, "/tmp", &[]);
                    drop(tree);
                    answer
                })
                .expect("the worker thread spawns")
                .join()
                .expect("the guard and the tree drop without overflowing the 2 MiB stack")
        });
        // The command is over the analyzer's 10,000-unit gate, so the guard
        // answers no ask; the point is that the walk itself completes.
        assert!(answer.is_none(), "the over-length nested command asks nothing");
    }

    /// An unavailable parser worker fails every guard entry closed: the
    /// parse, the classify and both guard entries answer the explicit
    /// approval ask instead of skipping the guard.
    #[test]
    fn a_parser_worker_that_cannot_spawn_fails_closed() {
        let worker = ParserWorker::new(|| None);
        assert_eq!(Parser::try_parse_with(&worker, "echo hi"), Err(ParserUnavailable));
        assert!(super::super::ast::try_classify_with(&worker, "echo hi").is_err());
        let ask = removal_guard_for_command_with(&worker, "rm -rf /", "/tmp", &[])
            .expect("an unavailable parser answers an ask instead of skipping");
        assert_eq!(ask.behavior, "ask");
        assert!(
            ask.message.contains("parser") && ask.message.contains("explicit approval"),
            "the message names the parser and the approval: {}",
            ask.message
        );
        assert!(ask.reason.contains("parser"), "the reason names the parser: {}", ask.reason);
        let variable = variable_removal_guard_with(&worker, "rm -rf $DIR")
            .expect("the variable scan fails closed when the worker is unavailable");
        assert_eq!(variable.behavior, "ask");
        assert!(variable.message.contains("parser"));
        let healthy = removal_guard_for_command("rm -rf /", "/tmp", &[])
            .expect("the healthy global worker asks the guard");
        assert_eq!(healthy.behavior, "ask");
        assert!(
            healthy.message.contains('/'),
            "the healthy ask names the target: {}",
            healthy.message
        );
        assert!(
            !healthy.message.contains("parser")
                && !healthy.message.contains("could not be analyzed"),
            "the healthy ask does not use the unavailable wording: {}",
            healthy.message
        );
        assert!(removal_guard_for_command("echo hi", "/tmp", &[]).is_none());
    }

    /// A parser worker that serves `jobs` jobs and then dies, with a counter of
    /// the worker threads that actually started.
    fn worker_for_jobs(
        jobs: usize,
    ) -> (ParserWorker, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let spawned = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawned_in = std::sync::Arc::clone(&spawned);
        let refused = std::sync::atomic::AtomicBool::new(false);
        let worker = ParserWorker::new(move || {
            if refused.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return None;
            }
            let (sender, receiver) = std::sync::mpsc::channel::<super::super::parser::ParserJob>();
            let spawned_worker = std::thread::Builder::new()
                .name("forge-bash-parser-budget".to_owned())
                .stack_size(1024 * 1024)
                .spawn(move || {
                    for job in receiver.into_iter().take(jobs) {
                        job();
                    }
                });
            match spawned_worker {
                Ok(_handle) => {
                    spawned_in.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Some(sender)
                }
                Err(_) => None,
            }
        });
        (worker, spawned)
    }

    fn died_worker_ask(jobs: usize, tree: &Node, context: &str) -> GuardAsk {
        let (worker, spawned) = worker_for_jobs(jobs);
        let ask = unavailable_ask(removal_guard_with(&worker, tree, "/tmp", &[]), context);
        assert_eq!(
            spawned.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "{context}: the worker must have started before it died"
        );
        ask
    }

    fn unavailable_ask(ask: Option<GuardAsk>, context: &str) -> GuardAsk {
        let ask = ask.expect(context);
        assert_eq!(ask.behavior, "ask", "{context}");
        assert!(
            ask.message.contains("parser") && ask.message.contains("explicit approval"),
            "{context}: {}",
            ask.message
        );
        ask
    }

    /// The guard seams fail closed without a worker: each checked inner step
    /// returns `Err(ParserUnavailable)` rather than a partial answer.
    #[test]
    fn the_guard_seams_fail_closed_without_a_worker() {
        let dead = ParserWorker::new(|| None);
        assert_eq!(
            has_directory_change_checked(&dead, "cd /tmp"),
            Err(ParserUnavailable),
            "the directory-change check propagates the failure"
        );
        assert_eq!(
            split_guard_commands_checked(&dead, "echo hi; echo bye"),
            Err(ParserUnavailable),
            "the checked command split propagates the failure"
        );
        assert_eq!(
            variable_removal(&dead, "rm -rf $DIR", true).err(),
            Some(ParserUnavailable),
            "the variable scan propagates the failure"
        );
    }

    /// A worker that dies while the guard runs yields the unavailable ask
    /// instead of a skipped guard. The split and classify cases discriminate
    /// their exact step; the directory-change, script-directory and
    /// variable-scan cases share a permanently dead worker with later steps,
    /// so they prove only that a dead worker at that point ends in the ask.
    #[test]
    fn the_removal_guard_arms_fail_closed_when_the_worker_dies() {
        let healthy = ParserWorker::new(super::super::parser::spawn_parser_worker);
        let parse = |command: &str| {
            Parser::try_parse_with(&healthy, command)
                .expect("the healthy worker runs")
                .expect("the command parses")
        };
        unavailable_ask(
            removal_guard_with(&ParserWorker::new(|| None), &parse("rm -rf /"), "/tmp", &[]),
            "a dead worker yields the unavailable ask",
        );
        died_worker_ask(
            1,
            &parse("rm -rf /"),
            "a dead worker at the directory-change parse yields the unavailable ask",
        );
        died_worker_ask(2, &parse("rm -rf /"), "the command split arm yields the unavailable ask");
        died_worker_ask(3, &parse("rm -rf /"), "the classify arm yields the unavailable ask");
        died_worker_ask(
            2,
            &parse("rm -rf / $(echo hi)"),
            "a dead worker at the script directory-change check yields the unavailable ask",
        );
        died_worker_ask(
            3,
            &parse("rm -rf $DIR"),
            "a dead worker before the variable scan yields the unavailable ask",
        );
    }

    /// The parse-aborted arm still runs the variable scan: a healthy worker
    /// answers the variable ask, and a worker that dies before the scan
    /// answers the unavailable ask.
    #[test]
    fn the_aborted_parse_arm_runs_the_variable_scan() {
        let healthy = ParserWorker::new(super::super::parser::spawn_parser_worker);
        let ask = removal_guard_decision(&healthy, Ok(None), "rm -rf $DIR/*", "/tmp", &[])
            .expect("the aborted-parse arm runs the variable scan");
        assert_eq!(ask.behavior, "ask");
        assert!(
            ask.message.contains("shell variable expansion") && ask.message.contains("$DIR"),
            "the variable ask names the target: {}",
            ask.message
        );
        unavailable_ask(
            removal_guard_decision(
                &ParserWorker::new(|| None),
                Ok(None),
                "rm -rf $DIR/*",
                "/tmp",
                &[],
            ),
            "the variable scan fails closed when the worker dies before it",
        );
    }

    #[test]
    fn the_guard_split_wrappers_fail_closed_without_a_worker() {
        let dead = ParserWorker::new(|| None);
        assert_eq!(
            split_guard_commands_with(&dead, "echo hi && rm -rf /"),
            vec!["echo hi && rm -rf /".to_owned()],
            "the fallback answers the unsplit source"
        );
        assert_eq!(
            try_split_guard_commands_with(&dead, "echo hi && rm -rf /"),
            Err(ParserUnavailable),
            "the checked wrapper propagates the failure"
        );
    }

    #[test]
    fn try_split_guard_commands_fail_closed_and_the_variable_prefilter_skips_the_parse() {
        let dead = ParserWorker::new(|| None);
        assert_eq!(
            split_guard_commands_checked(&dead, "echo hi; echo bye"),
            Err(ParserUnavailable),
            "the checked split returns the failure try_split_guard_commands propagates"
        );
        assert_eq!(
            try_split_guard_commands("echo hi; echo bye").expect("the healthy worker runs"),
            vec!["echo hi".to_owned(), "echo bye".to_owned()]
        );
        assert!(
            variable_removal_guard_with(&dead, "echo hi").is_none(),
            "the prefilter returns before any parse"
        );
    }

    /// Every module-level pattern literal must compile: a bad literal would
    /// silently degrade the guard's matching to no match.
    #[test]
    fn every_pattern_literal_compiles() {
        for (name, valid) in [
            ("CIN", CIN.is_valid()),
            ("UIN", UIN.is_valid()),
            ("DIN", DIN.is_valid()),
            ("MIN", MIN.is_valid()),
            ("ABR", ABR.is_valid()),
            ("HBR", HBR.is_valid()),
            ("CBR", CBR.is_valid()),
            ("RBR", RBR.is_valid()),
            ("IBR", IBR.is_valid()),
            ("JBR", JBR.is_valid()),
            ("SET_DASH_DASH", SET_DASH_DASH.is_valid()),
            ("BRACE_EXPANSION_START", BRACE_EXPANSION_START.is_valid()),
            ("QUOTE_OR_BACKSLASH", QUOTE_OR_BACKSLASH.is_valid()),
            ("BACKSLASH_SPACE", BACKSLASH_SPACE.is_valid()),
            ("TRAILING_CLOSE_PARENS", TRAILING_CLOSE_PARENS.is_valid()),
            ("WHITESPACE", WHITESPACE.is_valid()),
            ("REDIRECT_TAIL", REDIRECT_TAIL.is_valid()),
            ("LEADING_PATH_PREFIX", LEADING_PATH_PREFIX.is_valid()),
            ("ASSIGNMENT_PREFIX", ASSIGNMENT_PREFIX.is_valid()),
            ("DOLLAR_OR_MARKER", DOLLAR_OR_MARKER.is_valid()),
            ("REDIRECT_WORD", REDIRECT_WORD.is_valid()),
            ("REDIRECT_OPERATOR", REDIRECT_OPERATOR.is_valid()),
            ("LEADING_DIGIT", LEADING_DIGIT.is_valid()),
            ("SINGLE_QUOTED_DOLLAR", SINGLE_QUOTED_DOLLAR.is_valid()),
            ("ESCAPED_LINE_BREAK", ESCAPED_LINE_BREAK.is_valid()),
            ("SIMPLE_COMMAND_SUBSTITUTION", SIMPLE_COMMAND_SUBSTITUTION.is_valid()),
            ("FRAGMENT_SEPARATOR", FRAGMENT_SEPARATOR.is_valid()),
            ("LEADING_WHITESPACE", LEADING_WHITESPACE.is_valid()),
            ("FIND_EXEC_FLAG", FIND_EXEC_FLAG.is_valid()),
            ("DOUBLE_QUOTE_ESCAPE", DOUBLE_QUOTE_ESCAPE.is_valid()),
            ("ESCAPED_SPACE", ESCAPED_SPACE.is_valid()),
            ("REDIRECT_TARGET", REDIRECT_TARGET.is_valid()),
            ("TRAILING_FIND_TERMINATOR", TRAILING_FIND_TERMINATOR.is_valid()),
            ("SINGLE_QUOTED_BODY", SINGLE_QUOTED_BODY.is_valid()),
            ("RM_WORD_INSENSITIVE", RM_WORD_INSENSITIVE.is_valid()),
            ("PRIVATE_USE", PRIVATE_USE.is_valid()),
            ("RM_WORD", RM_WORD.is_valid()),
            ("TRAILING_BRACE", TRAILING_BRACE.is_valid()),
            ("TRAILING_CLOSE", TRAILING_CLOSE.is_valid()),
            ("BACKTICK_SUBSTITUTION", BACKTICK_SUBSTITUTION.is_valid()),
            ("CMDSUB_MARKER_TAIL", CMDSUB_MARKER_TAIL.is_valid()),
            ("CMDSUB_MARKER_CAPTURE", CMDSUB_MARKER_CAPTURE.is_valid()),
            ("VARIABLE_REWRITE", VARIABLE_REWRITE.is_valid()),
            ("POSITIONAL_PARAMETER", POSITIONAL_PARAMETER.is_valid()),
            ("PATH_BASENAME", PATH_BASENAME.is_valid()),
            ("TIMEOUT_DURATION", TIMEOUT_DURATION.is_valid()),
            ("SIGNED_INTEGER", SIGNED_INTEGER.is_valid()),
            ("NEGATIVE_INTEGER", NEGATIVE_INTEGER.is_valid()),
            ("COMMAND_P_FLAG", COMMAND_P_FLAG.is_valid()),
            ("TIMEOUT_WORD", TIMEOUT_WORD.is_valid()),
            ("TIMEOUT_LONG_VALUE", TIMEOUT_LONG_VALUE.is_valid()),
            ("TIMEOUT_SHORT_VALUE", TIMEOUT_SHORT_VALUE.is_valid()),
            ("STDBUF_FLAG", STDBUF_FLAG.is_valid()),
            ("STDBUF_FLAG_ATTACHED", STDBUF_FLAG_ATTACHED.is_valid()),
            ("STDBUF_LONG_FLAG", STDBUF_LONG_FLAG.is_valid()),
        ] {
            assert!(valid, "pattern {name} compiles");
        }
    }
}
