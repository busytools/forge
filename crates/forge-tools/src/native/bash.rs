//! The native `bash` family: the pure shell command-analysis modules.
//!
//! [`parser`] carries the extracted Bash parser (the lexer, the word parser
//! and the statement parser); later slices add the `ast`, `guard` and
//! `permissions` modules and the seam types the connector calls. The Bash
//! tool body, its permission gate, the sandbox and the task registry stay
//! connector-side.

pub mod parser;

pub use parser::{Abort, HeredocSpec, Mode, Node, Parser, Token, with_parser_stack};
