//! `Read`: read a file from the local filesystem, including images, PDFs and
//! Jupyter notebooks.
//!
//! The module owns the tool's description, schema, execution and result
//! formatting; the connector keeps the permission gate
//! ([`FileHost::gate_read`]), the read state behind [`FileState`], the
//! truncation notices ([`FileHost::push_read_notice`]), the nested-memory
//! queues and the port-side image pipeline and process helpers.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::time::SystemTime;

use serde_json::{Map, Value, json};

use super::notebook::{
    NOTEBOOK_CONTENT_MAX, NOTEBOOK_INVALID, NOTEBOOK_JQ_HINT, NOTEBOOK_MAX, notebook_size_refusal,
};
use super::{
    FileGate, FileHost, FileOutcome, FileResult, FileState, GuardedOpen, ImageDimensions,
    ImageProcessing, ReadRecord, automount_hosts_path, is_truthy, js_byte_size, js_parse_int,
    net_root_path, network_browse_path, node_error, normalize_read_content, open_guarded,
    resolve_path, token_estimate_divisor, utf16_len, utf16_prefix,
};
use crate::native::js::js_float_string;
use crate::native::{NativeTool, wrap_tool_error};

/// The Read tool's advertisement: its captured name, description and input
/// schema.
pub fn tool() -> NativeTool {
    NativeTool {
        name: "Read".to_owned(),
        description: READ_DESCRIPTION.to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "file_path": {
                    "description": "The absolute path to the file to read",
                    "type": "string"
                },
                "offset": {
                    "description": "The line number to start reading from. Only provide if the file is too large to read at once",
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 9_007_199_254_740_991_u64
                },
                "limit": {
                    "description": "The number of lines to read. Only provide if the file is too large to read at once.",
                    "type": "integer",
                    "exclusiveMinimum": 0,
                    "maximum": 9_007_199_254_740_991_u64
                },
                "pages": {
                    "description": "Page range for PDF files (e.g., \"1-5\", \"3\", \"10-20\"). Only applicable to PDF files. Maximum 20 pages per request.",
                    "type": "string"
                }
            },
            "required": [
                "file_path"
            ],
            "additionalProperties": false
        }),
    }
}

/// The captured Read description; `\u{2026}` and `\u{2014}` are the
/// reference's ellipsis and em dash.
const READ_DESCRIPTION: &str = "Reads a file from the local filesystem.\n\n- `file_path` must be an absolute path.\n- Reads up to 2000 lines by default.\n- When you already know which part of the file you need, only read that part. This can be important for larger files.\n- Results are returned using cat -n format, with line numbers starting at 1\n- Reads images (PNG, JPG, \u{2026}) and presents them visually. Reads PDFs via the `pages` parameter (e.g. \"1-5\", max 20 pages/request; required for PDFs over 10 pages). Reads Jupyter notebooks (.ipynb) as cells with outputs.\n- Reading a directory, a missing file, or an empty file returns an error or system reminder rather than content.\n- Do NOT re-read a file you just edited to verify \u{2014} Edit/Write would have errored if the change failed, and the harness tracks file state for you.";

/// `$_e`: a finite number or a numeric string, with a single-element array
/// unwrapped first.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the reference truncates a JavaScript number to an integer"
)]
fn coerce_number(value: &Value) -> Option<i64> {
    let value = match value {
        Value::Array(items) if items.len() == 1 => &items[0],
        other => other,
    };
    match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            number.as_f64().filter(|value| value.is_finite()).map(|value| value as i64)
        }),
        Value::String(text) => {
            let trimmed = text.trim();
            let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
            (!digits.is_empty() && digits.chars().all(|character| character.is_ascii_digit()))
                .then(|| trimmed.parse().ok())
                .flatten()
        }
        _ => None,
    }
}

/// The reference's input-validation sentence, wrapped.
fn input_validation_error(tool: &str, field: &str, expected: &str, provided: &str) -> String {
    wrap_tool_error(&format!(
        "InputValidationError: {tool} failed due to the following issue:\nThe parameter `{field}` type is expected as `{expected}` but provided as `{provided}`"
    ))
}

/// The reference's device-file refusal set.
fn device_path(path: &Path) -> bool {
    const DEVICES: &[&str] = &[
        "/dev/zero",
        "/dev/random",
        "/dev/urandom",
        "/dev/full",
        "/dev/stdin",
        "/dev/tty",
        "/dev/console",
        "/dev/stdout",
        "/dev/stderr",
        "/dev/fd/0",
        "/dev/fd/1",
        "/dev/fd/2",
    ];
    let text = path.to_string_lossy();
    if DEVICES.contains(&text.as_ref()) {
        return true;
    }
    if text.starts_with("/proc/")
        && (text.ends_with("/fd/0") || text.ends_with("/fd/1") || text.ends_with("/fd/2"))
    {
        return true;
    }
    if let Some(rest) = text.strip_prefix("/proc/")
        && let Some((_pid, leaf)) = rest.split_once('/')
        && !leaf.contains('/')
        && matches!(leaf, "environ" | "cmdline" | "auxv" | "maps" | "mem" | "stat")
    {
        return true;
    }
    false
}

/// The reference's `sn`: newline-separated line count.
fn newline_count(text: &str) -> u64 {
    text.matches('\n').count() as u64
}

/// The reference's paging arithmetic on an over-cap whole read: start at
/// `floor(lines * cap / tokens * 0.85)` lines, shrink by 0.7 up to six times
/// while the slice's estimate still passes the cap, and fall back to a
/// character slice (flagged as not line-pageable) for very long lines.
/// Every length in this arithmetic is UTF-16 code units (the reference's
/// string `.length`).
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the reference pages UTF-16 lengths through JavaScript number arithmetic"
)]
fn page_read_content(text: &str, tokens: u64, cap: f64, total_lines: u64) -> (String, u64, bool) {
    let chars_per_token = (utf16_len(text) as f64 / (tokens.max(1) as f64)).max(0.5);
    let estimate = |slice: &str| utf16_len(slice) as f64 / chars_per_token;
    let lines: Vec<&str> = text.split('\n').collect();
    let count = ((lines.len() as f64 * cap / (tokens.max(1) as f64)) * 0.85).floor();
    let mut count = count.max(1.0).min(lines.len() as f64) as usize;
    let mut shown = lines[..count].join("\n");
    for _ in 0..6 {
        if estimate(&shown) <= cap || count <= 1 {
            break;
        }
        count = ((count as f64) * 0.7).floor().max(1.0) as usize;
        shown = lines[..count].join("\n");
    }
    let mut char_mode = false;
    if estimate(&shown) > cap || shown.trim().is_empty() {
        let mut budget = (cap * chars_per_token * 0.85).floor().max(1.0) as usize;
        for _ in 0..6 {
            shown.clear();
            shown.push_str(utf16_prefix(text, budget));
            if estimate(&shown) <= cap {
                break;
            }
            budget = ((budget as f64) * 0.7).floor().max(1.0) as usize;
        }
        char_mode = true;
    }
    let reported = if char_mode { newline_count(&shown) + 1 } else { count as u64 };
    let _ = total_lines;
    (shown, reported, char_mode)
}

/// The reference's whole-file read cap (`J5().maxSizeBytes`): 256KB.
pub const READ_WHOLE_FILE_MAX_BYTES: u64 = 262_144;

/// The reference's text-read path: a whole read below the streaming
/// threshold, else the selected line range.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the reference reads and pages the text through JavaScript number arithmetic"
)]
pub fn execute(
    input: &Value,
    host: &mut dyn FileState,
    tool_use_id: &str,
    read_token_count: Option<u64>,
) -> FileOutcome {
    // A file_path of the wrong type (or missing) is an input-validation
    // failure, before any path work.
    let Some(raw) = input["file_path"].as_str() else {
        return FileOutcome::Failed {
            message: input_validation_error("Read", "file_path", "string", "unknown"),
        };
    };
    // `coerceInput`: numbers and numeric strings pass, a single-element array
    // unwraps, a negative offset is dropped, a non-positive limit is dropped,
    // and `length` stands in for a missing limit.
    let mut offset = coerce_number(&input["offset"]).unwrap_or(1);
    if offset < 0 {
        offset = 1;
    }
    let offset = u64::try_from(offset).unwrap_or(1);
    let mut limit = coerce_number(&input["limit"]).filter(|value| *value > 0);
    if limit.is_none() {
        limit = coerce_number(&input["length"]).filter(|value| *value > 0);
    }
    let limit = limit.and_then(|value| u64::try_from(value).ok());

    let lexical = resolve_path(raw, host.cwd());
    // The automount and browse spellings take their defense ask before any
    // filesystem walk: canonicalizing /net triggers the DNS lookup and NFS
    // mount the check exists to avoid. The reference's `pa` short-circuits on
    // the same two predicates and never walks (measured 2026-11-27, row
    // a2bce6a6).
    let spelling = lexical.to_string_lossy();
    let no_walk = automount_hosts_path(&spelling)
        || net_root_path(&spelling)
        || network_browse_path(&spelling);
    let canonical = if no_walk { None } else { lexical.canonicalize().ok() };
    // The sentence prints the normalized spelling with its trailing slash
    // preserved, as the reference's `path.normalize` does (measured 2026-11-27).
    let shown = {
        let shown = lexical.to_string_lossy().into_owned();
        if raw.ends_with('/') && !shown.ends_with('/') { format!("{shown}/") } else { shown }
    };
    let extension = Path::new(raw)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    // Validation order: device files and binary extensions are refused before
    // existence and permission.
    if device_path(&lexical) {
        return FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "Cannot read '{raw}': this device file would block or produce infinite output."
            )),
        };
    }
    if BINARY_EXTENSIONS.contains(&extension.as_str()) {
        return FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "This tool cannot read binary files. The file appears to be a binary {extension} file. Please use appropriate tools for binary file analysis."
            )),
        };
    }
    // The permission decision uses the resolved identity, so a symlink cannot
    // be swapped between the check and the read.
    let check_path = canonical.as_deref().unwrap_or(&lexical);
    if let FileGate::Stop(stop) = host.gate_read(input, check_path, &lexical, &shown, "Read") {
        return FileOutcome::Gate(stop);
    }
    // A Read activates the conditional `.claude/rules` files whose globs match
    // the read path, whether or not the read then succeeds (measured: a
    // missing path and a directory's EISDIR both activate).
    host.queue_conditional_rules(&lexical);

    let metadata = match std::fs::metadata(&lexical) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return FileOutcome::Failed {
                message: format!(
                    "File does not exist. Note: your current working directory is {}.",
                    host.cwd()
                        .canonicalize()
                        .unwrap_or_else(|_| host.cwd().to_path_buf())
                        .to_string_lossy()
                ),
            };
        }
        Err(error) => {
            return FileOutcome::Failed { message: node_error(&error, "open", &shown) };
        }
    };
    if extension == ".ipynb" {
        // The reference dispatches the notebook reader first; it stats and
        // refuses a non-regular node itself, and a directory reads as empty.
        return read_notebook(raw, &lexical, &metadata, host, read_token_count);
    }
    if metadata.is_dir() {
        return FileOutcome::Failed {
            message: format!("EISDIR: illegal operation on a directory, read '{shown}'"),
        };
    }
    if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        return read_image(&lexical, &shown, &metadata, host);
    }
    if extension == ".pdf" {
        let pages = input["pages"].as_str();
        return read_pdf(&lexical, &shown, &metadata, pages, host);
    }

    // The unchanged-file checks, in the reference's order. A memory
    // attachment seeds the entry with `seededFromContext`, so a whole-file
    // Read answers with the reminder that the content is already in the
    // model's context rather than re-reading it. The killswitch treats the
    // gate-true case as no previous entry for both checks.
    let mtime = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let dedup_disabled = host.read_dedup_killswitch();
    if !dedup_disabled
        && offset == 1
        && limit.is_none()
        && host.seeded_context(&lexical)
        && let Some(previous) = host.read_entry_touched(&lexical)
        && !previous.is_partial
        && previous.mtime == mtime
    {
        return FileOutcome::Answered(FileResult {
            content: Value::String(seeded_context_reminder(&lexical.to_string_lossy())),
            tool_use_result: json!({
                "type": "file_unchanged",
                "file": {"filePath": lexical.to_string_lossy()},
                "source": "seeded",
            }),
            lines_added: 0,
            lines_removed: 0,
        });
    }
    // The unchanged-file check (`Be && !Be.isPartialView && Be.offset !==
    // undefined && Be.offset === offset && Be.limit === limit` with the mtime
    // unchanged): only an earlier READ answers from its result. A Write or
    // Edit clears the offset, so the first Read after one returns the content
    // and only a repeat of that Read is suppressed.
    if !dedup_disabled
        && let Some(previous) = host.read_entry_touched(&lexical)
        && !previous.is_partial
        && previous.offset == Some(offset)
        && previous.limit == limit
        && previous.mtime == mtime
    {
        return FileOutcome::Answered(FileResult {
            content: Value::String(UNCHANGED_READ.to_owned()),
            tool_use_result: json!({
                "type": "file_unchanged",
                "file": {"filePath": raw},
            }),
            lines_added: 0,
            lines_removed: 0,
        });
    }

    // A whole-file read over the byte cap is refused before reading; the
    // selected-range cap and the token cap apply to the returned content.
    // Both messages render their size with the reference's `Dt`
    // (`forge_tools::native::web::byte_size`): one decimal, a trailing `.0`
    // dropped.
    let whole = offset <= 1 && limit.is_none();
    if whole && metadata.len() > READ_WHOLE_FILE_MAX_BYTES {
        return FileOutcome::Failed {
            message: format!(
                "File content ({}) exceeds maximum allowed size (256KB). Use offset and limit parameters to read specific portions of the file, or search for specific content instead of reading the whole file.",
                crate::native::web::byte_size(metadata.len())
            ),
        };
    }
    // A non-regular file (FIFO, socket, device) reads as empty; opening it
    // would block the turn.
    let bytes = if metadata.is_file() {
        match open_guarded(&lexical) {
            Ok(GuardedOpen::File(mut file)) => {
                let mut bytes = Vec::new();
                match std::io::Read::read_to_end(&mut file, &mut bytes) {
                    Ok(_) => bytes,
                    Err(error) => {
                        return FileOutcome::Failed { message: node_error(&error, "open", &shown) };
                    }
                }
            }
            // A missing or swapped node reads as empty, the same choice.
            Ok(GuardedOpen::Missing | GuardedOpen::Special) => Vec::new(),
            Err(error) => {
                return FileOutcome::Failed { message: node_error(&error, "open", &shown) };
            }
        }
    } else {
        // The pre-existing empty-read choice for a non-regular text path; it
        // stays as recorded in FINDINGS.
        Vec::new()
    };
    // An image signature selects the image path whatever the extension says.
    // Read routes by extension: an image signature in a text-extension file
    // is decoded as text, as the reference does.
    // Read shows the raw bytes lossily, so a UTF-16LE file appears as its
    // code units rather than decoded text.
    let decoded = String::from_utf8_lossy(&bytes).into_owned();
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    let (content, line_count, total_lines) = select_lines(text, offset.saturating_sub(1), limit);
    let selected_bytes = content.len() as u64;
    if selected_bytes > 25_000 * 128 {
        return FileOutcome::Failed {
            message: format!(
                "The requested line range contains over {} of text, more than a read can return. Use a smaller limit \u{2014} or, if a single line is this large, no limit will fit it: search for specific content instead.",
                crate::native::web::byte_size(25_000 * 128)
            ),
        };
    }
    // `$rt`: the cap check. Above the quarter-cap estimate the content is
    // counted (the async caller supplies the API count; a sync caller falls
    // back to the estimate); over the cap a whole first read PAGES and a
    // ranged read keeps the refusal with the counted value (measured
    // 2026-11-25).
    let cap = host.read_token_cap();
    // The reference's estimator rounds to an integer token count; the API
    // count replaces it when available.
    let estimate = (utf16_len(&content) as f64 / token_estimate_divisor(raw)).round();
    let mut paged: Option<(String, u64, bool, f64)> = None;
    if estimate > cap / 4.0 {
        let tokens = read_token_count.map_or(estimate, |count| count as f64);
        if tokens > cap {
            if whole {
                let (shown, reported, char_mode) =
                    page_read_content(&content, tokens as u64, cap, total_lines);
                paged = Some((shown, reported, char_mode, tokens));
            } else {
                return FileOutcome::Failed {
                    message: format!(
                        "File content ({} tokens) exceeds maximum allowed tokens ({}). Use offset and limit parameters to read specific portions of the file, or search for specific content instead of reading the whole file.",
                        js_float_string(tokens),
                        js_float_string(cap)
                    ),
                };
            }
        }
    }
    let truncated = paged.is_some();
    // The notice names the resolved path; the tool result keeps the raw
    // argument (measured 2026-11-26: the attachment's banner carries the
    // absolute path while `filePath` keeps the caller's spelling). It is
    // captured here because the page slice below shadows `shown`.
    let notice_path = shown.clone();
    if let Some((shown, reported, char_mode, tokens)) = &paged {
        let cap_text = js_float_string(cap);
        let tokens_text = js_float_string(*tokens);
        let notice = if *char_mode {
            format!(
                "[Truncated: PARTIAL view \u{2014} {notice_path}: showing the first {} of {} characters ({tokens_text} tokens, cap {cap_text}); this file has very long lines and cannot be paginated by line. Use Grep to find a specific section, or Read with offset/limit to page through it. Do NOT answer from this excerpt alone if the answer may be elsewhere in the file.]",
                utf16_len(shown),
                utf16_len(&content)
            )
        } else {
            format!(
                "[Truncated: PARTIAL view \u{2014} {notice_path}: showing lines 1-{reported} of {total_lines} total ({tokens_text} tokens, cap {cap_text}). Call Read with offset={} limit={reported} for the next page, or Grep to find a specific section. Do NOT answer from this page alone if the answer may be further in the file.]",
                reported + 1
            )
        };
        host.push_read_notice(tool_use_id, notice);
    }
    let (content, line_count) = match paged {
        Some((shown, reported, _, _)) => (shown, reported),
        None => (content, line_count),
    };
    let start_line = offset;
    let rendered = if !content.is_empty() {
        number_lines(&content, start_line)
    } else if line_count >= 1 && total_lines > 1 {
        format!("{start_line}\t")
    } else if line_count >= 1 || total_lines == 0 {
        "<system-reminder>Warning: the file exists but the contents are empty.</system-reminder>"
            .to_owned()
    } else {
        format!(
            "<system-reminder>Warning: the file exists but is shorter than the provided offset ({start_line}). The file has {total_lines} lines.</system-reminder>"
        )
    };
    host.queue_nested_memories(&lexical);
    host.store_read(
        &lexical,
        ReadRecord {
            mtime,
            offset: Some(offset),
            limit: if truncated { Some(line_count) } else { limit },
            // The raw selected text, so a rewrite with identical content and
            // a newer mtime still matches the content escape.
            content: Some(normalize_read_content(&content)),
            // A token-capped read is the reference's partial view.
            is_partial: truncated,
        },
    );
    let mut file = json!({
        "filePath": raw,
        "content": content,
        "numLines": line_count,
        "startLine": start_line,
        "totalLines": total_lines,
    });
    if truncated {
        file["truncatedByTokenCap"] = json!(true);
    }
    FileOutcome::Answered(FileResult {
        content: Value::String(rendered),
        tool_use_result: json!({"type": "text", "file": file}),
        lines_added: 0,
        lines_removed: 0,
    })
}

/// A notebook read: the cells as the model sees them, plus the structured
/// `tool_use_result` the reference records.
#[allow(
    clippy::cast_precision_loss,
    reason = "the reference sizes the rendered notebook through JavaScript number arithmetic"
)]
fn read_notebook(
    raw: &str,
    resolved: &Path,
    metadata: &std::fs::Metadata,
    host: &mut dyn FileState,
    read_token_count: Option<u64>,
) -> FileOutcome {
    // `Rrt`: a non-regular node is refused before any read, and the size cap
    // is checked on the stat and again on the bounded read.
    if !metadata.is_file() && !metadata.is_dir() {
        return FileOutcome::Failed {
            message: "Notebook path is not a regular file (device, FIFO, or socket).".to_owned(),
        };
    }
    if metadata.len() > NOTEBOOK_MAX {
        return FileOutcome::Failed { message: notebook_size_refusal() };
    }
    let bytes = if metadata.is_file() {
        match open_guarded(resolved) {
            Ok(GuardedOpen::File(mut file)) => {
                let mut bytes = Vec::new();
                match std::io::Read::read_to_end(&mut file, &mut bytes) {
                    Ok(_) => bytes,
                    Err(error) => {
                        return FileOutcome::Failed { message: error.to_string() };
                    }
                }
            }
            Ok(GuardedOpen::Missing) => {
                return FileOutcome::Failed {
                    message: std::io::Error::from_raw_os_error(libc::ENOENT).to_string(),
                };
            }
            Ok(GuardedOpen::Special) => {
                return FileOutcome::Failed {
                    message: "Notebook path is not a regular file (device, FIFO, or socket)."
                        .to_owned(),
                };
            }
            Err(error) => {
                return FileOutcome::Failed { message: error.to_string() };
            }
        }
    } else {
        // The reference's bounded reader answers a directory with an empty
        // buffer; the parse below reports it.
        Vec::new()
    };
    if bytes.len() as u64 > NOTEBOOK_MAX {
        return FileOutcome::Failed { message: notebook_size_refusal() };
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let render = match notebook_render(&text, host) {
        Ok(render) => render,
        Err(message) => return FileOutcome::Failed { message },
    };
    // The reference applies the read token cap to the cells JSON, so an
    // oversized notebook fails its read rather than entering the read state.
    let cells_json = host.json_to_string(&Value::Array(render.cells.clone()));
    // The reference checks the rendered JSON's byte size (256KB) before the
    // token cap.
    if cells_json.len() as u64 > NOTEBOOK_CONTENT_MAX {
        return FileOutcome::Failed {
            message: format!(
                "Notebook content ({}) exceeds maximum allowed size ({}). {NOTEBOOK_JQ_HINT}",
                js_byte_size(cells_json.len() as u64),
                js_byte_size(NOTEBOOK_CONTENT_MAX)
            ),
        };
    }
    // The reference applies the read token cap to the cells JSON: the API
    // count when one was posted, else the estimate.
    let estimate = (utf16_len(&cells_json) as f64 / token_estimate_divisor(raw)).round();
    if estimate > 25_000.0 / 4.0 {
        let tokens = read_token_count.map_or(estimate, |count| count as f64);
        if tokens > 25_000.0 {
            return FileOutcome::Failed {
                message: format!(
                    "File content ({} tokens) exceeds maximum allowed tokens (25000). Use offset and limit parameters to read specific portions of the file, or search for specific content instead of reading the whole file.",
                    js_float_string(tokens)
                ),
            };
        }
    }
    let mtime = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let NotebookRender { cells, blocks } = render;
    host.store_read(
        resolved,
        ReadRecord {
            mtime,
            offset: Some(1),
            limit: None,
            content: Some(normalize_read_content(&text)),
            is_partial: false,
        },
    );
    FileOutcome::Answered(FileResult {
        content: Value::Array(blocks),
        tool_use_result: json!({
            "type": "notebook",
            "file": {"filePath": raw, "cells": cells},
        }),
        lines_added: 0,
        lines_removed: 0,
    })
}

/// The structured cells and model-facing text blocks of a notebook, shared
/// by the Read tool and the post-compaction restore (`mcr`).
pub struct NotebookRender {
    /// The cells as the structured `tool_use_result` records them.
    pub cells: Vec<Value>,
    /// The model-facing content blocks.
    pub blocks: Vec<Value>,
}

/// A notebook's rendered cells and blocks. The parse refusal carries the
/// host's JSON Parse error sentence, as the reference's JavaScriptCore parse
/// reports it.
pub fn notebook_render(text: &str, host: &dyn FileHost) -> Result<NotebookRender, String> {
    notebook_render_with(text, &|body, error| host.json_parse_error(body, error))
}

/// A notebook's rendered cells and blocks, using the caller's JSON Parse
/// error sentence for a parse refusal; the connector's restore calls this
/// without a host.
pub fn notebook_render_with(
    text: &str,
    parse_error: &dyn Fn(&str, &serde_json::Error) -> String,
) -> Result<NotebookRender, String> {
    use std::fmt::Write as _;

    // The reference parses the file with JavaScriptCore's JSON.parse, so the
    // refusal carries JSC's sentence; the API layer already maps a serde
    // failure onto that wording.
    let notebook: Value = serde_json::from_str(text).map_err(|error| {
        format!(
            "Notebook file is not valid JSON (it may be truncated, corrupted, or still being written): JSON Parse error: {}",
            parse_error(text, &error)
        )
    })?;
    let Some(cells) = notebook["cells"].as_array().filter(|cells| {
        cells.iter().all(|cell| {
            cell.is_object()
                && (cell["source"].is_string()
                    || cell["source"]
                        .as_array()
                        .is_some_and(|parts| parts.iter().all(Value::is_string)))
        })
    }) else {
        return Err(NOTEBOOK_INVALID.to_owned());
    };
    let language =
        notebook["metadata"]["language_info"]["name"].as_str().unwrap_or("python").to_owned();
    let mut rendered_cells = Vec::new();
    let mut blocks: Vec<Value> = Vec::new();
    for (index, cell) in cells.iter().enumerate() {
        let cell_type = cell["cell_type"].as_str().unwrap_or_default().to_owned();
        let source = match &cell["source"] {
            Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect::<String>(),
            Value::String(text) => text.clone(),
            _ => String::new(),
        };
        let cell_id = cell["id"].as_str().map_or_else(|| format!("cell-{index}"), str::to_owned);
        let mut entry = Map::new();
        entry.insert("cellType".to_owned(), json!(cell_type));
        entry.insert("source".to_owned(), json!(source));
        if cell_type == "code"
            && let Some(count) = cell.get("execution_count").filter(|count| is_truthy(count))
        {
            entry.insert("execution_count".to_owned(), count.clone());
        }
        entry.insert("cell_id".to_owned(), json!(cell_id));
        if cell_type == "code" {
            entry.insert("language".to_owned(), json!(language));
        }
        let mut outputs = Vec::new();
        if cell_type == "code"
            && let Some(cell_outputs) = cell["outputs"].as_array()
            && !cell_outputs.is_empty()
        {
            for output in cell_outputs {
                if let Some(rendered) = render_notebook_output(output) {
                    outputs.push(rendered);
                }
            }
            // The reference replaces a cell's outputs with a jq hint once their
            // rendered text and image payloads pass 10,000 UTF-16 units.
            let mut size = 0usize;
            let mut too_large = false;
            for output in &outputs {
                size += output["text"].as_str().map_or(0, utf16_len)
                    + output["image"]["image_data"].as_str().map_or(0, utf16_len);
                if size > 10_000 {
                    too_large = true;
                    break;
                }
            }
            if too_large {
                outputs = vec![json!({
                    "output_type": "stream",
                    "text": format!(
                        "Outputs are too large to include. Use Bash with: cat <notebook_path> | jq '.cells[{index}].outputs'"
                    ),
                })];
            }
            entry.insert("outputs".to_owned(), Value::Array(outputs.clone()));
        }
        rendered_cells.push(Value::Object(entry));
        let mut header = format!("<cell id=\"{cell_id}\">");
        if cell_type != "code" {
            let _ = write!(header, "<cell_type>{cell_type}</cell_type>");
        }
        if cell_type == "code" && language != "python" {
            let _ = write!(header, "<language>{language}</language>");
        }
        // The reference's notebook content blocks put `text` before `type`.
        blocks.push(json!({
            "text": format!("{header}{source}</cell id=\"{cell_id}\">"),
            "type": "text",
        }));
        for output in &outputs {
            if let Some(text) = output["text"].as_str()
                && !text.is_empty()
            {
                blocks.push(json!({"text": format!("\n{text}"), "type": "text"}));
            }
            if let Some(image) = output.get("image").filter(|image| image.is_object()) {
                blocks.push(json!({
                    "type": "image",
                    "source": {
                        "data": image["image_data"],
                        "media_type": image["media_type"],
                        "type": "base64",
                    },
                }));
            }
        }
    }
    // Consecutive text blocks join with a newline, as the reference renders
    // them.
    let mut content: Vec<Value> = Vec::new();
    for block in blocks {
        if block["type"].as_str() == Some("text")
            && let Some(last) = content.last_mut().and_then(Value::as_object_mut)
            && last.get("type").and_then(Value::as_str) == Some("text")
        {
            let joined = format!(
                "{}\n{}",
                last["text"].as_str().unwrap_or_default(),
                block["text"].as_str().unwrap_or_default()
            );
            last.insert("text".to_owned(), json!(joined));
            continue;
        }
        content.push(block);
    }
    Ok(NotebookRender { cells: rendered_cells, blocks: content })
}

/// One notebook output in the structured result.
fn render_notebook_output(output: &Value) -> Option<Value> {
    let text = |value: &Value| -> String {
        match value {
            Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect(),
            Value::String(text) => text.clone(),
            _ => String::new(),
        }
    };
    match output["output_type"].as_str()? {
        "stream" => Some(json!({
            "output_type": "stream",
            "text": text(&output["text"]),
        })),
        "execute_result" | "display_data" => {
            let mut entry = json!({
                "output_type": output["output_type"],
                "text": text(&output["data"]["text/plain"]),
            });
            if let Some(image) = notebook_image(&output["data"]) {
                entry["image"] = image;
            }
            Some(entry)
        }
        "error" => {
            let traceback = output["traceback"]
                .as_array()
                .map(|lines| lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default();
            Some(json!({
                "output_type": "error",
                "text": format!(
                    "{}: {}\n{traceback}",
                    output["ename"].as_str().unwrap_or_default(),
                    output["evalue"].as_str().unwrap_or_default()
                ),
            }))
        }
        _ => None,
    }
}

/// The first image the reference recognises in a rich output.
fn notebook_image(data: &Value) -> Option<Value> {
    for media_type in ["image/png", "image/jpeg"] {
        let Some(encoded) = data[media_type].as_str() else {
            continue;
        };
        let compact: String =
            encoded.chars().filter(|character| !character.is_whitespace()).collect();
        let Ok(bytes) = base64_decode(&compact) else {
            return None;
        };
        if !image_magic(&bytes) {
            return None;
        }
        return Some(json!({"image_data": compact, "media_type": media_type}));
    }
    None
}

/// Standard base64 decoding, stopping at the first padding character.
#[allow(
    clippy::cast_possible_truncation,
    clippy::result_unit_err,
    reason = "a sextet fits 6 bits, the low eight bits of the buffer are the decoded byte, and the port's signature returns the unit error"
)]
pub fn base64_decode(text: &str) -> Result<Vec<u8>, ()> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        if byte == b'=' {
            break;
        }
        let Some(value) = TABLE.iter().position(|entry| *entry == byte) else {
            return Err(());
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Ok(out)
}

/// The reference's line reader: a whole-file read normalises CRLF and counts
/// the trailing empty line; a range read selects whole lines.
pub fn select_lines(text: &str, offset: u64, limit: Option<u64>) -> (String, u64, u64) {
    if offset == 0 && limit.is_none() {
        let normalised =
            if text.contains('\r') { text.replace("\r\n", "\n") } else { text.to_owned() };
        let normalised = normalised.strip_suffix('\r').unwrap_or(&normalised);
        let total = 1 + normalised.matches('\n').count() as u64;
        return (normalised.to_owned(), total, total);
    }
    let end = limit.map_or(u64::MAX, |limit| offset.saturating_add(limit));
    let mut selected = Vec::new();
    let mut index = 0;
    let mut total = 1;
    for line in text.split('\n') {
        if index >= offset && index < end {
            selected.push(line.strip_suffix('\r').unwrap_or(line));
        }
        index += 1;
        total = index;
    }
    (selected.join("\n"), selected.len() as u64, total)
}

/// Numbers each line as the reference renders it. The tab-aware separator is
/// behind a default-off flag, so the plain tab is what a read renders.
pub fn number_lines(content: &str, start_line: u64) -> String {
    content
        .split('\n')
        .enumerate()
        .map(|(index, line)| format!("{}\t{line}", start_line + index as u64))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The reference's `new_hex_id`: the eight-hex-character id a rendered PDF
/// directory carries.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the reference mixes the nanosecond clock into a 32-bit hex id"
)]
pub fn new_hex_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos() as u64);
    let mixed = nanos.wrapping_mul(6_364_136_223_846_793_005).rotate_left(23)
        ^ u64::from(std::process::id()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    format!("{:08x}", mixed as u32)
}

pub(super) const UNCHANGED_READ: &str = "Wasted call \u{2014} file unchanged since your last Read. Refer to that earlier tool_result instead.";

/// `xro`: the whole-file Read answer for a memory attachment's seeded entry.
/// The content is already in the model's context through the attachment, so
/// the reminder names the "Contents of" block instead of re-reading.
fn seeded_context_reminder(path: &str) -> String {
    format!(
        "<system-reminder>This file is already in your context (see \"Contents of {path}\" above) and has not changed on disk. Use that content instead of re-reading.</system-reminder>"
    )
}

/// The extensions the Read tool and the connector's restore treat as images.
pub const IMAGE_EXTENSIONS: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp"];

/// The image formats the reference's magic check recognises.
fn image_magic(bytes: &[u8]) -> bool {
    image_mime(bytes).is_some()
}

/// `oE`: the image media type the content's magic names, if any.
pub fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 4 {
        return None;
    }
    if bytes[0] == 0x89 && bytes[1] == b'P' && bytes[2] == b'N' && bytes[3] == b'G' {
        return Some("image/png");
    }
    if bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6
        && bytes[0] == b'G'
        && bytes[1] == b'I'
        && bytes[2] == b'F'
        && bytes[3] == b'8'
        && (bytes[4] == b'7' || bytes[4] == b'9')
        && bytes[5] == b'a'
    {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// `TEt`: the first bytes described for the invalid-image refusal.
pub(super) fn describe_bytes(bytes: &[u8]) -> String {
    let head = &bytes[..bytes.len().min(32)];
    let text: String = head
        .iter()
        .map(|byte| if (0x20..=0x7e).contains(byte) { *byte as char } else { '.' })
        .collect();
    let lower = text.to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<html") {
        let shown: String = text.chars().take(24).collect();
        return format!("HTML document (starts with \"{shown}\")");
    }
    if lower.starts_with("<?xml") || lower.starts_with("<svg") {
        let shown: String = text.chars().take(24).collect();
        return format!("XML/SVG document (starts with \"{shown}\")");
    }
    if lower.starts_with('{') || lower.starts_with('[') {
        let shown: String = text.chars().take(24).collect();
        return format!("JSON/text (starts with \"{shown}\")");
    }
    if head.get(..4).is_some_and(|start| start.eq_ignore_ascii_case(b"%pdf")) {
        return "PDF document".to_owned();
    }
    if head.starts_with(&[0x50, 0x4b, 0x03, 0x04]) {
        return "ZIP archive (Office documents such as .pptx/.docx/.xlsx are ZIPs)".to_owned();
    }
    let hex: Vec<String> = head.iter().take(8).map(|byte| format!("{byte:02x}")).collect();
    format!("unrecognized bytes (hex: {})", hex.join(" "))
}

/// `rV`: an image's pixel dimensions from its header.
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 {
        return None;
    }
    if bytes.starts_with(b"\x89PNG") && bytes.len() >= 24 {
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((width, height));
    }
    if bytes.starts_with(b"GIF") {
        let width = u32::from(u16::from_le_bytes(bytes[6..8].try_into().ok()?));
        let height = u32::from(u16::from_le_bytes(bytes[8..10].try_into().ok()?));
        return Some((width, height));
    }
    if let Some(offset) = jpeg_sof_offset(bytes) {
        let height =
            u32::from(u16::from_be_bytes(bytes.get(offset + 5..offset + 7)?.try_into().ok()?));
        let width =
            u32::from(u16::from_be_bytes(bytes.get(offset + 7..offset + 9)?.try_into().ok()?));
        return Some((width, height));
    }
    if bytes.starts_with(b"RIFF") && bytes.len() >= 30 && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8 " => {
                let width = u32::from(u16::from_le_bytes(bytes[26..28].try_into().ok()?)) & 16383;
                let height = u32::from(u16::from_le_bytes(bytes[28..30].try_into().ok()?)) & 16383;
                return Some((width, height));
            }
            b"VP8L" => {
                let bits = u32::from_le_bytes(bytes[21..25].try_into().ok()?);
                let width = (bits & 16383) + 1;
                let height = ((bits >> 14) & 16383) + 1;
                return Some((width, height));
            }
            b"VP8X" => {
                let width = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
                let height = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
                return Some((width, height));
            }
            _ => {}
        }
    }
    None
}

/// `B`: the offset of the JPEG SOF marker whose height and width follow it.
fn jpeg_sof_offset(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut at = 2;
    while at + 9 < bytes.len() {
        if bytes[at] != 0xff {
            at += 1;
            continue;
        }
        let marker = bytes[at + 1];
        if marker == 0xff {
            at += 1;
            continue;
        }
        if (192..=207).contains(&marker) && marker != 196 && marker != 200 && marker != 204 {
            return Some(at);
        }
        if (208..=217).contains(&marker) || marker == 1 {
            at += 2;
            continue;
        }
        let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if length < 2 {
            return None;
        }
        at += 2 + length;
    }
    None
}

/// Standard base64 with padding, as Node's `Buffer.toString("base64")`.
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = u32::from(chunk[0]);
        let b = u32::from(chunk.get(1).copied().unwrap_or(0));
        let c = u32::from(chunk.get(2).copied().unwrap_or(0));
        let packed = (a << 16) | (b << 8) | c;
        out.push(ALPHABET[((packed >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((packed >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((packed >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 { ALPHABET[(packed & 63) as usize] as char } else { '=' });
    }
    out
}

/// One `text` content block, the wire shape every port-built text block
/// carries.
pub fn text_block(text: impl Into<String>) -> Value {
    serde_json::to_value(forge_primitives::content::ContentBlock::Text {
        text: text.into(),
        extras: serde_json::Map::new(),
    })
    .unwrap_or(Value::Null)
}

/// The `y8` result: an image content block and its structured result.
pub(super) fn image_block_result(
    encoded: &[u8],
    media_type: &'static str,
    original_size: usize,
    dimensions: Option<ImageDimensions>,
) -> FileOutcome {
    let data = base64_encode(encoded);
    let mut file = json!({
        "base64": data,
        "type": media_type,
        "originalSize": original_size,
    });
    if let Some(dimensions) = dimensions {
        file["dimensions"] = json!({
            "originalWidth": dimensions.original_width,
            "originalHeight": dimensions.original_height,
            "displayWidth": dimensions.display_width,
            "displayHeight": dimensions.display_height,
        });
    }
    FileOutcome::Answered(FileResult {
        content: json!([forge_primitives::image::ImageAttachment {
            data,
            mime_type: media_type.to_owned(),
        }
        .wire_block()]),
        tool_use_result: json!({"type": "image", "file": file}),
        lines_added: 0,
        lines_removed: 0,
    })
}

/// `mnr`: a whole-file image read passes through the resize/byte budget before
/// it reaches the model - `N_e`'s dimension and raw-size limits, then `_cr`'s
/// byte-budget clamp.
pub(super) fn image_result(bytes: &[u8], shown: &str, host: &dyn FileHost) -> FileOutcome {
    let Some(media_type) = image_mime(bytes) else {
        return FileOutcome::Failed {
            message: format!(
                "File has an image extension but its content is not a valid PNG/JPEG/GIF/WebP. Detected: {}. This usually means a download saved an error/login page instead of the image. Use `file \"{shown}\"` to confirm, or read it as text with Bash (e.g. `head -c 500`).",
                describe_bytes(bytes)
            ),
        };
    };
    match host.process_image(bytes) {
        ImageProcessing::Image { bytes: budgeted, media_type: budgeted_type, dimensions } => {
            image_block_result(&budgeted, budgeted_type, bytes.len(), Some(dimensions))
        }
        // `N_e`'s catch: a file the decoder could not process still passes
        // through raw when the original is within the base64 cap and the
        // dimension limits; otherwise the read is refused.
        ImageProcessing::Failed(_) => {
            let limits = host.image_limits();
            let base64_size = bytes.len().div_ceil(3) * 4;
            let dimensions = image_dimensions(bytes);
            let over_dimensions = dimensions.is_some_and(|(width, height)| {
                width > limits.max_width || height > limits.max_height
            });
            if dimensions.is_some() && base64_size <= host.max_base64_size() && !over_dimensions {
                return image_block_result(bytes, media_type, bytes.len(), None);
            }
            let message = if dimensions.is_none() {
                "Unable to resize image \u{2014} image processing is unavailable and dimensions could not be read from the file header. Please convert the image to PNG, JPEG, GIF, or WebP.".to_owned()
            } else if over_dimensions {
                format!(
                    "Unable to resize image \u{2014} dimensions exceed the {}x{}px limit and image processing failed. Please resize the image to reduce its pixel dimensions.",
                    limits.max_width, limits.max_height
                )
            } else {
                format!(
                    "Unable to resize image ({} raw, {} base64). The image exceeds the {} API limit and compression failed. Please resize the image manually or use a smaller image.",
                    crate::native::web::byte_size(bytes.len() as u64),
                    crate::native::web::byte_size(base64_size as u64),
                    crate::native::web::byte_size(host.max_base64_size() as u64)
                )
            };
            FileOutcome::Failed { message }
        }
    }
}

/// A whole-file image read: the empty and invalid-magic refusals, then the
/// result.
fn read_image(
    resolved: &Path,
    shown: &str,
    metadata: &std::fs::Metadata,
    host: &dyn FileHost,
) -> FileOutcome {
    if metadata.len() == 0 {
        return FileOutcome::Failed { message: format!("Image file is empty: {shown}") };
    }
    let bytes = match std::fs::read(resolved) {
        Ok(bytes) => bytes,
        Err(error) => {
            return FileOutcome::Failed { message: node_error(&error, "open", shown) };
        }
    };
    if bytes.is_empty() {
        return FileOutcome::Failed { message: format!("Image file is empty: {shown}") };
    }
    image_result(&bytes, shown, host)
}

/// A whole-file PDF read: text sentence plus document block.
fn read_pdf(
    resolved: &Path,
    shown: &str,
    metadata: &std::fs::Metadata,
    pages: Option<&str>,
    host: &dyn FileHost,
) -> FileOutcome {
    if metadata.len() == 0 {
        return FileOutcome::Failed { message: format!("PDF file is empty: {shown}") };
    }
    let bytes = match std::fs::read(resolved) {
        Ok(bytes) => bytes,
        Err(error) => {
            return FileOutcome::Failed { message: node_error(&error, "open", shown) };
        }
    };
    if bytes.is_empty() {
        return FileOutcome::Failed { message: format!("PDF file is empty: {shown}") };
    }
    if !bytes.get(..4).is_some_and(|start| start.eq_ignore_ascii_case(b"%pdf")) {
        return FileOutcome::Failed {
            message: format!("File is not a valid PDF (missing %PDF- header): {shown}"),
        };
    }
    if let Some(value) = pages {
        return read_pdf_pages(resolved, shown, metadata.len(), value, host);
    }
    // A whole read of a PDF longer than 10 pages is refused: the pages
    // parameter is the supported path (`l$n` + `Wnn`).
    if let Some(count) = pdf_page_count(resolved, host)
        && count > 10
    {
        return FileOutcome::Failed {
            message: format!(
                "This PDF has {count} pages, which is too many to read at once. Use the pages parameter to read specific page ranges (e.g., pages: \"1-5\"). Maximum 20 pages per request."
            ),
        };
    }
    let data = base64_encode(&bytes);
    FileOutcome::Answered(FileResult {
        content: json!([
            text_block(format!("PDF file read: {shown} ({})", js_byte_size(bytes.len() as u64))),
            {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": data}},
        ]),
        tool_use_result: json!({
            "type": "pdf",
            "file": {"filePath": shown, "base64": data, "originalSize": bytes.len()},
        }),
        lines_added: 0,
        lines_removed: 0,
    })
}

/// The result of one bounded tool command.
struct CommandRun {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs a command with a wall-clock deadline. pdftoppm and pdfinfo are the
/// only callers; their output is small enough to buffer after exit.
fn run_tool_command(
    host: &dyn FileHost,
    program: &str,
    args: &[&str],
    timeout: std::time::Duration,
) -> std::io::Result<CommandRun> {
    // Resolve a bare program name against the child PATH before
    // `Command::new` so std stays on its `posix_spawn` path: the environment
    // below is rebased and cleared.
    let path = host.snapshot_path();
    let resolved = host.resolve_program(program, path.as_deref(), None)?;
    let mut command = std::process::Command::new(&resolved);
    command.arg0(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // The reference's pdfinfo/pdftoppm helpers keep the session environment;
    // the `dNe` scrub never runs on them (measured 2026-12-09). Both carry
    // the OTEL metrics temporality default when the caller set none.
    host.apply_unscrubbed(&mut command);
    if std::env::var_os("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE").is_none() {
        command.env("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE", "delta");
    }
    let mut child = command.spawn()?;
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut out, &mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut err, &mut stderr);
    }
    Ok(CommandRun { status: status.and_then(|status| status.code()), stdout, stderr })
}

/// `l$n`: `pdfinfo`'s page count, or `None` when it did not report one.
fn pdf_page_count(path: &Path, host: &dyn FileHost) -> Option<u64> {
    let shown = path.to_string_lossy().into_owned();
    let run =
        run_tool_command(host, "pdfinfo", &[&shown], std::time::Duration::from_secs(10)).ok()?;
    if run.status != Some(0) {
        return None;
    }
    run.stdout
        .lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|rest| rest.trim().parse().ok())
}

/// `jAr`: poppler's renderer is present when `pdftoppm -v` exits 0, or exits
/// non-127 with a version line on stderr.
fn pdftoppm_available(host: &dyn FileHost) -> bool {
    match run_tool_command(host, "pdftoppm", &["-v"], std::time::Duration::from_secs(5)) {
        Ok(run) => run.status == Some(0) || (run.status != Some(127) && !run.stderr.is_empty()),
        Err(_) => false,
    }
}

/// `kro`: the page-range parser. `None` is an invalid range; an open-ended
/// range (`"5-"`) has no last page.
pub(super) fn parse_pages_range(value: &str) -> Option<(u64, Option<u64>)> {
    let text = value.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(head) = text.strip_suffix('-') {
        let first = js_parse_int(head).filter(|first| *first >= 1)?;
        return Some((first.cast_unsigned(), None));
    }
    match text.find('-') {
        None => {
            let page = js_parse_int(text).filter(|page| *page >= 1)?;
            Some((page.cast_unsigned(), Some(page.cast_unsigned())))
        }
        Some(at) => {
            let first = js_parse_int(&text[..at]).filter(|first| *first >= 1)?;
            let last = js_parse_int(&text[at + 1..]).filter(|last| *last >= 1)?;
            (last >= first).then_some((first.cast_unsigned(), Some(last.cast_unsigned())))
        }
    }
}

/// How the out-of-range sentence names the requested range.
pub(super) fn pdf_range_description(first: u64, last: Option<u64>) -> String {
    match last {
        Some(last) if last == first => format!("page {first}"),
        Some(last) => format!("pages {first}-{last}"),
        None => format!("pages {first}-end"),
    }
}

/// The reference's `parts` result for a `pages` read: the text sentence plus
/// one image block per rendered page.
#[allow(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "pdftoppm writes lowercase .jpg output names"
)]
fn read_pdf_pages(
    resolved: &Path,
    shown: &str,
    size: u64,
    value: &str,
    host: &dyn FileHost,
) -> FileOutcome {
    const MAX_PAGES: u64 = 20;
    let Some((first, last)) = parse_pages_range(value) else {
        return FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "Invalid pages parameter: \"{value}\". Use formats like \"1-5\", \"3\", or \"10-20\". Pages are 1-indexed."
            )),
        };
    };
    let span = match last {
        Some(last) => last - first + 1,
        None => MAX_PAGES + 1,
    };
    if span > MAX_PAGES {
        return FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "Page range \"{value}\" exceeds maximum of {MAX_PAGES} pages per request. Please use a smaller range."
            )),
        };
    }
    if size > 104_857_600 {
        return FileOutcome::Failed {
            message: format!(
                "PDF file exceeds maximum allowed size for text extraction ({}).",
                js_byte_size(104_857_600)
            ),
        };
    }
    if !pdftoppm_available(host) {
        return FileOutcome::Failed {
            message: "pdftoppm is not installed. Install poppler-utils (e.g. `brew install poppler` or `apt-get install poppler-utils`) to enable PDF page rendering.".to_owned(),
        };
    }
    let Some(base) = host.tool_results_dir().or_else(|| Some(std::env::temp_dir())) else {
        return FileOutcome::Failed {
            message: "Could not render PDF: no tool-results directory".to_owned(),
        };
    };
    let output_dir = base.join(format!("pdf-{}", new_hex_id()));
    if let Err(error) = std::fs::create_dir_all(&output_dir) {
        return FileOutcome::Failed { message: format!("Could not render PDF: {error}") };
    }
    let prefix = output_dir.join("page");
    let source = resolved.to_string_lossy().into_owned();
    let prefix_text = prefix.to_string_lossy().into_owned();
    let mut args = vec!["-jpeg", "-r", "100"];
    let first_text = first.to_string();
    args.push("-f");
    args.push(&first_text);
    let last_text = last.map(|last| last.to_string());
    if let Some(last) = &last_text {
        args.push("-l");
        args.push(last);
    }
    args.push(&source);
    args.push(&prefix_text);
    let run = match run_tool_command(host, "pdftoppm", &args, std::time::Duration::from_secs(120)) {
        Ok(run) => run,
        Err(error) => {
            return FileOutcome::Failed { message: format!("Could not render PDF: {error}") };
        }
    };
    if run.status != Some(0) {
        let stderr = &run.stderr;
        let lower = stderr.to_lowercase();
        if lower.contains("password") {
            return FileOutcome::Failed {
                message: "PDF is password-protected. Please provide an unprotected version."
                    .to_owned(),
            };
        }
        if let Some(count) = wrong_page_range_count(stderr) {
            if count == 0 {
                return FileOutcome::Failed {
                    message: "PDF reports 0 pages (empty page tree). The PDF may be invalid."
                        .to_owned(),
                };
            }
            let cap = count.min(MAX_PAGES);
            return FileOutcome::Failed {
                message: format!(
                    "Requested {} is outside the document (PDF has {count} {}). Use a range within 1-{count}, maximum {MAX_PAGES} pages per request (e.g. pages: \"1-{cap}\").",
                    pdf_range_description(first, last),
                    if count == 1 { "page" } else { "pages" }
                ),
            };
        }
        let corrupted = lower.contains("damaged")
            || lower.contains("corrupt")
            || lower.contains("invalid")
            || stderr.lines().any(|line| {
                let line = line.to_ascii_lowercase();
                line.starts_with("syntax error")
                    && (line.contains("couldn't find trailer dictionary")
                        || line.contains("couldn't read xref table"))
            });
        if corrupted {
            return FileOutcome::Failed { message: "PDF file is corrupted or invalid.".to_owned() };
        }
        let lines: Vec<&str> = stderr.split('\n').collect();
        let head = lines.first().copied().unwrap_or_default();
        let has_structured = lines.iter().any(|line| {
            let line = line.trim_start();
            line.starts_with("Command Line Error")
                || line.starts_with("Internal Error")
                || line.starts_with("Command Line Error:")
                || line.starts_with("Internal Error:")
        });
        if ((head.starts_with("I/O Error: ") && head.contains(&source))
            || head.starts_with("Permission Error: "))
            && !has_structured
        {
            return FileOutcome::Failed {
                message: format!("Could not render PDF: {}", stderr.trim_end()),
            };
        }
        return FileOutcome::Failed { message: format!("pdftoppm failed: {}", stderr.trim_end()) };
    }
    let mut names: Vec<String> = std::fs::read_dir(&output_dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.starts_with("page-") && name.ends_with(".jpg"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    if names.is_empty() {
        return FileOutcome::Failed {
            message: "pdftoppm produced no output pages. The PDF may be invalid.".to_owned(),
        };
    }
    let count = names.len() as u64;
    let mut content = vec![text_block(format!(
        "PDF pages extracted: {count} page(s) from {shown} ({})",
        js_byte_size(size)
    ))];
    for (index, name) in names.iter().enumerate() {
        let bytes = std::fs::read(output_dir.join(name)).unwrap_or_default();
        match image_mime(&bytes) {
            Some(media_type) => content.push(
                forge_primitives::image::ImageAttachment {
                    data: base64_encode(&bytes),
                    mime_type: media_type.to_owned(),
                }
                .wire_block(),
            ),
            None => content.push(text_block(format!(
                "[Page {} could not be processed as an image]",
                first + index as u64
            ))),
        }
    }
    FileOutcome::Answered(FileResult {
        content: Value::Array(content),
        tool_use_result: json!({
            "type": "parts",
            "file": {
                "filePath": shown,
                "originalSize": size,
                "outputDir": output_dir.to_string_lossy(),
                "count": count,
            },
            "firstPage": first,
        }),
        lines_added: 0,
        lines_removed: 0,
    })
}

/// The `last page (<n>)` pdftoppm reports for an out-of-range request.
fn wrong_page_range_count(stderr: &str) -> Option<u64> {
    for line in stderr.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("wrong page range given") {
            continue;
        }
        let at = lower.rfind("last page (")?;
        let rest = &line[at + "last page (".len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(count) = digits.parse() {
            return Some(count);
        }
    }
    None
}

const BINARY_EXTENSIONS: &[&str] = &[
    ".bmp", ".ico", ".tiff", ".tif", ".mp4", ".mov", ".avi", ".mkv", ".webm", ".wmv", ".flv",
    ".m4v", ".mpeg", ".mpg", ".mp3", ".wav", ".ogg", ".flac", ".aac", ".m4a", ".wma", ".aiff",
    ".opus", ".zip", ".tar", ".gz", ".bz2", ".7z", ".rar", ".xz", ".z", ".tgz", ".iso", ".exe",
    ".dll", ".so", ".dylib", ".bin", ".o", ".a", ".obj", ".lib", ".app", ".msi", ".deb", ".rpm",
    ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".odt", ".ods", ".odp", ".ttf", ".otf",
    ".woff", ".woff2", ".eot", ".pyc", ".pyo", ".class", ".jar", ".war", ".ear", ".node", ".wasm",
    ".rlib", ".sqlite", ".sqlite3", ".db", ".mdb", ".idx", ".psd", ".ai", ".eps", ".sketch",
    ".fig", ".xd", ".blend", ".3ds", ".max", ".swf", ".fla", ".lockb", ".dat", ".data",
];
