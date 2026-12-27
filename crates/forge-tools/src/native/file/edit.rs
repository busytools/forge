//! `Edit`: perform exact string replacement in a file.
//!
//! The module owns the tool's description, schema, validation, execution,
//! the double-escaped unicode repair the connector's pre-hook parsing reuses
//! and the quote/escape matching helpers; the connector keeps the permission
//! gate ([`FileHost::early_refusal`], [`FileHost::gate_write`]), the
//! read-state store behind [`FileState`] and the hooks.

use super::{
    FILE_STATE_CURRENT, FileGate, FileHost, FileOutcome, FileResult, FileState, GuardedOpen, Path,
    atomic_write, convert_tabs, covers_whole_file, create_parents, decode_file_bytes,
    encode_utf16le, entry_content_matches, entry_mtime_moved, format_bytes, is_markdown,
    node_error, node_error_no_path, open_guarded, patch_counts, patch_json, resolve_path,
    special_file_refusal, strip_trailing_whitespace, structured_patch,
};
use crate::native::{NativeTool, wrap_tool_error};
use serde_json::{Map, Value, json};

/// The Edit tool's advertisement: its captured name, description and input
/// schema.
pub fn tool() -> NativeTool {
    NativeTool {
        name: "Edit".to_owned(),
        description: EDIT_DESCRIPTION.to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "file_path": {
                    "description": "The absolute path to the file to modify",
                    "type": "string"
                },
                "old_string": {
                    "description": "The text to replace",
                    "type": "string"
                },
                "new_string": {
                    "description": "The text to replace it with (must be different from old_string)",
                    "type": "string"
                },
                "replace_all": {
                    "description": "Replace all occurrences of old_string (default false)",
                    "default": false,
                    "type": "boolean"
                }
            },
            "required": [
                "file_path",
                "old_string",
                "new_string"
            ],
            "additionalProperties": false
        }),
    }
}

/// The captured Edit description; `\u{2014}` is the reference's em dash.
const EDIT_DESCRIPTION: &str = "Performs exact string replacement in a file.\n\n- You must Read the file in this conversation before editing, or the call will fail.\n- `old_string` must match the file exactly, including indentation, and be unique \u{2014} the edit fails otherwise. Strip the Read line prefix (line number + tab) before matching.\n- `replace_all: true` replaces every occurrence instead.";

/// The no-op validation: an edit whose trimmed `new_string` equals
/// `old_string` is refused. The connector's pre-hook calls it too.
pub fn edit_no_change_validation(input: &Value) -> Option<FileOutcome> {
    let raw = input["file_path"].as_str().unwrap_or_default();
    let old_string = input["old_string"].as_str().unwrap_or_default();
    let new_string = input["new_string"].as_str().unwrap_or_default();
    let stripped;
    let new_string = if is_markdown(raw) {
        new_string
    } else {
        stripped = strip_trailing_whitespace(new_string);
        &stripped
    };
    if old_string == new_string {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error(
                "No changes to make: old_string and new_string are exactly the same.",
            ),
        });
    }
    None
}

/// Edit's pre-hook validation: the stat's size / node-class refusals, the
/// read, the missing-file and notebook refusals, the read guard and staleness,
/// and the old_string search and match count.
pub fn validate_edit(input: &Value, host: &dyn FileHost) -> Option<FileOutcome> {
    let raw = input["file_path"].as_str().unwrap_or_default();
    let old_string = input["old_string"].as_str().unwrap_or_default();
    let replace_all = input["replace_all"].as_bool().unwrap_or(false);
    let resolved = resolve_path(raw, host.cwd());
    let existing_metadata = match std::fs::metadata(&resolved) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Some(FileOutcome::Thrown {
                message: wrap_tool_error(&format!(
                    "Error calling tool (Edit): {}",
                    node_error(&error, "stat", &resolved.to_string_lossy())
                )),
            });
        }
    };
    if let Some(metadata) = &existing_metadata {
        if !metadata.is_file() && !metadata.is_dir() {
            return Some(FileOutcome::Failed {
                message: wrap_tool_error(&special_file_refusal(
                    raw,
                    "Edit only edits regular files.",
                )),
            });
        }
        if metadata.len() > 1_073_741_824 {
            return Some(FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "File is too large to edit ({}). Maximum editable file size is {}.",
                    format_bytes(usize::try_from(metadata.len()).unwrap_or(usize::MAX)),
                    format_bytes(1_073_741_824)
                )),
            });
        }
    }
    let existing = match open_guarded(&resolved) {
        Ok(GuardedOpen::File(mut file)) => {
            let mut bytes = Vec::new();
            if let Err(error) = std::io::Read::read_to_end(&mut file, &mut bytes) {
                return Some(FileOutcome::Thrown {
                    message: wrap_tool_error(&format!(
                        "Error calling tool (Edit): {}",
                        node_error_no_path(&error, "read")
                    )),
                });
            }
            let (decoded, utf16le) = decode_file_bytes(&bytes);
            let mut content = if utf16le {
                decoded
            } else {
                decoded.strip_prefix('\u{feff}').unwrap_or(&decoded).to_owned()
            };
            if content.contains("\r\n") {
                content = content.replace("\r\n", "\n");
            }
            Some(content)
        }
        Ok(GuardedOpen::Missing) => None,
        Ok(GuardedOpen::Special) => {
            return Some(FileOutcome::Failed {
                message: wrap_tool_error(&special_file_refusal(
                    raw,
                    "Edit only edits regular files.",
                )),
            });
        }
        Err(error) => {
            return Some(FileOutcome::Thrown {
                message: wrap_tool_error(&format!(
                    "Error calling tool (Edit): {}",
                    node_error(&error, "open", &resolved.to_string_lossy())
                )),
            });
        }
    };
    let created = existing.is_none();
    let old_content = existing.unwrap_or_default();
    if old_string.is_empty() {
        if !created && !old_content.trim().is_empty() {
            return Some(FileOutcome::Failed {
                message: wrap_tool_error("Cannot create new file - file already exists."),
            });
        }
    } else if created {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "File does not exist. Note: your current working directory is {}.",
                host.cwd()
                    .canonicalize()
                    .unwrap_or_else(|_| host.cwd().to_path_buf())
                    .to_string_lossy()
            )),
        });
    } else if Path::new(raw).extension().is_some_and(|extension| extension == "ipynb") {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error(
                "File is a Jupyter Notebook. Use the NotebookEdit to edit this file.",
            ),
        });
    } else {
        let read_auto = host.permission_auto_allows(&resolved);
        let entry = host.read_entry(&resolved);
        let not_read = entry.as_ref().is_none_or(|entry| entry.is_partial);
        if not_read && host.write_guard_applies(&resolved) {
            return Some(FileOutcome::Failed {
                message: wrap_tool_error(
                    "File has not been read yet. Read it first before writing to it.",
                ),
            });
        }
        if let Some(entry) = &entry
            && entry_mtime_moved(entry, &resolved)
            && !(covers_whole_file(entry) && entry_content_matches(entry, &old_content))
        {
            let applies = find_actual_old(&old_content, old_string).is_some();
            if !(applies && read_auto) {
                return Some(FileOutcome::Failed {
                    message: wrap_tool_error(
                        "File has been modified since read, either by the user or by a linter. Read it again before attempting to write it.",
                    ),
                });
            }
        }
    }
    if !old_string.is_empty() {
        let Some(found) = find_actual_old(&old_content, old_string) else {
            let note = if has_unicode_escape(old_string) || has_non_ascii(old_string) {
                "\n(note: Edit also tried swapping \\uXXXX escapes and their characters; neither form matched, so the mismatch is likely elsewhere in old_string. Re-read the file and copy the exact surrounding text.)"
            } else {
                ""
            };
            return Some(FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "String to replace not found in file.\nString: {old_string}{note}"
                )),
            });
        };
        let matches = old_content.matches(found.as_str()).count();
        if matches > 1 && !replace_all {
            return Some(FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "Found {matches} matches of the string to replace, but replace_all is false. To replace all occurrences, set replace_all to true. To replace only one occurrence, please provide more context to uniquely identify the instance.\nString: {old_string}"
                )),
            });
        }
    }
    None
}

/// Executes an Edit call.
pub fn execute(input: &Value, host: &mut dyn FileState) -> FileOutcome {
    let raw = input["file_path"].as_str().unwrap_or_default();
    let old_string = input["old_string"].as_str().unwrap_or_default();
    let new_string = input["new_string"].as_str().unwrap_or_default();
    let stripped;
    let new_string = if is_markdown(raw) {
        new_string
    } else {
        stripped = strip_trailing_whitespace(new_string);
        &stripped
    };
    let replace_all = input["replace_all"].as_bool().unwrap_or(false);
    let resolved = resolve_path(raw, host.cwd());
    let shown = resolved.to_string_lossy().into_owned();
    if old_string == new_string {
        return FileOutcome::Failed {
            message: wrap_tool_error(
                "No changes to make: old_string and new_string are exactly the same.",
            ),
        };
    }
    if let FileGate::Stop(stop) = host.early_refusal(input, "Edit", &resolved, &shown) {
        return FileOutcome::Gate(stop);
    }
    // `validateInput` stats the path first: a symlink loop fails here as the
    // reference's thrown stat error, before the read. A device, FIFO or socket
    // is refused before the read would block; the opened handle is re-checked
    // below, and a regular file that itself blocks on read (a procfs entry, a
    // wedged remote mount) is outside this guard.
    let existing_metadata = match std::fs::metadata(&resolved) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return FileOutcome::Thrown {
                message: wrap_tool_error(&format!(
                    "Error calling tool (Edit): {}",
                    node_error(&error, "stat", &resolved.to_string_lossy())
                )),
            };
        }
    };
    if let Some(metadata) = &existing_metadata {
        if !metadata.is_file() && !metadata.is_dir() {
            return FileOutcome::Failed {
                message: wrap_tool_error(&special_file_refusal(
                    raw,
                    "Edit only edits regular files.",
                )),
            };
        }
        // Edit's own cap is 1 GiB of file bytes, checked before the read.
        if metadata.len() > 1_073_741_824 {
            return FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "File is too large to edit ({}). Maximum editable file size is {}.",
                    format_bytes(usize::try_from(metadata.len()).unwrap_or(usize::MAX)),
                    format_bytes(1_073_741_824)
                )),
            };
        }
    }
    // The reference reads the content in `validateInput`, then checks the read
    // state, then the permission decision; the content is also what the stale
    // check needs. The guarded open re-checks the node class on the handle.
    let (existing, crlf, utf16le) = match open_guarded(&resolved) {
        Ok(GuardedOpen::File(mut file)) => {
            let mut bytes = Vec::new();
            if let Err(error) = std::io::Read::read_to_end(&mut file, &mut bytes) {
                return FileOutcome::Thrown {
                    message: wrap_tool_error(&format!(
                        "Error calling tool (Edit): {}",
                        node_error_no_path(&error, "read")
                    )),
                };
            }
            let (decoded, utf16le) = decode_file_bytes(&bytes);
            let mut content = if utf16le {
                decoded
            } else {
                decoded.strip_prefix('\u{feff}').unwrap_or(&decoded).to_owned()
            };
            let crlf = content.contains("\r\n");
            if crlf {
                content = content.replace("\r\n", "\n");
            }
            (Some(content), crlf, utf16le)
        }
        Ok(GuardedOpen::Missing) => (None, false, false),
        Ok(GuardedOpen::Special) => {
            return FileOutcome::Failed {
                message: wrap_tool_error(&special_file_refusal(
                    raw,
                    "Edit only edits regular files.",
                )),
            };
        }
        Err(error) => {
            return FileOutcome::Thrown {
                message: wrap_tool_error(&format!(
                    "Error calling tool (Edit): {}",
                    node_error(&error, "open", &resolved.to_string_lossy())
                )),
            };
        }
    };
    let created = existing.is_none();
    let old_content = existing.unwrap_or_default();
    let mut stale_refusal = false;
    if old_string.is_empty() {
        if !created && !old_content.trim().is_empty() {
            return FileOutcome::Failed {
                message: wrap_tool_error("Cannot create new file - file already exists."),
            };
        }
    } else if created {
        return FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "File does not exist. Note: your current working directory is {}.",
                host.cwd()
                    .canonicalize()
                    .unwrap_or_else(|_| host.cwd().to_path_buf())
                    .to_string_lossy()
            )),
        };
    } else if Path::new(raw).extension().is_some_and(|extension| extension == "ipynb") {
        // The notebook refusal comes after the read and the missing-file
        // branch, as the reference's validateInput does.
        return FileOutcome::Failed {
            message: wrap_tool_error(
                "File is a Jupyter Notebook. Use the NotebookEdit to edit this file.",
            ),
        };
    } else {
        let read_auto = host.permission_auto_allows(&resolved);
        let entry = host.read_entry_touched(&resolved);
        let not_read = entry.as_ref().is_none_or(|entry| entry.is_partial);
        if not_read && host.write_guard_applies(&resolved) {
            return FileOutcome::Failed {
                message: wrap_tool_error(
                    "File has not been read yet. Read it first before writing to it.",
                ),
            };
        }
        // Edit's content escape compares the bytes it already read, not a
        // fresh read of the path.
        if let Some(entry) = &entry
            && entry_mtime_moved(entry, &resolved)
            && !(covers_whole_file(entry) && entry_content_matches(entry, &old_content))
        {
            let applies = find_actual_old(&old_content, old_string).is_some();
            if applies && read_auto {
                stale_refusal = true;
            } else {
                return FileOutcome::Failed {
                    message: wrap_tool_error(
                        "File has been modified since read, either by the user or by a linter. Read it again before attempting to write it.",
                    ),
                };
            }
        }
    }
    // validateInput's search: a non-matching or ambiguous old_string is
    // reported before the permission decision, as the reference's does.
    let mut actual = None;
    if !old_string.is_empty() {
        let Some(found) = find_actual_old(&old_content, old_string) else {
            let note = if has_unicode_escape(old_string) || has_non_ascii(old_string) {
                "\n(note: Edit also tried swapping \\uXXXX escapes and their characters; neither form matched, so the mismatch is likely elsewhere in old_string. Re-read the file and copy the exact surrounding text.)"
            } else {
                ""
            };
            return FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "String to replace not found in file.\nString: {old_string}{note}"
                )),
            };
        };
        let matches = old_content.matches(found.as_str()).count();
        if matches > 1 && !replace_all {
            return FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "Found {matches} matches of the string to replace, but replace_all is false. To replace all occurrences, set replace_all to true. To replace only one occurrence, please provide more context to uniquely identify the instance.\nString: {old_string}"
                )),
            };
        }
        actual = Some(found);
    }
    if let FileGate::Stop(stop) = host.gate_write(input, "Edit", raw, &resolved, &shown) {
        return FileOutcome::Gate(stop);
    }
    if old_string.is_empty() {
        if let Some(parent) = resolved.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
            && let Err((error, failed)) = create_parents(parent)
        {
            // `createParents` runs inside the tool's call; the reference's
            // call-layer catch returns the bare node error naming the first
            // missing ancestor it tried to create.
            return FileOutcome::Failed {
                message: node_error(&error, "mkdir", &failed.to_string_lossy()),
            };
        }
        let disk = if crlf { new_string.replace('\n', "\r\n") } else { new_string.to_owned() };
        let bytes = if utf16le { encode_utf16le(&disk) } else { disk.into_bytes() };
        if let Err(failure) = atomic_write(&resolved, &bytes) {
            return FileOutcome::Failed {
                message: node_error(&failure.error, "open", &failure.path.to_string_lossy()),
            };
        }
        let patch = patch_json(&structured_patch(&old_content, new_string, 3));
        let (lines_added, lines_removed) = patch_counts(&patch);
        host.record_write(&resolved, Some(new_string));
        return FileOutcome::Answered(FileResult {
            content: Value::String(format!(
                "The file {raw} has been updated successfully.{FILE_STATE_CURRENT}"
            )),
            tool_use_result: json!({
                "filePath": raw,
                "oldString": old_string,
                "newString": new_string,
                "originalFile": old_content,
                "structuredPatch": patch,
                "userModified": false,
                "replaceAll": replace_all,
            }),
            lines_added,
            lines_removed,
        });
    }
    let Some(actual) = actual else {
        return FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "String to replace not found in file.\nString: {old_string}"
            )),
        };
    };
    let quoted_new = adjust_quotes(old_string, &actual, new_string);
    let adjusted_new = adjust_escapes(old_string, &actual, &quoted_new);
    // The result reports the escape-adjusted replacement, not the quote
    // adjustment the written file takes.
    let reported_new = adjust_escapes(old_string, &actual, new_string);
    let updated = apply_replacement(&old_content, &actual, &adjusted_new, replace_all);
    let disk = if crlf { updated.replace('\n', "\r\n") } else { updated.clone() };
    let bytes = if utf16le { encode_utf16le(&disk) } else { disk.into_bytes() };
    if let Err(failure) = atomic_write(&resolved, &bytes) {
        return FileOutcome::Failed {
            message: node_error(&failure.error, "open", &failure.path.to_string_lossy()),
        };
    }
    // The Write 10 MiB diff cap does not apply; Edit has its own 1 GiB limit,
    // checked before the file was read.
    let patch =
        patch_json(&structured_patch(&convert_tabs(&old_content), &convert_tabs(&updated), 3));
    let original = json!(old_content);
    let note = if stale_refusal {
        " (note: the file had been modified on disk since you last read it \u{2014} the edit applied cleanly, but the file contains other changes not in your context. Read it before edits that depend on surrounding content.)"
    } else {
        FILE_STATE_CURRENT
    };
    let block_content = if replace_all {
        format!(
            "The file {raw} has been updated. All occurrences were successfully replaced.{note}"
        )
    } else {
        format!("The file {raw} has been updated successfully.{note}")
    };
    let (lines_added, lines_removed) = patch_counts(&patch);
    host.record_write(&resolved, Some(&updated));
    let mut result = json!({
        "filePath": raw,
        "oldString": actual,
        "newString": reported_new,
        "originalFile": original,
        "structuredPatch": patch,
        "userModified": false,
        "replaceAll": replace_all,
    });
    if stale_refusal {
        result["staleRecovered"] = json!(true);
    }
    FileOutcome::Answered(FileResult {
        content: Value::String(block_content),
        tool_use_result: result,
        lines_added,
        lines_removed,
    })
}

/// Whether the text names a Windows drive or UNC path, where a `\uXXXX`
/// sequence is a real path segment.
fn looks_like_windows_path(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    for index in 0..chars.len() {
        let at_boundary = index == 0 || !chars[index - 1].is_ascii_alphabetic();
        if at_boundary
            && chars[index].is_ascii_alphabetic()
            && chars.get(index + 1) == Some(&':')
            && matches!(chars.get(index + 2), Some('/' | '\\'))
        {
            return true;
        }
    }
    for index in 0..chars.len() {
        let at_boundary = index == 0
            || chars[index - 1].is_whitespace()
            || matches!(chars[index - 1], '"' | '\'' | '=');
        if at_boundary && chars.get(index) == Some(&'\\') && chars.get(index + 1) == Some(&'\\') {
            let mut cursor = index + 2;
            let mut saw = false;
            while let Some(character) = chars.get(cursor) {
                if character.is_whitespace() || *character == '\\' || *character == '/' {
                    break;
                }
                saw = true;
                cursor += 1;
            }
            if saw
                && matches!(chars.get(cursor), Some('\\' | '/'))
                && chars.get(cursor + 1) != Some(&'\\')
            {
                return true;
            }
        }
    }
    false
}

/// `r6r`: repair a double-escaped unicode sequence (`\\u2019` meant a curly
/// quote) in every string of a tool input. Surrogate escapes, control
/// characters and Windows paths stay as written.
pub fn repair_double_escaped_unicode(input: &Value) -> Value {
    match input {
        Value::String(text) => Value::String(repair_escapes_in_string(text)),
        Value::Array(items) => {
            Value::Array(items.iter().map(repair_double_escaped_unicode).collect())
        }
        Value::Object(fields) => {
            let mut repaired = Map::new();
            for (key, value) in fields {
                repaired.insert(key.clone(), repair_double_escaped_unicode(value));
            }
            Value::Object(repaired)
        }
        other => other.clone(),
    }
}

/// Repairs the double-escaped unicode sequences in one string.
pub(crate) fn repair_escapes_in_string(text: &str) -> String {
    static ESCAPE: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    if !text.contains("\\u") {
        return text.to_owned();
    }
    let regex = ESCAPE.get_or_init(|| {
        regex::Regex::new(
            r"\\u([dD][89aAbB][0-9a-fA-F]{2})\\u([dD][c-fC-F][0-9a-fA-F]{2})|\\u([0-9a-fA-F]{4})",
        )
        .ok()
    });
    let Some(regex) = regex else {
        return text.to_owned();
    };
    if !regex.is_match(text) || looks_like_windows_path(text) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for captures in regex.captures_iter(text) {
        let Some(matched) = captures.get(0) else {
            continue;
        };
        let start = matched.start();
        let mut run = start;
        while run > 0 && text.as_bytes()[run - 1] == b'\\' {
            run -= 1;
        }
        if (start - run) % 2 == 1 {
            continue;
        }
        let replacement = if let (Some(high), Some(low)) = (captures.get(1), captures.get(2)) {
            let high = u16::from_str_radix(high.as_str(), 16).unwrap_or(0);
            let low = u16::from_str_radix(low.as_str(), 16).unwrap_or(0);
            String::from_utf16(&[high, low]).ok()
        } else {
            let Some(code_text) = captures.get(3) else {
                continue;
            };
            let Ok(code) = u16::from_str_radix(code_text.as_str(), 16) else {
                continue;
            };
            if (0xD800..=0xDFFF).contains(&code) || code <= 31 || (127..=159).contains(&code) {
                None
            } else {
                char::from_u32(u32::from(code)).map(|character| character.to_string())
            }
        };
        let Some(replacement) = replacement else {
            continue;
        };
        out.push_str(&text[last..start]);
        out.push_str(&replacement);
        last = matched.end();
    }
    out.push_str(&text[last..]);
    out
}

/// `MQe`: curly quotes fold to their ASCII forms for a comparison only.
fn fold_quotes(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201c}' | '\u{201d}' => '"',
            other => other,
        })
        .collect()
}

fn has_unicode_escape(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 6 <= bytes.len() {
        if bytes[index] == b'\\'
            && bytes[index + 1] == b'u'
            && bytes[index + 2..index + 6].iter().all(u8::is_ascii_hexdigit)
        {
            return true;
        }
        index += 1;
    }
    false
}

fn has_non_ascii(text: &str) -> bool {
    text.chars().any(|character| u32::from(character) >= 128)
}

/// `$ge`: `\uXXXX` escapes become their characters; a doubled backslash is
/// left alone.
fn unescape_unicode(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut units: Vec<u16> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' {
            if chars.get(index + 1) == Some(&'\\') {
                units.push(u16::from(b'\\'));
                units.push(u16::from(b'\\'));
                index += 2;
                continue;
            }
            if chars.get(index + 1) == Some(&'u')
                && index + 6 <= chars.len()
                && chars[index + 2..index + 6].iter().all(char::is_ascii_hexdigit)
            {
                let hex: String = chars[index + 2..index + 6].iter().collect();
                if let Ok(unit) = u16::from_str_radix(&hex, 16) {
                    units.push(unit);
                    index += 6;
                    continue;
                }
            }
        }
        let mut buffer = [0u16; 2];
        units.extend_from_slice(chars[index].encode_utf16(&mut buffer));
        index += 1;
    }
    String::from_utf16_lossy(&units)
}

/// `i_n`: a regex matching the escaped form of `old`, with either hex case.
fn escaped_regex(old: &str) -> String {
    let mut pattern = String::new();
    for unit in old.encode_utf16() {
        if unit >= 128 {
            pattern.push_str("\\\\u");
            for digit in format!("{unit:04x}").chars() {
                if digit.is_ascii_alphabetic() {
                    pattern.push('[');
                    pattern.push(digit);
                    pattern.push(digit.to_ascii_uppercase());
                    pattern.push(']');
                } else {
                    pattern.push(digit);
                }
            }
        } else {
            let character = char::from_u32(u32::from(unit)).unwrap_or('\u{0}');
            pattern.push_str(&escape_regex(&character.to_string()));
        }
    }
    pattern
}

fn escape_regex(text: &str) -> String {
    let mut out = String::new();
    for character in text.chars() {
        if matches!(
            character,
            '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\'
        ) {
            out.push('\\');
        }
        out.push(character);
    }
    out
}

/// The number of backslashes immediately before a byte position.
fn backslashes_before(text: &str, position: usize) -> usize {
    text.as_bytes()[..position].iter().rev().take_while(|byte| **byte == b'\\').count()
}

/// `BQe`: find the `\uXXXX`-escaped form of `old` in the file, rejecting a
/// match whose escape markers are themselves escaped.
fn escaped_form_search(old: &str, file: &str) -> Option<String> {
    if old.chars().rev().take_while(|character| *character == '\\').count() % 2 == 1 {
        return None;
    }
    let mut checks: Vec<usize> = Vec::new();
    let mut offset = 0usize;
    if old.starts_with('\\') {
        checks.push(0);
    }
    for unit in old.encode_utf16() {
        if unit >= 128 {
            checks.push(offset);
            offset += 6;
        } else {
            offset += 1;
        }
    }
    let regex = regex::Regex::new(&escaped_regex(old)).ok()?;
    for matched in regex.find_iter(file) {
        let start = matched.start();
        if checks.iter().all(|check| backslashes_before(file, start + check) % 2 == 0) {
            return Some(matched.as_str().to_owned());
        }
    }
    None
}

/// `$ke`: the text the file actually contains for `old`, trying the exact
/// match, the quote-folded match, the unescaped form and the escaped form.
fn find_actual_old(file: &str, old: &str) -> Option<String> {
    if file.contains(old) {
        return Some(old.to_owned());
    }
    let folded_old = fold_quotes(old);
    let folded_file = fold_quotes(file);
    if let Some(position) = folded_file.find(&folded_old) {
        let start = folded_file[..position].chars().count();
        let count = folded_old.chars().count();
        return Some(file.chars().skip(start).take(count).collect());
    }
    if has_unicode_escape(old) {
        let unescaped = unescape_unicode(old);
        if unescaped != old && file.contains(&unescaped) {
            return Some(unescaped);
        }
    }
    if has_non_ascii(old) {
        let non_ascii = old.chars().filter(|character| u32::from(*character) >= 128).count();
        if old.chars().count() + 5 * non_ascii > file.chars().count() || !file.contains("\\u") {
            return None;
        }
        return escaped_form_search(old, file);
    }
    None
}

/// `eJe`: whether a quote at this position opens a quotation.
fn opens_quote(chars: &[char], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    matches!(chars[index - 1], ' ' | '\t' | '\n' | '\r' | '(' | '[' | '{' | '\u{2014}' | '\u{2013}')
}

/// `a_n`: double quotes in the replacement follow the old string's style.
fn curly_double_quotes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    chars
        .iter()
        .enumerate()
        .map(|(index, character)| {
            if *character == '"' {
                if opens_quote(&chars, index) { '\u{201c}' } else { '\u{201d}' }
            } else {
                *character
            }
        })
        .collect()
}

/// `l_n`: single quotes in the replacement follow the old string's style.
fn curly_single_quotes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    chars
        .iter()
        .enumerate()
        .map(|(index, character)| {
            if *character != '\'' {
                return *character;
            }
            let previous = index.checked_sub(1).and_then(|at| chars.get(at));
            let next = chars.get(index + 1);
            let letters_around = previous.is_some_and(|c| c.is_alphabetic())
                && next.is_some_and(|c| c.is_alphabetic());
            if letters_around {
                '\u{2019}'
            } else if opens_quote(&chars, index) {
                '\u{2018}'
            } else {
                '\u{2019}'
            }
        })
        .collect()
}

/// `rYe`: convert the replacement's quotes to the style the *matched* text
/// uses.
fn adjust_quotes(old: &str, actual: &str, new: &str) -> String {
    if old == actual {
        return new.to_owned();
    }
    let double = actual.contains('\u{201c}') || actual.contains('\u{201d}');
    let single = actual.contains('\u{2018}') || actual.contains('\u{2019}');
    if !double && !single {
        return new.to_owned();
    }
    let mut adjusted = new.to_owned();
    if double {
        adjusted = curly_double_quotes(&adjusted);
    }
    if single {
        adjusted = curly_single_quotes(&adjusted);
    }
    adjusted
}

/// `QQe`: make the replacement's escapes match how the file spells the old
/// string.
fn adjust_escapes(old: &str, actual: &str, new: &str) -> String {
    if old == actual {
        return new.to_owned();
    }
    let non_ascii = old.chars().filter(|character| u32::from(*character) >= 128).count();
    if non_ascii > 0
        && old.chars().count() + 5 * non_ascii == actual.chars().count()
        && escaped_form_search(old, actual).is_some()
    {
        let old_units: Vec<u16> = old.encode_utf16().collect();
        let actual_chars: Vec<char> = actual.chars().collect();
        let mut mapping: std::collections::HashMap<u16, String> = std::collections::HashMap::new();
        let (mut lower, mut upper) = (0usize, 0usize);
        let mut at = 0usize;
        let mut position = 0usize;
        while at < old_units.len() {
            let unit = old_units[at];
            if unit >= 128 {
                let hex: String = actual_chars
                    .get(position + 2..position + 6)
                    .map(|digits| digits.iter().collect())
                    .unwrap_or_default();
                mapping.insert(unit, hex.clone());
                for character in hex.chars() {
                    if character.is_ascii_lowercase() {
                        lower += 1;
                    } else if character.is_ascii_uppercase() {
                        upper += 1;
                    }
                }
                position += 6;
            } else {
                position += 1;
            }
            at += 1;
        }
        let mut out = String::new();
        for unit in new.encode_utf16() {
            if unit >= 128 {
                if let Some(hex) = mapping.get(&unit) {
                    out.push_str("\\u");
                    out.push_str(hex);
                } else {
                    let hex = format!("{unit:04x}");
                    out.push_str("\\u");
                    if upper > lower {
                        out.push_str(&hex.to_ascii_uppercase());
                    } else {
                        out.push_str(&hex);
                    }
                }
            } else {
                out.push(char::from_u32(u32::from(unit)).unwrap_or('\u{fffd}'));
            }
        }
        return out;
    }
    if has_unicode_escape(old) && unescape_unicode(old) == actual {
        return unescape_unicode(new);
    }
    new.to_owned()
}

/// `c_n`: apply the replacement; deleting a whole line also removes its
/// newline.
pub(crate) fn apply_replacement(file: &str, old: &str, new: &str, replace_all: bool) -> String {
    let replace = |target: &str, replacement: &str| -> String {
        if replace_all {
            file.replace(target, replacement)
        } else {
            file.replacen(target, replacement, 1)
        }
    };
    if !new.is_empty() {
        return replace(old, new);
    }
    if !old.ends_with('\n') && file.contains(&format!("{old}\n")) {
        return replace(&format!("{old}\n"), "");
    }
    replace(old, new)
}
