//! The always-on conduct prompt names every shipped agent, and every
//! `forge-*` token in it resolves to a shipped agent, a shipped skill or a
//! named special asset: the roster and the catalogue move together.

use forge_agent::session_conduct_prompt_for_testing;
use forge_skills::{shipped_agents, shipped_skills};

/// The same token shape the shipped-surface scanner uses, so a name with
/// an uppercase letter or an underscore arrives whole rather than split
/// into fragments that no longer start with `forge-`.
fn roster_tokens(prompt: &str) -> Vec<&str> {
    let is_token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '/' | '~');
    prompt
        .split(|c: char| !is_token(c))
        .filter(|token| !token.is_empty())
        .map(|token| token.trim_end_matches(':'))
        .collect()
}

fn roster_violations(prompt: &str) -> Vec<String> {
    let mut allowed: Vec<&str> = Vec::new();
    allowed.extend(shipped_agents().iter().map(|agent| agent.name));
    allowed.extend(shipped_skills().iter().map(|skill| skill.name));
    // `shipped_skills()` already lists the special assets (forge-handoff,
    // forge-wizard, forge-review-loop); the four prose compounds name the
    // project rather than an agent type.
    allowed.extend(["forge-driven", "forge-reserved", "forge-sdk", "forge-specific"]);
    let tokens = roster_tokens(prompt);
    let mut violations = Vec::new();
    for agent in shipped_agents() {
        if !tokens.contains(&agent.name) {
            violations.push(format!("the conduct prompt omits '{}'", agent.name));
        }
    }
    for token in tokens {
        let forge_prefixed = token.starts_with("forge-") || token.starts_with("forge_");
        if forge_prefixed && token.len() > "forge-".len() && !allowed.contains(&token) {
            violations.push(format!("conduct prompt names unknown '{token}'"));
        }
    }
    violations
}

#[test]
fn the_conduct_prompt_names_every_shipped_agent_and_no_stale_name() {
    let prompt = session_conduct_prompt_for_testing();
    let violations = roster_violations(prompt);
    assert!(violations.is_empty(), "conduct prompt roster drift: {violations:?}");

    // Synthetic controls: each direction trips on its own and names the
    // exact token it caught.
    let stale = format!("{prompt} forge-no-such-agent");
    assert!(
        roster_violations(&stale)
            .iter()
            .any(|v| v == "conduct prompt names unknown 'forge-no-such-agent'"),
        "a lowercase stale name is reported"
    );
    let mixed_case = format!("{prompt} forge-Code-Reviewer");
    assert!(
        roster_violations(&mixed_case)
            .iter()
            .any(|v| v == "conduct prompt names unknown 'forge-Code-Reviewer'"),
        "a stale name with uppercase letters is reported whole"
    );
    let underscored = format!("{prompt} forge_code_reviewer");
    assert!(
        roster_violations(&underscored)
            .iter()
            .any(|v| v == "conduct prompt names unknown 'forge_code_reviewer'"),
        "a stale name with an underscore is reported whole"
    );
    let missing = prompt.replace("forge-review-judge", "review judge");
    assert!(
        roster_violations(&missing)
            .iter()
            .any(|v| v == "the conduct prompt omits 'forge-review-judge'"),
        "a shipped agent missing from the roster is reported by name"
    );
}
