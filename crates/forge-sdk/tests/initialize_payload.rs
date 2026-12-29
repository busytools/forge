//! Verifies the `initialize` `control_request` body forge-sdk sends
//! matches Python SDK v0.1.64 `_internal/query.py:196-207`:
//!
//! - `hooks` - always present; value is `null` when no callbacks.
//! - `agents` - forge never sends one; the assertion below pins that.
//! - `excludeDynamicSections` - omitted unless explicitly set.
//!
//! A spawn-time fixture captures the initialize frame to a tempfile;
//! tests parse it and assert field presence.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::sync::Arc;

use forge_sdk::host_tools::{
    HostToolDecl, HostToolProvider, HostToolReply, HostToolsDeclaration, reply_text,
};
use forge_sdk::{Client, OptionsBuilder};
use serde_json::Value;

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

async fn capture_init_raw(apply: impl FnOnce(OptionsBuilder) -> OptionsBuilder) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let dump = dir.path().join("init.json");
    let mut builder = OptionsBuilder::new().binary(fixture("mock_claude_capture_init.sh"));
    builder = builder.env("FORGE_TEST_INIT_CAPTURE", dump.to_string_lossy().into_owned());
    builder = apply(builder);
    let opts = builder.build();
    let (client, _events) = Client::spawn(opts).await.expect("spawn");
    client.disconnect().await.expect("disconnect");
    fs::read_to_string(&dump).expect("init captured")
}

async fn capture_init(apply: impl FnOnce(OptionsBuilder) -> OptionsBuilder) -> Value {
    let body = capture_init_raw(apply).await;
    let value: Value = serde_json::from_str(&body).expect("decode");
    value.get("request").cloned().expect("request field present")
}

#[tokio::test]
async fn default_init_omits_conditional_fields() {
    let req = capture_init(|b| b).await;
    // hooks is always present - null when no callbacks registered.
    assert!(req.get("hooks").is_some(), "hooks must be present");
    assert!(req["hooks"].is_null(), "hooks must be null when empty");
    // The conditional fields must NOT appear.
    assert!(req.get("agents").is_none(), "agents must never appear in the init body, got {req:?}");
    assert!(
        req.get("excludeDynamicSections").is_none(),
        "excludeDynamicSections must be omitted when no preset sets it, got {req:?}"
    );
    assert!(
        req.get("hostTools").is_none(),
        "hostTools must be omitted without a provider, got {req:?}"
    );
}

struct ProbeProvider {
    declaration: HostToolsDeclaration,
}

impl ProbeProvider {
    fn new() -> Self {
        Self {
            declaration: HostToolsDeclaration {
                instructions: Some("use the host tools".to_owned()),
                tools: vec![HostToolDecl {
                    name: "vault__search".to_owned(),
                    description: "Search the vault".to_owned(),
                    input_schema: serde_json::json!({"type": "object"}),
                    deferred: true,
                }],
            },
        }
    }
}

#[async_trait::async_trait]
impl HostToolProvider for ProbeProvider {
    fn declaration(&self) -> &HostToolsDeclaration {
        &self.declaration
    }

    async fn call(&self, _name: &str, _input: Value) -> HostToolReply {
        reply_text("ok")
    }
}

/// A host tool provider's catalogue is declared in the initialize body's
/// `hostTools` field: the engine learns every host-native tool from this
/// declaration alone, and the old in-process MCP declaration is gone.
#[tokio::test]
async fn host_tools_ride_the_initialize_body() {
    let req = capture_init(|b| b.host_tools(Arc::new(ProbeProvider::new()))).await;
    assert_eq!(req["hostTools"]["instructions"], "use the host tools");
    assert_eq!(req["hostTools"]["tools"][0]["name"], "vault__search");
    assert_eq!(req["hostTools"]["tools"][0]["deferred"], true);
    assert!(req.get("sdkMcpServers").is_none(), "sdkMcpServers is gone, got {req:?}");
    assert!(req.get("sdkMcpServerConfigs").is_none(), "sdkMcpServerConfigs is gone, got {req:?}");
}

#[tokio::test]
async fn exclude_dynamic_sections_via_preset_is_included() {
    use forge_sdk::SystemPromptKind;
    let req = capture_init(|b| {
        b.system_prompt(SystemPromptKind::Preset {
            append: None,
            exclude_dynamic_sections: Some(true),
        })
    })
    .await;
    assert_eq!(req["excludeDynamicSections"], true);
}

#[tokio::test]
async fn exclude_dynamic_sections_via_preset_none_is_omitted() {
    use forge_sdk::SystemPromptKind;
    let req = capture_init(|b| {
        b.system_prompt(SystemPromptKind::Preset { append: None, exclude_dynamic_sections: None })
    })
    .await;
    assert!(
        req.get("excludeDynamicSections").is_none(),
        "a Preset left on None must omit excludeDynamicSections, got {req:?}"
    );
}

#[tokio::test]
async fn initialize_body_field_order_matches_python_insertion_order() {
    // Pins the wire-byte invariant: with `serde_json/preserve_order`
    // enabled in the workspace, our `init_body` Map (which inserts
    // `subtype` first, `hooks` second) must serialize with `subtype`
    // BEFORE `hooks` to match Python SDK's insertion-ordered dict at
    // `_internal/query.py:196-200`. Without preserve_order the
    // default `BTreeMap` would sort alphabetically (`hooks` first),
    // breaking the byte-identical-wire-compatibility invariant.
    let raw = capture_init_raw(|b| b).await;
    let request_at = raw.find("\"request\"").expect("request field present");
    let request = &raw[request_at..];
    let subtype_idx = request.find("\"subtype\"").expect("subtype present");
    let hooks_idx = request.find("\"hooks\"").expect("hooks present");
    assert!(
        subtype_idx < hooks_idx,
        "expected subtype before hooks (preserve_order feature must be enabled), \
         got: {raw}"
    );
}
