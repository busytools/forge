//! File-index walker and change watch for the user's project tree.
//! Speaks the language of paths, `ignore::WalkBuilder` walks, and
//! `notify::Watcher` events, and produces file candidates without
//! knowing anything about session routing.
//!
//! View consumers key the walk by their per-session `SessionSlot` and a
//! read timestamp; the env layer is route-blind.
//!
//! Pattern mirrors `env::git_diff`: this layer owns the walk and the
//! watch, and the workspace mediates what a seat reads.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use super::is_content_change;

const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Upper bound on events coalesced into one pass, so a sustained
/// writer cannot starve the cancel check at the top of the loop.
const WATCH_BATCH_CAP: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileCandidate {
    pub rel_path: String,
    pub rel_path_lower: String,
    pub basename_lower: String,
    pub depth: usize,
}

/// Cancel guard for a backgrounded watch. Drop to flip the shared
/// atomic that producers poll between batches / events.
pub struct CancelToken(Arc<AtomicBool>);

impl Drop for CancelToken {
    fn drop(&mut self) {
        self.0.store(true, AtomicOrdering::Relaxed);
    }
}

/// Spawn a recursive watch rooted at `root` that reports ONE message per
/// burst of changes the tree saw.
///
/// Notify wiring, burst drain and ignore filter, with no per-path
/// classification: a caller that only needs to know the tree moved should
/// not pay for the walk a created directory costs. Paths under `.git` are
/// ignored by the filter, so a commit or a stage fires nothing at all -
/// those ride the caller's own cadence.
pub fn start_change_watch(root: PathBuf, respect_gitignore: bool) -> (Receiver<()>, CancelToken) {
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_clone = Arc::clone(&cancel);
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let (watch_tx, watch_rx) = mpsc::channel();
        let mut watcher = match notify::recommended_watcher(move |result| {
            let _ = watch_tx.send(result);
        }) {
            Ok(watcher) => watcher,
            Err(err) => {
                tracing::warn!(
                    target: "forge_agent::env::file_index",
                    %err,
                    "change watch setup failed",
                );
                return;
            }
        };
        if let Err(err) =
            notify::Watcher::watch(&mut watcher, &root, notify::RecursiveMode::Recursive)
        {
            tracing::warn!(target: "forge_agent::env::file_index", %err, "change watch start failed");
            return;
        }

        let mut filter = WatchFilter::new(&root, respect_gitignore);
        while !cancel_clone.load(AtomicOrdering::Relaxed) {
            let first = match watch_rx.recv_timeout(WATCH_POLL_INTERVAL) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            // Drained as one burst, so a build is one report rather than
            // one per event.
            let mut batch = vec![first];
            while let Ok(event) = watch_rx.try_recv() {
                batch.push(event);
                if batch.len() >= WATCH_BATCH_CAP {
                    break;
                }
            }

            let mut moved = false;
            for event in batch {
                match event {
                    Ok(event) => match event_action(&root, &filter, &event) {
                        // The ignore rules themselves moved, so the
                        // matcher has to come back with them.
                        EventAction::Rebuild => {
                            filter = WatchFilter::new(&root, respect_gitignore);
                            moved = true;
                        }
                        EventAction::Moved => moved = true,
                        EventAction::Nothing => {}
                    },
                    // An event notify could not deliver is still a burst the
                    // caller has to hear about, or the tree could sit
                    // unread behind a broken watch.
                    Err(_) => moved = true,
                }
            }
            if moved && tx.send(()).is_err() {
                break;
            }
        }
    });
    (rx, CancelToken(cancel))
}

/// What one delivered watcher event means for the change watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventAction {
    /// An ignore file changed: the matcher has to come back with the root
    /// rules, and the caller hears the tree moved. Nested ignore-file
    /// changes land here too; the caller's re-walk is what applies those,
    /// because its walk reads a nested file's rules itself.
    Rebuild,
    /// A path the filter does not ignore moved. A plain read of such a path
    /// lands here too.
    Moved,
    /// Nothing the caller cares about: every path in the event is ignored.
    ///
    /// A read of a root `.gitignore` or `.ignore` is not this - the file
    /// itself is not ignored, so it reports as `Moved`. A read inside
    /// `.git` (the matcher's own read of `.git/info/exclude`) is filtered
    /// like every `.git` path and so is `Nothing`. A pathless rescan notice
    /// is `Nothing` today: the seat's own poke interval and its
    /// index-staleness bound are what recover a dropped event.
    Nothing,
}

/// The composed decision over one watcher event. The `is_content_change`
/// gate exists because reading `.gitignore` is an event too: without it the
/// matcher's own read would rebuild it, read again, and feed itself.
fn event_action(root: &Path, filter: &WatchFilter, event: &notify::Event) -> EventAction {
    if is_content_change(event.kind) && matches_ignore_semantics_change(root, &event.paths) {
        return EventAction::Rebuild;
    }
    if event.paths.iter().any(|path| !filter.is_ignored(root, path)) {
        return EventAction::Moved;
    }
    EventAction::Nothing
}

/// Synchronous walk that returns every candidate under `walk_root`.
/// `FileIndex::scan` uses it for the whole-tree walk; walking a subtree
/// is the same call with a nested `walk_root`.
pub fn collect_candidates(
    root: &Path,
    walk_root: &Path,
    respect_gitignore: bool,
) -> Vec<FileCandidate> {
    let mut candidates = Vec::new();
    for_each_candidate(root, walk_root, respect_gitignore, &mut |candidate| {
        candidates.push(candidate);
    });
    candidates
}

/// Whether a root-relative path is under the root's own `.git` - the walk
/// drops it the way the watch does, with one ruling so the two cannot drift.
fn is_under_git(rel: &Path) -> bool {
    rel.components().next().is_some_and(|first| first.as_os_str() == ".git")
}

/// Walk `walk_root` (rooted relative to `root`), invoking `emit` for
/// each `FileCandidate`.
fn for_each_candidate(
    root: &Path,
    walk_root: &Path,
    respect_gitignore: bool,
    emit: &mut impl FnMut(FileCandidate),
) {
    let mut builder = ignore::WalkBuilder::new(walk_root);
    let filter_root = root.to_path_buf();
    builder
        .hidden(false)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .filter_entry(move |entry| {
            entry.path().strip_prefix(&filter_root).map_or(true, |rel| !is_under_git(rel))
        })
        .sort_by_file_path(std::cmp::Ord::cmp);

    for result in builder.build() {
        let Ok(entry) = result else { continue };
        let Some(candidate) = candidate_from_entry(root, &entry) else { continue };
        emit(candidate);
    }
}

fn candidate_from_entry(root: &Path, entry: &ignore::DirEntry) -> Option<FileCandidate> {
    let ft = entry.file_type()?;
    let is_dir = ft.is_dir();
    let is_file = ft.is_file();
    if !is_dir && !is_file {
        return None;
    }
    let path = entry.path();
    let rel = path.strip_prefix(root).ok()?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    if rel_str.is_empty() {
        return None;
    }
    let depth = rel_str.matches('/').count();
    let rel_path = if is_dir { format!("{rel_str}/") } else { rel_str };
    let rel_path_lower = rel_path.to_lowercase();
    let basename_lower = candidate_basename(&rel_path).to_lowercase();
    Some(FileCandidate { rel_path, rel_path_lower, basename_lower, depth })
}

pub fn candidate_basename(rel_path: &str) -> &str {
    let trimmed = rel_path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

fn normalize_relative_path(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    (!rel_str.is_empty()).then_some(rel_str)
}

/// Decides whether a watcher event path is worth acting on at all.
///
/// The watcher registers the whole root recursively and `notify` has
/// no concept of ignore rules, so events under `target/` arrive like
/// any other. Handing one to the walk does NOT filter it either: the
/// `ignore` crate applies its rules to what it finds under a walk root
/// and never to the root itself, so pointing a walk at a changed
/// directory inside an ignored tree walks the whole tree. Matching
/// here, against a matcher built once per root, is what keeps a cargo
/// build in a watched project from costing a full rescan per event.
pub(crate) struct WatchFilter {
    matcher: Option<ignore::gitignore::Gitignore>,
    /// The matcher is rooted here and every path is rebased onto it
    /// before matching. Two reasons, and the second one bites hard:
    /// the watcher reports canonical paths, so on macOS it says
    /// `/private/var/...` where the configured root says `/var/...`;
    /// and `matched_path_or_any_parents` PANICS on a path that is not
    /// under its root, which would take the watcher thread down on
    /// the first event rather than merely failing to filter.
    canonical_root: PathBuf,
}

impl WatchFilter {
    pub(crate) fn new(root: &Path, respect_gitignore: bool) -> Self {
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        if !respect_gitignore {
            return Self { matcher: None, canonical_root };
        }
        let mut builder = ignore::gitignore::GitignoreBuilder::new(&canonical_root);
        for candidate in [".gitignore", ".ignore"] {
            builder.add(root.join(candidate));
        }
        builder.add(root.join(".git").join("info").join("exclude"));
        Self { matcher: builder.build().ok(), canonical_root }
    }

    fn is_ignored(&self, root: &Path, path: &Path) -> bool {
        let Ok(rel) = path.strip_prefix(root).or_else(|_| path.strip_prefix(&self.canonical_root))
        else {
            return false;
        };
        if is_under_git(rel) {
            return true;
        }
        let Some(matcher) = self.matcher.as_ref() else { return false };
        // `matched_path_or_any_parents` is the variant that works
        // without having walked down to the path; the plain `matched`
        // would miss `target/debug/x` against a `/target` rule. It is
        // also the one that panics off-root, hence the rebase.
        let rebased = self.canonical_root.join(rel);
        matcher.matched_path_or_any_parents(&rebased, rebased.is_dir()).is_ignore()
    }
}

fn matches_ignore_semantics_change(root: &Path, paths: &[PathBuf]) -> bool {
    paths.iter().any(|path| {
        let Some(rel) = normalize_relative_path(root, path) else {
            return false;
        };
        rel == ".gitignore"
            || rel == ".ignore"
            || rel.ends_with("/.gitignore")
            || rel.ends_with("/.ignore")
    }) || paths.iter().any(|path| {
        path.file_name().is_some_and(|name| name == "exclude")
            && path.parent().and_then(Path::file_name).is_some_and(|name| name == "info")
            && path
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .is_some_and(|name| name == ".git")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind, DataChange, EventKind, ModifyKind, RenameMode};

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"x").unwrap();
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), "/target\n/node_modules\n").unwrap();
        touch(&root.join("src/main.rs"));
        touch(&root.join("target/debug/liba.rlib"));
        dir
    }

    /// Every path under `.git` is filtered out, which is what lets a caller
    /// ride its own cadence for a commit or a stage rather than watching for
    /// one: git's own bookkeeping moves on almost every git command, and none
    /// of it changes what the tree's row says.
    #[test]
    fn every_path_under_git_is_filtered_out() {
        let dir = fixture();
        let root = dir.path();
        let filter = WatchFilter::new(root, true);

        for under in [".git/index", ".git/refs/heads/main", ".git/HEAD"] {
            assert!(
                filter.is_ignored(root, &root.join(under)),
                "{under} must not reach a watcher's caller",
            );
        }
        assert!(
            !filter.is_ignored(root, &root.join("src/main.rs")),
            "and a tracked path is the control: it is not filtered",
        );
    }

    /// The walk drops `.git` the way the watch already does: git's own
    /// bookkeeping moves on almost every git command, and an entry indexed
    /// there is one the watch can never mark dirty.
    #[test]
    fn the_walk_does_not_index_git_internals() {
        let dir = fixture();
        let root = dir.path();
        touch(&root.join(".git/config"));
        touch(&root.join(".git/refs/heads/main"));

        for respect_gitignore in [true, false] {
            let candidates = collect_candidates(root, root, respect_gitignore);
            let paths: Vec<&str> =
                candidates.iter().map(|candidate| candidate.rel_path.as_str()).collect();
            assert!(
                !paths.iter().any(|path| path.starts_with(".git/")),
                ".git is not the tree's ({respect_gitignore}): {paths:?}",
            );
            assert!(
                paths.contains(&"src/main.rs"),
                "and a real file still lists, which is the control ({respect_gitignore}): {paths:?}",
            );
        }
    }

    /// The ruling is on the index root's own `.git` and nothing else: a
    /// nested checkout is the user's content, so a walk into a nested
    /// directory keeps its rows.
    #[test]
    fn a_nested_checkouts_git_survives_a_subtree_walk() {
        let dir = fixture();
        let root = dir.path();
        touch(&root.join("vendor/dep/.git/config"));
        touch(&root.join("vendor/dep/main.rs"));

        let candidates = collect_candidates(root, &root.join("vendor/dep"), true);
        let paths: Vec<&str> =
            candidates.iter().map(|candidate| candidate.rel_path.as_str()).collect();

        assert!(paths.contains(&"vendor/dep/.git/config"), "a nested checkout stays: {paths:?}");
        assert!(
            paths.contains(&"vendor/dep/main.rs"),
            "and a real file beside it lists, which is the control: {paths:?}",
        );
    }

    /// The wait ends when the watch reports, so this bound is reached only by
    /// a stuck watch or a delivery slower still. The test holds one such
    /// wait, so it sits 20 s under nextest's 120 s kill and the failure names
    /// the property instead of dying as a bare timeout.
    const WEDGE: Duration = Duration::from_secs(100);

    /// The change watch reports a write to the tree.
    ///
    /// **The wait is the stream, not a clock.** The watch arms on its own
    /// thread and a write that beats it is swallowed, so a writer keeps
    /// writing until the report lands; what ends the test is the watch
    /// reporting, and [`WEDGE`] is only the stuck-watch detector.
    #[test]
    fn the_change_watch_reports_a_write() {
        let dir = fixture();
        let root = dir.path();
        let (rx, _cancel) = start_change_watch(root.to_path_buf(), true);

        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let stop = Arc::clone(&stop);
            let root = root.to_path_buf();
            std::thread::spawn(move || {
                let mut attempt = 0;
                while !stop.load(AtomicOrdering::Relaxed) {
                    touch(&root.join(format!("src/write-{attempt}.rs")));
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
        };
        let reported = rx.recv_timeout(WEDGE);
        stop.store(true, AtomicOrdering::Relaxed);
        let _ = writer.join();

        match reported {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => panic!(
                "a write to the watched tree was swallowed: nothing was reported within {WEDGE:?}"
            ),
            Err(RecvTimeoutError::Disconnected) => {
                panic!("the change watch ended without reporting the write")
            }
        }
    }

    /// A root `.gitignore` rule suppresses a path through its parents: the
    /// matcher is asked with `matched_path_or_any_parents`, because a plain
    /// match would miss `target/debug/x` against a `/target` rule and every
    /// build write would mark the tree dirty.
    #[test]
    fn the_filter_applies_parent_gitignore_rules() {
        let dir = fixture();
        let root = dir.path();
        let filter = WatchFilter::new(root, true);

        assert!(filter.is_ignored(root, &root.join("target/debug/liba.rlib")));
        assert!(!filter.is_ignored(root, &root.join("src/main.rs")));
    }

    /// The watcher reports canonical paths (`/private/var/...` for a
    /// `/var/...` root on macOS), so the filter rebases onto the canonical
    /// root. Without that fallback every path reads as unignored and the
    /// filter silently passes everything.
    #[test]
    fn the_filter_matches_a_canonical_event_path() {
        let dir = fixture();
        let root = dir.path();
        let canonical = root.canonicalize().expect("canonical root");
        let filter = WatchFilter::new(root, true);

        assert!(filter.is_ignored(root, &canonical.join("target/debug/liba.rlib")));
    }

    fn event(kind: EventKind, path: &Path) -> notify::Event {
        notify::Event {
            kind,
            paths: vec![path.to_path_buf()],
            attrs: notify::event::EventAttributes::new(),
        }
    }

    /// The matcher's own read of `.gitignore` is an event too; a read must
    /// not force a rebuild or the matcher feeds itself - it reports as a
    /// moved path instead.
    #[test]
    fn a_read_of_a_root_ignore_file_reports_as_moved() {
        let dir = fixture();
        let root = dir.path();
        let filter = WatchFilter::new(root, true);

        let read = event(EventKind::Access(AccessKind::Read), &root.join(".gitignore"));
        assert_eq!(event_action(root, &filter, &read), EventAction::Moved);

        // The matcher's own read of the `.git` copy is filtered with every
        // `.git` path, so it does not report.
        let exclude = event(EventKind::Access(AccessKind::Read), &root.join(".git/info/exclude"));
        assert_eq!(event_action(root, &filter, &exclude), EventAction::Nothing);
    }

    /// A `.gitignore` that arrives by creation (a checkout, an init, a copy
    /// into place) forces the matcher to come back with it too.
    #[test]
    fn a_created_ignore_file_forces_a_rebuild() {
        let dir = fixture();
        let root = dir.path();
        let filter = WatchFilter::new(root, true);

        let created = event(EventKind::Create(CreateKind::File), &root.join(".gitignore"));
        assert_eq!(event_action(root, &filter, &created), EventAction::Rebuild);
    }

    /// A content change to any ignore file forces the matcher to come back
    /// with the new rules.
    #[test]
    fn an_ignore_file_edit_forces_a_rebuild() {
        let dir = fixture();
        let root = dir.path();
        let filter = WatchFilter::new(root, true);

        // The two shapes a backend emits for a content edit and for an
        // atomic save renaming a new file over the old one.
        for kind in [
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
        ] {
            for path in
                [root.join(".gitignore"), root.join(".ignore"), root.join(".git/info/exclude")]
            {
                let edit = event(kind, &path);
                assert_eq!(
                    event_action(root, &filter, &edit),
                    EventAction::Rebuild,
                    "{}",
                    path.display()
                );
            }
        }
    }

    /// An ignored write is not a report; a tracked write is.
    #[test]
    fn a_tracked_write_reports_and_an_ignored_write_does_not() {
        let dir = fixture();
        let root = dir.path();
        let filter = WatchFilter::new(root, true);

        let ignored =
            event(EventKind::Modify(ModifyKind::Any), &root.join("target/debug/liba.rlib"));
        assert_eq!(event_action(root, &filter, &ignored), EventAction::Nothing);

        let tracked = event(EventKind::Modify(ModifyKind::Any), &root.join("src/main.rs"));
        assert_eq!(event_action(root, &filter, &tracked), EventAction::Moved);
    }

    /// The control for the filter: with gitignore off nothing is filtered,
    /// while `.git` bookkeeping stays dropped.
    #[test]
    fn ignoring_is_off_when_gitignore_is_not_respected() {
        let dir = fixture();
        let root = dir.path();
        let filter = WatchFilter::new(root, false);

        assert!(!filter.is_ignored(root, &root.join("target/debug/liba.rlib")));
        assert!(filter.is_ignored(root, &root.join(".git/index")));
    }
}
