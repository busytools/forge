//! The thin OS-native commands: the file picker, the download save door
//! and the Android share-chunk read.
//!
//! Each one is a capability a browser page cannot reach by itself: the
//! native open and save panels, their file bytes read under the same caps
//! the server enforces, and the share cache's chunk read.

#[cfg(any(target_os = "android", test))]
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use forge_primitives::browser::{MAX_UPLOAD_BYTES, MAX_UPLOAD_FILES};

/// One file back to the page: its name and base64 bytes. The server's own
/// `BrowserFileWire` lives in `forge_server::transport::envelope`, which this
/// shell does not depend on, so the shape is repeated here.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct BrowserFileWire {
    pub name: String,
    pub data: String,
}

/// One pending picker answer: the dialog id it belongs to and where the
/// chosen files go.
struct PendingPicker {
    /// Matched only by the look driver's `resolve_picker`, which exists
    /// only on macOS with the `look-driver` feature and in tests.
    #[cfg(any(test, all(target_os = "macos", feature = "look-driver")))]
    id: u64,
    answer: tokio::sync::oneshot::Sender<Vec<BrowserFileWire>>,
}

/// The picker's one lock-protected state: the pending ask and whether a
/// native panel is open for it.
#[derive(Default)]
struct PickerState {
    pending: Option<PendingPicker>,
    open: bool,
}

/// The one open picker panel, and the newest ask its answer belongs to.
#[derive(Default)]
pub struct Picker {
    state: Mutex<PickerState>,
}

impl Picker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one ask and supersede any pending one: the superseded ask
    /// answers empty, and a panel already open answers the newest id.
    fn begin(&self, id: u64) -> (tokio::sync::oneshot::Receiver<Vec<BrowserFileWire>>, bool) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        #[cfg(any(test, all(target_os = "macos", feature = "look-driver")))]
        let pending = PendingPicker { id, answer: sender };
        #[cfg(not(any(test, all(target_os = "macos", feature = "look-driver"))))]
        let pending = {
            let _ = id;
            PendingPicker { answer: sender }
        };
        let (previous, opening) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let previous = state.pending.replace(pending);
            let opening = !state.open;
            state.open = true;
            (previous, opening)
        };
        if let Some(previous) = previous {
            let _ = previous.answer.send(Vec::new());
        }
        (receiver, opening)
    }

    /// Close the panel and take the ask it answers under one lock, so a
    /// `begin` cannot interleave between the closed flag and the taken ask
    /// and cross-deliver a selection. With `only` set, answers only the
    /// pending ask whose id matches.
    fn complete(&self, only: Option<u64>, files: Vec<BrowserFileWire>) -> bool {
        let pending = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(any(test, all(target_os = "macos", feature = "look-driver")))]
            if let Some(id) = only
                && state.pending.as_ref().is_none_or(|entry| entry.id != id)
            {
                return false;
            }
            #[cfg(not(any(test, all(target_os = "macos", feature = "look-driver"))))]
            let _ = only;
            state.open = false;
            state.pending.take()
        };
        if let Some(pending) = pending {
            let _ = pending.answer.send(files);
        }
        true
    }

    /// Whether the pending ask is the one `id` names.
    #[cfg(any(test, all(target_os = "macos", feature = "look-driver")))]
    fn pending_matches(&self, id: u64) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.pending.as_ref().is_some_and(|entry| entry.id == id)
    }
}

/// Answer the pending ask with `files`, as the dialog task's end does.
#[cfg(test)]
fn answer_pending(picker: &Picker, files: Vec<BrowserFileWire>) {
    picker.complete(None, files);
}

/// Open the native picker for one dialog id and answer with the chosen
/// files.
///
/// **The open panel answers the newest ask.** A second chooser raised while
/// this one is open supersedes the first and cancels its answer; the panel's
/// selection follows the live id instead of leaving the page waiting.
#[tauri::command]
pub async fn client_pick_files(
    app: tauri::AppHandle,
    picker: tauri::State<'_, Arc<Picker>>,
    id: u64,
    multiple: bool,
) -> Result<Vec<BrowserFileWire>, String> {
    let picker = Arc::clone(picker.inner());
    let (receiver, opening) = picker.begin(id);
    if opening {
        let app = app.clone();
        let picker = Arc::clone(&picker);
        tauri::async_runtime::spawn(async move {
            use tauri_plugin_dialog::DialogExt as _;

            let chosen = if multiple {
                let (tx, rx) = tokio::sync::oneshot::channel();
                app.dialog().file().pick_files(move |paths| {
                    let _ = tx.send(paths);
                });
                rx.await.ok().flatten()
            } else {
                let (tx, rx) = tokio::sync::oneshot::channel();
                app.dialog().file().pick_file(move |path| {
                    let _ = tx.send(path.map(|path| vec![path]));
                });
                rx.await.ok().flatten()
            };
            let files = match chosen {
                Some(paths) => read_chosen(app, paths).await,
                None => Vec::new(),
            };
            picker.complete(None, files);
        });
    }
    Ok(receiver.await.unwrap_or_default())
}

/// The chosen files' names and bytes, under the upload caps.
///
/// **Over the caps or an unreadable file answers empty**: the dialog is
/// cancelled the way a dismissed one is, rather than sending bytes the server
/// would refuse or a partial selection that silently drops a chosen file.
fn read_picked_files<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: Vec<tauri_plugin_fs::FilePath>,
) -> Result<Vec<BrowserFileWire>, String> {
    use base64::Engine as _;

    let cap = MAX_UPLOAD_BYTES;
    let mut files = Vec::new();
    let mut total = 0_u64;
    for path in paths {
        #[cfg(target_os = "android")]
        let name = uploaded_name(app, &path);
        #[cfg(not(target_os = "android"))]
        let name = {
            let _ = app;
            local_name(&path)
        };
        // **The size is checked before the bytes are read** when the path
        // gives one: a huge file is refused without loading it, and the
        // running total is checked the same way for every file.
        let known = match &path {
            tauri_plugin_fs::FilePath::Path(path) => {
                std::fs::metadata(path).map(|meta| meta.len()).ok()
            }
            tauri_plugin_fs::FilePath::Url(_) => None,
        };
        if past_budget(files.len(), total, known) {
            tauri_plugin_log::log::info!(
                "the chosen files are past the caps and the dialog is cancelled (event_name \
                 client_browser_file_over_cap, name {name})"
            );
            return Ok(Vec::new());
        }
        let remaining = cap.saturating_sub(total);
        let bytes = match open_picked(app, &path, remaining) {
            Ok(bytes) => bytes,
            Err(why) => {
                tauri_plugin_log::log::info!(
                    "a chosen file could not be read and the dialog is cancelled (event_name \
                     client_browser_file_unreadable, name {name}): {why}"
                );
                return Ok(Vec::new());
            }
        };
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if size > remaining {
            // **One byte past the budget is the answer**: the file grew past
            // the cap after its metadata was read.
            tauri_plugin_log::log::info!(
                "the chosen files are past the caps and the dialog is cancelled (event_name \
                 client_browser_file_over_cap, name {name})"
            );
            return Ok(Vec::new());
        }
        total = total.saturating_add(size);
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        files.push(BrowserFileWire { name, data });
    }
    Ok(files)
}

/// Read the chosen files off the async reactor, under the upload caps.
///
/// **The read blocks**: it stats and reads each file, and on Android asks
/// the content resolver for a URI's own name through a blocking
/// `run_mobile_plugin`, so it runs on the blocking pool rather than the
/// reactor.
async fn read_chosen<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    paths: Vec<tauri_plugin_fs::FilePath>,
) -> Vec<BrowserFileWire> {
    match tauri::async_runtime::spawn_blocking(move || read_picked_files(&app, paths)).await {
        Ok(files) => files.unwrap_or_default(),
        Err(why) => {
            tauri_plugin_log::log::warn!(
                "reading the chosen files did not finish (event_name \
                 client_browser_file_read_failed): {why}"
            );
            Vec::new()
        }
    }
}

/// Open one picked path, read within `remaining` (one byte past it when the
/// file grew), and hand the bytes back.
fn open_picked<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    path: &tauri_plugin_fs::FilePath,
    remaining: u64,
) -> Result<Vec<u8>, String> {
    #[cfg(target_os = "android")]
    {
        use tauri_plugin_fs::{FsExt as _, OpenOptions};

        let mut options = OpenOptions::new();
        options.read(true);
        let file = app.fs().open(path.clone(), options).map_err(|why| why.to_string())?;
        read_within(file, remaining).map_err(|why| why.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        match path {
            tauri_plugin_fs::FilePath::Path(path) => {
                let file = std::fs::File::open(path).map_err(|why| why.to_string())?;
                read_within(file, remaining).map_err(|why| why.to_string())
            }
            tauri_plugin_fs::FilePath::Url(url) => Err(format!("{url} is not a local file")),
        }
    }
}

/// A chosen file's own name, from the path or URI the picker answered.
fn local_name(path: &tauri_plugin_fs::FilePath) -> String {
    match path {
        tauri_plugin_fs::FilePath::Path(path) => path
            .file_name()
            .map_or_else(|| "file".to_owned(), |name| name.to_string_lossy().into_owned()),
        tauri_plugin_fs::FilePath::Url(url) => url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|last| !last.is_empty())
            .map_or_else(|| "file".to_owned(), str::to_owned),
    }
}

/// The name the page must see for a chosen file on Android: a URI asks the
/// content resolver for the document's own name before falling back to its
/// last segment.
#[cfg(target_os = "android")]
fn uploaded_name<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    path: &tauri_plugin_fs::FilePath,
) -> String {
    if let tauri_plugin_fs::FilePath::Url(url) = path
        && let Some(name) = android_uri_name(app, url.as_str())
    {
        return name;
    }
    local_name(path)
}

/// Android's content resolver name for a picked URI, over the shell's own
/// plugin: the URI alone carries an opaque document id rather than the name.
#[cfg(target_os = "android")]
fn android_uri_name<R: tauri::Runtime>(app: &tauri::AppHandle<R>, uri: &str) -> Option<String> {
    use tauri::Manager as _;

    let handle = app.try_state::<crate::android::FileName<R>>()?;
    let name = handle
        .0
        .run_mobile_plugin::<String>("name", crate::android::UriArgs { uri: uri.to_owned() })
        .ok()?;
    (!name.is_empty()).then_some(name)
}

/// Whether another chosen file is past the answer's budget, decided from its
/// metadata so a huge file is never loaded to find out.
fn past_budget(files: usize, total: u64, known: Option<u64>) -> bool {
    files >= MAX_UPLOAD_FILES
        || known.is_some_and(|size| total.saturating_add(size) > MAX_UPLOAD_BYTES)
}

/// Read at most one byte past the remaining budget, so the caller can tell a
/// file that fits from one that grew past it without reading the whole file.
fn read_within(reader: impl std::io::Read, remaining: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    reader.take(remaining.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Take a pending picker whose `id` matches and answer it with the files at
/// `paths`. The look driver's door to the same seam the dialog uses.
#[cfg(any(test, all(target_os = "macos", feature = "look-driver")))]
pub(crate) fn resolve_picker<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    id: u64,
    paths: Vec<tauri_plugin_fs::FilePath>,
) -> Result<(), String> {
    use tauri::Manager as _;

    let picker = app.try_state::<Arc<Picker>>().ok_or_else(|| "the picker is not up".to_owned())?;
    if !picker.pending_matches(id) {
        return Err(format!("no pending picker names {id}"));
    }
    // **The look driver runs this on its own std thread and tests run it on
    // a plain test thread**, never inside a tokio task, so blocking here
    // while the read runs on the blocking pool is safe.
    let files = tauri::async_runtime::block_on(read_chosen(app.clone(), paths));
    if !picker.complete(Some(id), files) {
        return Err(format!("no pending picker names {id}"));
    }
    Ok(())
}

/// The event name a download's refusal is logged under.
///
/// **A drop is not a refusal**, and a triage count of refusals must not grow
/// when the backlog sends one.
fn download_event(dropped: bool) -> &'static str {
    if dropped { "client_browser_download_dropped" } else { "client_browser_download_refused" }
}

/// The title a download's refusal shows.
///
/// **A dropped offer is not a failed save.** An offer the backlog dropped
/// never reached a save door at all, so it says so; anything that did reach
/// one - a write that failed, bytes that did not arrive intact - keeps the
/// words it always had.
fn refusal_title(dropped: bool, lost: Option<u64>) -> &'static str {
    if !dropped {
        return "the download was not saved";
    }
    // **The title agrees with the body's count.** A count that did not arrive
    // is an older server, whose drop was always titled as one loss; a known
    // many is the only case that reads plural.
    match lost {
        Some(count) if count != 1 => "downloads were dropped before they were read",
        _ => "a download was dropped before it was read",
    }
}

/// What one finished download becomes: a refusal to say, bytes to write, or
/// nothing to do at all.
#[derive(Debug, PartialEq, Eq)]
enum SavePlan {
    Refuse { title: &'static str, why: String, event: &'static str },
    Write(Vec<u8>),
    Nothing,
}

/// Decide one download's fate before touching a dialog or the disk.
fn save_plan(
    error: Option<String>,
    data: Option<String>,
    dropped: bool,
    lost: Option<u64>,
) -> SavePlan {
    use base64::Engine as _;

    if let Some(error) = error {
        return SavePlan::Refuse {
            title: refusal_title(dropped, lost),
            why: error,
            event: download_event(dropped),
        };
    }
    let Some(data) = data else {
        return SavePlan::Nothing;
    };
    match base64::engine::general_purpose::STANDARD.decode(data) {
        Ok(bytes) => SavePlan::Write(bytes),
        Err(why) => SavePlan::Refuse {
            title: refusal_title(false, None),
            why: format!("the download's bytes did not arrive intact: {why}"),
            event: download_event(false),
        },
    }
}

/// The words a write failure shows.
fn save_failure(why: &dyn std::fmt::Display) -> String {
    format!("the file could not be saved: {why}")
}

/// Open the platform's save door for one finished download and write it.
///
/// **A dismissed save is silent**, the way a browser's is; a refusal - the
/// file too large to relay, or a write that failed - is said out loud in a
/// dialog, because a download that vanished with no line is the failure this
/// door exists to avoid.
#[tauri::command]
pub async fn client_save_download(
    app: tauri::AppHandle,
    name: String,
    data: Option<String>,
    error: Option<String>,
    dropped: bool,
    lost: Option<u64>,
) -> Result<(), String> {
    use tauri_plugin_dialog::DialogExt as _;
    use tauri_plugin_fs::FsExt as _;

    let bytes = match save_plan(error, data, dropped, lost) {
        SavePlan::Nothing => return Ok(()),
        SavePlan::Refuse { title, why, event } => {
            say_download_refused(&app, &why, title, event);
            return Ok(());
        }
        SavePlan::Write(bytes) => bytes,
    };

    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().set_file_name(name).save_file(move |path| {
        let _ = tx.send(path);
    });
    let Some(path) = rx.await.ok().flatten() else {
        return Ok(());
    };
    // **Opening and writing the file block**, so the write runs on the
    // blocking pool rather than the async reactor.
    let written = {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let mut options = tauri_plugin_fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            app.fs().open(path, options).and_then(|mut file| {
                use std::io::Write as _;
                file.write_all(&bytes)
            })
        })
        .await
    };
    let failure = match written {
        Ok(Ok(())) => None,
        Ok(Err(why)) => Some(why.to_string()),
        Err(why) => Some(why.to_string()),
    };
    if let Some(why) = failure {
        say_download_refused(
            &app,
            &save_failure(&why),
            refusal_title(false, None),
            download_event(false),
        );
    }
    Ok(())
}

/// Tell the person a download did not arrive, and why.
///
/// **The line is the dialog's shadow**: a person who never saw the alert can
/// still find out what happened, and the reason is the same sentence.
#[cfg(target_os = "macos")]
fn say_download_refused(app: &tauri::AppHandle, why: &str, title: &str, event: &str) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertStyle, NSApplication};
    use objc2_foundation::NSString;

    tauri_plugin_log::log::info!("{title} (event_name {event}): {why}");
    let app = app.clone();
    let why = why.to_owned();
    let title = title.to_owned();
    // **The alert is AppKit's own, run modally.** The dialog plugin's alert
    // picked a window of its own and was never seen (measured 2026-10-24);
    // one started from the app's own event loop is the one a person sees.
    match app.clone().run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let application = NSApplication::sharedApplication(mtm);
        application.activate();
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Critical);
        alert.setMessageText(&NSString::from_str(&title));
        alert.setInformativeText(&NSString::from_str(&why));
        let _ = alert.addButtonWithTitle(&NSString::from_str("OK"));
        alert.runModal();
    }) {
        Ok(()) => {}
        Err(why) => tauri_plugin_log::log::warn!(
            "the download's refusal could not reach the window (event_name \
             client_browser_download_refusal_unshown): {why}"
        ),
    }
}

#[cfg(not(target_os = "macos"))]
fn say_download_refused(app: &tauri::AppHandle, why: &str, title: &str, event: &str) {
    use tauri_plugin_dialog::DialogExt as _;
    tauri_plugin_log::log::info!("{title} (event_name {event}): {why}");
    app.dialog()
        .message(why)
        .title(title)
        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
        .show(|_| {});
}

/// One read block of a shared cached file (up to 1 MiB, sliced into 64 KiB
/// frames by the page): its base64 bytes and the whole file's size.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ShareChunk {
    pub data: String,
    pub size: u64,
}

/// One read block (at most `READ_BLOCK`) of a cached share file,
/// base64-encoded, with the file's size so the page can check the copy did not
/// move.
#[cfg(any(target_os = "android", test))]
fn read_chunk(path: &Path, offset: u64, length: u32) -> Result<ShareChunk, String> {
    use base64::Engine as _;
    use std::io::{Read as _, Seek as _, SeekFrom};

    let length = usize::try_from(length)
        .map_err(|_| "the chunk is longer than this machine can read".to_owned())?;
    if length > crate::share::READ_BLOCK {
        return Err(format!(
            "a share read carries at most {} bytes, not {length}",
            crate::share::READ_BLOCK,
        ));
    }
    let mut file = std::fs::File::open(path)
        .map_err(|why| format!("{} could not be opened: {why}", path.display()))?;
    let size = file
        .metadata()
        .map_err(|why| format!("{} could not be read: {why}", path.display()))?
        .len();
    let end = offset
        .checked_add(u64::try_from(length).unwrap_or(u64::MAX))
        .ok_or_else(|| "the chunk's offset runs past the file".to_owned())?;
    if end > size {
        return Err(format!("the chunk runs past the end of {size} bytes"));
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|why| format!("{} could not be read: {why}", path.display()))?;
    let mut bytes = vec![0_u8; length];
    file.read_exact(&mut bytes)
        .map_err(|why| format!("{} could not be read: {why}", path.display()))?;
    Ok(ShareChunk { data: base64::engine::general_purpose::STANDARD.encode(bytes), size })
}

/// Read one block of a cached share file, at most `READ_BLOCK` bytes.
///
/// **Android only**: the page streams a cached share through this command,
/// and every path resolves under the share cache root, so a page that went
/// wrong cannot read the person's home directory. A host build refuses by
/// name.
#[tauri::command]
pub async fn client_share_read(
    app: tauri::AppHandle,
    path: String,
    offset: u64,
    length: u32,
) -> Result<ShareChunk, String> {
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, path, offset, length);
        Err("sharing a file needs the Android app".to_owned())
    }
    #[cfg(target_os = "android")]
    {
        let root = crate::share::share_cache_root(&app)?;
        let path = std::path::PathBuf::from(path);
        // **Resolving and reading a chunk are blocking file work**, so they
        // run on the blocking pool rather than the async reactor.
        tokio::task::spawn_blocking(move || {
            let resolved = crate::share::within(&root, &path)?;
            read_chunk(&resolved, offset, length)
        })
        .await
        .map_err(|why| format!("the share chunk read did not finish: {why}"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_app() -> tauri::AppHandle<tauri::test::MockRuntime> {
        tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("a mock app builds")
            .handle()
            .clone()
    }

    /// **A nil position never reads past the end**: a read stopped one byte
    /// past its budget is how a file that grew past the cap is told from one
    /// that fits.
    #[test]
    fn a_read_stops_one_byte_past_the_budget() {
        struct Endless {
            given: usize,
        }
        impl std::io::Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.given >= 9 {
                    return Err(std::io::Error::other("read past the budget"));
                }
                let count = buf.len().min(9 - self.given);
                buf[..count].fill(b'x');
                self.given += count;
                Ok(count)
            }
        }

        let bytes = read_within(Endless { given: 0 }, 8)
            .expect("the endless reader is asked for one byte past the budget");
        assert_eq!(bytes.len(), 9, "one byte past the budget is the answer");
    }

    #[test]
    fn a_file_past_the_budget_is_refused_before_it_is_read() {
        let cap = MAX_UPLOAD_BYTES;
        assert!(!past_budget(0, 0, Some(cap)), "exactly the cap fits");
        assert!(past_budget(0, 0, Some(cap + 1)), "one byte over is refused");
        assert!(past_budget(0, cap, Some(1)), "the running total counts");
        assert!(!past_budget(0, 0, None), "an unknown size is read within the budget instead");
        assert!(
            past_budget(MAX_UPLOAD_FILES, 0, Some(1)),
            "past the file count is refused whatever its size"
        );
    }

    #[test]
    fn a_chosen_files_name_is_its_own() {
        use tauri_plugin_fs::FilePath;

        assert_eq!(local_name(&FilePath::Path("/tmp/resume.pdf".into())), "resume.pdf");
        let url =
            tauri::Url::parse("content://com.android.providers/document/msf%3A42").expect("a uri");
        assert_eq!(local_name(&FilePath::Url(url)), "msf%3A42");
    }

    /// **The picker reads names and base64 bytes, and refuses past the caps
    /// with an empty answer** rather than sending bytes the server would
    /// refuse.
    #[test]
    fn read_picked_files_reads_names_and_base64_and_refuses_over_cap() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, b"hello").expect("this test's own file");
        let picked = read_picked_files(&mock_app(), vec![tauri_plugin_fs::FilePath::Path(notes)])
            .expect("the chosen file is read");
        assert_eq!(
            picked,
            vec![BrowserFileWire { name: "notes.txt".to_owned(), data: "aGVsbG8=".to_owned() }],
            "the file's own name and base64 bytes",
        );

        // One file more than the cap is answered empty.
        let repeated = dir.path().join("a.bin");
        std::fs::write(&repeated, b"x").expect("this test's own file");
        let many: Vec<_> = (0..=MAX_UPLOAD_FILES)
            .map(|_| tauri_plugin_fs::FilePath::Path(repeated.clone()))
            .collect();
        assert_eq!(
            read_picked_files(&mock_app(), many).expect("answers"),
            Vec::new(),
            "more files than the cap is cancelled",
        );

        // A file past the byte cap is refused from its size alone.
        let big = dir.path().join("big.bin");
        let file = std::fs::File::create(&big).expect("a sparse test file");
        file.set_len(MAX_UPLOAD_BYTES + 1).expect("a sparse length");
        assert_eq!(
            read_picked_files(&mock_app(), vec![tauri_plugin_fs::FilePath::Path(big)])
                .expect("answers"),
            Vec::new(),
            "a file past the byte cap is cancelled",
        );
    }

    /// **A chosen file the shell cannot read cancels the whole selection**
    /// rather than silently dropping that file from the answer: the page
    /// would otherwise receive a partial selection that looks complete. The
    /// line is `info` - the person's own file is not a forge warning.
    #[test]
    fn an_unreadable_chosen_file_cancels_the_selection() {
        use tauri_plugin_log::log::Level;

        let _held = crate::log_capture::capture();
        let dir = tempfile::tempdir().expect("a temp dir");
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, b"hello").expect("this test's own file");
        let gone = dir.path().join("gone.txt");
        let picked = read_picked_files(
            &mock_app(),
            vec![
                tauri_plugin_fs::FilePath::Path(notes),
                tauri_plugin_fs::FilePath::Path(gone),
            ],
        )
        .expect("answers");
        assert_eq!(
            picked,
            Vec::new(),
            "one unreadable file cancels the whole selection rather than returning the rest"
        );
        let lines = crate::log_capture::records();
        let line = lines
            .iter()
            .find(|line| line.message.contains("client_browser_file_unreadable"))
            .expect("the unreadable file is logged");
        assert_eq!(line.level, Level::Info, "the person's own file is not a forge warning");
        assert!(line.message.contains("gone.txt"), "the line names the file");
    }

    /// **A cancel answers the pending ask empty**, and a second ask raised
    /// while the panel is open supersedes the first: the first resolves
    /// empty and the open panel's answer follows the newest id.
    #[tokio::test]
    async fn a_cancel_answers_empty_and_a_second_ask_takes_the_panel() {
        let picker = Picker::new();

        let (first, opening) = picker.begin(1);
        assert!(opening, "the first ask opens the panel");
        answer_pending(&picker, Vec::new());
        assert_eq!(first.await.expect("the ask answers"), Vec::<BrowserFileWire>::new());

        let (earlier, opening) = picker.begin(4);
        assert!(opening, "a new panel opens once the last one answered");
        let (latest, opening) = picker.begin(9);
        assert!(!opening, "a second ask while one is open does not open another panel");
        assert_eq!(
            earlier.await.expect("the superseded ask answers"),
            Vec::<BrowserFileWire>::new(),
            "the superseded ask answers empty",
        );
        let files =
            vec![BrowserFileWire { name: "cv.pdf".to_owned(), data: "aGVsbG8=".to_owned() }];
        answer_pending(&picker, files.clone());
        assert_eq!(latest.await.expect("the newest ask answers"), files);
    }

    /// **A finish racing a new ask cannot cross-deliver selections**: the
    /// panel's answer goes to the ask it belongs to, never to an ask a
    /// concurrent begin has just installed under a still-open panel, and the
    /// opened state agrees with which ask took the answer.
    #[test]
    fn a_finish_racing_a_begin_never_cross_delivers() {
        use std::sync::Barrier;

        for _ in 0..500 {
            let picker = Arc::new(Picker::new());
            let (first, opening) = picker.begin(1);
            assert!(opening, "the first ask opens the panel");
            let files =
                vec![BrowserFileWire { name: "cv.pdf".to_owned(), data: "aGVsbG8=".to_owned() }];
            let barrier = Arc::new(Barrier::new(2));
            let finish_picker = Arc::clone(&picker);
            let finish_barrier = Arc::clone(&barrier);
            let finish_files = files.clone();
            let finish = std::thread::spawn(move || {
                finish_barrier.wait();
                answer_pending(&finish_picker, finish_files);
            });
            let begin_picker = Arc::clone(&picker);
            let begin_barrier = Arc::clone(&barrier);
            let begin = std::thread::spawn(move || {
                begin_barrier.wait();
                begin_picker.begin(2)
            });
            finish.join().expect("the finishing thread joins");
            let (mut second, opening_second) = begin.join().expect("the beginning thread joins");
            if opening_second {
                assert_eq!(
                    first.blocking_recv().expect("the first ask answers"),
                    files,
                    "a finish before the next ask answered the ask that held the panel",
                );
                assert!(
                    matches!(
                        second.try_recv(),
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                    ),
                    "the next ask opened its own panel, so the finished panel did not answer it",
                );
            } else {
                assert_eq!(
                    first.blocking_recv().expect("the first ask answers"),
                    Vec::<BrowserFileWire>::new(),
                    "the superseded ask answers empty",
                );
                assert_eq!(
                    second.blocking_recv().expect("the newest ask answers"),
                    files,
                    "the open panel answers the newest ask with its selection",
                );
            }
        }
    }

    /// **The look driver's pick closes the panel**: the next ask opens a
    /// panel of its own rather than believing one is still open.
    #[test]
    fn resolve_picker_leaves_the_panel_closed_for_the_next_ask() {
        let app = mock_app();
        let picker = Arc::new(Picker::new());
        tauri::Manager::manage(&app, Arc::clone(&picker));
        let (receiver, opening) = picker.begin(3);
        assert!(opening, "the first ask opens the panel");
        resolve_picker(&app, 3, Vec::new()).expect("the matching pending ask is answered");
        assert_eq!(receiver.blocking_recv().expect("answers"), Vec::<BrowserFileWire>::new());
        let (_next, opening) = picker.begin(4);
        assert!(opening, "the closed panel lets the next ask open one");
    }

    /// **The look driver's pick resolves the matching pending ask and
    /// refuses one no ask names.**
    #[test]
    fn resolve_picker_answers_only_the_matching_id() {
        let app = mock_app();
        let picker = Arc::new(Picker::new());
        tauri::Manager::manage(&app, Arc::clone(&picker));
        let (receiver, _) = picker.begin(7);
        assert!(
            resolve_picker(&app, 8, Vec::new()).is_err(),
            "no pending ask names id 8, so it is refused",
        );
        resolve_picker(&app, 7, Vec::new()).expect("the matching pending ask is answered");
        assert_eq!(receiver.blocking_recv().expect("answers"), Vec::new());
    }

    /// **A dropped offer is not a failed save.** The alert's title says
    /// which it is: an offer the backlog dropped never reached a save door,
    /// and a write that failed keeps the words a person already knows.
    #[test]
    fn a_dropped_download_does_not_claim_a_failed_save() {
        assert_eq!(
            refusal_title(true, Some(1)),
            "a download was dropped before it was read",
            "the dropped offer's own title",
        );
        assert_eq!(
            refusal_title(true, Some(3)),
            "downloads were dropped before they were read",
            "a counted loss is not titled as one loss",
        );
        assert_eq!(
            refusal_title(true, None),
            "a download was dropped before it was read",
            "an older server's drop keeps the title it always had",
        );
        assert_eq!(
            refusal_title(false, None),
            "the download was not saved",
            "and a genuine save failure keeps the words it had",
        );
    }

    #[test]
    fn a_drop_has_its_own_event_name() {
        assert_eq!(download_event(true), "client_browser_download_dropped");
        assert_eq!(download_event(false), "client_browser_download_refused");
    }

    /// **The download's plan is decided before the dialog opens**: an error
    /// is refused with its title, undecodable bytes say they did not arrive
    /// intact, a dropped offer keeps its plural title, and valid data
    /// becomes the bytes to write.
    #[test]
    fn save_plan_refuses_errors_and_decodes_valid_data() {
        let refused = save_plan(Some("the server refused it".to_owned()), None, false, None);
        assert_eq!(
            refused,
            SavePlan::Refuse {
                title: "the download was not saved",
                why: "the server refused it".to_owned(),
                event: "client_browser_download_refused",
            },
        );
        let dropped = save_plan(Some("the backlog dropped it".to_owned()), None, true, Some(3));
        assert_eq!(
            dropped,
            SavePlan::Refuse {
                title: "downloads were dropped before they were read",
                why: "the backlog dropped it".to_owned(),
                event: "client_browser_download_dropped",
            },
        );
        let corrupt = save_plan(None, Some("not base64!!".to_owned()), false, None);
        assert!(
            matches!(
                &corrupt,
                SavePlan::Refuse { title, why, .. }
                    if *title == "the download was not saved"
                        && why.starts_with("the download's bytes did not arrive intact: ")
            ),
            "undecodable bytes are refused in their own words: {corrupt:?}",
        );
        assert_eq!(
            save_plan(None, Some("aGVsbG8=".to_owned()), false, None),
            SavePlan::Write(b"hello".to_vec()),
            "valid base64 becomes the bytes to write",
        );
        assert_eq!(save_plan(None, None, false, None), SavePlan::Nothing);
        assert_eq!(
            save_failure(&"disk full"),
            "the file could not be saved: disk full",
            "a write failure is said in the same sentence",
        );
    }

    /// **A chunk's base64 and size math**: the bytes at the offset, and the
    /// whole file's size the page checks its copy against.
    #[test]
    fn read_chunk_encodes_the_slice_and_names_the_size() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("photo.bin");
        std::fs::write(&path, b"hello world").expect("this test's own file");
        let chunk = read_chunk(&path, 6, 5).expect("a chunk inside the file");
        assert_eq!(chunk.data, "d29ybGQ=", "the bytes at the offset, base64");
        assert_eq!(chunk.size, 11, "the whole file's size");

        assert!(
            read_chunk(&path, 8, 5).is_err(),
            "a chunk past the end is refused rather than short-read",
        );
        let wide = dir.path().join("wide.bin");
        let wide_len = crate::share::CHUNK + 1;
        std::fs::write(&wide, vec![7_u8; wide_len]).expect("this test's own file");
        let block = read_chunk(&wide, 0, u32::try_from(wide_len).unwrap_or(u32::MAX))
            .expect("a read block may cross the 64 KiB frame size");
        assert_eq!(block.size, wide_len as u64, "the whole file's size");
        assert!(
            read_chunk(&path, 0, u32::try_from(crate::share::READ_BLOCK + 1).unwrap_or(u32::MAX))
                .is_err(),
            "a read longer than the cap is refused",
        );
    }

    /// **A page names cached copies, not any file on the machine.** A path
    /// outside the share cache resolves outside the root and is refused.
    #[test]
    fn a_path_outside_the_share_cache_is_refused() {
        let root = tempfile::tempdir().expect("a temp dir");
        let inside = root.path().join("photo.jpg");
        std::fs::write(&inside, b"x").expect("this test's own file");
        assert!(crate::share::within(root.path(), &inside).is_ok(), "the copy is inside the root");

        let outside = tempfile::NamedTempFile::new().expect("a file elsewhere");
        let why = crate::share::within(root.path(), outside.path()).expect_err("outside the root");
        assert!(why.contains("outside the share cache"), "{why}");
    }
}
