//! The built-in skill slash-command rows the init frame and `/` completion
//! emit, derived from the shipped skill catalogue.

use super::BuiltinSkill;
use super::frontmatter::{Typed, declared_description, derived_description};
use super::js::js_trim;

/// One built-in skill slash-command row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillCommandRow {
    pub name: &'static str,
    pub description: String,
    pub argument_hint: String,
    pub aliases: &'static [&'static str],
}

/// Slash-command aliases for shipped skills: the reference's `proactive`
/// alias follows `/loop` onto its merged forge skill. The port appends its
/// own port-only rows (code-review with its `review` alias) after these.
const SKILL_ALIASES: &[(&str, &[&str])] = &[("forge-loop", &["proactive"])];

/// The slash-command rows for every shipped skill, in catalogue order.
pub fn skill_command_rows() -> Vec<SkillCommandRow> {
    skill_command_rows_for(super::skills())
}

/// The slash-command rows for a given catalogue.
pub fn skill_command_rows_for(catalogue: &[BuiltinSkill]) -> Vec<SkillCommandRow> {
    catalogue
        .iter()
        .map(|skill| {
            let text = skill.skill_md().unwrap_or("");
            let description =
                declared_description(text).unwrap_or_else(|| derived_description(text, skill.name));
            SkillCommandRow {
                name: skill.name,
                description,
                argument_hint: declared_argument_hint(text),
                aliases: aliases_for(skill.name),
            }
        })
        .collect()
}

fn aliases_for(name: &str) -> &'static [&'static str] {
    SKILL_ALIASES.iter().find(|(skill, _)| *skill == name).map_or(&[], |(_, aliases)| *aliases)
}

/// The frontmatter `argument-hint`, with the kebab spelling preferred and
/// `argument_hint` as its fallback.
fn declared_argument_hint(text: &str) -> String {
    let hint = match super::frontmatter::typed_frontmatter(text, "argument-hint") {
        Typed::Str(value) => value,
        other => match other {
            Typed::Null => match super::frontmatter::typed_frontmatter(text, "argument_hint") {
                Typed::Str(value) => value,
                _ => String::new(),
            },
            _ => String::new(),
        },
    };
    js_trim(&hint).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOP_HINT: &str = "[interval] [prompt]";
    const LOOP_TEXT: &str = "---\nname: forge-loop\ndescription: Run something on an interval\nargument-hint: \"[interval] [prompt]\"\n---\nBody\n";
    const CATALOGUE: &[BuiltinSkill] = &[
        BuiltinSkill {
            name: "forge-loop",
            files: &[("SKILL.md", LOOP_TEXT)],
            allowed_tools: Vec::new(),
            disable_model_invocation: false,
            when_to_use: None,
            hooks: None,
        },
        BuiltinSkill {
            name: "forge-tool",
            files: &[(
                "SKILL.md",
                "---\nname: forge-tool\nargument_hint: \"<target>\"\n---\nTool body\n",
            )],
            allowed_tools: Vec::new(),
            disable_model_invocation: false,
            when_to_use: None,
            hooks: None,
        },
    ];

    #[test]
    fn rows_carry_name_description_hint_and_aliases() {
        let rows = skill_command_rows_for(CATALOGUE);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "forge-loop");
        assert_eq!(rows[0].description, "Run something on an interval");
        assert_eq!(rows[0].argument_hint, LOOP_HINT);
        assert_eq!(rows[0].aliases, &["proactive"]);
        assert_eq!(rows[1].name, "forge-tool");
        assert_eq!(
            rows[1].description, "Tool body",
            "a skill with no declared description derives it from the body"
        );
        assert_eq!(rows[1].argument_hint, "<target>");
        assert!(rows[1].aliases.is_empty());
    }

    #[test]
    fn the_forge_set_emits_one_row_per_shipped_skill() {
        let rows = skill_command_rows();
        assert_eq!(rows.len(), super::super::skills().len());
        let handoff =
            rows.iter().find(|row| row.name == "forge-handoff").expect("forge-handoff is shipped");
        assert!(!handoff.argument_hint.is_empty(), "forge-handoff declares an argument hint");
        assert!(!handoff.description.is_empty());
    }

    #[test]
    fn the_shipped_forge_loop_row_carries_its_proactive_alias() {
        let rows = skill_command_rows();
        let loop_row = rows.iter().find(|row| row.name == "forge-loop").expect("forge-loop");
        assert_eq!(loop_row.aliases, &["proactive"]);
    }

    #[test]
    fn row_descriptions_omit_the_when_to_use_suffix() {
        let skill = BuiltinSkill::new(
            "with-when",
            &[(
                "SKILL.md",
                "---\nname: with-when\ndescription: Alpha description\nwhen_to_use: Use when reviewing a change\n---\nBody\n",
            )],
        );
        let rows = skill_command_rows_for(std::slice::from_ref(&skill));
        assert_eq!(rows[0].description, "Alpha description");
        assert!(!rows[0].description.contains(" - Use when"), "{}", rows[0].description);
        assert_eq!(
            crate::runtime::listing_description(&skill),
            "Alpha description - Use when reviewing a change"
        );
    }
}
