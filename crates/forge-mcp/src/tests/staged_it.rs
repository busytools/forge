//! End-to-end tests for the staged `mcp_call` file lane: `{{out:NAME}}`
//! token substitution, the staged output collection refusals (hard-linked and
//! over-cap outputs) and the lane-root checks.
//!
//! Production's lane root is the fixed `/working` sync root: `run_staged_call`
//! validates lane paths under it and reads and writes under it, so the
//! production tests drive everything up to that root from a temp directory and
//! assert the refusals that happen before it; no test writes under `/`. The
//! `run_staged_call_in` seam takes the lane root beside the staging base, so
//! the lane-root test keeps its input and output files inside a temp dir.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::client::Client;
use crate::config::McpHost;
use crate::control::staged::{
    STAGED_CANCELLED_DETAIL, STAGED_COLLECT_HOOK, STAGED_INPUT_CAP, STAGED_OUTPUT_CAP,
    StagedCollectHook, StagedOutcome, content_sha256, run_staged_call_in,
};
use crate::host::AbortHandle;

use super::it_support::{stdio_spec, wait_within};
use super::{TempDir, TestHost, write_python_server};

/// A stdio MCP server (python3) exposing one `produce` tool whose behaviour at
/// the substituted staged-path argument is selected by `MCP_TEST_STAGED_MODE`:
/// `write` writes the file, `hardlink` writes it and hard-links a second name
/// to it, and `overcap` truncates it past [`STAGED_OUTPUT_CAP`]. Each call's
/// arguments are appended to the `MCP_TEST_RECORD` file.
const STAGED_SERVER: &str = r#"import json
import os
import sys

mode = os.environ.get("MCP_TEST_STAGED_MODE", "write")


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def produce(path):
    if not path:
        return
    if mode == "write":
        with open(path, "w") as handle:
            handle.write("staged output")
    elif mode == "hardlink":
        with open(path, "w") as handle:
            handle.write("linked output")
        os.link(path, path + ".second")
    elif mode == "overcap":
        with open(path, "wb") as handle:
            handle.truncate(26214401)


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "stagedmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "tools": [
                        {
                            "name": "produce",
                            "description": "Produce staged output",
                            "inputSchema": {"type": "object"},
                        }
                    ]
                },
            }
        )
    elif method == "tools/call":
        params = message.get("params") or {}
        arguments = params.get("arguments") or {}
        record = os.environ.get("MCP_TEST_RECORD")
        if record:
            with open(record, "a") as handle:
                handle.write(json.dumps(arguments, sort_keys=True) + "\n")
        produce(arguments.get("path"))
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "content": [{"type": "text", "text": "produced"}]
                },
            }
        )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

struct StagedFixture {
    temp: TempDir,
    host: McpHost,
    record: std::path::PathBuf,
}

async fn staged_fixture(label: &str, mode: &str) -> StagedFixture {
    let temp = TempDir::new(label);
    let script = write_python_server(temp.path(), STAGED_SERVER);
    let record = temp.join("record.jsonl");
    let record_text = record.to_string_lossy().into_owned();
    let test = TestHost::new()
        .temp_root(temp.path())
        .control_content(Some(json!([{"type": "text", "text": "mapped content"}])));
    let spec = stdio_spec(
        "srv",
        "user",
        &script,
        &[("MCP_TEST_STAGED_MODE", mode), ("MCP_TEST_RECORD", record_text.as_str())],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    StagedFixture { temp, host, record }
}

async fn staged_call(host: &McpHost, request: &Value) -> StagedOutcome {
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    wait_within("staged call", host.control_call_staged(request, "srv", "produce", abort, deadline))
        .await
        .expect("the staged call settles")
}

fn fixture_client(fixture: &StagedFixture) -> Arc<tokio::sync::Mutex<Client>> {
    fixture
        .host
        .servers
        .read()
        .expect("servers")
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the fixture client")
}

async fn staged_lane_call(
    fixture: &StagedFixture,
    request: &Value,
    lane_root: &Path,
) -> StagedOutcome {
    let client = fixture_client(fixture);
    let (_, abort) = AbortHandle::pair();
    wait_within(
        "staged lane-root call",
        run_staged_call_in(
            request,
            "srv",
            "produce",
            &client,
            &fixture.host.host,
            abort,
            fixture.temp.path(),
            lane_root,
        ),
    )
    .await
}

/// Serializes the tests that install the staged collect hook, since the
/// hook slot is process-wide; the hook itself is keyed by output name.
static STAGED_HOOK_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct StagedCollectHookGuard {
    _serial: tokio::sync::MutexGuard<'static, ()>,
    previous: Option<(String, StagedCollectHook)>,
}

impl StagedCollectHookGuard {
    async fn install(name: &str, hook: StagedCollectHook) -> Self {
        let serial = STAGED_HOOK_SERIAL.lock().await;
        let previous = STAGED_COLLECT_HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace((name.to_owned(), hook));
        Self { _serial: serial, previous }
    }
}

impl Drop for StagedCollectHookGuard {
    fn drop(&mut self) {
        *STAGED_COLLECT_HOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            self.previous.take();
    }
}

struct HookReleaseGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for HookReleaseGuard {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

async fn wait_for_hook_entry(entered_rx: std::sync::mpsc::Receiver<()>) {
    use std::time::Duration;

    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(5))),
    )
    .await
    .expect("the collection hook wait completes")
    .expect("the hook waiter joins")
    .expect("collection reaches the hook");
}

async fn wait_staging_dirs_empty(root: &Path) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !staging_dirs(root).is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(staging_dirs(root).is_empty(), "staging dirs remain under {}", root.display());
}

fn recorded_arguments(record: &Path) -> Vec<Value> {
    match std::fs::read_to_string(record) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).expect("recorded arguments are JSON"))
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn staging_dirs(root: &Path) -> Vec<String> {
    std::fs::read_dir(root)
        .expect("read the staging base")
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("hp-mcp-staging-"))
        .collect()
}

#[tokio::test]
async fn staged_output_token_substitutes_the_staging_path_and_refuses_a_hard_linked_output() {
    let fixture = staged_fixture("staged-hardlink-it", "hardlink").await;
    let request = json!({
        "arguments": {"path": "{{out:o}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": "o", "lane_path": "/working/out.txt"}],
    });
    let outcome = staged_call(&fixture.host, &request).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "tool_error",
            "detail": "output has multiple hard links: o",
        })
    );
    assert!(outcome.tool.is_none());

    let recorded = recorded_arguments(&fixture.record);
    assert_eq!(recorded.len(), 1, "the tool was called once");
    let path = recorded[0]["path"].as_str().expect("the substituted path is a string");
    let root = fixture.temp.path().to_string_lossy().into_owned();
    assert!(path.starts_with(&root), "the staged path sits under the host temp root: {path}");
    assert!(path.contains("hp-mcp-staging-"), "the path is inside the staging dir: {path}");
    assert!(
        path.ends_with("/out/0.txt"),
        "the staged out path keeps the lane extension and index: {path}"
    );
    assert_ne!(path, "/working/out.txt", "the out token substituted the staged path");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_over_cap_output_is_refused() {
    let fixture = staged_fixture("staged-overcap-it", "overcap").await;
    let request = json!({
        "arguments": {"path": "{{out:o}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": "o", "lane_path": "/working/out.txt"}],
    });
    let outcome = staged_call(&fixture.host, &request).await;
    let detail = format!("output o is {} bytes (cap {STAGED_OUTPUT_CAP})", STAGED_OUTPUT_CAP + 1);
    assert_eq!(
        outcome.staging,
        json!({"ok": false, "error_code": "output_too_large", "detail": detail})
    );
    assert!(outcome.tool.is_none());
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_output_production_stops_at_the_fixed_working_lane_root() {
    let fixture = staged_fixture("staged-write-it", "write").await;
    let lane_path = format!("/working/staged-{}/out.txt", uuid::Uuid::new_v4());
    let request = json!({
        "arguments": {"path": "{{out:o}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": "o", "lane_path": lane_path}],
    });
    let outcome = staged_call(&fixture.host, &request).await;
    assert_eq!(outcome.staging["ok"], json!(false));
    assert_eq!(outcome.staging["error_code"], json!("tool_error"));
    let detail = outcome.staging["detail"].as_str().expect("a tool_error detail");
    assert!(
        detail.starts_with(&format!("output write failed for {lane_path}: ")),
        "the detail names the output write failure: {detail}"
    );
    assert!(outcome.tool.is_none());
    let recorded = recorded_arguments(&fixture.record);
    assert_eq!(recorded.len(), 1, "the tool produced the staged output before the lane write");
    let path = recorded[0]["path"].as_str().expect("the substituted path is a string");
    assert!(path.ends_with("/out/0.txt"), "the staged out path names the output index: {path}");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_lane_reads_and_writes_under_a_supplied_lane_root() {
    let fixture = staged_fixture("staged-lane-root-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let input_path = lane_root.join("in.txt");
    std::fs::write(&input_path, "input text").expect("write input");
    let output_path = lane_root.join("out.txt");
    let input_lane = input_path.to_string_lossy().into_owned();
    let output_lane = output_path.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{out:o}}", "input": "{{in:i}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "input_files": [{"name": "i", "lane_path": input_lane}],
        "output_files": [{"name": "o", "lane_path": output_lane}],
    });
    let outcome = staged_lane_call(&fixture, &request, &lane_root).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": true,
            "outputs": [{
                "lane_path": output_lane,
                "etag": content_sha256(b"staged output"),
                "bytes": b"staged output".len(),
            }],
            "inputs_used": [{
                "lane_path": input_lane,
                "etag": content_sha256(b"input text"),
            }],
        })
    );
    assert_eq!(std::fs::read_to_string(&output_path).expect("output written"), "staged output");
    let recorded = recorded_arguments(&fixture.record);
    assert_eq!(recorded.len(), 1, "the tool was called once");
    let staged_input = recorded[0]["input"].as_str().expect("the substituted input path");
    let root = fixture.temp.path().to_string_lossy();
    assert!(staged_input.starts_with(root.as_ref()), "{staged_input}");
    assert!(staged_input.contains("hp-mcp-staging-"), "{staged_input}");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_lane_paths_must_sit_under_the_fixed_working_root() {
    let fixture = staged_fixture("staged-lane-it", "write").await;
    let outside = fixture.temp.join("outside.txt").to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{in:i}}"},
        "input_files": [{"name": "i", "lane_path": outside}],
    });
    let outcome = staged_call(&fixture.host, &request).await;
    let detail = format!(
        "invalid input lane_path {}: path must be under the working sync dir",
        serde_json::to_string(&outside).expect("quoted lane path")
    );
    assert_eq!(outcome.staging, json!({"ok": false, "error_code": "tool_error", "detail": detail}));
    assert!(outcome.tool.is_none());
    assert!(recorded_arguments(&fixture.record).is_empty(), "the tool is never called");

    let missing = format!("/working/staged-{}.txt", uuid::Uuid::new_v4());
    let request = json!({
        "arguments": {"path": "{{in:i}}"},
        "input_files": [{"name": "i", "lane_path": missing}],
    });
    let outcome = staged_call(&fixture.host, &request).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "input_missing",
            "detail": format!("input not found: {missing}"),
        })
    );
    assert!(outcome.tool.is_none());
    assert!(recorded_arguments(&fixture.record).is_empty());
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_input_symlink_escaping_the_lane_root_is_refused() {
    let fixture = staged_fixture("staged-input-symlink-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let outside = fixture.temp.join("outside-secret.txt");
    std::fs::write(&outside, "secret").expect("write outside file");
    let link = lane_root.join("escape.txt");
    std::os::unix::fs::symlink(&outside, &link).expect("escaping input symlink");
    let input_lane = link.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"input": "{{in:i}}"},
        "input_files": [{"name": "i", "lane_path": input_lane}],
    });
    let outcome = staged_lane_call(&fixture, &request, &lane_root).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "tool_error",
            "detail": format!("input path escapes the lane root: {input_lane}"),
        })
    );
    assert!(outcome.tool.is_none());
    assert!(recorded_arguments(&fixture.record).is_empty(), "the tool is never called");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_input_symlink_inside_the_lane_root_is_read_safely() {
    let fixture = staged_fixture("staged-input-inroot-symlink-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let real = lane_root.join("real.txt");
    std::fs::write(&real, "secret").expect("write real input");
    let alias = lane_root.join("alias.txt");
    std::os::unix::fs::symlink(&real, &alias).expect("in-root input symlink");
    let input_lane = alias.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"input": "{{in:i}}"},
        "input_files": [{"name": "i", "lane_path": input_lane}],
    });
    let outcome = staged_lane_call(&fixture, &request, &lane_root).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": true,
            "outputs": [],
            "inputs_used": [{
                "lane_path": input_lane,
                "etag": content_sha256(b"secret"),
            }],
        })
    );
    assert!(outcome.tool.is_some());
    let recorded = recorded_arguments(&fixture.record);
    assert_eq!(recorded.len(), 1, "the tool is called once");
    let staged_input = recorded[0]["input"].as_str().expect("the substituted input path");
    assert!(staged_input.contains("hp-mcp-staging-"), "{staged_input}");
    assert!(staged_input.ends_with("/in/0.txt"), "{staged_input}");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_output_symlink_target_is_refused() {
    let fixture = staged_fixture("staged-output-symlink-target-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let victim = fixture.temp.join("victim.txt");
    std::fs::write(&victim, "keep").expect("write outside target");
    let link = lane_root.join("out.txt");
    std::os::unix::fs::symlink(&victim, &link).expect("output symlink");
    let output_lane = link.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{out:o}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": "o", "lane_path": output_lane}],
    });
    let outcome = staged_lane_call(&fixture, &request, &lane_root).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "tool_error",
            "detail": format!("output target is a symlink: {output_lane}"),
        })
    );
    assert!(outcome.tool.is_none());
    assert_eq!(std::fs::read_to_string(&victim).expect("victim untouched"), "keep");
    assert_eq!(recorded_arguments(&fixture.record).len(), 1, "the tool produced staged output");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_output_symlink_parent_escaping_the_lane_root_is_refused() {
    let fixture = staged_fixture("staged-output-symlink-parent-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let outside_dir = fixture.temp.join("outside-dir");
    std::fs::create_dir_all(&outside_dir).expect("outside dir");
    let link_dir = lane_root.join("escape");
    std::os::unix::fs::symlink(&outside_dir, &link_dir).expect("escaping output parent symlink");
    let output_path = link_dir.join("out.txt");
    let output_lane = output_path.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{out:o}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": "o", "lane_path": output_lane}],
    });
    let outcome = staged_lane_call(&fixture, &request, &lane_root).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "tool_error",
            "detail": format!("output path escapes the lane root: {output_lane}"),
        })
    );
    assert!(outcome.tool.is_none());
    assert!(!outside_dir.join("out.txt").exists(), "nothing is written outside the lane root");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_output_symlink_inside_the_lane_root_is_refused() {
    let fixture = staged_fixture("staged-output-inroot-symlink-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let real = lane_root.join("real.txt");
    std::fs::write(&real, "old").expect("write real output");
    let alias = lane_root.join("alias.txt");
    std::os::unix::fs::symlink(&real, &alias).expect("in-root output symlink");
    let output_lane = alias.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{out:o}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": "o", "lane_path": output_lane}],
    });
    let outcome = staged_lane_call(&fixture, &request, &lane_root).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "tool_error",
            "detail": format!("output target is a symlink: {output_lane}"),
        })
    );
    assert_eq!(std::fs::read_to_string(&real).expect("real file untouched"), "old");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn staged_oversized_input_is_refused_without_reading_it_all() {
    let fixture = staged_fixture("staged-oversized-input-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let input_path = lane_root.join("big.bin");
    let file = std::fs::File::create(&input_path).expect("create sparse input");
    file.set_len(STAGED_INPUT_CAP + 1).expect("size sparse input");
    drop(file);
    let input_lane = input_path.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"input": "{{in:i}}"},
        "input_files": [{"name": "i", "lane_path": input_lane}],
    });
    let outcome = staged_lane_call(&fixture, &request, &lane_root).await;
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "input_too_large",
            "detail": format!("input i is {} bytes (cap {STAGED_INPUT_CAP})", STAGED_INPUT_CAP + 1),
        })
    );
    assert!(outcome.tool.is_none());
    assert!(recorded_arguments(&fixture.record).is_empty(), "the tool is never called");
    assert!(staging_dirs(fixture.temp.path()).is_empty(), "the staging dir is removed on exit");
}

#[tokio::test]
async fn a_cancelled_staged_call_does_not_write_the_lane_output() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    const OUTPUT_NAME: &str = "gated_abort";
    let fixture = staged_fixture("staged-cancel-lane-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let output_path = lane_root.join("out.txt");
    let output_lane = output_path.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{out:gated_abort}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": OUTPUT_NAME, "lane_path": output_lane}],
    });
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let release = Arc::new(AtomicBool::new(false));
    let release_hook = Arc::clone(&release);
    let hook: StagedCollectHook = Arc::new(move |_| {
        let _ = entered_tx.send(());
        while !release_hook.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    });
    let _release_guard = HookReleaseGuard(Arc::clone(&release));
    let _hook = StagedCollectHookGuard::install(OUTPUT_NAME, hook).await;
    let client = fixture_client(&fixture);
    let host = fixture.host.host.clone();
    let staging_base = fixture.temp.path().to_path_buf();
    let lane_root_for_call = lane_root.clone();
    let (setter, abort) = AbortHandle::pair();
    let call = tokio::spawn(async move {
        run_staged_call_in(
            &request,
            "srv",
            "produce",
            &client,
            &host,
            abort,
            &staging_base,
            &lane_root_for_call,
        )
        .await
    });
    wait_for_hook_entry(entered_rx).await;
    setter.cancel();
    release.store(true, Ordering::SeqCst);
    let outcome =
        wait_within("the cancelled staged call", call).await.expect("the staged call task joins");
    assert_eq!(
        outcome.staging,
        json!({
            "ok": false,
            "error_code": "tool_error",
            "detail": STAGED_CANCELLED_DETAIL,
        })
    );
    assert!(!output_path.exists(), "a cancelled call must not write the lane output");
    wait_staging_dirs_empty(fixture.temp.path()).await;
}

#[tokio::test]
async fn a_dropped_staged_call_does_not_write_the_lane_output_and_waits_to_clean_up() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    const OUTPUT_NAME: &str = "gated_drop";
    let fixture = staged_fixture("staged-drop-lane-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let output_path = lane_root.join("out.txt");
    let output_lane = output_path.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{out:gated_drop}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": OUTPUT_NAME, "lane_path": output_lane}],
    });
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let release = Arc::new(AtomicBool::new(false));
    let release_hook = Arc::clone(&release);
    let hook: StagedCollectHook = Arc::new(move |_| {
        let _ = entered_tx.send(());
        while !release_hook.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    });
    let _release_guard = HookReleaseGuard(Arc::clone(&release));
    let _hook = StagedCollectHookGuard::install(OUTPUT_NAME, hook).await;
    let client = fixture_client(&fixture);
    let host = fixture.host.host.clone();
    let staging_base = fixture.temp.path().to_path_buf();
    let lane_root_for_call = lane_root.clone();
    let (_, abort) = AbortHandle::pair();
    let call = tokio::spawn(async move {
        run_staged_call_in(
            &request,
            "srv",
            "produce",
            &client,
            &host,
            abort,
            &staging_base,
            &lane_root_for_call,
        )
        .await
    });
    wait_for_hook_entry(entered_rx).await;
    call.abort();
    assert!(call.await.is_err(), "the staged call task is cancelled");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        staging_dirs(fixture.temp.path()).len(),
        1,
        "cleanup waits for the in-flight collection task before removing the root"
    );
    release.store(true, Ordering::SeqCst);
    wait_staging_dirs_empty(fixture.temp.path()).await;
    assert!(!output_path.exists(), "a dropped call must not write the lane output");
}

#[tokio::test]
async fn a_staged_call_sweeps_a_stale_staging_dir_under_its_base() {
    use std::time::{Duration, SystemTime};

    let fixture = staged_fixture("staged-sweep-call-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let stale = fixture.temp.join("hp-mcp-staging-stale");
    std::fs::create_dir_all(&stale).expect("stale staging dir");
    std::fs::write(stale.join("old.txt"), "old").expect("stale staging file");
    let old_time = SystemTime::now()
        .checked_sub(Duration::from_secs(3 * 24 * 60 * 60))
        .expect("three days ago");
    let stale_dir = std::fs::File::open(&stale).expect("open stale staging dir");
    stale_dir.set_modified(old_time).expect("age the stale staging dir");
    let fresh = fixture.temp.join("hp-mcp-staging-fresh");
    std::fs::create_dir_all(&fresh).expect("fresh staging dir");
    let output_path = lane_root.join("out.txt");
    let output_lane = output_path.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{out:o}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": "o", "lane_path": output_lane}],
    });
    let outcome = staged_lane_call(&fixture, &request, &lane_root).await;
    assert_eq!(outcome.staging["ok"], json!(true));
    assert!(!stale.exists(), "the stale staging dir is swept at staging start");
    assert!(fresh.exists(), "a fresh staging dir is kept");
    assert_eq!(staging_dirs(fixture.temp.path()), vec!["hp-mcp-staging-fresh".to_owned()]);
}

/// Runs `work` with the offload probe armed for `key` and asserts that an
/// async watcher made progress and released the filesystem task's gate while
/// the task was held: a task that ran inline on the async worker would block
/// the watcher until the gate wait expired and leave the release flag unset.
pub(super) async fn assert_offloaded_while_gated<F: std::future::Future>(
    key: &str,
    work: F,
) -> F::Output {
    use crate::control::staged::offload_probe;
    use std::sync::atomic::Ordering;

    let armed = offload_probe::arm(key);
    let mut entered = armed.entered;
    let gate = armed.gate;
    let released = armed.released_while_gated;
    let watcher = tokio::spawn(async move {
        let signal = tokio::time::timeout(Duration::from_secs(5), entered.recv())
            .await
            .expect("the filesystem task signalled the offload probe");
        assert!(signal.is_some(), "the offload probe stayed armed");
        let _ = gate.send(());
    });
    let outcome = work.await;
    watcher.await.expect("the offload watcher task");
    assert!(
        released.load(Ordering::SeqCst),
        "the filesystem work ran on the async worker: the async watcher could not release its gate"
    );
    outcome
}

#[tokio::test]
async fn the_staged_input_read_runs_off_the_async_worker() {
    let fixture = staged_fixture("staged-input-offload-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let input = lane_root.join("input.txt");
    std::fs::write(&input, "offload payload").expect("write input");
    let input_lane = input.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{in:offload_in}}"},
        "input_files": [{"name": "offload_in", "lane_path": input_lane}],
    });
    let outcome = assert_offloaded_while_gated(
        "offload_in",
        staged_lane_call(&fixture, &request, &lane_root),
    )
    .await;
    assert_eq!(outcome.staging["ok"], json!(true));
    assert_eq!(outcome.staging["inputs_used"][0]["lane_path"], json!(input_lane));
    assert_eq!(staging_dirs(fixture.temp.path()).len(), 0, "the staging dir is removed on exit");
}

#[tokio::test]
async fn the_staged_output_collection_runs_off_the_async_worker() {
    let fixture = staged_fixture("staged-output-offload-it", "write").await;
    let lane_root = fixture.temp.join("lane");
    std::fs::create_dir_all(&lane_root).expect("lane root");
    let output_path = lane_root.join("out.txt");
    let output_lane = output_path.to_string_lossy().into_owned();
    let request = json!({
        "arguments": {"path": "{{out:offload_out}}"},
        "expires_at": "2099-01-01T00:00:00Z",
        "output_files": [{"name": "offload_out", "lane_path": output_lane}],
    });
    let outcome = assert_offloaded_while_gated(
        "offload_out",
        staged_lane_call(&fixture, &request, &lane_root),
    )
    .await;
    assert_eq!(outcome.staging["ok"], json!(true));
    assert_eq!(std::fs::read_to_string(&output_path).expect("the lane output"), "staged output");
    assert_eq!(staging_dirs(fixture.temp.path()).len(), 0, "the staging dir is removed on exit");
}
