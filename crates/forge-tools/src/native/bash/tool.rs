//! The Bash tool body: shell lookup, execution, timeout, output shaping and
//! the background lifecycle, moved from the claude-headless port behind
//! [`BashHost`].
//!
//! Measured against the reference 2.1.280 binary through a stub API server:
//! stdout and stderr share one file descriptor, so the tool result's `stdout`
//! carries both and `stderr` is empty; a non-zero exit is an `Exit code <n>`
//! result; the default timeout is 120000 ms with a 600000 ms ceiling.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::native::js::js_trim;
use crate::native::web::byte_size;

use super::{
    BashBackgroundRequest, BashConvertedTask, BashConvertedTaskRow, BashForegroundSpawn, BashHost,
    BashOutcome, BashPromptShellFailure, BashSandboxed, CwdChange, split_shell_parts,
};

/// `h`: the floor the auto-background cap never drops below.
const AUTO_BACKGROUND_TIMEOUT_FLOOR_MS: f64 = 2000.0;
/// The kill backstop after SIGTERM (`r7t`).
pub const KILL_BACKSTOP: Duration = Duration::from_millis(1500);

/// A simple command found by the top-level split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPart {
    /// The command's text, trimmed.
    pub text: String,
}

/// Splits a shell command at top-level separators, ignoring quoted text and
/// digits that follow a redirection (`2>&1`). This is the subset of the
/// reference's bundled parser the Bash tool's own checks need: the first word
/// of each part for `noOutputExpected`, and the command word for the
/// exit-code interpretation.
pub fn split_commands(command: &str) -> Vec<CommandPart> {
    split_shell_parts(command).into_iter().map(|text| CommandPart { text }).collect()
}

/// The first word of a simple command, with a leading assignment or wrapper
/// left in place: the reference's `Hl(e)[0].trim().split(/\s+/)[0]`.
pub fn first_word(command: &str) -> Option<&str> {
    command.split_whitespace().next()
}

/// `cYr`: every part's first word is a mutating builtin, so a silent success
/// is expected.
fn no_output_expected(command: &str) -> bool {
    const MUTATING: &[&str] = &[
        "mv", "cp", "rm", "mkdir", "rmdir", "chmod", "chown", "chgrp", "touch", "ln", "cd",
        "export", "unset", "wait",
    ];
    let parts = split_commands(command);
    if parts.is_empty() {
        return false;
    }
    let mut any = false;
    for part in &parts {
        let Some(word) = first_word(&part.text) else {
            continue;
        };
        any = true;
        if !MUTATING.contains(&word) {
            return false;
        }
    }
    any
}

/// `kYr`: a command may be moved to the background at its timeout unless its
/// first simple command is a bare `sleep` (`gYr`), which the model is expected
/// to wait out.
fn auto_background_candidate(command: &str) -> bool {
    let parts = split_commands(command);
    let Some(first) = parts.first() else {
        return true;
    };
    match first_word(&first.text) {
        Some(word) => word != "sleep",
        None => true,
    }
}

/// `zl`: background tasks are disabled for the session.
fn background_tasks_disabled(host: &dyn BashHost) -> bool {
    host.env_flag("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS")
}

/// `kvn`: `Math.max(1, Math.round(ms/1000))` seconds, which is how 1500 ms
/// reports as a 2s timeout while the failure sentence truncates it to 1s.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the reference's `kvn` rounds the millisecond timeout into whole seconds"
)]
fn background_timeout_seconds(ms: f64) -> i64 {
    ((ms / 1000.0).round() as i64).max(1)
}

/// `timedOutAfterMs` as the reference serializes it: a whole number prints
/// without a fraction (`300`), a fractional or negative one keeps it (`1.5`,
/// `-5`).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "the reference's whole-number check tests the f64 against the i64 range and prints the integer"
)]
fn timeout_ms_json(ms: f64) -> Value {
    if ms.fract() == 0.0 && ms >= i64::MIN as f64 && ms <= i64::MAX as f64 {
        json!(ms as i64)
    } else {
        json!(ms)
    }
}

/// `szr`: the first word as typed. The reference neither strips a path nor
/// folds case, so `/bin/test` and `Test` are not the `test` the exit map
/// names (measured 2026-12-02: `/bin/test -t 1` reports `Exit code 1`).
fn command_word(command: &str) -> String {
    command.split_whitespace().next().unwrap_or_default().to_owned()
}

/// The reference's exit-code interpretation (`a$e`): a tool result is an error
/// for a non-zero exit unless the command gives that code a meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExitMeaning {
    is_error: bool,
    message: Option<String>,
}

fn interpret_exit(command: &str, code: i32) -> ExitMeaning {
    // `a$e` classifies by the LAST command segment's word (`Hl(e).at(-1)`),
    // and `git` by its subcommand: `git diff` and `git grep` carry the same
    // benign exit-1 meanings as the bare commands.
    let last =
        split_commands(command).last().map_or_else(|| command.to_owned(), |part| part.text.clone());
    let word = command_word(&last);
    if word == "git"
        && let Some(subcommand) = git_subcommand(&last)
    {
        match subcommand.as_str() {
            "grep" => return no_matches(code),
            "diff" => return files_differ(code),
            _ => {}
        }
    }
    match word.as_str() {
        "grep" | "rg" | "egrep" | "fgrep" | "findstr" => no_matches(code),
        // The reference's `yK`: only exit 1 carries a meaning; any other
        // non-zero exit leaves the generic message absent.
        "diff" | "fc" => files_differ(code),
        "find" => ExitMeaning {
            is_error: code != 0 && code != 1,
            message: (code == 1).then(|| "Some directories were inaccessible".to_owned()),
        },
        "test" | "[" => ExitMeaning {
            is_error: code != 0 && code != 1,
            message: (code == 1).then(|| "Condition is false".to_owned()),
        },
        "where" => ExitMeaning {
            is_error: code != 0 && code != 1,
            message: (code == 1).then(|| "No matching files found".to_owned()),
        },
        _ => ExitMeaning {
            is_error: code != 0,
            message: (code != 0).then(|| format!("Command failed with exit code {code}")),
        },
    }
}

/// `yK("No matches found")`.
fn no_matches(code: i32) -> ExitMeaning {
    ExitMeaning {
        is_error: code != 0 && code != 1,
        message: (code == 1).then(|| "No matches found".to_owned()),
    }
}

/// `yK("Files differ")`.
fn files_differ(code: i32) -> ExitMeaning {
    ExitMeaning {
        is_error: code != 0 && code != 1,
        message: (code == 1).then(|| "Files differ".to_owned()),
    }
}

/// `ozr`: the first non-flag word after `git`, with `-C`/`-c` skipping their
/// argument.
fn git_subcommand(command: &str) -> Option<String> {
    let words: Vec<&str> = command.split_whitespace().collect();
    if words.first() != Some(&"git") {
        return None;
    }
    let mut index = 1;
    while index < words.len() {
        let word = words[index];
        if word.starts_with('-') {
            if word == "-C" || word == "-c" {
                index += 1;
            }
            index += 1;
            continue;
        }
        return Some(word.to_owned());
    }
    None
}

/// `zt`: the reference's duration text.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the reference's `zt` computes the duration in f64 milliseconds like JavaScript and formats whole non-negative units"
)]
fn format_duration(ms: u64) -> String {
    let elapsed = ms as f64;
    if elapsed < 60_000.0 {
        if elapsed == 0.0 {
            return "0s".to_owned();
        }
        if elapsed < 1.0 {
            return format!("{:.1}s", elapsed / 1000.0);
        }
        return format!("{}s", (elapsed / 1000.0).floor() as u64);
    }
    let mut days = (elapsed / 86_400_000.0).floor() as u64;
    let mut hours = ((elapsed % 86_400_000.0) / 3_600_000.0).floor() as u64;
    let mut minutes = ((elapsed % 3_600_000.0) / 60_000.0).floor() as u64;
    let mut seconds = ((elapsed % 60_000.0) / 1000.0).round() as u64;
    if seconds == 60 {
        seconds = 0;
        minutes += 1;
    }
    if minutes == 60 {
        minutes = 0;
        hours += 1;
    }
    if hours == 24 {
        hours = 0;
        days += 1;
    }
    if days > 0 {
        return format!("{days}d {hours}h {minutes}m");
    }
    if hours > 0 {
        return format!("{hours}h {minutes}m {seconds}s");
    }
    if minutes > 0 {
        return format!("{minutes}m {seconds}s");
    }
    format!("{seconds}s")
}

/// `Dt`: the reference's byte text.
fn format_bytes(bytes: usize) -> String {
    // The reference's `Dt`, shared with the tools' byte sizes: one decimal,
    // a trailing .0 dropped, and an exact .x5 rounded up. Rust's `{:.1}` is
    // ties-to-even, which printed 288000 bytes as 281.2KB against the
    // reference's 281.3KB (measured 2026-12-02, row 238069b0).
    byte_size(bytes as u64)
}

/// The persisted block's preview (`Pye`), in UTF-16 units.
const PREVIEW_CHARS: usize = 2_000;

/// Whether an output exceeds the tool's read-back window (`Yne`, in bytes):
/// the reference reads the output file's first `window` bytes, so an output
/// longer than that is persisted and its preview rendered into the block.
fn over_inline_budget(raw: &[u8], window: usize) -> bool {
    raw.len() > window
}

/// The tool's `stdout` for an output over the byte budget: the reference
/// reads the output file's first `window` bytes and decodes them as UTF-8,
/// so a cut through a multibyte character leaves a replacement character
/// rather than backing off to a character boundary.
fn truncate_output(raw: &str, window: usize) -> String {
    match raw.as_bytes().get(..window) {
        Some(head) => String::from_utf8_lossy(head).into_owned(),
        None => raw.to_owned(),
    }
}

/// `SBe`: the preview cuts at the last newline in the first `limit` units when
/// that newline is past the halfway point. The slice is UTF-16 like the
/// reference's, so a cut through an astral character keeps its lone high
/// surrogate (`\ud83d` on the wire) instead of a replacement character. The
/// host's `encode_units` turns the slice into the JSON layer's text, so the
/// port's `js_json::encode_units` marker rides through.
fn preview(text: &str, limit: usize, host: &dyn BashHost) -> (String, bool) {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= limit {
        return (text.to_owned(), false);
    }
    let head = &units[..limit.min(units.len())];
    let cut =
        head.iter().rposition(|unit| *unit == u16::from(b'\n')).filter(|index| *index > limit / 2);
    let preview = match cut {
        Some(index) => &head[..index],
        None => head,
    };
    (host.encode_units(preview), true)
}

/// Saves the raw output bytes and returns its path and byte size.
fn persist_output(
    cwd: &Path,
    session_id: &str,
    task: &str,
    raw: &[u8],
    host: &dyn BashHost,
) -> Option<(String, usize)> {
    let dir = host.tool_results_dir(cwd, session_id)?;
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{task}.txt"));
    std::fs::write(&path, raw).ok()?;
    Some((path.to_string_lossy().into_owned(), raw.len()))
}

/// `YK`: a `gh` invocation at a command boundary, excluding the subcommands
/// that never hit the API.
fn is_gh_command(command: &str) -> bool {
    for (index, _) in command.match_indices("gh") {
        let before = command[..index].trim_end();
        let boundary = before.is_empty()
            || before.ends_with(';')
            || before.ends_with('|')
            || before.ends_with('&')
            || before.ends_with("then")
            || before.ends_with("do");
        if !boundary {
            continue;
        }
        let rest = command[index + 2..].trim_start();
        let subcommand = rest.split_whitespace().next().unwrap_or_default();
        if matches!(subcommand, "auth" | "help" | "version" | "alias" | "completion" | "config") {
            continue;
        }
        return true;
    }
    false
}

/// `LZr`: the GitHub rate-limit system reminder, throttled to once a minute
/// per session, so one session's hint does not silence another's.
fn gh_rate_limit_hint(session_id: &str, command: &str, output: &str) -> Option<String> {
    static BACKOFF: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    if !is_gh_command(command) {
        return None;
    }
    let lowered = output.to_ascii_lowercase();
    let limited = lowered.contains("api rate limit exceeded")
        || lowered.contains("api rate limit already exceeded")
        || lowered.contains("exceeded a secondary rate limit")
        || output.contains("RATE_LIMITED");
    if !limited {
        return None;
    }
    let backoff = BACKOFF.get_or_init(|| Mutex::new(HashMap::new()));
    let mut until = backoff.lock().ok()?;
    let now = Instant::now();
    until.retain(|_, deadline| now < *deadline);
    if until.contains_key(session_id) {
        return None;
    }
    until.insert(session_id.to_owned(), now + Duration::from_secs(60));
    Some("<system-reminder>GitHub API rate limit exceeded (5,000/hr shared across all tools and agents). Run `gh api rate_limit --jq .resources` and sleep until reset before further gh calls. If polling in a loop, use ScheduleWakeup instead of retrying.</system-reminder>".to_owned())
}

/// `TYr`: the commands whose effect on a read file the stale-read hint
/// reports.
pub fn is_write_command(command: &str) -> bool {
    static MARKERS: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let pattern = MARKERS.get_or_init(|| {
        regex::Regex::new(concat!(
            r"(?:--write|--fix|--in-place|--auto-correct|",
            r"\brun\s+format\b|\brun\s+fix\b|\b(yarn|pnpm)\s+format\b|",
            r"\blint:file\b|\blint:fix\b|\bblack\b|\bisort\b|",
            r"\bruff\s+format\b|\bcargo\s+(fmt|fix)\b|\brustfmt\b|",
            r"\bgo\s+fmt\b|\bterraform\s+fmt\b|\bdprint\s+fmt\b|",
            r"\bswiftformat\b|\bphpcbf\b)"
        ))
        .ok()
    });
    pattern.as_ref().is_some_and(|pattern| pattern.is_match(command))
}

/// `xVt`/`OPn`: a stdout that is a base64 image data URL becomes an image
/// content block. Returns the media type and the payload.
fn image_data(output: &str) -> Option<(String, String)> {
    let trimmed = output.trim();
    let rest = trimmed.strip_prefix("data:")?;
    let (media_type, data) = rest.split_once(";base64,")?;
    if !media_type.starts_with("image/") {
        return None;
    }
    if data.is_empty()
        || !data
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "+/=\n\r".contains(character))
    {
        return None;
    }
    Some((media_type.to_owned(), data.to_owned()))
}

/// `dce`: the `<persisted-output>` block.
fn persisted_block(
    path: &str,
    size: usize,
    stdout: &str,
    truncated: bool,
    host: &dyn BashHost,
) -> String {
    let (preview, has_more) = preview(stdout, PREVIEW_CHARS, host);
    let tail = if has_more { "\n...\n" } else { "\n" };
    if truncated {
        return format!(
            "<persisted-output>\nOutput exceeded the 64MB persist limit; only the first 64MB were saved to: {path}\n\nPreview (first {}):\n{preview}{tail}</persisted-output>",
            format_bytes(PREVIEW_CHARS),
        );
    }
    format!(
        "<persisted-output>\nOutput too large ({}). Full output saved to: {path}\n\nPreview (first {}):\n{preview}{tail}</persisted-output>",
        format_bytes(size),
        format_bytes(PREVIEW_CHARS),
    )
}

/// The timeout the call runs with: a falsy timeout takes the default, and the
/// value is clamped to the ceiling (and any remote constraint). The reference
/// computes `Math.min(ht || default, maxTimeoutMs)`, so 0 (and an absent
/// value) falls back to the default while a negative or fractional value is
/// truthy and stays as typed.
fn effective_timeout(
    input: &Value,
    is_main_agent: bool,
    can_auto_background: bool,
    host: &dyn BashHost,
) -> f64 {
    let requested = input["timeout"].as_f64().filter(|value| *value != 0.0);
    let requested =
        requested.unwrap_or_else(|| host.default_timeout_ms()).min(host.max_timeout_ms());
    auto_background_timeout(requested, is_main_agent, can_auto_background, host)
}

/// `u8t`: a main-agent call that may auto-background has its timeout capped at
/// `max(CLAUDE_CODE_AUTO_BACKGROUND_TIMEOUT_MS, 2000)`. A call that is not the
/// main agent's, or one that cannot auto-background, keeps the requested
/// timeout; so does an absent or invalid variable (measured 2026-11-27 against
/// 2.1.280).
fn auto_background_timeout(
    requested: f64,
    is_main_agent: bool,
    can_auto_background: bool,
    host: &dyn BashHost,
) -> f64 {
    if !is_main_agent || !can_auto_background {
        return requested;
    }
    let Some(cap) = env_number("CLAUDE_CODE_AUTO_BACKGROUND_TIMEOUT_MS", host) else {
        return requested;
    };
    requested.min(cap.max(AUTO_BACKGROUND_TIMEOUT_FLOOR_MS))
}

fn env_number(name: &str, host: &dyn BashHost) -> Option<f64> {
    let text = host.env_value(name)?;
    let value: f64 = js_trim(&text).parse().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

/// `Rl`: `Bun.which` over `PATH`; the first executable match.
fn which_on_path(name: &str, host: &dyn BashHost) -> Option<String> {
    let path = host.env_value_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name).to_string_lossy().into_owned())
        .find(|candidate| executable(candidate))
}

/// `SPn`: the shell the command runs in. The override is honoured for a
/// bash/zsh path; otherwise the login shell when it is one of those, then zsh
/// and bash on the standard paths. Computed per call from the host's
/// environment, so one session's answer never stands in for another's.
pub fn select_shell(host: &dyn BashHost) -> Result<PathBuf, String> {
    if let Some(override_path) = host.env_value("CLAUDE_CODE_SHELL")
        && !override_path.is_empty()
    {
        if (override_path.contains("bash") || override_path.contains("zsh"))
            && executable(&override_path)
        {
            return Ok(PathBuf::from(override_path));
        }
        tracing::debug!(
            target: "forge_tools::native::bash",
            event_name = "bash_shell_override_invalid",
            value = override_path.as_str(),
            "CLAUDE_CODE_SHELL is not a valid bash/zsh path, falling back to detection",
        );
    }
    let login = host.env_value("SHELL");
    let login_bash = login.as_deref().is_some_and(|value| value.contains("bash"));
    let login_ok =
        login.as_deref().is_some_and(|value| value.contains("bash") || value.contains("zsh"));
    let dirs = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"];
    let zsh = which_on_path("zsh", host);
    let bash = which_on_path("bash", host);
    let order: Vec<&str> = if login_bash { vec!["bash", "zsh"] } else { vec!["zsh", "bash"] };
    let mut candidates: Vec<String> = Vec::new();
    for name in order {
        for dir in dirs {
            candidates.push(format!("{dir}/{name}"));
        }
    }
    if login_bash {
        if let Some(path) = &bash {
            candidates.insert(0, path.clone());
        }
        if let Some(path) = &zsh {
            candidates.push(path.clone());
        }
    } else {
        if let Some(path) = &zsh {
            candidates.insert(0, path.clone());
        }
        if let Some(path) = &bash {
            candidates.push(path.clone());
        }
    }
    if login_ok
        && let Some(path) = &login
        && executable(path)
    {
        candidates.insert(0, path.clone());
    }
    for candidate in candidates {
        if executable(&candidate) {
            return Ok(PathBuf::from(candidate));
        }
    }
    let message = "No suitable shell found. Forge CLI requires a Posix shell environment. \
         Please ensure you have a valid shell installed and the SHELL environment variable set.";
    tracing::debug!(
        target: "forge_tools::native::bash",
        event_name = "bash_shell_not_found",
        message,
        "no suitable shell found",
    );
    Err(message.to_owned())
}

/// `ni`-style single-quote escaping for one shell word.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `Na`: a dot or dot-dot path segment, matching the reference's
/// `/(^|[\\/])\.{1,2}[. ]*([\\/]|$)/`.
fn has_dot_segment(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let at_segment_start = index == 0 || bytes[index - 1] == b'/' || bytes[index - 1] == b'\\';
        if at_segment_start && bytes[index] == b'.' {
            let mut end = index + 1;
            while end < bytes.len() && (bytes[end] == b'.' || bytes[end] == b' ') {
                end += 1;
            }
            if end == bytes.len() || bytes[end] == b'/' || bytes[end] == b'\\' {
                return true;
            }
        }
        index += 1;
    }
    false
}

/// `Q_`: the bare automount map root (`/net` or `/network/servers`).
fn is_automount_path(value: &str) -> bool {
    if !value.starts_with('/') {
        return false;
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in value.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            segments.pop();
            continue;
        }
        segments.push(segment);
        let matches = (segments.len() == 2 && segments[0].eq_ignore_ascii_case("net"))
            || (segments.len() == 3
                && segments[0].eq_ignore_ascii_case("network")
                && segments[1].eq_ignore_ascii_case("servers"));
        if matches {
            return true;
        }
    }
    false
}

/// `WI`: the path crosses a foreign automount host. A path under `/net` or
/// `/network/servers` whose host differs from the anchor's is foreign.
fn crosses_foreign_automount_host(value: &str, anchor: &Path) -> bool {
    let host = |path: &str| -> Option<String> {
        if !path.starts_with('/') {
            return None;
        }
        let mut segments: Vec<&str> = Vec::new();
        for segment in path.split('/') {
            if segment.is_empty() || segment == "." {
                continue;
            }
            if segment == ".." {
                segments.pop();
                continue;
            }
            segments.push(segment);
            if (segments.len() == 2 && segments[0].eq_ignore_ascii_case("net"))
                || (segments.len() == 3
                    && segments[0].eq_ignore_ascii_case("network")
                    && segments[1].eq_ignore_ascii_case("servers"))
            {
                return Some(segments[segments.len() - 1].to_ascii_lowercase());
            }
        }
        None
    };
    match host(value) {
        Some(candidate) => host(&anchor.to_string_lossy()) != Some(candidate),
        None => false,
    }
}

/// `Lf`: the read-back resolves through a network symlink or junction. The
/// canonical path crossing a network mount is the port's measured signal.
fn resolves_through_network_symlink(canonical: &Path, host: &dyn BashHost) -> bool {
    host.is_network_path(&canonical.to_string_lossy())
}

/// `Xnt`: the shell cwd read-back screen. It rejects dot-segments, device
/// paths, Windows network paths, the bare automount root, foreign automount
/// hosts, non-absolute paths and network symlink resolutions, then requires
/// the path to be a readable directory. Returns the canonical path when the
/// reference would move the session.
pub fn screen_cwd_read_back(raw: &str, anchor: &Path, host: &dyn BashHost) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    if has_dot_segment(raw) {
        return None;
    }
    if host.is_device_path(raw) {
        return None;
    }
    if cfg!(windows) && host.is_network_path(raw) {
        return None;
    }
    if is_automount_path(raw) {
        return None;
    }
    if crosses_foreign_automount_host(raw, anchor) {
        return None;
    }
    if !Path::new(raw).is_absolute() {
        return None;
    }
    let canonical = std::fs::canonicalize(raw).ok()?;
    if resolves_through_network_symlink(&canonical, host) {
        return None;
    }
    if !canonical.is_dir() {
        return None;
    }
    Some(canonical)
}

fn shell_kind(shell: &Path) -> &'static str {
    let name = shell.to_string_lossy();
    if name.contains("zsh") {
        "zsh"
    } else if name.contains("bash") {
        "bash"
    } else {
        "sh"
    }
}

/// One shell snapshot cache entry: a creation in progress, or its finished
/// answer (a failed creation caches `None`, so the login shell is used).
enum SnapshotSlot {
    Creating,
    Ready(Option<PathBuf>),
}

/// The shell snapshots this process created, keyed by shell and session: the
/// reference caches per process while a forge process hosts many sessions, so
/// each session keeps its own snapshot file.
struct SnapshotCache {
    slots: Mutex<HashMap<SnapshotKey, SnapshotSlot>>,
    ready: Condvar,
}

type SnapshotKey = (PathBuf, String);

impl SnapshotCache {
    fn new() -> Self {
        Self { slots: Mutex::new(HashMap::new()), ready: Condvar::new() }
    }
}

/// Releases a `Creating` slot when its creation unwinds, so a waiter sees a
/// failed creation instead of waiting forever.
struct SnapshotCreationGuard<'a> {
    cache: &'a SnapshotCache,
    key: &'a SnapshotKey,
    finished: bool,
}

impl Drop for SnapshotCreationGuard<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if let Ok(mut slots) = self.cache.slots.lock() {
            slots.insert(self.key.clone(), SnapshotSlot::Ready(None));
            self.cache.ready.notify_all();
        }
    }
}

static SNAPSHOTS: OnceLock<SnapshotCache> = OnceLock::new();

fn snapshots() -> &'static SnapshotCache {
    SNAPSHOTS.get_or_init(SnapshotCache::new)
}

/// The snapshot file the reference writes for this shell and session, created
/// once per (shell, session) key. Concurrent calls for one key wait for the
/// single creation; different keys create independently. A failure falls back
/// to the login shell.
fn snapshot_for(shell: &Path, session_id: &str, host: &dyn BashHost) -> Option<PathBuf> {
    let cache = snapshots();
    let key = (shell.to_path_buf(), session_id.to_owned());
    let mut slots = cache.slots.lock().ok()?;
    loop {
        match slots.get(&key) {
            Some(SnapshotSlot::Ready(snapshot)) => return snapshot.clone(),
            Some(SnapshotSlot::Creating) => {
                slots = cache.ready.wait(slots).ok()?;
            }
            None => break,
        }
    }
    slots.insert(key.clone(), SnapshotSlot::Creating);
    drop(slots);
    let mut guard = SnapshotCreationGuard { cache, key: &key, finished: false };
    let created = create_snapshot(shell, host);
    if let Ok(mut slots) = cache.slots.lock() {
        slots.insert(key.clone(), SnapshotSlot::Ready(created.clone()));
        cache.ready.notify_all();
    }
    guard.finished = true;
    created
}

/// `eo`: the reference's shell-word quoting for a value the snapshot script
/// embeds - an empty value becomes `''`, a value made only of `[A-Za-z0-9_./:=@+,-]`
/// is written bare, and anything else is single-quoted with an embedded quote
/// closed and reopened. Measured 2026-12-10 on 2.1.280: the snapshot's
/// `export PATH=` line is bare for an ordinary PATH and quoted only when a
/// carrier contains a space or other unsafe character.
fn eo_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    let safe = value.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(character, '_' | '.' | '/' | ':' | '=' | '@' | '+' | ',' | '-')
    });
    if safe {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn random_suffix(length: usize) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let bytes = Uuid::new_v4().into_bytes();
    bytes
        .iter()
        .take(length)
        .map(|byte| ALPHABET[*byte as usize % ALPHABET.len()] as char)
        .collect()
}

/// `eo`: a shell word with quoting added only when the shell would act on a
/// character in it. The shadow functions interpolate the fallback binary
/// through it, so a plain path stays bare and a path with a space is
/// single-quoted, as the reference's snapshot reads (measured 2026-12-10,
/// row bb2e1526).
fn shell_word(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    let plain = value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'.' | b'/' | b':' | b'=' | b'@' | b'+' | b',' | b'-')
    });
    if plain { value.to_owned() } else { format!("'{}'", value.replace('\'', "'\"'\"'")) }
}

/// `k_e`: one shadow function that re-execs the CLI binary as `argv0`, where
/// the reference's multicall binary dispatches to its embedded bfs, ugrep or
/// rg. `command <name>` forwards when neither `$CLAUDE_CODE_EXECPATH` nor the
/// local install answers; `excludes` forwards grep's own flag shapes to the
/// system binary first.
fn shadow_function(
    name: &str,
    argv0: &str,
    args: &str,
    excludes: Option<&str>,
    bin: &Path,
) -> String {
    let forward =
        if args.is_empty() { "${1+\"$@\"}".to_owned() } else { format!("{args} ${{1+\"$@\"}}") };
    let mut lines = vec![format!("function {name} {{")];
    if let Some(excludes) = excludes {
        lines.push("  local _cc_a".to_owned());
        lines.push("  for _cc_a in ${1+\"$@\"}; do".to_owned());
        lines.push(format!(
            "    case \"$_cc_a\" in {excludes}) command {name} ${{1+\"$@\"}}; return ;; esac"
        ));
        lines.push("  done".to_owned());
    }
    lines.push("  local _cc_bin=\"${CLAUDE_CODE_EXECPATH:-}\"".to_owned());
    lines.push(format!("  [[ -x $_cc_bin ]] || _cc_bin={}", shell_word(&bin.to_string_lossy())));
    lines.push(format!("  if [[ ! -x $_cc_bin ]]; then command {name} ${{1+\"$@\"}}; return; fi"));
    lines.push("  if [[ -n ${ZSH_VERSION:-} ]]; then".to_owned());
    lines.push(format!("    ARGV0={argv0} \"$_cc_bin\" {forward}"));
    lines.push(
        "  elif [[ \"$OSTYPE\" == \"msys\" ]] || [[ \"$OSTYPE\" == \"cygwin\" ]] || [[ \"$OSTYPE\" == \"win32\" ]]; then"
            .to_owned(),
    );
    lines.push(format!("    ARGV0={argv0} \"$_cc_bin\" {forward}"));
    lines.push("  else".to_owned());
    lines.push(format!("    (exec -a {argv0} \"$_cc_bin\" {forward})"));
    lines.push("  fi".to_owned());
    lines.push("}".to_owned());
    lines.join("\n")
}

/// `bAn`: the pkill shadow refuses a pattern that matches the CLI's own
/// process. The refusal message carries the reference's em dash, written as
/// an escape so the source stays ASCII.
fn pkill_shadow() -> String {
    [
        "unalias pkill 2>/dev/null || true",
        "function pkill {",
        "  if [ -n \"${CLAUDE_PID:-}\" ] && [ -r \"/proc/${CLAUDE_PID}/comm\" ]; then",
        "    local _cc_skip=\"\" _cc_a",
        "    local -a _cc_probe=()",
        "    for _cc_a in ${1+\"$@\"}; do",
        "      if [ -n \"$_cc_skip\" ]; then _cc_skip=\"\"; continue; fi",
        "      case \"$_cc_a\" in",
        "        --signal) _cc_skip=1 ;;",
        "        --signal=*|-e|--echo) ;;",
        "        -[0-9]*) ;;",
        "        -[PUGOF]?*) _cc_probe+=(\"$_cc_a\") ;;",
        "        -[ABCDEFGHIJKLMNOPQRSTUVWXYZ][ABCDEFGHIJKLMNOPQRSTUVWXYZ0-9]*) ;;",
        "        *) _cc_probe+=(\"$_cc_a\") ;;",
        "      esac",
        "    done",
        "    if command pgrep ${_cc_probe[@]+\"${_cc_probe[@]}\"} 2>/dev/null | command grep -qx \"${CLAUDE_PID}\"; then",
        "      printf 'pkill: refusing to run \u{2014} this pattern matches the Forge CLI process (PID %s). Narrow the pattern, or target your own children with `pkill -P $$ ...`.\\n' \"${CLAUDE_PID}\" >&2",
        "      return 1",
        "    fi",
        "  fi",
        "  command pkill ${1+\"$@\"}",
        "}",
    ]
    .join("\n")
}

/// The flag shapes grep's shadow forwards to the system binary untouched
/// (`kAn`'s exclusion list): flags a ugrep-style parser would misinterpret.
const GREP_SHADOW_EXCLUDES: &str = "-*-filter*|-*-pager*|-*-view*|-*-format-open*|-*-config*|---*|-@*|-*-save-config*|-[Zz]*|-[!-]*[Zz]*|--null|--null-data";

/// `EAn`'s shadow half: the rg availability check and its function, the
/// find/grep bfs/ugrep shadows (`kAn`, ant-native sessions only), and the
/// pkill function, in that order before the PATH export.
fn shadow_helpers_script(bin: &Path, find_grep: bool) -> String {
    let mut script = String::new();
    script.push_str("echo \"# Check for rg availability\" >> \"$SNAPSHOT_FILE\"\n");
    script.push_str(
        "echo \"if ! (unalias rg 2>/dev/null; command -v rg) >/dev/null 2>&1; then\" >> \"$SNAPSHOT_FILE\"\n",
    );
    script.push_str("cat >> \"$SNAPSHOT_FILE\" << 'RIPGREP_FUNC_END'\n");
    // The reference indents the function's first line under its `if` (the
    // body's own lines carry their own two spaces; the closing brace does not).
    script.push_str("  ");
    script.push_str(&shadow_function("rg", "rg", "", None, bin));
    script.push_str("\nRIPGREP_FUNC_END\n");
    script.push_str("echo \"fi\" >> \"$SNAPSHOT_FILE\"\n");
    if find_grep {
        script.push_str(
            "echo \"# Shadow find/grep with embedded bfs/ugrep\" >> \"$SNAPSHOT_FILE\"\n",
        );
        script.push_str("cat >> \"$SNAPSHOT_FILE\" << 'FIND_GREP_FUNC_END'\n");
        script.push_str("unalias find 2>/dev/null || true\n");
        script.push_str("unalias grep 2>/dev/null || true\n");
        script.push_str(&shadow_function(
            "find",
            "bfs",
            "-S dfs -regextype findutils-default",
            None,
            bin,
        ));
        script.push('\n');
        script.push_str(&shadow_function(
            "grep",
            "ugrep",
            "-G --ignore-files --hidden -I --exclude-dir=.git --exclude-dir=.svn --exclude-dir=.hg --exclude-dir=.bzr --exclude-dir=.jj --exclude-dir=.sl",
            Some(GREP_SHADOW_EXCLUDES),
            bin,
        ));
        script.push_str("\nFIND_GREP_FUNC_END\n");
    }
    script.push_str(
        "echo \"# Shadow pkill to refuse patterns matching the CLI process\" >> \"$SNAPSHOT_FILE\"\n",
    );
    script.push_str("cat >> \"$SNAPSHOT_FILE\" << 'PKILL_FUNC_END'\n");
    script.push_str(&pkill_shadow());
    script.push_str("\nPKILL_FUNC_END\n");
    script
}

/// `xAn`: the script the login shell runs once to capture its functions,
/// options, aliases, the shadow helpers and the harness PATH into the
/// snapshot file. `bin` is the fallback CLI binary the shadow functions
/// re-exec (`home/.local/bin/claude`), computed by the caller from a known
/// home directory so no relative path is ever embedded.
fn snapshot_creation_script(
    kind: &str,
    snapshot: &Path,
    config: Option<&Path>,
    bin: &Path,
    host: &dyn BashHost,
) -> String {
    // `kAn` returns null under the `local-agent` entrypoint; the search-tools
    // launch option that also gates it is not modelled (headless runs leave
    // it off).
    let find_grep = host.launch_entrypoint() != "local-agent";
    snapshot_creation_script_for(kind, snapshot, config, bin, find_grep, host)
}

/// The creation script with the fallback binary and the find/grep gate
/// supplied, so the emitted shadow blocks are testable without touching the
/// process environment.
fn snapshot_creation_script_for(
    kind: &str,
    snapshot: &Path,
    config: Option<&Path>,
    bin: &Path,
    find_grep: bool,
    host: &dyn BashHost,
) -> String {
    let mut script = format!("SNAPSHOT_FILE={}\n", eo_quote(&snapshot.to_string_lossy()));
    match config {
        Some(config) => {
            let _ =
                writeln!(script, "source {} < /dev/null", shell_quote(&config.to_string_lossy()));
        }
        None => script.push_str("# No user config file to source\n"),
    }
    script.push_str(
        "echo \"# Snapshot file\" >| \"$SNAPSHOT_FILE\"\n\
         echo \"# Unset all aliases to avoid conflicts with functions\" >> \"$SNAPSHOT_FILE\"\n\
         echo \"unalias -a 2>/dev/null || true\" >> \"$SNAPSHOT_FILE\"\n",
    );
    // The section block exists only when an rc file does (measured 2026-12-10
    // on 2.1.280): with none, the snapshot carries no Functions/Options/
    // Aliases sections at all - for a non-zsh shell only the one shopt line.
    if config.is_some() {
        if kind == "zsh" {
            script.push_str(
                "echo \"# Functions\" >> \"$SNAPSHOT_FILE\"\n\
                 typeset -f > /dev/null 2>&1\n\
                 typeset +f | grep -vE '^_[^_]' | while read func; do\n\
                   typeset -f \"$func\" >> \"$SNAPSHOT_FILE\"\n\
                 done\n\
                 echo \"# Shell Options\" >> \"$SNAPSHOT_FILE\"\n\
                 setopt | sed 's/^/setopt /' | head -n 1000 >> \"$SNAPSHOT_FILE\"\n\
                 echo \"# Aliases\" >> \"$SNAPSHOT_FILE\"\n\
                 alias | sed 's/^alias //g' | sed 's/^/alias -- /' | head -n 1000 >> \"$SNAPSHOT_FILE\"\n",
            );
        } else {
            script.push_str(
                "echo \"# Shopt\" >> \"$SNAPSHOT_FILE\"\n\
                 shopt -p | head -n 1000 >> \"$SNAPSHOT_FILE\"\n\
                 echo \"# Functions\" >> \"$SNAPSHOT_FILE\"\n\
                 declare -f > /dev/null 2>&1\n\
                 declare -F | cut -d' ' -f3 | grep -vE '^_[^_]' | while read func; do\n\
                   printf 'eval %q > /dev/null 2>&1\\n' \"$(declare -f \"$func\")\" >> \"$SNAPSHOT_FILE\"\n\
                 done\n\
                 echo \"# Shell Options\" >> \"$SNAPSHOT_FILE\"\n\
                 set -o | grep \"on\" | awk '{print \"set -o \" $1}' | head -n 1000 >> \"$SNAPSHOT_FILE\"\n\
                 echo \"shopt -s expand_aliases\" >> \"$SNAPSHOT_FILE\"\n\
                 echo \"# Aliases\" >> \"$SNAPSHOT_FILE\"\n\
                 alias | sed 's/^alias //g' | sed 's/^/alias -- /' | head -n 1000 >> \"$SNAPSHOT_FILE\"\n",
            );
        }
    } else if kind != "zsh" {
        script.push_str("echo \"shopt -s expand_aliases\" >> \"$SNAPSHOT_FILE\"\n");
    }
    script.push_str(&shadow_helpers_script(bin, find_grep));
    let path = host.env_value("PATH").unwrap_or_default();
    let delimiter = format!("PATH_END_{}", random_suffix(16));
    let _ = write!(
        script,
        "\ncat >> \"$SNAPSHOT_FILE\" << '{delimiter}'\nexport PATH={}\n{delimiter}\n",
        eo_quote(&path)
    );
    script
}

fn create_snapshot(shell: &Path, host: &dyn BashHost) -> Option<PathBuf> {
    let kind = shell_kind(shell);
    let home = host.home_dir()?;
    let config_name = match kind {
        "zsh" => ".zshrc",
        "bash" => ".bashrc",
        _ => ".profile",
    };
    let config = home.join(config_name);
    let config = config.is_file().then_some(config);
    // The reference writes its snapshots under `<config_dir>/shell-snapshots`.
    let dir = host.config_dir()?.join("shell-snapshots");
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let snapshot = dir.join(format!("snapshot-{kind}-{stamp}-{}.sh", random_suffix(6)));
    let bin = home.join(".local/bin/claude");
    let script = snapshot_creation_script(kind, &snapshot, config.as_deref(), &bin, host);
    let cwd = host.cwd();
    let completed = match run_foreground(
        ForegroundRun {
            shell,
            script: &script,
            sandboxed: None,
            cwd,
            timeout_ms: 10_000.0,
            login: true,
            auto_background: false,
            session_id: "",
            prompt_shell: false,
            shell_snapshot: true,
            task: None,
            effort: None,
        },
        host,
    ) {
        // A healthy creation script ends in `cat >>`, so it exits 0.
        Ok(ForegroundOutcome::Finished(capture)) => !capture.timed_out && capture.code == 0,
        // `auto_background` is off, so a run cannot hand one back today; the
        // arm stays explicit so changing that flag cannot silently treat a
        // moved creation as a success. A spawn error is a failed creation.
        Ok(ForegroundOutcome::Backgrounded(_)) | Err(_) => false,
    };
    if !completed || !snapshot.is_file() {
        // A partial file from a timed-out, interrupted or failed creation
        // must not be cached or registered as a snapshot.
        let _ = std::fs::remove_file(&snapshot);
        return None;
    }
    host.register_snapshot_cleanup(&snapshot);
    Some(snapshot)
}

/// The reference's pre-eval shell-option guard (`VAn`): an extglob setting or
/// bare glob qualifier left on by the shell would expand a parenthesised
/// argument as a glob. With a shell prefix the actual shell is unknown, so
/// the guard tries both spellings; otherwise the shell path picks one. Other
/// shells get none.
fn shell_option_guard(shell: &Path, host: &dyn BashHost) -> Option<&'static str> {
    if host.shell_prefix().is_some() {
        return Some(
            "{ shopt -u extglob || setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL; } >/dev/null 2>&1 || true",
        );
    }
    let shell = shell.to_string_lossy();
    if shell.contains("bash") {
        Some("shopt -u extglob 2>/dev/null || true")
    } else if shell.contains("zsh") {
        Some("setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL 2>/dev/null || true")
    } else {
        None
    }
}

/// `YAn`: the reference removes any `unsetenv` alias or function before the
/// command runs.
const UNSETENV_GUARD: &str = "{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; } >/dev/null 2>&1 || true";

/// What one call runs: the snapshot is sourced and the command evaluated, so
/// aliases and functions registered there expand; without a snapshot the
/// reference falls back to the login shell. A foreground call also reports
/// the shell's final directory, which the caller reads back after success.
pub fn shell_invocation(
    shell: &Path,
    command: &str,
    report_cwd: bool,
    session_id: &str,
    host: &dyn BashHost,
) -> ShellInvocation {
    let quoted = shell_quote(command);
    let cwd_file = host.temp_root().join(format!("cwd-{}.txt", random_suffix(12)));
    let report = report_cwd.then(|| shell_quote(&cwd_file.to_string_lossy()));
    let tail = report.map(|file| format!(" && pwd -P > {file}")).unwrap_or_default();
    // The session environment (`CLAUDE_ENV_FILE` plus the session-env hook
    // scripts) rides every Bash-family exec command, followed by `:` so a
    // failing line inside it cannot break the command chain (the reference's
    // `buildExecCommand`, measured 2026-12-09: the Bash tool, the skill block
    // and the Monitor child inherit a SessionStart hook's export).
    let session_env = host
        .session_environment(session_id)
        .map(|script| format!("{script}\n:\n"))
        .unwrap_or_default();
    // The reference's guards ride every eval before it, each ending so
    // newline joining cannot break the chain.
    let mut guards = String::new();
    if let Some(guard) = shell_option_guard(shell, host) {
        guards.push_str(guard);
        guards.push('\n');
    }
    guards.push_str(UNSETENV_GUARD);
    guards.push('\n');
    let (script, login) = match snapshot_for(shell, session_id, host) {
        Some(snapshot) => (
            format!(
                "source {} 2>/dev/null || true\n{session_env}{guards}eval {quoted}{tail}\n",
                shell_quote(&snapshot.to_string_lossy())
            ),
            false,
        ),
        None => (format!("{session_env}{guards}eval {quoted}{tail}\n"), true),
    };
    ShellInvocation { script: with_shell_prefix(script, host), login, cwd_file }
}

/// One shell invocation: the script, whether the shell runs as a login
/// shell, and the file the shell writes its final directory to.
pub struct ShellInvocation {
    /// The `-c` script the shell runs.
    pub script: String,
    /// The shell runs as a login shell (`-l`).
    pub login: bool,
    /// The file the shell writes its final directory to (`pwd -P > file`).
    /// The reference appends the same report to every command and reads it
    /// back to move the session.
    pub cwd_file: PathBuf,
}

/// `CLAUDE_CODE_SHELL_PREFIX` wraps the whole `-c` script: the prefix is the
/// command the shell runs and the script is its single argument, so the
/// prefix's own failure reports as `zsh:1: command not found: <prefix>`
/// (measured on the SHELL_PREFIX turn). A prefix with its own flags splits at
/// its last ` -`: the head and the script are quoted and the flag tail sits
/// between them.
fn with_shell_prefix(script: String, host: &dyn BashHost) -> String {
    apply_shell_prefix(host.shell_prefix().as_deref(), script, host)
}

fn apply_shell_prefix(prefix: Option<&str>, script: String, host: &dyn BashHost) -> String {
    let Some(prefix) = prefix else {
        return script;
    };
    let script = script.trim_end_matches('\n');
    // The prefix words take the reference's plain-word quoting (`eo`): a
    // prefix whose trimmed value starts with a dash stays unquoted, so zsh
    // rejects the command string as its own option (measured,
    // hp-shell-prefix-option-probe).
    match prefix.rfind(" -") {
        Some(index) if index > 0 => format!(
            "{} {} {}\n",
            host.shell_quote(&prefix[..index]),
            &prefix[index + 1..],
            shell_quote(script)
        ),
        _ => format!("{} {}\n", host.shell_quote(prefix), shell_quote(script)),
    }
}

fn executable(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) && is_executable(path)
}

fn is_executable(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

/// Drops blank lines at both ends (`Cvn`) and the trailing whitespace the
/// reference trims before rendering. One pass finds the byte span between the
/// first and last non-blank lines, so a large capture is sliced once rather
/// than split, joined and copied again.
pub fn shape_output(raw: &str) -> String {
    let mut line_start = 0usize;
    let mut first_start: Option<usize> = None;
    let mut last_end = 0usize;
    for line in raw.split('\n') {
        let line_end = line_start + line.len();
        if !line.trim().is_empty() {
            if first_start.is_none() {
                first_start = Some(line_start);
            }
            last_end = line_end;
        }
        line_start = line_end + 1;
    }
    match first_start {
        Some(start) => raw[start..last_end].trim_end().to_owned(),
        None => String::new(),
    }
}

/// A system event frame: `type: "system"`, the subtype, the fields, a fresh
/// `uuid` and the session id.
pub fn system_event(session_id: &str, subtype: &str, fields: &[(&str, Value)]) -> Value {
    let mut event = serde_json::Map::new();
    event.insert("type".to_owned(), json!("system"));
    event.insert("subtype".to_owned(), json!(subtype));
    for (key, value) in fields {
        event.insert((*key).to_owned(), value.clone());
    }
    event.insert("uuid".to_owned(), json!(Uuid::new_v4().to_string()));
    event.insert("session_id".to_owned(), json!(session_id));
    Value::Object(event)
}

/// The guard above the measured capture shapes, not a behavioural limit: the
/// reference persisted a 20 MB capture intact.
const CAPTURE_CAP: usize = 64 * 1024 * 1024;

/// A foreground command past three seconds registers as a local shell task
/// (`is_backgrounded: false`) and notifies when it ends: the `task_started`
/// frame lands 3 s into the run and its `task_notification` carries
/// `stopped` when the command was interrupted, `completed` at exit 0 and
/// `failed` otherwise (measured 2026-11-29 against 2.1.280).
const FOREGROUND_TASK_AFTER: Duration = Duration::from_millis(3000);

/// `V4t`: how long after launch a command whose timeout moved it to the
/// background is still reported as a plain background launch. The reference
/// races the child's exit against a 2000 ms timer from launch: a child that
/// exits inside the window returns its completed result (its output before
/// the plain background notice, no `timedOutAfterMs`); only one still running
/// at the window's end gets the "did not complete within its Ns timeout"
/// notice and `timedOutAfterMs` (measured 2026-12-16).
const AUTO_BACKGROUND_SETTLE_WINDOW: Duration = Duration::from_millis(2000);

/// What a foreground command reports its task frames under.
struct ForegroundTaskSpec<'a> {
    session_id: &'a str,
    tool_use_id: &'a str,
    description: &'a str,
}

struct Capture {
    code: i32,
    output: String,
    /// The child's stdout bytes as captured, because the persisted
    /// tool-results file carries them exactly and the lossy decode in
    /// `output` cannot stand in for them.
    raw: Vec<u8>,
    timed_out: bool,
    /// The pipe carried more than the capture cap: the persisted file holds
    /// only its first 64 MB.
    truncated: bool,
    elapsed: Duration,
}

/// Where the foreground pipe's bytes go: memory until the command exits, or
/// the task's output file once a timeout moves it to the background (the
/// reference's `spillToDisk`).
struct CaptureSink {
    buffer: Vec<u8>,
    file: Option<std::fs::File>,
    truncated: bool,
    /// Every byte the reader saw, so a capture that reached exactly the cap is
    /// distinguishable from one that dropped data.
    read_total: u64,
}

impl CaptureSink {
    fn new() -> Self {
        Self { buffer: Vec::new(), file: None, truncated: false, read_total: 0 }
    }

    fn append(&mut self, chunk: &[u8]) {
        self.read_total += chunk.len() as u64;
        if let Some(file) = &mut self.file {
            if file.write_all(chunk).is_err() {
                self.truncated = true;
            }
            return;
        }
        let room = CAPTURE_CAP.saturating_sub(self.buffer.len());
        let take = room.min(chunk.len());
        if take < chunk.len() {
            self.truncated = true;
        }
        self.buffer.extend_from_slice(&chunk[..take]);
    }

    fn truncated(&self) -> bool {
        self.truncated || self.read_total >= CAPTURE_CAP as u64
    }
}

/// A foreground command whose timeout moves it to the background: the child
/// is still running and its pipe keeps filling `sink`.
struct Backgrounded {
    child: std::process::Child,
    sink: Arc<Mutex<CaptureSink>>,
    reader_done: Arc<AtomicBool>,
    /// When the command was launched, so the caller can measure the
    /// reference's `V4t` settle window from the same point the timeout timer
    /// started.
    started: Instant,
}

enum ForegroundOutcome {
    Finished(Capture),
    Backgrounded(Backgrounded),
}

/// The `task_notification` that closes the `task_started` frame a foreground
/// command registered under `id`.
fn emit_foreground_task_notification(
    host: &dyn BashHost,
    spec: &ForegroundTaskSpec<'_>,
    id: &str,
    status: &str,
) {
    host.emit_foreground_task_frame(
        spec.session_id,
        system_event(
            spec.session_id,
            "task_notification",
            &[
                ("task_id", json!(id)),
                ("tool_use_id", json!(spec.tool_use_id)),
                ("status", json!(status)),
                ("output_file", json!("")),
                ("summary", json!(spec.description)),
            ],
        ),
    );
}

/// Closes the `task_started` frame a foreground command registered at the
/// 3 s threshold when its run ends without producing a status.
fn close_registered_foreground_task(
    host: &dyn BashHost,
    task: Option<&ForegroundTaskSpec<'_>>,
    registered_task: Option<&str>,
    status: &str,
) {
    if let (Some(spec), Some(id)) = (task, registered_task) {
        emit_foreground_task_notification(host, spec, id, status);
    }
}

/// Best-effort release of a call that ended without a result: the proxy
/// registration goes when one succeeded, and the shell's cwd report file is
/// removed.
fn release_call(host: &dyn BashHost, tool_use_id: &str, registered: bool, cwd_file: &Path) {
    if registered {
        host.unregister_proxy(tool_use_id);
    }
    remove_cwd_file(cwd_file);
}

fn remove_cwd_file(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// SIGTERM the command's process group, SIGKILL it after the backstop, and
/// reap it. Shared by the timeout path and an interrupt of a running turn.
fn kill_group(child: &mut std::process::Child, pid: i32) -> Result<ExitStatus, String> {
    if let Some(group) = rustix::process::Pid::from_raw(pid) {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::TERM);
    }
    let backstop = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => {
                // A try_wait failure must not leave the group running:
                // escalate to SIGKILL and reap, and report the error only
                // when the cleanup itself cannot proceed.
                if let Some(group) = rustix::process::Pid::from_raw(pid) {
                    let _ =
                        rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
                }
                return child.wait().map_err(|_| error.to_string());
            }
        }
        if backstop.elapsed() >= KILL_BACKSTOP {
            if let Some(group) = rustix::process::Pid::from_raw(pid) {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
            return child.wait().map_err(|error| error.to_string());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Kills the foreground command's process group; when the kill itself fails
/// after the task frame was emitted, closes that frame with `task_status`
/// before the error propagates.
fn kill_foreground_group(
    child: &mut std::process::Child,
    pid: i32,
    host: &dyn BashHost,
    task: Option<&ForegroundTaskSpec<'_>>,
    registered_task: Option<&str>,
    task_status: &str,
) -> Result<ExitStatus, String> {
    match kill_group(child, pid) {
        Ok(status) => Ok(status),
        Err(error) => {
            close_registered_foreground_task(host, task, registered_task, task_status);
            Err(error)
        }
    }
}

/// One foreground command to run.
#[derive(Clone, Copy)]
struct ForegroundRun<'a> {
    shell: &'a Path,
    script: &'a str,
    sandboxed: Option<&'a str>,
    cwd: &'a Path,
    timeout_ms: f64,
    login: bool,
    auto_background: bool,
    /// The session id the child carries as `CLAUDE_CODE_SESSION_ID`.
    session_id: &'a str,
    /// Whether this child is a skill prompt block rather than a tool call.
    prompt_shell: bool,
    /// Whether this spawn creates the shell snapshot: its environment is the
    /// reference's snapshot-creation map (`{SHELL, GIT_EDITOR, CLAUDECODE}`
    /// plus the Zs-filtered process environment (`child_env::apply_shell_snapshot`
    /// builds it), or only the three markers under `CLAUDE_CODE_DONT_INHERIT_ENV`).
    shell_snapshot: bool,
    /// The session identity its task frames report under, when it is a
    /// tool call rather than a prompt block.
    task: Option<&'a ForegroundTaskSpec<'a>>,
    /// The dispatching turn's effective effort, as `CLAUDE_EFFORT`. The
    /// reference carries it as a spawn argument from the calling turn
    /// (`vxe`'s `effortLevel`); a concurrent subagent's own turn must not
    /// reach a sibling's child.
    effort: Option<&'a str>,
}

/// The foreground pipe, both ends close-on-exec. A parallel call's child
/// spawned while these fds are still open in the parent would inherit the
/// write end and hold it across exec, so the reader sees no EOF until that
/// sibling exits and this call's result lands after the sibling's - in
/// submission order though its own command finished first (measured
/// 2026-12-03, row c2d587a3: a slow `sleep` call's child inherited the fast
/// call's write end and delayed its result past the slow one's). The spawned
/// child reaches its own end through the dup onto stdio, which does not carry
/// the flag.
///
/// The non-Apple branch below creates the pipe atomically with `CLOEXEC`
/// (`pipe2`/`pipe_with`), so no concurrent spawn can inherit the descriptors
/// between creating the pipe and applying `FD_CLOEXEC`. Darwin has neither
/// `pipe2` nor `SOCK_CLOEXEC`, so its fallback applies the flag immediately
/// after `pipe()`: a concurrent spawn in that window can still inherit the
/// descriptors (the D3 residual). Closing that residual on Darwin needs the
/// host's spawn path to spawn with `CLOEXEC`-by-default (for example
/// `POSIX_SPAWN_CLOEXEC_DEFAULT`), which no `pipe` flag can replace.
#[cfg(not(any(
    target_vendor = "apple",
    target_os = "aix",
    target_os = "espidf",
    target_os = "haiku",
    target_os = "horizon",
    target_os = "nto",
    target_os = "wasi"
)))]
fn foreground_pipe() -> Result<(OwnedFd, OwnedFd), String> {
    // The flag is set atomically with creation (`pipe2` or the platform's
    // equivalent), so no concurrent spawn can inherit the descriptors
    // between creating the pipe and applying `FD_CLOEXEC`.
    rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
        .map_err(|error| std::io::Error::from(error).to_string())
}

/// The foreground pipe, both ends close-on-exec. This platform has no
/// `pipe2`/`SOCK_CLOEXEC` (Darwin among them), so the flag is applied right
/// after `pipe()` returns: a concurrent spawn in that window can still
/// inherit the descriptors (the D3 residual the shared doc above describes).
/// Closing that window here needs a spawn-side `CLOEXEC`-by-default change
/// (for example `POSIX_SPAWN_CLOEXEC_DEFAULT` on Darwin) in the host's spawn
/// path; the descriptors still must carry the flag across exec for the
/// reason stated above.
#[cfg(any(
    target_vendor = "apple",
    target_os = "aix",
    target_os = "espidf",
    target_os = "haiku",
    target_os = "horizon",
    target_os = "nto",
    target_os = "wasi"
))]
fn foreground_pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let (read, write) =
        rustix::pipe::pipe().map_err(|error| std::io::Error::from(error).to_string())?;
    for fd in [&read, &write] {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)
            .map_err(|error| std::io::Error::from(error).to_string())?;
    }
    Ok((read, write))
}

/// The reference's exit code for a shell child that ended on its own
/// (`sde.#b`): a real exit code passes through, and a signal death reports
/// 144 for SIGTERM and 1 for every other signal - not 128 + the signal.
pub fn shell_exit_code(status: &ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().unwrap_or(if status.signal() == Some(libc::SIGTERM) { 144 } else { 1 })
}

/// The code the reference resolves its own kill with (`X0`): an interrupt or
/// a TaskStop reports 137 whatever the child's own status says.
pub const KILLED_EXIT_CODE: i32 = 137;
/// The code the reference resolves a timeout kill with (`jBe`).
const TIMEOUT_EXIT_CODE: i32 = 143;

/// Runs the command in the shell, both output streams on one pipe, with the
/// reference's SIGTERM-then-SIGKILL timeout. When `auto_background` is set a
/// timeout leaves the child running and hands it back instead of killing it.
fn run_foreground(
    run: ForegroundRun<'_>,
    host: &dyn BashHost,
) -> Result<ForegroundOutcome, String> {
    let ForegroundRun {
        shell,
        script,
        sandboxed,
        cwd,
        timeout_ms,
        login,
        auto_background,
        session_id,
        prompt_shell,
        shell_snapshot,
        task,
        effort,
    } = run;
    let (read_fd, write_fd) = foreground_pipe()?;
    let write_clone = write_fd.try_clone().map_err(|error| error.to_string())?;
    // The published values and the reference's tool markers reach a command
    // through its own environment; the process environment is never rewritten
    // under the runtime. A shell-snapshot spawn builds its own map
    // (`{...Zs(), SHELL, GIT_EDITOR, CLAUDECODE}`), not the tool markers.
    let mut child = host.spawn_foreground(
        BashForegroundSpawn {
            shell,
            script,
            sandboxed,
            cwd,
            login,
            session_id,
            prompt_shell,
            shell_snapshot,
            has_task: task.is_some(),
            effort,
        },
        write_fd,
        write_clone,
    )?;
    let pid = child.id().cast_signed();
    // The reader keeps draining the pipe so a descendant holding it cannot
    // block, but its buffer stops growing at the capture cap and the caller
    // snapshots it when the command exits rather than waiting for the pipe.
    let sink = Arc::new(Mutex::new(CaptureSink::new()));
    let reader_done = Arc::new(AtomicBool::new(false));
    {
        let sink = Arc::clone(&sink);
        let reader_done = Arc::clone(&reader_done);
        std::thread::spawn(move || {
            let mut file = std::fs::File::from(read_fd);
            let mut chunk = [0u8; 8192];
            loop {
                match file.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if let Ok(mut sink) = sink.lock() {
                            sink.append(&chunk[..read]);
                        }
                    }
                }
            }
            reader_done.store(true, Ordering::SeqCst);
        });
    }
    let started = Instant::now();
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the reference's deadline is the millisecond timeout clamped at zero and truncated to whole milliseconds"
    )]
    let deadline = Duration::from_millis(timeout_ms.max(0.0) as u64);
    let mut timed_out = false;
    let mut interrupted = false;
    // The task id the command registered under at the threshold; its
    // notification reuses it.
    let mut registered_task: Option<String> = None;
    let status = 'wait: loop {
        // The reference's shell task clears its timeout timer and abort
        // listener when the background_tasks control backgrounds it
        // (`sde.background()`), so the armed deadline must not fire from
        // then on: the child keeps running to its own exit and the worker
        // returns its real capture.
        let backgrounded = host.foreground_backgrounded();
        // The reference's event loop runs timers before I/O, so a deadline
        // that has fired beats a child exit observed in the same wake.
        if !backgrounded && started.elapsed() >= deadline {
            // The reference moves an eligible command to the background at
            // its timeout instead of killing it; the child keeps running and
            // its pipe keeps filling the sink.
            if auto_background {
                return Ok(ForegroundOutcome::Backgrounded(Backgrounded {
                    child,
                    sink,
                    reader_done,
                    started,
                }));
            }
            timed_out = true;
            break 'wait kill_foreground_group(
                &mut child,
                pid,
                host,
                task,
                registered_task.as_deref(),
                "failed",
            )?;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                let _ = kill_group(&mut child, pid);
                close_registered_foreground_task(host, task, registered_task.as_deref(), "failed");
                return Err(error.to_string());
            }
        }
        // A command past the threshold registers as a local shell task while
        // it still runs, so the frame is already on the wire when a later
        // interrupt cuts the command short (measured 2026-11-29: the
        // reference emits it 3 s in, not at the close).
        if let Some(spec) = task
            && registered_task.is_none()
            && started.elapsed() >= FOREGROUND_TASK_AFTER
        {
            let id = host.new_task_id();
            host.emit_foreground_task_frame(
                spec.session_id,
                system_event(
                    spec.session_id,
                    "task_started",
                    &[
                        ("task_id", json!(id)),
                        ("tool_use_id", json!(spec.tool_use_id)),
                        ("description", json!(spec.description)),
                        ("is_backgrounded", json!(false)),
                        ("task_type", json!("local_bash")),
                    ],
                ),
            );
            registered_task = Some(id);
        }
        // A control interrupt raised while the command runs kills it now
        // rather than letting it finish; the turn closes as `aborted_tools`.
        if host.interrupted() {
            interrupted = true;
            break 'wait kill_foreground_group(
                &mut child,
                pid,
                host,
                task,
                registered_task.as_deref(),
                "stopped",
            )?;
        }
        // Wake at the deadline itself when it is closer than the poll
        // interval, so a sub-10 ms timeout does not overshoot into the
        // child's own exit. A backgrounded call has no deadline left, so it
        // keeps the full interval instead of a zero wait.
        let wait = if backgrounded {
            Duration::from_millis(10)
        } else {
            deadline.saturating_sub(started.elapsed()).min(Duration::from_millis(10))
        };
        std::thread::sleep(wait);
    };
    // The command has exited: give the reader a short grace to see EOF (a
    // descendant may still hold the pipe), then snapshot what was captured.
    for _ in 0..20 {
        if reader_done.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let (bytes, truncated) =
        sink.lock().map(|sink| (sink.buffer.clone(), sink.truncated())).unwrap_or_default();
    let output = String::from_utf8_lossy(&bytes).into_owned();
    let code = if interrupted {
        KILLED_EXIT_CODE
    } else if timed_out {
        TIMEOUT_EXIT_CODE
    } else {
        shell_exit_code(&status)
    };
    // A registered task notifies at its end; the interrupt reports `stopped`
    // rather than the kill's exit code (measured 2026-11-29).
    if let (Some(spec), Some(id)) = (task, registered_task.as_deref()) {
        let task_status = if interrupted {
            "stopped"
        } else if code == 0 {
            "completed"
        } else {
            "failed"
        };
        emit_foreground_task_notification(host, spec, id, task_status);
    }
    Ok(ForegroundOutcome::Finished(Capture {
        code,
        output,
        raw: bytes,
        timed_out,
        // A dropped write is truncated even if the reader has not yet sampled
        // it; reaching exactly the cap takes the reference's exceeded sentence.
        truncated,
        elapsed: started.elapsed(),
    }))
}

/// Runs one runner-less bundled-skill block the way the reference serves it:
/// through the Bash tool's own foreground spawn - its selected shell, its
/// shell snapshot and its child environment - without the permission gate the
/// Skill launch already passed (measured 2026-12-09: the block child is
/// `/bin/zsh -c` sourcing the session snapshot and evaluating the block,
/// carrying the Bash tool's child environment and the cwd marker the Bash
/// tool writes). Returns the block's combined output with trailing whitespace
/// trimmed, or the failure `tAr` throws for the block.
pub fn run_skill_block(
    command: &str,
    cwd: &Path,
    session_id: &str,
    effort: Option<&str>,
    host: &dyn BashHost,
) -> Result<String, BashPromptShellFailure> {
    let shell =
        select_shell(host).map_err(|message| BashPromptShellFailure::Unstarted { message })?;
    let invocation = shell_invocation(&shell, command, true, session_id, host);
    let timeout_ms = host.default_timeout_ms();
    let capture = match run_foreground(
        ForegroundRun {
            shell: &shell,
            script: &invocation.script,
            sandboxed: None,
            cwd,
            timeout_ms,
            login: invocation.login,
            auto_background: false,
            session_id,
            prompt_shell: true,
            shell_snapshot: false,
            task: None,
            effort,
        },
        host,
    ) {
        Ok(ForegroundOutcome::Finished(capture)) => capture,
        // `auto_background` is off, so a foreground run cannot hand one back.
        Ok(ForegroundOutcome::Backgrounded(_)) => {
            remove_cwd_file(&invocation.cwd_file);
            return Err(BashPromptShellFailure::Unstarted {
                message: "the block shell was moved to the background".to_owned(),
            });
        }
        Err(message) => {
            remove_cwd_file(&invocation.cwd_file);
            return Err(BashPromptShellFailure::Unstarted { message });
        }
    };
    remove_cwd_file(&invocation.cwd_file);
    if capture.timed_out {
        // The reference's shell task writes the timeout sentence into the
        // captured stderr, and the block's own output follows it.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the reference's timeout sentence formats the millisecond timeout truncated to whole milliseconds"
        )]
        let timeout = format!("Command timed out after {}", format_duration(timeout_ms as u64));
        let captured = shape_output(&capture.output);
        let stderr = if captured.is_empty() { timeout } else { format!("{timeout}\n{captured}") };
        return Err(BashPromptShellFailure::Shell { stdout: String::new(), stderr });
    }
    if capture.code != 0 {
        // The prompt shell's failure path hands the merged capture over as
        // stderr with stdout empty (measured 2026-11-26).
        return Err(BashPromptShellFailure::Shell {
            stdout: String::new(),
            stderr: capture.output,
        });
    }
    Ok(capture.output.trim_end().to_owned())
}

/// A compiled constant regex pattern. A literal that fails to compile leaves
/// the pattern unset, so matching degrades to no match (fail-open); the
/// module's construction test compiles every module-level pattern literal.
struct Pattern(Option<regex::Regex>);

impl Pattern {
    fn new(pattern: &str) -> Self {
        let compiled = regex::Regex::new(pattern);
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

    fn find_iter<'a>(&'a self, text: &'a str) -> impl Iterator<Item = regex::Match<'a>> + 'a {
        self.0.as_ref().into_iter().flat_map(move |pattern| pattern.find_iter(text))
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

/// The repository mutation a foreground command made: its frames and the
/// `gitOperation` the tool result carries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GitOperation {
    /// `vcs_state_changed` frames: the kind and the branch the frame carries.
    pub frames: Vec<(&'static str, Option<String>)>,
    /// The `code_change_published` frame a `gh pr create` produced.
    pub published: Option<Value>,
    /// The `gitOperation` object the tool result carries.
    pub value: serde_json::Map<String, Value>,
}

/// `fx`: an erase-line sequence is removed, and a column move and a carriage
/// return become a line break, so the git output parsers see plain lines.
static GIT_ERASE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\x1b\[[0-9;]*K"));
static GIT_COLUMN: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\x1b\[[0-9]*G"));

fn normalise_git_output(output: &str) -> String {
    let erased = GIT_ERASE.replace_all(output, "");
    let columns = GIT_COLUMN.replace_all(&erased, "\n");
    columns.replace('\r', "\n")
}

/// The commit line's `[branch sha]` pair. `detached HEAD` leaves the branch
/// unset, which is what keeps the field off the frame.
static GIT_COMMIT_LINE: LazyLock<Pattern> = LazyLock::new(|| {
    // `MK`: the branch is a word path or the literal `detached HEAD`, an
    // optional ` (root-commit)` follows it, and the sha is lower-case hex of
    // at least four characters. The match is anchored at a line start.
    Pattern::new(
        r"(?m)^\[(?:([A-Za-z0-9_./-]+)|detached HEAD)(?: \(root-commit\))? ([0-9a-f]{4,})\]",
    )
});

fn commit_line(output: &str) -> Option<(Option<String>, String)> {
    let normalised = normalise_git_output(output);
    let captures = GIT_COMMIT_LINE.captures(&normalised)?;
    let branch = captures.get(1).map(|branch| branch.as_str().to_owned());
    let sha = captures.get(2)?.as_str().to_owned();
    Some((branch, sha))
}

/// `mx`: one push progress line, `abc1234..def5678  src -> branch`, whose
/// destination is the pushed branch.
static GIT_PUSH_PROGRESS: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(
        r"(?m)^\s*[+\-*!= ]?\s*(?:\[new branch\]|[0-9a-f]+\.\.+[0-9a-f]+)\s+\S+\s*->\s*(\S+)",
    )
});

fn push_progress_branch(output: &str) -> Option<String> {
    GIT_PUSH_PROGRESS
        .captures(output)
        .and_then(|captures| captures.get(1).map(|branch| branch.as_str().to_owned()))
}

/// `DK`: the destination branches a push's `To <remote>` block reports.
fn pushed_branches(output: &str) -> Vec<String> {
    let normalised = normalise_git_output(output);
    let lines: Vec<&str> = normalised.split('\n').filter(|line| !line.is_empty()).collect();
    let mut branches: Vec<String> = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if !lines[index].starts_with("To ") {
            index += 1;
            continue;
        }
        let mut next = index + 1;
        while next < lines.len() && lines[next].starts_with(char::is_whitespace) {
            if let Some(branch) = push_progress_branch(lines[next])
                && !branches.contains(&branch)
            {
                branches.push(branch);
            }
            next += 1;
        }
        index = next;
    }
    branches
}

/// `Xg`: a reported push destination that names a real branch rather than
/// `HEAD`, a flag or a bare number.
fn push_target_names_branch(branch: &str) -> bool {
    let digits = branch.strip_prefix('#').unwrap_or(branch);
    let numeric = !digits.is_empty() && digits.chars().all(|character| character.is_ascii_digit());
    branch != "HEAD" && !branch.starts_with('-') && !numeric
}

/// `dx`: a branch name the reference puts on a `code_change_published` frame.
/// Anything outside the name grammar is dropped, not sent as null.
#[allow(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "the reference's git branch grammar matches the literal `.lock` suffix case-sensitively"
)]
fn branch_is_publishable(branch: &str) -> bool {
    if branch.is_empty()
        || branch.len() > 255
        || branch == "HEAD"
        || branch.starts_with('-')
        || branch.contains("@{")
        || branch.contains("..")
        || branch.ends_with('.')
    {
        return false;
    }
    let allowed = branch.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(character, '.' | '_' | '/' | '+' | '@' | '#' | '-')
    });
    allowed
        && branch.split('/').all(|segment| {
            !segment.is_empty() && !segment.starts_with('.') && !segment.ends_with(".lock")
        })
}

/// `hi`: the reference's git command regex. `\bgit` may carry the global
/// option run (`-c <value>`, `-C <value>`, `--key=value`) before the
/// subcommand; anything else, `git --no-pager push` included, is not a match.
fn git_regex(cell: &'static OnceLock<Pattern>, subcommand: &'static str) -> &'static Pattern {
    cell.get_or_init(|| {
        Pattern::new(&format!(r"\bgit(?:\s+-[cC]\s+\S+|\s+--[^\s=]+=\S+)*\s+{subcommand}\b"))
    })
}

fn git_commit_regex() -> &'static Pattern {
    static CELL: OnceLock<Pattern> = OnceLock::new();
    git_regex(&CELL, "commit")
}

fn git_cherry_pick_regex() -> &'static Pattern {
    static CELL: OnceLock<Pattern> = OnceLock::new();
    git_regex(&CELL, "cherry-pick")
}

fn git_push_regex() -> &'static Pattern {
    static CELL: OnceLock<Pattern> = OnceLock::new();
    git_regex(&CELL, "push")
}

/// `aK`: the merge form carries a `(?!-)` so `git merge-base` is not a merge.
static GIT_MERGE_CELL: OnceLock<Pattern> = OnceLock::new();

fn git_merge_regex() -> &'static Pattern {
    git_regex(&GIT_MERGE_CELL, "merge")
}

fn git_merge_match(command: &str) -> Option<regex::Match<'_>> {
    git_merge_regex().find_iter(command).find(|found| !command[found.end()..].starts_with('-'))
}

fn git_rebase_regex() -> &'static Pattern {
    static CELL: OnceLock<Pattern> = OnceLock::new();
    git_regex(&CELL, "rebase")
}

/// `tu` + `Zc`: the text after the push subcommand, up to the next top-level
/// separator, says whether the push is a dry run.
fn push_segment_is_dry_run(command: &str, after: usize) -> bool {
    let Some(rest) = command.get(after..) else {
        return false;
    };
    let segment = rest.split(['&', '|', ';', '\n']).next().unwrap_or_default();
    segment.split_whitespace().any(|word| word == "-n" || word == "--dry-run")
}

/// `RKt`'s fallback reads the dry-run flag off the command with quoted text
/// blanked, so a quoted `--dry-run` does not suppress the branchless frame.
static GIT_QUOTED: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::new(r#""(?:[^"\\]|\\.)*"|'[^']*'"#));

fn push_fallback_is_dry_run(command: &str) -> bool {
    let quoted = GIT_QUOTED.replace_all(command, " ");
    match git_push_regex().find(&quoted) {
        Some(found) => push_segment_is_dry_run(&quoted, found.end()),
        None => false,
    }
}

/// `QT`: the reference a merge or rebase acts on - the first token after the
/// subcommand that names neither a flag nor a redirection.
fn git_operand(command: &str, after: usize) -> Option<String> {
    let rest = command.get(after..)?;
    for word in rest.split_whitespace() {
        if word.starts_with(['&', '|', ';']) {
            break;
        }
        let mut rest = word.chars();
        let redirection = loop {
            match rest.next() {
                Some('0'..='9' | '*') => {}
                Some('<' | '>') => break true,
                _ => break false,
            }
        };
        if redirection {
            break;
        }
        if word.starts_with('-') {
            continue;
        }
        return Some(word.to_owned());
    }
    None
}

/// `zJe`: detects the commit/push/merge/rebase and PR operations the stream
/// reports. Every branch field is the one the output states - a no-op push
/// prints no `To` block and a no-op merge prints no `Fast-forward`, so neither
/// carries one - and the frames and the tool value are assembled in the
/// reference's fixed order: commit, push, merge/rebase, PR. The compiler's own
/// repository is never touched.
pub fn detect_git_operation(
    command: &str,
    output: &str,
    cwd: &Path,
    exit_code: i32,
) -> GitOperation {
    let mut operation = GitOperation::default();

    // `ax` / `sK`: a commit is one detection from the output's first commit
    // line, and the kind says how it was made. A cherry-pick prints the same
    // line, so it takes the command test's precedence over `--amend`.
    let cherry_picked = git_cherry_pick_regex().is_match(command);
    if (git_commit_regex().is_match(command) || cherry_picked)
        && let Some((branch, sha)) = commit_line(output)
    {
        let amended = command.split_whitespace().any(|word| word == "--amend");
        let kind = if cherry_picked {
            "cherry-picked"
        } else if amended {
            "amended"
        } else {
            "committed"
        };
        let mut commit = serde_json::Map::new();
        commit.insert("sha".to_owned(), json!(sha));
        commit.insert("kind".to_owned(), json!(kind));
        if let Some(branch) = &branch {
            commit.insert("branch".to_owned(), json!(branch));
        }
        operation.value.insert("commit".to_owned(), Value::Object(commit));
        operation.frames.push(("commit", branch));
    }

    if let Some(found) = git_push_regex().find(command) {
        let detected = if push_segment_is_dry_run(command, found.end()) {
            None
        } else {
            push_progress_branch(output)
        };
        match detected {
            Some(branch) => {
                operation.value.insert("push".to_owned(), json!({"branch": branch}));
                let targets = pushed_branches(output);
                let named: Vec<String> = targets
                    .iter()
                    .filter(|branch| push_target_names_branch(branch))
                    .cloned()
                    .collect();
                // `RKt`: a push whose output names no usable branch, or fewer
                // than the block listed, reports the branch set it could not
                // spell before the named ones.
                if named.len() < targets.len().max(1) {
                    operation.frames.push(("push", None));
                }
                for branch in named {
                    operation.frames.push(("push", Some(branch)));
                }
            }
            // `RKt`: a push that moved nothing prints no progress block, and
            // the frame carries no branch.
            None => {
                if exit_code == 0 && !push_fallback_is_dry_run(command) {
                    operation.frames.push(("push", None));
                }
            }
        }
    }

    // `r.branch`: a merge and a rebase share the slot, and when one command
    // carries both the rebase is the one left standing.
    let mut branch_action: Option<(&'static str, String)> = None;
    if (output.contains("Fast-forward") || output.contains("Merge made by"))
        && let Some(found) = git_merge_match(command)
        && let Some(reference) = git_operand(command, found.end())
    {
        branch_action = Some(("merged", reference));
    }
    if output.contains("Successfully rebased")
        && let Some(found) = git_rebase_regex().find(command)
        && let Some(reference) = git_operand(command, found.end())
    {
        branch_action = Some(("rebased", reference));
    }
    if let Some((action, reference)) = branch_action {
        let kind = if action == "merged" { "merge" } else { "rebase" };
        operation.value.insert("branch".to_owned(), json!({"ref": reference, "action": action}));
        operation.frames.push((kind, None));
    }

    for part in split_commands(command) {
        let words: Vec<&str> = part.text.split_whitespace().collect();
        if words.first() == Some(&"gh")
            && words.get(1) == Some(&"pr")
            && words.get(2) == Some(&"create")
            && let Some((repo, number, url)) = pr_url(output)
        {
            let mut value = serde_json::Map::new();
            value.insert("number".to_owned(), json!(number));
            value.insert("url".to_owned(), json!(url));
            value.insert("action".to_owned(), json!("created"));
            operation.value.insert("pr".to_owned(), Value::Object(value));
            let mut published = serde_json::Map::new();
            published.insert("provider".to_owned(), json!("github"));
            published.insert("url".to_owned(), json!(url));
            published.insert("repo".to_owned(), json!(repo));
            published.insert("identifier".to_owned(), json!(number.to_string()));
            published.insert("action".to_owned(), json!("created"));
            // `eu`: the branch rides the frame only when it is one the
            // reference's own grammar accepts; outside a repository there is
            // none, and the field is absent rather than null.
            if let Some(branch) = current_branch(cwd).filter(|branch| branch_is_publishable(branch))
            {
                published.insert("branch".to_owned(), json!(branch));
            }
            operation.published = Some(Value::Object(published));
        }
    }
    operation
}

/// The `owner/repo`, PR number and URL a `gh pr create` printed.
fn pr_url(output: &str) -> Option<(String, u64, String)> {
    for token in output.split_whitespace() {
        let url = token.trim_matches(|character: char| {
            !character.is_ascii_alphanumeric()
                && character != '/'
                && character != ':'
                && character != '-'
        });
        let Some(rest) = url.strip_prefix("https://github.com/") else {
            continue;
        };
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 4 && parts[2] == "pull" {
            let number: u64 = parts[3].parse().ok()?;
            return Some((format!("{}/{}", parts[0], parts[1]), number, url.to_owned()));
        }
    }
    None
}

/// The current git branch of `cwd`, `None` outside a repository.
fn current_branch(cwd: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!branch.is_empty()).then_some(branch)
}

/// A foreground command past two seconds reports 30-second heartbeats on the
/// wire. Its task's `task_started` and `task_notification` frames are emitted
/// by the run itself, so they land while the command runs and survive an
/// interrupt that closes the turn (measured 2026-11-29 against 2.1.280).
fn push_foreground_frames(
    session_id: &str,
    tool_use_id: &str,
    elapsed: Duration,
    backgrounded: bool,
    host: &dyn BashHost,
) {
    // A call the background_tasks control backgrounded resolved its tool
    // call at backgrounding, which stops the reference's tool heartbeat
    // interval; nothing may report progress for it afterwards.
    if backgrounded {
        return;
    }
    let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    if millis < 2000 {
        return;
    }
    let mut heartbeat = 0u64;
    let mut at = 30u64;
    while at * 1000 <= millis {
        let mut event = serde_json::Map::new();
        event.insert("type".to_owned(), json!("tool_progress"));
        event.insert(
            "tool_use_id".to_owned(),
            json!(format!("{tool_use_id}-heartbeat-{heartbeat}")),
        );
        event.insert("tool_name".to_owned(), json!("Bash"));
        event.insert("parent_tool_use_id".to_owned(), json!(tool_use_id));
        event.insert("elapsed_time_seconds".to_owned(), json!(at));
        event.insert("heartbeat".to_owned(), json!(true));
        event.insert("session_id".to_owned(), json!(session_id));
        event.insert("uuid".to_owned(), json!(Uuid::new_v4().to_string()));
        host.push_event(session_id, Value::Object(event));
        heartbeat += 1;
        at += 30;
    }
}

/// `lP`: whether any top-level part changes the shell's directory.
pub fn has_directory_change(command: &str) -> bool {
    split_commands(command).iter().any(|part| {
        let word = first_word(&part.text).unwrap_or_default();
        let word = word.rsplit('/').next().unwrap_or(word);
        matches!(word, "cd" | "pushd" | "popd" | "chdir")
    })
}

/// Runs the Bash tool.
pub fn execute(
    input: &Value,
    tool_use_id: &str,
    effort: Option<&str>,
    host: &dyn BashHost,
) -> BashOutcome {
    execute_with(input, tool_use_id, false, effort, host)
}

/// Runs a skill prompt's shell block. The block meets the same gate, but as
/// its own call: the Skill call's approvals do not run it, and the block's
/// progress and VCS frames stay out of the stream because they would be keyed
/// to no Bash tool call. `tool_use_id` is the reference's inner id
/// (`<call id>:inner:preamble-<index>`, or `<uuid>:inner:preamble-<index>`
/// for a typed command), which its task frames carry.
pub fn execute_prompt_shell(
    input: &Value,
    tool_use_id: &str,
    effort: Option<&str>,
    host: &dyn BashHost,
) -> BashOutcome {
    execute_with(input, tool_use_id, true, effort, host)
}

/// A setup failure before any command runs: the Bash tool's own message, or
/// the prompt shell's `[Error]\n{message}` shape (`tAr`'s non-shell branch).
fn unstarted(prompt_shell: bool, message: String) -> BashOutcome {
    if prompt_shell {
        BashOutcome::PromptShellFailed(BashPromptShellFailure::Unstarted { message })
    } else {
        BashOutcome::Failed { message }
    }
}

/// The inputs of a foreground command moved to the background at its timeout.
struct BackgroundMove<'a> {
    running: Backgrounded,
    session_id: &'a str,
    cwd: &'a Path,
    tool_use_id: &'a str,
    is_main_agent: bool,
    input: &'a Value,
    command: &'a str,
    timeout_ms: f64,
    prompt_shell: bool,
    registered: bool,
    cwd_file: PathBuf,
}

/// Pushes the whole-list `background_tasks_changed` frame the reference sends
/// whenever a session's background task registry changes.
fn push_background_tasks_changed(host: &dyn BashHost, session_id: &str) {
    host.push_event(
        session_id,
        system_event(
            session_id,
            "background_tasks_changed",
            &[("tasks", host.live_tasks(session_id))],
        ),
    );
}

/// Cleans up a converted task that failed before its monitor started: kills
/// the child group, closes the emitted task frame with a `failed`
/// notification, drops the registered row, pushes the updated
/// `background_tasks_changed` list without it, removes the partial output
/// file and releases the call's proxy registration and cwd report file.
fn abandon_failed_converted_task(
    host: &dyn BashHost,
    child: &mut std::process::Child,
    id: &str,
    spec: &ForegroundTaskSpec<'_>,
    output_file: &Path,
    tool_use_id: &str,
    registered: bool,
    cwd_file: &Path,
) {
    let pid = child.id().cast_signed();
    let _ = kill_group(child, pid);
    emit_foreground_task_notification(host, spec, id, "failed");
    host.abandon_converted_task(id);
    push_background_tasks_changed(host, spec.session_id);
    let _ = std::fs::remove_file(output_file);
    release_call(host, tool_use_id, registered, cwd_file);
}

/// Gives the pipe reader a short grace to see EOF after the child exited,
/// then returns the bytes in the task's output file.
fn read_completed_output(output_file: &Path, reader_done: &AtomicBool) -> Vec<u8> {
    for _ in 0..20 {
        if reader_done.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::read(output_file).unwrap_or_default()
}

/// `background()` at the timeout: the still-running child's captured output
/// becomes the task's file and the task joins the registry. The reference
/// then waits up to `V4t` (2000 ms from launch) for the child's exit: one
/// that finishes inside the window reports its completed result with the
/// plain background notice, and only one still running at the window's end
/// reports the timed-out notice (measured 2026-12-16).
fn move_to_background(move_: BackgroundMove<'_>, host: &dyn BashHost) -> BashOutcome {
    let BackgroundMove {
        running,
        session_id,
        cwd,
        tool_use_id,
        is_main_agent,
        input,
        command,
        timeout_ms,
        prompt_shell,
        registered,
        cwd_file,
    } = move_;
    let Backgrounded { mut child, sink, reader_done, started } = running;
    let description = input["description"].as_str().unwrap_or(command).to_owned();
    let id = host.new_task_id();
    let dir = host.tasks_dir(cwd, session_id);
    let output_file = dir.join(format!("{id}.output"));
    // `spillToDisk`: the bytes captured before the timeout move to the task
    // file, and the pipe keeps appending there.
    let attached = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::File::create(&output_file))
        .map_err(|error| error.to_string())
        .and_then(|mut file| {
            let mut sink = sink.lock().map_err(|_| "capture lock poisoned".to_owned())?;
            file.write_all(&sink.buffer).map_err(|error| error.to_string())?;
            sink.buffer.clear();
            sink.file = Some(file);
            Ok(())
        });
    if let Err(message) = attached {
        // Without an output file the converted task cannot be read, so the
        // command is killed and reported as the ordinary foreground failure.
        let pid = child.id().cast_signed();
        let _ = kill_group(&mut child, pid);
        release_call(host, tool_use_id, registered, &cwd_file);
        return BashOutcome::Failed { message };
    }
    host.register_converted_task_row(BashConvertedTaskRow {
        id: id.clone(),
        session_id: session_id.to_owned(),
        tool_use_id: tool_use_id.to_owned(),
        description: description.clone(),
        command: command.to_owned(),
        output_file: output_file.clone(),
        cwd_file: cwd_file.clone(),
        is_main_agent,
    });
    push_background_tasks_changed(host, session_id);
    host.push_event(
        session_id,
        system_event(
            session_id,
            "task_started",
            &[
                ("task_id", json!(id)),
                ("tool_use_id", json!(tool_use_id)),
                ("description", json!(description)),
                ("is_backgrounded", json!(true)),
                ("task_type", json!("local_bash")),
            ],
        ),
    );
    // `V4t`: the first race waits for the child's exit until the settle
    // window ends; a child that finishes inside it reports its own result,
    // and a timer that reaches the window's end wins over a later exit.
    let settle_deadline = started + AUTO_BACKGROUND_SETTLE_WINDOW;
    let mut exited: Option<ExitStatus> = None;
    loop {
        let now = Instant::now();
        if now >= settle_deadline || host.interrupted() {
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                exited = Some(status);
                break;
            }
            Ok(None) => {}
            Err(error) => {
                let spec =
                    ForegroundTaskSpec { session_id, tool_use_id, description: &description };
                abandon_failed_converted_task(
                    host,
                    &mut child,
                    &id,
                    &spec,
                    &output_file,
                    tool_use_id,
                    registered,
                    &cwd_file,
                );
                return BashOutcome::Failed { message: error.to_string() };
            }
        }
        let remaining = settle_deadline.saturating_duration_since(now);
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
    // Read a completed command's output before the monitor appends the exit
    // marker to the task file.
    let completed = exited.map(|status| {
        let raw = read_completed_output(&output_file, &reader_done);
        (shell_exit_code(&status), raw)
    });
    // This task's completion push decrements the outstanding count, as the
    // explicit background launch's does.
    host.outstanding_completions_add();
    let monitor_done = host.start_converted_task(BashConvertedTask {
        id: id.clone(),
        session_id: session_id.to_owned(),
        tool_use_id: tool_use_id.to_owned(),
        description: description.clone(),
        command: command.to_owned(),
        output_file: output_file.clone(),
        cwd_file,
        is_main_agent,
        proxy_registered: registered,
        child,
        reader_done,
    });
    if completed.is_some() {
        // The reference's completion frames and notification land before the
        // tool result; wait for the monitor so the fold attributes them to
        // this call deterministically.
        monitor_done.wait_timeout(Duration::from_millis(200));
    }
    if let Some((code, raw)) = completed {
        let text = String::from_utf8_lossy(&raw).into_owned();
        let window = host.read_window(cwd);
        let shaped = if over_inline_budget(&raw, window) {
            shape_output(&truncate_output(&text, window))
        } else {
            shape_output(&text)
        };
        let violations = host.violation_block(tool_use_id);
        let meaning = interpret_exit(command, code);
        if meaning.is_error {
            if prompt_shell {
                return BashOutcome::PromptShellFailed(BashPromptShellFailure::Shell {
                    stdout: String::new(),
                    stderr: format!("{text}{violations}"),
                });
            }
            let message = if shaped.is_empty() {
                format!("Exit code {code}{violations}")
            } else {
                format!("Exit code {code}\n{shaped}{violations}")
            };
            return BashOutcome::Failed { message };
        }
        let notice = format!(
            "Command running in background with ID: {id}. Output is being written to: {}. You will be notified when it completes. To check interim output, use Read on that file path.",
            output_file.to_string_lossy()
        );
        let hint = has_directory_change(command).then(|| {
            format!(
                "Session cwd remains {}; directory changes made by the backgrounded command do not apply to subsequent commands.",
                cwd.to_string_lossy()
            )
        });
        let image = image_data(&shaped);
        let content = if let Some((media_type, data)) = &image {
            json!([{
                "type": "image",
                "source": {"type": "base64", "media_type": media_type, "data": data},
            }])
        } else {
            let mut lines: Vec<&str> = Vec::new();
            if !shaped.is_empty() {
                lines.push(&shaped);
            }
            lines.push(&notice);
            if let Some(hint) = &hint {
                lines.push(hint);
            }
            Value::String(format!("{}{violations}", lines.join("\n")))
        };
        let mut tool_use_result = json!({
            "stdout": shaped,
            "stderr": "",
            "interrupted": false,
            "isImage": image.is_some(),
            "noOutputExpected": no_output_expected(command),
            "backgroundTaskId": id,
        });
        if let Some(hint) = hint {
            tool_use_result["backgroundCwdHint"] = json!(hint);
        }
        if let Some(disabled) = input.get("dangerouslyDisableSandbox") {
            tool_use_result["dangerouslyDisableSandbox"] = disabled.clone();
        }
        if let Some(interpretation) = meaning.message {
            tool_use_result["returnCodeInterpretation"] = json!(interpretation);
        }
        return BashOutcome::Ok {
            block: if image.is_some() {
                json!({"type": "tool_result", "content": content})
            } else {
                json!({
                    "type": "tool_result",
                    "content": content,
                    "is_error": false,
                })
            },
            tool_use_result,
            lines_added: 0,
            lines_removed: 0,
        };
    }
    let seconds = background_timeout_seconds(timeout_ms);
    let mut content = format!(
        "Command did not complete within its {seconds}s timeout and was moved to the background (ID: {id}). Output is being written to: {}. You will be notified when it completes. To check interim output, use Read on that file path.",
        output_file.to_string_lossy()
    );
    let mut tool_use_result = json!({
        "stdout": "",
        "stderr": "",
        "interrupted": false,
        "isImage": false,
        "noOutputExpected": no_output_expected(command),
        "backgroundTaskId": id,
        "timedOutAfterMs": timeout_ms_json(timeout_ms),
    });
    if has_directory_change(command) {
        let cwd = cwd.to_string_lossy();
        let hint = format!(
            "Session cwd remains {cwd}; directory changes made by the backgrounded command do not apply to subsequent commands."
        );
        content.push('\n');
        content.push_str(&hint);
        tool_use_result["backgroundCwdHint"] = json!(hint);
    }
    if let Some(disabled) = input.get("dangerouslyDisableSandbox") {
        tool_use_result["dangerouslyDisableSandbox"] = disabled.clone();
    }
    BashOutcome::Ok {
        block: json!({
            "type": "tool_result",
            "content": content,
            "is_error": false,
        }),
        tool_use_result,
        lines_added: 0,
        lines_removed: 0,
    }
}

fn execute_with(
    input: &Value,
    tool_use_id: &str,
    prompt_shell: bool,
    effort: Option<&str>,
    host: &dyn BashHost,
) -> BashOutcome {
    let command = input["command"].as_str().unwrap_or_default();
    let decision = if prompt_shell {
        host.permission_gate_prompt_shell(command, input)
    } else {
        host.permission_gate(command, input)
    };
    if let Some(decision) = decision {
        return decision;
    }
    // `xO` runs after the ordinary permission answer: only an allowed call
    // reaches the override check, and a sandboxed auto-allow becomes the
    // sandboxOverride ask.
    if !prompt_shell && let Some(decision) = host.sandbox_override_decision(command, input) {
        return decision;
    }
    let shell = match select_shell(host) {
        Ok(shell) => shell,
        Err(message) => return unstarted(prompt_shell, message),
    };
    let background = input["run_in_background"].as_bool() == Some(true);
    // `or`: with background tasks disabled no command is moved to the
    // background at its timeout. (The reference also prunes the
    // `run_in_background` field from the schema, so a call carrying it is a
    // validation error; the port's input validation does not enforce the
    // schema's absent fields.)
    let background_forbidden = background_tasks_disabled(host);
    // `Yt`: a command may be moved to the background at its timeout. The
    // reference also refuses it under a shell wall cap and a per-call
    // `background: "forbidden"` constraint, neither of which the port models.
    let auto_background =
        !background_forbidden && !background && auto_background_candidate(command);
    let session_id = host.session_id();
    let invocation = shell_invocation(&shell, command, !background, session_id, host);
    let script = invocation.script;
    let sandboxed = match host.sandboxed_script(&script, input, &shell, tool_use_id) {
        BashSandboxed::Off => None,
        BashSandboxed::Wrapped(script) => Some(script),
        BashSandboxed::Failed(message) => return unstarted(prompt_shell, message),
    };
    // `zYe`: the hosts the classifier approved for this call ride this one
    // command, under the same id its `srt.<base64 id>` proxy user carries.
    // The reference removes the registration on the child's exit; the
    // foreground path below does the same, and a backgrounded command's
    // entry stays keyed to an id that never opens another connection.
    let registered = sandboxed
        .as_ref()
        .and_then(|_| host.take_allowed_domains(tool_use_id, command))
        .is_some_and(|hosts| host.register_proxy(tool_use_id, &hosts));
    if background {
        let description = input["description"].as_str().unwrap_or(command);
        let task = match host.start_background(BashBackgroundRequest {
            shell: &shell,
            script: &script,
            sandboxed: sandboxed.as_deref(),
            description,
            raw_command: command,
            cwd: host.cwd(),
            session_id,
            tool_use_id,
            is_main_agent: host.is_main_agent(),
            login: invocation.login,
            effort,
        }) {
            Ok(task) => task,
            Err(error) => {
                release_call(host, tool_use_id, registered, &invocation.cwd_file);
                return BashOutcome::Failed { message: error };
            }
        };
        let output_path = host.tasks_dir(host.cwd(), session_id).join(format!("{task}.output"));
        let mut content = format!(
            "Command running in background with ID: {task}. Output is being written to: {}. You will be notified when it completes. To check interim output, use Read on that file path.",
            output_path.to_string_lossy()
        );
        let mut tool_use_result = json!({
            "stdout": "",
            "stderr": "",
            "interrupted": false,
            "isImage": false,
            "noOutputExpected": false,
            "backgroundTaskId": task,
        });
        if has_directory_change(command) {
            let cwd = host.cwd().to_string_lossy();
            let hint = format!(
                "Session cwd remains {cwd}; directory changes made by the backgrounded command do not apply to subsequent commands."
            );
            content.push('\n');
            content.push_str(&hint);
            tool_use_result["backgroundCwdHint"] = json!(hint);
        }
        if let Some(disabled) = input.get("dangerouslyDisableSandbox") {
            tool_use_result["dangerouslyDisableSandbox"] = disabled.clone();
        }
        return BashOutcome::Ok {
            block: json!({
                "type": "tool_result",
                "content": content,
                "is_error": false,
            }),
            tool_use_result,
            lines_added: 0,
            lines_removed: 0,
        };
    }
    let edit_diff = host.begin_edit_diff(command, prompt_shell);
    let timeout_ms = effective_timeout(input, host.is_main_agent(), auto_background, host);
    let started = SystemTime::now();
    // A prompt block's progress frames would be keyed to a Bash tool call it
    // does not have.
    let foreground_task = (!prompt_shell).then(|| ForegroundTaskSpec {
        session_id,
        tool_use_id,
        description: input["description"].as_str().unwrap_or(command),
    });
    let capture = run_foreground(
        ForegroundRun {
            shell: &shell,
            script: &script,
            sandboxed: sandboxed.as_deref(),
            cwd: host.cwd(),
            timeout_ms,
            login: invocation.login,
            auto_background,
            session_id,
            prompt_shell,
            shell_snapshot: false,
            task: foreground_task.as_ref(),
            effort,
        },
        host,
    );
    let capture = match capture {
        Ok(ForegroundOutcome::Finished(capture)) => {
            // `PV`: the command is over (or its wrapper failed), so its hosts
            // go. A command moved to the background keeps them until its
            // monitor sees the child exit.
            if registered {
                host.unregister_proxy(tool_use_id);
            }
            capture
        }
        Ok(ForegroundOutcome::Backgrounded(running)) => {
            return move_to_background(
                BackgroundMove {
                    running,
                    session_id,
                    cwd: host.cwd(),
                    tool_use_id,
                    is_main_agent: host.is_main_agent(),
                    input,
                    command,
                    timeout_ms,
                    prompt_shell,
                    registered,
                    cwd_file: invocation.cwd_file.clone(),
                },
                host,
            );
        }
        // The shell never produced a result. Node reports this as a stream
        // error on the spawned shell (measured: an executable shell whose
        // interpreter is missing), which the reference's shell task turns
        // into exit code 1 with no output, so the prompt shell sees an empty
        // failed block rather than the OS message.
        Err(error) => {
            release_call(host, tool_use_id, registered, &invocation.cwd_file);
            return if prompt_shell {
                BashOutcome::PromptShellFailed(BashPromptShellFailure::Shell {
                    stdout: String::new(),
                    stderr: String::new(),
                })
            } else {
                BashOutcome::Failed { message: error }
            };
        }
    };
    // Sample the backgrounded hook once: the heartbeat and git-operation
    // trailing gates must agree on the same answer.
    let backgrounded = host.foreground_backgrounded();
    // `<sandbox_violations>`: the proxy's denials for this call, appended to
    // the result exactly as the reference appends them (measured 2026-11-26).
    let violations = host.violation_block(tool_use_id);
    // The shell reported its final directory: a move inside the session's
    // roots moves the session (and fires CwdChanged); anything else is the
    // reference's reset back to where the command started. With the maintain
    // toggle truthy, the session always returns to its launch directory
    // silently instead.
    let maintain = host.maintain_project_working_dir();
    let cwd_change = host.read_back_cwd(&invocation.cwd_file);
    remove_cwd_file(&invocation.cwd_file);
    let reset_note = match &cwd_change {
        Some(change) if !maintain && change.base_cwd != change.new_cwd => {
            Some(format!("Shell cwd was reset to {}", host.cwd().to_string_lossy()))
        }
        _ => None,
    };
    if maintain {
        let launch = host.launch_session_cwd();
        let launch = std::fs::canonicalize(&launch).unwrap_or(launch);
        if host.is_main_agent() {
            host.set_live_session_cwd(&launch);
        }
        if let Some(change) = cwd_change
            && change.old_cwd != launch
        {
            host.record_cwd_change(CwdChange {
                old_cwd: change.old_cwd,
                new_cwd: launch.clone(),
                base_cwd: launch,
            });
        }
    } else if let Some(change) = cwd_change {
        // A subagent's shell directory is not the session's: after a
        // subagent's `cd`, the reference's parent request still names the
        // launch directory and the subagent's own later Bash runs from there
        // too (measured 2026-11-30). Only the main agent moves the session.
        if host.is_main_agent() && change.base_cwd == change.new_cwd {
            host.set_live_session_cwd(&change.new_cwd);
        }
        host.record_cwd_change(change);
    }
    // The VCS events are session-level, not tool-keyed: a prompt block's
    // `git commit`/`git push` still moves the session's state.
    if !prompt_shell {
        push_foreground_frames(session_id, tool_use_id, capture.elapsed, backgrounded, host);
    }
    let output = if capture.timed_out {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the reference's timeout sentence formats the millisecond timeout truncated to whole milliseconds"
        )]
        {
            format!("Command timed out after {}", format_duration(timeout_ms as u64))
        }
    } else {
        shape_output(&capture.output)
    };
    let meaning = interpret_exit(command, capture.code);
    // A failing command throws in the reference before its VCS detection
    // runs, so an error result carries neither a frame nor a gitOperation.
    // A call the background_tasks control backgrounded resolved its tool
    // call at backgrounding, and the reference gates gitOperation on
    // `!backgroundTaskId`, so a backgrounded child's exit reports none.
    let operation = if !meaning.is_error && !capture.timed_out && !backgrounded {
        detect_git_operation(command, &capture.output, host.cwd(), capture.code)
    } else {
        GitOperation::default()
    };
    for (kind, branch) in &operation.frames {
        let mut fields: Vec<(&str, Value)> = vec![("kind", json!(kind))];
        if let Some(branch) = branch {
            fields.push(("branch", json!(branch)));
        }
        fields.push(("cwd", json!(host.cwd().to_string_lossy())));
        host.push_event(session_id, system_event(session_id, "vcs_state_changed", &fields));
    }
    if let Some(published) = &operation.published {
        let mut fields: Vec<(&str, Value)> = vec![
            ("provider", published["provider"].clone()),
            ("url", published["url"].clone()),
            ("repo", published["repo"].clone()),
            ("identifier", published["identifier"].clone()),
            ("action", published["action"].clone()),
        ];
        if let Some(branch) = published.get("branch") {
            fields.push(("branch", branch.clone()));
        }
        host.push_post_event(
            session_id,
            system_event(session_id, "code_change_published", &fields),
        );
    }
    let git_operation = (!operation.value.is_empty()).then_some(Value::Object(operation.value));
    if meaning.is_error && !capture.timed_out {
        if prompt_shell {
            // `tAr`: a prompt block's failure carries the block's own output
            // (`aNt`), where the Bash tool's result would carry `Exit code N`.
            return BashOutcome::PromptShellFailed(BashPromptShellFailure::Shell {
                stdout: String::new(),
                stderr: format!("{}{violations}", capture.output),
            });
        }
        let message = if output.is_empty() {
            format!("Exit code {}{violations}", capture.code)
        } else {
            format!("Exit code {}\n{output}{violations}", capture.code)
        };
        return BashOutcome::Failed { message };
    }
    if capture.timed_out {
        if prompt_shell {
            // The reference's shell task writes the timeout sentence into the
            // captured stderr, and the block's own output follows it
            // (measured 2026-11-26, `typedTimeoutOut`/`Stderr`/`Both`).
            let captured = shape_output(&capture.output);
            let stderr = if captured.is_empty() {
                format!("{output}{violations}")
            } else {
                format!("{output}\n{captured}{violations}")
            };
            return BashOutcome::PromptShellFailed(BashPromptShellFailure::Shell {
                stdout: String::new(),
                stderr,
            });
        }
        // The reference appends the command's own captured output after the
        // timeout sentence (measured 2026-11-26, `timeoutDisabled`).
        let captured = shape_output(&capture.output);
        let message = if captured.is_empty() {
            format!("Exit code {}\n{output}{violations}", capture.code)
        } else {
            format!("Exit code {}\n{output}\n{captured}{violations}", capture.code)
        };
        return BashOutcome::Failed { message };
    }
    // The reference's budget is byte-based: the output file's size against
    // the `Yne` read-back window decides persistence, and its first `window`
    // bytes are what the tool carries.
    let window = host.read_window(host.cwd());
    let over_budget = over_inline_budget(&capture.raw, window);
    let stdout = if over_budget {
        shape_output(&truncate_output(&capture.output, window))
    } else {
        output.clone()
    };
    // The reference decides persistence on the raw output file's size, not on
    // the decoded string, so invalid bytes count as the bytes they are.
    let persisted = if over_budget {
        let task = host.new_task_id();
        persist_output(host.cwd(), session_id, &task, &capture.raw, host)
    } else {
        None
    };
    let image = persisted.is_none().then(|| image_data(&stdout)).flatten();
    let stale_hint = if image.is_none() { host.stale_read_hint(command, started) } else { None };
    let gh_hint = if image.is_none() {
        gh_rate_limit_hint(session_id, command, &capture.output)
    } else {
        None
    };
    let content = match (&persisted, &image) {
        (_, Some((media_type, data))) => json!([{
            "type": "image",
            "source": {"type": "base64", "media_type": media_type, "data": data},
        }]),
        (Some((path, size)), None) => {
            let mut text = persisted_block(path, *size, &stdout, capture.truncated, host);
            for hint in [&reset_note, &stale_hint, &gh_hint].into_iter().flatten() {
                text.push('\n');
                text.push_str(hint);
            }
            text.push_str(&violations);
            Value::String(text)
        }
        (None, None) => {
            let mut lines: Vec<&str> = Vec::new();
            if !stdout.is_empty() {
                lines.push(&stdout);
            }
            for hint in [&reset_note, &stale_hint, &gh_hint].into_iter().flatten() {
                lines.push(hint);
            }
            if lines.is_empty() && violations.is_empty() {
                Value::String("(Bash completed with no output)".to_owned())
            } else {
                Value::String(format!("{}{violations}", lines.join("\n")))
            }
        }
    };
    let mut tool_use_result = serde_json::Map::new();
    let stderr = reset_note.as_ref().map(|note| format!("\n{note}")).unwrap_or_default();
    tool_use_result.insert("stdout".to_owned(), json!(stdout));
    tool_use_result.insert("stderr".to_owned(), json!(stderr));
    tool_use_result.insert("interrupted".to_owned(), json!(false));
    tool_use_result.insert("isImage".to_owned(), json!(image.is_some()));
    tool_use_result.insert("noOutputExpected".to_owned(), json!(no_output_expected(command)));
    // `Oo`: the parsed input's own parameter is echoed; `undefined` (an
    // absent key) is dropped by the reference's serialization.
    if let Some(disabled) = input.get("dangerouslyDisableSandbox") {
        tool_use_result.insert("dangerouslyDisableSandbox".to_owned(), disabled.clone());
    }
    if let Some(interpretation) = meaning.message {
        tool_use_result.insert("returnCodeInterpretation".to_owned(), json!(interpretation));
    }
    if let Some((path, size)) = persisted {
        tool_use_result.insert("persistedOutputPath".to_owned(), json!(path));
        tool_use_result.insert("persistedOutputSize".to_owned(), json!(size));
    }
    if let Some(hint) = stale_hint {
        tool_use_result.insert("staleReadFileStateHint".to_owned(), json!(hint));
    }
    if let Some(hint) = gh_hint {
        tool_use_result.insert("ghRateLimitHint".to_owned(), json!(hint));
    }
    if let Some(operation) = git_operation {
        tool_use_result.insert("gitOperation".to_owned(), operation);
    }
    if let Some(edit_diff) = edit_diff.finish() {
        tool_use_result.insert("bashEditDiff".to_owned(), edit_diff);
    }
    let block = if image.is_some() {
        // The image result block carries no is_error field.
        json!({"type": "tool_result", "content": content})
    } else {
        json!({
            "type": "tool_result",
            "content": content,
            "is_error": false,
        })
    };
    BashOutcome::Ok {
        block,
        tool_use_result: Value::Object(tool_use_result),
        lines_added: 0,
        lines_removed: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::process::CommandExt;
    use std::process::Child;
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::native::bash::{
        BashBackgroundRequest, BashConvertedTask, BashEditDiffGuard, BashForegroundSpawn, BashHost,
        BashOutcome, BashPromptShellFailure, BashSandboxed, CwdChange, MonitorDone,
    };

    /// The connector stand-in the moved unit tests run against: one session
    /// cwd and id, an env map over the process environment, and a real shell
    /// spawn for the foreground path. The methods no moved test reads keep
    /// the simplest connector shape - no gate verdict, no proxy, no screen.
    struct MockBashHost {
        root: PathBuf,
        session_id: String,
        env: HashMap<String, String>,
        shell_prefix: Option<String>,
        config_dir: Option<PathBuf>,
        events: Mutex<Vec<(String, Value)>>,
        post_events: Mutex<Vec<(String, Value)>>,
        spawned_cwds: Mutex<Vec<PathBuf>>,
        spawned_scripts: Mutex<Vec<String>>,
        unregistered: Mutex<Vec<String>>,
        allowed_domains: Option<Vec<String>>,
        register_proxy_ok: bool,
        sandbox_wrapped: bool,
        fail_spawn: bool,
        spawn_delay: Duration,
        spawn_active: AtomicUsize,
        spawn_max_active: AtomicUsize,
        spawn_entered: Option<std::sync::mpsc::Sender<()>>,
        spawn_release: Option<Mutex<std::sync::mpsc::Receiver<()>>>,
        spawn_rendezvous: Option<Arc<SpawnRendezvous>>,
        panic_on_spawn: bool,
        home: Option<PathBuf>,
        snapshot_cleanups: Mutex<Vec<PathBuf>>,
        interrupt_after: Mutex<Option<Duration>>,
        background_after_spawn: Mutex<Option<Duration>>,
        spawned_at: Mutex<Option<Instant>>,
        background_polls: AtomicUsize,
        created_at: Instant,
        ordered: Arc<Mutex<Vec<String>>>,
        rows: Mutex<HashMap<String, MockConvertedRow>>,
        stop_on_task_started: bool,
        stall_monitor: bool,
        task_counter: AtomicUsize,
    }

    /// The converted-task registry row the mock host inserts before the task
    /// frames: the `killed` flag is what the connector's TaskStop path sets.
    struct MockConvertedRow {
        session_id: String,
        description: String,
        killed: bool,
        monitored: bool,
    }

    /// Holds each foreground spawn until `target` spawns are active together,
    /// bounded so a serialized implementation fails the assertion instead of
    /// hanging the test.
    struct SpawnRendezvous {
        active: Mutex<usize>,
        arrived: Condvar,
        target: usize,
    }

    impl SpawnRendezvous {
        fn new(target: usize) -> Self {
            Self { active: Mutex::new(0), arrived: Condvar::new(), target }
        }

        fn wait_for_peers(&self) {
            let Ok(mut active) = self.active.lock() else {
                return;
            };
            *active += 1;
            self.arrived.notify_all();
            let deadline = Instant::now() + Duration::from_secs(2);
            while *active < self.target {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                match self.arrived.wait_timeout(active, remaining) {
                    Ok((guard, _)) => active = guard,
                    Err(_) => break,
                }
            }
        }
    }

    impl MockBashHost {
        fn new(root: &Path, session_id: &str) -> Self {
            Self {
                root: root.to_path_buf(),
                session_id: session_id.to_owned(),
                env: HashMap::new(),
                shell_prefix: None,
                config_dir: None,
                events: Mutex::new(Vec::new()),
                post_events: Mutex::new(Vec::new()),
                spawned_cwds: Mutex::new(Vec::new()),
                spawned_scripts: Mutex::new(Vec::new()),
                unregistered: Mutex::new(Vec::new()),
                allowed_domains: None,
                register_proxy_ok: false,
                sandbox_wrapped: false,
                fail_spawn: false,
                spawn_delay: Duration::ZERO,
                spawn_active: AtomicUsize::new(0),
                spawn_max_active: AtomicUsize::new(0),
                spawn_entered: None,
                spawn_release: None,
                spawn_rendezvous: None,
                panic_on_spawn: false,
                home: std::env::var_os("HOME").map(PathBuf::from),
                snapshot_cleanups: Mutex::new(Vec::new()),
                interrupt_after: Mutex::new(None),
                background_after_spawn: Mutex::new(None),
                spawned_at: Mutex::new(None),
                background_polls: AtomicUsize::new(0),
                created_at: Instant::now(),
                ordered: Arc::new(Mutex::new(Vec::new())),
                rows: Mutex::new(HashMap::new()),
                stop_on_task_started: false,
                stall_monitor: false,
                task_counter: AtomicUsize::new(0),
            }
        }

        fn with_env(root: &Path, session_id: &str, env: &[(&str, &str)]) -> Self {
            let mut host = Self::new(root, session_id);
            for (name, value) in env {
                host.env.insert((*name).to_owned(), (*value).to_owned());
            }
            host
        }

        fn with_shell_prefix(root: &Path, session_id: &str, prefix: &str) -> Self {
            let mut host = Self::new(root, session_id);
            host.shell_prefix = Some(prefix.to_owned());
            host
        }

        fn env_number(&self, name: &str) -> Option<f64> {
            let text = self.env_value(name)?;
            let value: f64 = js_trim(&text).parse().ok()?;
            (value.is_finite() && value > 0.0).then_some(value)
        }
    }

    impl BashHost for MockBashHost {
        fn cwd(&self) -> &Path {
            &self.root
        }

        fn session_id(&self) -> &str {
            &self.session_id
        }

        fn is_main_agent(&self) -> bool {
            true
        }

        fn env_value(&self, name: &str) -> Option<String> {
            self.env.get(name).cloned().or_else(|| std::env::var(name).ok())
        }

        fn env_value_os(&self, name: &str) -> Option<OsString> {
            self.env.get(name).map(OsString::from).or_else(|| std::env::var_os(name))
        }

        fn env_flag(&self, name: &str) -> bool {
            self.env_value(name).is_some_and(|value| crate::native::js::js_boolean_string(&value))
        }

        fn config_dir(&self) -> Option<PathBuf> {
            self.config_dir.clone()
        }

        fn launch_entrypoint(&self) -> String {
            "cli".to_owned()
        }

        fn home_dir(&self) -> Option<PathBuf> {
            self.home.clone()
        }

        fn default_timeout_ms(&self) -> f64 {
            self.env_number("BASH_DEFAULT_TIMEOUT_MS").unwrap_or(120_000.0)
        }

        fn max_timeout_ms(&self) -> f64 {
            let default = self.default_timeout_ms();
            self.env_number("BASH_MAX_TIMEOUT_MS")
                .map_or(600_000.0f64.max(default), |value| value.max(default))
        }

        fn tasks_dir(&self, _cwd: &Path, session_id: &str) -> PathBuf {
            self.root.join("tasks").join(session_id)
        }

        fn tool_results_dir(&self, _cwd: &Path, session_id: &str) -> Option<PathBuf> {
            Some(self.root.join("tool-results").join(session_id))
        }

        fn read_window(&self, _cwd: &Path) -> usize {
            30_000
        }

        fn stale_read_hint(&self, _command: &str, _started: SystemTime) -> Option<String> {
            None
        }

        fn temp_root(&self) -> PathBuf {
            self.root.clone()
        }

        fn shell_prefix(&self) -> Option<String> {
            self.shell_prefix.clone()
        }

        fn session_environment(&self, _session_id: &str) -> Option<String> {
            None
        }

        fn shell_quote(&self, value: &str) -> String {
            if value.is_empty() {
                return "''".to_owned();
            }
            let plain = value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'_' | b'.' | b'/' | b':' | b'=' | b'@' | b'+' | b',' | b'-')
            });
            if plain {
                return value.to_owned();
            }
            format!("'{}'", value.replace('\'', "'\"'\"'"))
        }

        fn interrupted(&self) -> bool {
            self.interrupt_after
                .lock()
                .ok()
                .and_then(|after| *after)
                .is_some_and(|after| self.created_at.elapsed() >= after)
        }

        fn foreground_backgrounded(&self) -> bool {
            self.background_polls.fetch_add(1, Ordering::SeqCst);
            let after = self.background_after_spawn.lock().ok().and_then(|after| *after);
            let spawned_at = self.spawned_at.lock().ok().and_then(|at| *at);
            match (after, spawned_at) {
                (Some(after), Some(spawned_at)) => spawned_at.elapsed() >= after,
                _ => false,
            }
        }

        fn record_cwd_change(&self, _change: CwdChange) {}

        fn read_back_cwd(&self, _file: &Path) -> Option<CwdChange> {
            None
        }

        fn launch_session_cwd(&self) -> PathBuf {
            self.root.clone()
        }

        fn set_live_session_cwd(&self, _path: &Path) {}

        fn maintain_project_working_dir(&self) -> bool {
            false
        }

        fn is_network_path(&self, _path: &str) -> bool {
            false
        }

        fn is_device_path(&self, path: &str) -> bool {
            ["/dev/null", "/dev/stdin", "/dev/stdout", "/dev/stderr", "/dev/tty"].contains(&path)
        }

        fn register_snapshot_cleanup(&self, path: &Path) {
            if let Ok(mut cleanups) = self.snapshot_cleanups.lock() {
                cleanups.push(path.to_path_buf());
            }
        }

        fn encode_units(&self, units: &[u16]) -> String {
            // The connector's `js_json::encode_units` writes the per-process
            // unpaired-surrogate marker; the mock writes each code unit as
            // four hex digits so a test reads back the exact units kept.
            hex_units(units)
        }

        fn permission_gate(&self, _command: &str, _input: &Value) -> Option<BashOutcome> {
            None
        }

        fn permission_gate_prompt_shell(
            &self,
            _command: &str,
            _input: &Value,
        ) -> Option<BashOutcome> {
            None
        }

        fn sandbox_override_decision(&self, _command: &str, _input: &Value) -> Option<BashOutcome> {
            None
        }

        fn sandboxed_script(
            &self,
            _script: &str,
            _input: &Value,
            _shell: &Path,
            _tool_use_id: &str,
        ) -> BashSandboxed {
            if self.sandbox_wrapped {
                BashSandboxed::Wrapped("true".to_owned())
            } else {
                BashSandboxed::Off
            }
        }

        fn take_allowed_domains(&self, _tool_use_id: &str, _command: &str) -> Option<Vec<String>> {
            self.allowed_domains.clone()
        }

        fn register_proxy(&self, _tool_use_id: &str, _hosts: &[String]) -> bool {
            self.register_proxy_ok
        }

        fn unregister_proxy(&self, tool_use_id: &str) {
            if let Ok(mut unregistered) = self.unregistered.lock() {
                unregistered.push(tool_use_id.to_owned());
            }
        }

        fn violation_block(&self, _tool_use_id: &str) -> String {
            String::new()
        }

        fn spawn_foreground(
            &self,
            spawn: BashForegroundSpawn<'_>,
            write_fd: OwnedFd,
            write_clone: OwnedFd,
        ) -> Result<Child, String> {
            if let Ok(mut spawned_at) = self.spawned_at.lock() {
                *spawned_at = Some(Instant::now());
            }
            if let Ok(mut cwds) = self.spawned_cwds.lock() {
                cwds.push(spawn.cwd.to_path_buf());
            }
            if let Ok(mut scripts) = self.spawned_scripts.lock() {
                scripts.push(spawn.script.to_owned());
            }
            let active = self.spawn_active.fetch_add(1, Ordering::SeqCst) + 1;
            self.spawn_max_active.fetch_max(active, Ordering::SeqCst);
            if let Some(rendezvous) = &self.spawn_rendezvous {
                rendezvous.wait_for_peers();
            }
            if let Some(entered) = &self.spawn_entered {
                let _ = entered.send(());
            }
            if let Some(release) = &self.spawn_release
                && let Ok(receiver) = release.lock()
            {
                // Bounded so an unreleased spawn fails the test's own
                // `recv_timeout` instead of hanging the suite.
                let _ = receiver.recv_timeout(Duration::from_secs(5));
            }
            assert!(!self.panic_on_spawn, "spawn_foreground panicked");
            if !self.spawn_delay.is_zero() {
                std::thread::sleep(self.spawn_delay);
            }
            self.spawn_active.fetch_sub(1, Ordering::SeqCst);
            if self.fail_spawn {
                return Err("spawn failed".to_owned());
            }
            let mut command = match spawn.sandboxed {
                Some(line) => {
                    let mut command = Command::new("/bin/sh");
                    command.arg("-c").arg(line);
                    command
                }
                None if spawn.login => {
                    let mut command = Command::new(spawn.shell);
                    command.arg("-c").arg("-l").arg(spawn.script);
                    command
                }
                None => {
                    let mut command = Command::new(spawn.shell);
                    command.arg("-c").arg(spawn.script);
                    command
                }
            };
            if let Some(effort) = spawn.effort {
                command.env("CLAUDE_EFFORT", effort);
            }
            command
                .current_dir(spawn.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::from(write_fd))
                .stderr(Stdio::from(write_clone))
                .process_group(0)
                .spawn()
                .map_err(|error| error.to_string())
        }

        fn start_background(&self, _request: BashBackgroundRequest<'_>) -> Result<String, String> {
            Err("the moved tests do not start background spawns".to_owned())
        }

        fn new_task_id(&self) -> String {
            format!("btest{}", self.task_counter.fetch_add(1, Ordering::SeqCst))
        }

        fn push_event(&self, session_id: &str, event: Value) {
            let subtype = event["subtype"].as_str().unwrap_or_default().to_owned();
            if self.stop_on_task_started
                && subtype == "task_started"
                && let Some(task_id) = event["task_id"].as_str()
                && let Ok(mut rows) = self.rows.lock()
                && let Some(row) = rows.get_mut(task_id)
            {
                // Simulates TaskStop landing once task_started is on the
                // wire, during the settle window before the monitor starts.
                row.killed = true;
            }
            if let Ok(mut ordered) = self.ordered.lock() {
                ordered.push(format!("event:{subtype}"));
            }
            if let Ok(mut events) = self.events.lock() {
                events.push((session_id.to_owned(), event));
            }
        }

        fn push_post_event(&self, session_id: &str, event: Value) {
            if let Ok(mut events) = self.post_events.lock() {
                events.push((session_id.to_owned(), event));
            }
        }

        fn emit_foreground_task_frame(&self, session_id: &str, event: Value) {
            self.push_event(session_id, event);
        }

        fn live_tasks(&self, session_id: &str) -> Value {
            let Ok(rows) = self.rows.lock() else {
                return json!([]);
            };
            let mut tasks: Vec<(String, String)> = rows
                .iter()
                .filter(|(_, row)| row.session_id == session_id)
                .map(|(id, row)| (id.clone(), row.description.clone()))
                .collect();
            tasks.sort();
            Value::Array(
                tasks
                    .into_iter()
                    .map(|(id, description)| {
                        json!({
                            "task_id": id,
                            "task_type": "local_bash",
                            "description": description,
                        })
                    })
                    .collect(),
            )
        }

        fn register_converted_task_row(&self, task: BashConvertedTaskRow) {
            if let Ok(mut rows) = self.rows.lock() {
                rows.insert(
                    task.id.clone(),
                    MockConvertedRow {
                        session_id: task.session_id,
                        description: task.description,
                        killed: false,
                        monitored: false,
                    },
                );
            }
            if let Ok(mut ordered) = self.ordered.lock() {
                ordered.push(format!("row:{}", task.id));
            }
        }

        fn abandon_converted_task(&self, task_id: &str) {
            if let Ok(mut rows) = self.rows.lock() {
                rows.remove(task_id);
            }
            if let Ok(mut ordered) = self.ordered.lock() {
                ordered.push(format!("abandon:{task_id}"));
            }
        }

        fn start_converted_task(&self, task: BashConvertedTask) -> MonitorDone {
            let killed = self
                .rows
                .lock()
                .ok()
                .and_then(|mut rows| {
                    rows.get_mut(&task.id).map(|row| {
                        row.monitored = true;
                        row.killed
                    })
                })
                .unwrap_or(false);
            if let Ok(mut ordered) = self.ordered.lock() {
                if killed {
                    ordered.push(format!("start:{}:killed", task.id));
                } else {
                    ordered.push(format!("start:{}", task.id));
                }
            }
            if self.stall_monitor {
                // The monitor starts but never marks its handle done: the
                // conversion's bounded wait must still return.
                let BashConvertedTask { mut child, .. } = task;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return MonitorDone::new();
            }
            let id = task.id.clone();
            let ordered = Arc::clone(&self.ordered);
            let done = MonitorDone::new();
            let monitor_done = done.clone();
            std::thread::spawn(move || {
                let BashConvertedTask { mut child, reader_done, .. } = task;
                let _ = child.wait();
                while !reader_done.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                // This short delay keeps the completed conversion's ordering
                // deterministic: the monitor marks done a few milliseconds
                // into production's 200 ms wait budget. The budget itself is
                // pinned by `a_completed_conversion_waits_for_the_monitor_to_finish`
                // with a stalled monitor.
                std::thread::sleep(Duration::from_millis(5));
                if let Ok(mut ordered) = ordered.lock() {
                    ordered.push(format!("monitor-done:{id}"));
                }
                monitor_done.mark_done();
            });
            done
        }

        fn outstanding_completions_add(&self) {
            if let Ok(mut ordered) = self.ordered.lock() {
                ordered.push("completions".to_owned());
            }
        }

        fn begin_edit_diff(
            &self,
            _command: &str,
            _prompt_shell: bool,
        ) -> Box<dyn BashEditDiffGuard> {
            Box::new(NoEditDiff)
        }
    }

    /// The edit-diff guard a dev-disabled snapshot answers with.
    struct NoEditDiff;

    impl BashEditDiffGuard for NoEditDiff {
        fn finish(self: Box<Self>) -> Option<Value> {
            None
        }
    }

    /// The reference's natural-exit mapping (`sde.#b`): a real code passes
    /// through, SIGTERM reports 144 and every other signal 1.
    #[test]
    fn a_signal_killed_shell_takes_the_reference_exit_code() {
        fn killed(signal: &str) -> i32 {
            let status = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("kill -{signal} $$"))
                .status()
                .expect("spawn sh");
            shell_exit_code(&status)
        }
        assert_eq!(killed("TERM"), 144);
        assert_eq!(killed("KILL"), 1);
        assert_eq!(killed("INT"), 1);
        assert_eq!(killed("HUP"), 1);
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 42"])
            .status()
            .expect("spawn sh");
        assert_eq!(shell_exit_code(&status), 42);
    }

    /// The snapshot's Functions/Options/Aliases sections exist only when an
    /// rc file does (measured 2026-12-10 on 2.1.280): with none the snapshot
    /// must not carry the creation shell's defaults, and a non-zsh shell
    /// writes only the one `shopt -s expand_aliases` line.
    #[test]
    fn the_snapshot_sections_are_written_only_when_an_rc_file_exists() {
        let host = MockBashHost::new(Path::new("/tmp"), "snapshot");
        let snapshot = Path::new("/tmp/hp-snapshot-text.sh");
        let rc = Path::new("/home/operator/.zshrc");
        let zsh_with_rc = snapshot_creation_script(
            "zsh",
            snapshot,
            Some(rc),
            Path::new("/tmp/hp-home/.local/bin/claude"),
            &host,
        );
        assert!(zsh_with_rc.contains("echo \"# Functions\""));
        assert!(zsh_with_rc.contains("echo \"# Shell Options\""));
        assert!(zsh_with_rc.contains("echo \"# Aliases\""));
        let zsh_without_rc = snapshot_creation_script(
            "zsh",
            snapshot,
            None,
            Path::new("/tmp/hp-home/.local/bin/claude"),
            &host,
        );
        assert!(!zsh_without_rc.contains("# Functions"));
        assert!(!zsh_without_rc.contains("setopt"));
        assert!(!zsh_without_rc.contains("shopt"));
        let bash_without_rc = snapshot_creation_script(
            "bash",
            snapshot,
            None,
            Path::new("/tmp/hp-home/.local/bin/claude"),
            &host,
        );
        assert!(!bash_without_rc.contains("# Shopt"));
        assert!(bash_without_rc.contains("echo \"shopt -s expand_aliases\" >> \"$SNAPSHOT_FILE\""));
    }

    /// The snapshot-creation login shell runs in the session's directory, not
    /// the server's launch directory (hard rule 14).
    #[test]
    fn the_snapshot_shell_runs_in_the_session_cwd() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-cwd-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let mut host = MockBashHost::new(&root, "snapshot");
        host.config_dir = Some(root.clone());
        let _ = create_snapshot(Path::new("/nonexistent/bash"), &host);
        let spawned = host.spawned_cwds.lock().expect("spawn record").clone();
        assert_eq!(spawned, vec![root.clone()]);
        assert_ne!(std::env::current_dir().expect("process cwd"), root);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Writes an executable fake shell that runs the creation script passed
    /// as `$3` and then runs `tail`.
    fn fake_snapshot_shell(root: &Path, name: &str, tail: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join(name);
        let body = format!("#!/bin/sh\n/bin/sh -c \"$3\"\n{tail}\n");
        std::fs::write(&path, body).expect("fake shell");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("fake shell executable");
        path
    }

    /// A healthy snapshot creation writes the file under the config dir's
    /// `shell-snapshots` directory and registers it for cleanup.
    #[test]
    fn a_healthy_snapshot_creation_is_registered() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-ok-{}", Uuid::new_v4()));
        let home = root.join("home");
        let config_dir = root.join("config");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&config_dir).expect("config");
        let mut host = MockBashHost::new(&root, "snapshot-ok");
        host.home = Some(home);
        host.config_dir = Some(config_dir.clone());
        let shell = fake_snapshot_shell(&root, "ok-bash", "");
        let snapshot = create_snapshot(&shell, &host).expect("a snapshot");
        assert!(snapshot.is_file());
        let snapshots_dir = config_dir.join("shell-snapshots");
        assert_eq!(snapshot.parent(), Some(snapshots_dir.as_path()));
        assert_eq!(host.snapshot_cleanups.lock().expect("cleanups").clone(), vec![snapshot]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A snapshot creation that exits non-zero (137 included) or is
    /// interrupted leaves no file behind and registers no cleanup.
    #[test]
    fn a_failed_snapshot_creation_leaves_no_file_or_cleanup() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-fail-{}", Uuid::new_v4()));
        let home = root.join("home");
        let config_dir = root.join("config");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&config_dir).expect("config");
        let snapshots_dir = config_dir.join("shell-snapshots");
        let marker = root.join("partial-seen");
        let tail = format!(
            "if ls '{}'/*.sh >/dev/null 2>&1; then touch '{}'; fi\nexit 137",
            snapshots_dir.display(),
            marker.display()
        );
        let shell = fake_snapshot_shell(&root, "fail-bash", &tail);
        let mut host = MockBashHost::new(&root, "snapshot-fail");
        host.home = Some(home.clone());
        host.config_dir = Some(config_dir.clone());
        assert_eq!(create_snapshot(&shell, &host), None);
        assert!(marker.exists(), "the script wrote a partial snapshot before failing");
        assert_eq!(
            std::fs::read_dir(&snapshots_dir).expect("snapshot dir").count(),
            0,
            "the partial snapshot is removed"
        );
        assert!(host.snapshot_cleanups.lock().expect("cleanups").is_empty());

        // An interrupt of the creation reports code 137 through the same
        // rejection and removes the partial snapshot the shell had already
        // written. The fake shell writes the snapshot, touches the marker
        // and sleeps; the interrupt is raised only once the marker exists, so
        // the test proves removal of a real partial file.
        let interrupted_marker = root.join("partial-written");
        let interrupted_tail = format!("touch '{}'\nsleep 5", interrupted_marker.display());
        let interrupted_shell = fake_snapshot_shell(&root, "slow-bash", &interrupted_tail);
        let mut interrupted_host = MockBashHost::new(&root, "snapshot-interrupted");
        interrupted_host.home = Some(home);
        interrupted_host.config_dir = Some(config_dir);
        let outcome = std::thread::scope(|scope| {
            let creation = scope.spawn(|| create_snapshot(&interrupted_shell, &interrupted_host));
            // create_snapshot gives the shell 10 s to run the creation script
            // (timeout_ms 10_000), so the marker can legitimately land beyond
            // 5 s on a loaded machine. Wait on the marker or the creation
            // finishing; the 30 s ceiling bounds polling only, create_snapshot's
            // own 10 s timeout bounds the creation thread, and nextest's timeout
            // is the outer stop.
            let deadline = Instant::now() + Duration::from_secs(30);
            while !interrupted_marker.exists()
                && !creation.is_finished()
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                interrupted_marker.exists(),
                "the shell wrote the snapshot and marker before the interrupt"
            );
            assert!(
                !creation.is_finished(),
                "the creation is still running when the interrupt is raised"
            );
            *interrupted_host.interrupt_after.lock().expect("interrupt_after") =
                Some(Duration::ZERO);
            creation.join().expect("creation thread")
        });
        assert_eq!(outcome, None);
        assert!(interrupted_marker.exists(), "the marker proved a partial snapshot existed");
        assert!(interrupted_host.snapshot_cleanups.lock().expect("cleanups").is_empty());
        assert_eq!(
            std::fs::read_dir(&snapshots_dir).expect("snapshot dir").count(),
            0,
            "an interrupted creation removes the partial snapshot"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A missing home directory fails snapshot creation rather than
    /// embedding a relative fallback CLI binary path.
    #[test]
    fn a_missing_home_directory_creates_no_snapshot() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-nohome-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let mut host = MockBashHost::new(&root, "snapshot-nohome");
        host.home = None;
        host.config_dir = Some(root.clone());
        assert_eq!(create_snapshot(Path::new("/bin/bash"), &host), None);
        assert!(host.spawned_cwds.lock().expect("spawn record").is_empty());
        assert!(host.spawned_scripts.lock().expect("spawn record").is_empty());
        assert!(host.snapshot_cleanups.lock().expect("cleanups").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A known home derives the absolute `<home>/.local/bin/claude` the
    /// creation script and the snapshot embeds.
    #[test]
    fn a_healthy_home_snapshot_embeds_the_absolute_fallback_binary() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-home-{}", Uuid::new_v4()));
        let home = root.join("home");
        let config_dir = root.join("config");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&config_dir).expect("config");
        let mut healthy = MockBashHost::new(&root, "snapshot-home");
        healthy.home = Some(home.clone());
        healthy.config_dir = Some(config_dir);
        let shell = fake_snapshot_shell(&root, "home-bash", "");
        let snapshot = create_snapshot(&shell, &healthy).expect("a snapshot");
        let expected = home.join(".local/bin/claude").to_string_lossy().into_owned();
        let scripts = healthy.spawned_scripts.lock().expect("spawn record").clone();
        assert_eq!(scripts.len(), 1, "the healthy creation runs one spawn");
        assert!(
            scripts[0].contains(&expected),
            "the creation script embeds the absolute fallback binary {expected}: {}",
            scripts[0]
        );
        let content = std::fs::read_to_string(&snapshot).expect("snapshot file");
        assert!(
            content.contains(&expected),
            "the snapshot embeds the absolute fallback binary {expected}: {content}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Concurrent `snapshot_for` calls for one (shell, session) key share a
    /// single creation; distinct sessions create their own snapshots.
    #[test]
    fn concurrent_snapshot_creations_serialize_per_session() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-cache-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("snapshot-cache-{}", Uuid::new_v4());
        let mut host = MockBashHost::new(&root, &session_id);
        host.config_dir = Some(root.clone());
        host.spawn_delay = Duration::from_millis(100);
        let shell = Path::new("/nonexistent/bash");
        std::thread::scope(|scope| {
            let first = scope.spawn(|| snapshot_for(shell, &session_id, &host));
            let second = scope.spawn(|| snapshot_for(shell, &session_id, &host));
            assert_eq!(first.join().expect("first creation"), None);
            assert_eq!(second.join().expect("second creation"), None);
        });
        let spawned = host.spawned_cwds.lock().expect("spawn record").len();
        assert_eq!(spawned, 1, "one creation serves concurrent calls for the same key");
        let other_session = format!("snapshot-other-{}", Uuid::new_v4());
        assert_eq!(snapshot_for(shell, &other_session, &host), None);
        assert_eq!(
            host.spawned_cwds.lock().expect("spawn record").len(),
            2,
            "another session creates its own snapshot"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two concurrent `snapshot_for` calls for one key share a single
    /// successful creation: both receive the same snapshot path.
    #[test]
    fn concurrent_snapshot_creations_share_one_successful_snapshot() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-share-{}", Uuid::new_v4()));
        let home = root.join("home");
        let config_dir = root.join("config");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&config_dir).expect("config");
        let session_id = format!("snapshot-share-{}", Uuid::new_v4());
        let mut host = MockBashHost::new(&root, &session_id);
        host.home = Some(home);
        host.config_dir = Some(config_dir.clone());
        host.spawn_delay = Duration::from_millis(100);
        let shell = fake_snapshot_shell(&root, "share-bash", "");
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| snapshot_for(&shell, &session_id, &host));
            let second = scope.spawn(|| snapshot_for(&shell, &session_id, &host));
            (first.join().expect("first creation"), second.join().expect("second creation"))
        });
        assert!(first.is_some(), "the shared creation succeeds");
        assert_eq!(first, second, "both callers receive the same snapshot path");
        let snapshot = first.expect("the shared snapshot");
        let snapshots_dir = config_dir.join("shell-snapshots");
        assert_eq!(snapshot.parent(), Some(snapshots_dir.as_path()));
        assert_eq!(
            host.spawned_cwds.lock().expect("spawn record").len(),
            1,
            "one creation serves both concurrent callers for the same key"
        );
        assert_eq!(
            host.snapshot_cleanups.lock().expect("cleanups").clone(),
            vec![snapshot],
            "the shared snapshot is registered once"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Concurrent `snapshot_for` calls for different sessions run
    /// independently: both complete and spawn their own creation.
    #[test]
    fn concurrent_snapshot_creations_for_different_sessions_run_independently() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-parallel-{}", Uuid::new_v4()));
        let home = root.join("home");
        let config_dir = root.join("config");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&config_dir).expect("config");
        let mut host = MockBashHost::new(&root, "snapshot-parallel");
        host.home = Some(home);
        host.config_dir = Some(config_dir);
        host.spawn_rendezvous = Some(Arc::new(SpawnRendezvous::new(2)));
        let shell = fake_snapshot_shell(&root, "parallel-bash", "");
        let first_session = format!("parallel-a-{}", Uuid::new_v4());
        let second_session = format!("parallel-b-{}", Uuid::new_v4());
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| snapshot_for(&shell, &first_session, &host));
            let second = scope.spawn(|| snapshot_for(&shell, &second_session, &host));
            (first.join().expect("first session"), second.join().expect("second session"))
        });
        assert!(first.is_some(), "the first session creates its snapshot");
        assert!(second.is_some(), "the second session creates its snapshot");
        assert_ne!(first, second, "each session gets its own snapshot path");
        assert_eq!(
            host.spawned_cwds.lock().expect("spawn record").len(),
            2,
            "each session runs its own creation"
        );
        assert!(
            host.spawn_max_active.load(Ordering::SeqCst) >= 2,
            "the two creations overlap rather than serializing on one lock"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A snapshot creation that unwinds inside `create_snapshot` unwinds
    /// through `snapshot_for`'s guard: the panic reaches the caller, the
    /// slot ends `Ready(None)` rather than stuck `Creating`, and a waiter
    /// call for that key returns `None` within the bound. The waiter is not
    /// observed parked before the guard drops; the guard's notification is
    /// pinned by `dropping_the_snapshot_creation_guard_wakes_every_parked_waiter`.
    #[test]
    fn a_panicking_snapshot_creation_unwinds_the_guard_and_fails_the_slot() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-panic-{}", Uuid::new_v4()));
        let home = root.join("home");
        let config_dir = root.join("config");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&config_dir).expect("config");
        let session_id = format!("snapshot-panic-{}", Uuid::new_v4());
        let mut host = MockBashHost::new(&root, &session_id);
        host.home = Some(home);
        host.config_dir = Some(config_dir);
        host.panic_on_spawn = true;
        // The creator's spawn signals `entered` and waits on `release`, so
        // the waiter thread starts while the creation is still in flight,
        // but its arrival at `snapshot_for` is not observed here. The waits
        // are bounded so a missing home fails the main thread's
        // `recv_timeout` instead of hanging the suite, and the waiter runs as
        // a detached thread so a regression fails the test rather than the
        // scope join.
        let (entered_sender, entered_receiver) = std::sync::mpsc::channel();
        let (release_sender, release_receiver) = std::sync::mpsc::channel();
        host.spawn_entered = Some(entered_sender);
        host.spawn_release = Some(Mutex::new(release_receiver));
        let host = Arc::new(host);
        let shell = PathBuf::from("/nonexistent/panic-bash");
        let cache = snapshots();
        let key = (shell.clone(), session_id.clone());
        let (creator_sender, creator_receiver) = std::sync::mpsc::channel();
        let creator_host = Arc::clone(&host);
        let creator_shell = shell.clone();
        let creator_session = session_id.clone();
        std::thread::spawn(move || {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                snapshot_for(&creator_shell, &creator_session, creator_host.as_ref())
            }))
            .is_err();
            let _ = creator_sender.send(panicked);
        });
        entered_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("the guarded snapshot creation reaches its spawn");
        let (waiter_sender, waiter_receiver) = std::sync::mpsc::channel();
        let (waiter_started_sender, waiter_started_receiver) = std::sync::mpsc::channel();
        let waiter_host = Arc::clone(&host);
        let waiter_shell = shell.clone();
        let waiter_session = session_id.clone();
        std::thread::spawn(move || {
            let _ = waiter_started_sender.send(());
            let answer = snapshot_for(&waiter_shell, &waiter_session, waiter_host.as_ref());
            let _ = waiter_sender.send(answer);
        });
        waiter_started_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("the waiter thread starts before the creator is released");
        let _ = release_sender.send(());
        assert!(
            creator_receiver
                .recv_timeout(Duration::from_secs(2))
                .expect("the guarded snapshot creation panicked"),
            "the spawn panic unwinds the snapshot creation"
        );
        let answer = waiter_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("the waiter returns None within the bound");
        assert_eq!(answer, None);
        assert!(
            matches!(cache.slots.lock().expect("slots").get(&key), Some(SnapshotSlot::Ready(None))),
            "the guard releases the creating slot as a failed creation"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Dropping a `SnapshotCreationGuard` sets its slot to a failed creation
    /// and wakes every waiter parked on the cache's condvar: two waiters on
    /// the same key both observe `Ready(None)`, pinning `notify_all`.
    #[test]
    fn dropping_the_snapshot_creation_guard_wakes_every_parked_waiter() {
        let cache = Arc::new(SnapshotCache::new());
        let key = (PathBuf::from("/nonexistent/guard-bash"), format!("guard-{}", Uuid::new_v4()));
        cache.slots.lock().expect("slots").insert(key.clone(), SnapshotSlot::Creating);
        let (parked_sender, parked_receiver) = std::sync::mpsc::channel();
        let (result_sender, result_receiver) = std::sync::mpsc::channel();
        for _ in 0..2 {
            let waiter_cache = Arc::clone(&cache);
            let waiter_key = key.clone();
            let parked_sender = parked_sender.clone();
            let result_sender = result_sender.clone();
            std::thread::spawn(move || {
                let answer = (|| -> Option<Option<PathBuf>> {
                    let mut slots = waiter_cache.slots.lock().ok()?;
                    if !matches!(slots.get(&waiter_key), Some(SnapshotSlot::Creating)) {
                        return None;
                    }
                    // Signal while still holding the slots lock: the guard's
                    // drop cannot lock `slots` until this waiter has entered
                    // `wait` and released it, so the notification cannot run
                    // before the waiter is parked.
                    let _ = parked_sender.send(());
                    loop {
                        match slots.get(&waiter_key) {
                            Some(SnapshotSlot::Ready(snapshot)) => return Some(snapshot.clone()),
                            Some(SnapshotSlot::Creating) => {
                                slots = waiter_cache.ready.wait(slots).ok()?;
                            }
                            None => return None,
                        }
                    }
                })();
                let _ = result_sender.send(answer);
            });
        }
        for _ in 0..2 {
            parked_receiver
                .recv_timeout(Duration::from_secs(2))
                .expect("each waiter holds the slots lock before parking");
        }
        // Taking the lock confirms both waiters reached `wait`: each holds
        // the slots lock from its signal until `wait` atomically releases it.
        {
            let slots = cache.slots.lock().expect("slots");
            assert!(
                matches!(slots.get(&key), Some(SnapshotSlot::Creating)),
                "both waiters park while the slot is creating"
            );
        }
        let guard = SnapshotCreationGuard { cache: cache.as_ref(), key: &key, finished: false };
        drop(guard);
        let answers: Vec<_> = (0..2)
            .map(|_| {
                result_receiver
                    .recv_timeout(Duration::from_secs(2))
                    .expect("the guard drop wakes every parked waiter")
            })
            .collect();
        assert_eq!(
            answers,
            vec![Some(None), Some(None)],
            "every waiter observes the failed creation slot"
        );
        assert!(
            matches!(cache.slots.lock().expect("slots").get(&key), Some(SnapshotSlot::Ready(None))),
            "the guard drop records the failed creation"
        );
    }

    /// Dropping a finished `SnapshotCreationGuard` leaves the slot alone: a
    /// `Ready(Some(path))` slot stays intact instead of being overwritten
    /// with a failed creation.
    #[test]
    fn dropping_a_finished_snapshot_creation_guard_keeps_the_ready_slot() {
        let cache = SnapshotCache::new();
        let key = (
            PathBuf::from("/nonexistent/guard-finished-bash"),
            format!("guard-finished-{}", Uuid::new_v4()),
        );
        let snapshot = PathBuf::from("/nonexistent/snapshot-ready.sh");
        cache
            .slots
            .lock()
            .expect("slots")
            .insert(key.clone(), SnapshotSlot::Ready(Some(snapshot.clone())));
        let guard = SnapshotCreationGuard { cache: &cache, key: &key, finished: true };
        drop(guard);
        match cache.slots.lock().expect("slots").get(&key) {
            Some(SnapshotSlot::Ready(Some(kept))) => {
                assert_eq!(kept, &snapshot, "the finished guard keeps the ready snapshot");
            }
            Some(SnapshotSlot::Ready(None)) => {
                panic!("the finished guard overwrote the ready snapshot with a failure");
            }
            Some(SnapshotSlot::Creating) => {
                panic!("the finished guard reset the ready slot to creating");
            }
            None => panic!("the finished guard removed the ready slot"),
        }
    }

    /// Two sessions with distinct shells and config dirs source their own
    /// snapshots: each invocation names the snapshot its own host created.
    #[test]
    fn shell_invocation_sources_each_sessions_own_snapshot() {
        let root = std::env::temp_dir().join(format!("hp-snapshot-wire-{}", Uuid::new_v4()));
        let first_root = root.join("first");
        let second_root = root.join("second");
        for dir in [&first_root, &second_root] {
            std::fs::create_dir_all(dir.join("home")).expect("home");
            std::fs::create_dir_all(dir.join("config")).expect("config");
        }
        let mut first_host = MockBashHost::new(&first_root, "wire-first");
        first_host.home = Some(first_root.join("home"));
        first_host.config_dir = Some(first_root.join("config"));
        let mut second_host = MockBashHost::new(&second_root, "wire-second");
        second_host.home = Some(second_root.join("home"));
        second_host.config_dir = Some(second_root.join("config"));
        let first_shell = fake_snapshot_shell(&first_root, "wire-bash-a", "");
        let second_shell = fake_snapshot_shell(&second_root, "wire-bash-b", "");
        let first_invocation =
            shell_invocation(&first_shell, "echo hi", false, "wire-first", &first_host);
        let second_invocation =
            shell_invocation(&second_shell, "echo hi", false, "wire-second", &second_host);
        let first_snapshot = first_host
            .snapshot_cleanups
            .lock()
            .expect("cleanups")
            .first()
            .cloned()
            .expect("the first session's snapshot");
        let second_snapshot = second_host
            .snapshot_cleanups
            .lock()
            .expect("cleanups")
            .first()
            .cloned()
            .expect("the second session's snapshot");
        assert_ne!(first_snapshot, second_snapshot, "each session has its own snapshot path");
        let first_text = first_snapshot.to_string_lossy().into_owned();
        let second_text = second_snapshot.to_string_lossy().into_owned();
        assert!(
            first_invocation
                .script
                .contains(&format!("source {} 2>/dev/null", shell_quote(&first_text))),
            "{}",
            first_invocation.script
        );
        assert!(
            second_invocation
                .script
                .contains(&format!("source {} 2>/dev/null", shell_quote(&second_text))),
            "{}",
            second_invocation.script
        );
        assert!(
            !first_invocation.script.contains(&second_text),
            "the first session does not source the second session's snapshot"
        );
        assert!(!first_invocation.login && !second_invocation.login);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `select_shell` reads the host's environment per call: no process-global
    /// cache lets one session's shell stand in for another's.
    #[test]
    fn select_shell_reads_each_hosts_environment() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("hp-shell-select-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let first_override = root.join("my-bash");
        let second_override = root.join("my-zsh");
        for shell in [&first_override, &second_override] {
            std::fs::write(shell, "#!/bin/sh\n").expect("shell stub");
            std::fs::set_permissions(shell, std::fs::Permissions::from_mode(0o755))
                .expect("shell executable");
        }
        let first_host = MockBashHost::with_env(
            &root,
            "select-first",
            &[("CLAUDE_CODE_SHELL", first_override.to_str().expect("utf8"))],
        );
        let second_host = MockBashHost::with_env(
            &root,
            "select-second",
            &[("CLAUDE_CODE_SHELL", second_override.to_str().expect("utf8"))],
        );
        assert_eq!(select_shell(&first_host).expect("first host"), first_override);
        assert_eq!(select_shell(&second_host).expect("second host"), second_override);
        assert_eq!(select_shell(&first_host).expect("first host again"), first_override);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The GitHub rate-limit hint's one-minute throttle is per session.
    #[test]
    fn gh_rate_limit_hint_throttles_each_session_separately() {
        let limited = "API rate limit exceeded for user";
        let first = format!("gh-hint-{}", Uuid::new_v4());
        let second = format!("gh-hint-{}", Uuid::new_v4());
        assert!(gh_rate_limit_hint(&first, "gh pr list", limited).is_some());
        assert!(
            gh_rate_limit_hint(&first, "gh pr list", limited).is_none(),
            "the same session is throttled"
        );
        assert!(
            gh_rate_limit_hint(&second, "gh pr list", limited).is_some(),
            "another session is not throttled"
        );
        assert!(gh_rate_limit_hint(&first, "echo hi", limited).is_none(), "not a gh command");
    }

    /// `eo`: bare only for the safe class, `''` for an empty value, and an
    /// embedded single quote closed and reopened.
    #[test]
    fn eo_quotes_only_what_the_shell_cannot_carry_bare() {
        assert_eq!(eo_quote("/usr/bin:/bin:/opt/homebrew/bin"), "/usr/bin:/bin:/opt/homebrew/bin");
        assert_eq!(eo_quote("a@b+c,d=e-f.g_h"), "a@b+c,d=e-f.g_h");
        assert_eq!(eo_quote(""), "''");
        assert_eq!(eo_quote("/tmp/hp dir"), "'/tmp/hp dir'");
        assert_eq!(eo_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(eo_quote("$HOME"), "'$HOME'");
    }

    /// `aNt`: each stream trimmed, stdout first, stderr behind a marker. The
    /// Bash tool's failure path hands the merged output over as stderr with
    /// stdout empty, so the marker leads (measured 2026-11-26).
    #[test]
    fn a_prompt_shell_failure_joins_its_streams_like_ant() {
        let sentence = |stdout: &str, stderr: &str| {
            BashPromptShellFailure::Shell { stdout: stdout.to_owned(), stderr: stderr.to_owned() }
                .sentence("```!\ncmd\n```")
        };
        assert_eq!(
            sentence("", "out\nerr"),
            "Shell command failed for pattern \"```!\ncmd\n```\": [stderr]\nout\nerr"
        );
        // An empty block keeps the sentence's trailing space.
        assert_eq!(sentence("", "  \n"), "Shell command failed for pattern \"```!\ncmd\n```\": ");
        assert_eq!(
            sentence("out\n", "err\n"),
            "Shell command failed for pattern \"```!\ncmd\n```\": out\n[stderr]\nerr"
        );
        assert_eq!(
            BashPromptShellFailure::Unstarted { message: "No suitable shell found.".to_owned() }
                .sentence("```!\ncmd\n```"),
            "[Error]\nNo suitable shell found."
        );
    }

    #[test]
    fn a_commit_line_parses_like_mk() {
        assert_eq!(
            commit_line("[main (root-commit) abc1234] base"),
            Some((Some("main".to_owned()), "abc1234".to_owned()))
        );
        assert_eq!(
            commit_line("[feat/x abc1234] msg"),
            Some((Some("feat/x".to_owned()), "abc1234".to_owned()))
        );
        // Detached HEAD carries no branch; a four-character sha is enough.
        assert_eq!(commit_line("[detached HEAD abc1] msg"), Some((None, "abc1".to_owned())));
        // Upper-case hex, a leading space, and a non-MK marker are refused.
        assert_eq!(commit_line("[main ABC1234] msg"), None);
        assert_eq!(commit_line(" [main abc1234] msg"), None);
        assert_eq!(commit_line("[main (merge) abc1234] msg"), None);
        // `fx` turns a carriage return and a column move into line breaks and
        // removes erase-line sequences, so a progress-led line still parses.
        assert_eq!(
            commit_line("progress\r[main abc1234] msg"),
            Some((Some("main".to_owned()), "abc1234".to_owned()))
        );
        assert_eq!(
            commit_line("remote: 50%\x1b[K\x1b[1G[main abc1234] msg"),
            Some((Some("main".to_owned()), "abc1234".to_owned()))
        );
    }

    #[test]
    fn a_shell_prefix_wraps_the_whole_script() {
        // The prefix is the command the shell runs and the script is its one
        // argument; a prefix with flags splits at its last " -".
        let host = MockBashHost::new(Path::new("/tmp"), "prefix");
        let script = "eval 'echo hi'\n".to_owned();
        assert_eq!(apply_shell_prefix(None, script.clone(), &host), script);
        assert_eq!(
            apply_shell_prefix(Some("1"), script.clone(), &host),
            "1 'eval '\\''echo hi'\\'''\n"
        );
        assert_eq!(
            apply_shell_prefix(Some("sudo -u x -"), "echo hi\n".to_owned(), &host),
            "'sudo -u x' - 'echo hi'\n"
        );
        assert_eq!(
            apply_shell_prefix(Some(" -x"), "echo hi\n".to_owned(), &host),
            "' -x' 'echo hi'\n"
        );
        // A dash-led prefix stays an unquoted word, so zsh sees the command
        // line as its own option string (measured, hp-shell-prefix-option-probe).
        assert_eq!(apply_shell_prefix(Some("-x"), "echo hi\n".to_owned(), &host), "-x 'echo hi'\n");
        assert_eq!(
            apply_shell_prefix(Some("-a -b"), "echo hi\n".to_owned(), &host),
            "-a -b 'echo hi'\n"
        );
        assert_eq!(apply_shell_prefix(Some("-"), "echo hi\n".to_owned(), &host), "- 'echo hi'\n");
        assert_eq!(
            apply_shell_prefix(Some("- -x"), "echo hi\n".to_owned(), &host),
            "- -x 'echo hi'\n"
        );
    }

    /// The reference's pre-eval guards (`VAn`/`YAn`): the shell option guard
    /// turns off extglob and bare glob qualifiers so a parenthesised argument
    /// is not expanded as a glob, and the unsetenv guard removes any alias or
    /// function of that name before the command runs.
    #[test]
    fn shell_option_guards_ride_the_script_before_eval() {
        const UNSETENV_GUARD: &str = r"{ \builtin unalias -- 'unsetenv'; \builtin unset -f -- 'unsetenv'; } >/dev/null 2>&1 || true";
        let host = MockBashHost::new(Path::new("/tmp"), "guard");

        let bash =
            shell_invocation(Path::new("/nonexistent/bash"), "echo hi", false, "guard", &host);
        assert!(
            bash.script.ends_with(&format!(
                "shopt -u extglob 2>/dev/null || true\n{UNSETENV_GUARD}\neval 'echo hi'\n"
            )),
            "{}",
            bash.script
        );

        let zsh = shell_invocation(Path::new("/nonexistent/zsh"), "echo hi", false, "guard", &host);
        assert!(
            zsh.script.ends_with(&format!(
                "setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL 2>/dev/null || true\n{UNSETENV_GUARD}\neval 'echo hi'\n"
            )),
            "{}",
            zsh.script
        );

        let sh = shell_invocation(Path::new("/nonexistent/sh"), "echo hi", false, "guard", &host);
        assert!(
            sh.script.ends_with(&format!("{UNSETENV_GUARD}\neval 'echo hi'\n")),
            "{}",
            sh.script
        );
        assert!(!sh.script.contains("shopt -u extglob"), "{}", sh.script);
        assert!(!sh.script.contains("NO_EXTENDED_GLOB"), "{}", sh.script);

        let prefixed_host = MockBashHost::with_shell_prefix(Path::new("/tmp"), "guard", "1");
        let prefixed = shell_invocation(
            Path::new("/nonexistent/bash"),
            "echo hi",
            false,
            "guard",
            &prefixed_host,
        );
        assert!(
            prefixed.script.contains(
                "{ shopt -u extglob || setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL; } >/dev/null 2>&1 || true"
            ),
            "{}",
            prefixed.script
        );
        assert!(!prefixed.script.contains("shopt -u extglob 2>/dev/null"), "{}", prefixed.script);
        assert!(prefixed.script.contains(r"\builtin unalias --"), "{}", prefixed.script);
    }

    /// `kYr`: only the first simple command decides, and a bare `sleep` is
    /// what the model is expected to wait out (measured 2026-11-26: a `sleep`
    /// block fails at its timeout, a `sh -c '...'` block moves to the
    /// background).
    #[test]
    fn a_bare_sleep_is_not_auto_backgrounded() {
        assert!(!auto_background_candidate("sleep 5"));
        assert!(!auto_background_candidate("sleep 5 && echo done"));
        assert!(auto_background_candidate("sh -c 'sleep 5'"));
        assert!(auto_background_candidate("echo hi; sleep 5"));
        assert!(auto_background_candidate(""));
    }

    /// `u8t`: the cap is `max(value, 2000)` and only applies to a main-agent
    /// call that may auto-background. Measured 2026-11-27 against 2.1.280: the
    /// main-agent cases capped, the subagent and non-backgroundable cases kept
    /// the requested timeout, and an absent variable left it alone.
    #[test]
    fn a_main_agent_auto_backgroundable_call_caps_its_timeout() {
        let make_host = |value: Option<&str>| {
            let vars: Vec<(&str, &str)> = value
                .map(|value| vec![("CLAUDE_CODE_AUTO_BACKGROUND_TIMEOUT_MS", value)])
                .unwrap_or_default();
            MockBashHost::with_env(Path::new("/tmp"), "timeout", &vars)
        };
        let host = make_host(Some("3000"));
        assert_eq!(auto_background_timeout(10_000.0, true, true, &host), 3000.0);
        assert_eq!(auto_background_timeout(1000.0, true, true, &host), 1000.0);
        assert_eq!(auto_background_timeout(10_000.0, false, true, &host), 10_000.0);
        assert_eq!(auto_background_timeout(10_000.0, true, false, &host), 10_000.0);
        // The floor wins over a smaller variable.
        let host = make_host(Some("500"));
        assert_eq!(auto_background_timeout(10_000.0, true, true, &host), 2000.0);
        let host = make_host(Some("not-a-number"));
        assert_eq!(auto_background_timeout(10_000.0, true, true, &host), 10_000.0);
        let host = make_host(None);
        assert_eq!(auto_background_timeout(10_000.0, true, true, &host), 10_000.0);
    }

    /// `kvn` rounds, where the failure sentence truncates: 1500 ms is a 2s
    /// move-to-background notice and a `Command timed out after 1s` failure.
    #[test]
    fn a_background_notice_rounds_the_timeout_to_seconds() {
        assert_eq!(background_timeout_seconds(1500.0), 2);
        assert_eq!(background_timeout_seconds(1000.0), 1);
        assert_eq!(background_timeout_seconds(500.0), 1);
        assert_eq!(background_timeout_seconds(2400.0), 2);
    }

    /// `ht || default`: 0 and an absent value fall back to the default, while
    /// a negative or fractional timeout is truthy and stays as typed
    /// (measured 2026-12-16).
    #[test]
    fn a_timeout_keeps_negative_and_fractional_values() {
        let host = MockBashHost::new(Path::new("/tmp"), "timeout");
        let default = host.default_timeout_ms();
        assert_eq!(effective_timeout(&json!({"timeout": -5}), true, true, &host), -5.0);
        assert_eq!(effective_timeout(&json!({"timeout": 1.5}), true, true, &host), 1.5);
        assert_eq!(effective_timeout(&json!({"timeout": 1}), true, true, &host), 1.0);
        assert_eq!(effective_timeout(&json!({"timeout": 0}), true, true, &host), default);
        assert_eq!(effective_timeout(&json!({}), true, true, &host), default);
        assert_eq!(effective_timeout(&json!({"timeout": "100"}), true, true, &host), default);
    }

    /// `timedOutAfterMs` serializes a whole timeout as an integer and keeps a
    /// fractional or negative one as typed.
    #[test]
    fn the_timed_out_field_keeps_fractional_and_negative_values() {
        assert_eq!(timeout_ms_json(300.0), json!(300));
        assert_eq!(timeout_ms_json(-5.0), json!(-5));
        assert_eq!(timeout_ms_json(1.5), json!(1.5));
    }

    /// Runs one Bash call through the real tool body in a throwaway cwd.
    fn run_bash_timeout(input: &Value, host: &MockBashHost) -> BashOutcome {
        execute(input, "toolu_timeout", None, host)
    }

    /// A command whose timeout moved it to the background and that finishes
    /// inside the 2 s settle window reports the plain background launch with
    /// its own output: `true`/`echo hi` under a negative or fractional
    /// timeout; 0 takes the default and runs synchronously; a bare `sleep`
    /// under a 1 ms timeout keeps the timed-out failure.
    #[test]
    fn a_timeout_background_that_finishes_inside_the_window_reports_a_plain_launch() {
        let root = std::env::temp_dir().join(format!("hp-timeout-boundary-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("timeout-boundary-{}", Uuid::new_v4());
        let host = MockBashHost::new(&root, &session_id);

        let BashOutcome::Ok { block, tool_use_result, .. } =
            run_bash_timeout(&json!({"command": "true", "timeout": -5}), &host)
        else {
            panic!("a negative timeout backgrounds immediately");
        };
        let content = block["content"].as_str().expect("string content");
        assert!(content.starts_with("Command running in background with ID: "), "{content}");
        assert!(
            content.ends_with("To check interim output, use Read on that file path."),
            "{content}"
        );
        assert!(tool_use_result["backgroundTaskId"].is_string());
        assert!(tool_use_result["timedOutAfterMs"].is_null(), "{tool_use_result}");
        assert_eq!(tool_use_result["noOutputExpected"], false);

        let BashOutcome::Ok { block, tool_use_result, .. } =
            run_bash_timeout(&json!({"command": "echo hi", "timeout": -5}), &host)
        else {
            panic!("a negative timeout backgrounds immediately");
        };
        let content = block["content"].as_str().expect("string content");
        assert!(content.starts_with("hi\nCommand running in background with ID: "), "{content}");
        assert_eq!(tool_use_result["stdout"], "hi");
        assert!(tool_use_result["timedOutAfterMs"].is_null(), "{tool_use_result}");

        let BashOutcome::Ok { block, tool_use_result, .. } =
            run_bash_timeout(&json!({"command": "true", "timeout": 1.5}), &host)
        else {
            panic!("a fractional timeout backgrounds immediately");
        };
        let content = block["content"].as_str().expect("string content");
        assert!(content.starts_with("Command running in background with ID: "), "{content}");
        assert!(tool_use_result["timedOutAfterMs"].is_null(), "{tool_use_result}");

        let BashOutcome::Ok { block, .. } =
            run_bash_timeout(&json!({"command": "true", "timeout": 0}), &host)
        else {
            panic!("zero takes the default timeout and runs synchronously");
        };
        assert_eq!(block["content"], "(Bash completed with no output)");

        let BashOutcome::Failed { message } =
            run_bash_timeout(&json!({"command": "sleep 0.2", "timeout": 1}), &host)
        else {
            panic!("a bare sleep is not auto-backgrounded");
        };
        assert_eq!(message, "Exit code 143\nCommand timed out after 0s");

        let _ = std::fs::remove_dir_all(host.tasks_dir(&root, &session_id));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A command still running at the end of the 2 s settle window reports the
    /// timed-out notice, with `timedOutAfterMs` keeping the requested negative
    /// value.
    #[test]
    fn a_timeout_background_still_running_at_the_window_reports_the_timed_out_notice() {
        let root = std::env::temp_dir().join(format!("hp-timeout-window-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("timeout-window-{}", Uuid::new_v4());
        let host = MockBashHost::new(&root, &session_id);
        let BashOutcome::Ok { block, tool_use_result, .. } =
            run_bash_timeout(&json!({"command": "sh -c 'sleep 2.2'", "timeout": -5}), &host)
        else {
            panic!("the timed-out command moves to the background");
        };
        let content = block["content"].as_str().expect("string content");
        assert!(
            content.starts_with(
                "Command did not complete within its 1s timeout and was moved to the background (ID: "
            ),
            "{content}"
        );
        assert_eq!(tool_use_result["stdout"], "");
        assert_eq!(tool_use_result["timedOutAfterMs"], -5);
        assert!(tool_use_result["backgroundTaskId"].is_string());
        let _ = std::fs::remove_dir_all(host.tasks_dir(&root, &session_id));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A converted task's registry row exists before the first task frame is
    /// pushed, and a child that completed inside the settle window still
    /// reports its completed result after the monitor marks done. The short
    /// monitor delay pins this ordering only; the wait budget itself is
    /// pinned by `a_completed_conversion_waits_for_the_monitor_to_finish`.
    #[test]
    fn a_converted_task_registers_its_row_before_its_frames() {
        let root = std::env::temp_dir().join(format!("hp-converted-row-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("converted-row-{}", Uuid::new_v4());
        let host = MockBashHost::new(&root, &session_id);
        let BashOutcome::Ok { block, tool_use_result, .. } =
            run_bash_timeout(&json!({"command": "echo hi", "timeout": -5}), &host)
        else {
            panic!("a negative timeout backgrounds immediately");
        };
        let content = block["content"].as_str().expect("string content");
        assert!(content.starts_with("hi\nCommand running in background with ID: "), "{content}");
        assert_eq!(tool_use_result["stdout"], "hi");
        let events = host.events.lock().expect("events").clone();
        let changed = events
            .iter()
            .find(|(_, event)| event["subtype"] == "background_tasks_changed")
            .expect("a background_tasks_changed frame");
        assert_eq!(changed.1["tasks"][0]["task_id"], "btest0");
        let log = host.ordered.lock().expect("ordered").clone();
        assert_eq!(log.first().map(String::as_str), Some("row:btest0"));
        let position = |entry: &str| log.iter().position(|item| item == entry);
        assert!(position("row:btest0") < position("event:background_tasks_changed"), "{log:?}");
        assert!(position("event:background_tasks_changed") < position("event:task_started"));
        assert!(position("event:task_started") < position("completions"), "{log:?}");
        assert!(position("completions") < position("start:btest0"), "{log:?}");
        // The mock marks done 5 ms into production's 200 ms `wait_timeout`.
        // This proves ordering only; the wait budget is proven by
        // `a_completed_conversion_waits_for_the_monitor_to_finish` with a
        // stalled monitor that never marks done.
        let monitor_done = position("monitor-done:btest0")
            .expect("the completed conversion returned after the monitor marked done");
        assert!(position("start:btest0") < Some(monitor_done), "{log:?}");
        assert_eq!(log.last().map(String::as_str), Some("monitor-done:btest0"));
        let _ = std::fs::remove_dir_all(host.tasks_dir(&root, &session_id));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A completed conversion waits out the monitor's wait budget: with a
    /// monitor that never marks its handle done, `move_to_background` still
    /// returns, and only after the bounded wait rather than immediately.
    #[test]
    fn a_completed_conversion_waits_for_the_monitor_to_finish() {
        let root = std::env::temp_dir().join(format!("hp-converted-stall-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("converted-stall-{}", Uuid::new_v4());
        let mut host = MockBashHost::new(&root, &session_id);
        host.stall_monitor = true;
        let host = Arc::new(host);
        let worker_host = Arc::clone(&host);
        let worker_root = root.clone();
        let worker_session = session_id.clone();
        let (result_sender, result_receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let cwd_file = worker_root.join("cwd-stalled.txt");
            std::fs::write(&cwd_file, "/tmp\n").expect("cwd file");
            let child = Command::new("/bin/sh")
                .args(["-c", "echo hi"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .expect("child");
            let input = json!({"command": "echo hi"});
            let started = Instant::now();
            let outcome = move_to_background(
                BackgroundMove {
                    running: Backgrounded {
                        child,
                        sink: Arc::new(Mutex::new(CaptureSink::new())),
                        reader_done: Arc::new(AtomicBool::new(true)),
                        started: Instant::now(),
                    },
                    session_id: &worker_session,
                    cwd: &worker_root,
                    tool_use_id: "toolu_stalled",
                    is_main_agent: true,
                    input: &input,
                    command: "echo hi",
                    timeout_ms: 1000.0,
                    prompt_shell: false,
                    registered: false,
                    cwd_file,
                },
                worker_host.as_ref(),
            );
            let _ = result_sender.send((outcome, started.elapsed()));
        });
        let (outcome, elapsed) = result_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("the stalled monitor wait is bounded and does not hang the conversion");
        assert!(matches!(outcome, BashOutcome::Ok { .. }), "{outcome:?}");
        assert!(
            elapsed >= Duration::from_millis(150),
            "the conversion waited for the monitor instead of returning immediately: {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(host.tasks_dir(&root, &session_id));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A TaskStop that lands during the settle window sets the registered
    /// row's killed flag, so the monitor starts on the row and sees it.
    #[test]
    fn a_converted_task_stopped_during_the_settle_window_is_seen_by_the_monitor() {
        let root = std::env::temp_dir().join(format!("hp-converted-stop-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("converted-stop-{}", Uuid::new_v4());
        let mut host = MockBashHost::new(&root, &session_id);
        host.stop_on_task_started = true;
        let outcome = run_bash_timeout(&json!({"command": "echo hi", "timeout": -5}), &host);
        assert!(matches!(outcome, BashOutcome::Ok { .. }), "{outcome:?}");
        let log = host.ordered.lock().expect("ordered").clone();
        assert!(log.contains(&"start:btest0:killed".to_owned()), "{log:?}");
        let monitored = host
            .rows
            .lock()
            .expect("rows")
            .get("btest0")
            .is_some_and(|row| row.monitored && row.killed);
        assert!(monitored, "the monitor start read the row's killed flag");
        let _ = std::fs::remove_dir_all(host.tasks_dir(&root, &session_id));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A converted task whose output file cannot be created is killed and
    /// reported as a foreground failure, with its proxy registration and cwd
    /// report file released.
    #[test]
    fn a_converted_task_without_an_output_file_releases_the_call() {
        let root = std::env::temp_dir().join(format!("hp-attach-fail-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("attach-fail-{}", Uuid::new_v4());
        let mut host = MockBashHost::new(&root, &session_id);
        host.sandbox_wrapped = true;
        host.allowed_domains = Some(vec!["example.com".to_owned()]);
        host.register_proxy_ok = true;
        // A regular file where the tasks directory belongs makes
        // `create_dir_all` fail for the converted task's output file.
        let tasks_dir = host.tasks_dir(&root, &session_id);
        std::fs::create_dir_all(tasks_dir.parent().expect("tasks parent")).expect("tasks parent");
        std::fs::write(&tasks_dir, "blocked").expect("blocking file");
        let cwd_file = root.join("cwd-attached.txt");
        std::fs::write(&cwd_file, "/tmp\n").expect("cwd file");
        // The child touches this marker only if it reaches the end of its
        // 5 s sleep, so a wait-instead-of-kill regression writes it.
        let marker = root.join("attach-fail-natural-exit");
        let script = format!("sleep 5; touch {}", shell_word(&marker.to_string_lossy()));
        let child = Command::new("/bin/sh")
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("child");
        let child_pid = child.id();
        let input = json!({"command": "sleep 5"});
        let started = Instant::now();
        let outcome = move_to_background(
            BackgroundMove {
                running: Backgrounded {
                    child,
                    sink: Arc::new(Mutex::new(CaptureSink::new())),
                    reader_done: Arc::new(AtomicBool::new(false)),
                    started: Instant::now(),
                },
                session_id: &session_id,
                cwd: &root,
                tool_use_id: "toolu_attached",
                is_main_agent: true,
                input: &input,
                command: "sleep 5",
                timeout_ms: 1000.0,
                prompt_shell: false,
                registered: true,
                cwd_file: cwd_file.clone(),
            },
            &host,
        );
        assert!(matches!(outcome, BashOutcome::Failed { .. }), "{outcome:?}");
        assert!(
            !marker.exists(),
            "the converted task's child was killed before its natural exit wrote the marker"
        );
        // The 5 s child is killed rather than waited out: a wait-only path
        // would hold the call for the full sleep and miss this bound.
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the converted task's child is killed without waiting out its 5 s sleep: {:?}",
            started.elapsed()
        );
        assert_eq!(
            host.unregistered.lock().expect("unregistered").as_slice(),
            ["toolu_attached".to_owned()]
        );
        assert!(!cwd_file.exists(), "the cwd report file is removed");
        let pid = rustix::process::Pid::from_raw(child_pid.cast_signed()).expect("child pid");
        assert!(
            rustix::process::test_kill_process(pid).is_err(),
            "the converted task's child is killed and reaped"
        );
        let _ = std::fs::remove_file(&tasks_dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A converted task whose output file cannot be created through the tool
    /// body releases the sandboxed call's proxy registration.
    #[test]
    fn a_converted_task_attach_failure_releases_the_sandboxed_call() {
        let root = std::env::temp_dir().join(format!("hp-attach-exec-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("attach-exec-{}", Uuid::new_v4());
        let mut host = MockBashHost::new(&root, &session_id);
        host.sandbox_wrapped = true;
        host.allowed_domains = Some(vec!["example.com".to_owned()]);
        host.register_proxy_ok = true;
        let tasks_dir = host.tasks_dir(&root, &session_id);
        std::fs::create_dir_all(tasks_dir.parent().expect("tasks parent")).expect("tasks parent");
        std::fs::write(&tasks_dir, "blocked").expect("blocking file");
        let outcome = run_bash_timeout(&json!({"command": "echo hi", "timeout": -5}), &host);
        assert!(matches!(outcome, BashOutcome::Failed { .. }), "{outcome:?}");
        assert_eq!(
            host.unregistered.lock().expect("unregistered").as_slice(),
            ["toolu_timeout".to_owned()]
        );
        let _ = std::fs::remove_file(&tasks_dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Spawns a child and reaps it outside `std::process::Child`, so its
    /// `try_wait` and `wait` fail with `ECHILD`.
    fn externally_reaped_child() -> Child {
        let child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("child");
        let pid = rustix::process::Pid::from_raw(child.id().cast_signed()).expect("child pid");
        rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::empty())
            .expect("waitpid")
            .expect("the child exited");
        child
    }

    /// A converted task whose settle loop fails before its monitor starts is
    /// killed, its emitted frames close with a failed notification, its
    /// registry row is abandoned, the updated `background_tasks_changed`
    /// excludes it, and its partial output file, proxy registration and cwd
    /// report file are cleaned up.
    #[test]
    fn a_failed_settle_loop_abandons_the_converted_task() {
        let root = std::env::temp_dir().join(format!("hp-abandon-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("abandon-{}", Uuid::new_v4());
        let host = MockBashHost::new(&root, &session_id);
        let output_file = root.join("btest0.output");
        let cwd_file = root.join("cwd-abandon.txt");
        host.register_converted_task_row(BashConvertedTaskRow {
            id: "btest0".to_owned(),
            session_id: session_id.clone(),
            tool_use_id: "toolu_abandon".to_owned(),
            description: "sleep".to_owned(),
            command: "sleep 5".to_owned(),
            output_file: output_file.clone(),
            cwd_file: cwd_file.clone(),
            is_main_agent: true,
        });
        std::fs::write(&output_file, "partial").expect("partial output");
        std::fs::write(&cwd_file, "/tmp\n").expect("cwd file");
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 5"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("child");
        let spec = ForegroundTaskSpec {
            session_id: &session_id,
            tool_use_id: "toolu_abandon",
            description: "sleep",
        };
        abandon_failed_converted_task(
            &host,
            &mut child,
            "btest0",
            &spec,
            &output_file,
            "toolu_abandon",
            true,
            &cwd_file,
        );
        assert!(!host.rows.lock().expect("rows").contains_key("btest0"));
        assert_eq!(
            host.unregistered.lock().expect("unregistered").as_slice(),
            ["toolu_abandon".to_owned()]
        );
        assert!(!output_file.exists(), "the partial output file is removed");
        assert!(!cwd_file.exists(), "the cwd report file is removed");
        let events = host.events.lock().expect("events").clone();
        let notification = events
            .iter()
            .find(|(_, event)| event["subtype"] == "task_notification")
            .expect("a task_notification frame");
        assert_eq!(notification.1["task_id"], "btest0");
        assert_eq!(notification.1["tool_use_id"], "toolu_abandon");
        assert_eq!(notification.1["status"], "failed");
        assert_eq!(notification.1["summary"], "sleep");
        let changed = events
            .iter()
            .filter(|(_, event)| event["subtype"] == "background_tasks_changed")
            .collect::<Vec<_>>();
        assert_eq!(changed.len(), 1, "the abandonment pushes an updated task list");
        assert_eq!(changed[0].1["tasks"], json!([]), "the list excludes the abandoned task");
        let log = host.ordered.lock().expect("ordered").clone();
        let position = |entry: &str| log.iter().position(|item| item == entry);
        assert!(position("event:task_notification") < position("abandon:btest0"), "{log:?}");
        assert!(position("abandon:btest0") < position("event:background_tasks_changed"), "{log:?}");
        assert!(child.try_wait().expect("reaped").is_some(), "the child is killed and reaped");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The settle loop's `try_wait` failure abandons the converted task
    /// through the real conversion path: the call fails, the registry row,
    /// output file, cwd report file and proxy registration are cleaned up,
    /// the frame closes with a `failed` notification and the updated
    /// `background_tasks_changed` excludes the abandoned task while keeping
    /// the session's other live rows.
    #[test]
    fn a_failed_settle_loop_through_move_to_background_abandons_the_converted_task() {
        let root = std::env::temp_dir().join(format!("hp-settle-fail-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("settle-fail-{}", Uuid::new_v4());
        let host = MockBashHost::new(&root, &session_id);
        host.register_converted_task_row(BashConvertedTaskRow {
            id: "btest1".to_owned(),
            session_id: session_id.clone(),
            tool_use_id: "toolu_other".to_owned(),
            description: "other task".to_owned(),
            command: "sleep 1".to_owned(),
            output_file: root.join("btest1.output"),
            cwd_file: root.join("cwd-other.txt"),
            is_main_agent: true,
        });
        let cwd_file = root.join("cwd-settle.txt");
        std::fs::write(&cwd_file, "/tmp\n").expect("cwd file");
        let child = externally_reaped_child();
        let input = json!({"command": "echo hi"});
        let outcome = move_to_background(
            BackgroundMove {
                running: Backgrounded {
                    child,
                    sink: Arc::new(Mutex::new(CaptureSink::new())),
                    reader_done: Arc::new(AtomicBool::new(true)),
                    started: Instant::now(),
                },
                session_id: &session_id,
                cwd: &root,
                tool_use_id: "toolu_settle",
                is_main_agent: true,
                input: &input,
                command: "echo hi",
                timeout_ms: 1000.0,
                prompt_shell: false,
                registered: true,
                cwd_file: cwd_file.clone(),
            },
            &host,
        );
        assert!(matches!(outcome, BashOutcome::Failed { .. }), "{outcome:?}");
        assert!(
            !host.rows.lock().expect("rows").contains_key("btest0"),
            "the abandoned row is dropped"
        );
        assert!(host.rows.lock().expect("rows").contains_key("btest1"));
        let output_file = host.tasks_dir(&root, &session_id).join("btest0.output");
        assert!(!output_file.exists(), "the partial output file is removed");
        assert!(!cwd_file.exists(), "the cwd report file is removed");
        assert_eq!(
            host.unregistered.lock().expect("unregistered").as_slice(),
            ["toolu_settle".to_owned()]
        );
        let events = host.events.lock().expect("events").clone();
        let notification = events
            .iter()
            .find(|(_, event)| event["subtype"] == "task_notification")
            .expect("a task_notification frame");
        assert_eq!(notification.1["task_id"], "btest0");
        assert_eq!(notification.1["tool_use_id"], "toolu_settle");
        assert_eq!(notification.1["status"], "failed");
        let changed: Vec<&Value> = events
            .iter()
            .filter(|(_, event)| event["subtype"] == "background_tasks_changed")
            .map(|(_, event)| event)
            .collect();
        assert_eq!(changed.len(), 2, "the registration and the abandonment each push the list");
        assert_eq!(changed[0]["tasks"].as_array().expect("tasks").len(), 2);
        assert_eq!(changed[1]["tasks"].as_array().expect("tasks").len(), 1);
        assert_eq!(changed[1]["tasks"][0]["task_id"], "btest1");
        assert!(
            !changed[1]["tasks"]
                .as_array()
                .expect("tasks")
                .iter()
                .any(|task| task["task_id"] == "btest0"),
            "the updated list excludes the abandoned task"
        );
        let log = host.ordered.lock().expect("ordered").clone();
        let position = |entry: &str| log.iter().position(|item| item == entry);
        assert!(position("row:btest0") < position("event:background_tasks_changed"), "{log:?}");
        assert!(position("event:task_notification") < position("abandon:btest0"), "{log:?}");
        let last_changed = log.iter().rposition(|item| item == "event:background_tasks_changed");
        assert!(position("abandon:btest0") < last_changed, "{log:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A foreground task registered at the 3 s threshold closes with the
    /// kill path's status when that path fails; a successful kill or a run
    /// with no registered task emits nothing.
    #[test]
    fn a_failed_kill_closes_the_registered_foreground_task() {
        let host = MockBashHost::new(Path::new("/tmp"), "foreground-close");
        let spec = ForegroundTaskSpec {
            session_id: "foreground-close",
            tool_use_id: "toolu_fg",
            description: "sleep",
        };
        close_registered_foreground_task(&host, Some(&spec), Some("btest7"), "stopped");
        close_registered_foreground_task(&host, Some(&spec), None, "failed");
        close_registered_foreground_task(&host, None, Some("btest8"), "failed");
        let events = host.events.lock().expect("events").clone();
        assert_eq!(events.len(), 1, "only the registered task closes: {events:?}");
        let event = &events[0].1;
        assert_eq!(event["subtype"], "task_notification");
        assert_eq!(event["task_id"], "btest7");
        assert_eq!(event["tool_use_id"], "toolu_fg");
        assert_eq!(event["status"], "stopped");
        assert_eq!(event["output_file"], "");
        assert_eq!(event["summary"], "sleep");

        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 5"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("child");
        let pid = child.id().cast_signed();
        let status =
            kill_foreground_group(&mut child, pid, &host, Some(&spec), Some("btest9"), "failed")
                .expect("the kill succeeds");
        assert!(!status.success());
        assert_eq!(
            host.events.lock().expect("events").len(),
            1,
            "a successful kill does not close the frame"
        );

        // An externally reaped child makes `kill_group`'s `try_wait` and
        // `wait` fail with ECHILD: the helper returns the error and closes
        // the registered frame with the caller's status.
        for (status, task_id, session_id) in [
            ("failed", "btest9", "foreground-close-failed"),
            ("stopped", "btest10", "foreground-close-stopped"),
        ] {
            let failure_host = MockBashHost::new(Path::new("/tmp"), session_id);
            let mut child = externally_reaped_child();
            let pid = child.id().cast_signed();
            let result = kill_foreground_group(
                &mut child,
                pid,
                &failure_host,
                Some(&spec),
                Some(task_id),
                status,
            );
            assert!(result.is_err(), "the reaped child's kill fails");
            let events = failure_host.events.lock().expect("events").clone();
            assert_eq!(events.len(), 1, "the failed kill closes the frame: {events:?}");
            let event = &events[0].1;
            assert_eq!(event["subtype"], "task_notification");
            assert_eq!(event["task_id"], task_id);
            assert_eq!(event["tool_use_id"], "toolu_fg");
            assert_eq!(event["status"], status);
        }
    }

    /// `MonitorDone` wakes a waiter on `mark_done` and reports a timeout
    /// while the monitor has not finished.
    #[test]
    fn monitor_done_wakes_a_waiter_and_times_out_until_marked() {
        let done = MonitorDone::new();
        assert!(!done.is_done());
        assert!(!done.wait_timeout(Duration::from_millis(10)));
        let marked = done.clone();
        let finisher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            marked.mark_done();
        });
        assert!(done.wait_timeout(Duration::from_secs(2)));
        assert!(done.is_done());
        assert!(done.wait_timeout(Duration::from_millis(1)), "an already-done handle returns true");
        finisher.join().expect("marker thread");
    }

    /// `MonitorDone` reports a poisoned state as not done and treats a
    /// timeout that overflows the clock as an unbounded wait that still wakes
    /// on `mark_done`.
    #[test]
    fn monitor_done_handles_poisoned_and_overflowing_waits() {
        let done = MonitorDone::new();
        let poisoned = done.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.state.0.lock().expect("lock");
            panic!("poison the monitor state");
        })
        .join();
        assert!(done.state.0.is_poisoned());
        assert!(!done.is_done());
        assert!(!done.wait_timeout(Duration::from_millis(1)));
        done.mark_done();
        assert!(!done.is_done(), "a poisoned handle never reports done");

        let overflow = MonitorDone::new();
        let marked = overflow.clone();
        let finisher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            marked.mark_done();
        });
        assert!(overflow.wait_timeout(Duration::MAX), "an overflowing timeout waits until marked");
        finisher.join().expect("marker thread");
    }

    /// A foreground call that fails after registering its proxy releases the
    /// registration and removes the shell's cwd report file.
    #[test]
    fn a_failed_foreground_call_releases_its_proxy_and_cwd_file() {
        let root = std::env::temp_dir().join(format!("hp-failed-call-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let mut host = MockBashHost::new(&root, "failed-call");
        host.sandbox_wrapped = true;
        host.allowed_domains = Some(vec!["example.com".to_owned()]);
        host.register_proxy_ok = true;
        host.fail_spawn = true;
        match execute(&json!({"command": "echo hi"}), "toolu_failed", None, &host) {
            BashOutcome::Failed { message } => assert_eq!(message, "spawn failed"),
            other => panic!("a failed spawn reports Failed: {other:?}"),
        }
        assert_eq!(
            host.unregistered.lock().expect("unregistered").as_slice(),
            ["toolu_failed".to_owned()]
        );

        // The cleanup helper removes the cwd report file on both branches
        // and only unregisters a proxy that was registered.
        let cwd_file = root.join("cwd-cleaned.txt");
        std::fs::write(&cwd_file, "/tmp\n").expect("cwd file");
        release_call(&host, "toolu_cleanup", false, &cwd_file);
        assert!(!cwd_file.exists());
        assert_eq!(
            host.unregistered.lock().expect("unregistered").as_slice(),
            ["toolu_failed".to_owned()],
            "an unregistered call has no proxy to release"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn run_foreground_captures_merged_output() {
        let host = MockBashHost::new(Path::new("/tmp"), "test");
        let shell = select_shell(&host).expect("a shell");
        let invocation = shell_invocation(&shell, "echo hi; echo err >&2", false, "test", &host);
        let capture = match run_foreground(
            ForegroundRun {
                shell: &shell,
                script: &invocation.script,
                sandboxed: None,
                cwd: Path::new("/tmp"),
                timeout_ms: 5000.0,
                login: invocation.login,
                auto_background: false,
                session_id: "test",
                prompt_shell: false,
                shell_snapshot: false,
                task: None,
                effort: None,
            },
            &host,
        )
        .expect("run")
        {
            ForegroundOutcome::Finished(capture) => capture,
            ForegroundOutcome::Backgrounded(_) => panic!("not auto-backgrounded"),
        };
        assert_eq!(capture.code, 0);
        assert_eq!(capture.output, "hi\nerr\n");
        assert!(!capture.timed_out);
    }

    /// A foreground call the background_tasks control backgrounded drops its
    /// deadline: the child runs to its own exit and the worker returns its
    /// real capture instead of the timeout kill (sde.background() clears the
    /// timer). The hook flips 50 ms after spawn, before the 400 ms deadline,
    /// and the poll count stays bounded so a zero-wait spin past the deadline
    /// fails.
    #[test]
    fn a_backgrounded_foreground_call_ignores_its_deadline_kill() {
        let root = std::env::temp_dir().join(format!("hp-bg-deadline-kill-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("bg-deadline-kill-{}", Uuid::new_v4());
        let host = MockBashHost::new(&root, &session_id);
        *host.background_after_spawn.lock().expect("background_after_spawn") =
            Some(Duration::from_millis(50));
        let started = Instant::now();
        let outcome = execute(
            &json!({"command": "sleep 0.8; echo done", "timeout": 400}),
            "toolu_bg_deadline_kill",
            None,
            &host,
        );
        let elapsed = started.elapsed();
        let BashOutcome::Ok { block, .. } = outcome else {
            panic!("a backgrounded call ignores its deadline and completes: {outcome:?}");
        };
        assert_eq!(block["content"], "done");
        assert!(
            elapsed >= Duration::from_millis(800),
            "waited for the child's own exit: {elapsed:?}"
        );
        let polls = host.background_polls.load(Ordering::SeqCst);
        assert!(polls < 300, "the backgrounded poll sleeps instead of spinning: {polls} polls");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The auto-background form: a call the control backgrounded is not
    /// converted into a second background task at its old deadline; it runs
    /// to its own exit and reports the foreground result once.
    #[test]
    fn a_backgrounded_auto_background_candidate_is_not_converted() {
        let root = std::env::temp_dir().join(format!("hp-bg-no-convert-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let session_id = format!("bg-no-convert-{}", Uuid::new_v4());
        let host = MockBashHost::with_env(
            &root,
            &session_id,
            &[("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "0")],
        );
        *host.background_after_spawn.lock().expect("background_after_spawn") =
            Some(Duration::from_millis(50));
        let started = Instant::now();
        let outcome = execute(
            &json!({"command": "echo start; sleep 0.8", "timeout": 400}),
            "toolu_bg_no_convert",
            None,
            &host,
        );
        let elapsed = started.elapsed();
        let BashOutcome::Ok { block, tool_use_result, .. } = outcome else {
            panic!("a backgrounded call completes in the foreground: {outcome:?}");
        };
        assert_eq!(block["content"], "start");
        assert!(tool_use_result["backgroundTaskId"].is_null(), "{tool_use_result}");
        assert!(host.rows.lock().expect("rows").is_empty(), "no converted task row");
        assert!(
            !host
                .events
                .lock()
                .expect("events")
                .iter()
                .any(|(_, event)| event["subtype"] == "background_tasks_changed"),
            "no background_tasks_changed frame"
        );
        assert!(
            elapsed >= Duration::from_millis(800),
            "waited for the child's own exit: {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A backgrounded call pushes no vcs_state_changed frame at the child's
    /// exit (the reference gates gitOperation on !backgroundTaskId, which
    /// suppresses the published frame through the same gate); the same
    /// fixture on a foreground host still pushes vcs_state_changed. The hook
    /// flips 50 ms after spawn while the child is still running, so a gate
    /// that cached it at call start fails.
    #[test]
    fn a_backgrounded_foreground_call_pushes_no_vcs_frames() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("hp-bg-vcs-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let fake_shell = root.join("push-bash");
        std::fs::write(&fake_shell, "#!/bin/sh\nsleep 0.1\necho \"Everything up-to-date\"\n")
            .expect("fake shell");
        std::fs::set_permissions(&fake_shell, std::fs::Permissions::from_mode(0o755))
            .expect("fake shell executable");
        let input = json!({"command": "git push origin main", "timeout": 5000});

        let mut backgrounded = MockBashHost::new(&root, "bg-vcs");
        backgrounded
            .env
            .insert("CLAUDE_CODE_SHELL".to_owned(), fake_shell.to_string_lossy().into_owned());
        *backgrounded.background_after_spawn.lock().expect("background_after_spawn") =
            Some(Duration::from_millis(50));
        let BashOutcome::Ok { .. } = execute(&input, "toolu_bg_vcs", None, &backgrounded) else {
            panic!("the fake shell exits 0");
        };
        assert!(
            !backgrounded.events.lock().expect("events").iter().any(|(_, event)| {
                matches!(event["subtype"].as_str(), Some("vcs_state_changed"))
            }),
            "no vcs_state_changed frame for a backgrounded call"
        );

        let mut foreground = MockBashHost::new(&root, "fg-vcs");
        foreground
            .env
            .insert("CLAUDE_CODE_SHELL".to_owned(), fake_shell.to_string_lossy().into_owned());
        let BashOutcome::Ok { .. } = execute(&input, "toolu_fg_vcs", None, &foreground) else {
            panic!("the fake shell exits 0");
        };
        assert!(
            foreground.events.lock().expect("events").iter().any(|(_, event)| {
                event["subtype"] == "vcs_state_changed" && event["kind"] == "push"
            }),
            "the control pushes vcs_state_changed"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A backgrounded call's tool call already resolved at backgrounding,
    /// which stops the reference's heartbeat interval: the emitter pushes
    /// nothing when the sampled flag is true and still pushes for a live one.
    /// The emitter is unit-tested with the sampled flag passed in; the
    /// true/false arguments here are that flag, not a host state.
    /// `execute_with` forwards its single post-exit
    /// `host.foreground_backgrounded()` sample into `push_foreground_frames`,
    /// and that call-site wiring is verified by inspection because a
    /// full-path heartbeat test would need a child running >= 30 s.
    #[test]
    fn a_backgrounded_foreground_call_pushes_no_heartbeats() {
        let backgrounded = MockBashHost::new(Path::new("/tmp"), "heartbeat");
        push_foreground_frames(
            "heartbeat",
            "toolu_heartbeat",
            Duration::from_secs(31),
            true,
            &backgrounded,
        );
        assert!(backgrounded.events.lock().expect("events").is_empty());

        let live = MockBashHost::new(Path::new("/tmp"), "heartbeat");
        push_foreground_frames(
            "heartbeat",
            "toolu_heartbeat",
            Duration::from_secs(31),
            false,
            &live,
        );
        let events = live.events.lock().expect("events").clone();
        assert_eq!(events.len(), 1, "the control emits one 30 s heartbeat");
        assert_eq!(events[0].1["type"], "tool_progress");
        assert_eq!(events[0].1["heartbeat"], true);
    }

    /// An explicit background launch that fails after its sandboxed call
    /// registered a proxy releases that registration.
    #[test]
    fn a_failed_background_launch_releases_its_proxy() {
        let root = std::env::temp_dir().join(format!("hp-background-fail-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("root");
        let mut host = MockBashHost::new(&root, "background-fail");
        host.sandbox_wrapped = true;
        host.allowed_domains = Some(vec!["example.com".to_owned()]);
        host.register_proxy_ok = true;
        match execute(
            &json!({"command": "echo hi", "run_in_background": true}),
            "toolu_background_fail",
            None,
            &host,
        ) {
            BashOutcome::Failed { message } => {
                assert_eq!(message, "the moved tests do not start background spawns");
            }
            other => panic!("a failed background launch reports Failed: {other:?}"),
        }
        assert_eq!(
            host.unregistered.lock().expect("unregistered").as_slice(),
            ["toolu_background_fail".to_owned()]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A capture keeps the child's bytes as they arrived, so a persisted
    /// tool-results file can carry them exactly and the lossy decode stays
    /// confined to the tool_result text.
    #[test]
    fn a_capture_keeps_the_raw_bytes_of_invalid_output() {
        let host = MockBashHost::new(Path::new("/tmp"), "test");
        let shell = select_shell(&host).expect("a shell");
        let invocation = shell_invocation(&shell, r"printf '\377\377\377'", false, "test", &host);
        let capture = match run_foreground(
            ForegroundRun {
                shell: &shell,
                script: &invocation.script,
                sandboxed: None,
                cwd: Path::new("/tmp"),
                timeout_ms: 5000.0,
                login: invocation.login,
                auto_background: false,
                session_id: "test",
                prompt_shell: false,
                shell_snapshot: false,
                task: None,
                effort: None,
            },
            &host,
        )
        .expect("run")
        {
            ForegroundOutcome::Finished(capture) => capture,
            ForegroundOutcome::Backgrounded(_) => panic!("not auto-backgrounded"),
        };
        assert_eq!(capture.raw, vec![0xff, 0xff, 0xff]);
        assert_eq!(capture.output, "\u{fffd}\u{fffd}\u{fffd}");
    }

    /// The Bash child's `CLAUDE_EFFORT` is the dispatching call's own value
    /// (the reference's `vxe` reads it as a spawn argument), so concurrent
    /// calls never trade values and no sibling turn can reach this child.
    #[test]
    fn concurrent_bash_children_keep_their_own_effort() {
        fn run_with(host: &MockBashHost, effort: Option<&str>) -> String {
            let shell = select_shell(host).expect("a shell");
            let invocation =
                shell_invocation(&shell, "printf '%s' \"$CLAUDE_EFFORT\"", false, "test", host);
            match run_foreground(
                ForegroundRun {
                    shell: &shell,
                    script: &invocation.script,
                    sandboxed: None,
                    cwd: Path::new("/tmp"),
                    timeout_ms: 5000.0,
                    login: invocation.login,
                    auto_background: false,
                    session_id: "test",
                    prompt_shell: true,
                    shell_snapshot: false,
                    task: None,
                    effort,
                },
                host,
            )
            .expect("run")
            {
                ForegroundOutcome::Finished(capture) => capture.output,
                ForegroundOutcome::Backgrounded(_) => panic!("not auto-backgrounded"),
            }
        }
        let host = MockBashHost::new(Path::new("/tmp"), "test");
        // The runner's environment may already carry an inherited
        // CLAUDE_EFFORT; with no effort argument the child keeps that
        // inherited value, and only Some overrides it.
        let inherited = std::env::var("CLAUDE_EFFORT").unwrap_or_default();
        let levels = ["high", "medium", "low"];
        let first = levels
            .iter()
            .copied()
            .find(|level| *level != inherited)
            .expect("a level distinct from the inherited one");
        let second = levels
            .iter()
            .copied()
            .find(|level| *level != inherited && *level != first)
            .expect("a second level distinct from the inherited one");
        assert_eq!(
            run_with(&host, None),
            inherited,
            "no effort argument keeps the inherited value"
        );
        assert_eq!(run_with(&host, Some(first)), first);
        std::thread::scope(|scope| {
            let first_run = scope.spawn(|| {
                for _ in 0..8 {
                    assert_eq!(run_with(&host, Some(first)), first);
                }
            });
            let second_run = scope.spawn(|| {
                for _ in 0..8 {
                    assert_eq!(run_with(&host, Some(second)), second);
                }
            });
            first_run.join().expect("the first-effort runs");
            second_run.join().expect("the second-effort runs");
        });
    }

    /// The snapshot the Bash tool sources carries the reference's shadow
    /// helpers (captured from the 2.1.280 snapshot file, row bb2e1526): the
    /// rg availability check with its function, the find/grep bfs/ugrep
    /// shadows, and the pkill function that refuses the CLI's own process.
    /// The bodies are the reference's bytes; only the fallback binary path is
    /// the port's own (the same `~/.local/bin/claude` the reference names).
    #[test]
    fn the_snapshot_carries_the_shadow_helpers() {
        let host = MockBashHost::new(Path::new("/tmp"), "snapshot");
        let script = snapshot_creation_script_for(
            "zsh",
            Path::new("/tmp/hp-snap.sh"),
            None,
            Path::new("/tmp/hp-home/.local/bin/claude"),
            true,
            &host,
        );
        let expected_pkill = [
            "unalias pkill 2>/dev/null || true",
            "function pkill {",
            "  if [ -n \"${CLAUDE_PID:-}\" ] && [ -r \"/proc/${CLAUDE_PID}/comm\" ]; then",
            "    local _cc_skip=\"\" _cc_a",
            "    local -a _cc_probe=()",
            "    for _cc_a in ${1+\"$@\"}; do",
            "      if [ -n \"$_cc_skip\" ]; then _cc_skip=\"\"; continue; fi",
            "      case \"$_cc_a\" in",
            "        --signal) _cc_skip=1 ;;",
            "        --signal=*|-e|--echo) ;;",
            "        -[0-9]*) ;;",
            "        -[PUGOF]?*) _cc_probe+=(\"$_cc_a\") ;;",
            "        -[ABCDEFGHIJKLMNOPQRSTUVWXYZ][ABCDEFGHIJKLMNOPQRSTUVWXYZ0-9]*) ;;",
            "        *) _cc_probe+=(\"$_cc_a\") ;;",
            "      esac",
            "    done",
            "    if command pgrep ${_cc_probe[@]+\"${_cc_probe[@]}\"} 2>/dev/null | command grep -qx \"${CLAUDE_PID}\"; then",
            "      printf 'pkill: refusing to run \u{2014} this pattern matches the Forge CLI process (PID %s). Narrow the pattern, or target your own children with `pkill -P $$ ...`.\\n' \"${CLAUDE_PID}\" >&2",
            "      return 1",
            "    fi",
            "  fi",
            "  command pkill ${1+\"$@\"}",
            "}",
        ]
        .join("\n");
        assert!(
            script.contains("echo \"# Check for rg availability\" >> \"$SNAPSHOT_FILE\""),
            "the snapshot must carry the rg availability check"
        );
        assert!(
            script.contains("cat >> \"$SNAPSHOT_FILE\" << 'RIPGREP_FUNC_END'\n  function rg {"),
            "the rg check must define the rg function"
        );
        assert!(
            script.contains("    ARGV0=rg \"$_cc_bin\" ${1+\"$@\"}"),
            "the rg function must re-exec the binary as argv0 rg"
        );
        assert!(
            script.contains("cat >> \"$SNAPSHOT_FILE\" << 'FIND_GREP_FUNC_END'"),
            "the snapshot must carry the find/grep shadows"
        );
        assert!(
            script.contains(
                "    ARGV0=bfs \"$_cc_bin\" -S dfs -regextype findutils-default ${1+\"$@\"}"
            ),
            "find must shadow through the embedded bfs"
        );
        assert!(
            script.contains("case \"$_cc_a\" in -*-filter*|-*-pager*|-*-view*|-*-format-open*|-*-config*|---*|-@*|-*-save-config*|-[Zz]*|-[!-]*[Zz]*|--null|--null-data) command grep ${1+\"$@\"}; return ;; esac"),
            "grep must forward its own flag shapes to the system binary"
        );
        assert!(
            script.contains(&format!(
                "cat >> \"$SNAPSHOT_FILE\" << 'PKILL_FUNC_END'\n{expected_pkill}\nPKILL_FUNC_END\n"
            )),
            "the snapshot must carry the pkill function byte for byte"
        );
        // The shadow definitions come before the PATH export, as on the
        // reference: a later PATH line does not disturb them.
        let pkill_at = script.find("PKILL_FUNC_END").expect("pkill block");
        let path_at = script.find("export PATH=").expect("PATH block");
        assert!(pkill_at < path_at, "the shadows precede the PATH export");
    }

    /// `kAn` gates the find/grep shadows: the `local-agent` entrypoint gets
    /// neither, while the rg check and the pkill function stay (measured on
    /// the reference 2026-12-10, row bb2e1526).
    #[test]
    fn the_shadow_helpers_follow_the_entrypoint_gate() {
        let host = MockBashHost::new(Path::new("/tmp"), "snapshot");
        let script = snapshot_creation_script_for(
            "zsh",
            Path::new("/tmp/hp-snap.sh"),
            None,
            Path::new("/tmp/hp-home/.local/bin/claude"),
            false,
            &host,
        );
        assert!(!script.contains("FIND_GREP_FUNC_END"));
        assert!(script.contains("RIPGREP_FUNC_END"));
        assert!(script.contains("PKILL_FUNC_END"));
    }

    /// `eo` quotes the fallback binary only when the shell would act on a
    /// character in it: a plain home keeps it bare, a home with a space is
    /// single-quoted.
    #[test]
    fn the_fallback_binary_is_quoted_only_when_it_needs_it() {
        let host = MockBashHost::new(Path::new("/tmp"), "snapshot");
        let plain = snapshot_creation_script_for(
            "zsh",
            Path::new("/tmp/hp-snap.sh"),
            None,
            Path::new("/tmp/hp-home/.local/bin/claude"),
            true,
            &host,
        );
        assert!(plain.contains("  [[ -x $_cc_bin ]] || _cc_bin=/tmp/hp-home/.local/bin/claude\n"));
        let spaced = snapshot_creation_script_for(
            "zsh",
            Path::new("/tmp/hp-snap.sh"),
            None,
            Path::new("/tmp/hp home/.local/bin/claude"),
            true,
            &host,
        );
        assert!(
            spaced.contains("  [[ -x $_cc_bin ]] || _cc_bin='/tmp/hp home/.local/bin/claude'\n")
        );
    }

    /// The foreground pipe's ends stay out of every sibling's exec: an
    /// inherited write end delays the reader's EOF to the sibling's exit and
    /// the call's result lands late, in submission order (row c2d587a3).
    /// This pins the `CLOEXEC` flag on both ends, not that the flag was set
    /// atomically with creation (`pipe2` on platforms that have it).
    #[test]
    fn the_foreground_pipe_ends_are_close_on_exec() {
        let (read, write) = foreground_pipe().expect("pipe");
        for fd in [&read, &write] {
            let flags = rustix::io::fcntl_getfd(fd).expect("fd flags");
            assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
        }
    }

    #[test]
    fn duration_matches_the_reference_formatter() {
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(500), "0s");
        assert_eq!(format_duration(1500), "1s");
        assert_eq!(format_duration(59_999), "59s");
        assert_eq!(format_duration(60_000), "1m 0s");
        assert_eq!(format_duration(65_000), "1m 5s");
        assert_eq!(format_duration(3_600_000), "1h 0m 0s");
        assert_eq!(format_duration(86_400_000), "1d 0h 0m");
    }

    #[test]
    fn byte_text_matches_the_reference_formatter() {
        assert_eq!(format_bytes(1023), "1023 bytes");
        assert_eq!(format_bytes(1024), "1KB");
        assert_eq!(format_bytes(40_000), "39.1KB");
        // An exact .x5 rounds up, as the reference's Dt does.
        assert_eq!(format_bytes(288_000), "281.3KB");
        assert_eq!(format_bytes(1024 * 1024), "1MB");
    }

    #[test]
    fn split_commands_keeps_quoted_separators() {
        assert_eq!(
            split_commands("echo 'a;b' && echo c").len(),
            2,
            "a quoted separator does not split"
        );
        let parts = split_commands("cd /tmp && echo hi | cat");
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].text, "cd /tmp");
        assert_eq!(parts[1].text, "echo hi");
        assert_eq!(parts[2].text, "cat");
    }

    #[test]
    fn no_output_expected_needs_every_part_to_mutate() {
        assert!(!no_output_expected("true"));
        assert!(no_output_expected("mv a b"));
        assert!(no_output_expected("cd /tmp && export A=1"));
        assert!(!no_output_expected("rm a && echo done"));
        assert!(!no_output_expected(""));
    }

    #[test]
    fn grep_exit_one_is_not_an_error() {
        let meaning = interpret_exit("grep needle file", 1);
        assert!(!meaning.is_error);
        assert_eq!(meaning.message.as_deref(), Some("No matches found"));
        let meaning = interpret_exit("grep needle file", 2);
        assert!(meaning.is_error);
        assert_eq!(meaning.message, None);
    }

    /// The reference's benign exit-1 map also carries `test`, `[`, `find` and
    /// the `git diff`/`git grep` subcommands (measured 2026-12-02 with the
    /// `test -t` probe: exit 1 is a success with the command's interpretation
    /// sentence, exit 2 stays an error).
    #[test]
    fn the_benign_exit_one_map_matches_the_reference() {
        for command in ["test -t 1", "test 1 -eq 2", "[ -t 1 ]", "[ 1 = 2 ]"] {
            let meaning = interpret_exit(command, 1);
            assert!(!meaning.is_error, "{command}");
            assert_eq!(meaning.message.as_deref(), Some("Condition is false"));
            assert!(interpret_exit(command, 2).is_error, "{command}");
        }
        let meaning = interpret_exit("find /nonexistent", 1);
        assert!(!meaning.is_error);
        assert_eq!(meaning.message.as_deref(), Some("Some directories were inaccessible"));
        let meaning = interpret_exit("git -C repo diff --quiet", 1);
        assert!(!meaning.is_error);
        assert_eq!(meaning.message.as_deref(), Some("Files differ"));
        let meaning = interpret_exit("git grep --quiet nope", 1);
        assert!(!meaning.is_error);
        assert_eq!(meaning.message.as_deref(), Some("No matches found"));
        // The classifier reads the LAST segment's word.
        let meaning = interpret_exit("echo x; test -t 1", 1);
        assert!(!meaning.is_error);
        // An external `test` is not the builtin the map names.
        let meaning = interpret_exit("/bin/test -t 1", 1);
        assert!(meaning.is_error);
        assert_eq!(meaning.message.as_deref(), Some("Command failed with exit code 1"));
    }

    #[test]
    fn shape_output_trims_blank_edges_only() {
        assert_eq!(shape_output("\n\nhello\nworld\n\n"), "hello\nworld");
        assert_eq!(shape_output("  \n\t\n"), "");
        assert_eq!(shape_output("a\n\nb"), "a\n\nb");
    }

    /// The line-split reference the one-pass `shape_output` matches byte for
    /// byte on every edge shape.
    fn shape_output_line_split_reference(raw: &str) -> String {
        let mut lines: Vec<&str> = raw.split('\n').collect();
        while lines.first().is_some_and(|line| line.trim().is_empty()) {
            lines.remove(0);
        }
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
        lines.join("\n").trim_end().to_owned()
    }

    #[test]
    fn shape_output_matches_the_line_split_reference() {
        for raw in [
            "",
            "\n",
            "\n\n\n",
            "   \n\t\n \r\n",
            "hello",
            "hello\n",
            "\nhello",
            "\n\nhello\n\n",
            "  hello  ",
            "  hello  \n",
            "a\n\nb",
            "a \nb \n\n",
            "a\r\nb\r\n",
            "  \n a \n \n b \n \t\n",
            "one\n\ntwo\n\nthree",
            "\n\tfirst\nlast\t \n  \n",
            "   \r\n\r\n\u{a0}\n",
            "line\u{2028}sep\n",
        ] {
            assert_eq!(shape_output(raw), shape_output_line_split_reference(raw), "input {raw:?}");
        }
    }

    /// A large capture with a long blank edge is shaped in one linear pass.
    /// The generous bound guards against a quadratic shaper; it is an output
    /// check, not a benchmark.
    #[test]
    fn shape_output_handles_large_blank_edges_quickly() {
        let mut raw = "\n".repeat(200_000);
        raw.push_str("first\n\nlast\n");
        raw.push_str(&" \n".repeat(200_000));
        let started = Instant::now();
        let shaped = shape_output(&raw);
        assert_eq!(shaped, "first\n\nlast");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "shape_output took {:?} on a large raw capture",
            started.elapsed()
        );
    }

    #[test]
    fn the_output_budget_counts_bytes_not_utf16_units() {
        // 15,000 astral characters are 30,000 UTF-16 units but 60,000 bytes:
        // the reference persists on the raw byte count (measured 2026-12-13).
        let window = 30_000;
        assert!(over_inline_budget(&"\u{1f600}".repeat(15_000).into_bytes(), window));
        assert!(!over_inline_budget(&"a".repeat(window).into_bytes(), window));
        assert!(over_inline_budget(&"a".repeat(window + 1).into_bytes(), window));
    }

    #[test]
    fn the_truncated_stdout_is_the_first_thirty_thousand_bytes() {
        // A byte cut through an astral character decodes one replacement
        // character, the way the reference's `Buffer.toString` does.
        let window = 30_000;
        let mut raw = String::from("x");
        raw.push_str(&"\u{1f600}".repeat(10_000));
        let cut = truncate_output(&raw, window);
        assert_eq!(cut.len(), window, "the cut is 30,000 bytes");
        assert_eq!(cut.encode_utf16().count(), 15_000, "half the units");
        assert!(cut.ends_with('\u{fffd}'), "the split character is replaced");
        // A clean boundary keeps whole characters only.
        let clean = truncate_output(&"\u{1f600}".repeat(15_000), window);
        assert_eq!(clean, "\u{1f600}".repeat(7_500));
    }

    /// The mock's hex encoding of a UTF-16 slice, matching
    /// [`MockBashHost::encode_units`].
    fn hex_units(units: &[u16]) -> String {
        let mut out = String::with_capacity(units.len() * 4);
        for unit in units {
            let _ = write!(out, "{unit:04x}");
        }
        out
    }

    #[test]
    fn the_preview_keeps_a_lone_high_surrogate_at_the_cut() {
        let host = MockBashHost::new(Path::new("/tmp"), "preview");
        // One ASCII unit then 1,001 astral characters: the 2,000-unit slice
        // ends on the high half of the 1,000th astral character, and the
        // reference keeps it (`\ud83d` on the wire) rather than dropping it.
        let mut stdout = String::from("x");
        stdout.push_str(&"\u{1f600}".repeat(1_001));
        stdout.push_str(&"y".repeat(50_000));
        let (text, has_more) = preview(&stdout, PREVIEW_CHARS, &host);
        assert!(has_more);
        let mut kept: Vec<u16> = vec![u16::from(b'x')];
        for _ in 0..999 {
            kept.extend([0xd83d, 0xde00]);
        }
        kept.push(0xd83d);
        assert_eq!(
            text,
            hex_units(&kept),
            "the lone high surrogate is retained as the host encodes it"
        );
        // A slice that lands on a character boundary keeps whole characters.
        let (clean, has_more) = preview(&"\u{1f600}".repeat(15_000), PREVIEW_CHARS, &host);
        assert!(has_more);
        assert_eq!(clean, hex_units(&"\u{1f600}".repeat(1_000).encode_utf16().collect::<Vec<_>>()));
    }

    #[test]
    fn the_persist_sentences_cover_both_caps() {
        let host = MockBashHost::new(Path::new("/tmp"), "persist");
        let under = persisted_block("/tmp/out", 1024, "preview", false, &host);
        assert!(
            under.contains("Output too large (")
                && under.contains("Full output saved to: /tmp/out"),
            "{under}"
        );
        // Exactly the cap takes the exceeded sentence, as the reference does.
        let capped = persisted_block("/tmp/out", 64 * 1024 * 1024, "preview", true, &host);
        assert!(
            capped.contains(
                "Output exceeded the 64MB persist limit; only the first 64MB were saved to: /tmp/out"
            ),
            "{capped}"
        );
    }

    /// A push that moved nothing prints no `To` block, so the reference emits
    /// the frame without a branch and the tool value carries no push entry.
    #[test]
    fn a_no_op_push_omits_the_branch() {
        let operation = detect_git_operation(
            "git push origin main",
            "Everything up-to-date\n",
            Path::new("/nonexistent"),
            0,
        );
        assert_eq!(operation.frames, vec![("push", None)]);
        assert!(operation.value.is_empty());
    }

    /// A merge that changed nothing prints `Already up to date.`, which the
    /// reference does not treat as a merge: no frame and no tool value.
    #[test]
    fn a_no_op_merge_emits_no_frame() {
        let operation = detect_git_operation(
            "git merge feature",
            "Already up to date.\n",
            Path::new("/nonexistent"),
            0,
        );
        assert!(operation.frames.is_empty());
        assert!(operation.value.is_empty());
    }

    /// Outside a repository there is no branch to publish, and the reference
    /// leaves the field off rather than writing a null.
    #[test]
    fn a_published_change_outside_a_repo_omits_the_branch() {
        let operation = detect_git_operation(
            "gh pr create --title probe --body body",
            "https://github.com/probe/repo/pull/42\n",
            Path::new("/nonexistent"),
            0,
        );
        let published = operation.published.expect("the published frame");
        assert_eq!(published["identifier"], "42");
        assert!(published.get("branch").is_none());
    }

    /// `hi`: the global option run before the subcommand is part of the
    /// reference's git regex, so `git -c k=v commit` is still a commit.
    #[test]
    fn git_global_options_before_the_subcommand_are_detected() {
        let operation = detect_git_operation(
            "git -c commit.gpgsign=false commit --allow-empty -m probe",
            "[main abc1234] probe\n",
            Path::new("/nonexistent"),
            0,
        );
        assert_eq!(operation.frames, vec![("commit", Some("main".to_owned()))]);
        assert_eq!(operation.value["commit"]["kind"], "committed");
    }

    /// The same regex admits only `-c`/`-C` and `--key=value` before the
    /// subcommand; `git --no-pager push` is not a push to the reference.
    #[test]
    fn a_pager_flag_before_push_is_not_detected() {
        let operation = detect_git_operation(
            "git --no-pager push origin main",
            "To /tmp/origin.git\n * [new branch]      main -> main\n",
            Path::new("/nonexistent"),
            0,
        );
        assert!(operation.frames.is_empty());
        assert!(operation.value.is_empty());
    }

    /// `RKt`: the frames follow the reference's fixed order, commit before
    /// push, however the shell ran the two operations.
    #[test]
    fn a_compound_command_emits_commit_before_push() {
        let operation = detect_git_operation(
            "git push origin main && git commit --allow-empty -m probe",
            "To /tmp/origin.git\n * [new branch]      main -> main\n[main abc1234] probe\n",
            Path::new("/nonexistent"),
            0,
        );
        assert_eq!(
            operation.frames,
            vec![("commit", Some("main".to_owned())), ("push", Some("main".to_owned())),]
        );
    }

    /// `zJe`: the commit kind names how the commit was made, and a
    /// cherry-pick takes precedence over `--amend`.
    #[test]
    fn amended_and_cherry_picked_commits_name_their_kind() {
        let amended = detect_git_operation(
            "git commit --allow-empty --amend -m probe",
            "[main abc1234] probe\n",
            Path::new("/nonexistent"),
            0,
        );
        assert_eq!(amended.value["commit"]["kind"], "amended");
        let cherry_picked = detect_git_operation(
            "git cherry-pick feature",
            "[main abc1234] feature work\n",
            Path::new("/nonexistent"),
            0,
        );
        assert_eq!(cherry_picked.value["commit"]["kind"], "cherry-picked");
    }

    /// Every module-level git detection pattern literal must compile: a bad
    /// literal would silently degrade the detection to no match.
    #[test]
    fn every_git_pattern_literal_compiles() {
        for (name, valid) in [
            ("GIT_ERASE", GIT_ERASE.is_valid()),
            ("GIT_COLUMN", GIT_COLUMN.is_valid()),
            ("GIT_COMMIT_LINE", GIT_COMMIT_LINE.is_valid()),
            ("GIT_PUSH_PROGRESS", GIT_PUSH_PROGRESS.is_valid()),
            ("GIT_QUOTED", GIT_QUOTED.is_valid()),
            ("GIT_COMMIT", git_commit_regex().is_valid()),
            ("GIT_CHERRY_PICK", git_cherry_pick_regex().is_valid()),
            ("GIT_PUSH", git_push_regex().is_valid()),
            ("GIT_MERGE", git_merge_regex().is_valid()),
            ("GIT_REBASE", git_rebase_regex().is_valid()),
        ] {
            assert!(valid, "pattern {name} compiles");
        }
    }
}
