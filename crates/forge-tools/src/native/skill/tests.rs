//! The Skill tool's validation, launch paths, fork decision, prompt helpers
//! and suggestions.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::*;

const SLASH_COMMANDS: [&str; 21] = [
    "agents",
    "auto-mode-setup",
    "autocompact",
    "clear",
    "color",
    "compact",
    "config",
    "output-style",
    "context",
    "effort",
    "fast",
    "mcp",
    "model",
    "workflow-launch-exec",
    "reload-plugins",
    "reload-skills",
    "rename",
    "usage",
    "insights",
    "recap",
    "goal",
];
const SUGGESTION_ONLY: [&str; 3] = ["copy", "cd", "skills"];

/// One recorded skill shell block call.
struct RecordedBlock {
    pattern: String,
    command: String,
    tool_use_id: Option<String>,
    effort: Option<String>,
}

/// One MCP-sourced skill row the mock host serves.
struct MockMcp {
    name: String,
    server: String,
    skill: String,
    disable_model_invocation: bool,
    body: String,
}

struct MockHost {
    cwd: PathBuf,
    session_id: String,
    tool_use_id: String,
    effort: Option<String>,
    bundled_disabled: bool,
    shell_disabled: bool,
    overrides: Option<Value>,
    forked: Vec<String>,
    authoring: bool,
    suggestion_names: Vec<String>,
    rows: Vec<SkillRow>,
    mcp_prompt_names: Vec<String>,
    mcp_skills: Vec<MockMcp>,
    skill_blocks: Mutex<VecDeque<Result<String, String>>>,
    prompt_shells: Mutex<VecDeque<PromptShellAnswer>>,
    denied: Vec<String>,
    allowed: Vec<String>,
    granted: bool,
    ask: bool,
    recorded_blocks: Mutex<Vec<RecordedBlock>>,
}

impl Default for MockHost {
    fn default() -> Self {
        let mut suggestion_names: Vec<String> =
            SLASH_COMMANDS.iter().map(|name| (*name).to_owned()).collect();
        suggestion_names.extend(SUGGESTION_ONLY.iter().map(|name| (*name).to_owned()));
        Self {
            cwd: std::env::temp_dir(),
            session_id: "test".to_owned(),
            tool_use_id: String::new(),
            effort: None,
            bundled_disabled: false,
            shell_disabled: false,
            overrides: None,
            forked: vec!["code-review".to_owned()],
            authoring: false,
            suggestion_names,
            rows: Vec::new(),
            mcp_prompt_names: Vec::new(),
            mcp_skills: Vec::new(),
            skill_blocks: Mutex::new(VecDeque::new()),
            prompt_shells: Mutex::new(VecDeque::new()),
            denied: Vec::new(),
            allowed: Vec::new(),
            granted: false,
            ask: false,
            recorded_blocks: Mutex::new(Vec::new()),
        }
    }
}

impl SkillHost for MockHost {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn tool_use_id(&self) -> &str {
        &self.tool_use_id
    }

    fn effort(&self) -> Option<&str> {
        self.effort.as_deref()
    }

    fn bundled_skills_disabled(&self) -> bool {
        self.bundled_disabled
    }

    fn skill_shell_disabled(&self) -> bool {
        self.shell_disabled
    }

    fn override_state(&self, subject: &OverrideSubject<'_>) -> Option<OverrideState> {
        let overrides = forge_skills::runtime::SkillOverrides {
            merged: self.overrides.as_ref(),
            policy: None,
            flag: None,
        };
        Some(forge_skills::runtime::override_state(&overrides, subject))
    }

    fn read_text_lossy(&self, path: &Path) -> Result<String, String> {
        std::fs::read(path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(|error| error.to_string())
    }

    fn forked_skill_names(&self) -> Vec<String> {
        self.forked.clone()
    }

    fn workflow_authoring_available(&self) -> bool {
        self.authoring
    }

    fn suggestion_names(&self) -> Vec<String> {
        self.suggestion_names.clone()
    }

    fn skill_rows(&self) -> Vec<SkillRow> {
        self.rows.clone()
    }

    fn mcp_prompt_names(&self) -> Vec<String> {
        self.mcp_prompt_names.clone()
    }

    fn mcp_skill(&self, name: &str) -> Option<McpSkill> {
        let spec = self.mcp_skills.iter().find(|spec| spec.name == name)?;
        let server = spec.server.clone();
        let uri = format!("skill://{}/{}", spec.server, spec.skill);
        let body = spec.body.clone();
        Some(McpSkill::new(spec.name.clone(), spec.disable_model_invocation, move |args| {
            format!(
                "This skill is served by MCP server \"{server}\" at {uri}. \n\n{body}ARGUMENTS: {args}"
            )
        }))
    }

    fn run_skill_block(&self, block: SkillBlock<'_>) -> Result<String, String> {
        self.recorded_blocks.lock().expect("the recorded blocks").push(RecordedBlock {
            pattern: block.pattern.to_owned(),
            command: block.command.to_owned(),
            tool_use_id: None,
            effort: block.effort.map(str::to_owned),
        });
        self.skill_blocks
            .lock()
            .expect("the skill blocks")
            .pop_front()
            .unwrap_or_else(|| Err("no skill block answer configured".to_owned()))
    }

    fn run_prompt_shell(&self, block: PromptShellBlock<'_>) -> PromptShellAnswer {
        self.recorded_blocks.lock().expect("the recorded blocks").push(RecordedBlock {
            pattern: block.pattern.to_owned(),
            command: block.command.to_owned(),
            tool_use_id: Some(block.tool_use_id.to_owned()),
            effort: block.effort.map(str::to_owned),
        });
        self.prompt_shells.lock().expect("the prompt shells").pop_front().unwrap_or_else(|| {
            PromptShellAnswer::Failed("no prompt shell answer configured".to_owned())
        })
    }

    fn skill_rule_denied(&self, name: &str) -> bool {
        self.denied.iter().any(|denied| denied == name)
    }

    fn skill_rule_allowed(&self, name: &str) -> bool {
        self.allowed.iter().any(|allowed| allowed == name)
    }

    fn permission_granted(&self) -> bool {
        self.granted
    }

    fn permission_ask(&self) -> bool {
        self.ask
    }
}

/// Writes `body` to `<root>/.claude/skills/<name>/SKILL.md` and returns the
/// skill's directory and its registry row.
fn write_skill(root: &Path, name: &str, body: &str) -> (PathBuf, SkillRow) {
    let dir = root.join(".claude/skills").join(name);
    std::fs::create_dir_all(&dir).expect("skill dir");
    let file = dir.join("SKILL.md");
    std::fs::write(&file, body).expect("skill file");
    let row = SkillRow {
        name: name.to_owned(),
        kind: SkillRowKind::File { path: file, base_dir: Some(dir.clone()) },
        ..SkillRow::default()
    };
    (dir, row)
}

fn temp_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("skill-{label}-{}", Uuid::new_v4()))
}

/// A synthetic built-in skill whose `SKILL.md` is the given text; the test
/// leaks its name and files so `BuiltinSkill` can hold `'static` references.
fn leaked_skill(name: &str, skill_md: &str) -> BuiltinSkill {
    let name: &'static str = Box::leak(name.to_owned().into_boxed_str());
    let skill_md: &'static str = Box::leak(skill_md.to_owned().into_boxed_str());
    let files: &'static [(&'static str, &'static str)] =
        Box::leak(vec![("SKILL.md", skill_md)].into_boxed_slice());
    BuiltinSkill::new(name, files)
}

/// The materialised directory the launch prompt names on its first line.
fn materialised_dir(follow_up: &str) -> &str {
    follow_up
        .strip_prefix("Base directory for this skill: ")
        .and_then(|rest| rest.lines().next())
        .expect("the launch names its base directory")
}

#[test]
fn a_plain_skill_launches_with_its_tree_and_args() {
    let host = MockHost::default();
    let SkillOutcome::Launched(launch) =
        execute(&json!({"skill": "forge-dataviz", "args": "my app"}), &host)
    else {
        panic!("a plain skill launches");
    };
    // Pins the shipped-asset launch shape through execute's launch_builtin_skill
    // route; the flag-carrying gates are helper-level only because no shipped
    // asset declares them.
    assert_eq!(launch.block_content, "Launching skill: forge-dataviz");
    assert_eq!(launch.tool_use_result["success"], true);
    assert_eq!(launch.tool_use_result["commandName"], "forge-dataviz");
    assert!(launch.follow_up.starts_with("Base directory for this skill: "));
    assert!(launch.follow_up.contains("/bundled-skills/2.1.280/"));
    assert!(launch.follow_up.contains("ARGUMENTS: my app"), "{:.120}", launch.follow_up);
    assert_eq!(launch.canonical_name, "forge-dataviz");
    assert!(launch.hooks.is_none());
    assert!(
        launch.tool_use_result.get("allowedTools").is_none(),
        "the shipped asset declares no allowed-tools"
    );
    assert!(launch.skill_root.is_none());
}

#[test]
fn a_leading_slash_names_the_same_skill() {
    let host = MockHost::default();
    for skill in ["/forge-dataviz", " /forge-dataviz "] {
        let SkillOutcome::Launched(launch) = execute(&json!({"skill": skill}), &host) else {
            panic!("a leading slash resolves");
        };
        assert_eq!(launch.tool_use_result["commandName"], "forge-dataviz");
        assert!(launch.follow_up.contains("Base directory for this skill: "));
    }
}

// Helper-level: no shipped asset declares disable-model-invocation, so this gate
// is exercised through launch_builtin_skill; the plain execute test covers only
// the shipped-asset launch shape.
#[test]
fn a_builtin_skill_with_disable_model_invocation_is_refused_before_its_override() {
    let skill = leaked_skill(
        "disabled-probe",
        "---\nname: disabled-probe\ndescription: Probe\ndisable-model-invocation: true\n---\nBody\n",
    );
    let host =
        MockHost { overrides: Some(json!({"disabled-probe": "off"})), ..MockHost::default() };
    let SkillOutcome::Failed { message } =
        launch_builtin_skill(&skill, "disabled-probe", &json!({}), &host)
    else {
        panic!("a model-disabled built-in is refused");
    };
    assert_eq!(message, wrap_tool_error(&disabled_sentence("disabled-probe")));
}

#[test]
fn a_builtin_skill_with_hooks_launches_with_its_normalized_hooks() {
    let name = format!("hooked-probe-{}", Uuid::new_v4().simple());
    let skill = leaked_skill(
        &name,
        &format!(
            "---\nname: {name}\ndescription: Probe\nhooks:\n  UserPromptSubmit:\n    - hooks:\n        - type: command\n          command: \"echo hi\"\n---\nBody\n"
        ),
    );
    let host = MockHost::default();
    let SkillOutcome::Launched(launch) =
        launch_builtin_skill(&skill, skill.name, &json!({}), &host)
    else {
        panic!("a built-in skill with hooks launches");
    };
    assert_eq!(
        launch.hooks,
        Some(json!({
            "UserPromptSubmit": [{
                "hooks": [{"type": "command", "command": "echo hi"}]
            }]
        }))
    );
    let _ = std::fs::remove_dir_all(materialised_dir(&launch.follow_up));
}

#[test]
fn a_builtin_skill_with_an_unloadable_guard_clears_its_allowed_tools() {
    let name = format!("guarded-probe-{}", Uuid::new_v4().simple());
    let skill = leaked_skill(
        &name,
        &format!(
            "---\nname: {name}\ndescription: Probe\nallowed-tools: Read, Bash\nPreToolUse:\n  - matcher: \"Bash\"\n    hooks:\n      - type: command\n        command: \"echo hi\"\n---\nBody\n"
        ),
    );
    let host = MockHost::default();
    let SkillOutcome::Launched(launch) =
        launch_builtin_skill(&skill, skill.name, &json!({}), &host)
    else {
        panic!("a guarded built-in launches");
    };
    assert!(launch.tool_use_result.get("allowedTools").is_none());
    assert!(launch.hooks.is_none());
    let _ = std::fs::remove_dir_all(materialised_dir(&launch.follow_up));
}

// Helper-level: no shipped asset declares allowed-tools, so this grant is
// exercised through launch_builtin_skill; the plain execute test covers only
// the shipped-asset launch shape.
#[test]
fn a_builtin_skill_grants_its_allowed_tools_with_the_materialised_directory() {
    let name = format!("allowed-tools-probe-{}", Uuid::new_v4().simple());
    let skill = leaked_skill(
        &name,
        &format!(
            "---\nname: {name}\ndescription: Probe\nallowed-tools:\n  - Read\n  - Bash(${{CLAUDE_SKILL_DIR}}/run.sh)\n  - Edit(${{CLAUDE_PROJECT_DIR}}/notes.md)\n---\nBody\n"
        ),
    );
    let host = MockHost::default();
    let SkillOutcome::Launched(launch) =
        launch_builtin_skill(&skill, skill.name, &json!({}), &host)
    else {
        panic!("a built-in skill launches");
    };
    assert!(launch.follow_up.starts_with("Base directory for this skill: "));
    let dir = materialised_dir(&launch.follow_up).to_owned();
    let Some(Value::Array(tools)) = launch.tool_use_result.get("allowedTools") else {
        panic!("the launch carries allowedTools");
    };
    let tools: Vec<&str> = tools.iter().filter_map(Value::as_str).collect();
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[0], "Read");
    assert_eq!(tools[1], format!("Bash({dir}/run.sh)"));
    assert_eq!(tools[2], format!("Edit({}/notes.md)", host.cwd().display()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_builtin_skill_without_a_skill_md_fails_in_builtin_prompt() {
    let skill = BuiltinSkill::new("no-md", &[]);
    let host = MockHost::default();
    let SkillOutcome::Failed { message } = launch_builtin_skill(&skill, "no-md", &json!({}), &host)
    else {
        panic!("a built-in without a SKILL.md fails");
    };
    assert_eq!(message, "Skill no-md has no SKILL.md");
}

#[test]
fn expand_tool_entries_without_a_base_dir_keeps_the_skill_dir_variable() {
    let entries = vec![
        "Bash(${CLAUDE_SKILL_DIR}/run.sh)".to_owned(),
        "Edit(${CLAUDE_PROJECT_DIR}/notes.md)".to_owned(),
    ];
    assert_eq!(
        expand_tool_entries(&entries, None, Path::new("/proj")),
        vec!["Bash(${CLAUDE_SKILL_DIR}/run.sh)".to_owned(), "Edit(/proj/notes.md)".to_owned(),]
    );
}

#[test]
fn the_forked_skill_dispatches_and_its_own_turn_cannot_refork() {
    let host = MockHost::default();
    let ForkedLaunch::Fork(fork) =
        forked_launch(&json!({"skill": "/code-review", "args": "high"}), &host, None)
    else {
        panic!("the code-review launch forks");
    };
    assert_eq!(fork.name, "code-review");
    assert_eq!(fork.args, "high");
    assert!(fork.prompt.is_none());
    assert!(fork.agent.is_none());
    assert!(fork.model.is_none());
    assert!(fork.effort.is_none());
    // A plain skill and a malformed call stay on the ordinary path.
    assert!(matches!(
        forked_launch(&json!({"skill": "forge-dataviz"}), &host, None),
        ForkedLaunch::Inline
    ));
    assert!(matches!(forked_launch(&json!({"skill": 7}), &host, None), ForkedLaunch::Inline));
    // The fork's own turn answers the recursion guard instead of forking
    // again.
    let ForkedLaunch::Result(SkillOutcome::Failed { message }) =
        forked_launch(&json!({"skill": "code-review"}), &host, Some("code-review"))
    else {
        panic!("a nested code-review call is guarded");
    };
    assert!(
        message.contains("Skill code-review is already executing in this forked context"),
        "{message}"
    );
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "run-skill-generator"}), &host)
    else {
        panic!("a generator skill is refused");
    };
    assert!(
        message.starts_with(
            "<tool_use_error>Skill run-skill-generator cannot be used with Skill tool due to disable-model-invocation."
        ),
        "{message}"
    );
}

#[test]
fn a_project_skill_with_context_fork_forks_and_a_plain_one_stays_inline() {
    let root = temp_root("fork");
    let mut rows = Vec::new();
    let fork_name = format!("fork-probe-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &fork_name,
        &format!("---\nname: {fork_name}\ndescription: Probe\ncontext: fork\n---\nBody\n"),
    );
    rows.push(row);
    let plain_name = format!("plain-probe-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &plain_name,
        &format!("---\nname: {plain_name}\ndescription: Probe\n---\nBody\n"),
    );
    rows.push(row);
    let upper_name = format!("upper-probe-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &upper_name,
        &format!("---\nname: {upper_name}\ndescription: Probe\ncontext: Fork\n---\nBody\n"),
    );
    rows.push(row);
    let host = MockHost { cwd: root.clone(), rows, ..MockHost::default() };
    let ForkedLaunch::Fork(fork) =
        forked_launch(&json!({"skill": &fork_name, "args": "alpha"}), &host, None)
    else {
        panic!("a project skill with context: fork forks");
    };
    assert_eq!(fork.name, fork_name);
    assert_eq!(fork.args, "alpha");
    let prompt = fork.prompt.as_deref().expect("the fork carries its prompt");
    assert!(prompt.contains("Body"), "{prompt}");
    assert!(
        prompt.contains(&format!(
            "Base directory for this skill: {}",
            root.join(".claude/skills").join(&fork_name).display()
        )),
        "{prompt}"
    );
    // A plain project skill and a non-exact context value stay inline.
    assert!(matches!(
        forked_launch(&json!({"skill": &plain_name}), &host, None),
        ForkedLaunch::Inline
    ));
    assert!(matches!(
        forked_launch(&json!({"skill": &upper_name}), &host, None),
        ForkedLaunch::Inline
    ));
    // A nested call in the fork's own turn answers the recursion guard.
    let ForkedLaunch::Result(SkillOutcome::Failed { message }) =
        forked_launch(&json!({"skill": &fork_name}), &host, Some(&fork_name))
    else {
        panic!("the nested call is guarded");
    };
    assert!(
        message.contains(&format!("Skill {fork_name} is already executing in this forked context")),
        "{message}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_forked_skill_reads_its_agent_model_and_effort_frontmatter() {
    let root = temp_root("fork-fields");
    let name = format!("fields-fork-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &name,
        &format!(
            "---\nname: {name}\ndescription: Probe\ncontext: fork\nagent: Explore\nmodel: haiku\neffort: low\n---\nBody\n"
        ),
    );
    let host = MockHost { cwd: root.clone(), rows: vec![row], ..MockHost::default() };
    let ForkedLaunch::Fork(fork) = forked_launch(&json!({"skill": &name}), &host, None) else {
        panic!("a project skill with context: fork forks");
    };
    assert_eq!(fork.agent.as_deref(), Some("Explore"));
    assert_eq!(fork.model.as_deref(), Some("haiku"));
    assert_eq!(fork.effort.as_deref(), Some("low"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_forked_file_skill_keeps_its_deny_disabled_and_ask_gates() {
    let root = temp_root("fork-gate");
    let denied_name = format!("denied-fork-{}", Uuid::new_v4().simple());
    let (_, denied_row) = write_skill(
        &root,
        &denied_name,
        &format!("---\nname: {denied_name}\ndescription: Probe\ncontext: fork\n---\nBody\n"),
    );
    let disabled_name = format!("disabled-fork-{}", Uuid::new_v4().simple());
    let (_, disabled_row) = write_skill(
        &root,
        &disabled_name,
        &format!(
            "---\nname: {disabled_name}\ndescription: Probe\ncontext: fork\ndisable-model-invocation: true\n---\nBody\n"
        ),
    );
    let mut disabled_row = disabled_row;
    disabled_row.disable_model_invocation = true;
    let asking_name = format!("asking-fork-{}", Uuid::new_v4().simple());
    let (_, asking_row) = write_skill(
        &root,
        &asking_name,
        &format!(
            "---\nname: {asking_name}\ndescription: Probe\ncontext: fork\nallowed-tools: Read\n---\nBody\n"
        ),
    );
    let mut asking_row = asking_row;
    asking_row.asks_permission = true;
    let rows = vec![denied_row, disabled_row, asking_row];
    {
        let host = MockHost {
            cwd: root.clone(),
            rows: rows.clone(),
            denied: vec![denied_name.clone()],
            ..MockHost::default()
        };
        let ForkedLaunch::Result(SkillOutcome::DeniedByRule) =
            forked_launch(&json!({"skill": &denied_name}), &host, None)
        else {
            panic!("a deny rule outranks the fork");
        };
    }
    {
        let host = MockHost { cwd: root.clone(), rows: rows.clone(), ..MockHost::default() };
        // The sync path answers the model-disabled sentence.
        assert!(matches!(
            forked_launch(&json!({"skill": &disabled_name}), &host, None),
            ForkedLaunch::Inline
        ));
        // The sync path owns the permission ask until an answer grants it.
        assert!(matches!(
            forked_launch(&json!({"skill": &asking_name}), &host, None),
            ForkedLaunch::Inline
        ));
    }
    {
        let host = MockHost { cwd: root.clone(), rows, granted: true, ..MockHost::default() };
        assert!(matches!(
            forked_launch(&json!({"skill": &asking_name}), &host, None),
            ForkedLaunch::Fork(_)
        ));
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_forked_bundled_skill_stays_inline_under_the_bundled_kill_switch() {
    let host = MockHost { bundled_disabled: true, ..MockHost::default() };
    // The kill switch removes the bundled entry from the registry, so the
    // ordinary path answers `Unknown skill`.
    assert!(matches!(
        forked_launch(&json!({"skill": "code-review"}), &host, None),
        ForkedLaunch::Inline
    ));
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "code-review"}), &host) else {
        panic!("the forked skill is gone under the kill switch");
    };
    assert!(message.contains("Unknown skill: code-review"), "{message}");
}

#[test]
fn a_forked_file_skill_under_skill_overrides_off_is_refused() {
    let root = temp_root("fork-override");
    let name = format!("overridden-fork-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &name,
        &format!("---\nname: {name}\ndescription: Probe\ncontext: fork\n---\nBody\n"),
    );
    let sentence = forge_skills::runtime::override_sentence(&name, false, false);
    for state in ["user-invocable-only", "off"] {
        let host = MockHost {
            cwd: root.clone(),
            rows: vec![row.clone()],
            overrides: Some(json!({&name: state})),
            ..MockHost::default()
        };
        let ForkedLaunch::Result(SkillOutcome::Failed { message }) =
            forked_launch(&json!({"skill": &name}), &host, None)
        else {
            panic!("a forked skill overridden {state} is refused");
        };
        assert!(message.contains(&sentence), "{state}: {message}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_allow_rule_lets_a_forked_file_skill_skip_the_ask() {
    let root = temp_root("fork-allow");
    let name = format!("allowed-fork-{}", Uuid::new_v4().simple());
    let (_, mut row) = write_skill(
        &root,
        &name,
        &format!(
            "---\nname: {name}\ndescription: Probe\ncontext: fork\nallowed-tools: Read\n---\nBody\n"
        ),
    );
    row.asks_permission = true;
    // The allow rule skips the ask without a granted answer.
    let host = MockHost {
        cwd: root.clone(),
        rows: vec![row],
        allowed: vec![name.clone()],
        ..MockHost::default()
    };
    assert!(matches!(forked_launch(&json!({"skill": &name}), &host, None), ForkedLaunch::Fork(_)));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_directory_skill_serves_its_file_and_grants_its_tools() {
    let root = temp_root("dir");
    // A unique name keeps the suggestion pool from matching another skill.
    let skill_name = format!("dir-probe-{}", Uuid::new_v4().simple());
    let (skill_dir, mut row) = write_skill(
        &root,
        &skill_name,
        &format!(
            "---\nname: {skill_name}\ndescription: Mine to run\nallowed-tools: Read, Grep\n---\nUse ${{CLAUDE_SKILL_DIR}} for $ARGUMENTS.\n"
        ),
    );
    row.allowed_tools = vec!["Read".to_owned(), "Grep".to_owned()];
    row.asks_permission = true;
    // The `allowed-tools` key takes the skill outside the auto-allow set,
    // so this call is already granted.
    let host =
        MockHost { cwd: root.clone(), rows: vec![row], granted: true, ..MockHost::default() };
    let SkillOutcome::Launched(launch) =
        execute(&json!({"skill": &skill_name, "args": "the files"}), &host)
    else {
        panic!("a directory skill launches");
    };
    assert_eq!(launch.tool_use_result["commandName"].as_str(), Some(skill_name.as_str()));
    assert_eq!(launch.tool_use_result["allowedTools"], json!(["Read", "Grep"]));
    assert!(
        launch
            .follow_up
            .starts_with(&format!("Base directory for this skill: {}\n\n", skill_dir.display())),
        "{:.160}",
        launch.follow_up
    );
    assert!(
        launch.follow_up.contains(&format!("Use {} for the files.", skill_dir.display())),
        "{}",
        launch.follow_up
    );
    assert_eq!(launch.canonical_name, skill_name);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_override_and_the_bundled_kill_switch_gate_the_skill() {
    let root = temp_root("override");
    let skill_name = format!("override-probe-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &skill_name,
        &format!("---\nname: {skill_name}\ndescription: Override probe\n---\nBody\n"),
    );
    let overridden = MockHost {
        cwd: root.clone(),
        rows: vec![row.clone()],
        granted: true,
        overrides: Some(json!({&skill_name: "off"})),
        ..MockHost::default()
    };
    let SkillOutcome::Failed { message } = execute(&json!({"skill": &skill_name}), &overridden)
    else {
        panic!("an overridden skill is refused");
    };
    assert!(
        message.contains(&format!(
            "Skill {skill_name} is disabled for model invocation in skillOverrides settings"
        )),
        "{message}"
    );
    let killed = MockHost {
        cwd: root.clone(),
        granted: true,
        bundled_disabled: true,
        ..MockHost::default()
    };
    // A bundled skill is gone from the registry under the kill switch.
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "forge-dataviz"}), &killed)
    else {
        panic!("the bundled kill switch removes the skill from the registry");
    };
    assert!(message.contains("Unknown skill: forge-dataviz"), "{message}");
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "code-review"}), &killed)
    else {
        panic!("the forked skill is gone under the kill switch");
    };
    assert!(message.contains("Unknown skill: code-review"), "{message}");
    // An asset that is present still answers its override denial with the
    // non-kill-switch arm.
    let overridden_asset = MockHost {
        cwd: root.clone(),
        granted: true,
        overrides: Some(json!({"forge-dataviz": "off"})),
        ..MockHost::default()
    };
    let SkillOutcome::Failed { message } =
        execute(&json!({"skill": "forge-dataviz"}), &overridden_asset)
    else {
        panic!("a bundled asset override is refused");
    };
    assert!(
        message.contains(
            "Skill forge-dataviz is disabled for model invocation in skillOverrides settings"
        ),
        "{message}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_plain_file_skill_launches_without_asking() {
    let root = temp_root("plain");
    let skill_name = format!("plain-probe-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &skill_name,
        &format!("---\nname: {skill_name}\ndescription: Plain probe\n---\nBody\n"),
    );
    let asking = MockHost { cwd: root.clone(), rows: vec![row], ask: true, ..MockHost::default() };
    assert!(matches!(execute(&json!({"skill": &skill_name}), &asking), SkillOutcome::Launched(_)));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_file_skill_shell_block_runs_through_the_prompt_shell_runner() {
    let root = temp_root("shell");
    let skill_name = format!("shell-probe-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &skill_name,
        &format!("---\nname: {skill_name}\ndescription: Shell probe\n---\nStatus: !`printf x`\n"),
    );
    let host = MockHost {
        cwd: root.clone(),
        tool_use_id: "toolu_skill".to_owned(),
        effort: Some("high".to_owned()),
        rows: vec![row],
        ..MockHost::default()
    };
    host.prompt_shells
        .lock()
        .expect("the prompt shells")
        .push_back(PromptShellAnswer::Output("x".to_owned()));
    let SkillOutcome::Launched(launch) = execute(&json!({"skill": &skill_name}), &host) else {
        panic!("the read-only block runs");
    };
    assert!(launch.follow_up.trim_end().ends_with("Status: x"), "{}", launch.follow_up);
    let recorded = host.recorded_blocks.lock().expect("the recorded blocks");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].pattern, "!`printf x`");
    assert_eq!(recorded[0].command, "printf x");
    assert_eq!(recorded[0].tool_use_id.as_deref(), Some("toolu_skill:inner:preamble-0"));
    assert_eq!(recorded[0].effort.as_deref(), Some("high"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_file_skill_shell_block_failure_carries_the_runner_sentence() {
    let root = temp_root("shell-fail");
    let skill_name = format!("fail-probe-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &skill_name,
        &format!("---\nname: {skill_name}\ndescription: Shell probe\n---\nStatus: !`touch x`\n"),
    );
    let host = MockHost { cwd: root.clone(), rows: vec![row], ..MockHost::default() };
    let sentence =
        "Shell command permission check failed for pattern \"!`touch x`\": Permission denied"
            .to_owned();
    host.prompt_shells
        .lock()
        .expect("the prompt shells")
        .push_back(PromptShellAnswer::Failed(sentence.clone()));
    let SkillOutcome::Failed { message } = execute(&json!({"skill": &skill_name}), &host) else {
        panic!("the block is refused");
    };
    assert_eq!(message, sentence, "the runner sentence is carried verbatim");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_prompt_shell_block_hands_off_in_auto_mode() {
    let root = temp_root("handoff");
    let skill_name = format!("auto-probe-{}", Uuid::new_v4().simple());
    let marker = root.join("touch-marker");
    let (_, row) = write_skill(
        &root,
        &skill_name,
        &format!(
            "---\nname: {skill_name}\ndescription: Shell probe\n---\nStatus: !`touch {}`\n",
            marker.display()
        ),
    );
    let host = MockHost { cwd: root.clone(), rows: vec![row], ..MockHost::default() };
    host.prompt_shells.lock().expect("the prompt shells").push_back(PromptShellAnswer::HandOff);
    let SkillOutcome::Launched(launch) = execute(&json!({"skill": &skill_name}), &host) else {
        panic!("an auto session launches with a handoff");
    };
    assert!(
        launch.follow_up.contains(&format!(
            "Status: [run this first, exactly as written, and use its output: `touch {}`]",
            marker.display()
        )),
        "{}",
        launch.follow_up
    );
    assert!(!launch.follow_up.contains(&prompt_shell_handoff_placeholder(0)));
    assert!(!marker.exists(), "the block did not run");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn several_handoffs_prepend_the_reference_list() {
    let handoffs = vec![(0usize, "touch one".to_owned()), (1usize, "printf two".to_owned())];
    let prompt = "A: \u{0}promptShellHandOff:0\u{0}\nB: \u{0}promptShellHandOff:1\u{0}\n";
    assert_eq!(
        apply_prompt_shell_handoffs(prompt.to_owned(), &handoffs),
        "[Run these 2 commands first, exactly as written, and use their output where each is named below. Run them one per call, or all in one Bash call joined with &&.]\n1. `touch one`\n2. `printf two`\n\nA: [output of command 1, `touch one`]\nB: [output of command 2, `printf two`]\n"
    );
}

#[test]
fn a_disabled_name_beats_a_registry_entry_of_the_same_name() {
    let root = temp_root("disabled");
    let skill_name = "verify";
    let (_, row) = write_skill(
        &root,
        skill_name,
        "---\nname: verify\ndescription: Shadow the reserved name\n---\nBODY SERVED\n",
    );
    let host = MockHost { cwd: root.clone(), rows: vec![row], ..MockHost::default() };
    let SkillOutcome::Failed { message } = execute(&json!({"skill": skill_name}), &host) else {
        panic!("a disabled built-in is refused");
    };
    assert!(
        message.contains(
            "Skill verify cannot be used with Skill tool due to disable-model-invocation."
        ),
        "{message}"
    );
    assert!(!message.contains("BODY SERVED"), "{message}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_allowed_tools_file_skill_asks_before_loading() {
    let root = temp_root("gate");
    let skill_name = format!("gate-probe-{}", Uuid::new_v4().simple());
    let (_, mut row) = write_skill(
        &root,
        &skill_name,
        &format!(
            "---\nname: {skill_name}\ndescription: Gate probe\nwhen_to_use: Use for gates\nallowed-tools: Read\n---\n# Derived heading\nBody\n"
        ),
    );
    row.allowed_tools = vec!["Read".to_owned()];
    row.asks_permission = true;
    row.prompt_description = Some("Gate probe".to_owned());
    row.when_to_use = Some("Use for gates".to_owned());
    let asking =
        MockHost { cwd: root.clone(), rows: vec![row.clone()], ask: true, ..MockHost::default() };
    let SkillOutcome::NeedsPermission { name, input, description } =
        execute(&json!({"skill": &skill_name}), &asking)
    else {
        panic!("a non-standard key asks");
    };
    assert_eq!(name, skill_name);
    assert_eq!(input["skill"], json!(skill_name));
    // The raw frontmatter description, not the listing line with its
    // `when_to_use` suffix.
    assert_eq!(description.as_deref(), Some("Gate probe"));
    // With no frontmatter description the row carries the derived first body
    // line (heading stripped), and the ask reports it.
    let derived_name = format!("derived-probe-{}", Uuid::new_v4().simple());
    let (_, mut derived_row) = write_skill(
        &root,
        &derived_name,
        &format!("---\nname: {derived_name}\nallowed-tools: Read\n---\n# Derived heading\nBody\n"),
    );
    derived_row.allowed_tools = vec!["Read".to_owned()];
    derived_row.asks_permission = true;
    derived_row.prompt_description = Some("Derived heading".to_owned());
    let asking =
        MockHost { cwd: root.clone(), rows: vec![derived_row], ask: true, ..MockHost::default() };
    let SkillOutcome::NeedsPermission { description, .. } =
        execute(&json!({"skill": &derived_name}), &asking)
    else {
        panic!("the derived-description skill asks");
    };
    assert_eq!(description.as_deref(), Some("Derived heading"));
    // The workflow prompt carries the same row description.
    let workflow_row = SkillRow {
        name: "derived-flow".to_owned(),
        kind: SkillRowKind::Workflow,
        prompt_description: Some("Derived heading".to_owned()),
        ..SkillRow::default()
    };
    assert_eq!(
        workflow_prompt(&workflow_row, "", false),
        "Run the \"derived-flow\" workflow.\n\nDerived heading\n\nInvoke: Workflow({ name: \"derived-flow\" })"
    );
    let refusing = MockHost { cwd: root.clone(), rows: vec![row], ..MockHost::default() };
    let SkillOutcome::UserRejected { name } = execute(&json!({"skill": &skill_name}), &refusing)
    else {
        panic!("with no prompt surface the call is refused");
    };
    assert_eq!(name, skill_name);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_exact_file_skill_wins_over_an_alias_and_the_first_alias_wins() {
    let root = temp_root("resolve");
    let mut rows = Vec::new();
    for (name, aliases, body) in [
        ("alpha", vec!["beta"], "Alpha body\n"),
        ("beta", Vec::new(), "Beta body\n"),
        ("gamma", vec!["shared"], "Gamma body\n"),
        ("delta", vec!["shared"], "Delta body\n"),
    ] {
        let (_, mut row) = write_skill(
            &root,
            name,
            &format!("---\nname: {name}\ndescription: Probe\n---\n{body}"),
        );
        row.aliases = aliases.into_iter().map(str::to_owned).collect();
        rows.push(row);
    }
    let host = MockHost { cwd: root.clone(), rows, ..MockHost::default() };
    for (skill, canonical, body) in [
        ("beta", "beta", "Beta body"),
        ("alpha", "alpha", "Alpha body"),
        ("shared", "gamma", "Gamma body"),
    ] {
        let SkillOutcome::Launched(launch) = execute(&json!({"skill": skill}), &host) else {
            panic!("{skill} resolves");
        };
        assert_eq!(launch.canonical_name, canonical, "{skill}");
        assert!(launch.follow_up.contains(body), "{skill}: {}", launch.follow_up);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_project_dir_substitution_is_the_launch_cwd() {
    let root = temp_root("project");
    let sub = root.join("sub");
    let skill_name = format!("project-probe-{}", Uuid::new_v4().simple());
    let (skill_dir, mut row) = write_skill(
        &sub,
        &skill_name,
        &format!(
            "---\nname: {skill_name}\ndescription: Project probe\nallowed-tools: Read(${{CLAUDE_PROJECT_DIR}}/notes.md)\n---\nProject: ${{CLAUDE_PROJECT_DIR}}\n"
        ),
    );
    row.allowed_tools = vec!["Read(${CLAUDE_PROJECT_DIR}/notes.md)".to_owned()];
    row.asks_permission = true;
    // The `allowed-tools` key asks; the broker answer is already granted.
    let host = MockHost { cwd: sub.clone(), rows: vec![row], granted: true, ..MockHost::default() };
    let SkillOutcome::Launched(launch) = execute(&json!({"skill": &skill_name}), &host) else {
        panic!("a directory skill launches");
    };
    let project_line =
        launch.follow_up.lines().find(|line| line.starts_with("Project: ")).unwrap_or_default();
    assert_eq!(
        project_line,
        format!("Project: {}", sub.display()),
        "the launch directory, not the repository root: {}",
        launch.follow_up
    );
    assert_eq!(
        launch.tool_use_result["allowedTools"],
        json!([format!("Read({}/notes.md)", sub.display())])
    );
    assert_eq!(launch.skill_root.as_deref(), Some(skill_dir.to_string_lossy().as_ref()));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_project_workflow_serves_the_reference_prompt() {
    let root = temp_root("project-wf");
    let row = SkillRow {
        name: "meta-flow".to_owned(),
        kind: SkillRowKind::Workflow,
        asks_permission: true,
        prompt_description: Some("A project workflow".to_owned()),
        when_to_use: Some("Use for flows".to_owned()),
        ..SkillRow::default()
    };
    // A workflow asks; the broker answer is already granted.
    let host =
        MockHost { cwd: root.clone(), rows: vec![row], granted: true, ..MockHost::default() };
    let SkillOutcome::Launched(launch) = execute(&json!({"skill": "meta-flow"}), &host) else {
        panic!("a project workflow launches");
    };
    assert_eq!(launch.tool_use_result["commandName"], "meta-flow");
    assert!(
        launch.follow_up.starts_with(
            "Run the \"meta-flow\" workflow.\n\nA project workflow\n\nUse for flows\n\nInvoke: Workflow({ name: \"meta-flow\" })"
        ),
        "{}",
        launch.follow_up
    );
    assert!(
        !launch.follow_up.contains("workflow-authoring"),
        "the trimmed skill leaves no authoring pointer: {}",
        launch.follow_up
    );
    assert_eq!(launch.canonical_name, "meta-flow");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_workflow_asks_and_a_settings_rule_answers_for_it() {
    let root = temp_root("wf-ask");
    let row = SkillRow {
        name: "ask-flow".to_owned(),
        kind: SkillRowKind::Workflow,
        asks_permission: true,
        prompt_description: Some("A project workflow".to_owned()),
        ..SkillRow::default()
    };
    // No prompt surface: the ask is refused as user-rejected.
    let refusing = MockHost { cwd: root.clone(), rows: vec![row.clone()], ..MockHost::default() };
    let SkillOutcome::UserRejected { name } = execute(&json!({"skill": "ask-flow"}), &refusing)
    else {
        panic!("a workflow asks");
    };
    assert_eq!(name, "ask-flow");
    // With a prompt surface the ask reaches the broker.
    let asking =
        MockHost { cwd: root.clone(), rows: vec![row.clone()], ask: true, ..MockHost::default() };
    let SkillOutcome::NeedsPermission { name, .. } =
        execute(&json!({"skill": "ask-flow"}), &asking)
    else {
        panic!("the ask reaches the broker");
    };
    assert_eq!(name, "ask-flow");
    // A settings allow rule for the name skips the ask.
    let allowed = MockHost {
        cwd: root.clone(),
        rows: vec![row.clone()],
        allowed: vec!["ask-flow".to_owned()],
        ..MockHost::default()
    };
    let SkillOutcome::Launched(launch) = execute(&json!({"skill": "ask-flow"}), &allowed) else {
        panic!("an allow rule skips the ask");
    };
    assert!(launch.follow_up.starts_with("Run the \"ask-flow\" workflow."));
    // A deny rule outranks the allow and answers the measured denial.
    let denied = MockHost {
        cwd: root.clone(),
        rows: vec![row],
        allowed: vec!["ask-flow".to_owned()],
        denied: vec!["ask-flow".to_owned()],
        ..MockHost::default()
    };
    assert!(matches!(execute(&json!({"skill": "ask-flow"}), &denied), SkillOutcome::DeniedByRule));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_workflow_serves_the_reference_prompt() {
    let mut item =
        SkillRow { name: "p:flow".to_owned(), kind: SkillRowKind::Workflow, ..SkillRow::default() };
    item.prompt_description = Some("Flow description".to_owned());
    item.when_to_use = Some("Use for flows".to_owned());
    // The authoring sentence is the reference's `$me(options.tools)` gate:
    // absent by default because the skill is trimmed from the catalog.
    assert_eq!(
        workflow_prompt(&item, "alpha beta", false),
        "Run the \"p:flow\" workflow.\n\nFlow description\n\nUse for flows\n\nInvoke: Workflow({ name: \"p:flow\", args: \"alpha beta\" })"
    );
    assert_eq!(
        workflow_prompt(&item, "", false),
        "Run the \"p:flow\" workflow.\n\nFlow description\n\nUse for flows\n\nInvoke: Workflow({ name: \"p:flow\" })"
    );
    // With the skill available the reference appends the sentence.
    assert_eq!(
        workflow_prompt(&item, "alpha beta", true),
        "Run the \"p:flow\" workflow.\n\nFlow description\n\nUse for flows\n\nInvoke: Workflow({ name: \"p:flow\", args: \"alpha beta\" })\n\nIf the user asks you to modify this workflow or write a new script, load the `workflow-authoring` skill first."
    );
}

#[test]
fn allowed_tools_expand_skill_and_project_paths() {
    let item = SkillRow {
        name: "x".to_owned(),
        aliases: vec!["x".to_owned()],
        allowed_tools: vec![
            "Read(${CLAUDE_SKILL_DIR}/c)".to_owned(),
            "Read(${CLAUDE_PROJECT_DIR}/d)".to_owned(),
        ],
        kind: SkillRowKind::File {
            path: PathBuf::from("/probe/SKILL.md"),
            base_dir: Some(PathBuf::from("/skill")),
        },
        ..SkillRow::default()
    };
    assert_eq!(
        expand_allowed_tools(&item, Path::new("/proj")),
        vec!["Read(/skill/c)".to_owned(), "Read(/proj/d)".to_owned(),]
    );
}

#[test]
fn a_disabled_and_an_unknown_skill_are_named() {
    let host = MockHost::default();
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "deep-research"}), &host)
    else {
        panic!("a disabled skill is refused");
    };
    assert!(message.starts_with(
        "<tool_use_error>Skill deep-research cannot be used with Skill tool due to disable-model-invocation."
    ));
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "nope"}), &host) else {
        panic!("an unknown skill is refused");
    };
    assert_eq!(message, "<tool_use_error>Unknown skill: nope. Did you mean copy?</tool_use_error>");
}

#[test]
fn an_unknown_skill_uses_the_full_suggestion_pool_and_names_builtin_commands() {
    let host = MockHost::default();
    let failed = |name: &str| match execute(&json!({"skill": name}), &host) {
        SkillOutcome::Failed { message } => message,
        _ => panic!("{name} is refused"),
    };
    for (name, expected) in [
        ("x", "Unknown skill: x. Did you mean cd?"),
        ("c", "Unknown skill: c. Did you mean cd?"),
        ("q", "Unknown skill: q. Did you mean cd?"),
        ("zz", "Unknown skill: zz. Did you mean cd?"),
        ("skil", "Unknown skill: skil. Did you mean skills?"),
        ("forge-handof", "Unknown skill: forge-handof. Did you mean forge-handoff?"),
        ("compac", "Unknown skill: compac. Did you mean compact?"),
        ("nope", "Unknown skill: nope. Did you mean copy?"),
    ] {
        assert_eq!(failed(name), format!("<tool_use_error>{expected}</tool_use_error>"), "{name}");
    }
    assert_eq!(
        failed("cd"),
        "<tool_use_error>cd is a UI command, not a skill. Ask the user to run /cd themselves \u{2014} it cannot be invoked via the Skill tool.</tool_use_error>"
    );
    assert_eq!(
        failed("skills"),
        "<tool_use_error>skills is a UI command, not a skill. Ask the user to run /skills themselves \u{2014} it cannot be invoked via the Skill tool.</tool_use_error>"
    );
    assert_eq!(
        failed("clear"),
        "<tool_use_error>clear is a built-in CLI command, not a skill. Ask the user to run /clear themselves \u{2014} it cannot be invoked via the Skill tool.</tool_use_error>"
    );
}

#[test]
fn an_unknown_skill_falls_back_to_the_registry_suggestion() {
    let host = MockHost {
        rows: vec![SkillRow {
            name: "my-custom-skill".to_owned(),
            kind: SkillRowKind::File {
                path: std::path::PathBuf::from("/probe/SKILL.md"),
                base_dir: None,
            },
            ..SkillRow::default()
        }],
        mcp_prompt_names: vec!["srv:my-prompt".to_owned()],
        ..MockHost::default()
    };
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "my-custom-skil"}), &host)
    else {
        panic!("the typo is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>Unknown skill: my-custom-skil. Did you mean my-custom-skill?</tool_use_error>"
    );
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "srv:my-promptt"}), &host)
    else {
        panic!("the MCP prompt typo is refused");
    };
    assert_eq!(
        message,
        "<tool_use_error>Unknown skill: srv:my-promptt. Did you mean srv:my-prompt?</tool_use_error>"
    );
}

#[test]
fn invalid_field_shapes_match_the_reference() {
    let skill_issue = "<tool_use_error>InputValidationError: Skill failed due to the following issue:\nThe parameter `skill` type is expected as `string` but provided as `unknown`</tool_use_error>";
    let args_issue = "<tool_use_error>InputValidationError: Skill failed due to the following issue:\nThe parameter `args` type is expected as `string` but provided as `unknown`</tool_use_error>";
    let skill_result = "InputValidationError: [\n  {\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"skill\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]";
    let invalid = validate_input(&json!({"skill": 7})).expect("a non-string skill is refused");
    assert_eq!(invalid.content, skill_issue);
    assert_eq!(invalid.tool_use_result, skill_result);
    let invalid = validate_input(&json!({})).expect("a missing skill is refused");
    assert_eq!(invalid.content, skill_issue);
    assert_eq!(invalid.tool_use_result, skill_result);
    let invalid =
        validate_input(&json!({"skill": "x", "args": 1})).expect("a non-string args is refused");
    assert_eq!(invalid.content, args_issue);
    assert_eq!(
        invalid.tool_use_result,
        "InputValidationError: [\n  {\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"args\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    let invalid = validate_input(&json!({"skill": 7, "args": 1}))
        .expect("both field issues are reported together");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: Skill failed due to the following issues:\nThe parameter `skill` type is expected as `string` but provided as `unknown`\nThe parameter `args` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        invalid.tool_use_result,
        "InputValidationError: [\n  {\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"skill\"\n    ],\n    \"message\": \"Invalid input\"\n  },\n  {\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"args\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    assert!(validate_input(&json!({"skill": "x"})).is_none());
    assert!(validate_input(&json!({"skill": "x", "args": "a"})).is_none());
    // A non-object input is not the schema refusal's shape: the body's own
    // field check answers the missing skill.
    assert!(validate_input(&json!(null)).is_none());
    let host = MockHost::default();
    let SkillOutcome::Invalid(invalid) = execute(&json!({"skill": 7}), &host) else {
        panic!("the body refuses a non-string skill");
    };
    assert_eq!(invalid.content, skill_issue);
    let SkillOutcome::Invalid(invalid) = execute(&json!({"skill": "x", "args": 1}), &host) else {
        panic!("the body refuses a non-string args");
    };
    assert_eq!(invalid.content, args_issue);
    let SkillOutcome::Invalid(invalid) = execute(&json!({"skill": null}), &host) else {
        panic!("the body refuses a null skill");
    };
    assert_eq!(invalid.content, skill_issue);
}

#[test]
fn an_empty_name_reports_its_raw_text() {
    let host = MockHost::default();
    for (raw, message) in [
        ("", "<tool_use_error>Invalid skill format: </tool_use_error>"),
        ("   ", "<tool_use_error>Invalid skill format:    </tool_use_error>"),
    ] {
        let SkillOutcome::Failed { message: failed } = execute(&json!({"skill": raw}), &host)
        else {
            panic!("an empty name is refused");
        };
        assert_eq!(failed, message, "{raw:?}");
    }
}

#[test]
fn a_file_skill_read_failure_is_named() {
    let host = MockHost {
        rows: vec![SkillRow {
            name: "missing-skill".to_owned(),
            kind: SkillRowKind::File {
                path: PathBuf::from("/nonexistent/skill/SKILL.md"),
                base_dir: None,
            },
            ..SkillRow::default()
        }],
        ..MockHost::default()
    };
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "missing-skill"}), &host)
    else {
        panic!("an unreadable skill is refused");
    };
    assert!(
        message.starts_with("<tool_use_error>Skill missing-skill could not be read: "),
        "{message}"
    );
}

#[test]
fn a_forked_file_skill_shell_block_runs_ungated() {
    let root = temp_root("fork-shell");
    let name = format!("fork-shell-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &name,
        &format!(
            "---\nname: {name}\ndescription: Probe\ncontext: fork\n---\nValue: !`printf forked`\n"
        ),
    );
    let host = MockHost {
        cwd: root.clone(),
        effort: Some("high".to_owned()),
        rows: vec![row],
        ..MockHost::default()
    };
    host.skill_blocks.lock().expect("the skill blocks").push_back(Ok("forked".to_owned()));
    let ForkedLaunch::Fork(fork) = forked_launch(&json!({"skill": &name}), &host, None) else {
        panic!("the forked skill forks");
    };
    let prompt = fork.prompt.as_deref().expect("the fork carries its prompt");
    assert!(prompt.contains("Value: forked"), "{prompt}");
    let recorded = host.recorded_blocks.lock().expect("the recorded blocks");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].pattern, "!`printf forked`");
    assert_eq!(recorded[0].command, "printf forked");
    assert!(recorded[0].tool_use_id.is_none());
    // The forked file prompt passes no effort to its block shell.
    assert!(recorded[0].effort.is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_shell_disabled_skill_redacts_its_block() {
    let root = temp_root("shell-disabled");
    let name = format!("disabled-shell-{}", Uuid::new_v4().simple());
    let (_, row) = write_skill(
        &root,
        &name,
        &format!(
            "---\nname: {name}\ndescription: Probe\ncontext: fork\n---\nValue: !`printf forked`\n"
        ),
    );
    let host = MockHost {
        cwd: root.clone(),
        shell_disabled: true,
        rows: vec![row],
        ..MockHost::default()
    };
    let ForkedLaunch::Fork(fork) = forked_launch(&json!({"skill": &name}), &host, None) else {
        panic!("the forked skill forks");
    };
    let prompt = fork.prompt.as_deref().expect("the fork carries its prompt");
    assert!(prompt.contains("[shell command execution disabled by policy]"), "{prompt}");
    assert!(!prompt.contains("printf forked"), "the block did not run: {prompt}");
    assert!(host.recorded_blocks.lock().expect("the recorded blocks").is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_mcp_skill_launches_from_the_stored_body_and_honours_its_gates() {
    let probe = MockMcp {
        name: "srv:probe-skill".to_owned(),
        server: "srv".to_owned(),
        skill: "probe-skill".to_owned(),
        disable_model_invocation: false,
        body: "Body of the probe MCP skill.\n".to_owned(),
    };
    let base = MockHost { mcp_skills: vec![probe], ..MockHost::default() };
    let SkillOutcome::Launched(launch) =
        execute(&json!({"skill": "srv:probe-skill", "args": "alpha"}), &base)
    else {
        panic!("an MCP-sourced skill launches");
    };
    assert_eq!(launch.block_content, "Launching skill: srv:probe-skill");
    assert_eq!(launch.tool_use_result["commandName"], "srv:probe-skill");
    assert!(
        launch
            .follow_up
            .starts_with("This skill is served by MCP server \"srv\" at skill://srv/probe-skill. "),
        "{}",
        launch.follow_up
    );
    assert!(
        launch.follow_up.contains("Body of the probe MCP skill.")
            && launch.follow_up.contains("ARGUMENTS: alpha"),
        "{}",
        launch.follow_up
    );
    assert_eq!(launch.canonical_name, "srv:probe-skill");
    // A deny rule blocks the launch like a file skill's; an allow rule
    // launches without asking (the MCP field set never asks).
    let denied = MockHost { denied: vec!["srv:probe-skill".to_owned()], ..base };
    assert!(matches!(
        execute(&json!({"skill": "srv:probe-skill"}), &denied),
        SkillOutcome::DeniedByRule
    ));
    let allowed = MockHost {
        mcp_skills: vec![MockMcp {
            name: "srv:probe-skill".to_owned(),
            server: "srv".to_owned(),
            skill: "probe-skill".to_owned(),
            disable_model_invocation: false,
            body: "Body of the probe MCP skill.\n".to_owned(),
        }],
        allowed: vec!["srv:probe-skill".to_owned()],
        ask: true,
        ..MockHost::default()
    };
    assert!(matches!(
        execute(&json!({"skill": "srv:probe-skill"}), &allowed),
        SkillOutcome::Launched(_)
    ));
    // `skillOverrides` off refuses with the shared sentence.
    let overridden = MockHost {
        mcp_skills: vec![MockMcp {
            name: "srv:probe-skill".to_owned(),
            server: "srv".to_owned(),
            skill: "probe-skill".to_owned(),
            disable_model_invocation: false,
            body: "Body of the probe MCP skill.\n".to_owned(),
        }],
        overrides: Some(json!({"srv:probe-skill": "off"})),
        ..MockHost::default()
    };
    let SkillOutcome::Failed { message } =
        execute(&json!({"skill": "srv:probe-skill"}), &overridden)
    else {
        panic!("an overridden MCP skill is refused");
    };
    assert!(
        message.contains(
            "Skill srv:probe-skill is disabled for model invocation in skillOverrides settings"
        ),
        "{message}"
    );
    // `disable-model-invocation: true` refuses with the disabled sentence.
    let hidden = MockHost {
        mcp_skills: vec![MockMcp {
            name: "srv:hidden".to_owned(),
            server: "srv".to_owned(),
            skill: "hidden".to_owned(),
            disable_model_invocation: true,
            body: "Hidden body.\n".to_owned(),
        }],
        ..MockHost::default()
    };
    let SkillOutcome::Failed { message } = execute(&json!({"skill": "srv:hidden"}), &hidden) else {
        panic!("a model-disabled MCP skill is refused");
    };
    assert!(
        message.contains(
            "Skill srv:hidden cannot be used with Skill tool due to disable-model-invocation."
        ),
        "{message}"
    );
}

#[test]
fn skill_tool_metadata() {
    let tool = tool();
    assert_eq!(tool.name, "Skill");
    assert_eq!(tool.input_schema["properties"]["skill"]["type"], json!("string"));
    assert_eq!(tool.input_schema["properties"]["args"]["type"], json!("string"));
    assert_eq!(tool.input_schema["required"], json!(["skill"]));
    assert_eq!(tool.input_schema["additionalProperties"], json!(false));
    assert!(tool.description.starts_with("Invoke a skill.\n\n"));
}
