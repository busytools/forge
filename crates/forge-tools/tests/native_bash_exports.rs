//! The bash module's root re-exports, read from outside the crate.
//!
//! A descendant test inside the crate still compiles if a re-export narrows
//! to `pub(crate)`, so these import the names through
//! `forge_tools::native::bash` the way a host crate does.

use std::path::{Path, PathBuf};

use forge_primitives::permissions::{AllowRule, DecisionReason, RuleSource};
use forge_tools::native::bash::{
    BashPermissionsHost, CMDSUB_OUTPUT, COMMAND_DIRECTIONS, Complexity, GuardAsk, Node, Parser,
    PathAsk, PathDecision, PathOperation, PathPolicy, PathRules, PolicyContext, PolicyNode,
    ReadBlockWalk, SimpleCommand, TRACKED_VAR, assignment_allowed, awk_program_flag,
    awk_program_refusal, cd_resolved_path, classify, command_verb, em_path_decision,
    env_prefix_unsafe, gap_has_newline, has_compound_statement, has_glob, has_subshell, home_dir,
    is_standalone_assignment, per_command_policy, quote_word, read_block_walk,
    read_paths_for_command, removal_guard, rule_behavior, sed_reads_only, sed_script_is_read_only,
    split_guard_commands, spot, suggestion_directory, variable_removal_guard,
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

#[test]
fn the_root_export_keeps_the_parser_and_analyzer() {
    let parsed: Option<Node> = Parser::parse("echo hi");
    assert_eq!(parsed.as_ref().map(|node| node.kind.as_str()), Some("program"));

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
    assert!(assignment_allowed("GOEXPERIMENT=foo"));
    assert!(!assignment_allowed("HOME=/tmp"));
    assert_eq!(
        split_guard_commands("touch hp-rm-file && rm -f hp-rm-file"),
        vec!["touch hp-rm-file".to_owned(), "rm -f hp-rm-file".to_owned()]
    );
    assert!(variable_removal_guard("rm -rf $HOME/*").is_some());
    let tree: Option<Node> = Parser::parse("rm -rf /");
    let removal = tree.as_ref().and_then(|tree| removal_guard(tree, "/tmp", &[]));
    assert!(removal.is_some(), "rm -rf / asks the guard");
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
