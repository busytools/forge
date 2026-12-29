use super::{Workspace, record_session_tool_surface};
use crate::SessionSlot;
use forge_sdk::host_tools::HostToolProvider as _;
use std::sync::{Arc, Mutex};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::SubscriberExt as _;

#[derive(Clone, Debug)]
struct CaughtEvent {
    level: tracing::Level,
    target: String,
    fields: Vec<(String, String)>,
}

impl CaughtEvent {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Default)]
struct Caught(Arc<Mutex<Vec<CaughtEvent>>>);

struct Fields(Vec<(String, String)>);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name().to_owned(), value.to_owned()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.push((field.name().to_owned(), value.to_string()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.push((field.name().to_owned(), value.to_string()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.push((field.name().to_owned(), value.to_string()));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Caught {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        self.0.lock().expect("capture").push(CaughtEvent {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            fields: fields.0,
        });
    }
}

/// **The spawn's line is the artifact a "which list was that session
/// handed" report is answered from**, so it is pinned field by field:
/// a block that stops emitting, drops the slot, or changes the level
/// fails here rather than leaving the record silently thinner.
#[test]
fn the_record_names_the_slot_kind_count_and_every_tool() {
    let caught = Caught::default();
    let subscriber = tracing_subscriber::registry().with(caught.clone());
    let slot = SessionSlot::thread("Busytools", "forge", "surface");
    let displayed = slot.display();
    tracing::subscriber::with_default(subscriber, || {
        record_session_tool_surface(
            &slot,
            false,
            forge_agent::client::Engine::Forge,
            &["agents__list", "browser_form_state"],
        );
    });

    let events = caught.0.lock().expect("capture");
    let event = events.last().expect("the record was emitted");
    assert_eq!(event.level, tracing::Level::DEBUG, "a spawn's surface is the session's own fact");
    assert_eq!(event.target, "forge_workspace::mcp", "it lands under the default filter's target");
    assert_eq!(event.field("event_name"), Some("session_tool_surface"));
    assert_eq!(event.field("slot"), Some(displayed.as_str()));
    assert_eq!(event.field("orchestrator"), Some("false"));
    assert_eq!(event.field("engine"), Some("forge"));
    assert_eq!(event.field("count"), Some("2"));
    assert_eq!(event.field("tools"), Some("agents__list,browser_form_state"));
}

/// **A CLI-engine spawn receives no forge host tools**, so its record must
/// not claim the built catalogue was handed over: the count is zero, the
/// engine is named, and the message says why.
#[test]
fn a_cli_engine_spawn_records_no_attached_surface_and_names_the_engine() {
    let caught = Caught::default();
    let subscriber = tracing_subscriber::registry().with(caught.clone());
    let slot = SessionSlot::thread("Busytools", "forge", "cli-surface");
    let displayed = slot.display();
    tracing::subscriber::with_default(subscriber, || {
        record_session_tool_surface(&slot, false, forge_agent::client::Engine::Cli, &[]);
    });

    let events = caught.0.lock().expect("capture");
    let event = events.last().expect("the record was emitted");
    assert_eq!(event.level, tracing::Level::DEBUG, "expected configuration, not a forge problem");
    assert_eq!(event.target, "forge_workspace::mcp");
    assert_eq!(event.field("event_name"), Some("session_tool_surface_withheld"));
    assert_eq!(event.field("slot"), Some(displayed.as_str()));
    assert_eq!(event.field("orchestrator"), Some("false"));
    assert_eq!(event.field("engine"), Some("cli"));
    assert_eq!(event.field("count"), Some("0"), "no catalogue was attached");
    assert_eq!(event.field("tools"), None, "and no tool names are claimed");
    let message = event.field("message").expect("the record carries its message");
    assert!(
        message.contains("without forge host tools"),
        "the message states the session runs without forge host tools: {message}",
    );
}

/// A workspace booted from a one-project, one-account fixture whose org
/// optionally names `engine`, with a stand-in spawn handle installed so the
/// real cold-spawn path runs to its launch. The receiver is returned so the
/// stub's channel stays open for the spawn's duration.
fn spawn_workspace(
    dir: &std::path::Path,
    engine: Option<&str>,
) -> (Arc<Workspace>, tokio::sync::mpsc::UnboundedReceiver<forge_primitives::AgentCommand>) {
    let engine_key = engine.map_or_else(String::new, |engine| format!("engine = \"{engine}\"\n"));
    let forge_dir = crate::config::ensure_forge_data_dir(dir).expect("forge dir");
    std::fs::write(
        forge_dir.join("forge.toml"),
        format!(
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]
{engine_key}
[[orgs.projects]]
name = "proj"
path = "/tmp/spawn-tool-surface"
model = "claude-sonnet-5"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#
        ),
    )
    .expect("write forge.toml");
    let workspace = Arc::new(Workspace::new_for_test(dir.to_owned()).expect("boot"));
    workspace.seed_test_ready_account("acct-a");
    let (handle, agent_rx) = Workspace::testing_stub_handle();
    workspace.install_test_spawn_handle(handle);
    (workspace, agent_rx)
}

/// Run the cold-spawn path and return every tracing event captured while the
/// synchronous spawn composed its record.
fn spawn_surface_events(workspace: &Arc<Workspace>, engine: Option<&str>) -> Vec<CaughtEvent> {
    let caught = Caught::default();
    let subscriber = tracing_subscriber::registry().with(caught.clone());
    tracing::subscriber::with_default(subscriber, || {
        let spawned = crate::spawn::handle_spawn_project(
            workspace,
            "proj",
            forge_agent::client::SessionLaunchSettings::default(),
        );
        assert!(
            spawned.is_ok(),
            "the cold spawn reaches its launch (engine={engine:?}): {spawned:?}"
        );
    });
    caught.0.lock().expect("capture").clone()
}

/// **The spawn path's own derivation decides the record.** A project whose
/// resolved engine is `cli` logs the withheld record with count zero and no
/// tool names, while a default forge spawn logs the catalogue's declared
/// count - so `effective_engine` and the helper's branch are exercised
/// together, not only the helper in isolation.
#[tokio::test]
async fn a_cli_engine_spawn_records_the_withheld_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (workspace, _agent_rx) = spawn_workspace(dir.path(), Some("cli"));
    let events = spawn_surface_events(&workspace, Some("cli"));
    let event = events
        .iter()
        .rev()
        .find(|event| event.field("event_name") == Some("session_tool_surface_withheld"))
        .expect("the CLI spawn recorded a withheld surface");
    assert_eq!(event.level, tracing::Level::DEBUG, "expected configuration, not a forge problem");
    assert_eq!(event.target, "forge_workspace::mcp");
    assert_eq!(event.field("engine"), Some("cli"));
    assert_eq!(event.field("orchestrator"), Some("true"));
    assert_eq!(event.field("count"), Some("0"), "no catalogue was attached");
    assert_eq!(event.field("tools"), None, "and no tool names are claimed");
    assert!(
        !events.iter().any(|event| event.field("event_name") == Some("session_tool_surface")),
        "a CLI spawn never claims the forge surface",
    );
}

#[tokio::test]
async fn a_forge_spawn_records_the_declared_count() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (workspace, _agent_rx) = spawn_workspace(dir.path(), None);
    let events = spawn_surface_events(&workspace, None);
    let event = events
        .iter()
        .rev()
        .find(|event| event.field("event_name") == Some("session_tool_surface"))
        .expect("the default spawn recorded its tool surface");
    assert_eq!(event.level, tracing::Level::DEBUG, "expected configuration, not a forge problem");
    assert_eq!(event.target, "forge_workspace::mcp");
    assert_eq!(event.field("engine"), Some("forge"));
    assert_eq!(event.field("orchestrator"), Some("true"));
    let catalogue = workspace.test_spawn_server().expect("the spawn composed its catalogue");
    let declaration = catalogue.declaration();
    let declared = &declaration.tools;
    let count = declared.len().to_string();
    assert_eq!(event.field("count"), Some(count.as_str()), "the record counts every declared tool");
    let names: Vec<String> = declared.iter().map(|tool| tool.name.clone()).collect();
    assert_eq!(
        event.field("tools"),
        Some(names.join(",").as_str()),
        "and names every tool the engine was declared",
    );
}
