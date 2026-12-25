//! Path resolution shared by the native file-reading tools: `~` expansion,
//! joining against the session's working directory, and lexical
//! normalisation. Moved from the connector so the tool's own path handling
//! travels with it.

use std::path::{Component, Path, PathBuf};

/// Resolves a tool's `filePath` against the session's working directory: a
/// leading `~/` expands against `HOME`, a relative path joins the canonical
/// working directory, and `.`/`..` are folded lexically.
pub(crate) fn resolve_path(raw: &str, cwd: &Path) -> PathBuf {
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        home_dir().join(rest)
    } else if raw == "~" {
        home_dir()
    } else if raw.is_empty() {
        cwd.to_path_buf()
    } else {
        PathBuf::from(raw)
    };
    let base = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let joined = if expanded.is_absolute() { expanded } else { base.join(expanded) };
    normalise(&joined)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// Folds `.` away and cancels `..` against a preceding ordinary component,
/// touching no filesystem state.
pub(crate) fn normalise(path: &Path) -> PathBuf {
    let mut parts: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(Component::Normal(_))) {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    parts.iter().collect()
}
