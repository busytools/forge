//! The native-tool seam: the tools forge's engine runs in-process, as
//! opposed to the MCP families [`crate::settings`] and [`crate::documents`]
//! answer through [`forge_mcp::ToolProvider`].
//!
//! A native tool family owns its description, input validation, execution
//! and result formatting, and reads everything session-shaped through a host
//! port that the connector implements ([`lsp::LspHost`], [`web::WebHost`]).
//! The connector keeps the tool order and advertisement, the schema
//! coercions, the permission gate and its ask frames, the hooks, the tool
//! context and the engine dispatch; a permission decision is therefore the
//! host's, and nothing here builds a second permission engine.
//!
//! The seam's shapes come from what the moved families actually return:
//! [`NativeTool`] is a tool's name, description and input schema,
//! [`NativeResult`] is its content blocks, error flag and structured
//! `tool_use_result`, and [`NativeOutcome`] adds the validation refusal and
//! the interrupt outcome the engine renders separately.

use serde_json::Value;

pub mod lsp;
pub mod web;

mod js;
mod paths;

/// One native tool as its owning module describes it for advertisement: the
/// name the model calls, the description it reads, and the JSON Schema of the
/// arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct NativeTool {
    /// The tool name the model calls.
    pub name: String,
    /// The description the model reads.
    pub description: String,
    /// The JSON Schema of the tool's arguments.
    pub input_schema: Value,
}

/// One content block of a native tool's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeBlock {
    /// A text block.
    Text(String),
}

/// A native tool call's answer: the content blocks in order, whether the
/// result is an error, and the tool-specific `tool_use_result` value the
/// event and transcript record.
#[derive(Debug, Clone, PartialEq)]
pub struct NativeResult {
    /// The result content blocks.
    pub blocks: Vec<NativeBlock>,
    /// Whether the result is a tool failure (`is_error`).
    pub is_error: bool,
    /// The structured tool-specific result, when the tool has one.
    pub tool_use_result: Option<Value>,
}

impl NativeResult {
    /// A successful single-text-block result with its structured
    /// `tool_use_result`.
    pub fn ok(content: impl Into<String>, tool_use_result: Value) -> Self {
        Self {
            blocks: vec![NativeBlock::Text(content.into())],
            is_error: false,
            tool_use_result: Some(tool_use_result),
        }
    }

    /// A failed single-text-block result: the message the reference renders,
    /// with no structured `tool_use_result`.
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            blocks: vec![NativeBlock::Text(message.into())],
            is_error: true,
            tool_use_result: None,
        }
    }

    /// The concatenated text of the result's blocks.
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .map(|block| match block {
                NativeBlock::Text(text) => text.as_str(),
            })
            .collect()
    }
}

/// A validation refusal: the wrapped `<tool_use_error>` result content and
/// the `Error: `-prefixed `tool_use_result` the invalid call records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeInvalid {
    /// The `<tool_use_error>`-wrapped content block the result carries.
    pub content: String,
    /// The `Error: `-prefixed `tool_use_result` string.
    pub tool_use_result: String,
}

/// What one native tool call returns.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeOutcome {
    /// The tool answered; [`NativeResult::is_error`] says whether the result
    /// is a failure.
    Answered(NativeResult),
    /// The input failed the tool's own validation before execution.
    Invalid(NativeInvalid),
    /// An interrupt abandoned the call: the reference's synthetic message
    /// and its denial kind.
    Interrupted {
        /// The synthetic result content.
        message: String,
        /// The denial kind the result records.
        kind: &'static str,
    },
}
