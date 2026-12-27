//! `--worktree`: a fresh git worktree for the session.

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ADJECTIVES: &[&str] = &[
    "swirling", "quiet", "brave", "gentle", "bright", "hidden", "brisk", "calm", "eager", "fuzzy",
];
const VERBS: &[&str] = &[
    "swinging",
    "drifting",
    "leaping",
    "humming",
    "gliding",
    "wandering",
    "dancing",
    "singing",
    "racing",
    "soaring",
];
const NOUNS: &[&str] =
    &["dove", "otter", "crane", "fox", "heron", "lynx", "marten", "panda", "raven", "wolf"];

/// A two- or three-word name in the reference's shape, re-exported for the
/// connector's `WorktreeCreate` hook when the request names no worktree.
pub fn random_name() -> String {
    let uuid = uuid::Uuid::new_v4();
    let bytes = uuid.as_bytes();
    let pick = |list: &[&str], byte: u8| list[byte as usize % list.len()].to_owned();
    format!("{}-{}-{}", pick(ADJECTIVES, bytes[0]), pick(VERBS, bytes[1]), pick(NOUNS, bytes[2]))
}

/// The `ps` start time a lock reason carries. The reference reads it with
/// `LC_ALL=C TZ=UTC`; a record written in the local zone fails its pid-reuse
/// check.
pub(crate) fn process_start_of(pid: u32) -> String {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output();
    match output {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        _ => String::new(),
    }
}

/// The repository root above `cwd`, or `None` outside a repository.
pub fn repo_root(cwd: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// The main repository root, even when `cwd` is inside a linked worktree.
/// `rev-parse --show-toplevel` names the worktree itself, so a `--worktree`
/// run from inside one would look for a nested `.claude/worktrees` path; the
/// common git dir always belongs to the main repository, so its parent is the
/// root. The reference resolves the main root the same way and reuses or
/// creates under it (measured 2026-11-18).
fn main_root(cwd: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()?;
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !text.is_empty() {
            let common = PathBuf::from(&text);
            if let Some(parent) = common.parent()
                && parent.join(".git").exists()
            {
                return Some(parent.to_path_buf());
            }
        }
    }
    repo_root(cwd)
}

/// `Ske`: the reference's worktree-name validation. A name is at most 64
/// characters, each `/`-separated segment is non-empty and `[a-zA-Z0-9._-]+`,
/// and no segment is `.`, `..` or a `.git` reserved name. Re-exported for
/// the connector's `WorktreeCreate` hook, which skips the hook when the
/// requested name fails validation so the schema reports the invalid name.
pub fn validate_name(name: &str) -> Result<(), String> {
    let units = name.encode_utf16().count();
    if units > 64 {
        return Err(format!("Invalid worktree name: must be 64 characters or fewer (got {units})"));
    }
    for segment in name.split('/') {
        if segment == "." || segment == ".." {
            return Err(format!(
                "Invalid worktree name \"{name}\": must not contain \".\" or \"..\" path segments"
            ));
        }
        if segment.to_lowercase().trim_end_matches('.') == ".git" {
            return Err(format!(
                "Invalid worktree name \"{name}\": \"{segment}\" is a reserved git directory name"
            ));
        }
        if segment.is_empty()
            || !segment
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
        {
            return Err(format!(
                "Invalid worktree name \"{name}\": each \"/\"-separated segment must be non-empty and contain only letters, digits, dots, underscores, and dashes"
            ));
        }
    }
    Ok(())
}

/// `Uct`: the branch and path spelling, with each `/` replaced by `+`.
fn transformed(name: &str) -> String {
    name.replace('/', "+")
}

/// `Oct`: refuse a repository-committed symlink at `.claude`,
/// `.claude/worktrees` or the leaf, which could redirect creation outside the
/// repository.
fn refuse_symlink(path: &Path) -> Result<(), String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        // An lstat failure is refused rather than read as "not a symlink".
        Err(error) => {
            return Err(format!(
                "Cannot create worktree: failed to lstat {}: {error}",
                path.display()
            ));
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "Cannot create worktree: {} is a symlink. A repository-committed symlink at .claude, .claude/worktrees, or .claude/worktrees/<name> could redirect worktree creation outside the repository. Remove the symlink and retry.",
            path.display()
        ));
    }
    Ok(())
}

/// The current branch name, or `HEAD` when detached.
fn current_branch(root: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|branch| !branch.is_empty() && branch != "HEAD")
        .unwrap_or_else(|| "HEAD".to_owned())
}

/// `origin/<branch>` when it resolves, else `None`.
fn origin_commit(root: &Path, origin: &str) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "--quiet", origin])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// The repository's resolved git directory (a worktree's `.git` is a file).
fn git_dir(root: &Path) -> Option<std::path::PathBuf> {
    let output =
        Command::new("git").arg("-C").arg(root).args(["rev-parse", "--git-dir"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let path = std::path::PathBuf::from(text);
    Some(if path.is_absolute() { path } else { root.join(path) })
}

/// Whether `FETCH_HEAD` was written within the last day.
fn fetch_head_recent(root: &Path) -> bool {
    git_dir(root)
        .map(|dir| dir.join("FETCH_HEAD"))
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|when| when.elapsed().ok())
        .is_some_and(|age| age < std::time::Duration::from_secs(86_400))
}

/// Runs a git command, optionally bounded; true on exit 0.
fn git_bounded(mut command: Command, timeout: Option<std::time::Duration>) -> bool {
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let Some(limit) = timeout else {
        return child.wait().is_ok_and(|status| status.success());
    };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if started.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(_) => return false,
        }
    }
}

/// The base ref: `origin/<branch>` after a fetch, else local HEAD. A refresh
/// of an existing origin branch is bounded at five seconds; the first fetch
/// is not.
fn base_ref(root: &Path) -> String {
    let branch = current_branch(root);
    if branch == "HEAD" {
        return "HEAD".to_owned();
    }
    let origin = format!("origin/{branch}");
    let existing = origin_commit(root, &origin);
    if existing.is_some() && fetch_head_recent(root) {
        return origin;
    }
    let mut fetch = Command::new("git");
    fetch
        .arg("-C")
        .arg(root)
        .args(["fetch", "--upload-pack=git-upload-pack", "origin", "--", &branch])
        .stderr(Stdio::null());
    // A refresh is bounded at five seconds; the first fetch gets a longer
    // guard so a hung remote cannot swallow SIGINT.
    let bounded = Some(if existing.is_some() {
        std::time::Duration::from_secs(5)
    } else {
        std::time::Duration::from_secs(30)
    });
    if git_bounded(fetch, bounded) {
        return origin;
    }
    // A failed refresh keeps the remote ref the reference already resolved.
    if existing.is_some() {
        return origin;
    }
    // The reference logs the failure to its internal logger only; `-p` writes
    // nothing to stderr for it (measured on a repository with no remote).
    "HEAD".to_owned()
}

/// The gitdir a linked worktree's `.git` file names, when `path` is one. A
/// plain directory and a main checkout have a real `.git` directory, so they
/// are not linked worktrees.
fn linked_worktree_git_dir(path: &Path) -> Option<PathBuf> {
    let pointer = path.join(".git");
    let metadata = std::fs::symlink_metadata(&pointer).ok()?;
    if metadata.is_dir() {
        return None;
    }
    let text = std::fs::read_to_string(&pointer).ok()?;
    let rest = text.trim().strip_prefix("gitdir:")?.trim();
    if rest.is_empty() {
        return None;
    }
    let target = PathBuf::from(rest);
    Some(if target.is_absolute() { target } else { path.join(target) })
}

/// `Iwe`'s existing-worktree branch: a path that is a linked worktree of this
/// repository is reused as-is (no add, no base move); one registered to a
/// different repository is refused with the reference's sentence.
fn reuse_existing_worktree(root: &Path, path: &Path) -> Result<bool, String> {
    let Some(gitdir) = linked_worktree_git_dir(path) else {
        return Ok(false);
    };
    let Some(repo_git) = git_dir(root) else {
        return Ok(false);
    };
    let expected = repo_git.join("worktrees");
    let Some(registered) = gitdir.parent() else {
        return Ok(false);
    };
    let same = match (std::fs::canonicalize(registered), std::fs::canonicalize(&expected)) {
        (Ok(left), Ok(right)) => left == right,
        _ => registered == expected,
    };
    if same {
        return Ok(true);
    }
    Err(format!(
        "The worktree directory at {} belongs to a different repository (registered under {}, expected under {}). Remove that directory or choose a different worktree name.",
        path.display(),
        registered.display(),
        expected.display()
    ))
}

/// The lock reason the reference writes: `claude session <name> (pid <pid>
/// start <ps lstart, UTC>)`, the start omitted when `ps` answers nothing.
fn lock_reason(name: &str) -> String {
    let start = process_start_of(std::process::id());
    if start.is_empty() {
        format!("claude session {name} (pid {})", std::process::id())
    } else {
        format!("claude session {name} (pid {} start {start})", std::process::id())
    }
}

/// The reference's lock-reason shape (`kE`): `claude (agent|session) <name>
/// (pid <pid>[ start <ps lstart>])`.
pub(crate) fn claude_lock_reason(reason: &str) -> Option<(u32, Option<&str>)> {
    static REASON: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let regex = REASON.get_or_init(|| {
        regex::Regex::new(
            r"^claude (?:agent|session) .{1,255} \(pid (\d{1,10})(?: start (.{1,255}))?\)$",
        )
        .ok()
    });
    let captures = regex.as_ref()?.captures(reason)?;
    let pid = captures.get(1)?.as_str().parse().ok()?;
    Some((pid, captures.get(2).map(|start| start.as_str())))
}

/// The `locked <reason>` line of the worktree list entry for `path`. A
/// registry that cannot be read is an error, which `Lht` treats as a guest;
/// no matching entry is `Ok(None)`, which it treats as an owner.
fn existing_lock_reason(root: &Path, path: &Path) -> std::io::Result<Option<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["worktree", "list", "--porcelain"])
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut current: Option<PathBuf> = None;
    for line in text.lines() {
        if let Some(entry) = line.strip_prefix("worktree ") {
            current = Some(PathBuf::from(entry));
        } else if let Some(reason) = line.strip_prefix("locked") {
            let same = current.as_deref().is_some_and(|entry| {
                match (std::fs::canonicalize(entry), std::fs::canonicalize(path)) {
                    (Ok(left), Ok(right)) => left == right,
                    _ => entry == path,
                }
            });
            if same {
                // A lock with no `--reason` prints a bare `locked` line.
                return Ok(Some(reason.trim().to_owned()));
            }
        }
    }
    Ok(None)
}

/// `Lht`'s branches after the lock command failed.
#[derive(Debug, PartialEq)]
enum FailedLock {
    /// The existing lock stays: this session is a guest, not the owner.
    Guest,
    /// No lock the session can see: the session owns the tree.
    Owner,
    /// A Claude lock whose pid is gone: clear it and take the lock.
    Stale,
}

fn classify_failed_lock(existing: std::io::Result<Option<String>>) -> FailedLock {
    classify_failed_lock_with(existing, process_alive)
}

fn classify_failed_lock_with(
    existing: std::io::Result<Option<String>>,
    alive: impl Fn(u32) -> bool,
) -> FailedLock {
    match existing {
        // The reference's registry-read catch treats the session as a guest.
        Err(_) => FailedLock::Guest,
        Ok(None) => FailedLock::Owner,
        Ok(Some(reason)) => match claude_lock_reason(&reason) {
            // `!kE.test(M)`: a reason of any other shape is left in place.
            None => FailedLock::Guest,
            Some((pid, _)) if pid == std::process::id() => FailedLock::Owner,
            // `Kct` ignores the start stamp: any live foreign pid owns the
            // worktree, so its lock is left in place. `Yi` treats EPERM as
            // dead (`process.kill` throws and its catch returns false), so a
            // signal-permission failure lands in the stale arm like a dead
            // pid.
            Some((pid, _)) if alive(pid) => FailedLock::Guest,
            Some(_) => FailedLock::Stale,
        },
    }
}

pub(crate) fn process_alive(pid: u32) -> bool {
    // `Yi`: pid 0/1 and a signal-permission failure are not a live owner. A
    // pid that does not fit i32 is never probed (a negative pid addresses a
    // process group). `test_kill_process` probes with signal 0 without
    // sending one: `Ok` is the reference's success, and a permission or
    // nonexistent-process error is both dead.
    if pid <= 1 {
        return false;
    }
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

/// `Lht`: locks the worktree. Any lock this session cannot prove stale is left
/// in place, making the session a guest: a lock it fails to read, a non-Claude
/// reason, and a live foreign pid (with or without a start stamp). Only a dead
/// Claude pid's lock is cleared and re-taken.
fn lock_worktree(root: &Path, path: &Path, name: &str) -> bool {
    let reason = lock_reason(name);
    let lock = |reason: &str| {
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["worktree", "lock", "--reason", reason])
            .arg(path)
            .output()
            .is_ok_and(|output| output.status.success())
    };
    if lock(&reason) {
        return false;
    }
    match classify_failed_lock(existing_lock_reason(root, path)) {
        FailedLock::Guest => true,
        FailedLock::Owner => false,
        FailedLock::Stale => {
            let _ = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["worktree", "unlock"])
                .arg(path)
                .output();
            let _ = lock(&reason);
            false
        }
    }
}

/// The `--worktree` add failure sentences. The branch-checked-out and
/// already-exists shapes are the reference's own; anything else keeps git's
/// stderr under its "Failed to create worktree:" sentence.
fn add_failure(stderr: &str, branch: &str, name: &str, path: &Path) -> String {
    if let Some(other) = already_used_path(stderr) {
        return format!(
            "branch \"{branch}\" for worktree \"{name}\" is already checked out in a worktree at {other}. cd into that directory and run `forge`, remove it with `git worktree remove {other}`, or pass a different --worktree name."
        );
    }
    if stderr.lines().any(|line| line.starts_with("fatal: ") && line.contains(" already exists")) {
        return format!(
            "worktree \"{name}\" already exists at {} but cannot be reused ({stderr}). Remove that directory (`git worktree remove {}` if it's a registered worktree, or `rm -rf {}` if it's a stray directory) or pass a different --worktree name.",
            path.display(),
            path.display(),
            path.display()
        );
    }
    format!("Failed to create worktree: {stderr}")
}

/// `YHn`: the path git names after `already used by worktree at `.
fn already_used_path(stderr: &str) -> Option<&str> {
    let marker = "already used by worktree at ";
    let start = stderr.rfind(marker)? + marker.len();
    let rest = &stderr[start..];
    let end = rest.find(' ').unwrap_or(rest.len());
    let path = rest[..end].trim_matches(|character| character == '\'' || character == '"');
    if path.is_empty() || path.contains('\'') {
        return None;
    }
    Some(path)
}

/// Creates (and locks) the session's worktree. `name` is empty for a
/// generated one. The bool is the lock verdict: `true` when a live owner's
/// lock was left in place, making this session a guest.
pub fn create(cwd: &Path, name: &str) -> Result<(PathBuf, bool), String> {
    create_inner_recorded(cwd, name, true)
}

/// Creates a worktree from the current HEAD without touching a remote, the
/// way `EnterWorktree` does.
pub(crate) fn create_local(cwd: &Path, name: &str) -> Result<(PathBuf, bool), String> {
    create_inner_recorded(cwd, name, false)
}

/// The path-only view of `create_inner_recorded`, for the tests that predate
/// the lock verdict.
#[cfg(test)]
fn create_inner(cwd: &Path, name: &str, fetch: bool) -> Result<PathBuf, String> {
    create_inner_recorded(cwd, name, fetch).map(|(path, _)| path)
}

fn create_inner_recorded(cwd: &Path, name: &str, fetch: bool) -> Result<(PathBuf, bool), String> {
    let Some(root) = main_root(cwd) else {
        return Err(format!(
            "Error: Can only use --worktree in a git repository, but {} is not a git repository. Configure a WorktreeCreate hook in settings.json to use --worktree with other VCS systems.",
            cwd.display()
        ));
    };
    let name = if name.is_empty() {
        random_name()
    } else {
        validate_name(name)?;
        name.to_owned()
    };
    let leaf = transformed(&name);
    let worktrees = root.join(".claude/worktrees");
    refuse_symlink(&root.join(".claude"))?;
    refuse_symlink(&worktrees)?;
    let path = worktrees.join(&leaf);
    refuse_symlink(&path)?;
    std::fs::create_dir_all(&worktrees).map_err(|error| error.to_string())?;
    // An existing linked worktree is reused: the reference skips the add and
    // does not move its base (measured 2026-11-18), so a resumed session's
    // worktree keeps its checkout.
    if reuse_existing_worktree(&root, &path)? {
        let guest = lock_worktree(&root, &path, &name);
        return Ok((path, guest));
    }
    let branch = format!("worktree-{leaf}");
    let base = if fetch { base_ref(&root) } else { "HEAD".to_owned() };
    let output = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["worktree", "add", "--no-track", "-B", &branch])
        .arg(&path)
        .arg(&base)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(add_failure(&stderr, &branch, &name, &path));
    }
    copy_worktree_include(&root, &path);
    let guest = lock_worktree(&root, &path, &name);
    Ok((path, guest))
}

/// `BHn`: copies the gitignored files named by `<root>/.worktreeinclude` into
/// a freshly created worktree, from the main checkout `root` to `worktree`.
/// Runs only on a fresh `git worktree add`; a reused worktree returns earlier.
/// Returns the relative paths copied, in copy order.
fn copy_worktree_include(root: &Path, worktree: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(root.join(".worktreeinclude")) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let patterns: Vec<String> = text
        .split('\n')
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    if patterns.is_empty() {
        return Vec::new();
    }
    let Some(listed) = git_ignored_listing(root, true, &[]) else {
        return Vec::new();
    };
    let mut builder = GitignoreBuilder::new("");
    let _ = builder.case_insensitive(true);
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let _ = builder.add_line(None, line);
    }
    let Ok(matcher) = builder.build() else {
        return Vec::new();
    };
    let mut selected: Vec<String> = listed
        .iter()
        .filter(|path| !path.ends_with('/') && matcher_ignores(&matcher, path, false))
        .cloned()
        .collect();
    let directories: Vec<String> = listed
        .iter()
        .filter(|path| path.ends_with('/'))
        .filter(|path| directory_selected(&patterns, path, &matcher))
        .cloned()
        .collect();
    if !directories.is_empty()
        && let Some(files) = git_ignored_listing(root, false, &directories)
    {
        for path in files {
            if matcher_ignores(&matcher, &path, false) {
                selected.push(path);
            }
        }
    }
    let Ok(worktree_real) = std::fs::canonicalize(worktree) else {
        return Vec::new();
    };
    let mut copied = Vec::new();
    for relative in selected {
        let source = root.join(&relative);
        let destination = worktree.join(&relative);
        let Ok(metadata) = std::fs::symlink_metadata(&source) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if destination_escapes(&destination, &worktree_real) {
            continue;
        }
        let copied_file = destination
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::copy(&source, &destination))
            .map(|_| ());
        if copied_file.is_ok() {
            copied.push(relative);
        }
    }
    copied
}

/// `git ls-files --others --ignored --exclude-standard` over `root`, either
/// with `--directory` or filtered to `paths`; `None` for a failed or empty
/// answer.
fn git_ignored_listing(root: &Path, directory: bool, paths: &[String]) -> Option<Vec<String>> {
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(["ls-files", "--others", "--ignored", "--exclude-standard"]);
    if directory {
        command.arg("--directory");
    } else {
        command.arg("--");
        command.args(paths);
    }
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.split('\n').filter(|line| !line.is_empty()).map(str::to_owned).collect())
}

/// Whether the `.worktreeinclude` matcher ignores `relative`; a trailing `/`
/// marks a directory candidate and is tested with `is_dir = true`.
fn matcher_ignores(matcher: &Gitignore, relative: &str, is_dir: bool) -> bool {
    let relative = relative.strip_suffix('/').unwrap_or(relative);
    if relative.is_empty() {
        return false;
    }
    matcher.matched_path_or_any_parents(Path::new(relative), is_dir).is_ignore()
}

/// The reference's directory heuristic: a collapsed git directory candidate
/// (`directory` ends with `/`) is selected when a `.worktreeinclude` pattern
/// names something inside it, or the matcher ignores the directory itself.
fn directory_selected(patterns: &[String], directory: &str, matcher: &Gitignore) -> bool {
    if patterns.iter().any(|pattern| pattern_names_directory(pattern, directory)) {
        return true;
    }
    let trimmed = directory.strip_suffix('/').unwrap_or(directory);
    matcher_ignores(matcher, trimmed, true)
}

/// The JS predicate over one `.worktreeinclude` pattern and one directory
/// candidate: prefix match, wildcard-prefix match, and the `**/` first-segment
/// match.
fn pattern_names_directory(pattern: &str, directory: &str) -> bool {
    let ve = pattern.strip_prefix('/').unwrap_or(pattern);
    if ve.starts_with(directory) {
        return true;
    }
    if let Some(index) = first_wildcard(ve)
        && index > 0
        && directory.starts_with(&ve[..index])
    {
        return true;
    }
    let mut xe = ve;
    while let Some(rest) = xe.strip_prefix("**/") {
        xe = rest;
    }
    if xe != ve {
        let segment = xe.split('/').next().unwrap_or(xe);
        let wildcard = first_wildcard(segment);
        let raw = match wildcard {
            Some(index) => &segment[..index],
            None => segment,
        };
        let head = raw.replace('\\', "").to_lowercase();
        if !head.is_empty() {
            let components: Vec<String> = directory
                .strip_suffix('/')
                .unwrap_or(directory)
                .split('/')
                .map(str::to_lowercase)
                .collect();
            let matched = match wildcard {
                None => components.contains(&head),
                Some(_) => components.iter().any(|component| component.starts_with(&head)),
            };
            if matched {
                return true;
            }
        }
    }
    false
}

fn first_wildcard(text: &str) -> Option<usize> {
    text.char_indices()
        .find(|(_, character)| matches!(character, '*' | '?' | '['))
        .map(|(index, _)| index)
}

/// `Pwe`: whether copying to `destination` would leave the canonical worktree
/// root through a committed symlink (a parent chain resolving outside the
/// root, an unresolvable ancestor, or a symlink leaf).
fn destination_escapes(destination: &Path, root_real: &Path) -> bool {
    let mut current = destination.parent().unwrap_or(destination);
    loop {
        match std::fs::canonicalize(current) {
            Ok(resolved) => {
                if resolved != root_real && !resolved.starts_with(root_real) {
                    return true;
                }
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(current) {
                    Err(lstat_error) if lstat_error.kind() == std::io::ErrorKind::NotFound => {}
                    Ok(_) | Err(_) => return true,
                }
                let Some(parent) = current.parent() else {
                    return true;
                };
                if parent == current {
                    return true;
                }
                current = parent;
            }
            Err(_) => return true,
        }
    }
    match std::fs::symlink_metadata(destination) {
        Ok(metadata) => metadata.file_type().is_symlink(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// An Agent tool subagent's `isolation: "worktree"` worktree: created from the
/// parent's HEAD under the repository's `.claude/worktrees`, and removed when
/// the run leaves it unchanged - HEAD still at the created commit and no
/// working-tree changes (measured 2026-12-02, row 8d5d42b1).
pub struct AgentWorktree {
    root: PathBuf,
    path: PathBuf,
    branch: String,
    head: Option<String>,
}

impl AgentWorktree {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Creates the isolated agent worktree named `slug` (`agent-<id>`).
pub fn create_agent_worktree(cwd: &Path, slug: &str) -> Result<AgentWorktree, String> {
    let Some(root) = repo_root(cwd) else {
        return Err("Cannot create agent worktree: not in a git repository and no WorktreeCreate hooks are configured. Configure WorktreeCreate/WorktreeRemove hooks in settings.json to use worktree isolation with other VCS systems.".to_owned());
    };
    // The reference resolves the base branch before creating anything; an
    // unborn HEAD fails here with its own sentence (measured 2026-12-16).
    if git_output(&root, &["rev-parse", "--verify", "HEAD"]).is_none() {
        return Err("Failed to resolve base branch \"HEAD\": git rev-parse failed".to_owned());
    }
    let (path, _guest) = create_local(cwd, slug).map_err(|error| {
        let detail = error.strip_prefix("Failed to create worktree: ").unwrap_or(&error);
        format!("Failed to create worktree: {detail}")
    })?;
    let branch = format!("worktree-{}", transformed(slug));
    let head = git_output(&path, &["rev-parse", "HEAD"]);
    Ok(AgentWorktree { root, path, branch, head })
}

impl Drop for AgentWorktree {
    fn drop(&mut self) {
        // An unchanged run's worktree goes; a dirty one, or one with commits
        // on its branch, is kept for the caller to inspect.
        let head = git_output(&self.path, &["rev-parse", "HEAD"]);
        let dirty = git_output(&self.path, &["status", "--porcelain"])
            .is_none_or(|status| !status.is_empty());
        if head != self.head || dirty {
            return;
        }
        // The created worktree carries the session liveness lock; release it
        // before git will remove the checkout.
        let _ = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["worktree", "unlock"])
            .arg(&self.path)
            .output();
        let removed = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["worktree", "remove", "--force"])
            .arg(&self.path)
            .output()
            .is_ok_and(|output| output.status.success());
        if removed {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&self.root)
                .args(["branch", "-D", &self.branch])
                .output();
        }
    }
}

/// One git invocation's trimmed stdout when it succeeds.
fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(cwd).args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_generated_name_is_hyphenated_words() {
        let name = random_name();
        assert_eq!(name.split('-').count(), 3, "{name}");
        assert!(name.chars().all(|character| character.is_ascii_lowercase() || character == '-'));
    }

    #[test]
    fn the_worktree_name_validation_matches_the_reference() {
        // Valid shapes, including a `/`-separated name.
        for name in ["fix-auth", "feature/x", "a.b_c-d", &"a".repeat(64)] {
            assert!(validate_name(name).is_ok(), "{name}");
        }
        // An absolute or `..` name would escape the repository.
        for name in ["/tmp/evil", "../../etc", "a/../../b", "a/./b"] {
            assert!(validate_name(name).is_err(), "{name}");
        }
        // `..` with trailing dots/dashes, `.git` under any case, empty
        // segments, foreign characters and the length cap.
        for name in ["a/.git", "a/.GIT", "a/.git.", "a//b", "a/b c", "a$b", &"a".repeat(65)] {
            assert!(validate_name(name).is_err(), "{name}");
        }
        // The length is counted in UTF-16 units, as the reference does.
        let astral = "\u{1f600}".repeat(33);
        let error = validate_name(&astral).expect_err("66 UTF-16 units");
        assert!(error.contains("must be 64 characters or fewer (got 66)"), "{error}");
        // A `/` becomes `+` in the branch and path spelling.
        assert_eq!(transformed("feature/x"), "feature+x");
    }

    /// A failed refresh with an existing `origin/<branch>` keeps the remote
    /// ref; with no remote it falls back to local HEAD.
    #[test]
    fn a_failed_refresh_keeps_the_remote_ref() {
        let root = std::env::temp_dir().join(format!("hp-worktree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let origin = root.join("origin.git");
        let work = root.join("work");
        let git = |dir: &Path, args: &[&str]| {
            let status = Command::new("git").arg("-C").arg(dir).args(args).status().expect("git");
            assert!(status.success(), "git {args:?}");
        };
        std::fs::create_dir_all(&origin).expect("origin");
        git(&origin, &["init", "--bare", "-b", "main"]);
        std::fs::create_dir_all(&work).expect("work");
        git(&work, &["init", "-b", "main"]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "t"]);
        std::fs::write(work.join("a.txt"), "a\n").expect("file");
        git(&work, &["add", "."]);
        git(&work, &["commit", "-m", "one"]);
        git(&work, &["remote", "add", "origin", origin.to_str().expect("path")]);
        git(&work, &["push", "-u", "origin", "main"]);
        // Make the recorded FETCH_HEAD stale so the refresh runs, then break
        // the remote so it fails.
        let fetch_head = git_dir(&work).expect("git dir").join("FETCH_HEAD");
        let _ = std::fs::remove_file(&fetch_head);
        git(&work, &["remote", "set-url", "origin", "/nonexistent/origin.git"]);
        assert_eq!(base_ref(&work), "origin/main", "the remote ref is kept");
        // With no remote at all the base is local HEAD.
        let bare = root.join("bare");
        std::fs::create_dir_all(&bare).expect("bare");
        git(&bare, &["init", "-b", "main"]);
        git(&bare, &["config", "user.email", "t@example.com"]);
        git(&bare, &["config", "user.name", "t"]);
        std::fs::write(bare.join("b.txt"), "b\n").expect("file");
        git(&bare, &["add", "."]);
        git(&bare, &["commit", "-m", "one"]);
        assert_eq!(base_ref(&bare), "HEAD", "no remote falls back to HEAD");
        std::fs::remove_dir_all(root).ok();
    }

    /// The reference reuses a path that is already a linked worktree of this
    /// repository (no second `git worktree add`, no base move, still locked)
    /// and refuses the plain-directory, foreign-worktree and
    /// branch-checked-out-elsewhere shapes with its own sentences. Measured
    /// 2026-11-18; the create path must be idempotent on every call.
    #[test]
    fn an_existing_worktree_is_reused_and_the_refused_shapes_match() {
        let root = std::env::temp_dir().join(format!("hp-worktree-shapes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let repo = |name: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).expect("repo");
            git(&dir, &["init", "-q", "-b", "main"]);
            git(&dir, &["config", "user.email", "t@example.com"]);
            git(&dir, &["config", "user.name", "t"]);
            std::fs::write(dir.join("a.txt"), "a\n").expect("file");
            git(&dir, &["add", "."]);
            git(&dir, &["commit", "-qm", "one"]);
            // `git rev-parse --show-toplevel` reports the canonical path; the
            // test's temp dir may spell `/var` for `/private/var`.
            std::fs::canonicalize(&dir).expect("canonical repo")
        };
        let locked = |repo: &Path, path: &Path| {
            let list = git(repo, &["worktree", "list", "--porcelain"]);
            let mut on_path = false;
            for line in list.lines() {
                if let Some(entry) = line.strip_prefix("worktree ") {
                    on_path = entry == path.to_string_lossy().as_ref();
                } else if on_path && line.starts_with("locked claude session ") {
                    return true;
                }
            }
            false
        };

        // (a) The create path twice: the second call must reuse the tree the
        // first made, and the resume is the same call again.
        let first = repo("a");
        let path = create_inner(&first, "shape", false).expect("first create");
        let again = create_inner(&first, "shape", false).expect("second create");
        assert_eq!(path, again, "the same worktree is returned");
        assert!(locked(&first, &path), "the existing worktree is locked");
        let list = git(&first, &["worktree", "list", "--porcelain"]);
        assert_eq!(list.matches("branch refs/heads/worktree-shape").count(), 1, "{list}");

        // (b) An existing worktree on another branch is reused as-is.
        let other_branch = repo("b");
        let path = other_branch.join(".claude/worktrees/shape");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        git(
            &other_branch,
            &["worktree", "add", "-q", "-B", "other", path.to_str().expect("path"), "HEAD"],
        );
        assert_eq!(create_inner(&other_branch, "shape", false).expect("reuse"), path);
        assert_eq!(
            git(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "other",
            "the branch is left alone"
        );
        assert!(locked(&other_branch, &path));

        // (c) A plain directory is refused with the reference's sentence.
        let plain = repo("c");
        let path = plain.join(".claude/worktrees/shape");
        std::fs::create_dir_all(&path).expect("plain");
        std::fs::write(path.join("junk.txt"), "junk\n").expect("junk");
        let error = create_inner(&plain, "shape", false).expect_err("plain directory");
        assert!(
            error.contains(&format!("worktree \"shape\" already exists at {}", path.display())),
            "{error}"
        );
        assert!(error.contains("but cannot be reused ("), "{error}");
        assert!(error.contains("pass a different --worktree name"), "{error}");

        // (d) Another repository's worktree is refused.
        let foreign = repo("d");
        let other = repo("d-other");
        let path = foreign.join(".claude/worktrees/shape");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        git(
            &other,
            &["worktree", "add", "-q", "-B", "foreign", path.to_str().expect("path"), "HEAD"],
        );
        let error = create_inner(&foreign, "shape", false).expect_err("foreign worktree");
        assert!(
            error.contains(&format!(
                "The worktree directory at {} belongs to a different repository",
                path.display()
            )),
            "{error}"
        );

        // (e) The branch checked out elsewhere: the path is absent.
        let elsewhere = repo("e");
        let other_path = elsewhere.join("elsewhere/shape");
        std::fs::create_dir_all(other_path.parent().expect("parent")).expect("parent");
        git(
            &elsewhere,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                "worktree-shape",
                other_path.to_str().expect("path"),
                "HEAD",
            ],
        );
        let error = create_inner(&elsewhere, "shape", false).expect_err("branch elsewhere");
        assert!(
            error.contains(&format!(
                "branch \"worktree-shape\" for worktree \"shape\" is already checked out in a worktree at {}",
                other_path.display()
            )),
            "{error}"
        );

        // (f) cwd = the target worktree itself: the main root is resolved
        // through the common git dir, so the tree is reused and locked.
        let target_cwd = repo("f");
        let path = target_cwd.join(".claude/worktrees/shape");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        git(
            &target_cwd,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                "worktree-shape",
                path.to_str().expect("path"),
                "HEAD",
            ],
        );
        assert_eq!(create_inner(&path, "shape", false).expect("cwd is the target"), path);
        assert!(locked(&target_cwd, &path));

        // (g) cwd = a subdirectory of the target worktree.
        let subdir_repo = repo("g");
        let path = subdir_repo.join(".claude/worktrees/shape");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        git(
            &subdir_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                "worktree-shape",
                path.to_str().expect("path"),
                "HEAD",
            ],
        );
        std::fs::create_dir_all(path.join("sub")).expect("sub");
        assert_eq!(
            create_inner(&path.join("sub"), "shape", false).expect("cwd is a subdirectory"),
            path
        );

        // (h) cwd = a different worktree of the same repository, requesting
        // the target worktree.
        let other_cwd = repo("h");
        let path = other_cwd.join(".claude/worktrees/shape");
        let other_path = other_cwd.join(".claude/worktrees/other");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        git(
            &other_cwd,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                "worktree-shape",
                path.to_str().expect("path"),
                "HEAD",
            ],
        );
        git(
            &other_cwd,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                "worktree-other",
                other_path.to_str().expect("path"),
                "HEAD",
            ],
        );
        assert_eq!(
            create_inner(&other_path, "shape", false).expect("cwd is another worktree"),
            path
        );

        // (i) cwd = the target worktree, a different name: the new worktree is
        // created under the main repository, not nested under the cwd.
        let name_cwd = repo("i");
        let path = name_cwd.join(".claude/worktrees/shape");
        let new_path = name_cwd.join(".claude/worktrees/other");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        git(
            &name_cwd,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                "worktree-shape",
                path.to_str().expect("path"),
                "HEAD",
            ],
        );
        assert_eq!(create_inner(&path, "other", false).expect("cwd target, other name"), new_path);
        assert_eq!(git(&new_path, &["rev-parse", "--abbrev-ref", "HEAD"]), "worktree-other");

        std::fs::remove_dir_all(root).ok();
    }

    /// A lock this session cannot prove stale is left in place: a non-Claude
    /// reason, a live foreign pid without a start stamp, and an unreadable
    /// registry all make the session a guest (`Lht`). Only a dead Claude pid's
    /// lock is cleared and re-taken.
    #[test]
    fn a_lock_the_session_cannot_prove_stale_makes_it_a_guest() {
        let root = std::env::temp_dir().join(format!("hp-worktree-locks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "a\n").expect("file");
        git(&repo, &["add", "."]);
        git(&repo, &["-c", "commit.gpgsign=false", "commit", "-qm", "one"]);
        let repo = std::fs::canonicalize(&repo).expect("canonical repo");
        let worktree = repo.join(".claude/worktrees/guest");
        std::fs::create_dir_all(worktree.parent().expect("parent")).expect("parent");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                "worktree-guest",
                worktree.to_str().expect("path"),
                "HEAD",
            ],
        );

        // A human (non-Claude) lock is left in place: the session is a guest.
        git(
            &repo,
            &["worktree", "lock", "--reason", "human hold", worktree.to_str().expect("path")],
        );
        assert!(create_inner_recorded(&repo, "guest", false).expect("reuse a human lock").1);
        git(&repo, &["worktree", "unlock", worktree.to_str().expect("path")]);

        // A lock with no reason prints a bare `locked` line, which is a
        // non-Claude reason and leaves the session a guest.
        git(&repo, &["worktree", "lock", worktree.to_str().expect("path")]);
        assert!(create_inner_recorded(&repo, "guest", false).expect("reuse a reasonless lock").1);
        git(&repo, &["worktree", "unlock", worktree.to_str().expect("path")]);

        // A live foreign pid with no start stamp is a guest too (`Kct`
        // ignores the start).
        let mut owner = Command::new("sleep").arg("30").spawn().expect("a live owner process");
        let pid = owner.id();
        let reason = format!("claude session guest-test (pid {pid})");
        git(&repo, &["worktree", "lock", "--reason", &reason, worktree.to_str().expect("path")]);
        assert!(
            create_inner_recorded(&repo, "guest", false).expect("reuse a live no-start lock").1
        );
        owner.kill().ok();
        owner.wait().ok();

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn the_failed_lock_classification_matches_the_reference() {
        // `Yi`: pid 0/1 and a pid that cannot address a single process are
        // never a live owner; our own pid is.
        assert!(!process_alive(0));
        assert!(!process_alive(1));
        assert!(!process_alive(u32::MAX));
        assert!(process_alive(std::process::id()));
        assert_eq!(
            classify_failed_lock(Err(std::io::Error::other("unreadable registry"))),
            FailedLock::Guest
        );
        assert_eq!(classify_failed_lock(Ok(None)), FailedLock::Owner);
        assert_eq!(classify_failed_lock(Ok(Some("human hold".to_owned()))), FailedLock::Guest);
        // `Yi` treats EPERM as dead (`process.kill` throws), so one probe
        // serves both `Kct` and `Lwe`; an EPERM on a Claude-shaped lock is
        // stale, not a live owner.
        let foreign = "claude session x (pid 424242)".to_owned();
        assert_eq!(
            classify_failed_lock_with(Ok(Some(foreign.clone())), |_| false),
            FailedLock::Stale
        );
        assert_eq!(classify_failed_lock_with(Ok(Some(foreign)), |_| true), FailedLock::Guest);
        let mut owner = Command::new("sleep").arg("30").spawn().expect("a live owner process");
        let pid = owner.id();
        let start = process_start_of(pid);
        for reason in [
            format!("claude session x (pid {pid})"),
            format!("claude session x (pid {pid} start {start})"),
            format!("claude session x (pid {pid} start not-the-start)"),
        ] {
            assert_eq!(
                classify_failed_lock(Ok(Some(reason.clone()))),
                FailedLock::Guest,
                "{reason}"
            );
        }
        owner.kill().ok();
        owner.wait().ok();
    }

    #[test]
    fn an_agent_worktree_is_removed_only_when_unchanged() {
        let root = std::env::temp_dir().join(format!("hp-agent-worktree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "a\n").expect("file");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "one"]);
        let repo = std::fs::canonicalize(&repo).expect("canonical");
        // An unchanged run's worktree goes, with its branch.
        let worktree = create_agent_worktree(&repo, "agent-clean").expect("create");
        let clean = worktree.path().to_path_buf();
        assert_eq!(clean, repo.join(".claude/worktrees/agent-clean"), "the measured path");
        drop(worktree);
        assert!(!clean.exists(), "an unchanged worktree is removed");
        assert!(
            !git(&repo, &["worktree", "list", "--porcelain"]).contains("agent-clean"),
            "the registration is gone"
        );
        // A dirty run's worktree stays.
        let worktree = create_agent_worktree(&repo, "agent-dirty").expect("create");
        let dirty = worktree.path().to_path_buf();
        std::fs::write(dirty.join("new.txt"), "x").expect("write");
        drop(worktree);
        assert!(dirty.exists(), "a dirty worktree is kept");
        std::fs::remove_dir_all(&root).ok();
    }

    fn test_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn init_test_repo(root: &Path, name: &str) -> PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).expect("repo");
        test_git(&repo, &["init", "-q", "-b", "main"]);
        test_git(&repo, &["config", "user.email", "t@example.com"]);
        test_git(&repo, &["config", "user.name", "t"]);
        test_git(&repo, &["config", "commit.gpgsign", "false"]);
        repo
    }

    fn write_file(root: &Path, relative: &str, content: &str) {
        let full = root.join(relative);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(full, content).expect("write");
    }

    const INCLUDE_LIST: &str = "# include list\n\n.mcp.json\n.env*\n.env.example\nsecret/a.txt\nlogs/*.log\n**/deep.txt\n**/deep/file.txt\nlink.txt\nplain.txt\n";

    #[test]
    fn worktreeinclude_copies_the_listed_ignored_files() {
        let root = std::env::temp_dir().join(format!("hp-worktree-include-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = init_test_repo(&root, "repo");
        write_file(
            &repo,
            ".gitignore",
            ".mcp.json\n.env\nsecret/\nlogs/*.log\n**/deep.txt\ndeep/\nplain-ignored.txt\n",
        );
        write_file(&repo, "a.txt", "a\n");
        test_git(&repo, &["add", ".gitignore", "a.txt"]);
        test_git(&repo, &["commit", "-qm", "seed"]);
        for (relative, content) in [
            (".mcp.json", "{\"mcpServers\":{}}\n"),
            (".env", "API_KEY=secret\n"),
            (".env.example", "API_KEY=\n"),
            ("secret/a.txt", "secret-a\n"),
            ("secret/sub/b.txt", "secret-b\n"),
            ("logs/x.log", "log-x\n"),
            ("logs/y.txt", "log-y\n"),
            ("logs/sub/z.log", "log-z\n"),
            ("a/deep.txt", "deep-a\n"),
            ("deep/file.txt", "deep-file\n"),
            ("real.txt", "real-target\n"),
            ("plain-ignored.txt", "ignored\n"),
            ("plain.txt", "plain\n"),
        ] {
            write_file(&repo, relative, content);
        }
        std::os::unix::fs::symlink("real.txt", repo.join("link.txt")).expect("symlink");
        write_file(&repo, ".worktreeinclude", INCLUDE_LIST);
        let repo = std::fs::canonicalize(&repo).expect("canonical");
        let worktree = create_inner(&repo, "copy", false).expect("create");
        for (relative, content) in [
            (".env", "API_KEY=secret\n"),
            (".mcp.json", "{\"mcpServers\":{}}\n"),
            ("a/deep.txt", "deep-a\n"),
            ("deep/file.txt", "deep-file\n"),
            ("logs/x.log", "log-x\n"),
            ("secret/a.txt", "secret-a\n"),
        ] {
            assert_eq!(
                std::fs::read_to_string(worktree.join(relative)).expect("copied file"),
                content,
                "{relative}"
            );
        }
        for relative in [
            ".env.example",
            "secret/sub/b.txt",
            "logs/sub/z.log",
            "logs/y.txt",
            "plain.txt",
            "plain-ignored.txt",
            "link.txt",
        ] {
            assert!(!worktree.join(relative).exists(), "{relative} must not be copied");
        }
        assert_eq!(std::fs::read_to_string(worktree.join("a.txt")).expect("tracked file"), "a\n");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn worktreeinclude_missing_file_copies_nothing() {
        let root = std::env::temp_dir()
            .join(format!("hp-worktree-include-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = init_test_repo(&root, "repo");
        write_file(&repo, ".gitignore", ".env\n");
        write_file(&repo, "a.txt", "a\n");
        test_git(&repo, &["add", ".gitignore", "a.txt"]);
        test_git(&repo, &["commit", "-qm", "seed"]);
        write_file(&repo, ".env", "API_KEY=secret\n");
        let repo = std::fs::canonicalize(&repo).expect("canonical");
        let worktree = create_inner(&repo, "none", false).expect("create");
        assert!(!worktree.join(".env").exists(), ".env must not be copied");
        assert_eq!(std::fs::read_to_string(worktree.join("a.txt")).expect("tracked file"), "a\n");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn worktreeinclude_runs_only_on_a_fresh_worktree() {
        let root =
            std::env::temp_dir().join(format!("hp-worktree-include-reuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = init_test_repo(&root, "repo");
        write_file(&repo, ".gitignore", ".mcp.json\n");
        write_file(&repo, "a.txt", "a\n");
        test_git(&repo, &["add", ".gitignore", "a.txt"]);
        test_git(&repo, &["commit", "-qm", "seed"]);
        write_file(&repo, ".mcp.json", "{\"mcpServers\":{}}\n");
        write_file(&repo, ".worktreeinclude", ".mcp.json\n");
        let repo = std::fs::canonicalize(&repo).expect("canonical");
        let first = create_inner(&repo, "reused", false).expect("fresh create");
        assert_eq!(
            std::fs::read_to_string(first.join(".mcp.json")).expect("fresh copy"),
            "{\"mcpServers\":{}}\n"
        );
        std::fs::remove_file(first.join(".mcp.json")).expect("remove copy");
        let again = create_inner(&repo, "reused", false).expect("reused create");
        assert_eq!(again, first, "the same worktree is reused");
        assert!(
            !again.join(".mcp.json").exists(),
            "a reused worktree does not copy .worktreeinclude entries"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn worktreeinclude_skips_a_symlink_source() {
        let root = std::env::temp_dir()
            .join(format!("hp-worktree-include-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = init_test_repo(&root, "repo");
        write_file(&repo, ".gitignore", "link.txt\n");
        write_file(&repo, "a.txt", "a\n");
        test_git(&repo, &["add", ".gitignore", "a.txt"]);
        test_git(&repo, &["commit", "-qm", "seed"]);
        write_file(&repo, "real.txt", "real\n");
        std::os::unix::fs::symlink("real.txt", repo.join("link.txt")).expect("symlink");
        write_file(&repo, ".worktreeinclude", "link.txt\n");
        let repo = std::fs::canonicalize(&repo).expect("canonical");
        let worktree = create_inner(&repo, "links", false).expect("create");
        assert!(!worktree.join("link.txt").exists(), "a symlink source is skipped");
        assert_eq!(std::fs::read_to_string(worktree.join("a.txt")).expect("tracked file"), "a\n");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn worktreeinclude_skips_a_destination_behind_a_symlink() {
        let root =
            std::env::temp_dir().join(format!("hp-worktree-include-escape-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = init_test_repo(&root, "repo");
        write_file(&repo, ".gitignore", "escape/\n");
        write_file(&repo, "a.txt", "a\n");
        test_git(&repo, &["add", ".gitignore", "a.txt"]);
        test_git(&repo, &["commit", "-qm", "seed"]);
        write_file(&repo, "escape/file.txt", "source\n");
        write_file(&repo, ".worktreeinclude", "escape/file.txt\n");
        let repo = std::fs::canonicalize(&repo).expect("canonical");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        write_file(&outside, "file.txt", "outside\n");
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::os::unix::fs::symlink(&outside, worktree.join("escape")).expect("dir symlink");
        let copied = copy_worktree_include(&repo, &worktree);
        assert!(copied.is_empty(), "escaped entry must be skipped: {copied:?}");
        assert_eq!(
            std::fs::read_to_string(outside.join("file.txt")).expect("outside file"),
            "outside\n",
            "the guard must not overwrite through the symlink"
        );

        let worktree_real = std::fs::canonicalize(&worktree).expect("canonical worktree");
        assert!(destination_escapes(&worktree.join("escape/file.txt"), &worktree_real));
        std::fs::create_dir_all(worktree.join("sub")).expect("sub");
        assert!(!destination_escapes(&worktree.join("sub/file.txt"), &worktree_real));
        assert!(!destination_escapes(&worktree.join("new/nested/file.txt"), &worktree_real));
        std::os::unix::fs::symlink(outside.join("file.txt"), worktree.join("leaf.txt"))
            .expect("leaf symlink");
        assert!(destination_escapes(&worktree.join("leaf.txt"), &worktree_real));
        std::os::unix::fs::symlink("missing-target", worktree.join("dangling"))
            .expect("dangling symlink");
        assert!(destination_escapes(&worktree.join("dangling/file.txt"), &worktree_real));
        std::fs::remove_dir_all(root).ok();
    }

    /// The reference's pattern edges: case-insensitive matching, a leading
    /// slash, a wildcard prefix over a collapsed directory, a `**/` pattern
    /// and a `!` re-include; an empty or comment-only list copies nothing.
    #[test]
    fn worktreeinclude_edge_patterns_and_empty_lists() {
        let root =
            std::env::temp_dir().join(format!("hp-worktree-include-edge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = init_test_repo(&root, "repo");
        write_file(&repo, ".gitignore", ".env*\nsecret/\nlogs/*\ndeep/\n");
        write_file(&repo, "a.txt", "a\n");
        test_git(&repo, &["add", ".gitignore", "a.txt"]);
        test_git(&repo, &["commit", "-qm", "seed"]);
        for (relative, content) in [
            (".env", "e\n"),
            (".env.keep", "k\n"),
            ("secret/a.txt", "sa\n"),
            ("secret/b.txt", "sb\n"),
            ("logs/x.log", "x\n"),
            ("logs/y.log", "y\n"),
            ("deep/file.txt", "df\n"),
            ("deep/other.txt", "do\n"),
        ] {
            write_file(&repo, relative, content);
        }
        write_file(
            &repo,
            ".worktreeinclude",
            ".ENV\n.env*\n!.env.keep\n/secret/a.txt\nsecret/b.txt\nlogs/*\n**/deep/file.txt\n",
        );
        let repo = std::fs::canonicalize(&repo).expect("canonical");
        let worktree = create_inner(&repo, "edge", false).expect("create");
        for relative in
            [".env", "secret/a.txt", "secret/b.txt", "logs/x.log", "logs/y.log", "deep/file.txt"]
        {
            assert!(worktree.join(relative).exists(), "{relative} must be copied");
        }
        for relative in [".env.keep", "deep/other.txt", ".worktreeinclude"] {
            assert!(!worktree.join(relative).exists(), "{relative} must not be copied");
        }
        let empty_dest = root.join("empty-dest");
        std::fs::create_dir_all(&empty_dest).expect("empty dest");
        for content in ["", "# only comments\n\n"] {
            write_file(&repo, ".worktreeinclude", content);
            assert!(
                copy_worktree_include(&repo, &empty_dest).is_empty(),
                "a list of {content:?} copies nothing"
            );
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn an_agent_worktree_refuses_a_non_repo_and_an_unborn_head_with_the_reference_sentences() {
        let root = std::env::temp_dir().join(format!(
            "hp-agent-worktree-errors-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        assert_eq!(
            create_agent_worktree(&outside, "agent-x").err().as_deref(),
            Some(
                "Cannot create agent worktree: not in a git repository and no WorktreeCreate hooks are configured. Configure WorktreeCreate/WorktreeRemove hooks in settings.json to use worktree isolation with other VCS systems."
            )
        );
        assert!(!outside.join(".claude").exists(), "nothing is created");
        // A repository with no commits cannot resolve HEAD, and the refusal
        // lands before any worktree directory is made.
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["init", "-q", "-b", "main"])
            .status()
            .expect("git init");
        assert!(status.success(), "git init");
        assert_eq!(
            create_agent_worktree(&repo, "agent-y").err().as_deref(),
            Some("Failed to resolve base branch \"HEAD\": git rev-parse failed")
        );
        assert!(!repo.join(".claude").exists(), "nothing is created");
        std::fs::remove_dir_all(&root).ok();
    }
}
