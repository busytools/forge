//! The worktree module's root re-exports, read from outside the crate.
//!
//! A descendant test inside the crate still compiles if a re-export narrows
//! to `pub(crate)`, so these import the names through
//! `forge_tools::native::worktree` the way a host crate does.

use std::path::{Path, PathBuf};

use forge_tools::native::worktree::{
    AgentWorktree, create, create_agent_worktree, random_name, repo_root, validate_name,
};

#[test]
fn the_root_export_keeps_the_engine_signatures() {
    // The return placeholder lets inference resolve it from the export while
    // keeping the nested `Result` type out of the signature.
    let _: fn(&Path, &str) -> _ = create;
    let _: fn(&Path, &str) -> Result<AgentWorktree, String> = create_agent_worktree;
    let _: fn(&Path) -> Option<PathBuf> = repo_root;
}

#[test]
fn the_root_export_keeps_the_name_helpers() {
    let name = random_name();
    assert_eq!(name.split('-').count(), 3, "{name}");
    assert!(validate_name(&name).is_ok(), "{name}");
    assert!(validate_name("bad/../name").is_err());
}
