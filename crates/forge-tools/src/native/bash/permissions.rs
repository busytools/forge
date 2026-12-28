//! The Bash permission analyzer's command-target policy (`chunk-dt8bvbsd.js`
//! `$k`, `eF`; path helpers from `chunk-zg9v04h4.js`/`chunk-vnh9hg8q.js`).
//!
//! `$k` answers "which arguments of this command name a path?", per command
//! and flag-aware. The removal policy (`eF`) uses those targets to decide
//! whether an `rm`/`rmdir` could expand onto the filesystem root, a critical
//! directory, the workspace or its parent. The `guard` module's `jOt` entry
//! calls this module.
//!
//! The host's permission engine answers the path gate through
//! [`BashPermissionsHost`]; the port's `rule_behavior` lives here as a pure
//! helper over the shared primitives rules.

use std::sync::LazyLock;

use regex::Regex;

use forge_primitives::permissions::{AllowRule, DecisionReason};

use super::{BashPermissionsHost, PathDecision, PathOperation, PathRules};

/// The name deny and ask rules must carry to cover a call: every file-editing
/// tool is matched by `Edit` rules (a `Write(...)` or `NotebookEdit(...)` rule
/// is inert, as the reference's schema warning says), and every other tool by
/// its own canonical name. Allow rules, unlike these, match the call's own
/// name: `--allowedTools Write` permits a Write, `Edit` does not.
pub fn rule_behavior(tool: &str) -> &str {
    match tool {
        "Edit" | "Write" | "NotebookEdit" | "MultiEdit" => "Edit",
        other => forge_primitives::permissions::canonical_tool_name(other),
    }
}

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

    fn captures<'t>(&self, text: &'t str) -> Option<regex::Captures<'t>> {
        self.0.as_ref()?.captures(text)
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

/// `Ybr`: the per-command description `man`-style rule text uses.
pub static COMMAND_DIRECTIONS: &[(&str, &str)] = &[
    ("cd", "change directories to"),
    ("ls", "list files in"),
    ("find", "search files in"),
    ("mkdir", "create directories in"),
    ("touch", "create or modify files in"),
    ("rm", "remove files from"),
    ("rmdir", "remove directories from"),
    ("mv", "move files to/from"),
    ("cp", "copy files to/from"),
    ("cat", "concatenate files from"),
    ("head", "read the beginning of files from"),
    ("tail", "read the end of files from"),
    ("sort", "sort contents of files from"),
    ("uniq", "filter duplicate lines from files in"),
    ("wc", "count lines/words/bytes in files from"),
    ("cut", "extract columns from files in"),
    ("paste", "merge files from"),
    ("column", "format files from"),
    ("tr", "transform text from files in"),
    ("file", "examine file types in"),
    ("stat", "read file stats from"),
    ("diff", "compare files from"),
    ("awk", "process text from files in"),
    ("gawk", "process text from files in"),
    ("mawk", "process text from files in"),
    ("nawk", "process text from files in"),
    ("strings", "extract strings from files in"),
    ("hexdump", "display hex dump of files from"),
    ("od", "display octal dump of files from"),
    ("base64", "encode/decode files from"),
    ("nl", "number lines in files from"),
    ("tac", "read files (reversed) from"),
    ("man", "read manual page files from"),
    ("rev", "read files (reversed lines) from"),
    ("fold", "wrap lines of files from"),
    ("expand", "convert tabs in files from"),
    ("unexpand", "convert spaces in files from"),
    ("fmt", "reformat files from"),
    ("comm", "compare files from"),
    ("cmp", "compare files from"),
    ("pr", "paginate files from"),
    ("numfmt", "reformat numbers in files from"),
    ("tsort", "sort files from"),
    ("grep", "search for patterns in files from"),
    ("egrep", "search for patterns in files from"),
    ("fgrep", "search for patterns in files from"),
    ("rg", "search for patterns in files from"),
    ("sed", "edit files in"),
    ("git", "access files with git from"),
    ("jq", "process JSON from files in"),
    ("sha256sum", "compute SHA-256 checksums for files in"),
    ("sha1sum", "compute SHA-1 checksums for files in"),
    ("md5sum", "compute MD5 checksums for files in"),
    ("tee", "write to files in"),
];

/// `hx`: the read/write verb of each command.
pub fn command_verb(name: &str) -> Option<&'static str> {
    Some(match name {
        "cd" | "ls" | "find" | "cat" | "head" | "tail" | "sort" | "uniq" | "wc" | "cut"
        | "paste" | "column" | "tr" | "file" | "stat" | "diff" | "awk" | "gawk" | "mawk"
        | "nawk" | "strings" | "hexdump" | "od" | "base64" | "nl" | "tac" | "man" | "rev"
        | "fold" | "expand" | "unexpand" | "fmt" | "comm" | "cmp" | "pr" | "numfmt" | "tsort"
        | "grep" | "egrep" | "fgrep" | "rg" | "git" | "jq" | "sha256sum" | "sha1sum" | "md5sum" => {
            "read"
        }
        "mkdir" | "touch" => "create",
        "rm" | "rmdir" | "mv" | "cp" | "sed" | "tee" => "write",
        _ => return None,
    })
}

/// The sed script shapes `JN` calls read-only: a pattern space print under
/// `-n`, or one pure substitution. The reference flips sed to the read verb
/// for these, so an in-tree file is admitted instead of asking as a write.
static SED_PRINT_SCRIPT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^(?:\d+|\d+,\d+)?p$"));
static SED_WRITE_FLAG: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^[gpimIM]*[1-9]?[gpimIM]*$"));
static SED_RANGE: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?:\d\s*~\s*\d|,\s*~\s*\d|\$\s*~\s*\d)"));
static SED_WRITE_AFTER_SLASH: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\\/.*[wW]"));
static SED_WRITE_WORD: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"/[^/]*\s+[wWeE]"));
/// The `-i`-bearing sed flags `sed_in_place_script` accepts.
static SED_EDIT_FLAG: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-[Er]+i$"));
/// A device fd path.
static DEV_FD_PATH: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^/dev/fd/\d+$"));
/// A proc self fd path.
static PROC_SELF_FD_PATH: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^/proc/self/fd/[0-2]$"));
/// A negative numeric flag attached to its value.
static NEGATIVE_NUMBER_FLAG: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-\d+$"));
/// The ripgrep flag that reads patterns from a file.
static RIPGREP_FILES_FLAG: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-[a-zA-Z]*f$"));
/// A `find` `-newer` comparison flag.
static FIND_NEWER_FLAG: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^-newer[acmBt][acmtB]$"));
/// The macOS `/private` alias of a critical root.
static PRIVATE_ROOT_PATH: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^/private/(etc|var|tmp|home)(/|$)"));
/// A Windows drive root.
static DRIVE_ROOT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[A-Za-z]:/?$"));
/// A Windows drive path with one segment.
static DRIVE_ONE_SEGMENT: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^[A-Za-z]:/[^/]+$"));
/// The folded macOS `/private/var` prefix.
static PRIVATE_VAR_PREFIX: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)^/private/var/"));
/// The folded macOS `/private/tmp` prefix.
static PRIVATE_TMP_PREFIX: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)^/private/tmp(/|$)"));
/// A `..` path segment.
static PARENT_SEGMENT: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(^|[\\/])\.\.([\\/]|$)"));
/// A glob character class opener.
static GLOB_CLASS_OPEN: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\[[:=.]"));
/// The leading `NAME=` of an environment prefix.
static ENV_PREFIX_NAME: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"^([A-Za-z_][A-Za-z0-9_]*)\+?="));
/// A safe `NAME=value ` environment prefix.
static ENV_PREFIX_SAFE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(r#"^[A-Za-z_][A-Za-z0-9_]*\+?=(?:"[^"$`\\]*"|'[^']*'|[A-Za-z0-9_./:+-]*)[ \t]+"#)
});

/// `JN`: a sed invocation whose flags and scripts can only read. Anything
/// the reference's checks reject stays a write; the raw words are refused
/// when they carry a substitution, which covers `bY`/`Bi` conservatively.
pub fn sed_script_is_read_only<S: AsRef<str>>(args: &[S]) -> bool {
    let words: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    if words.iter().any(|word| word.contains('$') || word.contains('`')) {
        return false;
    }
    let mut scripts: Vec<&str> = Vec::new();
    let mut flags: Vec<&str> = Vec::new();
    let mut expression = false;
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        if word == "-e" || word == "--expression" {
            let Some(value) = words.get(index + 1) else {
                return false;
            };
            scripts.push(value);
            expression = true;
            index += 2;
            continue;
        }
        if let Some(value) = word.strip_prefix("--expression=") {
            scripts.push(value);
            expression = true;
            index += 1;
            continue;
        }
        if let Some(value) = word.strip_prefix("-e=") {
            scripts.push(value);
            expression = true;
            index += 1;
            continue;
        }
        if word.starts_with('-') {
            flags.push(word);
            index += 1;
            continue;
        }
        if !expression && scripts.is_empty() {
            scripts.push(word);
            index += 1;
            continue;
        }
        break;
    }
    if scripts.is_empty() {
        return false;
    }
    // `wIt`: quiet mode, ordering flags only, every script an address/range
    // with `p`.
    let quiet = flags.iter().any(|flag| {
        *flag == "-n"
            || *flag == "--quiet"
            || *flag == "--silent"
            || (!flag.starts_with("--") && flag.contains('n'))
    });
    let ordering = [
        "-n",
        "--quiet",
        "--silent",
        "-E",
        "--regexp-extended",
        "-r",
        "-z",
        "--zero-terminated",
        "--posix",
    ];
    let quiet_only = quiet && flags.iter().all(|flag| ordering.contains(flag));
    let prints_only = scripts
        .iter()
        .all(|script| script.split(';').all(|segment| SED_PRINT_SCRIPT.is_match(segment.trim())));
    if quiet_only && prints_only && scripts.iter().all(|script| !sed_script_writes(script)) {
        return true;
    }
    // `EIt`: exactly one pure substitution with ordering flags only.
    let ordering_only =
        flags.iter().all(|flag| matches!(*flag, "-E" | "--regexp-extended" | "-r" | "--posix"));
    if ordering_only && scripts.len() == 1 {
        let script = scripts[0].trim();
        if let Some(body) = script.strip_prefix('s') {
            let mut parts: Vec<&str> = Vec::new();
            let mut start = 0;
            let mut escaped = false;
            for (at, character) in body.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                match character {
                    '\\' => escaped = true,
                    '/' => {
                        parts.push(&body[start..at]);
                        start = at + 1;
                    }
                    _ => {}
                }
            }
            parts.push(&body[start..]);
            if parts.len() == 3
                && SED_WRITE_FLAG.is_match(parts[2])
                && !script.contains(';')
                && !sed_script_writes(script)
            {
                return true;
            }
        }
    }
    false
}

/// `CIt`: a sed script that may reach a file write or a runtime command.
fn sed_script_writes(script: &str) -> bool {
    let script = script.trim();
    if script.is_empty() {
        return false;
    }
    if !script.is_ascii() {
        return true;
    }
    if script.contains('{')
        || script.contains('}')
        || script.contains('\n')
        || script.contains('\r')
    {
        return true;
    }
    if let Some(at) = script.find('#')
        && (at == 0 || !script[..at].ends_with('s'))
    {
        return true;
    }
    if script.starts_with('!') {
        return true;
    }
    for marker in ["/!", "0!", "1!", "2!", "3!", "4!", "5!", "6!", "7!", "8!", "9!", "$!"] {
        if script.contains(marker) {
            return true;
        }
    }
    if SED_RANGE.is_match(script) {
        return true;
    }
    if script.starts_with(',') || script.contains(",+") || script.contains(",-") {
        return true;
    }
    if script.contains("s\\") {
        return true;
    }
    for marker in ["\\|", "\\#", "\\%", "\\@"] {
        if script.contains(marker) {
            return true;
        }
    }
    if SED_WRITE_AFTER_SLASH.is_match(script) || SED_WRITE_WORD.is_match(script) {
        return true;
    }
    if script.starts_with("s/") {
        let slashes = script.matches('/').count();
        if slashes != 3 {
            return true;
        }
    }
    // `w`/`e` commands with a file or program target, the substitution-flag
    // write and execute forms, and a `y` script carrying one.
    if Regex::new(
        r"^[wW]\s*\S|^[0-9]+\s*[wW]\s*\S|^\$\s*[wW]\s*\S|^/[^/]*/[IMim]*\s*[wW]\s*\S|^[0-9]+,[0-9]+\s*[wW]\s*\S|^[0-9]+,\$\s*[wW]\s*\S|^/[^/]*/[IMim]*,\s*/[^/]*/[IMim]*\s*[wW]\s*\S",
    )
    .is_ok_and(|pattern| pattern.is_match(script))
        || Regex::new(
            r"^e|^[0-9]+\s*e|^\$\s*e|^/[^/]*/[IMim]*\s*e|^[0-9]+,[0-9]+\s*e|^[0-9]+,\$\s*e|^/[^/]*/[IMim]*,\s*/[^/]*/[IMim]*\s*e",
        )
        .is_ok_and(|pattern| pattern.is_match(script))
    {
        return true;
    }
    if let Some(flags) = sed_substitution_tail(script)
        && (flags.contains('w')
            || flags.contains('W')
            || flags.contains('e')
            || flags.contains('E'))
    {
        return true;
    }
    Regex::new(r"y([^\\\n])").is_ok_and(|pattern| pattern.is_match(script))
        && script.contains(['w', 'W', 'e', 'E'])
}

/// The trailing flags of a substitution script when its shape is
/// `s<delim>...<delim>...<delim><flags>`; `None` otherwise. Mirrors the
/// reference `CIt` matcher `/^s([^\\\n]).*?\1.*?\1(.*?)$/`.
fn sed_substitution_tail(script: &str) -> Option<&str> {
    let mut chars = script.chars();
    if chars.next() != Some('s') {
        return None;
    }
    let delimiter = chars.next()?;
    if delimiter == '\\' || delimiter == '\n' {
        return None;
    }
    let mut rest = &script["s".len() + delimiter.len_utf8()..];
    rest = rest.split_once(delimiter)?.1;
    rest = rest.split_once(delimiter)?.1;
    Some(rest)
}

/// `DIt`: every flag is either a long option in `allowed`, a short option in
/// `allowed`, or a combined short flag whose letters are all allowed.
fn sed_flags_allowed(flags: &[&str], allowed: &[&str]) -> bool {
    for flag in flags {
        if flag.starts_with('-') && !flag.starts_with("--") && flag.chars().count() > 2 {
            for character in flag.chars().skip(1) {
                let short = format!("-{character}");
                if !allowed.contains(&short.as_str()) {
                    return false;
                }
            }
        } else if !allowed.contains(flag) {
            return false;
        }
    }
    true
}

/// `EIt`: exactly one pure substitution script with ordering flags only,
/// admitted when the command has no file operand or file writes are allowed.
fn sed_pure_substitution(script: &str) -> bool {
    let script = script.trim();
    let Some(body) = script.strip_prefix("s/") else {
        return false;
    };
    if body.contains('\n') {
        return false;
    }
    let chars: Vec<char> = body.chars().collect();
    let mut slashes = 0usize;
    let mut last_slash = 0usize;
    let mut at = 0usize;
    while at < chars.len() {
        match chars[at] {
            '\\' => {
                at += 2;
                continue;
            }
            '/' => {
                slashes += 1;
                last_slash = at;
            }
            _ => {}
        }
        at += 1;
    }
    if slashes != 2 {
        return false;
    }
    let mut digit = false;
    for character in chars[last_slash + 1..].iter().copied() {
        match character {
            'g' | 'p' | 'i' | 'm' | 'I' | 'M' => {}
            '1'..='9' if !digit => digit = true,
            _ => return false,
        }
    }
    true
}

/// `Sbr`'s in-place script: the suffix or script word following `-i`, or
/// `Multiple` for more than one in-place flag.
enum SedInPlace<'a> {
    None,
    Multiple,
    Script(&'a str),
}

fn sed_in_place_script<'a>(words: &[&'a str]) -> SedInPlace<'a> {
    let mut found = Vec::new();
    for (index, word) in words.iter().enumerate() {
        if *word == "-i" || SED_EDIT_FLAG.is_match(word) {
            found.push(index);
        }
    }
    if found.is_empty() {
        return SedInPlace::None;
    }
    if found.len() > 1 {
        return SedInPlace::Multiple;
    }
    let at = found[0];
    let Some(suffix) = words.get(at + 1) else {
        return SedInPlace::None;
    };
    if suffix.is_empty() || suffix.starts_with('.') || suffix.starts_with('-') {
        return SedInPlace::None;
    }
    for word in &words[at + 2..] {
        if *word == "-e" || *word == "--expression" {
            return words.get(at + 3).map_or(SedInPlace::None, |script| SedInPlace::Script(script));
        }
        if let Some(script) = word.strip_prefix("--expression=") {
            return SedInPlace::Script(script);
        }
        if word.starts_with('-') {
            continue;
        }
        return SedInPlace::Script(word);
    }
    SedInPlace::None
}

/// `JN`: whether a sed invocation is read-only, with the reference's
/// `allowFileWrites` option (accept-edits admits in-place edits). `args` are
/// the tokenized arguments after `sed`.
pub fn sed_reads_only<S: AsRef<str>>(args: &[S], allow_file_writes: bool) -> bool {
    let words: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    if words.is_empty() {
        return false;
    }
    if words.iter().any(|word| {
        word.starts_with("-ew")
            || word.starts_with("-eW")
            || word.starts_with("-ee")
            || word.starts_with("-we")
            || word.starts_with("-wE")
            || dynamic_value(word)
    }) {
        return false;
    }
    let mut scripts: Vec<&str> = Vec::new();
    let mut explicit = false;
    let mut bare_script = false;
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        if word == "-e" || word == "--expression" {
            explicit = true;
            if let Some(value) = words.get(index + 1) {
                scripts.push(value);
                index += 1;
            }
            index += 1;
            continue;
        }
        if let Some(value) = word.strip_prefix("--expression=") {
            explicit = true;
            scripts.push(value);
            index += 1;
            continue;
        }
        if let Some(value) = word.strip_prefix("-e=") {
            explicit = true;
            scripts.push(value);
            index += 1;
            continue;
        }
        if word.starts_with('-') {
            index += 1;
            continue;
        }
        if !explicit && !bare_script {
            scripts.push(word);
            bare_script = true;
            index += 1;
            continue;
        }
        break;
    }
    // `_br`: whether a file operand follows the script or an explicit `-e`.
    let file_operand = {
        let mut operands = 0usize;
        let mut seen_expression = false;
        let mut at = 0usize;
        let mut found = false;
        while at < words.len() {
            let word = words[at];
            if (word == "-e" || word == "--expression") && at + 1 < words.len() {
                seen_expression = true;
                at += 2;
                continue;
            }
            if word.starts_with("--expression=") || word.starts_with("-e=") {
                seen_expression = true;
                at += 1;
                continue;
            }
            if word.starts_with('-') {
                at += 1;
                continue;
            }
            operands += 1;
            if seen_expression || operands > 1 {
                found = true;
                break;
            }
            at += 1;
        }
        found
    };
    let flags: Vec<&str> =
        words.iter().copied().filter(|word| word.starts_with('-') && *word != "--").collect();
    let quiet_allowed = [
        "-n",
        "--quiet",
        "--silent",
        "-E",
        "--regexp-extended",
        "-r",
        "-z",
        "--zero-terminated",
        "--posix",
    ];
    let quiet_print = sed_flags_allowed(&flags, &quiet_allowed)
        && flags.iter().any(|flag| {
            *flag == "-n"
                || *flag == "--quiet"
                || *flag == "--silent"
                || (flag.starts_with('-') && !flag.starts_with("--") && flag.contains('n'))
        })
        && !scripts.is_empty()
        && scripts
            .iter()
            .all(|script| script.split(';').all(|part| SED_PRINT_SCRIPT.is_match(part.trim())));
    let mut substitution_allowed = vec!["-E", "--regexp-extended", "-r", "--posix"];
    if allow_file_writes {
        substitution_allowed.push("-i");
        substitution_allowed.push("--in-place");
    }
    let substitution_only = (allow_file_writes || !file_operand)
        && sed_flags_allowed(&flags, &substitution_allowed)
        && scripts.len() == 1
        && scripts.first().is_some_and(|script| sed_pure_substitution(script));
    if !quiet_print && !substitution_only {
        return false;
    }
    if substitution_only && scripts.iter().any(|script| script.contains(';')) {
        return false;
    }
    if scripts.iter().any(|script| sed_script_writes(script)) {
        return false;
    }
    let in_place = match sed_in_place_script(&words) {
        SedInPlace::None => return true,
        SedInPlace::Multiple => return false,
        SedInPlace::Script(script) => script,
    };
    if sed_script_writes(in_place) {
        return false;
    }
    let trimmed = in_place.trim_start();
    for pattern in [
        r"^[sy][^a-zA-Z0-9]",
        r"^[\\$:={]",
        r"^[0-9]+[ \t]*[,!~=aAcCdDegGhHiIlnNpPqQrRsStTwWxyz]",
        r"^[aAcCdDgGhHiIlnNpPqQtTwWxz=]([\s\\;]|$)",
        r"^[rR]([\s\\;/]|\.{1,2}\/|$)",
        r"^\/(?:[^/\\]|\\.)*\/[IMim]*[ \t]*([aAcCdDgGhHiIlnNpPqQtTwWxz=]([\s\\;]|$)|[rR]([\s\\;/]|\.{1,2}\/|$)|[sy][^a-zA-Z0-9]|[,!~])",
    ] {
        if Regex::new(pattern).is_ok_and(|regex| regex.is_match(trimmed)) {
            return false;
        }
    }
    let mut stripped = trimmed;
    loop {
        if let Some(rest) = stripped.strip_prefix("./") {
            stripped = rest;
        } else if let Some(rest) = stripped.strip_prefix("../") {
            stripped = rest;
        } else {
            break;
        }
    }
    !(trimmed.contains(';')
        || trimmed.contains('[')
        || trimmed.contains('\\')
        || stripped.contains(".."))
}

/// `Gbr`: the device paths a `tee` target ignores.
static GBR: LazyLock<std::collections::HashSet<&'static str>> =
    LazyLock::new(|| ["/dev/null", "/dev/stdout", "/dev/stderr", "/dev/tty"].into_iter().collect());
/// `Kbr`: the `git` options that take a value.
static KBR: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "-C",
        "-c",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--super-prefix",
        "--config-env",
        "--attr-source",
        "--shallow-file",
    ]
    .into_iter()
    .collect()
});
/// `Vbr`: the `git grep` options that take a value.
static VBR: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
    [
        "-e",
        "--regexp",
        "-f",
        "--file",
        "-A",
        "--after-context",
        "-B",
        "--before-context",
        "-C",
        "--context",
        "-m",
        "--max-count",
        "--max-depth",
        "--threads",
    ]
    .into_iter()
    .collect()
});

/// `Sc`: positional arguments, skipping leading flags.
fn positionals(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut ended = false;
    let mut started = false;
    for arg in args {
        if ended || started {
            out.push(arg.clone());
        } else if arg == "--" {
            ended = true;
        } else if arg == "-" || !arg.starts_with('-') {
            out.push(arg.clone());
            started = true;
        }
    }
    out
}

/// `qbr`: the argument list with device paths filtered out.
fn without_devices(args: Vec<String>) -> Vec<String> {
    args.into_iter().filter(|arg| !GBR.contains(arg.as_str())).collect()
}

/// `U`: the distinct values, in first-seen order.
pub(crate) fn unique(values: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

/// `z`: count the values a predicate accepts.
pub(crate) fn count_if<F: Fn(&String) -> bool>(values: &[String], predicate: F) -> usize {
    values.iter().filter(|value| predicate(value)).count()
}

/// `cMe`: a device path the policy treats as not-a-file.
fn is_device(path: &str) -> bool {
    ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr", "/dev/tty"].contains(&path)
        || DEV_FD_PATH.is_match(path)
        || PROC_SELF_FD_PATH.is_match(path)
}

/// `JIt`: join a path fragment.
fn join_path(base: &str, name: &str) -> String {
    if base.is_empty() {
        return name.to_owned();
    }
    format!("{}/{}", base.trim_end_matches('/'), name)
}

/// `oMe`: the value attached to a short option in a token.
fn attached_value(token: &str, names: &[&str]) -> Option<String> {
    if !token.starts_with('-') {
        return None;
    }
    if let Some(equals) = token.find('=') {
        let head = &token[..equals];
        if names.contains(&head) {
            return Some(token[equals + 1..].to_owned());
        }
        return None;
    }
    for name in names {
        if name.len() == 2 && name.starts_with('-') && token.starts_with(name) && token != *name {
            return Some(token[2..].to_owned());
        }
    }
    None
}

/// `rOt`: split argv into leading options and the first operand.
fn split_options(args: &[String]) -> (usize, Vec<(String, Option<String>)>) {
    let mut index = 0;
    let mut options = Vec::new();
    while index < args.len() && args[index].starts_with('-') {
        let option = args[index].clone();
        index += 1;
        if KBR.contains(option.as_str()) && index < args.len() {
            options.push((option, Some(args[index].clone())));
            index += 1;
        } else {
            options.push((option, None));
        }
    }
    (index, options)
}

/// A flag table for `My`.
struct FlagTable<'a> {
    boolean_short: &'a str,
    valued_short: &'a str,
    attached_short: Option<&'a str>,
    boolean_long: &'a [&'a str],
    valued_long: &'a [&'a str],
    attached_long: Option<&'a [&'a str]>,
}

/// `My`'s flag classifier.
fn flag_kind(table: &FlagTable<'_>, token: &str) -> &'static str {
    if let Some(long) = token.strip_prefix("--") {
        if long.contains('=') {
            return "attached";
        }
        if table.boolean_long.contains(&token) {
            return "boolean";
        }
        if table.attached_long.is_some_and(|values| values.contains(&token)) {
            return "attached";
        }
        return if table.valued_long.contains(&token) { "valued" } else { "unknown" };
    }
    if NEGATIVE_NUMBER_FLAG.is_match(token) {
        return "attached";
    }
    for (index, c) in token.chars().enumerate().skip(1) {
        if table.boolean_short.contains(c) {
            continue;
        }
        if table.attached_short.is_some_and(|values| values.contains(c)) {
            return "attached";
        }
        if !table.valued_short.contains(c) {
            return "unknown";
        }
        let last = index + 1 == token.chars().count();
        return if last { "valued" } else { "attached" };
    }
    "boolean"
}

/// `My`: flag-aware positional arguments.
fn flag_positionals(table: &FlagTable<'_>, args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut ended = false;
    let mut started = false;
    let mut parsing = true;
    let mut index = 0;
    while index < args.len() {
        let token = &args[index];
        index += 1;
        if ended || started {
            out.push(token.clone());
            continue;
        }
        if token == "--" {
            ended = true;
            continue;
        }
        if token != "-" && token.starts_with('-') {
            if !parsing {
                continue;
            }
            match flag_kind(table, token) {
                "valued" => index += 1,
                "unknown" => parsing = false,
                _ => {}
            }
            continue;
        }
        out.push(token.clone());
        started = true;
    }
    out
}

/// `rMe`: a grep-family command's path operands.
fn ripgrep_operands(args: &[String], valued: &std::collections::HashSet<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut separator = false;
    let mut pattern_seen = false;
    let mut seen_operand = false;
    let mut index = 0;
    while index < args.len() {
        let token = &args[index];
        index += 1;
        if !separator && !seen_operand && token == "--" {
            separator = true;
            continue;
        }
        if !separator && !seen_operand && token != "-" && token.starts_with('-') {
            let equals = token.find('=');
            let head = match equals {
                Some(at) => &token[..at],
                None => token.as_str(),
            };
            if ["-e", "--regexp", "-f", "--file"].contains(&head) {
                pattern_seen = true;
                if head == "-f" || head == "--file" {
                    let value = if let Some(at) = equals {
                        Some(token[at + 1..].to_owned())
                    } else {
                        args.get(index).cloned()
                    };
                    if let Some(value) = value {
                        out.push(value);
                    }
                }
            }
            if RIPGREP_FILES_FLAG.is_match(head)
                && head != "-f"
                && equals.is_none()
                && args.get(index).is_some()
            {
                pattern_seen = true;
                out.push(args[index].clone());
                index += 1;
                continue;
            }
            if ["--exclude-from", "--include-from", "--ignore-file"].contains(&head) {
                let value = if let Some(at) = equals {
                    Some(token[at + 1..].to_owned())
                } else {
                    args.get(index).cloned()
                };
                if let Some(value) = value {
                    out.push(value);
                }
                if equals.is_none() {
                    index += 1;
                }
                continue;
            }
            if equals.is_none() {
                if let Some(value) = attached_value(token, &["-f", "--file"]) {
                    pattern_seen = true;
                    out.push(value);
                    continue;
                }
                if token.len() > 2 && token.starts_with("-e") {
                    pattern_seen = true;
                    continue;
                }
            }
            if valued.contains(head) && equals.is_none() {
                index += 1;
            }
            continue;
        }
        if seen_operand
            && !separator
            && let Some(value) = attached_value(token, &["-f", "--file"])
        {
            out.push(value);
        }
        seen_operand = true;
        if !pattern_seen {
            pattern_seen = true;
            continue;
        }
        out.push(token.clone());
    }
    if out.is_empty() { Vec::new() } else { out }
}

/// `rre`: an awk invocation's file operands. The program-file flags (`-f`,
/// `--file`, `-E`, `--exec`) consume their operand without adding it: the
/// read block treats the program source as inline code, not a read target.
fn awk_operands(args: &[String]) -> Vec<String> {
    let mut valued = std::collections::HashSet::new();
    for name in ["-F", "--field-separator", "-v", "--assign", "-e", "--source"] {
        valued.insert(name);
    }
    let mut program_files = std::collections::HashSet::new();
    for name in ["-f", "--file", "-E", "--exec"] {
        program_files.insert(name);
    }
    let mut out = Vec::new();
    let mut separator = false;
    let mut script_seen = false;
    let mut seen_operand = false;
    let mut index = 0;
    while index < args.len() {
        let token = &args[index];
        index += 1;
        if !separator && !seen_operand && token == "--" {
            separator = true;
            continue;
        }
        if !separator && !seen_operand && token != "-" && token.starts_with('-') {
            let equals = token.find('=');
            let head = match equals {
                Some(at) => &token[..at],
                None => token.as_str(),
            };
            if valued.contains(head) {
                if head == "-e" || head == "--source" {
                    script_seen = true;
                }
                if equals.is_none() {
                    index += 1;
                }
                continue;
            }
            if program_files.contains(head) {
                script_seen = true;
                if equals.is_none() {
                    index += 1;
                }
                continue;
            }
            if attached_value(token, &["-f", "--file", "-E", "--exec"]).is_some() {
                script_seen = true;
                continue;
            }
            continue;
        }
        if seen_operand
            && !separator
            && attached_value(token, &["-f", "--file", "-E", "--exec"]).is_some()
        {
            continue;
        }
        seen_operand = true;
        if !script_seen {
            script_seen = true;
            continue;
        }
        out.push(token.clone());
    }
    out
}

/// `tMe`: a grep-family invocation's file operands.
fn grep_operands(args: &[String]) -> Vec<String> {
    let mut valued = std::collections::HashSet::new();
    for name in [
        "-e",
        "--regexp",
        "-f",
        "--file",
        "--exclude",
        "--include",
        "--exclude-dir",
        "--include-dir",
        "-m",
        "--max-count",
        "-A",
        "--after-context",
        "-B",
        "--before-context",
        "-C",
        "--context",
    ] {
        valued.insert(name);
    }
    let operands = ripgrep_operands(args, &valued);
    if operands.is_empty()
        && args.iter().any(|arg| ["-r", "-R", "--recursive"].contains(&arg.as_str()))
    {
        return vec![".".to_owned()];
    }
    operands
}

/// `rre`: the awk-family entry.
fn awk_targets(args: &[String]) -> Vec<String> {
    awk_operands(args)
}

/// `$k`: the path arguments of one command invocation.
pub(crate) fn command_targets(name: &str, args: &[String]) -> Option<Vec<String>> {
    let targets = match name {
        "cd" => {
            let found = positionals(args);
            if found.is_empty() {
                if args.last().map(String::as_str) == Some("-") {
                    vec!["-".to_owned()]
                } else {
                    vec![home_dir()]
                }
            } else {
                vec![found[0].clone()]
            }
        }
        "ls" => {
            let found = positionals(args);
            if found.is_empty() { vec![".".to_owned()] } else { found }
        }
        "find" => {
            let value_options = [
                "-newer",
                "-anewer",
                "-cnewer",
                "-mnewer",
                "-samefile",
                "-path",
                "-wholename",
                "-ilname",
                "-lname",
                "-ipath",
                "-iwholename",
            ];
            let newer = &FIND_NEWER_FLAG;
            let mut out = Vec::new();
            let mut saw_flag = false;
            let mut after_separator = false;
            let mut index = 0;
            while index < args.len() {
                let token = &args[index];
                index += 1;
                if token.is_empty() {
                    continue;
                }
                if after_separator {
                    out.push(token.clone());
                    continue;
                }
                if token == "--" {
                    after_separator = true;
                    continue;
                }
                if token.starts_with('-') {
                    if ["-H", "-L", "-P"].contains(&token.as_str()) {
                        continue;
                    }
                    saw_flag = true;
                    if (value_options.contains(&token.as_str()) || newer.is_match(token))
                        && let Some(value) = args.get(index)
                    {
                        out.push(value.clone());
                        index += 1;
                    }
                    continue;
                }
                if !saw_flag {
                    out.push(token.clone());
                }
            }
            if out.is_empty() { vec![".".to_owned()] } else { out }
        }
        "mkdir" | "touch" | "rm" | "rmdir" | "mv" | "cp" | "cat" | "head" | "tail" | "sort"
        | "uniq" | "wc" | "file" | "stat" | "diff" | "strings" | "hexdump" | "od" | "base64"
        | "nl" | "sha256sum" | "sha1sum" | "md5sum" | "rev" | "tsort" => positionals(args),
        "cut" => flag_positionals(
            &FlagTable {
                boolean_short: "nswz",
                valued_short: "bcdf",
                attached_short: None,
                boolean_long: &["--complement", "--only-delimited", "--zero-terminated"],
                valued_long: &[
                    "--bytes",
                    "--characters",
                    "--delimiter",
                    "--fields",
                    "--output-delimiter",
                ],
                attached_long: None,
            },
            args,
        ),
        "paste" => flag_positionals(
            &FlagTable {
                boolean_short: "sz",
                valued_short: "d",
                attached_short: None,
                boolean_long: &["--serial", "--zero-terminated"],
                valued_long: &["--delimiters"],
                attached_long: None,
            },
            args,
        ),
        "column" => flag_positionals(
            &FlagTable {
                boolean_short: "txdemLJhV",
                valued_short: "cosNOClEHRTWrip",
                attached_short: None,
                boolean_long: &[
                    "--table",
                    "--fillrows",
                    "--table-noheadings",
                    "--table-header-repeat",
                    "--table-maxout",
                    "--keep-empty-lines",
                    "--json",
                ],
                valued_long: &[
                    "--separator",
                    "--output-separator",
                    "--output-width",
                    "--table-name",
                    "--table-order",
                    "--table-column",
                    "--table-columns",
                    "--table-columns-limit",
                    "--table-noextreme",
                    "--table-hide",
                    "--table-right",
                    "--table-truncate",
                    "--table-wrap",
                    "--tree",
                    "--tree-id",
                    "--tree-parent",
                ],
                attached_long: None,
            },
            args,
        ),
        "awk" | "gawk" | "mawk" | "nawk" => awk_targets(args),
        "tee" => without_devices(positionals(args)),
        "tr" => {
            let delete = args.iter().any(|arg| {
                arg == "-d" || arg == "--delete" || (arg.starts_with('-') && arg.contains('d'))
            });
            let found = positionals(args);
            found[(if delete { 1 } else { 2 }).min(found.len())..].to_vec()
        }
        "grep" | "egrep" | "fgrep" => grep_operands(args),
        "tac" => flag_positionals(
            &FlagTable {
                boolean_short: "br",
                valued_short: "s",
                attached_short: None,
                boolean_long: &["--before", "--regex"],
                valued_long: &["--separator"],
                attached_long: None,
            },
            args,
        ),
        "fold" => flag_positionals(
            &FlagTable {
                boolean_short: "bs",
                valued_short: "w",
                attached_short: None,
                boolean_long: &["--bytes", "--spaces"],
                valued_long: &["--width"],
                attached_long: None,
            },
            args,
        ),
        "expand" => flag_positionals(
            &FlagTable {
                boolean_short: "i",
                valued_short: "t",
                attached_short: None,
                boolean_long: &["--initial"],
                valued_long: &["--tabs"],
                attached_long: None,
            },
            args,
        ),
        "unexpand" => flag_positionals(
            &FlagTable {
                boolean_short: "af",
                valued_short: "t",
                attached_short: None,
                boolean_long: &["--all", "--first-only"],
                valued_long: &["--tabs"],
                attached_long: None,
            },
            args,
        ),
        "fmt" => flag_positionals(
            &FlagTable {
                boolean_short: "csumn",
                valued_short: "wgdl",
                attached_short: None,
                boolean_long: &[
                    "--crown-margin",
                    "--split-only",
                    "--tagged-paragraph",
                    "--uniform-spacing",
                ],
                valued_long: &["--width", "--goal", "--prefix"],
                attached_long: None,
            },
            args,
        ),
        "comm" => flag_positionals(
            &FlagTable {
                boolean_short: "123iz",
                valued_short: "",
                attached_short: None,
                boolean_long: &["--check-order", "--nocheck-order", "--total", "--zero-terminated"],
                valued_long: &["--output-delimiter"],
                attached_long: None,
            },
            args,
        ),
        "cmp" => flag_positionals(
            &FlagTable {
                boolean_short: "blsvxzh",
                valued_short: "",
                attached_short: None,
                boolean_long: &["--print-bytes", "--verbose", "--quiet", "--silent"],
                valued_long: &["--ignore-initial", "--bytes"],
                attached_long: None,
            },
            args,
        ),
        "pr" => flag_positionals(
            &FlagTable {
                boolean_short: "acdFfJmprtTv",
                valued_short: "hlwWoND",
                attached_short: Some("einsS"),
                boolean_long: &[
                    "--across",
                    "--show-control-chars",
                    "--double-space",
                    "--form-feed",
                    "--join-lines",
                    "--merge",
                    "--no-file-warnings",
                    "--omit-header",
                    "--omit-pagination",
                    "--show-nonprinting",
                ],
                valued_long: &[
                    "--header",
                    "--length",
                    "--width",
                    "--page-width",
                    "--indent",
                    "--first-line-number",
                    "--date-format",
                    "--columns",
                ],
                attached_long: Some(&[
                    "--expand-tabs",
                    "--output-tabs",
                    "--number-lines",
                    "--separator",
                    "--sep-string",
                ]),
            },
            args,
        ),
        "numfmt" => flag_positionals(
            &FlagTable {
                boolean_short: "z",
                valued_short: "d",
                attached_short: None,
                boolean_long: &["--grouping", "--zero-terminated", "--debug"],
                valued_long: &[
                    "--from",
                    "--to",
                    "--from-unit",
                    "--to-unit",
                    "--format",
                    "--padding",
                    "--delimiter",
                    "--field",
                    "--round",
                    "--suffix",
                    "--invalid",
                ],
                attached_long: Some(&["--header"]),
            },
            args,
        ),
        "man" => {
            let local_file = args.iter().any(|arg| {
                arg == "--local-file"
                    || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('l'))
            });
            let mut out = Vec::new();
            for (index, token) in args.iter().enumerate() {
                if index > 0 && (args[index - 1] == "-C" || args[index - 1] == "--config-file") {
                    out.push(token.clone());
                    continue;
                }
                let slash = token.find(['\\', '~', '/']);
                let values: Vec<String> = if token.starts_with('-') {
                    let mut joined: Vec<String> = Vec::new();
                    if let Some(equals) = token.find('=') {
                        joined.push(token[equals + 1..].to_owned());
                    }
                    if token.len() > 2 && !token.starts_with("--") {
                        joined.push(token[2..].to_owned());
                    }
                    if let Some(at) = slash
                        && at > 0
                    {
                        joined.push(token[at..].to_owned());
                    }
                    unique(joined)
                } else {
                    vec![token.clone()]
                };
                let filtered: Vec<String> = values
                    .into_iter()
                    .filter(|value| {
                        !value.is_empty()
                            && (local_file
                                || value.contains('\\')
                                || value.contains('/')
                                || value.starts_with('~')
                                || value.starts_with('.'))
                    })
                    .collect();
                out.extend(filtered);
            }
            out
        }
        "rg" => {
            let mut valued = std::collections::HashSet::new();
            for name in [
                "-e",
                "--regexp",
                "-f",
                "--file",
                "-t",
                "--type",
                "-T",
                "--type-not",
                "-g",
                "--glob",
                "-m",
                "--max-count",
                "--max-depth",
                "-r",
                "--replace",
                "-A",
                "--after-context",
                "-B",
                "--before-context",
                "-C",
                "--context",
            ] {
                valued.insert(name);
            }
            let found = ripgrep_operands(args, &valued);
            if found.is_empty() { vec![".".to_owned()] } else { found }
        }
        "sed" => {
            let mut out = Vec::new();
            let mut skip_next = false;
            let mut script_seen = false;
            let mut separator = false;
            let mut operand_seen = false;
            let mut index = 0;
            while index < args.len() {
                if skip_next {
                    skip_next = false;
                    index += 1;
                    continue;
                }
                let token = &args[index];
                index += 1;
                if token.is_empty() {
                    continue;
                }
                if !separator && !operand_seen && token == "--" {
                    separator = true;
                    continue;
                }
                if !separator && !operand_seen && token != "-" && token.starts_with('-') {
                    if ["-f", "--file"].contains(&token.as_str()) {
                        if let Some(value) = args.get(index) {
                            out.push(value.clone());
                            skip_next = true;
                            script_seen = true;
                        }
                    } else if ["-e", "--expression"].contains(&token.as_str()) {
                        skip_next = true;
                        script_seen = true;
                    } else if token.contains('e') || token.contains('f') {
                        script_seen = true;
                    }
                    continue;
                }
                operand_seen = true;
                if !script_seen {
                    script_seen = true;
                    continue;
                }
                out.push(token.clone());
            }
            out
        }
        "jq" => {
            let mut out = Vec::new();
            let mut valued = std::collections::HashSet::new();
            for name in [
                "-e",
                "--expression",
                "--arg",
                "--argjson",
                "--args",
                "--jsonargs",
                "-L",
                "--library-path",
                "--indent",
                "--tab",
            ] {
                valued.insert(name);
            }
            let mut script_seen = false;
            let mut separator = false;
            let mut index = 0;
            while index < args.len() {
                let token = &args[index];
                index += 1;
                if !separator && token == "--" {
                    separator = true;
                    continue;
                }
                if !separator && token.starts_with('-') {
                    let equals = token.find('=');
                    let head = match equals {
                        Some(at) => &token[..at],
                        None => token.as_str(),
                    };
                    if ["-e", "--expression"].contains(&head) {
                        script_seen = true;
                    }
                    if ["-f", "--from-file"].contains(&head) {
                        script_seen = true;
                        if let Some(at) = equals {
                            out.push(token[at + 1..].to_owned());
                        } else if let Some(value) = args.get(index) {
                            out.push(value.clone());
                            index += 1;
                        }
                        continue;
                    }
                    if ["--slurpfile", "--rawfile"].contains(&head) {
                        if let Some(value) = args.get(index + 1) {
                            out.push(value.clone());
                        }
                        index += 2;
                        continue;
                    }
                    if valued.contains(head) && equals.is_none() {
                        index += 1;
                    }
                    continue;
                }
                if !script_seen {
                    script_seen = true;
                    continue;
                }
                out.push(token.clone());
            }
            out
        }
        "git" => {
            let mut work_tree = String::new();
            let update = |value: &str, work_tree: &mut String| {
                if is_absolute(value) || value.starts_with('~') {
                    value.clone_into(work_tree);
                } else {
                    *work_tree = join_path(work_tree, value);
                }
            };
            let (index, options) = split_options(args);
            for (option, value) in &options {
                if let Some(rest) = option.strip_prefix("--work-tree=") {
                    update(rest, &mut work_tree);
                } else if let Some(value) = value
                    && (option == "-C" || option == "--work-tree")
                {
                    update(value, &mut work_tree);
                }
            }
            let resolve = |value: &str, work_tree: &str| -> String {
                let expanded = tilde_expand(value);
                if work_tree.is_empty() || is_absolute(&expanded) || value.starts_with('~') {
                    value.to_owned()
                } else {
                    join_path(work_tree, value)
                }
            };
            let rest = &args[(index + 1).min(args.len())..];
            if args.get(index).map(String::as_str) == Some("grep") {
                let operands = ripgrep_operands(rest, &VBR);
                if operands.is_empty() {
                    return Some(vec![if work_tree.is_empty() {
                        ".".to_owned()
                    } else {
                        work_tree.clone()
                    }]);
                }
                return Some(operands.iter().map(|value| resolve(value, &work_tree)).collect());
            }
            if args.get(index).map(String::as_str) != Some("diff") {
                return Some(Vec::new());
            }
            let mut out = Vec::new();
            let mut after_separator = false;
            for token in rest {
                if !after_separator && token == "--" {
                    after_separator = true;
                } else if after_separator || token == "-" || !token.starts_with('-') {
                    let value = resolve(token, &work_tree);
                    if !is_device(&value) {
                        out.push(value);
                    }
                }
            }
            out
        }
        _ => return None,
    };
    Some(targets)
}

/// `vbr`: the home directory.
pub fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// `cd`: expand a leading tilde.
fn tilde_expand(value: &str) -> String {
    if value == "~" {
        return home_dir();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return join_path(&home_dir(), rest);
    }
    value.to_owned()
}

/// `Fy`: is the path absolute?
fn is_absolute(value: &str) -> bool {
    std::path::Path::new(value).is_absolute()
}

/// `Io`'s resolved path: the canonical target when it exists, else the
/// lexically normalized absolute path.
fn resolved_path(cwd: &str, value: &str) -> String {
    let candidate = if is_absolute(value) {
        std::path::PathBuf::from(value)
    } else {
        std::path::Path::new(cwd).join(value)
    };
    match candidate.canonicalize() {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(_) => lexical_normalize(&candidate),
    }
}

/// A lexical `.`/`..` normalization for a path that does not resolve.
fn lexical_normalize(path: &std::path::Path) -> String {
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::CurDir => {}
            other => parts.push(other.as_os_str().to_owned()),
        }
    }
    let mut out = std::path::PathBuf::new();
    for part in parts {
        out.push(part);
    }
    out.to_string_lossy().into_owned()
}

/// Node's `path.resolve`: a relative value joins the base, and the result is
/// normalised lexically. Symlinks are not followed.
fn path_resolve(base: &str, value: &str) -> String {
    let joined = if value.starts_with('/') {
        value.to_owned()
    } else if base.ends_with('/') {
        format!("{base}{value}")
    } else {
        format!("{base}/{value}")
    };
    let normalised = lexical_normalize(std::path::Path::new(&joined));
    if normalised.is_empty() { "/".to_owned() } else { normalised }
}

/// `iR`: a path carries a glob metacharacter (`*`, `?`, or a closed `[...]`).
fn has_glob_pattern(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.iter().enumerate().any(|(index, byte)| {
        matches!(byte, b'*' | b'?') || (*byte == b'[' && path[index..].contains(']'))
    })
}

/// `em_decision` with the effective working directory's relative resolution.
/// `eM(path, cwd, settings, op)` resolves a relative argument against the
/// effective working directory while rules and working directories stay
/// anchored at the session cwd, so a plain relative path is made absolute
/// here and every other shape keeps the session-anchored gate. `zxn`'s read
/// resolution (`Io`) lives in `permission_gate`; the collapsed deny rule is
/// the Bash boundary's.
pub fn em_path_decision(
    path: &str,
    operation: PathOperation,
    ctx: &PolicyContext<'_>,
) -> PathDecision {
    let target = match ctx.effective_cwd {
        Some(cwd)
            if !is_absolute(path)
                && !path.starts_with('~')
                && !path.starts_with("//")
                && !path.starts_with('=')
                && !path.contains('$')
                && !path.contains('`')
                && !dynamic_value(path)
                && !traversal_after_component(path)
                && !has_glob_pattern(path) =>
        {
            path_resolve(cwd, path)
        }
        _ => path.to_owned(),
    };
    let mut decision = ctx.host.em_decision(&target, operation, ctx.rules);
    if let Some(rule) = collapsed_deny_rule(&decision.resolved_path, operation, ctx) {
        decision.allowed = false;
        decision.reason = DecisionReason::Rule(rule);
    }
    decision
}

/// `ze`: a path rule ending in `/**` collapses to its prefix in the
/// reference's matcher, so `Read(./sub/**)` also denies `sub` itself. The
/// port's glob translator needs the separating slash, so the collapsed form
/// is tested separately against every spelling of the resolved path.
fn collapsed_deny_rule(
    path: &std::path::Path,
    operation: PathOperation,
    ctx: &PolicyContext<'_>,
) -> Option<AllowRule> {
    let tool = if operation == PathOperation::Read { "Read" } else { "Edit" };
    for rule in &ctx.rules.deny {
        let Some(specifier) = rule.specifier.as_deref() else {
            continue;
        };
        let Some(prefix) = specifier.strip_suffix("/**") else {
            continue;
        };
        if prefix.is_empty() {
            continue;
        }
        let mut collapsed = rule.clone();
        collapsed.specifier = Some(prefix.to_owned());
        let matched =
            ctx.host.matching_path_rules(std::slice::from_ref(&collapsed), tool, path, false);
        if !matched.is_empty() {
            return Some(rule.clone());
        }
    }
    None
}

/// `Zw(base, cd(target))`: a `cd` operand resolved against a base directory.
pub fn cd_resolved_path(base: &str, target: &str) -> String {
    path_resolve(base, &tilde_expand(target))
}

/// `[\\/]+`: the reference's slash run (critical-path folding and segment
/// splitting).
static SLASH_RUN: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[\\/]+"));

/// `$Pe`: would this path name a critical system directory?
fn critical_path(path: &str) -> bool {
    let folded = SLASH_RUN.replace_all(path, "/").into_owned();
    if folded == "*" || folded.ends_with("/*") {
        return true;
    }
    let macos = cfg!(target_os = "macos");
    let alias = |value: &str| -> String {
        if macos {
            PRIVATE_ROOT_PATH.replace(value, "/$1$2").into_owned()
        } else {
            value.to_owned()
        }
    };
    let h = alias(&folded);
    let g = if h == "/" { h.clone() } else { h.trim_end_matches('/').to_owned() };
    if g == "/" {
        return true;
    }
    if DRIVE_ROOT.is_match(&g) {
        return true;
    }
    let home = alias(&home_dir());
    let home = home.trim_end_matches('/');
    if lower_fold(&g) == lower_fold(home) {
        return true;
    }
    let canonical_home = resolved_path(&home_dir(), &home_dir());
    let canonical_home = alias(&canonical_home).trim_end_matches('/').to_owned();
    if canonical_home != home && lower_fold(&g) == lower_fold(&canonical_home) {
        return true;
    }
    if js_dirname(&g) == "/" {
        return true;
    }
    if DRIVE_ONE_SEGMENT.is_match(&g) {
        return true;
    }
    false
}

/// Node's `path.dirname`: string-based, no `.`/`..` normalization.
fn js_dirname(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_owned();
    }
    match trimmed.rfind('/') {
        None => ".".to_owned(),
        Some(0) => "/".to_owned(),
        Some(at) => trimmed[..at].to_owned(),
    }
}

/// `Eo`: the case fold the reference applies.
fn lower_fold(value: &str) -> String {
    value.to_lowercase().replace('\u{0131}', "i").replace('\u{017f}', "s")
}

/// `mue`: does a `..` follow a named component?
fn traversal_after_component(path: &str) -> bool {
    let mut named = false;
    for component in path.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            if named {
                return true;
            }
        } else {
            named = true;
        }
    }
    false
}

/// `On`: a UNC-style path (or a `??` placeholder).
fn unc_shaped(path: &str) -> bool {
    path.starts_with("//") || path.starts_with("\\\\") || path.contains("??")
}

/// `et`: the reference's lexical `path.resolve` composition.
fn resolve_lexical(cwd: &str, value: &str) -> String {
    let candidate = if is_absolute(value) {
        std::path::PathBuf::from(value)
    } else {
        std::path::Path::new(cwd).join(value)
    };
    lexical_normalize(&candidate)
}

/// `Gd`: is `outer` an ancestor of (or equal to) `inner`?
fn path_contains(cwd: &str, outer: &str, inner: &str) -> bool {
    let outer = resolve_lexical(cwd, outer);
    let inner = resolve_lexical(cwd, inner);
    let fold = |value: &str| -> String {
        let folded = if cfg!(target_os = "macos") {
            PRIVATE_VAR_PREFIX.replace(value, "/var/").into_owned()
        } else {
            value.to_owned()
        };
        let folded = PRIVATE_TMP_PREFIX.replace(&folded, "/tmp$1").into_owned();
        lower_fold(&folded)
    };
    let outer = fold(&outer);
    let inner = fold(&inner);
    if outer == inner {
        return true;
    }
    let inner_path = std::path::Path::new(&inner);
    let outer_path = std::path::Path::new(&outer);
    match inner_path.strip_prefix(outer_path) {
        Ok(rest) => {
            let rest = rest.to_string_lossy();
            !rest.starts_with("..") && !PARENT_SEGMENT.is_match(&rest)
        }
        Err(_) => false,
    }
}

/// `Bi`: the placeholder-carrying value.
fn dynamic_value(value: &str) -> bool {
    value.contains("__CMDSUB_OUTPUT__") || value.contains("__TRACKED_VAR__")
}

// ---------------------------------------------------------------------------
// The per-command path policy (`chunk-dt8bvbsd.js`: `owr`, `nOt`, `oOt`,
// `sOt`). `owr` answers one command's path arguments against the path gate
// (`eM`/`sv`); `nOt` names the cp/mv sources; `oOt` filters git's carve-outs;
// `sOt`'s removal branch is already wired through `guard::removal_guard`
// and its suggestion half is the Bash ask layer's.

/// The AST fields `oOt` reads (`iwr`'s command node). A path policy run over
/// a plain command text passes `None`, the reference's `swr` path.
pub struct PolicyNode<'a> {
    pub argv: &'a [String],
    pub env_vars: &'a [(String, String)],
    pub argv_unquoted_glob: Option<&'a [bool]>,
    pub carve_out_may_desync_quote_scan: Option<bool>,
}

/// The session state the path policy reads (`eM`'s cwd/context and rules).
pub struct PolicyContext<'a> {
    pub host: &'a dyn BashPermissionsHost,
    pub rules: &'a PathRules,
    /// The working directory relative arguments resolve against when it
    /// differs from the session cwd: the cd target a compound's later parts
    /// run under. Rules and working directories stay anchored at the host's
    /// cwd, as the reference keeps them in the settings object.
    pub effective_cwd: Option<&'a str>,
}

/// The path policy's answer for one command.
#[derive(Debug, Clone, PartialEq)]
pub enum PathPolicy {
    /// `Path validation passed for <command> command`.
    Pass,
    /// The command needs approval.
    Ask(PathAsk),
    /// A deny rule matched.
    Deny { message: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathAsk {
    pub message: String,
    pub blocked_path: Option<String>,
    /// The blocked path was checked under the read operation.
    pub read: bool,
    /// `bashAllowRuleOverridable`: an in-working-dir ask with no reason.
    pub overridable: bool,
    /// `("other"|"safetyCheck", reason text)`.
    pub reason: Option<(&'static str, String)>,
    /// The analyzer's generic approval (`Nm`), which the outer gate asks as
    /// its plain form.
    pub plain: bool,
}

impl PathAsk {
    /// `ZM`: the ask is the read block's safety check
    /// (`permissions.blockReadsOutsideWorkingDirectories`). The reference
    /// returns this ask before every mode and allow-rule admission, and it is
    /// never `bashAllowRuleOverridable`. `Nm`'s ask carries its sentence in
    /// `message` and an empty reason: its circuit breaker sends no reason
    /// text.
    pub fn is_read_block(&self, host: &dyn BashPermissionsHost) -> bool {
        self.read
            && matches!(
                self.reason.as_ref(),
                Some(("safetyCheck", text))
                    if text == host.read_block_sentence() || text.is_empty()
            )
    }
}

/// `iR`: the first glob metacharacter's index.
fn glob_start(value: &str) -> Option<usize> {
    value.find(['*', '?', '['])
}

/// `Zbr`: the closing bracket of a glob character class starting at `open`.
fn class_end(chars: &[char], index: usize) -> usize {
    let mut at = index + 1;
    if matches!(chars.get(at), Some('!' | '^')) {
        at += 1;
    }
    if chars.get(at) == Some(&']') {
        at += 1;
    }
    while at < chars.len() {
        let character = chars[at];
        if character == ']' {
            return at;
        }
        if character == '[' && chars.get(at + 1).is_some_and(|next| matches!(next, ':' | '=' | '.'))
        {
            let next = chars[at + 1];
            let close = format!("{next}]");
            let rest: String = chars[at + 2..].iter().collect();
            if let Some(found) = rest.find(&close) {
                at = at + 2 + rest[..found].chars().count() + 1;
            }
        }
        at += 1;
    }
    chars.len().saturating_sub(1)
}

/// `cre`: would this glob pattern match a `..` component?
fn glob_matches_dotdot(pattern: &str) -> bool {
    if glob_start(pattern).is_none() {
        return false;
    }
    let chars: Vec<char> = pattern.chars().collect();
    if pattern.starts_with('[') {
        let end = class_end(&chars, 0);
        let rest: String = chars[(end + 1).min(chars.len())..].iter().collect();
        if glob_start(&rest).is_none() && rest != "." {
            return false;
        }
    }
    if GLOB_CLASS_OPEN.is_match(pattern) {
        return true;
    }
    if pattern.starts_with('*') || pattern.starts_with('?') {
        return false;
    }
    let mut out = String::from("^");
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        match character {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '[' => {
                let negated = matches!(chars.get(index + 1), Some('!' | '^'));
                let mut close = None;
                let mut at = index + if negated { 3 } else { 2 };
                while at < chars.len() {
                    if chars[at] == ']' {
                        close = Some(at);
                        break;
                    }
                    at += 1;
                }
                let Some(close) = close else {
                    out.push_str(r"\[");
                    index += 1;
                    continue;
                };
                let later = chars[close + 1..].contains(&']');
                if index > 0 && (negated || later) {
                    out.push_str(".*");
                    break;
                }
                let mut class: String = chars[index + 1..close].iter().collect();
                if class.starts_with('!') || class.starts_with('^') {
                    class = format!("^{}", &class[1..]);
                }
                let escaped = class.replace('\\', r"\\").replace(']', r"\]");
                out.push('[');
                out.push_str(&escaped);
                out.push(']');
                index = close;
            }
            other => {
                if matches!(other, '.' | '+' | '^' | '$' | '(' | ')' | '|' | '{' | '}' | '\\') {
                    out.push('\\');
                }
                out.push(other);
            }
        }
        index += 1;
    }
    out.push('$');
    Regex::new(&out).map_or(true, |regex| regex.is_match(".."))
}

/// `Avt`: split a path the way the reference's glob check does.
fn path_segments(path: &str) -> Vec<&str> {
    path.split('/').collect()
}

/// `nOt`: the targets a `cp`/`mv` reads rather than writes.
fn read_targets(name: &str, targets: &[String]) -> Vec<String> {
    match name {
        "cp" | "mv" => {
            if targets.len() >= 2 {
                targets[..targets.len() - 1].to_vec()
            } else {
                Vec::new()
            }
        }
        "sed" => targets.to_vec(),
        _ => Vec::new(),
    }
}

/// `aOt`'s argv half: the paths a command invocation reads, from the verb's
/// targets and git's carve-out set.
pub fn read_paths_for_command(
    name: &str,
    args: &[String],
    node: Option<&PolicyNode<'_>>,
) -> Vec<String> {
    let Some(targets) = command_targets(name, args) else {
        return Vec::new();
    };
    let carve = git_carve_out_targets(name, node, args, &targets);
    let mut out =
        if command_verb(name) == Some("read") { targets } else { read_targets(name, &targets) };
    out.extend(carve);
    out
}

/// `nwr`: the git environment names `oOt` treats as unsafe.
static GIT_ENV_UNSAFE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"(?i)^(HOME|XDG_CONFIG_HOME|PROGRAMDATA|GIT_DIR|GIT_COMMON_DIR|GIT_CEILING_DIRECTORIES|GIT_EXEC_PATH|PATH)$|^GIT_CONFIG",
    )
});

/// `oOt`: the git option names whose value the carve-out treats as unsafe.
static GIT_UNSAFE_OPTION: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(?i)^(alias|include|includeif|help\.autocorrect)\b"));

/// `oOt`: the trailing `env` word in the git command prefix.
static GIT_ENV_SUFFIX: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"(^|[\\/])env$"));

/// `oOt`: the git carve-out targets. A `git` invocation whose leading words
/// and options are safe and whose subcommand is not `grep`/`diff` has no
/// carve-out targets at all; otherwise the glob-bearing arguments are the
/// targets, filtered to the unquoted ones when the AST node says which.
fn git_carve_out_targets(
    name: &str,
    node: Option<&PolicyNode<'_>>,
    args: &[String],
    targets: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let unsafe_options = |options: &[(String, Option<String>)]| -> bool {
        options.iter().any(|(option, value)| {
            if option == "--bare"
                || option.starts_with("--config-env")
                || option.starts_with("--exec-path")
                || option.starts_with("--git-dir")
            {
                return true;
            }
            let value = value.as_deref().unwrap_or("").trim().to_owned();
            dynamic_value(&value) || GIT_UNSAFE_OPTION.is_match(&value)
        })
    };
    if name == "git"
        && let Some(node) = node
    {
        let prefix_len = node.argv.len().saturating_sub(args.len() + 1);
        let env_word = node.argv[..prefix_len].iter().any(|word| GIT_ENV_SUFFIX.is_match(word));
        let env_var = node.env_vars.iter().any(|(name, _)| GIT_ENV_UNSAFE.is_match(name));
        if !env_word && !env_var {
            let (index, options) = split_options(args);
            let subcommand = args.get(index).cloned();
            let globs = node.argv_unquoted_glob;
            let offset = node.argv.len().cast_signed() - args.len().cast_signed();
            let quoted_glob = globs.is_none_or(|globs| globs.len() != node.argv.len())
                || offset < 1
                || globs.is_some_and(|globs| {
                    let end =
                        (offset + index.cast_signed() + 1).max(0).cast_unsigned().min(globs.len());
                    globs[..end].iter().any(|glob| *glob)
                });
            let safe_subcommand = subcommand
                .as_deref()
                .is_some_and(|word| !dynamic_value(word) && word != "grep" && word != "diff");
            if !unsafe_options(&options) && !quoted_glob && safe_subcommand {
                return Vec::new();
            }
        }
    }
    let target_set: std::collections::HashSet<&str> = targets.iter().map(String::as_str).collect();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for arg in args {
        if glob_start(arg).is_some()
            && target_set.contains(arg.as_str())
            && seen.insert(arg.as_str())
        {
            out.push(arg.clone());
        }
    }
    if out.is_empty() {
        return Vec::new();
    }
    let Some(node) = node else {
        return out;
    };
    if node.carve_out_may_desync_quote_scan == Some(true) {
        return out;
    }
    let Some(globs) = node.argv_unquoted_glob else {
        return out;
    };
    let offset = node.argv.len().cast_signed() - args.len().cast_signed();
    if globs.len() != node.argv.len() || offset < 1 {
        return out;
    }
    out.retain(|target| {
        args.iter().position(|arg| arg == target).is_some_and(|index| {
            globs.get(offset.cast_unsigned() + index).copied().unwrap_or(false)
        })
    });
    out
}

/// `Xbr`: the flagless predicates for `mv`/`cp`/`cd`.
fn flagless(name: &str, args: &[String]) -> Option<bool> {
    match name {
        "mv" | "cp" => Some(!args.iter().any(|arg| arg.starts_with('-'))),
        "cd" => {
            let mut started = false;
            let mut count = 0;
            for arg in args {
                if !started {
                    if arg == "--" {
                        started = true;
                        continue;
                    }
                    if arg.starts_with('-') && arg != "-" {
                        continue;
                    }
                    started = true;
                }
                count += 1;
            }
            Some(count <= 1)
        }
        _ => None,
    }
}

/// `Ybr`: the direction sentence of a command's paths.
fn direction(name: &str) -> &'static str {
    COMMAND_DIRECTIONS
        .iter()
        .find(|(command, _)| *command == name)
        .map_or("access files in", |(_, sentence)| *sentence)
}

/// `M8t`: the working-directory list the blocked sentence prints.
fn format_working_dirs(ctx: &PolicyContext<'_>) -> String {
    let mut dirs: Vec<String> = vec![ctx.host.cwd().to_string_lossy().into_owned()];
    for dir in ctx.host.additional_working_directories() {
        let dir = dir.to_string_lossy().into_owned();
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    let quoted: Vec<String> = dirs.iter().map(|dir| format!("'{dir}'")).collect();
    if quoted.len() <= 5 {
        quoted.join(", ")
    } else {
        format!("{}, and {} more", quoted[..5].join(", "), quoted.len() - 5)
    }
}

/// `z$`: the directory a suggestion names: the path itself when it is an
/// existing directory, else its parent. A relative path resolves against the
/// session cwd (`path.resolve`).
pub fn suggestion_directory(path: &str, cwd: &str) -> String {
    let resolved = path_resolve(cwd, path);
    if std::fs::metadata(&resolved).is_ok_and(|metadata| metadata.is_dir()) {
        return resolved;
    }
    js_dirname(&resolved)
}

/// The reason pair an `eM` answer carries.
fn ask_reason(reason: &DecisionReason) -> Option<(&'static str, String)> {
    match reason {
        DecisionReason::Other { reason, .. } if !reason.is_empty() => {
            Some(("other", reason.clone()))
        }
        DecisionReason::SafetyCheck { reason, .. } => Some(("safetyCheck", reason.clone())),
        _ => None,
    }
}

fn rule_blocked(reason: &DecisionReason) -> bool {
    matches!(reason, DecisionReason::Rule(_))
}

/// `ZM`: the read-block safety check that the blockReads setting produces.
fn read_block_refusal(reason: &DecisionReason) -> bool {
    matches!(
        reason,
        DecisionReason::SafetyCheck {
            circuit_breaker: Some(breaker),
            ..
        } if breaker == "outsideReadsBlocked"
    )
}

fn gate_operation(verb: &str) -> PathOperation {
    match verb {
        "read" => PathOperation::Read,
        "create" => PathOperation::Create,
        _ => PathOperation::Write,
    }
}

/// `Nm`: the read block's safety ask for a path the command computes at run
/// time. The reference's `sOt` path-policy wrapper adds an empty suggestion
/// list to the ask, and its `outsideReadsBlocked` circuit breaker sends no
/// decision reason text (`rye` returns undefined for it).
fn dynamic_read_block_ask(name: &str) -> PathPolicy {
    PathPolicy::Ask(PathAsk {
        message: format!(
            "{name} names a path that is computed at run time, which cannot be checked against the read block (permissions.blockReadsOutsideWorkingDirectories)"
        ),
        blocked_path: None,
        read: true,
        overridable: false,
        reason: Some(("safetyCheck", String::new())),
        plain: false,
    })
}

/// `ore`: a deny rule over the command's own paths (and its read set).
fn path_deny(
    name: &str,
    paths: &[String],
    extra: &[String],
    ctx: &PolicyContext<'_>,
    verb: &str,
) -> Option<PathPolicy> {
    for (list, operation) in [(paths, gate_operation(verb)), (extra, PathOperation::Read)] {
        for path in list {
            if dynamic_value(path) {
                continue;
            }
            let decision = em_path_decision(path, operation, ctx);
            if !decision.allowed && rule_blocked(&decision.reason) {
                return Some(PathPolicy::Deny {
                    message: format!(
                        "{} in '{}' was blocked by a deny rule.",
                        name,
                        decision.resolved_path.display()
                    ),
                });
            }
        }
    }
    None
}

/// `owr`: the path policy for one command invocation (`sOt`'s path half).
pub fn per_command_policy(
    name: &str,
    args: &[String],
    node: Option<&PolicyNode<'_>>,
    ctx: &PolicyContext<'_>,
    changed_dir: bool,
    verb_override: Option<&str>,
    compound_read_gate: bool,
) -> PathPolicy {
    let verb = match verb_override {
        Some(verb) => verb,
        // `sOt`: the reference flips sed to the read verb for a read-only
        // script, so `sed -n 1p file` does not ask as a write.
        None if name == "sed" && sed_script_is_read_only(args) => "read",
        None => command_verb(name).unwrap_or("read"),
    };
    let Some(targets) = command_targets(name, args) else {
        return PathPolicy::Pass;
    };
    let carve = git_carve_out_targets(name, node, args, &targets);
    let paths: Vec<String> = if verb == "read" {
        targets.iter().chain(carve.iter()).cloned().collect()
    } else {
        targets.clone()
    };
    if name == "tee" && paths.is_empty() && carve.is_empty() {
        return PathPolicy::Pass;
    }
    let block_reads = ctx.host.block_reads_outside_working_directories();
    let has_flags = flagless(name, args) == Some(false);
    let mut target_directory_values: Vec<String> = Vec::new();
    let mut has_target_directory = false;
    if name == "cp" || name == "mv" {
        for arg in args {
            if let Some(long) = arg.strip_prefix("--") {
                let head = long.split('=').next().unwrap_or("");
                if !head.is_empty() && "target-directory".starts_with(head) {
                    has_target_directory = true;
                    if let Some(equals) = arg.find('=') {
                        target_directory_values.push(arg[equals + 1..].to_owned());
                    }
                }
            } else if arg.starts_with('-')
                && let Some(at) = arg.find('t')
                && at > 0
            {
                has_target_directory = true;
                if at + 1 < arg.len() {
                    target_directory_values.push(arg[at + 1..].to_owned());
                }
            }
        }
    }
    let mut read_set: Vec<String> = if verb == "read" {
        Vec::new()
    } else if has_target_directory {
        paths.clone()
    } else {
        read_targets(name, &paths)
    };
    read_set.extend(carve.iter().cloned());
    let guarded: Vec<String> = if !block_reads {
        Vec::new()
    } else if verb == "read" {
        paths.clone()
    } else {
        read_set.clone()
    };
    let awk_family = matches!(name, "awk" | "gawk" | "mawk" | "nawk");
    let all_paths: Vec<String> =
        paths.iter().chain(target_directory_values.iter()).cloned().collect();
    if block_reads
        && (guarded
            .iter()
            .any(|path| path_segments(path).iter().any(|part| glob_matches_dotdot(part)))
            || (awk_family && args.iter().any(|arg| arg.contains("getline"))))
    {
        if let Some(ask) = path_deny(name, &all_paths, &read_set, ctx, verb) {
            return ask;
        }
        return dynamic_read_block_ask(name);
    }
    if guarded.iter().any(|path| dynamic_value(path))
        || guarded
            .iter()
            .any(|path| path.starts_with('~') && path != "~" && !path.starts_with("~/"))
    {
        if let Some(ask) = path_deny(name, &all_paths, &read_set, ctx, verb) {
            return ask;
        }
        return dynamic_read_block_ask(name);
    }
    if verb != "read" {
        for path in &guarded {
            let decision = em_path_decision(path, PathOperation::Read, ctx);
            if !decision.allowed && rule_blocked(&decision.reason) {
                return PathPolicy::Deny {
                    message: format!(
                        "{} in '{}' was blocked by a deny rule.",
                        name,
                        decision.resolved_path.display()
                    ),
                };
            }
            if !decision.allowed && read_block_refusal(&decision.reason) {
                if let Some(ask) = path_deny(name, &all_paths, &read_set, ctx, verb) {
                    return ask;
                }
                let message = if has_flags && (name == "cp" || name == "mv") {
                    format!(
                        "{name} names a path outside the working directories, which the read block does not allow without asking (permissions.blockReadsOutsideWorkingDirectories). Add the directory with /add-dir, or remove that setting.",
                    )
                } else {
                    ask_reason(&decision.reason).map(|(_, text)| text).unwrap_or_default()
                };
                return PathPolicy::Ask(PathAsk {
                    message,
                    blocked_path: None,
                    read: true,
                    overridable: false,
                    reason: ask_reason(&decision.reason),
                    plain: false,
                });
            }
        }
    }
    let write_operation = gate_operation(verb);
    let writes: Vec<PathDecision> =
        paths.iter().map(|path| em_path_decision(path, write_operation, ctx)).collect();
    let directories: Vec<PathDecision> = target_directory_values
        .iter()
        .map(|path| em_path_decision(path, write_operation, ctx))
        .collect();
    let reads: Vec<PathDecision> =
        read_set.iter().map(|path| em_path_decision(path, PathOperation::Read, ctx)).collect();
    let eligible = |path: &str| {
        !dynamic_value(path) && (!changed_dir || is_absolute(path) || path.starts_with('~'))
    };
    let mut denied: Option<(&PathDecision, bool)> = None;
    for (index, decision) in writes.iter().enumerate() {
        if !decision.allowed && rule_blocked(&decision.reason) && eligible(&paths[index]) {
            denied = Some((decision, false));
            break;
        }
    }
    if denied.is_none() {
        for (index, decision) in directories.iter().enumerate() {
            if !decision.allowed
                && rule_blocked(&decision.reason)
                && eligible(&target_directory_values[index])
            {
                denied = Some((decision, false));
                break;
            }
        }
    }
    if denied.is_none() {
        for (index, decision) in reads.iter().enumerate() {
            if !decision.allowed && rule_blocked(&decision.reason) && eligible(&read_set[index]) {
                denied = Some((decision, true));
                break;
            }
        }
    }
    if let Some((decision, from_read)) = denied {
        let direction = if verb == "read" || from_read { "from" } else { "to" };
        return PathPolicy::Deny {
            message: format!(
                "{} {} '{}' was blocked by a deny rule.",
                name,
                direction,
                decision.resolved_path.display()
            ),
        };
    }
    if verb != "read" && paths.iter().any(|path| dynamic_value(path)) {
        return PathPolicy::Ask(PathAsk {
            message: format!(
                "{name} target contains command-substitution or untracked-variable output \u{2014} the path is runtime-determined and cannot be validated"
            ),
            blocked_path: None,
            read: false,
            overridable: false,
            reason: Some(("other", format!("{name} path argument is runtime-determined"))),
            plain: false,
        });
    }
    if has_flags {
        if name == "cd" {
            if block_reads {
                return dynamic_read_block_ask(name);
            }
            return PathPolicy::Ask(PathAsk {
                message: "cd with two or more directory arguments requires manual approval. zsh's \"cd OLD NEW\" form substitutes OLD\u{2192}NEW in $PWD, producing a target path that cannot be statically validated.".to_owned(),
                blocked_path: None,
                read: false,
                overridable: false,
                reason: Some((
                    "other",
                    "cd with two or more directory arguments".to_owned(),
                )),
                plain: false,
            });
        }
        return PathPolicy::Ask(PathAsk {
            message: format!(
                "{name} with flags requires manual approval to ensure path safety. For security, Forge cannot automatically validate {name} commands that use flags, as some flags like --target-directory=PATH can bypass path validation."
            ),
            blocked_path: None,
            read: false,
            overridable: false,
            reason: Some(("other", format!("{name} command with flags requires manual approval"))),
            plain: false,
        });
    }
    let read_deny_rules = ctx.rules.deny.iter().any(|rule| rule_behavior(&rule.tool) == "Read");
    // `Be` (`g` in `owr`): the reference marks every part of a command that
    // contains a `cd` subcommand, and a `cd` part is one itself, so under the
    // read block the cd part meets the branch below even before its own
    // directory change is recorded.
    let dir_change = changed_dir || (block_reads && name == "cd");
    if dir_change
        && verb == "read"
        && paths.iter().any(|path| !is_absolute(&tilde_expand(path)))
        && (block_reads || (name != "cd" && !compound_read_gate && read_deny_rules))
    {
        if let Some(ask) = path_deny(name, &all_paths, &[], ctx, verb) {
            return ask;
        }
        if block_reads {
            return dynamic_read_block_ask(name);
        }
        return PathPolicy::Ask(PathAsk {
            message: format!(
                "{name} reads a file by a relative path after a cd in a compound command; which file that is cannot be resolved statically while a Read() deny rule is configured, so this needs approval."
            ),
            blocked_path: None,
            read: true,
            overridable: false,
            reason: Some((
                "other",
                "Compound command contains cd with a relative file read while a Read() deny rule exists".to_owned(),
            )),
            plain: false,
        });
    }
    if dir_change && verb != "read" {
        return PathPolicy::Ask(PathAsk {
            message: "Commands that change directories and perform write operations require explicit approval to ensure paths are evaluated correctly. For security, Forge cannot automatically determine the final working directory when 'cd' is used in compound commands.".to_owned(),
            blocked_path: None,
            read: false,
            overridable: false,
            reason: Some((
                "other",
                "Compound command contains cd with write operation - manual approval required to prevent path resolution bypass".to_owned(),
            )),
            plain: false,
        });
    }
    let mut overridable: Option<PathAsk> = None;
    for (index, decision) in writes.iter().enumerate() {
        if decision.allowed {
            continue;
        }
        if rule_blocked(&decision.reason) {
            return PathPolicy::Deny {
                message: format!(
                    "{} in '{}' was blocked by a deny rule.",
                    name,
                    decision.resolved_path.display()
                ),
            };
        }
        // Measured: a `/dev/*` argument is reported as typed, not through
        // the fd alias it resolves to.
        let typed_device = paths.get(index).is_some_and(|path| path.starts_with("/dev/"));
        let shown = if typed_device {
            paths[index].clone()
        } else {
            decision.resolved_path.to_string_lossy().into_owned()
        };
        let reason = ask_reason(&decision.reason);
        let message = match &reason {
            Some((_, text)) => text.clone(),
            None => format!(
                "{} in '{}' was blocked. For security, Forge may only {} the allowed working directories for this session: {}.",
                name,
                shown,
                direction(name),
                format_working_dirs(ctx)
            ),
        };
        let can_override = decision.is_in_working_dir == Some(true) && reason.is_none();
        let ask = PathAsk {
            message,
            blocked_path: Some(shown),
            read: verb == "read",
            overridable: can_override,
            reason,
            plain: false,
        };
        if can_override {
            if overridable.is_none() {
                overridable = Some(ask);
            }
            continue;
        }
        return PathPolicy::Ask(ask);
    }
    if let Some(ask) = overridable {
        return PathPolicy::Ask(ask);
    }
    PathPolicy::Pass
}

/// `bvr`'s answer: the read block's refusal for a command the path-command
/// table does not cover (a non-path command naming a file, an inline-code
/// runner, or a deny rule over a path in the argv).
#[derive(Debug, Clone, PartialEq)]
pub enum ReadBlockWalk {
    /// An ask. `suggestions` says the request carries an empty
    /// `permission_suggestions` list rather than omitting the field, and
    /// `code` says the decision carries `outside_reads_blocked` in place of
    /// the reason text (measured: the outside-path ask carries the code and
    /// omits the list, `Nm` omits both, `eN` sends `[]`).
    Ask { message: String, suggestions: bool, code: bool },
    /// A deny rule over a path the argv names.
    Deny { message: String },
}

impl ReadBlockWalk {
    /// `eN`: a refusal for a command whose reads the shell parser cannot
    /// resolve. It sends an empty suggestion list.
    pub fn unanalyzable(detail: &str) -> Self {
        Self::Ask {
            message: format!(
                "{detail}; under the read block (permissions.blockReadsOutsideWorkingDirectories) a command the shell parser cannot analyze asks the person"
            ),
            suggestions: true,
            code: false,
        }
    }

    /// `Nm`: the path is computed at run time. The ask omits both the
    /// suggestion list and the reason.
    fn dynamic(name: &str) -> Self {
        Self::Ask {
            message: format!(
                "{name} names a path that is computed at run time, which cannot be checked against the read block (permissions.blockReadsOutsideWorkingDirectories)"
            ),
            suggestions: false,
            code: false,
        }
    }
}

/// `kvr`: commands whose arguments the read block never checks.
const READ_BLOCK_SAFE: [&str; 12] = [
    "echo", "printf", "test", "[", "[[", "true", "false", "which", "type", "basename", "dirname",
    "df",
];

/// `rot`: the commands that run inline code, and the flags that carry it.
fn inline_code_flags(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "node" | "nodejs" | "bun" | "tsx" => &["-e", "--eval", "-p", "--print"],
        "perl" | "julia" => &["-e", "-E"],
        "ruby" | "lua" | "luajit" | "Rscript" | "osascript" => &["-e"],
        "php" => &["-r"],
        "python" | "bash" | "sh" | "zsh" | "dash" | "ksh" => &["-c"],
        "deno" => &["eval"],
        _ => return None,
    })
}

/// `M.replace(/[\d.]+$/,"")`: the inline-code table's key.
fn inline_code_name(base: &str) -> &str {
    base.trim_end_matches(|character: char| character.is_ascii_digit() || character == '.')
}

/// `On`: a UNC-style path, or a `??` placeholder, at the start of the path.
fn unc_started(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 2 && (bytes[0] == b'/' || bytes[0] == b'\\') && bytes[1] == bytes[0])
        || path.starts_with("\\\\??\\")
        || path.starts_with("//??/")
}

/// The reference's `split(/[\\/]+/)`, which keeps empty leading segments.
fn slash_segments(path: &str) -> Vec<&str> {
    SLASH_RUN.split(path)
}

/// `Tvt`: a `..` segment after a glob-bearing prefix.
fn glob_before_dotdot(path: &str) -> bool {
    let segments = slash_segments(path);
    segments.iter().enumerate().any(|(at, segment)| {
        if *segment != ".." {
            return false;
        }
        let prefix = segments[..at].join("/");
        glob_start(&prefix).is_some()
            || (prefix.contains('[') && segments[at + 1..].join("/").contains(']'))
    })
}

/// `_e`: the path candidates one argv word contributes.
fn arg_candidates(arg: &str) -> Vec<String> {
    let equals = arg.find('=');
    if arg.starts_with('-') {
        if let Some(at) = equals.filter(|at| *at > 0) {
            return vec![arg[at + 1..].to_owned()];
        }
        if !arg.starts_with("--") {
            let rest: String = arg.chars().skip(2).collect();
            if !rest.is_empty() {
                return vec![rest];
            }
        }
        return Vec::new();
    }
    if let Some(at) = equals.filter(|at| *at > 0 && is_identifier(&arg[..*at])) {
        return vec![arg.to_owned(), arg[at + 1..].to_owned()];
    }
    vec![arg.to_owned()]
}

fn is_identifier(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// `COt` over a command's text: a leading assignment whose name is outside
/// the safe list, or whose value is not a statically-known word.
pub fn env_prefix_unsafe(command: &str) -> bool {
    let mut rest = command;
    loop {
        let Some(captures) = ENV_PREFIX_NAME.captures(rest) else {
            return false;
        };
        let name = captures.get(1).map_or("", |matched| matched.as_str());
        if !super::guard::assignment_allowed(&format!("{name}=")) {
            return true;
        }
        let Some(safe) = ENV_PREFIX_SAFE.find(rest) else {
            return true;
        };
        rest = &rest[safe.end()..];
    }
}

/// `Wk` for one argv word: `NAME=value` with a safe name.
fn safe_assignment(word: &str) -> Option<bool> {
    let (name, _) = word.split_once('=')?;
    if !is_identifier(name) {
        return None;
    }
    Some(super::guard::assignment_allowed(word))
}

fn first_refusal(slot: &mut Option<ReadBlockWalk>, refusal: ReadBlockWalk) {
    if slot.is_none() {
        *slot = Some(refusal);
    }
}

/// `bvr`: walk a command's argv for the read block. Every argument that
/// names an existing path outside the working directories asks (the
/// reference's `names '<path>', outside...` sentence); a dynamic or
/// unanalyzable one asks with `Nm`/`eN`, and a deny rule over a path denies.
/// `relaxed` is the sandboxed-command relaxation (`Ph(e)&&nS()`), under
/// which the inline-code and environment-prefix refusals do not fire.
pub fn read_block_walk(
    words: &[String],
    ctx: &PolicyContext<'_>,
    changed_dir: bool,
    relaxed: bool,
) -> Option<ReadBlockWalk> {
    let raw = words.first()?;
    let base = raw.rsplit('/').next().unwrap_or(raw);
    if !relaxed
        && base == "env"
        && words[1..].iter().any(|word| safe_assignment(word) == Some(false))
    {
        return Some(ReadBlockWalk::unanalyzable(
            "an environment variable assignment outside the safe list cannot be checked against the read block",
        ));
    }
    if base == "git" {
        return git_walk(base, &words[1..], ctx, changed_dir);
    }
    if command_targets(raw, &words[1..]).is_some() || READ_BLOCK_SAFE.contains(&base) {
        return None;
    }
    let inline = inline_code_flags(inline_code_name(base));
    if !relaxed && inline.is_some() && words[1..].iter().any(|word| word == "-") {
        return Some(ReadBlockWalk::unanalyzable(&format!(
            "{base} runs code from stdin, which cannot be checked against the read block"
        )));
    }
    if base == "xargs" {
        return Some(ReadBlockWalk::dynamic(base));
    }
    if !relaxed
        && let Some(flags) = inline
        && words[1..].iter().any(|word| inline_flag(flags, word))
    {
        return Some(ReadBlockWalk::unanalyzable(&format!(
            "{base} runs inline code, which cannot be checked against the read block"
        )));
    }
    walk_candidates(base, &words[1..], ctx, changed_dir)
}

/// One inline-code flag on an argv word.
fn inline_flag(flags: &[&str], word: &str) -> bool {
    flags.iter().any(|flag| {
        if *flag == word {
            return true;
        }
        if let Some(name) = flag.strip_prefix("--") {
            return word.strip_prefix("--").is_some_and(|rest| {
                rest.strip_prefix(name).is_some_and(|rest| rest.starts_with('='))
            });
        }
        let short: String = flag.chars().skip(1).collect();
        word.starts_with('-')
            && !word.starts_with("--")
            && word.chars().count() > 2
            && word.contains(&short)
    })
}

/// `_vr`: the read block over git's repository-directory flags.
fn git_walk(
    name: &str,
    args: &[String],
    ctx: &PolicyContext<'_>,
    _changed_dir: bool,
) -> Option<ReadBlockWalk> {
    let mut targets = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if matches!(arg.as_str(), "-C" | "--git-dir" | "--work-tree" | "--file" | "-f") {
            if let Some(value) = args.get(index + 1) {
                targets.push(value.clone());
                index += 1;
            }
        } else if let Some(value) = ["--git-dir=", "--work-tree=", "--file="]
            .iter()
            .find_map(|prefix| arg.strip_prefix(prefix))
        {
            targets.push(value.to_owned());
        } else if let Some(value) = arg.strip_prefix("-C").filter(|rest| !rest.is_empty()) {
            targets.push(value.to_owned());
        }
        index += 1;
    }
    if targets.is_empty() {
        return None;
    }
    let mut refusal = None;
    let cwd = ctx
        .effective_cwd
        .map_or_else(|| ctx.host.cwd().to_string_lossy().into_owned(), str::to_owned);
    for target in targets {
        if target.is_empty() {
            continue;
        }
        if dynamic_value(&target) {
            first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
            continue;
        }
        if target.starts_with('~') && target != "~" && !target.starts_with("~/") {
            first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
            continue;
        }
        let expanded = tilde_expand(&target);
        if unc_started(&expanded) || glob_start(&expanded).is_some() {
            first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
            continue;
        }
        let resolved =
            if is_absolute(&expanded) { expanded } else { path_resolve(&cwd, &expanded) };
        if !traversal_after_component(&target) && !std::path::Path::new(&resolved).exists() {
            continue;
        }
        let decision = em_path_decision(&target, PathOperation::Read, ctx);
        if decision.allowed {
            continue;
        }
        if rule_blocked(&decision.reason) {
            return Some(ReadBlockWalk::Deny {
                message: format!(
                    "{name} in '{}' was blocked by a deny rule",
                    decision.resolved_path.display()
                ),
            });
        }
        if read_block_refusal(&decision.reason) {
            first_refusal(&mut refusal, outside_reads(name, &decision));
            continue;
        }
        first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
    }
    refusal
}

/// The argv walk's outside-path ask, with the reference's sentence.
fn outside_reads(name: &str, decision: &PathDecision) -> ReadBlockWalk {
    ReadBlockWalk::Ask {
        message: format!(
            "{name} names '{}', outside the working directories, which the read block does not allow without asking (permissions.blockReadsOutsideWorkingDirectories). Add the directory with /add-dir, or remove that setting.",
            decision.resolved_path.display()
        ),
        suggestions: false,
        code: true,
    }
}

/// `bvr`'s per-argument path check.
fn walk_candidates(
    name: &str,
    args: &[String],
    ctx: &PolicyContext<'_>,
    changed_dir: bool,
) -> Option<ReadBlockWalk> {
    let cwd = ctx
        .effective_cwd
        .map_or_else(|| ctx.host.cwd().to_string_lossy().into_owned(), str::to_owned);
    let mut refusal = None;
    for arg in args {
        if arg.is_empty() {
            continue;
        }
        if dynamic_value(arg) {
            first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
            continue;
        }
        for candidate in arg_candidates(arg) {
            if candidate.is_empty() {
                continue;
            }
            if candidate.starts_with('~') && candidate != "~" && !candidate.starts_with("~/") {
                first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
                continue;
            }
            let expanded = tilde_expand(&candidate);
            if unc_started(&expanded) {
                first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
                continue;
            }
            if changed_dir && !is_absolute(&expanded) {
                first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
                continue;
            }
            let mut checked = candidate.clone();
            if let Some(at) = glob_start(&expanded) {
                let head = &expanded[..at];
                checked = if head.ends_with('/') { head.to_owned() } else { js_dirname(head) };
                if slash_segments(&expanded).iter().any(|segment| glob_matches_dotdot(segment))
                    || glob_before_dotdot(&expanded)
                {
                    let decision = em_path_decision(&checked, PathOperation::Read, ctx);
                    if !decision.allowed && rule_blocked(&decision.reason) {
                        return Some(ReadBlockWalk::Deny {
                            message: format!(
                                "{name} in '{}' was blocked by a deny rule",
                                decision.resolved_path.display()
                            ),
                        });
                    }
                    first_refusal(&mut refusal, ReadBlockWalk::dynamic(name));
                    continue;
                }
            }
            let typed = tilde_expand(&checked);
            let resolved = if is_absolute(&typed) { typed } else { path_resolve(&cwd, &typed) };
            if !traversal_after_component(&checked) && !std::path::Path::new(&resolved).exists() {
                continue;
            }
            let decision = em_path_decision(&checked, PathOperation::Read, ctx);
            if decision.allowed {
                continue;
            }
            if rule_blocked(&decision.reason) {
                return Some(ReadBlockWalk::Deny {
                    message: format!(
                        "{name} in '{}' was blocked by a deny rule",
                        decision.resolved_path.display()
                    ),
                });
            }
            if read_block_refusal(&decision.reason) {
                first_refusal(&mut refusal, outside_reads(name, &decision));
                continue;
            }
            first_refusal(
                &mut refusal,
                ReadBlockWalk::Ask {
                    message: format!(
                        "{name} names '{checked}', which cannot be checked against the read block (permissions.blockReadsOutsideWorkingDirectories)"
                    ),
                    suggestions: false,
                    code: false,
                },
            );
        }
    }
    refusal
}

/// The removal policy's trailing glob-run pattern.
static REMOVAL_GLOB_TAIL: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"([\\/]\*+)+[\\/]*$"));
/// The removal policy's trailing glob pattern.
static REMOVAL_GLOB_END: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[\\/]\*$"));
/// A `..` path segment in the removal policy's dot-dot check.
static REMOVAL_DOTDOT: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r"(^|[\\/])\.\.([\\/]|$)"));
/// The `rmdir` long preserve flag.
static REMOVAL_LONG_P: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^--p"));
/// The `rmdir` short preserve flag.
static REMOVAL_SHORT_P: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"^-[a-z]*p"));
/// A glob star before a trailing slash run.
static REMOVAL_STAR_SLASH: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\*[\\/]+$"));
/// A glob metacharacter in a removal target.
static GLOB_CHAR: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"[*?\[]"));

/// The removal policy's answer.
#[allow(dead_code, reason = "port parity: the passthrough message rides beside the ask decision")]
pub(crate) enum RemovalDecision {
    Ask(super::guard::GuardAsk),
    Passthrough(String),
}

/// `eF`: the policy over `rm`/`rmdir` targets.
pub(crate) fn removal_policy(
    command: &str,
    args: &[String],
    cwd: &str,
    workspace: &[String],
    changed_directory: bool,
) -> RemovalDecision {
    let asks = |message: String, detail: &str| -> RemovalDecision {
        RemovalDecision::Ask(super::guard::guard_ask(command, message, detail))
    };
    let Some(targets) = command_targets(command, args) else {
        return RemovalDecision::Passthrough(format!(
            "No dangerous removals detected for {command} command"
        ));
    };
    let cwd_resolved = resolved_path(cwd, cwd);
    let cwd_roots: Vec<String> = if cwd_resolved == cwd {
        vec![cwd.to_owned()]
    } else {
        vec![cwd.to_owned(), cwd_resolved.clone()]
    };
    let mut roots = cwd_roots.clone();
    for dir in workspace {
        let resolved = resolved_path(cwd, dir);
        roots.push(dir.clone());
        if resolved != *dir {
            roots.push(resolved);
        }
    }
    let roots = unique(roots);
    for target in targets {
        let expanded = tilde_expand(&target);
        // The reference joins a relative target with `path.resolve`: lexical
        // only, so a final symlink is removed as the link, not its target.
        let absolute =
            if is_absolute(&expanded) { expanded.clone() } else { path_resolve(cwd, &expanded) };
        let mut stripped = absolute.clone();
        loop {
            let previous = stripped.clone();
            let reduced = REMOVAL_GLOB_TAIL.replace(&stripped, "").into_owned();
            let reduced = if reduced.is_empty() { "/".to_owned() } else { reduced };
            if reduced != stripped {
                stripped = if reduced.contains('/') || reduced.contains('\\') {
                    lexical_normalize(std::path::Path::new(&reduced))
                } else {
                    reduced
                };
            }
            if stripped == previous {
                break;
            }
        }
        let had_glob = stripped != absolute;
        if changed_directory
            && had_glob
            && !is_absolute(&expanded)
            && REMOVAL_GLOB_END.is_match(&absolute)
        {
            return asks(
                format!(
                    "Dangerous {command} operation detected: '{absolute}'\n\nThis command changes directories before the removal, so the relative glob target cannot be statically resolved. This requires explicit approval and cannot be auto-allowed by permission rules."
                ),
                &format!("on statically-unresolvable target: {absolute}"),
            );
        }
        let mut relative_to_cwd = stripped.clone();
        if !is_absolute(&expanded) {
            let base = if cwd.ends_with('/') { cwd.to_owned() } else { format!("{cwd}/") };
            if let Some(rest) = stripped.strip_prefix(&base) {
                rest.clone_into(&mut relative_to_cwd);
            } else if stripped == cwd {
                relative_to_cwd.clear();
            }
        }
        if had_glob
            && (traversal_after_component(&expanded)
                || dynamic_value(&absolute)
                || expanded.starts_with('~')
                || unc_shaped(&expanded)
                || (!is_absolute(&expanded)
                    && REMOVAL_DOTDOT.is_match(&expanded)
                    && REMOVAL_GLOB_END.is_match(&absolute))
                || (command == "rmdir"
                    && REMOVAL_GLOB_END.is_match(&absolute)
                    && args
                        .iter()
                        .any(|arg| REMOVAL_LONG_P.is_match(arg) || REMOVAL_SHORT_P.is_match(arg)))
                || (!is_absolute(&expanded)
                    && REMOVAL_STAR_SLASH.is_match(&expanded)
                    && REMOVAL_GLOB_END.is_match(&absolute)))
        {
            return asks(
                format!(
                    "Dangerous {command} operation detected: '{absolute}'\n\nThis command's removal target cannot be statically resolved to a directory. This requires explicit approval and cannot be auto-allowed by permission rules."
                ),
                &format!("on statically-unresolvable target: {absolute}"),
            );
        }
        let glob_in_relative = GLOB_CHAR.is_match(&relative_to_cwd);
        if !had_glob || !glob_in_relative {
            let mut candidates = vec![stripped.clone()];
            if stripped != absolute {
                let resolved = resolved_path(cwd, &stripped);
                if resolved != stripped {
                    candidates.push(resolved);
                }
            }
            for candidate in candidates {
                if critical_path(&candidate) {
                    return asks(
                        format!(
                            "Dangerous {command} operation detected: '{absolute}'\n\nThis command would remove a critical system directory. This requires explicit approval and cannot be auto-allowed by permission rules."
                        ),
                        &format!("on critical path: {absolute}"),
                    );
                }
                let against: &[String] = if had_glob { &roots } else { &cwd_roots };
                if against.iter().any(|root| path_contains(cwd, &candidate, root)) {
                    return asks(
                        format!(
                            "Dangerous {command} operation detected: '{absolute}'\n\nThis command would remove a workspace directory (the working directory, an additional working directory, or one of their parent directories). This requires explicit approval and cannot be auto-allowed by permission rules."
                        ),
                        &format!("on working directory or its ancestor: {absolute}"),
                    );
                }
            }
        }
        if had_glob && REMOVAL_GLOB_END.is_match(&absolute) {
            let split = |value: &str| -> Vec<String> {
                SLASH_RUN.split(value).into_iter().map(str::to_owned).collect()
            };
            let named = |values: &[String]| -> usize {
                count_if(values, |value| !value.is_empty() && value != ".")
            };
            let absolute_parts = split(&absolute);
            let stripped_parts = split(&stripped);
            let traversed =
                named(&absolute_parts).cast_signed() - named(&stripped_parts).cast_signed();
            let contains_glob =
                count_if(&split(&relative_to_cwd), |value| GLOB_CHAR.is_match(value)).cast_signed();
            if traversed + contains_glob > 1 {
                return asks(
                    format!(
                        "Dangerous {command} operation detected: '{absolute}'\n\nThis command's glob pattern traverses directories that cannot be statically enumerated. This requires explicit approval and cannot be auto-allowed by permission rules."
                    ),
                    &format!("on statically-unresolvable target: {absolute}"),
                );
            }
        }
    }
    RemovalDecision::Passthrough(format!("No dangerous removals detected for {command} command"))
}

/// The character a quoted span, a comment body or a complete substitution is
/// masked with while shell text is split or scanned.
pub(crate) const SHELL_MASK: char = '\u{E020}';

/// The character before `index` opens a shell word (where an unquoted `#`
/// starts a comment): the start of the line or one of the shell's operators
/// and whitespace. Braces are reserved words, not operators, so `hi}#` is not
/// a comment.
pub fn shell_word_boundary(character: char) -> bool {
    // `\r` is not a boundary: the reference's schema rejects a control
    // character in a command before analysis reaches it.
    matches!(character, ' ' | '\t' | '\n' | ';' | '|' | '&' | '(' | ')')
}

/// Masks the spans that can hold no top-level separator: both quote kinds, a
/// backtick substitution and a `$(...)` substitution (nested parentheses and
/// a quoted `)` included). A `#` opens a comment only where the shell's lexer
/// does, decided from the masked text so a `)` that closed a substitution
/// does not start one; the comment body is masked and its newline is left
/// alone so it still separates commands.
pub fn mask_shell_text(chars: &[char]) -> Vec<char> {
    let mut masked = chars.to_vec();
    let mut quote: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if let Some(open) = quote {
            masked[index] = SHELL_MASK;
            if character == '\\' && open != '\'' && index + 1 < chars.len() {
                masked[index + 1] = SHELL_MASK;
                index += 2;
                continue;
            }
            if character == open {
                quote = None;
            }
            index += 1;
            continue;
        }
        match character {
            '\'' | '"' => {
                quote = Some(character);
                masked[index] = SHELL_MASK;
                index += 1;
            }
            '\\' => {
                masked[index] = SHELL_MASK;
                if index + 1 < chars.len() {
                    masked[index + 1] = SHELL_MASK;
                }
                index += 2;
            }
            '#' if index == 0 || shell_word_boundary(masked[index - 1]) => {
                index += 1;
                while index < chars.len() && chars[index] != '\n' {
                    masked[index] = SHELL_MASK;
                    index += 1;
                }
            }
            '`' => {
                masked[index] = SHELL_MASK;
                index += 1;
                while index < chars.len() {
                    masked[index] = SHELL_MASK;
                    if chars[index] == '\\' && index + 1 < chars.len() {
                        masked[index + 1] = SHELL_MASK;
                        index += 2;
                        continue;
                    }
                    if chars[index] == '`' {
                        index += 1;
                        break;
                    }
                    index += 1;
                }
            }
            // A process substitution runs a command: its body is walked by
            // the guard, and its separators are not top-level ones.
            '<' | '>' if chars.get(index + 1) == Some(&'(') => {
                masked[index] = SHELL_MASK;
                masked[index + 1] = SHELL_MASK;
                let mut depth = 1usize;
                let mut inner: Option<char> = None;
                index += 2;
                while index < chars.len() {
                    let character = chars[index];
                    masked[index] = SHELL_MASK;
                    if let Some(open) = inner {
                        if character == '\\' && open != '\'' && index + 1 < chars.len() {
                            masked[index + 1] = SHELL_MASK;
                            index += 2;
                            continue;
                        }
                        if character == open {
                            inner = None;
                        }
                        index += 1;
                        continue;
                    }
                    match character {
                        '\'' | '"' => inner = Some(character),
                        '\\' if index + 1 < chars.len() => {
                            masked[index + 1] = SHELL_MASK;
                            index += 2;
                            continue;
                        }
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                index += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
            }
            '$' if chars.get(index + 1) == Some(&'(') => {
                masked[index] = SHELL_MASK;
                masked[index + 1] = SHELL_MASK;
                let mut depth = 1usize;
                let mut inner: Option<char> = None;
                index += 2;
                while index < chars.len() {
                    let character = chars[index];
                    masked[index] = SHELL_MASK;
                    if let Some(open) = inner {
                        if character == '\\' && open != '\'' && index + 1 < chars.len() {
                            masked[index + 1] = SHELL_MASK;
                            index += 2;
                            continue;
                        }
                        if character == open {
                            inner = None;
                        }
                        index += 1;
                        continue;
                    }
                    match character {
                        '\'' | '"' => inner = Some(character),
                        '\\' if index + 1 < chars.len() => {
                            masked[index + 1] = SHELL_MASK;
                            index += 2;
                            continue;
                        }
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                index += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    masked
}

/// Splits a shell command at top-level separators, ignoring quoted text,
/// substitution bodies, a `#` comment's rest-of-line (its newline still
/// separates) and a `&` that belongs to a redirection (`2>&1`, `&>file`).
pub fn split_shell_parts(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let masked = mask_shell_text(&chars);
    let mut parts = Vec::new();
    let mut current = String::new();
    for (index, character) in chars.iter().copied().enumerate() {
        if masked[index] == character && matches!(character, ';' | '\n' | '&' | '|') {
            let previous = index.checked_sub(1).map(|at| masked[at]);
            let redirect = (character == '&'
                && (matches!(previous, Some('>' | '<')) || chars.get(index + 1) == Some(&'>')))
                // `>|` is the clobber redirect, not a pipe.
                || (character == '|' && previous == Some('>'));
            if !redirect {
                let text = current.trim();
                if !text.is_empty() {
                    parts.push(text.to_owned());
                }
                current.clear();
                continue;
            }
        }
        current.push(character);
    }
    let text = current.trim();
    if !text.is_empty() {
        parts.push(text.to_owned());
    }
    parts
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    /// The read-block sentence a host answers with; the test's mock host
    /// keeps the seam's sentence opaque.
    const READ_BLOCK_SENTENCE: &str = "the read block sentence";

    /// A host over one session cwd with no path rules: the path gate allows
    /// anything inside the cwd and refuses outside paths as the read block
    /// does.
    struct MockHost {
        cwd: PathBuf,
        additional: Vec<PathBuf>,
        block_reads: bool,
    }

    impl BashPermissionsHost for MockHost {
        fn cwd(&self) -> &Path {
            &self.cwd
        }

        fn additional_working_directories(&self) -> &[PathBuf] {
            &self.additional
        }

        fn block_reads_outside_working_directories(&self) -> bool {
            self.block_reads
        }

        fn em_decision(
            &self,
            raw: &str,
            _operation: PathOperation,
            _rules: &PathRules,
        ) -> PathDecision {
            let typed = PathBuf::from(raw);
            let resolved = if typed.is_absolute() {
                std::fs::canonicalize(&typed).unwrap_or(typed)
            } else {
                self.cwd.join(typed)
            };
            let canonical_cwd =
                std::fs::canonicalize(&self.cwd).unwrap_or_else(|_| self.cwd.clone());
            if resolved.starts_with(&self.cwd) || resolved.starts_with(&canonical_cwd) {
                PathDecision {
                    allowed: true,
                    reason: DecisionReason::Other { reason: String::new(), bash_miss_kind: None },
                    is_in_working_dir: Some(true),
                    resolved_path: resolved,
                }
            } else {
                PathDecision {
                    allowed: false,
                    reason: DecisionReason::SafetyCheck {
                        reason: READ_BLOCK_SENTENCE.to_owned(),
                        classifier_approvable: false,
                        circuit_breaker: Some("outsideReadsBlocked".to_owned()),
                    },
                    is_in_working_dir: Some(false),
                    resolved_path: resolved,
                }
            }
        }

        fn matching_path_rules(
            &self,
            _rules: &[AllowRule],
            _tool: &str,
            _path: &Path,
            _all_spellings: bool,
        ) -> Vec<AllowRule> {
            Vec::new()
        }

        fn read_block_sentence(&self) -> &'static str {
            READ_BLOCK_SENTENCE
        }
    }

    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// F649: an awk program-file flag's operand is not a read target, while a
    /// grep `-f` pattern file still is.
    #[test]
    fn awk_program_file_operands_are_not_read_targets() {
        for name in ["awk", "gawk", "mawk", "nawk"] {
            for args in [
                owned(&["-f", "prog.awk", "a.txt"]),
                owned(&["--file", "prog.awk", "a.txt"]),
                owned(&["--file=prog.awk", "a.txt"]),
                owned(&["-E", "prog.awk", "a.txt"]),
                owned(&["--exec=prog.awk", "a.txt"]),
            ] {
                assert_eq!(
                    command_targets(name, &args),
                    Some(vec!["a.txt".to_owned()]),
                    "{name} {args:?}"
                );
            }
            assert_eq!(
                command_targets(name, &owned(&["-fprog.awk", "a.txt"])),
                Some(vec!["a.txt".to_owned()]),
                "{name} attached first program-file flag"
            );
            assert_eq!(
                command_targets(name, &owned(&["'{print}'", "-fprog.awk", "a.txt"])),
                Some(vec!["a.txt".to_owned()]),
                "{name} attached flag after the program"
            );
            assert_eq!(
                command_targets(name, &owned(&["-v", "x=1", "'{print}'", "a.txt"])),
                Some(vec!["a.txt".to_owned()]),
                "{name} inline program"
            );
        }
        assert_eq!(
            command_targets("grep", &owned(&["-f", "/outside.txt", "a.txt"])),
            Some(vec!["/outside.txt".to_owned(), "a.txt".to_owned()])
        );
    }

    /// F649: under the read block the awk program-file operand no longer
    /// answers outside_reads_blocked; the in-tree data operand passes and the
    /// outside data operand still asks.
    #[test]
    fn awk_program_file_operands_pass_the_read_block_path_policy() {
        let nonce = uuid::Uuid::new_v4();
        let root = std::env::temp_dir().join(format!("hp-awk-policy-{nonce}"));
        let outside_root = std::env::temp_dir().join(format!("hp-awk-policy-outside-{nonce}"));
        let _ = std::fs::create_dir_all(&root);
        let _ = std::fs::create_dir_all(&outside_root);
        let outside = outside_root.join("outside.txt");
        let _ = std::fs::write(&outside, "OUT\n");
        let outside_text = outside.to_string_lossy().into_owned();
        let host = MockHost { cwd: root.clone(), additional: Vec::new(), block_reads: true };
        let rules = PathRules::default();
        let ctx = PolicyContext { host: &host, rules: &rules, effective_cwd: None };
        for args in [
            owned(&["-f", outside_text.as_str(), "a.txt"]),
            owned(&["--file", outside_text.as_str(), "a.txt"]),
            owned(&["--file=a.txt", "a.txt"]),
            owned(&["-f", "../outside.txt", "a.txt"]),
        ] {
            assert_eq!(
                per_command_policy("awk", &args, None, &ctx, false, None, false),
                PathPolicy::Pass,
                "awk {args:?}"
            );
        }
        let resolved_outside = std::fs::canonicalize(&outside)
            .map_or_else(|_| outside_text.clone(), |path| path.to_string_lossy().into_owned());
        let data = per_command_policy(
            "awk",
            &owned(&["'{print}'", outside_text.as_str()]),
            None,
            &ctx,
            false,
            None,
            false,
        );
        assert!(
            matches!(
                data,
                PathPolicy::Ask(ref ask)
                    if ask.blocked_path.as_deref() == Some(resolved_outside.as_str())
            ),
            "the outside data operand still asks: {data:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside_root);
    }

    #[test]
    fn the_redirect_operators_do_not_split_a_command() {
        // `&>` and `>|` are redirect operators, not separators.
        assert_eq!(split_shell_parts("echo hi &> out"), vec!["echo hi &> out"]);
        assert_eq!(split_shell_parts("echo hi >| out"), vec!["echo hi >| out"]);
    }

    #[test]
    fn the_shell_word_boundary_set_is_exact() {
        for character in [' ', '\t', '\n', ';', '|', '&', '(', ')'] {
            assert!(shell_word_boundary(character), "{character:?} opens a shell word");
        }
        for character in ['\r', '#', 'a', '{', '}', '-'] {
            assert!(!shell_word_boundary(character), "{character:?} sits inside a shell word");
        }
        // A `#` after a parenthesis opens a comment, and the rest of the line
        // is masked; removing the parens from the boundary set leaves it
        // visible.
        let chars: Vec<char> = "echo hi)#rest".chars().collect();
        let masked = mask_shell_text(&chars);
        assert_eq!(masked[8], '#');
        assert_eq!(masked[9], SHELL_MASK, "the comment after `)` is masked");
        // `\r` is not a boundary: a `#` after it opens nothing.
        let carriage: Vec<char> = "echo\r#x".chars().collect();
        let masked = mask_shell_text(&carriage);
        assert_ne!(masked[6], SHELL_MASK, "`\\r` does not open a comment");
    }

    /// Every module-level pattern literal must compile: a bad literal would
    /// silently degrade the policy's matching to no match.
    #[test]
    fn every_pattern_literal_compiles() {
        for (name, valid) in [
            ("SED_PRINT_SCRIPT", SED_PRINT_SCRIPT.is_valid()),
            ("SED_WRITE_FLAG", SED_WRITE_FLAG.is_valid()),
            ("SED_RANGE", SED_RANGE.is_valid()),
            ("SED_WRITE_AFTER_SLASH", SED_WRITE_AFTER_SLASH.is_valid()),
            ("SED_WRITE_WORD", SED_WRITE_WORD.is_valid()),
            ("SED_EDIT_FLAG", SED_EDIT_FLAG.is_valid()),
            ("DEV_FD_PATH", DEV_FD_PATH.is_valid()),
            ("PROC_SELF_FD_PATH", PROC_SELF_FD_PATH.is_valid()),
            ("NEGATIVE_NUMBER_FLAG", NEGATIVE_NUMBER_FLAG.is_valid()),
            ("RIPGREP_FILES_FLAG", RIPGREP_FILES_FLAG.is_valid()),
            ("FIND_NEWER_FLAG", FIND_NEWER_FLAG.is_valid()),
            ("PRIVATE_ROOT_PATH", PRIVATE_ROOT_PATH.is_valid()),
            ("DRIVE_ROOT", DRIVE_ROOT.is_valid()),
            ("DRIVE_ONE_SEGMENT", DRIVE_ONE_SEGMENT.is_valid()),
            ("PRIVATE_VAR_PREFIX", PRIVATE_VAR_PREFIX.is_valid()),
            ("PRIVATE_TMP_PREFIX", PRIVATE_TMP_PREFIX.is_valid()),
            ("PARENT_SEGMENT", PARENT_SEGMENT.is_valid()),
            ("GLOB_CLASS_OPEN", GLOB_CLASS_OPEN.is_valid()),
            ("ENV_PREFIX_NAME", ENV_PREFIX_NAME.is_valid()),
            ("ENV_PREFIX_SAFE", ENV_PREFIX_SAFE.is_valid()),
            ("SLASH_RUN", SLASH_RUN.is_valid()),
            ("GIT_ENV_UNSAFE", GIT_ENV_UNSAFE.is_valid()),
            ("GIT_UNSAFE_OPTION", GIT_UNSAFE_OPTION.is_valid()),
            ("GIT_ENV_SUFFIX", GIT_ENV_SUFFIX.is_valid()),
            ("REMOVAL_GLOB_TAIL", REMOVAL_GLOB_TAIL.is_valid()),
            ("REMOVAL_GLOB_END", REMOVAL_GLOB_END.is_valid()),
            ("REMOVAL_DOTDOT", REMOVAL_DOTDOT.is_valid()),
            ("REMOVAL_LONG_P", REMOVAL_LONG_P.is_valid()),
            ("REMOVAL_SHORT_P", REMOVAL_SHORT_P.is_valid()),
            ("REMOVAL_STAR_SLASH", REMOVAL_STAR_SLASH.is_valid()),
            ("GLOB_CHAR", GLOB_CHAR.is_valid()),
        ] {
            assert!(valid, "pattern {name} compiles");
        }
    }
}
