//! `NotebookEdit`: replace, insert or delete a single cell in a Jupyter
//! notebook.
//!
//! The module owns the tool's description, schema, validation, execution and
//! the notebook size/parse helpers the Read slice shares; the connector keeps
//! the permission gate ([`FileHost::early_refusal`], [`FileHost::gate_write`]),
//! the read-state store behind [`FileState`] and the hooks.

use super::{
    FileGate, FileHost, FileOutcome, FileResult, FileState, GuardedOpen, PartialPolicy, Path,
    StaleMode, atomic_write, js_byte_size, node_error, node_error_no_path, open_guarded,
    require_read, require_read_peek, resolve_path, special_file_refusal,
};
use crate::native::js::js_float_string;
use crate::native::{NativeTool, wrap_tool_error};
use serde_json::{Map, Value, json};

/// The NotebookEdit tool's advertisement: its captured name, description and
/// input schema.
pub fn tool() -> NativeTool {
    NativeTool {
        name: "NotebookEdit".to_owned(),
        description: NOTEBOOK_EDIT_DESCRIPTION.to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "notebook_path": {
                    "description": "The absolute path to the Jupyter notebook file to edit (must be absolute, not relative)",
                    "type": "string"
                },
                "cell_id": {
                    "description": "The ID of the cell to edit. When inserting a new cell, the new cell will be inserted after the cell with this ID, or at the beginning if not specified.",
                    "type": "string"
                },
                "new_source": {
                    "description": "The new source for the cell",
                    "type": "string"
                },
                "cell_type": {
                    "description": "The type of the cell (code or markdown). If not specified, it defaults to the current cell type. If using edit_mode=insert, this is required.",
                    "type": "string",
                    "enum": [
                        "code",
                        "markdown"
                    ]
                },
                "edit_mode": {
                    "description": "The type of edit to make (replace, insert, delete). Defaults to replace.",
                    "type": "string",
                    "enum": [
                        "replace",
                        "insert",
                        "delete"
                    ]
                }
            },
            "required": [
                "notebook_path",
                "new_source"
            ],
            "additionalProperties": false
        }),
    }
}

/// The captured NotebookEdit description; `\u{2014}` is the reference's em
/// dash.
const NOTEBOOK_EDIT_DESCRIPTION: &str = "Replaces, inserts, or deletes a single cell in a Jupyter notebook (.ipynb file).\n\nUsage:\n- You must use the Read tool on the notebook in this conversation before editing \u{2014} this tool will fail otherwise.\n- `notebook_path` must be an absolute path.\n- `cell_id` is the `id` attribute shown in the Read tool's `<cell id=\"...\">` output. It is required for `replace` and `delete`.\n- `edit_mode` defaults to `replace`. Use `insert` to add a new cell after the cell with the given `cell_id` (or at the beginning of the notebook if `cell_id` is omitted) \u{2014} `cell_type` is required when inserting. Use `delete` to remove the cell.";

/// The invalid-notebook shape sentence.
pub(super) const NOTEBOOK_INVALID: &str = "Notebook file is not a valid Jupyter notebook (top-level \"cells\" must be an array of cell objects, each with a string or string-array \"source\").";
/// The notebook size cap in bytes.
pub(super) const NOTEBOOK_MAX: u64 = 104_857_600;
/// The reference's `defaultFileReadingLimits.maxSizeBytes`: the rendered cells
/// JSON's byte cap.
pub(super) const NOTEBOOK_CONTENT_MAX: u64 = 262_144;

/// The reference's `D_e`: the shell hint on the notebook size errors. The
/// non-Windows branch is the only one the port's platforms take.
pub(super) const NOTEBOOK_JQ_HINT: &str = "Use Bash with jq to read specific portions:\n  cat <notebook_path> | jq '.cells[:20]' # First 20 cells\n  cat <notebook_path> | jq '.cells[100:120]' # Cells 100-120\n  cat <notebook_path> | jq '.cells | length' # Count total cells\n  cat <notebook_path> | jq '.cells[] | select(.cell_type==\"code\") | .source' # All code sources";

/// The reference's `pW`: the notebook reader's size refusal. The shell hint is
/// the non-Windows branch, the only one the port's platforms take.
pub(super) fn notebook_size_refusal() -> String {
    format!(
        "Notebook file exceeds the maximum size this tool can read ({}). {NOTEBOOK_JQ_HINT}",
        js_byte_size(NOTEBOOK_MAX)
    )
}

/// NotebookEdit's pre-hook validation: the extension and insert checks, the
/// read guard, the notebook read and parse, and the cell checks.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "the reference compares cell indexes as JavaScript numbers"
)]
pub fn validate_notebook_edit(input: &Value, host: &dyn FileHost) -> Option<FileOutcome> {
    let raw = input["notebook_path"].as_str().unwrap_or_default();
    let cell_id = input["cell_id"].as_str().filter(|id| !id.is_empty());
    let requested_type = input["cell_type"].as_str();
    let edit_mode = input["edit_mode"].as_str().unwrap_or("replace");
    let resolved = resolve_path(raw, host.cwd());
    if Path::new(raw).extension().is_none_or(|extension| extension != "ipynb") {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error(
                "File must be a Jupyter notebook (.ipynb file). For editing other file types, use the FileEdit tool.",
            ),
        });
    }
    if edit_mode == "insert" && requested_type.is_none() {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error("Cell type is required when using edit_mode=insert."),
        });
    }
    if let Some(refusal) =
        require_read_peek(&resolved, host, true, PartialPolicy::Ignore, StaleMode::MtimeOnly)
    {
        return Some(refusal);
    }
    let text = match open_guarded(&resolved) {
        Ok(GuardedOpen::File(file)) => {
            let metadata = match file.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    return Some(FileOutcome::Thrown {
                        message: wrap_tool_error(&format!(
                            "Error calling tool (NotebookEdit): {}",
                            node_error_no_path(&error, "fstat")
                        )),
                    });
                }
            };
            if metadata.is_file() && metadata.len() > NOTEBOOK_MAX {
                return Some(FileOutcome::Failed {
                    message: wrap_tool_error(&notebook_size_refusal()),
                });
            }
            if metadata.is_file() {
                let mut text = String::new();
                let mut limited = std::io::Read::take(file, NOTEBOOK_MAX + 1);
                if let Err(error) = std::io::Read::read_to_string(&mut limited, &mut text) {
                    return Some(FileOutcome::Thrown {
                        message: wrap_tool_error(&format!(
                            "Error calling tool (NotebookEdit): {}",
                            node_error_no_path(&error, "read")
                        )),
                    });
                }
                if text.len() as u64 > NOTEBOOK_MAX {
                    return Some(FileOutcome::Failed {
                        message: wrap_tool_error(&notebook_size_refusal()),
                    });
                }
                text
            } else {
                String::new()
            }
        }
        Ok(GuardedOpen::Missing) => {
            return Some(FileOutcome::Failed {
                message: wrap_tool_error("Notebook file does not exist."),
            });
        }
        Ok(GuardedOpen::Special) => {
            return Some(FileOutcome::Failed {
                message: wrap_tool_error(&special_file_refusal(
                    raw,
                    "NotebookEdit only edits regular files.",
                )),
            });
        }
        Err(error) => {
            return Some(FileOutcome::Thrown {
                message: wrap_tool_error(&format!(
                    "Error calling tool (NotebookEdit): {}",
                    node_error(&error, "open", &resolved.to_string_lossy())
                )),
            });
        }
    };
    let Some(notebook) = host.parse_json_lenient(&text) else {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error("Notebook is not valid JSON."),
        });
    };
    let valid = notebook["cells"].as_array().is_some_and(|cells| {
        cells.iter().all(|cell| {
            cell.is_object()
                && (cell["source"].is_string()
                    || cell["source"]
                        .as_array()
                        .is_some_and(|parts| parts.iter().all(Value::is_string)))
        })
    });
    if !valid {
        return Some(FileOutcome::Failed { message: wrap_tool_error(NOTEBOOK_INVALID) });
    }
    let cells_len = notebook["cells"].as_array().map_or(0, Vec::len);
    if let Some(id) = cell_id {
        let Some(cells) = notebook["cells"].as_array() else {
            return Some(FileOutcome::Failed { message: wrap_tool_error(NOTEBOOK_INVALID) });
        };
        if !cells.iter().any(|cell| cell["id"].as_str() == Some(id)) {
            let Some(index) = cell_index_fallback(id) else {
                return Some(FileOutcome::Failed {
                    message: wrap_tool_error(&format!(
                        "Cell with ID \"{id}\" not found in notebook."
                    )),
                });
            };
            if index >= cells_len as f64 {
                let index =
                    if index.is_finite() { js_float_string(index) } else { "Infinity".to_owned() };
                return Some(FileOutcome::Failed {
                    message: wrap_tool_error(&format!(
                        "Cell with index {index} does not exist in notebook."
                    )),
                });
            }
        }
    } else if edit_mode != "insert" {
        return Some(FileOutcome::Failed {
            message: wrap_tool_error("Cell ID must be specified when not inserting a new cell."),
        });
    }
    None
}

/// Executes a NotebookEdit call.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    reason = "the reference compares cell indexes, counts and the nbformat version as JavaScript numbers"
)]
pub fn execute(input: &Value, host: &mut dyn FileState) -> FileOutcome {
    let raw = input["notebook_path"].as_str().unwrap_or_default();
    let new_source = input["new_source"].as_str().unwrap_or_default();
    // The reference's `if(!s)` truthiness: an empty cell id is absent.
    let cell_id = input["cell_id"].as_str().filter(|id| !id.is_empty());
    let requested_type = input["cell_type"].as_str();
    let mut edit_mode = input["edit_mode"].as_str().unwrap_or("replace").to_owned();
    let resolved = resolve_path(raw, host.cwd());
    let shown = resolved.to_string_lossy().into_owned();
    if Path::new(raw).extension().is_none_or(|extension| extension != "ipynb") {
        return FileOutcome::Failed {
            message: wrap_tool_error(
                "File must be a Jupyter notebook (.ipynb file). For editing other file types, use the FileEdit tool.",
            ),
        };
    }
    if edit_mode == "insert" && requested_type.is_none() {
        return FileOutcome::Failed {
            message: wrap_tool_error("Cell type is required when using edit_mode=insert."),
        };
    }
    if let FileGate::Stop(stop) = host.early_refusal(input, "NotebookEdit", &resolved, &shown) {
        return FileOutcome::Gate(stop);
    }
    // The read guard runs before the permission layer's symlink refusal, as
    // the reference's validateInput does; validateInput reads and validates
    // the notebook before the permission decision.
    if let Some(refusal) =
        require_read(&resolved, host, true, PartialPolicy::Ignore, StaleMode::MtimeOnly)
    {
        return refusal;
    }
    // A device, FIFO or socket is refused before the read would block; the
    // opened handle's class is what the guard trusts.
    let text = match open_guarded(&resolved) {
        Ok(GuardedOpen::File(file)) => {
            let metadata = match file.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    return FileOutcome::Thrown {
                        message: wrap_tool_error(&format!(
                            "Error calling tool (NotebookEdit): {}",
                            node_error_no_path(&error, "fstat")
                        )),
                    };
                }
            };
            if metadata.is_file() && metadata.len() > NOTEBOOK_MAX {
                return FileOutcome::Failed { message: wrap_tool_error(&notebook_size_refusal()) };
            }
            if metadata.is_file() {
                let mut text = String::new();
                let mut limited = std::io::Read::take(file, NOTEBOOK_MAX + 1);
                if let Err(error) = std::io::Read::read_to_string(&mut limited, &mut text) {
                    return FileOutcome::Thrown {
                        message: wrap_tool_error(&format!(
                            "Error calling tool (NotebookEdit): {}",
                            node_error_no_path(&error, "read")
                        )),
                    };
                }
                if text.len() as u64 > NOTEBOOK_MAX {
                    return FileOutcome::Failed {
                        message: wrap_tool_error(&notebook_size_refusal()),
                    };
                }
                text
            } else {
                // A directory reads as empty, as the reference's bounded
                // notebook read does; the parse below reports it.
                String::new()
            }
        }
        Ok(GuardedOpen::Missing) => {
            return FileOutcome::Failed {
                message: wrap_tool_error("Notebook file does not exist."),
            };
        }
        Ok(GuardedOpen::Special) => {
            return FileOutcome::Failed {
                message: wrap_tool_error(&special_file_refusal(
                    raw,
                    "NotebookEdit only edits regular files.",
                )),
            };
        }
        Err(error) => {
            return FileOutcome::Thrown {
                message: wrap_tool_error(&format!(
                    "Error calling tool (NotebookEdit): {}",
                    node_error(&error, "open", &resolved.to_string_lossy())
                )),
            };
        }
    };
    let mut notebook: Value = match host.parse_json_lenient(&text) {
        Some(value) => value,
        None => {
            return FileOutcome::Failed { message: wrap_tool_error("Notebook is not valid JSON.") };
        }
    };
    let valid = notebook["cells"].as_array().is_some_and(|cells| {
        cells.iter().all(|cell| {
            cell.is_object()
                && (cell["source"].is_string()
                    || cell["source"]
                        .as_array()
                        .is_some_and(|parts| parts.iter().all(Value::is_string)))
        })
    });
    if !valid {
        return FileOutcome::Failed { message: wrap_tool_error(NOTEBOOK_INVALID) };
    }
    let cells_len = notebook["cells"].as_array().map_or(0, Vec::len);
    // validateInput's cell checks, before the permission decision.
    let base_position = match cell_id {
        None => {
            if edit_mode != "insert" {
                return FileOutcome::Failed {
                    message: wrap_tool_error(
                        "Cell ID must be specified when not inserting a new cell.",
                    ),
                };
            }
            0
        }
        Some(id) => {
            let Some(cells) = notebook["cells"].as_array() else {
                return FileOutcome::Failed { message: wrap_tool_error(NOTEBOOK_INVALID) };
            };
            let found = cells.iter().position(|cell| cell["id"].as_str() == Some(id));
            match found {
                Some(index) => index,
                None => match cell_index_fallback(id) {
                    Some(index) if index < cells_len as f64 => index as usize,
                    Some(index) => {
                        let index = if index.is_finite() {
                            js_float_string(index)
                        } else {
                            "Infinity".to_owned()
                        };
                        return FileOutcome::Failed {
                            message: wrap_tool_error(&format!(
                                "Cell with index {index} does not exist in notebook."
                            )),
                        };
                    }
                    None => {
                        return FileOutcome::Failed {
                            message: wrap_tool_error(&format!(
                                "Cell with ID \"{id}\" not found in notebook."
                            )),
                        };
                    }
                },
            }
        }
    };
    if let FileGate::Stop(stop) = host.gate_write(input, "NotebookEdit", raw, &resolved, &shown) {
        return FileOutcome::Gate(stop);
    }
    // The call places the edit; an insert with a cell id goes after it.
    let mut position = base_position;
    if edit_mode == "insert" && cell_id.is_some() {
        position += 1;
    }
    if edit_mode == "replace" && position == cells_len {
        "insert".clone_into(&mut edit_mode);
    }
    let language =
        notebook["metadata"]["language_info"]["name"].as_str().unwrap_or("python").to_owned();
    // The reference gates cell ids on a numeric nbformat (a string "4" is not
    // 4): only a numeric 4 with nbformat_minor >= 5, or a numeric nbformat
    // above 4, carries ids.
    let nbformat = match &notebook["nbformat"] {
        Value::Number(number) => number.as_f64(),
        _ => None,
    };
    let nbformat_minor = match &notebook["nbformat_minor"] {
        Value::Number(number) => number.as_f64(),
        _ => None,
    };
    let supports_ids = nbformat.is_some_and(|format| {
        format > 4.0 || (format == 4.0 && nbformat_minor.is_some_and(|minor| minor >= 5.0))
    });
    let result_cell_id = if edit_mode == "insert" {
        supports_ids.then(new_cell_id)
    } else if supports_ids {
        cell_id.map(str::to_owned)
    } else {
        None
    };
    let old_source: Option<String>;
    {
        let Some(cells) = notebook["cells"].as_array_mut() else {
            return FileOutcome::Failed { message: wrap_tool_error(NOTEBOOK_INVALID) };
        };
        match edit_mode.as_str() {
            "delete" => {
                let Some(cell) = cells.get(position) else {
                    return FileOutcome::Failed {
                        message: wrap_tool_error(&format!(
                            "Cell with index {position} does not exist in notebook."
                        )),
                    };
                };
                old_source = Some(notebook_source(cell));
                cells.remove(position);
            }
            "insert" => {
                let markdown = requested_type == Some("markdown");
                let mut fields = Map::new();
                fields.insert(
                    "cell_type".to_owned(),
                    json!(if markdown { "markdown" } else { "code" }),
                );
                if let Some(id) = &result_cell_id {
                    fields.insert("id".to_owned(), json!(id));
                }
                fields.insert("source".to_owned(), json!(new_source));
                fields.insert("metadata".to_owned(), json!({}));
                if !markdown {
                    fields.insert("execution_count".to_owned(), Value::Null);
                    fields.insert("outputs".to_owned(), json!([]));
                }
                let cell = Value::Object(fields);
                let position = position.min(cells.len());
                cells.insert(position, cell);
                old_source = None;
            }
            _ => {
                let Some(cell) = cells.get_mut(position) else {
                    return FileOutcome::Failed {
                        message: wrap_tool_error(&format!(
                            "Cell with index {position} does not exist in notebook."
                        )),
                    };
                };
                old_source = Some(notebook_source(cell));
                if let Value::Object(fields) = cell {
                    fields.insert("source".to_owned(), json!(new_source));
                    if fields.get("cell_type").and_then(Value::as_str) == Some("code") {
                        fields.insert("execution_count".to_owned(), Value::Null);
                        fields.insert("outputs".to_owned(), json!([]));
                    }
                    if let Some(requested) = requested_type
                        && fields.get("cell_type").and_then(Value::as_str) != Some(requested)
                    {
                        fields.insert("cell_type".to_owned(), json!(requested));
                    }
                }
            }
        }
    }
    let updated_file = serialize_notebook(&notebook);
    if updated_file.len() as u64 > NOTEBOOK_MAX {
        return FileOutcome::Failed {
            message: wrap_tool_error(
                "Edit rejected: the updated notebook would exceed the maximum size this tool can read (100MB). The file was left unchanged.",
            ),
        };
    }
    if let Err(failure) = atomic_write(&resolved, updated_file.as_bytes()) {
        return FileOutcome::Failed {
            message: node_error(&failure.error, "open", &failure.path.to_string_lossy()),
        };
    }
    host.record_write(&resolved, Some(&updated_file));
    let (content, edit_mode_out) = match edit_mode.as_str() {
        "insert" => (
            format!(
                "Inserted cell {} with {new_source}",
                result_cell_id.as_deref().unwrap_or("undefined")
            ),
            "insert",
        ),
        "delete" => {
            (format!("Deleted cell {}", result_cell_id.as_deref().unwrap_or("undefined")), "delete")
        }
        _ => (
            format!(
                "Updated cell {} with {new_source}",
                result_cell_id.as_deref().unwrap_or("undefined")
            ),
            "replace",
        ),
    };
    let mut tool_use_result = Map::new();
    tool_use_result.insert("new_source".to_owned(), json!(new_source));
    if let Some(old_source) = &old_source {
        tool_use_result.insert("old_source".to_owned(), json!(old_source));
    }
    tool_use_result.insert("cell_type".to_owned(), json!(requested_type.unwrap_or("code")));
    tool_use_result.insert("language".to_owned(), json!(language));
    tool_use_result.insert("edit_mode".to_owned(), json!(edit_mode_out));
    if let Some(cell_id) = &result_cell_id {
        tool_use_result.insert("cell_id".to_owned(), json!(cell_id));
    }
    tool_use_result.insert("error".to_owned(), json!(""));
    tool_use_result.insert("notebook_path".to_owned(), json!(shown));
    tool_use_result.insert("original_file".to_owned(), json!(text));
    tool_use_result.insert("updated_file".to_owned(), json!(updated_file));
    FileOutcome::Answered(FileResult {
        content: Value::String(content),
        tool_use_result: Value::Object(tool_use_result),
        lines_added: 0,
        lines_removed: 0,
    })
}

/// A `cell-N` id may address the cell at index N.
/// The reference's `Wke`: a `cell-N` id addresses index N, parsed as a
/// JavaScript number, so an overflowing id keeps its scientific value.
pub(super) fn cell_index_fallback(id: &str) -> Option<f64> {
    let digits = id.strip_prefix("cell-")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<f64>().ok()
}

fn notebook_source(cell: &Value) -> String {
    match &cell["source"] {
        Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

/// The eight-hex-character id the reference gives a new cell.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the reference mixes the nanosecond clock into a 32-bit hex id"
)]
fn new_cell_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos() as u64);
    let mixed = nanos.wrapping_mul(6_364_136_223_846_793_005).rotate_left(17)
        ^ u64::from(std::process::id()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    format!("{:08x}", mixed as u32)
}

/// `JSON.stringify(notebook, null, 1)`.
fn serialize_notebook(notebook: &Value) -> String {
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut buffer = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut buffer, formatter);
    match serde::Serialize::serialize(notebook, &mut serializer) {
        Ok(()) => String::from_utf8(buffer).unwrap_or_default(),
        Err(_) => String::new(),
    }
}
