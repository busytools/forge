//! `Write`: write a file to the local filesystem, overwriting if one exists.
//!
//! The module owns the tool's description, schema, validation and execution;
//! the connector keeps the permission gate ([`FileHost::early_refusal`],
//! [`FileHost::gate_write`]), the read-state store behind [`FileState`] and
//! the hooks.

use super::{
    FILE_STATE_CURRENT, FileGate, FileHost, FileOutcome, FileResult, FileState, GuardedOpen,
    PartialPolicy, StaleMode, atomic_write, convert_tabs, create_parents, decode_file_bytes,
    encode_utf16le, is_markdown, node_error, open_guarded, patch_counts, patch_json, require_read,
    require_read_peek, resolve_path, special_file_refusal, strip_trailing_whitespace,
    structured_patch, utf16_len,
};
use crate::native::{NativeTool, wrap_tool_error};
use serde_json::{Value, json};

/// The Write tool's advertisement: its captured name, description and input
/// schema.
pub fn tool() -> NativeTool {
    NativeTool {
        name: "Write".to_owned(),
        description: WRITE_DESCRIPTION.to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "file_path": {
                    "description": "The absolute path to the file to write (must be absolute, not relative)",
                    "type": "string"
                },
                "content": {
                    "description": "The content to write to the file",
                    "type": "string"
                }
            },
            "required": [
                "file_path",
                "content"
            ],
            "additionalProperties": false
        }),
    }
}

const WRITE_DESCRIPTION: &str = "Writes a file to the local filesystem, overwriting if one exists.\n\nWhen to use: creating a new file, or fully replacing one you've already Read. Overwriting an existing file you haven't Read will fail. For partial changes, use Edit instead.";

/// Write's pre-hook validation: the stat's directory / non-regular refusals
/// and the read-before-write guard.
pub fn validate_write(input: &Value, host: &dyn FileHost) -> Option<FileOutcome> {
    let raw = input["file_path"].as_str().unwrap_or_default();
    let resolved = resolve_path(raw, host.cwd());
    let existing = match std::fs::metadata(&resolved) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Some(FileOutcome::Thrown {
                message: wrap_tool_error(&format!(
                    "Error calling tool (Write): {}",
                    node_error(&error, "stat", &resolved.to_string_lossy())
                )),
            });
        }
    };
    let metadata = existing?;
    if metadata.is_dir() {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "{raw} is a directory, not a file. To create a file inside it, include the file name in file_path."
            )),
        });
    }
    if !metadata.is_file() {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error(&format!(
                "{raw} exists but is not a regular file (a device, FIFO or socket). Write only creates or overwrites regular files."
            )),
        });
    }
    let missing_guard = host.write_guard_applies(&resolved);
    require_read_peek(&resolved, host, missing_guard, PartialPolicy::Always, StaleMode::Reopened)
}

/// Executes a Write call.
pub fn exec(input: &Value, alias_note: Option<&str>, host: &mut dyn FileState) -> FileOutcome {
    let raw = input["file_path"].as_str().unwrap_or_default();
    let content = input["content"].as_str().unwrap_or_default();
    let stripped;
    let content = if is_markdown(raw) {
        content
    } else {
        stripped = strip_trailing_whitespace(content);
        &stripped
    };
    let resolved = resolve_path(raw, host.cwd());
    let shown = resolved.to_string_lossy().into_owned();
    // The reference's validation checks the settings rules before the
    // read-before-write guard.
    if let FileGate::Stop(stop) = host.early_refusal(input, "Write", &resolved, &shown) {
        return FileOutcome::Gate(stop);
    }
    // `validateInput` stats the path and rethrows anything but ENOENT: a
    // symlink loop (ELOOP) fails the call here, before the guard or the gate.
    let existing = match std::fs::metadata(&resolved) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return FileOutcome::Thrown {
                message: wrap_tool_error(&format!(
                    "Error calling tool (Write): {}",
                    node_error(&error, "stat", &resolved.to_string_lossy())
                )),
            };
        }
    };
    if let Some(metadata) = &existing {
        if metadata.is_dir() {
            return FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "{raw} is a directory, not a file. To create a file inside it, include the file name in file_path."
                )),
            };
        }
        if !metadata.is_file() {
            return FileOutcome::Failed {
                message: wrap_tool_error(&format!(
                    "{raw} exists but is not a regular file (a device, FIFO or socket). Write only creates or overwrites regular files."
                )),
            };
        }
        let missing_guard = host.write_guard_applies(&resolved);
        if let Some(refusal) =
            require_read(&resolved, host, missing_guard, PartialPolicy::Always, StaleMode::Reopened)
        {
            return refusal;
        }
    }
    if let FileGate::Stop(stop) = host.gate_write(input, "Write", raw, &resolved, &shown) {
        return FileOutcome::Gate(stop);
    }
    let (old, utf16le) = match open_guarded(&resolved) {
        Ok(GuardedOpen::File(mut file)) => {
            let mut bytes = Vec::new();
            if let Err(error) = std::io::Read::read_to_end(&mut file, &mut bytes) {
                return FileOutcome::Failed {
                    message: node_error(&error, "open", &resolved.to_string_lossy()),
                };
            }
            let (decoded, utf16le) = decode_file_bytes(&bytes);
            // A zero-byte existing file is a create in the reference.
            (Some(decoded).filter(|content| !content.is_empty()), utf16le)
        }
        Ok(GuardedOpen::Missing) => (None, false),
        // A node swapped in after the stat is refused here, as the guard
        // refuses it before the stat.
        Ok(GuardedOpen::Special) => {
            return FileOutcome::Failed {
                message: wrap_tool_error(&special_file_refusal(
                    raw,
                    "Write only creates or overwrites regular files.",
                )),
            };
        }
        // Write's read error is a returned error: the reference reports the
        // node error bare and prefixes `tool_use_result` with `Error: `.
        Err(error) => {
            return FileOutcome::Failed {
                message: node_error(&error, "open", &resolved.to_string_lossy()),
            };
        }
    };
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
    let bytes = if utf16le { encode_utf16le(content) } else { content.as_bytes().to_vec() };
    if let Err(failure) = atomic_write(&resolved, &bytes) {
        return FileOutcome::Failed {
            message: node_error(&failure.error, "open", &failure.path.to_string_lossy()),
        };
    }
    let (block_content, tool_use_result) = match &old {
        Some(old_content) => {
            let too_large = utf16_len(old_content) > 10_485_760;
            let patch = if too_large {
                Value::Array(Vec::new())
            } else {
                patch_json(&structured_patch(&convert_tabs(old_content), &convert_tabs(content), 3))
            };
            let original = if too_large { Value::Null } else { json!(old_content) };
            (
                format!("The file {raw} has been updated successfully.{FILE_STATE_CURRENT}"),
                json!({
                    "type": "update",
                    "filePath": raw,
                    "content": content,
                    "structuredPatch": patch,
                    "originalFile": original,
                    "userModified": false,
                }),
            )
        }
        None => (
            format!("File created successfully at: {raw}{FILE_STATE_CURRENT}"),
            json!({
                "type": "create",
                "filePath": raw,
                "content": content,
                "structuredPatch": [],
                "originalFile": null,
                "userModified": false,
            }),
        ),
    };
    let (lines_added, lines_removed) = match &old {
        Some(old_content) if utf16_len(old_content) > 10_485_760 => {
            (content.split('\n').count() as u64, old_content.split('\n').count() as u64)
        }
        Some(_) => patch_counts(&tool_use_result["structuredPatch"]),
        None if content.is_empty() => (0, 0),
        None => (content.split('\n').count() as u64, 0),
    };
    let block_content = match alias_note {
        Some(note) => format!("{block_content}\n\n{note}"),
        None => block_content,
    };
    host.record_write(&resolved, Some(content));
    FileOutcome::Answered(FileResult {
        content: Value::String(block_content),
        tool_use_result,
        lines_added,
        lines_removed,
    })
}
