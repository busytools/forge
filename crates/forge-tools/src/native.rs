//! The native-tool seam: the tools forge's engine runs in-process. A family
//! of engine-registered native tools declares its catalogue through
//! [`host::HostToolProvider`] - the seam [`crate::settings`],
//! [`crate::documents`], [`crate::cron`], [`crate::slack`] and
//! [`crate::vault`] answer through - and the families below own their
//! descriptions, input schema, validation, execution and result formatting
//! behind a host port the connector implements for the adopted families
//! ([`file::FileHost`], [`file::FileState`], [`lsp::LspHost`],
//! [`monitor::MonitorHost`], [`skill::SkillHost`], [`task_stop::TaskStopHost`],
//! [`web::WebHost`], [`worktree::WorktreeHost`]); [`messaging::MessagingHost`],
//! [`repair::RepairHost`] and [`result_persist::ResultPersistHost`] are the
//! ports of modules the connector has not adopted yet.
//! The bash module carries the Bash gate's command-analysis seam and the
//! Bash tool body: its parser, AST classifier and removal guard are
//! host-free and called directly, its path-gate answers arrive through
//! [`bash::BashPermissionsHost`], and the tool body runs behind
//! [`bash::BashHost`].
//! The family builders ([`file::read::tool`], [`file::write::tool`],
//! [`file::edit::tool`], [`file::notebook::tool`],
//! [`file::search::glob_tool`], [`file::search::grep_tool`], [`lsp::tool`],
//! [`monitor::tool`], [`skill::tool`], [`task_stop::tool`], [`web::tools`],
//! [`web::web_fetch_tool`], [`web::web_search_tool`],
//! [`worktree::enter_tool`], [`worktree::exit_tool`]) are what a connector
//! wiring them would advertise; the connector currently advertises its own
//! captured copies of the descriptions and schemas from its tool table,
//! with its own captured-copy rewrites (the month and cache-TTL lines and
//! the wider non-single-shot Monitor deadlines), and calls this module for
//! validation, execution and the fork decision, the rule, host and
//! formatting helpers, and the prompt and notification-queue helpers (the
//! file, web, monitor, skill, task_stop and worktree builders are
//! exercised by this crate's tests). The connector keeps
//! which tools are advertised and their order, the schema coercions, the
//! permission gate and its ask frames, the hooks, the `ToolContext` and the
//! engine dispatch; a permission decision is therefore the host's, and
//! nothing here builds a second permission engine.
//!
//! The [`mod@registry`] module carries the built-in tool definitions data
//! (the base, override, Glob/Grep, Monitor and LSP schema resources), the
//! built-in name tables and the `--tools` registry grammar, exposed for the
//! connector's advertising, gating and refusal sentences: the connector
//! keeps the gate, the schema rewrites and coercions and the advertised wire
//! order, and this module owns the registry name order.
//!
//! The seam's shapes come from what the moved families actually return:
//! [`NativeTool`] is a tool's name, description and input schema,
//! [`NativeResult`] is its content blocks, error flag, structured
//! `tool_use_result` and line counts, and [`NativeOutcome`] adds the
//! validation refusal, the uncaught throw and the interrupt outcome the
//! engine renders separately. Skill carries its own [`skill::SkillOutcome`]
//! because its permission ask, rule denial, user-rejected denial and
//! not-ported answer have no [`NativeOutcome`] shape.
//!
//! The file tools are the family Read, Write, Edit, NotebookEdit, Glob and
//! Grep; [`mod@file`] carries the seam and all six moved tools. The worktree
//! family (`EnterWorktree` and `ExitWorktree`) shares [`mod@worktree`] with
//! the git worktree engine the connector's launch and agent-isolation paths
//! call. The bash module ([`mod@bash`]) carries the pure shell
//! command-analysis modules the connector's Bash gate calls directly (the
//! parser, the AST classifier, the removal guard and the permission
//! analyzer), with the path-gate answers arriving through
//! [`bash::BashPermissionsHost`], and the Bash tool body - shell selection
//! and snapshots, the foreground spawn and capture, output shaping and
//! persistence, the git-operation detection and the entrypoints - behind
//! [`bash::BashHost`]. The bash module also carries the moved `bashEditDiff`
//! engine (`bash/edit_diff.rs`): the enablement gates and the read-only
//! snapshot gate, with `reference_read_only_command`, its wrapper and
//! timeout helpers and the analyzer helpers the connector's Cmr pass shares
//! (`edit_contains_placeholder`, `edit_owe`, `edit_lat`,
//! `EDIT_DIFF_FIND_VALUE_FLAGS`) exposed for the connector's Bash permission
//! analyzer, and the shadow-repository snapshot behind
//! [`bash::BashEditDiffHost`]. The port's sandbox, shell-task registry, and
//! the Bash child's process spawn and child environment stay connector-side.
//!
//! [`repair`] carries the streamed tool-input repair behind
//! [`repair::RepairHost`], [`report_findings`] carries the ReportFindings body
//! and its schema validation, and [`result_persist`] carries the result
//! persistence behind [`result_persist::ResultPersistHost`], which supplies
//! the environment and configured Bash-limit reads, the session's
//! tool-results directory and the array content's pretty JSON; the cap table,
//! the number coercion and the preview cut are host-free. [`mod@messaging`]
//! carries `SendMessage` and `ListAgents` behind [`messaging::MessagingHost`].
//! These modules and [`mod@registry`] are exposed for the connector, which
//! has not adopted them yet.

use serde_json::Value;

pub mod bash;
pub mod file;
pub mod host;
pub mod lsp;
pub mod messaging;
pub mod monitor;
pub mod registry;
pub mod repair;
pub mod report_findings;
pub mod result_persist;
pub mod skill;
pub mod task_stop;
pub mod web;
pub mod worktree;

mod js;
mod paths;

/// Wraps a validation, refusal or spawn message the way the reference's
/// error block does.
pub(crate) fn wrap_tool_error(message: &str) -> String {
    format!("<tool_use_error>{message}</tool_use_error>")
}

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
/// result is an error, the tool-specific `tool_use_result` value the event
/// and transcript record, and the line counts the connector's turn
/// accounting consumes.
#[derive(Debug, Clone, PartialEq)]
pub struct NativeResult {
    /// The result content blocks.
    pub blocks: Vec<NativeBlock>,
    /// Whether the result is a tool failure (`is_error`).
    pub is_error: bool,
    /// The structured tool-specific result, when the tool has one.
    pub tool_use_result: Option<Value>,
    /// Lines a file tool added, counted for the connector's turn accounting;
    /// zero for tools that report no line counts.
    pub lines_added: u64,
    /// Lines a file tool removed, counted for the connector's turn
    /// accounting; zero for tools that report no line counts.
    pub lines_removed: u64,
}

impl NativeResult {
    /// A successful single-text-block result with its structured
    /// `tool_use_result` and zero line counts.
    pub fn ok(content: impl Into<String>, tool_use_result: Value) -> Self {
        Self {
            blocks: vec![NativeBlock::Text(content.into())],
            is_error: false,
            tool_use_result: Some(tool_use_result),
            lines_added: 0,
            lines_removed: 0,
        }
    }

    /// A failed single-text-block result: the message the reference renders,
    /// with no structured `tool_use_result` and zero line counts.
    ///
    /// A result with `is_error: true` maps to the connector's failed-tool
    /// event, whose `tool_use_result` is the `Error: <message>` string
    /// derived from the result's text; [`NativeResult::tool_use_result`]
    /// carries the structured success value only.
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            blocks: vec![NativeBlock::Text(message.into())],
            is_error: true,
            tool_use_result: None,
            lines_added: 0,
            lines_removed: 0,
        }
    }

    /// Sets the line counts a file tool's edit reports to the connector's
    /// turn accounting.
    pub fn with_lines(mut self, lines_added: u64, lines_removed: u64) -> Self {
        self.lines_added = lines_added;
        self.lines_removed = lines_removed;
        self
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

/// A validation refusal: the result content block and the `tool_use_result`
/// string the invalid call records.
///
/// `content` is the rendered result block content verbatim: normally
/// `<tool_use_error>`-wrapped, with [`monitor::plan`]'s both/neither
/// refusal the one bare exception.
///
/// `tool_use_result` has two shapes, chosen by the producer:
///
/// - a schema refusal from [`file::search::validate_search`],
///   [`lsp::validate_input`], [`web::validate`],
///   [`monitor::validate_input`], [`monitor::plan`]'s `ws` refinement,
///   [`skill::validate_input`] or [`task_stop::validate_input`] is
///   `InputValidationError: <pretty JSON issue array>`;
/// - a value refusal is `Error: <message>`: [`lsp::validate`]'s path check,
///   [`web::validate`]'s `WebSearch` domain conflict (whose message already
///   begins with `Error: ` so the prefix appears twice),
///   [`monitor::plan`]'s exactly-one refusal, and
///   [`task_stop::validate_input`]'s missing-parameter refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeInvalid {
    /// The rendered result content block, verbatim: normally
    /// `<tool_use_error>`-wrapped; [`monitor::plan`]'s both/neither refusal
    /// is bare (`exactly one of command or ws is required`).
    pub content: String,
    /// The `tool_use_result` string: `InputValidationError: <pretty JSON
    /// issue array>` for a schema refusal ([`file::search::validate_search`],
    /// [`lsp::validate_input`], [`web::validate`],
    /// [`monitor::validate_input`], [`monitor::plan`]'s `ws` refinement,
    /// [`skill::validate_input`], [`task_stop::validate_input`]) and
    /// `Error: <message>` for a value refusal ([`lsp::validate`]'s path
    /// check, [`web::validate`]'s `WebSearch` domain conflict,
    /// [`monitor::plan`]'s exactly-one refusal, [`task_stop::validate_input`]'s
    /// missing-parameter refusal).
    pub tool_use_result: String,
}

/// What one native tool call returns.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeOutcome {
    /// The tool answered; [`NativeResult::is_error`] says whether the result
    /// is a failure. A result with `is_error: true` maps to the connector's
    /// failed-tool event, whose `tool_use_result` is the `Error: <message>`
    /// string derived from the result's text; [`NativeResult::tool_use_result`]
    /// is the structured success value only.
    Answered(NativeResult),
    /// The input failed the tool's own validation before execution.
    Invalid(NativeInvalid),
    /// An uncaught tool throw: the connector renders `message` verbatim as
    /// the failed result content and records `message` with any
    /// `<tool_use_error>` wrapper layers stripped and no `Error: ` prefix as
    /// `tool_use_result` (Monitor's `ws` target guard throws its own bare
    /// sentence).
    Thrown {
        /// The message the result carries.
        message: String,
    },
    /// An interrupt abandoned the call: the reference's synthetic message
    /// and its denial kind.
    Interrupted {
        /// The synthetic result content.
        message: String,
        /// The denial kind the result records.
        kind: &'static str,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_results_default_to_zero_lines_and_take_the_builder() {
        let ok = NativeResult::ok("done", json!({"ok": true}));
        assert_eq!((ok.lines_added, ok.lines_removed), (0, 0));
        let failed = NativeResult::failed("bad");
        assert_eq!((failed.lines_added, failed.lines_removed), (0, 0));
        let edited = NativeResult::ok("edited", json!({})).with_lines(3, 1);
        assert_eq!((edited.lines_added, edited.lines_removed), (3, 1));
        assert!(!edited.is_error);
    }
}
