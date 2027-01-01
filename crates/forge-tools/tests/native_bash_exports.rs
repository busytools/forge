//! The bash module's root re-exports, read from outside the crate.
//!
//! A descendant test inside the crate still compiles if a re-export narrows
//! to `pub(crate)`, so these import the names through
//! `forge_tools::native::bash` the way a host crate does.

use std::ffi::OsString;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use forge_primitives::permission::PermissionMode;
use forge_primitives::permissions::{AllowRule, DecisionReason, RuleSource};
use forge_tools::native::bash::{
    BashBackgroundRequest, BashConvertedTask, BashConvertedTaskRow, BashEditDiffGuard,
    BashEditDiffHost, BashEditDiffSetting, BashForegroundSpawn, BashHost, BashOutcome,
    BashPermissionAsk, BashPermissionsHost, BashPromptShellFailure, BashSandboxed, CMDSUB_OUTPUT,
    COMMAND_DIRECTIONS, CommandPart, Complexity, CwdChange, EDIT_DIFF_FIND_VALUE_FLAGS,
    GitOperation, GuardAsk, KILL_BACKSTOP, KILLED_EXIT_CODE, MonitorDone, Node, Parser,
    ParserUnavailable, PathAsk, PathDecision, PathOperation, PathPolicy, PathRules, PolicyContext,
    PolicyNode, ReadBlockWalk, ShellInvocation, SimpleCommand, TRACKED_VAR, assignment_allowed,
    awk_program_flag, awk_program_refusal, begin_edit_diff, cd_resolved_path, classify,
    command_verb, detect_git_operation, edit_contains_placeholder, edit_lat, edit_owe,
    em_path_decision, env_prefix_unsafe, execute, execute_prompt_shell, first_word,
    gap_has_newline, has_compound_statement, has_directory_change, has_glob, has_subshell,
    home_dir, is_standalone_assignment, is_write_command, mask_shell_text, per_command_policy,
    quote_word, read_block_walk, read_paths_for_command, reference_read_only_command,
    removal_guard, removal_guard_for_command, rule_behavior, run_skill_block, screen_cwd_read_back,
    sed_reads_only, sed_script_is_read_only, select_shell, shape_output, shell_exit_code,
    shell_invocation, shell_word_boundary, simple_command_is_cd, simple_command_is_git,
    split_commands, split_guard_commands, split_shell_parts, spot, stdbuf_prefix_end,
    strip_wrapper_argv, suggestion_directory, system_event, timeout_duration, timeout_prefix_end,
    try_classify, try_split_guard_commands, variable_removal_guard,
};

/// A host over one session cwd whose path gate admits every path.
struct TestHost {
    cwd: PathBuf,
}

impl BashPermissionsHost for TestHost {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn additional_working_directories(&self) -> &[PathBuf] {
        &[]
    }

    fn block_reads_outside_working_directories(&self) -> bool {
        false
    }

    fn em_decision(
        &self,
        raw: &str,
        _operation: PathOperation,
        _rules: &PathRules,
    ) -> PathDecision {
        PathDecision {
            allowed: true,
            reason: DecisionReason::Other { reason: String::new(), bash_miss_kind: None },
            is_in_working_dir: Some(true),
            resolved_path: PathBuf::from(raw),
        }
    }

    fn matching_path_rules(
        &self,
        rules: &[AllowRule],
        _tool: &str,
        _path: &Path,
        _all_spellings: bool,
    ) -> Vec<AllowRule> {
        rules.to_vec()
    }

    fn read_block_sentence(&self) -> &'static str {
        "the read block sentence"
    }
}

type Classified = (Complexity, Option<Node>);

#[test]
fn the_root_export_keeps_the_parser_and_analyzer() {
    let _: fn(&str) -> Option<Node> = Parser::parse;
    let _: fn(&str) -> Result<Option<Node>, ParserUnavailable> = Parser::try_parse;
    let _: fn(&str) -> Classified = classify;
    let _: fn(&str) -> Result<Classified, ParserUnavailable> = try_classify;
    let _: fn(&str) -> String = spot;
    let _: fn(&str) -> bool = awk_program_flag;
    let _: fn(&str) -> Option<&'static str> = awk_program_refusal;
    let _: fn(&[u8], usize, usize) -> bool = gap_has_newline;
    let _: fn(&str) -> bool = has_glob;
    let _: fn(&str) -> bool = is_standalone_assignment;
    let _: fn(&str, Option<usize>) -> String = quote_word;
    let _: fn(&Node) -> bool = has_subshell;
    let _: fn(&Node) -> bool = has_compound_statement;
    let _: &str = CMDSUB_OUTPUT;
    let _: &str = TRACKED_VAR;

    let parsed: Option<Node> = Parser::parse("echo hi");
    assert_eq!(parsed.as_ref().map(|node| node.kind.as_str()), Some("program"));
    assert!(Parser::try_parse("echo hi").expect("the parser worker runs").is_some());

    let (classification, tree): (Complexity, Option<Node>) = classify("ls -la");
    assert_eq!(tree.as_ref().map(|node| node.kind.as_str()), Some("program"));
    let argv = match &classification {
        Complexity::Simple { commands, .. } => {
            let first: Option<&SimpleCommand> = commands.first();
            first.map(|command| command.argv.clone())
        }
        Complexity::TooComplex { .. } => None,
    };
    assert_eq!(argv, Some(vec!["ls".to_owned(), "-la".to_owned()]));

    let (try_classification, try_tree): Classified =
        try_classify("ls -la").expect("the parser worker runs");
    assert_eq!(try_tree.as_ref().map(|node| node.kind.as_str()), Some("program"));
    let try_argv = match &try_classification {
        Complexity::Simple { commands, .. } => {
            let first: Option<&SimpleCommand> = commands.first();
            first.map(|command| command.argv.clone())
        }
        Complexity::TooComplex { .. } => None,
    };
    assert_eq!(try_argv, Some(vec!["ls".to_owned(), "-la".to_owned()]));

    assert_eq!(spot(CMDSUB_OUTPUT), "$(\u{2026})");
    assert_eq!(spot(TRACKED_VAR), "${\u{2026}}");
    assert!(awk_program_flag("-f"));
    assert!(!awk_program_flag("prog.awk"));
    assert!(awk_program_refusal("system(\"id\")").is_some());
    assert!(awk_program_refusal("{print}").is_none());
    assert!(gap_has_newline(b"a\nb", 0, 3));
    assert!(!gap_has_newline(b"ab", 0, 2));
    assert!(has_glob("*.txt"));
    assert!(!has_glob("a.txt"));
    assert!(is_standalone_assignment("FOO=bar"));
    assert!(!is_standalone_assignment("echo hi"));
    assert_eq!(quote_word("a b", None), "'a b'");
    assert_eq!(quote_word("ab", None), "ab");
    let subshell = Parser::parse("(echo hi)").expect("the subshell parses");
    assert!(has_subshell(&subshell));
    assert!(!has_compound_statement(&subshell));
    let compound = Parser::parse("{ echo hi; }").expect("the compound statement parses");
    assert!(has_compound_statement(&compound));
    assert!(!has_subshell(&compound));
}

#[test]
fn the_root_export_keeps_the_guard_helpers() {
    let _: fn(&str) -> bool = assignment_allowed;
    let _: fn(&str) -> Vec<String> = split_guard_commands;
    let _: fn(&str) -> Result<Vec<String>, ParserUnavailable> = try_split_guard_commands;
    let _: fn(&str) -> Option<GuardAsk> = variable_removal_guard;
    let _: fn(&Node, &str, &[String]) -> Option<GuardAsk> = removal_guard;
    let _: fn(&str, &str, &[String]) -> Option<GuardAsk> = removal_guard_for_command;

    assert!(assignment_allowed("GOEXPERIMENT=foo"));
    assert!(!assignment_allowed("HOME=/tmp"));
    assert_eq!(
        split_guard_commands("echo hi; echo bye"),
        vec!["echo hi".to_owned(), "echo bye".to_owned()]
    );
    assert_eq!(
        try_split_guard_commands("echo hi; echo bye").expect("the parser worker runs"),
        vec!["echo hi".to_owned(), "echo bye".to_owned()]
    );
    assert!(variable_removal_guard("rm -rf $HOME/*").is_some());
    let tree: Option<Node> = Parser::parse("rm -rf /");
    let removal = tree.as_ref().and_then(|tree| removal_guard(tree, "/tmp", &[]));
    assert!(removal.is_some(), "rm -rf / asks the guard");
    let ask: GuardAsk = removal.expect("the guard asks");
    assert_eq!(ask.behavior, "ask");
    let removal = removal_guard_for_command("rm -rf /", "/tmp", &[]);
    assert!(removal.is_some(), "the entry asks the guard");
    let ask: GuardAsk = removal.expect("the guard asks");
    assert_eq!(ask.behavior, "ask");
}

#[test]
fn the_root_export_keeps_the_permission_helpers() {
    assert_eq!(command_verb("ls"), Some("read"));
    assert_eq!(command_verb("sed"), Some("write"));
    assert_eq!(command_verb("echo"), None);
    assert_eq!(rule_behavior("Write"), "Edit");
    assert_eq!(rule_behavior("Bash"), "Bash");
    assert!(COMMAND_DIRECTIONS.contains(&("rm", "remove files from")));
    assert!(!env_prefix_unsafe("GOEXPERIMENT=x ls"));
    assert!(env_prefix_unsafe("FOO=bar ls"));
    assert!(sed_script_is_read_only(&["-n", "1p", "file.txt"]));
    assert!(!sed_reads_only(&["-i", "s/a/b/", "file.txt"], false));
    assert!(sed_reads_only(&["-i", "s/a/b/", "file.txt"], true));
    assert_eq!(cd_resolved_path("/tmp", "sub"), "/tmp/sub");
    let _: fn() -> String = home_dir;
    let _: fn(&str, &str) -> String = suggestion_directory;

    let argv = ["cat".to_owned(), "a.txt".to_owned()];
    let env_vars: [(String, String); 0] = [];
    let node = PolicyNode {
        argv: &argv,
        env_vars: &env_vars,
        argv_unquoted_glob: None,
        carve_out_may_desync_quote_scan: None,
    };
    let cat_args = ["a.txt".to_owned()];
    assert_eq!(read_paths_for_command("cat", &cat_args, Some(&node)), vec!["a.txt".to_owned()]);
}

#[test]
fn the_root_export_keeps_the_shell_split_helpers() {
    assert!(shell_word_boundary(' '));
    assert!(!shell_word_boundary('a'));
    let chars: Vec<char> = "'a;b'".chars().collect();
    let masked = mask_shell_text(&chars);
    assert!(masked.iter().all(|character| *character == '\u{E020}'));
    assert_eq!(
        split_shell_parts("cd /tmp && echo hi | cat"),
        vec!["cd /tmp".to_owned(), "echo hi".to_owned(), "cat".to_owned()]
    );
}

#[test]
fn the_root_export_keeps_the_permission_seam() {
    let host = TestHost { cwd: PathBuf::from("/tmp") };
    let rules = PathRules {
        allow: vec![AllowRule {
            tool: "Read".to_owned(),
            specifier: Some("//tmp".to_owned()),
            source: RuleSource::CliArg,
        }],
        deny: Vec::new(),
        ask: Vec::new(),
    };
    let ctx = PolicyContext { host: &host, rules: &rules, effective_cwd: None };
    let decision = em_path_decision("a.txt", PathOperation::Read, &ctx);
    assert!(decision.allowed);
    assert_eq!(decision.resolved_path, PathBuf::from("a.txt"));
    assert_eq!(decision.is_in_working_dir, Some(true));

    let argv = ["echo".to_owned()];
    let env_vars: [(String, String); 0] = [];
    let node = PolicyNode {
        argv: &argv,
        env_vars: &env_vars,
        argv_unquoted_glob: None,
        carve_out_may_desync_quote_scan: None,
    };
    let policy = per_command_policy("echo", &[], Some(&node), &ctx, false, None, false);
    assert!(matches!(policy, PathPolicy::Pass));

    let ask = PathAsk {
        message: "message".to_owned(),
        blocked_path: None,
        read: true,
        overridable: false,
        reason: Some(("safetyCheck", host.read_block_sentence().to_owned())),
        plain: false,
    };
    assert!(ask.is_read_block(&host));

    let refusal = ReadBlockWalk::unanalyzable("detail");
    assert!(matches!(refusal, ReadBlockWalk::Ask { suggestions: true, code: false, .. }));
    let safe = ["echo".to_owned()];
    assert!(read_block_walk(&safe, &ctx, false, false).is_none());
}

/// The edit-diff guard the export host returns: off, so the result
/// carries no `bashEditDiff`.
struct NoEditDiff;

impl BashEditDiffGuard for NoEditDiff {
    fn finish(self: Box<Self>) -> Option<serde_json::Value> {
        None
    }
}

/// A host over one session cwd for exercising the Tool-body root re-exports
/// from outside the crate: no gate verdict beyond the ask the test names, no
/// proxy and no foreign spawn.
struct TestBashHost {
    cwd: PathBuf,
    cwd_changes: Mutex<Vec<CwdChange>>,
}

impl BashHost for TestBashHost {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn session_id(&self) -> &'static str {
        "session"
    }

    fn is_main_agent(&self) -> bool {
        true
    }

    fn env_value(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn env_value_os(&self, name: &str) -> Option<OsString> {
        std::env::var_os(name)
    }

    fn env_flag(&self, _name: &str) -> bool {
        false
    }

    fn config_dir(&self) -> Option<PathBuf> {
        None
    }

    fn launch_entrypoint(&self) -> String {
        "cli".to_owned()
    }

    fn home_dir(&self) -> Option<PathBuf> {
        None
    }

    fn default_timeout_ms(&self) -> f64 {
        120_000.0
    }

    fn max_timeout_ms(&self) -> f64 {
        600_000.0
    }

    fn tasks_dir(&self, _cwd: &Path, session_id: &str) -> PathBuf {
        self.cwd.join("tasks").join(session_id)
    }

    fn tool_results_dir(&self, _cwd: &Path, _session_id: &str) -> Option<PathBuf> {
        None
    }

    fn read_window(&self, _cwd: &Path) -> usize {
        30_000
    }

    fn stale_read_hint(&self, _command: &str, _started: SystemTime) -> Option<String> {
        None
    }

    fn temp_root(&self) -> PathBuf {
        self.cwd.clone()
    }

    fn shell_prefix(&self) -> Option<String> {
        None
    }

    fn session_environment(&self, _session_id: &str) -> Option<String> {
        None
    }

    fn shell_quote(&self, value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    fn interrupted(&self) -> bool {
        false
    }

    fn foreground_backgrounded(&self) -> bool {
        false
    }

    fn record_cwd_change(&self, change: CwdChange) {
        if let Ok(mut changes) = self.cwd_changes.lock() {
            changes.push(change);
        }
    }

    fn read_back_cwd(&self, _file: &Path) -> Option<CwdChange> {
        None
    }

    fn launch_session_cwd(&self) -> PathBuf {
        self.cwd.clone()
    }

    fn set_live_session_cwd(&self, _path: &Path) {}

    fn maintain_project_working_dir(&self) -> bool {
        false
    }

    fn is_network_path(&self, _path: &str) -> bool {
        false
    }

    fn is_device_path(&self, _path: &str) -> bool {
        false
    }

    fn register_snapshot_cleanup(&self, _path: &Path) {}

    fn encode_units(&self, units: &[u16]) -> String {
        String::from_utf16_lossy(units)
    }

    fn permission_gate(&self, _command: &str, input: &serde_json::Value) -> Option<BashOutcome> {
        Some(BashOutcome::NeedsPermission(BashPermissionAsk {
            tool_name: "Bash".to_owned(),
            input: input.clone(),
            message: Some("approval required".to_owned()),
            description: None,
            suggestions: Vec::new(),
            omit_suggestions: false,
            reason: Some(("other", "reason".to_owned())),
            blocked_path: None,
            requires_user_interaction: false,
            suppress_always_allow_rule: false,
            matched_ask_rule: None,
        }))
    }

    fn permission_gate_prompt_shell(
        &self,
        _command: &str,
        _input: &serde_json::Value,
    ) -> Option<BashOutcome> {
        Some(BashOutcome::PromptShellFailed(BashPromptShellFailure::Unstarted {
            message: "the prompt block never ran".to_owned(),
        }))
    }

    fn sandbox_override_decision(
        &self,
        _command: &str,
        _input: &serde_json::Value,
    ) -> Option<BashOutcome> {
        None
    }

    fn sandboxed_script(
        &self,
        _script: &str,
        _input: &serde_json::Value,
        _shell: &Path,
        _tool_use_id: &str,
    ) -> BashSandboxed {
        BashSandboxed::Off
    }

    fn take_allowed_domains(&self, _tool_use_id: &str, _command: &str) -> Option<Vec<String>> {
        None
    }

    fn register_proxy(&self, _tool_use_id: &str, _hosts: &[String]) -> bool {
        false
    }

    fn unregister_proxy(&self, _tool_use_id: &str) {}

    fn violation_block(&self, _tool_use_id: &str) -> String {
        String::new()
    }

    fn spawn_foreground(
        &self,
        _spawn: BashForegroundSpawn<'_>,
        _write_fd: OwnedFd,
        _write_clone: OwnedFd,
    ) -> Result<Child, String> {
        Err("the export test does not spawn".to_owned())
    }

    fn start_background(&self, _request: BashBackgroundRequest<'_>) -> Result<String, String> {
        Err("the export test does not start background tasks".to_owned())
    }

    fn new_task_id(&self) -> String {
        "bexport".to_owned()
    }

    fn push_event(&self, _session_id: &str, _event: serde_json::Value) {}

    fn push_post_event(&self, _session_id: &str, _event: serde_json::Value) {}

    fn emit_foreground_task_frame(&self, _session_id: &str, _event: serde_json::Value) {}

    fn live_tasks(&self, _session_id: &str) -> serde_json::Value {
        serde_json::json!([])
    }

    fn register_converted_task_row(&self, _task: BashConvertedTaskRow) {}

    fn abandon_converted_task(&self, _task_id: &str) {}

    fn start_converted_task(&self, _task: BashConvertedTask) -> MonitorDone {
        let done = MonitorDone::new();
        done.mark_done();
        done
    }

    fn outstanding_completions_add(&self) {}

    fn begin_edit_diff(&self, _command: &str, _prompt_shell: bool) -> Box<dyn BashEditDiffGuard> {
        Box::new(NoEditDiff)
    }
}

#[test]
fn the_root_export_keeps_the_tool_body_helpers() {
    let host = TestBashHost { cwd: PathBuf::from("/tmp"), cwd_changes: Mutex::new(Vec::new()) };
    // The ast analyzer's SimpleCommand is unchanged beside the tool body's
    // renamed CommandPart.
    let (classification, _) = classify("echo hi");
    let ast_command: Option<&SimpleCommand> = match &classification {
        Complexity::Simple { commands, .. } => commands.first(),
        Complexity::TooComplex { .. } => None,
    };
    assert_eq!(ast_command.map(|command| command.text.as_str()), Some("echo hi"));
    let parts: Vec<CommandPart> = split_commands("echo hi");
    assert_eq!(parts.first().map(|part| part.text.as_str()), Some("echo hi"));
    assert_eq!(first_word("cd /tmp && echo hi"), Some("cd"));
    assert!(has_directory_change("cd /tmp"));
    assert!(!has_directory_change("echo hi"));

    let shell = select_shell(&host).expect("a shell on the test host");
    let invocation: ShellInvocation = shell_invocation(&shell, "echo hi", false, "s", &host);
    assert!(invocation.script.contains("eval 'echo hi'"));
    assert!(invocation.cwd_file.starts_with(Path::new("/tmp")));
    assert_eq!(
        shell_exit_code(
            &std::process::Command::new("/bin/sh").args(["-c", "exit 7"]).status().expect("sh")
        ),
        7
    );
    assert_eq!(KILLED_EXIT_CODE, 137);
    assert_eq!(KILL_BACKSTOP, Duration::from_millis(1500));
    assert_eq!(shape_output("\n\nhi\n\n"), "hi");
    assert!(is_write_command("cargo fmt"));
    assert!(!is_write_command("ls -la"));
    assert!(screen_cwd_read_back("/tmp", Path::new("/tmp"), &host).is_some());
    assert!(screen_cwd_read_back("", Path::new("/tmp"), &host).is_none());

    let event = system_event("session", "task_started", &[("task_id", serde_json::json!("t1"))]);
    assert_eq!(event["type"], "system");
    assert_eq!(event["subtype"], "task_started");
    assert_eq!(event["task_id"], "t1");
    assert_eq!(event["session_id"], "session");
    assert!(event["uuid"].is_string());
}

/// The edit-diff host the export test runs the engine over: the Bash edit
/// diff environment off, so the guard answers no snapshot.
struct TestEditDiffHost {
    cwd: PathBuf,
}

impl BashEditDiffHost for TestEditDiffHost {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn session_id(&self) -> &'static str {
        "session"
    }

    fn mode(&self) -> PermissionMode {
        PermissionMode::Auto
    }

    fn env_value(&self, name: &str) -> Option<String> {
        (name == "CLAUDE_CODE_BASH_EDIT_DIFF").then(|| "false".to_owned())
    }

    fn bash_edit_diff_setting(&self, _cwd: &Path) -> BashEditDiffSetting {
        BashEditDiffSetting::default()
    }

    fn launch_session_cwd(&self, fallback: &Path) -> PathBuf {
        fallback.to_path_buf()
    }

    fn temp_root_path(&self) -> PathBuf {
        self.cwd.clone()
    }

    fn process_env_pairs(&self) -> Vec<(OsString, OsString)> {
        Vec::new()
    }

    fn resolve_git(&self, _env: &[(OsString, OsString)], _cwd: &Path) -> Option<PathBuf> {
        None
    }
}

#[test]
fn the_root_export_keeps_the_edit_diff_engine() {
    let argv =
        ["timeout".to_owned(), "-k".to_owned(), "1".to_owned(), "5".to_owned(), "ls".to_owned()];
    assert_eq!(timeout_prefix_end(&argv), Some(3));
    assert!(timeout_duration("5"));
    assert!(timeout_duration("1.5s"));
    assert!(!timeout_duration("s"));
    let stdbuf = ["stdbuf".to_owned(), "-oL".to_owned(), "cat".to_owned()];
    assert_eq!(stdbuf_prefix_end(&stdbuf), Some(2));
    for flag in ["-i\n", "-i\r", "-i\u{2028}", "-i\u{2029}"] {
        let terminator = ["stdbuf".to_owned(), flag.to_owned(), "cat".to_owned()];
        assert_eq!(stdbuf_prefix_end(&terminator), None, "{flag:?} is not a JS regex dot match");
    }
    assert_eq!(strip_wrapper_argv(&argv), ["ls".to_owned()]);
    let xargs = ["xargs".to_owned(), "ls".to_owned()];
    assert_eq!(strip_wrapper_argv(&xargs), xargs.as_slice());

    assert!(reference_read_only_command("ls -la", None));
    assert!(!reference_read_only_command("touch out.txt", None));
    assert!(reference_read_only_command("git status", None));
    assert!(!reference_read_only_command("cd /tmp && git status", None));

    let verbs = |command: &str| {
        let (classification, _) = classify(command);
        match classification {
            Complexity::Simple { commands, .. } => {
                let first = commands.first().expect("a simple command");
                (simple_command_is_git(first), simple_command_is_cd(first))
            }
            Complexity::TooComplex { .. } => (false, false),
        }
    };
    assert_eq!(verbs("git status"), (true, false));
    assert_eq!(verbs("cd /tmp"), (false, true));
    assert_eq!(verbs("ls -la"), (false, false));

    let host = TestEditDiffHost { cwd: PathBuf::from("/tmp") };
    let guard: Box<dyn BashEditDiffGuard> = begin_edit_diff(&host, "touch out.txt", false);
    assert!(guard.finish().is_none());

    assert!(edit_contains_placeholder(CMDSUB_OUTPUT));
    assert!(edit_contains_placeholder(TRACKED_VAR));
    assert!(edit_contains_placeholder(&format!("x{CMDSUB_OUTPUT}")));
    assert!(!edit_contains_placeholder("plain"));
    assert!(edit_owe("10"));
    assert!(edit_owe("-0x1f"));
    assert!(edit_owe("0X1F"));
    assert!(edit_owe("2#101"));
    assert!(!edit_owe("abc"));
    assert!(!edit_owe(""));
    assert!(!edit_owe("0x"));
    assert!(!edit_owe("0xzz"));
    assert!(!edit_owe("#1"));
    assert!(!edit_owe("2#"));
    assert!(edit_lat("-neweram"));
    assert!(!edit_lat("-newer"));
    assert!(!edit_lat("-name"));
    assert!(!edit_lat("-newerqm"));
    assert!(!edit_lat("-neweraz"));
    assert!(!edit_lat("-neweramt"));
    assert!(EDIT_DIFF_FIND_VALUE_FLAGS.contains(&"-name"));
    assert!(!EDIT_DIFF_FIND_VALUE_FLAGS.contains(&"-ls"));
}

#[test]
fn the_root_export_keeps_the_git_operation_detection() {
    let operation: GitOperation = detect_git_operation(
        "git push origin main",
        "Everything up-to-date\n",
        Path::new("/nonexistent"),
        0,
    );
    assert_eq!(operation.frames, vec![("push", None)]);
    assert!(operation.published.is_none());
    assert!(operation.value.is_empty());
}

#[test]
fn the_root_export_keeps_the_tool_body_seam() {
    let host = TestBashHost { cwd: PathBuf::from("/tmp"), cwd_changes: Mutex::new(Vec::new()) };
    let input = serde_json::json!({"command": "ls"});
    match execute(&input, "toolu", None, &host) {
        BashOutcome::NeedsPermission(ask) => {
            assert_eq!(ask.tool_name, "Bash");
            assert_eq!(ask.message.as_deref(), Some("approval required"));
            assert_eq!(ask.reason, Some(("other", "reason".to_owned())));
        }
        other => panic!("the host gate asks: {other:?}"),
    }
    match execute_prompt_shell(&input, "toolu", None, &host) {
        BashOutcome::PromptShellFailed(BashPromptShellFailure::Unstarted { message }) => {
            let failure = BashPromptShellFailure::Unstarted { message };
            assert_eq!(failure.sentence("```!\ncmd\n```"), "[Error]\nthe prompt block never ran");
        }
        other => panic!("the prompt shell gate fails: {other:?}"),
    }
    let block = run_skill_block("echo hi", Path::new("/tmp"), "session", None, &host);
    assert!(matches!(block, Err(BashPromptShellFailure::Unstarted { .. })));

    let change = CwdChange {
        old_cwd: PathBuf::from("/tmp"),
        new_cwd: PathBuf::from("/var"),
        base_cwd: PathBuf::from("/var"),
    };
    host.record_cwd_change(change.clone());
    let recorded = host.cwd_changes.lock().expect("recorded cwd changes").clone();
    assert_eq!(recorded, vec![change]);

    let row = BashConvertedTaskRow {
        id: "task".to_owned(),
        session_id: "session".to_owned(),
        tool_use_id: "toolu".to_owned(),
        description: "description".to_owned(),
        command: "echo hi".to_owned(),
        output_file: PathBuf::from("/tmp/out"),
        cwd_file: PathBuf::from("/tmp/cwd"),
        is_main_agent: true,
    };
    host.register_converted_task_row(row);
    host.abandon_converted_task("task");
    let done = MonitorDone::new();
    let _ = done.is_done();
    let _ = done.wait_timeout(Duration::ZERO);
    done.mark_done();
}
