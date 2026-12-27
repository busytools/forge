//! The worktree tools' schema sentences, entry and exit paths, and seam
//! contract over a mock host.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::*;

struct MockWorktreeHost {
    cwd: PathBuf,
    session_id: String,
    subagent: bool,
    granted: bool,
    ask: bool,
    agent_cwd: Option<Arc<Mutex<PathBuf>>>,
    current: Mutex<PathBuf>,
    state: Mutex<Option<WorktreeState>>,
    prepared: Mutex<Option<WorktreePrepared>>,
    set_cwds: Mutex<Vec<PathBuf>>,
    transcript_cwds: Mutex<Vec<PathBuf>>,
    publishes: Mutex<Vec<(String, Value, Option<PathBuf>)>>,
}

impl MockWorktreeHost {
    fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            session_id: "session-1".to_owned(),
            subagent: false,
            granted: false,
            ask: false,
            agent_cwd: None,
            current: Mutex::new(cwd.to_path_buf()),
            state: Mutex::new(None),
            prepared: Mutex::new(None),
            set_cwds: Mutex::new(Vec::new()),
            transcript_cwds: Mutex::new(Vec::new()),
            publishes: Mutex::new(Vec::new()),
        }
    }

    fn current(&self) -> PathBuf {
        self.current.lock().expect("current").clone()
    }

    fn state_value(&self) -> Option<WorktreeState> {
        self.state.lock().expect("state").clone()
    }

    fn prepare(&self, prepared: WorktreePrepared) {
        *self.prepared.lock().expect("prepared") = Some(prepared);
    }

    fn set_cwds(&self) -> Vec<PathBuf> {
        self.set_cwds.lock().expect("set_cwds").clone()
    }

    fn transcript_cwds(&self) -> Vec<PathBuf> {
        self.transcript_cwds.lock().expect("transcript_cwds").clone()
    }

    fn publishes(&self) -> Vec<(String, Value, Option<PathBuf>)> {
        self.publishes.lock().expect("publishes").clone()
    }
}

impl WorktreeHost for MockWorktreeHost {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn current_cwd(&self) -> PathBuf {
        self.current()
    }

    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn is_subagent(&self) -> bool {
        self.subagent
    }

    fn permission_granted(&self) -> bool {
        self.granted
    }

    fn permission_ask(&self) -> bool {
        self.ask
    }

    fn agent_cwd(&self) -> Option<Arc<Mutex<PathBuf>>> {
        self.agent_cwd.clone()
    }

    fn state(&self) -> Option<WorktreeState> {
        self.state_value()
    }

    fn set_state(&self, state: Option<WorktreeState>) {
        *self.state.lock().expect("state") = state;
    }

    fn take_prepared(&self) -> Option<WorktreePrepared> {
        self.prepared.lock().expect("prepared").take()
    }

    fn set_cwd(&self, path: &Path) {
        *self.current.lock().expect("current") = path.to_path_buf();
        self.set_cwds.lock().expect("set_cwds").push(path.to_path_buf());
    }

    fn set_transcript_cwd(&self, path: &Path) {
        self.transcript_cwds.lock().expect("transcript_cwds").push(path.to_path_buf());
    }

    fn publish_worktree(&self, session_id: &str, row: Value, relocate_to: Option<PathBuf>) {
        self.publishes.lock().expect("publishes").push((session_id.to_owned(), row, relocate_to));
    }
}

fn wrapped(message: &str) -> String {
    format!("<tool_use_error>{message}</tool_use_error>")
}

fn run(cwd: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .is_ok_and(|output| output.status.success())
}

fn temp_base(label: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "forge-worktree-{label}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("base");
    std::fs::canonicalize(&base).expect("canonical base")
}

fn init_repo(base: &Path) -> PathBuf {
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    assert!(run(&repo, &["init", "-q", "-b", "main"]));
    assert!(run(&repo, &["config", "user.email", "forge@example.com"]));
    assert!(run(&repo, &["config", "user.name", "forge"]));
    assert!(run(&repo, &["config", "commit.gpgsign", "false"]));
    std::fs::write(repo.join("a.txt"), "a").expect("file");
    assert!(run(&repo, &["add", "a.txt"]));
    assert!(run(&repo, &["commit", "-q", "-m", "base"]));
    std::fs::canonicalize(&repo).expect("canonical repo")
}

fn path_of(result: &WorktreeOutcome) -> PathBuf {
    match result {
        WorktreeOutcome::Ok { tool_use_result, .. } => {
            tool_use_result["worktreePath"].as_str().map(PathBuf::from).expect("worktreePath")
        }
        other => panic!("enter failed: {other:?}"),
    }
}

#[test]
fn worktree_validation_reports_the_reference_sentences() {
    let invalid = validate("EnterWorktree", &json!({"name": "bad name!"})).expect("invalid");
    assert!(invalid.content.starts_with("<tool_use_error>InputValidationError: ["));
    assert!(!invalid.content.contains("failed due to"));
    assert!(invalid.tool_use_result.contains("\"code\": \"custom\""));
    assert!(invalid.tool_use_result.contains("Invalid worktree name \\\"bad name!\\\""));
    let invalid = validate("EnterWorktree", &json!({"name": 1})).expect("invalid type");
    assert!(
        invalid.content.contains(
            "failed due to the following issue:\nThe parameter `name` type is expected as `string` but provided as `unknown`"
        ),
        "{}",
        invalid.content
    );
    let invalid = validate("EnterWorktree", &json!({"name": "a", "path": "b"})).expect("both");
    assert!(
        invalid.tool_use_result.contains("Provide at most one of `name` or `path`, not both."),
        "{}",
        invalid.tool_use_result
    );
    let invalid = validate("ExitWorktree", &json!({"action": "nope"})).expect("invalid");
    assert!(invalid.content.contains("\"code\": \"invalid_value\""));
    assert!(invalid.content.contains("\"values\": [\n      \"keep\",\n      \"remove\"\n    ]"));
    // A missing action reports the enum's invalid_value issue, not a type
    // error, and adds no formatted line.
    let invalid = validate("ExitWorktree", &json!({})).expect("missing action");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: [\n  {\n    \"code\": \"invalid_value\",\n    \"values\": [\n      \"keep\",\n      \"remove\"\n    ],\n    \"path\": [\n      \"action\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]</tool_use_error>"
    );
    assert!(!invalid.content.contains("failed due to"));
    assert_eq!(
        invalid.tool_use_result,
        "InputValidationError: [\n  {\n    \"code\": \"invalid_value\",\n    \"values\": [\n      \"keep\",\n      \"remove\"\n    ],\n    \"path\": [\n      \"action\"\n    ],\n    \"message\": \"Invalid input\"\n  }\n]"
    );
    let invalid = validate("EnterWorktree", &json!({"bogus": 1})).expect("invalid");
    assert!(invalid.content.contains("An unexpected parameter `bogus` was provided"));
    let invalid = validate("ExitWorktree", &json!({"action": "remove", "discard_changes": "x"}))
        .expect("invalid");
    assert!(
        invalid.content.contains("The parameter `discard_changes` type is expected as `boolean`")
    );
    assert_eq!(validate("EnterWorktree", &json!({"name": "fix-auth"})), None);
    assert_eq!(validate("ExitWorktree", &json!({"action": "keep", "discard_changes": true})), None);
    assert_eq!(validate("SomeOtherTool", &json!({})), None);
}

#[test]
fn enter_worktree_creates_a_nested_worktree_and_reports_it() {
    let base = temp_base("create");
    let repo = init_repo(&base);
    let host = MockWorktreeHost::new(&repo);
    let outcome = enter(&json!({"name": "feat-a"}), &host);
    let WorktreeOutcome::Ok { message, tool_use_result } = &outcome else {
        panic!("create fails: {outcome:?}");
    };
    let worktree = repo.join(".claude").join("worktrees").join("feat-a");
    assert!(worktree.is_dir(), "the nested worktree is created");
    assert_eq!(
        message,
        &format!(
            "Created worktree at {} on branch worktree-feat-a. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
            worktree.display()
        )
    );
    assert_eq!(
        tool_use_result,
        &json!({
            "worktreePath": worktree.to_string_lossy(),
            "worktreeBranch": "worktree-feat-a",
            "message": message,
        })
    );
    let head = git(&repo, &["rev-parse", "HEAD"]).expect("head");
    let state = host.state_value().expect("state");
    assert_eq!(state.original_cwd, repo);
    assert_eq!(state.worktree_path, worktree);
    assert_eq!(state.worktree_branch, Some("worktree-feat-a".to_owned()));
    assert_eq!(state.original_head, Some(head.clone()));
    assert!(!state.entered_existing);
    assert!(!state.hook_based);
    assert_eq!(host.current(), worktree);
    assert_eq!(host.set_cwds(), vec![worktree.clone()]);
    assert_eq!(host.transcript_cwds(), vec![worktree.clone()]);
    assert_eq!(
        host.publishes(),
        vec![(
            "session-1".to_owned(),
            json!({
                "originalCwd": repo.to_string_lossy(),
                "preEnterOriginalCwd": repo.to_string_lossy(),
                "worktreePath": worktree.to_string_lossy(),
                "worktreeName": "feat-a",
                "worktreeBranch": "worktree-feat-a",
                "originalBranch": "main",
                "originalHeadCommit": head,
                "sessionId": "session-1",
            }),
            Some(worktree),
        )]
    );

    // A second create while the session is active is refused with the
    // reference's sentence, whatever the requested name.
    let again = enter(&json!({"name": "other"}), &host);
    assert_eq!(again, WorktreeOutcome::Failed { message: wrapped(ALREADY) });
    let again = enter(&json!({}), &host);
    assert_eq!(again, WorktreeOutcome::Failed { message: wrapped(ALREADY) });
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn enter_worktree_outside_a_repository_refuses_without_hooks() {
    let base = temp_base("outside");
    let host = MockWorktreeHost::new(&base);
    let outcome = enter(&json!({}), &host);
    assert_eq!(outcome, WorktreeOutcome::Failed { message: OUTSIDE_REPO.to_owned() });
    assert!(host.state_value().is_none());
    assert!(host.set_cwds().is_empty());
    assert!(host.publishes().is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn enter_worktree_path_asks_only_outside_the_managed_directory() {
    let base = temp_base("path");
    let repo = init_repo(&base);
    let managed = repo.join(".claude").join("worktrees");
    std::fs::create_dir_all(&managed).expect("managed");
    let managed_wt = managed.join("managed-a");
    assert!(run(
        &repo,
        &["worktree", "add", "-q", "-b", "managed-a", &managed_wt.to_string_lossy()]
    ));

    // A managed path enters without asking even when a prompt surface exists.
    let mut host = MockWorktreeHost::new(&repo);
    host.ask = true;
    match enter(&json!({"path": managed_wt.to_string_lossy()}), &host) {
        WorktreeOutcome::Ok { message, tool_use_result } => {
            assert_eq!(
                message,
                format!(
                    "Entered worktree at {} on branch managed-a. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                    managed_wt.display()
                )
            );
            assert_eq!(
                tool_use_result,
                json!({
                    "worktreePath": managed_wt.to_string_lossy(),
                    "worktreeBranch": "managed-a",
                    "message": message,
                })
            );
        }
        other => panic!("a managed path enters: {other:?}"),
    }
    let state = host.state_value().expect("state");
    assert_eq!(state.original_cwd, repo);
    assert_eq!(state.worktree_path, managed_wt);
    assert!(state.entered_existing);
    assert!(!state.hook_based);
    assert_eq!(
        host.publishes(),
        vec![(
            "session-1".to_owned(),
            json!({
                "originalCwd": repo.to_string_lossy(),
                "preEnterOriginalCwd": repo.to_string_lossy(),
                "worktreePath": managed_wt.to_string_lossy(),
                "worktreeName": "managed-a",
                "worktreeBranch": "managed-a",
                "sessionId": "session-1",
                "enteredExisting": true,
            }),
            Some(managed_wt.clone()),
        )]
    );

    // An unmanaged path is denied with the safety sentence when no prompt
    // surface exists.
    let manual = base.join("manual-wt");
    assert!(run(&repo, &["worktree", "add", "-q", "-b", "manual", &manual.to_string_lossy()]));
    let question = format!(
        "Enter the worktree at \"{}\"? This moves the session's working directory and write access there, and loads project configuration (CLAUDE.md, settings) from that location.",
        manual.display()
    );
    let reason_text = format!(
        "permission-root relocation to \"{}\" \u{2014} a model-supplied worktree outside .claude/worktrees/",
        manual.display()
    );
    let denied_host = MockWorktreeHost::new(&repo);
    let denied = enter(&json!({"path": manual.to_string_lossy()}), &denied_host);
    match denied {
        WorktreeOutcome::Denied { message, reason, non_execution_kind } => {
            assert_eq!(non_execution_kind, "user-rejected");
            assert_eq!(message, question);
            assert_eq!(reason, Some(("safetyCheck", reason_text.clone())));
        }
        other => panic!("an unmanaged path without a channel is denied: {other:?}"),
    }

    // With a prompt surface the ask carries the resolved path in place of the
    // model's spelling.
    let mut asking_host = MockWorktreeHost::new(&repo);
    asking_host.ask = true;
    let relative = "../manual-wt";
    match enter(&json!({"path": relative}), &asking_host) {
        WorktreeOutcome::NeedsPermission(ask) => {
            assert_eq!(ask.tool_name, "EnterWorktree");
            assert!(ask.requires_user_interaction);
            assert!(ask.omit_suggestions);
            assert_eq!(ask.description, None);
            assert!(ask.suggestions.is_empty());
            assert_eq!(ask.reason, Some(("safetyCheck", reason_text)));
            assert_eq!(ask.message, Some(question));
            assert_eq!(ask.input, json!({"path": manual.to_string_lossy()}));
            assert_eq!(ask.blocked_path, None);
            assert!(!ask.suppress_always_allow_rule);
            assert_eq!(ask.matched_ask_rule, None);
        }
        other => panic!("an unmanaged path with a channel asks: {other:?}"),
    }

    // A granted call skips the ask.
    let mut granted_host = MockWorktreeHost::new(&repo);
    granted_host.ask = true;
    granted_host.granted = true;
    match enter(&json!({"path": manual.to_string_lossy()}), &granted_host) {
        WorktreeOutcome::Ok { message, .. } => {
            assert_eq!(
                message,
                format!(
                    "Entered worktree at {} on branch manual. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                    manual.display()
                )
            );
        }
        other => panic!("a granted unmanaged path enters without asking: {other:?}"),
    }
    assert!(granted_host.state_value().is_some_and(|state| state.entered_existing));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn enter_worktree_uses_a_hook_prepared_create_path() {
    let base = temp_base("hook");
    let repo = init_repo(&base);
    let hook_path = base.join("hook-worktree");
    std::fs::create_dir_all(&hook_path).expect("hook path");
    let host = MockWorktreeHost::new(&repo);
    host.prepare(WorktreePrepared::Create { path: hook_path.clone() });
    match enter(&json!({"name": "hooked"}), &host) {
        WorktreeOutcome::Ok { message, tool_use_result } => {
            assert_eq!(
                message,
                format!(
                    "Created worktree at {}. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                    hook_path.display()
                )
            );
            assert_eq!(
                tool_use_result,
                json!({
                    "worktreePath": hook_path.to_string_lossy(),
                    "message": message,
                })
            );
            assert!(
                tool_use_result.get("worktreeBranch").is_none(),
                "a hook-created worktree has no branch: {tool_use_result}"
            );
        }
        other => panic!("a hook-prepared create enters: {other:?}"),
    }
    assert!(host.take_prepared().is_none(), "the prepared step is consumed by the call");
    let state = host.state_value().expect("state");
    assert!(state.hook_based);
    assert_eq!(state.worktree_branch, None);
    assert_eq!(state.original_head, None);
    assert_eq!(state.original_cwd, repo);
    assert_eq!(state.worktree_path, hook_path);
    assert!(!state.entered_existing);
    assert_eq!(host.current(), hook_path);
    assert_eq!(
        host.publishes(),
        vec![(
            "session-1".to_owned(),
            json!({
                "originalCwd": repo.to_string_lossy(),
                "preEnterOriginalCwd": repo.to_string_lossy(),
                "worktreePath": hook_path.to_string_lossy(),
                "worktreeName": "hooked",
                "sessionId": "session-1",
                "hookBased": true,
            }),
            Some(hook_path.clone()),
        )]
    );

    // A hook-based removal uses the paired hook's verdict: a removed hook
    // deletes the directory, so the tool's own git removal never runs.
    host.prepare(WorktreePrepared::Remove(WorktreeRemoval::Removed));
    match exit(&json!({"action": "remove", "discard_changes": true}), &host) {
        WorktreeOutcome::Ok { message, tool_use_result } => {
            assert_eq!(
                message,
                format!(
                    "Exited and removed worktree at {}. Session is now back in {}.",
                    hook_path.display(),
                    repo.display()
                )
            );
            assert_eq!(tool_use_result["discardedFiles"], json!(0));
            assert_eq!(tool_use_result["discardedCommits"], json!(0));
        }
        other => panic!("a hook-based remove exits: {other:?}"),
    }
    assert!(hook_path.exists(), "the tool leaves the hook's directory for the hook to own");
    assert!(host.state_value().is_none());
    assert_eq!(
        host.publishes().last(),
        Some(&("session-1".to_owned(), Value::Null, Some(repo.clone())))
    );
    assert_eq!(host.current(), repo);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn subagent_refusals_name_the_inside_and_outside_tails() {
    let base = temp_base("subagent-refusal");
    let repo = init_repo(&base);
    let inside = repo.join("sub");
    std::fs::create_dir_all(&inside).expect("inside");
    let exit_sentence = "ExitWorktree cannot be called from a subagent with a cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's process-wide working directory. This agent is already isolated; use Bash with `cd` for directory changes within it.";
    assert_eq!(
        subagent_refusal("ExitWorktree", &json!({"action": "keep"}), &repo).as_deref(),
        Some(exit_sentence)
    );
    assert_eq!(
        subagent_refusal("EnterWorktree", &json!({"path": inside.to_string_lossy()}), &repo),
        None,
        "a path entry passes validation"
    );
    assert_eq!(
        subagent_refusal("EnterWorktree", &json!({"path": ""}), &inside),
        Some(
            "EnterWorktree cannot create a worktree from a subagent with a cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's process-wide working directory. To switch this agent into an existing worktree managed by Forge (under .claude/worktrees/ of this repository), call EnterWorktree with `path`. To work in any other directory, spawn an Agent with `cwd` set to it."
                .to_owned()
        )
    );
    assert_eq!(
        subagent_refusal("EnterWorktree", &json!({}), &repo),
        Some(
            "EnterWorktree cannot create a worktree from a subagent with a cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's process-wide working directory. To work in a different directory (including a worktree), spawn an Agent with `cwd` set to it."
                .to_owned()
        ),
        "the repository root is not strictly inside itself"
    );
    let outside = base.join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    assert_eq!(
        subagent_refusal("EnterWorktree", &json!({}), &outside),
        Some(
            "EnterWorktree cannot create a worktree from a subagent with a cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's process-wide working directory. To work in a different directory (including a worktree), spawn an Agent with `cwd` set to it."
                .to_owned()
        )
    );
    assert_eq!(subagent_refusal("Bash", &json!({}), &repo), None);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_subagent_enters_an_existing_worktree_into_its_own_cell() {
    let base = temp_base("subagent-enter");
    let repo = init_repo(&base);
    let managed = repo.join(".claude").join("worktrees");
    std::fs::create_dir_all(&managed).expect("managed");
    let first = managed.join("agent-a");
    let second = managed.join("agent-b");
    assert!(run(&repo, &["worktree", "add", "-q", "-b", "agent-a", &first.to_string_lossy()]));
    assert!(run(&repo, &["worktree", "add", "-q", "-b", "agent-b", &second.to_string_lossy()]));
    let other = base.join("other-wt");
    assert!(run(&repo, &["worktree", "add", "-q", "-b", "other", &other.to_string_lossy()]));
    let cell = Arc::new(Mutex::new(first.clone()));
    let mut host = MockWorktreeHost::new(&first);
    host.subagent = true;
    host.agent_cwd = Some(cell.clone());

    // A create is refused with the inside-repository tail and leaves the
    // agent's cell untouched.
    let refusal = "EnterWorktree cannot create a worktree from a subagent with a cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's process-wide working directory. To switch this agent into an existing worktree managed by Forge (under .claude/worktrees/ of this repository), call EnterWorktree with `path`. To work in any other directory, spawn an Agent with `cwd` set to it.";
    assert_eq!(enter(&json!({}), &host), WorktreeOutcome::Failed { message: wrapped(refusal) });
    assert_eq!(*cell.lock().expect("cell"), first);

    // The main working tree, the agent's own directory and an unmanaged
    // worktree are refused in `VSn`'s order.
    assert_eq!(
        enter(&json!({"path": repo.to_string_lossy()}), &host),
        WorktreeOutcome::Failed {
            message: wrapped(&format!(
                "Cannot enter worktree: {} is the main working tree, not a linked worktree.",
                repo.to_string_lossy()
            )),
        }
    );
    assert_eq!(
        enter(&json!({"path": first.to_string_lossy()}), &host),
        WorktreeOutcome::Failed {
            message: wrapped(&format!(
                "Cannot enter worktree: {} is the current working directory.",
                first.to_string_lossy()
            )),
        }
    );
    assert_eq!(
        enter(&json!({"path": other.to_string_lossy()}), &host),
        WorktreeOutcome::Failed {
            message: wrapped(&format!(
                "Cannot enter worktree: {} is not under {}. Switching from this session is limited to worktrees managed by Forge (created under .claude/worktrees/ of this repository).",
                other.to_string_lossy(),
                managed.to_string_lossy()
            )),
        }
    );
    assert_eq!(*cell.lock().expect("cell"), first);

    // A managed path moves the agent's own cell and nothing else.
    let outcome = enter(&json!({"path": second.to_string_lossy()}), &host);
    let WorktreeOutcome::Ok { message, tool_use_result } = outcome else {
        panic!("a subagent path entry succeeds: {outcome:?}");
    };
    assert_eq!(
        message,
        format!(
            "Entered worktree at {} on branch agent-b. This agent's working directory and write access now point at the worktree; the previous directory was left untouched.",
            second.display()
        )
    );
    assert_eq!(
        tool_use_result,
        json!({
            "worktreePath": second.to_string_lossy(),
            "worktreeBranch": "agent-b",
            "message": message,
        })
    );
    assert_eq!(*cell.lock().expect("cell"), second);
    assert!(host.state_value().is_none(), "the parent's state is untouched");
    assert_eq!(host.current(), first, "the parent's cwd is untouched");
    assert!(host.set_cwds().is_empty());
    assert!(host.publishes().is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn exit_worktree_refuses_foreign_unverifiable_and_failed_removals() {
    let base = temp_base("exit");
    let repo = init_repo(&base);
    let mut host = MockWorktreeHost::new(&repo);

    // Entering the repository root via `path` is outside `.claude/worktrees/`,
    // so the reference asks first; this test models the approval.
    let unapproved = enter(&json!({"path": repo.to_string_lossy()}), &host);
    match &unapproved {
        WorktreeOutcome::Denied {
            message,
            reason: Some(("safetyCheck", reason)),
            non_execution_kind,
        } => {
            assert_eq!(*non_execution_kind, "user-rejected");
            assert!(message.starts_with("Enter the worktree at \""), "{message}");
            assert!(
                message.ends_with(
                    "? This moves the session's working directory and write access there, and loads project configuration (CLAUDE.md, settings) from that location."
                ),
                "{message}"
            );
            assert!(reason.starts_with("permission-root relocation to \""), "{reason}");
            assert!(
                reason.ends_with(" \u{2014} a model-supplied worktree outside .claude/worktrees/"),
                "{reason}"
            );
        }
        other => panic!("an unmanaged path without a channel is denied: {other:?}"),
    }
    // With an approval channel the ask is the permission request.
    host.ask = true;
    match enter(&json!({"path": repo.to_string_lossy()}), &host) {
        WorktreeOutcome::NeedsPermission(ask) => {
            assert!(ask.requires_user_interaction);
            assert_eq!(ask.tool_name, "EnterWorktree");
            assert_eq!(ask.reason.as_ref().map(|(kind, _)| *kind), Some("safetyCheck"));
            assert!(ask.message.is_some());
            let resolved =
                resolve_path(&repo.to_string_lossy(), &repo).to_string_lossy().into_owned();
            assert_eq!(ask.input["path"], json!(resolved));
        }
        other => panic!("an unmanaged path with a channel asks: {other:?}"),
    }
    host.ask = false;
    host.granted = true;
    let entered = enter(&json!({"path": repo.to_string_lossy()}), &host);
    let _ = path_of(&entered);
    match exit(&json!({"action": "remove"}), &host) {
        WorktreeOutcome::Failed { message } => {
            assert!(message.contains("not the owner of the worktree"), "{message}");
            assert!(message.contains("Use action: \"keep\""), "{message}");
        }
        other => panic!("a foreign worktree removal is refused: {other:?}"),
    }
    let _ = exit(&json!({"action": "keep"}), &host);

    // Bypass mode enters an unmanaged existing worktree without asking.
    let manual = base.join("manual-wt");
    assert!(run(&repo, &["worktree", "add", "-q", "-b", "manual", &manual.to_string_lossy()]));
    match enter(&json!({"path": manual.to_string_lossy()}), &host) {
        WorktreeOutcome::Ok { tool_use_result, .. } => {
            assert!(
                tool_use_result["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("on branch manual")),
                "{tool_use_result}"
            );
        }
        other => panic!("bypass mode enters without asking: {other:?}"),
    }
    let _ = exit(&json!({"action": "keep"}), &host);

    // A worktree whose state cannot be read refuses removal without
    // `discard_changes`.
    let entered = enter(&json!({"name": "state-check"}), &host);
    let worktree = path_of(&entered);
    std::fs::remove_dir_all(&worktree).expect("remove worktree dir");
    match exit(&json!({"action": "remove"}), &host) {
        WorktreeOutcome::Failed { message } => {
            assert!(message.contains("Could not verify worktree state"), "{message}");
        }
        other => panic!("an unverifiable worktree is refused: {other:?}"),
    }
    let _ = exit(&json!({"action": "keep"}), &host);
    let _ = run(&repo, &["worktree", "prune"]);

    // A locked worktree cannot be removed: the tool reports the kept path and
    // zero discarded counts, and the branch survives.
    let entered = enter(&json!({"name": "locked"}), &host);
    let worktree = path_of(&entered);
    // Replace the worktree with a file so `git worktree remove` fails.
    std::fs::remove_dir_all(&worktree).expect("remove worktree dir");
    std::fs::write(&worktree, "not a worktree").expect("placeholder");
    match exit(&json!({"action": "remove", "discard_changes": true}), &host) {
        WorktreeOutcome::Ok { tool_use_result, .. } => {
            assert_eq!(tool_use_result["discardedFiles"], json!(0));
            assert_eq!(tool_use_result["discardedCommits"], json!(0));
            let message = tool_use_result["message"].as_str().expect("message");
            assert!(message.contains("Exited worktree but could not remove it"), "{message}");
            assert!(message.contains(&worktree.to_string_lossy().into_owned()), "{message}");
        }
        other => panic!("a locked worktree reports the kept path: {other:?}"),
    }
    assert!(worktree.exists(), "the failed worktree is kept");
    std::fs::remove_file(&worktree).expect("placeholder removed");
    let _ = run(&repo, &["worktree", "prune"]);

    // A created worktree removes and reports the removal.
    let entered = enter(&json!({"name": "removed"}), &host);
    let worktree = path_of(&entered);
    match exit(&json!({"action": "remove", "discard_changes": true}), &host) {
        WorktreeOutcome::Ok { tool_use_result, .. } => {
            let message = tool_use_result["message"].as_str().expect("message");
            assert!(message.contains("Exited and removed worktree"), "{message}");
        }
        other => panic!("a created worktree removes: {other:?}"),
    }
    assert!(!worktree.exists(), "the worktree is removed");

    // A switch between existing worktrees keeps the session's original
    // directory: exiting the second worktree returns to the repository root,
    // not to the worktree it was switched from.
    let managed = repo.join(".claude").join("worktrees");
    std::fs::create_dir_all(&managed).expect("managed");
    let first = managed.join("switch-a");
    let second = managed.join("switch-b");
    assert!(run(&repo, &["worktree", "add", "-q", "-b", "switch-a", &first.to_string_lossy()]));
    assert!(run(&repo, &["worktree", "add", "-q", "-b", "switch-b", &second.to_string_lossy()]));
    let _ = path_of(&enter(&json!({"path": first.to_string_lossy()}), &host));
    let _ = path_of(&enter(&json!({"path": second.to_string_lossy()}), &host));
    match exit(&json!({"action": "keep"}), &host) {
        WorktreeOutcome::Ok { tool_use_result, .. } => {
            assert_eq!(
                tool_use_result["originalCwd"],
                json!(repo.to_string_lossy()),
                "{tool_use_result}"
            );
        }
        other => panic!("the switch exits: {other:?}"),
    }
    assert_eq!(host.current(), repo, "the session returns to the pre-enter directory");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn exit_worktree_keep_preserves_the_worktree_and_restores_the_original_directory() {
    let base = temp_base("keep");
    let repo = init_repo(&base);
    let host = MockWorktreeHost::new(&repo);
    let worktree = path_of(&enter(&json!({"name": "kept"}), &host));
    match exit(&json!({"action": "keep"}), &host) {
        WorktreeOutcome::Ok { message, tool_use_result } => {
            assert_eq!(
                message,
                format!(
                    "Exited worktree. Your work is preserved at {} on branch worktree-kept. Session is now back in {}.",
                    worktree.display(),
                    repo.display()
                )
            );
            assert_eq!(
                tool_use_result,
                json!({
                    "action": "keep",
                    "originalCwd": repo.to_string_lossy(),
                    "worktreePath": worktree.to_string_lossy(),
                    "worktreeBranch": "worktree-kept",
                    "message": message,
                })
            );
        }
        other => panic!("keep exits: {other:?}"),
    }
    assert!(worktree.exists(), "keep leaves the worktree on disk");
    assert!(host.state_value().is_none());
    assert_eq!(host.current(), repo);
    assert_eq!(
        host.set_cwds(),
        vec![worktree.clone(), repo.clone()],
        "the entry and the exit both move the session"
    );
    assert_eq!(host.transcript_cwds(), vec![worktree.clone(), repo.clone()]);
    let publishes = host.publishes();
    assert_eq!(publishes.len(), 2);
    assert_eq!(publishes[1], ("session-1".to_owned(), Value::Null, Some(repo.clone())));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn exit_worktree_removal_refuses_dirty_and_committed_work_until_discarded() {
    let base = temp_base("discard");
    let repo = init_repo(&base);
    let host = MockWorktreeHost::new(&repo);
    let worktree = path_of(&enter(&json!({"name": "dirty"}), &host));
    std::fs::write(worktree.join("notes.txt"), "committed\n").expect("write notes");
    assert!(run(&worktree, &["add", "notes.txt"]));
    assert!(run(&worktree, &["commit", "-q", "-m", "worktree change"]));
    std::fs::write(worktree.join("untracked.txt"), "uncommitted\n").expect("write untracked");
    let refused = exit(&json!({"action": "remove"}), &host);
    assert_eq!(
        refused,
        WorktreeOutcome::Failed {
            message: wrapped(
                "Worktree has 1 uncommitted file and 1 commit on worktree-dirty. Removing will discard this work permanently. Confirm with the user, then re-invoke with discard_changes: true \u{2014} or use action: \"keep\" to preserve the worktree."
            ),
        }
    );
    assert!(worktree.exists(), "a refused removal leaves the worktree");
    assert!(host.state_value().is_some(), "a refused removal keeps the session active");
    match exit(&json!({"action": "remove", "discard_changes": true}), &host) {
        WorktreeOutcome::Ok { message, tool_use_result } => {
            assert_eq!(
                message,
                format!(
                    "Exited and removed worktree at {}. Discarded 1 commit and 1 uncommitted file. Session is now back in {}.",
                    worktree.display(),
                    repo.display()
                )
            );
            assert_eq!(
                tool_use_result,
                json!({
                    "action": "remove",
                    "originalCwd": repo.to_string_lossy(),
                    "worktreePath": worktree.to_string_lossy(),
                    "worktreeBranch": "worktree-dirty",
                    "discardedFiles": 1,
                    "discardedCommits": 1,
                    "message": message,
                })
            );
        }
        other => panic!("a discarded removal succeeds: {other:?}"),
    }
    assert!(!worktree.exists(), "the worktree is removed");
    assert!(host.state_value().is_none());
    assert_eq!(host.current(), repo);
    assert_eq!(
        git(&repo, &["branch", "--list", "worktree-dirty"]),
        Some(String::new()),
        "the worktree branch is deleted"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn exit_worktree_without_a_session_and_in_a_subagent_returns_the_reference_sentences() {
    let base = temp_base("no-session");
    let repo = init_repo(&base);
    let host = MockWorktreeHost::new(&repo);
    assert_eq!(
        exit(&json!({"action": "keep"}), &host),
        WorktreeOutcome::Failed { message: wrapped(NO_SESSION) }
    );
    let mut subagent = MockWorktreeHost::new(&repo);
    subagent.subagent = true;
    assert_eq!(
        exit(&json!({"action": "keep"}), &subagent),
        WorktreeOutcome::Failed {
            message: wrapped(
                "ExitWorktree cannot be called from a subagent with a cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's process-wide working directory. This agent is already isolated; use Bash with `cd` for directory changes within it."
            ),
        }
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn restore_sentences_and_plural_match_the_reference() {
    let original = Path::new("/tmp/original");
    let restored = Path::new("/tmp/restored");
    assert_eq!(
        back_in_sentence(original, restored, false, false),
        "Session is now back in /tmp/restored."
    );
    assert_eq!(
        back_in_sentence(original, restored, true, true),
        "The original directory /tmp/original no longer exists, so the session is now in /tmp/restored."
    );
    assert_eq!(
        back_in_sentence(original, restored, true, false),
        "The original directory /tmp/original no longer exists, so the session is now in /tmp/restored. Consider restarting Forge from an existing directory."
    );
    assert_eq!(plural(1, "commit", "commits"), "1 commit");
    assert_eq!(plural(2, "commit", "commits"), "2 commits");
    let base = temp_base("restore");
    let existing = base.join("existing");
    std::fs::create_dir_all(&existing).expect("existing");
    let worktree = base.join("worktree");
    assert_eq!(restore_target(&existing, &worktree), (existing.clone(), false, false));
    std::fs::create_dir_all(&worktree).expect("worktree");
    assert_eq!(
        restore_target(&existing.join("gone"), &worktree),
        (worktree.clone(), true, true),
        "a missing original falls back to the worktree first"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn the_lock_check_reads_this_process_and_live_pids_as_alive() {
    let own = format!("claude session wt (pid {})", std::process::id());
    assert!(!claude_lock_is_foreign(&own));
    assert!(claude_lock_is_foreign("human hold"));
    let mut owner =
        std::process::Command::new("sleep").arg("30").spawn().expect("a live owner process");
    let pid = i32::try_from(owner.id()).expect("pid fits i32");
    assert!(process_alive(pid));
    assert!(
        claude_lock_is_foreign(&format!("claude session wt (pid {pid})")),
        "a live foreign pid owns the lock"
    );
    owner.kill().ok();
    owner.wait().ok();
    assert!(!process_alive(pid), "a reaped owner is not alive");
    assert!(process_alive(0), "kill(0, 0) probes this process's own group");
    assert!(process_alive(i32::try_from(std::process::id()).expect("pid fits i32")));
}

/// The reference's `EnterWorktree` safety question: the shown path is the
/// resolved target, the resolves-to clause appears only when the real path
/// differs, and control and quote characters are replaced with U+FFFD.
#[test]
fn the_worktree_relocation_ask_matches_the_reference_question() {
    let base = temp_base("ask");
    let real = base.join("real");
    std::fs::create_dir_all(&real).expect("real");

    let missing = base.join("missing");
    let ask = relocation_ask(&missing);
    assert_eq!(
        ask.question,
        format!(
            "Enter the worktree at \"{}\"? This moves the session's working directory and write access there, and loads project configuration (CLAUDE.md, settings) from that location.",
            missing.to_string_lossy()
        )
    );
    assert_eq!(
        ask.reason,
        format!(
            "permission-root relocation to \"{}\" \u{2014} a model-supplied worktree outside .claude/worktrees/",
            missing.to_string_lossy()
        )
    );

    #[cfg(unix)]
    {
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let ask = relocation_ask(&link);
        let real_shown = std::fs::canonicalize(&real).expect("real").to_string_lossy().into_owned();
        assert_eq!(
            ask.question,
            format!(
                "Enter the worktree at \"{}\" (resolves to \"{real_shown}\")? This moves the session's working directory and write access there, and loads project configuration (CLAUDE.md, settings) from that location.",
                link.to_string_lossy()
            )
        );
        assert_eq!(
            ask.reason,
            format!(
                "permission-root relocation to \"{}\" (resolves to \"{real_shown}\") \u{2014} a model-supplied worktree outside .claude/worktrees/",
                link.to_string_lossy()
            )
        );
    }

    let odd = base.join("a\u{1}b");
    let ask = relocation_ask(&odd);
    assert!(
        ask.question.contains("a\u{FFFD}b\" (path sanitized for display)?"),
        "{}",
        ask.question
    );
    assert!(
        ask.reason.contains(
            "a\u{FFFD}b\" (path sanitized for display) \u{2014} a model-supplied worktree outside .claude/worktrees/"
        ),
        "{}",
        ask.reason
    );
    assert_eq!(sanitize_display("a b"), "a b");
    assert_eq!(sanitize_display("a\"b"), "a\u{FFFD}b");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn worktree_tool_advertisements_pin_the_reference_entries() {
    assert_eq!(
        enter_tool(),
        NativeTool {
            name: "EnterWorktree".to_owned(),
            description: "Use this tool ONLY when explicitly instructed to work in a worktree \u{2014} either by the user directly, or by project instructions (CLAUDE.md / memory). This tool creates an isolated git worktree and switches the current session into it.\n\n## When to Use\n\n- The user explicitly says \"worktree\" (e.g., \"start a worktree\", \"work in a worktree\", \"create a worktree\", \"use a worktree\")\n- CLAUDE.md or memory instructions direct you to work in a worktree for the current task\n\n## When NOT to Use\n\n- The user asks to create a branch, switch branches, or work on a different branch \u{2014} use git commands instead\n- The user asks to fix a bug or work on a feature \u{2014} use normal git workflow unless worktrees are explicitly requested by the user or project instructions\n- Never use this tool unless \"worktree\" is explicitly mentioned by the user or in CLAUDE.md / memory instructions\n\n## Requirements\n\n- Must be in a git repository, OR have WorktreeCreate/WorktreeRemove hooks configured in settings.json\n- Must not already be in a worktree session when creating a new worktree (`name`); switching into another existing worktree via `path` is allowed\n\n## Behavior\n\n- In a git repository: creates a new git worktree inside `.claude/worktrees/` on a new branch. The base ref is governed by the `worktree.baseRef` setting: `fresh` (default) branches from origin/<default-branch>; `head` branches from your current local HEAD\n- Outside a git repository: delegates to WorktreeCreate/WorktreeRemove hooks for VCS-agnostic isolation\n- Switches the session's working directory to the new worktree\n- Use ExitWorktree to leave the worktree mid-session (keep or remove). On session exit, if still in the worktree, the user will be prompted to keep or remove it\n\n## Entering an existing worktree\n\nPass `path` instead of `name` to switch the session into a worktree that already exists (e.g., one you just created with `git worktree add`). On first entry from the launch directory, the path must appear in `git worktree list` for the repository that owns it \u{2014} the current repository or, in a multi-repo workspace, a repository nested inside it; paths registered by neither are rejected. ExitWorktree will not remove a worktree entered this way; use `action: \"keep\"` to return to the original directory.\n\nSwitching with `path` also works when the session is already in a worktree (the previous worktree is left on disk, untouched, and only the new one is tracked for exit-time cleanup), and from agents whose working directory was pinned at launch (subagent isolation or explicit cwd). In both cases the target must be a worktree under `.claude/worktrees/` of the same repository, and from a pinned agent the switch only affects this agent, not the parent session. After a further switch, previously-visited worktrees are no longer writable \u{2014} re-issue EnterWorktree with `path` to return to one.\n\n## Parameters\n\n- `name` (optional): A name for a new worktree. If neither `name` nor `path` is provided, a random name is generated.\n- `path` (optional): Path to an existing worktree to enter instead of creating one \u{2014} of the current repository, or (on first entry from the launch directory) of a repository nested inside it. Mutually exclusive with `name`.\n".to_owned(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "name": {
                        "description": "Optional name for a new worktree. Each \"/\"-separated segment may contain only letters, digits, dots, underscores, and dashes; max 64 chars total. A random name is generated if not provided. Mutually exclusive with `path`.",
                        "type": "string"
                    },
                    "path": {
                        "description": "Path to an existing worktree to switch into instead of creating a new one. Must appear in `git worktree list` for the current repo \u{2014} or, on first entry from the launch directory, for a repo nested inside it (multi-repo workspace). Mutually exclusive with `name`.",
                        "type": "string"
                    }
                },
                "additionalProperties": false
            }),
        }
    );
    assert_eq!(
        exit_tool(),
        NativeTool {
            name: "ExitWorktree".to_owned(),
            description: "Exit a worktree session created by EnterWorktree and return the session to the original working directory.\n\n## Scope\n\nThis tool ONLY operates on worktrees created by EnterWorktree in this session. It will NOT touch:\n- Worktrees you created manually with `git worktree add`\n- Worktrees from a previous session (even if created by EnterWorktree then)\n- The directory you're in if EnterWorktree was never called\n\nIf called outside an EnterWorktree session, the tool is a **no-op**: it reports that no worktree session is active and takes no action. Filesystem state is unchanged.\n\n## When to Use\n\n- The user explicitly asks to \"exit the worktree\", \"leave the worktree\", \"go back\", or otherwise end the worktree session\n- Do NOT call this proactively \u{2014} only when the user asks\n\n## Parameters\n\n- `action` (required): `\"keep\"` or `\"remove\"`\n  - `\"keep\"` \u{2014} leave the worktree directory and branch intact on disk. Use this if the user wants to come back to the work later, or if there are changes to preserve.\n  - `\"remove\"` \u{2014} delete the worktree directory and its branch. Use this for a clean exit when the work is done or abandoned.\n- `discard_changes` (optional, default false): only meaningful with `action: \"remove\"`. If the worktree has uncommitted files or commits not on the original branch, the tool will REFUSE to remove it unless this is set to `true`. If the tool returns an error listing changes, confirm with the user before re-invoking with `discard_changes: true`.\n\n## Behavior\n\n- Restores the session's working directory to where it was before EnterWorktree\n- Clears CWD-dependent caches (system prompt sections, memory files, plans directory) so the session state reflects the original directory\n- If a tmux session was attached to the worktree: killed on `remove`, left running on `keep` (its name is returned so the user can reattach)\n- Once exited, EnterWorktree can be called again to create a fresh worktree\n".to_owned(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "action": {
                        "description": "\"keep\" leaves the worktree and branch on disk; \"remove\" deletes both.",
                        "type": "string",
                        "enum": ["keep", "remove"]
                    },
                    "discard_changes": {
                        "description": "Required true when action is \"remove\" and the worktree has uncommitted files or unmerged commits. The tool will refuse and list them otherwise.",
                        "type": "boolean"
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    );
}
