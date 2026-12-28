//! The model-visible skill listing: the description lines the system prompt
//! carries, with the `skillOverrides` filter, the per-description cap and the
//! character-budget walk.

use std::collections::HashSet;

use super::BuiltinSkill;
use super::frontmatter::{declared_description, derived_description};
use super::js::utf16_len;
use super::overrides::{
    OverrideState, OverrideSubject, SkillOverrides, model_unavailable, override_state,
};

/// The header line above the model-visible skill listing.
pub const SKILL_LISTING_HEADER: &str =
    "The following skills are available for use with the Skill tool:";

/// The default cap on one listing description, in UTF-16 units
/// (`skillListingMaxDescChars`).
pub const DEFAULT_LISTING_DESCRIPTION_CAP: usize = 1536;

/// The default budget fraction of the context window's command capacity
/// (`skillListingBudgetFraction`).
pub const DEFAULT_LISTING_BUDGET_FRACTION: f64 = 0.01;

/// One row of the Skill listing: the entry's registry name, its context
/// payload's display name, its source label, and the rendered
/// `- name: description` line (a bare `- name` when the budget drops the
/// description).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillLine {
    pub name: String,
    pub display_name: String,
    pub source: &'static str,
    pub text: String,
}

/// What the listing renderer reads from the caller's settings and usage
/// store; nothing here reads a file, an environment variable or a clock.
pub struct ListingOptions<'a> {
    /// The `skillOverrides` tiers.
    pub overrides: SkillOverrides<'a>,
    /// `disableBundledSkills`: removes every built-in skill from the listing.
    pub disable_bundled: bool,
    /// The per-description character cap in UTF-16 units.
    pub cap: usize,
    /// The total character budget.
    pub budget: usize,
    /// Names whose descriptions always keep their room under the budget.
    pub fixed: &'static [&'static str],
    /// The usage score for an entry name; a higher score keeps its
    /// description first when the listing is over budget.
    pub usage: Option<&'a dyn Fn(&str) -> f64>,
}

/// `nUe`: the listing's character budget. `env_override` is the caller's
/// parsed `SLASH_COMMAND_TOOL_CHAR_BUDGET` (JS `parseInt`), which wins when
/// non-zero; otherwise `floor(window * divisor * fraction)` with the
/// settings' `skillListingBudgetFraction` (default 0.01), at least 1.
// The window and divisor are context-window token counts, far inside f64's
// exact integer range; the reference computes the same float product.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn listing_budget(
    window: u64,
    divisor: u64,
    fraction: f64,
    env_override: Option<i64>,
) -> usize {
    if let Some(value) = env_override.filter(|value| *value != 0) {
        return usize::try_from(value.max(0)).unwrap_or(usize::MAX);
    }
    let fraction =
        if fraction > 0.0 && fraction <= 1.0 { fraction } else { DEFAULT_LISTING_BUDGET_FRACTION };
    let budget = (window as f64) * (divisor as f64) * fraction;
    (budget.floor().max(1.0)) as usize
}

/// The description the listing carries for one built-in skill: its declared
/// frontmatter description, else the body's first line; a declared
/// `when_to_use` is appended after a spaced hyphen (`DYe`).
pub fn listing_description(skill: &BuiltinSkill) -> String {
    let text = skill.skill_md().unwrap_or("");
    let description =
        declared_description(text).unwrap_or_else(|| derived_description(text, skill.name));
    match &skill.when_to_use {
        Some(when) => format!("{description} - {when}"),
        None => description,
    }
}

/// The description a shipped skill carries in the model-visible listing.
pub fn skill_description(name: &str) -> Option<String> {
    super::find(name).map(listing_description)
}

/// The reference's `wwn` over the built-in catalogue: registry order, the
/// `skillOverrides` filter, the per-description cap and the budget walk.
pub fn skill_listing_lines(
    catalogue: &[BuiltinSkill],
    options: &ListingOptions<'_>,
) -> Vec<SkillLine> {
    let mut entries: Vec<(String, String, String, &'static str)> = Vec::new();
    // `skillOverrides`: `off` and `user-invocable-only` remove the entry from
    // the model listing, `name-only` keeps it as the bare name.
    let mut name_only: HashSet<String> = HashSet::new();
    if !options.disable_bundled {
        for skill in catalogue {
            // A model-disabled skill stays out of the model-visible listing.
            if skill.disable_model_invocation {
                continue;
            }
            let subject = OverrideSubject { name: skill.name, aliases: &[] };
            let state = override_state(&options.overrides, &subject);
            if model_unavailable(state) {
                continue;
            }
            if matches!(state, OverrideState::NameOnly) {
                name_only.insert(skill.name.to_owned());
            }
            entries.push((
                skill.name.to_owned(),
                skill.name.to_owned(),
                listing_description(skill),
                "built-in",
            ));
        }
    }
    let cap = options.cap;
    let full_len =
        |name: &str, description: &str| utf16_len(name) + 4 + utf16_len(description).min(cap);
    let bare_len = |name: &str| utf16_len(name) + 2;
    let separators = entries.len().saturating_sub(1);
    let total: usize =
        entries
            .iter()
            .map(|(name, _, description, _)| {
                if name_only.contains(name) { bare_len(name) } else { full_len(name, description) }
            })
            .sum::<usize>()
            + separators;
    if total > options.budget {
        let usage = |name: &str| options.usage.map_or(0.0, |usage| usage(name));
        // `$Vn`: a bundled prompt entry is fixed, which is the caller's
        // fixed set.
        let is_fixed = |name: &str| options.fixed.contains(&name);
        let fixed: usize = entries
            .iter()
            .map(|(name, _, description, _)| {
                // `Fmt`'s fixed entries keep their room: a fixed entry keeps
                // its whole entry, a forced `name-only` entry only its bare
                // name. The rest are contenders and start bare.
                if !name_only.contains(name) && is_fixed(name) {
                    full_len(name, description)
                } else {
                    bare_len(name)
                }
            })
            .sum::<usize>()
            + separators;
        let mut remaining = i64::try_from(options.budget).unwrap_or(i64::MAX)
            - i64::try_from(fixed).unwrap_or(i64::MAX);
        let mut contenders: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, (name, _, _, _))| !is_fixed(name) && !name_only.contains(name))
            .map(|(index, _)| index)
            .collect();
        contenders.sort_by(|left, right| {
            usage(entries[*right].0.as_str())
                .partial_cmp(&usage(entries[*left].0.as_str()))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for index in contenders {
            let (name, _, description, _) = &entries[index];
            let description_room =
                i64::try_from(full_len(name, description) - bare_len(name)).unwrap_or(i64::MAX);
            if description_room <= remaining {
                remaining -= description_room;
            } else {
                name_only.insert(name.clone());
            }
        }
    }
    let mut lines = Vec::with_capacity(entries.len());
    for (name, display_name, description, source) in entries {
        let text = if name_only.contains(&name) {
            format!("- {name}")
        } else {
            // `NFr`: an over-cap description keeps `cap - 1` UTF-16 units and
            // an ellipsis; at or under the cap it stays whole.
            let capped = if utf16_len(&description) > cap {
                let mut out = String::new();
                let mut kept = 0;
                for character in description.chars() {
                    let size = character.len_utf16();
                    if kept + size > cap.saturating_sub(1) {
                        break;
                    }
                    kept += size;
                    out.push(character);
                }
                out.push('\u{2026}');
                out
            } else {
                description
            };
            format!("- {name}: {capped}")
        };
        lines.push(SkillLine { name, display_name, source, text });
    }
    lines
}

/// The skills block the system prompt carries. No entries means no section
/// at all, as the reference omits the header with them.
pub fn skill_listing_text(catalogue: &[BuiltinSkill], options: &ListingOptions<'_>) -> String {
    let lines = skill_listing_lines(catalogue, options);
    if lines.is_empty() {
        return String::new();
    }
    let body: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    format!("{SKILL_LISTING_HEADER}\n\n{}", body.join("\n"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SKILL_TEXT: &str = "---\nname: probe\ndescription: Alpha description\n---\nBody\n";

    fn catalogue() -> Vec<BuiltinSkill> {
        vec![
            BuiltinSkill::new("alpha", &[("SKILL.md", SKILL_TEXT)]),
            BuiltinSkill::new(
                "beta",
                &[("SKILL.md", "---\nname: beta\ndescription: Beta description\n---\nBody\n")],
            ),
        ]
    }

    fn options<'a>() -> ListingOptions<'a> {
        ListingOptions {
            overrides: SkillOverrides::default(),
            disable_bundled: false,
            cap: DEFAULT_LISTING_DESCRIPTION_CAP,
            budget: 10_000,
            fixed: &[],
            usage: None,
        }
    }

    #[test]
    fn the_listing_text_has_the_header_and_one_line_per_skill() {
        let text = skill_listing_text(&catalogue(), &options());
        assert_eq!(
            text,
            "The following skills are available for use with the Skill tool:\n\n- alpha: Alpha description\n- beta: Beta description"
        );
    }

    #[test]
    fn a_model_disabled_skill_is_left_out_of_the_listing() {
        let catalogue = &[
            BuiltinSkill::new(
                "visible",
                &[(
                    "SKILL.md",
                    "---\nname: visible\ndescription: Visible description\n---\nBody\n",
                )],
            ),
            BuiltinSkill::new(
                "hidden",
                &[(
                    "SKILL.md",
                    "---\nname: hidden\ndescription: Hidden description\ndisable-model-invocation: true\n---\nBody\n",
                )],
            ),
        ];
        let lines = skill_listing_lines(catalogue, &options());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].name, "visible");
        assert_eq!(lines[0].text, "- visible: Visible description");
        assert_eq!(
            skill_listing_text(catalogue, &options()),
            "The following skills are available for use with the Skill tool:\n\n- visible: Visible description"
        );
        // The model-disabled filter sits before `override_state`, so an
        // explicit "on" or "name-only" override cannot bring it back.
        for state in ["on", "name-only"] {
            let merged = json!({"hidden": state});
            let mut listing = options();
            listing.overrides =
                SkillOverrides { merged: Some(&merged), ..SkillOverrides::default() };
            let lines = skill_listing_lines(catalogue, &listing);
            assert_eq!(lines.len(), 1, "hidden stays out under {state}");
            assert_eq!(lines[0].name, "visible");
        }
        let mut listing = options();
        listing.disable_bundled = true;
        assert!(
            skill_listing_lines(catalogue, &listing).is_empty(),
            "the model-disabled skill stays out under disable_bundled"
        );
    }

    #[test]
    fn a_name_only_override_lists_the_bare_name() {
        let merged = json!({"alpha": "name-only"});
        let mut listing = options();
        listing.overrides = SkillOverrides { merged: Some(&merged), ..SkillOverrides::default() };
        let lines = skill_listing_lines(&catalogue(), &listing);
        assert_eq!(lines[0].text, "- alpha");
        assert_eq!(lines[1].text, "- beta: Beta description");
    }

    #[test]
    fn an_off_or_user_invocable_only_override_drops_the_entry() {
        let merged = json!({"alpha": "off", "beta": "user-invocable-only"});
        let mut listing = options();
        listing.overrides = SkillOverrides { merged: Some(&merged), ..SkillOverrides::default() };
        let catalogue = catalogue();
        assert!(skill_listing_lines(&catalogue, &listing).is_empty());
        assert_eq!(skill_listing_text(&catalogue, &listing), "");
    }

    #[test]
    fn disable_bundled_removes_every_skill() {
        let mut listing = options();
        listing.disable_bundled = true;
        assert!(skill_listing_lines(&catalogue(), &listing).is_empty());
    }

    #[test]
    fn a_tight_budget_keeps_fixed_entries_and_drops_the_least_used() {
        let usage = |name: &str| if name == "alpha" { 1.0 } else { 0.0 };
        let mut listing = options();
        listing.fixed = &["beta"];
        listing.usage = Some(&usage);
        // The fixed beta keeps its room; the bare listing is too large for
        // any description beyond it.
        listing.budget = 30;
        let lines = skill_listing_lines(&catalogue(), &listing);
        assert_eq!(lines[0].text, "- alpha");
        assert_eq!(lines[1].text, "- beta: Beta description");
    }

    #[test]
    fn a_description_over_the_cap_is_truncated_with_an_ellipsis() {
        let mut listing = options();
        listing.cap = 10;
        let lines = skill_listing_lines(&catalogue(), &listing);
        assert_eq!(lines[0].text, "- alpha: Alpha des\u{2026}");
    }

    #[test]
    fn a_non_ascii_description_truncates_on_utf16_units() {
        let catalogue = &[BuiltinSkill::new(
            "alpha",
            &[("SKILL.md", "---\nname: alpha\ndescription: ab\u{1f600}cd\n---\nBody\n")],
        )];
        let mut listing = options();
        listing.cap = 5;
        let lines = skill_listing_lines(catalogue, &listing);
        assert_eq!(lines[0].text, "- alpha: ab\u{1f600}\u{2026}");
    }

    #[test]
    fn a_declared_when_to_use_appends_to_the_listing_description() {
        let with_when = BuiltinSkill::new(
            "alpha",
            &[(
                "SKILL.md",
                "---\nname: alpha\ndescription: Alpha description\nwhen_to_use: Use when reviewing a change\n---\nBody\n",
            )],
        );
        assert_eq!(
            listing_description(&with_when),
            "Alpha description - Use when reviewing a change"
        );
        assert_eq!(listing_description(&catalogue()[0]), "Alpha description");
    }

    #[test]
    fn the_budget_walk_orders_contenders_by_usage() {
        let usage = |name: &str| if name == "beta" { 1.0 } else { 0.0 };
        let mut listing = options();
        listing.usage = Some(&usage);
        // The bare listing is 14 units and each description room is 19
        // (alpha) and 18 (beta): 33 fits beta's room first only when the
        // usage comparator runs before registration order.
        listing.budget = 33;
        let lines = skill_listing_lines(&catalogue(), &listing);
        assert_eq!(lines[0].text, "- alpha");
        assert_eq!(lines[1].text, "- beta: Beta description");
    }

    #[test]
    fn a_budget_equal_to_the_listing_keeps_every_description() {
        let mut listing = options();
        // 26 (alpha full) + 24 (beta full) + 1 separator = 51.
        listing.budget = 51;
        let lines = skill_listing_lines(&catalogue(), &listing);
        assert_eq!(lines[0].text, "- alpha: Alpha description");
        assert_eq!(lines[1].text, "- beta: Beta description");
    }

    #[test]
    fn the_listing_budget_prefers_the_override_and_defaults_the_fraction() {
        assert_eq!(listing_budget(200_000, 3, 0.01, None), 6000);
        assert_eq!(listing_budget(200_000, 3, 0.01, Some(42)), 42);
        assert_eq!(listing_budget(200_000, 3, 0.01, Some(0)), 6000);
        assert_eq!(
            listing_budget(200_000, 3, 0.01, Some(-5)),
            0,
            "a negative override clamps to zero"
        );
        assert_eq!(listing_budget(1, 1, 0.01, None), 1, "the budget is at least one");
        assert_eq!(
            listing_budget(200_000, 3, 2.0, None),
            6000,
            "an out-of-range fraction falls back to the default"
        );
    }
}
