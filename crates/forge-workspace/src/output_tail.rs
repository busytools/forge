//! A command's own output: the tail of the file the CLI streams it to.
//!
//! The CLI's local-bash tasks write the command's stdout to a file on disk
//! rather than sending it over the wire (confirmed in
//! `~/Projects/forge/.claude/skills/claude-cli-upgrade/reference-captures/monitor.jsonl`),
//! so the tail is a file read. The readers are the transport - which
//! resolves the path from its held conversation and answers a view's
//! `ReadCallOutput` with the result - and the views that hold a path already
//! (a view tails a Monitor's file on its own tick).
//!
//! Two ways a path is found, and the ending frame's own word wins when both
//! exist: `task_notification.output_file` names the file when the task ends,
//! and until then the path is composed from the launch frame's
//! `(session_id, task_id)` and the seat's own cwd (the template also needs the
//! cwd's slug): `<base>/claude-<uid>/<cwd-slug>/<session-id>/tasks/<task-id>.output`
//! (`compose_task_output_path`, under `task_output_base` - both crate-internal,
//! so named rather than linked). The slug is the cwd's slug in the sessions
//! catalog (`catalog::scan::project_key_for_directory`), so the lookup is one
//! `is_file()` stat rather than a scan of every project under the base.
//! Neither reads the launch sentence: forge resolves the file structurally,
//! never from prose.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use forge_userdata::catalog::scan::project_key_for_directory;

/// Largest slice of the file read at a time. Output files grow without bound
/// (cargo build, npm install) and this runs inline on a view's own tick, so
/// the read seeks to within this window of the end rather than reading the
/// whole file each time. 64 KiB comfortably holds the last few lines at any
/// realistic line length.
pub const TAIL_WINDOW_BYTES: u64 = 64 * 1024;

#[cfg(any(test, feature = "testing"))]
static TEST_BASE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Replace the base `task_output_base` answers with, for a test that plants
/// a task tree of its own; `None` restores the child's own rule.
#[cfg(any(test, feature = "testing"))]
pub fn set_task_output_base(base: Option<PathBuf>) {
    *TEST_BASE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = base;
}

/// The production base, resolved once for the process: the child's
/// environment does not change, so the base realpath is resolved once.
static BASE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The base directory the CLI keeps its per-session task files under:
/// `realpath($CLAUDE_CODE_TMPDIR ?? /tmp)`, read from the same environment
/// the spawned child runs with (forge sets none of its own). Rule 14: never
/// forge's own cwd.
///
/// The child's environment does not change, so the production base realpath is
/// resolved once per process rather than re-canonicalised on every poll.
pub(crate) fn task_output_base() -> PathBuf {
    #[cfg(any(test, feature = "testing"))]
    if let Some(base) = TEST_BASE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    {
        return base;
    }
    BASE.get_or_init(|| base_of(std::env::var_os("CLAUDE_CODE_TMPDIR"))).clone()
}

/// [`task_output_base`]'s own rule, split out so it can be tested without
/// writing the process's environment - edition 2024 makes that unsafe and
/// this workspace forbids unsafe code.
fn base_of(tmpdir: Option<OsString>) -> PathBuf {
    let raw = tmpdir.map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    // realpath, the way the CLI resolves it: on macOS `/tmp` is a symlink to
    // `/private/tmp`, and the path the frames name is the resolved one.
    std::fs::canonicalize(&raw).unwrap_or(raw)
}

/// The sessions-catalog slug for `cwd`, cached per cwd string for the process:
/// a poll runs every second per open call and the seat's cwd does not move
/// under it, so resolving the directory's realpath each tick is work whose
/// answer never changes. A cwd that does not exist yet is not cached - it may
/// appear later and canonicalise differently.
fn cwd_slug(cwd: &Path) -> String {
    let key = cwd.to_string_lossy().into_owned();
    let cache = CWD_SLUGS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Some(slug) = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key) {
        return slug.clone();
    }
    let slug = project_key_for_directory(Some(&key));
    if cwd.is_dir() {
        cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key, slug.clone());
    }
    slug
}

/// The process-wide cwd-slug cache [`cwd_slug`] reads.
static CWD_SLUGS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, String>>> =
    std::sync::OnceLock::new();

/// The path a running task's own output file sits at, composed from the
/// fields the wire carries rather than parsed out of prose:
/// `<base>/claude-<uid>/<cwd-slug>/<session-id>/tasks/<task-id>.output`.
///
/// **The slug is the seat's own cwd's slug in the sessions catalog**
/// (`project_key_for_directory`), so the lookup is one `is_file()` stat
/// rather than a scan of every project under the base. The slug is cached per
/// cwd string ([`cwd_slug`]): a poll runs every second per open call and the
/// seat's cwd does not move under it. `None` when the file is absent; a target
/// whose seat has no known cwd has no composed path at all (see
/// [`CallOutputTarget::resolve_at`]).
pub(crate) fn compose_task_output_path(
    base: &Path,
    cwd: &Path,
    session_id: &str,
    task_id: &str,
) -> Option<PathBuf> {
    let slug = cwd_slug(cwd);
    let candidate = base
        .join(format!("claude-{}", rustix::process::getuid().as_raw()))
        .join(slug)
        .join(session_id)
        .join("tasks")
        .join(format!("{task_id}.output"));
    candidate.is_file().then_some(candidate)
}

/// One check per process that `<base>/claude-<uid>` is where this build
/// expects it, so a wholesale CLI layout change announces itself once rather
/// than starving every tail in silence.
///
/// Forge's own health, not a session's - there is no slot to name (rule 20) -
/// and it fires only when a running call's output is actually looked up.
///
/// **The bound is the directory's existence, and that is the whole check.** A
/// base that MOVES leaves its old directory behind, so the probe stays quiet
/// while every composed lookup under the new one misses; what it catches is a
/// CLI that stops making the tree where this build looks at all. D7's shape:
/// one announcement per process, not a guarantee that a silent probe means
/// the reads are landing.
pub(crate) fn probe_task_output_layout(base: &Path) {
    LAYOUT_PROBED.call_once(|| {
        let mine = base.join(format!("claude-{}", rustix::process::getuid().as_raw()));
        if !mine.is_dir() {
            tracing::warn!(
                event_name = "task_output_layout_missing",
                outcome = "no_layout",
                base = %base.display(),
                "the CLI's background-task directory is not where this build expects it; a \
                 running call's output tail will answer no-path until the layout matches",
            );
        }
    });
}

/// The one check [`probe_task_output_layout`] guards.
static LAYOUT_PROBED: std::sync::Once = std::sync::Once::new();

/// Read the last `max_lines` lines of `path` into a `Vec` ordered
/// oldest-first. Returns `None` on any read error (file missing,
/// permission denied, a read that failed) so the caller can distinguish
/// "could not read, keep the tail already held" from "the file is
/// genuinely empty". The empty-file case returns `Some(vec![])`.
///
/// The lines come back as the command wrote them, escape sequences and all.
/// What a renderer has to drop to draw them is the renderer's business:
/// different renderers drop different bytes, so neither rule belongs on a
/// read that only hands the text over.
///
/// Only the final [`TAIL_WINDOW_BYTES`] are read: for a larger file the
/// read seeks to `len - TAIL_WINDOW_BYTES` and drops the first (probably
/// partial) line after the seek. Files under the window are read whole.
/// A file the watched command is still writing is read as it stands: an
/// unterminated final line comes back as `Ok` and is kept. The one line
/// that is dropped for good is one that is not valid UTF-8, which is
/// skipped on every read rather than once.
pub fn read_output_file_tail(path: &Path, max_lines: usize) -> Option<Vec<String>> {
    if max_lines == 0 {
        return Some(Vec::new());
    }
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            // A file that will not open is the session's own condition, and
            // a view is answered for it by name (`FileGone`): it is not
            // forge's health, so it stays out of WARN's signal - the level a
            // reader acts on (rule 20).
            tracing::debug!(
                event_name = "output_tail_open_failed",
                message = "could not open an output file; tail unavailable",
                outcome = "failure",
                path = %path.display(),
                error_kind = ?err.kind(),
                error_message = %err,
            );
            return None;
        }
    };
    // Seek to within TAIL_WINDOW_BYTES of the end so per-tick cost is
    // bounded by the window, not the (growing) full file size. After a
    // mid-file seek the first line is probably partial, so drop it.
    let file_len = file.metadata().map_or(0, |m| m.len());
    let drop_partial_first = file_len > TAIL_WINDOW_BYTES
        && file.seek(SeekFrom::Start(file_len - TAIL_WINDOW_BYTES)).is_ok();
    let mut ring: VecDeque<String> = VecDeque::with_capacity(max_lines);
    for (idx, line) in BufReader::new(file).lines().enumerate() {
        match line {
            Ok(text) => {
                if idx == 0 && drop_partial_first {
                    continue;
                }
                if ring.len() == max_lines {
                    ring.pop_front();
                }
                ring.push_back(text);
            }
            Err(err) => {
                // A line that is not valid UTF-8, or a read that failed.
                // An unterminated final line does not reach here: `lines`
                // hands that back as `Ok` and it is kept. The line is
                // skipped and the others stand, which is forge's own
                // reading of the session's own output rather than a problem
                // with forge, so it is not a warning. The decodable case is
                // not transient either: those bytes are skipped on every
                // read, while a failed read may well come right at the
                // next one.
                tracing::debug!(
                    event_name = "output_tail_line_unreadable",
                    message = "an output file holds a line that could not be read; skipping it",
                    outcome = "skipped",
                    path = %path.display(),
                    error_kind = ?err.kind(),
                );
            }
        }
    }
    Some(ring.into_iter().collect())
}

/// How many lines of a call's output a `ReadCallOutput` answers with.
pub const CALL_OUTPUT_MAX_LINES: usize = 12;

/// Where a call's output file lives, from the frames a conversation carries.
///
/// **Two ways to find it, and the ending frame's own word wins when both
/// exist**: `task_notification.output_file` names the file when the task ends
/// ([`CallOutputTarget::Named`]), and until then the layout composes it from
/// the launch frame's `(session_id, task_id)` and the seat's own cwd
/// ([`CallOutputTarget::Task`]). An empty `output_file` is a path the frame
/// does not carry, not a path that is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallOutputTarget {
    /// The path the ending frame names.
    Named(PathBuf),
    /// A still-running task, composed under the seat's own cwd.
    Task { session_id: String, task_id: String },
}

impl CallOutputTarget {
    /// [`resolve_call_output_path`] with the base named, so the composition
    /// can be exercised against a scratch tree without writing the process
    /// env. A `Named` path is returned unchanged; a `Task` needs the seat's
    /// `cwd` and answers `None` without one rather than guessing.
    pub(crate) fn resolve_at(&self, base: &Path, cwd: Option<&Path>) -> Option<PathBuf> {
        match self {
            Self::Named(path) => Some(path.clone()),
            Self::Task { session_id, task_id } => {
                let cwd = cwd?;
                probe_task_output_layout(base);
                compose_task_output_path(base, cwd, session_id, task_id)
            }
        }
    }
}

/// One reverse pass over a conversation's frames answering both facts a
/// call-output reader needs: where the call's output lives, and whether its
/// ending frame has been folded yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOutputScan {
    /// The call's output target: the newest named ending path wins over the
    /// newest started task, matching the ending frame's own word.
    pub target: Option<CallOutputTarget>,
    /// Whether the call's ending frame (`task_notification` naming its
    /// `tool_use_id`) is in the scanned frames.
    pub settled: bool,
}

impl CallOutputScan {
    /// Scan `history` newest-first once for both facts.
    pub fn of(history: &[forge_primitives::Message], call_id: &str) -> Self {
        let mut started: Option<(String, String)> = None;
        let mut named: Option<PathBuf> = None;
        let mut settled = false;
        for message in history.iter().rev() {
            match message {
                forge_primitives::Message::TaskNotification {
                    tool_use_id: Some(id),
                    output_file,
                    ..
                } if id == call_id => {
                    settled = true;
                    if named.is_none() && !output_file.is_empty() {
                        named = Some(PathBuf::from(output_file));
                    }
                }
                forge_primitives::Message::TaskStarted {
                    task_id,
                    tool_use_id: Some(id),
                    session_id,
                    ..
                } if id == call_id && started.is_none() => {
                    started = Some((session_id.clone(), task_id.clone()));
                }
                _ => {}
            }
        }
        let target = match named {
            Some(path) => Some(CallOutputTarget::Named(path)),
            None => {
                started.map(|(session_id, task_id)| CallOutputTarget::Task { session_id, task_id })
            }
        };
        Self { target, settled }
    }
}

/// The output target a call has, from the frames a conversation carries.
///
/// The ending frame's own path wins over the composed one: `task_notification`
/// is the CLI's word for where the output went, and a composed path is this
/// build's reading of a layout the CLI never promised.
///
/// Walks newest first so a live or recently ended call is answered without
/// walking the whole transcript, in one pass. Records the first (newest)
/// `TaskStarted` seen and keeps scanning, because a named ending path wins
/// over a started task regardless of frame order.
pub fn call_output_target(
    history: &[forge_primitives::Message],
    call_id: &str,
) -> Option<CallOutputTarget> {
    CallOutputScan::of(history, call_id).target
}

/// Whether `call_id`'s ending frame is in `history`: the `task_notification`
/// naming the call's `tool_use_id`. A backgrounded task's output stops
/// growing once that frame is folded, so a tail watch pushes its final tail
/// and stops.
pub fn call_output_settled(history: &[forge_primitives::Message], call_id: &str) -> bool {
    CallOutputScan::of(history, call_id).settled
}

/// Resolve an already-extracted [`CallOutputTarget`] to the file a call's
/// output went to, against the task output base and a seat's own cwd. The
/// frames are read by [`call_output_target`].
///
/// A [`CallOutputTarget::Named`] path is returned unchanged, with no
/// existence check: a missing file is answered by the later read as
/// `FileGone`. A [`CallOutputTarget::Task`] target needs the seat's `cwd`
/// and an existing composed file, answering `None` for an absent file or a
/// seat with no known cwd (`NoPath`).
pub fn resolve_call_output_path(target: &CallOutputTarget, cwd: Option<&Path>) -> Option<PathBuf> {
    target.resolve_at(&task_output_base(), cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A scratch base for a composed lookup, under the real temp dir: empty
    /// to start, so one test cannot read another's tree.
    fn scratch_base(tag: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir()
            .join(format!("forge-task-output-compose-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create the scratch base");
        base
    }

    /// The slug the sessions catalog gives `cwd`: the slug a task's output
    /// file sits under.
    fn slug_of(cwd: &Path) -> String {
        project_key_for_directory(Some(&cwd.to_string_lossy()))
    }

    /// A scratch cwd under `base`, created on disk so
    /// `project_key_for_directory` resolves the existing directory by realpath
    /// the way a real seat's cwd is resolved.
    fn plant_cwd(base: &Path, tag: &str) -> PathBuf {
        let cwd = base.join(format!("cwd-{tag}"));
        std::fs::create_dir_all(&cwd).expect("create the scratch cwd");
        cwd
    }

    /// The composed lookup for one call, against `base` and a seat's `cwd`.
    fn resolve_at(
        history: &[forge_primitives::Message],
        call_id: &str,
        base: &Path,
        cwd: Option<&Path>,
    ) -> Option<PathBuf> {
        call_output_target(history, call_id)?.resolve_at(base, cwd)
    }

    fn plant_file_under(
        base: &Path,
        uid: u32,
        slug: &str,
        session_id: &str,
        task_id: &str,
        contents: &str,
    ) {
        let dir = base.join(format!("claude-{uid}")).join(slug).join(session_id).join("tasks");
        std::fs::create_dir_all(&dir).expect("create the scratch tasks tree");
        std::fs::write(dir.join(format!("{task_id}.output")), contents).expect("plant the file");
    }

    fn plant_file(base: &Path, slug: &str, session_id: &str, task_id: &str, contents: &str) {
        plant_file_under(
            base,
            rustix::process::getuid().as_raw(),
            slug,
            session_id,
            task_id,
            contents,
        );
    }

    /// **A call settles when its own `task_notification` is in the copy**,
    /// and another call's ending frame does not settle it.
    #[test]
    fn a_task_notification_settles_only_its_call() {
        let notification: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "t-1",
            "tool_use_id": "tu-1",
            "status": "completed",
            "output_file": "/tmp/out",
            "summary": "done",
            "session_id": "s",
            "uuid": "u-1",
        }))
        .expect("a task notification frame");
        assert!(call_output_settled(std::slice::from_ref(&notification), "tu-1"));
        assert!(!call_output_settled(&[notification], "tu-2"));
        assert!(!call_output_settled(&[], "tu-1"));
    }

    /// A `task_started` frame naming `call` as the launch of `task_id`.
    fn task_started(task_id: &str, call: &str, session_id: &str) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": task_id,
            "description": "watch the run",
            "uuid": format!("u-{task_id}"),
            "session_id": session_id,
            "tool_use_id": call,
        }))
        .expect("a task_started frame")
    }

    /// A `task_notification` frame naming the file a call's output went to.
    fn task_notification(
        task_id: &str,
        call: &str,
        session_id: &str,
        output_file: &str,
    ) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": task_id,
            "status": "completed",
            "output_file": output_file,
            "summary": "Background command \"true\" completed",
            "uuid": format!("u-{task_id}"),
            "session_id": session_id,
            "tool_use_id": call,
        }))
        .expect("a task_notification frame")
    }

    /// **The slug is the seat's own cwd's slug, and nothing else is read.**
    /// The same task id under another cwd's slug is a different seat's
    /// output. Exactly one other slug holds the file here, so a wildcard
    /// lookup that accepted its single match would return `Some` for `cwd_c`;
    /// the read must answer `None` instead.
    #[test]
    fn the_cwds_slug_is_the_one_read() {
        let base = scratch_base("cwd-slug");
        let cwd_a = plant_cwd(&base, "a");
        let cwd_c = plant_cwd(&base, "c");
        plant_file(&base, &slug_of(&cwd_a), "sess-1", "t-1", "from a\n");
        let history = [task_started("t-1", "tu-1", "sess-1")];
        let expected = base
            .join(format!("claude-{}", rustix::process::getuid().as_raw()))
            .join(slug_of(&cwd_a))
            .join("sess-1")
            .join("tasks")
            .join("t-1.output");

        assert_eq!(
            resolve_at(&history, "tu-1", &base, Some(&cwd_a)),
            Some(expected),
            "the seat's own cwd's slug is the one read",
        );
        assert_eq!(
            resolve_at(&history, "tu-1", &base, Some(&cwd_c)),
            None,
            "exactly one other slug holds the file and cwd_c still finds nothing: no wildcard scan",
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A running task's path is composed from the seat's cwd; with no cwd
    /// there is nothing to compose, and the read answers no-path rather than
    /// guessing at a project. A file planted under the empty-slug path is not
    /// found: a defaulting implementation like `cwd.unwrap_or("")` would
    /// return it.
    #[test]
    fn a_task_target_without_a_cwd_answers_none() {
        let base = scratch_base("no-cwd");
        plant_file(&base, "", "sess-1", "t-1", "under the empty slug\n");
        let history = [task_started("t-1", "tu-1", "sess-1")];

        assert_eq!(
            resolve_at(&history, "tu-1", &base, None),
            None,
            "without the seat's cwd a running task has no composed path",
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The ending frame's own path WINS over the composed one when both are
    /// reachable: `task_notification` is the CLI's word for where the output
    /// went, and the composed path is this build's reading of a layout the
    /// CLI never promised.
    #[test]
    fn the_ending_frames_path_wins_over_the_composed_one() {
        let base = scratch_base("resolve-wins");
        let cwd = plant_cwd(&base, "wins");
        plant_file(&base, &slug_of(&cwd), "sess-live", "t-live", "composed\n");
        let named = base.join("named-by-the-ending-frame.output");
        std::fs::write(&named, "named\n").expect("write the named file");

        let started = task_started("t-live", "tu-live", "sess-live");
        let ended =
            task_notification("t-live", "tu-live", "sess-live", &named.display().to_string());

        assert_eq!(
            resolve_at(std::slice::from_ref(&started), "tu-live", &base, Some(&cwd)),
            compose_task_output_path(&base, &cwd, "sess-live", "t-live"),
            "while it runs, the composed path is the one the read uses",
        );
        assert_eq!(
            resolve_at(&[started, ended], "tu-live", &base, Some(&cwd)),
            Some(named),
            "and once the ending frame lands, its own path overrides the composition",
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// **A named ending path wins regardless of frame order.** The reverse
    /// scan records the newest launch it saw and keeps going, so a
    /// notification older than the launch frame is still the answer.
    #[test]
    fn an_ending_frame_older_than_the_launch_still_wins() {
        let started = task_started("t-late", "tu-late", "sess-late");
        let ended = task_notification("t-late", "tu-late", "sess-late", "/named/output.log");
        assert_eq!(
            call_output_target(&[ended, started], "tu-late"),
            Some(CallOutputTarget::Named(PathBuf::from("/named/output.log"))),
            "a named ending path wins even when it sits before the launch frame",
        );
    }

    /// **A cwd that does not exist yet is not cached.** A dangling symlink
    /// resolves to its raw path while absent and to its target once the target
    /// exists, so a cached miss would keep serving the absent answer after the
    /// directory appeared.
    #[test]
    fn an_absent_cwd_is_not_cached_until_it_exists() {
        let base = scratch_base("cache-absent");
        let target = base.join("target");
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&target, &alias).expect("plant the dangling symlink");
        let while_missing = cwd_slug(&alias);
        std::fs::create_dir_all(&target).expect("create the target");
        let once_present = cwd_slug(&alias);
        assert_eq!(once_present, slug_of(&alias), "the existing target's slug is resolved");
        assert_ne!(
            once_present, while_missing,
            "the absent lookup was not cached: the directory appearing resolved a new slug",
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// **Nothing reads the launch sentence.** The launch result says where the
    /// output will be written in prose, and a resolver that took that path
    /// would be reading text the CLI is free to reword - so the pin carries
    /// the real sentence naming file A beside a task id that composes to file
    /// B, and the answer must be B's path. The second half catches the other
    /// mistake: with B gone the answer is no-path, never A.
    #[test]
    fn nothing_reads_the_launch_sentence_for_the_path() {
        let base = scratch_base("resolve-prose");
        let cwd = plant_cwd(&base, "prose");
        plant_file(&base, &slug_of(&cwd), "sess-prose", "t-prose", "from the composition\n");
        let composed = compose_task_output_path(&base, &cwd, "sess-prose", "t-prose")
            .expect("the composition finds its file");
        // File A, which only the sentence names, with bytes nothing else has.
        let named_by_prose = base.join("named-by-the-launch-sentence.output");
        std::fs::write(&named_by_prose, "from the launch sentence\n").expect("write file A");

        let launch: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "tu-prose",
                    "is_error": false,
                    "content": format!(
                        "Command running in background with ID: t-prose. Output is being \
                         written to: {}. You will be notified when it completes. To check \
                         interim output, use Read on that file path.",
                        named_by_prose.display(),
                    ),
                }],
            },
            "tool_use_result": { "backgroundTaskId": "t-prose" },
            "uuid": "u-prose",
            "session_id": "sess-prose",
        }))
        .expect("a launch result frame");
        let started = task_started("t-prose", "tu-prose", "sess-prose");

        assert_eq!(
            resolve_at(&[launch.clone(), started.clone()], "tu-prose", &base, Some(&cwd)),
            Some(composed.clone()),
            "the composed path answers, not the one the launch sentence names",
        );
        std::fs::remove_file(&composed).expect("unplant the composed file");
        assert_eq!(
            resolve_at(&[launch, started], "tu-prose", &base, Some(&cwd)),
            None,
            "and with the composed file gone the answer is no-path, never the sentence's file",
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// **Each task reads its own file.** Two backgrounded calls in one session
    /// carry two `task_started` frames, and the link is the tool-use id:
    /// without that guard, row B tails row A's file - wrong output shown as if
    /// it were B's, which is worse than nothing.
    #[test]
    fn two_running_calls_each_read_their_own_task() {
        let base = scratch_base("resolve-two");
        let cwd = plant_cwd(&base, "two");
        plant_file(&base, &slug_of(&cwd), "sess-two", "t-a", "task a\n");
        plant_file(&base, &slug_of(&cwd), "sess-two", "t-b", "task b\n");
        let history =
            vec![task_started("t-a", "tu-a", "sess-two"), task_started("t-b", "tu-b", "sess-two")];

        assert_eq!(
            resolve_at(&history, "tu-a", &base, Some(&cwd)),
            compose_task_output_path(&base, &cwd, "sess-two", "t-a"),
            "the first call reads its own task's file",
        );
        assert_eq!(
            resolve_at(&history, "tu-b", &base, Some(&cwd)),
            compose_task_output_path(&base, &cwd, "sess-two", "t-b"),
            "and the second reads its own, not the first's",
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The read never answers blank: a call the conversation does not name is
    /// the no-path reason, and an empty `output_file` is a path the frame does
    /// not carry - not a path that is gone.
    #[test]
    fn a_call_with_no_frame_and_one_with_an_empty_path_are_both_no_path() {
        assert_eq!(
            call_output_target(&[], "tu-unknown"),
            None,
            "a call no frame names is no target at all",
        );
        let ended = task_notification("t-empty", "tu-empty", "sess-empty", "");
        assert_eq!(
            call_output_target(&[ended], "tu-empty"),
            None,
            "and an empty output_file is a path the frame does not carry, not one that is gone",
        );
    }

    fn write_tmp(contents: &str) -> std::path::PathBuf {
        // Hash the contents so concurrent tests get unique paths.
        use std::hash::{Hash, Hasher};
        let dir = std::env::temp_dir();
        let nonce = std::process::id();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        contents.hash(&mut hasher);
        let id = hasher.finish();
        let path = dir.join(format!("forge_monitor_tail_test_{nonce}_{id}.log"));
        let mut f = File::create(&path).expect("create tmp");
        f.write_all(contents.as_bytes()).expect("write tmp");
        path
    }

    /// The uid is this process's own: another user's tree under the same base
    /// is not read.
    #[test]
    fn compose_ignores_a_tree_under_another_uid() {
        let base = scratch_base("uid");
        let cwd = plant_cwd(&base, "uid");
        plant_file_under(
            &base,
            rustix::process::getuid().as_raw() + 1,
            &slug_of(&cwd),
            "sess-1",
            "t-1",
            "not ours\n",
        );
        let history = [task_started("t-1", "tu-1", "sess-1")];
        assert_eq!(
            resolve_at(&history, "tu-1", &base, Some(&cwd)),
            None,
            "a tree under another uid is not this process's to read",
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Absence is a miss rather than an error: the file is written when the
    /// task is, so a call read the instant it starts has no file yet.
    #[test]
    fn compose_answers_none_while_no_file_is_there_yet() {
        let base = scratch_base("absent");
        let cwd = plant_cwd(&base, "absent");
        assert_eq!(compose_task_output_path(&base, &cwd, "sess-1", "t-1"), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The base mirrors the child's own rule: `realpath(CLAUDE_CODE_TMPDIR ?? /tmp)`.
    #[test]
    fn the_base_is_the_tmpdir_the_child_runs_with() {
        assert_eq!(
            base_of(None),
            std::fs::canonicalize("/tmp").expect("the real temp dir"),
            "no CLAUDE_CODE_TMPDIR in the child's env means /tmp, realpath'd",
        );
        let scratch = scratch_base("base");
        assert_eq!(
            base_of(Some(scratch.clone().into_os_string())),
            std::fs::canonicalize(&scratch).expect("the scratch base canonicalizes"),
            "a set CLAUDE_CODE_TMPDIR is the base, and it is realpath'd the way the CLI does",
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn tail_returns_last_n_lines_in_order() {
        let path = write_tmp(
            "alpha\nbravo\ncharlie\ndelta\necho\nfoxtrot\ngolf\nhotel\nindia\njuliet\nkilo\nlima\nmike\nnovember\noscar\n",
        );
        let lines = read_output_file_tail(&path, 12).expect("read ok");
        assert_eq!(lines.len(), 12);
        // Last 12 of 15 -> drops alpha, bravo, charlie.
        assert_eq!(lines.first().map(String::as_str), Some("delta"));
        assert_eq!(lines.last().map(String::as_str), Some("oscar"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tail_under_cap_returns_all_lines() {
        let path = write_tmp("one\ntwo\nthree\n");
        let lines = read_output_file_tail(&path, 12).expect("read ok");
        assert_eq!(lines, vec!["one".to_owned(), "two".to_owned(), "three".to_owned()]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn empty_file_returns_empty_vec() {
        let path = write_tmp("");
        let lines = read_output_file_tail(&path, 12).expect("read ok");
        assert!(lines.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_file_returns_none() {
        let path = std::path::PathBuf::from("/nonexistent/forge_monitor_output_file_test.log");
        let result = read_output_file_tail(&path, 12);
        assert!(result.is_none(), "missing file must return None so caller skips replace");
    }

    #[test]
    fn zero_max_lines_returns_empty_vec_without_reading() {
        // Pass a clearly-nonexistent path; with max_lines=0 we must
        // never even touch it.
        let path = std::path::PathBuf::from("/nonexistent/zero_lines.log");
        let result = read_output_file_tail(&path, 0).expect("zero max yields Ok(empty)");
        assert!(result.is_empty());
    }

    #[test]
    fn read_output_file_tail_hands_over_the_bytes_the_command_wrote() {
        // Real-world Monitor commands (cargo build, npm install, anything
        // with progress bars) emit ANSI colour codes + carriage returns for
        // in-place line updates + the occasional BEL/backspace. The read
        // hands them over as written: dropping them is the renderer's rule,
        // and different renderers drop different bytes.
        let raw = "\
\x1b[32mline 1 green\x1b[0m\n\
line 2 with \rcarriage return\n\
\x1b[1;31mline 3 bold red\x1b[0m\x07\n\
line 4 with \x08\x08backspace\n";
        let path = write_tmp(raw);
        let tail = read_output_file_tail(&path, 12).expect("read ok");

        assert!(
            tail.iter().any(|line| line.contains("\u{1b}[32m")),
            "the colour the command wrote is still in the tail: {tail:?}",
        );
        assert!(
            tail.iter().any(|line| line.contains('\r')),
            "the carriage return the command wrote is still in the tail: {tail:?}",
        );
        assert!(
            tail.iter().any(|line| line.contains("line 1 green")),
            "and the words it wrote are there beside them: {tail:?}",
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn handles_trailing_partial_line_without_newline() {
        // File with unterminated trailing line: BufRead::lines yields
        // it as a final Ok([whatever]) entry, included in the tail.
        let path = write_tmp("one\ntwo\npartial-without-newline");
        let lines = read_output_file_tail(&path, 12).expect("read ok");
        assert_eq!(
            lines,
            vec!["one".to_owned(), "two".to_owned(), "partial-without-newline".to_owned()]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn large_file_reads_only_the_tail_window() {
        // A file well past TAIL_WINDOW_BYTES must still return the last
        // max_lines complete lines (proves the seek path + partial-first
        // drop keep the real tail).
        use std::fmt::Write as _;
        let filler = "x".repeat(100);
        let mut contents = String::new();
        for i in 0..1200 {
            let _ = writeln!(contents, "filler-{i}-{filler}");
        }
        for tag in ["tail-a", "tail-b", "tail-c"] {
            contents.push_str(tag);
            contents.push('\n');
        }
        assert!(contents.len() as u64 > TAIL_WINDOW_BYTES, "fixture must exceed the window");
        let path = write_tmp(&contents);
        let lines = read_output_file_tail(&path, 3).expect("read ok");
        assert_eq!(lines, vec!["tail-a".to_owned(), "tail-b".to_owned(), "tail-c".to_owned()]);
        let _ = std::fs::remove_file(&path);
    }
}
