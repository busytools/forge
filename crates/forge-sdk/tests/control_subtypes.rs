//! Integration tests for the 10 outbound `control_request` subtypes on
//! [`Client`]. One spawn drives the minimal `mock_claude_control.sh`
//! fixture through every method and asserts each round-trip either
//! returned `Ok(())` or the expected decoded payload - and that the
//! SUBTYPE the CLI actually observed matches what the wire shape
//! promises, via the mock's `FORGED_MOCK_ECHO_SUBTYPE` hook.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use forge_sdk::{Client, OptionsBuilder, PermissionMode};

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// The subtypes the mock observed, in order. The initialize handshake
/// is always the first entry.
fn observed_subtypes(echo: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(echo)
        .expect("the mock echoes observed subtypes to the file")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Assert the round-trip's LAST observed subtype is `expected` (the
/// echo also records the init handshake's `initialize`).
fn assert_last_subtype(echo: &std::path::Path, expected: &str) {
    let observed = observed_subtypes(echo);
    assert_eq!(
        observed.last().map(String::as_str),
        Some(expected),
        "the CLI observed subtype {observed:?} - the wire subtype must match"
    );
}

#[tokio::test]
async fn interrupt_round_trip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let echo = dir.path().join("echo");
    let requests = dir.path().join("requests");
    // The cancel path also pins the request body, so the mock echoes every
    // observed request alongside the subtype.
    let opts = OptionsBuilder::new()
        .binary(fixture("mock_claude_control.sh"))
        .env("FORGED_MOCK_ECHO_SUBTYPE", echo.to_string_lossy().as_ref())
        .env("FORGED_MOCK_ECHO_REQUEST", requests.to_string_lossy().as_ref())
        .build();
    let (client, _events) = Client::spawn(opts).await.expect("spawn");

    client.interrupt().await.expect("interrupt");
    assert_last_subtype(&echo, "interrupt");

    // The cancel answers the CLI's own `cancelled` field, and the body carries
    // the uuid the prompt was sent under - the id the lifecycle frames echo back,
    // so a wrong id here would mean the view asks to drop one prompt and the CLI
    // drops another.
    let cancelled = client.cancel_queued_message("cap_p1").await.expect("cancel_queued_message");
    assert!(cancelled, "the canned answer is cancelled:true, so the call must report true");
    assert_last_subtype(&echo, "cancel_async_message");
    let sent: serde_json::Value = std::fs::read_to_string(&requests)
        .expect("the mock echoes every observed request")
        .lines()
        .last()
        .map(|line| serde_json::from_str(line).expect("a JSON request line"))
        .expect("the cancel request was observed");
    assert_eq!(sent["request"]["subtype"], "cancel_async_message");
    assert_eq!(sent["request"]["message_uuid"], "cap_p1");

    client.set_permission_mode(PermissionMode::AcceptEdits).await.expect("set_permission_mode");
    assert_last_subtype(&echo, "set_permission_mode");

    client.mcp_reconnect("my-server").await.expect("mcp_reconnect");
    assert_last_subtype(&echo, "mcp_reconnect");

    client.mcp_toggle("my-server", false).await.expect("mcp_toggle");
    assert_last_subtype(&echo, "mcp_toggle");

    client.stop_task("task_abc").await.expect("stop_task");
    assert_last_subtype(&echo, "stop_task");

    let resp = client.mcp_status().await.expect("mcp_status");
    assert!(resp.mcp_servers.is_empty(), "mcp_status payload mismatch: {resp:?}");
    assert_last_subtype(&echo, "mcp_status");

    let resp = client.get_context_usage().await.expect("get_context_usage");
    assert_eq!(resp.total_tokens, 0, "total_tokens mismatch: {resp:?}");
    assert_eq!(resp.max_tokens, 200_000, "max_tokens mismatch: {resp:?}");
    assert_last_subtype(&echo, "get_context_usage");

    client.set_model(Some("claude-sonnet-4-6")).await.expect("set_model");
    assert_last_subtype(&echo, "set_model");
    // Python accepts `model=None` to revert to CLI default; forge-sdk
    // passes Option<&str>, so None serialises to JSON null.
    client.set_model(None).await.expect("set_model");
    assert_last_subtype(&echo, "set_model");

    // The mock replies to `initialize` with a canned
    // `{"commands": [...], "outputStyle": "default"}` body. Client::spawn
    // stores it so get_server_info() surfaces the payload later
    // without re-issuing the handshake (mirrors Python
    // ClaudeSDKClient.get_server_info - client.py:541-564).
    let info = client.get_server_info().expect("initialize payload cached");
    assert_eq!(info["outputStyle"], "default");
    assert!(info["commands"].is_array(), "expected commands array");

    client.disconnect().await.expect("disconnect");
}
