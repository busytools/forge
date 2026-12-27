//! Session transcripts on disk: the `.jsonl` files under the config
//! dir's `projects/` tree, each directory named for the path the
//! session ran in.

use crate::catalog::scan::{SessionTagCache, project_key_for_directory, tag_and_project_of};
use forge_primitives::thread_tag;
use forge_sdk::projects_dir_for;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Why a transcript lookup could not answer.
#[derive(Debug, thiserror::Error)]
pub enum TranscriptError {
    /// The directory, or a transcript in it, is there but could not be
    /// read, so whether the label or session has a prior transcript is
    /// unknown. An absent directory or transcript is `Ok(None)` or
    /// `Ok(false)` instead: the tag scan's `Ok(None)` is a fresh fallback,
    /// while a stored row's `Ok(false)` is the `NothingToResume` refusal.
    /// This error is a failure the caller must not fold into either - it
    /// would tell the caller there is nothing to resume, which the lookup
    /// never answered.
    #[error("could not read {path}: {source}")]
    Unreadable { path: PathBuf, source: std::io::Error },
}

/// The newest transcript in `run_dir`'s directory that carries `label`'s
/// thread tag AND was tagged by `project`: its session id and whether its
/// row predates the project field (`true` means the adopting project must
/// stamp it). `None` when the directory holds no match.
///
/// The tag is what says whose session a transcript is, not the
/// directory: everything that ran with that cwd writes there, the
/// thread's own subagents included, so the newest file in the directory
/// is often not the thread's. The project (the tag row's `project`
/// field) is the second half: the composed worktree directory is shared
/// across a repository's projects, so a label alone would let another
/// project resume this session. A tag row written before the field
/// existed carries no project and stays eligible, flagged so the caller
/// can bound the window to one adoption.
pub fn newest_thread_session(
    config_dir: &Path,
    run_dir: &Path,
    label: &str,
    project: &str,
    tag_cache: Option<&SessionTagCache>,
) -> Result<Option<(String, bool)>, TranscriptError> {
    let key = project_key_for_directory(Some(&run_dir.to_string_lossy()));
    let dir = projects_dir_for(config_dir).join(key);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(TranscriptError::Unreadable { path: dir, source }),
    };
    let wanted = thread_tag(label);
    // A pre-cut transcript carries the old `forge:worker:` prefix. The
    // lookup still matches it so a rollout respawn with `resume_session:
    // true` finds the session it was running before the cut.
    let wanted_legacy = format!("forge:worker:{label}");
    let mut newest: Option<(SystemTime, String, bool)> = None;
    for entry in entries {
        let entry =
            entry.map_err(|source| TranscriptError::Unreadable { path: dir.clone(), source })?;
        let path = entry.path();
        if path.extension().and_then(std::ffi::OsStr::to_str) != Some("jsonl") {
            continue;
        }
        let Some(session_id) = path.file_stem().and_then(std::ffi::OsStr::to_str) else {
            continue;
        };
        if session_id.is_empty() {
            continue;
        }
        let metadata = entry
            .metadata()
            .map_err(|source| TranscriptError::Unreadable { path: path.clone(), source })?;
        let modified = metadata
            .modified()
            .map_err(|source| TranscriptError::Unreadable { path: path.clone(), source })?;
        // A file no newer than the best so far cannot win, and the tag
        // scan it would cost is the expensive part. The id breaks a tie,
        // so the winner does not depend on the order the directory
        // happens to list.
        let candidate = (modified, session_id);
        if newest.as_ref().is_some_and(|(best, id, _)| candidate <= (*best, id.as_str())) {
            continue;
        }
        let (tag, owner) = read_tag(&path, metadata.len(), tag_cache)?;
        let tag = tag.as_deref();
        if tag != Some(wanted.as_str()) && tag != Some(wanted_legacy.as_str()) {
            continue;
        }
        if owner.as_deref().is_some_and(|owner| owner != project) {
            continue;
        }
        newest = Some((modified, session_id.to_owned(), owner.is_none()));
    }
    Ok(newest.map(|(_, session_id, restamp)| (session_id, restamp)))
}

/// The transcript file `session_id` names in `run_dir`'s directory: the
/// JSONL that `--resume <session_id>` opens.
///
/// `session_id` must be a single path component: an id carrying '/' or
/// '\\', or a NUL byte, or an absolute id, could leave the directory
/// `<projects dir>/<project key>` or fail metadata on an invalid path, so
/// those return `None`. An empty, "." or ".." id would form a filename that
/// stays inside the directory (`.jsonl`, `..jsonl`, `...jsonl`), but none is
/// a session id, so those return `None` too.
pub fn session_transcript_path(
    config_dir: &Path,
    run_dir: &Path,
    session_id: &str,
) -> Option<PathBuf> {
    if session_id.is_empty()
        || session_id == "."
        || session_id == ".."
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.contains('\0')
    {
        return None;
    }
    let key = project_key_for_directory(Some(&run_dir.to_string_lossy()));
    Some(projects_dir_for(config_dir).join(key).join(format!("{session_id}.jsonl")))
}

/// Whether a transcript exists for `session_id` in `run_dir`'s directory:
/// the JSONL that `--resume <session_id>` opens.
///
/// `session_id` must be a single path component (see
/// [`session_transcript_path`]); a session id that is not one answers
/// `Ok(false)`. Also `Ok(false)` when the transcript or its directory is
/// absent, or the path there is not a file - a session that never connected
/// wrote none, and a session that connected but never ran a turn wrote no
/// transcript either: in both cases there is nothing to resume. `Err` is a
/// metadata call that failed (for example an unreadable parent directory),
/// which is not "no transcript".
pub fn session_transcript_exists(
    config_dir: &Path,
    run_dir: &Path,
    session_id: &str,
) -> Result<bool, TranscriptError> {
    let Some(path) = session_transcript_path(config_dir, run_dir, session_id) else {
        return Ok(false);
    };
    match std::fs::metadata(&path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(TranscriptError::Unreadable { path, source }),
    }
}

/// The last tag the transcript at `path` carries, and the project its row
/// names when it carries one.
fn read_tag(
    path: &Path,
    size: u64,
    tag_cache: Option<&SessionTagCache>,
) -> Result<(Option<String>, Option<String>), TranscriptError> {
    let unreadable = |source| TranscriptError::Unreadable { path: path.to_path_buf(), source };
    let mut file = std::fs::File::open(path).map_err(unreadable)?;
    tag_and_project_of(path, &mut file, size, tag_cache).map_err(unreadable)
}

#[cfg(test)]
mod tests {

    use super::*;
    use std::ffi::OsStr;
    use std::io::Write as _;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn the_newest_session_tagged_for_the_label_wins() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        for session_id in ["aaaa", "bbbb", "cccc"] {
            write_session(&dir, session_id, "steward", 1_700_000_000);
        }
        // The newest mtime goes to whichever id the directory lists in
        // the middle, where neither the first nor the last entry is: an
        // implementation that answered by listing order instead of by
        // time would name a different session here.
        let listed = session_ids(&dir);
        let newest = listed[1].clone();
        write_session(&dir, &newest, "steward", 1_800_000_000);
        let found = newest_thread_session(root.path(), run_dir, "steward", "Default/forge", None)
            .expect("lookup");
        assert_eq!(
            found,
            Some((newest, true)),
            "the label's most recent session is the one to resume, and its pre-field row needs \
             stamping",
        );
    }

    /// Everything that ran in this directory writes here, so the newest
    /// file is often not the thread's: a subagent of its own, or a
    /// session a person started by hand. The tag is what says whose
    /// history this is.
    #[test]
    fn a_newer_transcript_that_is_not_the_labels_is_not_resumed() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        write_session(&dir, "mine", "steward", 1_700_000_000);
        write_session(&dir, "other-thread", "reviewer", 1_800_000_000);
        write_untagged_session(&dir, "untagged", 1_900_000_000);
        let found = newest_thread_session(root.path(), run_dir, "steward", "Default/forge", None)
            .expect("lookup");
        assert_eq!(found, Some(("mine".to_owned(), true)));
    }

    /// The composed worktree directory is shared across a repository's
    /// projects, so the label alone is not enough: another project's
    /// tagged session must not be resumed. A tag row written before the
    /// project field existed carries none and stays eligible.
    #[test]
    fn another_projects_session_in_the_shared_directory_is_not_resumed() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        write_project_session(&dir, "theirs", "steward", "Default/proj-a", 1_800_000_000);
        write_project_session(&dir, "mine", "steward", "Default/proj-b", 1_700_000_000);
        write_session(&dir, "old", "steward", 1_600_000_000);

        let found = newest_thread_session(root.path(), run_dir, "steward", "Default/proj-b", None)
            .expect("lookup");
        assert_eq!(
            found,
            Some(("mine".to_owned(), false)),
            "proj-a's newer session is skipped in the directory both projects compose",
        );

        std::fs::remove_file(dir.join("mine.jsonl")).expect("remove mine");
        let found = newest_thread_session(root.path(), run_dir, "steward", "Default/proj-b", None)
            .expect("lookup");
        assert_eq!(
            found,
            Some(("old".to_owned(), true)),
            "a tag row with no project field stays eligible and is flagged for stamping",
        );
    }

    /// Two sessions can carry the same timestamp: a restored or synced
    /// tree keeps coarse mtimes, and a transcript being written now can
    /// share a second with the one before it. The id decides between
    /// them, so the answer does not depend on the order the directory
    /// happens to list.
    #[test]
    fn a_tie_on_mtime_is_broken_by_the_session_id() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        for session_id in ["aaaa", "mmmm", "zzzz"] {
            write_session(&dir, session_id, "steward", 1_700_000_000);
        }
        let found = newest_thread_session(root.path(), run_dir, "steward", "Default/forge", None)
            .expect("lookup");
        assert_eq!(found, Some(("zzzz".to_owned(), true)), "the greater id wins an mtime tie");
    }

    #[test]
    fn a_transcript_that_is_not_a_session_is_not_resumed() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        write_session(&dir, "mine", "steward", 1_700_000_000);
        // claude leaves these beside the sessions, they are newer than
        // the session they belong to, and they carry its tag.
        let tagged = "{\"type\":\"tag\",\"tag\":\"forge:thread:steward\"}\n";
        for sibling in ["other.jsonl.partial", "other.jsonl.bak"] {
            write_file(&dir.join(sibling), tagged, 1_900_000_000);
        }
        let found = newest_thread_session(root.path(), run_dir, "steward", "Default/forge", None)
            .expect("lookup");
        assert_eq!(found, Some(("mine".to_owned(), true)));
    }

    /// A transcript written before the cut carries `forge:worker:`. The
    /// rollout respawns a mid-cut thread with `resume_session: true`, and
    /// that respawn must find the transcript the old build wrote.
    #[test]
    fn a_pre_cut_worker_tag_is_still_resumed() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        let tag = "{\"type\":\"tag\",\"tag\":\"forge:worker:steward\"}\n";
        write_file(&dir.join("legacy.jsonl"), tag, 1_700_000_000);
        let found = newest_thread_session(root.path(), run_dir, "steward", "Default/forge", None)
            .expect("lookup");
        assert_eq!(
            found,
            Some(("legacy".to_owned(), true)),
            "the pre-cut tag is the same label's session during the transition",
        );
    }

    #[test]
    fn a_directory_that_is_not_there_is_absence_not_failure() {
        let root = tempfile::tempdir().expect("config dir");
        let found = newest_thread_session(
            root.path(),
            Path::new("/p/.claude/worktrees/never"),
            "steward",
            "Default/forge",
            None,
        );
        assert_eq!(found.expect("a missing directory is not a failure"), None);
    }

    /// A transcript present for the row's session id is the file
    /// `--resume <session_id>` opens.
    #[test]
    fn a_present_transcript_is_found() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        write_session(&dir, "mine", "steward", 1_700_000_000);
        let found = session_transcript_exists(root.path(), run_dir, "mine").expect("lookup");
        assert!(found, "the row's session wrote its transcript in this directory");
    }

    #[test]
    fn a_missing_session_id_is_no_transcript() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        write_session(&dir, "mine", "steward", 1_700_000_000);
        let found = session_transcript_exists(root.path(), run_dir, "other").expect("lookup");
        assert!(!found, "another session's transcript is not this session's");
    }

    /// A directory standing where the transcript file would be is not a
    /// transcript to resume onto.
    #[test]
    fn a_directory_at_the_transcript_path_is_no_transcript() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        std::fs::create_dir_all(dir.join("mine.jsonl")).expect("directory named like a transcript");
        let found = session_transcript_exists(root.path(), run_dir, "mine").expect("lookup");
        assert!(!found, "a non-file at the transcript path is nothing to resume");
    }

    /// An unreadable transcript directory is a lookup failure, not
    /// "no transcript": folding it into absence would start a fresh
    /// session on an answer the lookup never gave.
    #[test]
    fn an_unreadable_transcript_directory_is_an_error() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let dir = transcript_dir(root.path(), run_dir);
        write_session(&dir, "mine", "steward", 1_700_000_000);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let result = session_transcript_exists(root.path(), run_dir, "mine");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod back");
        assert!(
            matches!(result, Err(TranscriptError::Unreadable { .. })),
            "an unreadable directory is a failure, not an absence: {result:?}",
        );
    }

    /// A session id is interpolated into the transcript path as
    /// `<id>.jsonl`, so only a single path component may become one: an id
    /// that carries a separator or is absolute would leave
    /// `projects/<key>`, and an empty or dot-only id is not a session id.
    #[test]
    fn a_path_like_session_id_is_rejected() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        for session_id in ["", ".", "..", "../x", "/abs/x", "a/b", "a\\b"] {
            assert_eq!(
                session_transcript_path(root.path(), run_dir, session_id),
                None,
                "the id {session_id:?} is not a single path component",
            );
            assert!(
                !session_transcript_exists(root.path(), run_dir, session_id)
                    .expect("a rejected id is absence, not a lookup failure"),
                "the id {session_id:?} names no transcript",
            );
        }
    }

    /// A NUL byte is not a valid path component either: metadata on a
    /// path carrying one fails with InvalidInput, which would read as an
    /// unreadable transcript rather than the absence the doc promises.
    #[test]
    fn a_nul_byte_in_a_session_id_is_rejected() {
        let root = tempfile::tempdir().expect("config dir");
        let run_dir = Path::new("/p/.claude/worktrees/w");
        let session_id = "abc\0def";
        assert_eq!(
            session_transcript_path(root.path(), run_dir, session_id),
            None,
            "a NUL byte is not a single path component",
        );
        assert!(
            !session_transcript_exists(root.path(), run_dir, session_id)
                .expect("a rejected id is absence, not a lookup failure"),
            "the id names no transcript",
        );
    }

    /// The label's transcript directory, created.
    fn transcript_dir(config_dir: &Path, run_dir: &Path) -> PathBuf {
        let key = crate::catalog::scan::project_key_for_directory(Some(&run_dir.to_string_lossy()));
        let dir = forge_sdk::projects_dir_for(config_dir).join(key);
        std::fs::create_dir_all(&dir).expect("transcript dir");
        dir
    }

    /// The `.jsonl` session ids in `dir`, in the order the directory
    /// lists them.
    fn session_ids(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read transcript dir")
            .map(|entry| entry.expect("dir entry").path())
            .filter(|path| path.extension().and_then(OsStr::to_str) == Some("jsonl"))
            .filter_map(|path| path.file_stem().and_then(OsStr::to_str).map(str::to_owned))
            .collect()
    }

    /// `<session_id>.jsonl` in `dir`, tagged for `label`, last written at
    /// `modified` (unix seconds).
    fn write_session(dir: &Path, session_id: &str, label: &str, modified: u64) {
        let tag = format!("{{\"type\":\"tag\",\"tag\":\"forge:thread:{label}\"}}\n");
        write_file(&dir.join(format!("{session_id}.jsonl")), &tag, modified);
    }

    /// A session tagged for `label` AND the project that tagged it.
    fn write_project_session(
        dir: &Path,
        session_id: &str,
        label: &str,
        project: &str,
        modified: u64,
    ) {
        let tag = format!(
            "{{\"type\":\"tag\",\"tag\":\"forge:thread:{label}\",\"project\":\"{project}\"}}\n"
        );
        write_file(&dir.join(format!("{session_id}.jsonl")), &tag, modified);
    }

    /// A session that ran in this directory and carries no thread tag.
    fn write_untagged_session(dir: &Path, session_id: &str, modified: u64) {
        write_file(&dir.join(format!("{session_id}.jsonl")), "", modified);
    }

    fn write_file(path: &Path, body: &str, modified: u64) {
        let mut file = std::fs::File::create(path).expect("create transcript");
        file.write_all(format!("{{\"type\":\"user\"}}\n{body}").as_bytes())
            .expect("write transcript");
        file.set_modified(UNIX_EPOCH + Duration::from_secs(modified)).expect("set mtime");
    }
}
