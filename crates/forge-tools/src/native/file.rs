//! The native `file` tool family: Read, Write, Edit, NotebookEdit, Glob and
//! Grep. This module owns the seam's types and host ports, the shared file
//! helpers, the moved Read, Write, Edit and NotebookEdit tools with their
//! line diff, and the moved Glob and Grep search tools.
//!
//! What the host supplies comes through [`FileHost`] and [`FileState`]: the
//! session's working directory, the read state the read-before-write
//! guard and unchanged-file check consult, the connector's permission
//! predicates and gates (`early_refusal`, `gate_write`, `gate_read`,
//! `search_gate`), the side-effect queues (conditional rules, nested
//! memories, read notices), the env and settings reads, the port-side image
//! pipeline and process helpers, and the port JSON helpers. The module
//! supplies each tool's name, description and input schema
//! ([`read::tool`], [`write::tool`], [`edit::tool`], [`notebook::tool`],
//! [`search::glob_tool`], [`search::grep_tool`]),
//! the input validation ([`write::validate_write`], [`edit::validate_edit`],
//! [`edit::edit_no_change_validation`], [`notebook::validate_notebook_edit`],
//! [`search::validate_search`]),
//! the execution ([`read::execute`], [`write::exec`], [`edit::execute`],
//! [`notebook::execute`], [`search::glob_execute`], [`search::grep_execute`])
//! and the result formatting through [`FileOutcome`].
//! A connector gate that stops a call is returned as
//! [`FileOutcome::Gate`] with the connector's [`FileStop`] untouched.

mod diff;
pub mod edit;
pub mod notebook;
mod paths;
pub mod read;
pub mod search;
pub mod write;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::native::wrap_tool_error;

pub use crate::native::js::{js_boolean_string, js_numeric_string};
pub use crate::native::paths::{normalise, resolve_path};
pub(crate) use diff::{Hunk, structured_patch};
pub use paths::{
    automount_hosts_path, candidate_automount, net_root_path, network_browse_path,
    node_normalized_display,
};
pub(crate) use paths::{node_et_spelling, search_root_defense_skip};
pub use read::{
    IMAGE_EXTENSIONS, NotebookRender, READ_WHOLE_FILE_MAX_BYTES, base64_decode, base64_encode,
    image_dimensions, image_mime, new_hex_id, notebook_render, notebook_render_with, number_lines,
    select_lines, text_block,
};
pub use search::glob_search_dir;

/// The outcome one file tool call returns.
#[derive(Debug, Clone, PartialEq)]
pub enum FileOutcome {
    /// The tool answered: its result content, structured `tool_use_result`
    /// and the line counts the connector's turn accounting consumes.
    Answered(FileResult),
    /// The tool returned an error result: the message is the content as the
    /// reference renders it.
    Failed {
        /// The rendered result content.
        message: String,
    },
    /// The tool threw: the message already carries the reference's
    /// `Error calling tool (X): ...` sentence.
    Thrown {
        /// The rendered throw message.
        message: String,
    },
    /// A connector gate stopped the call (never Allow).
    Gate(FileStop),
}

/// One answered file tool call.
#[derive(Debug, Clone, PartialEq)]
pub struct FileResult {
    /// The tool_result `content` value: a String or an array of JSON blocks.
    pub content: Value,
    /// The structured tool-specific `tool_use_result`.
    pub tool_use_result: Value,
    /// Lines the call added, counted for the connector's turn accounting.
    pub lines_added: u64,
    /// Lines the call removed, counted for the connector's turn accounting.
    pub lines_removed: u64,
}

/// The connector's answer at a permission/guard checkpoint.
#[allow(
    clippy::large_enum_variant,
    reason = "the seam carries the port's PermissionAsk shape unboxed so the connector maps it one to one"
)]
#[derive(Debug, Clone, PartialEq)]
pub enum FileGate {
    /// The gate allowed the call to continue.
    Allow,
    /// The gate stopped the call with the connector's outcome.
    Stop(FileStop),
}

/// A connector gate's stop answer.
#[allow(
    clippy::large_enum_variant,
    reason = "the seam carries the port's PermissionAsk shape unboxed so the connector maps it one to one"
)]
#[derive(Debug, Clone, PartialEq)]
pub enum FileStop {
    /// The permission layer refused the call.
    Denied {
        /// The denial message.
        message: String,
        /// The decision reason, when the gate carries one.
        reason: Option<(&'static str, String)>,
        /// The event's `tool_result_meta.non_execution_kind`.
        non_execution_kind: &'static str,
    },
    /// A settings deny rule refused the call.
    DeniedHard {
        /// The denial message.
        message: String,
    },
    /// A denial that also carries the event's `decision_reason_code`.
    DeniedWithCode {
        /// The denial message.
        message: String,
        /// The decision reason.
        reason: (&'static str, String),
        /// The event's `decision_reason_code`.
        code: &'static str,
        /// The event's `tool_result_meta.non_execution_kind`.
        non_execution_kind: &'static str,
    },
    /// Auto mode cannot allow this call from its rules alone; the classifier
    /// must review it before it runs.
    NeedsClassifier,
    /// The mode would refuse this call, and `--permission-prompt-tool` is
    /// set: the turn loop asks the client instead.
    NeedsPermission(FilePermissionAsk),
}

/// A faithful carrier of the port's `PermissionAsk`; the connector fills it
/// and maps it back one to one.
#[derive(Debug, Clone, PartialEq)]
pub struct FilePermissionAsk {
    /// The tool name the ask names.
    pub tool_name: String,
    /// The request's input: alias-coerced, with file paths resolved.
    pub input: Value,
    /// The ask decision's own message, when the gate has the reference's
    /// sentence for it.
    pub message: Option<String>,
    /// The reference omits the description on an interactive ask.
    pub description: Option<String>,
    /// The suggested permission rules.
    pub suggestions: Vec<Value>,
    /// The request omits the `permission_suggestions` field entirely.
    pub omit_suggestions: bool,
    /// The ask's decision reason.
    pub reason: Option<(&'static str, String)>,
    /// The blocked path, when the ask carries one.
    pub blocked_path: Option<String>,
    /// Interactive tools ask through the permission channel.
    pub requires_user_interaction: bool,
    /// The ask must not offer a persistent "don't ask again" rule.
    pub suppress_always_allow_rule: bool,
    /// An ask rule that forced the prompt.
    pub matched_ask_rule: Option<Value>,
}

/// One stored read entry, as the module reads it. The connector owns the
/// store (LRU, caps, seeding, restores).
#[derive(Debug, Clone, PartialEq)]
pub struct ReadEntryView {
    /// The read's own time.
    pub mtime: SystemTime,
    /// The read's requested offset.
    pub offset: Option<u64>,
    /// The read's requested limit.
    pub limit: Option<u64>,
    /// The content the read returned, capped by the connector.
    pub content: Option<String>,
    /// A content hash computed before the connector's cache cap.
    pub content_hash: Option<u64>,
    /// The reference's `isPartialView`.
    pub is_partial: bool,
}

/// One entry the module stores. The connector computes `content_hash` from
/// `content` when storing the entry (the read content is already normalized
/// with `normalize_read_content`), as the port's `ReadState::store_entry`
/// does, and applies its cache caps.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadRecord {
    /// The read's own time.
    pub mtime: SystemTime,
    /// The read's requested offset.
    pub offset: Option<u64>,
    /// The read's requested limit.
    pub limit: Option<u64>,
    /// The content the read returned.
    pub content: Option<String>,
    /// The reference's `isPartialView`.
    pub is_partial: bool,
}

/// The image pipeline's dimension limits.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageLimits {
    /// The maximum display width.
    pub max_width: u32,
    /// The maximum display height.
    pub max_height: u32,
}

/// One image's original and display dimensions.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageDimensions {
    /// The source image width.
    pub original_width: u32,
    /// The source image height.
    pub original_height: u32,
    /// The displayed image width.
    pub display_width: u32,
    /// The displayed image height.
    pub display_height: u32,
}

/// The port-side image pipeline's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageProcessing {
    /// A processed image ready to attach.
    Image {
        /// The encoded image bytes.
        bytes: Vec<u8>,
        /// The media type the block reports.
        media_type: &'static str,
        /// The image's dimensions.
        dimensions: ImageDimensions,
    },
    /// The pipeline refused the image with a message.
    Failed(String),
}

/// Everything session-shaped or connector-owned the file tools read.
pub trait FileHost: Send + Sync {
    /// The session's working directory.
    fn cwd(&self) -> &Path;

    /// The stored read entry for a path: the port's `ReadState::peek`, with
    /// no recency touch.
    fn read_entry(&self, path: &Path) -> Option<ReadEntryView>;

    /// Whether the entry came from a memory attachment
    /// (`seededFromContext`).
    fn seeded_context(&self, path: &Path) -> bool;

    /// The connector's read auto-allow predicate for a path, the port's
    /// `permission_auto_allows`: false when a bare Read deny or ask rule
    /// exists or a path-shaped Read deny or ask rule matches the path;
    /// otherwise true for `bypassPermissions`, a read spelling inside the
    /// containment or the session's own transcript directory, or an allowed
    /// spelling.
    fn permission_auto_allows(&self, path: &Path) -> bool;

    /// Whether the read-before-write guard applies for a path, the port's
    /// `write_guard_applies`: `read_guard || !permission_auto_allows(path)`,
    /// with the decoded read-baseline roster as `read_guard`.
    fn write_guard_applies(&self, path: &Path) -> bool;

    /// Whether a Read deny rule matches this path, for the Grep walk filter:
    /// the port's `permissions::rule_matches(deny, "Read", path, cwd)` (not
    /// `rule_matches_specifier`); a bare Read deny rule filters every path.
    fn read_deny_matches(&self, path: &Path) -> bool;

    /// The Read permission gate: the connector runs its whole
    /// gate/sentence/suggestion logic and answers.
    fn gate_read(
        &self,
        raw: &Value,
        resolved: &Path,
        lexical: &Path,
        shown: &str,
        tool: &'static str,
    ) -> FileGate;

    /// The write gate for Write, Edit and NotebookEdit.
    fn gate_write(
        &self,
        input: &Value,
        tool: &'static str,
        raw: &str,
        resolved: &Path,
        shown: &str,
    ) -> FileGate;

    /// The settings rules the reference evaluates before a tool's own read
    /// guard: a deny rule refuses outright, and an ask rule asks.
    fn early_refusal(
        &self,
        input: &Value,
        tool: &'static str,
        resolved: &Path,
        shown: &str,
    ) -> FileGate;

    /// The search gate: the root pre-gate, then the network ask, then the
    /// working-directory ask, in that order.
    fn search_gate(
        &self,
        tool: &'static str,
        input: &Value,
        pattern: &str,
        root: &Path,
    ) -> FileGate;

    /// Queue the conditional rules an edit to this file triggers.
    fn queue_conditional_rules(&self, file: &Path);

    /// Queue the nested memory files a read of this file reaches.
    fn queue_nested_memories(&self, file: &Path);

    /// Push a read-truncation notice for a tool-use id.
    fn push_read_notice(&self, tool_use_id: &str, notice: String);

    /// The read token cap, the port's `read_token_cap`:
    /// `CLAUDE_CODE_FILE_READ_MAX_OUTPUT_TOKENS`, JS-trimmed and parsed as an
    /// `f64`, used when above zero, with 25,000 as the default.
    fn read_token_cap(&self) -> f64;

    /// Whether the read dedup killswitch is set, the port's
    /// `cached_growth_book_value("tengu_read_dedup_killswitch")` with JS
    /// truthiness.
    fn read_dedup_killswitch(&self) -> bool;

    /// One environment value the tools read, the port's
    /// `settings::env_value`.
    fn env_value(&self, name: &str) -> Option<String>;

    /// One environment value parsed as a number, the port's
    /// `protocol::usage::numeric_value`: `Some(n)` only for its `Value(n)`
    /// arm.
    fn env_number(&self, name: &str) -> Option<f64>;

    /// The port-side image pipeline: the port's
    /// `mcp_image::process_image(bytes, &DEFAULT_IMAGE_LIMITS)`.
    fn process_image(&self, bytes: &[u8]) -> ImageProcessing;

    /// The image pipeline's limits: the port's
    /// `mcp_image::DEFAULT_IMAGE_LIMITS` dimensions (2000x2000); the
    /// 3,932,160-byte target raw size is the host's own `process_image`
    /// limit.
    fn image_limits(&self) -> ImageLimits;

    /// The API client's maximum base64 payload size, the port's
    /// `mcp_image::MAX_BASE64_SIZE` (5,242,880).
    fn max_base64_size(&self) -> usize;

    /// The session's tool-results directory, the port's
    /// `bash::tool_results_dir(cwd, session_id)`, when it has one.
    fn tool_results_dir(&self) -> Option<PathBuf>;

    /// The session's snapshot path, the port's `child_env::snapshot_path`,
    /// when it has one.
    fn snapshot_path(&self) -> Option<std::ffi::OsString>;

    /// The port's process-path resolution (`child_env::resolve_program`).
    fn resolve_program(
        &self,
        program: &str,
        path: Option<&std::ffi::OsStr>,
        working: Option<&Path>,
    ) -> std::io::Result<PathBuf>;

    /// Applies the port's environment scrubbing to a spawned command
    /// (`child_env::apply_unscrubbed`).
    fn apply_unscrubbed(&self, command: &mut std::process::Command);

    /// The port's `JSON.stringify` (`js_json::to_string`).
    fn json_to_string(&self, value: &Value) -> String;

    /// The port's lenient JSON parser (`js_json::parse_lenient`).
    fn parse_json_lenient(&self, text: &str) -> Option<Value>;

    /// The port's JSON parse-error sentence
    /// (`api::client::json_parse_error`).
    fn json_parse_error(&self, body: &str, error: &serde_json::Error) -> String;
}

/// The mutating read-state surface the executing tools use.
pub trait FileState: FileHost {
    /// The stored read entry for a path: the port's `ReadState::get`, which
    /// marks the entry most recently used.
    fn read_entry_touched(&mut self, path: &Path) -> Option<ReadEntryView>;

    /// Stores a read entry.
    fn store_read(&mut self, path: &Path, record: ReadRecord);

    /// Records the state a write leaves behind. The connector stats the
    /// written path for the file's mtime, computes `content_hash` over
    /// `normalize_read_content(content)` directly from the written content
    /// (no read-back; `None` when `content` is `None`), and stores
    /// `content: None`, `offset: None`, `limit: None` and `is_partial: false`,
    /// replacing any seeded or previous entry. The stored hash is what lets
    /// the content escape (`reopened_is_stale` / `entry_content_matches`)
    /// accept a whole-file write whose bytes still match after an external
    /// mtime touch.
    fn record_write(&mut self, path: &Path, content: Option<&str>);
}

/// The reference's `TD`: leading tabs become two spaces before the diff.
pub(crate) fn convert_tabs(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            let tabs = line.chars().take_while(|character| *character == '\t').count();
            format!("{}{}", "  ".repeat(tabs), &line[tabs..])
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The structured patch JSON the file tools record.
pub(crate) fn patch_json(hunks: &[Hunk]) -> Value {
    Value::Array(
        hunks
            .iter()
            .map(|hunk| {
                json!({
                    "oldStart": hunk.old_start,
                    "oldLines": hunk.old_lines,
                    "newStart": hunk.new_start,
                    "newLines": hunk.new_lines,
                    "lines": hunk.lines,
                })
            })
            .collect(),
    )
}

/// The added and removed line counts a patch reports.
pub(crate) fn patch_counts(patch: &Value) -> (u64, u64) {
    let mut added = 0;
    let mut removed = 0;
    for hunk in patch.as_array().into_iter().flatten() {
        for line in hunk["lines"].as_array().into_iter().flatten() {
            match line.as_str().and_then(|line| line.chars().next()) {
                Some('+') => added += 1,
                Some('-') => removed += 1,
                _ => {}
            }
        }
    }
    (added, removed)
}

/// `HIn`: a content hash, computed before the cache's byte cap.
pub fn content_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The content the stale check compares: a UTF-8 BOM is stripped and CRLF
/// folds to LF.
pub fn normalize_read_content(text: &str) -> String {
    text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n")
}

/// The text a file's bytes carry for the write tools. A UTF-16LE BOM selects
/// that encoding and stays in the decoded text as U+FEFF; every other
/// spelling decodes as UTF-8 lossily.
pub fn decode_file_bytes(bytes: &[u8]) -> (String, bool) {
    if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xfe {
        let units: Vec<u16> =
            bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        (String::from_utf16_lossy(&units), true)
    } else {
        (String::from_utf8_lossy(bytes).into_owned(), false)
    }
}

/// UTF-16LE bytes for the exact text; a leading U+FEFF stays as the BOM and
/// nothing is added.
pub(crate) fn encode_utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()
}

/// The errno vocabulary Node reports.
pub(crate) fn node_error_code(error: &std::io::Error) -> Option<(&'static str, &'static str)> {
    match error.raw_os_error() {
        Some(libc::EPERM) => Some(("EPERM", "operation not permitted")),
        Some(libc::ENOENT) => Some(("ENOENT", "no such file or directory")),
        Some(libc::EACCES) => Some(("EACCES", "permission denied")),
        Some(libc::ENOTDIR) => Some(("ENOTDIR", "not a directory")),
        Some(libc::EISDIR) => Some(("EISDIR", "illegal operation on a directory")),
        Some(libc::ENAMETOOLONG) => Some(("ENAMETOOLONG", "name too long")),
        Some(libc::ELOOP) => Some(("ELOOP", "too many symbolic links encountered")),
        Some(libc::ENOSPC) => Some(("ENOSPC", "no space left on device")),
        Some(libc::EIO) => Some(("EIO", "i/o error")),
        Some(libc::EROFS) => Some(("EROFS", "read-only file system")),
        Some(libc::EFBIG) => Some(("EFBIG", "file too large")),
        Some(libc::EDQUOT) => Some(("EDQUOT", "disk quota exceeded")),
        Some(libc::EBUSY) => Some(("EBUSY", "resource busy or locked")),
        Some(libc::ENFILE) => Some(("ENFILE", "file table overflow")),
        Some(libc::EMFILE) => Some(("EMFILE", "too many open files")),
        _ => None,
    }
}

/// Node's `mkdirSync(dir, {recursive: true})`: the missing ancestors are
/// created one level at a time from the deepest existing one, so a refusal
/// names the first component it tried (`/net` for `/net/probe`), where a
/// `create_dir_all` failure would be reported against the target's immediate
/// parent (measured 2026-11-26, row 095abf61).
pub(crate) fn create_parents(path: &Path) -> Result<(), (std::io::Error, PathBuf)> {
    let mut missing: Vec<&Path> = Vec::new();
    let mut current = path;
    loop {
        if current.exists() {
            break;
        }
        missing.push(current);
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent,
            _ => break,
        }
    }
    for dir in missing.iter().rev() {
        // A concurrent creation is not a failure, as Node's own recursive
        // walk treats EEXIST.
        if let Err(error) = std::fs::create_dir(dir)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err((error, dir.to_path_buf()));
        }
    }
    Ok(())
}

/// A filesystem error as Node reports it.
pub fn node_error(error: &std::io::Error, syscall: &str, path: &str) -> String {
    node_error_code(error).map_or_else(
        || error.to_string(),
        |(code, message)| format!("{code}: {message}, {syscall} '{path}'"),
    )
}

/// A filesystem error as Node reports it for a descriptor operation, which
/// names no path: `ENOSPC: no space left on device, write`.
pub fn node_error_no_path(error: &std::io::Error, syscall: &str) -> String {
    node_error_code(error).map_or_else(
        || error.to_string(),
        |(code, message)| format!("{code}: {message}, {syscall}"),
    )
}

/// `vR`: markdown files keep their trailing whitespace.
#[allow(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "the path is lowercased before the reference's extension comparison"
)]
pub(crate) fn is_markdown(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".mdx")
}

/// JS `\s`, which includes the BOM.
fn js_space(character: char) -> bool {
    character.is_whitespace() || character == '\u{feff}'
}

/// `TR`: strip trailing whitespace from every line, keeping each line's own
/// ending.
pub(crate) fn strip_trailing_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let ending = match bytes[index] {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => Some(2),
            b'\r' | b'\n' => Some(1),
            _ => None,
        };
        if let Some(length) = ending {
            let segment = &text[start..index];
            out.push_str(segment.trim_end_matches(js_space));
            out.push_str(&text[index..index + length]);
            index += length;
            start = index;
            continue;
        }
        index += 1;
    }
    if start < text.len() {
        out.push_str(text[start..].trim_end_matches(js_space));
    }
    out
}

/// A text's length in UTF-16 units, the unit the reference's size caps use.
pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The longest prefix of `text` whose UTF-16 length does not pass `units`, the
/// unit the reference's string `.length` and `slice(0, units)` count. Its
/// `slice` may end mid-pair, and it drops the dangling high surrogate, which
/// leaves exactly this prefix.
pub(crate) fn utf16_prefix(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        used += character.len_utf16();
        if used > units {
            return &text[..index];
        }
    }
    text
}

/// The reference's extension divisor `T` for the token estimate: JSON's
/// extensions halve the UTF-16 length, everything else quarters it.
pub(crate) fn token_estimate_divisor(path: &str) -> f64 {
    let extension = std::path::Path::new(path)
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "json" | "jsonl" | "jsonc" => 2.0,
        _ => 4.0,
    }
}

/// The reference's size rendering for the edit cap: `293KB`, `3.1MB`, `1GB`.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the reference renders the byte cap through JavaScript number formatting"
)]
pub(crate) fn format_bytes(bytes: usize) -> String {
    let bytes = bytes as f64;
    if bytes < 1024.0 {
        format!("{}B", bytes as u64)
    } else if bytes < 1_048_576.0 {
        format!("{}KB", (bytes / 1024.0).round() as u64)
    } else if bytes < 1_073_741_824.0 {
        format!("{:.1}MB", bytes / 1_048_576.0)
    } else {
        format!("{:.1}GB", bytes / 1_073_741_824.0)
    }
}

/// The reference's `Dt`: bytes, KB, MB or GB, with a `.0` fraction stripped.
/// The notebook and PDF sizes call this half-even rule (`format!("{value:.1}")`,
/// 1280 bytes renders `1.2KB`), while the Read byte caps and the image
/// refusals call `crate::native::web::byte_size`, which keeps the tied
/// toFixed-away rule (`1.3KB`); the token-cap and notice messages render their
/// counts through `js_float_string` instead. Both rules existed separately in
/// the port, so neither is changed here.
#[allow(
    clippy::cast_precision_loss,
    reason = "the reference's byte-size rendering is a JavaScript number computation"
)]
pub fn js_byte_size(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 1.0 {
        return format!("{bytes} bytes");
    }
    let strip = |value: f64| {
        let text = format!("{value:.1}");
        text.strip_suffix(".0").map_or(text.clone(), str::to_owned)
    };
    if kb < 1024.0 {
        return format!("{}KB", strip(kb));
    }
    let mb = kb / 1024.0;
    if mb < 1024.0 {
        return format!("{}MB", strip(mb));
    }
    format!("{}GB", strip(mb / 1024.0))
}

/// The reference's JavaScript `parseInt` over a decimal spelling.
pub fn js_parse_int(text: &str) -> Option<i64> {
    let text = text.trim_start();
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
    let digits: String = chars.take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let value: i64 = digits.parse().ok()?;
    Some(if negative { -value } else { value })
}

/// A guarded open's answer: the handle, a missing path, or a node class the
/// read paths refuse.
pub(crate) enum GuardedOpen {
    /// A regular file or directory handle opened non-blocking.
    File(std::fs::File),
    /// The path did not exist.
    Missing,
    /// A device, FIFO or socket.
    Special,
}

/// Opens a path non-blocking and checks its class on the opened descriptor, so
/// a regular file swapped for a FIFO after any stat cannot block the read. A
/// regular file that itself blocks on read (a procfs entry, a wedged remote
/// mount) is outside this guard.
pub(crate) fn open_guarded(path: &Path) -> std::io::Result<GuardedOpen> {
    use std::os::unix::fs::OpenOptionsExt;
    let file =
        match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(GuardedOpen::Missing);
            }
            Err(error) => return Err(error),
        };
    let metadata = file.metadata()?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Ok(GuardedOpen::Special);
    }
    Ok(GuardedOpen::File(file))
}

/// The refusal a read path reports for a device, FIFO or socket.
pub(crate) fn special_file_refusal(raw: &str, behaviour: &str) -> String {
    format!("{raw} exists but is not a regular file (a device, FIFO or socket). {behaviour}")
}

/// An atomic write's failure with the path its node error names: the temp
/// file for a temp-file failure, the target otherwise.
#[derive(Debug)]
pub(crate) struct AtomicWriteError {
    /// The underlying error.
    pub(crate) error: std::io::Error,
    /// The path the node error names.
    pub(crate) path: PathBuf,
}

/// The reference's atomic write: a temp file beside the target, fsync, rename
/// over it, then an on-disk size check. The existing file's mode is kept.
pub(crate) fn atomic_write(path: &Path, content: &[u8]) -> Result<(), AtomicWriteError> {
    atomic_write_inner(path, content, None)
}

/// The shared atomic write. `new_file_mode` is the reference's mode for a new
/// target (`0o600` from the config writer), passed to the temp file's open
/// only when the target does not exist yet; an existing target keeps its own
/// mode.
fn atomic_write_inner(
    path: &Path,
    content: &[u8],
    new_file_mode: Option<u32>,
) -> Result<(), AtomicWriteError> {
    use std::fmt::Write as _;
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let failure =
        |error: std::io::Error, at: &Path| AtomicWriteError { error, path: at.to_path_buf() };
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(failure(
            std::io::Error::other(format!(
                "Refusing to write {}: it is a symbolic link.",
                path.display()
            )),
            path,
        ));
    }
    let file_name = path
        .file_name()
        .map_or_else(|| "file".to_owned(), |name| name.to_string_lossy().into_owned());
    let random = uuid::Uuid::new_v4();
    let mut suffix = String::with_capacity(12);
    for byte in &random.as_bytes()[..6] {
        let _ = write!(suffix, "{byte:02x}");
    }
    let temp = path.with_file_name(format!("{file_name}.tmp.{}.{suffix}", std::process::id()));
    let mode = std::fs::metadata(path)
        .ok()
        .map(|metadata| std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()));
    // The reference passes its mode for a new target to the temp file's own
    // open (`n.mode`), so the store is created 0600 rather than under the
    // process umask.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    if mode.is_none()
        && let Some(created) = new_file_mode
    {
        options.mode(created);
    }
    let mut file = match options.open(&temp) {
        Ok(file) => file,
        // A directory that refuses the temp file (a read-only directory with
        // a writable target) still accepts the reference's in-place write. If
        // that open fails the reference rethrows the temp-open error, naming
        // the temp file; only a write after it opened gets a sentence of its
        // own.
        Err(temp_error) if temp_fallback(temp_error.raw_os_error(), path.exists()) => {
            let Ok(mut in_place) =
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(path)
            else {
                return Err(failure(temp_error, &temp));
            };
            if let Err(error) = in_place.write_all(content) {
                let _ = std::fs::remove_file(&temp);
                return Err(failure(
                    std::io::Error::other(format!(
                        "{} (atomic write failed first: {})",
                        node_error_no_path(&error, "write"),
                        node_error(&temp_error, "open", &temp.to_string_lossy())
                    )),
                    path,
                ));
            }
            if let Err(error) = in_place.sync_all()
                && !fs_operation_ignored(&error)
            {
                let _ = std::fs::remove_file(&temp);
                return Err(failure(
                    std::io::Error::other(format!(
                        "{} (atomic write failed first: {})",
                        node_error_no_path(&error, "fsync"),
                        node_error(&temp_error, "open", &temp.to_string_lossy())
                    )),
                    path,
                ));
            }
            drop(in_place);
            return verify_write_size(path, content.len()).map_err(|error| failure(error, path));
        }
        Err(error) => return Err(failure(error, &temp)),
    };
    if let Some(mode) = mode
        && let Err(error) = file.set_permissions(std::fs::Permissions::from_mode(mode))
        && !fs_operation_ignored(&error)
    {
        let _ = std::fs::remove_file(&temp);
        return Err(failure(std::io::Error::other(node_error_no_path(&error, "fchmod")), &temp));
    }
    if let Err(error) = file.write_all(content) {
        let _ = std::fs::remove_file(&temp);
        return Err(failure(std::io::Error::other(node_error_no_path(&error, "write")), &temp));
    }
    if let Err(error) = file.sync_all()
        && !fs_operation_ignored(&error)
    {
        let _ = std::fs::remove_file(&temp);
        return Err(failure(std::io::Error::other(node_error_no_path(&error, "fsync")), &temp));
    }
    drop(file);
    if let Err(error) = std::fs::rename(&temp, path) {
        // A rename can fail on filesystems the reference falls back for
        // (cross-device, permissions, busy, existing); it then writes in
        // place. An in-place open failure rethrows the rename error; only a
        // write after it opened takes the truncated sentence.
        let fallback = rename_fallback(error.raw_os_error());
        if fallback {
            let Ok(mut in_place) =
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(path)
            else {
                let _ = std::fs::remove_file(&temp);
                return Err(failure(error, path));
            };
            let written = in_place.write_all(content).and_then(|()| match in_place.sync_all() {
                Ok(()) => Ok(()),
                Err(error) if fs_operation_ignored(&error) => Ok(()),
                Err(error) => Err(error),
            });
            drop(in_place);
            if let Err(inner) = written {
                let _ = std::fs::remove_file(path);
                let code = inner.raw_os_error().map_or_else(
                    || inner.to_string(),
                    |code| match code {
                        1 => "EPERM".to_owned(),
                        13 => "EACCES".to_owned(),
                        16 => "EBUSY".to_owned(),
                        17 => "EEXIST".to_owned(),
                        18 => "EXDEV".to_owned(),
                        28 => "ENOSPC".to_owned(),
                        30 => "EROFS".to_owned(),
                        other => format!("E{other}"),
                    },
                );
                return Err(failure(
                    std::io::Error::other(format!(
                        "Write to {} failed ({code}) after the target was truncated. The new content was preserved at {}.",
                        path.display(),
                        temp.display()
                    )),
                    path,
                ));
            }
            let _ = std::fs::remove_file(&temp);
            verify_write_size(path, content.len()).map_err(|error| failure(error, path))?;
            return Ok(());
        }
        let _ = std::fs::remove_file(&temp);
        return Err(failure(error, path));
    }
    verify_write_size(path, content.len()).map_err(|error| failure(error, path))
}

/// The connector's config-store writer: the reference's config write
/// (`allowSymlink`) follows a symlinked store, so the link's target is
/// written, where `atomic_write` refuses a symlink. The atomic write keeps
/// an existing target's mode.
pub fn write_config_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    write_config_file_mode(path, content, None)
}

/// The connector's config-store writer with the reference's new-store mode
/// (`0o600`). The mode applies on the temp file's open only when the target
/// does not exist yet; an existing target keeps its own mode, where
/// `atomic_write` always preserves the existing mode and refuses a symlink.
/// Like `write_config_file`, a symlinked store writes the link's target.
pub fn write_config_file_mode(
    path: &Path,
    content: &[u8],
    new_file_mode: Option<u32>,
) -> std::io::Result<()> {
    let target = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    };
    atomic_write_inner(&target, content, new_file_mode).map_err(|failure| failure.error)
}

/// The errno values a rename falls back for: cross-device, a permission
/// refusal, a busy or existing target.
pub(crate) fn rename_fallback(code: Option<i32>) -> bool {
    matches!(code, Some(1 | 16 | 17 | 18))
}

/// A temp-file failure falls back to the in-place write only for EACCES on an
/// existing target; the rename fallback set does not apply here.
pub(crate) fn temp_fallback(code: Option<i32>, target_existed: bool) -> bool {
    code == Some(13) && target_existed
}

/// Verifies the target's on-disk size after a write.
pub(crate) fn verify_write_size(path: &Path, expected: usize) -> std::io::Result<()> {
    let size = std::fs::metadata(path)?.len();
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the expected byte length is a usize written in memory and compared on disk"
    )]
    let expected_u64 = expected as u64;
    if size != expected_u64 {
        return Err(std::io::Error::other(format!(
            "Write verification failed: {} is {size} bytes on disk, expected {expected}. The filesystem may have silently truncated the write (network drive / cloud sync).",
            path.display()
        )));
    }
    Ok(())
}

/// The reference's `IEe`: a filesystem that does not support fchmod or fsync
/// answers one of these, and the write continues.
fn fs_operation_ignored(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP | libc::EPERM | libc::ENOSYS))
}

/// How a tool treats a partial-view entry in the read-before-write guard.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PartialPolicy {
    /// A partial view refuses regardless of the guard (Write's `ETn`).
    Always,
    /// A partial view is ignored; only a missing entry refuses
    /// (NotebookEdit's validateInput). Edit handles its own gated branch.
    Ignore,
}

/// How a tool decides a read entry is stale once the mtime has moved.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum StaleMode {
    /// NotebookEdit's plain mtime comparison: no content escape.
    MtimeOnly,
    /// Write's whole-file escape: reopen the path non-blocking and compare the
    /// bytes the read recorded.
    Reopened,
}

/// The read-before-write guard. The missing-entry and partial-view refusals
/// are gated by `guard` per the tool's policy; the staleness branch runs
/// whenever a read entry is usable.
pub(crate) fn require_read(
    resolved: &Path,
    host: &mut dyn FileState,
    guard: bool,
    partial: PartialPolicy,
    stale: StaleMode,
) -> Option<FileOutcome> {
    let entry = host.read_entry_touched(resolved);
    require_read_entry(resolved, entry.as_ref(), guard, partial, stale)
}

/// The same guard for the pre-hook validation, which holds a shared host;
/// the read-state lookup does not touch the recency order.
pub(crate) fn require_read_peek(
    resolved: &Path,
    host: &dyn FileHost,
    guard: bool,
    partial: PartialPolicy,
    stale: StaleMode,
) -> Option<FileOutcome> {
    let entry = host.read_entry(resolved);
    require_read_entry(resolved, entry.as_ref(), guard, partial, stale)
}

fn require_read_entry(
    resolved: &Path,
    entry: Option<&ReadEntryView>,
    guard: bool,
    partial: PartialPolicy,
    stale: StaleMode,
) -> Option<FileOutcome> {
    let missing = || FileOutcome::Failed {
        message: wrap_tool_error("File has not been read yet. Read it first before writing to it."),
    };
    match entry {
        None => guard.then(missing),
        Some(entry) => {
            let refuses = match partial {
                PartialPolicy::Always => entry.is_partial,
                PartialPolicy::Ignore => false,
            };
            if refuses {
                return Some(missing());
            }
            let stale = match stale {
                StaleMode::MtimeOnly => entry_mtime_moved(entry, resolved),
                StaleMode::Reopened => reopened_is_stale(entry, resolved),
            };
            stale.then(|| FileOutcome::Failed {
                message: wrap_tool_error(
                    "File has been modified since read, either by the user or by a linter. Read it again before attempting to write it.",
                ),
            })
        }
    }
}

/// Whether the file's mtime moved past the recorded read time. A missing stat
/// counts as fresh.
pub(crate) fn entry_mtime_moved(entry: &ReadEntryView, resolved: &Path) -> bool {
    std::fs::metadata(resolved)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|mtime| mtime > entry.mtime)
}

/// Write's staleness: a whole-file read reopens the path and compares the
/// bytes; a partial view or a range is stale on any mtime move. The reopen is
/// non-blocking, so a node swapped for a FIFO cannot block the check.
pub(crate) fn reopened_is_stale(entry: &ReadEntryView, resolved: &Path) -> bool {
    if !entry_mtime_moved(entry, resolved) {
        return false;
    }
    // The content escape applies only to a read that covered the whole file
    // (`LW`): a partial view or a range is stale once the mtime moves on.
    if !covers_whole_file(entry) {
        return true;
    }
    let Ok(GuardedOpen::File(mut file)) = open_guarded(resolved) else {
        return true;
    };
    let mut bytes = Vec::new();
    if std::io::Read::read_to_end(&mut file, &mut bytes).is_err() {
        return true;
    }
    let (decoded, utf16le) = decode_file_bytes(&bytes);
    let current = if utf16le {
        decoded
    } else {
        decoded.strip_prefix('\u{feff}').unwrap_or(&decoded).to_owned()
    };
    !entry_content_matches(entry, &current)
}

/// The content escape for a whole-file read: the recorded content still matches
/// the bytes the caller holds.
pub(crate) fn entry_content_matches(entry: &ReadEntryView, current: &str) -> bool {
    let current = normalize_read_content(current);
    match (entry.content_hash, entry.content.as_deref()) {
        (Some(recorded), _) => content_hash(&current) == recorded,
        (None, Some(recorded)) => current == recorded,
        (None, None) => false,
    }
}

/// `LW`: the read covered the whole file, so its content can be compared
/// against the file on disk.
pub(crate) fn covers_whole_file(entry: &ReadEntryView) -> bool {
    if entry.offset.unwrap_or(1) > 1 || entry.is_partial {
        return false;
    }
    match entry.limit {
        None => true,
        Some(limit) => entry.content.as_deref().is_some_and(|content| {
            !content.is_empty()
                && usize::try_from(limit)
                    .is_ok_and(|limit| content.matches('\n').count() + 1 < limit)
        }),
    }
}

/// The reference's JavaScript truthiness, for the tools that accept
/// boolean-ish values.
pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// The message a file write reports as the file state current in context.
const FILE_STATE_CURRENT: &str =
    " (file state is current in your context \u{2014} no need to Read it back)";
