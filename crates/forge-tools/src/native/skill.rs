//! `Skill`: load a skill's instructions into the turn, materialising a
//! built-in skill's asset tree and deciding whether a call forks.
//!
//! What the host supplies comes through [`SkillHost`]: the session's working
//! directory, session id, tool-use id and effort; the settings-derived gates
//! (bundled skills disabled, skill shell execution disabled, the
//! `skillOverrides` state, reading a file skill lossily); the port-only
//! built-in extras (the forked skill names and the workflow authoring
//! predicate); the slash-command and suggestion pool; the command registry
//! rows; the MCP-sourced skill view; the bash executor for a file skill's
//! shell blocks; and the permission predicates the connector's rule match
//! and ask gates read. The module supplies the tool's name, description and
//! input schema ([`tool`]), the input validation ([`validate_input`] and the
//! body's own field checks), the launch logic ([`execute`]), the
//! fork decision ([`forked_launch`], [`ForkedLaunch`], [`ForkedSkill`]), and
//! the pure prompt helpers the connector's turn loop reuses
//! ([`prompt_shell_handoff_placeholder`], [`prompt_shell_handoff_single`],
//! [`prompt_shell_handoff_output`], [`prompt_shell_handoff_list`],
//! [`apply_prompt_shell_handoffs`], [`workflow_prompt`],
//! [`expand_allowed_tools`]; [`frontmatter_model`] comes from
//! `forge_skills::runtime`, where the connector's commands path can share it).
//!
//! The connector keeps which tools are advertised and their order, the
//! schema coercions, the permission ask frames and deny sentences
//! (`skill_permission_gate` and `skill_rule_gate` stay connector-side, with
//! [`SkillOutcome`] carrying the decision they render), the hooks, the
//! `ToolContext` and the engine dispatch. The built-in catalogue and the
//! prompt machinery are read straight from `forge_skills::runtime`; the
//! connector supplies the port-only extras through the host.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

pub use forge_skills::runtime::frontmatter_model;
use forge_skills::runtime::{
    BuiltinSkill, DISABLED, OverrideState, OverrideSubject, PromptContext, ShellBlockRunner,
    closest, declared_fork_agent, declared_fork_context, declared_fork_effort, disabled_sentence,
    file_prompt, find, materialise, model_unavailable, non_skill_command_sentence,
    override_sentence, skills,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::native::wrap_tool_error;
use crate::native::{NativeInvalid, NativeTool};

/// What the moved Skill tool needs from its host: everything session-shaped
/// or connector-owned the module no longer reads itself. Implemented by the
/// connector.
pub trait SkillHost: Send + Sync {
    /// The session's working directory: the launch directory
    /// `${CLAUDE_PROJECT_DIR}` expands to and the shell blocks run in.
    fn cwd(&self) -> &Path;

    /// The session id (`${CLAUDE_SESSION_ID}`).
    fn session_id(&self) -> &str;

    /// The Skill call's tool-use id, which its shell blocks' ids carry; empty
    /// when the call has none.
    fn tool_use_id(&self) -> &str;

    /// The dispatching turn's effort, which built-in and inline shell-block
    /// children carry as `CLAUDE_EFFORT`.
    fn effort(&self) -> Option<&str>;

    /// `CLAUDE_CODE_DISABLE_BUNDLED_SKILLS` or the settings
    /// `disableBundledSkills`: the bundled skills leave the registry.
    fn bundled_skills_disabled(&self) -> bool;

    /// `CLAUDE_CODE_IS_COWORK` or the settings skill shell execution policy:
    /// file-skill shell blocks are redacted instead of run.
    fn skill_shell_disabled(&self) -> bool;

    /// The `skillOverrides` state for one subject, or `None` when the
    /// session's settings could not be loaded.
    fn override_state(&self, subject: &OverrideSubject<'_>) -> Option<OverrideState>;

    /// Reads a file skill's Markdown, replacing invalid UTF-8; the error
    /// string is the rendered read failure.
    fn read_text_lossy(&self, path: &Path) -> Result<String, String>;

    /// The port-only built-in forked skill names (the bundled
    /// `code-review`), which the fork path and the suggestion pool know
    /// beyond forge's shipped catalogue.
    fn forked_skill_names(&self) -> Vec<String>;

    /// Whether the workflow prompt's `workflow-authoring` pointer is
    /// available (`$me(options.tools)`).
    fn workflow_authoring_available(&self) -> bool;

    /// The suggestion-pool names ahead of the shipped catalogue, in the
    /// reference's pool order: the connector's slash commands and the
    /// suggestion-only command names. The module appends the shipped
    /// catalogue and [`SkillHost::forked_skill_names`].
    fn suggestion_names(&self) -> Vec<String>;

    /// The session's command registry rows: file-backed skills, commands,
    /// workflows and built-in command rows, in the reference's registry
    /// order.
    fn skill_rows(&self) -> Vec<SkillRow>;

    /// The connected MCP prompt command names the suggestion fallback reads.
    fn mcp_prompt_names(&self) -> Vec<String>;

    /// The MCP-sourced skill with this registry name (`<server>:<skill>`),
    /// when a connected server carries one.
    fn mcp_skill(&self, name: &str) -> Option<McpSkill>;

    /// Runs one built-in or forked skill's `!` block through the ungated
    /// foreground prompt shell (the port's `bash::run_skill_block`): the
    /// block's combined output with trailing whitespace trimmed, or the
    /// reference's failure sentence for the block's pattern.
    fn run_skill_block(&self, block: SkillBlock<'_>) -> Result<String, String>;

    /// Runs one inline file skill's `!` block through the Bash tool's
    /// permission gate with the block's synthetic tool-use id (the port's
    /// `bash::execute_prompt_shell`).
    fn run_prompt_shell(&self, block: PromptShellBlock<'_>) -> PromptShellAnswer;

    /// Whether a `Skill(<name>)` deny rule matches.
    fn skill_rule_denied(&self, name: &str) -> bool;

    /// Whether a `Skill(<name>)` allow rule matches.
    fn skill_rule_allowed(&self, name: &str) -> bool;

    /// Whether the Skill call was already granted (a `can_use_tool` answer, a
    /// `PermissionRequest` hook allow, or the legacy allow prompt) or the
    /// session runs in bypass-permissions mode. A PreToolUse hook allow and
    /// the auto-mode classifier approval are separate `ToolContext` fields the
    /// port's Skill gate ignores and are not folded in here.
    fn permission_granted(&self) -> bool;

    /// Whether a prompt surface exists for the Skill permission ask.
    fn permission_ask(&self) -> bool;
}

/// What kind of command registry row a [`SkillRow`] is: a file-backed
/// directory or plugin skill, a project or user workflow, or a built-in
/// command row the suggestion fallback names.
#[derive(Clone, Debug, Default)]
pub enum SkillRowKind {
    /// A directory or plugin skill whose prompt is read from a Markdown file.
    File {
        /// The Markdown file the skill reads its prompt from.
        path: PathBuf,
        /// `Base directory for this skill:` for a skill-kind row; a command
        /// file has none.
        base_dir: Option<PathBuf>,
    },
    /// A project or user workflow (`.claude/workflows/*.js`).
    Workflow,
    /// A built-in command row, which only the suggestion fallback names.
    #[default]
    BuiltinCommand,
}

/// One command registry row the Skill tool resolves against: a directory,
/// plugin or workflow skill, or a built-in command row the suggestion
/// fallback names.
#[derive(Clone, Debug, Default)]
pub struct SkillRow {
    /// The registry name.
    pub name: String,
    /// The row's aliases.
    pub aliases: Vec<String>,
    /// What kind of row this is.
    pub kind: SkillRowKind,
    /// The frontmatter `allowed-tools`, which the Skill tool grants.
    pub allowed_tools: Vec<String>,
    /// The frontmatter `when_to_use`, typed: the workflow prompt carries it.
    pub when_to_use: Option<String>,
    /// `disable-model-invocation: true`: the Skill tool refuses a model
    /// call.
    pub disable_model_invocation: bool,
    /// The loaded command object carries a non-standard non-empty key
    /// (`allowed-tools` entries, a disallowed list, hooks), so the Skill tool
    /// asks even in default mode.
    pub asks_permission: bool,
    /// The row's prompt description as the connector computed it: the
    /// frontmatter `description`, else the derived first body line with its
    /// heading marker stripped; `None` for a built-in command row. Deriving
    /// it is the connector's job, through `forge_skills::runtime`'s
    /// `declared_description` and `derived_description`.
    pub prompt_description: Option<String>,
    /// A skill's validated frontmatter `hooks` map, registered into the
    /// session when the Skill tool launches it.
    pub skill_hooks: Option<Value>,
}

impl SkillRow {
    /// The Markdown file a file-backed skill reads its prompt from, with its
    /// optional base directory; `None` for a workflow or built-in command row.
    fn file_parts(&self) -> Option<(&Path, Option<&Path>)> {
        match &self.kind {
            SkillRowKind::File { path, base_dir } => Some((path, base_dir.as_deref())),
            SkillRowKind::Workflow | SkillRowKind::BuiltinCommand => None,
        }
    }

    /// The `Base directory for this skill:` directory, for a file-backed
    /// skill row.
    fn base_dir(&self) -> Option<&Path> {
        self.file_parts().and_then(|(_, base_dir)| base_dir)
    }

    /// Whether the Skill tool resolves this row by name: a file-backed skill
    /// or a workflow. A built-in command row only feeds the suggestion pool.
    fn resolvable(&self) -> bool {
        !matches!(self.kind, SkillRowKind::BuiltinCommand)
    }
}

/// One MCP-sourced skill (`io.modelcontextprotocol/skills`) as the Skill tool
/// launches it.
pub struct McpSkill {
    /// The registry name (`<server>:<skill>`).
    pub name: String,
    /// `disable-model-invocation: true`: the Skill tool refuses a model
    /// call.
    pub disable_model_invocation: bool,
    render: Box<dyn Fn(&str) -> String + Send + Sync>,
}

impl McpSkill {
    /// An MCP-sourced skill whose prompt renders through `render_prompt`:
    /// the resource-root preamble, the stored SKILL.md body and the MCP
    /// argument substitution (no project/session variables and no shell
    /// blocks).
    pub fn new(
        name: impl Into<String>,
        disable_model_invocation: bool,
        render_prompt: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Self {
        Self { name: name.into(), disable_model_invocation, render: Box::new(render_prompt) }
    }

    /// The reference's `getPromptForCommand` for the caller's args.
    pub fn render_prompt(&self, args: &str) -> String {
        (self.render)(args)
    }
}

/// One skill `!` block run through the ungated foreground prompt shell (a
/// built-in skill's prompt or a forked file skill's prompt).
pub struct SkillBlock<'a> {
    /// The raw block pattern, e.g. `` !`printf x` ``.
    pub pattern: &'a str,
    /// The command inside the block.
    pub command: &'a str,
    /// The child's effort, which the forked file prompt leaves unset.
    pub effort: Option<&'a str>,
}

/// One file skill `!` block run through the Bash tool's permission gate.
pub struct PromptShellBlock<'a> {
    /// The raw block pattern, e.g. `` !`printf x` ``.
    pub pattern: &'a str,
    /// The command inside the block.
    pub command: &'a str,
    /// The block's synthetic tool-use id: `<call>:inner:preamble-<index>`.
    pub tool_use_id: &'a str,
    /// The dispatching turn's effort.
    pub effort: Option<&'a str>,
}

/// What a permission-gated prompt shell answers.
pub enum PromptShellAnswer {
    /// The block ran; its result content with trailing whitespace trimmed.
    Output(String),
    /// An auto session's ask or async-agent denial handed the block to the
    /// model; the module places a handoff placeholder for it.
    HandOff,
    /// The block failed; the final failure sentence the skill fails with.
    Failed(String),
}

/// What the Skill tool launched: the pieces the connector's
/// `Executed::SkillLaunched` carries.
pub struct SkillLaunch {
    /// The result block's content: `Launching skill: <name>`.
    pub block_content: String,
    /// The structured `tool_use_result`: `{success: true, commandName:
    /// <name>}`, plus `allowedTools` for a file or built-in skill whose
    /// expanded entries are non-empty.
    pub tool_use_result: Value,
    /// The prompt that enters the turn after the launch.
    pub follow_up: String,
    /// The skill's validated frontmatter `hooks` map, which the connector
    /// registers into the session.
    pub hooks: Option<Value>,
    /// The skill's base directory, when it has one.
    pub skill_root: Option<String>,
    /// The registry's canonical name, for re-invocation tracking.
    pub canonical_name: String,
}

/// What one Skill call returns. The connector maps each variant onto its
/// `Executed`; the permission sentences and ask frames stay connector-side.
pub enum SkillOutcome {
    /// The skill launched.
    Launched(SkillLaunch),
    /// The call failed: the message as the reference renders it, already
    /// `<tool_use_error>`-wrapped where the reference wraps it.
    Failed {
        /// The rendered failure message.
        message: String,
    },
    /// The input failed the tool's schema validation before execution.
    Invalid(NativeInvalid),
    /// A `Skill(<name>)` deny rule matched: the connector answers its
    /// `skill_rule_gate` denial (`Skill execution blocked by permission
    /// rules`, `permission-rule`).
    DeniedByRule,
    /// A file skill outside the auto-allow set needs the connector's
    /// permission ask: the connector builds its `Execute skill: <name>`
    /// `PermissionAsk` frame with the two `addRules` suggestions.
    NeedsPermission {
        /// The skill name the ask names.
        name: String,
        /// The call's input; the connector filters it to `skill` and `args`
        /// for the ask frame.
        input: Value,
        /// The row's prompt description as the connector computed it: the
        /// frontmatter `description`, else the derived first body line with
        /// its heading marker stripped; `None` for a built-in command row.
        /// The connector derives it through
        /// `forge_skills::runtime::declared_description` and
        /// `derived_description`.
        description: Option<String>,
    },
    /// The same ask refused for want of a prompt surface: the connector
    /// answers its `user-rejected` `Execute skill: <name>` denial.
    UserRejected {
        /// The skill name the denial names.
        name: String,
    },
    /// A forked skill reached the body bypassing the fork dispatcher: the
    /// connector answers its `NotPorted`.
    NotPorted,
}

/// The Skill tool's advertisement: its captured name, description and input
/// schema. The description is the static schema entry; the connector's
/// advertisement carries any session-shaped append (the coordinator
/// delegation paragraph).
pub fn tool() -> NativeTool {
    NativeTool {
        name: "Skill".to_owned(),
        description: SKILL_DESCRIPTION.to_owned(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "skill": {
                    "description": "The name of a skill from the available-skills list. Do not guess names.",
                    "type": "string"
                },
                "args": {
                    "description": "Optional arguments for the skill",
                    "type": "string"
                }
            },
            "required": [
                "skill"
            ],
            "additionalProperties": false
        }),
    }
}

/// The captured Skill description; `\u{2014}` is the reference's em dash.
const SKILL_DESCRIPTION: &str = "Invoke a skill.\n\nA skill is a packaged set of instructions the user or project has set up for a particular kind of task (deploy steps, a review checklist, a repo-specific workflow). Available skills appear in a system-reminder listing with one-line descriptions. When the task at hand is one a listed skill covers, call this tool first \u{2014} the skill's instructions load into the turn for you to follow in place of your default approach; some skills instead run in a subagent and return the finished result. A skill that runs in the background returns only the agent's name \u{2014} its result arrives later as a task notification, so don't wait on it or invoke it again in the meantime. Users may also ask for one by name (`/<name>`, or \"slash command\"); that's a request to invoke it.\n\n- `skill`: exact name from the listing, no leading slash. Plugin skills use `plugin:skill`. Directory-scoped skills are listed with a path prefix (`apps/web:deploy`); when both scoped and unscoped variants of a name exist, pick the one whose directory contains the files you're working on (most specific wins; unscoped otherwise).\n- `args`: optional arguments to pass through.\n\nOnly names from the listing (or that the user typed explicitly) are valid. Built-in CLI commands (`/help`, `/clear`, \u{2026}) aren't skills. If a `<command-name>` block is already present this turn, the skill is loaded \u{2014} follow it directly rather than calling again.\n";

/// The reference's schema failure for one of this tool's fields.
fn invalid_field(field: &str) -> NativeInvalid {
    let details = json!([{
        "expected": "string",
        "code": "invalid_type",
        "path": [field],
        "message": "Invalid input",
    }]);
    let pretty = serde_json::to_string_pretty(&details).unwrap_or_default();
    NativeInvalid {
        content: format!(
            "<tool_use_error>InputValidationError: Skill failed due to the following issue:\nThe parameter `{field}` type is expected as `string` but provided as `unknown`</tool_use_error>"
        ),
        tool_use_result: format!("InputValidationError: {pretty}"),
    }
}

/// Validates a Skill call against the tool's schema, returning the refusal
/// content and `tool_use_result` the connector renders: `skill` must be a
/// string, and `args` a string when present.
pub fn validate_input(input: &Value) -> Option<NativeInvalid> {
    let fields = input.as_object()?;
    let mut lines: Vec<String> = Vec::new();
    let mut issues: Vec<Value> = Vec::new();
    for (field, required) in [("skill", true), ("args", false)] {
        let valid = match fields.get(field) {
            Some(Value::String(_)) => true,
            None => !required,
            Some(_) => false,
        };
        if !valid {
            lines.push(format!(
                "The parameter `{field}` type is expected as `string` but provided as `unknown`"
            ));
            issues.push(json!({
                "expected": "string",
                "code": "invalid_type",
                "path": [field],
                "message": "Invalid input",
            }));
        }
    }
    if lines.is_empty() {
        return None;
    }
    let pretty = serde_json::to_string_pretty(&Value::Array(issues)).unwrap_or_default();
    let plural = if lines.len() > 1 { "issues" } else { "issue" };
    Some(NativeInvalid {
        content: format!(
            "<tool_use_error>InputValidationError: Skill failed due to the following {plural}:\n{}</tool_use_error>",
            lines.join("\n")
        ),
        tool_use_result: format!("InputValidationError: {pretty}"),
    })
}

/// Runs a Skill call: the built-in asset path, a file skill, an MCP-sourced
/// skill, or the refusal sentences.
pub fn execute(input: &Value, host: &dyn SkillHost) -> SkillOutcome {
    // The reference validates the tool's own schema before it reads anything.
    // Its renderer reports `unknown` for both fields, and extra keys are
    // accepted.
    if !input.get("skill").is_some_and(Value::is_string) {
        return SkillOutcome::Invalid(invalid_field("skill"));
    }
    if let Some(args) = input.get("args")
        && !args.is_string()
    {
        return SkillOutcome::Invalid(invalid_field("args"));
    }
    let raw = input["skill"].as_str().unwrap_or_default();
    let name = raw.trim();
    if name.is_empty() {
        return SkillOutcome::Failed {
            message: wrap_tool_error(&format!("Invalid skill format: {raw}")),
        };
    }
    let name = name.strip_prefix('/').unwrap_or(name);
    let bundled_disabled = host.bundled_skills_disabled();
    // `disableBundledSkills` removes the merged built-in skill group from the
    // registry, so those names read as unknown.
    let asset = if bundled_disabled { None } else { find(name) };
    if asset.is_none()
        && !bundled_disabled
        && host.forked_skill_names().iter().any(|forked| forked == name)
    {
        // The engine's dispatcher runs the fork before this tool body
        // (`forked_launch`); reaching here means the call bypassed it. The
        // deny gate still answers first, and the fork name reads as the
        // missing tool it would be without a runner.
        if host.skill_rule_denied(name) {
            return SkillOutcome::DeniedByRule;
        }
        return SkillOutcome::NotPorted;
    }
    let Some(asset) = asset else {
        // A reserved or disabled name answers its sentence before any
        // registry resolution, as `WNt` does.
        if DISABLED.contains(&name) {
            return SkillOutcome::Failed { message: wrap_tool_error(&disabled_sentence(name)) };
        }
        // A directory or plugin skill carries its prompt in a Markdown file;
        // the bundled catalog is only part of the registry the Skill tool
        // resolves against.
        if let Some(item) = resolve_skill(name, host) {
            return launch_file_skill(&item, name, input, host);
        }
        // An MCP-sourced skill (`io.modelcontextprotocol/skills`) joins the
        // same registry under `<server>:<skill>` (the reference's
        // `mcpCommands` merged into the command list as `type:"prompt"`).
        if let Some(skill) = host.mcp_skill(name) {
            return launch_mcp_skill(&skill, name, input, host);
        }
        let message = if DISABLED.contains(&name) {
            disabled_sentence(name)
        } else if let Some(sentence) = non_skill_command_sentence(name) {
            sentence
        } else {
            // The reference's suggestion pool is the whole registry, so a
            // typo can point at a directory, plugin or MCP item too.
            let mut suggestion = builtin_suggestion(name, host);
            if suggestion.is_none() {
                let mut registry: Vec<String> =
                    host.skill_rows().into_iter().map(|row| row.name).collect();
                registry.extend(host.mcp_prompt_names());
                suggestion = closest(name, registry.iter().map(String::as_str)).map(str::to_owned);
            }
            match suggestion {
                Some(suggestion) => format!("Unknown skill: {name}. Did you mean {suggestion}?"),
                None => format!("Unknown skill: {name}"),
            }
        };
        return SkillOutcome::Failed { message: wrap_tool_error(&message) };
    };
    launch_builtin_skill(asset, name, input, host)
}

/// Launches a built-in asset: the model-invocation, override and deny gates,
/// then the prompt, materialisation and the `allowed-tools` grant.
fn launch_builtin_skill(
    asset: &BuiltinSkill,
    name: &str,
    input: &Value,
    host: &dyn SkillHost,
) -> SkillOutcome {
    if asset.disable_model_invocation {
        return SkillOutcome::Failed { message: wrap_tool_error(&disabled_sentence(name)) };
    }
    if let Some(state) = host.override_state(&OverrideSubject { name, aliases: &[] })
        && model_unavailable(state)
    {
        let explicit = !matches!(state, OverrideState::On);
        return SkillOutcome::Failed {
            message: wrap_tool_error(&override_sentence(name, false, explicit)),
        };
    }
    if host.skill_rule_denied(name) {
        return SkillOutcome::DeniedByRule;
    }
    let args = input["args"].as_str().unwrap_or_default();
    let served = match builtin_prompt(asset, args, host) {
        Ok(prompt) => prompt,
        Err(message) => return SkillOutcome::Failed { message },
    };
    let (prompt, materialised_dir) = match materialise(asset) {
        Ok(Some(directory)) => (
            format!("Base directory for this skill: {}\n\n{served}", directory.to_string_lossy()),
            Some(directory),
        ),
        Ok(None) => (served, None),
        Err(message) => return SkillOutcome::Failed { message },
    };
    // `oSt` substitutes the directory variables in `allowed-tools` before the
    // tool result carries them, as the file path does.
    let allowed_tools =
        expand_tool_entries(&asset.allowed_tools, materialised_dir.as_deref(), host.cwd());
    let mut data = Map::new();
    data.insert("success".to_owned(), json!(true));
    data.insert("commandName".to_owned(), json!(name));
    if !allowed_tools.is_empty() {
        data.insert("allowedTools".to_owned(), json!(allowed_tools));
    }
    SkillOutcome::Launched(SkillLaunch {
        block_content: format!("Launching skill: {name}"),
        tool_use_result: Value::Object(data),
        follow_up: prompt,
        hooks: asset.hooks.clone(),
        skill_root: None,
        canonical_name: name.to_owned(),
    })
}

/// What the engine's dispatcher does with a `Skill` call: run the reference's
/// forked execution, answer with an already-decided result, or fall through
/// to the ordinary tool path.
pub enum ForkedLaunch {
    /// The engine runs the fork as a nested general-purpose turn.
    Fork(ForkedSkill),
    /// The call is already decided.
    Result(SkillOutcome),
    /// The call goes to the ordinary tool path.
    Inline,
}

/// A forked skill launch the engine runs as a nested general-purpose turn.
pub struct ForkedSkill {
    /// The skill's registry name.
    pub name: String,
    /// The call's arguments.
    pub args: String,
    /// A file skill's generated prompt, when the skill is file-backed; the
    /// bundled `code-review` fork leaves this `None` and the engine builds
    /// its code-review prompt.
    pub prompt: Option<String>,
    /// The file skill's frontmatter `agent:` type, when it declares one.
    pub agent: Option<String>,
    /// The file skill's frontmatter `model:` value, when it declares one.
    pub model: Option<String>,
    /// The file skill's frontmatter `effort:` level, when it declares one.
    pub effort: Option<String>,
}

/// The forked-execution decision for a `Skill` call, taken before the sync
/// tool path runs. The reference's `It` forks a prompt command when
/// `getContext()` is `fork` (a headless session without the report-findings
/// route): the bundled `code-review` skill is one, and a file-backed project
/// or user skill declares the same context in its frontmatter
/// (`context: fork`). The kill switch removes only the bundled entry; a
/// file skill without the context, a model-disabled one, and a malformed
/// call hand the call to the ordinary path, which answers the reference's
/// unknown-skill, disabled or launch sentences.
pub fn forked_launch(
    input: &Value,
    host: &dyn SkillHost,
    forked_skill: Option<&str>,
) -> ForkedLaunch {
    if !input.get("skill").is_some_and(Value::is_string) {
        return ForkedLaunch::Inline;
    }
    if let Some(args) = input.get("args")
        && !args.is_string()
    {
        return ForkedLaunch::Inline;
    }
    let raw = input["skill"].as_str().unwrap_or_default();
    let name = raw.trim();
    let name = name.strip_prefix('/').unwrap_or(name);
    let bundled = host.forked_skill_names().iter().any(|forked| forked == name);
    let file = if bundled {
        None
    } else {
        match resolve_skill(name, host) {
            Some(item) if item.file_parts().is_some() => Some(item),
            _ => None,
        }
    };
    let forks = bundled
        || file.as_ref().is_some_and(|item| {
            item.file_parts()
                .and_then(|(path, _)| host.read_text_lossy(path).ok())
                .is_some_and(|text| declared_fork_context(&text))
        });
    if !forks {
        return ForkedLaunch::Inline;
    }
    // `It`'s recursion guard: the fork's own turn may not fork the same
    // skill again.
    if forked_skill == Some(name) {
        return ForkedLaunch::Result(SkillOutcome::Failed {
            message: wrap_tool_error(&format!(
                "Skill {name} is already executing in this forked context \u{2014} you are the subagent running it. Execute the instructions in the skill body directly instead of re-invoking the Skill tool."
            )),
        });
    }
    // A model-disabled file skill answers its sentence on the ordinary path.
    if file.as_ref().is_some_and(|item| item.disable_model_invocation) {
        return ForkedLaunch::Inline;
    }
    let bundled_disabled = host.bundled_skills_disabled();
    if bundled && bundled_disabled {
        // The kill switch removes the bundled entry from the registry, so
        // the ordinary path answers `Unknown skill`.
        return ForkedLaunch::Inline;
    }
    let (subject_name, aliases): (&str, &[String]) = match &file {
        Some(item) => (&item.name, &item.aliases),
        None => (name, &[]),
    };
    if let Some(state) = host.override_state(&OverrideSubject { name: subject_name, aliases })
        && matches!(state, OverrideState::UserInvocableOnly | OverrideState::Off)
    {
        // Measured 2026-12-06: a model call under `skillOverrides` off
        // answers the same sentence the init/security-review gate uses.
        return ForkedLaunch::Result(SkillOutcome::Failed {
            message: wrap_tool_error(&override_sentence(name, false, false)),
        });
    }
    // `checkPermissions`' deny scan outranks the fork.
    if host.skill_rule_denied(name) {
        return ForkedLaunch::Result(SkillOutcome::DeniedByRule);
    }
    // A file skill outside the auto-allow set asks before it runs; the
    // ordinary path owns that ask (and its no-channel denial).
    if file.as_ref().is_some_and(|item| item.asks_permission)
        && !host.skill_rule_allowed(name)
        && !host.permission_granted()
    {
        return ForkedLaunch::Inline;
    }
    let prompt = match &file {
        Some(item) => {
            let Some((path, base_dir)) = item.file_parts() else {
                return ForkedLaunch::Inline;
            };
            let text = host.read_text_lossy(path).ok().unwrap_or_default();
            let shell_disabled = host.skill_shell_disabled();
            let runner = |pattern: &str, command: &str| {
                host.run_skill_block(SkillBlock { pattern, command, effort: None })
            };
            let runner_ref: Option<&ShellBlockRunner<'_>> = (!shell_disabled).then_some(&runner);
            let prompt_context = PromptContext {
                cwd: host.cwd(),
                session_id: host.session_id(),
                shell_disabled,
                runner: runner_ref,
            };
            match file_prompt(
                &text,
                base_dir,
                input["args"].as_str().unwrap_or_default(),
                &prompt_context,
            ) {
                Ok(prompt) => Some((prompt, text)),
                Err(message) => return ForkedLaunch::Result(SkillOutcome::Failed { message }),
            }
        }
        None => None,
    };
    let (prompt, agent, model, effort) = match prompt {
        Some((prompt, text)) => (
            Some(prompt),
            declared_fork_agent(&text),
            frontmatter_model(&text),
            declared_fork_effort(&text),
        ),
        None => (None, None, None, None),
    };
    ForkedLaunch::Fork(ForkedSkill {
        name: name.to_owned(),
        args: input["args"].as_str().unwrap_or_default().to_owned(),
        prompt,
        agent,
        model,
        effort,
    })
}

/// Serves a directory or plugin skill's Markdown prompt: the base-directory
/// line, the body with its variables and args substituted, its shell blocks
/// expanded (or redacted by policy), and its `allowed-tools` granted.
fn launch_file_skill(
    item: &SkillRow,
    name: &str,
    input: &Value,
    host: &dyn SkillHost,
) -> SkillOutcome {
    if item.disable_model_invocation {
        return SkillOutcome::Failed { message: wrap_tool_error(&disabled_sentence(name)) };
    }
    if let Some(state) =
        host.override_state(&OverrideSubject { name: &item.name, aliases: &item.aliases })
        && model_unavailable(state)
    {
        let explicit = !matches!(state, OverrideState::On);
        return SkillOutcome::Failed {
            message: wrap_tool_error(&override_sentence(name, false, explicit)),
        };
    }
    if host.skill_rule_denied(name) {
        return SkillOutcome::DeniedByRule;
    }
    let rule_allowed = host.skill_rule_allowed(name);
    // The reference asks unless the entry is a prompt command with only the
    // standard frontmatter keys (`allowed-tools` with entries,
    // `disallowed-tools`, `hooks` and `shell` are outside that set), and every
    // workflow asks. A settings allow rule for the name skips the ask.
    if item.asks_permission && !rule_allowed && !host.permission_granted() {
        if host.permission_ask() {
            return SkillOutcome::NeedsPermission {
                name: name.to_owned(),
                input: input.clone(),
                description: item.prompt_description.clone(),
            };
        }
        return SkillOutcome::UserRejected { name: name.to_owned() };
    }
    if matches!(item.kind, SkillRowKind::Workflow) {
        let mut data = Map::new();
        data.insert("success".to_owned(), json!(true));
        data.insert("commandName".to_owned(), json!(name));
        let authoring_skill = host.workflow_authoring_available();
        return SkillOutcome::Launched(SkillLaunch {
            block_content: format!("Launching skill: {name}"),
            tool_use_result: Value::Object(data),
            follow_up: workflow_prompt(
                item,
                input["args"].as_str().unwrap_or_default(),
                authoring_skill,
            ),
            hooks: item.skill_hooks.clone(),
            skill_root: None,
            canonical_name: item.name.clone(),
        });
    }
    let Some((path, base_dir)) = item.file_parts() else {
        return SkillOutcome::Failed {
            message: wrap_tool_error(&format!("Unknown skill: {name}")),
        };
    };
    let text = match host.read_text_lossy(path) {
        Ok(text) => text,
        Err(error) => {
            return SkillOutcome::Failed {
                message: wrap_tool_error(&format!("Skill {name} could not be read: {error}")),
            };
        }
    };
    let shell_disabled = host.skill_shell_disabled();
    // The reference runs each block through the Bash tool, so its permission
    // gate applies, but the Skill call's own approval is not the block's: a
    // broker, hook or classifier answer that let the skill launch starts the
    // block gate clean. In an auto session an ask is handed to the model
    // (`promptShellHandOff`), leaving a placeholder until every block is read.
    let handoffs: RefCell<Vec<(usize, String)>> = RefCell::new(Vec::new());
    let block_index = Cell::new(0usize);
    let effort = host.effort();
    // `y`: this launch's blocks carry the Skill call's id plus `:inner`, or a
    // fresh uuid when the call has no id.
    let tool_use_id = host.tool_use_id();
    let inner = if tool_use_id.is_empty() {
        format!("{}:inner", Uuid::new_v4())
    } else {
        format!("{tool_use_id}:inner")
    };
    let runner = |pattern: &str, command: &str| -> Result<String, String> {
        let index = block_index.get();
        block_index.set(index + 1);
        let block_id = format!("{inner}:preamble-{index}");
        match host.run_prompt_shell(PromptShellBlock {
            pattern,
            command,
            tool_use_id: &block_id,
            effort,
        }) {
            PromptShellAnswer::Output(text) => Ok(text),
            PromptShellAnswer::HandOff => {
                handoffs.borrow_mut().push((index, command.trim().to_owned()));
                Ok(prompt_shell_handoff_placeholder(index))
            }
            PromptShellAnswer::Failed(sentence) => Err(sentence),
        }
    };
    let runner_ref: Option<&ShellBlockRunner<'_>> = (!shell_disabled).then_some(&runner);
    let prompt_context = PromptContext {
        cwd: host.cwd(),
        session_id: host.session_id(),
        shell_disabled,
        runner: runner_ref,
    };
    let mut served = match file_prompt(
        &text,
        base_dir,
        input["args"].as_str().unwrap_or_default(),
        &prompt_context,
    ) {
        Ok(prompt) => prompt,
        Err(message) => return SkillOutcome::Failed { message },
    };
    // The handoffs are rendered after every block, as the reference does: one
    // command inlines its instruction at the block, several prepend a numbered
    // list and leave `[output of command N, ...]` at each block.
    let handoffs = handoffs.into_inner();
    if !handoffs.is_empty() {
        served = apply_prompt_shell_handoffs(served, &handoffs);
    }
    // `oSt` substitutes the directory variables in `allowed-tools` before the
    // tool result carries them. `${CLAUDE_PROJECT_DIR}` is the launch
    // directory (`wn()`), never the repository root.
    let allowed_tools = expand_allowed_tools(item, host.cwd());
    let mut data = Map::new();
    data.insert("success".to_owned(), json!(true));
    data.insert("commandName".to_owned(), json!(name));
    if !allowed_tools.is_empty() {
        data.insert("allowedTools".to_owned(), json!(allowed_tools));
    }
    SkillOutcome::Launched(SkillLaunch {
        block_content: format!("Launching skill: {name}"),
        tool_use_result: Value::Object(data),
        follow_up: served,
        hooks: item.skill_hooks.clone(),
        skill_root: base_dir.map(|path| path.to_string_lossy().into_owned()),
        canonical_name: item.name.clone(),
    })
}

/// Launches an MCP-sourced skill: the reference's `oSt` prompt command, whose
/// body is the stored SKILL.md markdown (`getPromptForCommand`). Its
/// `disable-model-invocation` and `skillOverrides` gates use the same
/// sentences as a file skill; its `z9t()`-cleared field set never asks for
/// permission (only the deny rule and the allow rule apply), and its body
/// runs with the MCP argument escaping and no shell blocks.
fn launch_mcp_skill(
    skill: &McpSkill,
    name: &str,
    input: &Value,
    host: &dyn SkillHost,
) -> SkillOutcome {
    if skill.disable_model_invocation {
        return SkillOutcome::Failed { message: wrap_tool_error(&disabled_sentence(name)) };
    }
    if let Some(state) = host.override_state(&OverrideSubject { name: &skill.name, aliases: &[] })
        && model_unavailable(state)
    {
        let explicit = !matches!(state, OverrideState::On);
        return SkillOutcome::Failed {
            message: wrap_tool_error(&override_sentence(name, false, explicit)),
        };
    }
    if host.skill_rule_denied(name) {
        return SkillOutcome::DeniedByRule;
    }
    let follow_up = skill.render_prompt(input["args"].as_str().unwrap_or_default());
    let mut data = Map::new();
    data.insert("success".to_owned(), json!(true));
    data.insert("commandName".to_owned(), json!(name));
    SkillOutcome::Launched(SkillLaunch {
        block_content: format!("Launching skill: {name}"),
        tool_use_result: Value::Object(data),
        follow_up,
        hooks: None,
        skill_root: None,
        canonical_name: skill.name.clone(),
    })
}

/// The `allowed-tools` entries after `oSt`'s substitutions. The reference
/// expands the skill directory and the project directory here.
pub fn expand_allowed_tools(item: &SkillRow, project: &Path) -> Vec<String> {
    expand_tool_entries(&item.allowed_tools, item.base_dir(), project)
}

/// `oSt`: the directory variables in an `allowed-tools` entry, substituted
/// before the entry reaches a permission rule or a transcript.
fn expand_tool_entries(entries: &[String], base_dir: Option<&Path>, project: &Path) -> Vec<String> {
    entries
        .iter()
        .map(|tool| {
            let mut tool = tool.clone();
            if let Some(dir) = base_dir {
                tool = tool.replace("${CLAUDE_SKILL_DIR}", &dir.to_string_lossy());
            }
            tool.replace("${CLAUDE_PROJECT_DIR}", &project.to_string_lossy())
        })
        .collect()
}

/// The prompt a plugin workflow serves: the name, description, optional
/// `whenToUse`, and the `Workflow(...)` invocation the model is told to make.
/// The name is the command's registry name, plugin prefix included. The
/// trailing authoring-skill sentence is the reference's `l` clause, which is
/// present only while `$me(options.tools)` says the skill is invocable.
pub fn workflow_prompt(item: &SkillRow, args: &str, authoring: bool) -> String {
    let workflow = &item.name;
    let description = item.prompt_description.clone().unwrap_or_default();
    let when = item
        .when_to_use
        .as_deref()
        .filter(|when| !when.trim().is_empty())
        .map(|when| format!("\n\n{when}"))
        .unwrap_or_default();
    let args = args.trim();
    let name_json = serde_json::to_string(workflow).unwrap_or_else(|_| format!("\"{workflow}\""));
    let invoke = if args.is_empty() {
        format!("{{ name: {name_json} }}")
    } else {
        let args_json = serde_json::to_string(args).unwrap_or_else(|_| format!("\"{args}\""));
        format!("{{ name: {name_json}, args: {args_json} }}")
    };
    let authoring = if authoring {
        "\n\nIf the user asks you to modify this workflow or write a new script, load the `workflow-authoring` skill first."
    } else {
        ""
    };
    format!(
        "Run the \"{workflow}\" workflow.\n\n{description}{when}\n\nInvoke: Workflow({invoke}){authoring}"
    )
}

/// The NUL-wrapped marker `Vte` leaves where a handed-off block was.
pub fn prompt_shell_handoff_placeholder(index: usize) -> String {
    format!("\u{0}promptShellHandOff:{index}\u{0}")
}

/// The inlined instruction a single handed-off command leaves at its block.
pub fn prompt_shell_handoff_single(command: &str) -> String {
    let lead = "run this first, exactly as written, and use its output:";
    if command.contains(['`', '\n']) {
        format!("[{lead}]\n```\n{command}\n```")
    } else {
        format!("[{lead} `{command}`]")
    }
}

/// The `[output of command N, ...]` marker several handoffs leave at each
/// block.
pub fn prompt_shell_handoff_output(position: usize, command: &str) -> String {
    if command.contains(['`', '\n']) {
        format!("[output of command {position}]")
    } else {
        format!("[output of command {position}, `{command}`]")
    }
}

/// `rNt` for a prompt whose handed-off commands are all Bash calls.
pub fn prompt_shell_handoff_list(handoffs: &[(usize, String)]) -> String {
    let mut lines = vec![format!(
        "[Run these {} commands first, exactly as written, and use their output where each is named below. Run them one per call, or all in one Bash call joined with &&.]",
        handoffs.len()
    )];
    for (position, (_, command)) in handoffs.iter().enumerate() {
        if command.contains(['`', '\n']) {
            lines.push(format!("{}.\n```\n{command}\n```", position + 1));
        } else {
            lines.push(format!("{}. `{command}`", position + 1));
        }
    }
    lines.join("\n")
}

/// Replaces each handoff placeholder, in prompt order.
pub fn apply_prompt_shell_handoffs(mut prompt: String, handoffs: &[(usize, String)]) -> String {
    if handoffs.len() == 1 {
        let (index, command) = &handoffs[0];
        return prompt.replace(
            &prompt_shell_handoff_placeholder(*index),
            &prompt_shell_handoff_single(command),
        );
    }
    for (position, (index, command)) in handoffs.iter().enumerate() {
        prompt = prompt.replace(
            &prompt_shell_handoff_placeholder(*index),
            &prompt_shell_handoff_output(position + 1, command),
        );
    }
    format!("{}\n\n{}", prompt_shell_handoff_list(handoffs), prompt)
}

/// `Xs`/`ge`: an exact name in the file-backed registry wins over every
/// alias; only when no exact match exists does the alias fallback apply, and
/// its first match is used. (Built-in commands are outside this registry:
/// the Skill tool answers a built-in UI or CLI name with its non-skill
/// sentence before the suggestion pool runs.)
fn resolve_skill(name: &str, host: &dyn SkillHost) -> Option<SkillRow> {
    resolve_skill_in(name, host.skill_rows())
}

fn resolve_skill_in(name: &str, items: Vec<SkillRow>) -> Option<SkillRow> {
    let file_items: Vec<SkillRow> = items.into_iter().filter(SkillRow::resolvable).collect();
    if let Some(item) = file_items.iter().find(|item| item.name == name) {
        return Some(item.clone());
    }
    file_items.iter().find(|item| item.aliases.iter().any(|alias| alias.as_str() == name)).cloned()
}

/// The built-in suggestion pool's answer for a typo: the connector's
/// suggestion names in order, then the shipped skill names, then the forked
/// names.
fn builtin_suggestion(name: &str, host: &dyn SkillHost) -> Option<String> {
    let mut pool: Vec<String> = host.suggestion_names();
    pool.extend(skills().iter().map(|skill| skill.name.to_owned()));
    pool.extend(host.forked_skill_names());
    closest(name, pool.iter().map(String::as_str)).map(str::to_owned)
}

/// The prompt a built-in skill serves in this working directory, with its
/// shell blocks run through the host's ungated prompt shell.
fn builtin_prompt(
    asset: &BuiltinSkill,
    args: &str,
    host: &dyn SkillHost,
) -> Result<String, String> {
    let effort = host.effort();
    let runner = |pattern: &str, command: &str| {
        host.run_skill_block(SkillBlock { pattern, command, effort })
    };
    let runner_ref: Option<&ShellBlockRunner<'_>> = Some(&runner);
    let context = PromptContext {
        cwd: host.cwd(),
        session_id: host.session_id(),
        shell_disabled: false,
        runner: runner_ref,
    };
    let Some(text) = asset.skill_md() else {
        return Err(format!("Skill {} has no SKILL.md", asset.name));
    };
    file_prompt(text, None, args, &context)
}

#[cfg(test)]
mod tests;
