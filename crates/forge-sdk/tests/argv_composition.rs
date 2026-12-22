//! Exercise the argv builder for the flags forge actively emits.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::option_option,
    clippy::map_unwrap_or,
    clippy::doc_markdown
)]

use forge_sdk::argv::build_args;
use forge_sdk::{OptionsBuilder, PermissionMode, SystemPromptKind};

fn argv_of(builder: OptionsBuilder) -> Vec<String> {
    build_args(&builder.build()).expect("build_args")
}

/// Locate the index of a flag and return (flag, value) pair when the flag
/// expects a value, or (flag, None) when it's a bare flag.
fn find_flag<'a>(argv: &'a [String], flag: &str) -> Option<Option<&'a str>> {
    let i = argv.iter().position(|a| a == flag)?;
    Some(argv.get(i + 1).map(String::as_str))
}

#[test]
fn baseline_argv_leading_and_trailing_flags() {
    let argv = argv_of(OptionsBuilder::new());
    assert_eq!(&argv[0..3], &["--output-format", "stream-json", "--verbose"]);
    // Empty system_prompt - the CLI's default would inject its own; the
    // explicit `--system-prompt ""` suppresses that.
    assert_eq!(find_flag(&argv, "--system-prompt"), Some(Some("")));
    let tail = &argv[argv.len() - 2..];
    assert_eq!(tail, &["--input-format", "stream-json"]);
}

#[test]
fn per_flag_argv_emits_the_options_value() {
    type Check = fn(&str, &[String]);
    type Row = (&'static str, fn() -> Vec<String>, Check);
    let cases: [Row; 8] = [
        (
            "system_prompt_none_emits_empty_string",
            || argv_of(OptionsBuilder::new()),
            |case, argv| {
                assert_eq!(
                    find_flag(argv, "--system-prompt"),
                    Some(Some("")),
                    "{case}: --system-prompt"
                );
                assert!(
                    find_flag(argv, "--system-prompt-file").is_none(),
                    "{case}: --system-prompt-file absent"
                );
                assert!(
                    find_flag(argv, "--append-system-prompt").is_none(),
                    "{case}: --append-system-prompt absent"
                );
            },
        ),
        (
            "session_id_and_resume_are_distinct_flags",
            || argv_of(OptionsBuilder::new().session_id("new-sess-1")),
            |case, argv| {
                assert_eq!(
                    find_flag(argv, "--session-id"),
                    Some(Some("new-sess-1")),
                    "{case}: --session-id"
                );
                assert!(find_flag(argv, "--resume").is_none(), "{case}: --resume absent");
            },
        ),
        (
            "max_turns_emitted_as_string",
            || argv_of(OptionsBuilder::new().max_turns(10)),
            |case, argv| {
                assert_eq!(find_flag(argv, "--max-turns"), Some(Some("10")), "{case}: --max-turns");
            },
        ),
        (
            "system_prompt_inline_emits_plain_value",
            || {
                argv_of(
                    OptionsBuilder::new()
                        .system_prompt(SystemPromptKind::Inline("be helpful".into())),
                )
            },
            |case, argv| {
                assert_eq!(
                    find_flag(argv, "--system-prompt"),
                    Some(Some("be helpful")),
                    "{case}: --system-prompt"
                );
            },
        ),
        (
            "system_prompt_file_uses_dedicated_flag",
            || {
                argv_of(
                    OptionsBuilder::new()
                        .system_prompt(SystemPromptKind::File("/tmp/sp.txt".into())),
                )
            },
            |case, argv| {
                assert_eq!(
                    find_flag(argv, "--system-prompt-file"),
                    Some(Some("/tmp/sp.txt")),
                    "{case}: --system-prompt-file"
                );
                assert!(
                    find_flag(argv, "--system-prompt").is_none(),
                    "{case}: --system-prompt absent"
                );
            },
        ),
        (
            "system_prompt_preset_append_uses_dedicated_flag",
            || {
                argv_of(
                    OptionsBuilder::new()
                        .system_prompt(SystemPromptKind::preset_append("extra instructions")),
                )
            },
            |case, argv| {
                assert_eq!(
                    find_flag(argv, "--append-system-prompt"),
                    Some(Some("extra instructions")),
                    "{case}: --append-system-prompt"
                );
            },
        ),
        (
            "permission_mode_default_is_suppressed",
            || argv_of(OptionsBuilder::new()),
            |case, argv| {
                assert!(find_flag(argv, "--permission-mode").is_none(), "{case}: default mode");
            },
        ),
        (
            "permission_mode_non_default_emitted",
            || {
                let mut options = OptionsBuilder::new().build();
                options.permission_mode = PermissionMode::AcceptEdits;
                build_args(&options).expect("build_args")
            },
            |case, argv| {
                assert_eq!(
                    find_flag(argv, "--permission-mode"),
                    Some(Some("acceptEdits")),
                    "{case}: --permission-mode"
                );
            },
        ),
    ];
    for (case, argv_for_case, check) in cases {
        let argv = argv_for_case();
        check(case, &argv);
    }
}

#[test]
fn extra_args_handles_bare_and_valued() {
    let argv = argv_of(
        OptionsBuilder::new()
            .extra_arg("custom-flag", Some("value".into()))
            .extra_arg("bare-flag", None),
    );
    assert!(argv.iter().any(|a| a == "--custom-flag"));
    assert!(argv.iter().any(|a| a == "--bare-flag"));
    assert_eq!(find_flag(&argv, "--custom-flag"), Some(Some("value")));
    let i = argv.iter().position(|a| a == "--bare-flag").unwrap();
    let next = argv.get(i + 1).map(String::as_str);
    if let Some(next) = next {
        assert!(next.starts_with("--"), "got: {next}");
    }
}
