//! The messaging module's root re-exports, read from outside the crate.
//!
//! A descendant test inside the crate still compiles if a re-export narrows
//! to `pub(crate)`, so these import the names through
//! `forge_tools::native::messaging` the way a host crate does.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use forge_tools::native::messaging::{
    AgentEntry, DeliverOutcome, DiskResumeError, EMPTY_LISTING, IDLE_NOT_DELIVERED,
    IDLE_UNSUPPORTED, MessagingHost, MessagingOutcome, Resolution, Suggestion, USE_LIST_AGENTS,
    addressable_session_name, closest_suggestions, coerce_send_input, cut, edit_distance,
    elapsed_text, empty_message_refusal, is_agent_id, list_agents, normalize_name,
    normalize_session_name, not_found, notify_when_idle, now_ms, row, self_line, send_block_data,
    send_message, session_ref, split_address, subagent_ref,
};

/// A host over one session cwd whose directory answers what the test names.
#[derive(Default)]
struct TestHost {
    cwd: PathBuf,
    needs_classifier: bool,
    directory: bool,
    resolution: Option<Resolution>,
    entries: Vec<AgentEntry>,
    session_self_line: Option<String>,
    no_directory_self_line: Option<String>,
    has_turn: bool,
    resume_result: Option<Result<(), String>>,
}

impl MessagingHost for TestHost {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn send_message_needs_classifier(&self) -> bool {
        self.needs_classifier
    }

    fn has_session_agents(&self) -> bool {
        self.directory
    }

    fn resolution(&self, _to: &str) -> Option<Resolution> {
        if !self.directory {
            return None;
        }
        Some(self.resolution.clone().unwrap_or(Resolution::NotFound { suggestions: Vec::new() }))
    }

    fn queue_message(&self, _id: &str, _message: &str) -> bool {
        true
    }

    fn entries(&self) -> Vec<AgentEntry> {
        self.entries.clone()
    }

    fn self_line(&self) -> Option<String> {
        self.session_self_line.clone()
    }

    fn pin(&self, id: &str, display: &str) -> Value {
        json!({"id": id, "name": display, "ref": subagent_ref(id)})
    }

    fn not_found_outcome(&self, to: &str, suggestions: Vec<Suggestion>) -> DeliverOutcome {
        not_found(to, &suggestions)
    }

    fn directory_titles(&self) -> Vec<&'static str> {
        Vec::new()
    }

    fn directory_entries(&self) -> Vec<Vec<AgentEntry>> {
        Vec::new()
    }

    fn deliver_probe(&self, to: &str, _message: &str) -> DeliverOutcome {
        not_found(to, &[])
    }

    fn subscribe_probe(&self, to: &str) -> DeliverOutcome {
        not_found(to, &[])
    }

    fn no_directory_self_line(&self, _cwd: &Path) -> Option<String> {
        self.no_directory_self_line.clone()
    }

    fn has_turn(&self) -> bool {
        self.has_turn
    }

    fn resume_subagent(
        &self,
        _agent_id: &str,
        _display: &str,
        _message: &str,
    ) -> Result<(), String> {
        self.resume_result.clone().unwrap_or(Ok(()))
    }

    fn resume_subagent_from_disk(
        &self,
        _agent_id: &str,
        _message: &str,
    ) -> Result<(), DiskResumeError> {
        Ok(())
    }
}

#[test]
fn the_root_export_keeps_the_send_message_refusals_and_coercion() {
    let host = TestHost::default();
    let MessagingOutcome::Failed { message } =
        send_message(&host, &json!({"to": "*", "message": "hi"}))
    else {
        panic!("broadcast is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>broadcast (to: \"*\") is no longer supported \u{2014} send a message per recipient</tool_use_error>"
    );

    assert_eq!(empty_message_refusal(&json!({"to": "worker"})), Some("message must not be empty"));
    assert_eq!(empty_message_refusal(&json!({"to": "worker", "notify_when_idle": true})), None);
    assert!(notify_when_idle(&json!({"to": "worker", "notify_when_idle": "true"})));
    let MessagingOutcome::Failed { message } = send_message(&host, &json!({"to": "worker"})) else {
        panic!("an empty message is refused");
    };
    assert_eq!(message, "<tool_use_error>message must not be empty</tool_use_error>");

    let coerced = coerce_send_input(&json!({"to": "worker", "message": "hi"}));
    assert_eq!(
        serde_json::to_string(&coerced).expect("the coerced input serialises"),
        r#"{"to":"worker","message":"hi","type":"message","recipient":"worker","content":"hi"}"#
    );

    let classifier = TestHost { needs_classifier: true, ..TestHost::default() };
    assert!(matches!(
        send_message(&classifier, &json!({"to": "peer", "message": "hi"})),
        MessagingOutcome::NeedsClassifier
    ));
}

#[test]
fn the_root_export_keeps_the_list_agents_listing() {
    let line = self_line("session-ab", "123456");
    let empty = TestHost { no_directory_self_line: Some(line.clone()), ..TestHost::default() };
    let MessagingOutcome::Listed { listing } = list_agents(&empty) else {
        panic!("the listing is a data result");
    };
    assert!(listing.starts_with("This session is "));
    assert!(listing.ends_with(EMPTY_LISTING));
    assert_eq!(listing, format!("{line}\n\n{EMPTY_LISTING}"));

    let running = TestHost {
        directory: true,
        entries: vec![AgentEntry {
            id: "a0123456789abcdef".to_owned(),
            name: None,
            reference: subagent_ref("a0123456789abcdef"),
            kind: "general-purpose".to_owned(),
            status: "running".to_owned(),
            started_at_ms: now_ms(),
        }],
        session_self_line: Some(self_line("project-ab", "123456")),
        ..TestHost::default()
    };
    let MessagingOutcome::Listed { listing } = list_agents(&running) else {
        panic!("the listing is a data result");
    };
    assert!(
        listing.starts_with(
            "This session is project-ab [123456] \u{2014} the name other sessions use to message it (it is not listed below; a message to it would be a message to yourself).\n\nSubagents (1):\n  a0123456789abcdef  \u{b7}  general-purpose  \u{b7}  running  \u{b7}  started "
        ),
        "{listing}"
    );
}

#[test]
fn the_root_export_keeps_the_resume_outcome() {
    let id = "a0123456789abcdef";
    let host = TestHost {
        directory: true,
        resolution: Some(Resolution::Stopped { id: id.to_owned(), display: "alpha".to_owned() }),
        has_turn: true,
        ..TestHost::default()
    };
    let MessagingOutcome::Sent { data } =
        send_message(&host, &json!({"to": "alpha", "message": "back to work"}))
    else {
        panic!("a resume is a data result");
    };
    assert_eq!(data["success"], true);
    assert_eq!(data["message"], "Resuming agent alpha");
    assert_eq!(data["resumedAgentId"], id);
    assert_eq!(data["pin"]["name"], "alpha");
    assert_eq!(data["pin"]["ref"], subagent_ref(id));
    let block = send_block_data(&data);
    assert!(block.get("display").is_none());
    assert_eq!(block["message"], "Resuming agent alpha");
}

#[test]
fn the_root_export_keeps_the_messaging_helpers() {
    assert_eq!(
        IDLE_UNSUPPORTED,
        "notify_when_idle is only supported for Forge sessions on this machine in this release (not teammates, subagents, Remote Control or cloud sessions)."
    );
    assert!(IDLE_NOT_DELIVERED.starts_with(" Your message was NOT delivered"));
    assert_eq!(USE_LIST_AGENTS, "Use ListAgents to see everyone you can message.");
    assert!(EMPTY_LISTING.starts_with("No reachable agents"));

    assert_eq!(normalize_name("  My  Worker "), "my-worker");
    assert_eq!(normalize_session_name("  spaced  "), "spaced");
    assert_eq!(addressable_session_name("main"), None);
    assert_eq!(addressable_session_name("  a  b  "), Some("a b".to_owned()));
    assert!(is_agent_id("a0123456789abcdef"));
    assert_eq!(split_address("worker [3fa9c1]"), ("worker".to_owned(), Some("3fa9c1".to_owned())));
    assert_eq!(cut("short", 50), "short");
    assert_eq!(cut(&"x".repeat(80), 50).chars().count(), 50);
    assert_eq!(elapsed_text(0, 61_000), "1m");
    assert_eq!(edit_distance("main", "mian"), 2);
    assert_eq!(subagent_ref("a0123456789abcdef").len(), 6);
    assert_eq!(session_ref("/tmp/cc-socks/123.sock").len(), 6);
    assert!(now_ms() > 0);

    let entry = AgentEntry {
        id: "a0123456789abcdef".to_owned(),
        name: Some("alpha".to_owned()),
        reference: subagent_ref("a0123456789abcdef"),
        kind: "general-purpose".to_owned(),
        status: "running".to_owned(),
        started_at_ms: now_ms(),
    };
    assert_eq!(entry.address(), "alpha [".to_owned() + &entry.reference + "]");
    assert!(row(&entry).starts_with("  alpha ["), "the row prints the address");
    assert!(row(&entry).contains("  \u{b7}  general-purpose  \u{b7}  running  \u{b7}  started "));
    assert!(self_line("name", "123456").starts_with("This session is name [123456] \u{2014} "));
    let suggestions = closest_suggestions(&[entry], "alpah");
    assert_eq!(suggestions.first().map(|suggestion| suggestion.name.as_str()), Some("alpha"));
    let outcome = not_found("nope", &[]);
    assert!(!outcome.success);
    assert_eq!(
        outcome.message,
        "No agent named 'nope' is reachable.\nUse ListAgents to see everyone you can message."
    );
    assert_eq!(
        outcome.display.as_deref(),
        Some("Not sent \u{2014} no agent named 'nope' is reachable.")
    );
    let success = DeliverOutcome::success("queued");
    assert!(success.success);
}
