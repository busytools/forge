//! The native `bash` family: the pure shell command-analysis modules.
//!
//! [`parser`] carries the extracted Bash parser (the lexer, the word parser
//! and the statement parser); [`ast`] carries the analyzer's AST walk that
//! classifies a command. Later slices add the `guard` and `permissions`
//! modules and the seam types the connector calls. The Bash tool body, its
//! permission gate, the sandbox and the task registry stay connector-side.

pub mod ast;
pub mod parser;

pub use ast::{
    CMDSUB_OUTPUT, Complexity, SimpleCommand, TRACKED_VAR, awk_program_flag, awk_program_refusal,
    classify, gap_has_newline, has_compound_statement, has_glob, has_subshell,
    is_standalone_assignment, quote_word, spot,
};
pub use parser::{Abort, HeredocSpec, Mode, Node, Parser, Token, with_parser_stack};
