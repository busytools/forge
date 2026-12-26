//! `TaskStop`: stop a running background task by its ID.
//!
//! The tool stops a background shell task through the host's shell task
//! registry first, then the session's in-process subagent directory. What the
//! host supplies comes through [`TaskStopHost`]: stopping a shell task in the
//! global registry, checking the calling session's live shell tasks, stopping
//! a session subagent task and the pre-hook refusal sentence for an unknown
//! id. The module supplies the tool's name,
//! description and input schema ([`tool`]), the input validation the connector
//! calls before execution ([`validate_input`]), the pre-hook target check
//! ([`stop_refusal`]), [`execute`] and the reference's `rN` id formatter
//! ([`display_id`]). The connector keeps the `shell_id` alias coercion, the
//! permission gate, the hooks, the `ToolContext`, the shell task registry and
//! the session agent directory.

use std::sync::OnceLock;

use serde_json::{Map, Value, json};

use crate::native::js::{is_js_space, js_trim};
use crate::native::{NativeInvalid, NativeOutcome, NativeResult, NativeTool};

/// What the moved TaskStop tool needs from its host: the shell task registry
/// and the session's in-process subagent directory. Implemented by the
/// connector.
pub trait TaskStopHost: Send + Sync {
    /// Stops the background shell task this id names in the global shell task
    /// registry and returns its command; `None` when the registry holds no
    /// entry with that id. The lookup takes no session and applies no
    /// liveness filter, so a finished task still answers until its entry is
    /// pruned.
    fn stop_shell_task(&self, id: &str) -> Option<String>;

    /// Whether this id is among the calling session's live background shell
    /// tasks (the pre-hook target check). Another session's live task and
    /// this session's finished task both answer `false`.
    fn shell_task_live(&self, id: &str) -> bool;

    /// Stops a session subagent task by id or registered name; `None` when
    /// the session carries no in-process subagent directory.
    fn stop_agent_task(&self, id: &str) -> Option<AgentStop>;

    /// The refusal sentence for the pre-hook check: `None` when a listed
    /// running agent matches `id`; `Some(message)` otherwise, including the
    /// bare `No task found with ID: <display_id>` sentence when the session
    /// carries no agent directory.
    fn agent_stop_refusal(&self, id: &str) -> Option<String>;
}

/// The data object a stopped session subagent task reports.
pub struct StoppedTask {
    /// The success sentence the result carries.
    pub message: String,
    /// The id of the stopped task.
    pub task_id: String,
    /// The task's type.
    pub task_type: String,
    /// The task's command, when it has one.
    pub command: Option<String>,
}

/// The outcome a session's in-process subagent directory answers a stop with.
pub enum AgentStop {
    /// The task stopped; the data object is its result.
    Stopped(StoppedTask),
    /// The task exists but is no longer running.
    NotRunning {
        /// The identity the sentence prints for the task.
        display: String,
        /// The task's current status.
        status: String,
    },
    /// No task matches the id.
    NotFound {
        /// The refusal sentence the result carries.
        message: String,
    },
}

/// The TaskStop tool's advertisement: its captured name, description and
/// input schema.
pub fn tool() -> NativeTool {
    NativeTool {
        name: "TaskStop".to_owned(),
        description: "\n- Stops a running background task by its ID\n- Takes a task_id parameter identifying the task to stop\n- To stop an agent-team teammate, pass its agent ID (\"name@team\") or bare teammate name as task_id\n- To stop a background agent spawned with a name, pass that name as task_id\n- Returns a success or failure status\n- Use this tool when you need to terminate a long-running task\n".to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "task_id": {
                    "description": "The ID of the background task to stop. Agent-team teammates and named background agents are also accepted by agent ID or name.",
                    "type": "string"
                },
                "shell_id": {
                    "description": "Deprecated: use task_id instead",
                    "type": "string"
                }
            },
            "additionalProperties": false
        }),
    }
}

/// Validates a TaskStop call against the tool's schema and its missing-id
/// check, returning the refusal content and `tool_use_result` the connector
/// renders.
pub fn validate_input(input: &Value) -> Option<NativeInvalid> {
    let spread;
    let fields: &Map<String, Value> = if let Value::Object(fields) = input {
        fields
    } else {
        spread = spread_input_fields(input);
        &spread
    };
    let unexpected: Vec<String> = fields
        .keys()
        .filter(|key| !matches!(key.as_str(), "task_id" | "shell_id"))
        .cloned()
        .collect();
    let mut lines: Vec<String> = Vec::new();
    for key in &unexpected {
        lines.push(format!("An unexpected parameter `{key}` was provided"));
    }
    let mut type_issues: Vec<&str> = Vec::new();
    for field in ["task_id", "shell_id"] {
        match fields.get(field) {
            None | Some(Value::String(_)) => {}
            Some(_) => type_issues.push(field),
        }
    }
    for field in &type_issues {
        lines.push(format!(
            "The parameter `{field}` type is expected as `string` but provided as `unknown`"
        ));
    }
    let mut details: Vec<Value> = Vec::new();
    for field in &type_issues {
        details.push(json!({
            "expected": "string",
            "code": "invalid_type",
            "path": [field],
            "message": "Invalid input",
        }));
    }
    if !unexpected.is_empty() {
        details.push(json!({
            "code": "unrecognized_keys",
            "keys": unexpected,
            "path": [],
            "message": "Invalid input",
        }));
    }
    if lines.is_empty() && details.is_empty() {
        if !fields.get("task_id").is_some_and(is_truthy)
            && !fields.get("shell_id").is_some_and(is_truthy)
        {
            return Some(NativeInvalid {
                content: "<tool_use_error>Missing required parameter: task_id</tool_use_error>"
                    .to_owned(),
                tool_use_result: "Error: Missing required parameter: task_id".to_owned(),
            });
        }
        return None;
    }
    let pretty = serde_json::to_string_pretty(&Value::Array(details)).unwrap_or_default();
    let tool_use_result = format!("InputValidationError: {pretty}");
    let content = if lines.is_empty() {
        format!("<tool_use_error>InputValidationError: {pretty}</tool_use_error>")
    } else {
        let plural = if lines.len() > 1 { "issues" } else { "issue" };
        format!(
            "<tool_use_error>InputValidationError: TaskStop failed due to the following {plural}:\n{}</tool_use_error>",
            lines.join("\n")
        )
    };
    Some(NativeInvalid { content, tool_use_result })
}

/// Runs a TaskStop call through the host: the global shell task registry
/// first, then the session's in-process subagent directory, then the
/// unknown-id sentence.
pub fn execute(input: &Value, host: &dyn TaskStopHost) -> NativeOutcome {
    let id = input["task_id"].as_str().or_else(|| input["shell_id"].as_str()).unwrap_or_default();
    if let Some(command) = host.stop_shell_task(id) {
        let result = json!({
            "message": format!("Successfully stopped task: {id} ({command})"),
            "task_id": id,
            "task_type": "local_bash",
            "command": command,
        });
        return NativeOutcome::Answered(NativeResult::ok(
            serde_json::to_string(&result).unwrap_or_default(),
            result,
        ));
    }
    if let Some(stop) = host.stop_agent_task(id) {
        return match stop {
            AgentStop::Stopped(outcome) => {
                let mut data = Map::new();
                data.insert("message".to_owned(), json!(outcome.message));
                data.insert("task_id".to_owned(), json!(outcome.task_id));
                data.insert("task_type".to_owned(), json!(outcome.task_type));
                if let Some(command) = outcome.command {
                    data.insert("command".to_owned(), json!(command));
                }
                let data = Value::Object(data);
                NativeOutcome::Answered(NativeResult::ok(
                    serde_json::to_string(&data).unwrap_or_default(),
                    data,
                ))
            }
            AgentStop::NotRunning { display, status } => {
                NativeOutcome::Answered(NativeResult::failed(wrap_tool_error(&format!(
                    "Task {display} is not running (status: {status})"
                ))))
            }
            AgentStop::NotFound { message } => {
                NativeOutcome::Answered(NativeResult::failed(wrap_tool_error(&message)))
            }
        };
    }
    NativeOutcome::Answered(NativeResult::failed(wrap_tool_error(&format!(
        "No task found with ID: {}",
        display_id(id)
    ))))
}

/// The pre-hook target check: an empty id or an id in the calling session's
/// live background shell tasks passes, and any other id asks the session's
/// agent directory for its refusal sentence.
pub fn stop_refusal(input: &Value, host: &dyn TaskStopHost) -> Option<String> {
    let id = input["task_id"].as_str().or_else(|| input["shell_id"].as_str()).unwrap_or_default();
    if id.is_empty() || host.shell_task_live(id) {
        return None;
    }
    host.agent_stop_refusal(id)
}

/// The reference's `rN` identity formatter for a task id: Cc/Cf characters
/// removed except whitespace ones, JS whitespace runs collapsed to one space,
/// JS-trimmed, and over 160 UTF-16 units cut to 160 without splitting a
/// surrogate pair, with an ellipsis.
pub fn display_id(id: &str) -> String {
    const LIMIT: usize = 160;
    let text = display_text(id);
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= LIMIT {
        return text;
    }
    let mut head = units[..LIMIT].to_vec();
    if head.last().is_some_and(|unit| (0xD800..=0xDBFF).contains(unit)) {
        head.pop();
    }
    let head = String::from_utf16(&head).unwrap_or_default();
    format!("{head}\u{2026}")
}

/// The text the id formatter starts from: Cc/Cf characters removed except
/// JS-whitespace ones, JS whitespace runs collapsed to one space, then
/// JS-trimmed.
fn display_text(raw: &str) -> String {
    let kept: String = raw
        .chars()
        .filter(|character| !control_or_format(*character) || is_js_space(*character))
        .collect();
    let mut collapsed = String::with_capacity(kept.len());
    let mut in_space = false;
    for character in kept.chars() {
        if is_js_space(character) {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            in_space = false;
            collapsed.push(character);
        }
    }
    js_trim(&collapsed).to_owned()
}

/// Whether a character is a Unicode control (`Cc`) or format (`Cf`)
/// character.
fn control_or_format(character: char) -> bool {
    static CONTROL_OR_FORMAT: OnceLock<Option<regex::Regex>> = OnceLock::new();
    match CONTROL_OR_FORMAT.get_or_init(|| regex::Regex::new(r"[\p{Cc}\p{Cf}]").ok()) {
        Some(pattern) => pattern.is_match(character.encode_utf8(&mut [0_u8; 4])),
        None => character.is_control(),
    }
}

/// Wraps a refusal message the way the reference's error block does.
fn wrap_tool_error(message: &str) -> String {
    format!("<tool_use_error>{message}</tool_use_error>")
}

/// JavaScript truthiness: null false, a bool as-is, a non-zero number, a
/// non-empty string, and any array or object true.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Spreads a non-object input into the object shape the schema sees: a
/// string spreads its UTF-16 code units keyed `"0"`, `"1"`, ..., an array its
/// elements keyed by index, and any other value no keys.
fn spread_input_fields(input: &Value) -> Map<String, Value> {
    match input {
        Value::String(text) => text
            .encode_utf16()
            .enumerate()
            .map(|(index, unit)| {
                let character = String::from_utf16(&[unit]).unwrap_or_default();
                (index.to_string(), Value::String(character))
            })
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, value)| (index.to_string(), value.clone()))
            .collect(),
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests;
