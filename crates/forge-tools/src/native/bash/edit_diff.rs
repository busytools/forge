//! The `bashEditDiff` engine moved from the claude-headless port: the
//! enablement gates, the read-only command analysis that decides when a
//! round skips the snapshot and the shadow-repository snapshot with the
//! diff shape a successful Bash result attaches.
//!
//! For the connector's Bash permission analyzer,
//! [`reference_read_only_command`] and the wrapper and timeout helpers it is
//! built from (`strip_wrapper_argv`, `timeout_prefix_end`,
//! `timeout_duration`, `stdbuf_prefix_end`, `simple_command_is_git`,
//! `simple_command_is_cd`) are exported at the `native::bash` module root.
//! The analyzer helpers its Cmr pass shares (`edit_contains_placeholder`,
//! `edit_owe`, `edit_lat`, `EDIT_DIFF_FIND_VALUE_FLAGS`) are exported beside
//! them. Everything session-shaped arrives through [`BashEditDiffHost`]: the
//! connector keeps the settings read, the temp root, the child git
//! resolution and the session and permission-mode values, and
//! [`begin_edit_diff`] runs the engine over that host.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use forge_primitives::permission::PermissionMode;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::native::js::{js_boolean_string, js_false_string};

use super::{
    BashEditDiffGuard, BashEditDiffHost, BashEditDiffSetting, CMDSUB_OUTPUT, Complexity, Node,
    Parser, SimpleCommand, TRACKED_VAR, assignment_allowed, classify, has_compound_statement,
    has_directory_change, has_subshell,
};

// The `bashEditDiff` object the reference attaches to a successful Bash
// result: its enablement gates, shadow-repo snapshots and diff shape.
const BASH_EDIT_DIFF_MAX_FILES: usize = 5;
const BASH_EDIT_DIFF_MAX_CHANGED: usize = 200;
const BASH_EDIT_DIFF_MAX_HUNK_LINES: usize = 400;
const BASH_EDIT_DIFF_MAX_HUNK_CHARS: usize = 64_000;
const BASH_EDIT_DIFF_MAX_DIFF_BYTES: usize = 1_000_000;
const BASH_EDIT_DIFF_MAX_FILES_SCANNED: usize = 50;
const BASH_EDIT_DIFF_MAX_FILE_BYTES: u64 = 20_000_000;
const BASH_EDIT_DIFF_MAX_OUTPUT: usize = 5_000_000;
const BASH_EDIT_DIFF_UNTRACKED_CHUNK: usize = 32_000;
const BASH_EDIT_DIFF_MAX_INDEX_BYTES: u64 = 256_000_000;
const BASH_EDIT_DIFF_INDEX_VALIDATION_MAX_OUTPUT: usize = 512_000_000;
const BASH_EDIT_DIFF_ROOT_NAME: &str = "bash-edit-diff";
const BASH_EDIT_DIFF_STALE_SECS: u64 = 2 * 24 * 60 * 60;
const BASH_EDIT_DIFF_GIT_TIMEOUT_MS: u64 = if cfg!(windows) { 2_000 } else { 750 };
const BASH_EDIT_DIFF_GIT_TIMEOUT: Duration = Duration::from_millis(BASH_EDIT_DIFF_GIT_TIMEOUT_MS);
const BASH_EDIT_DIFF_SETUP_TIMEOUT: Duration = Duration::from_secs(10);
const BASH_EDIT_DIFF_GIVE_UP_AFTER: u32 = 2;
const BASH_EDIT_DIFF_FIXED_FILE_LIMIT: u64 = 65_536;
const BASH_EDIT_DIFF_OBJECTS_MAX_DEPTH: usize = 5;
const BASH_EDIT_DIFF_SHADOW_ENTRIES: &[&str] =
    &["HEAD", "config", "config.global", "index", "index.lock", "info", "objects", "refs"];

/// `U2t`: whether a Bash round takes an edit diff. The environment variable is
/// the reference's tri-state boolean; then the first of the policy, flag and
/// user settings; then the default mode gate.
fn bash_edit_diff_enabled(host: &dyn BashEditDiffHost) -> bool {
    if let Some(value) = host.env_value("CLAUDE_CODE_BASH_EDIT_DIFF") {
        if js_boolean_string(&value) {
            return true;
        }
        if js_false_string(&value) {
            return false;
        }
    }
    let BashEditDiffSetting { first: first_setting, merged_false } =
        host.bash_edit_diff_setting(host.cwd());
    if first_setting.as_ref().and_then(Value::as_bool) == Some(false) || merged_false {
        return false;
    }
    if first_setting.as_ref().and_then(Value::as_bool) == Some(true) {
        return true;
    }
    bash_edit_diff_mode_gate(host.mode(), host.env_value("CLAUDE_CODE_THRIFTY_SONIC").as_deref())
}

/// `bAt`: the thrifty-sonic gate over the default mode arm. The environment
/// variable is the reference's tri-state override; the generic model/cohort
/// default stays on.
fn thrifty_sonic_enabled_from(value: Option<&str>) -> bool {
    if let Some(value) = value {
        if js_boolean_string(value) {
            return true;
        }
        if js_false_string(value) {
            return false;
        }
    }
    true
}

fn bash_edit_diff_mode_gate(mode: PermissionMode, thrifty_sonic: Option<&str>) -> bool {
    matches!(mode, PermissionMode::Auto | PermissionMode::BypassPermissions)
        && thrifty_sonic_enabled_from(thrifty_sonic)
}

/// What the reference's `gMe` scan finds outside single quotes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditDiffWordScan {
    None,
    Variable,
    Glob,
}

/// `gMe`: an unquoted `$NAME` reference or an unquoted glob in the command
/// text. The reference refuses to auto-allow a command carrying the first;
/// the second restricts the command to its glob-safe set.
fn edit_diff_word_scan(text: &str) -> EditDiffWordScan {
    let chars: Vec<char> = text.chars().collect();
    let mut single = false;
    let mut double = false;
    let mut backtick = false;
    let mut escaped = false;
    let mut at_word = true;
    let mut glob = false;
    let mut bracket = false;
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if escaped {
            escaped = false;
            at_word = false;
            index += 1;
            continue;
        }
        if character == '\\' && !single {
            if chars.get(index + 1) == Some(&'\n') {
                index += 2;
                continue;
            }
            escaped = true;
            index += 1;
            continue;
        }
        if backtick {
            if character == '`' {
                backtick = false;
                at_word = false;
            }
            index += 1;
            continue;
        }
        if character == '`' && !single {
            backtick = true;
            at_word = false;
            index += 1;
            continue;
        }
        if character == '#' && at_word && !single && !double {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            at_word = true;
            continue;
        }
        if character == '\'' && !double {
            single = !single;
            at_word = false;
            index += 1;
            continue;
        }
        if character == '"' && !single {
            double = !double;
            at_word = false;
            index += 1;
            continue;
        }
        if single {
            index += 1;
            continue;
        }
        if character == '$'
            && let Some(next) = chars.get(index + 1)
            && (next.is_ascii_alphabetic()
                || next.is_ascii_digit()
                || matches!(next, '_' | '@' | '*' | '#' | '?' | '!' | '$' | '-'))
        {
            return EditDiffWordScan::Variable;
        }
        if double {
            index += 1;
            continue;
        }
        if matches!(character, ' ' | '\t' | '\n' | '|' | '&' | ';' | '(' | ')' | '<' | '>') {
            bracket = false;
            at_word = true;
            index += 1;
            continue;
        }
        at_word = false;
        if character == '?' || character == '*' {
            glob = true;
            index += 1;
            continue;
        }
        if character == '[' {
            bracket = true;
            index += 1;
            continue;
        }
        if character == ']' && bracket {
            glob = true;
        }
        index += 1;
    }
    if glob { EditDiffWordScan::Glob } else { EditDiffWordScan::None }
}

/// `/^[A-Za-z0-9_.+-]+$/`: a `timeout` signal or kill-after value.
fn wrapper_value_token(word: &str) -> bool {
    !word.is_empty()
        && word.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '+' | '-')
        })
}

/// `/^\d+(?:\.\d+)?[smhd]?$/`: a `timeout` duration.
pub fn timeout_duration(word: &str) -> bool {
    let digits = word.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let mut rest = &word[digits..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let fraction = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if fraction == 0 {
            return false;
        }
        rest = &after_dot[fraction..];
    }
    rest.is_empty() || (rest.len() == 1 && matches!(rest, "s" | "m" | "h" | "d"))
}

/// `dMe`: the index of `timeout`'s duration operand, or `None` for an
/// option shape the reference cannot read statically.
pub fn timeout_prefix_end(argv: &[String]) -> Option<usize> {
    let mut at = 1;
    while at < argv.len() {
        let word = argv[at].as_str();
        let next = argv.get(at + 1).map(String::as_str);
        let long_value = ["--kill-after=", "--signal="]
            .iter()
            .any(|prefix| word.strip_prefix(prefix).is_some_and(wrapper_value_token));
        let short_fused = ["-k", "-s"]
            .iter()
            .any(|prefix| word.strip_prefix(prefix).is_some_and(wrapper_value_token));
        if matches!(word, "--foreground" | "--preserve-status" | "--verbose" | "-v")
            || long_value
            || short_fused
        {
            at += 1;
        } else if matches!(word, "--kill-after" | "--signal")
            && next.is_some_and(wrapper_value_token)
        {
            at += 2;
        } else if word == "--" {
            at += 1;
            break;
        } else if word.starts_with("--") {
            return None;
        } else if matches!(word, "-k" | "-s") && next.is_some_and(wrapper_value_token) {
            at += 2;
        } else if word.starts_with('-') {
            return None;
        } else {
            break;
        }
    }
    Some(at)
}

/// JS regex `.` excludes `\n`, `\r`, U+2028 and U+2029.
fn js_dot_excluded(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `dwr`: the index of `stdbuf`'s operand, when it has any option.
pub fn stdbuf_prefix_end(argv: &[String]) -> Option<usize> {
    let mut at = 1;
    while at < argv.len() {
        let word = argv[at].as_str();
        let mut chars = word.chars();
        let fused = chars.next() == Some('-')
            && matches!(chars.next(), Some('i' | 'o' | 'e'))
            && chars.next().is_some_and(|character| !js_dot_excluded(character));
        let long =
            ["--input=", "--output=", "--error="].iter().any(|prefix| word.starts_with(prefix));
        if matches!(word, "-i" | "-o" | "-e") && at + 1 < argv.len() {
            at += 2;
        } else if fused || long {
            at += 1;
        } else if word.starts_with('-') {
            return None;
        } else {
            break;
        }
    }
    (at > 1 && at < argv.len()).then_some(at)
}

/// `uwr`: the index of `env`'s operand, when it has any option or
/// assignment.
fn env_prefix_end(argv: &[String]) -> Option<usize> {
    let mut at = 1;
    while at < argv.len() {
        let word = argv[at].as_str();
        if (word.contains('=') && !word.starts_with('-')) || matches!(word, "-i" | "-0" | "-v") {
            at += 1;
        } else if word == "-u" && at + 1 < argv.len() {
            at += 2;
        } else if word.starts_with('-') {
            return None;
        } else {
            break;
        }
    }
    (at < argv.len()).then_some(at)
}

/// `Ip`: the argv with leading wrappers removed, as the reference's path
/// policy (`iwr`) and its cd-compound deny pre-pass (`OOt`) read it.
/// `time`, `nohup`, `timeout`, `nice`, `stdbuf`, `env` and `command` match
/// by basename, `builtin` and `noglob` as typed. `Cmr` keeps its own peel
/// (`cmr_peel_wrappers`) with the reference's refusal sentences.
pub fn strip_wrapper_argv(argv: &[String]) -> &[String] {
    let mut current = argv;
    loop {
        let Some(first) = current.first() else {
            return current;
        };
        let base = first.rsplit(['/', '\\']).next().unwrap_or(first.as_str());
        let step = if matches!(base, "time" | "nohup") {
            Some(if current.get(1).map(String::as_str) == Some("--") { 2 } else { 1 })
        } else if base == "timeout" {
            timeout_prefix_end(current).and_then(|at| {
                current.get(at).filter(|word| timeout_duration(word)).map(|_| at + 1)
            })
        } else if base == "nice" {
            let signed_integer = |word: &String| {
                let rest = word.strip_prefix('-').unwrap_or(word.as_str());
                !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
            };
            let dash_number = |word: &String| {
                word.strip_prefix('-').is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
                })
            };
            Some(
                if current.get(1).map(String::as_str) == Some("-n")
                    && current.get(2).is_some_and(signed_integer)
                {
                    if current.get(3).map(String::as_str) == Some("--") { 4 } else { 3 }
                } else if current.get(1).is_some_and(dash_number) {
                    if current.get(2).map(String::as_str) == Some("--") { 3 } else { 2 }
                } else if current.get(1).map(String::as_str) == Some("--") {
                    2
                } else {
                    1
                },
            )
        } else if base == "stdbuf" {
            stdbuf_prefix_end(current)
        } else if base == "env" {
            env_prefix_end(current)
        } else if base == "command" {
            let mut at = 1;
            while current.get(at).is_some_and(|word| {
                word.len() > 1
                    && word.starts_with('-')
                    && word[1..].bytes().all(|byte| byte == b'p')
            }) {
                at += 1;
            }
            if current.get(at).map(String::as_str) == Some("--") {
                at += 1;
            }
            if at >= current.len() || current[at].starts_with('-') { None } else { Some(at) }
        } else if first.as_str() == "builtin" {
            let at = if current.get(1).map(String::as_str) == Some("--") { 2 } else { 1 };
            (at < current.len()).then_some(at)
        } else if first.as_str() == "noglob" {
            (current.len() > 1).then_some(1)
        } else {
            None
        };
        match step {
            Some(step) if step < current.len() => current = &current[step..],
            Some(_) => return &current[current.len()..],
            None => return current,
        }
    }
}

/// `kOt`: the argv with leading transparent wrappers (`command`, `builtin`,
/// `noglob`) removed, as the reference's allow tables see it.
fn strip_command_wrappers(argv: &[String]) -> &[String] {
    let mut current = argv;
    loop {
        match current.first().map(String::as_str) {
            Some("command") => {
                let mut index = 1;
                while current.get(index).is_some_and(|word| {
                    word.starts_with('-')
                        && word.len() > 1
                        && word[1..].bytes().all(|byte| byte == b'p')
                }) {
                    index += 1;
                }
                if current.get(index).map(String::as_str) == Some("--") {
                    index += 1;
                }
                if index >= current.len() || current[index].starts_with('-') {
                    return current;
                }
                current = &current[index..];
            }
            Some("builtin") => {
                let index = if current.get(1).map(String::as_str) == Some("--") { 2 } else { 1 };
                if index >= current.len() {
                    return current;
                }
                current = &current[index..];
            }
            Some("noglob") => {
                if current.len() <= 1 {
                    return current;
                }
                current = &current[1..];
            }
            _ => return current,
        }
    }
}

/// `wOt`: an `&` operator anywhere under a program/list/pipeline, which
/// defers execution past the approval-time check.
fn has_deferred_background(node: &Node) -> bool {
    if !matches!(node.kind.as_str(), "program" | "list" | "pipeline" | "redirected_statement") {
        return false;
    }
    node.children.iter().any(|child| child.kind == "&" || has_deferred_background(child))
}

pub fn simple_command_is_git(command: &SimpleCommand) -> bool {
    let text = command.text.trim();
    if text == "git" || text.starts_with("git ") {
        return true;
    }
    let argv = strip_command_wrappers(&command.argv);
    if argv.first().map(String::as_str) == Some("git") {
        return true;
    }
    argv.first().map(String::as_str) == Some("xargs") && argv.iter().any(|word| word == "git")
}

pub fn simple_command_is_cd(command: &SimpleCommand) -> bool {
    let argv = strip_command_wrappers(&command.argv);
    argv.first().is_some_and(|word| matches!(word.as_str(), "cd" | "pushd" | "popd" | "chdir"))
}

enum GitDirTrust {
    Trusted,
    Plantable,
    Oversized,
    None,
}

/// `g`: a `.git` directory whose HEAD names a ref or an object id, whose
/// `objects` and `refs` directories exist and are traversable, and with no
/// `commondir` file.
fn trusted_git_directory(git_dir: &Path) -> bool {
    if !valid_git_head_file(&git_dir.join("HEAD")) {
        return false;
    }
    for child in ["objects", "refs"] {
        let Ok(meta) = std::fs::metadata(git_dir.join(child)) else {
            return false;
        };
        if !meta.is_dir() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return false;
            }
        }
    }
    std::fs::symlink_metadata(git_dir.join("commondir")).is_err()
}

/// `u`: a directory whose HEAD is a small file naming a ref or a full object
/// id, the trusted redirect target of a `.git` file or symlink.
fn valid_git_head_file(path: &Path) -> bool {
    static REF_HEAD: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static OBJECT_HEAD: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let ref_head = REF_HEAD.get_or_init(|| regex::Regex::new(r"^ref:[ \t]*refs/").ok());
    let object_head = OBJECT_HEAD
        .get_or_init(|| regex::Regex::new(r"^[0-9a-f]{40}([0-9a-f]{24})?[ \t\n\r]*$").ok());
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > 4096 {
        return false;
    }
    let Ok(contents) = std::fs::read(path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&contents);
    let head: String = text.chars().take(255).collect();
    ref_head.as_ref().is_some_and(|pattern| pattern.is_match(&head))
        || object_head.as_ref().is_some_and(|pattern| pattern.is_match(&head))
}

/// `y`: bare-repository indicators at a directory - a `HEAD` file or link,
/// or an `objects`/`refs` directory - with no `.git` wrapping them.
fn has_bare_repo_indicators(dir: &Path) -> bool {
    if let Ok(meta) = std::fs::symlink_metadata(dir.join("HEAD"))
        && (meta.is_file() || meta.file_type().is_symlink())
    {
        return true;
    }
    ["objects", "refs"].iter().any(|name| std::fs::metadata(dir.join(name)).is_ok())
}

/// `p`: how far a `.git` redirect target can be trusted. A target inside the
/// session directory or carrying no `.git` component is plantable; a target
/// under a `.git` component is trusted only when its HEAD is a valid git
/// head file.
fn git_redirect_target_trust(target: &Path, cwd: &Path) -> GitDirTrust {
    let Ok(canonical) = std::fs::canonicalize(target) else {
        return GitDirTrust::Plantable;
    };
    if canonical == cwd || canonical.starts_with(cwd) {
        return GitDirTrust::Plantable;
    }
    let has_git_component = canonical.components().any(|component| {
        matches!(
            component,
            std::path::Component::Normal(part)
                if part.to_string_lossy().eq_ignore_ascii_case(".git")
        )
    });
    if !has_git_component {
        return GitDirTrust::Plantable;
    }
    if valid_git_head_file(&canonical.join("HEAD")) {
        GitDirTrust::Trusted
    } else {
        GitDirTrust::None
    }
}

/// `b`: the trust state of the `.git` entry at a directory.
fn git_dir_trust(dir: &Path, cwd: &Path) -> GitDirTrust {
    let dotgit = dir.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dotgit) else {
        return GitDirTrust::None;
    };
    if meta.file_type().is_symlink() {
        let Ok(target) = std::fs::read_link(&dotgit) else {
            return GitDirTrust::Plantable;
        };
        let resolved = if target.is_absolute() { target } else { dir.join(target) };
        return git_redirect_target_trust(&resolved, cwd);
    }
    if meta.is_file() {
        if meta.len() > 4096 {
            return GitDirTrust::Oversized;
        }
        let Ok(contents) = std::fs::read(&dotgit) else {
            return GitDirTrust::None;
        };
        if contents.contains(&0) {
            return GitDirTrust::Plantable;
        }
        let text = String::from_utf8_lossy(&contents);
        let Some(rest) = text.strip_prefix("gitdir: ") else {
            return GitDirTrust::None;
        };
        let raw = rest.trim_end_matches(['\r', '\n']);
        let path = Path::new(raw);
        let resolved = if path.is_absolute() { path.to_path_buf() } else { dir.join(path) };
        return git_redirect_target_trust(&resolved, cwd);
    }
    if meta.is_dir() {
        return if trusted_git_directory(&dotgit) {
            GitDirTrust::Trusted
        } else {
            GitDirTrust::None
        };
    }
    GitDirTrust::None
}

/// `nDe`: whether the session directory makes git commands untrusted for the
/// read-only auto-allow. A trusted `.git` at the directory answers no; a
/// plantable redirect or bare-repo indicators answer yes.
fn git_bare_repo_gate(cwd: &Path) -> bool {
    // A relative cwd fails closed rather than anchoring the ancestor walk at
    // `""`; an absolute cwd normalises as written rather than resolving
    // against the process working directory (hard rule 14).
    if cwd.is_relative() {
        return true;
    }
    let current =
        std::fs::canonicalize(cwd).unwrap_or_else(|_| lexical_absolute(cwd, Path::new("")));
    let boundary = current.clone();
    match git_dir_trust(&current, &boundary) {
        GitDirTrust::Trusted => return false,
        GitDirTrust::Plantable | GitDirTrust::Oversized => return true,
        GitDirTrust::None => {}
    }
    let mut directory = current;
    loop {
        if has_bare_repo_indicators(&directory) {
            return true;
        }
        let Some(parent) = directory.parent() else {
            break;
        };
        if parent == directory {
            break;
        }
        match git_dir_trust(parent, &boundary) {
            GitDirTrust::Trusted => return false,
            GitDirTrust::Plantable | GitDirTrust::Oversized => return true,
            GitDirTrust::None => {}
        }
        directory = parent.to_path_buf();
    }
    false
}

/// The reference `mOt` safeFlags tables for the command shapes the port
/// models, transcribed from the pinned reference (`chunk-dt8bvbsd.js`,
/// `chunk-vnh9hg8q.js`). A flag maps to its value kind: `none` takes no
/// value, `number` digits, `string` any, `char` one UTF-16 unit, `{}` and
/// `EOF` their literal text.
const EDIT_FLAG_TABLE_DATA: &[(&str, &str)] = &[
    (
        "xargs",
        concat!(
            "-I:{} -n:number -P:number -L:number -s:number -E:EOF -0:none -t:none -r:none -x:none",
            " -d:char",
        ),
    ),
    (
        "git diff",
        concat!(
            "--stat:none --numstat:none --shortstat:none --name-only:none --name-status:none",
            " --color:none --no-color:none --dirstat:none --summary:none --patch-with-stat:none",
            " --word-diff:none --word-diff-regex:string --color-words:none --no-renames:none",
            " --no-ext-diff:none --check:none --ws-error-highlight:string --full-index:none",
            " --binary:none --abbrev:number --break-rewrites:none --find-renames:none",
            " --find-copies:none --find-copies-harder:none --irreversible-delete:none",
            " --diff-algorithm:string --histogram:none --patience:none --minimal:none",
            " --ignore-space-at-eol:none --ignore-space-change:none --ignore-all-space:none",
            " --ignore-blank-lines:none --inter-hunk-context:number --function-context:none",
            " --exit-code:none --quiet:none --cached:none --staged:none --pickaxe-regex:none",
            " --pickaxe-all:none --no-index:none --relative:string --diff-filter:string -p:none -u:none",
            " -s:none -M:none -C:none -B:none -D:none -l:none -S:string -G:string -O:string -R:none",
        ),
    ),
    (
        "git log",
        concat!(
            "--oneline:none --graph:none --decorate:none --no-decorate:none --date:string",
            " --relative-date:none --all:none --branches:none --tags:none --remotes:none --since:string",
            " --after:string --until:string --before:string --max-count:number -n:number --stat:none",
            " --numstat:none --shortstat:none --name-only:none --name-status:none --color:none",
            " --no-color:none --patch:none -p:none --no-patch:none --no-ext-diff:none -s:none",
            " --author:string --committer:string --grep:string --abbrev-commit:none --full-history:none",
            " --dense:none --sparse:none --simplify-merges:none --ancestry-path:none --source:none",
            " --first-parent:none --merges:none --no-merges:none --reverse:none --walk-reflogs:none",
            " --skip:number --max-age:number --min-age:number --no-min-parents:none",
            " --no-max-parents:none --follow:none --no-walk:none --left-right:none --cherry-mark:none",
            " --cherry-pick:none --boundary:none --topo-order:none --date-order:none",
            " --author-date-order:none --pretty:string --format:string --diff-filter:string -S:string",
            " -G:string --pickaxe-regex:none --pickaxe-all:none",
        ),
    ),
    (
        "git status",
        concat!(
            "--short:none -s:none --branch:none -b:none --porcelain:none --long:none --verbose:none",
            " -v:none --untracked-files:string -u:string --ignored:none --ignore-submodules:string",
            " --column:none --no-column:none --ahead-behind:none --no-ahead-behind:none --renames:none",
            " --no-renames:none --find-renames:string -M:string",
        ),
    ),
    (
        "file",
        concat!(
            "--brief:none -b:none --mime:none -i:none --mime-type:none --mime-encoding:none",
            " --apple:none --check-encoding:none -c:none --exclude:string --exclude-quiet:string",
            " --print0:none -0:none -F:string --separator:string --help:none --version:none -v:none",
            " --no-dereference:none -h:none --dereference:none -L:none --keep-going:none -k:none",
            " --list:none -l:none --no-buffer:none -n:none --preserve-date:none -p:none --raw:none",
            " -r:none -s:none --special-files:none",
        ),
    ),
    (
        "sed",
        concat!(
            "--expression:string -e:string --quiet:none --silent:none -n:none --regexp-extended:none",
            " -r:none --posix:none -E:none --line-length:number -l:number --zero-terminated:none",
            " -z:none --separate:none -s:none --unbuffered:none -u:none --debug:none --help:none",
            " --version:none",
        ),
    ),
    (
        "sort",
        concat!(
            "--ignore-leading-blanks:none -b:none --dictionary-order:none -d:none --ignore-case:none",
            " -f:none --general-numeric-sort:none -g:none --human-numeric-sort:none -h:none",
            " --ignore-nonprinting:none -i:none --month-sort:none -M:none --numeric-sort:none -n:none",
            " --random-sort:none -R:none --reverse:none -r:none --sort:string --stable:none -s:none",
            " --unique:none -u:none --version-sort:none -V:none --zero-terminated:none -z:none",
            " --key:string -k:string --field-separator:string -t:string --check:none -c:none",
            " --check-char-order:none -C:none --merge:none -m:none --buffer-size:string -S:string",
            " --parallel:number --batch-size:number --help:none --version:none",
        ),
    ),
    (
        "man",
        concat!(
            "-a:none --all:none -d:none -f:none --whatis:none -h:none -k:none --apropos:none -w:none",
            " -S:string -s:string",
        ),
    ),
    ("help", "-d:none"),
    (
        "netstat",
        concat!(
            "-a:none -L:none -l:none -n:none -f:string -g:none -i:none -I:string -s:none -r:none",
            " -m:none -v:none",
        ),
    ),
    (
        "ps",
        concat!(
            "-e:none -A:none -a:none -d:none -N:none --deselect:none -f:none -F:none -l:none -j:none",
            " -y:none -w:none -ww:none --width:number -c:none -H:none --forest:none --headers:none",
            " --no-headers:none -n:string --sort:string -L:none -T:none -m:none -C:string -G:string",
            " -g:string -p:string --pid:string -q:string --quick-pid:string -s:string --sid:string",
            " -t:string --tty:string -U:string -u:string --user:string --help:none --info:none -V:none",
            " --version:none",
        ),
    ),
    (
        "base64",
        concat!(
            "-d:none -D:none --decode:none -b:number --break:number -w:number --wrap:number -i:string",
            " --input:string --ignore-garbage:none -h:none --help:none --version:none",
        ),
    ),
    (
        "grep",
        concat!(
            "-e:string --regexp:string -f:string --file:string -F:none --fixed-strings:none -G:none",
            " --basic-regexp:none -E:none --extended-regexp:none -P:none --perl-regexp:none -i:none",
            " --ignore-case:none --no-ignore-case:none -v:none --invert-match:none -w:none",
            " --word-regexp:none -x:none --line-regexp:none -c:none --count:none --color:string",
            " --colour:string -L:none --files-without-match:none -l:none --files-with-matches:none",
            " -m:number --max-count:number -o:none --only-matching:none -q:none --quiet:none",
            " --silent:none -s:none --no-messages:none -b:none --byte-offset:none -H:none",
            " --with-filename:none -h:none --no-filename:none --label:string -n:none --line-number:none",
            " -T:none --initial-tab:none -u:none --unix-byte-offsets:none -Z:none --null:none -z:none",
            " --null-data:none -A:number --after-context:number -B:number --before-context:number",
            " -C:number --context:number --group-separator:string --no-group-separator:none -a:none",
            " --text:none --binary-files:string -I:none -D:string --devices:string -d:string",
            " --directories:string --exclude:string --exclude-from:string --exclude-dir:string",
            " --include:string -r:none --recursive:none -R:none --dereference-recursive:none",
            " --line-buffered:none -U:none --binary:none --help:none -V:none --version:none",
        ),
    ),
    (
        "rg",
        concat!(
            "-e:string --regexp:string -f:string -i:none --ignore-case:none -S:none --smart-case:none",
            " -F:none --fixed-strings:none -w:none --word-regexp:none -v:none --invert-match:none",
            " -c:none --count:none -l:none --files-with-matches:none --files-without-match:none -n:none",
            " --line-number:none -o:none --only-matching:none -A:number --after-context:number",
            " -B:number --before-context:number -C:number --context:number -H:none -h:none",
            " --heading:none --no-heading:none -q:none --quiet:none --column:none -g:string",
            " --glob:string -t:string --type:string -T:string --type-not:string --type-list:none",
            " --hidden:none --no-ignore:none -u:none -m:number --max-count:number -d:number",
            " --max-depth:number -a:none --text:none -L:none --follow:none --color:string --json:none",
            " --stats:none --help:none --version:none --debug:none --:none",
        ),
    ),
    (
        "sha256sum",
        concat!(
            "-b:none --binary:none -t:none --text:none -c:none --check:none --ignore-missing:none",
            " --quiet:none --status:none --strict:none -w:none --warn:none --tag:none -z:none",
            " --zero:none --help:none --version:none",
        ),
    ),
    (
        "tree",
        concat!(
            "-a:none -d:none -l:none -f:none -x:none -L:number -P:string -I:string --gitignore:none",
            " --gitfile:string --ignore-case:none --matchdirs:none --metafirst:none --prune:none",
            " --info:none --infofile:string --noreport:none --charset:string --filelimit:number -q:none",
            " -N:none -Q:none -p:none -u:none -g:none -s:none -h:none --si:none --du:none -D:none",
            " --timefmt:string -F:none --inodes:none --device:none -v:none -t:none -c:none -U:none",
            " -r:none --dirsfirst:none --filesfirst:none --sort:string -i:none -A:none -S:none -n:none",
            " -C:none -X:none -J:none -H:string --nolinks:none --hintro:string --houtro:string",
            " -T:string --hyperlink:none --scheme:string --authority:string --fromfile:none",
            " --fromtabfile:none --fflinks:none --help:none --version:none",
        ),
    ),
    (
        "date",
        concat!(
            "-d:string --date:string -r:string --reference:string -u:none --utc:none --universal:none",
            " -I:none --iso-8601:string -R:none --rfc-email:none --rfc-3339:string --debug:none",
            " --help:none --version:none",
        ),
    ),
    (
        "hostname",
        concat!(
            "-f:none --fqdn:none --long:none -s:none --short:none -i:none --ip-address:none -I:none",
            " --all-ip-addresses:none -a:none --alias:none -d:none --domain:none -A:none",
            " --all-fqdns:none -v:none --verbose:none -h:none --help:none -V:none --version:none",
        ),
    ),
    (
        "lsof",
        concat!(
            "-?:none -h:none -v:none -a:none -b:none -C:none -l:none -n:none -N:none -O:none -P:none",
            " -Q:none -R:none -t:none -U:none -V:none -X:none -H:none -E:none -F:none -g:none -i:none",
            " -K:none -L:none -o:none -r:none -s:none -S:none -T:none -x:none -A:string -c:string",
            " -d:string -e:string -k:string -p:string -u:string",
        ),
    ),
    (
        "pgrep",
        concat!(
            "-d:string --delimiter:string -l:none --list-name:none -a:none --list-full:none -v:none",
            " --inverse:none -w:none --lightweight:none -c:none --count:none -f:none --full:none",
            " -g:string --pgroup:string -G:string --group:string -i:none --ignore-case:none -n:none",
            " --newest:none -o:none --oldest:none -O:string --older:string -P:string --parent:string",
            " -s:string --session:string -t:string --terminal:string -u:string --euid:string -U:string",
            " --uid:string -x:none --exact:none -F:string --pidfile:string -L:none --logpidfile:none",
            " -r:string --runstates:string --ns:string --nslist:string --help:none -V:none",
            " --version:none",
        ),
    ),
    ("tput", "-T:string -V:none -x:none"),
    (
        "ss",
        concat!(
            "-h:none --help:none -V:none --version:none -n:none --numeric:none -a:none --all:none",
            " -l:none --listening:none -o:none --options:none -e:none --extended:none -m:none",
            " --memory:none -p:none --processes:none -i:none --info:none -s:none --summary:none -4:none",
            " --ipv4:none -6:none --ipv6:none -0:none --packet:none -t:none --tcp:none -M:none",
            " --mptcp:none -S:none --sctp:none -u:none --udp:none -d:none --dccp:none -w:none",
            " --raw:none -x:none --unix:none --tipc:none --vsock:none -f:string --family:string",
            " -A:string --query:string --socket:string -Z:none --context:none -z:none --contexts:none",
            " -b:none --bpf:none -E:none --events:none -H:none --no-header:none -O:none --oneline:none",
            " --tipcinfo:none --tos:none --cgroup:none --inet-sockopt:none",
        ),
    ),
    (
        "fd",
        concat!(
            "-h:none --help:none -V:none --version:none -H:none --hidden:none -I:none --no-ignore:none",
            " --no-ignore-vcs:none --no-ignore-parent:none -s:none --case-sensitive:none -i:none",
            " --ignore-case:none -g:none --glob:none --regex:none -F:none --fixed-strings:none -a:none",
            " --absolute-path:none -L:none --follow:none -p:none --full-path:none -0:none --print0:none",
            " -d:number --max-depth:number --min-depth:number --exact-depth:number -t:string",
            " --type:string -e:string --extension:string -S:string --size:string",
            " --changed-within:string --changed-before:string -o:string --owner:string -E:string",
            " --exclude:string --ignore-file:string -c:string --color:string -j:number --threads:number",
            " --max-buffer-time:string --max-results:number -1:none -q:none --quiet:none",
            " --show-errors:none --strip-cwd-prefix:none --one-file-system:none --prune:none",
            " --search-path:string --base-directory:string --path-separator:string --batch-size:number",
            " --no-require-git:none --hyperlink:string --and:string --format:string",
        ),
    ),
    (
        "pyright",
        concat!(
            "--outputjson:none --pythonversion:string --pythonplatform:string --level:string",
            " --stats:none --verbose:none --version:none --dependencies:none --warnings:none",
        ),
    ),
    (
        "docker logs",
        concat!(
            "--follow:none -f:none --tail:string -n:string --timestamps:none -t:none --since:string",
            " --until:string --details:none",
        ),
    ),
    ("docker inspect", "--format:string -f:string --type:string --size:none -s:none"),
    (
        "test",
        concat!(
            "-b:string -c:string -d:string -e:string -f:string -g:string -G:string -h:string -k:string",
            " -L:string -N:string -O:string -p:string -r:string -s:string -S:string -t:string -u:string",
            " -w:string -x:string -z:string -n:string -eq:string -ne:string -lt:string -le:string",
            " -gt:string -ge:string -nt:string -ot:string -ef:string",
        ),
    ),
];

/// One flag value kind validated by the reference's `lr` (`eet`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditFlag {
    None,
    Number,
    Text,
    Char,
    Braces,
    Eof,
}

/// The parsed safeFlags tables, keyed by `mOt` table name.
fn edit_flag_tables() -> &'static HashMap<&'static str, Vec<(&'static str, EditFlag)>> {
    static TABLES: OnceLock<HashMap<&'static str, Vec<(&'static str, EditFlag)>>> = OnceLock::new();
    TABLES.get_or_init(|| {
        EDIT_FLAG_TABLE_DATA
            .iter()
            .map(|(key, spec)| {
                let flags = spec
                    .split_whitespace()
                    .filter_map(|entry| {
                        let (flag, kind) = entry.split_once(':')?;
                        let kind = match kind {
                            "none" => EditFlag::None,
                            "number" => EditFlag::Number,
                            "string" => EditFlag::Text,
                            "char" => EditFlag::Char,
                            "{}" => EditFlag::Braces,
                            "EOF" => EditFlag::Eof,
                            _ => return None,
                        };
                        Some((flag, kind))
                    })
                    .collect();
                (*key, flags)
            })
            .collect()
    })
}

/// `r.regex`: only `hostname` carries one among the modelled tables.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditTableRegex {
    None,
    Hostname,
}

/// `additionalCommandIsDangerousCallback` for the modelled tables.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditTableCallback {
    None,
    GitLogFormat,
    Sed,
    Man,
    Help,
    Ps,
    Date,
    Lsof,
    Tput,
    Ss,
    Pyright,
    Docker,
    Test,
}

/// One `mOt` table entry's metadata beside its safeFlags.
#[derive(Clone, Copy)]
struct EditTableSpec {
    respects_double_dash: bool,
    regex: EditTableRegex,
    callback: EditTableCallback,
}

/// A table spec with the common defaults spelled once.
const fn edit_spec(
    callback: EditTableCallback,
    regex: EditTableRegex,
    respects_double_dash: bool,
) -> EditTableSpec {
    EditTableSpec { respects_double_dash, regex, callback }
}

/// The `mOt` keys the allow decision consults, in the reference's order.
const EDIT_TABLE_KEYS: &[(&str, EditTableSpec)] = &[
    (
        "xargs",
        EditTableSpec {
            respects_double_dash: true,
            regex: EditTableRegex::None,
            callback: EditTableCallback::None,
        },
    ),
    (
        "git diff",
        EditTableSpec {
            respects_double_dash: true,
            regex: EditTableRegex::None,
            callback: EditTableCallback::None,
        },
    ),
    (
        "git log",
        EditTableSpec {
            respects_double_dash: true,
            regex: EditTableRegex::None,
            callback: EditTableCallback::GitLogFormat,
        },
    ),
    (
        "git status",
        EditTableSpec {
            respects_double_dash: true,
            regex: EditTableRegex::None,
            callback: EditTableCallback::None,
        },
    ),
    (
        "file",
        EditTableSpec {
            respects_double_dash: true,
            regex: EditTableRegex::None,
            callback: EditTableCallback::None,
        },
    ),
    (
        "sed",
        EditTableSpec {
            respects_double_dash: true,
            regex: EditTableRegex::None,
            callback: EditTableCallback::Sed,
        },
    ),
    (
        "sort",
        EditTableSpec {
            respects_double_dash: true,
            regex: EditTableRegex::None,
            callback: EditTableCallback::None,
        },
    ),
    (
        "man",
        EditTableSpec {
            respects_double_dash: true,
            regex: EditTableRegex::None,
            callback: EditTableCallback::Man,
        },
    ),
    ("help", edit_spec(EditTableCallback::Help, EditTableRegex::None, true)),
    ("netstat", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("ps", edit_spec(EditTableCallback::Ps, EditTableRegex::None, true)),
    ("base64", edit_spec(EditTableCallback::None, EditTableRegex::None, false)),
    ("grep", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("egrep", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("fgrep", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("rg", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("sha256sum", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("sha1sum", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("md5sum", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("tree", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("date", edit_spec(EditTableCallback::Date, EditTableRegex::None, true)),
    ("hostname", edit_spec(EditTableCallback::None, EditTableRegex::Hostname, true)),
    ("lsof", edit_spec(EditTableCallback::Lsof, EditTableRegex::None, true)),
    ("pgrep", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("tput", edit_spec(EditTableCallback::Tput, EditTableRegex::None, true)),
    ("ss", edit_spec(EditTableCallback::Ss, EditTableRegex::None, true)),
    ("fd", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("fdfind", edit_spec(EditTableCallback::None, EditTableRegex::None, true)),
    ("pyright", edit_spec(EditTableCallback::Pyright, EditTableRegex::None, false)),
    ("docker logs", edit_spec(EditTableCallback::Docker, EditTableRegex::None, true)),
    ("docker inspect", edit_spec(EditTableCallback::Docker, EditTableRegex::None, true)),
    ("test", edit_spec(EditTableCallback::Test, EditTableRegex::None, false)),
];

/// `Mwr`: the commands the reference still admits when the command text
/// carries an unquoted glob.
const EDIT_DIFF_GLOB_SAFE: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "wc",
    "stat",
    "grep",
    "egrep",
    "fgrep",
    "diff",
    "du",
    "df",
    "echo",
    "strings",
    "hexdump",
    "od",
    "nl",
    "cut",
    "column",
    "tr",
    "tac",
    "rev",
    "cmp",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "sha256sum",
    "sha1sum",
    "md5sum",
    "cd",
];

/// `vwr`: the find flags that write or execute, which the reference refuses
/// to auto-allow.
const EDIT_DIFF_FIND_REJECTS: &[&str] = &[
    "-delete",
    "-exec",
    "-execdir",
    "-ok",
    "-okdir",
    "-fprint",
    "-fprint0",
    "-fls",
    "-fprintf",
    "-files0-from",
];

/// `vOt`'s read-only answer: every semantic command fits the reference's
/// redirect, env and allow tables, with no glued statement, subshell or
/// deferred background. `cwd` is present for the snapshot gate's git bare-repo
/// check; the permission gate has none.
pub fn reference_read_only_command(command: &str, cwd: Option<&Path>) -> bool {
    let (complexity, tree) = classify(command);
    let Complexity::Simple { commands, bare_assignment_names } = complexity else {
        return false;
    };
    if let Some(tree) = &tree
        && (has_subshell(tree) || has_compound_statement(tree) || has_deferred_background(tree))
    {
        return false;
    }
    if bare_assignment_names.iter().any(|name| !assignment_allowed(&format!("{name}="))) {
        return false;
    }
    let whole_scan = edit_diff_word_scan(command);
    if whole_scan == EditDiffWordScan::Variable {
        return false;
    }
    if commands.is_empty() {
        return false;
    }
    let has_cd = has_directory_change(command) || commands.iter().any(simple_command_is_cd);
    let has_git = commands.iter().any(simple_command_is_git);
    if has_cd && has_git {
        return false;
    }
    if let Some(cwd) = cwd
        && has_git
        && git_bare_repo_gate(cwd)
    {
        return false;
    }
    commands.iter().all(|simple| edit_diff_simple_command_allowed(simple, whole_scan))
}

/// `N$e`: whether the reference's read-only analyzer (`vOt` with `lP`'s
/// directory-change flag) answers `allow` for this command. The edit-diff
/// snapshot gate skips exactly when this is true.
fn edit_diff_command_allowed(command: &str, cwd: &Path) -> bool {
    reference_read_only_command(command, Some(cwd))
}

fn edit_diff_simple_command_allowed(command: &SimpleCommand, whole_scan: EditDiffWordScan) -> bool {
    // `Hwr` plus the reference's `/dev/null`, numeric `>&N` and device
    // refusals: every other redirect target is a write or an untrusted path.
    for redirect in &command.redirects {
        let operator = redirect.operator.as_str();
        let target = redirect.target.as_str();
        if target.starts_with("/dev/tcp/") || target.starts_with("/dev/udp/") {
            return false;
        }
        let allowed = matches!(operator, "<" | "<<" | "<&" | "<<<")
            || target == "/dev/null"
            || (operator == ">&"
                && !target.is_empty()
                && target.bytes().all(|byte| byte.is_ascii_digit()));
        if !allowed {
            return false;
        }
    }
    for (name, _) in &command.env_vars {
        if !assignment_allowed(&format!("{name}=")) {
            return false;
        }
    }
    if command.argv.is_empty() {
        return false;
    }
    let argv = strip_command_wrappers(&command.argv);
    let Some(first) = argv.first() else {
        return false;
    };
    let base = first.as_str();
    let per_command_scan = edit_diff_word_scan(&command.text);
    let globbing = per_command_scan == EditDiffWordScan::Glob
        || (whole_scan == EditDiffWordScan::Glob
            && command.argv.iter().any(|word| edit_word_has_glob_token(word)));
    if globbing {
        return EDIT_DIFF_GLOB_SAFE.contains(&base);
    }
    if let Some(allowed) = edit_diff_awr(argv) {
        return allowed;
    }
    edit_iwr(edit_strip_text_wrappers(&command.text))
}

/// `Bi`: the analyzer's command-substitution and tracked-variable placeholders.
pub fn edit_contains_placeholder(word: &str) -> bool {
    word.contains(CMDSUB_OUTPUT) || word.contains(TRACKED_VAR)
}

/// `/[*?]|\[.*\]/` against one argv word.
fn edit_word_has_glob_token(word: &str) -> bool {
    static BRACKET_GLOB: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\[[^\n\r\u{2028}\u{2029}]*\]").ok());
    word.chars().any(|c| c == '*' || c == '?')
        || BRACKET_GLOB.as_ref().is_some_and(|re| re.is_match(word))
}

/// `Bwr`: leading `command`/`builtin`/`noglob` wrappers stripped from the
/// command text.
fn edit_strip_text_wrappers(text: &str) -> &str {
    static WRAPPER: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    let Some(pattern) = WRAPPER.get_or_init(|| {
        fancy_regex::Regex::new(
            r"^(?:(?:command(?:[ \t]+-p+)*|builtin)(?:[ \t]+--)?|noglob)[ \t]+(?!-)",
        )
        .ok()
    }) else {
        return text;
    };
    let mut current = text;
    loop {
        let Ok(Some(found)) = pattern.find(current) else {
            return current;
        };
        if found.start() != 0 || found.end() == 0 {
            return current;
        }
        current = &current[found.end()..];
    }
}

fn edit_flag_kind(table: &[(&str, EditFlag)], name: &str) -> Option<EditFlag> {
    table.iter().find(|(flag, _)| *flag == name).map(|(_, kind)| *kind)
}

/// `KCt`: a flag-shaped token.
fn edit_kct(word: &str) -> bool {
    word.starts_with('-')
        && word.chars().count() > 1
        && word.chars().nth(1).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `bmr`: the value starts with a placeholder token.
fn edit_bmr(word: &str) -> bool {
    word.starts_with(CMDSUB_OUTPUT) || word.starts_with(TRACKED_VAR)
}

/// `lr`: validate a flag value against its kind.
fn edit_lr(value: &str, kind: EditFlag) -> bool {
    match kind {
        EditFlag::None => false,
        EditFlag::Number => !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
        EditFlag::Text => true,
        EditFlag::Char => value.encode_utf16().count() == 1,
        EditFlag::Braces => value == "{}",
        EditFlag::Eof => value == "EOF",
    }
}

/// `OWe`: a numeric test operand (`-?(0x..|base#digits|digits)`).
pub fn edit_owe(word: &str) -> bool {
    let body = word.strip_prefix('-').unwrap_or(word);
    if body.len() > 2 && (body.starts_with("0x") || body.starts_with("0X")) {
        return body[2..].chars().all(|c| c.is_ascii_hexdigit());
    }
    if let Some((radix, digits)) = body.split_once('#') {
        return !radix.is_empty()
            && radix.chars().all(|c| c.is_ascii_digit())
            && !digits.is_empty()
            && digits.chars().all(|c| c.is_ascii_alphanumeric());
    }
    !body.is_empty() && body.chars().all(|c| c.is_ascii_digit())
}

/// `hMe`: commands `Awr` admits by argv position alone.
const EDIT_DIFF_HME: &[&str] = &[
    "docker ps",
    "docker images",
    "cal",
    "uptime",
    "cat",
    "head",
    "tail",
    "wc",
    "stat",
    "strings",
    "hexdump",
    "od",
    "nl",
    "id",
    "uname",
    "free",
    "df",
    "du",
    "locale",
    "groups",
    "nproc",
    "basename",
    "dirname",
    "realpath",
    "cut",
    "paste",
    "tr",
    "column",
    "tac",
    "rev",
    "fold",
    "expand",
    "unexpand",
    "fmt",
    "comm",
    "cmp",
    "numfmt",
    "readlink",
    "diff",
    "true",
    "false",
    "sleep",
    "which",
    "type",
    "expr",
    "seq",
    "tsort",
    "pr",
];

/// `wwr`: the spaced `hMe` entries.
const EDIT_DIFF_HME_SPACED: &[&str] = &["docker ps", "docker images"];

/// `Ewr`: commands admitted only bare.
const EDIT_DIFF_EWR: &[&str] = &["pwd", "whoami", "alias"];

/// `Rwr`: exact argv shapes `Awr` admits.
const EDIT_DIFF_RWR: &[&[&str]] = &[
    &["claude", "-h"],
    &["claude", "--help"],
    &["node", "-v"],
    &["node", "--version"],
    &["python", "--version"],
    &["python3", "--version"],
    &["ip", "addr"],
];

/// `DAt` (`Twr`): find flags that take a value.
pub const EDIT_DIFF_FIND_VALUE_FLAGS: &[&str] = &[
    "-name",
    "-iname",
    "-path",
    "-ipath",
    "-lname",
    "-ilname",
    "-regex",
    "-iregex",
    "-wholename",
    "-iwholename",
    "-samefile",
    "-newer",
    "-anewer",
    "-cnewer",
    "-mnewer",
    "-perm",
    "-user",
    "-group",
    "-uid",
    "-gid",
    "-size",
    "-type",
    "-xtype",
    "-fstype",
    "-inum",
    "-links",
    "-used",
    "-context",
    "-amin",
    "-cmin",
    "-mmin",
    "-atime",
    "-ctime",
    "-mtime",
    "-mindepth",
    "-maxdepth",
    "-printf",
    "-regextype",
    "-D",
    "-f",
    "-flags",
    "-Bnewer",
    "-Btime",
    "-Bmin",
    "-files0-from",
    "-xattrname",
];

/// `SIn`: docker global options that reach another host, socket or config.
fn edit_s_in(args: &[String]) -> bool {
    const OPTIONS: &[&str] = &[
        "-H",
        "-c",
        "-r",
        "--host",
        "--context",
        "--config",
        "--tlscacert",
        "--tlscert",
        "--tlskey",
        "--url",
        "--connection",
        "--identity",
        "--remote",
        "--module",
        "--out",
    ];
    args.iter().any(|word| {
        if OPTIONS.iter().any(|option| {
            *word == **option
                || word.starts_with(&format!("{option}="))
                || (option.len() == 2 && word.chars().count() > 2 && word.starts_with(option))
        }) {
            return true;
        }
        let Some(rest) = word.strip_prefix('-') else {
            return false;
        };
        let letters: Vec<char> = rest.chars().take_while(char::is_ascii_alphabetic).collect();
        letters.len() >= 2 && letters.iter().any(|c| matches!(c, 'H' | 'c' | 'r'))
    })
}

/// `LAt`: `-newerXY` find comparison flags that take no separate value.
pub fn edit_lat(word: &str) -> bool {
    let Some(rest) = word.strip_prefix("-newer") else {
        return false;
    };
    let mut chars = rest.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(first), Some(second), None)
            if "aBcm".contains(first) && "aBcmt".contains(second)
    )
}

/// `Awr`'s `printf` arm.
fn edit_awr_printf(argv: &[String]) -> bool {
    static XWR: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"%[^%a-zA-Z]*[lLhqjzZt]*\\[0-7xX]").ok());
    static CWR: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"%[-+ 0#']*[0-9.*]*[lLhqjzZt]*[diouxXeEfFgGaAn]").ok()
    });
    static STAR: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"%[^%a-zA-Z]*\*").ok());
    static NUMBER: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^[-+]?(0[xX][0-9a-fA-F]+|[0-9]+#[0-9a-zA-Z]+|[0-9]*\.?[0-9]+([eE][-+]?[0-9]+)?)$",
        )
        .ok()
    });
    if argv.get(1).is_some_and(|word| word.starts_with('-') && word != "--") {
        return false;
    }
    let start = if argv.get(1).map(String::as_str) == Some("--") { 2 } else { 1 };
    let format = argv.get(start).map_or("", String::as_str);
    if edit_contains_placeholder(format) || format.contains('$') {
        return false;
    }
    let stripped = format.replace("%%", "");
    if XWR.as_ref().is_some_and(|re| re.is_match(&stripped))
        || stripped.contains("\\u")
        || stripped.contains("\\U")
    {
        return false;
    }
    let numeric_args = CWR.as_ref().is_some_and(|re| re.is_match(&stripped))
        || STAR.as_ref().is_some_and(|re| re.is_match(&stripped));
    if numeric_args {
        for word in argv.iter().skip(start.saturating_add(1)) {
            if word.contains('[')
                || word.contains('`')
                || word.contains("$(")
                || edit_contains_placeholder(word)
                || !NUMBER.as_ref().is_some_and(|re| re.is_match(word))
            {
                return false;
            }
        }
    }
    true
}

/// `Awr`'s `[[` arm.
fn edit_awr_test(argv: &[String]) -> bool {
    const COMPARISONS: &[&str] = &["-eq", "-ne", "-lt", "-le", "-gt", "-ge"];
    for index in 1..argv.len() {
        let word = argv[index].as_str();
        let next = argv.get(index + 1);
        if matches!(word, "-v" | "-R" | "-t")
            && next.is_some_and(|value| value.contains('[') || edit_contains_placeholder(value))
        {
            return false;
        }
        if word == "-t" && next.is_some_and(|value| !edit_owe(value)) {
            return false;
        }
        if COMPARISONS.contains(&word) {
            let previous = index.checked_sub(1).and_then(|at| argv.get(at));
            for neighbor in [previous, next] {
                if let Some(value) = neighbor
                    && (value.contains('[') || !edit_owe(value))
                {
                    return false;
                }
            }
        }
    }
    true
}

/// `Awr`'s `find` arm.
fn edit_awr_find(argv: &[String]) -> bool {
    let mut index = 1;
    while index < argv.len() {
        let word = argv[index].as_str();
        if EDIT_DIFF_FIND_REJECTS.contains(&word) {
            return false;
        }
        if EDIT_DIFF_FIND_VALUE_FLAGS.contains(&word) || edit_lat(word) {
            index += 2;
            continue;
        }
        if edit_contains_placeholder(word) {
            return false;
        }
        index += 1;
    }
    true
}

/// `Awr`: the reference's argv-based allow decision, or `None` when the
/// command falls through to `Iwr`.
fn edit_diff_awr(argv: &[String]) -> Option<bool> {
    let Some(first) = argv.first() else {
        return Some(false);
    };
    let base = first.as_str();
    if EDIT_DIFF_EWR.contains(&base) {
        return Some(argv.len() == 1);
    }
    if EDIT_DIFF_RWR.iter().any(|pattern| {
        argv.len() == pattern.len()
            && argv.iter().zip(pattern.iter()).all(|(word, expected)| word == expected)
    }) {
        return Some(true);
    }
    if EDIT_DIFF_HME.contains(&base) {
        return Some(true);
    }
    for pattern in EDIT_DIFF_HME_SPACED {
        let words: Vec<&str> = pattern.split(' ').collect();
        if argv.len() >= words.len() && words.iter().enumerate().all(|(at, word)| argv[at] == *word)
        {
            if words[0] == "docker"
                && (edit_s_in(argv)
                    || argv[words.len()..].iter().any(|word| edit_contains_placeholder(word)))
            {
                return Some(false);
            }
            return Some(true);
        }
    }
    match base {
        "echo" | "ls" => Some(true),
        "printf" => Some(edit_awr_printf(argv)),
        "[[" => Some(edit_awr_test(argv)),
        "cd" => Some(argv.len() <= 2),
        "find" => Some(edit_awr_find(argv)),
        "history" => Some(
            argv.len() == 1
                || (argv.len() == 2
                    && !argv[1].is_empty()
                    && argv[1].bytes().all(|byte| byte.is_ascii_digit())),
        ),
        "arch" => Some(
            argv.len() == 1 || (argv.len() == 2 && matches!(argv[1].as_str(), "-h" | "--help")),
        ),
        "ifconfig" => Some(
            argv.len() == 1
                || (argv.len() == 2
                    && argv[1].chars().next().is_some_and(|c| c.is_ascii_alphabetic())),
        ),
        _ => None,
    }
}

fn edit_js_unescape_word(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\'
            && index + 1 < chars.len()
            && !matches!(chars[index + 1], '\n' | '\r' | '\u{2028}' | '\u{2029}')
        {
            out.push(chars[index + 1]);
            index += 2;
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

/// `Ve`: strip one outer quote pair.
fn edit_ve(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() >= 2 {
        let first = chars[0];
        let last = chars[chars.len() - 1];
        if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
            return chars[1..chars.len() - 1].iter().collect();
        }
    }
    text.to_owned()
}

/// `O`: a word's backslash unescape, or another node's quote strip.
fn edit_o(node: &Node) -> String {
    if node.kind == "word" { edit_js_unescape_word(&node.text) } else { edit_ve(&node.text) }
}

/// `Are`: the first command node under a parsed tree.
fn edit_are<'a>(node: &'a Node, parent: Option<&'a Node>) -> Option<&'a Node> {
    if matches!(node.kind.as_str(), "command" | "declaration_command") {
        return Some(node);
    }
    if node.kind == "variable_assignment"
        && let Some(parent) = parent
    {
        return parent.children.iter().find(|child| {
            matches!(child.kind.as_str(), "command" | "declaration_command")
                && child.start > node.start
        });
    }
    if node.kind == "pipeline" {
        for child in &node.children {
            if let Some(found) = edit_are(child, Some(node)) {
                return Some(found);
            }
        }
        return None;
    }
    if node.kind == "redirected_statement" {
        return node
            .children
            .iter()
            .find(|child| matches!(child.kind.as_str(), "command" | "declaration_command"));
    }
    for child in &node.children {
        if let Some(found) = edit_are(child, Some(node)) {
            return Some(found);
        }
    }
    None
}

/// `Fc`: the reference's tree-sitter token list for a command text.
fn edit_fc_tokens(text: &str) -> Vec<String> {
    if text.is_empty() || text.encode_utf16().count() > 10_000 {
        return Vec::new();
    }
    let Some(tree) = Parser::parse(text) else {
        return Vec::new();
    };
    let Some(command) = edit_are(&tree, None) else {
        return Vec::new();
    };
    if command.kind == "declaration_command" {
        let mut tokens = Vec::new();
        if let Some(first) = command.children.first()
            && matches!(
                first.text.as_str(),
                "export" | "declare" | "typeset" | "readonly" | "local" | "unset" | "unsetenv"
            )
        {
            tokens.push(first.text.clone());
        }
        return tokens;
    }
    let mut tokens = Vec::new();
    let mut started = false;
    for child in &command.children {
        if child.kind == "variable_assignment" {
            continue;
        }
        if child.kind == "command_name" || (!started && child.kind == "word") {
            started = true;
            let leaf = child.children.first().unwrap_or(child);
            if leaf.kind == "concatenation" {
                if leaf.children.iter().any(|part| {
                    matches!(part.kind.as_str(), "command_substitution" | "process_substitution")
                }) {
                    tokens.push(leaf.text.clone());
                } else {
                    tokens.push(leaf.children.iter().map(edit_o).collect());
                }
            } else {
                tokens.push(edit_o(leaf));
            }
            continue;
        }
        match child.kind.as_str() {
            "word" | "string" | "raw_string" | "number" => tokens.push(edit_o(child)),
            "concatenation" => {
                if child.children.iter().any(|part| {
                    matches!(part.kind.as_str(), "command_substitution" | "process_substitution")
                }) {
                    break;
                }
                tokens.push(child.children.iter().map(edit_o).collect());
            }
            "command_substitution" | "process_substitution" => break,
            _ => {}
        }
    }
    tokens
}

/// `eet`: validate every argument token against a table's safeFlags.
fn edit_eet(
    tokens: &[String],
    start: usize,
    key: &str,
    spec: EditTableSpec,
    command_name: &str,
) -> bool {
    let table_key = match key {
        "egrep" | "fgrep" => "grep",
        "sha1sum" | "md5sum" => "sha256sum",
        "fdfind" => "fd",
        other => other,
    };
    let tables = edit_flag_tables();
    let Some(safe_flags) = tables.get(table_key).map(Vec::as_slice) else {
        return false;
    };
    let xargs_targets: &[&str] =
        &["echo", "printf", "wc", "grep", "egrep", "fgrep", "head", "tail"];
    let mut index = start;
    while index < tokens.len() {
        let mut word = tokens[index].as_str();
        if word.is_empty() {
            index += 1;
            continue;
        }
        if command_name == "xargs" && (!word.starts_with('-') || word == "--") {
            if word == "--" && index + 1 < tokens.len() {
                index += 1;
                word = tokens[index].as_str();
            }
            if xargs_targets.contains(&word) {
                break;
            }
            return false;
        }
        if word == "--" {
            if spec.respects_double_dash {
                break;
            }
            index += 1;
            continue;
        }
        if edit_kct(word) {
            let has_eq = word.contains('=');
            let (head, value_after_eq) = match word.split_once('=') {
                Some((head, rest)) => (head, rest),
                None => (word, ""),
            };
            if head.is_empty() {
                return false;
            }
            if let Some(kind) = edit_flag_kind(safe_flags, head) {
                if kind == EditFlag::None {
                    if has_eq {
                        return false;
                    }
                    index += 1;
                    continue;
                }
                let value = if has_eq {
                    index += 1;
                    value_after_eq.to_owned()
                } else {
                    if index + 1 >= tokens.len() || edit_kct(&tokens[index + 1]) {
                        return false;
                    }
                    let value = tokens[index + 1].clone();
                    index += 2;
                    value
                };
                if edit_bmr(&value) {
                    return false;
                }
                if kind == EditFlag::Text && value.starts_with('-') {
                    let git_sort = head == "--sort"
                        && command_name == "git"
                        && value.chars().nth(1).is_some_and(|c| c.is_ascii_alphabetic());
                    if !git_sort {
                        return false;
                    }
                }
                if !edit_lr(&value, kind) {
                    return false;
                }
                continue;
            }
            if command_name == "git"
                && head.len() > 1
                && head.starts_with('-')
                && head[1..].bytes().all(|byte| byte.is_ascii_digit())
            {
                index += 1;
                continue;
            }
            if matches!(command_name, "grep" | "egrep" | "fgrep" | "rg")
                && head.starts_with('-')
                && !head.starts_with("--")
                && head.chars().count() > 2
            {
                let prefix: String = head.chars().take(2).collect();
                let suffix: String = head.chars().skip(2).collect();
                if let Some(kind) = edit_flag_kind(safe_flags, &prefix)
                    && !suffix.is_empty()
                    && suffix.bytes().all(|byte| byte.is_ascii_digit())
                    && matches!(kind, EditFlag::Number | EditFlag::Text)
                {
                    if edit_lr(&suffix, kind) {
                        index += 1;
                        continue;
                    }
                    return false;
                }
            }
            if head.starts_with('-') && !head.starts_with("--") && head.chars().count() > 2 {
                for character in head.chars().skip(1) {
                    let flag = format!("-{character}");
                    if !matches!(edit_flag_kind(safe_flags, &flag), Some(EditFlag::None)) {
                        return false;
                    }
                }
                index += 1;
                continue;
            }
            return false;
        }
        if edit_contains_placeholder(word) {
            return false;
        }
        index += 1;
    }
    true
}

/// `ve`: git's formatted-output safety callback (signature or custom format).
fn edit_git_log_dangerous(args: &[String]) -> bool {
    static IR: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"%[-+ ]?G|%\(\*?signature").ok());
    let ir = IR.as_ref();
    let dangerous_value = |value: &str| {
        edit_contains_placeholder(value)
            || ir.is_some_and(|re| re.is_match(value))
            || value.contains("signature")
    };
    for (index, argument) in args.iter().enumerate() {
        if ir.is_some_and(|re| re.is_match(argument)) {
            return true;
        }
        for option in ["--format", "--pretty", "--sort"] {
            let value: Option<&str> = if argument == option {
                args.get(index + 1).map(String::as_str)
            } else {
                argument.strip_prefix(&format!("{option}="))
            };
            let Some(value) = value else {
                continue;
            };
            if dangerous_value(value) {
                return true;
            }
            if option != "--sort" && edit_git_custom_format(value) {
                return true;
            }
        }
    }
    false
}

/// `ws`: a pretty format the reference treats as custom.
fn edit_git_custom_format(value: &str) -> bool {
    if value.is_empty() || value.contains('%') {
        return false;
    }
    if value.starts_with("format:") || value.starts_with("tformat:") {
        return false;
    }
    !matches!(value, "oneline" | "short" | "medium" | "full" | "fuller" | "email" | "raw")
}

/// `man`'s dangerous callback.
fn edit_man_dangerous(args: &[String]) -> bool {
    const PROBE: &[&str] = &["-k", "-f", "--apropos", "--whatis"];
    const SECTION: &[&str] = &["-S", "-s"];
    let mut probe_flag = false;
    for word in args {
        if word == "--" {
            break;
        }
        if !word.starts_with('-') || word == "-" {
            continue;
        }
        if word.starts_with("--") {
            if PROBE.contains(&word.as_str()) {
                probe_flag = true;
            }
        } else if word[1..].contains('k') || word[1..].contains('f') {
            probe_flag = true;
        }
    }
    let mut probe = false;
    let mut after_separator = false;
    let mut index = 0;
    while index < args.len() {
        let word = &args[index];
        if !after_separator && word == "--" {
            after_separator = true;
            index += 1;
            continue;
        }
        if !after_separator && word.starts_with('-') && word != "-" {
            if PROBE.contains(&word.as_str()) {
                probe = true;
            } else if SECTION.contains(&word.as_str()) {
                index += 2;
                continue;
            }
            index += 1;
            continue;
        }
        after_separator = true;
        if edit_contains_placeholder(word) {
            return true;
        }
        if probe_flag && word.starts_with('-') {
            return true;
        }
        if !probe && (word.contains('/') || word.contains('\\') || word.contains('~')) {
            return true;
        }
        index += 1;
    }
    false
}

/// `help`'s dangerous callback.
fn edit_help_dangerous(args: &[String]) -> bool {
    args.iter().any(|word| {
        word.contains('/')
            || word.contains('\\')
            || word.contains('~')
            || edit_contains_placeholder(word)
    })
}

/// `ps`'s dangerous callback.
fn edit_ps_dangerous(args: &[String]) -> bool {
    args.iter().any(|word| {
        !word.starts_with('-')
            && word.chars().all(|c| c.is_ascii_alphabetic())
            && word.contains('e')
    })
}

/// `date`'s dangerous callback.
fn edit_date_dangerous(args: &[String]) -> bool {
    const VALUE_FLAGS: &[&str] = &["-d", "--date", "-r", "--reference", "--rfc-3339"];
    let mut index = 0;
    while index < args.len() {
        let word = &args[index];
        if word.starts_with("--") && word.contains('=') {
            index += 1;
        } else if word.starts_with('-') {
            index += if VALUE_FLAGS.contains(&word.as_str()) { 2 } else { 1 };
        } else {
            if !word.starts_with('+') {
                return true;
            }
            index += 1;
        }
    }
    false
}

fn edit_lsof_has_letter_before_colon(segment: &str) -> bool {
    let head = segment.split(':').next().unwrap_or(segment);
    head.chars().any(|c| c.is_ascii_alphabetic())
}

fn edit_lsof_inline_identity(word: &str) -> bool {
    let Some(rest) = word.strip_prefix('-') else {
        return false;
    };
    let letters_end = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
    let Some(i_pos) = rest[..letters_end].find('i') else {
        return false;
    };
    let after = &rest[i_pos + 1..];
    let Some(at) = after.find('@') else {
        return false;
    };
    after[..at].chars().all(|c| !c.is_whitespace())
}

/// `lsof`'s dangerous callback.
fn edit_lsof_dangerous(args: &[String]) -> bool {
    for (index, word) in args.iter().enumerate() {
        if word == "+m" || word.starts_with("+m") {
            return true;
        }
        if edit_lsof_inline_identity(word)
            && let Some(at) = word.find('@')
            && edit_lsof_has_letter_before_colon(&word[at + 1..])
        {
            return true;
        }
        let bare_i = word.strip_prefix('-').is_some_and(|rest| {
            rest.ends_with('i') && rest.chars().all(|c| c.is_ascii_alphabetic())
        });
        if bare_i
            && let Some(next) = args.get(index + 1)
            && let Some(at) = next.find('@')
            && edit_lsof_has_letter_before_colon(&next[at + 1..])
        {
            return true;
        }
    }
    false
}

/// `tput`'s dangerous callback.
fn edit_tput_dangerous(args: &[String]) -> bool {
    const TERMINALS: &[&str] = &[
        "init", "reset", "rs1", "rs2", "rs3", "is1", "is2", "is3", "iprog", "if", "rf", "clear",
        "flash", "mc0", "mc4", "mc5", "mc5i", "mc5p", "pfkey", "pfloc", "pfx", "pfxl", "smcup",
        "rmcup",
    ];
    let mut index = 0;
    let mut after_separator = false;
    while index < args.len() {
        let word = &args[index];
        if word == "--" {
            after_separator = true;
            index += 1;
        } else if !after_separator && word.starts_with('-') {
            if word == "-S" {
                return true;
            }
            if !word.starts_with("--") && word.chars().count() > 2 && word.contains('S') {
                return true;
            }
            index += if word == "-T" { 2 } else { 1 };
        } else {
            if TERMINALS.contains(&word.as_str()) {
                return true;
            }
            index += 1;
        }
    }
    false
}

/// `ss`'s dangerous callback (filter expressions).
fn edit_ss_dangerous(args: &[String]) -> bool {
    const KEYWORDS: &[&str] = &[
        "dst",
        "src",
        "dport",
        "sport",
        "and",
        "or",
        "not",
        "eq",
        "ne",
        "ge",
        "le",
        "gt",
        "lt",
        "autobound",
        "state",
        "exclude",
        "dev",
        "fwmark",
        "cgroup",
    ];
    const UNARY: &[&str] = &["state", "exclude", "dport", "sport", "dev", "fwmark", "cgroup"];
    const VALUE_FLAGS: &[&str] = &["-f", "--family", "-A", "--query", "--socket"];
    let mut operands: Vec<String> = Vec::new();
    let mut after_separator = false;
    let mut index = 0;
    while index < args.len() {
        let word = &args[index];
        if !after_separator && word == "--" {
            after_separator = true;
            index += 1;
            continue;
        }
        if !after_separator && word.starts_with('-') {
            if VALUE_FLAGS.contains(&word.as_str()) {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        operands.push(word.clone());
        index += 1;
    }
    let joined = operands.join(" ");
    let words: Vec<&str> = joined
        .split(|c: char| {
            c.is_whitespace() || matches!(c, '(' | ')' | '=' | '!' | '<' | '>' | '&' | '|' | ',')
        })
        .filter(|word| !word.is_empty())
        .collect();
    let mut skip_next = false;
    for word in words {
        if skip_next {
            skip_next = false;
            continue;
        }
        if KEYWORDS.contains(&word) {
            skip_next = UNARY.contains(&word);
            continue;
        }
        if word.chars().any(|c| matches!(c, 'g'..='z' | 'G'..='Z')) {
            return true;
        }
        if word.chars().any(|c| matches!(c, 'a'..='f' | 'A'..='F'))
            && (word.contains('.') || !word.contains(':'))
        {
            return true;
        }
    }
    false
}

/// `pyright`'s dangerous callback.
fn edit_pyright_dangerous(args: &[String]) -> bool {
    args.iter().any(|word| word == "--watch" || word == "-w")
}

/// `test`'s dangerous callback.
fn edit_test_dangerous(args: &[String]) -> bool {
    const COMPARISONS: &[&str] = &["-eq", "-ne", "-lt", "-le", "-gt", "-ge"];
    if args
        .iter()
        .any(|word| matches!(word.as_str(), "-v" | "-R" | "-a" | "-o") || word.contains('['))
    {
        return true;
    }
    for (index, word) in args.iter().enumerate() {
        if COMPARISONS.contains(&word.as_str()) {
            let previous = index.checked_sub(1).and_then(|at| args.get(at));
            for neighbor in [previous, args.get(index + 1)] {
                if let Some(value) = neighbor
                    && !edit_owe(value)
                {
                    return true;
                }
            }
        }
        if word == "-t"
            && let Some(value) = args.get(index + 1)
            && !edit_owe(value)
        {
            return true;
        }
    }
    false
}

/// Run one table's `additionalCommandIsDangerousCallback`.
fn edit_callback_dangerous(callback: EditTableCallback, _text: &str, args: &[String]) -> bool {
    match callback {
        EditTableCallback::None => false,
        EditTableCallback::GitLogFormat => edit_git_log_dangerous(args),
        EditTableCallback::Sed => !edit_sed_print_allowed(args),
        EditTableCallback::Man => edit_man_dangerous(args),
        EditTableCallback::Help => edit_help_dangerous(args),
        EditTableCallback::Ps => edit_ps_dangerous(args),
        EditTableCallback::Date => edit_date_dangerous(args),
        EditTableCallback::Lsof => edit_lsof_dangerous(args),
        EditTableCallback::Tput => edit_tput_dangerous(args),
        EditTableCallback::Ss => edit_ss_dangerous(args),
        EditTableCallback::Pyright => edit_pyright_dangerous(args),
        EditTableCallback::Docker => edit_s_in(args),
        EditTableCallback::Test => edit_test_dangerous(args),
    }
}

/// The sed scripts a command names: an `-e`/`--expression` argument, or the
/// first bare operand. A bare operand after an explicit expression is a file.
/// Moved with `edit_sed_print_allowed`, its only caller in this module (the
/// connector's sed permission analyzer keeps its own copy).
fn sed_scripts(args: &[&str]) -> Vec<String> {
    let mut scripts = Vec::new();
    let mut explicit = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index];
        if arg == "-e" || arg == "--expression" {
            explicit = true;
            if let Some(script) = args.get(index + 1) {
                scripts.push((*script).to_owned());
                index += 1;
            }
        } else if let Some(rest) = arg.strip_prefix("--expression=") {
            explicit = true;
            scripts.push(rest.to_owned());
        } else if let Some(rest) = arg.strip_prefix("-e=") {
            explicit = true;
            scripts.push(rest.to_owned());
        } else if !arg.starts_with('-') {
            if !explicit && scripts.is_empty() {
                scripts.push(arg.to_owned());
            }
            break;
        }
        index += 1;
    }
    scripts
}

/// `JN`'s `wIt` print path: quiet flags only, a quiet selector, and
/// numeric-address `p` scripts (`ybr`).
fn edit_sed_print_allowed(args: &[String]) -> bool {
    const ALLOWED: &[&str] = &[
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
    for word in args {
        if !word.starts_with('-') || word == "--" {
            continue;
        }
        if word.starts_with("--") {
            if !ALLOWED.contains(&word.as_str()) {
                return false;
            }
        } else if word.chars().count() > 2 {
            for character in word.chars().skip(1) {
                let flag = format!("-{character}");
                if !ALLOWED.contains(&flag.as_str()) {
                    return false;
                }
            }
        } else if !ALLOWED.contains(&word.as_str()) {
            return false;
        }
    }
    let quiet = args.iter().any(|word| {
        matches!(word.as_str(), "-n" | "--quiet" | "--silent")
            || (word.starts_with('-') && !word.starts_with("--") && word.contains('n'))
    });
    if !quiet {
        return false;
    }
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let scripts = sed_scripts(&borrowed);
    !scripts.is_empty()
        && scripts.iter().all(|script| script.split(';').map(str::trim).all(edit_sed_print_part))
}

/// `ybr`: a numeric-address `p` script (`p`, `1p`, `1,2p`).
fn edit_sed_print_part(part: &str) -> bool {
    let Some(address) = part.strip_suffix('p') else {
        return false;
    };
    if address.is_empty() {
        return true;
    }
    if let Some((left, right)) = address.split_once(',') {
        return !left.is_empty()
            && !right.is_empty()
            && left.bytes().all(|byte| byte.is_ascii_digit())
            && right.bytes().all(|byte| byte.is_ascii_digit());
    }
    address.bytes().all(|byte| byte.is_ascii_digit())
}

/// `hostname`'s sole table regex.
fn edit_hostname_pattern(text: &str) -> bool {
    static PATTERN: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^hostname(?:\s+(?:-[a-zA-Z]|--[a-zA-Z-]+))*\s*$").ok()
    });
    PATTERN.as_ref().is_some_and(|re| re.is_match(text))
}

/// `ywr`: the reference's table-driven allow path for a command text.
fn edit_ywr(text: &str) -> bool {
    let tokens = edit_fc_tokens(text);
    if tokens.is_empty() {
        return false;
    }
    let mut matched: Option<(&'static str, &'static EditTableSpec, usize)> = None;
    for &(key, ref spec) in EDIT_TABLE_KEYS {
        let words: Vec<&str> = key.split(' ').collect();
        if tokens.len() >= words.len()
            && words.iter().enumerate().all(|(at, word)| tokens[at] == *word)
        {
            matched = Some((key, spec, words.len()));
            break;
        }
    }
    let Some((key, spec, key_len)) = matched else {
        return false;
    };
    for word in &tokens[key_len..] {
        if word.is_empty() {
            continue;
        }
        if word.contains('$') {
            return false;
        }
        if word.contains('{') && (word.contains(',') || word.contains("..")) {
            return false;
        }
    }
    if !edit_eet(&tokens, key_len, key, *spec, &tokens[0]) {
        return false;
    }
    match spec.regex {
        EditTableRegex::Hostname => {
            if !edit_hostname_pattern(text) {
                return false;
            }
        }
        EditTableRegex::None => {
            if text.contains('`') {
                return false;
            }
            if matches!(tokens[0].as_str(), "rg" | "grep" | "egrep" | "fgrep")
                && (text.contains('\n') || text.contains('\r'))
            {
                return false;
            }
        }
    }
    !edit_callback_dangerous(spec.callback, text, &tokens[key_len..])
}

/// The first `Pwr` patterns (echo through ifconfig).
const EDIT_PWR_PATTERNS: &[&str] = &[
    r#"^echo(?:\s+(?:'[^']*'|"[^"$<>\n\r]*"|[^|;&`$(){}><#\\!"'\s]+))*(?:\s+2>&1)?\s*$"#,
    r"^claude -h$",
    r"^claude --help$",
    r"^uniq(?:\s+(?:-[a-zA-Z]+|--[a-zA-Z-]+(?:=\S+)?|-[fsw]\s+\d+))*(?:\s|$)\s*$",
    r"^pwd$",
    r"^whoami$",
    r"^node -v$",
    r"^node --version$",
    r"^python --version$",
    r"^python3 --version$",
    r"^history(?:\s+\d+)?\s*$",
    r"^alias$",
    r"^arch(?:\s+(?:--help|-h))?\s*$",
    r"^ip addr$",
    r"^ifconfig(?:\s+[a-zA-Z][a-zA-Z0-9_-]*)?\s*$",
];

/// The rest of `Pwr`: the lookahead-bearing `jq`/`find` and `cd`/`ls`.
const EDIT_PWR_PATTERNS_REST: &[&str] = &[
    r#"^jq(?!.*(?:\s['"]?-[a-zA-Z]*[fL]|--from-file|--rawfile|--slurpfile|--run-tests|--library-path|\benv\b|\$ENV\b|\binclude\b|\bimport\b))(?:\s+(?:-[a-zA-Z]+|--[a-zA-Z-]+(?:=\S+)?))*(?:\s+'[^'`]*'|\s+"[^"`]*"|\s+[^-\s'"][^\s]*)+\s*$"#,
    r#"^cd(?:\s+(?:'[^']*'|"[^"]*"|[^\s;|&`$(){}><#\\]+))?$"#,
    r"^ls(?:\s+[^<>()$`|{}&;\n\r]*)?$",
    r"^find(?:\s+(?:\\[()]|(?!-delete\b|-exec\b|-execdir\b|-ok\b|-okdir\b|-fprint0?\b|-fls\b|-fprintf\b|-files0-from\b)[^<>()$`|{}&;\n\r\s]|\s)+)?$",
];

/// The compiled fixed `Pwr` patterns.
fn edit_pwr_regexes() -> &'static Vec<fancy_regex::Regex> {
    static PATTERNS: OnceLock<Vec<fancy_regex::Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        EDIT_PWR_PATTERNS
            .iter()
            .chain(EDIT_PWR_PATTERNS_REST.iter())
            .filter_map(|pattern| fancy_regex::Regex::new(pattern).ok())
            .collect()
    })
}

/// `_wr`: the `hMe` command pattern `^cmd(?:\s|$)[^<>()$`|{}&;\n\r]*$`.
fn edit_hme_pattern(text: &str, command: &str) -> bool {
    let Some(rest) = text.strip_prefix(command) else {
        return false;
    };
    match rest.chars().next() {
        None => true,
        Some(first) if first.is_whitespace() => rest.chars().all(|c| {
            !matches!(
                c,
                '<' | '>' | '(' | ')' | '$' | '`' | '|' | '{' | '}' | '&' | ';' | '\n' | '\r'
            )
        }),
        Some(_) => false,
    }
}

/// `Iwr`'s post-match guards for find operands and git global options.
fn edit_iwr_guards(text: &str) -> bool {
    static FIND_REJECT: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(
        || {
            regex::Regex::new(
                r"-delete\b|-exec\b|-execdir\b|-ok\b|-okdir\b|-fprint0?\b|-fls\b|-fprintf\b|-files0-from\b",
            )
            .ok()
        },
    );
    static GIT_C: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\s-c[\s=]").ok());
    static GIT_EXEC_PATH: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\s--exec-path[\s=]").ok());
    static GIT_CONFIG_ENV: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\s--config-env[\s=]").ok());
    if text.starts_with("find") {
        let cleaned: String = text.chars().filter(|c| !matches!(c, '\'' | '"' | '\\')).collect();
        if FIND_REJECT.as_ref().is_some_and(|re| re.is_match(&cleaned)) {
            return false;
        }
    }
    if text.contains("git") && GIT_C.as_ref().is_some_and(|re| re.is_match(text)) {
        return false;
    }
    if text.contains("git") && GIT_EXEC_PATH.as_ref().is_some_and(|re| re.is_match(text)) {
        return false;
    }
    if text.contains("git") && GIT_CONFIG_ENV.as_ref().is_some_and(|re| re.is_match(text)) {
        return false;
    }
    true
}

/// `Iwr`: the text-based read-only allow fallback (`Pwr` regexes).
fn edit_iwr(text: &str) -> bool {
    let mut input = text.trim();
    if let Some(stripped) = input.strip_suffix(" 2>&1") {
        input = stripped.trim();
    }
    if edit_diff_word_scan(input) == EditDiffWordScan::Variable {
        return false;
    }
    if edit_ywr(input) {
        return true;
    }
    for command in EDIT_DIFF_HME {
        if edit_hme_pattern(input, command) {
            return edit_iwr_guards(input);
        }
    }
    for pattern in edit_pwr_regexes() {
        if pattern.is_match(input).unwrap_or(false) {
            return edit_iwr_guards(input);
        }
    }
    false
}

/// `Bn`: the per-call snapshot gate. Auto-allowed read-only commands
/// (`N$e`: `vOt(command, lP(command)).behavior === "allow"`) and
/// prompt-shell blocks take no snapshot; background calls return earlier.
fn edit_diff_gate_allows(command: &str, cwd: &Path, prompt_shell: bool, enabled: bool) -> bool {
    !prompt_shell && enabled && !edit_diff_command_allowed(command, cwd)
}

/// `j2t`: a command whose whole text is a destructive git command skips the
/// snapshot and reports `skipped: true`.
fn is_destructive_git_command(command: &str) -> bool {
    static PATTERN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex::Regex::new(
            r"^[ \t]*(?:sudo[ \t]+)?git[ \t]+(?:checkout|switch|stash|pull|merge|rebase|reset|restore|clean|cherry-pick|revert)(?:[ \t]+[A-Za-z0-9._/@~^][A-Za-z0-9._/@~^-]*){0,16}\s*$",
        )
        .ok()
    });
    pattern.as_ref().is_some_and(|pattern| pattern.is_match(command))
}

/// What one Bash round's edit-diff setup settled on before the command ran.
enum BashEditDiffStart {
    /// The round emits no `bashEditDiff` key.
    Off,
    /// A destructive git reset ran: the reference reports `skipped: true`.
    Skipped,
    /// The repo was found but its snapshot could not be taken.
    Unavailable,
    /// A shadow repository holds the pre-command tree.
    Active(Box<BashEditDiffShadow>),
}

impl BashEditDiffStart {
    fn begin(host: &dyn BashEditDiffHost, command: &str, prompt_shell: bool) -> Self {
        if !edit_diff_gate_allows(command, host.cwd(), prompt_shell, bash_edit_diff_enabled(host)) {
            return Self::Off;
        }
        if is_destructive_git_command(command) {
            return Self::Skipped;
        }
        let launch = host.launch_session_cwd(host.cwd());
        for location in [host.cwd().to_path_buf(), launch] {
            // `IK`: the reference finds the root with a filesystem walk and
            // checks the give-up count on that cheap key before any git call.
            let Some(root) = edit_diff_root_for_location(host.session_id(), &location, host.cwd())
            else {
                continue;
            };
            // `S$e`: resolving the git directory and creating the shadow is a
            // snapshot attempt; its failure returns unavailable and counts
            // toward the give-up budget.
            let Some(repository) =
                resolve_edit_diff_repository(host.session_id(), &root, host.cwd())
            else {
                return Self::Unavailable;
            };
            return match BashEditDiffShadow::create(host, &repository, host.session_id()) {
                Some(mut shadow) => match shadow.sync_tree() {
                    Some(tree) => {
                        shadow.before_tree = Some(tree);
                        Self::Active(Box::new(shadow))
                    }
                    None => Self::Unavailable,
                },
                None => Self::Unavailable,
            };
        }
        Self::Off
    }

    fn finish(self) -> Option<Value> {
        match self {
            Self::Off => None,
            Self::Skipped => Some(json!({"files": [], "moreFiles": 0, "skipped": true})),
            Self::Unavailable => Some(json!({"files": [], "moreFiles": 0, "unavailable": true})),
            Self::Active(shadow) => (*shadow).finish(),
        }
    }
}

/// One call's `bashEditDiff` snapshot handle: the moved Bash tool body
/// (`execute_with`) holds it across the foreground run and calls `finish` on
/// success; dropping it without `finish` drops the active
/// `BashEditDiffShadow`, whose `Drop` removes the shadow directory.
struct EditDiffGuard {
    start: BashEditDiffStart,
}

impl EditDiffGuard {
    /// Port `BashEditDiffStart::begin(context, command, prompt_shell)` over
    /// the connector's host.
    fn begin(host: &dyn BashEditDiffHost, command: &str, prompt_shell: bool) -> Self {
        Self { start: BashEditDiffStart::begin(host, command, prompt_shell) }
    }
}

impl BashEditDiffGuard for EditDiffGuard {
    fn finish(self: Box<Self>) -> Option<Value> {
        let EditDiffGuard { start } = *self;
        start.finish()
    }
}

/// Port `BashEditDiffStart::begin(context, command, prompt_shell)`: the
/// snapshot gate for one Bash round over the connector's host. The returned
/// guard holds the active shadow repository; [`BashEditDiffGuard::finish`]
/// emits the `bashEditDiff` object and dropping the guard without calling
/// `finish` removes the shadow directory.
pub fn begin_edit_diff(
    host: &dyn BashEditDiffHost,
    command: &str,
    prompt_shell: bool,
) -> Box<dyn BashEditDiffGuard> {
    Box::new(EditDiffGuard::begin(host, command, prompt_shell))
}

/// The original repository a Bash command's working-tree changes are read
/// against.
struct GitRepository {
    root: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
}

/// The shadow repository and the per-command snapshot state the reference
/// keeps for one repository.
struct BashEditDiffShadow {
    session_id: String,
    repo_root: PathBuf,
    shadow_dir: PathBuf,
    /// The resolved git program for `repo_root` (port
    /// `child_env::resolve_program("git", env_path(env), Some(&self.repo_root))`).
    git_program: PathBuf,
    /// The filtered process environment snapshot the git child runs with
    /// (port `std::env::vars_os()` minus `blocked_git_env`).
    git_env: Vec<(OsString, OsString)>,
    /// The original repository's resolved objects directory, validated before
    /// every sync (`CK` in the reference).
    real_objects_dir: PathBuf,
    /// The shadow directory's fixed files and their expected contents (`Bie`).
    fixed_files: Vec<(String, String)>,
    /// The last tree written for this shadow repository, the reference's
    /// `Nie` map.
    previous_tree: Option<String>,
    /// The pre-command tree, the reference's `e.tree`.
    before_tree: Option<String>,
    /// Children of `Iv` for this shadow repository: skipped (unreadable or
    /// large) changed paths, their count and their paths.
    skipped_files: HashMap<String, String>,
    skipped_changed: usize,
    skipped_changed_paths: Vec<String>,
}

impl Drop for BashEditDiffShadow {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.shadow_dir);
    }
}

/// The environment variables the reference's git helper clears before every
/// invocation.
fn blocked_git_env(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let upper = name.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "GIT_DIR"
            | "GIT_WORK_TREE"
            | "GIT_COMMON_DIR"
            | "GIT_INDEX_FILE"
            | "GIT_CEILING_DIRECTORIES"
            | "GIT_DISCOVERY_ACROSS_FILESYSTEM"
            | "GIT_OBJECT_DIRECTORY"
            | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
            | "GIT_SHALLOW_FILE"
            | "GIT_NAMESPACE"
            | "GIT_IMPLICIT_WORK_TREE"
            | "GIT_CONFIG_COUNT"
            | "GIT_CONFIG_PARAMETERS"
            | "GIT_CONFIG_GLOBAL"
            | "GIT_CONFIG_SYSTEM"
            | "GIT_CONFIG"
            | "GIT_LITERAL_PATHSPECS"
            | "GIT_GLOB_PATHSPECS"
            | "GIT_NOGLOB_PATHSPECS"
            | "GIT_ICASE_PATHSPECS"
    ) {
        return true;
    }
    if let Some(rest) =
        upper.strip_prefix("GIT_CONFIG_KEY_").or_else(|| upper.strip_prefix("GIT_CONFIG_VALUE_"))
    {
        return !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
    }
    false
}

struct TimedCommandOutput {
    code: i32,
    stdout: Vec<u8>,
    timed_out: bool,
}

/// Runs a child concurrently with its stdin writer and output readers and
/// kills it once `timeout` passes. Reading both pipes on their own threads
/// keeps a child that fills stderr before consuming stdin from deadlocking.
fn run_command_with_timeout(
    mut command: Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
) -> Option<TimedCommandOutput> {
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let mut child = command.spawn().ok()?;
    let stdin_thread = if let Some(bytes) = input {
        let mut stdin = child.stdin.take();
        let Ok(handle) = std::thread::Builder::new().spawn(move || {
            if let Some(pipe) = stdin.as_mut() {
                let _ = pipe.write_all(&bytes);
            }
            drop(stdin);
        }) else {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };
        Some(handle)
    } else {
        None
    };
    let stdout_reader = if let Some(mut pipe) = child.stdout.take() {
        if let Ok(handle) = std::thread::Builder::new().spawn(move || {
            let mut buffer = Vec::new();
            let _ = pipe.read_to_end(&mut buffer);
            buffer
        }) {
            Some(handle)
        } else {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(writer) = stdin_thread {
                let _ = writer.join();
            }
            return None;
        }
    } else {
        None
    };
    let stderr_reader = if let Some(mut pipe) = child.stderr.take() {
        if let Ok(handle) = std::thread::Builder::new().spawn(move || {
            let mut buffer = Vec::new();
            let _ = pipe.read_to_end(&mut buffer);
            buffer
        }) {
            Some(handle)
        } else {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(writer) = stdin_thread {
                let _ = writer.join();
            }
            if let Some(reader) = stdout_reader {
                let _ = reader.join();
            }
            return None;
        }
    } else {
        None
    };
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(finished)) => break Some(finished),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => {
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    let stdout = stdout_reader.and_then(|reader| reader.join().ok()).unwrap_or_default();
    let _ = stderr_reader.and_then(|reader| reader.join().ok());
    if let Some(writer) = stdin_thread {
        let _ = writer.join();
    }
    Some(TimedCommandOutput {
        code: status.and_then(|finished| finished.code()).unwrap_or(-1),
        stdout,
        timed_out,
    })
}

fn git_output_from_timed(
    output: Option<TimedCommandOutput>,
    max_output: Option<usize>,
) -> Option<GitOutput> {
    let output = output?;
    if output.timed_out {
        return None;
    }
    if let Some(limit) = max_output
        && output.stdout.len() > limit
    {
        return Some(GitOutput { code: 1, stdout: Vec::new() });
    }
    Some(GitOutput { code: output.code, stdout: output.stdout })
}

fn snapshot_failure_counts() -> &'static Mutex<HashMap<(String, PathBuf), u32>> {
    static COUNTS: OnceLock<Mutex<HashMap<(String, PathBuf), u32>>> = OnceLock::new();
    COUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn snapshot_failure_key(session_id: &str, repo_root: &Path) -> (String, PathBuf) {
    (session_id.to_owned(), repo_root.to_path_buf())
}

/// `PK`: after two snapshot failures for one repository in one session the
/// shadow setup is not retried and the round emits no `bashEditDiff` key.
fn snapshot_given_up(session_id: &str, repo_root: &Path) -> bool {
    let counts = snapshot_failure_counts();
    let guard = counts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get(&snapshot_failure_key(session_id, repo_root)).copied().unwrap_or(0)
        >= BASH_EDIT_DIFF_GIVE_UP_AFTER
}

/// `m$e`: record one failed snapshot attempt for a repository and session.
fn record_snapshot_failure(session_id: &str, repo_root: &Path) {
    let counts = snapshot_failure_counts();
    let mut guard = counts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let count = guard.entry(snapshot_failure_key(session_id, repo_root)).or_insert(0);
    *count = count.saturating_add(1);
}

/// `X2t`'s `$ie.delete(e)` after a successful tree write: a completed sync
/// clears the repository's give-up count for the session.
fn clear_snapshot_failures(session_id: &str, repo_root: &Path) {
    let counts = snapshot_failure_counts();
    let mut guard = counts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.remove(&snapshot_failure_key(session_id, repo_root));
}

/// `Ce`: whether a `.git` entry names a repository - a directory or file,
/// following a symlink to its target entry. The reference accepts a link
/// whose target resolves outside the enclosing directory; the shadow's
/// objects-chain validation rejects the symlinked `.git` path afterwards, so
/// the round reports unavailable rather than no diff.
fn git_entry_present(dotgit: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dotgit) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        let Ok(target) = std::fs::read_link(dotgit) else {
            return false;
        };
        // `LIt`: the reference decodes the link target as UTF-8 and treats an
        // undecodable target as not present.
        if target.to_str().is_none() {
            return false;
        }
        return std::fs::metadata(dotgit).is_ok_and(|meta| meta.is_dir() || meta.is_file());
    }
    meta.is_dir() || meta.is_file()
}

/// `Kt`/`Ew`/`Un`: the git root enclosing a directory, found by walking the
/// filesystem for a `.git` entry, with no git subprocess and no timeout, as
/// the reference does.
fn find_git_root(location: &Path, base: &Path) -> Option<PathBuf> {
    let start =
        std::fs::canonicalize(location).unwrap_or_else(|_| lexical_absolute(location, base));
    let mut current = start;
    loop {
        if git_entry_present(&current.join(".git")) {
            return Some(current);
        }
        current = current.parent()?.to_path_buf();
    }
}

/// `Qt`/`i1`: the git directory and common objects directory of a root found
/// by `find_git_root`, resolved from `.git` and `commondir` on disk.
fn git_repository_at_root(root: &Path, base: &Path) -> Option<GitRepository> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| lexical_absolute(root, base));
    let dotgit = root.join(".git");
    let metadata = std::fs::metadata(&dotgit).ok()?;
    let git_dir = if metadata.is_file() {
        let contents = read_file_nofollow_string(&dotgit, 65_536)?;
        let trimmed = contents.trim();
        if let Some(rest) = trimmed.strip_prefix("gitdir:") {
            let target = rest.trim();
            let path = Path::new(target);
            let resolved = if path.is_absolute() { path.to_path_buf() } else { root.join(path) };
            lexical_absolute(&resolved, &root)
        } else {
            dotgit
        }
    } else {
        dotgit
    };
    let common_dir = match read_file_nofollow_string(&git_dir.join("commondir"), 65_536) {
        Some(contents) if !contents.trim().is_empty() => {
            let path = Path::new(contents.trim());
            let resolved = if path.is_absolute() { path.to_path_buf() } else { git_dir.join(path) };
            lexical_absolute(&resolved, &git_dir)
        }
        _ => git_dir.clone(),
    };
    Some(GitRepository { root, git_dir, common_dir })
}

/// `IK`'s cheap half: the root for a candidate directory when the session has
/// not given up on it. The filesystem walk and the give-up lookup run before
/// any git subprocess.
fn edit_diff_root_for_location(session_id: &str, location: &Path, base: &Path) -> Option<PathBuf> {
    let root = find_git_root(location, base)?;
    (!snapshot_given_up(session_id, &root)).then_some(root)
}

/// `S$e`'s accounting: a failed git-directory resolution counts toward the
/// repository's give-up budget.
fn resolve_edit_diff_repository(
    session_id: &str,
    root: &Path,
    base: &Path,
) -> Option<GitRepository> {
    if let Some(repository) = git_repository_at_root(root, base) {
        Some(repository)
    } else {
        record_snapshot_failure(session_id, root);
        None
    }
}

fn repository_uses_sha256(repository: &GitRepository, objects_dir: &Path) -> bool {
    static PATTERN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| regex::Regex::new(r"(?i)objectformat\s*=\s*sha256").ok());
    let objects_config = objects_dir.parent().map(|parent| parent.join("config"));
    let config = objects_config
        .as_deref()
        .and_then(|path| read_file_nofollow_string(path, 1_000_000))
        .or_else(|| read_file_nofollow_string(&repository.git_dir.join("config"), 1_000_000));
    config
        .as_deref()
        .is_some_and(|text| pattern.as_ref().is_some_and(|pattern| pattern.is_match(text)))
}

/// The reference's `VGr` query for the user's global `core.excludesFile`,
/// copied into the shadow repository's config so the worktree status honours
/// it without reading the user's git configuration.
fn shadow_excludes_file(host: &dyn BashEditDiffHost, shadow_dir: &Path) -> Option<String> {
    let env: Vec<(std::ffi::OsString, std::ffi::OsString)> = host
        .process_env_pairs()
        .into_iter()
        .filter(|(name, _)| !blocked_git_env(name.as_os_str()))
        .collect();
    // The environment is cleared below with a `PATH` copied back in, so a
    // bare `git` resolves first and std stays on its `posix_spawn` path.
    let git = host.resolve_git(&env, shadow_dir)?;
    let mut command = Command::new(&git);
    command.arg0("git");
    command.args(["config", "--get", "--path", "core.excludesFile"]).current_dir(shadow_dir);
    command.env_clear();
    for (name, value) in env {
        command.env(name, value);
    }
    command.env("GIT_DIR", shadow_dir);
    command.env("GIT_ALLOW_PROTOCOL", "none");
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("GIT_NO_LAZY_FETCH", "1");
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    let output = run_command_with_timeout(command, None, BASH_EDIT_DIFF_GIT_TIMEOUT)?;
    if output.timed_out || output.code != 0 {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value = stdout.trim();
    if value.is_empty() || value.chars().any(|character| matches!(character, '\0' | '\r' | '\n')) {
        return None;
    }
    let path = Path::new(value);
    if !path.is_absolute() || path.starts_with(shadow_dir) {
        return None;
    }
    Some(value.to_owned())
}

fn valid_tree_hash(hash: &str) -> bool {
    (40..=64).contains(&hash.len())
        && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// `Aje`: the bash-edit-diff root under the session's temp root, which the
/// host holds canonicalised (port `sandbox::temp_root_path(
/// sandbox::process_env)`).
fn bash_edit_diff_root(host: &dyn BashEditDiffHost) -> PathBuf {
    bash_edit_diff_root_for(&host.temp_root_path())
}

/// The root joined under a temp root. The tests drive the join directly;
/// production gets the temp root from [`BashEditDiffHost::temp_root_path`].
fn bash_edit_diff_root_for(temp_root: &Path) -> PathBuf {
    temp_root.join(BASH_EDIT_DIFF_ROOT_NAME)
}

/// `kxn`: create the root 0700 (without changing an existing directory's
/// mode), then lstat it and require a directory (not a symlink), owned by the
/// current user, with no group or other permission bits.
fn ensure_bash_edit_diff_root_at(root: &Path) -> Option<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(root).ok()?;
    let meta = std::fs::symlink_metadata(root).ok()?;
    if !meta.file_type().is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = rustix::process::getuid().as_raw();
        if meta.uid() != uid || (meta.mode() & 0o077) != 0 {
            return None;
        }
    }
    Some(())
}

fn create_shadow_directory(root: &Path, session_id: &str, repo_root: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let mut session_hasher = std::collections::hash_map::DefaultHasher::new();
    session_id.hash(&mut session_hasher);
    let mut repo_hasher = std::collections::hash_map::DefaultHasher::new();
    repo_root.to_string_lossy().hash(&mut repo_hasher);
    let random = Uuid::new_v4().simple().to_string();
    let name = format!("{}-{}-{}", session_hasher.finish(), repo_hasher.finish(), &random[..16]);
    let dir = root.join(name);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir).ok()?;
    Some(dir)
}

fn create_shadow_subdirectory(path: &Path, recursive: bool) -> Option<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).ok()
}

/// `R2t(..., {flag: "wx"})`: exclusive creation that never follows a link.
fn write_shadow_file(path: &Path, contents: &[u8]) -> Option<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut file = options.open(path).ok()?;
    file.write_all(contents).ok()?;
    file.flush().ok()
}

/// `PEe(source, destination, {exclusive: true, nonBlocking: true})`: open the
/// source without following links or blocking, fstat it as a regular file,
/// and create the destination exclusively with the source's permission bits.
fn copy_file_nofollow_exclusive(source: &Path, destination: &Path) -> Option<()> {
    let mut source_options = std::fs::OpenOptions::new();
    source_options.read(true);
    #[cfg(unix)]
    source_options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut source_file = source_options.open(source).ok()?;
    let metadata = source_file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut destination_options = std::fs::OpenOptions::new();
    destination_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        destination_options
            .custom_flags(libc::O_NOFOLLOW)
            .mode(metadata.permissions().mode() & 0o777);
    }
    let mut destination_file = destination_options.open(destination).ok()?;
    std::io::copy(&mut source_file, &mut destination_file).ok()?;
    destination_file.flush().ok()?;
    Some(())
}

/// `QGr`: every NUL-separated `ls-files -z --stage` entry is either empty or
/// stage zero with a valid repository path.
fn staged_index_valid(stdout: &str) -> bool {
    stdout.split('\0').all(|entry| entry.is_empty() || staged_entry_valid(entry))
}

/// `JGr`: `<mode> <sha> 0<TAB><path>` with a path `xb` admits.
fn staged_entry_valid(entry: &str) -> bool {
    let Some((before, path)) = entry.split_once('\t') else {
        return false;
    };
    let stage = before.split(' ').next_back().unwrap_or("");
    stage == "0" && valid_repo_path(path)
}

/// `cDe`: open without following a link or blocking, fstat the handle as a
/// regular file within `limit`, and read at most `limit` bytes.
fn read_file_nofollow_limited(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    let mut reader = file.take(limit.saturating_add(1));
    reader.read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    Some(bytes)
}

fn read_file_nofollow_string(path: &Path, limit: u64) -> Option<String> {
    let bytes = read_file_nofollow_limited(path, limit)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `path.resolve`: make the path absolute and collapse `.` and `..` without
/// touching the filesystem. `base` anchors a relative path (the session cwd
/// the connector holds); an absolute path needs no anchor. forge-tools never
/// reads the process working directory (hard rule 14).
fn lexical_absolute(path: &Path, base: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_path_buf() } else { base.join(path) };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => {
                normalized.push(std::path::MAIN_SEPARATOR.to_string());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.as_os_str().is_empty() {
        normalized.push(".");
    }
    normalized
}

/// `e2r`: every component from the filesystem root to `path` must be a real
/// directory, never a symlink.
fn path_has_no_symlinks(path: &Path, base: &Path) -> bool {
    let normalized = lexical_absolute(path, base);
    let mut current = PathBuf::new();
    for component in normalized.components() {
        match component {
            std::path::Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            std::path::Component::RootDir => {
                current.push(std::path::MAIN_SEPARATOR.to_string());
            }
            std::path::Component::Normal(part) => {
                current.push(part);
                let Ok(meta) = std::fs::symlink_metadata(&current) else {
                    return false;
                };
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return false;
                }
            }
            std::path::Component::CurDir | std::path::Component::ParentDir => {}
        }
    }
    true
}

/// `M2t`: every direct entry of `dir` is a non-symlink; a missing directory
/// counts as clean and any other read error as a failure.
fn dir_entries_have_no_symlinks(dir: &Path) -> bool {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return true;
        }
        Err(_) => return false,
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        match std::fs::symlink_metadata(entry.path()) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return false;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    true
}

/// `XGr`: resolve an alternates target component by component, refusing any
/// component that is missing, a symlink or not a directory.
fn resolve_walked_path(base: &Path, relative: &str) -> Option<PathBuf> {
    let mut current = base.to_path_buf();
    for part in relative.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            if let Some(parent) = current.parent() {
                current = parent.to_path_buf();
            }
            continue;
        }
        current.push(part);
        let meta = std::fs::symlink_metadata(&current).ok()?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return None;
        }
    }
    Some(current)
}

fn alternate_root_and_relative(objects_dir: &Path, line: &str) -> (PathBuf, String) {
    let path = Path::new(line);
    if !path.is_absolute() {
        return (objects_dir.to_path_buf(), line.to_owned());
    }
    let mut root = PathBuf::new();
    let mut relative: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => root.push(prefix.as_os_str()),
            std::path::Component::RootDir => {
                root.push(std::path::MAIN_SEPARATOR.to_string());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => relative.push("..".to_owned()),
            std::path::Component::Normal(part) => {
                relative.push(part.to_string_lossy().into_owned());
            }
        }
    }
    (root, relative.join("/"))
}

fn path_within(candidate: &Path, base: &Path, anchor: &Path) -> bool {
    let candidate = lexical_absolute(candidate, anchor);
    let base = lexical_absolute(base, anchor);
    candidate == base || candidate.starts_with(&base)
}

/// `b$e`: validate an objects directory and its whole alternates chain: no
/// symlink in the path or the objects/pack directories, no cycle, no entry
/// inside the directory itself, and at most five alternates hops.
fn validate_objects_chain(objects_dir: &Path, base: &Path) -> bool {
    let mut seen = HashSet::new();
    validate_objects_dir(&lexical_absolute(objects_dir, base), 0, &mut seen, base)
}

fn validate_objects_dir(
    dir: &Path,
    depth: usize,
    seen: &mut HashSet<PathBuf>,
    base: &Path,
) -> bool {
    if depth > BASH_EDIT_DIFF_OBJECTS_MAX_DEPTH {
        return false;
    }
    if !seen.insert(dir.to_path_buf()) {
        return false;
    }
    if !path_has_no_symlinks(dir, base) {
        return false;
    }
    if !dir_entries_have_no_symlinks(dir) {
        return false;
    }
    if !dir_entries_have_no_symlinks(&dir.join("pack")) {
        return false;
    }
    let alternates_path = dir.join("info").join("alternates");
    match read_file_nofollow_string(&alternates_path, BASH_EDIT_DIFF_FIXED_FILE_LIMIT) {
        Some(contents) => {
            for line in contents.split('\n') {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let line_path = Path::new(line);
                let resolved = if line_path.is_absolute() {
                    lexical_absolute(line_path, base)
                } else {
                    lexical_absolute(&dir.join(line_path), base)
                };
                if path_within(&resolved, dir, base) {
                    return false;
                }
                let (root, relative) = alternate_root_and_relative(dir, line);
                let Some(target) = resolve_walked_path(&root, &relative) else {
                    return false;
                };
                if !validate_objects_dir(&lexical_absolute(&target, base), depth + 1, seen, base) {
                    return false;
                }
            }
            true
        }
        None => matches!(
            std::fs::symlink_metadata(&alternates_path),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                )
        ),
    }
}

/// `k$e`: resolve the repository's objects directory, mapping a path under a
/// symlinked repository root onto the root's real path.
fn resolve_objects_dir(repository: &GitRepository) -> Option<PathBuf> {
    let objects = lexical_absolute(&repository.common_dir.join("objects"), &repository.root);
    let root = lexical_absolute(&repository.root, Path::new(""));
    if objects == root || !objects.starts_with(&root) {
        return Some(objects);
    }
    let canonical_root = std::fs::canonicalize(&root).ok();
    match canonical_root {
        Some(canonical) if canonical != root => {
            let suffix = objects.strip_prefix(&root).ok()?;
            Some(canonical.join(suffix))
        }
        _ => Some(objects),
    }
}

fn is_valid_shadow_dir_name(name: &str) -> bool {
    static PATTERN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| regex::Regex::new(r"^[0-9a-f-]+-\d+-[0-9a-f]{16}$").ok());
    pattern.as_ref().is_some_and(|pattern| pattern.is_match(name))
}

fn same_file_identity(left: &std::fs::Metadata, right: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        left.ino() == right.ino() && left.dev() == right.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = (left, right);
        true
    }
}

/// `ft`: remove valid shadow run directories under the root that are older
/// than two days. Foreign names, fresh directories and entries whose real
/// path escapes the root are skipped; the root itself is kept.
fn sweep_stale_bash_edit_diff_dirs(root: &Path) {
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let Some(parent) = root.parent() else {
        return;
    };
    let Ok(real_parent) = std::fs::canonicalize(parent) else {
        return;
    };
    let expected_base = real_parent
        .join(root.file_name().unwrap_or_else(|| std::ffi::OsStr::new(BASH_EDIT_DIFF_ROOT_NAME)));
    let Some(cutoff) =
        SystemTime::now().checked_sub(Duration::from_secs(BASH_EDIT_DIFF_STALE_SECS))
    else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified >= cutoff {
            continue;
        }
        let Ok(current_root) = std::fs::symlink_metadata(root) else {
            continue;
        };
        if !same_file_identity(&current_root, &root_meta) {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !is_valid_shadow_dir_name(name) {
            continue;
        }
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let Ok(real_path) = std::fs::canonicalize(&path) else {
            continue;
        };
        if real_path != expected_base.join(name) {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

fn git_unquote(value: &str) -> String {
    let characters: Vec<char> = value.chars().collect();
    let mut bytes: Vec<u8> = Vec::new();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character != '\\' {
            let mut buffer = [0u8; 4];
            bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
            index += 1;
            continue;
        }
        let next = characters.get(index + 1).copied();
        let triple: String = characters.iter().skip(index + 1).take(3).collect();
        if triple.len() == 3 {
            let triple_bytes = triple.as_bytes();
            if (b'0'..=b'3').contains(&triple_bytes[0])
                && triple_bytes[1..].iter().all(|byte| (b'0'..=b'7').contains(byte))
                && let Ok(value) = u8::from_str_radix(&triple, 8)
            {
                bytes.push(value);
                index += 4;
                continue;
            }
        }
        let mapped = match next {
            Some('n') => Some(10),
            Some('t') => Some(9),
            Some('r') => Some(13),
            Some('b') => Some(8),
            Some('a') => Some(7),
            Some('f') => Some(12),
            Some('v') => Some(11),
            Some('"') => Some(34),
            Some('\\') => Some(92),
            _ => None,
        };
        if let Some(byte) = mapped {
            bytes.push(byte);
            index += 2;
        } else {
            bytes.push(92);
            index += 1;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `xb`: a relative path the reference admits from a git diff or status.
fn valid_repo_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') {
        return false;
    }
    if path.chars().any(|character| {
        let code = character as u32;
        code <= 0x1f
            || (0x7f..=0x9f).contains(&code)
            || matches!(character, '\u{2028}' | '\u{2029}')
    }) {
        return false;
    }
    if cfg!(windows) && path.contains(':') {
        return false;
    }
    let components: Vec<&str> =
        if cfg!(windows) { path.split(['/', '\\']).collect() } else { path.split('/').collect() };
    components.iter().all(|component| {
        if component.is_empty() || *component == "." || *component == ".." {
            return false;
        }
        let normalized = component.to_lowercase();
        let normalized = normalized.trim_end_matches(['.', ' ']);
        if normalized == ".git" {
            return false;
        }
        if let Some(rest) = normalized.strip_prefix("git~")
            && !rest.is_empty()
            && rest.bytes().all(|byte| byte.is_ascii_digit())
        {
            return false;
        }
        true
    })
}

impl BashEditDiffShadow {
    fn create(
        host: &dyn BashEditDiffHost,
        repository: &GitRepository,
        session_id: &str,
    ) -> Option<Self> {
        let root = bash_edit_diff_root(host);
        Self::create_in_root(host, repository, session_id, &root)
    }

    fn create_in_root(
        host: &dyn BashEditDiffHost,
        repository: &GitRepository,
        session_id: &str,
        root: &Path,
    ) -> Option<Self> {
        let repo_root = repository.root.clone();
        let result = Self::create_attempt(host, repository, session_id, root);
        if result.is_none() {
            record_snapshot_failure(session_id, &repo_root);
        }
        result
    }

    fn create_attempt(
        host: &dyn BashEditDiffHost,
        repository: &GitRepository,
        session_id: &str,
        root: &Path,
    ) -> Option<Self> {
        let objects_dir = resolve_objects_dir(repository)?;
        if !validate_objects_chain(&objects_dir, &repository.root) {
            return None;
        }
        let env: Vec<(std::ffi::OsString, std::ffi::OsString)> = host
            .process_env_pairs()
            .into_iter()
            .filter(|(name, _)| !blocked_git_env(name.as_os_str()))
            .collect();
        let git = host.resolve_git(&env, &repository.root)?;
        ensure_bash_edit_diff_root_at(root)?;
        sweep_stale_bash_edit_diff_dirs(root);
        let shadow_dir = create_shadow_directory(root, session_id, &repository.root)?;
        let mut shadow = Self {
            session_id: session_id.to_owned(),
            repo_root: repository.root.clone(),
            shadow_dir,
            git_program: git,
            git_env: env,
            real_objects_dir: objects_dir.clone(),
            fixed_files: Vec::new(),
            previous_tree: None,
            before_tree: None,
            skipped_files: HashMap::new(),
            skipped_changed: 0,
            skipped_changed_paths: Vec::new(),
        };
        create_shadow_subdirectory(&shadow.shadow_dir.join("objects").join("info"), true)?;
        create_shadow_subdirectory(&shadow.shadow_dir.join("refs").join("heads"), true)?;
        create_shadow_subdirectory(&shadow.shadow_dir.join("info"), false)?;
        shadow.prepare(host, repository, &objects_dir)?;
        Some(shadow)
    }

    fn prepare(
        &mut self,
        host: &dyn BashEditDiffHost,
        repository: &GitRepository,
        objects_dir: &Path,
    ) -> Option<()> {
        let sha256 = repository_uses_sha256(repository, objects_dir);
        let extensions = if sha256 { "[extensions]\n\tobjectformat = sha256\n" } else { "" };
        let config = format!(
            "[core]\n\trepositoryformatversion = {}\n\tbare = false\n\tlogallrefupdates = false\n\tuntrackedCache = true\n{extensions}",
            i32::from(sha256)
        );
        let mut fixed_files: Vec<(String, String)> = Vec::new();
        let head = "ref: refs/heads/main\n";
        write_shadow_file(&self.shadow_dir.join("HEAD"), head.as_bytes())?;
        fixed_files.push(("HEAD".to_owned(), head.to_owned()));
        write_shadow_file(&self.shadow_dir.join("config"), config.as_bytes())?;
        fixed_files.push(("config".to_owned(), config));
        let alternates = format!("{}\n", objects_dir.display());
        write_shadow_file(
            &self.shadow_dir.join("objects").join("info").join("alternates"),
            alternates.as_bytes(),
        )?;
        fixed_files.push(("objects/info/alternates".to_owned(), alternates));
        let attributes = "* -filter -working-tree-encoding -text -eol -ident !diff\n";
        write_shadow_file(&self.shadow_dir.join("info").join("attributes"), attributes.as_bytes())?;
        fixed_files.push(("info/attributes".to_owned(), attributes.to_owned()));
        let exclude_path =
            objects_dir.parent().unwrap_or(&repository.common_dir).join("info").join("exclude");
        let exclude = read_file_nofollow_string(&exclude_path, BASH_EDIT_DIFF_FIXED_FILE_LIMIT)
            .unwrap_or_default();
        write_shadow_file(&self.shadow_dir.join("info").join("exclude"), exclude.as_bytes())?;
        fixed_files.push(("info/exclude".to_owned(), exclude));
        let excludes = shadow_excludes_file(host, &self.shadow_dir);
        let global_config = excludes
            .map(|path| {
                format!(
                    "[core]\n\texcludesFile = \"{}\"\n",
                    path.replace('\\', "\\\\").replace('"', "\\\"")
                )
            })
            .unwrap_or_default();
        write_shadow_file(&self.shadow_dir.join("config.global"), global_config.as_bytes())?;
        fixed_files.push(("config.global".to_owned(), global_config));
        self.fixed_files = fixed_files;
        let source_index = repository.git_dir.join("index");
        if let Ok(meta) = std::fs::symlink_metadata(&source_index)
            && meta.is_file()
            && meta.len() <= BASH_EDIT_DIFF_MAX_INDEX_BYTES
        {
            let shadow_index = self.shadow_dir.join("index");
            let _ = copy_file_nofollow_exclusive(&source_index, &shadow_index);
            let checked = self.run_git(
                &["ls-files", "-z", "--stage"],
                None,
                "0",
                Some(BASH_EDIT_DIFF_INDEX_VALIDATION_MAX_OUTPUT),
                BASH_EDIT_DIFF_SETUP_TIMEOUT,
            );
            let valid = matches!(
                checked,
                Some(output)
                    if output.code == 0
                        && staged_index_valid(&String::from_utf8_lossy(&output.stdout))
            );
            if !valid {
                let _ = std::fs::remove_file(&shadow_index);
            }
        }
        let _ = self.run_git(
            &["update-index", "--untracked-cache"],
            None,
            "0",
            None,
            BASH_EDIT_DIFF_SETUP_TIMEOUT,
        );
        let initial =
            self.run_git(&["write-tree"], None, "0", None, BASH_EDIT_DIFF_SETUP_TIMEOUT)?;
        let tree = String::from_utf8_lossy(&initial.stdout).trim().to_owned();
        if initial.code != 0 || !valid_tree_hash(&tree) {
            return None;
        }
        Some(())
    }

    /// `Uie`: verify the shadow directory's fixed contents and top-level
    /// entry allowlist, then the real repository's objects chain.
    fn shadow_contents_valid(&self) -> bool {
        for (relative, expected) in &self.fixed_files {
            let Some(actual) = read_file_nofollow_string(
                &self.shadow_dir.join(relative),
                BASH_EDIT_DIFF_FIXED_FILE_LIMIT,
            ) else {
                return false;
            };
            if actual != *expected {
                return false;
            }
        }
        let Ok(entries) = std::fs::read_dir(&self.shadow_dir) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            if !BASH_EDIT_DIFF_SHADOW_ENTRIES.contains(&name) {
                return false;
            }
        }
        validate_objects_chain(&self.real_objects_dir, &self.repo_root)
    }

    fn git_command(&self, args: &[&str], optional_locks: &str) -> std::io::Result<Command> {
        const CONFIG_ARGS: &[&str] = &[
            "--literal-pathspecs",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=",
            "-c",
            "core.askPass=",
            "-c",
            "core.quotePath=false",
            "-c",
            "core.safecrlf=false",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "submodule.recurse=false",
            "-c",
            "log.showSignature=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ];
        // The environment is cleared below with a `PATH` copied back in, so a
        // bare `git` resolves first and std stays on its `posix_spawn` path.
        let mut command = Command::new(&self.git_program);
        command.arg0("git");
        command.args(CONFIG_ARGS).args(args);
        command.current_dir(&self.repo_root);
        command.env_clear();
        for (name, value) in &self.git_env {
            command.env(name, value);
        }
        command.env("GIT_DIR", &self.shadow_dir);
        command.env("GIT_WORK_TREE", &self.repo_root);
        command.env("GIT_CONFIG_GLOBAL", self.shadow_dir.join("config.global"));
        command.env("GIT_CONFIG_NOSYSTEM", "1");
        command.env("GIT_ATTR_NOSYSTEM", "1");
        command.env("GIT_NO_LAZY_FETCH", "1");
        command.env("GIT_NO_REPLACE_OBJECTS", "1");
        command.env("GIT_OPTIONAL_LOCKS", optional_locks);
        command.env("GIT_ALLOW_PROTOCOL", "none");
        command.env("GIT_TERMINAL_PROMPT", "0");
        command.env("GIT_LFS_SKIP_SMUDGE", "1");
        command.env("GIT_SSH_COMMAND", "false");
        Ok(command)
    }

    fn run_git(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        optional_locks: &str,
        max_output: Option<usize>,
        timeout: Duration,
    ) -> Option<GitOutput> {
        let command = self.git_command(args, optional_locks).ok()?;
        let output = run_command_with_timeout(command, input.map(<[u8]>::to_vec), timeout);
        git_output_from_timed(output, max_output)
    }

    /// `X2t`: brings the shadow repository's index and tree in line with the
    /// real worktree and returns the resulting tree hash.
    fn sync_tree(&mut self) -> Option<String> {
        let timeout = if self.previous_tree.is_some() {
            BASH_EDIT_DIFF_GIT_TIMEOUT
        } else {
            BASH_EDIT_DIFF_SETUP_TIMEOUT
        };
        let result = self.sync_tree_inner(timeout);
        if result.is_none() {
            record_snapshot_failure(&self.session_id, &self.repo_root);
        }
        result
    }

    fn sync_tree_inner(&mut self, timeout: Duration) -> Option<String> {
        if !self.shadow_contents_valid() {
            return None;
        }
        let _ = std::fs::remove_file(self.shadow_dir.join("index.lock"));
        let status = self.run_git(
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--untracked-files=normal",
                "--ignored=no",
                "--no-renames",
                "--ignore-submodules=all",
            ],
            None,
            "1",
            Some(BASH_EDIT_DIFF_MAX_OUTPUT),
            timeout,
        )?;
        if status.code != 0 {
            return None;
        }
        let status_text = String::from_utf8_lossy(&status.stdout);
        let mut changes = parse_shadow_status(&status_text);
        if changes.changed.is_empty()
            && changes.deleted.is_empty()
            && changes.untracked_directories.is_empty()
            && let Some(tree) = self.previous_tree.clone()
        {
            self.skipped_files.clear();
            self.skipped_changed = 0;
            self.skipped_changed_paths.clear();
            return Some(tree);
        }
        for deleted in &changes.deleted {
            if !path_parents_are_dirs(&self.repo_root, deleted, &mut HashMap::new()) {
                continue;
            }
            if std::fs::symlink_metadata(self.repo_root.join(deleted))
                .is_ok_and(|meta| meta.is_dir())
            {
                changes.untracked_directories.push(format!("{deleted}/"));
            }
        }
        let mut parent_cache = HashMap::new();
        for chunk in chunk_untracked_paths(&changes.untracked_directories) {
            let mut args: Vec<&str> =
                vec!["ls-files", "-z", "--others", "--exclude-standard", "--"];
            args.extend(chunk.iter().map(String::as_str));
            let listed =
                self.run_git(&args, None, "1", Some(BASH_EDIT_DIFF_MAX_OUTPUT), timeout)?;
            if listed.code != 0 {
                return None;
            }
            let listed_text = String::from_utf8_lossy(&listed.stdout);
            for entry in listed_text.split('\0') {
                if entry.is_empty() || entry.ends_with('/') {
                    continue;
                }
                if valid_repo_path(entry) {
                    changes.changed.push(entry.to_owned());
                }
            }
        }
        if !changes.untracked_directories.is_empty()
            && changes.changed.is_empty()
            && changes.deleted.is_empty()
            && let Some(tree) = self.previous_tree.clone()
        {
            self.skipped_files.clear();
            self.skipped_changed = 0;
            self.skipped_changed_paths.clear();
            return Some(tree);
        }
        let old_skipped = self.skipped_files.clone();
        let mut new_skipped: HashMap<String, String> = HashMap::new();
        let mut skipped_changed = 0usize;
        let mut skipped_changed_paths: Vec<String> = Vec::new();
        let mut index_changes: Vec<String> = Vec::new();
        for path in &changes.changed {
            if !path_parents_are_dirs(&self.repo_root, path, &mut parent_cache) {
                continue;
            }
            let probe = probe_repo_file(&self.repo_root.join(path));
            match probe {
                FileProbe::Unreadable => {
                    let fingerprint = "unreadable".to_owned();
                    new_skipped.insert(path.clone(), fingerprint.clone());
                    if old_skipped.get(path) != Some(&fingerprint) {
                        skipped_changed += 1;
                        skipped_changed_paths.push(path.clone());
                    }
                }
                FileProbe::File { size, fingerprint } if size > BASH_EDIT_DIFF_MAX_FILE_BYTES => {
                    new_skipped.insert(path.clone(), fingerprint.clone());
                    if old_skipped.get(path) != Some(&fingerprint) {
                        skipped_changed += 1;
                        skipped_changed_paths.push(path.clone());
                    }
                }
                FileProbe::File { .. } | FileProbe::Link | FileProbe::Missing => {
                    index_changes.push(path.clone());
                }
                FileProbe::Other => {}
            }
        }
        self.skipped_files = new_skipped;
        self.skipped_changed = skipped_changed;
        self.skipped_changed_paths = skipped_changed_paths;
        if !changes.deleted.is_empty() {
            let mut input: Vec<u8> = Vec::new();
            for path in &changes.deleted {
                input.extend_from_slice(path.as_bytes());
                input.push(0);
            }
            let removed = self.run_git(
                &["update-index", "--force-remove", "-z", "--stdin"],
                Some(&input),
                "0",
                Some(BASH_EDIT_DIFF_MAX_OUTPUT),
                timeout,
            )?;
            if removed.code != 0 {
                return None;
            }
        }
        if !index_changes.is_empty() {
            let mut input: Vec<u8> = Vec::new();
            for path in &index_changes {
                input.extend_from_slice(path.as_bytes());
                input.push(0);
            }
            let updated = self.run_git(
                &["update-index", "--add", "--remove", "-z", "--stdin"],
                Some(&input),
                "0",
                Some(BASH_EDIT_DIFF_MAX_OUTPUT),
                timeout,
            )?;
            if updated.code != 0 {
                return None;
            }
        }
        let written =
            self.run_git(&["write-tree"], None, "0", Some(BASH_EDIT_DIFF_MAX_OUTPUT), timeout)?;
        let tree = String::from_utf8_lossy(&written.stdout).trim().to_owned();
        if written.code != 0 || !valid_tree_hash(&tree) {
            return None;
        }
        self.previous_tree = Some(tree.clone());
        clear_snapshot_failures(&self.session_id, &self.repo_root);
        Some(tree)
    }

    /// `W2t`: the diff between the pre-command tree and the post-command
    /// worktree, or `None` when the command changed no files.
    fn finish(mut self) -> Option<Value> {
        let before = self.before_tree.clone()?;
        let Some(after) = self.sync_tree() else {
            return Some(unavailable_edit_diff());
        };
        if after == before {
            if self.skipped_changed > 0 {
                let changed_files: Vec<String> = self
                    .skipped_changed_paths
                    .iter()
                    .take(BASH_EDIT_DIFF_MAX_CHANGED)
                    .map(|path| join_repo_path(&self.repo_root, path))
                    .collect();
                return Some(json!({
                    "files": [],
                    "moreFiles": self.skipped_changed,
                    "changedFiles": changed_files,
                    "unavailable": true,
                }));
            }
            return None;
        }
        let mut args: Vec<&str> = vec![
            "diff-tree",
            "-r",
            "--raw",
            "-p",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
        ];
        args.push(&before);
        args.push(&after);
        let output = match self.run_git(
            &args,
            None,
            "0",
            Some(BASH_EDIT_DIFF_MAX_OUTPUT),
            BASH_EDIT_DIFF_GIT_TIMEOUT,
        ) {
            Some(output) if output.code == 0 => output,
            _ => return Some(unavailable_edit_diff()),
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let raw = parse_raw_diff(&text);
        let mut raw_status: Vec<(String, String)> = Vec::new();
        let mut empty_paths: Vec<String> = Vec::new();
        for entry in &raw {
            if !valid_repo_path(&entry.path) {
                continue;
            }
            if let Some(existing) = raw_status.iter_mut().find(|(path, _)| *path == entry.path) {
                existing.1.clone_from(&entry.status);
            } else {
                raw_status.push((entry.path.clone(), entry.status.clone()));
            }
            let empty = (entry.status == "A" && is_empty_blob(&entry.new_hash))
                || (entry.status == "D" && is_empty_blob(&entry.old_hash));
            if empty && !empty_paths.contains(&entry.path) {
                empty_paths.push(entry.path.clone());
            }
        }
        let hunks = parse_diff_hunks(&text);
        if raw_status.is_empty() && hunks.is_empty() {
            if self.skipped_changed > 0 {
                let changed_files: Vec<String> = self
                    .skipped_changed_paths
                    .iter()
                    .take(BASH_EDIT_DIFF_MAX_CHANGED)
                    .map(|path| join_repo_path(&self.repo_root, path))
                    .collect();
                return Some(json!({
                    "files": [],
                    "moreFiles": self.skipped_changed,
                    "changedFiles": changed_files,
                    "unavailable": true,
                }));
            }
            return None;
        }
        let mut files: Vec<Value> = Vec::new();
        for path in &empty_paths {
            if files.len() >= BASH_EDIT_DIFF_MAX_FILES {
                break;
            }
            let status = raw_status
                .iter()
                .find(|(candidate, _)| candidate == path)
                .map(|(_, status)| status.as_str())
                .unwrap_or_default();
            let mut file = serde_json::Map::new();
            file.insert("filePath".to_owned(), json!(join_repo_path(&self.repo_root, path)));
            file.insert("hunks".to_owned(), json!([]));
            if status == "A" {
                file.insert("created".to_owned(), json!(true));
            } else {
                file.insert("deleted".to_owned(), json!(true));
            }
            files.push(Value::Object(file));
        }
        for (path, file_hunks) in &hunks {
            if files.len() >= BASH_EDIT_DIFF_MAX_FILES {
                break;
            }
            if !hunks_allowed(file_hunks) {
                continue;
            }
            let Some((_, status)) = raw_status.iter().find(|(candidate, _)| candidate == path)
            else {
                continue;
            };
            let mut file = serde_json::Map::new();
            file.insert("filePath".to_owned(), json!(join_repo_path(&self.repo_root, path)));
            file.insert(
                "hunks".to_owned(),
                Value::Array(file_hunks.iter().map(hunk_json).collect()),
            );
            if status == "A" {
                file.insert("created".to_owned(), json!(true));
            }
            if status == "D" {
                file.insert("deleted".to_owned(), json!(true));
            }
            files.push(Value::Object(file));
        }
        let more_files = std::cmp::max(raw_status.len(), hunks.len()).saturating_sub(files.len())
            + self.skipped_changed;
        let mut changed_paths: Vec<String> = raw_status
            .iter()
            .map(|(path, _)| path.clone())
            .chain(self.skipped_changed_paths.iter().cloned())
            .take(BASH_EDIT_DIFF_MAX_CHANGED)
            .map(|path| join_repo_path(&self.repo_root, &path))
            .collect();
        changed_paths.truncate(BASH_EDIT_DIFF_MAX_CHANGED);
        let mut result = serde_json::Map::new();
        result.insert("files".to_owned(), Value::Array(files));
        result.insert("moreFiles".to_owned(), json!(more_files));
        result.insert("changedFiles".to_owned(), json!(changed_paths));
        if self.skipped_changed > 0 {
            result.insert("unavailable".to_owned(), json!(true));
        }
        Some(Value::Object(result))
    }
}

struct GitOutput {
    code: i32,
    stdout: Vec<u8>,
}

fn unavailable_edit_diff() -> Value {
    json!({"files": [], "moreFiles": 0, "unavailable": true})
}

fn join_repo_path(root: &Path, relative: &str) -> String {
    root.join(relative).to_string_lossy().into_owned()
}

#[derive(Default)]
struct ShadowStatus {
    changed: Vec<String>,
    deleted: Vec<String>,
    untracked_directories: Vec<String>,
}

/// `o2r`: the status entries the reference tracks: staged-only changes are
/// skipped and paths it refuses are ignored.
fn parse_shadow_status(text: &str) -> ShadowStatus {
    let mut status = ShadowStatus::default();
    for entry in text.split('\0') {
        if entry.is_empty() {
            continue;
        }
        if let Some(rest) = entry.strip_prefix("? ") {
            let is_directory = rest.ends_with('/');
            let trimmed = if is_directory { &rest[..rest.len() - 1] } else { rest };
            if valid_repo_path(trimmed) {
                if is_directory {
                    status.untracked_directories.push(rest.to_owned());
                } else {
                    status.changed.push(rest.to_owned());
                }
            }
            continue;
        }
        let spaces = if entry.starts_with("1 ") {
            Some(8)
        } else if entry.starts_with("u ") {
            Some(10)
        } else {
            None
        };
        let Some(spaces) = spaces else {
            continue;
        };
        let Some(path) = status_path_after_spaces(entry, spaces) else {
            continue;
        };
        let bytes = entry.as_bytes();
        let worktree_state = bytes.get(3).copied().unwrap_or(b' ');
        if worktree_state == b'.' || !valid_repo_path(path) {
            continue;
        }
        if worktree_state == b'D' {
            status.deleted.push(path.to_owned());
        } else {
            status.changed.push(path.to_owned());
        }
    }
    status
}

fn status_path_after_spaces(entry: &str, spaces: usize) -> Option<&str> {
    let mut index = 0usize;
    for _ in 0..spaces {
        let relative = entry.get(index..)?.find(' ')?;
        index += relative + 1;
    }
    entry.get(index..)
}

fn chunk_untracked_paths(paths: &[String]) -> Vec<Vec<String>> {
    let mut chunks: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut size = 0usize;
    for path in paths {
        let path_size = path.len() + 1;
        if !current.is_empty() && size + path_size > BASH_EDIT_DIFF_UNTRACKED_CHUNK {
            chunks.push(std::mem::take(&mut current));
            size = 0;
        }
        current.push(path.clone());
        size += path_size;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn path_parents_are_dirs(root: &Path, path: &str, cache: &mut HashMap<PathBuf, bool>) -> bool {
    let components: Vec<&str> = path.split('/').collect();
    let Some((_, parents)) = components.split_last() else {
        return true;
    };
    let mut current = root.to_path_buf();
    for parent in parents {
        current.push(parent);
        let is_dir = *cache
            .entry(current.clone())
            .or_insert_with(|| std::fs::symlink_metadata(&current).is_ok_and(|meta| meta.is_dir()));
        if !is_dir {
            return false;
        }
    }
    true
}

enum FileProbe {
    Link,
    Missing,
    Unreadable,
    Other,
    File { size: u64, fingerprint: String },
}

/// `r2r`: the open-and-stat probe for a changed path; symlinks (ELOOP),
/// missing paths, unreadable files and non-regular files are separated.
fn probe_repo_file(path: &Path) -> FileProbe {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) => {
            return match error.raw_os_error() {
                Some(libc::ELOOP) => FileProbe::Link,
                Some(libc::ENOENT | libc::ENOTDIR) => FileProbe::Missing,
                Some(libc::EACCES | libc::EPERM) => FileProbe::Unreadable,
                _ => FileProbe::Other,
            };
        }
    };
    let Ok(metadata) = file.metadata() else {
        return FileProbe::Other;
    };
    if !metadata.is_file() {
        return FileProbe::Other;
    }
    let size = metadata.len();
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_millis());
    FileProbe::File { size, fingerprint: format!("{size} {mtime_ms}") }
}

struct RawDiffEntry {
    old_hash: String,
    new_hash: String,
    status: String,
    path: String,
}

/// The `--raw` diff headers `diff-tree` writes before the patch bodies.
fn parse_raw_diff(text: &str) -> Vec<RawDiffEntry> {
    static PATTERN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex::Regex::new(r"(?m)^:[0-9]{6} [0-9]{6} (\S+) (\S+) ([A-Z])\t(.+)$").ok()
    });
    let Some(pattern) = pattern.as_ref() else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for captures in pattern.captures_iter(text) {
        let Some(old_hash) = captures.get(1) else {
            continue;
        };
        let Some(new_hash) = captures.get(2) else {
            continue;
        };
        let Some(status) = captures.get(3) else {
            continue;
        };
        let Some(path) = captures.get(4) else {
            continue;
        };
        let raw_path = path.as_str();
        let decoded = if raw_path.len() >= 2 && raw_path.starts_with('"') && raw_path.ends_with('"')
        {
            git_unquote(&raw_path[1..raw_path.len() - 1])
        } else {
            raw_path.to_owned()
        };
        entries.push(RawDiffEntry {
            old_hash: old_hash.as_str().to_owned(),
            new_hash: new_hash.as_str().to_owned(),
            status: status.as_str().to_owned(),
            path: decoded,
        });
    }
    entries
}

fn is_empty_blob(hash: &str) -> bool {
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391".starts_with(hash)
        || "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813".starts_with(hash)
}

struct DiffHunk {
    old_start: i64,
    old_lines: i64,
    new_start: i64,
    new_lines: i64,
    lines: Vec<String>,
}

/// `$ir`: the per-path hunks parsed from a `diff --git` patch, keeping the
/// reference's file cap and line cap.
fn parse_diff_hunks(text: &str) -> Vec<(String, Vec<DiffHunk>)> {
    static CHUNK: OnceLock<Option<regex::Regex>> = OnceLock::new();
    static HUNK: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let chunk_pattern = CHUNK.get_or_init(|| regex::Regex::new(r"(?m)^diff --git ").ok());
    let hunk_pattern =
        HUNK.get_or_init(|| regex::Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").ok());
    let (Some(chunk_pattern), Some(hunk_pattern)) = (chunk_pattern.as_ref(), hunk_pattern.as_ref())
    else {
        return Vec::new();
    };
    let ranges: Vec<(usize, usize)> =
        chunk_pattern.find_iter(text).map(|matched| (matched.start(), matched.end())).collect();
    let mut hunks: Vec<(String, Vec<DiffHunk>)> = Vec::new();
    let mut skipped_large: HashSet<String> = HashSet::new();
    for (index, (_, start)) in ranges.iter().enumerate() {
        if hunks.len() + skipped_large.len() >= BASH_EDIT_DIFF_MAX_FILES_SCANNED {
            break;
        }
        let end = ranges.get(index + 1).map_or(text.len(), |(next_start, _)| *next_start);
        let Some(chunk) = text.get(*start..end) else {
            continue;
        };
        let mut lines = chunk.split('\n');
        let header = lines.next().unwrap_or_default();
        let Some(path) = diff_header_path(header) else {
            continue;
        };
        // The reference compares `g.length`: JavaScript string length in
        // UTF-16 code units, not UTF-8 bytes.
        if chunk.encode_utf16().count() > BASH_EDIT_DIFF_MAX_DIFF_BYTES {
            skipped_large.insert(path);
            continue;
        }
        let mut file_hunks: Vec<DiffHunk> = Vec::new();
        let mut current: Option<DiffHunk> = None;
        let mut total_lines = 0usize;
        for line in lines {
            if let Some(captures) = hunk_pattern.captures(line) {
                if let Some(hunk) = current.take() {
                    file_hunks.push(hunk);
                }
                let old_start = captures
                    .get(1)
                    .and_then(|value| value.as_str().parse::<i64>().ok())
                    .unwrap_or(0);
                let old_lines =
                    captures.get(2).map_or(1, |value| value.as_str().parse::<i64>().unwrap_or(1));
                let new_start = captures
                    .get(3)
                    .and_then(|value| value.as_str().parse::<i64>().ok())
                    .unwrap_or(0);
                let new_lines =
                    captures.get(4).map_or(1, |value| value.as_str().parse::<i64>().unwrap_or(1));
                current = Some(DiffHunk {
                    old_start,
                    old_lines,
                    new_start,
                    new_lines,
                    lines: Vec::new(),
                });
                continue;
            }
            let Some(hunk) = current.as_mut() else {
                continue;
            };
            if line.starts_with('+')
                || line.starts_with('-')
                || line.starts_with(' ')
                || line.is_empty()
            {
                if total_lines >= BASH_EDIT_DIFF_MAX_HUNK_LINES {
                    continue;
                }
                hunk.lines.push(line.to_owned());
                total_lines += 1;
            }
        }
        if let Some(hunk) = current.take() {
            file_hunks.push(hunk);
        }
        if file_hunks.is_empty() {
            continue;
        }
        if let Some(existing) = hunks.iter_mut().find(|(candidate, _)| *candidate == path) {
            existing.1 = file_hunks;
        } else {
            hunks.push((path, file_hunks));
        }
    }
    hunks
}

/// The path from a `diff --git a/... b/...` header, matching the reference's
/// unquoted-same-path branch first and its quoted/unquoted fallback second.
fn diff_header_path(header: &str) -> Option<String> {
    if let Some(rest) = header.strip_prefix("a/") {
        let mut end = rest.len();
        while let Some(position) = rest[..end].rfind(" b/") {
            let left = &rest[..position];
            let right = &rest[position + 3..];
            if !left.is_empty() && left == right {
                return Some(left.to_owned());
            }
            end = position;
        }
    }
    if let Some((_, rest)) = quoted_diff_field(header, "\"a/") {
        if !rest.starts_with(' ') {
            return None;
        }
        return diff_right_field(&rest[1..]);
    }
    if let Some(body) = header.strip_prefix("a/") {
        for (index, _) in body.match_indices(' ') {
            if index == 0 {
                continue;
            }
            let right = &body[index + 1..];
            if let Some(path) = diff_right_field(right) {
                return Some(path);
            }
        }
    }
    None
}

fn quoted_diff_field<'a>(text: &'a str, prefix: &str) -> Option<(&'a str, &'a str)> {
    let rest = text.strip_prefix(prefix)?;
    let bytes = rest.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                index += if index + 1 < bytes.len() { 2 } else { 1 };
            }
            b'"' => return Some((&rest[..index], &rest[index + 1..])),
            _ => index += 1,
        }
    }
    None
}

fn diff_right_field(text: &str) -> Option<String> {
    if text.starts_with("\"b/") {
        let (raw, rest) = quoted_diff_field(text, "\"b/")?;
        if !rest.is_empty() {
            return None;
        }
        return Some(git_unquote(raw));
    }
    let rest = text.strip_prefix("b/")?;
    (!rest.is_empty()).then(|| rest.to_owned())
}

fn hunks_allowed(hunks: &[DiffHunk]) -> bool {
    let mut lines = 0usize;
    let mut chars = 0usize;
    for hunk in hunks {
        lines += hunk.lines.len();
        for line in &hunk.lines {
            chars += line.encode_utf16().count();
        }
    }
    lines < BASH_EDIT_DIFF_MAX_HUNK_LINES && chars <= BASH_EDIT_DIFF_MAX_HUNK_CHARS
}

fn hunk_json(hunk: &DiffHunk) -> Value {
    let lines: Vec<&str> =
        hunk.lines.iter().map(String::as_str).filter(|line| !line.is_empty()).collect();
    json!({
        "oldStart": hunk.old_start,
        "oldLines": hunk.old_lines,
        "newStart": hunk.new_start,
        "newLines": hunk.new_lines,
        "lines": lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests' own temp dir root: the port keeps `unique_test_dir` in its
    /// tests module for a test outside the moved range, so this module
    /// carries its own copy.
    fn unique_test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("hp-bash-edit-diff-{label}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    /// A minimal edit-diff host for the shadow-repository tests: the real
    /// process environment and a `git` resolved on its `PATH`.
    struct MockEditDiffHost {
        cwd: PathBuf,
        session_id: String,
        mode: PermissionMode,
    }

    impl MockEditDiffHost {
        fn new(cwd: impl Into<PathBuf>) -> Self {
            Self {
                cwd: cwd.into(),
                session_id: "edit-diff-test".to_owned(),
                mode: PermissionMode::Auto,
            }
        }
    }

    impl BashEditDiffHost for MockEditDiffHost {
        fn cwd(&self) -> &Path {
            &self.cwd
        }

        fn session_id(&self) -> &str {
            &self.session_id
        }

        fn mode(&self) -> PermissionMode {
            self.mode
        }

        fn env_value(&self, name: &str) -> Option<String> {
            std::env::var(name).ok()
        }

        fn bash_edit_diff_setting(&self, _cwd: &Path) -> BashEditDiffSetting {
            BashEditDiffSetting::default()
        }

        fn launch_session_cwd(&self, fallback: &Path) -> PathBuf {
            fallback.to_path_buf()
        }

        fn temp_root_path(&self) -> PathBuf {
            std::env::temp_dir()
        }

        fn process_env_pairs(&self) -> Vec<(OsString, OsString)> {
            std::env::vars_os().collect()
        }

        fn resolve_git(&self, env: &[(OsString, OsString)], _cwd: &Path) -> Option<PathBuf> {
            let path = env
                .iter()
                .rev()
                .find(|(name, _)| name == "PATH")
                .map_or_else(|| OsString::from("/usr/bin:/bin"), |(_, value)| value.clone());
            std::env::split_paths(&path)
                .map(|directory| directory.join("git"))
                .find(|candidate| candidate.is_file())
        }
    }

    /// The seam test's edit-diff host: fixed gate inputs (`env_value`,
    /// setting, mode) that never read the real process environment, and a
    /// temp root the test owns; the shadow git child inherits the process
    /// environment snapshot.
    struct SeamEditDiffHost {
        cwd: PathBuf,
        session_id: String,
        temp_root: PathBuf,
        env: Vec<(String, String)>,
        setting: BashEditDiffSetting,
        mode: PermissionMode,
        resolve_git: bool,
    }

    impl SeamEditDiffHost {
        fn new(cwd: PathBuf, temp_root: PathBuf) -> Self {
            Self {
                cwd,
                session_id: format!("seam-{}", Uuid::new_v4().simple()),
                temp_root,
                env: Vec::new(),
                setting: BashEditDiffSetting::default(),
                mode: PermissionMode::Auto,
                resolve_git: true,
            }
        }

        fn without_git(mut self) -> Self {
            self.resolve_git = false;
            self
        }
    }

    impl BashEditDiffHost for SeamEditDiffHost {
        fn cwd(&self) -> &Path {
            &self.cwd
        }

        fn session_id(&self) -> &str {
            &self.session_id
        }

        fn mode(&self) -> PermissionMode {
            self.mode
        }

        fn env_value(&self, name: &str) -> Option<String> {
            self.env.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.clone())
        }

        fn bash_edit_diff_setting(&self, _cwd: &Path) -> BashEditDiffSetting {
            self.setting.clone()
        }

        fn launch_session_cwd(&self, fallback: &Path) -> PathBuf {
            fallback.to_path_buf()
        }

        fn temp_root_path(&self) -> PathBuf {
            self.temp_root.clone()
        }

        fn process_env_pairs(&self) -> Vec<(OsString, OsString)> {
            std::env::vars_os().collect()
        }

        fn resolve_git(&self, env: &[(OsString, OsString)], _cwd: &Path) -> Option<PathBuf> {
            if !self.resolve_git {
                return None;
            }
            let path = env
                .iter()
                .rev()
                .find(|(name, _)| name == "PATH")
                .map_or_else(|| OsString::from("/usr/bin:/bin"), |(_, value)| value.clone());
            std::env::split_paths(&path)
                .map(|directory| directory.join("git"))
                .find(|candidate| candidate.is_file())
        }
    }

    /// The `begin_edit_diff` seam through an enabled host: an active round
    /// diffs the committed file it changed, a destructive git command skips
    /// the snapshot, an unreachable git or loose shadow root reports
    /// unavailable, and dropping an active guard removes its shadow directory.
    #[test]
    fn begin_edit_diff_seam_through_an_enabled_host() {
        let repo = git_test_repo("seam-repo");
        commit_file(&repo, "note.txt", "base\n", "base");

        let temp_root = unique_test_dir("seam-active-root");
        let host = SeamEditDiffHost::new(repo.clone(), temp_root.clone());
        let guard = begin_edit_diff(&host, "touch out.txt", false);
        std::fs::write(repo.join("note.txt"), "changed\n").expect("modify note.txt");
        let diff = guard.finish().expect("an active round returns its diff");
        assert!(
            diff["files"][0]["filePath"].as_str().is_some_and(|path| path.ends_with("note.txt")),
            "the committed file is the diff's first entry: {diff}"
        );
        let _ = std::fs::remove_dir_all(&temp_root);

        let temp_root = unique_test_dir("seam-skip-root");
        let host = SeamEditDiffHost::new(repo.clone(), temp_root.clone());
        let diff = begin_edit_diff(&host, "git stash", false)
            .finish()
            .expect("a skipped round returns its diff");
        assert_eq!(diff["skipped"], json!(true));
        let _ = std::fs::remove_dir_all(&temp_root);

        let temp_root = unique_test_dir("seam-unavailable-root");
        let host = SeamEditDiffHost::new(repo.clone(), temp_root.clone()).without_git();
        let diff = begin_edit_diff(&host, "touch out.txt", false)
            .finish()
            .expect("an unavailable round returns its diff");
        assert_eq!(diff["unavailable"], json!(true));
        let loose_root = bash_edit_diff_root_for(&temp_root);
        std::fs::create_dir_all(&loose_root).expect("loose root");
        let mut permissions =
            std::fs::metadata(&loose_root).expect("loose root metadata").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&loose_root, permissions).expect("loosen root");
        let host = SeamEditDiffHost::new(repo.clone(), temp_root.clone());
        let diff = begin_edit_diff(&host, "touch out.txt", false)
            .finish()
            .expect("an unavailable round returns its diff");
        assert_eq!(diff["unavailable"], json!(true));
        let _ = std::fs::remove_dir_all(&temp_root);

        let temp_root = unique_test_dir("seam-drop-root");
        let host = SeamEditDiffHost::new(repo.clone(), temp_root.clone());
        let guard = begin_edit_diff(&host, "touch out.txt", false);
        let entries = std::fs::read_dir(bash_edit_diff_root_for(&temp_root))
            .expect("shadow root entries")
            .count();
        assert_eq!(entries, 1, "an active round holds one shadow dir under the root");
        drop(guard);
        let entries = std::fs::read_dir(bash_edit_diff_root_for(&temp_root))
            .expect("shadow root entries after drop")
            .count();
        assert_eq!(entries, 0, "dropping the guard removes the shadow dir");
        let _ = std::fs::remove_dir_all(&temp_root);
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// `U2t`: the enablement gate's precedence: the tri-state environment
    /// override, then the first policy/flag/user setting, then the merge
    /// default and the mode gate.
    #[test]
    fn bash_edit_diff_enabled_follows_the_gate_precedence() {
        let host = |env: &[(&str, &str)], setting: BashEditDiffSetting, mode: PermissionMode| {
            let mut host = SeamEditDiffHost::new(PathBuf::from("/tmp"), PathBuf::from("/tmp"));
            host.env =
                env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
            host.setting = setting;
            host.mode = mode;
            host
        };
        let first_false = BashEditDiffSetting { first: Some(json!(false)), merged_false: false };
        let first_true = BashEditDiffSetting { first: Some(json!(true)), merged_false: false };

        assert!(bash_edit_diff_enabled(&host(
            &[("CLAUDE_CODE_BASH_EDIT_DIFF", "1")],
            first_false.clone(),
            PermissionMode::Ask,
        )));
        assert!(!bash_edit_diff_enabled(&host(
            &[("CLAUDE_CODE_BASH_EDIT_DIFF", "false")],
            first_true.clone(),
            PermissionMode::Auto,
        )));
        assert!(bash_edit_diff_enabled(&host(
            &[("CLAUDE_CODE_BASH_EDIT_DIFF", "garbage")],
            first_true.clone(),
            PermissionMode::Ask,
        )));
        assert!(!bash_edit_diff_enabled(&host(
            &[("CLAUDE_CODE_BASH_EDIT_DIFF", "garbage")],
            first_false.clone(),
            PermissionMode::Auto,
        )));
        assert!(!bash_edit_diff_enabled(&host(&[], first_false, PermissionMode::Auto)));
        assert!(!bash_edit_diff_enabled(&host(
            &[],
            BashEditDiffSetting { first: Some(json!(true)), merged_false: true },
            PermissionMode::Auto,
        )));
        assert!(bash_edit_diff_enabled(&host(&[], first_true, PermissionMode::Ask)));
        assert!(!bash_edit_diff_enabled(&host(
            &[],
            BashEditDiffSetting::default(),
            PermissionMode::Ask,
        )));
        assert!(bash_edit_diff_enabled(&host(
            &[],
            BashEditDiffSetting::default(),
            PermissionMode::Auto,
        )));
        assert!(!bash_edit_diff_enabled(&host(
            &[("CLAUDE_CODE_THRIFTY_SONIC", "0")],
            BashEditDiffSetting::default(),
            PermissionMode::Auto,
        )));
    }

    /// `bAt`: `CLAUDE_CODE_THRIFTY_SONIC` is a tri-state override on the
    /// model/cohort default; the generic default stays on, so only an explicit
    /// false spelling switches auto/bypass snapshots off.
    #[test]
    fn thrifty_sonic_is_a_tri_state_gate_on_auto_and_bypass_snapshots() {
        assert!(thrifty_sonic_enabled_from(None));
        assert!(thrifty_sonic_enabled_from(Some("")));
        assert!(thrifty_sonic_enabled_from(Some("garbage")));
        assert!(thrifty_sonic_enabled_from(Some("1")));
        assert!(thrifty_sonic_enabled_from(Some("true")));
        assert!(!thrifty_sonic_enabled_from(Some("0")));
        assert!(!thrifty_sonic_enabled_from(Some("false")));
        assert!(!thrifty_sonic_enabled_from(Some("off")));
        assert!(bash_edit_diff_mode_gate(PermissionMode::Auto, None));
        assert!(bash_edit_diff_mode_gate(PermissionMode::BypassPermissions, None));
        assert!(!bash_edit_diff_mode_gate(PermissionMode::Ask, None));
        assert!(!bash_edit_diff_mode_gate(PermissionMode::BypassPermissions, Some("0")));
        assert!(bash_edit_diff_mode_gate(PermissionMode::Auto, Some("1")));
    }

    /// `Bn`: an automatically allowed read-only command (`N$e`, `vOt`'s
    /// `allow`) never takes a snapshot. A plain `ls` must skip it while a
    /// write or a redirection still snapshots.
    #[test]
    fn read_only_allowed_commands_skip_the_edit_diff_snapshot() {
        let cwd = unique_test_dir("gate-cwd");
        assert!(!edit_diff_gate_allows("ls", &cwd, false, true));
        assert!(!edit_diff_gate_allows("git status", &cwd, false, true));
        assert!(!edit_diff_gate_allows("cat README.md", &cwd, false, true));
        assert!(edit_diff_gate_allows("touch created.txt", &cwd, false, true));
        assert!(edit_diff_gate_allows("echo hi > out.txt", &cwd, false, true));
        assert!(!edit_diff_gate_allows("touch created.txt", &cwd, true, true));
        assert!(!edit_diff_gate_allows("touch created.txt", &cwd, false, false));
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// `N$e`/`vOt(...).behavior === "allow"`: the reference's allow predicate
    /// decides the edit-diff skip, distinct from the permission-oriented
    /// `is_read_only`. Measured shapes: awk redirection, find `-fprint0`/
    /// `-files0-from`, `tree -o`, `cd sub && git status` and a git command in
    /// a bare-indicator directory take the snapshot; `ls 2>&1` and
    /// `/dev/null` redirects skip it.
    #[test]
    fn edit_diff_gate_matches_the_reference_allow_shapes() {
        let cwd = unique_test_dir("gate-shapes");
        for command in [
            "awk 'BEGIN{print \"x\" > \"out.txt\"}'",
            "awk 'BEGIN{print \"hi\"}'",
            "find . -fprint0 out",
            "find . -fprint out",
            "find . -files0-from list",
            "find . -delete",
            "tree -o out.html",
            "tree --output out.html",
            "ls > out.txt",
            "cd sub && git status",
            "echo $FOO",
            "echo hi &",
            "(echo hi)",
            "git log *",
            ":",
            "whereis ls",
            "shasum note.txt",
            "uniq note.txt",
            "sed 's/a/b/' note.txt",
        ] {
            assert!(
                edit_diff_gate_allows(command, &cwd, false, true),
                "{command:?} must take a snapshot"
            );
        }
        for command in [
            "ls 2>&1",
            "ls > /dev/null",
            "cat note.txt 2>&1",
            "printf hi 2>&1",
            "find . -name note.txt",
            "tree",
            "cd sub && echo hi",
            "uniq",
            "sed -n 1p note.txt",
            "ls | cat",
            "ls *.txt",
            "command ls",
            "pwd",
            "\"echo\" hi",
        ] {
            assert!(
                !edit_diff_gate_allows(command, &cwd, false, true),
                "{command:?} must skip the snapshot"
            );
        }
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// `eet`/`JN`/`VCt`: the gate validates every flag against the reference's
    /// safeFlags tables and dangerous callbacks.
    #[test]
    fn edit_diff_gate_validates_reference_safe_flags() {
        let cwd = unique_test_dir("gate-flags");
        for command in [
            "sort -o out.txt note.txt",
            "rg --pre 'sh -c \"touch pwn\"' x .",
            "file -C",
            "date -s 2020-01-01",
            "hostname x",
            "sed -n 1p -i.bak note.txt",
            "sed -n 1p -i note.txt",
            "sed -n -e 1p note.txt",
            "sed -n --expression 1p note.txt",
            "git diff --ext-diff",
            "git status --bogus",
            "git log --format=%G?",
            "git log -n5",
            "hostname --foo",
        ] {
            assert!(
                edit_diff_gate_allows(command, &cwd, false, true),
                "{command:?} must take a snapshot"
            );
        }
        for command in [
            "sort note.txt",
            "rg -n foo note.txt",
            "file note.txt",
            "date",
            "date -u",
            "hostname -f",
            "sed -n 1p note.txt",
            "sed --quiet 1p note.txt",
            "git diff --no-ext-diff",
            "git diff --no-index /dev/null /dev/null",
            "git status --short",
            "git log --oneline",
            "git log -3",
            "git log --format=oneline",
        ] {
            assert!(
                !edit_diff_gate_allows(command, &cwd, false, true),
                "{command:?} must skip the snapshot"
            );
        }
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// `Awr`/`Iwr`/`ywr`: the hMe/Pwr/Awr allow entries F5's flat list missed.
    #[test]
    fn edit_diff_gate_accepts_reference_hme_awr_and_pwr_commands() {
        let cwd = unique_test_dir("gate-allow-list");
        for command in [
            "tac note.txt",
            "rev note.txt",
            "column -t note.txt",
            "paste note.txt",
            "od -c note.txt",
            "strings note.txt",
            "base64 note.txt",
            "cal",
            "uptime",
            "nl note.txt",
            "fmt note.txt",
            "fold note.txt",
            "tsort note.txt",
            "pr note.txt",
            "man ls",
            "pgrep sh",
            "ss -l",
            "fd .",
            "fdfind .",
            "tput cols",
            "docker ps",
            "node -v",
            "python --version",
            "ip addr",
            "ifconfig",
            "history",
            "arch",
            "[[ -n x ]]",
        ] {
            assert!(
                !edit_diff_gate_allows(command, &cwd, false, true),
                "{command:?} must skip the snapshot"
            );
        }
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// The reference's per-command glob test, placeholder rejection and
    /// leading environment-assignment handling.
    #[test]
    fn edit_diff_gate_uses_per_command_glob_and_placeholders() {
        let cwd = unique_test_dir("gate-glob");
        for command in [
            "echo * && jq .",
            "echo * && cat note.txt",
            "ls *.txt",
            "cat \"xy$(echo z)\"",
            "tac \"xy$(echo z)\"",
            "echo \"xy$(echo z)\"",
            "find . -name \"xy$(echo z)\"",
            "LC_ALL=C git status",
            "LC_ALL=C grep foo",
            "LANG=C sort note.txt",
            "LC_ALL=C sed -n 1p note.txt",
        ] {
            assert!(
                !edit_diff_gate_allows(command, &cwd, false, true),
                "{command:?} must skip the snapshot"
            );
        }
        for command in [
            "jq *",
            "git log *",
            "grep \"xy$(echo z)\" note.txt",
            "find . -name $(echo x)",
            "tree $(echo x)",
            "grep $(echo x) p",
            "FOO=bar git status",
            "env LC_ALL=C git status",
            "LC_ALL=C git diff --ext-diff",
        ] {
            assert!(
                edit_diff_gate_allows(command, &cwd, false, true),
                "{command:?} must take a snapshot"
            );
        }
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// `ad989d40`: `test`'s dangerous callback flags `-t` only when the next
    /// argument is not numeric. The `-v`/`-R`/`-a`/`-o` and `[` checks are
    /// unconditional; the numeric comparison flags (`-eq`, `-ne`, `-lt`, `-le`,
    /// `-gt`, `-ge`) are conditional on a non-numeric neighbour.
    #[test]
    fn edit_test_dangerous_flags_t_only_with_a_non_numeric_neighbour() {
        let args =
            |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect::<Vec<String>>();
        for words in [
            &["-t", "1"][..],
            &["-t", "0"][..],
            &["-t", "-1"][..],
            &["-t"][..],
            &["1", "-eq", "1"][..],
            &["foo"][..],
        ] {
            assert!(!edit_test_dangerous(&args(words)), "{words:?} must be allowed");
        }
        for words in [
            &["-t", "abc"][..],
            &["-t", "foo"][..],
            &["-v"][..],
            &["-R"][..],
            &["-a"][..],
            &["-o"][..],
            &["foo[bar]"][..],
        ] {
            assert!(edit_test_dangerous(&args(words)), "{words:?} must be dangerous");
        }
        assert!(edit_ywr("test -t 1"), "test -t 1 must be allowed through the test table");
        assert!(!edit_ywr("test -t abc"), "test -t abc must be refused by the test table");
        let cwd = unique_test_dir("gate-test-t");
        assert!(
            !edit_diff_gate_allows("test -t 1", &cwd, false, true),
            "test -t 1 must skip the snapshot"
        );
        assert!(
            edit_diff_gate_allows("test -t abc", &cwd, false, true),
            "test -t abc must take the snapshot"
        );
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// `nDe`: bare-repo indicators make a git command's gate take the
    /// snapshot; a trusted `.git` directory at the directory short-circuits
    /// that walk, and a trusted `.git` redirect target stays trusted.
    #[test]
    fn git_bare_indicator_gate_matches_the_reference_states() {
        assert!(git_bare_repo_gate(Path::new("relative/path")));
        assert!(!reference_read_only_command("git status", Some(Path::new("relative/path"))));

        let bare = unique_test_dir("gate-bare");
        std::fs::write(bare.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        std::fs::create_dir_all(bare.join("objects")).expect("objects");
        std::fs::create_dir_all(bare.join("refs")).expect("refs");
        assert!(git_bare_repo_gate(&bare));
        assert!(edit_diff_gate_allows("git status", &bare, false, true));
        assert!(edit_diff_gate_allows("git log", &bare, false, true));
        assert!(!edit_diff_gate_allows("ls", &bare, false, true));

        let trusted = unique_test_dir("gate-trusted");
        let git = trusted.join(".git");
        std::fs::create_dir_all(git.join("objects")).expect("objects");
        std::fs::create_dir_all(git.join("refs")).expect("refs");
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        std::fs::write(trusted.join("HEAD"), "ref: refs/heads/main\n").expect("bare HEAD");
        assert!(!git_bare_repo_gate(&trusted));
        assert!(!edit_diff_gate_allows("git status", &trusted, false, true));

        // A bare-indicator subdirectory inside a trusted repository still
        // trips the gate: the reference checks indicators before the parent.
        let nested = trusted.join("sub");
        std::fs::create_dir_all(nested.join("objects")).expect("sub objects");
        std::fs::write(nested.join("HEAD"), "ref: refs/heads/main\n").expect("sub HEAD");
        assert!(git_bare_repo_gate(&nested));

        // A `.git` file redirecting outside the session without a `.git`
        // component is plantable; one under a `.git` component with a valid
        // HEAD is trusted.
        let outside = unique_test_dir("gate-outside");
        let redirect = unique_test_dir("gate-redirect");
        std::fs::write(redirect.join(".git"), format!("gitdir: {}\n", outside.display()))
            .expect("gitdir file");
        assert!(git_bare_repo_gate(&redirect));

        let worktree_target = outside.join(".git").join("worktrees").join("w");
        std::fs::create_dir_all(&worktree_target).expect("worktree target");
        std::fs::write(worktree_target.join("HEAD"), "ref: refs/heads/main\n")
            .expect("worktree HEAD");
        std::fs::write(redirect.join(".git"), format!("gitdir: {}\n", worktree_target.display()))
            .expect("worktree gitdir file");
        assert!(!git_bare_repo_gate(&redirect));

        let _ = std::fs::remove_dir_all(&bare);
        let _ = std::fs::remove_dir_all(&trusted);
        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&redirect);
    }

    #[cfg(unix)]
    fn set_path_mtime(path: &Path, time: SystemTime) {
        let elapsed = time.duration_since(UNIX_EPOCH).expect("time after epoch");
        let timestamp = rustix::fs::Timespec {
            tv_sec: rustix::fs::Secs::try_from(elapsed.as_secs()).expect("seconds fit"),
            tv_nsec: rustix::fs::Nsecs::from(elapsed.subsec_nanos()),
        };
        let timestamps =
            rustix::fs::Timestamps { last_access: timestamp, last_modification: timestamp };
        rustix::fs::utimensat(rustix::fs::CWD, path, &timestamps, rustix::fs::AtFlags::empty())
            .expect("set mtime");
    }

    /// `kxn`: the shadow root is `<temp_root>/bash-edit-diff` created 0700 and
    /// verified by lstat; a loose-permissioned or symlinked root refuses with
    /// `unavailable`. The per-run dir is 0700 and carries the reference's
    /// `<hash>-<hash>-<16 hex>` name.
    #[test]
    fn the_shadow_root_is_private_and_a_loose_root_is_refused() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let base = unique_test_dir("root");
        let root = bash_edit_diff_root_for(&base);
        assert_eq!(root.file_name().and_then(std::ffi::OsStr::to_str), Some("bash-edit-diff"));
        assert!(ensure_bash_edit_diff_root_at(&root).is_some());
        let meta = std::fs::symlink_metadata(&root).expect("root meta");
        assert!(meta.file_type().is_dir());
        assert_eq!(meta.mode() & 0o077, 0);
        assert_eq!(meta.mode() & 0o700, 0o700);
        let run = create_shadow_directory(&root, "session-1", Path::new("/tmp/repo"))
            .expect("shadow run dir");
        let name = run.file_name().and_then(std::ffi::OsStr::to_str).expect("name");
        assert!(is_valid_shadow_dir_name(name), "unexpected shadow dir name {name}");
        let run_meta = std::fs::symlink_metadata(&run).expect("run meta");
        assert_eq!(run_meta.mode() & 0o777, 0o700);

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755))
            .expect("loosen root");
        assert!(ensure_bash_edit_diff_root_at(&root).is_none());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).ok();

        let other = unique_test_dir("root-symlink");
        let symlink_root = bash_edit_diff_root_for(&other);
        let target = unique_test_dir("root-target");
        std::os::unix::fs::symlink(&target, &symlink_root).expect("symlink root");
        assert!(ensure_bash_edit_diff_root_at(&symlink_root).is_none());
        let _ = std::fs::remove_file(&symlink_root);
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&other);
        let _ = std::fs::remove_dir_all(&target);
    }

    /// `ft`: the stale sweep removes matching sibling directories older than
    /// two days and leaves fresh, foreign-named and symlinked entries alone.
    #[test]
    fn the_stale_shadow_sweep_removes_only_old_matching_directories() {
        let root = unique_test_dir("sweep-root");
        let old = root.join("deadbeef-42-0123456789abcdef");
        let fresh = root.join("cafebabe-7-fedcba9876543210");
        let foreign = root.join("not-a-shadow-dir");
        let target = root.join("target");
        std::fs::create_dir_all(&old).expect("old dir");
        std::fs::create_dir_all(&fresh).expect("fresh dir");
        std::fs::create_dir_all(&foreign).expect("foreign dir");
        std::fs::create_dir_all(&target).expect("target dir");
        let stale_link = root.join("1111-22-0011223344556677");
        std::os::unix::fs::symlink(&target, &stale_link).expect("symlink entry");
        let old_time = SystemTime::now()
            .checked_sub(Duration::from_secs(3 * 24 * 60 * 60))
            .expect("three days ago");
        set_path_mtime(&old, old_time);
        set_path_mtime(&foreign, old_time);
        set_path_mtime(&target, old_time);
        sweep_stale_bash_edit_diff_dirs(&root);
        assert!(!old.exists(), "old matching dir must be swept");
        assert!(fresh.exists(), "fresh dir must remain");
        assert!(foreign.exists(), "foreign-named dir must remain");
        assert!(stale_link.exists(), "symlinked entry must remain");
        assert!(target.exists(), "symlink target must remain");
        assert!(root.exists(), "the root itself must remain");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Shadow files are written `O_CREAT|O_EXCL|O_NOFOLLOW`: an existing path
    /// or symlink is refused rather than followed.
    #[test]
    fn shadow_files_are_created_exclusively_without_following_links() {
        let dir = unique_test_dir("exclusive");
        let file = dir.join("HEAD");
        assert!(write_shadow_file(&file, b"first").is_some());
        assert!(write_shadow_file(&file, b"second").is_none());
        assert_eq!(std::fs::read(&file).expect("content"), b"first");
        let target = dir.join("target");
        std::fs::write(&target, b"untouched").expect("target");
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(write_shadow_file(&link, b"overwrite").is_none());
        assert_eq!(std::fs::read(&target).expect("target content"), b"untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The timed child wait kills a hung command at the deadline instead of
    /// waiting forever.
    #[test]
    fn a_timed_command_is_killed_at_the_deadline() {
        let mut command = Command::new("/bin/sleep");
        command.arg("5");
        let started = Instant::now();
        let output =
            run_command_with_timeout(command, None, Duration::from_millis(50)).expect("spawn");
        assert!(output.timed_out, "the child must be killed at the deadline");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// Writing stdin concurrently with the child's stderr drain keeps a child
    /// that fills its stderr pipe before reading stdin from deadlocking.
    #[test]
    fn stdin_writing_does_not_deadlock_when_the_child_fills_stderr() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "dd if=/dev/zero bs=1000 count=200 2>/dev/null >&2; cat >/dev/null"]);
        let input = vec![0u8; 200_000];
        let output =
            run_command_with_timeout(command, Some(input), Duration::from_secs(5)).expect("spawn");
        assert!(!output.timed_out, "the child must not deadlock on its pipes");
        assert_eq!(output.code, 0);
    }

    /// A timed-out git call maps to `None` (unavailable); two snapshot
    /// failures for one session/repo stop further attempts.
    #[test]
    fn git_timeouts_map_to_unavailable_and_two_failures_give_up() {
        assert!(
            git_output_from_timed(
                Some(TimedCommandOutput { code: 0, stdout: b"x".to_vec(), timed_out: true }),
                None,
            )
            .is_none()
        );
        let ok = git_output_from_timed(
            Some(TimedCommandOutput { code: 0, stdout: b"tree\n".to_vec(), timed_out: false }),
            None,
        )
        .expect("ok output");
        assert_eq!(ok.code, 0);
        assert_eq!(ok.stdout, b"tree\n");
        let limited = git_output_from_timed(
            Some(TimedCommandOutput { code: 0, stdout: vec![b'x'; 5], timed_out: false }),
            Some(4),
        )
        .expect("limited output");
        assert_eq!(limited.code, 1);
        assert!(limited.stdout.is_empty());

        let session = format!("give-up-{}", Uuid::new_v4().simple());
        let repo = PathBuf::from("/tmp/hp-bash-edit-diff-give-up-repo");
        assert!(!snapshot_given_up(&session, &repo));
        record_snapshot_failure(&session, &repo);
        assert!(!snapshot_given_up(&session, &repo));
        record_snapshot_failure(&session, &repo);
        assert!(snapshot_given_up(&session, &repo));
        assert!(!snapshot_given_up("another-session", &repo));
        assert!(!snapshot_given_up(&session, Path::new("/tmp/other-repo")));
    }

    /// `X2t`'s `$ie.delete(e)`: a completed tree write clears the give-up
    /// counter. Two transient sync failures give up; the next sync that
    /// writes a tree resets the count, so a further transient failure does not
    /// give up and the round still emits its diff.
    #[test]
    fn a_successful_sync_clears_the_give_up_counter() {
        let repo = git_test_repo("give-up-reset");
        commit_file(&repo, "note.txt", "base\n", "base");
        let repository = test_git_repository(&repo);
        let root_parent = unique_test_dir("give-up-reset-shadow");
        let root = root_parent.join(BASH_EDIT_DIFF_ROOT_NAME);
        let session = format!("reset-{}", Uuid::new_v4().simple());
        let host = MockEditDiffHost::new(Path::new("/tmp"));
        let mut shadow = BashEditDiffShadow::create_in_root(&host, &repository, &session, &root)
            .expect("shadow");
        let before = shadow.sync_tree().expect("initial sync");
        assert!(!snapshot_given_up(&session, &shadow.repo_root));
        let head = shadow.shadow_dir.join("HEAD");
        std::fs::write(&head, b"corrupt\n").expect("corrupt shadow HEAD");
        assert!(shadow.sync_tree().is_none());
        assert!(shadow.sync_tree().is_none());
        assert!(snapshot_given_up(&session, &shadow.repo_root), "two failed syncs give up");
        std::fs::write(&head, b"ref: refs/heads/main\n").expect("restore shadow HEAD");
        std::fs::write(repo.join("note.txt"), "changed\n").expect("write change");
        assert!(shadow.sync_tree().is_some(), "the restored shadow syncs");
        assert!(
            !snapshot_given_up(&session, &shadow.repo_root),
            "a completed tree write clears the give-up counter"
        );
        std::fs::write(&head, b"corrupt\n").expect("corrupt shadow HEAD again");
        assert!(shadow.sync_tree().is_none());
        assert!(
            !snapshot_given_up(&session, &shadow.repo_root),
            "a fresh failure after the reset does not give up"
        );
        std::fs::write(&head, b"ref: refs/heads/main\n").expect("restore shadow HEAD again");
        assert!(shadow.sync_tree().is_some());
        shadow.before_tree = Some(before);
        std::fs::write(repo.join("note.txt"), "changed again\n").expect("write change again");
        let diff = shadow.finish().expect("a diff is emitted after the reset");
        assert!(diff.get("unavailable").is_none(), "{diff}");
        assert!(
            diff["changedFiles"][0].as_str().is_some_and(|path| path.ends_with("note.txt")),
            "the reset round reports note.txt: {diff}"
        );
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&root_parent);
    }

    /// `Kt`/`Ew`: repository discovery walks the filesystem for `.git` with no
    /// git subprocess, so a nested directory, a bare-indicator subdirectory
    /// and a linked worktree resolve to their repository root, git directory
    /// and common directory.
    #[test]
    fn repository_discovery_walks_the_filesystem_without_git_queries() {
        let repo = git_test_repo("fs-walk");
        commit_file(&repo, "note.txt", "base\n", "base");
        let repo_root = std::fs::canonicalize(&repo).expect("canonical repo");
        let nested = repo.join("a").join("b");
        std::fs::create_dir_all(&nested).expect("nested dir");
        assert_eq!(find_git_root(&nested, Path::new("")).as_deref(), Some(repo_root.as_path()));
        let repository = test_git_repository(&nested);
        assert_eq!(repository.root, repo_root);
        assert_eq!(repository.git_dir, repo_root.join(".git"));
        assert_eq!(repository.common_dir, repo_root.join(".git"));
        // A bare-indicator subdirectory makes `git rev-parse` treat the
        // directory as a bare repository; the filesystem walk still finds the
        // enclosing repository.
        let bare_indicator = repo.join("bareind");
        std::fs::create_dir_all(bare_indicator.join("objects")).expect("bare objects");
        std::fs::create_dir_all(bare_indicator.join("refs")).expect("bare refs");
        std::fs::write(bare_indicator.join("HEAD"), "ref: refs/heads/main\n").expect("bare HEAD");
        assert_eq!(
            find_git_root(&bare_indicator, Path::new("")).as_deref(),
            Some(repo_root.as_path())
        );
        // A linked worktree resolves its gitdir file and commondir.
        let wt_parent = unique_test_dir("fs-walk-wt");
        let wt = wt_parent.join("worktree");
        let output = run_test_git(
            &repo,
            &["worktree", "add", "-q", wt.to_str().expect("utf8 path"), "-b", "wt"],
        );
        assert!(output.status.success(), "git worktree add failed");
        let wt_root = std::fs::canonicalize(&wt).expect("canonical worktree");
        let repository = test_git_repository(&wt);
        assert_eq!(repository.root, wt_root);
        assert!(
            repository.git_dir.starts_with(repo_root.join(".git").join("worktrees")),
            "git dir: {}",
            repository.git_dir.display()
        );
        assert_eq!(repository.common_dir, repo_root.join(".git"));
        let outside = unique_test_dir("fs-walk-outside");
        assert_eq!(find_git_root(&outside, Path::new("")), None);
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&wt_parent);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// `Ce`/`b$e`: a `.git` symlink is accepted at root discovery wherever
    /// it points, and the shadow's objects-chain validation then refuses the
    /// symlinked path, so the round is unavailable. Measured on the reference
    /// for an absolute outside target, a parent-relative outside target, a
    /// chained symlink and a target inside the base: every shape finds the
    /// root and fails the shadow.
    #[test]
    fn git_symlinks_are_accepted_at_root_discovery_and_fail_shadow_validation() {
        let parent = canonical_test_dir("git-symlink-shapes");
        let outside_repo = parent.join("outside").join("repo");
        std::fs::create_dir_all(&outside_repo).expect("outside repo dir");
        let init = run_test_git(&outside_repo, &["init", "-q", "-b", "main"]);
        assert!(init.status.success(), "git init outside repo");
        let make_base = |name: &str| {
            let base = parent.join(name);
            std::fs::create_dir_all(&base).expect("base dir");
            base
        };

        let absolute = make_base("absolute");
        std::os::unix::fs::symlink(outside_repo.join(".git"), absolute.join(".git"))
            .expect("absolute .git symlink");
        let parent_relative = make_base("parent-relative");
        std::os::unix::fs::symlink("../outside/repo/.git", parent_relative.join(".git"))
            .expect("parent-relative .git symlink");
        let chained = make_base("chained");
        std::fs::create_dir_all(chained.join("sub")).expect("chain sub");
        std::os::unix::fs::symlink(outside_repo.join(".git"), chained.join("sub").join("link"))
            .expect("chain link");
        std::os::unix::fs::symlink("sub/link", chained.join(".git")).expect("chain .git");
        let inside = make_base("inside");
        let init_inside = run_test_git(&inside, &["init", "-q", "-b", "main"]);
        assert!(init_inside.status.success(), "git init inside repo");
        std::fs::rename(inside.join(".git"), inside.join("real.git")).expect("move git dir");
        std::os::unix::fs::symlink("real.git", inside.join(".git")).expect("inside .git symlink");

        for base in [absolute, parent_relative, chained, inside] {
            let root = find_git_root(&base, Path::new(""))
                .unwrap_or_else(|| panic!("root accepted for {}", base.display()));
            assert_eq!(root, base);
            let repository = git_repository_at_root(&root, Path::new(""))
                .unwrap_or_else(|| panic!("repository for {}", base.display()));
            assert_eq!(repository.git_dir, root.join(".git"));
            let objects = resolve_objects_dir(&repository)
                .unwrap_or_else(|| panic!("objects dir for {}", base.display()));
            assert!(
                !validate_objects_chain(&objects, Path::new("")),
                "symlinked .git must fail objects validation for {}",
                base.display()
            );
            let session = format!("git-symlink-{}", Uuid::new_v4().simple());
            let host = MockEditDiffHost::new(Path::new("/tmp"));
            assert!(
                BashEditDiffShadow::create_in_root(
                    &host,
                    &repository,
                    &session,
                    &base.join(BASH_EDIT_DIFF_ROOT_NAME),
                )
                .is_none(),
                "shadow setup must be unavailable for {}",
                base.display()
            );
        }
        let _ = std::fs::remove_dir_all(&parent);
    }

    /// `IK`/`PK`: the give-up count is checked on the cheap filesystem root
    /// before any snapshot work; a given-up repository yields no key.
    #[test]
    fn edit_diff_give_up_is_checked_on_the_cheap_root() {
        let repo = git_test_repo("cheap-root");
        commit_file(&repo, "note.txt", "base\n", "base");
        let root = find_git_root(&repo, Path::new("")).expect("repo root");
        let session = format!("cheap-{}", Uuid::new_v4().simple());
        assert_eq!(
            edit_diff_root_for_location(&session, &repo, Path::new("")).as_deref(),
            Some(root.as_path())
        );
        record_snapshot_failure(&session, &root);
        assert_eq!(
            edit_diff_root_for_location(&session, &repo, Path::new("")).as_deref(),
            Some(root.as_path())
        );
        record_snapshot_failure(&session, &root);
        assert_eq!(edit_diff_root_for_location(&session, &repo, Path::new("")), None);
        assert_eq!(
            edit_diff_root_for_location("another-session", &repo, Path::new("")).as_deref(),
            Some(root.as_path())
        );
        let outside = unique_test_dir("cheap-root-outside");
        assert_eq!(edit_diff_root_for_location(&session, &outside, Path::new("")), None);
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// `S$e`: a `.git` file that cannot be read (over the size limit) fails
    /// resolution, returns unavailable, and counts toward give-up.
    #[test]
    fn edit_diff_resolution_failure_counts_toward_give_up() {
        let dir = unique_test_dir("resolve-failure");
        std::fs::write(dir.join(".git"), "x".repeat(70_000)).expect("oversized gitdir file");
        let root = find_git_root(&dir, Path::new("")).expect("root found by the filesystem walk");
        assert_eq!(root, std::fs::canonicalize(&dir).expect("canonical dir"));
        assert!(git_repository_at_root(&root, Path::new("")).is_none());
        let session = format!("resolve-{}", Uuid::new_v4().simple());
        assert!(resolve_edit_diff_repository(&session, &root, Path::new("")).is_none());
        assert!(!snapshot_given_up(&session, &root));
        assert!(resolve_edit_diff_repository(&session, &root, Path::new("")).is_none());
        assert!(snapshot_given_up(&session, &root));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run_test_git(repo: &Path, args: &[&str]) -> std::process::Output {
        let mut command = Command::new("git");
        command
            .args(args)
            .current_dir(repo)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command.output().expect("run git")
    }

    fn test_git_repository(repo: &Path) -> GitRepository {
        let root = find_git_root(repo, Path::new("")).expect("repository root");
        git_repository_at_root(&root, Path::new("")).expect("git repository")
    }

    fn git_test_repo(label: &str) -> PathBuf {
        let repo = unique_test_dir(label);
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "test"],
        ] {
            let output = run_test_git(&repo, &args);
            assert!(output.status.success(), "git {args:?} failed");
        }
        repo
    }

    fn commit_file(repo: &Path, name: &str, contents: &str, message: &str) {
        std::fs::write(repo.join(name), contents).expect("write file");
        for args in [
            vec!["add", name],
            vec![
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-qm",
                message,
            ],
        ] {
            let output = run_test_git(repo, &args);
            assert!(output.status.success(), "git {args:?} failed");
        }
    }

    /// `QGr`/`JGr`: a copied index is valid only when every NUL-separated
    /// entry is stage zero and carries a path the reference admits.
    #[test]
    fn staged_index_validation_rejects_conflict_stages_and_bad_paths() {
        assert!(staged_index_valid(""));
        assert!(staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0\tnote.txt\0"
        ));
        assert!(staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0\tone.txt\x00100755 bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb 0\ttwo.txt\0"
        ));
        assert!(!staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1\tnote.txt\0"
        ));
        assert!(!staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 2\tnote.txt\0"
        ));
        assert!(!staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 3\tnote.txt\0"
        ));
        assert!(!staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0 note.txt\0"
        ));
        assert!(!staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0\t../escape.txt\0"
        ));
        assert!(!staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0\t.git/config\0"
        ));
        assert!(!staged_index_valid("100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0\t\0"));
        assert!(!staged_index_valid(
            "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0 \tnote.txt\0"
        ));
    }

    /// The index copy opens the source without following links and creates the
    /// destination exclusively.
    #[test]
    fn the_index_copy_is_exclusive_and_does_not_follow_links() {
        let dir = unique_test_dir("index-copy");
        let source = dir.join("source-index");
        std::fs::write(&source, b"index bytes").expect("source index");
        let sink = dir.join("sink-index");
        assert!(copy_file_nofollow_exclusive(&source, &sink).is_some());
        assert_eq!(std::fs::read(&sink).expect("sink"), b"index bytes");
        assert!(
            copy_file_nofollow_exclusive(&source, &sink).is_none(),
            "an existing destination is refused"
        );
        let link_source = dir.join("link-source");
        std::os::unix::fs::symlink(&source, &link_source).expect("symlink source");
        let link_sink = dir.join("link-sink");
        assert!(copy_file_nofollow_exclusive(&link_source, &link_sink).is_none());
        assert!(!link_sink.exists());
        let directory_source = dir.join("directory-source");
        std::fs::create_dir_all(&directory_source).expect("directory source");
        let directory_sink = dir.join("directory-sink");
        assert!(copy_file_nofollow_exclusive(&directory_source, &directory_sink).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A conflicted (unmerged) index fails `ls-files --stage` validation, so
    /// the shadow unlinks the copy and rebuilds its index from the worktree
    /// instead of reporting the whole conflict unavailable.
    #[test]
    fn a_conflicted_index_is_rebuilt_from_the_worktree() {
        let repo = git_test_repo("conflict-repo");
        commit_file(&repo, "note.txt", "base\n", "base");
        let output = run_test_git(&repo, &["checkout", "-qb", "side"]);
        assert!(output.status.success(), "checkout side");
        commit_file(&repo, "note.txt", "side\n", "side");
        let output = run_test_git(&repo, &["checkout", "-q", "main"]);
        assert!(output.status.success(), "checkout main");
        commit_file(&repo, "note.txt", "main\n", "main");
        let merge = run_test_git(&repo, &["merge", "side"]);
        assert!(!merge.status.success(), "merge must conflict");
        let repository = test_git_repository(&repo);
        let root_parent = unique_test_dir("conflict-shadow-root");
        let root = root_parent.join(BASH_EDIT_DIFF_ROOT_NAME);
        let session = format!("conflict-{}", Uuid::new_v4().simple());
        let host = MockEditDiffHost::new(Path::new("/tmp"));
        let mut shadow = BashEditDiffShadow::create_in_root(&host, &repository, &session, &root)
            .expect("a conflicted index must not fail shadow setup");
        let before = shadow.sync_tree().expect("the shadow tree syncs");
        shadow.before_tree = Some(before);
        std::fs::write(repo.join("note.txt"), "resolved\n").expect("resolve file");
        let diff = shadow.finish().expect("an edit diff is emitted");
        assert!(
            diff.get("unavailable").is_none(),
            "the conflicted index must not make the round unavailable: {diff}"
        );
        let files = diff["files"].as_array().expect("files array");
        assert_eq!(files.len(), 1);
        assert!(files[0]["filePath"].as_str().is_some_and(|path| path.ends_with("note.txt")));
        assert!(!files[0]["hunks"].as_array().expect("hunks").is_empty());
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&root_parent);
    }

    /// `$ir` caps each file chunk by JavaScript string length (UTF-16 code
    /// units), not UTF-8 bytes: a multi-byte diff just under the cap is kept
    /// even though its UTF-8 length exceeds it, while one code unit past the
    /// cap is skipped.
    #[test]
    fn diff_size_cap_counts_utf16_code_units_not_utf8_bytes() {
        let prefix = "a/note.txt b/note.txt\n@@ -1 +1 @@\n+";
        let base = prefix.encode_utf16().count();
        let cjk = "漢";
        assert_eq!(cjk.len(), 3);
        assert_eq!(cjk.encode_utf16().count(), 1);
        let with_units = |units: usize| format!("diff --git {prefix}{}", cjk.repeat(units - base));
        let chunk_units = |text: &str| {
            text.strip_prefix("diff --git ").expect("the diff marker").encode_utf16().count()
        };

        let under = with_units(BASH_EDIT_DIFF_MAX_DIFF_BYTES - 1);
        assert_eq!(chunk_units(&under), BASH_EDIT_DIFF_MAX_DIFF_BYTES - 1);
        assert!(
            under.len() - "diff --git ".len() > BASH_EDIT_DIFF_MAX_DIFF_BYTES,
            "the UTF-8 byte length exceeds the cap"
        );
        let kept = parse_diff_hunks(&under);
        assert_eq!(kept.len(), 1, "the file is kept under the UTF-16 cap");
        assert_eq!(kept[0].0, "note.txt");
        assert!(!kept[0].1.is_empty(), "the hunk is kept");

        let over = with_units(BASH_EDIT_DIFF_MAX_DIFF_BYTES + 1);
        assert_eq!(chunk_units(&over), BASH_EDIT_DIFF_MAX_DIFF_BYTES + 1);
        assert!(parse_diff_hunks(&over).is_empty(), "the file is skipped past the UTF-16 cap");
    }

    fn canonical_test_dir(label: &str) -> PathBuf {
        std::fs::canonicalize(unique_test_dir(label)).expect("canonical test dir")
    }

    fn fake_objects_dir(parent: &Path) -> PathBuf {
        let objects = parent.join("objects");
        std::fs::create_dir_all(objects.join("info")).expect("objects info");
        std::fs::create_dir_all(objects.join("pack")).expect("objects pack");
        objects
    }

    /// `cDe`: reads through `O_NOFOLLOW`, fstat-checks the regular file and
    /// rejects a file over the byte limit.
    #[test]
    fn nofollow_reads_reject_symlinks_directories_and_oversized_files() {
        let dir = unique_test_dir("read-nofollow");
        let file = dir.join("file");
        std::fs::write(&file, b"data").expect("file");
        assert_eq!(read_file_nofollow_string(&file, 4).as_deref(), Some("data"));
        assert!(read_file_nofollow_string(&file, 3).is_none());
        let link = dir.join("link");
        std::os::unix::fs::symlink(&file, &link).expect("symlink");
        assert!(read_file_nofollow_string(&link, 4).is_none());
        let subdir = dir.join("subdir");
        std::fs::create_dir_all(&subdir).expect("subdir");
        assert!(read_file_nofollow_string(&subdir, 4).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `b$e`/`e2r`: the objects directory and every alternates entry must be a
    /// symlink-free directory chain within the depth bound of five, with no
    /// symlink entries in the objects or pack directories.
    #[test]
    fn objects_chain_validation_rejects_symlinks_cycles_and_deep_chains() {
        let base = canonical_test_dir("objects-chain");
        let objects = fake_objects_dir(&base);
        assert!(validate_objects_chain(&objects, Path::new("")));

        let other_base = canonical_test_dir("objects-chain-other");
        let other = fake_objects_dir(&other_base);
        let alternates = objects.join("info").join("alternates");
        std::fs::write(&alternates, format!("# comment\n\n{}\n", other.display()))
            .expect("alternates");
        assert!(validate_objects_chain(&objects, Path::new("")));

        std::fs::write(&alternates, format!("{}\n", objects.display())).expect("self alternates");
        assert!(!validate_objects_chain(&objects, Path::new("")));

        let alias = base.join("alias");
        std::os::unix::fs::symlink(&other, &alias).expect("alias symlink");
        std::fs::write(&alternates, format!("{}\n", alias.display())).expect("alias alternates");
        assert!(!validate_objects_chain(&objects, Path::new("")));

        std::fs::write(&alternates, format!("{}\n", other.display())).expect("valid alternates");
        let pack_link = objects.join("pack").join("linked");
        std::os::unix::fs::symlink(&other, &pack_link).expect("pack symlink");
        assert!(!validate_objects_chain(&objects, Path::new("")));
        std::fs::remove_file(&pack_link).expect("remove pack symlink");

        let real_alternates = base.join("real-alternates");
        std::fs::write(&real_alternates, format!("{}\n", other.display())).expect("real alt");
        std::fs::remove_file(&alternates).expect("remove alternates");
        std::os::unix::fs::symlink(&real_alternates, &alternates).expect("alternates symlink");
        assert!(!validate_objects_chain(&objects, Path::new("")));
        std::fs::remove_file(&alternates).expect("remove alternates symlink");
        std::fs::write(&alternates, format!("{}\n", other.display())).expect("valid alternates");

        // A two-entry cycle and a chain deeper than five both fail.
        let a = fake_objects_dir(&base.join("cycle-a"));
        let b = fake_objects_dir(&base.join("cycle-b"));
        std::fs::write(a.join("info").join("alternates"), format!("{}\n", b.display()))
            .expect("a alt");
        std::fs::write(b.join("info").join("alternates"), format!("{}\n", a.display()))
            .expect("b alt");
        assert!(!validate_objects_chain(&a, Path::new("")));

        let deep_root = canonical_test_dir("objects-chain-deep");
        let dirs: Vec<PathBuf> =
            (0..7).map(|index| fake_objects_dir(&deep_root.join(format!("o{index}")))).collect();
        for index in 0..6 {
            std::fs::write(
                dirs[index].join("info").join("alternates"),
                format!("{}\n", dirs[index + 1].display()),
            )
            .expect("deep alt");
        }
        assert!(!validate_objects_chain(&dirs[0], Path::new("")));
        assert!(validate_objects_chain(&dirs[1], Path::new("")));
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&other_base);
        let _ = std::fs::remove_dir_all(&deep_root);
    }

    /// `Uie`: the shadow directory's fixed files are byte-checked and its top
    /// level may only carry the allowlisted entries before every sync.
    #[test]
    fn shadow_contents_are_verified_before_each_sync() {
        let repo = git_test_repo("shadow-content-repo");
        commit_file(&repo, "note.txt", "base\n", "base");
        let repository = test_git_repository(&repo);
        let root_parent = unique_test_dir("shadow-content-root");
        let root = root_parent.join(BASH_EDIT_DIFF_ROOT_NAME);
        let session = format!("content-{}", Uuid::new_v4().simple());
        let host = MockEditDiffHost::new(Path::new("/tmp"));
        let mut shadow = BashEditDiffShadow::create_in_root(&host, &repository, &session, &root)
            .expect("shadow");
        assert!(shadow.sync_tree().is_some());
        assert!(shadow.shadow_contents_valid());
        // index.lock is allowed and removed by a sync.
        std::fs::write(shadow.shadow_dir.join("index.lock"), b"stale").expect("index lock");
        assert!(shadow.shadow_contents_valid());
        assert!(shadow.sync_tree().is_some());
        assert!(!shadow.shadow_dir.join("index.lock").exists());
        // A changed fixed file fails validation and the sync returns None.
        let head = shadow.shadow_dir.join("HEAD");
        std::fs::write(&head, b"ref: refs/heads/other\n").expect("tamper head");
        assert!(!shadow.shadow_contents_valid());
        assert!(shadow.sync_tree().is_none());
        std::fs::write(&head, b"ref: refs/heads/main\n").expect("restore head");
        assert!(shadow.shadow_contents_valid());
        // An unexpected top-level entry fails validation too.
        let extra = shadow.shadow_dir.join("extra");
        std::fs::write(&extra, b"x").expect("extra");
        assert!(!shadow.shadow_contents_valid());
        std::fs::remove_file(&extra).expect("remove extra");
        assert!(shadow.shadow_contents_valid());
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&root_parent);
    }

    /// `cDe` on `info/exclude`: a symlinked exclude file is not followed; the
    /// shadow gets an empty exclude instead.
    #[test]
    fn a_symlinked_exclude_file_is_not_followed() {
        let repo = git_test_repo("exclude-symlink-repo");
        commit_file(&repo, "note.txt", "base\n", "base");
        let target_dir = unique_test_dir("exclude-target");
        let target = target_dir.join("outside-exclude");
        std::fs::write(&target, b"ignored.txt\n").expect("outside exclude");
        let exclude = repo.join(".git").join("info").join("exclude");
        let _ = std::fs::remove_file(&exclude);
        std::os::unix::fs::symlink(&target, &exclude).expect("symlink exclude");
        let repository = test_git_repository(&repo);
        let root_parent = unique_test_dir("exclude-shadow-root");
        let root = root_parent.join(BASH_EDIT_DIFF_ROOT_NAME);
        let session = format!("exclude-{}", Uuid::new_v4().simple());
        let host = MockEditDiffHost::new(Path::new("/tmp"));
        let shadow = BashEditDiffShadow::create_in_root(&host, &repository, &session, &root)
            .expect("a symlinked exclude is skipped, not fatal");
        let exclude_entry = shadow
            .fixed_files
            .iter()
            .find(|(path, _)| path == "info/exclude")
            .expect("info/exclude fixed file");
        assert_eq!(exclude_entry.1, "");
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&target_dir);
        let _ = std::fs::remove_dir_all(&root_parent);
    }
}
