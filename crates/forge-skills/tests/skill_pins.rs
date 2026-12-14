//! The shipped skills, pinned: every asset's content, every neighbour it
//! names, and the surface rules a fresh install relies on.
//!
//! These read the assets through the crate's public tables, so a change that
//! dropped an asset or reworded a pinned clause fails here.

use std::path::Path;

use forge_skills::{
    DEFAULT_ORCHESTRATOR_CHARTER, HANDOFF_SKILL, ShippedSkill, shipped_agents, shipped_skills,
};

// The helpers below run outside a `#[test]` body, where clippy's in-tests
// exemption does not reach, so they answer `Option` and each test names what
// it expected to find.

/// One shipped skill by name.
fn skill_named(name: &str) -> Option<&'static ShippedSkill> {
    shipped_skills().iter().find(|skill| skill.name == name)
}

/// The `SKILL.md` body of one shipped skill.
fn body(name: &str) -> Option<&'static str> {
    skill_named(name)?
        .files
        .iter()
        .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
}

/// One named file of one shipped skill.
fn skill_file(name: &str, file: &str) -> Option<&'static str> {
    skill_named(name)?
        .files
        .iter()
        .find_map(|(shipped, contents)| (*shipped == file).then_some(*contents))
}

/// **The wizard is a skill, not a stub.** Its two files are real, its
/// frontmatter names the directory it installs under, and it keeps every
/// part this cut merged in: the terminal protocol, the browser step, the
/// credentials order, the stage-state file and the handoff pointer.
#[test]
fn the_wizard_asset_is_whole() {
    let wizard = body("forge-wizard").expect("forge-wizard ships SKILL.md");
    let template =
        skill_file("forge-wizard", "template.sh").expect("the wizard ships its template");
    assert!(wizard.len() > 1_000, "the skill is a document, not a placeholder");
    assert!(template.len() > 1_000, "the template carries the library");
    let name = wizard
        .lines()
        .find_map(|line| line.strip_prefix("name:"))
        .map(str::trim)
        .expect("the skill declares its name");
    assert_eq!(name, "forge-wizard");
    // **Pinned on the words, not the wrap**: the file is prose, and a
    // clause that happens to straddle a line is still the same promise.
    let flat = wizard.split_whitespace().collect::<Vec<_>>().join(" ");
    for (clause, why) in [
        ("terminal__open", "the seat's own terminal"),
        ("terminal__hand_off", "the human-only hand-off"),
        ("`terminal__read` and `terminal__write` are refused", "the blind window"),
        ("browser_navigate", "the seat's browser"),
        ("browser_hand_off", "the tab hand-off"),
        ("`open_url` in the script is the fallback", "the no-browser fallback"),
        ("`settings__get`", "credentials: settings first"),
        (
            "when it is a stored credential and your tool list carries the vault family",
            "the \
              vault is conditional on the family",
        ),
        (
            "If the family was withheld from this session, ask your orchestrator",
            "the withheld family",
        ),
        ("If forge has no `[vault]` configured", "the unconfigured vault"),
        ("`ask_secret` in the terminal", "then hidden entry"),
        ("Never ask for a secret in chat", "no secret in chat"),
        ("never embedded in the script", "a found value is not written into the script"),
        ("The answer is a path, never a value", "the vault answers paths, not values"),
        ("never open, cat or print the file yourself", "the never-read-the-file rule"),
        ("`vault__fill`", "the in-place typing path"),
        ("`gh variable`", "the CI destination set"),
        ("`wizards/<slug>.md`", "the stage file a handoff resumes"),
        ("a thread in its own `threads/<label>.md`", "the seat rule in the opening"),
        ("a thread keeps it in its own `threads/<label>.md`", "the seat rule"),
        ("if confirm \"Delete the old webhook?\"", "the confirm idiom"),
        ("the `forge-handoff` skill's", "the handoff pointer, not a copy of it"),
        ("never invent UI steps", "the no-invented-UI boundary"),
    ] {
        let clause = clause.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains(&clause), "the wizard skill drops '{clause}' ({why})");
    }
    assert!(
        template.contains("Wizard library") && template.contains("STAGES"),
        "the template keeps its library and its authoring marker",
    );
    assert!(
        template.contains("The agent runs this in the seat's own terminal"),
        "the template's header tells the same story as the skill",
    );
}

/// **The shipped skills ship to every install, so they name only what a
/// fresh install has.** A user-scope skill, a plugin, a slash command or
/// a path in one machine's home resolves to nothing there.
#[test]
fn the_shipped_skills_assume_no_local_environment() {
    let mut surfaces: Vec<(&str, &str)> = vec![(
        "forge-wizard template",
        skill_file("forge-wizard", "template.sh").expect("the wizard ships its template"),
    )];
    for skill in shipped_skills() {
        for (_, contents) in skill.files {
            surfaces.push((skill.name, *contents));
        }
    }
    for (skill, text) in surfaces {
        for (token, why) in [
            ("~/.claude", "a path in one machine's home"),
            ("superpowers", "a plugin, absent on a fresh install"),
            ("pr-review-loop", "a user-scope skill, absent on a fresh install"),
            ("dev-stack", "a project skill, absent on a fresh install"),
            ("commit-commands", "a plugin, absent on a fresh install"),
            ("`/audit-claude`", "a user-scope command, absent on a fresh install"),
            ("unslop", "a user-scope skill, absent on a fresh install"),
        ] {
            assert!(!text.contains(token), "{skill} names '{token}' ({why})");
        }
    }
}

/// **The board sweep leaves a hand-over wait alone.** A thread's hand-over
/// wait carries no question and is held to the cut's merge or close: the
/// row is completed at the merge, or canceled with the close's verdict.
/// A sweep that answered every orchestrator wait would complete the row
/// early; the sweep states the carve-out and reports the held waits. Its
/// first read is the whole board, so the waiting rows it settles are in
/// hand.
#[test]
fn the_board_sweep_skill_holds_a_hand_over_wait() {
    let body = body("forge-board-sweep").expect("the board sweep ships SKILL.md");
    for clause in [
        "except a hand-over wait (a `kind: orchestrator` wait with no question)",
        "leave it waiting; report it held",
        "complete the row at the cut's merge, or cancel it with the close's verdict",
        "a completed row with no children and no epic above it is deleted then",
        "hand-over waits held",
        "Re-surface every unparked, unsnoozed user ask at each sweep until it is answered, \
         withdrawn, parked or snoozed",
        "Advance every unparked dependency or resource wait - move its blocker or resource, or \
         say why it stays",
        "waits advanced",
    ] {
        assert!(
            body.contains(clause),
            "the board sweep does not carry the hand-over carve-out ({clause}): {body}",
        );
    }
    assert!(
        body.contains("Settle every unparked, unsnoozed user wait through one door:"),
        "the sweep settles every unparked, unsnoozed user wait through one door: {body}",
    );
    assert!(
        body.contains(
            "List the board with tasks__list - the default read carries pending, \
             in-progress, waiting and failed rows"
        ),
        "the sweep's first read carries the waiting rows: {body}",
    );
}

/// The `forge-*` compounds the shipped-surface guard allows, because they
/// name the project rather than an agent type. **Every skill asset that
/// ships in the tree is a `forge-*` name too** - the three pre-existing
/// bodies and the ninety-two assets the portfolio registers - and a
/// shipped skill may name its neighbours; a skill token is not an agent
/// type, so the surface guard allows the set.
const GUIDANCE_COMPOUNDS: [&str; 99] = [
    "forge-driven",
    "forge-reserved",
    "forge-sdk",
    "forge-specific",
    "forge-handoff",
    "forge-wizard",
    "forge-review-loop",
    "forge-router",
    "forge-orchestrate",
    "forge-thread",
    "forge-build",
    "forge-review",
    "forge-cut-brief",
    "forge-thread-lifecycle",
    "forge-board-sweep",
    "forge-peer-handoff",
    "forge-incident-triage",
    "forge-spec",
    "forge-plan-audit",
    "forge-anchor",
    "forge-land",
    "forge-accessibility",
    "forge-api-review",
    "forge-architecture-review",
    "forge-authentication-patterns",
    "forge-banner",
    "forge-blast-radius",
    "forge-brainstorming",
    "forge-brand",
    "forge-bug-review",
    "forge-code-refinement",
    "forge-content-sanitization",
    "forge-damage-control",
    "forge-dataviz",
    "forge-decision-journal",
    "forge-design-direction",
    "forge-design-review",
    "forge-design-system",
    "forge-dispatching-parallel-agents",
    "forge-document-conversion",
    "forge-drawing-first",
    "forge-error-patterns",
    "forge-escalation-governance",
    "forge-evaluation-framework",
    "forge-executing-plans",
    "forge-finishing-a-development-branch",
    "forge-friction-detector",
    "forge-git-platform",
    "forge-harden",
    "forge-hook-authoring",
    "forge-hook-scope-guide",
    "forge-hooks-eval",
    "forge-loop-optimization",
    "forge-makefile-review",
    "forge-markdown-formatting",
    "forge-math-review",
    "forge-metacognitive-self-mod",
    "forge-methodology-curator",
    "forge-modular-skills",
    "forge-mutation-testing",
    "forge-performance-review",
    "forge-plugin-review",
    "forge-progressive-loading",
    "forge-pytest-config",
    "forge-quota-management",
    "forge-receiving-code-review",
    "forge-requesting-code-review",
    "forge-risk-classification",
    "forge-rules-eval",
    "forge-rust-review",
    "forge-safety-critical-patterns",
    "forge-sem-integration",
    "forge-service-registry",
    "forge-session-diagnosis",
    "forge-shell-review",
    "forge-skill-authoring",
    "forge-skill-graph-audit",
    "forge-skill-portfolio-review",
    "forge-skills-eval",
    "forge-slides",
    "forge-stewardship",
    "forge-storage-templates",
    "forge-subagent-driven-development",
    "forge-subagent-testing",
    "forge-supply-chain-advisory",
    "forge-systematic-debugging",
    "forge-test-driven-development",
    "forge-test-review",
    "forge-testing-quality-standards",
    "forge-tiered-audit",
    "forge-touch-and-mobile",
    "forge-ui-build",
    "forge-unified-review",
    "forge-usage-logging",
    "forge-using-git-worktrees",
    "forge-utility",
    "forge-ux-review",
    "forge-verification-before-completion",
    "forge-writing-plans",
];

/// The commands forge ships, so a slash reference to one is not foreign.
const SHIPPED_COMMANDS: [&str; 95] = [
    "forge-handoff",
    "forge-wizard",
    "forge-review-loop",
    "forge-router",
    "forge-orchestrate",
    "forge-thread",
    "forge-build",
    "forge-review",
    "forge-cut-brief",
    "forge-thread-lifecycle",
    "forge-board-sweep",
    "forge-peer-handoff",
    "forge-incident-triage",
    "forge-spec",
    "forge-plan-audit",
    "forge-anchor",
    "forge-land",
    "forge-brainstorming",
    "forge-writing-plans",
    "forge-executing-plans",
    "forge-subagent-driven-development",
    "forge-dispatching-parallel-agents",
    "forge-test-driven-development",
    "forge-systematic-debugging",
    "forge-verification-before-completion",
    "forge-requesting-code-review",
    "forge-receiving-code-review",
    "forge-using-git-worktrees",
    "forge-finishing-a-development-branch",
    "forge-session-diagnosis",
    "forge-skill-authoring",
    "forge-api-review",
    "forge-architecture-review",
    "forge-blast-radius",
    "forge-bug-review",
    "forge-code-refinement",
    "forge-harden",
    "forge-makefile-review",
    "forge-math-review",
    "forge-performance-review",
    "forge-rust-review",
    "forge-safety-critical-patterns",
    "forge-shell-review",
    "forge-test-review",
    "forge-tiered-audit",
    "forge-unified-review",
    "forge-risk-classification",
    "forge-evaluation-framework",
    "forge-supply-chain-advisory",
    "forge-content-sanitization",
    "forge-damage-control",
    "forge-decision-journal",
    "forge-markdown-formatting",
    "forge-progressive-loading",
    "forge-error-patterns",
    "forge-testing-quality-standards",
    "forge-skills-eval",
    "forge-subagent-testing",
    "forge-skill-graph-audit",
    "forge-methodology-curator",
    "forge-modular-skills",
    "forge-design-direction",
    "forge-design-system",
    "forge-ui-build",
    "forge-ux-review",
    "forge-accessibility",
    "forge-touch-and-mobile",
    "forge-drawing-first",
    "forge-design-review",
    "forge-dataviz",
    "forge-mutation-testing",
    "forge-skill-portfolio-review",
    "forge-authentication-patterns",
    "forge-document-conversion",
    "forge-git-platform",
    "forge-loop-optimization",
    "forge-pytest-config",
    "forge-quota-management",
    "forge-sem-integration",
    "forge-service-registry",
    "forge-stewardship",
    "forge-storage-templates",
    "forge-usage-logging",
    "forge-utility",
    "forge-escalation-governance",
    "forge-friction-detector",
    "forge-hook-authoring",
    "forge-hook-scope-guide",
    "forge-hooks-eval",
    "forge-metacognitive-self-mod",
    "forge-plugin-review",
    "forge-rules-eval",
    "forge-brand",
    "forge-slides",
    "forge-banner",
];

/// The first path segments a shipped skill may name. Without these a
/// `/tmp` in prose reads as a slash command.
const PATH_ROOTS: [&str; 17] = [
    "tmp", "var", "etc", "usr", "opt", "home", "private", "dev", "proc", "sys", "run", "mnt",
    "srv", "bin", "sbin", "root", "nix",
];

/// Ordinary words the study found in user-scope skill directories. They
/// are banned only where they read as a skill reference, so a skill may
/// still say "read the CI logs".
const ORDINARY_SKILL_WORDS: [&str; 3] = ["logs", "observability", "deep-dive"];

/// What a shipped surface may not name: an agent type the catalogue does
/// not ship, a user-scope plugin or skill (by name, by a `plugin:skill`
/// token or by a foreign `/command` token), or a personal detail from one
/// machine. The token shapes are checked generically so a name this list
/// has never heard of still fails.
/// A token keeps the characters a name, a plugin id or a path is spelled
/// with, so `pensive:code-reviewer` arrives whole.
fn surface_tokens(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '/' | '~')))
        .filter(|token| !token.is_empty())
        .collect()
}

fn shipped_surface_violations(text: &str) -> Vec<String> {
    let mut violations = Vec::new();
    let shipped: Vec<&str> = shipped_agents().iter().map(|agent| agent.name).collect();
    let tokens = surface_tokens(text);
    for token in &tokens {
        // A trailing colon introduces a clause (`forge-land: merge on
        // your press`); the name before it is still the name.
        let token = token.trim_end_matches(':');
        if token.starts_with("forge-")
            && token.len() > "forge-".len()
            && !shipped.contains(&token)
            && !GUIDANCE_COMPOUNDS.contains(&token)
        {
            violations.push(format!("names '{token}', which is not a shipped agent"));
        }
    }
    // **A trailing colon ends a label or a namespace; the name before it
    // is still the name.** Without the trim, `superpowers:` would pass a
    // token-based check that the old contains-based one caught.
    for (name, why) in [
        ("pr-review-loop", "the retired user-scope command"),
        ("superpowers", "a user-scope plugin"),
        ("pensive", "a user-scope plugin"),
        ("pr-review-toolkit", "a user-scope plugin"),
        ("ui-ux-pro-max", "a user-scope plugin"),
        ("claude-night-market", "a user-scope plugin"),
        ("commit-commands", "a user-scope plugin"),
        ("dev-stack", "a project skill"),
        ("audit-claude", "a user-scope command"),
        ("unslop", "a user-scope skill"),
    ] {
        if tokens.iter().any(|token| token.trim_end_matches(':') == name) {
            violations.push(format!("names '{name}' ({why})"));
        }
    }
    for word in ORDINARY_SKILL_WORDS {
        for shape in [format!("skills/{word}"), format!("`{word}` skill")] {
            if text.contains(&shape) {
                violations.push(format!("names the user-scope skill '{word}' ({shape})"));
            }
        }
    }
    let name_part = |part: &str| {
        !part.is_empty()
            && part.chars().any(|c| c.is_ascii_lowercase())
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
    };
    for token in &tokens {
        if let Some((plugin, skill)) = token.split_once(':')
            && name_part(plugin)
            && name_part(skill)
        {
            violations.push(format!("names the plugin-shaped token '{token}'"));
        }
        if let Some(command) = token.strip_prefix('/')
            && name_part(command)
            && !SHIPPED_COMMANDS.contains(&command)
            && !PATH_ROOTS.contains(&command)
        {
            violations.push(format!("names the command-shaped token '{token}'"));
        }
    }
    for (pattern, why) in [
        ("~/.claude", "a path in one machine's home"),
        ("/Users/", "a path in one machine's home"),
        ("Ved", "one person's name"),
    ] {
        if text.contains(pattern) {
            violations.push(format!("names '{pattern}' ({why})"));
        }
    }
    violations
}

/// **The review-loop skill ships to every install, so CI must catch a
/// roster or environment mistake there without a live dispatch.** Every
/// `forge-*` token is a shipped agent type, and no user-scope plugin,
/// command or personal detail appears. The synthetic control trips each
/// rule once before the clean answer is believed.
#[test]
fn the_review_loop_skill_names_only_shipped_agents_and_no_local_environment() {
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    assert!(
        review_loop.starts_with("---\nname: forge-review-loop\n"),
        "the compiled-in asset is the forge-review-loop skill, not an empty string",
    );
    let violations = shipped_surface_violations(review_loop);
    assert!(
        violations.is_empty(),
        "the review-loop skill breaks the shipped-surface rules: {violations:?}",
    );

    // The plugin and command names are deliberately absent from the
    // named list: only the shape checks can catch them.
    let bad = "Review with pr-review-loop and Ved at /Users/x; \
               other-market:some-reviewer and /some-command; forge-not-an-agent.";
    let mut caught = shipped_surface_violations(bad);
    caught.sort();
    let mut expected = [
        "names 'forge-not-an-agent', which is not a shipped agent",
        "names 'pr-review-loop' (the retired user-scope command)",
        "names the plugin-shaped token 'other-market:some-reviewer'",
        "names the command-shaped token '/some-command'",
        "names '/Users/' (a path in one machine's home)",
        "names 'Ved' (one person's name)",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<String>>();
    expected.sort();
    assert_eq!(
        caught, expected,
        "the control trips each rule exactly once (agent, name, plugin shape, \
         command shape, home path, personal name)",
    );
}

/// **The guard is a shipped-surface rule, not a review-loop rule.** Every
/// skill forge installs must pass it, so a path (`/tmp`), a shipped
/// command (`/handoff`) or the ordinary word `logs` in prose cannot be
/// what the check calls a violation.
#[test]
fn every_shipped_skill_passes_the_shipped_surface_rules() {
    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            let violations = shipped_surface_violations(contents);
            assert!(
                violations.is_empty(),
                "{}/{} breaks the shipped-surface rules: {violations:?}",
                skill.name,
                file,
            );
        }
    }
}

/// The three skills whose bodies predate the asset contract, and the
/// tests that own each: `forge-handoff` is pinned by the judgment-prompt
/// tests, `forge-wizard` whole by `the_wizard_asset_is_whole`, and
/// `forge-review-loop` clause by clause by the review-loop tests. The
/// contract below covers the ninety-two registered assets.
const PRE_EXISTING_SKILLS: [&str; 3] = ["forge-handoff", "forge-wizard", "forge-review-loop"];

/// The user-scope skill names a shipped asset may not carry, bare or
/// namespaced. A `forge-` compound is the portfolio's own translated
/// name, not a reference to one of these.
const BANNED_USER_SCOPE_NAMES: [&str; 17] = [
    "brainstorming",
    "grilling",
    "writing-plans",
    "test-driven-development",
    "systematic-debugging",
    "using-git-worktrees",
    "subagent-driven-development",
    "dispatching-parallel-agents",
    "verification-before-completion",
    "requesting-code-review",
    "receiving-code-review",
    "mutation-testing",
    "auto-memory",
    "codebase-design",
    "diagnosing-bugs",
    "unslop",
    "writing-for-agents",
];

/// The user-scope skill references in `text` as `(the name, the token)`
/// pairs. A `forge-` compound is the portfolio's own translated name,
/// not a reference to one of these, so it is skipped before matching.
fn banned_user_scope_references(text: &str) -> Vec<(&'static str, String)> {
    let mut references = Vec::new();
    for token in surface_tokens(text) {
        if token.starts_with("forge-") {
            continue;
        }
        let bare = token.trim_start_matches('/');
        for banned in BANNED_USER_SCOPE_NAMES {
            let bare_name = bare == banned
                || bare
                    .strip_suffix(banned)
                    .is_some_and(|prefix| prefix.ends_with(':') || prefix.ends_with('/'));
            if bare_name {
                references.push((banned, token.to_owned()));
            }
        }
    }
    references
}

/// **A new asset is a skill the model has to choose by its frontmatter
/// and its neighbours.** The `name:` equals the directory, the
/// description is non-empty and carries its own `Not for` clause, the
/// body states a `Not for ` line and a `Board:` line, and it names no
/// user-scope skill, plugin or URL.
#[test]
fn every_new_shipped_skill_has_a_description_and_neighbours() {
    let mut checked = 0;
    for skill in shipped_skills() {
        if PRE_EXISTING_SKILLS.contains(&skill.name) {
            continue;
        }
        checked += 1;
        let body = skill
            .files
            .iter()
            .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
            .expect("every shipped skill carries SKILL.md");
        let frontmatter = body
            .strip_prefix("---\n")
            .and_then(|rest| rest.find("\n---").map(|end| &rest[..end]))
            .expect("a closed frontmatter block");
        let name = frontmatter
            .lines()
            .find_map(|line| line.strip_prefix("name: "))
            .expect("a frontmatter name");
        assert_eq!(name.trim(), skill.name, "{} names itself in the frontmatter", skill.name);
        let description = frontmatter
            .lines()
            .find_map(|line| line.strip_prefix("description: "))
            .expect("a frontmatter description");
        let description = description.trim().trim_matches('"').trim();
        assert!(!description.is_empty(), "{} carries a description", skill.name);
        assert!(
            description.contains("Not for "),
            "{}'s description carries its Not-for clause",
            skill.name,
        );
        assert!(
            body.lines().any(|line| line.starts_with("Not for ")),
            "{}'s body carries a plain 'Not for ' line",
            skill.name,
        );
        assert!(
            body.lines().any(|line| line.starts_with("Board:")),
            "{}'s body carries a Board: line",
            skill.name,
        );
        assert!(
            surface_tokens(body)
                .iter()
                .any(|token| token.starts_with("forge-") && token.len() > "forge-".len()),
            "{} names at least one forge neighbour",
            skill.name,
        );
        assert!(
            !body.contains("http://") && !body.contains("https://"),
            "{} carries no URL",
            skill.name,
        );
        let references = banned_user_scope_references(body);
        assert!(references.is_empty(), "{} names a user-scope skill: {references:?}", skill.name);
    }
    assert_eq!(checked, 92, "the ninety-two registered assets are all checked");
}

/// The skill assets that ship in the source tree: the fourteen core
/// assets this cut registers and the authored portfolio the next batch
/// installs. A neighbour may name either.
fn skill_asset_names() -> std::io::Result<Vec<String>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/skills");
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Ok(name) = entry.file_name().into_string()
        {
            names.push(name);
        }
    }
    Ok(names)
}

/// The `forge-*` tokens in `text` that resolve to neither a skill nor an
/// agent.
fn unresolved_forge_tokens(text: &str, skills: &[String], agents: &[&str]) -> Vec<String> {
    surface_tokens(text)
        .into_iter()
        // A trailing colon introduces a clause; the name before it is
        // still the name.
        .map(|token| token.trim_end_matches(':'))
        .filter(|token| token.starts_with("forge-") && token.len() > "forge-".len())
        .filter(|token| {
            !skills.iter().any(|skill| skill.as_str() == *token) && !agents.contains(token)
        })
        .map(str::to_owned)
        .collect()
}

/// **A neighbour a shipped skill names must exist.** Across all
/// ninety-five shipped assets, every `forge-*` token resolves to a
/// shipped skill, a skill asset in the tree, or a shipped agent; a
/// typo'd neighbour is otherwise invisible until a session reaches for
/// it. The control proves the rule can fire.
#[test]
fn every_skill_neighbour_resolves() {
    let mut skills: Vec<String> =
        shipped_skills().iter().map(|skill| skill.name.to_owned()).collect();
    skills.extend(skill_asset_names().expect("the skill asset directory"));
    let agents: Vec<&str> = shipped_agents().iter().map(|agent| agent.name).collect();
    let mut dangling = Vec::new();
    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            for token in unresolved_forge_tokens(contents, &skills, &agents) {
                dangling.push(format!("{}/{} names '{token}'", skill.name, file));
            }
        }
    }
    assert!(
        dangling.is_empty(),
        "a shipped skill names a neighbour that does not resolve: {dangling:?}",
    );

    let control = format!("{HANDOFF_SKILL}\nSee forge-not-a-skill.\n");
    assert_eq!(
        unresolved_forge_tokens(&control, &skills, &agents),
        vec!["forge-not-a-skill".to_owned()],
        "an unresolved neighbour is caught",
    );
}

/// **The workflow composition is checked statically, with no live
/// dispatch and no CLI.** Every `forge-*` token the five composition
/// assets name resolves to a shipped skill or agent; a directed graph
/// from those five over every skill body reaches all ninety-five
/// shipped skills; and no shipped asset names a user-scope skill. Both
/// controls trip before the clean answer is believed: a name no asset
/// defines fails resolution, and removing every mention of one leaf
/// from the composed bodies leaves that leaf unreachable.
#[test]
fn every_workflow_named_skill_exists_and_every_shipped_skill_is_reachable() {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};

    /// The skills reachable from the five composition assets: the
    /// composition assets point to every skill they name, and each
    /// reached skill points to every skill its own body names. Agents
    /// are leaves and end a walk.
    fn reachable_from_composition<S: AsRef<str>>(
        bodies: &BTreeMap<&str, S>,
        skills: &[String],
        roots: &[&str],
    ) -> BTreeSet<String> {
        let mut reached: BTreeSet<String> = roots.iter().map(|root| (*root).to_owned()).collect();
        let mut queue: VecDeque<String> = roots.iter().map(|root| (*root).to_owned()).collect();
        while let Some(name) = queue.pop_front() {
            let Some(body) = bodies.get(name.as_str()) else {
                continue;
            };
            for token in surface_tokens(body.as_ref()) {
                let token = token.trim_end_matches(':');
                if skills.iter().any(|skill| skill.as_str() == token)
                    && reached.insert(token.to_owned())
                {
                    queue.push_back(token.to_owned());
                }
            }
        }
        reached
    }

    const COMPOSITION: [&str; 5] =
        ["forge-router", "forge-orchestrate", "forge-thread", "forge-build", "forge-review"];
    let skills: Vec<String> = shipped_skills().iter().map(|skill| skill.name.to_owned()).collect();
    let agents: Vec<&str> = shipped_agents().iter().map(|agent| agent.name).collect();
    let bodies: BTreeMap<&str, &str> = shipped_skills()
        .iter()
        .map(|skill| {
            let body = skill
                .files
                .iter()
                .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
                .expect("every shipped skill carries SKILL.md");
            (skill.name, body)
        })
        .collect();

    for composition in COMPOSITION {
        let body = bodies.get(composition).copied().expect("a composition asset");
        let dangling = unresolved_forge_tokens(body, &skills, &agents);
        assert!(
            dangling.is_empty(),
            "{composition} names tokens that resolve to no skill or agent: {dangling:?}",
        );
    }

    let reached = reachable_from_composition(&bodies, &skills, &COMPOSITION);
    let unreached: Vec<&str> =
        skills.iter().map(String::as_str).filter(|skill| !reached.contains(*skill)).collect();
    assert!(
        unreached.is_empty(),
        "the workflow composition never reaches these shipped skills: {unreached:?}",
    );

    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            let references = banned_user_scope_references(contents);
            assert!(
                references.is_empty(),
                "{}/{} names a user-scope skill: {references:?}",
                skill.name,
                file,
            );
        }
    }

    // Control one: a name no asset defines fails the resolver.
    let mut fake = bodies["forge-router"].to_owned();
    fake.push_str("\nSee forge-not-a-skill.\n");
    assert_eq!(
        unresolved_forge_tokens(&fake, &skills, &agents),
        vec!["forge-not-a-skill".to_owned()],
        "a token that resolves to no skill or agent is caught",
    );

    // Control two: removing every mention of one leaf from the composed
    // bodies leaves that leaf unreachable.
    let leaf = "forge-brand";
    let without: BTreeMap<&str, String> =
        bodies.iter().map(|(name, body)| (*name, body.replace(leaf, "the asset"))).collect();
    let reached = reachable_from_composition(&without, &skills, &COMPOSITION);
    assert!(!reached.contains(leaf), "removing every mention of {leaf} leaves it unreachable");
}

/// The review loop runs before the push: the reviewed head is a local
/// commit, reviewers read it from the shared object database, and the
/// push comes after convergence - exactly the reviewed SHA, under the
/// project's push policy, with a change after it making the head
/// unreviewed. Pinned so a revert to the pushed-branch order fails here.
#[test]
fn the_review_loop_skill_reviews_before_the_push() {
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    for (clause, why) in [
        (
            "A thread runs this loop on its own cut before hand-over. The orchestrator runs \
             only the anchor track",
            "the loop's moment is the thread's own cut before hand-over",
        ),
        (
            "Reviewers read the local head from the shared object database (`git show \
             <sha>:<path>`)",
            "reviewers read the local head",
        ),
        (
            "read with `gh pr view <n> --json headRefOid,baseRefOid,headRefName` in the \
             repo the PR lives in (`gh -R <repo>`), and both are fetched into that \
             repository (`git -C <repo> fetch`)",
            "the gh read carries the head branch, in the repo the PR lives in",
        ),
        (
            "its base is `git merge-base <head> origin/HEAD`, else `git merge-base <head> \
             @{upstream}`, else HEAD~1 - the thread records the verdict's rung, since \
             HEAD~1 turns a multi-commit cut into a one-commit diff and the size gate reads \
             that diff - and the reviewed diff is `git diff <base>...<head>`. `origin/HEAD` \
             is the project's integration branch as the project states it; where it \
             declares another, the orchestrator uses that branch, and a PR in hand names \
             its `baseRefOid`. The commands run in the thread's worktree for a \
             thread-authored cut, the orchestrator's own checkout for an orchestrator-authored \
             one, and any checkout of the repo the PR lives in for a PR in hand",
            "the thread names the rung that fired; the commands' checkout is scoped",
        ),
        ("Nothing is pushed while the loop runs", "the universal order is stated"),
        (
            "where it carries a push-and-merge override - an explicit override the user \
             recorded in the project's CLAUDE.md or its project memory that lets the \
             orchestrator push and merge without a per-action ask - the reviewed SHA is \
             pushed exactly",
            "the push-and-merge class is named, defined and carries the reviewed SHA",
        ),
        (
            "where it carries none, the cut stays local: the orchestrator puts the reviewed \
             head and its evidence to the user - the cut's board row, or the look door where \
             the cut has one - and the push waits on that answer",
            "the no-override class puts the reviewed head to the user",
        ),
        (
            "for a feature cut that answer is the one its `verify: user` look takes - the \
             look is a gate, and one user answer clears it and the push together",
            "the look stays a gate, one user answer clearing it and the push",
        ),
        ("For a cut not yet pushed:", "the push-policy split is scoped to a cut not yet pushed"),
        (
            "For a PR already in hand, the PR exists and the reviewed SHA is its head, \
             either way; with an override the forge-anchor leaf pushes the reviewed head \
             and the clean step updates its body, never opens one, and without one the \
             user's word gates the merge, not a push; a refusal closes the cut",
            "the PR and its head hold either way, the forge-anchor leaf pushes under an \
             override",
        ),
        (
            "CI at the reviewed head is the verify step, under the project's push policy",
            "the Verify section is written under the policy",
        ),
        (
            "then the forge-anchor leaf pushes exactly the reviewed SHA and opens the PR \
             with its body from a file recording that SHA, and the checks are read at that \
             SHA",
            "the override class pushes the reviewed SHA and reads CI at it",
        ),
        (
            "For a PR already in hand: the PR exists and the reviewed SHA is its head; \
             with an override the forge-anchor leaf pushes the reviewed head - including \
             fix commits - to the PR's head branch (`git -C <repo> push origin \
             <sha>:refs/heads/<headRefName>`), the clean step updates its body, never opens \
             one, and the checks are read at that SHA; without one the user's word gates \
             the merge, not a push; a refusal closes the cut",
            "the Verify section carries the PR-in-hand split and its refusal",
        ),
        (
            "The orchestrator pushes exactly the reviewed SHA under the project's push \
             policy, reads CI at that SHA, anchors the result, puts the deferred findings \
             to the user and prepares the merge the user presses",
            "the fix owner hands over and the orchestrator pushes under the policy",
        ),
        (
            "For a cut not yet pushed, under the project's push policy, the forge-anchor \
             leaf pushes exactly that SHA (`git -C <repo> push origin \
             <sha>:refs/heads/<branch>`) and opens the PR (`gh -R` names the repo, or the \
             cwd where the checkout is); for a PR already in hand, the forge-anchor leaf \
             pushes the reviewed head - including fix commits - to its `headRefName` \
             (`git -C <repo> push origin <sha>:refs/heads/<headRefName>`), updates the body, \
             never opens one; a working-tree diff is never pushed, so its WIP commit stays \
             local",
            "the Rounds close carries the three cut classes",
        ),
        (
            "where it carries none, the loop ends clean at the local head and the push, the \
             PR and CI wait for the user's review or word - the orchestrator puts the \
             reviewed head and its evidence to the user, the cut's board row or the look door \
             where the cut has one, and for a feature cut that answer is the one its \
             `verify: user` look takes - the look is a gate, and one user answer clears \
             it and the push together",
            "the Verify section states the no-override class and its user round",
        ),
        (
            "The merge condition also carries the project's merge policy as its own docs \
             state it (its CLAUDE.md, project memory, or README)",
            "the merge policy names project memory, where forge's override lives",
        ),
        (
            "the issue, a commit message or the draft PR body file asserts a verifiable \
             claim",
            "the claims lens sources the pre-push inputs",
        ),
        (
            "Find the acceptance criteria from the issue or spec text, the draft PR body \
             file's link, or the branch name",
            "the acceptance criteria are sourced pre-push",
        ),
        (
            "the verifiable claims of the issue, the spec, the commit messages and the \
             draft PR body file",
            "the spec axis names the pre-push claim sources",
        ),
        (
            "the cap block goes on the cut's row now, and on the PR body when one exists",
            "the cap block lands on the row now, the PR body once it exists",
        ),
        (
            "no changed head is pushed without a new read",
            "a changed head needs a new read before it is pushed",
        ),
        (
            "a commit after the read makes that head unreviewed",
            "a commit after the read, not a push, makes the head unreviewed",
        ),
        (
            "Merge only on a head that has been reviewed and whose gates are green, and \
             only after asserting the PR head equals the reviewed SHA with CI green at it",
            "the merge asserts the PR head equals the reviewed SHA",
        ),
        (
            "The push carries exactly the reviewed SHA, so the approval stays anchored to \
             the commit it read",
            "the reviewed-SHA invariant is stated",
        ),
        (
            "Anything that changes after the push makes that head unreviewed, and the loop \
             re-runs before merge",
            "a change after the push re-runs the loop",
        ),
        (
            "The thread lives until the PR that carries the reviewed head merges, or the \
             cut closes",
            "one endpoint: the carrying PR's merge or the cut's close",
        ),
        (
            "The thread reproduces every finding its reviewers file, naming the file and \
             line, the defect, the failure scenario and the fix direction, at every severity \
             and nit",
            "the thread reproduces its reviewers' findings",
        ),
        (
            "For a thread-authored cut with no PR yet, the branch is the one the thread \
             reported - by default its `worktree-<label>`, confirmed in the report; an \
             orchestrator-authored branch is the orchestrator's own; for a PR already in \
             hand, the branch is its `headRefName`",
            "the branch default is scoped by authorship and by a PR in hand",
        ),
        (
            "The ledger lives on the cut's task row - the board row the orchestrator mints \
             for the cut",
            "the ledger's row is named, not defined by itself",
        ),
        (
            "The presentation is a short block written on the cut's row now, and in the PR \
             body or draft body file when one exists",
            "the cap block lands on the row now, the PR body once it exists",
        ),
        (
            "the user's explicit acceptance is recorded in the cut's row now and in the PR \
             body or draft body file when one exists",
            "an accepted risk lands on the row now, the PR body once it exists",
        ),
        (
            "(`git -C <repo> push origin <sha>:refs/heads/<branch>`)",
            "the push names its repo and its branch",
        ),
        (
            "(`gh -R` names the repo, or the cwd where the checkout is)",
            "the PR opens from the repo and cwd it names",
        ),
        (
            "contested with the anchor quoted; the judge rules it, and if the judge cannot \
             rule, the orchestrator decides",
            "the thread fixes; the judge rules a dispute, the orchestrator an unrulable one",
        ),
    ] {
        assert!(
            review_loop.contains(clause),
            "the forge-review-loop skill does not state the review-before-push order \
             ({why}): {clause}",
        );
    }
    for retired in [
        "Reviewers read the pushed branch",
        "pushes to the PR head branch",
        "no push follows that read without a new read",
        "a push after the read makes that head unreviewed",
        "a public repo with outside maintainers is the clear case",
        "`git merge-base HEAD @{upstream}`",
    ] {
        assert!(
            !review_loop.contains(retired),
            "the retired pushed-branch order must not come back: {retired}",
        );
    }
    assert!(
        !review_loop.contains("(forge does)"),
        "the skill never asserts a project's override as present",
    );
    assert!(
        !review_loop.contains("never the runner's HEAD"),
        "the base claim drops the contradiction with its own fallback",
    );
}

/// The 2026-12-05 sweep promoted the dispatch provenance rules: a
/// subagent inherits the thread's cwd and its shell cwd resets between
/// Bash calls, so every command must carry the repo itself; a report
/// without its repo and head is not a review, and an empty return is
/// UNRUN rather than clean.
#[test]
fn the_review_loop_skill_pins_each_dispatch_to_its_repo() {
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    for (clause, why) in [
        (
            "every dispatch names the absolute repo path, and every command carries it - \
             `git -C <repo>`, `gh -R <repo>`, absolute paths to Read and Grep",
            "the durable repo pin",
        ),
        (
            "a subagent inherits the thread's working directory and its shell cwd resets \
             between Bash calls, so an opening `cd <absolute repo path>` is a convenience \
             that pins only the first call",
            "why a one-time cd is not enough",
        ),
        (
            "A report counts only if it names the repo it read, the head SHA and the \
             commands it ran",
            "the provenance line",
        ),
        (
            "a return that reports no findings without naming the repo is UNRUN, not a \
             clean pass",
            "an empty or blind return is not a clean pass",
        ),
        ("an empty return is UNRUN, never \"no findings\"", "the UNRUN wording"),
        (
            "UNRUN is an axis that did not review - it returned nothing, timed out or \
             errored - and is the state the rounds record as **not run**",
            "UNRUN is defined in the skill's own vocabulary",
        ),
    ] {
        assert!(review_loop.contains(clause), "the review-loop skill drops '{clause}' ({why})");
    }
}

/// **The loop's own prose is not an issue.** A finding about the draft PR
/// body, the commit message or the close is settled by rewording that
/// text; filing it would put the loop's own draft on the tracker as a
/// defect in the cut.
#[test]
fn the_review_loop_skill_settles_its_own_prose() {
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    for (clause, why) in [
        (
            "A finding about the draft PR body, the commit message or the close - text the \
             loop itself authors - is settled by rewording that text",
            "the artifacts the rule covers and the settlement",
        ),
        ("it is never filed as an issue", "the disposition"),
        ("The body is not the cut", "why the out-of-scope bucket does not apply"),
    ] {
        assert!(review_loop.contains(clause), "the review-loop skill drops '{clause}' ({why})");
    }
}

/// **The review stage's axis table defers to the selection tables.** A
/// review-only thread reads forge-review, so its Rust row must not
/// restate the full family over forge-review-loop's under-50 shortcut.
#[test]
fn the_review_skill_defers_the_rust_axis_selection() {
    assert!(
        body("forge-review")
            .expect("the review skill ships SKILL.md")
            .contains("Rust crate: the family's selected axes"),
        "the review skill's Rust row overrides the selection tables",
    );
}

/// **An orchestrator-authored cut is fixed by a spawned thread.** The
/// fix owner is the thread that built the cut, and with no such thread
/// the orchestrator opens one; an Agent subagent is never the fix owner.
#[test]
fn the_review_loop_skill_names_the_orchestrator_fix_owner() {
    assert!(
        body("forge-review-loop").expect("the review loop ships SKILL.md").contains(
            "An orchestrator-authored cut's fix owner is a thread spawned with \
             `agents__spawn`, never an `Agent` subagent",
        ),
        "the review-loop skill does not name the orchestrator's fix-owner thread",
    );
}

/// **The review loop dispatches the axes the selection named.** The
/// Dispatch section must not restate the family as the set to run.
#[test]
fn the_review_loop_skill_dispatches_the_selected_axes() {
    assert!(
        body("forge-review-loop")
            .expect("the review loop ships SKILL.md")
            .contains("Dispatch the family's selected axes in parallel"),
        "the review-loop skill's dispatch no longer defers to the selection",
    );
}

/// **Every subagent dispatch runs backgrounded.** A foreground dispatch
/// holds the caller's turn open and queues every message sent to it, so
/// the six skills whose text tells a session to fan subagents out carry
/// the parameter and the never-foreground rule at the moment of
/// dispatch, beside the always-on block. Their own threshold and
/// dispatch-list duties are pinned by the skills' tests, not here.
#[test]
fn the_dispatch_skills_run_every_subagent_backgrounded() {
    let clause = "Every subagent dispatch runs backgrounded (`run_in_background: true`), \
                  never foreground, even when the next step waits on the result: a foreground \
                  dispatch keeps your turn open and queues every message sent to you until the \
                  subagent returns, while a backgrounded one leaves your turn free and its \
                  completion notification brings the result";
    for name in [
        "forge-review-loop",
        "forge-dispatching-parallel-agents",
        "forge-subagent-driven-development",
        "forge-build",
        "forge-thread",
        "forge-unified-review",
    ] {
        let text = body(name).expect("the dispatch skill ships SKILL.md");
        assert!(text.contains(clause), "the {name} skill drops the backgrounded dispatch rule");
    }
}

/// **The anchor track is a bounded look, not a round.** It reads the
/// reviewed SHA once, checks the ledger closed and the deferred list
/// accounted for, and rules the merge ready - the orchestrator's half of
/// the loop, which the thread never runs.
#[test]
fn the_review_skill_carries_the_anchor_track() {
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    assert!(review_loop.contains("## Anchor track"), "the anchor track has its own section");
    for (clause, why) in [
        ("Read the diff once", "the look is one read of the reviewed SHA"),
        ("the deferred list", "the deferred list is part of the anchor"),
        (
            "The orchestrator runs only the anchor track, on the reviewed head the thread \
             hands over",
            "the anchor track is the orchestrator's half",
        ),
    ] {
        assert!(
            review_loop.contains(clause),
            "the forge-review-loop skill drops '{clause}' ({why})",
        );
    }
}

/// **A new head after a look does not start another round.** It gets the
/// orchestrator's fresh bounded read in both surfaces, so an anchor that
/// finds a fix does not quietly re-open the adversarial loop.
#[test]
fn the_anchor_finding_does_not_start_a_round() {
    assert!(
        body("forge-review-loop")
            .expect("the review loop ships SKILL.md")
            .contains("the new head gets the fresh bounded read, never another round"),
        "the review skill's anchor finding starts no round",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER
            .contains("gets the orchestrator's fresh bounded read, not a new round"),
        "the charter's anchor finding starts no round",
    );
}

/// #3395: the orchestrator workflow's own boundary line names the two
/// delegation seams, with the live-service scope and the seat's own
/// carve-outs, on both of its surfaces; its supervision step routes the
/// substantive audits to threads rather than running them inline, and the
/// design review stays the cut's thread's.
#[test]
fn the_orchestrator_skill_delegates_live_mutations_and_evaluation() {
    let skill = body("forge-orchestrate").expect("the orchestrator skill ships SKILL.md");
    let rule = "a live service mutation, however small, or any substantive research, \
                evaluation or planning is thread work too";
    assert!(
        skill.contains(rule),
        "the orchestrator skill drops the live-mutation and evaluation seams: {skill}",
    );
    assert_eq!(
        skill.matches(rule).count(),
        2,
        "the rule rides both the description and the body: {skill}",
    );
    for clause in [
        "a quick bounded lookup, the anchor, a reviewer ruling, and this seat's own board, \
         cron, plan and handoff writes stay with it",
        "triage incidents with forge-incident-triage while the triage stays quick - anything \
         bigger becomes a debug thread in the same turn",
        "open a thread that runs forge-tiered-audit",
        "open a diagnosis thread that runs forge-session-diagnosis",
        "when forge-skill-portfolio-review's monthly cron fires, open a thread that runs \
         forge-skill-portfolio-review",
        "the cut's thread runs forge-design-review",
    ] {
        assert!(
            skill.contains(clause),
            "the orchestrator skill keeps a substantive evaluation inline: {clause}",
        );
    }
    assert!(
        body("forge-design-review")
            .expect("the design review skill ships SKILL.md")
            .contains("when a UI cut reaches its anchor review - the cut's thread runs it"),
        "the design review names the cut's thread, not the orchestrator, as its runner",
    );
}

/// **A shipped skill body stays a procedure a session can hold.** The
/// bound applies to every asset forge installs, so a skill that grows
/// past it is split rather than shipped.
#[test]
fn every_shipped_skill_body_is_under_500_lines() {
    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            assert!(
                contents.lines().count() < 500,
                "{}/{} is {} lines, past the 500-line bound",
                skill.name,
                file,
                contents.lines().count(),
            );
        }
    }
}

/// A trailing colon ends a label or a namespace; the name before it is
/// still the name.
#[test]
fn a_user_scope_name_with_a_trailing_colon_is_caught() {
    let caught = shipped_surface_violations("Load superpowers: then continue.");
    assert!(
        caught.iter().any(|violation| violation.contains("'superpowers'")),
        "a trailing colon does not launder the name: {caught:?}",
    );
}

/// **The narrowed matcher can be shown to fire, and the compound
/// allowance to hold.** A rule whose positive case no test can reach is a
/// rule a later edit deletes with every test still green.
#[test]
fn an_ordinary_word_skill_reference_is_caught_and_a_compound_is_not() {
    for text in ["see skills/logs", "the `observability` skill"] {
        let caught = shipped_surface_violations(text);
        assert!(
            !caught.is_empty(),
            "a skill reference made of an ordinary word is still a reference: {text:?}",
        );
    }
    for compound in ["forge-sdk", "forge-driven", "forge-reserved", "forge-specific"] {
        let caught = shipped_surface_violations(compound);
        assert!(
            caught.is_empty(),
            "an allowlisted forge compound is not a plugin: {compound:?} -> {caught:?}",
        );
    }
}

/// **Every fix runs the full chain, and the plan is approved by the user
/// in the thread before it builds.** The lite track is gone - a fix's
/// reproduction is the brainstorm input and its failing test is the
/// spec's first criterion - and Step 4 puts the plan to the user and
/// takes their approval in this thread, not the orchestrator's.
#[test]
fn the_thread_skill_gates_the_plan_approval_and_fixes_run_the_full_chain() {
    let thread = body("forge-thread").expect("the thread skill ships SKILL.md");
    for clause in [
        "put the plan to the user and take their approval in this thread before Step 5",
        "Every fix runs the full track: the reproduction is the brainstorm input and the \
         failing test is the spec's first criterion",
        "writes: the audit result, the user's plan approval and the plan link",
        "and the skills you ran, one line per stage, naming any stage you skipped",
        "a spec or plan you write for review is placed under a configured project \
         `document_roots` entry by absolute path and handed off by you",
        "other material may come from your own tree",
    ] {
        assert!(thread.contains(clause), "the thread skill drops '{clause}'");
    }
    assert!(
        !thread.contains("the lite track (a small fix"),
        "the lite track must not come back: {thread}",
    );
}

/// **No shipped skill offers a lite track.** `forge-thread` no longer has
/// one, but `forge-router` is the classifier every session runs first and
/// it must route a fix to the full track too - a track named in any other
/// skill would resurrect the skip this cut removed.
#[test]
fn no_shipped_skill_offers_a_lite_track() {
    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            let lower = contents.to_lowercase();
            assert!(
                !lower.contains("lite track") && !lower.contains("lite-track"),
                "{}/{} still names a lite track",
                skill.name,
                file,
            );
        }
    }
    let router = body("forge-router").expect("the router skill ships SKILL.md");
    assert!(
        router.contains(
            "forge-thread -> forge-brainstorming on the full track (every fix included) and \
             on the spec/research track"
        ),
        "the router routes every fix to the full track: {router}",
    );
}
