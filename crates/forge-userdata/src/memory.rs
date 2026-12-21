//! Readers for the user's `CLAUDE.md` (per-repo instructions) and the
//! per-project auto-memory file
//! (`<config_dir>/projects/<project_key>/memory/MEMORY.md`).
//!
//! The caller (typically a `ForgeSdkBridge`) threads the resolved
//! `config_dir` in; the project-key sanitiser from
//! `forge_userdata::catalog::scan` keeps the on-disk layout
//! aligned with what the `claude` CLI writes.

use std::path::{Path, PathBuf};

/// Resolve the path to a project's auto-memory file:
/// `<config_dir>/projects/<project_key>/memory/MEMORY.md`.
///
/// Always returns a resolved path; the caller decides whether the
/// file exists.
pub fn project_memory_path(config_dir: &Path, cwd: &Path) -> PathBuf {
    let key = crate::catalog::scan::project_key_for_directory(Some(&cwd.to_string_lossy()));
    forge_sdk::projects_dir_for(config_dir).join(key).join("memory").join("MEMORY.md")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn project_memory_path_uses_project_key_layout() {
        // The CLI's project-key layout keeps the leading dash from absolute
        // paths starting with `/`. Earlier TUI code stripped it, which
        // produced a different directory than the CLI uses and thus never
        // found the memory file. Pin the behaviour.
        let cases = [
            ("/tmp/forge_test_memory_cfg", "/tmp/some/proj", "-tmp-some-proj"),
            ("/tmp/forge_test_memory_cfg2", "/Users/me/proj", "-Users-me-proj"),
        ];
        for (config_dir, cwd, key) in cases {
            let path = project_memory_path(Path::new(config_dir), Path::new(cwd));
            let expected: PathBuf = ["projects", key, "memory", "MEMORY.md"].iter().collect();
            assert_eq!(path, Path::new(config_dir).join(expected), "{cwd}");
        }
    }
}
