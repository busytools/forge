//! The file family's tests: the moved Write, Edit and NotebookEdit
//! behaviour against a mock host, the shared helpers and the seam's gate
//! contract.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::paths::{
    folded_path_component, is_device_path, is_unc_path, is_wsl_unc, node_et_spelling,
    normalized_path_components, plain_path_component,
};
use super::*;

pub(crate) struct MockHost {
    cwd: PathBuf,
    reads: HashMap<PathBuf, ReadEntryView>,
    seeded: HashSet<PathBuf>,
    read_guard: bool,
    permission_auto: bool,
    early_refusal_gate: Option<FileGate>,
    write_gate: Option<FileGate>,
    read_gate: Option<FileGate>,
    search_gate_answer: Option<FileGate>,
    denied_reads: HashSet<PathBuf>,
    search_gate_calls: std::sync::Mutex<Vec<(String, String, PathBuf)>>,
    record_writes: Vec<(PathBuf, Option<String>)>,
    env: HashMap<String, String>,
    token_cap: f64,
    dedup_killswitch: bool,
    read_notices: std::sync::Mutex<Vec<(String, String)>>,
    conditional_rules: std::sync::Mutex<Vec<PathBuf>>,
    nested_memories: std::sync::Mutex<Vec<PathBuf>>,
    processed_image: Option<ImageProcessing>,
    image_limits: ImageLimits,
    max_base64_size: usize,
}

impl MockHost {
    fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            reads: HashMap::new(),
            seeded: HashSet::new(),
            read_guard: true,
            permission_auto: true,
            early_refusal_gate: None,
            write_gate: None,
            read_gate: None,
            search_gate_answer: None,
            denied_reads: HashSet::new(),
            search_gate_calls: std::sync::Mutex::new(Vec::new()),
            record_writes: Vec::new(),
            env: HashMap::new(),
            token_cap: 25_000.0,
            dedup_killswitch: false,
            read_notices: std::sync::Mutex::new(Vec::new()),
            conditional_rules: std::sync::Mutex::new(Vec::new()),
            nested_memories: std::sync::Mutex::new(Vec::new()),
            processed_image: None,
            image_limits: ImageLimits { max_width: 1568, max_height: 1568 },
            max_base64_size: 5_000_000,
        }
    }

    /// Sets the answer the search gate returns; the default is `Allow`.
    pub(crate) fn set_search_gate(&mut self, gate: FileGate) {
        self.search_gate_answer = Some(gate);
    }

    /// Sets one environment value the host reports.
    pub(crate) fn set_env(&mut self, name: &str, value: &str) {
        self.env.insert(name.to_owned(), value.to_owned());
    }

    /// Clears one environment value the host reports.
    pub(crate) fn clear_env(&mut self, name: &str) {
        self.env.remove(name);
    }

    /// Marks a path a Read deny rule covers, for the Grep walk filter.
    pub(crate) fn deny_read(&mut self, path: &Path) {
        self.denied_reads.insert(path.to_path_buf());
    }

    /// The `(tool, pattern, root)` arguments the search gate received.
    pub(crate) fn search_gate_calls(&self) -> Vec<(String, String, PathBuf)> {
        self.search_gate_calls.lock().map(|calls| calls.clone()).unwrap_or_default()
    }
}

impl FileHost for MockHost {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn read_entry(&self, path: &Path) -> Option<ReadEntryView> {
        self.reads.get(path).cloned()
    }

    fn seeded_context(&self, path: &Path) -> bool {
        self.seeded.contains(path)
    }

    fn permission_auto_allows(&self, _path: &Path) -> bool {
        self.permission_auto
    }

    fn write_guard_applies(&self, _path: &Path) -> bool {
        self.read_guard
    }

    fn read_deny_matches(&self, path: &Path) -> bool {
        self.denied_reads.contains(path)
    }

    fn gate_read(
        &self,
        _raw: &Value,
        _resolved: &Path,
        _lexical: &Path,
        _shown: &str,
        _tool: &'static str,
    ) -> FileGate {
        self.read_gate.clone().unwrap_or(FileGate::Allow)
    }

    fn gate_write(
        &self,
        _input: &Value,
        _tool: &'static str,
        _raw: &str,
        _resolved: &Path,
        _shown: &str,
    ) -> FileGate {
        self.write_gate.clone().unwrap_or(FileGate::Allow)
    }

    fn early_refusal(
        &self,
        _input: &Value,
        _tool: &'static str,
        _resolved: &Path,
        _shown: &str,
    ) -> FileGate {
        self.early_refusal_gate.clone().unwrap_or(FileGate::Allow)
    }

    fn search_gate(
        &self,
        tool: &'static str,
        _input: &Value,
        pattern: &str,
        root: &Path,
    ) -> FileGate {
        if let Ok(mut calls) = self.search_gate_calls.lock() {
            calls.push((tool.to_owned(), pattern.to_owned(), root.to_path_buf()));
        }
        self.search_gate_answer.clone().unwrap_or(FileGate::Allow)
    }

    fn queue_conditional_rules(&self, file: &Path) {
        if let Ok(mut rules) = self.conditional_rules.lock() {
            rules.push(file.to_path_buf());
        }
    }

    fn queue_nested_memories(&self, file: &Path) {
        if let Ok(mut memories) = self.nested_memories.lock() {
            memories.push(file.to_path_buf());
        }
    }

    fn push_read_notice(&self, tool_use_id: &str, notice: String) {
        if let Ok(mut notices) = self.read_notices.lock() {
            notices.push((tool_use_id.to_owned(), notice));
        }
    }

    fn read_token_cap(&self) -> f64 {
        self.token_cap
    }

    fn read_dedup_killswitch(&self) -> bool {
        self.dedup_killswitch
    }

    fn env_value(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }

    fn env_number(&self, name: &str) -> Option<f64> {
        self.env.get(name).and_then(|value| value.trim().parse().ok())
    }

    fn process_image(&self, _bytes: &[u8]) -> ImageProcessing {
        self.processed_image
            .clone()
            .unwrap_or_else(|| ImageProcessing::Failed("unused in the file seam tests".to_owned()))
    }

    fn image_limits(&self) -> ImageLimits {
        self.image_limits.clone()
    }

    fn max_base64_size(&self) -> usize {
        self.max_base64_size
    }

    fn tool_results_dir(&self) -> Option<PathBuf> {
        None
    }

    fn snapshot_path(&self) -> Option<std::ffi::OsString> {
        None
    }

    fn resolve_program(
        &self,
        program: &str,
        _path: Option<&std::ffi::OsStr>,
        _working: Option<&Path>,
    ) -> std::io::Result<PathBuf> {
        Ok(PathBuf::from(program))
    }

    fn apply_unscrubbed(&self, _command: &mut std::process::Command) {}

    fn json_to_string(&self, value: &Value) -> String {
        serde_json::to_string(value).unwrap_or_default()
    }

    fn parse_json_lenient(&self, text: &str) -> Option<Value> {
        serde_json::from_str(text).ok()
    }

    fn json_parse_error(&self, _body: &str, error: &serde_json::Error) -> String {
        if error.is_eof() {
            "Unexpected EOF".to_owned()
        } else {
            "Unable to parse JSON string".to_owned()
        }
    }
}

impl FileState for MockHost {
    fn read_entry_touched(&mut self, path: &Path) -> Option<ReadEntryView> {
        self.reads.get(path).cloned()
    }

    fn store_read(&mut self, path: &Path, record: ReadRecord) {
        let content_hash =
            record.content.as_deref().map(|content| content_hash(&normalize_read_content(content)));
        self.reads.insert(
            path.to_path_buf(),
            ReadEntryView {
                mtime: record.mtime,
                offset: record.offset,
                limit: record.limit,
                content: record.content,
                content_hash,
                is_partial: record.is_partial,
            },
        );
        self.seeded.remove(path);
    }

    fn record_write(&mut self, path: &Path, content: Option<&str>) {
        let mtime = std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        // The connector's implementation hashes the written bytes directly,
        // so the content escape matches without a read-back.
        let content_hash = content.map(|content| content_hash(&normalize_read_content(content)));
        self.reads.insert(
            path.to_path_buf(),
            ReadEntryView {
                mtime,
                offset: None,
                limit: None,
                content: None,
                content_hash,
                is_partial: false,
            },
        );
        self.record_writes.push((path.to_path_buf(), content.map(str::to_owned)));
        self.seeded.remove(path);
    }
}

pub(crate) fn sandbox(name: &str) -> TempDir {
    tempfile::Builder::new().prefix(&format!("forge-file-{name}-")).tempdir().expect("sandbox")
}

pub(crate) fn mock_host(cwd: &Path) -> MockHost {
    MockHost::new(cwd)
}

fn execute_named(host: &mut MockHost, name: &str, input: &Value) -> FileOutcome {
    match name {
        "Write" => write::exec(input, None, host),
        "Edit" => edit::execute(input, host),
        "NotebookEdit" => notebook::execute(input, host),
        other => panic!("unexpected tool {other}"),
    }
}

/// Seeds a whole-file read entry the way a successful Read leaves it.
fn seed_read(host: &mut MockHost, root: &Path, file: &str) {
    let resolved = resolve_path(file, root);
    let content =
        std::fs::read(&resolved).map(|bytes| decode_file_bytes(&bytes).0).unwrap_or_default();
    let mtime = std::fs::metadata(&resolved)
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    host.store_read(
        &resolved,
        ReadRecord { mtime, offset: None, limit: None, content: Some(content), is_partial: false },
    );
}

pub(crate) fn set_modified(path: &Path, modified: SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).truncate(false).open(path).expect("open");
    file.set_modified(modified).expect("mtime");
}

/// Releases a reader blocked on a FIFO after a test's timeout, so a guard
/// regression does not leave the thread behind.
fn release_fifo_reader(path: &Path) {
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(path);
}

fn make_fifo(path: &Path) {
    let status = std::process::Command::new("mkfifo").arg(path).status().expect("mkfifo");
    assert!(status.success(), "mkfifo failed");
}

/// Restores a mode on drop, so an assertion failure cannot leave a
/// sandbox read-only for the rest of the run.
pub(crate) struct ModeRestore {
    path: PathBuf,
    mode: u32,
}

impl ModeRestore {
    pub(crate) fn new(path: impl Into<PathBuf>, mode: u32) -> Self {
        Self { path: path.into(), mode }
    }
}

impl Drop for ModeRestore {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
    }
}

/// A parent directory that refuses new entries but stays searchable.
fn read_only_parent(root: &Path, name: &str) -> PathBuf {
    let parent = root.join(name);
    std::fs::create_dir(&parent).expect("parent");
    let mut permissions = std::fs::metadata(&parent).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o500);
    std::fs::set_permissions(&parent, permissions).expect("chmod");
    parent
}

fn notebook() -> Value {
    json!({
        "cells": [
            {
                "cell_type": "code",
                "execution_count": 1,
                "id": "cell-a",
                "metadata": {},
                "outputs": [{"name": "stdout", "output_type": "stream", "text": ["hello\n"]}],
                "source": ["print('hello')\n"],
            },
            {
                "cell_type": "markdown",
                "id": "cell-b",
                "metadata": {},
                "source": ["# Title\n"],
            },
        ],
        "metadata": {"language_info": {"name": "python"}},
        "nbformat": 4,
        "nbformat_minor": 5,
    })
}

// ---------------------------------------------------------------------------
// Tool advertisements
// ---------------------------------------------------------------------------

#[test]
fn the_write_edit_and_notebook_schemas_pin_their_names_and_fields() {
    let write_tool = write::tool();
    assert_eq!(write_tool.name, "Write");
    assert_eq!(
        write_tool.description,
        "Writes a file to the local filesystem, overwriting if one exists.\n\nWhen to use: creating a new file, or fully replacing one you've already Read. Overwriting an existing file you haven't Read will fail. For partial changes, use Edit instead."
    );
    assert_eq!(write_tool.input_schema["required"], json!(["file_path", "content"]));
    assert_eq!(write_tool.input_schema["additionalProperties"], json!(false));
    assert_eq!(write_tool.input_schema["properties"]["file_path"]["type"], json!("string"));

    let edit_tool = edit::tool();
    assert_eq!(edit_tool.name, "Edit");
    assert_eq!(
        edit_tool.description,
        "Performs exact string replacement in a file.\n\n- You must Read the file in this conversation before editing, or the call will fail.\n- `old_string` must match the file exactly, including indentation, and be unique \u{2014} the edit fails otherwise. Strip the Read line prefix (line number + tab) before matching.\n- `replace_all: true` replaces every occurrence instead."
    );
    assert_eq!(
        edit_tool.input_schema["required"],
        json!(["file_path", "old_string", "new_string"])
    );
    assert_eq!(edit_tool.input_schema["properties"]["replace_all"]["default"], json!(false));
    assert_eq!(edit_tool.input_schema["properties"]["replace_all"]["type"], json!("boolean"));

    let notebook_tool = notebook::tool();
    assert_eq!(notebook_tool.name, "NotebookEdit");
    assert_eq!(
        notebook_tool.description,
        "Replaces, inserts, or deletes a single cell in a Jupyter notebook (.ipynb file).\n\nUsage:\n- You must use the Read tool on the notebook in this conversation before editing \u{2014} this tool will fail otherwise.\n- `notebook_path` must be an absolute path.\n- `cell_id` is the `id` attribute shown in the Read tool's `<cell id=\"...\">` output. It is required for `replace` and `delete`.\n- `edit_mode` defaults to `replace`. Use `insert` to add a new cell after the cell with the given `cell_id` (or at the beginning of the notebook if `cell_id` is omitted) \u{2014} `cell_type` is required when inserting. Use `delete` to remove the cell."
    );
    assert_eq!(notebook_tool.input_schema["required"], json!(["notebook_path", "new_source"]));
    assert_eq!(
        notebook_tool.input_schema["properties"]["edit_mode"]["enum"],
        json!(["replace", "insert", "delete"])
    );
    assert_eq!(
        notebook_tool.input_schema["properties"]["cell_type"]["enum"],
        json!(["code", "markdown"])
    );
    assert_eq!(notebook_tool.input_schema["additionalProperties"], json!(false));
}

// ---------------------------------------------------------------------------
// The seam's gate contract
// ---------------------------------------------------------------------------

#[test]
fn a_gate_allow_continues_and_records_the_write() {
    let root = sandbox("gate-allow");
    let mut host = mock_host(root.path());
    let outcome =
        write::exec(&json!({"file_path": "note.txt", "content": "hello\n"}), None, &mut host);
    let FileOutcome::Answered(result) = outcome else {
        panic!("the allowed write answers: {outcome:?}");
    };
    assert_eq!(
        result.content,
        json!(
            "File created successfully at: note.txt (file state is current in your context \u{2014} no need to Read it back)"
        )
    );
    assert_eq!(std::fs::read_to_string(root.path().join("note.txt")).expect("written"), "hello\n");
    assert_eq!(host.record_writes.len(), 1);
    let (recorded, content) = &host.record_writes[0];
    assert_eq!(recorded, &resolve_path("note.txt", root.path()));
    assert_eq!(content.as_deref(), Some("hello\n"));
    assert!(
        host.reads
            .get(&resolve_path("note.txt", root.path()))
            .is_some_and(|entry| entry.content_hash.is_some()),
        "the connector's record_write stores the content hash"
    );
}

#[test]
fn an_early_refusal_stop_returns_the_gate_outcome() {
    let root = sandbox("early-stop");
    let mut host = mock_host(root.path());
    host.early_refusal_gate = Some(FileGate::Stop(FileStop::DeniedHard {
        message: "<tool_use_error>denied by settings</tool_use_error>".to_owned(),
    }));
    let outcome =
        write::exec(&json!({"file_path": "note.txt", "content": "hello\n"}), None, &mut host);
    assert_eq!(
        outcome,
        FileOutcome::Gate(FileStop::DeniedHard {
            message: "<tool_use_error>denied by settings</tool_use_error>".to_owned(),
        })
    );
    assert!(!root.path().join("note.txt").exists());
    assert!(host.record_writes.is_empty());
}

#[test]
fn a_write_gate_stop_returns_the_permission_ask_unchanged() {
    let root = sandbox("write-stop");
    let ask = FilePermissionAsk {
        tool_name: "Write".to_owned(),
        input: json!({"file_path": "note.txt", "content": "hello\n"}),
        message: Some("Forge requested permissions to write to note.txt".to_owned()),
        description: Some("note.txt".to_owned()),
        suggestions: vec![json!({"type": "addRules"})],
        omit_suggestions: false,
        reason: Some(("mode", String::new())),
        blocked_path: None,
        requires_user_interaction: false,
        suppress_always_allow_rule: false,
        matched_ask_rule: None,
    };
    let mut host = mock_host(root.path());
    host.write_gate = Some(FileGate::Stop(FileStop::NeedsPermission(ask.clone())));
    let outcome =
        write::exec(&json!({"file_path": "note.txt", "content": "hello\n"}), None, &mut host);
    assert_eq!(outcome, FileOutcome::Gate(FileStop::NeedsPermission(ask)));
    assert!(!root.path().join("note.txt").exists());

    host.write_gate = Some(FileGate::Stop(FileStop::NeedsClassifier));
    let outcome = edit::execute(
        &json!({"file_path": "note.txt", "old_string": "", "new_string": "hello\n"}),
        &mut host,
    );
    assert_eq!(outcome, FileOutcome::Gate(FileStop::NeedsClassifier));
    assert!(!root.path().join("note.txt").exists());

    let mut host = mock_host(root.path());
    host.write_gate = Some(FileGate::Stop(FileStop::Denied {
        message: "denied".to_owned(),
        reason: None,
        non_execution_kind: "user-rejected",
    }));
    std::fs::write(
        root.path().join("book.ipynb"),
        serde_json::to_string_pretty(&notebook()).expect("notebook"),
    )
    .expect("book");
    seed_read(&mut host, root.path(), "book.ipynb");
    let outcome = notebook::execute(
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-a", "new_source": "x"}),
        &mut host,
    );
    assert_eq!(
        outcome,
        FileOutcome::Gate(FileStop::Denied {
            message: "denied".to_owned(),
            reason: None,
            non_execution_kind: "user-rejected",
        })
    );
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

#[test]
fn a_parent_creation_failure_names_the_first_missing_ancestor() {
    use std::os::unix::fs::PermissionsExt;
    let root = sandbox("mkdir-first");
    let read_only = root.path().join("ro");
    std::fs::create_dir(&read_only).expect("ro");
    let _restore = ModeRestore::new(&read_only, 0o755);
    std::fs::set_permissions(&read_only, std::fs::Permissions::from_mode(0o555))
        .expect("read-only");
    let (_, failed) = create_parents(&read_only.join("a/b/c"))
        .expect_err("a read-only ancestor refuses the chain");
    assert_eq!(failed, read_only.join("a"), "the first missing ancestor is named");
    let created = root.path().join("x/y/z");
    create_parents(&created).expect("writable chain");
    assert!(created.is_dir());
}

#[test]
fn node_errors_use_the_uv_vocabulary() {
    let too_large = std::io::Error::from_raw_os_error(libc::EFBIG);
    assert_eq!(node_error(&too_large, "write", "/tmp/x"), "EFBIG: file too large, write '/tmp/x'");
    assert_eq!(node_error_no_path(&too_large, "write"), "EFBIG: file too large, write");
    let full = std::io::Error::from_raw_os_error(libc::ENOSPC);
    assert_eq!(node_error_no_path(&full, "write"), "ENOSPC: no space left on device, write");
}

#[test]
fn the_measured_patch_counts_count_only_changed_lines() {
    let patch = json!([{
        "lines": [" context", "-old", "+new", " context two"],
    }]);
    assert_eq!(patch_counts(&patch), (1, 1));
    assert_eq!(patch_counts(&json!([])), (0, 0));
}

#[test]
fn replace_all_replaces_every_occurrence() {
    assert_eq!(edit::apply_replacement("a a a", "a", "b", true), "b b b");
    assert_eq!(edit::apply_replacement("a a a", "a", "b", false), "b a a");
}

#[test]
fn the_measured_tab_conversion_touches_leading_tabs_only() {
    assert_eq!(
        convert_tabs("\tx\n\t\ty\nz\tw"),
        "  x\n    y\nz\tw",
        "two spaces per leading tab, an interior tab untouched"
    );
}

#[test]
fn a_plus_or_overflow_cell_index_is_not_an_index() {
    assert_eq!(notebook::cell_index_fallback("cell-1"), Some(1.0));
    assert_eq!(notebook::cell_index_fallback("cell-01"), Some(1.0));
    assert_eq!(notebook::cell_index_fallback("cell-+1"), None);
    assert_eq!(notebook::cell_index_fallback("cell-"), None);
    assert_eq!(notebook::cell_index_fallback("cell-abc"), None);
    assert_eq!(notebook::cell_index_fallback("x-1"), None);
    assert_eq!(
        notebook::cell_index_fallback("cell-18446744073709551616"),
        Some(18_446_744_073_709_551_616.0)
    );
}

#[test]
fn the_atomic_write_verifier_reports_a_short_file() {
    let root = sandbox("atomic-verify");
    let path = root.path().join("short.bin");
    std::fs::write(&path, "abc").expect("short");
    let error = verify_write_size(&path, 5).expect_err("the short file fails");
    assert!(error.to_string().starts_with("Write verification failed: "), "{error}");
    assert!(error.to_string().contains("is 3 bytes on disk, expected 5"));
}

#[test]
fn the_atomic_fallback_sets_follow_the_reference() {
    assert!(rename_fallback(Some(18)));
    assert!(rename_fallback(Some(1)));
    assert!(!rename_fallback(Some(13)), "EACCES at rename is not a fallback");
    assert!(temp_fallback(Some(13), true), "EACCES with a target falls back");
    assert!(!temp_fallback(Some(13), false), "EACCES with no target does not");
    assert!(!temp_fallback(Some(18), true), "EXDEV at the temp does not fall back");
    assert!(!temp_fallback(Some(1), true), "EPERM at the temp does not fall back");
}

#[test]
fn the_atomic_write_preserves_an_existing_mode() {
    use std::os::unix::fs::PermissionsExt;
    let root = sandbox("atomic-mode");
    let path = root.path().join("f.txt");
    std::fs::write(&path, "old\n").expect("file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
    atomic_write(&path, b"new\n").expect("atomic write");
    let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the existing mode survives the rename");
    assert_eq!(std::fs::read_to_string(&path).expect("content"), "new\n");
}

#[test]
fn the_config_writer_replaces_an_existing_store() {
    let root = sandbox("config-writer");
    let path = root.path().join("config.json");
    std::fs::write(&path, "old\n").expect("old");
    write_config_file(&path, b"new\n").expect("config write");
    assert_eq!(std::fs::read_to_string(&path).expect("content"), "new\n");
}

#[cfg(unix)]
#[test]
fn the_config_writer_mode_applies_to_a_new_store() {
    use std::os::unix::fs::PermissionsExt;
    let root = sandbox("config-writer-mode");
    let path = root.path().join("config.json");
    write_config_file_mode(&path, b"{}\n", Some(0o600)).expect("config write");
    let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(std::fs::read_to_string(&path).expect("content"), "{}\n");
}

#[cfg(unix)]
#[test]
fn the_config_writer_follows_a_symlinked_store() {
    use std::os::unix::fs::symlink;
    let root = sandbox("config-writer-symlink");
    let target = root.path().join("real.json");
    std::fs::write(&target, "old\n").expect("target");
    let link = root.path().join("config.json");
    symlink(&target, &link).expect("symlink");
    write_config_file(&link, b"new\n").expect("config write");
    assert_eq!(std::fs::read_to_string(&target).expect("target content"), "new\n");
    assert!(std::fs::symlink_metadata(&link).expect("link meta").file_type().is_symlink());
}

#[test]
fn an_eacces_rename_falls_back_to_an_in_place_write() {
    use std::os::unix::fs::PermissionsExt;
    let root = sandbox("eacces-fallback");
    let path = root.path().join("f.txt");
    std::fs::write(&path, "old\n").expect("file");
    let mut permissions = std::fs::metadata(&path).expect("meta").permissions();
    permissions.set_mode(0o666);
    std::fs::set_permissions(&path, permissions).expect("file mode");
    let mut dir_permissions = std::fs::metadata(root.path()).expect("meta").permissions();
    dir_permissions.set_mode(0o555);
    std::fs::set_permissions(root.path(), dir_permissions).expect("dir mode");
    let _restore_dir = ModeRestore::new(root.path(), 0o755);
    let result = atomic_write(&path, b"new\n");
    assert!(result.is_ok(), "the in-place fallback writes: {result:?}");
    assert_eq!(std::fs::read_to_string(&path).expect("written"), "new\n");
}

#[test]
fn double_escaped_unicode_is_repaired_but_paths_and_controls_are_not() {
    assert_eq!(
        edit::repair_escapes_in_string("a\\u2019b"),
        "a\u{2019}b",
        "a double-escaped quote becomes the character"
    );
    assert_eq!(
        edit::repair_escapes_in_string("\\uD83D\\uDE00"),
        "\u{1f600}",
        "a surrogate pair becomes one character"
    );
    assert_eq!(edit::repair_escapes_in_string("\\u0001"), "\\u0001", "a control escape stays");
    assert_eq!(
        edit::repair_escapes_in_string("C:\\Users\\x"),
        "C:\\Users\\x",
        "a Windows drive path stays"
    );
    assert_eq!(
        edit::repair_escapes_in_string("\\\\server\\share\\"),
        "\\\\server\\share\\",
        "a UNC path stays"
    );
    assert_eq!(
        edit::repair_escapes_in_string("\\\\u2019"),
        "\\\\u2019",
        "an escaped backslash before the escape stays"
    );
    let repaired = edit::repair_double_escaped_unicode(&json!({
        "file_path": "a",
        "content": "it\\u2019s here",
    }));
    assert_eq!(repaired["content"], "it\u{2019}s here");
}

#[test]
fn the_env_boolean_helper_matches_the_reference_spellings() {
    for spelling in ["1", "true", "TRUE", " yes ", "on", "\u{feff}true"] {
        assert!(js_boolean_string(spelling), "{spelling:?} is true");
    }
    for spelling in ["", "0", "false", "no", "off", "y", "true please"] {
        assert!(!js_boolean_string(spelling), "{spelling:?} is not true");
    }
}

#[test]
fn the_automount_read_predicates_follow_the_measured_shapes() {
    for path in [
        "/net",
        "/net/probe",
        "/net/probe/file.txt",
        "/NET/probe",
        "/net/./probe/file.txt",
        "/net//probe/file.txt",
        "/net/probe/../file.txt",
        "/Network/Servers/host/share/file.txt",
        "/net/host/x",
        "/tmp/../net/host/x",
        "/net/a/../host",
    ] {
        assert!(
            automount_hosts_path(path) || net_root_path(path),
            "{path} is an automount hosts path"
        );
    }
    for path in ["/Network", "/Network/probe", "/Network/Servers", "/network/probe", "/Network/x"] {
        assert!(
            network_browse_path(path) && !automount_hosts_path(path) && !net_root_path(path),
            "{path} is the browse surface"
        );
    }
    for path in [
        "/net5/probe",
        "/private/net/probe",
        "/home/probe/file.txt",
        "/server/share/file.txt",
        "/tmp",
    ] {
        assert!(
            !automount_hosts_path(path) && !net_root_path(path) && !network_browse_path(path),
            "{path} is not a network automount path"
        );
    }
    assert!(automount_hosts_path("/net/host/x"));
    assert!(!automount_hosts_path("net/foo"), "a relative path never matches");
    assert!(net_root_path("/net"));
    assert!(!net_root_path("/net/host"));
    assert!(net_root_path("/net/a/.."), "dot segments normalize before the root check");
    assert!(network_browse_path("/Network/x"));
    assert!(!network_browse_path("/net/x"));
    assert!(network_browse_path("/foo/../Network/x"));
    assert_eq!(normalized_path_components("/net/a/../host"), vec!["net", "host"]);
}

#[test]
fn the_host_fold_strips_invisible_formatting_characters_but_the_plain_fold_does_not() {
    assert_eq!(folded_path_component("\u{200c}Net"), "net");
    assert_eq!(plain_path_component("\u{200c}Net"), "\u{200c}net");
    assert_eq!(folded_path_component("NET"), "net");
    assert_eq!(plain_path_component("NET"), "net");
    assert_eq!(folded_path_component("\u{017f}et"), "set");
    assert_eq!(plain_path_component("\u{017f}et"), "\u{017f}et");
    assert!(automount_hosts_path("/\u{200c}net/host"));
    assert!(!net_root_path("/\u{200c}net"));
}

#[test]
fn the_unc_device_and_wsl_predicates_cover_the_measured_shapes() {
    for path in ["//server/share", "\\\\server\\share", "/\\server/share"] {
        assert!(is_unc_path(path), "{path} is a UNC path");
        assert!(!is_wsl_unc(path), "{path} is not WSL");
    }
    for path in ["//wsl$/host", "\\\\wsl$\\host", "//wsl.localhost/host"] {
        assert!(is_unc_path(path), "{path} is a UNC path");
        assert!(is_wsl_unc(path), "{path} is a WSL UNC path");
    }
    for path in ["//wsl$/", "//wsl$", "//wsl$/./share"] {
        assert!(!is_wsl_unc(path), "{path} carries no WSL host");
    }
    for path in ["/??/foo", "\\??\\foo", "/foo/../??/bar"] {
        assert!(is_device_path(path), "{path} is a device path");
        assert!(is_unc_path(path), "a device path is UNC-shaped");
    }
    for path in ["/?/foo", "/foo/??/bar", "??/foo"] {
        assert!(!is_device_path(path), "{path} is not a device path");
    }
    assert!(!is_unc_path("/foo/bar"));
    assert!(!is_unc_path("relative/path"));
}

#[test]
fn the_node_path_spellings_keep_one_trailing_separator() {
    assert_eq!(node_normalized_display("/net/"), "/net/");
    assert_eq!(node_normalized_display("/net//probe/./"), "/net/probe/");
    assert_eq!(node_normalized_display("/net/a/../host"), "/net/host");
    assert_eq!(node_normalized_display("/"), "/");
    let root = sandbox("node-et-spelling");
    assert_eq!(node_et_spelling("/net/", root.path()), "/net/");
    assert_eq!(node_et_spelling("/net/./probe/", root.path()), "/net/probe/");
    let relative = resolve_path("sub/file.txt", root.path());
    assert_eq!(node_et_spelling("sub/file.txt", root.path()), relative.to_string_lossy());
    assert_eq!(node_et_spelling("sub/file.txt/", root.path()), relative.to_string_lossy());
}

#[test]
fn covers_whole_file_gates_the_content_escape() {
    let whole = ReadEntryView {
        mtime: SystemTime::UNIX_EPOCH,
        offset: Some(1),
        limit: None,
        content: Some("a\nb\nc".to_owned()),
        content_hash: None,
        is_partial: false,
    };
    assert!(covers_whole_file(&whole));
    let ranged = ReadEntryView { offset: Some(2), ..whole.clone() };
    assert!(!covers_whole_file(&ranged), "an offset range is partial");
    let limited = ReadEntryView { limit: Some(2), ..whole.clone() };
    assert!(!covers_whole_file(&limited), "a limit below the line count is not the whole file");
    let exactly = ReadEntryView { limit: Some(3), ..whole.clone() };
    assert!(
        !covers_whole_file(&exactly),
        "a limit equal to the line count is not the reference's whole-file shape"
    );
    let above = ReadEntryView { limit: Some(4), ..whole.clone() };
    assert!(covers_whole_file(&above), "a limit above the line count covers the whole file");
    let empty = ReadEntryView { limit: Some(4), content: Some(String::new()), ..whole.clone() };
    assert!(!covers_whole_file(&empty), "empty content cannot be a whole-file read");
    let partial = ReadEntryView { is_partial: true, ..whole };
    assert!(!covers_whole_file(&partial), "a partial view is not whole");
}

#[test]
fn a_capped_content_entry_still_compares_by_hash() {
    let root = sandbox("content-hash");
    let resolved = resolve_path("long.txt", root.path());
    let base = SystemTime::UNIX_EPOCH + Duration::from_secs(5);
    let newer = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
    let set_mtime = |modified: SystemTime| {
        let file =
            std::fs::OpenOptions::new().write(true).truncate(false).open(&resolved).expect("open");
        file.set_modified(modified).expect("mtime");
    };

    // A read over the 4096-byte cap keeps only the hash.
    let long = "a".repeat(10_200);
    std::fs::write(&resolved, &long).expect("file");
    let entry = ReadEntryView {
        mtime: base,
        offset: None,
        limit: None,
        content: Some(String::new()),
        content_hash: Some(content_hash(&normalize_read_content(&long))),
        is_partial: false,
    };
    std::fs::write(&resolved, &long).expect("rewrite");
    set_mtime(newer);
    assert!(!reopened_is_stale(&entry, &resolved), "the hash matches");

    // A 5 KB read truncated to zero is stale even though the capped content
    // is also an empty string.
    let five_k = "b".repeat(5_000);
    std::fs::write(&resolved, &five_k).expect("file");
    let entry = ReadEntryView {
        mtime: base,
        offset: None,
        limit: None,
        content: Some(String::new()),
        content_hash: Some(content_hash(&normalize_read_content(&five_k))),
        is_partial: false,
    };
    std::fs::write(&resolved, "").expect("truncate");
    set_mtime(newer);
    assert!(reopened_is_stale(&entry, &resolved), "the hash differs");
}

#[test]
fn an_edit_seed_of_a_crlf_file_takes_the_content_escape() {
    let root = sandbox("edit-seed-crlf");
    std::fs::write(root.path().join("f.txt"), "hi\r\nthere\r\n").expect("file");
    let resolved = resolve_path("f.txt", root.path());
    let recorded = "hi\nthere\n";
    let entry = ReadEntryView {
        mtime: SystemTime::UNIX_EPOCH,
        offset: None,
        limit: None,
        content: Some(recorded.to_owned()),
        content_hash: Some(content_hash(&normalize_read_content(recorded))),
        is_partial: false,
    };
    let file = std::fs::OpenOptions::new().write(true).open(&resolved).expect("open");
    file.set_modified(SystemTime::now() + Duration::from_secs(5)).expect("mtime");
    drop(file);
    assert!(!reopened_is_stale(&entry, &resolved), "the CRLF-folded content still matches");
}

// ---------------------------------------------------------------------------
// Write
// ---------------------------------------------------------------------------

#[test]
fn a_write_creates_a_missing_file_with_the_reference_sentence() {
    let root = sandbox("write-create");
    let mut host = mock_host(root.path());
    let FileOutcome::Answered(result) =
        execute_named(&mut host, "Write", &json!({"file_path": "note.txt", "content": "hello\n"}))
    else {
        panic!("the write succeeds");
    };
    assert_eq!(
        result.content,
        json!(
            "File created successfully at: note.txt (file state is current in your context \u{2014} no need to Read it back)"
        )
    );
    assert_eq!(result.tool_use_result["type"], "create");
    assert_eq!(result.tool_use_result["filePath"], "note.txt");
    assert_eq!(result.tool_use_result["originalFile"], Value::Null);
    assert_eq!(std::fs::read_to_string(root.path().join("note.txt")).expect("written"), "hello\n");
}

#[test]
fn an_existing_file_must_be_read_before_it_is_written() {
    let root = sandbox("write-guard");
    std::fs::write(root.path().join("note.txt"), "old\n").expect("note");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } =
        execute_named(&mut host, "Write", &json!({"file_path": "note.txt", "content": "new\n"}))
    else {
        panic!("the write is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
    );
    assert_eq!(std::fs::read_to_string(root.path().join("note.txt")).expect("note"), "old\n");
}

#[test]
fn a_write_after_a_read_records_the_measured_patch() {
    let root = sandbox("write-patch");
    std::fs::write(root.path().join("note.txt"), "existing content\nline two\n").expect("note");
    let mut host = mock_host(root.path());
    seed_read(&mut host, root.path(), "note.txt");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Write",
        &json!({"file_path": "note.txt", "content": "changed content\nline two\n"}),
    ) else {
        panic!("the write succeeds");
    };
    assert_eq!(result.tool_use_result["type"], "update");
    assert_eq!(result.tool_use_result["originalFile"], "existing content\nline two\n");
    assert_eq!(
        result.tool_use_result["structuredPatch"],
        json!([{
            "oldStart": 1,
            "oldLines": 2,
            "newStart": 1,
            "newLines": 2,
            "lines": ["-existing content", "+changed content", " line two"],
        }])
    );
}

#[test]
fn a_write_hashes_the_bytes_it_wrote() {
    let root = sandbox("write-hash");
    let mut host = mock_host(root.path());
    let write = json!({"file_path": "f.txt", "content": "x\n"});
    assert!(matches!(execute_named(&mut host, "Write", &write), FileOutcome::Answered(_)));
    let entry =
        host.reads.get(&resolve_path("f.txt", root.path())).expect("the write records an entry");
    assert!(entry.content_hash.is_some(), "the write records its content hash");
    let touch = |seconds: u64| {
        set_modified(&root.path().join("f.txt"), SystemTime::now() + Duration::from_secs(seconds));
    };
    touch(10);
    assert!(
        matches!(execute_named(&mut host, "Write", &write), FileOutcome::Answered(_)),
        "an identical rewrite passes the content escape"
    );
    // A disk change under a newer mtime makes the same write stale.
    std::fs::write(root.path().join("f.txt"), "y\n").expect("change");
    touch(20);
    let FileOutcome::Failed { message } = execute_named(&mut host, "Write", &write) else {
        panic!("the changed file refuses the write");
    };
    assert!(message.contains("File has been modified since read"), "{message}");
}

#[test]
fn write_strips_trailing_whitespace_except_markdown_and_counts_a_blank_create() {
    let root = sandbox("write-whitespace");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Write",
        &json!({"file_path": "plain.txt", "content": "line   \nnext\t\n"}),
    ) else {
        panic!("the write succeeds");
    };
    assert_eq!(
        std::fs::read_to_string(root.path().join("plain.txt")).expect("plain"),
        "line\nnext\n"
    );
    assert_eq!(result.lines_added, 3, "the JS split counts the trailing empty line");
    assert!(matches!(
        execute_named(&mut host, "Write", &json!({"file_path": "doc.md", "content": "line   \n"}),),
        FileOutcome::Answered(_)
    ));
    assert_eq!(
        std::fs::read_to_string(root.path().join("doc.md")).expect("doc"),
        "line   \n",
        "markdown keeps its trailing whitespace"
    );
    // A zero-byte create counts no added lines.
    let FileOutcome::Answered(result) =
        execute_named(&mut host, "Write", &json!({"file_path": "blank.txt", "content": ""}))
    else {
        panic!("the blank create succeeds");
    };
    assert_eq!(result.lines_added, 0);
    assert_eq!(result.tool_use_result["type"], "create");
    // A zero-byte existing file is a create too.
    std::fs::write(root.path().join("zero.txt"), "").expect("zero");
    let FileOutcome::Answered(result) =
        execute_named(&mut host, "Write", &json!({"file_path": "zero.txt", "content": "hi\n"}))
    else {
        panic!("the zero-byte overwrite succeeds");
    };
    assert_eq!(result.tool_use_result["type"], "create");
    assert_eq!(result.tool_use_result["originalFile"], Value::Null);
}

#[test]
fn a_write_over_ten_mib_reports_whole_file_counts_and_no_patch() {
    let root = sandbox("write-cap");
    let path = root.path().join("big.txt");
    std::fs::write(&path, "a".repeat(10_485_761)).expect("big");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    let FileOutcome::Answered(result) =
        execute_named(&mut host, "Write", &json!({"file_path": "big.txt", "content": "new\n"}))
    else {
        panic!("the capped write succeeds");
    };
    assert_eq!(result.tool_use_result["structuredPatch"], json!([]));
    assert_eq!(result.tool_use_result["originalFile"], Value::Null);
    assert_eq!((result.lines_added, result.lines_removed), (2, 1));
}

#[test]
fn a_write_over_a_utf16le_file_keeps_the_encoding() {
    let root = sandbox("utf16le-write");
    let path = root.path().join("u16.txt");
    let mut bytes = vec![0xff, 0xfe];
    for unit in "hello\n".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(&path, &bytes).expect("utf16");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Write",
        &json!({"file_path": "u16.txt", "content": "replaced\n"}),
    ) else {
        panic!("the utf16le write succeeds");
    };
    assert_eq!(result.tool_use_result["originalFile"], "\u{feff}hello\n");
    let written = std::fs::read(&path).expect("written");
    let expected: Vec<u8> = "replaced\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert_eq!(written, expected, "the new content stays utf16le without a BOM");
}

#[test]
fn the_write_and_edit_mkdir_arms_report_the_bare_node_error() {
    let root = sandbox("mkdir-bare");
    read_only_parent(root.path(), "ro");
    let _restore = ModeRestore::new(root.path().join("ro"), 0o700);
    for (tool, input) in [
        ("Write", json!({"file_path": "ro/new/file.txt", "content": "x\n"})),
        ("Edit", json!({"file_path": "ro/new/file.txt", "old_string": "", "new_string": "x\n"})),
    ] {
        let mut host = mock_host(root.path());
        host.read_guard = false;
        let FileOutcome::Failed { message } = execute_named(&mut host, tool, &input) else {
            panic!("{tool}: the mkdir fails");
        };
        assert!(message.starts_with("EACCES: permission denied, mkdir '"), "{tool}: {message}");
        assert!(!message.contains("<tool_use_error>"), "{tool}: {message}");
    }
}

#[test]
fn the_write_and_edit_write_arms_report_the_bare_node_error() {
    let root = sandbox("write-bare");
    let parent = root.path().join("ro");
    std::fs::create_dir(&parent).expect("parent");
    let path = parent.join("note.txt");
    std::fs::write(&path, "x\n").expect("note");
    let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o400);
    std::fs::set_permissions(&path, permissions).expect("chmod");
    let mut permissions = std::fs::metadata(&parent).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o500);
    std::fs::set_permissions(&parent, permissions).expect("chmod");
    let _restore = ModeRestore::new(&parent, 0o700);
    for (tool, input) in [
        ("Write", json!({"file_path": "ro/note.txt", "content": "y\n"})),
        ("Edit", json!({"file_path": "ro/note.txt", "old_string": "x", "new_string": "y"})),
    ] {
        let mut host = mock_host(root.path());
        host.read_guard = false;
        let FileOutcome::Failed { message } = execute_named(&mut host, tool, &input) else {
            panic!("{tool}: the write fails");
        };
        // The temp open falls back to the in-place write; when that open
        // fails the reference rethrows the temp-open error, naming the temp
        // file.
        let target = resolve_path("ro/note.txt", root.path());
        assert!(
            message.starts_with("EACCES: permission denied, open '")
                && message.contains(&format!("note.txt.tmp.{}.", std::process::id()))
                && !message.contains(&format!("'{}'", target.display())),
            "{tool}: the in-place fallback rethrows the temp-open error: {message}"
        );
    }
}

#[test]
fn the_create_path_write_arms_name_the_atomic_temp_file() {
    // The read-only parent already exists, so `createParents` is skipped
    // and the temp open is the failure the reference names.
    let root = sandbox("write-temp-path");
    read_only_parent(root.path(), "ro");
    let _restore = ModeRestore::new(root.path().join("ro"), 0o700);
    for (tool, input) in [
        ("Write", json!({"file_path": "ro/new.txt", "content": "x\n"})),
        ("Edit", json!({"file_path": "ro/new.txt", "old_string": "", "new_string": "x\n"})),
    ] {
        let mut host = mock_host(root.path());
        host.read_guard = false;
        let FileOutcome::Failed { message } = execute_named(&mut host, tool, &input) else {
            panic!("{tool}: the create fails");
        };
        assert!(message.starts_with("EACCES: permission denied, open '"), "{tool}: {message}");
        assert!(message.contains("new.txt.tmp."), "{tool}: the temp file is named: {message}");
        let target = resolve_path("ro/new.txt", root.path());
        assert!(
            !message.contains(&format!("'{}'", target.display())),
            "{tool}: the target is not named: {message}"
        );
    }
}

#[test]
fn a_write_of_a_fifo_is_refused_without_a_blocking_write() {
    let root = sandbox("write-fifo");
    let fifo = root.path().join("pipe.txt");
    make_fifo(&fifo);
    let (sender, receiver) = std::sync::mpsc::channel();
    let cwd = root.path().to_path_buf();
    std::thread::spawn(move || {
        let mut host = mock_host(&cwd);
        host.read_guard = false;
        let _ = sender.send(execute_named(
            &mut host,
            "Write",
            &json!({"file_path": "pipe.txt", "content": "x\n"}),
        ));
    });
    let Ok(executed) = receiver.recv_timeout(Duration::from_secs(30)) else {
        release_fifo_reader(&fifo);
        panic!("a FIFO write must not block opening it");
    };
    let FileOutcome::Failed { message } = executed else {
        panic!("the FIFO write is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>pipe.txt exists but is not a regular file (a device, FIFO or socket). Write only creates or overwrites regular files.</tool_use_error>"
    );
}

#[test]
fn the_write_and_edit_arms_keep_their_read_before_write_guards() {
    let root = sandbox("partial-guard");
    std::fs::write(root.path().join("f.txt"), "hi\n").expect("file");
    std::fs::write(
        root.path().join("book.ipynb"),
        serde_json::to_string_pretty(&notebook()).expect("notebook"),
    )
    .expect("book");
    let resolved = resolve_path("f.txt", root.path());
    let notebook_resolved = resolve_path("book.ipynb", root.path());
    let mut host = mock_host(root.path());
    host.read_guard = false;
    host.reads.insert(
        resolved.clone(),
        ReadEntryView {
            mtime: SystemTime::UNIX_EPOCH,
            offset: Some(1),
            limit: None,
            content: Some("hi".to_owned()),
            content_hash: None,
            is_partial: true,
        },
    );
    host.reads.insert(
        notebook_resolved,
        ReadEntryView {
            // A fresh entry: the partial view is the only unusual thing.
            mtime: SystemTime::now(),
            offset: Some(1),
            limit: None,
            content: None,
            content_hash: None,
            is_partial: true,
        },
    );
    // A Write refuses a partial view even when the guard stands aside.
    let FileOutcome::Failed { message } =
        execute_named(&mut host, "Write", &json!({"file_path": "f.txt", "content": "new\n"}))
    else {
        panic!("a partial read refuses the write");
    };
    assert!(message.contains("File has not been read yet"), "{message}");
    // An Edit treats a partial view like a missing entry when the guard
    // applies.
    host.read_guard = true;
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "f.txt", "old_string": "hi", "new_string": "bye"}),
    ) else {
        panic!("a partial read asks when its guard applies");
    };
    assert!(message.contains("File has not been read yet"), "{message}");
    // With the guard standing aside the edit takes the stale path and
    // applies because the edit still matches.
    host.read_guard = false;
    assert!(
        matches!(
            execute_named(
                &mut host,
                "Edit",
                &json!({"file_path": "f.txt", "old_string": "hi", "new_string": "bye"}),
            ),
            FileOutcome::Answered(_)
        ),
        "a partial view does not refuse the edit when the guard stands aside"
    );
    assert_eq!(std::fs::read_to_string(root.path().join("f.txt")).expect("file"), "bye\n");
    // NotebookEdit only checks a missing entry; a partial view proceeds.
    assert!(
        matches!(
            execute_named(
                &mut host,
                "NotebookEdit",
                &json!({"notebook_path": "book.ipynb", "cell_id": "cell-a",
                        "new_source": "print(2)", "edit_mode": "replace"}),
            ),
            FileOutcome::Answered(_)
        ),
        "a partial view does not refuse the notebook edit"
    );
}

// ---------------------------------------------------------------------------
// Edit
// ---------------------------------------------------------------------------

#[test]
fn an_edit_after_a_read_records_the_measured_result() {
    let root = sandbox("edit-patch");
    std::fs::write(root.path().join("note.txt"), "existing content\nline two\n").expect("note");
    let mut host = mock_host(root.path());
    seed_read(&mut host, root.path(), "note.txt");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "note.txt", "old_string": "existing", "new_string": "changed"}),
    ) else {
        panic!("the edit succeeds");
    };
    assert_eq!(
        result.content,
        json!(
            "The file note.txt has been updated successfully. (file state is current in your context \u{2014} no need to Read it back)"
        )
    );
    assert_eq!(result.tool_use_result["oldString"], "existing");
    assert_eq!(result.tool_use_result["newString"], "changed");
    assert_eq!(result.tool_use_result["replaceAll"], false);
    assert_eq!(
        result.tool_use_result["structuredPatch"],
        json!([{
            "oldStart": 1,
            "oldLines": 2,
            "newStart": 1,
            "newLines": 2,
            "lines": ["-existing content", "+changed content", " line two"],
        }])
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("note.txt")).expect("note"),
        "changed content\nline two\n"
    );
}

#[test]
fn a_stale_recovered_edit_omits_the_file_state_suffix() {
    let root = sandbox("edit-stale-suffix");
    std::fs::write(root.path().join("note.txt"), "alpha\nchanged\n").expect("note");
    let mut host = mock_host(root.path());
    host.reads.insert(
        resolve_path("note.txt", root.path()),
        ReadEntryView {
            mtime: SystemTime::UNIX_EPOCH,
            offset: None,
            limit: None,
            content: Some("alpha\n".to_owned()),
            content_hash: None,
            is_partial: false,
        },
    );
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "note.txt", "old_string": "alpha", "new_string": "ALPHA"}),
    ) else {
        panic!("the stale edit still applies");
    };
    assert_eq!(
        result.content,
        json!(
            "The file note.txt has been updated successfully. (note: the file had been modified on disk since you last read it \u{2014} the edit applied cleanly, but the file contains other changes not in your context. Read it before edits that depend on surrounding content.)"
        )
    );
    assert!(
        !result.content.as_str().is_some_and(|text| text.contains("file state is current")),
        "{result:?}"
    );
    assert_eq!(result.tool_use_result["staleRecovered"], json!(true));
    assert_eq!(
        std::fs::read_to_string(root.path().join("note.txt")).expect("note"),
        "ALPHA\nchanged\n"
    );
}

#[test]
fn a_stale_recovered_replace_all_edit_omits_the_file_state_suffix() {
    let root = sandbox("edit-stale-suffix-all");
    std::fs::write(root.path().join("note.txt"), "one one\n").expect("note");
    let mut host = mock_host(root.path());
    host.reads.insert(
        resolve_path("note.txt", root.path()),
        ReadEntryView {
            mtime: SystemTime::UNIX_EPOCH,
            offset: None,
            limit: None,
            content: Some("one\n".to_owned()),
            content_hash: None,
            is_partial: false,
        },
    );
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "note.txt", "old_string": "one", "new_string": "two", "replace_all": true}),
    ) else {
        panic!("the stale replace-all edit still applies");
    };
    assert_eq!(
        result.content,
        json!(
            "The file note.txt has been updated. All occurrences were successfully replaced. (note: the file had been modified on disk since you last read it \u{2014} the edit applied cleanly, but the file contains other changes not in your context. Read it before edits that depend on surrounding content.)"
        )
    );
    assert!(
        !result.content.as_str().is_some_and(|text| text.contains("file state is current")),
        "{result:?}"
    );
    assert_eq!(result.tool_use_result["staleRecovered"], json!(true));
    assert_eq!(std::fs::read_to_string(root.path().join("note.txt")).expect("note"), "two two\n");
}

#[test]
fn an_edit_reports_a_missing_string_and_an_ambiguous_one() {
    let root = sandbox("edit-errors");
    std::fs::write(root.path().join("note.txt"), "same\nsame\n").expect("note");
    let mut host = mock_host(root.path());
    seed_read(&mut host, root.path(), "note.txt");
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "note.txt", "old_string": "zzz", "new_string": "yyy"}),
    ) else {
        panic!("the edit is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>String to replace not found in file.\nString: zzz</tool_use_error>"
    );
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "note.txt", "old_string": "same", "new_string": "other"}),
    ) else {
        panic!("the edit is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>Found 2 matches of the string to replace, but replace_all is false. To replace all occurrences, set replace_all to true. To replace only one occurrence, please provide more context to uniquely identify the instance.\nString: same</tool_use_error>"
    );
}

#[test]
fn an_edit_creates_into_an_empty_notebook() {
    // The reference's create branch runs before its `.ipynb` refusal, so
    // an empty notebook takes the create path.
    let root = sandbox("edit-empty-notebook");
    let path = root.path().join("empty.ipynb");
    std::fs::write(&path, "").expect("empty");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    assert!(matches!(
        edit::execute(
            &json!({"file_path": "empty.ipynb", "old_string": "", "new_string": "{}"}),
            &mut host,
        ),
        FileOutcome::Answered(_)
    ));
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        "{}",
        "the create path writes the content"
    );
}

#[test]
fn an_edit_ipynb_refusal_follows_the_read_and_missing_branch() {
    let root = sandbox("edit-ipynb-order");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    // A missing notebook reports the missing file, not the notebook
    // sentence.
    let FileOutcome::Failed { message } = edit::execute(
        &json!({"file_path": "missing.ipynb", "old_string": "x", "new_string": "y"}),
        &mut host,
    ) else {
        panic!("the missing notebook reports the file");
    };
    assert!(message.starts_with("<tool_use_error>File does not exist."), "{message}");
    // An unreadable notebook surfaces the read error, before the refusal.
    let locked = root.path().join("locked.ipynb");
    std::fs::write(&locked, "{}").expect("notebook");
    let mode_restore = {
        let mut permissions = std::fs::metadata(&locked).expect("metadata").permissions();
        let previous = std::os::unix::fs::PermissionsExt::mode(&permissions) & 0o777;
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o000);
        std::fs::set_permissions(&locked, permissions).expect("chmod");
        ModeRestore::new(&locked, previous & 0o600)
    };
    let FileOutcome::Thrown { message } = edit::execute(
        &json!({"file_path": "locked.ipynb", "old_string": "x", "new_string": "y"}),
        &mut host,
    ) else {
        panic!("the unreadable notebook throws");
    };
    assert!(
        message.starts_with(
            "<tool_use_error>Error calling tool (Edit): EACCES: permission denied, open '"
        ),
        "{message}"
    );
    drop(mode_restore);
    // An existing readable notebook still takes the notebook sentence.
    std::fs::write(root.path().join("existing.ipynb"), "{}").expect("notebook");
    let FileOutcome::Failed { message } = edit::execute(
        &json!({"file_path": "existing.ipynb", "old_string": "x", "new_string": "y"}),
        &mut host,
    ) else {
        panic!("the existing notebook is refused");
    };
    assert!(
        message.contains("File is a Jupyter Notebook. Use the NotebookEdit to edit this file."),
        "{message}"
    );
}

#[test]
fn an_edit_of_a_directory_names_the_read_syscall() {
    let root = sandbox("edit-directory");
    std::fs::create_dir_all(root.path().join("adir")).expect("dir");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    let FileOutcome::Thrown { message } = edit::execute(
        &json!({"file_path": "adir", "old_string": "x", "new_string": "y"}),
        &mut host,
    ) else {
        panic!("the directory edit throws")
    };
    assert!(message.contains("EISDIR: illegal operation on a directory, read"), "{message}");
    assert_eq!(
        message,
        "<tool_use_error>Error calling tool (Edit): EISDIR: illegal operation on a directory, read</tool_use_error>",
        "the read error names no path"
    );
}

#[test]
fn an_unreadable_file_is_an_edit_tool_error() {
    let root = sandbox("edit-eacces");
    let path = root.path().join("locked.txt");
    std::fs::write(&path, "x\n").expect("write");
    let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o000);
    std::fs::set_permissions(&path, permissions).expect("chmod");
    let _restore = ModeRestore::new(&path, 0o600);
    let mut host = mock_host(root.path());
    host.read_guard = false;
    let FileOutcome::Thrown { message } = edit::execute(
        &json!({"file_path": "locked.txt", "old_string": "x", "new_string": "y"}),
        &mut host,
    ) else {
        panic!("an unreadable file fails the edit");
    };
    assert!(
        message.starts_with(
            "<tool_use_error>Error calling tool (Edit): EACCES: permission denied, open '"
        ),
        "{message}"
    );
    assert!(message.ends_with("</tool_use_error>"), "{message}");
}

#[test]
fn an_edit_refuses_a_file_over_one_gibibyte_before_reading_it() {
    let root = sandbox("edit-too-large");
    let path = root.path().join("big.txt");
    let file = std::fs::File::create(&path).expect("big");
    file.set_len(1_073_741_825).expect("sparse");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    let FileOutcome::Failed { message } = edit::execute(
        &json!({"file_path": "big.txt", "old_string": "x", "new_string": "y"}),
        &mut host,
    ) else {
        panic!("the oversized edit is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>File is too large to edit (1.0GB). Maximum editable file size is 1.0GB.</tool_use_error>"
    );
    assert_eq!(std::fs::metadata(&path).expect("big").len(), 1_073_741_825, "nothing was written");
}

#[test]
fn an_edit_recovers_from_a_stale_read_when_it_still_applies() {
    let root = sandbox("edit-stale");
    let path = root.path().join("s.txt");
    std::fs::write(&path, "one\ntwo\n").expect("s");
    let mut host = mock_host(root.path());
    let resolved = resolve_path("s.txt", root.path());
    // A ranged read (limit 1) is not a whole-file read.
    host.reads.insert(
        resolved.clone(),
        ReadEntryView {
            mtime: std::fs::metadata(&resolved)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH),
            offset: None,
            limit: Some(1),
            content: Some("one".to_owned()),
            content_hash: None,
            is_partial: false,
        },
    );
    set_modified(&path, SystemTime::now() + Duration::from_secs(1));
    std::fs::write(&path, "one\ntwo\nthree\n").expect("changed");
    set_modified(&path, SystemTime::now() + Duration::from_secs(2));
    let FileOutcome::Answered(result) = edit::execute(
        &json!({"file_path": "s.txt", "old_string": "two", "new_string": "TWO"}),
        &mut host,
    ) else {
        panic!("the edit still applies");
    };
    assert_eq!(result.tool_use_result["staleRecovered"], true);
    assert!(
        result.content.as_str().is_some_and(|text| text
            .contains("(note: the file had been modified on disk since you last read it")),
        "{result:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).expect("s"), "one\nTWO\nthree\n");
    // An edit that no longer applies reports the stale sentence.
    host.reads.insert(
        resolved,
        ReadEntryView {
            mtime: SystemTime::now(),
            offset: None,
            limit: Some(1),
            content: Some("one".to_owned()),
            content_hash: None,
            is_partial: false,
        },
    );
    set_modified(&path, SystemTime::now() + Duration::from_secs(3));
    std::fs::write(&path, "changed\n").expect("changed again");
    set_modified(&path, SystemTime::now() + Duration::from_secs(4));
    let FileOutcome::Failed { message } = edit::execute(
        &json!({"file_path": "s.txt", "old_string": "one", "new_string": "1"}),
        &mut host,
    ) else {
        panic!("the stale edit fails");
    };
    assert!(message.contains("File has been modified since read"));
}

#[test]
fn edit_normalises_crlf_for_matching_and_restores_it_on_disk() {
    let root = sandbox("edit-crlf");
    std::fs::write(root.path().join("crlf.txt"), "a\r\nb\r\n").expect("crlf");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "crlf.txt", "old_string": "b", "new_string": "c"}),
    ) else {
        panic!("the CRLF edit applies");
    };
    assert_eq!(result.tool_use_result["originalFile"], "a\nb\n");
    assert_eq!(result.tool_use_result["structuredPatch"][0]["lines"], json!([" a", "-b", "+c"]));
    assert_eq!(
        std::fs::read_to_string(root.path().join("crlf.txt")).expect("crlf"),
        "a\r\nc\r\n",
        "the file keeps its line endings"
    );
}

#[test]
fn edit_matching_folds_quotes_and_escapes() {
    let root = sandbox("edit-match");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    // A curly quote in the file matches the model's straight quote.
    std::fs::write(root.path().join("q.txt"), "don\u{2019}t stop\n").expect("q");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "q.txt", "old_string": "don't stop", "new_string": "do stop"}),
    ) else {
        panic!("the folded quote matches");
    };
    assert_eq!(result.tool_use_result["oldString"], "don\u{2019}t stop");
    assert_eq!(std::fs::read_to_string(root.path().join("q.txt")).expect("q"), "do stop\n");
    // The curly style comes from the matched text, and the result reports
    // the model's straight-quoted replacement while the file gets curly.
    std::fs::write(root.path().join("dq.txt"), "he said \u{201c}hi\u{201d}\n").expect("dq");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "dq.txt", "old_string": "he said \"hi\"", "new_string": "she said \"bye\""}),
    ) else {
        panic!("the curly double quote matches");
    };
    assert_eq!(result.tool_use_result["oldString"], "he said \u{201c}hi\u{201d}");
    assert_eq!(
        result.tool_use_result["newString"], "she said \"bye\"",
        "the result keeps the model's spelling"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("dq.txt")).expect("dq"),
        "she said \u{201c}bye\u{201d}\n",
        "the written file follows the matched style"
    );
    // A \uXXXX escape in old_string matches the character.
    std::fs::write(root.path().join("u.txt"), "caf\u{e9}\n").expect("u");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "u.txt", "old_string": "caf\\u00e9", "new_string": "na\\u00efve"}),
    ) else {
        panic!("the escape matches the character");
    };
    assert_eq!(result.tool_use_result["oldString"], "caf\u{e9}");
    assert_eq!(result.tool_use_result["newString"], "na\u{ef}ve");
    assert_eq!(std::fs::read_to_string(root.path().join("u.txt")).expect("u"), "na\u{ef}ve\n");
    // A character in old_string matches the file's escaped spelling, and
    // the replacement takes that spelling.
    std::fs::write(root.path().join("e.txt"), "caf\\u00e9\n").expect("e");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "e.txt", "old_string": "caf\u{e9}", "new_string": "na\u{ef}ve"}),
    ) else {
        panic!("the escaped spelling matches");
    };
    assert_eq!(result.tool_use_result["oldString"], "caf\\u00e9");
    assert_eq!(result.tool_use_result["newString"], "na\\u00efve");
    assert_eq!(std::fs::read_to_string(root.path().join("e.txt")).expect("e"), "na\\u00efve\n");
    // The not-found sentence carries the swap note for non-ASCII input.
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "q.txt", "old_string": "zz\u{e9}", "new_string": "x"}),
    ) else {
        panic!("an unmatched non-ASCII string fails");
    };
    assert!(message.starts_with(
        "<tool_use_error>String to replace not found in file.\nString: zz\u{e9}\n(note: Edit also tried swapping \\uXXXX escapes"
    ));
    // Deleting a whole line removes its newline too.
    std::fs::write(root.path().join("d.txt"), "a\nb\nc\n").expect("d");
    assert!(matches!(
        execute_named(
            &mut host,
            "Edit",
            &json!({"file_path": "d.txt", "old_string": "b", "new_string": ""}),
        ),
        FileOutcome::Answered(_)
    ));
    assert_eq!(std::fs::read_to_string(root.path().join("d.txt")).expect("d"), "a\nc\n");
}

#[test]
fn an_empty_old_string_creates_or_replaces_a_blank_file() {
    let root = sandbox("edit-empty");
    let mut host = mock_host(root.path());
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "nested/new.txt", "old_string": "", "new_string": "hello\n"}),
    ) else {
        panic!("the empty old string creates the file");
    };
    assert_eq!(
        result.content,
        json!(format!(
            "The file nested/new.txt has been updated successfully.{}",
            " (file state is current in your context \u{2014} no need to Read it back)"
        ))
    );
    assert_eq!(result.tool_use_result["originalFile"], "");
    assert_eq!(result.tool_use_result["structuredPatch"][0]["lines"], json!(["+hello"]));
    assert_eq!(
        std::fs::read_to_string(root.path().join("nested/new.txt")).expect("created"),
        "hello\n"
    );
    // A whitespace-only file is replaced whole.
    std::fs::write(root.path().join("ws.txt"), "   \n").expect("ws");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "ws.txt", "old_string": "", "new_string": "hello\n"}),
    ) else {
        panic!("the blank file is replaced");
    };
    assert_eq!(result.tool_use_result["originalFile"], "   \n");
    assert_eq!(std::fs::read_to_string(root.path().join("ws.txt")).expect("replaced"), "hello\n");
    // A non-blank file refuses.
    std::fs::write(root.path().join("full.txt"), "x\n").expect("full");
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "full.txt", "old_string": "", "new_string": "hello\n"}),
    ) else {
        panic!("a non-blank file refuses");
    };
    assert!(message.contains("Cannot create new file - file already exists."));
}

#[test]
fn a_utf16le_file_edits_in_its_encoding() {
    let root = sandbox("utf16le");
    let path = root.path().join("u16.txt");
    let mut bytes = vec![0xff, 0xfe];
    for unit in "hello\n".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(&path, &bytes).expect("utf16");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "Edit",
        &json!({"file_path": "u16.txt", "old_string": "hello", "new_string": "bye"}),
    ) else {
        panic!("the utf16le edit succeeds");
    };
    assert_eq!(result.tool_use_result["originalFile"], "\u{feff}hello\n");
    let written = std::fs::read(&path).expect("written");
    assert_eq!(&written[..2], &[0xff, 0xfe], "the BOM is preserved");
    let units: Vec<u16> =
        written[2..].as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    assert_eq!(String::from_utf16(&units).expect("utf16"), "bye\n");
}

#[test]
fn a_read_of_identical_content_survives_a_newer_mtime() {
    let root = sandbox("identical-rewrite");
    std::fs::write(root.path().join("f.txt"), "hi\n").expect("file");
    let mut host = mock_host(root.path());
    seed_read(&mut host, root.path(), "f.txt");
    // Rewrite the identical content with a newer mtime.
    set_modified(&root.path().join("f.txt"), SystemTime::now() + Duration::from_secs(5));
    let result = edit::execute(
        &json!({"file_path": "f.txt", "old_string": "hi", "new_string": "bye"}),
        &mut host,
    );
    let FileOutcome::Answered(result) = result else {
        panic!("an identical rewrite takes the content escape: {result:?}");
    };
    assert_ne!(
        result.tool_use_result["staleRecovered"],
        json!(true),
        "the content escape is not a stale recovery"
    );
    assert_eq!(std::fs::read_to_string(root.path().join("f.txt")).expect("file"), "bye\n");
}

#[test]
fn an_edit_of_a_fifo_is_refused_without_a_blocking_read() {
    let root = sandbox("edit-fifo");
    let fifo = root.path().join("pipe.txt");
    make_fifo(&fifo);
    let (sender, receiver) = std::sync::mpsc::channel();
    let cwd = root.path().to_path_buf();
    std::thread::spawn(move || {
        let mut host = mock_host(&cwd);
        host.read_guard = false;
        let _ = sender.send(edit::execute(
            &json!({"file_path": "pipe.txt", "old_string": "x", "new_string": "y"}),
            &mut host,
        ));
    });
    let Ok(executed) = receiver.recv_timeout(Duration::from_secs(30)) else {
        release_fifo_reader(&fifo);
        panic!("a FIFO edit must not block the read");
    };
    let FileOutcome::Failed { message } = executed else {
        panic!("the FIFO edit is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>pipe.txt exists but is not a regular file (a device, FIFO or socket). Edit only edits regular files.</tool_use_error>"
    );
}

#[test]
fn the_edit_validation_and_no_change_refusals_follow_the_reference() {
    let root = sandbox("edit-validation");
    std::fs::write(root.path().join("note.txt"), "same\nsame\n").expect("note");
    let Some(FileOutcome::Failed { message }) = edit::edit_no_change_validation(&json!({
        "file_path": "note.txt",
        "old_string": "a",
        "new_string": "a"
    })) else {
        panic!("the no-op edit is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>No changes to make: old_string and new_string are exactly the same.</tool_use_error>"
    );
    assert!(
        edit::edit_no_change_validation(
            &json!({"file_path": "note.md", "old_string": "a ", "new_string": "a  "})
        )
        .is_none(),
        "markdown keeps trailing whitespace so the edit differs"
    );
    let mut host = mock_host(root.path());
    host.read_guard = true;
    // Unread file: the validation refuses.
    let Some(FileOutcome::Failed { message }) = edit::validate_edit(
        &json!({"file_path": "note.txt", "old_string": "same", "new_string": "other"}),
        &host,
    ) else {
        panic!("the unread edit is refused");
    };
    assert!(message.contains("File has not been read yet"), "{message}");
    seed_read(&mut host, root.path(), "note.txt");
    // Ambiguous match refuses at validation.
    let Some(FileOutcome::Failed { message }) = edit::validate_edit(
        &json!({"file_path": "note.txt", "old_string": "same", "new_string": "other"}),
        &host,
    ) else {
        panic!("the ambiguous edit is refused");
    };
    assert!(message.contains("Found 2 matches"), "{message}");
    // A unique match validates.
    assert!(
        edit::validate_edit(
            &json!({"file_path": "note.txt", "old_string": "same\nsame", "new_string": "x"}),
            &host,
        )
        .is_none()
    );
    // Write validation: an existing unread file refuses, a missing one passes.
    let unread = mock_host(root.path());
    let Some(FileOutcome::Failed { message }) =
        write::validate_write(&json!({"file_path": "note.txt", "content": "new\n"}), &unread)
    else {
        panic!("the unread write is refused");
    };
    assert!(message.contains("File has not been read yet"), "{message}");
    assert!(
        write::validate_write(&json!({"file_path": "missing.txt", "content": "new\n"}), &unread,)
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// NotebookEdit
// ---------------------------------------------------------------------------

#[test]
fn a_notebook_replace_clears_a_code_cell_and_serialises_with_one_space() {
    let root = sandbox("notebook-replace");
    std::fs::write(
        root.path().join("book.ipynb"),
        serde_json::to_string_pretty(&notebook()).expect("notebook"),
    )
    .expect("book");
    let mut host = mock_host(root.path());
    seed_read(&mut host, root.path(), "book.ipynb");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-a", "new_source": "print(99)\n"}),
    ) else {
        panic!("the notebook edit succeeds");
    };
    assert_eq!(result.content, json!("Updated cell cell-a with print(99)\n"));
    assert_eq!(result.tool_use_result["old_source"], "print('hello')\n");
    assert_eq!(result.tool_use_result["edit_mode"], "replace");
    assert_eq!(result.tool_use_result["cell_type"], "code");
    let updated: Value =
        serde_json::from_str(result.tool_use_result["updated_file"].as_str().expect("updated"))
            .expect("updated json");
    assert_eq!(updated["cells"][0]["source"], "print(99)\n");
    assert_eq!(updated["cells"][0]["execution_count"], Value::Null);
    assert_eq!(updated["cells"][0]["outputs"], json!([]));
    assert!(
        result.tool_use_result["updated_file"]
            .as_str()
            .expect("updated")
            .starts_with("{\n \"cells\": [\n  {")
    );
}

#[test]
fn a_notebook_partial_view_is_ignored() {
    let root = sandbox("notebook-partial");
    std::fs::write(
        root.path().join("book.ipynb"),
        serde_json::to_string_pretty(&notebook()).expect("notebook"),
    )
    .expect("book");
    let mut host = mock_host(root.path());
    host.read_guard = true;
    host.reads.insert(
        resolve_path("book.ipynb", root.path()),
        ReadEntryView {
            mtime: SystemTime::now(),
            offset: None,
            limit: None,
            content: Some("{".to_owned()),
            content_hash: None,
            is_partial: true,
        },
    );
    assert!(
        matches!(
            execute_named(
                &mut host,
                "NotebookEdit",
                &json!({"notebook_path": "book.ipynb", "cell_id": "cell-a", "new_source": "print(7)\n"}),
            ),
            FileOutcome::Answered(_)
        ),
        "a partial view does not refuse NotebookEdit"
    );
    assert!(
        notebook::validate_notebook_edit(
            &json!({"notebook_path": "book.ipynb", "cell_id": "cell-a", "new_source": "print(7)\n"}),
            &host,
        )
        .is_none(),
        "validation ignores a partial view too"
    );
}

#[test]
fn a_notebook_insert_and_delete_report_the_reference_sentences() {
    let root = sandbox("notebook-insert");
    std::fs::write(
        root.path().join("book.ipynb"),
        serde_json::to_string_pretty(&notebook()).expect("notebook"),
    )
    .expect("book");
    let mut host = mock_host(root.path());
    seed_read(&mut host, root.path(), "book.ipynb");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({
            "notebook_path": "book.ipynb",
            "cell_id": "cell-a",
            "new_source": "print(9)\n",
            "cell_type": "code",
            "edit_mode": "insert",
        }),
    ) else {
        panic!("the insert succeeds");
    };
    assert_eq!(
        result.content,
        json!(format!(
            "Inserted cell {} with print(9)\n",
            result.tool_use_result["cell_id"].as_str().expect("cell id")
        ))
    );
    let updated: Value =
        serde_json::from_str(result.tool_use_result["updated_file"].as_str().expect("updated"))
            .expect("updated json");
    assert_eq!(updated["cells"][1]["source"], "print(9)\n");
    assert_eq!(updated["cells"][1]["cell_type"], "code");
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-b", "new_source": "", "edit_mode": "delete"}),
    ) else {
        panic!("the delete succeeds");
    };
    assert_eq!(result.content, json!("Deleted cell cell-b"));
}

#[test]
fn a_notebook_without_cell_ids_reports_undefined() {
    let root = sandbox("notebook-undefined-ids");
    let write_book = |value: &Value| {
        std::fs::write(
            root.path().join("book.ipynb"),
            serde_json::to_string_pretty(value).expect("notebook"),
        )
        .expect("book");
    };
    let no_ids = |nbformat: Value, minor: Value| {
        json!({
            "cells": [
                {"cell_type": "code", "metadata": {}, "outputs": [], "execution_count": null, "source": ["print(1)\n"]},
                {"cell_type": "code", "metadata": {}, "outputs": [], "execution_count": null, "source": ["print(2)\n"]},
            ],
            "metadata": {},
            "nbformat": nbformat,
            "nbformat_minor": minor,
        })
    };
    let edit = |input: Value| {
        let mut host = mock_host(root.path());
        seed_read(&mut host, root.path(), "book.ipynb");
        execute_named(&mut host, "NotebookEdit", &input)
    };
    // nbformat 4.4 insert writes no id key and reports undefined.
    write_book(&no_ids(json!(4), json!(4)));
    let FileOutcome::Answered(result) = edit(json!({
        "notebook_path": "book.ipynb",
        "new_source": "print(9)",
        "cell_type": "code",
        "edit_mode": "insert",
    })) else {
        panic!("the 4.4 insert succeeds");
    };
    assert_eq!(result.content, json!("Inserted cell undefined with print(9)"));
    assert!(
        result.tool_use_result.get("cell_id").is_none(),
        "an id-incapable insert omits cell_id"
    );
    let updated: Value =
        serde_json::from_str(result.tool_use_result["updated_file"].as_str().expect("updated"))
            .expect("updated json");
    assert!(
        updated["cells"][0].get("id").is_none(),
        "an id-incapable insert writes no id key: {}",
        updated["cells"][0]
    );
    assert_eq!(updated["cells"][0]["source"], "print(9)");
    // 4.4 replace addressed by cell-0 writes the indexed cell and reports
    // undefined without echoing the input id.
    write_book(&no_ids(json!(4), json!(4)));
    let FileOutcome::Answered(result) = edit(json!({
        "notebook_path": "book.ipynb",
        "cell_id": "cell-0",
        "new_source": "print(9)",
        "edit_mode": "replace",
    })) else {
        panic!("the 4.4 replace succeeds");
    };
    assert_eq!(result.content, json!("Updated cell undefined with print(9)"));
    assert!(result.tool_use_result.get("cell_id").is_none());
    let updated: Value =
        serde_json::from_str(result.tool_use_result["updated_file"].as_str().expect("updated"))
            .expect("updated json");
    assert_eq!(updated["cells"][0]["source"], "print(9)");
    // 4.4 delete addressed by cell-1 reports undefined.
    write_book(&no_ids(json!(4), json!(4)));
    let FileOutcome::Answered(result) = edit(json!({
        "notebook_path": "book.ipynb",
        "cell_id": "cell-1",
        "new_source": "",
        "edit_mode": "delete",
    })) else {
        panic!("the 4.4 delete succeeds");
    };
    assert_eq!(result.content, json!("Deleted cell undefined"));
    assert!(result.tool_use_result.get("cell_id").is_none());
    // A string nbformat "4" with minor 5 is id-incapable too.
    write_book(&no_ids(json!("4"), json!(5)));
    let FileOutcome::Answered(result) = edit(json!({
        "notebook_path": "book.ipynb",
        "new_source": "print(9)",
        "cell_type": "code",
        "edit_mode": "insert",
    })) else {
        panic!("the string-nbformat insert succeeds");
    };
    assert_eq!(result.content, json!("Inserted cell undefined with print(9)"));
    assert!(result.tool_use_result.get("cell_id").is_none());
    let updated: Value =
        serde_json::from_str(result.tool_use_result["updated_file"].as_str().expect("updated"))
            .expect("updated json");
    assert!(updated["cells"][0].get("id").is_none());
}

#[test]
fn an_empty_cell_id_is_absent() {
    let root = sandbox("notebook-empty-cell-id");
    let path = root.path().join("book.ipynb");
    std::fs::write(&path, serde_json::to_string_pretty(&notebook()).expect("notebook"))
        .expect("book");
    let mut host = mock_host(root.path());
    seed_read(&mut host, root.path(), "book.ipynb");
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "cell_id": "", "new_source": "x"}),
    ) else {
        panic!("an empty cell id is absent");
    };
    assert!(
        message.contains("Cell ID must be specified when not inserting a new cell."),
        "{message}"
    );
    let FileOutcome::Answered(result) = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({
            "notebook_path": "book.ipynb",
            "cell_id": "",
            "cell_type": "markdown",
            "edit_mode": "insert",
            "new_source": "top",
        }),
    ) else {
        panic!("the empty-id insert succeeds");
    };
    let updated: Value =
        serde_json::from_str(result.tool_use_result["updated_file"].as_str().expect("updated"))
            .expect("updated json");
    assert_eq!(updated["cells"][0]["source"], "top");
    assert_eq!(updated["cells"][1]["id"], "cell-a");
}

#[test]
fn a_malformed_cell_index_falls_back_to_the_id_sentence() {
    let root = sandbox("notebook-bad-index");
    std::fs::write(
        root.path().join("book.ipynb"),
        serde_json::to_string_pretty(&notebook()).expect("notebook"),
    )
    .expect("book");
    let mut host = mock_host(root.path());
    seed_read(&mut host, root.path(), "book.ipynb");
    host.read_guard = false;
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-+1", "new_source": "x"}),
    ) else {
        panic!("the plus id is not an index")
    };
    assert!(message.contains("Cell with ID \"cell-+1\" not found in notebook."), "{message}");
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-18446744073709551616", "new_source": "x"}),
    ) else {
        panic!("the overflowing id is an out-of-range index")
    };
    assert!(
        message.contains("Cell with index 18446744073709552000 does not exist in notebook."),
        "{message}"
    );
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-99", "new_source": "x"}),
    ) else {
        panic!("the out-of-range index is refused")
    };
    assert!(message.contains("Cell with index 99 does not exist in notebook."), "{message}");
}

#[test]
fn a_notebook_insert_places_the_cell_like_the_reference() {
    let position = |cell_id: Option<&str>| {
        let root = sandbox("notebook-insert-position");
        std::fs::write(
            root.path().join("book.ipynb"),
            serde_json::to_string_pretty(&notebook()).expect("notebook"),
        )
        .expect("book");
        let mut host = mock_host(root.path());
        host.read_guard = false;
        seed_read(&mut host, root.path(), "book.ipynb");
        let mut input = json!({
            "notebook_path": "book.ipynb",
            "cell_type": "markdown",
            "edit_mode": "insert",
            "new_source": "new",
        });
        if let Some(cell_id) = cell_id {
            input["cell_id"] = json!(cell_id);
        }
        let FileOutcome::Answered(result) = execute_named(&mut host, "NotebookEdit", &input) else {
            panic!("the insert succeeds")
        };
        let updated: Value =
            serde_json::from_str(result.tool_use_result["updated_file"].as_str().expect("updated"))
                .expect("updated json");
        let cells = updated["cells"].as_array().expect("cells");
        cells.iter().position(|cell| cell["source"] == "new").expect("the inserted cell")
    };
    // An insert with an id goes after it; without one, to the front.
    assert_eq!(position(Some("cell-a")), 1);
    assert_eq!(position(None), 0);
}

#[test]
fn a_notebook_edit_missing_file_is_reported() {
    let root = sandbox("notebook-missing-edit");
    let resolved = resolve_path("missing.ipynb", root.path());
    let mut host = mock_host(root.path());
    host.read_guard = false;
    host.reads.insert(
        resolved,
        ReadEntryView {
            mtime: SystemTime::UNIX_EPOCH,
            offset: None,
            limit: None,
            content: Some(String::new()),
            content_hash: None,
            is_partial: false,
        },
    );
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "missing.ipynb", "cell_id": "cell-a", "new_source": "x"}),
    ) else {
        panic!("the missing notebook is reported")
    };
    assert!(message.contains("Notebook file does not exist."), "{message}");
}

#[test]
fn a_notebook_edit_of_a_directory_fails_the_parse() {
    let root = sandbox("notebook-directory");
    std::fs::create_dir_all(root.path().join("dir.ipynb")).expect("dir");
    let resolved = resolve_path("dir.ipynb", root.path());
    let mut host = mock_host(root.path());
    host.read_guard = false;
    host.reads.insert(
        resolved.clone(),
        ReadEntryView {
            mtime: std::fs::metadata(&resolved)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH),
            offset: None,
            limit: None,
            content: Some(String::new()),
            content_hash: None,
            is_partial: false,
        },
    );
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "dir.ipynb", "cell_id": "cell-a", "new_source": "x"}),
    ) else {
        panic!("the directory notebook fails the parse")
    };
    assert!(message.contains("Notebook is not valid JSON."), "{message}");
}

#[test]
fn the_notebook_edit_validation_sentences_match_the_reference() {
    let root = sandbox("notebook-validation");
    let mut host = mock_host(root.path());
    // Extension refusal.
    let Some(FileOutcome::Failed { message }) = notebook::validate_notebook_edit(
        &json!({"notebook_path": "notes.txt", "new_source": "x"}),
        &host,
    ) else {
        panic!("the extension is refused");
    };
    assert!(message.contains("File must be a Jupyter notebook"), "{message}");
    // Insert requires a cell type.
    let Some(FileOutcome::Failed { message }) = notebook::validate_notebook_edit(
        &json!({"notebook_path": "book.ipynb", "edit_mode": "insert", "new_source": "x"}),
        &host,
    ) else {
        panic!("the insert type is required");
    };
    assert!(message.contains("Cell type is required when using edit_mode=insert."), "{message}");
    std::fs::write(
        root.path().join("book.ipynb"),
        serde_json::to_string_pretty(&notebook()).expect("notebook"),
    )
    .expect("book");
    // The read guard runs before the notebook read.
    let Some(FileOutcome::Failed { message }) = notebook::validate_notebook_edit(
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-a", "new_source": "x"}),
        &host,
    ) else {
        panic!("the unread notebook is refused");
    };
    assert!(message.contains("File has not been read yet"), "{message}");
    seed_read(&mut host, root.path(), "book.ipynb");
    // A missing cell id refuses a replace.
    let Some(FileOutcome::Failed { message }) = notebook::validate_notebook_edit(
        &json!({"notebook_path": "book.ipynb", "new_source": "x"}),
        &host,
    ) else {
        panic!("the missing cell id is refused");
    };
    assert!(
        message.contains("Cell ID must be specified when not inserting a new cell."),
        "{message}"
    );
    // An unknown id refuses, and a cell-N index falls back to the value.
    let Some(FileOutcome::Failed { message }) = notebook::validate_notebook_edit(
        &json!({"notebook_path": "book.ipynb", "cell_id": "zzzzzzzz", "new_source": "x"}),
        &host,
    ) else {
        panic!("the missing cell is refused");
    };
    assert!(message.contains("Cell with ID \"zzzzzzzz\" not found in notebook."), "{message}");
    assert!(
        notebook::validate_notebook_edit(
            &json!({"notebook_path": "book.ipynb", "cell_id": "cell-1", "new_source": "x"}),
            &host,
        )
        .is_none(),
        "cell-1 addresses the second cell"
    );
    let Some(FileOutcome::Failed { message }) = notebook::validate_notebook_edit(
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-99", "new_source": "x"}),
        &host,
    ) else {
        panic!("the out-of-range index is refused");
    };
    assert!(message.contains("Cell with index 99 does not exist in notebook."), "{message}");
}

#[test]
fn a_notebook_edit_of_a_fifo_is_refused_without_a_blocking_read() {
    let root = sandbox("notebook-edit-fifo");
    let fifo = root.path().join("pipe.ipynb");
    make_fifo(&fifo);
    let resolved = resolve_path("pipe.ipynb", root.path());
    let mtime = std::fs::metadata(&resolved)
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut host = mock_host(root.path());
    host.read_guard = false;
    host.reads.insert(
        resolved,
        ReadEntryView {
            mtime,
            offset: None,
            limit: None,
            content: Some(String::new()),
            content_hash: None,
            is_partial: false,
        },
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut host = host;
        let _ = sender.send(notebook::execute(
            &json!({"notebook_path": "pipe.ipynb", "cell_id": "0", "new_source": "x"}),
            &mut host,
        ));
    });
    let Ok(executed) = receiver.recv_timeout(Duration::from_secs(30)) else {
        release_fifo_reader(&fifo);
        panic!("a FIFO notebook edit must not block the read");
    };
    let FileOutcome::Failed { message } = executed else {
        panic!("the FIFO notebook edit is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>pipe.ipynb exists but is not a regular file (a device, FIFO or socket). NotebookEdit only edits regular files.</tool_use_error>"
    );
}

#[test]
fn a_notebook_edit_stale_check_does_not_read_a_swapped_fifo() {
    // A Read records the regular file's mtime; the path is then replaced
    // by a newer FIFO. The reference compares mtimes only, so the stale
    // sentence answers without opening the node.
    let root = sandbox("notebook-stale-fifo");
    let book = root.path().join("book.ipynb");
    std::fs::write(&book, serde_json::to_string_pretty(&notebook()).expect("notebook"))
        .expect("book");
    set_modified(&book, SystemTime::now() - Duration::from_secs(60));
    let mut host = mock_host(root.path());
    host.read_guard = false;
    host.reads.insert(
        resolve_path("book.ipynb", root.path()),
        ReadEntryView {
            mtime: SystemTime::now() - Duration::from_secs(60),
            offset: None,
            limit: None,
            content: Some(String::new()),
            content_hash: None,
            is_partial: false,
        },
    );
    std::fs::remove_file(&book).expect("remove");
    make_fifo(&book);
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(notebook::execute(
            &json!({"notebook_path": "book.ipynb", "cell_id": "cell-a", "new_source": "x"}),
            &mut host,
        ));
    });
    let Ok(executed) = receiver.recv_timeout(Duration::from_secs(30)) else {
        release_fifo_reader(&book);
        panic!("the stale check must not read the FIFO");
    };
    let FileOutcome::Failed { message } = executed else {
        panic!("the stale notebook is refused");
    };
    assert!(message.contains("File has been modified since read"), "{message}");
}

#[test]
fn a_notebook_edit_of_identical_bytes_after_the_read_is_stale() {
    // NotebookEdit's validateInput is a plain mtime comparison with no
    // content escape, unlike Edit's.
    let root = sandbox("notebook-identical-stale");
    let book = root.path().join("book.ipynb");
    let original = serde_json::to_string_pretty(&notebook()).expect("notebook");
    let past = SystemTime::now() - Duration::from_secs(60);
    std::fs::write(&book, &original).expect("book");
    set_modified(&book, past);
    let mut host = mock_host(root.path());
    host.read_guard = false;
    seed_read(&mut host, root.path(), "book.ipynb");
    std::fs::write(&book, &original).expect("rewrite");
    set_modified(&book, SystemTime::now());
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "cell_id": "cell-a", "new_source": "z"}),
    ) else {
        panic!("an identical rewrite is stale for NotebookEdit");
    };
    assert!(message.contains("File has been modified since read"), "{message}");
    assert_eq!(std::fs::read_to_string(&book).expect("read"), original, "the file is untouched");
}

#[test]
fn a_notebook_edit_without_a_cell_id_is_refused_before_the_gate() {
    let root = sandbox("notebook-no-cell-id");
    let path = root.path().join("book.ipynb");
    std::fs::write(&path, serde_json::to_string_pretty(&notebook()).expect("notebook"))
        .expect("book");
    let before = std::fs::read(&path).expect("read");
    let mut host = mock_host(root.path());
    host.read_guard = false;
    seed_read(&mut host, root.path(), "book.ipynb");
    host.write_gate = Some(FileGate::Stop(FileStop::NeedsClassifier));
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "edit_mode": "replace", "new_source": "x"}),
    ) else {
        panic!("the missing cell id is refused");
    };
    assert!(
        message.contains("Cell ID must be specified when not inserting a new cell."),
        "{message}"
    );
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "book.ipynb", "cell_id": "zzzzzzzz", "new_source": "x"}),
    ) else {
        panic!("the missing cell is refused");
    };
    assert!(message.contains("Cell with ID \"zzzzzzzz\" not found in notebook."), "{message}");
    assert_eq!(std::fs::read(&path).expect("read"), before, "the file is byte-identical");
}

#[test]
fn the_notebook_edit_write_arms_keep_their_measured_shapes() {
    let root = sandbox("notebook-errors");
    let notebook_path = root.path().join("locked.ipynb");
    std::fs::write(&notebook_path, r#"{"cells":[],"metadata":{},"nbformat":4,"nbformat_minor":5}"#)
        .expect("notebook");
    let mut permissions = std::fs::metadata(&notebook_path).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o000);
    std::fs::set_permissions(&notebook_path, permissions).expect("chmod");
    let restore = ModeRestore::new(&notebook_path, 0o600);
    let resolved = resolve_path("locked.ipynb", root.path());
    let mtime = std::fs::metadata(&resolved)
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut host = mock_host(root.path());
    host.read_guard = false;
    host.reads.insert(
        resolved,
        ReadEntryView {
            mtime,
            offset: None,
            limit: None,
            content: Some(String::new()),
            content_hash: None,
            is_partial: false,
        },
    );
    let FileOutcome::Thrown { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "locked.ipynb", "cell_id": "0", "new_source": "x"}),
    ) else {
        panic!("the unreadable notebook throws");
    };
    assert!(
        message.starts_with(
            "<tool_use_error>Error calling tool (NotebookEdit): EACCES: permission denied, open '"
        ),
        "{message}"
    );
    drop(restore);
    std::fs::remove_file(&notebook_path).ok();

    // The write arm is a returned error with the Node spelling.
    let parent = root.path().join("ro");
    std::fs::create_dir(&parent).expect("parent");
    let writable = parent.join("note.ipynb");
    std::fs::write(
        &writable,
        r#"{"cells":[{"cell_type":"code","id":"0","source":["x"],"metadata":{},"execution_count":null,"outputs":[]}],"metadata":{},"nbformat":4,"nbformat_minor":5}"#,
    )
    .expect("notebook");
    let mut permissions = std::fs::metadata(&writable).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o400);
    std::fs::set_permissions(&writable, permissions).expect("chmod");
    let mut permissions = std::fs::metadata(&parent).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o500);
    std::fs::set_permissions(&parent, permissions).expect("chmod");
    let _restore_parent = ModeRestore::new(&parent, 0o700);
    let resolved = resolve_path("ro/note.ipynb", root.path());
    let mtime = std::fs::metadata(&resolved)
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    host.read_guard = false;
    host.reads.insert(
        resolved.clone(),
        ReadEntryView {
            mtime,
            offset: None,
            limit: None,
            content: Some(String::new()),
            content_hash: None,
            is_partial: false,
        },
    );
    let FileOutcome::Failed { message } = execute_named(
        &mut host,
        "NotebookEdit",
        &json!({"notebook_path": "ro/note.ipynb", "cell_type": "code", "edit_mode": "insert", "new_source": "y"}),
    ) else {
        panic!("the unwritable notebook is a returned error");
    };
    assert!(
        message.starts_with("EACCES: permission denied, open '")
            && message.contains(&format!("note.ipynb.tmp.{}.", std::process::id()))
            && !message.contains(&format!("'{}'", resolved.display())),
        "the in-place fallback rethrows the temp-open error: {message}"
    );
}

// ---------------------------------------------------------------------------
// Read
// ---------------------------------------------------------------------------

fn read_call(host: &mut MockHost, input: &Value) -> FileOutcome {
    read::execute(input, host, "read-tool-use", None)
}

fn read_call_counted(host: &mut MockHost, input: &Value, count: u64) -> FileOutcome {
    read::execute(input, host, "read-tool-use", Some(count))
}

fn seed_context(host: &mut MockHost, path: &Path, content: &str, mtime: SystemTime) {
    host.reads.insert(
        path.to_path_buf(),
        ReadEntryView {
            mtime,
            offset: None,
            limit: None,
            content: Some(content.to_owned()),
            content_hash: Some(content_hash(&normalize_read_content(content))),
            is_partial: false,
        },
    );
    host.seeded.insert(path.to_path_buf());
}

fn read_answered(outcome: FileOutcome) -> FileResult {
    let FileOutcome::Answered(result) = outcome else {
        panic!("the read answers: {outcome:?}");
    };
    result
}

#[test]
fn the_read_schema_pins_its_name_and_fields() {
    let read_tool = read::tool();
    assert_eq!(read_tool.name, "Read");
    assert_eq!(
        read_tool.description,
        "Reads a file from the local filesystem.\n\n- `file_path` must be an absolute path.\n- Reads up to 2000 lines by default.\n- When you already know which part of the file you need, only read that part. This can be important for larger files.\n- Results are returned using cat -n format, with line numbers starting at 1\n- Reads images (PNG, JPG, \u{2026}) and presents them visually. Reads PDFs via the `pages` parameter (e.g. \"1-5\", max 20 pages/request; required for PDFs over 10 pages). Reads Jupyter notebooks (.ipynb) as cells with outputs.\n- Reading a directory, a missing file, or an empty file returns an error or system reminder rather than content.\n- Do NOT re-read a file you just edited to verify \u{2014} Edit/Write would have errored if the change failed, and the harness tracks file state for you."
    );
    assert_eq!(
        read_tool.input_schema,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "file_path": {
                    "description": "The absolute path to the file to read",
                    "type": "string"
                },
                "offset": {
                    "description": "The line number to start reading from. Only provide if the file is too large to read at once",
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 9_007_199_254_740_991_u64
                },
                "limit": {
                    "description": "The number of lines to read. Only provide if the file is too large to read at once.",
                    "type": "integer",
                    "exclusiveMinimum": 0,
                    "maximum": 9_007_199_254_740_991_u64
                },
                "pages": {
                    "description": "Page range for PDF files (e.g., \"1-5\", \"3\", \"10-20\"). Only applicable to PDF files. Maximum 20 pages per request.",
                    "type": "string"
                }
            },
            "required": ["file_path"],
            "additionalProperties": false
        })
    );
}

#[test]
fn a_read_numbers_lines_and_counts_the_trailing_empty_line() {
    let root = sandbox("read-lines");
    std::fs::write(root.path().join("note.txt"), "one\ntwo\n").expect("note");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(&mut host, &json!({"file_path": "note.txt"})));
    assert_eq!(
        result.content,
        json!("1\tone\n2\ttwo\n3\t"),
        "the trailing newline is its own numbered line"
    );
    assert_eq!(result.tool_use_result["type"], "text");
    let resolved = resolve_path("note.txt", root.path());
    assert_eq!(
        host.nested_memories.lock().expect("memories").as_slice(),
        std::slice::from_ref(&resolved),
        "a successful read queues the nested memories of its path"
    );
    assert!(
        host.reads.get(&resolved).is_some_and(|entry| entry.offset == Some(1)
            && entry.limit.is_none()
            && !entry.is_partial),
        "the read stores its entry"
    );
}

#[test]
fn a_repeated_read_reports_the_file_unchanged() {
    let root = sandbox("read-dedup");
    std::fs::write(root.path().join("note.txt"), "one\n").expect("note");
    let mut host = mock_host(root.path());
    let input = json!({"file_path": "note.txt"});
    let first = read_answered(read_call(&mut host, &input.clone()));
    assert_eq!(first.tool_use_result["type"], "text");
    let second = read_answered(read_call(&mut host, &input));
    assert_eq!(second.content, json!(read::UNCHANGED_READ));
    assert_eq!(second.tool_use_result["type"], "file_unchanged");
}

#[test]
fn the_read_dedup_killswitch_skips_both_unchanged_answers() {
    let root = sandbox("read-dedup-gate");
    std::fs::write(root.path().join("note.txt"), "alpha-line-one\nbeta-line-two\n").expect("note");
    std::fs::write(root.path().join("CLAUDE.md"), "nested memory line\n").expect("memory");
    let seeded_path = resolve_path("CLAUDE.md", root.path());
    let seeded_mtime =
        std::fs::metadata(&seeded_path).and_then(|metadata| metadata.modified()).expect("mtime");
    for disabled in [false, true] {
        let mut host = mock_host(root.path());
        host.dedup_killswitch = disabled;
        let input = json!({"file_path": "note.txt"});
        let _ = read_call(&mut host, &input.clone());
        let result = read_answered(read_call(&mut host, &input));
        if disabled {
            assert_eq!(result.tool_use_result["type"], "text", "{disabled}");
            assert!(
                result.content.as_str().is_some_and(|text| text.contains("alpha-line-one")),
                "{disabled}: {}",
                result.content
            );
        } else {
            assert_eq!(result.tool_use_result["type"], "file_unchanged", "{disabled}");
            assert_eq!(result.content, json!(read::UNCHANGED_READ), "{disabled}");
        }

        let mut host = mock_host(root.path());
        host.dedup_killswitch = disabled;
        seed_context(&mut host, &seeded_path, "nested memory line\n", seeded_mtime);
        let result = read_answered(read_call(&mut host, &json!({"file_path": "CLAUDE.md"})));
        if disabled {
            assert_eq!(result.tool_use_result["type"], "text", "{disabled}");
            assert!(
                result.content.as_str().is_some_and(|text| text.contains("nested memory line")),
                "{disabled}: {}",
                result.content
            );
        } else {
            assert_eq!(result.tool_use_result["type"], "file_unchanged", "{disabled}");
            assert_eq!(result.tool_use_result["source"], "seeded", "{disabled}");
            assert!(
                result.content.as_str().is_some_and(|text| text
                    .starts_with("<system-reminder>This file is already in your context")),
                "{disabled}: {}",
                result.content
            );
        }
    }
}

#[test]
fn a_seeded_context_entry_answers_a_whole_read_with_the_reminder() {
    let root = sandbox("read-seeded-context");
    std::fs::write(root.path().join("CLAUDE.md"), "memory line\n").expect("memory");
    let path = resolve_path("CLAUDE.md", root.path());
    let mtime = std::fs::metadata(&path).and_then(|metadata| metadata.modified()).expect("mtime");
    let mut host = mock_host(root.path());
    seed_context(&mut host, &path, "memory line\n", mtime);
    let result = read_answered(read_call(&mut host, &json!({"file_path": "CLAUDE.md"})));
    assert_eq!(
        result.content,
        json!(format!(
            "<system-reminder>This file is already in your context (see \"Contents of {}\" above) and has not changed on disk. Use that content instead of re-reading.</system-reminder>",
            path.display()
        )),
        "the whole read names the attachment's Contents block"
    );
    assert_eq!(result.tool_use_result["type"], "file_unchanged");
    assert_eq!(result.tool_use_result["source"], "seeded");
    assert_eq!(result.tool_use_result["file"]["filePath"], json!(path.to_string_lossy()));
    // A windowed read is not the whole-file dedup: it returns the content
    // and replaces the seed, so the next whole read is a fresh read.
    let windowed = read_answered(read_call(
        &mut host,
        &json!({"file_path": "CLAUDE.md", "offset": 1, "limit": 1}),
    ));
    assert_eq!(windowed.tool_use_result["type"], "text");
    let after = read_answered(read_call(&mut host, &json!({"file_path": "CLAUDE.md"})));
    assert_eq!(after.tool_use_result["type"], "text", "the windowed read replaced the seed");
}

#[test]
fn a_seeded_context_entry_notices_a_changed_file() {
    let root = sandbox("read-seeded-stale");
    std::fs::write(root.path().join("CLAUDE.md"), "memory line\n").expect("memory");
    let path = resolve_path("CLAUDE.md", root.path());
    let mtime = std::fs::metadata(&path).and_then(|metadata| metadata.modified()).expect("mtime");
    let mut host = mock_host(root.path());
    seed_context(&mut host, &path, "memory line\n", mtime);
    std::fs::write(root.path().join("CLAUDE.md"), "changed memory\n").expect("changed");
    set_modified(&path, SystemTime::now() + Duration::from_secs(5));
    let result = read_answered(read_call(&mut host, &json!({"file_path": "CLAUDE.md"})));
    assert_eq!(result.tool_use_result["type"], "text", "a newer mtime defeats the seeded reminder");
}

#[test]
fn a_ranged_read_selects_lines_and_reports_the_start() {
    let root = sandbox("read-range");
    std::fs::write(root.path().join("five.txt"), "l1\nl2\nl3\nl4\nl5\n").expect("five");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(
        &mut host,
        &json!({"file_path": "five.txt", "offset": 2, "limit": 2}),
    ));
    assert_eq!(result.content, json!("2\tl2\n3\tl3"));
    assert_eq!(result.tool_use_result["file"]["startLine"], 2);
    assert_eq!(result.tool_use_result["file"]["numLines"], 2);
    assert_eq!(result.tool_use_result["file"]["totalLines"], 6);
}

#[test]
fn a_read_offset_zero_numbers_from_zero() {
    let root = sandbox("read-zero");
    std::fs::write(root.path().join("five.txt"), "l1\nl2\n").expect("five");
    let mut host = mock_host(root.path());
    let result =
        read_answered(read_call(&mut host, &json!({"file_path": "five.txt", "offset": 0})));
    assert_eq!(result.content, json!("0\tl1\n1\tl2\n2\t"));
}

#[test]
fn a_utf8_bom_is_stripped_before_numbering() {
    let root = sandbox("read-bom");
    std::fs::write(root.path().join("bom.txt"), "\u{feff}first\nsecond\n").expect("bom");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(&mut host, &json!({"file_path": "bom.txt"})));
    assert_eq!(result.content, json!("1\tfirst\n2\tsecond\n3\t"));
}

#[test]
fn the_read_error_branches_match_the_reference() {
    let root = sandbox("read-errors");
    std::fs::create_dir_all(root.path().join("dir")).expect("dir");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "nope"}))
    else {
        panic!("a missing file fails");
    };
    assert!(
        message.starts_with("File does not exist. Note: your current working directory is "),
        "{message}"
    );
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "dir"})) else {
        panic!("a directory fails");
    };
    assert!(message.starts_with("EISDIR: illegal operation on a directory, read '"));
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "a.zip"}))
    else {
        panic!("a binary extension fails");
    };
    assert_eq!(
        message,
        "<tool_use_error>This tool cannot read binary files. The file appears to be a binary .zip file. Please use appropriate tools for binary file analysis.</tool_use_error>"
    );
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"offset": 1})) else {
        panic!("a missing file_path fails validation");
    };
    assert_eq!(
        message,
        "<tool_use_error>InputValidationError: Read failed due to the following issue:\nThe parameter `file_path` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
}

#[test]
fn the_read_checks_devices_and_binary_extensions_before_the_gate() {
    let root = sandbox("read-order");
    let mut host = mock_host(root.path());
    host.read_gate = Some(FileGate::Stop(FileStop::DeniedHard {
        message: "<tool_use_error>denied by settings</tool_use_error>".to_owned(),
    }));
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "/dev/zero"}))
    else {
        panic!("a device file is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>Cannot read '/dev/zero': this device file would block or produce infinite output.</tool_use_error>"
    );
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "a.zip"}))
    else {
        panic!("a binary extension is refused");
    };
    assert!(
        message.contains("This tool cannot read binary files.") && message.contains(".zip"),
        "{message}"
    );
}

#[test]
fn a_read_gate_stop_returns_the_gate_outcome_and_an_allowed_missing_read_queues_rules() {
    let root = sandbox("read-gate");
    let mut host = mock_host(root.path());
    let ask = FilePermissionAsk {
        tool_name: "Read".to_owned(),
        input: json!({"file_path": "missing.txt"}),
        message: Some("Forge requested permissions to read from missing.txt".to_owned()),
        description: None,
        suggestions: vec![json!({"type": "addRules"})],
        omit_suggestions: false,
        reason: Some(("mode", String::new())),
        blocked_path: None,
        requires_user_interaction: false,
        suppress_always_allow_rule: false,
        matched_ask_rule: None,
    };
    host.read_gate = Some(FileGate::Stop(FileStop::NeedsPermission(ask.clone())));
    let outcome = read_call(&mut host, &json!({"file_path": "missing.txt"}));
    assert_eq!(outcome, FileOutcome::Gate(FileStop::NeedsPermission(ask)));
    assert!(
        host.conditional_rules.lock().expect("rules").is_empty(),
        "a gate stop runs before the conditional rules queue"
    );
    assert!(host.reads.is_empty(), "a gate stop stores no read entry");
    host.read_gate = None;
    let FileOutcome::Failed { message } =
        read_call(&mut host, &json!({"file_path": "missing.txt"}))
    else {
        panic!("the allowed missing read fails");
    };
    assert!(message.starts_with("File does not exist. Note:"), "{message}");
    assert_eq!(
        host.conditional_rules.lock().expect("rules").as_slice(),
        &[resolve_path("missing.txt", root.path())],
        "an allowed read activates the conditional rules before the stat"
    );
}

#[test]
fn the_unchanged_read_needs_the_same_range() {
    let root = sandbox("read-unchanged");
    std::fs::write(root.path().join("five.txt"), "l1\nl2\nl3\n").expect("five");
    let mut host = mock_host(root.path());
    let _ = read_answered(read_call(&mut host, &json!({"file_path": "five.txt", "limit": 1})));
    let second = read_answered(read_call(&mut host, &json!({"file_path": "five.txt", "limit": 2})));
    assert_eq!(second.tool_use_result["type"], "text", "a different range is a real read");
    let third = read_answered(read_call(&mut host, &json!({"file_path": "five.txt", "limit": 2})));
    assert_eq!(third.tool_use_result["type"], "file_unchanged");
}

#[test]
fn the_read_length_parameter_is_accepted() {
    let root = sandbox("read-length");
    std::fs::write(root.path().join("f.txt"), "a\nb\nc\n").expect("file");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(&mut host, &json!({"file_path": "f.txt", "length": 1})));
    assert_eq!(result.content, json!("1\ta"));
}

#[test]
fn a_fifo_reads_as_empty_without_blocking() {
    let root = sandbox("read-fifo");
    let fifo = root.path().join("fifo");
    make_fifo(&fifo);
    let (sender, receiver) = std::sync::mpsc::channel();
    let cwd = root.path().to_path_buf();
    std::thread::spawn(move || {
        let mut host = mock_host(&cwd);
        let _ = sender.send(read_call(&mut host, &json!({"file_path": "fifo"})));
    });
    let Ok(outcome) = receiver.recv_timeout(Duration::from_secs(30)) else {
        release_fifo_reader(&fifo);
        panic!("a FIFO read must not block");
    };
    let result = read_answered(outcome);
    assert_eq!(
        result.content,
        json!(
            "<system-reminder>Warning: the file exists but the contents are empty.</system-reminder>"
        )
    );
}

#[test]
fn a_utf16le_file_reads_raw_bytes_lossily() {
    let root = sandbox("read-utf16le");
    let mut bytes = vec![0xff, 0xfe];
    for unit in "hello\n".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(root.path().join("u16.txt"), &bytes).expect("utf16");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(&mut host, &json!({"file_path": "u16.txt"})));
    // Read shows the raw bytes lossily, not the decoded text.
    assert_eq!(result.content, json!("1\t\u{fffd}\u{fffd}h\0e\0l\0l\0o\0\n2\t\0"));
}

#[test]
fn the_pdf_page_range_parser_follows_the_reference() {
    assert_eq!(read::parse_pages_range("1-5"), Some((1, Some(5))));
    assert_eq!(read::parse_pages_range(" 3 "), Some((3, Some(3))));
    assert_eq!(read::parse_pages_range("10-20"), Some((10, Some(20))));
    assert_eq!(read::parse_pages_range("5-"), Some((5, None)));
    assert_eq!(read::parse_pages_range("1-2-3"), Some((1, Some(2))));
    assert_eq!(read::parse_pages_range(""), None);
    assert_eq!(read::parse_pages_range("0"), None);
    assert_eq!(read::parse_pages_range("5-2"), None);
    assert_eq!(read::parse_pages_range("bogus"), None);
    assert_eq!(read::parse_pages_range("2abc"), Some((2, Some(2))));
    assert_eq!(read::pdf_range_description(99, Some(99)), "page 99");
    assert_eq!(read::pdf_range_description(5, Some(9)), "pages 5-9");
    assert_eq!(read::pdf_range_description(5, None), "pages 5-end");
}

#[test]
fn the_file_root_exports_the_image_extensions() {
    assert_eq!(crate::native::file::IMAGE_EXTENSIONS, &[".png", ".jpg", ".jpeg", ".gif", ".webp"]);
}

#[test]
fn image_headers_and_base64_follow_the_reference() {
    assert_eq!(read::base64_encode(b"hello"), "aGVsbG8=");
    assert_eq!(read::base64_encode(b"foobar"), "Zm9vYmFy");
    assert_eq!(read::base64_encode(b""), "");
    assert_eq!(read::base64_decode("aGVsbG8=").expect("decode"), b"hello");
    assert_eq!(read::base64_decode("Zm9vYmFy").expect("decode"), b"foobar");
    assert_eq!(read::base64_decode("YQ==trailing").expect("decode"), b"a");
    assert!(read::base64_decode("not base64!").is_err());
    let png = [
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 2, 0, 0, 0, 3,
    ];
    assert_eq!(read::image_mime(&png), Some("image/png"));
    assert_eq!(read::image_dimensions(&png), Some((2, 3)));
    let gif = b"GIF89a\x05\x00\x06\x00";
    assert_eq!(read::image_mime(gif), Some("image/gif"));
    assert_eq!(read::image_dimensions(gif), Some((5, 6)));
    assert_eq!(read::image_mime(b"%PDF-1.4"), None);
    assert_eq!(read::describe_bytes(b"%PDF-1.4"), "PDF document");
    assert_eq!(
        read::describe_bytes(b"not an image"),
        "unrecognized bytes (hex: 6e 6f 74 20 61 6e 20 69)"
    );
    assert_eq!(
        read::describe_bytes(b"<!doctype html><html>"),
        "HTML document (starts with \"<!doctype html><html>\")"
    );
    assert_eq!(read::text_block("hi"), json!({"type": "text", "text": "hi"}));
}

#[test]
fn the_read_image_block_keeps_the_reference_key_order() {
    let result = read_answered(read::image_block_result(b"a", "image/png", 1, None));
    assert_eq!(
        serde_json::to_string(&result.content[0]).expect("the block serializes"),
        r#"{"type":"image","source":{"type":"base64","data":"YQ==","media_type":"image/png"}}"#
    );
}

fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes =
        vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes
}

#[test]
fn the_read_image_result_passes_through_without_processing() {
    let root = sandbox("read-image-result");
    let host = mock_host(root.path());
    let fixture = png_header(2, 3);
    let result = read_answered(read::image_result(&fixture, "photo.png", &host));
    assert_eq!(result.content[0]["type"], "image");
    assert_eq!(result.content[0]["source"]["media_type"], "image/png");
    assert_eq!(result.content[0]["source"]["data"], json!(read::base64_encode(&fixture)));
    assert_eq!(result.tool_use_result["type"], "image");
    assert_eq!(result.tool_use_result["file"]["base64"], json!(read::base64_encode(&fixture)));
    assert_eq!(result.tool_use_result["file"]["originalSize"], fixture.len());
    assert_eq!(
        result.tool_use_result["file"].get("dimensions"),
        None,
        "the fallback carries no resize dimensions"
    );
}

#[test]
fn the_read_image_result_uses_the_host_pipeline() {
    let root = sandbox("read-image-pipeline");
    let mut host = mock_host(root.path());
    host.processed_image = Some(ImageProcessing::Image {
        bytes: vec![1, 2, 3],
        media_type: "image/jpeg",
        dimensions: ImageDimensions {
            original_width: 10,
            original_height: 8,
            display_width: 5,
            display_height: 4,
        },
    });
    let result = read_answered(read::image_result(&png_header(10, 8), "photo.png", &host));
    assert_eq!(result.content[0]["source"]["media_type"], "image/jpeg");
    assert_eq!(result.content[0]["source"]["data"], "AQID");
    assert_eq!(
        result.tool_use_result["file"]["dimensions"],
        json!({
            "originalWidth": 10,
            "originalHeight": 8,
            "displayWidth": 5,
            "displayHeight": 4,
        })
    );
}

#[test]
fn the_read_image_refusals_match_the_reference() {
    let root = sandbox("read-image-refusals");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } = read::image_result(b"not an image", "photo.png", &host)
    else {
        panic!("a non-image content is refused");
    };
    assert!(
        message.starts_with(
            "File has an image extension but its content is not a valid PNG/JPEG/GIF/WebP. Detected: unrecognized bytes (hex: 6e 6f 74 20 61 6e 20 69)"
        ),
        "{message}"
    );
    let FileOutcome::Failed { message } = read::image_result(b"\x89PNG", "photo.png", &host) else {
        panic!("an unreadable header is refused");
    };
    assert!(
        message.starts_with(
            "Unable to resize image \u{2014} image processing is unavailable and dimensions could not be read from the file header."
        ),
        "{message}"
    );
    let FileOutcome::Failed { message } =
        read::image_result(&png_header(3000, 600), "photo.png", &host)
    else {
        panic!("an over-budget image is refused");
    };
    assert!(
        message.contains("dimensions exceed the 1568x1568px limit and image processing failed"),
        "{message}"
    );
    host.max_base64_size = 1;
    let fixture = png_header(2, 3);
    let FileOutcome::Failed { message } = read::image_result(&fixture, "photo.png", &host) else {
        panic!("an over-base64 image is refused");
    };
    assert!(
        message.contains(&format!(
            "Unable to resize image ({} bytes raw, {} bytes base64). The image exceeds the 1 bytes API limit and compression failed.",
            fixture.len(),
            read::base64_encode(&fixture).len()
        )),
        "{message}"
    );
}

#[test]
fn an_oversized_notebook_read_is_refused_by_the_token_cap() {
    let root = sandbox("notebook-cap");
    let mut book = notebook();
    book["cells"][1]["source"] = json!(["x".repeat(120_000)]);
    std::fs::write(root.path().join("book.ipynb"), book.to_string()).expect("book");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "book.ipynb"}))
    else {
        panic!("an oversized notebook is refused");
    };
    assert!(
        message.starts_with("File content (")
            && message.contains("exceeds maximum allowed tokens (25000)"),
        "{message}"
    );
    assert!(
        !host.reads.contains_key(&resolve_path("book.ipynb", root.path())),
        "a refused read seeds nothing, so the restore never sees it"
    );
}

#[test]
fn an_astral_notebook_over_the_token_cap_is_refused() {
    let root = sandbox("notebook-utf16-cap");
    let book = json!({
        "cells": [{
            "cell_type": "code",
            "id": "c1",
            "source": ["\u{1F600}".repeat(50_002)],
            "metadata": {},
            "outputs": [],
            "execution_count": null,
        }],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    });
    std::fs::write(root.path().join("book.ipynb"), book.to_string()).expect("book");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "book.ipynb"}))
    else {
        panic!("an astral notebook over the cap is refused");
    };
    assert!(
        message.contains("File content (25018 tokens) exceeds maximum allowed tokens (25000)"),
        "{message}"
    );
}

#[test]
fn a_rendered_notebook_over_256kb_is_refused_by_size() {
    let root = sandbox("notebook-content-cap");
    let book = json!({
        "cells": [{
            "cell_type": "code",
            "id": "c1",
            "source": ["a".repeat(269_900)],
            "metadata": {},
            "outputs": [],
            "execution_count": null,
        }],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    });
    std::fs::write(root.path().join("book.ipynb"), book.to_string()).expect("book");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "book.ipynb"}))
    else {
        panic!("a rendered notebook over 256KB is refused");
    };
    assert!(
        message.starts_with("Notebook content (")
            && message.contains(
                ") exceeds maximum allowed size (256KB). Use Bash with jq to read specific portions:"
            ),
        "{message}"
    );
}

#[test]
fn a_counted_notebook_over_the_token_cap_is_refused_by_the_count() {
    let root = sandbox("notebook-counted-cap");
    let book = json!({
        "cells": [{
            "cell_type": "code",
            "id": "c1",
            "source": ["\u{1F600}".repeat(40_000)],
            "metadata": {},
            "outputs": [],
            "execution_count": null,
        }],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    });
    std::fs::write(root.path().join("book.ipynb"), book.to_string()).expect("book");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } =
        read_call_counted(&mut host, &json!({"file_path": "book.ipynb"}), 26_000)
    else {
        panic!("the posted count over the cap refuses");
    };
    assert!(
        message.contains("File content (26000 tokens) exceeds maximum allowed tokens (25000)"),
        "{message}"
    );
}

#[test]
fn a_notebook_read_renders_cells_and_outputs() {
    let root = sandbox("notebook-read");
    std::fs::write(
        root.path().join("book.ipynb"),
        serde_json::to_string_pretty(&notebook()).expect("notebook"),
    )
    .expect("book");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(&mut host, &json!({"file_path": "book.ipynb"})));
    assert_eq!(
        result.content[0]["text"],
        "<cell id=\"cell-a\">print('hello')\n</cell id=\"cell-a\">\n\nhello\n\n<cell id=\"cell-b\"><cell_type>markdown</cell_type># Title\n</cell id=\"cell-b\">"
    );
    assert_eq!(result.tool_use_result["type"], "notebook");
    assert_eq!(
        result.tool_use_result["file"]["cells"][0],
        json!({
            "cellType": "code",
            "source": "print('hello')\n",
            "execution_count": 1,
            "cell_id": "cell-a",
            "language": "python",
            "outputs": [{"output_type": "stream", "text": "hello\n"}],
        })
    );
    let entry = host
        .reads
        .get(&resolve_path("book.ipynb", root.path()))
        .expect("the notebook read seeds an entry");
    assert!(
        entry.content_hash.is_some()
            && entry.content.as_deref().is_some_and(|text| !text.is_empty()),
        "every read entry keeps a content hash"
    );
}

#[test]
fn the_notebook_render_keeps_truthy_execution_counts_verbatim() {
    let root = sandbox("notebook-exec-count");
    let book = json!({
        "cells": [
            {"cell_type": "code", "id": "a", "source": ["0"], "metadata": {}, "outputs": [], "execution_count": 0},
            {"cell_type": "code", "id": "b", "source": ["7"], "metadata": {}, "outputs": [], "execution_count": "7"},
            {"cell_type": "code", "id": "c", "source": ["[1]"], "metadata": {}, "outputs": [], "execution_count": [1]},
            {"cell_type": "code", "id": "d", "source": ["5"], "metadata": {}, "outputs": [], "execution_count": 5},
        ],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    });
    std::fs::write(root.path().join("book.ipynb"), book.to_string()).expect("book");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(&mut host, &json!({"file_path": "book.ipynb"})));
    let cells = &result.tool_use_result["file"]["cells"];
    assert_eq!(cells[0].get("execution_count"), None);
    assert_eq!(cells[1]["execution_count"], json!("7"));
    assert_eq!(cells[2]["execution_count"], json!([1]));
    assert_eq!(cells[3]["execution_count"], json!(5));
}

#[test]
fn a_malformed_notebook_reports_the_jsc_parse_sentence() {
    let root = sandbox("notebook-parse-sentence");
    let mut host = mock_host(root.path());
    std::fs::write(root.path().join("truncated.ipynb"), "{\"cells\": [").expect("book");
    let FileOutcome::Failed { message } =
        read_call(&mut host, &json!({"file_path": "truncated.ipynb"}))
    else {
        panic!("a truncated notebook is refused");
    };
    assert_eq!(
        message,
        "Notebook file is not valid JSON (it may be truncated, corrupted, or still being written): JSON Parse error: Unexpected EOF"
    );
    std::fs::write(root.path().join("garbage.ipynb"), "{\"cells\":[]}\nxx").expect("book");
    let FileOutcome::Failed { message } =
        read_call(&mut host, &json!({"file_path": "garbage.ipynb"}))
    else {
        panic!("a notebook with trailing garbage is refused");
    };
    assert_eq!(
        message,
        "Notebook file is not valid JSON (it may be truncated, corrupted, or still being written): JSON Parse error: Unable to parse JSON string"
    );
    assert_eq!(
        read::notebook_render("{\"cells\": \"nope\"}", &host).err(),
        Some(notebook::NOTEBOOK_INVALID.to_owned())
    );
}

#[test]
fn the_host_free_notebook_render_uses_the_parse_error_callback() {
    let notebook = json!({
        "cells": [{
            "cell_type": "code",
            "id": "cell-a",
            "source": "print(1)\n",
            "metadata": {},
            "outputs": [],
            "execution_count": 1,
        }],
        "metadata": {"language_info": {"name": "python"}},
    });
    let render = crate::native::file::notebook_render_with(
        &notebook.to_string(),
        &|_: &str, _: &serde_json::Error| "unused".to_owned(),
    )
    .expect("the notebook renders");
    assert_eq!(render.cells.len(), 1);
    assert_eq!(render.blocks[0]["type"], "text");
    let body = "{\"cells\": [";
    let error =
        crate::native::file::notebook_render_with(body, &|seen: &str, _: &serde_json::Error| {
            assert_eq!(seen, body);
            "sentinel parse error".to_owned()
        })
        .err()
        .expect("a truncated notebook is refused");
    assert_eq!(
        error,
        "Notebook file is not valid JSON (it may be truncated, corrupted, or still being written): JSON Parse error: sentinel parse error"
    );
}

#[test]
fn a_notebook_cell_output_over_10k_is_replaced() {
    let root = sandbox("notebook-output-cap");
    for (name, length, replaced) in
        [("whole.ipynb", 10_000usize, false), ("capped.ipynb", 10_001usize, true)]
    {
        let book = json!({
            "cells": [{
                "cell_type": "code",
                "id": "c1",
                "source": ["run()"],
                "metadata": {},
                "outputs": [{"output_type": "stream", "name": "stdout", "text": ["x".repeat(length)]}],
                "execution_count": 1,
            }],
            "metadata": {},
            "nbformat": 4,
            "nbformat_minor": 5,
        });
        std::fs::write(root.path().join(name), book.to_string()).expect("book");
        let mut host = mock_host(root.path());
        let result = read_answered(read_call(&mut host, &json!({"file_path": name})));
        let cell = &result.tool_use_result["file"]["cells"][0];
        if replaced {
            assert_eq!(
                cell["outputs"][0]["text"],
                json!(
                    "Outputs are too large to include. Use Bash with: cat <notebook_path> | jq '.cells[0].outputs'"
                )
            );
        } else {
            assert_eq!(cell["outputs"][0]["text"].as_str().map(str::len), Some(10_000));
        }
    }
}

#[test]
fn a_notebook_render_renders_an_image_output_as_blocks() {
    let root = sandbox("notebook-render-image");
    let host = mock_host(root.path());
    let notebook = json!({
        "cells": [{
            "cell_type": "code",
            "execution_count": 1,
            "id": "cell-a",
            "metadata": {},
            "source": "plot()\n",
            "outputs": [{
                "output_type": "display_data",
                "data": {
                    "image/png": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
                }
            }],
        }],
        "metadata": {"language_info": {"name": "python"}},
        "nbformat": 4,
        "nbformat_minor": 5,
    });
    let render = read::notebook_render(&notebook.to_string(), &host).expect("the notebook renders");
    assert_eq!(render.cells[0]["outputs"][0]["image"]["media_type"], "image/png");
    assert_eq!(
        render.cells[0]["outputs"][0]["image"]["image_data"],
        json!(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
        )
    );
    assert_eq!(render.blocks[0]["type"], "text");
    assert!(
        render.blocks[0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("<cell id=\"cell-a\">plot()\n")),
        "{}",
        render.blocks[0]
    );
    assert_eq!(render.blocks[1]["type"], "image");
    assert_eq!(render.blocks[1]["source"]["media_type"], "image/png");
    assert_eq!(
        render.blocks[1]["source"]["data"],
        json!(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
        )
    );
}

#[test]
fn a_read_of_a_fifo_notebook_is_refused_without_a_blocking_read() {
    let root = sandbox("read-fifo-notebook");
    let fifo = root.path().join("pipe.ipynb");
    make_fifo(&fifo);
    let (sender, receiver) = std::sync::mpsc::channel();
    let cwd = root.path().to_path_buf();
    std::thread::spawn(move || {
        let mut host = mock_host(&cwd);
        let _ = sender.send(read_call(&mut host, &json!({"file_path": "pipe.ipynb"})));
    });
    let Ok(outcome) = receiver.recv_timeout(Duration::from_secs(30)) else {
        release_fifo_reader(&fifo);
        panic!("a FIFO notebook must not block the read");
    };
    let FileOutcome::Failed { message } = outcome else {
        panic!("the FIFO notebook read is refused");
    };
    assert_eq!(message, "Notebook path is not a regular file (device, FIFO, or socket).");
}

#[test]
fn a_directory_named_ipynb_reaches_the_notebook_reader() {
    let root = sandbox("read-directory-ipynb");
    std::fs::create_dir_all(root.path().join("dir.ipynb")).expect("dir");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "dir.ipynb"}))
    else {
        panic!("the directory notebook fails the parse");
    };
    assert!(message.starts_with("Notebook file is not valid JSON"), "{message}");
    assert!(!message.contains("EISDIR"), "{message}");
}

#[test]
fn a_whole_read_over_the_token_cap_pages_at_the_measured_cap() {
    let root = sandbox("read-token-cap");
    std::fs::write(root.path().join("big.txt"), "a".repeat(100_004)).expect("big");
    let mut host = mock_host(root.path());
    let result =
        read_answered(read::execute(&json!({"file_path": "big.txt"}), &mut host, "tool-1", None));
    let file = &result.tool_use_result["file"];
    assert_eq!(file["truncatedByTokenCap"], json!(true));
    assert_eq!(file["numLines"], json!(1));
    assert_eq!(file["startLine"], json!(1));
    assert_eq!(
        file["content"].as_str().map(str::len),
        Some(85_000),
        "the character fallback budget (cap * chars-per-token * 0.85)"
    );
    let notices = host.read_notices.lock().expect("notices").clone();
    assert!(
        notices.iter().any(|(id, notice)| id == "tool-1"
            && notice.contains(
                "showing the first 85000 of 100004 characters (25001 tokens, cap 25000)"
            )
            && notice.contains("cannot be paginated by line")),
        "{notices:?}"
    );
}

#[test]
fn a_multi_line_read_pages_at_the_measured_arithmetic() {
    use std::fmt::Write as _;

    let root = sandbox("read-token-page");
    let body: String = (0..2000).fold(String::new(), |mut body, index| {
        let _ = writeln!(body, "line {index} {}", "x".repeat(40));
        body
    });
    std::fs::write(root.path().join("big.txt"), &body).expect("big");
    let mut host = mock_host(root.path());
    host.token_cap = 200.0;
    let result =
        read_answered(read_call_counted(&mut host, &json!({"file_path": "big.txt"}), 25_223));
    let file = &result.tool_use_result["file"];
    assert_eq!(file["truncatedByTokenCap"], json!(true));
    assert_eq!(file["numLines"], json!(13));
    assert_eq!(file["totalLines"], json!(2001));
    assert_eq!(file["content"].as_str().map(str::len), Some(626));
    let notices = host.read_notices.lock().expect("notices").clone();
    assert!(
        notices.iter().any(|(_, notice)| notice.contains(
            "showing lines 1-13 of 2001 total (25223 tokens, cap 200). Call Read with offset=14 limit=13 for the next page, or Grep to find a specific section."
        )),
        "{notices:?}"
    );
    let FileOutcome::Failed { message } =
        read_call_counted(&mut host, &json!({"file_path": "big.txt", "limit": 2000}), 30_000)
    else {
        panic!("a ranged read over the cap refuses");
    };
    assert!(
        message.contains("File content (30000 tokens) exceeds maximum allowed tokens (200)"),
        "{message}"
    );
}

#[test]
fn a_whole_read_over_the_token_cap_pages_by_utf16_units() {
    let root = sandbox("read-token-cap-utf16");
    let astral = format!("{}\n", "\u{1F600}".repeat(5)).repeat(9_500);
    let mixed = format!("{}\n", "a".repeat(20)).repeat(4_750)
        + &format!("{}\n", "\u{1F600}".repeat(5)).repeat(4_750);
    let mut host = mock_host(root.path());
    for (name, body, lines, total, tokens) in
        [("astral.txt", astral, 7_728, 9_501, 26_125), ("mixed.txt", mixed, 3_719, 9_501, 38_000)]
    {
        std::fs::write(root.path().join(name), body).expect("fixture");
        let result = read_answered(read_call(&mut host, &json!({"file_path": name})));
        let file = &result.tool_use_result["file"];
        assert_eq!(file["truncatedByTokenCap"], json!(true), "{name}");
        assert_eq!(file["numLines"], json!(lines), "{name}");
        assert_eq!(file["totalLines"], json!(total), "{name}");
        let notices = host.read_notices.lock().expect("notices").clone();
        assert!(
            notices.iter().any(|(_, notice)| notice.contains(&format!(
                "showing lines 1-{lines} of {total} total ({tokens} tokens, cap 25000)"
            ))),
            "{name}: {notices:?}"
        );
        host.read_notices.lock().expect("notices").clear();
    }
}

#[test]
fn a_json_read_pages_at_the_halved_estimate() {
    let root = sandbox("read-json-divisor");
    let line = "  \"key\": \"abcdefghijklmnopqrstuvwxyz0123456789\",\n";
    let body = line.repeat(1_400);
    std::fs::write(root.path().join("data.json"), &body).expect("json");
    std::fs::write(root.path().join("data.txt"), &body).expect("txt");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(&mut host, &json!({"file_path": "data.json"})));
    let file = &result.tool_use_result["file"];
    assert_eq!(file["truncatedByTokenCap"], json!(true));
    assert_eq!(file["numLines"], json!(867));
    assert_eq!(file["totalLines"], json!(1401));
    let notices = host.read_notices.lock().expect("notices").clone();
    assert!(
        notices.iter().any(|(_, notice)| notice
            .contains("showing lines 1-867 of 1401 total (34300 tokens, cap 25000)")),
        "{notices:?}"
    );
    let result = read_answered(read_call(&mut host, &json!({"file_path": "data.txt"})));
    assert_eq!(result.tool_use_result["file"].get("truncatedByTokenCap"), None);
}

#[test]
fn the_utf16_character_budget_drops_a_split_surrogate() {
    let root = sandbox("read-token-cap-utf16-char");
    // 100,005 UTF-16 units on one line, 200,009 bytes: the 85,000-unit
    // budget lands inside an emoji pair, whose dangling high surrogate is
    // dropped.
    let body = format!("x{}", "\u{1F600}".repeat(50_002));
    std::fs::write(root.path().join("wide.txt"), &body).expect("wide");
    let mut host = mock_host(root.path());
    let result = read_answered(read_call(&mut host, &json!({"file_path": "wide.txt"})));
    let file = &result.tool_use_result["file"];
    assert_eq!(file["truncatedByTokenCap"], json!(true));
    assert_eq!(file["numLines"], json!(1));
    let shown = file["content"].as_str().expect("content");
    assert_eq!(
        shown.encode_utf16().count(),
        84_999,
        "the character budget counts UTF-16 units, a split pair's high surrogate dropped"
    );
    assert_eq!(shown.chars().count(), 42_500, "one ASCII unit plus 42,499 whole emoji");
    let notices = host.read_notices.lock().expect("notices").clone();
    assert!(
        notices.iter().any(|(_, notice)| notice
            .contains("showing the first 84999 of 100005 characters (25001 tokens, cap 25000)")),
        "{notices:?}"
    );
}

#[test]
fn a_whole_file_read_over_the_size_cap_is_refused() {
    let root = sandbox("read-size-cap");
    // Three long lines keep a ranged read under the token cap while the
    // whole file is over 256 KB.
    let line = "a".repeat(87_382);
    std::fs::write(root.path().join("big.txt"), [line.as_str(); 3].join("\n")).expect("big");
    let mut host = mock_host(root.path());
    let FileOutcome::Failed { message } = read_call(&mut host, &json!({"file_path": "big.txt"}))
    else {
        panic!("the whole-file size cap refuses the read");
    };
    assert!(message.contains("exceeds maximum allowed size (256KB)"), "{message}");
    // The size is the reference's `Dt` rendering, not a whole-KB round:
    // 600,000 bytes is 585.9375KB and prints as `585.9KB`.
    std::fs::write(root.path().join("fractional.txt"), "a".repeat(600_000)).expect("fractional");
    let FileOutcome::Failed { message } =
        read_call(&mut host, &json!({"file_path": "fractional.txt"}))
    else {
        panic!("the whole-file size cap refuses the fractional read");
    };
    assert!(message.contains("File content (585.9KB)"), "{message}");
    // Exactly at the size cap is not over it: the read reaches the token
    // page instead of the size cap (measured 2026-11-25: a single
    // 262,144-character line pages to its first 85,000 characters).
    std::fs::write(root.path().join("exact.txt"), "a".repeat(262_144)).expect("exact");
    let result = read_answered(read_call(&mut host, &json!({"file_path": "exact.txt"})));
    let file = &result.tool_use_result["file"];
    assert_eq!(file["truncatedByTokenCap"], json!(true));
    assert_eq!(file["content"].as_str().map(str::len), Some(85_000));
    let notices = host.read_notices.lock().expect("notices").clone();
    assert!(
        notices.iter().any(|(_, notice)| notice
            .contains("showing the first 85000 of 262144 characters (65536 tokens, cap 25000)")),
        "{notices:?}"
    );
    // A ranged read is not a whole-file read and is not capped this way.
    assert!(
        matches!(
            read_call(&mut host, &json!({"file_path": "big.txt", "limit": 1})),
            FileOutcome::Answered(_)
        ),
        "a ranged read skips the whole-file cap"
    );
}
