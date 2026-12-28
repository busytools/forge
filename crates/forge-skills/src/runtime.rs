//! The skill machinery: the built-in catalogue over [`shipped_skills`], the
//! prompt derivation, materialisation, the listing renderer, the slash-command
//! rows, the `skillOverrides` resolver and the unknown-skill suggestions.
//!
//! It reads no settings file or project state beyond what its caller passes
//! in. The ambient reads are narrow: materialisation uses the temp base
//! (`CLAUDE_CODE_TMPDIR`, else `/tmp`) and probes it for the current uid,
//! materialisation's unique segments fold in the clock, and
//! `is_git_repository` runs `git` against the directory it is given.
//!
//! [`shipped_skills`]: crate::shipped_skills

mod commands;
mod frontmatter;
mod js;
mod listing;
mod materialise;
mod overrides;
mod prompt;
mod yaml;

use std::sync::OnceLock;

use serde_json::Value;

pub use commands::{SkillCommandRow, skill_command_rows, skill_command_rows_for};
pub use frontmatter::{
    Typed, allowed_tools, body_after_frontmatter, declared_description, declared_fork_agent,
    declared_fork_context, declared_fork_effort, declared_when_to_use, derived_description,
    frontmatter_block, frontmatter_bool, frontmatter_js_string, frontmatter_list,
    frontmatter_model, frontmatter_raw, frontmatter_value, has_authored_description,
    split_tool_specifiers, typed_frontmatter, typed_string_list, typed_when_to_use, user_hidden,
    yaml_bool,
};
pub use listing::{
    DEFAULT_LISTING_BUDGET_FRACTION, DEFAULT_LISTING_DESCRIPTION_CAP, ListingOptions,
    SKILL_LISTING_HEADER, SkillLine, listing_budget, listing_description, skill_description,
    skill_listing_lines, skill_listing_text,
};
pub use materialise::materialise;
pub use overrides::{
    OverrideState, OverrideSubject, SkillOverrides, model_unavailable, override_sentence,
    override_state,
};
pub use prompt::{PromptContext, ShellBlockRunner, file_prompt, is_git_repository};
pub use yaml::{
    SkillHooks, js_scalar_string, js_string, map_get, parse_frontmatter,
    parse_skill_hooks_frontmatter, yaml_bool_value,
};

/// One built-in skill: its shipped name and the files it carries. The
/// SKILL.md is the entry whose relative path is `SKILL.md`.
///
/// Its frontmatter-derived fields are read from the SKILL.md by
/// [`Self::new`]; a struct literal that sets them by hand is a test override.
#[derive(Clone, Debug)]
pub struct BuiltinSkill {
    pub name: &'static str,
    pub files: &'static [(&'static str, &'static str)],
    /// The frontmatter `allowed-tools`, split into specifiers; cleared when
    /// the frontmatter's hooks are unloadable.
    pub allowed_tools: Vec<String>,
    /// `disable-model-invocation: true`: the Skill tool refuses a model call.
    pub disable_model_invocation: bool,
    /// The frontmatter `when_to_use`, typed: the listing carries it.
    pub when_to_use: Option<String>,
    /// The validated frontmatter `hooks` map, registered when the skill
    /// launches.
    pub hooks: Option<Value>,
}

impl BuiltinSkill {
    /// One built-in skill whose frontmatter-derived fields are read from its
    /// SKILL.md.
    pub fn new(name: &'static str, files: &'static [(&'static str, &'static str)]) -> Self {
        let mut skill = Self {
            name,
            files,
            allowed_tools: Vec::new(),
            disable_model_invocation: false,
            when_to_use: None,
            hooks: None,
        };
        let text = skill.skill_md().unwrap_or("");
        let parsed_hooks = parse_skill_hooks_frontmatter(text);
        if !parsed_hooks.unloadable {
            skill.allowed_tools = allowed_tools(text);
        }
        skill.disable_model_invocation = frontmatter_bool(text, "disable-model-invocation");
        skill.when_to_use = typed_when_to_use(text);
        skill.hooks = parsed_hooks.hooks;
        skill
    }

    /// The SKILL.md text: the entry at `SKILL.md`, else the first file.
    pub fn skill_md(&self) -> Option<&'static str> {
        self.files
            .iter()
            .find(|(path, _)| *path == "SKILL.md")
            .or_else(|| self.files.first())
            .map(|(_, content)| *content)
    }

    /// The prompt body after its frontmatter.
    pub fn body(&self) -> &'static str {
        body_after_frontmatter(self.skill_md().unwrap_or(""))
    }
}

/// The built-in skill catalogue, derived from the shipped asset table.
pub fn skills() -> &'static [BuiltinSkill] {
    static SKILLS: OnceLock<Vec<BuiltinSkill>> = OnceLock::new();
    SKILLS.get_or_init(|| crate::shipped_skills().iter().map(builtin_skill).collect()).as_slice()
}

/// One catalogue entry with its frontmatter fields read from its SKILL.md.
fn builtin_skill(skill: &crate::ShippedSkill) -> BuiltinSkill {
    BuiltinSkill::new(skill.name, skill.files)
}

/// The built-in skill with this exact registry name.
pub fn find(name: &str) -> Option<&'static BuiltinSkill> {
    skills().iter().find(|skill| skill.name == name)
}

/// The prompt a built-in skill serves for the caller's args, or `None` when
/// the catalogue has no such skill.
///
/// The body after the skill's frontmatter is composed through the same
/// pipeline [`file_prompt`] uses: `$ARGUMENTS`, positional and named
/// argument substitution, then the directory variables and the shell blocks,
/// expanded through `context.runner` or redacted when
/// [`PromptContext::shell_disabled`] is set.
pub fn prompt_for(
    name: &str,
    args: &str,
    context: &PromptContext<'_>,
) -> Option<Result<String, String>> {
    let skill = find(name)?;
    let Some(text) = skill.skill_md() else {
        return Some(Err(format!("Skill {name} has no SKILL.md")));
    };
    Some(file_prompt(text, None, args, context))
}

/// Skills that exist but cannot be invoked through the Skill tool.
pub const DISABLED: &[&str] = &["deep-research", "verify", "debug", "batch", "run-skill-generator"];

/// The command names the reference's loaded registry has beyond the
/// init-visible list (measured against 2.1.280: `nope` suggests `copy`,
/// `x`/`c`/`q`/`zz` suggest `cd`, and `skil` suggests `skills`).
const SUGGESTION_ONLY: &[&str] = &["copy", "cd", "skills"];

/// Built-in UI (`local-jsx`) commands the reference's Skill tool refuses as
/// non-skills. Measured against 2.1.280: each exact name answers the UI
/// command sentence from [`non_skill_command_sentence`].
const UI_COMMANDS: &[&str] = &[
    "add-dir",
    "allowed-tools",
    "background",
    "bashes",
    "bg",
    "branch",
    "btw",
    "bug",
    "cd",
    "color",
    "config",
    "continue",
    "cost",
    "effort",
    "exit",
    "fast",
    "fork",
    "goal",
    "help",
    "ide",
    "login",
    "logout",
    "mcp",
    "memory",
    "model",
    "name",
    "permissions",
    "plugin",
    "pro-trial-expired",
    "quit",
    "release-notes",
    "rename",
    "resume",
    "sandbox",
    "settings",
    "share",
    "skills",
    "stats",
    "status",
    "subtask",
    "tasks",
    "terminal-setup",
    "tui",
    "usage",
    "workflows",
];

/// Built-in CLI (`local`) commands the reference's Skill tool refuses as
/// non-skills, measured the same way; their sentence names a built-in CLI
/// command instead of a UI command.
const CLI_COMMANDS: &[&str] = &[
    "agents",
    "auto-mode-setup",
    "autocompact",
    "checkpoint",
    "clear",
    "compact",
    "context",
    "list-agents",
    "new",
    "output-style",
    "peers",
    "radio",
    "recap",
    "reload-plugins",
    "reload-skills",
    "reset",
    "rewind",
    "stickers",
    "undo",
];

/// The refusal a disable-model-invocation skill earns.
pub fn disabled_sentence(name: &str) -> String {
    format!(
        "Skill {name} cannot be used with Skill tool due to disable-model-invocation. Ask the user to run /{name} themselves \u{2014} it cannot be invoked via the Skill tool. Do not replicate this skill's workflow by other means \u{2014} it is reserved for explicit user invocation."
    )
}

/// The reference's `WNt` non-skill refusal for an exact built-in command
/// name, or `None` when the name is neither a known UI nor built-in CLI
/// command. The caller checks skills first: a skill of the same name wins.
pub fn non_skill_command_sentence(name: &str) -> Option<String> {
    let kind = if UI_COMMANDS.contains(&name) {
        "UI"
    } else if CLI_COMMANDS.contains(&name) {
        "built-in CLI"
    } else {
        return None;
    };
    Some(format!(
        "{name} is a {kind} command, not a skill. Ask the user to run /{name} themselves \u{2014} it cannot be invoked via the Skill tool."
    ))
}

/// The closest candidate name within two edits.
pub fn closest<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut best: Option<(usize, &'a str)> = None;
    for candidate in candidates {
        if candidate == name {
            continue;
        }
        let distance = edit_distance(name, candidate);
        if distance <= 2 && best.is_none_or(|(best, _)| distance < best) {
            best = Some((distance, candidate));
        }
    }
    best.map(|(_, candidate)| candidate)
}

/// The closest known command or built-in skill name within two edits: the
/// names beyond the init-visible list, then the shipped skill names. Callers
/// with a wider registry pass its names to [`closest`] first.
pub fn suggestion(name: &str) -> Option<&'static str> {
    closest(name, SUGGESTION_ONLY.iter().copied().chain(skills().iter().map(|skill| skill.name)))
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0usize; b.len() + 1];
    for (i, left) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, right) in b.iter().enumerate() {
            let cost = usize::from(left != right);
            current[j + 1] = (previous[j] + cost).min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shipped_skill_resolves_by_name() {
        let mut names = std::collections::HashSet::new();
        for skill in skills() {
            assert!(names.insert(skill.name), "duplicate skill name {}", skill.name);
            assert!(
                !skill.body().trim().is_empty(),
                "{} carries a non-empty SKILL.md body",
                skill.name
            );
        }
        assert_eq!(find("forge-handoff").map(|skill| skill.name), Some("forge-handoff"));
        assert!(find("not-a-skill").is_none());
        assert!(!find("forge-handoff").expect("forge-handoff is shipped").disable_model_invocation);
        assert!(!find("forge-wizard").expect("forge-wizard is shipped").disable_model_invocation);
        assert!(
            skills().iter().all(|skill| !skill.disable_model_invocation),
            "the shipped skills declare disable-model-invocation: false"
        );
    }

    #[test]
    fn a_catalogue_entry_reads_its_frontmatter_fields_from_skill_md() {
        let asset = crate::ShippedSkill {
            name: "probe",
            files: &[(
                "SKILL.md",
                "---\nname: probe\nallowed-tools: Read, Bash(git push:*)\ndisable-model-invocation: true\nwhen_to_use: Use for probes\n---\nBody\n",
            )],
        };
        let builtin = builtin_skill(&asset);
        assert_eq!(builtin.allowed_tools, vec!["Read", "Bash(git push:*)"]);
        assert!(builtin.disable_model_invocation);
        assert_eq!(builtin.when_to_use.as_deref(), Some("Use for probes"));
        let plain = crate::ShippedSkill {
            name: "plain",
            files: &[("SKILL.md", "---\nname: plain\ndescription: Plain\n---\nBody\n")],
        };
        let builtin = builtin_skill(&plain);
        assert!(builtin.allowed_tools.is_empty());
        assert!(!builtin.disable_model_invocation);
        assert_eq!(builtin.when_to_use, None);
    }

    #[test]
    fn a_builtin_prompt_substitutes_its_declared_argument_and_strips_frontmatter() {
        let unshipped = BuiltinSkill {
            name: "probe",
            files: &[
                ("SKILL.md", "---\nname: probe\narguments: target\n---\nReview $target now.\n"),
                ("references/note.md", "Note\n"),
            ],
            allowed_tools: Vec::new(),
            disable_model_invocation: false,
            when_to_use: None,
            hooks: None,
        };
        let prompt = file_prompt(
            unshipped.skill_md().expect("SKILL.md"),
            None,
            "src/lib.rs",
            &PromptContext {
                cwd: &std::env::temp_dir(),
                session_id: "session",
                shell_disabled: false,
                runner: None,
            },
        )
        .expect("the prompt composes");
        assert_eq!(prompt, "Review src/lib.rs now.\n");
        assert_eq!(
            unshipped.body(),
            "Review $target now.\n",
            "the body is extracted after the frontmatter"
        );
    }

    #[test]
    fn a_builtin_prompt_for_a_shipped_skill_composes_its_body() {
        let prompt = prompt_for(
            "forge-handoff",
            "",
            &PromptContext {
                cwd: &std::env::temp_dir(),
                session_id: "",
                shell_disabled: false,
                runner: None,
            },
        )
        .expect("forge-handoff is shipped")
        .expect("the prompt composes");
        assert!(prompt.starts_with("# Handoff"), "the frontmatter is stripped: {prompt:.80}");
        assert!(
            prompt_for(
                "not-a-skill",
                "",
                &PromptContext {
                    cwd: &std::env::temp_dir(),
                    session_id: "",
                    shell_disabled: false,
                    runner: None,
                }
            )
            .is_none(),
            "an unknown skill is None"
        );
    }

    #[test]
    fn the_suggestion_pool_matches_the_reference() {
        for (name, expected) in [
            ("x", "cd"),
            ("c", "cd"),
            ("q", "cd"),
            ("zz", "cd"),
            ("skil", "skills"),
            ("nope", "copy"),
        ] {
            assert_eq!(suggestion(name), Some(expected), "{name}");
        }
        assert_eq!(suggestion("forge-handof"), Some("forge-handoff"));
        assert_eq!(suggestion("forge-handoff"), None, "an exact name is no suggestion");
    }

    #[test]
    fn an_exact_builtin_command_answers_its_non_skill_sentence() {
        assert_eq!(
            non_skill_command_sentence("cd"),
            Some(
                "cd is a UI command, not a skill. Ask the user to run /cd themselves \u{2014} it cannot be invoked via the Skill tool."
                    .to_owned()
            )
        );
        assert_eq!(
            non_skill_command_sentence("clear"),
            Some(
                "clear is a built-in CLI command, not a skill. Ask the user to run /clear themselves \u{2014} it cannot be invoked via the Skill tool."
                    .to_owned()
            )
        );
        // A skill name and an unknown name get no built-in-command sentence.
        assert_eq!(non_skill_command_sentence("forge-handoff"), None);
        assert_eq!(non_skill_command_sentence("nope"), None);
        for name in UI_COMMANDS {
            assert!(!CLI_COMMANDS.contains(name), "{name} is in both lists");
        }
    }

    #[test]
    fn the_disabled_sentence_names_the_skill_and_the_user_invocation() {
        assert_eq!(
            disabled_sentence("mine"),
            "Skill mine cannot be used with Skill tool due to disable-model-invocation. Ask the user to run /mine themselves \u{2014} it cannot be invoked via the Skill tool. Do not replicate this skill's workflow by other means \u{2014} it is reserved for explicit user invocation."
        );
    }
}
