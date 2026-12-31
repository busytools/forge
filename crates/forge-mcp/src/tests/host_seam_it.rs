//! End-to-end tests for host seam members otherwise unexercised: a failing
//! stdio shell prefix, a working shell-prefix wrapper running the server, a
//! refused proxy tunnel, child environment inheritance and the blob resource
//! save path.

use serde_json::json;

use crate::config::McpHost;
use crate::host::TunnelStatus;

use super::it_support::{http_spec, stdio_spec, wait_within};
use super::{TempDir, TestHost, spawn_json_server, write_python_server};

const STDIO_SEAM_SERVER: &str = r#"import json
import os
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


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
                    "capabilities": {"tools": {}, "resources": {}},
                    "serverInfo": {
                        "name": "seammock",
                        "version": "|".join(
                            [
                                os.environ.get("CLAUDE_PROJECT_DIR", ""),
                                os.environ.get("MCP_TEST_CHILD", ""),
                                os.environ.get("MCP_TEST_MARKED", ""),
                            ]
                        ),
                    },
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
                            "name": "echo",
                            "description": "Echo",
                            "inputSchema": {"type": "object"},
                        }
                    ]
                },
            }
        )
    elif method == "resources/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "resources": [
                        {
                            "name": "blob",
                            "uri": "file:///blob.bin",
                            "mimeType": "application/octet-stream",
                        }
                    ]
                },
            }
        )
    elif method == "resources/read":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "contents": [
                        {
                            "uri": "file:///blob.bin",
                            "mimeType": "application/octet-stream",
                            "blob": "aGk=",
                        }
                    ]
                },
            }
        )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

#[tokio::test]
async fn a_failing_shell_prefix_reports_a_failed_status_and_sentence() {
    let temp = TempDir::new("shell-prefix");
    let script = write_python_server(temp.path(), STDIO_SEAM_SERVER);
    let test = TestHost::new().shell_prefix("false");
    let spec = stdio_spec("prefixed", "user", &script, &[]);
    let host =
        Box::pin(wait_within("prefixed connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("prefixed"), Some("failed"));
    let rows = host.status_rows_live();
    assert_eq!(rows[0]["status"], json!("failed"));
    assert_eq!(rows[0]["error"], json!("Connection closed"));
    assert_eq!(host.failed_tool_search_rows()[0]["errorCode"], json!("CONNECTION_CLOSED"));
}

#[tokio::test]
async fn a_shell_prefix_wrapper_running_the_server_connects_and_lists_tools() {
    let temp = TempDir::new("shell-prefix-ok");
    let script = write_python_server(temp.path(), STDIO_SEAM_SERVER);
    let marker = temp.join("prefix-ran.marker");
    let marker_text = marker.to_string_lossy().into_owned();
    let wrapper = temp
        .write("wrapper.sh", "#!/bin/sh\nprintf ran > \"$MCP_TEST_PREFIX_MARKER\"\nexec \"$@\"\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
            .expect("make the shell-prefix wrapper executable");
    }
    let test = TestHost::new()
        .shell_prefix(&wrapper.to_string_lossy())
        .child_env("MCP_TEST_PREFIX_MARKER", marker_text.as_str());
    let spec = stdio_spec("prefixed", "user", &script, &[]);
    let host =
        Box::pin(wait_within("prefixed connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("prefixed"), Some("connected"));
    assert_eq!(
        std::fs::read_to_string(&marker).expect("the shell-prefix wrapper wrote its marker"),
        "ran"
    );
    assert_eq!(host.tool_names(), vec!["mcp__prefixed__echo".to_owned()]);
    let schemas = host.tool_schemas();
    assert_eq!(schemas.len(), 1);
    assert_eq!(schemas[0]["name"], json!("mcp__prefixed__echo"));
}

#[tokio::test]
async fn a_refused_proxy_tunnel_reports_the_proxy_status_sentence() {
    let (address, task) = spawn_json_server(500, json!({"error": "down"}).to_string()).await;
    let url = format!("http://{address}/mcp");
    let test = TestHost::new().proxy_for(&url, TunnelStatus::Refused(403));
    let spec = http_spec("proxied", "user", &url);
    let host =
        Box::pin(wait_within("proxied connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("proxied"), Some("failed"));
    let rows = host.status_rows_live();
    assert_eq!(rows[0]["status"], json!("failed"));
    assert_eq!(rows[0]["error"], json!("Proxy refused to open a tunnel: 403 Forbidden"));
    task.abort();
}

#[tokio::test]
async fn a_stdio_child_inherits_project_dir_and_the_host_child_environment() {
    let temp = TempDir::new("seam-env");
    let cwd = TempDir::new("seam-cwd");
    let script = write_python_server(temp.path(), STDIO_SEAM_SERVER);
    let test = TestHost::new()
        .installed_cwd(cwd.path())
        .process_env("MCP_TEST_MARKED", "marked")
        .child_env("MCP_TEST_CHILD", "child");
    let spec = stdio_spec("env", "user", &script, &[]);
    let host =
        Box::pin(wait_within("env connect", McpHost::connect(test.host(), vec![spec], "ua"))).await;
    assert_eq!(host.status_of("env"), Some("connected"));
    let rows = host.status_rows_live();
    assert_eq!(
        rows[0]["serverInfo"]["version"],
        json!(format!("{}|child|marked", cwd.path().display()))
    );
}

#[tokio::test]
async fn read_resource_value_saves_a_blob_to_the_host_tool_results_dir() {
    let temp = TempDir::new("seam-blob");
    let results = TempDir::new("seam-results");
    let script = write_python_server(temp.path(), STDIO_SEAM_SERVER);
    let test = TestHost::new().tool_results_dir(results.path());
    let spec = stdio_spec("blob", "user", &script, &[]);
    let host =
        Box::pin(wait_within("blob connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("blob"), Some("connected"));
    let read = host
        .read_resource_value("blob", "file:///blob.bin", temp.path(), "sess-1")
        .await
        .expect("the blob resource read");
    let contents = read["contents"].as_array().expect("contents array");
    assert_eq!(contents.len(), 1);
    let saved = contents[0]["blobSavedTo"].as_str().expect("blobSavedTo path");
    assert!(
        std::path::Path::new(saved).starts_with(results.path()),
        "{saved} is under {}",
        results.path().display()
    );
    assert_eq!(std::fs::read(saved).expect("saved blob bytes"), b"hi");
    assert_eq!(contents[0]["uri"], json!("file:///blob.bin"));
    assert_eq!(contents[0]["mimeType"], json!("application/octet-stream"));
    assert_eq!(
        contents[0]["text"],
        json!(format!(
            "[Resource from blob at file:///blob.bin] Binary content (application/octet-stream, 2 bytes) saved to {saved}"
        ))
    );
}

#[tokio::test]
async fn the_resource_blob_read_runs_off_the_async_worker() {
    let temp = TempDir::new("seam-blob-offload");
    let results = TempDir::new("seam-blob-offload-results");
    let script = write_python_server(temp.path(), STDIO_SEAM_SERVER);
    let test = TestHost::new().tool_results_dir(results.path());
    // A server name no other test uses: the offload probe keys on it, so an
    // unrelated blob read must not consume this test's armed slot.
    let spec = stdio_spec("blob-offload-probe", "user", &script, &[]);
    let host =
        Box::pin(wait_within("blob connect", McpHost::connect(test.host(), vec![spec], "ua")))
            .await;
    assert_eq!(host.status_of("blob-offload-probe"), Some("connected"));
    let read = super::staged_it::assert_offloaded_while_gated(
        "blob-offload-probe",
        host.read_resource_value("blob-offload-probe", "file:///blob.bin", temp.path(), "sess-1"),
    )
    .await
    .expect("the blob resource read");
    assert_eq!(read["contents"][0]["uri"], json!("file:///blob.bin"));
    let saved = read["contents"][0]["blobSavedTo"].as_str().expect("blobSavedTo path");
    assert!(std::path::Path::new(saved).starts_with(results.path()), "{saved}");
}

#[test]
fn saving_a_resource_blob_prunes_stale_blobs_and_keeps_other_results() {
    let results = TempDir::new("seam-results-sweep");
    let old_time = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(3 * 24 * 60 * 60))
        .expect("three days ago");
    let stale = results.write("mcp-resource-1-0-old.txt", b"old");
    let fresh = results.write("mcp-resource-2-0-fresh.txt", b"fresh");
    let unrelated = results.write("bash-result-old.txt", b"keep");
    for path in [&stale, &unrelated] {
        let file =
            std::fs::OpenOptions::new().write(true).open(path).expect("open result file for mtime");
        file.set_modified(old_time).expect("set mtime");
    }
    let test = TestHost::new().tool_results_dir(results.path());
    let host = test.host();
    let (saved, size) = McpHost::save_resource_blob(
        &host,
        std::path::Path::new("/tmp"),
        "sess-1",
        "text/plain",
        0,
        b"new blob",
    )
    .expect("the blob saves");
    assert_eq!(size, b"new blob".len() as u64);
    assert_eq!(std::fs::read(&saved).expect("saved blob bytes"), b"new blob");
    assert!(!stale.exists(), "stale mcp-resource-* blob must be pruned");
    assert!(fresh.exists(), "fresh mcp-resource-* blob must remain");
    assert!(unrelated.exists(), "unrelated tool result must remain");
}
