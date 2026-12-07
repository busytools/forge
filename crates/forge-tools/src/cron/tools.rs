//! Cron MCP - durable scheduled prompts (`mcp__forge__cron__*`).
//!
//! A forge cron fires a prompt into the session that owns it, on a
//! schedule, and survives forge restarts. Unlike the cloud routines
//! (`create_trigger` / `CronCreate`), which fire into cloud-hosted
//! sessions, these durably target the local forge process.
//!
//! The tools (`cron__create` / `cron__list` / `cron__delete`) are
//! ANY-CALLER and owner-scoped: `create` stamps the caller as the new
//! entry's owner, and `list` / `delete` narrow to the crons the caller
//! owns. Cron-list mutations are direct state writes, not Command-bus
//! dispatches.
//!
//! The family is one [`ToolProvider`], so the in-process MCP host composes
//! it like any other group.

use std::sync::Arc;
use std::time::SystemTime;

use forge_mcp::{ProviderFuture, ToolOutput, ToolProvider, ToolSpec};
use forge_primitives::SessionSlot;
use forge_primitives::cron::{CronEntry, CronId, CronKind};

use crate::cron::facade::{CronCreateError, CronDeleteError, CronFacade, CronListError};

/// One tool's own shape, in the family's terms.
#[async_trait::async_trait]
trait Tool {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn input_schema(&self) -> serde_json::Value;
    async fn call(&self, input: serde_json::Value) -> ToolOutput;
}

/// One tool as the host advertises it.
fn spec(tool: &dyn Tool) -> ToolSpec {
    ToolSpec {
        name: tool.name().to_owned(),
        description: tool.description().to_owned(),
        schema: tool.input_schema(),
    }
}

/// The cron family's MCP tools, over one caller's facade.
pub struct CronTools {
    create: Create,
    list: List,
    delete: Delete,
}

impl CronTools {
    /// Called for BOTH orchestrator and thread sessions (crons are any-caller), so
    /// the host registers this provider whenever the family is selected.
    pub fn new(facade: Arc<dyn CronFacade>, slot: SessionSlot) -> Self {
        Self {
            create: Create { facade: facade.clone(), slot: slot.clone() },
            list: List { facade: facade.clone(), slot: slot.clone() },
            delete: Delete { facade, slot },
        }
    }
}

impl ToolProvider for CronTools {
    fn tools(&self) -> Vec<ToolSpec> {
        vec![spec(&self.create), spec(&self.list), spec(&self.delete)]
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: serde_json::Value,
    ) -> ProviderFuture<'a, Option<Result<ToolOutput, String>>> {
        Box::pin(async move {
            // A name this family does not own is not its call to answer.
            let tool: &dyn Tool = match name {
                "cron__create" => &self.create,
                "cron__list" => &self.list,
                "cron__delete" => &self.delete,
                _ => return None,
            };
            Some(Ok(tool.call(input).await))
        })
    }
}

fn tool_error(text: String) -> ToolOutput {
    ToolOutput::error(text)
}

/// Parse an RFC3339 timestamp to a `SystemTime` via the `time` crate
/// (chrono stays confined to the schedule module).
fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(SystemTime::from)
}

/// Format a `SystemTime` as a UTC RFC3339 string for tool output.
fn fmt_rfc3339(t: SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".to_owned())
}

/// Readable JSON for one cron entry (the tool-output shape the LLM sees).
fn cron_to_json(entry: &CronEntry) -> serde_json::Value {
    let schedule = match &entry.kind {
        CronKind::Recurring(expr) => serde_json::json!({ "recurring": expr }),
        CronKind::Once(at) => serde_json::json!({ "once_at": fmt_rfc3339(*at) }),
    };
    let mut obj = serde_json::json!({
        "id": entry.id.as_str(),
        "project": entry.project_name,
        "schedule": schedule,
        "prompt": entry.prompt,
        "next_fire": fmt_rfc3339(entry.next_fire),
    });
    if let (Some(desc), Some(map)) = (&entry.description, obj.as_object_mut()) {
        map.insert("description".to_owned(), serde_json::Value::String(desc.clone()));
    }
    if !entry.wake
        && let Some(map) = obj.as_object_mut()
    {
        map.insert("wake".to_owned(), serde_json::Value::Bool(false));
    }
    obj
}

fn format_create_error(err: &CronCreateError) -> String {
    match err {
        CronCreateError::UnknownCallerProject => {
            "couldn't resolve your project; is this session attached to a forge.toml project?"
                .to_owned()
        }
        CronCreateError::InvalidExpression(msg) => format!("invalid cron expression: {msg}"),
        CronCreateError::NoUpcomingOccurrence => {
            "that schedule has no upcoming occurrence (a run-once time in the past, or a cron \
             expression that never matches)"
                .to_owned()
        }
    }
}

struct Create {
    facade: Arc<dyn CronFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct CreateArgs {
    #[serde(default)]
    schedule: Option<String>,
    #[serde(default)]
    run_once_at: Option<String>,
    prompt: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    wake: Option<bool>,
}

#[async_trait::async_trait]
impl Tool for Create {
    fn name(&self) -> &'static str {
        "cron__create"
    }

    fn description(&self) -> &'static str {
        "Schedule a durable prompt that fires into the session that registers it and survives \
         forge restarts. Provide EXACTLY ONE of `schedule` (a 5-field cron expression like \
         \"0 9 * * *\" for 9am daily, evaluated in your local timezone) or `run_once_at` (an \
         RFC3339 timestamp like \"2026-07-01T09:00:00Z\" for a single fire), plus `prompt` (the \
         text delivered as a user turn when it fires). Optionally pass `description` - a short \
         human summary of what the job does and why - which the UI shows as the schedule's \
         headline. If that session isn't open at fire time, forge spawns it first, unless it can \
         no longer be started (a thread whose directory is gone); pass `wake: false` for a \
         job that must not wake a sleeping owner, where a tick that finds the \
         session asleep is skipped and the entry stays due for the next session start. \
         Returns the cron's id (use it \
         with cron__delete). Recurring crons repeat; run-once crons delete themselves after \
         firing. A run-once cron is a poor fit for retrying a transient failure - a rate limit \
         or a blip clears in seconds, so the retry fires later as a user turn into a session \
         that has moved on. There is no cron update tool: to correct a stored prompt, create the \
         corrected cron first, confirm it exists, then delete the old one. A recreated cron gets \
         a new id, so give every job that may be referenced later - in another cron's prompt, a \
         board row or a note to the user - a description, the name a job is found by in \
         `cron__list`, and resolve the id from there at use time, before a delete or a \
         correction; a \
         job with no description is headlined in the UI by its prompt's first line, and the \
         whole prompt is returned, so any distinctive text in it finds the job. The cron is registered \
         to you, and cron__list and cron__delete act \
         on the crons you registered. Any session in the project may create crons, but a thread \
         does not create a project cron - one that should still fire if the thread were \
         despawned tomorrow. A thread's own cron is invisible to the orchestrator, and for a \
         worktree-isolated thread it fires into a worktree that will be removed. A thread hands \
         the orchestrator the schedule, description and prompt, and the orchestrator creates it and confirms it \
         in the orchestrator's own cron__list; the one cron a thread creates is the cron whose purpose \
         is to wake that thread itself."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "schedule": {
                    "type": "string",
                    "description": "A 5-field cron expression (minute hour day month weekday), \
                                    evaluated in the host's local timezone. Mutually exclusive \
                                    with run_once_at.",
                },
                "run_once_at": {
                    "type": "string",
                    "description": "An RFC3339 timestamp for a single fire. Mutually exclusive \
                                    with schedule.",
                },
                "prompt": {
                    "type": "string",
                    "description": "The prompt delivered as a user turn when the cron fires.",
                },
                "description": {
                    "type": "string",
                    "description": "Optional short human summary of what this job does and why \
                                    (e.g. \"Morning summary\"). Shown as the schedule's \
                                    headline in the UI; falls back to the prompt's first line \
                                    when omitted.",
                },
                "wake": {
                    "type": "boolean",
                    "description": "Whether a fire may wake a sleeping session (default true). \
                                    Set false for a job that must not wake a sleeping \
                                    owner: a tick that finds the session asleep is skipped and \
                                    the entry stays due, so the next session start (or a tick \
                                    while it is awake) runs it.",
                },
            },
            "required": ["prompt"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: serde_json::Value) -> ToolOutput {
        let args: CreateArgs = match serde_json::from_value(input) {
            Ok(a) => a,
            Err(err) => return tool_error(format!("invalid arguments: {err}")),
        };
        let kind = match (args.schedule, args.run_once_at) {
            (Some(expr), None) => CronKind::Recurring(expr),
            (None, Some(rfc)) => match parse_rfc3339(&rfc) {
                Some(t) => CronKind::Once(t),
                None => {
                    return tool_error(format!(
                        "run_once_at must be an RFC3339 timestamp (e.g. 2026-07-01T09:00:00Z); \
                         got {rfc:?}"
                    ));
                }
            },
            (Some(_), Some(_)) => {
                return tool_error(
                    "provide exactly one of `schedule` or `run_once_at`, not both".to_owned(),
                );
            }
            (None, None) => {
                return tool_error(
                    "provide either `schedule` (a 5-field cron expression) or `run_once_at` (an \
                     RFC3339 timestamp)"
                        .to_owned(),
                );
            }
        };
        let description = args.description.and_then(|d| {
            let trimmed = d.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        match self.facade.create_cron(
            &self.slot,
            kind,
            args.prompt,
            description,
            args.wake.unwrap_or(true),
        ) {
            Ok(entry) => match serde_json::to_string_pretty(&cron_to_json(&entry)) {
                Ok(json) => ToolOutput::text(json),
                Err(err) => tool_error(format!("response serialization failed: {err}")),
            },
            Err(err) => tool_error(format_create_error(&err)),
        }
    }
}

struct List {
    facade: Arc<dyn CronFacade>,
    slot: SessionSlot,
}

#[async_trait::async_trait]
impl Tool for List {
    fn name(&self) -> &'static str {
        "cron__list"
    }

    fn description(&self) -> &'static str {
        "List the durable crons you registered, in your project. Returns a JSON array of {id, \
         project, schedule, prompt, next_fire}, plus `description` when one was set and `wake: \
         false` when a job may not wake a sleeping owner. Use an id with cron__delete. An empty array means \
         you have no crons registered; an unresolvable caller, or a run that could not read the \
         durable cron store, is an error rather than an empty list. A cron's prompt is not used \
         until it fires, so a forge tool rename leaves it instructing a call that no longer exists \
         and nothing fails at rest: after any forge tool rename, read the prompts this returns \
         for old tool names and for state they assert, not just the schedules. cron__create \
         carries the only correction route, since a cron cannot be edited. Takes no \
         arguments. Any session in the project may call this."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        })
    }

    async fn call(&self, _input: serde_json::Value) -> ToolOutput {
        let crons = match self.facade.list_crons(&self.slot) {
            Ok(crons) => crons,
            Err(CronListError::UnknownCallerProject) => {
                return tool_error("couldn't resolve your project".to_owned());
            }
            Err(CronListError::Unavailable) => {
                return tool_error(
                    "couldn't load durable crons this run (the forge log names why), so this is \
                     not an empty cron list; crons may exist that this run cannot see. Ask the \
                     user to restart forge to retry the load."
                        .to_owned(),
                );
            }
        };
        let arr: Vec<serde_json::Value> = crons.iter().map(cron_to_json).collect();
        match serde_json::to_string_pretty(&serde_json::Value::Array(arr)) {
            Ok(json) => ToolOutput::text(json),
            Err(err) => tool_error(format!("cron-list serialization failed: {err}")),
        }
    }
}

struct Delete {
    facade: Arc<dyn CronFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct DeleteArgs {
    id: String,
}

#[async_trait::async_trait]
impl Tool for Delete {
    fn name(&self) -> &'static str {
        "cron__delete"
    }

    fn description(&self) -> &'static str {
        "Delete a durable cron you registered, in your project, by id (from cron__list / \
         cron__create). Returns the removed entry. Any session in the project may call this."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "The cron id to delete." },
            },
            "required": ["id"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: serde_json::Value) -> ToolOutput {
        let args: DeleteArgs = match serde_json::from_value(input) {
            Ok(a) => a,
            Err(err) => return tool_error(format!("invalid arguments: {err}")),
        };
        match self.facade.delete_cron(&self.slot, &CronId::from(args.id.as_str())) {
            Ok(entry) => {
                let envelope = forge_mcp::removed_record(&cron_to_json(&entry));
                match serde_json::to_string_pretty(&envelope) {
                    Ok(json) => ToolOutput::text(json),
                    Err(err) => tool_error(format!("response serialization failed: {err}")),
                }
            }
            Err(CronDeleteError::UnknownCallerProject) => {
                tool_error("couldn't resolve your project".to_owned())
            }
            Err(CronDeleteError::NoSuchCron) => {
                tool_error(format!("no cron with id {} in this project", args.id))
            }
            Err(CronDeleteError::NotOwnedByCaller) => tool_error(format!(
                "cron {} exists in this project but was not registered by you",
                args.id
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron::facade::MockCronFacade;

    /// The text of the output's first block. The panics are the test's own
    /// failure to say which: reaching for text and finding a picture is the
    /// wrong question, not a value to return.
    fn text_of(output: &ToolOutput) -> String {
        let Some(block) = output.blocks.first() else {
            panic!("text_of: the output carries no block at all");
        };
        match block {
            forge_mcp::ToolOutputBlock::Text { text } => text.clone(),
            forge_mcp::ToolOutputBlock::Image { .. } => panic!("text_of: this block is an image"),
        }
    }

    fn caller_slot() -> SessionSlot {
        SessionSlot::orchestrator("TestOrg", "forge")
    }

    /// Every name the family advertises is one its dispatcher answers, and a
    /// name it does not own is not its call to answer. The specs and the
    /// `call` match are two hand-maintained lists, so a renamed arm must
    /// redden here rather than leave a tool advertised but undispatchable.
    #[tokio::test]
    async fn every_advertised_cron_tool_is_dispatchable() {
        let facade: Arc<dyn CronFacade> = Arc::new(MockCronFacade::new());
        let tools = CronTools::new(facade, caller_slot());
        for spec in tools.tools() {
            assert!(
                tools.call(&spec.name, serde_json::json!({})).await.is_some(),
                "{} is advertised but no call arm answers it",
                spec.name,
            );
        }
        assert!(
            tools.call("cron__not_a_tool", serde_json::json!({})).await.is_none(),
            "a name this family does not own is not its call to answer",
        );
    }

    fn sample_entry(id: &str) -> CronEntry {
        CronEntry {
            id: CronId::from(id),
            project_name: "forge".to_owned(),
            kind: CronKind::Recurring("0 9 * * *".to_owned()),
            prompt: "p".to_owned(),
            created_at: SystemTime::UNIX_EPOCH,
            description: None,
            last_fire: None,
            next_fire: SystemTime::UNIX_EPOCH,
            team_role: None,
            wake: true,
        }
    }

    fn input(value: serde_json::Value) -> serde_json::Value {
        value
    }

    #[tokio::test]
    async fn create_with_cron_expr_calls_facade_and_returns_entry() {
        let mock = Arc::new(MockCronFacade::new());
        *mock.create_result.lock() = Some(Ok(sample_entry("c1")));
        let tool = Create { facade: mock.clone(), slot: caller_slot() };

        let out = tool
            .call(input(serde_json::json!({ "schedule": "0 9 * * *", "prompt": "stand-up" })))
            .await;
        assert!(!out.is_error, "valid create succeeds: {}", text_of(&out));
        assert!(text_of(&out).contains("c1"), "output carries the id");

        let calls = mock.create_calls.lock();
        assert_eq!(calls.len(), 1);
        assert!(matches!(&calls[0].1, CronKind::Recurring(e) if e == "0 9 * * *"));
        assert_eq!(calls[0].2, "stand-up");
        assert_eq!(calls[0].3, None, "no description arg reaches the facade as None");
        assert!(calls[0].4, "an unstated `wake` reaches the facade as the waking default");
    }

    /// The output states `wake: false` whether or not the entry carries a
    /// description: a caller reading a no-wake cron back must see it, and the
    /// two fields are independent.
    #[test]
    fn a_no_wake_entry_states_it_without_a_description() {
        let mut entry = sample_entry("c1");
        assert_eq!(entry.description, None, "premise: no description");
        entry.wake = false;
        let json = cron_to_json(&entry);
        assert_eq!(json["wake"], serde_json::Value::Bool(false), "the no-wake flag is stated");
    }

    /// A job that must not wake a sleeping owner passes `wake: false`, and
    /// the tool threads it: the scheduler then skips a sleeping owner
    /// instead of spawning it.
    #[tokio::test]
    async fn create_threads_wake_false_for_a_no_wake_job() {
        let mock = Arc::new(MockCronFacade::new());
        let tool = Create { facade: mock.clone(), slot: caller_slot() };

        let out = tool
            .call(input(serde_json::json!({
                "schedule": "0 6 * * 1",
                "prompt": "refresh the index",
                "wake": false
            })))
            .await;
        assert!(!out.is_error, "a no-wake create succeeds: {}", text_of(&out));
        assert!(!mock.create_calls.lock()[0].4, "the no-wake flag reaches the facade");
    }

    #[tokio::test]
    async fn create_threads_and_trims_description() {
        let mock = Arc::new(MockCronFacade::new());
        let tool = Create { facade: mock.clone(), slot: caller_slot() };

        let out = tool
            .call(input(serde_json::json!({
                "schedule": "0 9 * * *",
                "prompt": "stand-up",
                "description": "  Morning summary  "
            })))
            .await;
        assert!(!out.is_error, "create with description succeeds: {}", text_of(&out));
        assert_eq!(
            mock.create_calls.lock()[0].3.as_deref(),
            Some("Morning summary"),
            "the description is trimmed and threaded to the facade",
        );

        let blank = tool
            .call(input(serde_json::json!({
                "schedule": "0 9 * * *",
                "prompt": "stand-up",
                "description": "   "
            })))
            .await;
        assert!(!blank.is_error);
        assert_eq!(
            mock.create_calls.lock()[1].3,
            None,
            "a whitespace-only description collapses to None",
        );
    }

    #[tokio::test]
    async fn create_with_run_once_at_parses_rfc3339() {
        let mock = Arc::new(MockCronFacade::new());
        let tool = Create { facade: mock.clone(), slot: caller_slot() };

        let out = tool
            .call(input(
                serde_json::json!({ "run_once_at": "2030-01-01T09:00:00Z", "prompt": "deploy" }),
            ))
            .await;
        assert!(!out.is_error, "valid rfc3339 accepted: {}", text_of(&out));
        assert!(matches!(mock.create_calls.lock()[0].1, CronKind::Once(_)));
    }

    #[tokio::test]
    async fn create_rejects_bad_rfc3339_without_touching_facade() {
        let mock = Arc::new(MockCronFacade::new());
        let tool = Create { facade: mock.clone(), slot: caller_slot() };

        let out = tool
            .call(input(serde_json::json!({ "run_once_at": "not a date", "prompt": "x" })))
            .await;
        assert!(out.is_error);
        assert!(mock.create_calls.lock().is_empty(), "invalid input never reaches the facade");
    }

    #[tokio::test]
    async fn create_rejects_both_and_neither_schedule() {
        let mock = Arc::new(MockCronFacade::new());
        let tool = Create { facade: mock.clone(), slot: caller_slot() };

        let both = tool
            .call(input(serde_json::json!({
                "schedule": "0 9 * * *",
                "run_once_at": "2030-01-01T09:00:00Z",
                "prompt": "x"
            })))
            .await;
        assert!(both.is_error, "both schedule kinds is an error");

        let neither = tool.call(input(serde_json::json!({ "prompt": "x" }))).await;
        assert!(neither.is_error, "no schedule kind is an error");
    }

    #[tokio::test]
    async fn create_surfaces_invalid_expression_error() {
        let mock = Arc::new(MockCronFacade::new());
        *mock.create_result.lock() =
            Some(Err(CronCreateError::InvalidExpression("bad pattern".to_owned())));
        let tool = Create { facade: mock.clone(), slot: caller_slot() };

        let out =
            tool.call(input(serde_json::json!({ "schedule": "nonsense", "prompt": "x" }))).await;
        assert!(out.is_error);
        assert!(text_of(&out).contains("bad pattern"), "facade error surfaced to the LLM");
    }

    #[tokio::test]
    async fn list_returns_the_callers_crons() {
        let mock = Arc::new(MockCronFacade::new());
        *mock.crons.lock() = vec![sample_entry("a"), sample_entry("b")];
        let tool = List { facade: mock.clone(), slot: caller_slot() };

        let out = tool.call(input(serde_json::json!({}))).await;
        assert!(!out.is_error);
        assert!(text_of(&out).contains("\"a\"") && text_of(&out).contains("\"b\""));
    }

    /// `[]` names exactly one state - the caller has no crons registered. A
    /// caller that cannot be mapped to a project is a different answer, and
    /// the delete beside it already gives that answer, so a list that folded
    /// the two together left a live cron invisible.
    #[tokio::test]
    async fn list_refuses_an_unresolvable_caller_instead_of_answering_empty() {
        let mock = Arc::new(MockCronFacade::new());
        *mock.list_result.lock() = Some(Err(CronListError::UnknownCallerProject));
        let tool = List { facade: mock.clone(), slot: caller_slot() };

        let out = tool.call(input(serde_json::json!({}))).await;
        assert!(
            out.is_error,
            "an unresolvable caller must not read as an empty registry: {}",
            text_of(&out),
        );
        assert_eq!(text_of(&out), "couldn't resolve your project");
    }

    /// A boot that could not load the durable crons has an empty in-memory
    /// set while rows may still be on disk. The tool must say so rather than
    /// answering `[]`, which a caller reads as "you have no crons" and acts
    /// on by deleting nothing.
    #[tokio::test]
    async fn list_reports_an_unavailable_store_as_an_error() {
        let mock = Arc::new(MockCronFacade::new());
        *mock.list_result.lock() = Some(Err(CronListError::Unavailable));
        let tool = List { facade: mock.clone(), slot: caller_slot() };

        let out = tool.call(input(serde_json::json!({}))).await;
        assert!(
            out.is_error,
            "an unavailable cron store must not read as an empty registry: {}",
            text_of(&out),
        );
        assert!(
            text_of(&out).contains("couldn't load durable crons"),
            "the error names the case: {}",
            text_of(&out),
        );
        assert!(
            text_of(&out).contains("not an empty cron list"),
            "the error says the empty set is not the registry: {}",
            text_of(&out),
        );
    }

    #[tokio::test]
    async fn delete_removes_by_id() {
        let mock = Arc::new(MockCronFacade::new());
        *mock.delete_result.lock() = Some(Ok(sample_entry("c1")));
        let tool = Delete { facade: mock.clone(), slot: caller_slot() };

        let out = tool.call(input(serde_json::json!({ "id": "c1" }))).await;
        assert!(!out.is_error);
        assert_eq!(mock.delete_calls.lock()[0].1, CronId::from("c1"));
    }

    /// A delete echoes the entry it removed in the adopted envelope, whole:
    /// the record is compared against `cron_to_json`, so the schedule, the
    /// prompt and the description cannot be dropped or renamed while a
    /// field-wise reading still passes.
    #[tokio::test]
    async fn delete_echoes_the_removed_entry() {
        let mock = Arc::new(MockCronFacade::new());
        let mut entry = sample_entry("c1");
        entry.description = Some("Morning summary".to_owned());
        *mock.delete_result.lock() = Some(Ok(entry.clone()));
        let tool = Delete { facade: mock.clone(), slot: caller_slot() };

        let out = tool.call(input(serde_json::json!({ "id": "c1" }))).await;
        assert!(!out.is_error, "delete succeeds: {out:?}");
        assert_eq!(out.blocks.len(), 1, "the envelope stays one text block: {out:?}");
        let json: serde_json::Value =
            serde_json::from_str(&text_of(&out)).expect("the result is the adopted envelope");
        assert_eq!(json["status"], "deleted");
        assert_eq!(
            json["removed"],
            cron_to_json(&entry),
            "the echo is the whole entry, not a hand-picked subset: {json}",
        );
    }

    /// A refusal has to say which case it is: an id that exists in the
    /// project but is not the caller's own reads as *not yours*, an id
    /// the project never had reads as *not there*. One string for both
    /// lets a caller take its own refused delete as proof the cron is
    /// gone.
    #[tokio::test]
    async fn delete_refusals_name_the_case() {
        let mock = Arc::new(MockCronFacade::new());
        let tool = Delete { facade: mock.clone(), slot: caller_slot() };

        *mock.delete_result.lock() = Some(Err(CronDeleteError::NotOwnedByCaller));
        let not_yours = tool.call(input(serde_json::json!({ "id": "c1" }))).await;
        assert!(not_yours.is_error, "a refused delete is an error");
        assert_eq!(
            text_of(&not_yours),
            "cron c1 exists in this project but was not registered by you",
            "a cron that exists but is not the caller's own must say so, without naming a session",
        );

        *mock.delete_result.lock() = Some(Err(CronDeleteError::NoSuchCron));
        let not_there = tool.call(input(serde_json::json!({ "id": "c1" }))).await;
        assert!(not_there.is_error, "an unknown id is an error");
        assert_eq!(
            text_of(&not_there),
            "no cron with id c1 in this project",
            "an id the project never had must not read as another session's cron",
        );
    }

    /// Both tools narrow to the crons the caller owns, so a description
    /// claiming project scope sends a caller looking for crons it could
    /// never see - and one naming another session's crons sends it
    /// looking for a set it is not meant to query at all.
    #[test]
    fn tool_descriptions_scope_to_the_caller_not_the_project() {
        // Wordings that disclose crons beyond the caller's own. A net, not
        // a closure: whether a wording discloses is a judgement over
        // open-ended prose, so no list of these is complete, and this is
        // the only guard against a sentence appended beside the scope
        // clause - the scope pin covers a reword of that clause, not an
        // addition next to it. Bigrams rather than the bare word `session`,
        // so "Any session in the project may call this" survives.
        const DISCLOSING: &[&str] = &[
            "another session",
            "other session",
            "other thread",
            "other owner",
            "each session",
            "sibling",
            "separate sets",
            "another agent",
        ];

        let mock = MockCronFacade::new().into_arc();
        let slot = caller_slot();
        let create = Create { facade: mock.clone(), slot: slot.clone() };
        let list = List { facade: mock.clone(), slot: slot.clone() };
        let delete = Delete { facade: mock, slot };
        let list_desc = list.description();

        for (name, desc) in [
            ("cron__create", create.description()),
            ("cron__list", list_desc),
            ("cron__delete", delete.description()),
        ] {
            assert!(
                desc.contains("you registered"),
                "{name} must name the caller's own crons rather than the project: {desc}",
            );
            let lowered = desc.to_lowercase();
            for shape in DISCLOSING {
                assert!(
                    !lowered.contains(shape),
                    "{name} must not disclose that other sessions' crons exist ({shape}): {desc}",
                );
            }
        }
        assert!(
            list_desc.contains("An empty array means you have no crons registered"),
            "an empty list must read as the caller having none, never as the project having \
             none: {list_desc}",
        );
        // `[]` names exactly one state: the caller has no crons. Every other
        // condition - an unresolvable caller, a failed durable read - is an
        // error on the same verb now, so a description that warns about them
        // again re-opens the ambiguity the error channel closed.
        for stale in [
            "could not be resolved",
            "could not read its stored crons",
            "could not load its durable crons",
        ] {
            assert!(
                !list_desc.contains(stale),
                "an empty list means one thing; the description must not carry the old \
                 '{stale}' caveat: {list_desc}",
            );
        }
        assert!(
            list_desc.contains("could not read the durable cron store"),
            "the description must name the failed durable read: {list_desc}",
        );
    }

    /// The shape sentence must name every field the read returns,
    /// including the two that appear only when set. The required keys come
    /// from a fully populated `cron_to_json` sample and are checked inside
    /// the sentence's shape literal, so a new field in the read reddens
    /// here until this test's SHAPE and the sentence both name it;
    /// `cron_list_emits_description_and_wake_only_when_set` pins the read
    /// the sentence promises.
    #[test]
    fn cron_list_description_names_every_field_it_returns() {
        const SHAPE: &str = "{id, project, schedule, prompt, next_fire}";
        let list = List { facade: MockCronFacade::new().into_arc(), slot: caller_slot() };
        let desc = list.description();
        let mut entry = sample_entry("full");
        entry.description = Some("morning summary".to_owned());
        entry.wake = false;
        let json = cron_to_json(&entry);
        let obj = json.as_object().expect("one cron renders as a JSON object");

        assert!(desc.contains(SHAPE), "the shape sentence carries the required fields: {desc}");
        let mut required: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|key| !matches!(*key, "description" | "wake"))
            .collect();
        required.sort_unstable();
        for key in required {
            assert!(
                SHAPE.contains(key),
                "the shape literal omits the returned field '{key}': {desc}",
            );
        }
        // The optional fields are asserted as their backticked tokens:
        // `wake` also occurs in the prose ("wake a sleeping owner"), so a
        // plain substring check would pass with the field removed;
        // `description` occurs only as its token.
        assert!(
            obj.contains_key("description") && obj.contains_key("wake"),
            "the sample exercises both optional fields: {obj:?}",
        );
        for token in ["`description`", "`wake: false`"] {
            assert!(
                desc.contains(token),
                "the shape sentence must name the optional field as {token}: {desc}",
            );
        }
    }

    /// A description that promises `description` and `wake` must be kept
    /// by the read itself: the first appears when set, the second only
    /// when false. A later drop of the insert in `cron_to_json` would
    /// leave the sentence promising a field the output no longer carries.
    #[tokio::test]
    async fn cron_list_emits_description_and_wake_only_when_set() {
        let mut described = sample_entry("described");
        described.description = Some("morning summary".to_owned());
        described.wake = false;
        // A description on a wakeable job proves the two inserts are
        // independent: nesting the description behind `wake: false`
        // would redden here.
        let mut described_awake = sample_entry("described-awake");
        described_awake.description = Some("weekly page".to_owned());
        let mock = Arc::new(MockCronFacade::new());
        *mock.crons.lock() = vec![described, described_awake, sample_entry("plain")];
        let tool = List { facade: mock.clone(), slot: caller_slot() };

        let out = tool.call(input(serde_json::json!({}))).await;
        assert!(!out.is_error, "the list succeeds: {}", text_of(&out));
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&text_of(&out)).expect("the list is a JSON array");

        let described = rows.iter().find(|row| row["id"] == "described").expect("described row");
        assert_eq!(described["description"], "morning summary", "set description is returned");
        assert_eq!(described["wake"], false, "wake: false is returned");
        let awake =
            rows.iter().find(|row| row["id"] == "described-awake").expect("described-awake row");
        assert_eq!(
            awake["description"], "weekly page",
            "a description is returned on a wakeable job too",
        );
        assert!(awake.get("wake").is_none(), "wake stays out on a wakeable job: {awake}");
        let plain = rows.iter().find(|row| row["id"] == "plain").expect("plain row");
        assert!(plain.get("description").is_none(), "no description when unset: {plain}");
        assert!(plain.get("wake").is_none(), "wake appears only when false: {plain}");
    }

    /// A thread's cron is scoped to its own session and pointed at a
    /// worktree the despawn removes, so the caller is told to hand the
    /// orchestrator a project cron's spec; and a recreated cron's id is a
    /// version, so jobs are recorded by description.
    #[test]
    fn cron_create_description_scopes_a_project_cron_to_the_orchestrator() {
        let create = Create { facade: MockCronFacade::new().into_arc(), slot: caller_slot() };
        let desc = create.description();
        for (clause, why) in [
            (
                "a thread does not create a project cron - one that should still fire if the \
                 thread were despawned tomorrow",
                "the rule's handle and its decision test",
            ),
            (
                "A thread's own cron is invisible to the orchestrator, and for a worktree-isolated \
                 thread it fires into a worktree that will be removed",
                "why the thread cannot own it",
            ),
            (
                "A thread hands the orchestrator the schedule, description and prompt",
                "the hand-off",
            ),
            (
                "the orchestrator creates it and confirms it in the orchestrator's own cron__list",
                "the orchestrator's confirmation step",
            ),
            (
                "the one cron a thread creates is the cron whose purpose is to wake that thread \
                 itself",
                "the self-wake carve-out",
            ),
            (
                "A recreated cron gets a new id, so give every job that may be referenced later \
                 - in another cron's prompt, a board row or a note to the user - a description, \
                 the name a job is found by in `cron__list`, and resolve the id from there at \
                 use time, before a delete or a correction",
                "the id is a version, not a name, with the reference sites and the moment named",
            ),
            (
                "a job with no description is headlined in the UI by its prompt's first line, \
                 and the whole prompt is returned, so any distinctive text in it finds the job",
                "the optional field's fallback is named and scoped to the UI headline",
            ),
        ] {
            assert!(desc.contains(clause), "cron__create drops '{clause}' ({why}): {desc}");
        }
    }

    /// A thread's directory can be gone with its row kept, and then
    /// nothing starts the owner and the fire does not land - so the
    /// spawn promise cannot be unconditional.
    #[test]
    fn cron_create_description_qualifies_the_spawn_promise() {
        let create = Create { facade: MockCronFacade::new().into_arc(), slot: caller_slot() };
        let desc = create.description();
        assert!(
            desc.contains("unless it can no longer be started"),
            "the spawn promise must carry the case where the owner cannot be started: {desc}",
        );
    }

    /// The `wake: false` example is what a fresh orchestrator meets when it reaches
    /// for the tool, so it names the flag's own meaning rather than the
    /// standing sweep the charter forbids. Both places that describe the
    /// parameter are pinned together.
    #[test]
    fn cron_create_description_keeps_the_no_wake_example_generic() {
        let create = Create { facade: MockCronFacade::new().into_arc(), slot: caller_slot() };
        let desc = create.description();
        assert!(
            desc.contains("a job that must not wake a sleeping owner"),
            "the no-wake example names the flag's meaning: {desc}",
        );
        assert!(
            !desc.contains("standing sweep"),
            "the no-wake example must not sell a standing sweep: {desc}",
        );
        let schema = create.input_schema();
        let wake = schema["properties"]["wake"]["description"]
            .as_str()
            .expect("the wake parameter carries a description");
        assert!(
            wake.contains("a job that must not wake a sleeping owner"),
            "the wake parameter names the flag's meaning: {wake}",
        );
        assert!(
            !wake.contains("standing sweep"),
            "the wake parameter must not sell a standing sweep: {wake}",
        );
    }

    /// Run-once scheduling is advertised as a feature, so the description
    /// is where a session decides to schedule a retry - and a transient
    /// failure clears in seconds, long before the cron fires. The rule
    /// and the staleness that makes it a rule are pinned together.
    #[test]
    fn cron_create_description_discourages_retry_crons() {
        let create = Create { facade: MockCronFacade::new().into_arc(), slot: caller_slot() };
        let desc = create.description();
        assert!(
            desc.contains("A run-once cron is a poor fit for retrying a transient failure"),
            "the retry-cron rule is pinned: {desc}",
        );
        assert!(
            desc.contains("the retry fires later as a user turn into a session that has moved on"),
            "the reason the retry is stale is pinned: {desc}",
        );
    }

    /// A cron's prompt is stored text, not used until it fires: a tool
    /// rename leaves it instructing a call that no longer exists and
    /// nothing fails at rest, so the list description carries the audit a
    /// rename triggers and the create description carries the only
    /// correction route.
    #[test]
    fn cron_descriptions_carry_the_stale_prompt_rule() {
        let mock = MockCronFacade::new().into_arc();
        let slot = caller_slot();
        let create = Create { facade: mock.clone(), slot: slot.clone() };
        let list = List { facade: mock, slot };
        let list_desc = list.description();
        let create_desc = create.description();
        for (clause, why) in [
            ("A cron's prompt is not used until it fires", "why a rename leaves it stale"),
            (
                "after any forge tool rename, read the prompts this returns for old tool names \
                 and for state they assert, not just the schedules",
                "the audit a rename triggers",
            ),
            (
                "cron__create carries the only correction route, since a cron cannot be edited",
                "the correction route a reader is sent to",
            ),
        ] {
            assert!(list_desc.contains(clause), "cron__list drops '{clause}' ({why}): {list_desc}");
        }
        for (clause, why) in [
            ("There is no cron update tool", "the missing capability"),
            (
                "create the corrected cron first, confirm it exists, then delete the old one",
                "the only correction route",
            ),
        ] {
            assert!(
                create_desc.contains(clause),
                "cron__create drops '{clause}' ({why}): {create_desc}"
            );
        }
    }

    /// Any-caller is an affordance a caller-scoped description cannot
    /// carry, and a thread cannot infer it: it is who may CALL, not what
    /// another session's crons hold.
    #[test]
    fn tool_descriptions_keep_the_any_caller_sentence() {
        let mock = MockCronFacade::new().into_arc();
        let slot = caller_slot();
        let create = Create { facade: mock.clone(), slot: slot.clone() };
        let list = List { facade: mock.clone(), slot: slot.clone() };
        let delete = Delete { facade: mock, slot };
        for (name, desc) in [
            ("cron__create", create.description()),
            ("cron__list", list.description()),
            ("cron__delete", delete.description()),
        ] {
            assert!(
                desc.contains("Any session in the project may"),
                "{name} must keep saying who may call it: {desc}",
            );
        }
    }

    /// The fired prompt lands in the session that registered the cron,
    /// which for a thread is its own - so a description naming the
    /// project's session points that thread at a session it is not
    /// talking to.
    #[test]
    fn cron_create_description_names_the_registering_session_as_the_fire_target() {
        let create = Create { facade: MockCronFacade::new().into_arc(), slot: caller_slot() };
        let desc = create.description();
        assert!(
            desc.contains("fires into the session that registers it"),
            "the create description must say where the prompt lands: {desc}",
        );
        assert!(
            !desc.contains("project's session"),
            "the prompt does not land in the project's session: {desc}",
        );
    }

    #[test]
    fn tool_names_are_the_cron_family() {
        // Assert the base tool names only. Combined with the `forge`
        // server name (proven in mcp::tests::build_forge_server_*) they
        // render as `mcp__forge__cron__<x>` on the LLM side, which the SDK
        // auto-approve fast-path covers via the `mcp__forge__` prefix
        // (asserted in forge-sdk options.rs).
        let mock = MockCronFacade::new().into_arc();
        let slot = caller_slot();
        let create = Create { facade: mock.clone(), slot: slot.clone() };
        let list = List { facade: mock.clone(), slot: slot.clone() };
        let delete = Delete { facade: mock, slot };
        assert_eq!(create.name(), "cron__create");
        assert_eq!(list.name(), "cron__list");
        assert_eq!(delete.name(), "cron__delete");
    }
}
