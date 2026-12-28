//! `V`/`_Be`: the reference's generic per-tool result persist.
//!
//! A tool result longer than the tool's `maxResultSizeChars` is saved under
//! the session's `tool-results` directory and its block content is replaced by
//! the `<persisted-output>` reading message; `tool_use_result` keeps the full
//! value. Measured against 2.1.280 (round 497, hp-webfetch-content-cap-probe).
//!
//! What the persist cannot answer alone arrives through [`ResultPersistHost`]:
//! the environment and `bashOutputMaxChars` setting reads the Bash limits
//! use, the session's `tool-results` directory, and the pretty JSON the array
//! content uses. The cap table, the number coercion and the preview cut stay
//! host-free.

use std::io::{ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::native::js::{js_join, js_trim};

/// What the moved result persist needs from its host: the environment and
/// setting reads the Bash output limits use, the session's tool-results
/// directory, and the pretty JSON the array content persists as. Implemented
/// by the connector.
pub trait ResultPersistHost: Send + Sync {
    /// Port `settings::env_value`: the published child-environment value
    /// first, else the process environment (used for `BASH_MAX_OUTPUT_LENGTH`).
    fn env_value(&self, name: &str) -> Option<String>;

    /// The raw numeric `bashOutputMaxChars` setting for `cwd`, when the
    /// settings file sets one; the settings schema's validation is applied
    /// here.
    fn configured_bash_chars(&self, cwd: &Path) -> Option<f64>;

    /// Port `tools::bash::tool_results_dir`: the session's `tool-results`
    /// directory.
    fn tool_results_dir(&self, cwd: &Path, session_id: &str) -> Option<PathBuf>;

    /// Pretty JSON as `serde_json::to_string_pretty` produces it (the port
    /// calls `serde_json::to_string_pretty(&content)` directly), or `None`
    /// when serialization fails.
    fn to_string_pretty_js(&self, value: &Value) -> Option<String>;
}

/// `Pye`: the preview limit, in UTF-16 code units.
const PREVIEW_UNITS: usize = 2_000;
/// `Vpo`: the threshold when a tool carries no `maxResultSizeChars`.
const NO_CAP_THRESHOLD: f64 = 400_000.0;
/// `L$`: the ceiling when a tool names no `persistenceThresholdCeiling`.
const DEFAULT_CEILING: f64 = 50_000.0;
/// `wwe`: the ceiling an MCP tool's `anthropic/maxResultSizeChars` meta cap
/// clamps to.
const MCP_META_CEILING: f64 = 500_000.0;
/// `qpo`: the most bytes a persisted result keeps.
const MAX_PERSIST_BYTES: usize = 1_073_741_824;
/// `gxn`, `zpo` and `PGe`: Bash's output limits.
const BASH_DEFAULT_CHARS: f64 = 30_000.0;
const BASH_MIN_CHARS: f64 = 4_000.0;
const BASH_MAX_CHARS: f64 = 128_000.0;
/// `Wur`: the ceiling `BASH_MAX_OUTPUT_LENGTH` caps at.
const BASH_ENV_CEILING: f64 = 150_000.0;

/// One tool's reference result caps. `ceiling` is `None` when the tool names
/// no `persistenceThresholdCeiling`, which the reference then defaults to
/// `L$` (50,000).
#[derive(Clone, Copy)]
struct Cap {
    max: Option<f64>,
    ceiling: Option<f64>,
}

const fn capped(max: f64, ceiling: f64) -> Cap {
    Cap { max: Some(max), ceiling: Some(ceiling) }
}

const fn cap(max: f64) -> Cap {
    Cap { max: Some(max), ceiling: None }
}

const fn never() -> Cap {
    Cap { max: Some(f64::INFINITY), ceiling: None }
}

/// The reference's `maxResultSizeChars` / `persistenceThresholdCeiling`
/// table, extracted from 2.1.280.
fn tool_cap(name: &str) -> Option<Cap> {
    match name {
        "Read" | "memory_read" | "memory_write" | "memory_list" => Some(never()),
        "Write"
        | "Edit"
        | "NotebookEdit"
        | "Glob"
        | "WebSearch"
        | "ToolSearch"
        | "Skill"
        | "AskUserQuestion"
        | "EnterPlanMode"
        | "ExitPlanMode"
        | "TodoWrite"
        | "TaskStop"
        | "SendMessage"
        | "Agent"
        | "Task"
        | "Workflow"
        | "LSP"
        | "EnterWorktree"
        | "ExitWorktree"
        | "StructuredOutput"
        | "CronCreate"
        | "CronDelete"
        | "CronList"
        | "SubagentHandback"
        | "SendUserMessage"
        | "SendFile"
        | "SendUserFile"
        | "TestingPermission"
        | "RemoteTrigger"
        | "AppifactRepl"
        | "ClaudeDesign"
        | "ListMcpResourcesTool"
        | "ReadMcpResourceTool"
        | "ReadMcpResourceDirTool"
        | "self_hosted_runner_get_pool"
        | "self_hosted_runner_list_sessions"
        | "self_hosted_runner_list_runners"
        | "self_hosted_runner_list_secrets"
        | "self_hosted_runner_read_health"
        | "self_hosted_runner_read_metrics"
        | "self_hosted_runner_requeue_session"
        | "self_hosted_runner_spawn_local" => Some(cap(100_000.0)),
        "Grep" | "FetchInboxMessage" => Some(cap(20_000.0)),
        "WebFetch"
        | "RefreshMcpTools"
        | "SuggestConnectors"
        | "SearchMcpRegistry"
        | "SuggestPluginInstall"
        | "SuggestSkills"
        | "ListPlugins"
        | "ListSkills"
        | "SearchPlugins"
        | "SearchSkills"
        | "claude/endTurn" => Some(cap(50_000.0)),
        "ListAgents"
        | "Monitor"
        | "WaitForMcpServers"
        | "ShowOnboardingRolePicker"
        | "EndConversation" => Some(cap(10_000.0)),
        "ReportFindings" => Some(cap(256.0)),
        "ScheduleWakeup"
        | "ObserverReport"
        | "SendFeedback"
        | "ShareOnboardingGuide"
        | "ProposeGoal"
        | "PushNotification"
        | "propose_skills" => Some(cap(1_000.0)),
        "ReadNotifications" => Some(capped(100_000.0, 100_000.0)),
        "Poll" => Some(capped(200_000.0, 200_000.0)),
        "Artifact" | "ArtifactComments" | "ArtifactData" | "ArtifactCheck" => {
            Some(capped(300_000.0, 300_000.0))
        }
        "Projects" | "ListConnectors" => Some(capped(300_000.0, 300_000.0)),
        "DesignSync" => Some(cap(300_000.0)),
        "self_hosted_runner_tail_log" => Some(cap(200_000.0)),
        _ => None,
    }
}

/// `VRe` over a fixed table cap: the tool's effective threshold, with
/// `f64::INFINITY` meaning the tool never persists.
fn cap_threshold(cap: Option<Cap>) -> f64 {
    let Some(cap) = cap else {
        return NO_CAP_THRESHOLD;
    };
    let Some(max) = cap.max else {
        return NO_CAP_THRESHOLD;
    };
    if !max.is_finite() {
        return max;
    }
    max.min(cap.ceiling.unwrap_or(DEFAULT_CEILING))
}

/// `configured_bash_chars(cwd)`: the settings schema's
/// `.int().positive().optional().catch(void 0)` check over the host's raw
/// numeric `bashOutputMaxChars` value: a finite positive integer, else the
/// schema's catch drops it to `None`.
fn configured_bash_chars(host: &dyn ResultPersistHost, cwd: &Path) -> Option<f64> {
    let value = host.configured_bash_chars(cwd)?;
    (value.is_finite() && value.fract() == 0.0 && value > 0.0).then_some(value)
}

/// `g(vje().bashOutputMaxChars)`: the configured Bash output cap clamped to
/// the reference's bounds, else the 30,000-char default.
fn clamp_bash_chars(configured: Option<f64>) -> f64 {
    match configured {
        Some(value) => value.clamp(BASH_MIN_CHARS, BASH_MAX_CHARS),
        None => BASH_DEFAULT_CHARS,
    }
}

/// `N`/`lc`: the reference's environment-number coercion. The trimmed string
/// is at most 32 UTF-16 units, and only then may it take the short integer
/// exponential form or the separator-grouped form; otherwise `parseInt`
/// consumes the leading base-10 integer prefix. `NaN` where JavaScript gets
/// one (a non-integer exponential, or no leading integer).
pub fn lc_number(raw: &str) -> f64 {
    let text = js_trim(raw);
    if text.encode_utf16().count() <= 32 {
        if exponential_text(text) {
            return exponential_value(text);
        }
        if let Some(value) = grouped_value(text) {
            return value;
        }
    }
    integer_prefix(text)
}

/// `m`: `^[+-]?(\d+(\.\d*)?|\.\d+)[eE][+-]?\d+$`.
fn exponential_text(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let mantissa_start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    let integer_digits = index - mantissa_start;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let fraction_start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if integer_digits == 0 && index == fraction_start {
            return false;
        }
    } else if integer_digits == 0 {
        return false;
    }
    if !matches!(bytes.get(index), Some(b'e' | b'E')) {
        return false;
    }
    index += 1;
    if matches!(bytes.get(index), Some(b'+' | b'-')) {
        index += 1;
    }
    let exponent_start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    index > exponent_start && index == bytes.len()
}

/// `Number(text)`, non-integer or non-finite results becoming `NaN` the way
/// `Number.isInteger` rejects them.
fn exponential_value(text: &str) -> f64 {
    let bytes = text.as_bytes();
    let sign = match bytes.first() {
        Some(b'-') => "-",
        _ => "",
    };
    let unsigned = text.trim_start_matches(['+', '-']);
    let Some((mantissa, exponent)) = unsigned.split_once(['e', 'E']) else {
        return f64::NAN;
    };
    let mantissa = match mantissa.split_once('.') {
        Some(("", fraction)) => format!("0.{fraction}"),
        Some((integer, "")) => integer.to_owned(),
        Some(_) | None => mantissa.to_owned(),
    };
    match format!("{sign}{mantissa}e{exponent}").parse::<f64>() {
        Ok(value) if value.is_finite() && value.fract() == 0.0 => value,
        _ => f64::NAN,
    }
}

/// `c`: `^[+-]?\d{1,3}([_,\u{a0}\u{202f} ])\d{3}(?:\1\d{3})*$`, with the
/// separator removed before parsing.
fn grouped_value(text: &str) -> Option<f64> {
    let mut chars = text.chars().peekable();
    let mut digits = String::new();
    if matches!(chars.peek(), Some('+' | '-')) {
        digits.extend(chars.next());
    }
    let mut leading = 0;
    while leading < 3 {
        match chars.peek() {
            Some(character) if character.is_ascii_digit() => {
                if let Some(character) = chars.next() {
                    digits.push(character);
                }
                leading += 1;
            }
            _ => break,
        }
    }
    if !(1..=3).contains(&leading) {
        return None;
    }
    let separator = chars.next()?;
    if !matches!(separator, '_' | ',' | '\u{00a0}' | '\u{202f}' | ' ') {
        return None;
    }
    let mut group = 0;
    for character in chars {
        if group == 3 {
            if character != separator {
                return None;
            }
            group = 0;
            continue;
        }
        if !character.is_ascii_digit() {
            return None;
        }
        digits.push(character);
        group += 1;
    }
    if group != 3 {
        return None;
    }
    digits.parse::<f64>().ok()
}

/// JavaScript's `parseInt(text, 10)`: an optional sign and the longest
/// leading run of base-10 digits, else `NaN`.
fn integer_prefix(text: &str) -> f64 {
    let mut chars = text.chars().peekable();
    let negative = match chars.peek() {
        Some('-') => {
            chars.next();
            true
        }
        Some('+') => {
            chars.next();
            false
        }
        _ => false,
    };
    let mut digits = String::new();
    while chars.peek().is_some_and(char::is_ascii_digit) {
        if let Some(character) = chars.next() {
            digits.push(character);
        }
    }
    match digits.parse::<f64>() {
        Ok(value) => {
            if negative {
                -value
            } else {
                value
            }
        }
        Err(_) => f64::NAN,
    }
}

/// `Yne`: the Bash tool's own read-back window in bytes. A configured
/// `bashOutputMaxChars` wins (clamped to 4000..128000); otherwise
/// `BASH_MAX_OUTPUT_LENGTH` goes through `HPe`'s `lc` coercion with the
/// 30000 default and the 150000 ceiling.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the reference's clamped Bash character caps are positive integer counts"
)]
pub fn bash_read_window(host: &dyn ResultPersistHost, cwd: &Path) -> usize {
    if let Some(configured) = configured_bash_chars(host, cwd) {
        return clamp_bash_chars(Some(configured)) as usize;
    }
    let Some(raw) = host.env_value("BASH_MAX_OUTPUT_LENGTH") else {
        return BASH_DEFAULT_CHARS as usize;
    };
    if raw.is_empty() {
        return BASH_DEFAULT_CHARS as usize;
    }
    let number = lc_number(&raw);
    if number.is_nan() || number <= 0.0 {
        return BASH_DEFAULT_CHARS as usize;
    }
    number.min(BASH_ENV_CEILING) as usize
}

/// The effective `maxResultSizeChars` threshold for a tool result;
/// `mcp_meta_cap` is the MCP tool's `_meta["anthropic/maxResultSizeChars"]`
/// when the server sent one.
pub fn threshold(
    host: &dyn ResultPersistHost,
    name: &str,
    is_mcp: bool,
    cwd: &Path,
    mcp_meta_cap: Option<f64>,
) -> f64 {
    let canonical = forge_primitives::permissions::canonical_tool_name(name);
    if matches!(canonical, "Bash" | "PowerShell") {
        return clamp_bash_chars(configured_bash_chars(host, cwd));
    }
    // An MCP tool without a meta cap is `ige`'s 100000 max clamped by the
    // default 50000 ceiling; one carrying a meta cap takes
    // `min(metaCap, 500000)` as both its max and its ceiling.
    if is_mcp || name.starts_with("mcp__") {
        return match mcp_meta_cap {
            Some(meta) => meta.min(MCP_META_CEILING),
            None => DEFAULT_CEILING,
        };
    }
    cap_threshold(tool_cap(canonical))
}

/// `SBe`: the preview cuts at the last newline in the first `limit` UTF-16
/// units when that newline is past the halfway point. A split astral
/// character stops the head at the character boundary before it, because a
/// Rust string cannot hold the lone high surrogate the reference's UTF-16
/// slice would keep.
fn preview(text: &str, limit: usize) -> (String, bool) {
    if text.encode_utf16().count() <= limit {
        return (text.to_owned(), false);
    }
    let mut head = String::new();
    let mut units = 0usize;
    for character in text.chars() {
        let width = character.len_utf16();
        if units + width > limit {
            break;
        }
        head.push(character);
        units += width;
    }
    let mut newline = None;
    let mut offset = 0usize;
    for character in head.chars() {
        if character == '\n' {
            newline = Some(offset);
        }
        offset += character.len_utf16();
    }
    let cut = newline.filter(|index| *index > limit / 2);
    let preview = match cut {
        Some(index) => {
            let mut kept = String::new();
            let mut taken = 0usize;
            for character in head.chars() {
                if taken >= index {
                    break;
                }
                kept.push(character);
                taken += character.len_utf16();
            }
            kept
        }
        None => head,
    };
    (preview, true)
}

/// `h0t`: the largest character prefix whose UTF-8 encoding stays within
/// `max` bytes. Reference compares UTF-16 length against `max / 3` first, then
/// encodes until the byte budget runs out.
fn truncate_utf8_bytes(text: &str, max: usize) -> (String, bool) {
    if text.encode_utf16().count().saturating_mul(3) <= max {
        return (text.to_owned(), false);
    }
    let mut used = 0usize;
    let mut cut = text.len();
    for (index, character) in text.char_indices() {
        let bytes = character.len_utf8();
        if used.saturating_add(bytes) > max {
            cut = index;
            break;
        }
        used += bytes;
    }
    (text[..cut].to_owned(), cut < text.len())
}

/// `dce`: the `<persisted-output>` block.
fn persisted_block(
    path: &str,
    original_size: usize,
    preview_text: &str,
    has_more: bool,
    truncated_at: Option<usize>,
) -> String {
    let size_text = match truncated_at {
        Some(limit) => format!(
            "Output exceeded the {} persist limit; only the first {} were saved to: {path}",
            format_bytes(limit as u64),
            format_bytes(limit as u64),
        ),
        None => format!(
            "Output too large ({}). Full output saved to: {path}",
            format_bytes(original_size as u64),
        ),
    };
    let tail = if has_more { "\n...\n" } else { "\n" };
    format!(
        "<persisted-output>\n{size_text}\n\nPreview (first {}):\n{preview_text}{tail}</persisted-output>",
        format_bytes(PREVIEW_UNITS as u64),
    )
}

/// `Dt`: the reference's byte text.
fn format_bytes(bytes: u64) -> String {
    crate::native::web::byte_size(bytes)
}

/// `F`: the content's JS length (UTF-16 units for a string, summed text-block
/// lengths for an array), or `None` for a content shape the reference's
/// persist never sees.
fn content_size(content: &Value) -> Option<usize> {
    match content {
        Value::String(text) => Some(text.encode_utf16().count()),
        Value::Array(blocks) => Some(
            blocks
                .iter()
                .map(|block| {
                    block
                        .get("type")
                        .and_then(Value::as_str)
                        .filter(|kind| *kind == "text")
                        .and(block.get("text").and_then(Value::as_str))
                        .map_or(0, |text| text.encode_utf16().count())
                })
                .sum(),
        ),
        _ => None,
    }
}

/// `L`: a content array carrying an image or document block is never
/// persisted.
fn has_attachment(content: &Value) -> bool {
    content.as_array().is_some_and(|blocks| {
        blocks.iter().any(|block| {
            matches!(block.get("type").and_then(Value::as_str), Some("image" | "document"))
        })
    })
}

/// A string spelling of the block's `tool_use_id`, used as the persisted
/// filename stem: a non-string id goes through [`js_string_value`] (arrays
/// join with `,`, objects read `[object Object]`, and numbers spell via
/// native `f64` `Display`, as that function documents).
fn tool_use_id(block: &Value) -> String {
    match block.get("tool_use_id") {
        None => "undefined".to_owned(),
        Some(value) => js_string_value(value),
    }
}

/// JavaScript's `String(value)` for one JSON value: a top-level null is
/// `null`, an array element null is empty, nested arrays join with `,`, an
/// object is `[object Object]`, numbers spell through their native `f64`
/// `Display` and booleans and strings through their literal text. The walk is
/// iterative, so a deeply nested array is spelled without growing the caller's
/// stack.
fn js_string_value(value: &Value) -> String {
    enum Task<'a> {
        Value(&'a Value, bool),
        Text(&'static str),
    }
    let mut out = String::new();
    let mut stack = vec![Task::Value(value, false)];
    while let Some(task) = stack.pop() {
        match task {
            Task::Text(text) => out.push_str(text),
            Task::Value(value, in_array) => match value {
                Value::Null => out.push_str(if in_array { "" } else { "null" }),
                Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
                Value::Number(number) => {
                    out.push_str(&number.as_f64().unwrap_or(0.0).to_string());
                }
                Value::String(text) => out.push_str(text),
                Value::Array(items) => {
                    for (index, item) in items.iter().enumerate().rev() {
                        stack.push(Task::Value(item, true));
                        if index > 0 {
                            stack.push(Task::Text(","));
                        }
                    }
                }
                Value::Object(_) => out.push_str("[object Object]"),
            },
        }
    }
    out
}

/// `R7e`/`UU`: joins the leaf under the session's `tool-results` directory
/// with Node's `path.posix.join`, creates only the base directory, writes the
/// result text exclusively and returns the joined path. The reference creates
/// the base tool-results directory alone, so a leaf whose joined parent does
/// not exist fails the exclusive open (ENOENT) and the block stays inline.
/// An absolute leaf stays under the directory and a `..` leaf normalizes out
/// of it exactly as the reference's `path.join` does; that `..` escape is an
/// accepted parity residual and is not sanitised. `false` on any failure,
/// leaving the block unchanged as the reference does when its persist fails.
fn persist_file(dir: &Path, leaf: &str, text: &str) -> Option<String> {
    let path = js_join(&dir.to_string_lossy(), leaf);
    std::fs::create_dir_all(dir).ok()?;
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            file.write_all(text.as_bytes()).ok()?;
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.nlink() > 1 {
                return None;
            }
        }
        Err(_) => return None,
    }
    Some(path)
}

/// `V`/`_Be`: replaces an oversized result block's string content with the
/// `<persisted-output>` block after saving the full text to the session's
/// tool-results directory. Returns whether the block changed. A `direct_error`
/// result is one the reference's tool-use layer emitted itself (schema
/// validation, a `validateInput` rejection, a permission denial or an error
/// thrown by the tool's call), which bypasses `qRe`/`_Be` and so stays inline
/// whatever its content starts with.
#[allow(
    clippy::cast_precision_loss,
    reason = "the reference compares the result's UTF-16 length against the f64 threshold"
)]
pub fn apply(
    host: &dyn ResultPersistHost,
    name: &str,
    is_mcp: bool,
    direct_error: bool,
    mcp_meta_cap: Option<f64>,
    block: &mut Value,
    cwd: &Path,
    session_id: &str,
) -> bool {
    let Some(content) = block.get("content").cloned() else {
        return false;
    };
    if direct_error {
        return false;
    }
    if has_attachment(&content) {
        return false;
    }
    let Some(size) = content_size(&content) else {
        return false;
    };
    let limit = threshold(host, name, is_mcp, cwd, mcp_meta_cap);
    if (size as f64) <= limit {
        return false;
    }
    let is_json = content.is_array();
    let saved_text = match &content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            if blocks.iter().any(|block| block.get("type").and_then(Value::as_str) != Some("text"))
            {
                return false;
            }
            let Some(text) = host.to_string_pretty_js(&content) else {
                return false;
            };
            text
        }
        _ => return false,
    };
    let original_size = saved_text.encode_utf16().count();
    let (kept, truncated) = truncate_utf8_bytes(&saved_text, MAX_PERSIST_BYTES);
    let truncated_at = truncated.then_some(MAX_PERSIST_BYTES);
    let Some(dir) = host.tool_results_dir(cwd, session_id) else {
        return false;
    };
    let leaf = format!("{}.{}", tool_use_id(block), if is_json { "json" } else { "txt" });
    let Some(path) = persist_file(&dir, &leaf, &kept) else {
        return false;
    };
    let (preview_text, has_more) = preview(&kept, PREVIEW_UNITS);
    let replacement = persisted_block(&path, original_size, &preview_text, has_more, truncated_at);
    block["content"] = Value::String(replacement);
    true
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The deterministic host the moved tests read: the environment value,
    /// the configured `bashOutputMaxChars` setting and the session's
    /// tool-results directory are set by the test; the pretty-JSON answer is
    /// `serde_json`'s unless `pretty_js_none` forces a serializer failure.
    struct MockResultPersistHost {
        env: Option<String>,
        configured_bash_chars: Option<f64>,
        tool_results_dir: Option<PathBuf>,
        pretty_js_none: bool,
    }

    impl MockResultPersistHost {
        fn new() -> Self {
            Self {
                env: None,
                configured_bash_chars: None,
                tool_results_dir: None,
                pretty_js_none: false,
            }
        }

        fn with_env(mut self, value: Option<&str>) -> Self {
            self.env = value.map(str::to_owned);
            self
        }

        fn with_bash_output_max_chars(mut self, value: f64) -> Self {
            self.configured_bash_chars = Some(value);
            self
        }

        fn with_tool_results_dir(mut self, dir: PathBuf) -> Self {
            self.tool_results_dir = Some(dir);
            self
        }

        fn with_pretty_js_none(mut self) -> Self {
            self.pretty_js_none = true;
            self
        }
    }

    impl ResultPersistHost for MockResultPersistHost {
        fn env_value(&self, name: &str) -> Option<String> {
            if name == "BASH_MAX_OUTPUT_LENGTH" { self.env.clone() } else { None }
        }

        fn configured_bash_chars(&self, _cwd: &Path) -> Option<f64> {
            self.configured_bash_chars
        }

        fn tool_results_dir(&self, _cwd: &Path, _session_id: &str) -> Option<PathBuf> {
            self.tool_results_dir.clone()
        }

        fn to_string_pretty_js(&self, value: &Value) -> Option<String> {
            if self.pretty_js_none {
                return None;
            }
            serde_json::to_string_pretty(value).ok()
        }
    }

    /// A unique tool-results directory that removes itself on drop, so the
    /// tests stay parallel-safe without a process-wide config dir.
    struct TempResultsDir {
        dir: PathBuf,
    }

    impl TempResultsDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("hp-{label}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("fixture dir");
            Self { dir }
        }

        fn path(&self) -> PathBuf {
            self.dir.clone()
        }
    }

    impl Drop for TempResultsDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    #[test]
    fn thresholds_follow_the_reference_table() {
        let cwd = Path::new("/tmp");
        let host = MockResultPersistHost::new();
        assert_eq!(threshold(&host, "WebFetch", false, cwd, None), 50_000.0);
        assert_eq!(
            threshold(&host, "Write", false, cwd, None),
            50_000.0,
            "an uncapped ceiling clamps maxResultSizeChars 100000 to 50000"
        );
        assert_eq!(threshold(&host, "Glob", false, cwd, None), 50_000.0);
        assert_eq!(threshold(&host, "Grep", false, cwd, None), 20_000.0);
        assert_eq!(threshold(&host, "Monitor", false, cwd, None), 10_000.0);
        assert_eq!(threshold(&host, "ReportFindings", false, cwd, None), 256.0);
        assert_eq!(threshold(&host, "Agent", false, cwd, None), 50_000.0);
        assert_eq!(threshold(&host, "Task", false, cwd, None), 50_000.0);
        assert_eq!(threshold(&host, "mcp__srv__tool", true, cwd, None), 50_000.0);
        assert_eq!(
            threshold(&host, "mcp__srv__tool", true, cwd, Some(200_000.0)),
            200_000.0,
            "a meta cap raises the MCP threshold to min(metaCap, 500000)"
        );
        assert_eq!(
            threshold(&host, "mcp__srv__tool", true, cwd, Some(600_000.0)),
            500_000.0,
            "a meta cap above 500000 clamps to the ceiling"
        );
        assert!(threshold(&host, "Read", false, cwd, None).is_infinite());
        assert_eq!(threshold(&host, "UnknownTool", false, cwd, None), 400_000.0);
    }

    #[test]
    fn the_persisted_block_renders_the_reference_text() {
        let text = persisted_block(
            "/tmp/config/projects/p/s/tool-results/toolu_1.txt",
            99_999,
            "preview",
            true,
            None,
        );
        assert_eq!(
            text,
            "<persisted-output>\nOutput too large (97.7KB). Full output saved to: /tmp/config/projects/p/s/tool-results/toolu_1.txt\n\nPreview (first 2KB):\npreview\n...\n</persisted-output>"
        );
        let whole = persisted_block("/tmp/out.txt", 2_049, "abc", false, None);
        assert!(whole.ends_with("Preview (first 2KB):\nabc\n</persisted-output>"));
        assert!(whole.contains("Output too large (2KB)"));
    }

    #[test]
    fn the_preview_keeps_a_full_slice_when_no_newline_splits_it() {
        let text = "a".repeat(2_001);
        let (preview_text, has_more) = preview(&text, PREVIEW_UNITS);
        assert!(has_more);
        assert_eq!(preview_text, "a".repeat(PREVIEW_UNITS));
    }

    #[test]
    fn the_preview_cuts_at_a_newline_past_halfway() {
        let mut text = "a".repeat(1_500);
        text.push('\n');
        text.push_str(&"b".repeat(1_000));
        let (preview_text, has_more) = preview(&text, PREVIEW_UNITS);
        assert!(has_more);
        assert_eq!(preview_text, "a".repeat(1_500));
    }

    #[test]
    fn the_preview_counts_utf16_units_and_stops_before_a_split_astral_character() {
        let text = format!("a\u{1f600}{}{}", "b".repeat(2_000), "c".repeat(10));
        let (preview_text, has_more) = preview(&text, PREVIEW_UNITS);
        assert!(has_more);
        assert_eq!(preview_text.encode_utf16().count(), PREVIEW_UNITS);
        assert_eq!(preview_text, format!("a\u{1f600}{}", "b".repeat(PREVIEW_UNITS - 3)));

        // The reference's UTF-16 slice would end on the lone high surrogate of
        // an astral character straddling the limit; a Rust string cannot hold
        // it, so the head stops on the boundary before it.
        let split = format!("{}\u{1f600}{}", "a".repeat(PREVIEW_UNITS - 1), "b".repeat(10));
        let (head, has_more) = preview(&split, PREVIEW_UNITS);
        assert!(has_more);
        assert_eq!(head, "a".repeat(PREVIEW_UNITS - 1));

        // A newline after an astral character sits past the half-limit offset
        // (1001 UTF-16 units), so the preview cuts there and keeps the astral
        // character before it.
        let newline_after_astral = format!("{}\u{1f600}\n{}", "a".repeat(999), "b".repeat(2_000));
        let (cut, has_more) = preview(&newline_after_astral, PREVIEW_UNITS);
        assert!(has_more);
        assert_eq!(cut, format!("{}\u{1f600}", "a".repeat(999)));
    }

    #[test]
    fn lc_environment_numbers_follow_the_reference_coercion() {
        for (raw, expected) in [
            ("1000", 1000.0),
            (" 60000 ", 60_000.0),
            ("6e4", 60_000.0),
            ("2e3", 2_000.0),
            ("1.5e1", 15.0),
            ("2,500", 2_500.0),
            ("1,000,000", 1_000_000.0),
            ("1_000", 1_000.0),
            ("1.5", 1.0),
            ("12abc", 12.0),
            ("1,23", 1.0),
            ("1,234 567", 1.0),
            ("0", 0.0),
            ("-5", -5.0),
            ("999999", 999_999.0),
        ] {
            assert_eq!(lc_number(raw), expected, "{raw:?}");
        }
        for raw in ["", "abc", "1.5e-1", "--5"] {
            assert!(lc_number(raw).is_nan(), "{raw:?}");
        }
    }

    #[test]
    fn the_bash_read_window_resolves_setting_env_and_default() {
        let cwd = Path::new("/tmp");
        let host = MockResultPersistHost::new();
        assert_eq!(bash_read_window(&host, cwd), 30_000);
        assert_eq!(threshold(&host, "Bash", false, cwd, None), 30_000.0);
        for (env, expected) in
            [("1000", 1_000), ("2,500", 2_500), ("2e3", 2_000), ("1.5", 1), ("999999", 150_000)]
        {
            let host = MockResultPersistHost::new().with_env(Some(env));
            assert_eq!(bash_read_window(&host, cwd), expected, "{env:?}");
        }
        for invalid in ["abc", "0", "-5", ""] {
            let host = MockResultPersistHost::new().with_env(Some(invalid));
            assert_eq!(bash_read_window(&host, cwd), 30_000, "{invalid:?}");
        }
        for (setting, env, expected) in [
            (4000, None, 4_000_usize),
            (100, None, 4_000),
            (128_000, Some("1000"), 128_000),
            (200_000, None, 128_000),
        ] {
            let host = MockResultPersistHost::new()
                .with_bash_output_max_chars(f64::from(setting))
                .with_env(env);
            assert_eq!(bash_read_window(&host, cwd), expected, "{setting} {env:?}");
            assert_eq!(
                threshold(&host, "Bash", false, cwd, None),
                f64::from(u32::try_from(expected).expect("fixture count")),
                "{setting} {env:?}"
            );
        }
    }

    #[test]
    fn invalid_configured_bash_chars_falls_back_to_the_default() {
        let cwd = Path::new("/tmp");
        for invalid in [0.0, -1.0, 1.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let host = MockResultPersistHost::new().with_bash_output_max_chars(invalid);
            assert_eq!(bash_read_window(&host, cwd), 30_000, "{invalid}");
            assert_eq!(threshold(&host, "Bash", false, cwd, None), 30_000.0, "{invalid}");
        }
    }

    #[test]
    fn a_short_result_stays_inline() {
        let host = MockResultPersistHost::new();
        let mut block = json!({
            "type": "tool_result",
            "content": "a".repeat(50_000),
            "tool_use_id": "toolu_1",
        });
        let original = block["content"].clone();
        assert!(!apply(
            &host,
            "WebFetch",
            false,
            false,
            None,
            &mut block,
            Path::new("/tmp"),
            "session"
        ));
        assert_eq!(block["content"], original);
    }

    #[test]
    fn a_direct_error_stays_inline_while_a_normal_result_persists() {
        let results = TempResultsDir::new("result-persist-error");
        let host = MockResultPersistHost::new().with_tool_results_dir(results.path());
        let cwd = Path::new("/tmp");
        let normal = "a".repeat(300);
        let mut block = json!({
            "type": "tool_result",
            "content": normal,
            "tool_use_id": "toolu_normal",
        });
        assert!(apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        assert!(
            block["content"].as_str().expect("string content").starts_with("<persisted-output>"),
            "a normal result over the threshold persists"
        );
        // A normal tool output whose content merely starts with the tag is
        // still a normal result: the reference persists it.
        let prefixed = format!(
            "<tool_use_error>Bash printed this literal {}</tool_use_error>",
            "x".repeat(300)
        );
        let mut block = json!({
            "type": "tool_result",
            "content": prefixed,
            "tool_use_id": "toolu_prefixed",
        });
        assert!(apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        assert!(
            block["content"].as_str().expect("string content").starts_with("<persisted-output>"),
            "a normal result whose content starts with <tool_use_error> persists"
        );
        let error =
            format!("<tool_use_error>InputValidationError: {}</tool_use_error>", "x".repeat(300));
        let mut block = json!({
            "type": "tool_result",
            "content": error,
            "tool_use_id": "toolu_error",
        });
        let original = block["content"].clone();
        assert!(
            !apply(&host, "ReportFindings", false, true, None, &mut block, cwd, "session"),
            "a direct error result is not routed through the persist wrapper"
        );
        assert_eq!(block["content"], original);
        let mut block = json!({
            "type": "tool_result",
            "content": [
                {"type": "text", "text": "<tool_use_error>"},
                {"type": "text", "text": "x".repeat(300)},
            ],
            "tool_use_id": "toolu_error_blocks",
        });
        let original = block["content"].clone();
        assert!(
            !apply(&host, "ReportFindings", false, true, None, &mut block, cwd, "session"),
            "a direct error result's text-block content is left inline"
        );
        assert_eq!(block["content"], original);
    }

    #[test]
    fn a_non_string_tool_use_id_filenames_through_js_string() {
        let results = TempResultsDir::new("result-persist-id");
        let host = MockResultPersistHost::new().with_tool_results_dir(results.path());
        let cwd = Path::new("/tmp");
        for (id, leaf) in [
            (json!([1, 2]), "1,2.txt"),
            (json!(5), "5.txt"),
            (json!({"a": 1}), "[object Object].txt"),
            (json!(null), "null.txt"),
            (json!(true), "true.txt"),
        ] {
            let mut block = json!({
                "type": "tool_result",
                "content": "a".repeat(300),
                "tool_use_id": id,
            });
            assert!(apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
            let content = block["content"].as_str().expect("string content");
            assert!(content.contains(&format!("/{leaf}")), "{id}: {content}");
        }
        assert_eq!(tool_use_id(&json!({"tool_use_id": [1, [2]]})), "1,2");
        assert_eq!(tool_use_id(&json!({})), "undefined");
    }

    #[test]
    fn js_string_value_formats_json_values_like_javascript() {
        assert_eq!(js_string_value(&json!(null)), "null");
        assert_eq!(js_string_value(&json!(true)), "true");
        assert_eq!(js_string_value(&json!(false)), "false");
        assert_eq!(js_string_value(&json!(42)), "42");
        assert_eq!(js_string_value(&json!(1.5)), "1.5");
        // Numbers spell through native f64 Display, so a large value prints
        // in decimal where JavaScript's String would use an exponent.
        assert_eq!(js_string_value(&json!(1e21)), "1000000000000000000000");
        assert_eq!(js_string_value(&json!("text")), "text");
        assert_eq!(js_string_value(&json!({"a": 1})), "[object Object]");
        assert_eq!(js_string_value(&json!([null])), "");
        assert_eq!(js_string_value(&json!([1, [2, 3]])), "1,2,3");
        assert_eq!(
            js_string_value(&json!([null, 1, "x", [2, null], {"a": 1}, []])),
            ",1,x,2,,[object Object],"
        );
    }

    #[test]
    fn js_string_value_walks_a_deep_array_without_overflowing_the_stack() {
        let mut deep = json!("leaf");
        for _ in 0..20_000 {
            deep = Value::Array(vec![deep]);
        }
        let text = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("js-string-value-deep".to_owned())
                .stack_size(512 * 1024)
                .spawn_scoped(scope, || js_string_value(&deep))
                .expect("the worker thread spawns")
                .join()
                .expect("the walk returns without overflowing the 512 KiB stack")
        });
        assert_eq!(text, "leaf");
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("js-string-value-drop".to_owned())
                .stack_size(16 * 1024 * 1024)
                .spawn_scoped(scope, move || drop(deep))
                .expect("the drop thread spawns")
                .join()
                .expect("the deep value drops");
        });
    }

    #[test]
    fn js_join_normalises_like_node_path_join() {
        let base = "/tmp/hp-tool-results";
        assert_eq!(js_join(base, "toolu_1.txt"), "/tmp/hp-tool-results/toolu_1.txt");
        assert_eq!(js_join(base, "/tmp/escape.txt"), "/tmp/hp-tool-results/tmp/escape.txt");
        assert_eq!(js_join(base, "a/b.txt"), "/tmp/hp-tool-results/a/b.txt");
        assert_eq!(js_join(base, "../x.txt"), "/tmp/x.txt");
        assert_eq!(js_join(base, "./x.txt"), "/tmp/hp-tool-results/x.txt");
        assert_eq!(js_join("", "/x.txt"), "/x.txt");
    }

    #[test]
    fn persist_file_uses_the_joined_path_and_only_creates_the_base_directory() {
        let results = TempResultsDir::new("result-persist-join");
        let cwd = Path::new("/tmp");
        let text = "a".repeat(300);

        // A plain leaf lands in the base directory, which the persist creates.
        let fresh = results.path().join("fresh-base");
        let host = MockResultPersistHost::new().with_tool_results_dir(fresh.clone());
        let mut block = json!({
            "type": "tool_result",
            "content": text,
            "tool_use_id": "toolu_1",
        });
        assert!(apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        let plain = fresh.join("toolu_1.txt");
        assert_eq!(std::fs::read_to_string(&plain).expect("the plain leaf lands in the dir"), text);
        assert!(
            block["content"]
                .as_str()
                .expect("string content")
                .contains(&plain.to_string_lossy().into_owned()),
            "{}",
            block["content"]
        );

        // A nested leaf's joined parent is not created: the reference creates
        // only the base directory, so the exclusive open fails ENOENT and the
        // block stays inline.
        let host = MockResultPersistHost::new().with_tool_results_dir(results.path());
        let mut block = json!({
            "type": "tool_result",
            "content": text,
            "tool_use_id": "a/b",
        });
        let original = block.clone();
        assert!(!apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        assert_eq!(block, original);
        assert!(!results.path().join("a").exists());

        // An absolute leaf joins under the base (Node path.join) and its
        // missing joined parent fails the same way; nothing lands outside the
        // base directory either. The leaf target is unique per test so the
        // check never depends on unrelated host state under the temp dir.
        let escape_target = std::env::temp_dir()
            .join(format!("hp-persist-escape-{}", uuid::Uuid::new_v4()))
            .with_extension("txt");
        let escape_id = escape_target.with_extension("");
        let mut block = json!({
            "type": "tool_result",
            "content": text,
            "tool_use_id": escape_id.to_string_lossy(),
        });
        let original = block.clone();
        assert!(!apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        assert_eq!(block, original);
        assert!(!results.path().join("tmp").exists());
        assert!(!escape_target.exists());

        // `..` normalises out of the joined path.
        let inner_host =
            MockResultPersistHost::new().with_tool_results_dir(results.path().join("inner"));
        let mut block = json!({
            "type": "tool_result",
            "content": text,
            "tool_use_id": "../escaped",
        });
        assert!(apply(
            &inner_host,
            "ReportFindings",
            false,
            false,
            None,
            &mut block,
            cwd,
            "session"
        ));
        let escaped = results.path().join("escaped.txt");
        assert_eq!(std::fs::read_to_string(&escaped).expect("the parent step normalises"), text);

        // `./x` and a plain id land directly in the directory.
        for (id, leaf) in [("./plain", "plain.txt"), ("toolu_2", "toolu_2.txt")] {
            let mut block = json!({
                "type": "tool_result",
                "content": text,
                "tool_use_id": id,
            });
            assert!(
                apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"),
                "{id}"
            );
            let path = results.path().join(leaf);
            assert_eq!(
                std::fs::read_to_string(&path).expect("the plain leaf lands in the dir"),
                text,
                "{id}"
            );
        }
    }

    #[test]
    fn the_array_content_arm_persists_pretty_json_through_the_host() {
        let results = TempResultsDir::new("result-persist-array");
        let host = MockResultPersistHost::new().with_tool_results_dir(results.path());
        let cwd = Path::new("/tmp");
        let content = json!([
            {"type": "text", "text": "a".repeat(200)},
            {"type": "text", "text": "b".repeat(200)},
        ]);
        let mut block = json!({
            "type": "tool_result",
            "content": content,
            "tool_use_id": "toolu_array",
        });
        assert!(apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        let leaf = results.path().join("toolu_array.json");
        let saved = std::fs::read_to_string(&leaf).expect("the array persists as .json");
        assert_eq!(
            saved,
            serde_json::to_string_pretty(&content).expect("the fixture serializes"),
            "the host's to_string_pretty_js spells the array content"
        );
        let content_text = block["content"].as_str().expect("string content");
        assert!(content_text.starts_with("<persisted-output>"), "{content_text}");
        assert!(content_text.contains(&leaf.to_string_lossy().into_owned()), "{content_text}");
    }

    #[test]
    fn a_host_without_pretty_json_keeps_the_array_content_inline() {
        let results = TempResultsDir::new("result-persist-array-none");
        let host = MockResultPersistHost::new()
            .with_tool_results_dir(results.path())
            .with_pretty_js_none();
        let content = json!([{"type": "text", "text": "a".repeat(300)}]);
        let mut block = json!({
            "type": "tool_result",
            "content": content,
            "tool_use_id": "toolu_none",
        });
        let original = block.clone();
        assert!(!apply(
            &host,
            "ReportFindings",
            false,
            false,
            None,
            &mut block,
            Path::new("/tmp"),
            "session"
        ));
        assert_eq!(block, original, "a serializer failure leaves the content inline");
        assert!(!results.path().join("toolu_none.json").exists());
    }

    #[test]
    fn persist_file_refuses_symlink_and_hardlink_targets_and_reuses_a_regular_file() {
        let results = TempResultsDir::new("result-persist-guards");
        let host = MockResultPersistHost::new().with_tool_results_dir(results.path());
        let cwd = Path::new("/tmp");
        let text = "a".repeat(300);

        // A regular nlink-1 file already at the path counts as persisted.
        let existing = results.path().join("toolu_regular.txt");
        std::fs::write(&existing, "existing").expect("the fixture file");
        let mut block = json!({
            "type": "tool_result",
            "content": text,
            "tool_use_id": "toolu_regular",
        });
        assert!(apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        assert_eq!(std::fs::read_to_string(&existing).expect("the existing file"), "existing");

        // An existing symlink is refused.
        let target = results.path().join("target.txt");
        std::fs::write(&target, "target").expect("the symlink target");
        let link = results.path().join("toolu_link.txt");
        std::os::unix::fs::symlink(&target, &link).expect("the symlink fixture");
        let mut block = json!({
            "type": "tool_result",
            "content": text,
            "tool_use_id": "toolu_link",
        });
        let original = block.clone();
        assert!(!apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        assert_eq!(block, original);
        assert_eq!(std::fs::read_to_string(&target).expect("the link target"), "target");

        // An existing hardlink (nlink above one) is refused.
        let original_file = results.path().join("toolu_hardlink.txt");
        std::fs::write(&original_file, "hard").expect("the hardlink source");
        let hard = results.path().join("toolu_hard.txt");
        std::fs::hard_link(&original_file, &hard).expect("the hardlink fixture");
        let mut block = json!({
            "type": "tool_result",
            "content": text,
            "tool_use_id": "toolu_hard",
        });
        let original = block.clone();
        assert!(!apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"));
        assert_eq!(block, original);
        assert_eq!(std::fs::read_to_string(&original_file).expect("the hardlink source"), "hard");
    }

    #[test]
    fn attachment_and_non_text_content_stays_inline() {
        let results = TempResultsDir::new("result-persist-attachment");
        let host = MockResultPersistHost::new().with_tool_results_dir(results.path());
        let cwd = Path::new("/tmp");
        let text = "a".repeat(300);
        for (label, content) in [
            ("image", json!([{"type": "text", "text": text}, {"type": "image", "source": {}}])),
            (
                "document",
                json!([{"type": "text", "text": text}, {"type": "document", "source": {}}]),
            ),
            ("mixed non-text", json!([{"type": "text", "text": text}, {"type": "tool"}])),
            ("none", json!(null)),
        ] {
            let mut block = json!({
                "type": "tool_result",
                "content": content,
                "tool_use_id": "toolu_1",
            });
            let original = block.clone();
            assert!(
                !apply(&host, "ReportFindings", false, false, None, &mut block, cwd, "session"),
                "{label}"
            );
            assert_eq!(block, original, "{label}");
        }
        let mut missing = json!({"type": "tool_result", "tool_use_id": "toolu_1"});
        let original = missing.clone();
        assert!(!apply(&host, "ReportFindings", false, false, None, &mut missing, cwd, "session"));
        assert_eq!(missing, original);

        assert!(has_attachment(&json!([{"type": "image"}])));
        assert!(has_attachment(&json!([{"type": "text", "text": "t"}, {"type": "document"}])));
        assert!(!has_attachment(&json!([{"type": "text", "text": "t"}])));
        assert!(!has_attachment(&json!("text")));
        assert!(!has_attachment(&json!(null)));
    }
}
