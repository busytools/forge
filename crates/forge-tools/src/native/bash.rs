//! The native `bash` family: the pure shell command-analysis modules and the
//! seam the connector's Bash permission gate implements.
//!
//! [`parser`] carries the extracted Bash parser (the lexer, the word parser
//! and the statement parser); [`ast`] carries the analyzer's AST walk that
//! classifies a command; [`guard`] carries the static removal guard's text
//! and parse half; [`permissions`] carries the command-target path policy and
//! the removal policy. The Bash tool body, its permission engine, the sandbox
//! and the task registry stay connector-side, so what the analysis modules
//! need from that engine arrives through [`BashPermissionsHost`].

use std::path::{Path, PathBuf};

use forge_primitives::permissions::{AllowRule, DecisionReason};

pub mod ast;
pub mod guard;
pub mod parser;
pub mod permissions;

pub use ast::{
    CMDSUB_OUTPUT, Complexity, SimpleCommand, TRACKED_VAR, awk_program_flag, awk_program_refusal,
    classify, gap_has_newline, has_compound_statement, has_glob, has_subshell,
    is_standalone_assignment, quote_word, spot,
};
pub use guard::{
    GuardAsk, assignment_allowed, guard_ask, removal_guard, split_guard_commands,
    variable_removal_guard,
};
pub use parser::{Abort, HeredocSpec, Mode, Node, Parser, Token, with_parser_stack};
pub use permissions::{
    COMMAND_DIRECTIONS, PathAsk, PathPolicy, PolicyContext, PolicyNode, ReadBlockWalk,
    RemovalDecision, cd_resolved_path, command_targets, command_verb, count_if, em_path_decision,
    env_prefix_unsafe, home_dir, per_command_policy, read_block_walk, read_paths_for_command,
    removal_policy, sed_reads_only, sed_script_is_read_only, suggestion_directory, unique,
};

/// The file-tool operation the path gate sees (port `GateOperation`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathOperation {
    /// A read of the path.
    Read,
    /// A write to an existing path.
    Write,
    /// A write that creates the path.
    Create,
}

/// The path-rule sets for one tool behavior (port `PathRules`).
#[derive(Clone, Debug, Default)]
pub struct PathRules {
    /// Rules admitting the path.
    pub allow: Vec<AllowRule>,
    /// Rules denying the path.
    pub deny: Vec<AllowRule>,
    /// Rules asking for approval on the path.
    pub ask: Vec<AllowRule>,
}

/// The path gate's answer for one path (port `PathDecision`, 1:1).
#[derive(Clone, Debug, PartialEq)]
pub struct PathDecision {
    /// Whether the gate admitted the path.
    pub allowed: bool,
    /// Why the gate answered as it did.
    pub reason: DecisionReason,
    /// Whether the path lies under the working directories, when the gate
    /// determines it.
    pub is_in_working_dir: Option<bool>,
    /// The path the gate resolved the raw spelling to.
    pub resolved_path: PathBuf,
}

/// What the moved command-analysis modules need from the connector's
/// permission engine.
pub trait BashPermissionsHost: Send + Sync {
    /// The session working directory the gate anchors at (port
    /// `GateContext.cwd`).
    fn cwd(&self) -> &Path;
    /// Port `GateContext.additional_working_directories`.
    fn additional_working_directories(&self) -> &[PathBuf];
    /// Port `GateContext.block_reads_outside_working_directories`.
    fn block_reads_outside_working_directories(&self) -> bool;
    /// Port `em_decision(raw, operation, gate, rules)` over the connector's
    /// gate and rules.
    fn em_decision(&self, raw: &str, operation: PathOperation) -> PathDecision;
    /// Port `matching_path_rules(rules, tool, path, cwd, all_spellings)` with
    /// the host's cwd.
    fn matching_path_rules(
        &self,
        rules: &[AllowRule],
        tool: &str,
        path: &Path,
        all_spellings: bool,
    ) -> Vec<AllowRule>;
    /// Port `permission_gate::READ_BLOCK_SENTENCE`.
    fn read_block_sentence(&self) -> &'static str;
}
