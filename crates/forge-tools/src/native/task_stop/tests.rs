//! The TaskStop tool's validation, execution, refusal and id display.

use std::sync::Mutex;

use super::*;

#[derive(Default)]
struct MockHost {
    shell_command: Mutex<Option<String>>,
    live_shell: Mutex<Vec<String>>,
    agent_stop: Mutex<Option<AgentStop>>,
    agent_refusal: Mutex<Option<String>>,
    stopped_ids: Mutex<Vec<String>>,
    live_checked: Mutex<Vec<String>>,
    agent_stopped_ids: Mutex<Vec<String>>,
    refusal_checked: Mutex<Vec<String>>,
}

impl TaskStopHost for MockHost {
    fn stop_shell_task(&self, id: &str) -> Option<String> {
        self.stopped_ids.lock().expect("the stopped id list").push(id.to_owned());
        self.shell_command.lock().expect("the shell command").clone()
    }

    fn shell_task_live(&self, id: &str) -> bool {
        self.live_checked.lock().expect("the live check list").push(id.to_owned());
        self.live_shell.lock().expect("the live shell list").iter().any(|live| live == id)
    }

    fn stop_agent_task(&self, id: &str) -> Option<AgentStop> {
        self.agent_stopped_ids.lock().expect("the agent stop list").push(id.to_owned());
        self.agent_stop.lock().expect("the agent stop outcome").take()
    }

    fn agent_stop_refusal(&self, id: &str) -> Option<String> {
        self.refusal_checked.lock().expect("the refusal check list").push(id.to_owned());
        self.agent_refusal.lock().expect("the agent refusal").clone()
    }
}

#[test]
fn task_stop_validates_its_schema_before_its_missing_check() {
    let invalid = validate_input(&json!({"bogus": 1})).expect("an extra key is refused");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: TaskStop failed due to the following issue:\nAn unexpected parameter `bogus` was provided</tool_use_error>"
    );
    let invalid = validate_input(&json!({"task_id": "x", "bogus": 1}))
        .expect("an extra key is refused beside a present task_id");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: TaskStop failed due to the following issue:\nAn unexpected parameter `bogus` was provided</tool_use_error>"
    );
    let invalid = validate_input(&json!({})).expect("a bare TaskStop is missing its id");
    assert_eq!(
        invalid.content,
        "<tool_use_error>Missing required parameter: task_id</tool_use_error>"
    );
    assert_eq!(invalid.tool_use_result, "Error: Missing required parameter: task_id");
    for input in [json!({"task_id": ""}), json!({"shell_id": ""})] {
        let invalid = validate_input(&input).expect("an empty id is absent");
        assert_eq!(
            invalid.content,
            "<tool_use_error>Missing required parameter: task_id</tool_use_error>"
        );
    }
    for (input, field) in
        [(json!({"task_id": 123}), "task_id"), (json!({"shell_id": 123}), "shell_id")]
    {
        let invalid = validate_input(&input).expect("a non-string id is refused");
        assert_eq!(
            invalid.content,
            format!(
                "<tool_use_error>InputValidationError: TaskStop failed due to the following issue:\nThe parameter `{field}` type is expected as `string` but provided as `unknown`</tool_use_error>"
            )
        );
    }
    let invalid = validate_input(&json!({"task_id": 123, "bogus": 1}))
        .expect("the type issue and the extra key are both reported");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: TaskStop failed due to the following issues:\nAn unexpected parameter `bogus` was provided\nThe parameter `task_id` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        invalid.tool_use_result,
        "InputValidationError: [\n  {\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"task_id\"\n    ],\n    \"message\": \"Invalid input\"\n  },\n  {\n    \"code\": \"unrecognized_keys\",\n    \"keys\": [\n      \"bogus\"\n    ],\n    \"path\": [],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    assert!(validate_input(&json!({"task_id": "x"})).is_none());
    assert!(validate_input(&json!({"shell_id": "x"})).is_none());
    // A non-object input spreads into an object: null and numbers are
    // empty, a string's characters become indexed keys.
    for input in [json!(null), json!(5), json!(true), json!([])] {
        let invalid = validate_input(&input).expect("spread to empty");
        assert_eq!(
            invalid.content,
            "<tool_use_error>Missing required parameter: task_id</tool_use_error>"
        );
    }
    let invalid = validate_input(&json!("ab")).expect("the characters are keys");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: TaskStop failed due to the following issues:\nAn unexpected parameter `0` was provided\nAn unexpected parameter `1` was provided</tool_use_error>"
    );
    let invalid = validate_input(&json!(["a"])).expect("the array elements are keys");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: TaskStop failed due to the following issue:\nAn unexpected parameter `0` was provided</tool_use_error>"
    );
    assert_eq!(
        invalid.tool_use_result,
        "InputValidationError: [\n  {\n    \"code\": \"unrecognized_keys\",\n    \"keys\": [\n      \"0\"\n    ],\n    \"path\": [],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
}

#[test]
fn task_stop_renders_the_shell_task_result() {
    let host = MockHost::default();
    *host.shell_command.lock().expect("the shell command") = Some("sleep 30".to_owned());
    let NativeOutcome::Answered(result) = execute(&json!({"task_id": "b12345678"}), &host) else {
        panic!("the shell stop answered");
    };
    assert!(!result.is_error);
    let expected = json!({
        "message": "Successfully stopped task: b12345678 (sleep 30)",
        "task_id": "b12345678",
        "task_type": "local_bash",
        "command": "sleep 30",
    });
    assert_eq!(result.tool_use_result, Some(expected.clone()));
    assert_eq!(result.text(), serde_json::to_string(&expected).expect("the serialized result"));
    assert_eq!(
        result.text(),
        "{\"message\":\"Successfully stopped task: b12345678 (sleep 30)\",\"task_id\":\"b12345678\",\"task_type\":\"local_bash\",\"command\":\"sleep 30\"}"
    );
    let NativeOutcome::Answered(result) = execute(&json!({"shell_id": "b12345678"}), &host) else {
        panic!("the shell stop answered through the shell_id alias");
    };
    assert!(!result.is_error);
    assert_eq!(result.tool_use_result, Some(expected.clone()));
    assert_eq!(result.text(), serde_json::to_string(&expected).expect("the serialized result"));
    assert_eq!(
        host.stopped_ids.lock().expect("the stopped id list").as_slice(),
        ["b12345678", "b12345678"]
    );
    assert!(host.agent_stopped_ids.lock().expect("the agent stop list").is_empty());
}

#[test]
fn task_stop_renders_the_agent_stop_outcomes() {
    let host = MockHost::default();
    *host.agent_stop.lock().expect("the agent stop outcome") =
        Some(AgentStop::Stopped(StoppedTask {
            message: "Successfully stopped task: a01234 (worker task)".to_owned(),
            task_id: "a01234".to_owned(),
            task_type: "local_agent".to_owned(),
            command: Some("worker task".to_owned()),
        }));
    let NativeOutcome::Answered(result) = execute(&json!({"task_id": "worker"}), &host) else {
        panic!("the agent stop answered");
    };
    assert!(!result.is_error);
    let expected = json!({
        "message": "Successfully stopped task: a01234 (worker task)",
        "task_id": "a01234",
        "task_type": "local_agent",
        "command": "worker task",
    });
    assert_eq!(result.tool_use_result, Some(expected.clone()));
    assert_eq!(result.text(), serde_json::to_string(&expected).expect("the serialized result"));

    let host = MockHost::default();
    *host.agent_stop.lock().expect("the agent stop outcome") =
        Some(AgentStop::Stopped(StoppedTask {
            message: "Successfully stopped task: a01234".to_owned(),
            task_id: "a01234".to_owned(),
            task_type: "local_agent".to_owned(),
            command: None,
        }));
    let NativeOutcome::Answered(result) = execute(&json!({"task_id": "a01234"}), &host) else {
        panic!("the agent stop answered");
    };
    assert!(!result.is_error);
    let expected = json!({
        "message": "Successfully stopped task: a01234",
        "task_id": "a01234",
        "task_type": "local_agent",
    });
    assert_eq!(result.tool_use_result, Some(expected.clone()));
    assert_eq!(result.text(), serde_json::to_string(&expected).expect("the serialized result"));
    assert!(!result.text().contains("command"));

    let host = MockHost::default();
    *host.agent_stop.lock().expect("the agent stop outcome") = Some(AgentStop::NotRunning {
        display: "worker (a01234)".to_owned(),
        status: "killed".to_owned(),
    });
    let NativeOutcome::Answered(result) = execute(&json!({"task_id": "worker"}), &host) else {
        panic!("the agent stop answered");
    };
    assert!(result.is_error);
    assert_eq!(
        result.text(),
        "<tool_use_error>Task worker (a01234) is not running (status: killed)</tool_use_error>"
    );
    assert!(result.tool_use_result.is_none());

    let host = MockHost::default();
    *host.agent_stop.lock().expect("the agent stop outcome") = Some(AgentStop::NotRunning {
        display: "worker (a01234)".to_owned(),
        status: "killed".to_owned(),
    });
    let NativeOutcome::Answered(result) = execute(&json!({"shell_id": "worker"}), &host) else {
        panic!("the agent stop answered through the shell_id alias");
    };
    assert!(result.is_error);
    assert_eq!(
        result.text(),
        "<tool_use_error>Task worker (a01234) is not running (status: killed)</tool_use_error>"
    );
    assert!(result.tool_use_result.is_none());
    assert_eq!(host.agent_stopped_ids.lock().expect("the agent stop list").as_slice(), ["worker"]);

    let host = MockHost::default();
    *host.agent_stop.lock().expect("the agent stop outcome") = Some(AgentStop::NotFound {
        message: "No task found with ID: gone. Running named agents: worker".to_owned(),
    });
    let NativeOutcome::Answered(result) = execute(&json!({"task_id": "gone"}), &host) else {
        panic!("the agent stop answered");
    };
    assert!(result.is_error);
    assert_eq!(
        result.text(),
        "<tool_use_error>No task found with ID: gone. Running named agents: worker</tool_use_error>"
    );

    // No agent directory: the unknown-id sentence renders the id through rN.
    let host = MockHost::default();
    let id = "a".repeat(200);
    let NativeOutcome::Answered(result) = execute(&json!({"task_id": id}), &host) else {
        panic!("the fallback answered");
    };
    assert!(result.is_error);
    assert_eq!(
        result.text(),
        format!(
            "<tool_use_error>No task found with ID: {}\u{2026}</tool_use_error>",
            "a".repeat(160)
        )
    );
    assert_eq!(
        host.agent_stopped_ids.lock().expect("the agent stop list").as_slice(),
        [id.as_str()]
    );

    let host = MockHost::default();
    let NativeOutcome::Answered(result) = execute(&json!({"shell_id": "b12345678"}), &host) else {
        panic!("the shell_id fallback answered");
    };
    assert!(result.is_error);
    assert_eq!(result.text(), "<tool_use_error>No task found with ID: b12345678</tool_use_error>");
    assert_eq!(
        host.agent_stopped_ids.lock().expect("the agent stop list").as_slice(),
        ["b12345678"]
    );

    // `task_id` wins over `shell_id` even when it is the empty string, which
    // validation accepts because `shell_id` is truthy: execute stops the
    // empty id and reports it, matching the reference rather than falling
    // through to the alias.
    assert!(validate_input(&json!({"task_id": "", "shell_id": "b12345678"})).is_none());
    let host = MockHost::default();
    let NativeOutcome::Answered(result) =
        execute(&json!({"task_id": "", "shell_id": "b12345678"}), &host)
    else {
        panic!("the empty task_id fallback answered");
    };
    assert!(result.is_error);
    assert_eq!(result.text(), "<tool_use_error>No task found with ID: </tool_use_error>");
    assert_eq!(host.stopped_ids.lock().expect("the stopped id list").as_slice(), [""]);
    assert_eq!(host.agent_stopped_ids.lock().expect("the agent stop list").as_slice(), [""]);
}

#[test]
fn task_stop_id_display_follows_the_reference_rn_formatter() {
    let cases: Vec<(String, String)> = vec![
        ("x".to_owned(), "x".to_owned()),
        ("a".repeat(160), "a".repeat(160)),
        ("a".repeat(161), format!("{}\u{2026}", "a".repeat(160))),
        ("a".repeat(300), format!("{}\u{2026}", "a".repeat(160))),
        ("  x  ".to_owned(), "x".to_owned()),
        ("a  b".to_owned(), "a b".to_owned()),
        ("a\nb".to_owned(), "a b".to_owned()),
        ("a\tb".to_owned(), "a b".to_owned()),
        ("a\u{00a0}b".to_owned(), "a b".to_owned()),
        ("a\u{0007}b".to_owned(), "ab".to_owned()),
        ("a\u{200b}b".to_owned(), "ab".to_owned()),
        (format!("{}\u{1F600}", "a".repeat(159)), format!("{}\u{2026}", "a".repeat(159))),
        (format!("\u{1F600}{}", "a".repeat(159)), format!("\u{1F600}{}\u{2026}", "a".repeat(158))),
        ("a ".repeat(100), format!("{}\u{2026}", "a ".repeat(80))),
        (
            format!("{}\n{}", "a".repeat(150), "b".repeat(20)),
            format!("{} {}\u{2026}", "a".repeat(150), "b".repeat(9)),
        ),
        ("\u{1F600}x".to_owned(), "\u{1F600}x".to_owned()),
    ];
    for (input, expected) in cases {
        assert_eq!(display_id(&input), expected, "input {input:?}");
    }
}

#[test]
fn stop_refusal_skips_live_shell_tasks_and_asks_the_agent_directory() {
    let host = MockHost::default();
    host.live_shell.lock().expect("the live shell list").push("live1".to_owned());
    *host.agent_refusal.lock().expect("the agent refusal") = Some("refused".to_owned());
    assert_eq!(stop_refusal(&json!({"task_id": "live1"}), &host), None);
    assert_eq!(host.live_checked.lock().expect("the live check list").as_slice(), ["live1"]);
    assert!(host.refusal_checked.lock().expect("the refusal check list").is_empty());

    assert_eq!(stop_refusal(&json!({"task_id": "agent-task"}), &host), Some("refused".to_owned()));
    assert_eq!(
        host.refusal_checked.lock().expect("the refusal check list").as_slice(),
        ["agent-task"]
    );

    *host.agent_refusal.lock().expect("the agent refusal") = None;
    assert_eq!(stop_refusal(&json!({"task_id": "agent-task"}), &host), None);

    let host = MockHost::default();
    *host.agent_refusal.lock().expect("the agent refusal") = Some("refused".to_owned());
    for input in [json!({"task_id": ""}), json!({"shell_id": ""}), json!({})] {
        assert_eq!(stop_refusal(&input, &host), None);
    }
    assert!(host.live_checked.lock().expect("the live check list").is_empty());
    assert!(host.refusal_checked.lock().expect("the refusal check list").is_empty());

    // `shell_id` is read when `task_id` is absent, and `task_id` wins when
    // both are present.
    assert_eq!(stop_refusal(&json!({"shell_id": "shell-task"}), &host), Some("refused".to_owned()));
    assert_eq!(
        stop_refusal(&json!({"task_id": "task-one", "shell_id": "shell-task"}), &host),
        Some("refused".to_owned())
    );
    assert_eq!(
        host.refusal_checked.lock().expect("the refusal check list").as_slice(),
        ["shell-task", "task-one"]
    );
}

#[test]
fn task_stop_tool_metadata() {
    let tool = tool();
    assert_eq!(tool.name, "TaskStop");
    assert!(tool.description.starts_with("\n- Stops a running background task by its ID"));
    assert_eq!(tool.input_schema["properties"]["task_id"]["type"], json!("string"));
    assert_eq!(tool.input_schema["properties"]["shell_id"]["type"], json!("string"));
    assert_eq!(tool.input_schema["additionalProperties"], json!(false));
    assert!(tool.input_schema.get("required").is_none());
}
