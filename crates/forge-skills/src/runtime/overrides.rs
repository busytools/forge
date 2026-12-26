//! `skillOverrides` state resolution over the caller's settings values.
//!
//! The caller passes the `skillOverrides` object from the merged settings
//! document and, when present, from the policy and flag tiers; nothing here
//! reads a settings file.

/// The four states a `skillOverrides` entry assigns, in severity order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverrideState {
    On,
    NameOnly,
    UserInvocableOnly,
    Off,
}

impl OverrideState {
    /// Parses one `skillOverrides` value; an unrecognised spelling behaves as
    /// no override (the reference's severity table has no rank for it, so it
    /// never wins).
    pub fn parse(value: &serde_json::Value) -> Option<Self> {
        match value.as_str()? {
            "on" => Some(Self::On),
            "name-only" => Some(Self::NameOnly),
            "user-invocable-only" => Some(Self::UserInvocableOnly),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    fn severity(self) -> u8 {
        match self {
            Self::On => 0,
            Self::NameOnly => 1,
            Self::UserInvocableOnly => 2,
            Self::Off => 3,
        }
    }
}

/// What the override resolver reads about one registry entry.
pub struct OverrideSubject<'a> {
    /// The registry name.
    pub name: &'a str,
    pub aliases: &'a [String],
}

/// The `skillOverrides` objects the resolver reads: the merged settings
/// document's, then the policy and flag tiers. Exact-name entries fold by
/// precedence (policy, then flag, then merged): the first tier naming the
/// entry replaces the lower values whatever its severity and ends the
/// search. Alias entries from the tiers above the one that committed (every
/// tier when the value came from merged) may only tighten the value.
#[derive(Clone, Copy, Default)]
pub struct SkillOverrides<'a> {
    /// The merged settings' `skillOverrides` value, if present.
    pub merged: Option<&'a serde_json::Value>,
    /// The policy tier's `skillOverrides` value, if present.
    pub policy: Option<&'a serde_json::Value>,
    /// The flag tier's `skillOverrides` value, if present.
    pub flag: Option<&'a serde_json::Value>,
}

/// `Ki`: an own-property lookup that ignores an inherited or malformed value.
fn own_override(overrides: Option<&serde_json::Value>, name: &str) -> Option<OverrideState> {
    overrides?.as_object()?.get(name).and_then(OverrideState::parse)
}

/// The reference's `ywn`: the merged settings' override for the entry, with
/// exact-name policy and flag tier entries folding over it by precedence
/// (policy, then flag, then merged) and ending the search, and alias
/// entries in the tiers above the committing one raising it to a more
/// restrictive value.
pub fn override_state(
    overrides: &SkillOverrides<'_>,
    subject: &OverrideSubject<'_>,
) -> OverrideState {
    let tiers = [overrides.policy, overrides.flag];
    // The first exact-name tier in precedence order supplies the base value
    // and ends the search; tiers below it are not consulted.
    let mut state = None;
    let mut committing = None;
    for (index, tier) in tiers.iter().enumerate() {
        if let Some(outright) = own_override(*tier, subject.name) {
            state = Some(outright);
            committing = Some(index);
            break;
        }
    }
    // Alias entries only tighten, and only from the tiers above the one that
    // committed; with no exact-name tier the merged value is the base and
    // every tier may tighten it.
    let alias_tiers: &[Option<&serde_json::Value>] = match committing {
        Some(0) => &[],
        Some(index) => &tiers[..index],
        None => {
            state = own_override(overrides.merged, subject.name);
            &tiers
        }
    };
    let alias = alias_tiers
        .iter()
        .flat_map(|tier| {
            subject.aliases.iter().filter_map(|name| own_override(*tier, name.as_str()))
        })
        .max_by_key(|state| state.severity());
    if let Some(alias) = alias
        && state.is_none_or(|current| alias.severity() > current.severity())
    {
        state = Some(alias);
    }
    state.unwrap_or(OverrideState::On)
}

/// The reference's `Mj`: a state that keeps the entry out of the model's
/// reach. `name-only` and `on` stay invocable.
pub fn model_unavailable(state: OverrideState) -> bool {
    matches!(state, OverrideState::UserInvocableOnly | OverrideState::Off)
}

/// `WNt`'s override denial sentence. `kill_switch` is whether
/// `disableBundledSkills` applies to this entry; `explicit` is whether a
/// `skillOverrides` entry also names it.
pub fn override_sentence(name: &str, kill_switch: bool, explicit: bool) -> String {
    let reason = if kill_switch {
        if explicit {
            "by the disableBundledSkills setting or CLAUDE_CODE_DISABLE_BUNDLED_SKILLS env var, and by an explicit skillOverrides entry"
        } else {
            "by the disableBundledSkills setting or CLAUDE_CODE_DISABLE_BUNDLED_SKILLS env var"
        }
    } else {
        "in skillOverrides settings"
    };
    format!("Skill {name} is disabled for model invocation {reason}")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_override_sentence_names_the_tier_that_disabled_the_skill() {
        assert_eq!(
            override_sentence("mine", false, true),
            "Skill mine is disabled for model invocation in skillOverrides settings"
        );
        assert_eq!(
            override_sentence("mine", true, false),
            "Skill mine is disabled for model invocation by the disableBundledSkills setting or CLAUDE_CODE_DISABLE_BUNDLED_SKILLS env var"
        );
        assert_eq!(
            override_sentence("mine", true, true),
            "Skill mine is disabled for model invocation by the disableBundledSkills setting or CLAUDE_CODE_DISABLE_BUNDLED_SKILLS env var, and by an explicit skillOverrides entry"
        );
    }

    #[test]
    fn an_override_state_filters_the_model_listing() {
        let merged = json!({
            "off-skill": "off", "only": "user-invocable-only", "named": "name-only"
        });
        let overrides = SkillOverrides { merged: Some(&merged), ..SkillOverrides::default() };
        let subject = |name: &'static str| OverrideSubject { name, aliases: &[] };
        assert_eq!(override_state(&overrides, &subject("off-skill")), OverrideState::Off);
        assert!(model_unavailable(override_state(&overrides, &subject("off-skill"))));
        assert!(model_unavailable(override_state(&overrides, &subject("only"))));
        // `name-only` keeps the entry in the model's reach.
        assert_eq!(override_state(&overrides, &subject("named")), OverrideState::NameOnly);
        assert!(!model_unavailable(override_state(&overrides, &subject("named"))));
    }

    #[test]
    fn a_policy_alias_override_can_tighten_the_merged_state() {
        let merged = json!({"skillOverrides": {"mine": "on"}});
        let policy = json!({"skillOverrides": {"alias": "off"}});
        let overrides = SkillOverrides {
            merged: Some(&merged["skillOverrides"]),
            policy: Some(&policy["skillOverrides"]),
            ..SkillOverrides::default()
        };
        let aliases = vec!["alias".to_owned()];
        let subject = OverrideSubject { name: "mine", aliases: &aliases };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "the more restrictive policy alias wins"
        );
    }

    #[test]
    fn a_tier_naming_the_entry_outright_ends_the_search() {
        let merged = json!({"mine": "off"});
        let flag = json!({"alias": "user-invocable-only"});
        let overrides = SkillOverrides {
            merged: Some(&merged),
            flag: Some(&flag),
            ..SkillOverrides::default()
        };
        let aliases = vec!["alias".to_owned()];
        let subject = OverrideSubject { name: "mine", aliases: &aliases };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "a flag alias cannot loosen the merged off"
        );
    }

    #[test]
    fn an_unrecognised_override_value_never_wins() {
        let merged = json!({"mine": "sideways"});
        let overrides = SkillOverrides { merged: Some(&merged), ..SkillOverrides::default() };
        let subject = OverrideSubject { name: "mine", aliases: &[] };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::On,
            "an unknown spelling is no override"
        );
    }

    #[test]
    fn a_policy_naming_the_entry_outright_applies_its_value() {
        let policy = json!({"mine": "off"});
        let overrides = SkillOverrides { policy: Some(&policy), ..SkillOverrides::default() };
        let subject = OverrideSubject { name: "mine", aliases: &[] };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "an outright policy value applies, not just ending the search"
        );
    }

    #[test]
    fn an_outright_tier_value_replaces_the_lower_value() {
        let subject = OverrideSubject { name: "mine", aliases: &[] };

        let policy = json!({"mine": "off"});
        let overrides = SkillOverrides { policy: Some(&policy), ..SkillOverrides::default() };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "a policy exact-name entry applies over an absent merged value"
        );

        let policy = json!({"mine": "user-invocable-only"});
        let overrides = SkillOverrides { policy: Some(&policy), ..SkillOverrides::default() };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::UserInvocableOnly,
            "a policy exact-name entry applies over an absent merged value"
        );

        let merged = json!({"mine": "off"});
        let policy = json!({"mine": "on"});
        let overrides = SkillOverrides {
            merged: Some(&merged),
            policy: Some(&policy),
            ..SkillOverrides::default()
        };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::On,
            "a looser outright policy value replaces the merged off"
        );

        let merged = json!({"mine": "on"});
        let flag = json!({"mine": "off"});
        let overrides = SkillOverrides {
            merged: Some(&merged),
            flag: Some(&flag),
            ..SkillOverrides::default()
        };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "a stricter outright flag value replaces the merged on"
        );

        let merged = json!({"mine": "off"});
        let flag = json!({"mine": "on"});
        let overrides = SkillOverrides {
            merged: Some(&merged),
            flag: Some(&flag),
            ..SkillOverrides::default()
        };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::On,
            "a looser outright flag value replaces the merged off"
        );

        let flag = json!({"mine": "off"});
        let policy = json!({"mine": "on"});
        let overrides = SkillOverrides {
            policy: Some(&policy),
            flag: Some(&flag),
            ..SkillOverrides::default()
        };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::On,
            "a policy exact-name entry outranks a flag exact-name entry"
        );

        let merged = json!({"mine": "off"});
        let flag = json!({"alias": "user-invocable-only"});
        let overrides = SkillOverrides {
            merged: Some(&merged),
            flag: Some(&flag),
            ..SkillOverrides::default()
        };
        let aliases = vec!["alias".to_owned()];
        let subject = OverrideSubject { name: "mine", aliases: &aliases };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "a looser alias entry does not override a stricter merged value"
        );
    }

    #[test]
    fn a_flag_alias_can_tighten_the_merged_state() {
        let merged = json!({"mine": "name-only"});
        let flag = json!({"alias": "off"});
        let overrides = SkillOverrides {
            merged: Some(&merged),
            flag: Some(&flag),
            ..SkillOverrides::default()
        };
        let aliases = vec!["alias".to_owned()];
        let subject = OverrideSubject { name: "mine", aliases: &aliases };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "the more restrictive flag alias wins"
        );
    }

    #[test]
    fn a_flag_exact_name_must_not_undo_a_higher_policy_alias() {
        let merged = json!({"mine": "on"});
        let policy = json!({"alias": "off"});
        let flag = json!({"mine": "on"});
        let overrides =
            SkillOverrides { merged: Some(&merged), policy: Some(&policy), flag: Some(&flag) };
        let aliases = vec!["alias".to_owned()];
        let subject = OverrideSubject { name: "mine", aliases: &aliases };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "the policy alias still tightens the flag exact-name value"
        );
    }

    #[test]
    fn a_flag_exact_name_must_not_undo_a_higher_policy_alias_over_an_absent_merged() {
        let policy = json!({"alias": "off"});
        let flag = json!({"mine": "on"});
        let overrides = SkillOverrides { merged: None, policy: Some(&policy), flag: Some(&flag) };
        let aliases = vec!["alias".to_owned()];
        let subject = OverrideSubject { name: "mine", aliases: &aliases };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::Off,
            "the policy alias still tightens the flag exact-name value"
        );
    }

    #[test]
    fn a_policy_alias_applies_when_the_merged_state_is_absent() {
        let policy = json!({"alias": "name-only"});
        let overrides = SkillOverrides { policy: Some(&policy), ..SkillOverrides::default() };
        let aliases = vec!["alias".to_owned()];
        let subject = OverrideSubject { name: "mine", aliases: &aliases };
        assert_eq!(
            override_state(&overrides, &subject),
            OverrideState::NameOnly,
            "an absent merged state merges the policy alias"
        );
    }
}
