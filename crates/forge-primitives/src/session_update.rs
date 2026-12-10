//! Wire-side support types for streaming session events: tool-call
//! envelopes and the diffs they carry.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Typed tool-call category. Unknown wire values fall through to
/// `Other` so a new CLI variant doesn't break decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Execute,
    Search,
    Fetch,
    Think,
    SwitchMode,
    #[serde(other)]
    Other,
}

/// Lifecycle state of a tool call. Unknown wire values fall through
/// to `Pending` so a new CLI variant doesn't break decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    InProgress,
    Completed,
    Failed,
    Killed,
    #[serde(other)]
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub tool_call_id: String,
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolCallStatus,
    pub content: Vec<ToolCallContent>,
    pub raw_input: Option<Value>,
    pub raw_output: Option<String>,
    pub locations: Vec<ToolCallLocation>,
    pub meta: Option<Value>,
}

/// File path + optional 1-based line number a tool call inspected
/// or modified. Used by the chat renderer's clickable file glyphs
/// and by `/diff` to open the right file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallLocation {
    pub path: std::path::PathBuf,
    pub line: Option<u32>,
}

impl ToolCallLocation {
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into(), line: None }
    }

    pub fn line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolCallContent {
    Diff { new_path: String, old: String, new: String, repository: Option<String> },
}
