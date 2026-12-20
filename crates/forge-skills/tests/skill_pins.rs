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

/// One shipped skill's frontmatter `description:` line, trimmed.
fn description(name: &str) -> Option<&'static str> {
    let text = body(name)?;
    let frontmatter = text.strip_prefix("---\n")?.split("\n---").next()?;
    frontmatter.lines().find_map(|line| line.strip_prefix("description: ")).map(str::trim)
}

/// The prose of one skill body's `## <step>` section, trimmed.
fn step_section<'a>(body: &'a str, step: &str) -> Option<&'a str> {
    let marker = format!("## {step}\n");
    let start = body.find(&marker)? + marker.len();
    let rest = &body[start..];
    let end = rest.find("\n## ").unwrap_or(rest.len());
    Some(rest[..end].trim())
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
        "Advance every unparked dependency or resource wait - move its blocker or blockers or its \
         resource, or say why it stays",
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

/// **The board sweep's Thread caller rule.** A thread may advance its own
/// row's waits through the sweep by messaging the orchestrator; it acts
/// only on rows it owns, never attests a user look, never closes an epic,
/// and stops at the Thread caller rule while the orchestrator runs the
/// full sweep.
#[test]
fn the_board_sweep_skill_holds_a_thread_to_its_own_rows() {
    let body = body("forge-board-sweep").expect("the board sweep ships SKILL.md");
    for clause in [
        "Threads also use it to advance their own row's waits by messaging the orchestrator.",
        "## Thread caller",
        "acts only on rows it owns",
        "never attests a user look",
        "never closes an epic",
        "The orchestrator runs the full sweep",
        "Steps 2, 4 and 5 below are the orchestrator's sweep; a thread stops at this rule.",
    ] {
        assert!(
            body.contains(clause),
            "the board sweep drops the Thread caller rule ({clause}): {body}",
        );
    }
}

/// The `forge-*` compounds the shipped-surface guard allows, because they
/// name the project rather than an agent type. **Every skill asset that
/// ships in the tree is a `forge-*` name too** - the three pre-existing
/// bodies and the ninety-eight assets the portfolio registers - and a
/// shipped skill may name its neighbours; a skill token is not an agent
/// type, so the surface guard allows the set.
const GUIDANCE_COMPOUNDS: [&str; 105] = [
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
    "forge-api-review",
    "forge-architecture-review",
    "forge-blast-radius",
    "forge-bug-review",
    "forge-code-refinement",
    "forge-harden",
    "forge-tiered-audit",
    "forge-unified-review",
    "forge-risk-classification",
    "forge-evaluation-framework",
    "forge-supply-chain-advisory",
    "forge-content-sanitization",
    "forge-damage-control",
    "forge-decision-journal",
    "forge-markdown-formatting",
    "forge-error-patterns",
    "forge-design-direction",
    "forge-design-system",
    "forge-ui-build",
    "forge-ux-review",
    "forge-accessibility",
    "forge-touch-and-mobile",
    "forge-drawing-first",
    "forge-dataviz",
    "forge-mutation-testing",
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
    "forge-hook-authoring",
    "forge-hook-scope-guide",
    "forge-hooks-eval",
    "forge-plugin-review",
    "forge-rules-eval",
    "forge-brand",
    "forge-slides",
    "forge-banner",
    "forge-animate",
    "forge-animate-expo",
    "forge-choreograph",
    "forge-gestures",
    "forge-interrupt-ui",
    "forge-animation-performance",
    "forge-apple-design",
    "forge-design-eng",
    "forge-mobile-native",
    "forge-break-ui",
    "forge-fix-layout-shift",
    "forge-improve-animations",
    "forge-review-animations",
    "forge-remove-animations",
    "forge-find-animation-opportunities",
    "forge-learn-taste",
    "forge-ui-research",
    "forge-prototype",
    "forge-pick-ui-library",
    "forge-write-swift",
    "forge-docx",
    "forge-pdf",
    "forge-pptx",
    "forge-xlsx",
    "forge-test-cleanup",
];

/// The commands forge ships, so a slash reference to one is not foreign.
const SHIPPED_COMMANDS: [&str; 101] = [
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
    "forge-api-review",
    "forge-architecture-review",
    "forge-blast-radius",
    "forge-bug-review",
    "forge-code-refinement",
    "forge-harden",
    "forge-tiered-audit",
    "forge-unified-review",
    "forge-risk-classification",
    "forge-evaluation-framework",
    "forge-supply-chain-advisory",
    "forge-content-sanitization",
    "forge-damage-control",
    "forge-decision-journal",
    "forge-markdown-formatting",
    "forge-error-patterns",
    "forge-design-direction",
    "forge-design-system",
    "forge-ui-build",
    "forge-ux-review",
    "forge-accessibility",
    "forge-touch-and-mobile",
    "forge-drawing-first",
    "forge-dataviz",
    "forge-mutation-testing",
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
    "forge-hook-authoring",
    "forge-hook-scope-guide",
    "forge-hooks-eval",
    "forge-plugin-review",
    "forge-rules-eval",
    "forge-brand",
    "forge-slides",
    "forge-banner",
    "forge-animate",
    "forge-animate-expo",
    "forge-choreograph",
    "forge-gestures",
    "forge-interrupt-ui",
    "forge-animation-performance",
    "forge-apple-design",
    "forge-design-eng",
    "forge-mobile-native",
    "forge-break-ui",
    "forge-fix-layout-shift",
    "forge-improve-animations",
    "forge-review-animations",
    "forge-remove-animations",
    "forge-find-animation-opportunities",
    "forge-learn-taste",
    "forge-ui-research",
    "forge-prototype",
    "forge-pick-ui-library",
    "forge-write-swift",
    "forge-docx",
    "forge-pdf",
    "forge-pptx",
    "forge-xlsx",
    "forge-test-cleanup",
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

/// One shipped agent's content by name.
fn agent_contents(name: &str) -> Option<&'static str> {
    shipped_agents().iter().find_map(|agent| (agent.name == name).then_some(agent.contents))
}

/// The text with fenced code blocks and inline code spans removed. The
/// plugin-shaped and slash-command guards deliberately read prose
/// outside fenced blocks and inline code, an accepted deviation recorded
/// in spec G2's review round 1: the technical upstream examples that
/// motivated it are CSS pseudo-selectors like `button:active`, XML
/// prefixes like `w:r`, closing tags, and relative paths like
/// `../out.docx`.
fn prose_without_code(text: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut rest = line;
        let mut in_code = false;
        while let Some(pos) = rest.find('`') {
            if !in_code {
                out.push_str(&rest[..pos]);
            }
            in_code = !in_code;
            rest = &rest[pos + 1..];
        }
        // Text after the last closing backtick is prose; when the line
        // ends inside a span, the unclosed remainder is prose too.
        out.push_str(rest);
        out.push('\n');
    }
    out
}

/// The personal, local-environment and banned user-scope references in
/// `text`: the named offenders, the ordinary-word skill shapes, and the
/// home-path and personal-name patterns. Run over every shipped file,
/// prose or code.
fn personal_or_banned_violations(text: &str) -> Vec<String> {
    let mut violations = Vec::new();
    let tokens = surface_tokens(text);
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
    let name_part = |part: &str| {
        !part.is_empty()
            && part.chars().any(|c| c.is_ascii_lowercase())
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
    };
    let prose = prose_without_code(text);
    for token in surface_tokens(&prose) {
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
    violations.extend(personal_or_banned_violations(text));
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

/// A prose or shell asset the shipped-surface prose rules speak to: a
/// markdown file or a shell script. Code and data assets (`.py`, `.js`,
/// `.xsd`, `.xml`) are upstream code and schema data whose tokens and
/// lengths are not prose, so the token guard and the 500-line bound do
/// not apply to them; the no-local-environment check still covers every
/// shipped file.
fn has_extension(file: &str, extension: &str) -> bool {
    Path::new(file)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
}

fn is_prose_asset(file: &str) -> bool {
    has_extension(file, "md") || has_extension(file, "sh")
}

fn is_markdown_asset(file: &str) -> bool {
    has_extension(file, "md")
}

/// The fail-closed extension allowlist for shipped skill files: prose,
/// shell and the upstream code and schema data the Office skills carry.
/// Any other extension is rejected until it is added here deliberately.
fn allowed_shipped_extension(file: &str) -> bool {
    ["md", "sh", "py", "js", "xsd", "xml"].iter().any(|ext| has_extension(file, ext))
}

/// Whether `value` is one non-empty path component naming no parent or
/// hidden entry.
fn safe_single_component(value: &str) -> bool {
    !value.is_empty()
        && !value.contains('/')
        && value != "."
        && value != ".."
        && !value.starts_with('.')
}

/// **The guard is a shipped-surface rule, not a review-loop rule.** Every
/// skill forge installs must pass it, so a path (`/tmp`), a shipped
/// command (`/handoff`) or the ordinary word `logs` in prose cannot be
/// what the check calls a violation. The personal, local-environment and
/// banned-name checks run over every shipped file, including code and
/// schema data; the token and prose guards run over prose assets only.
#[test]
fn every_shipped_skill_passes_the_shipped_surface_rules() {
    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            let personal = personal_or_banned_violations(contents);
            assert!(
                personal.is_empty(),
                "{}/{} breaks the personal or banned-surface rules: {personal:?}",
                skill.name,
                file,
            );
            if !is_prose_asset(file) {
                continue;
            }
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

/// **The extension allowlist fails closed.** Every shipped file name ends
/// in an allowed extension, and a control proves the helper rejects
/// `.txt` and `.html` names.
#[test]
fn every_shipped_skill_file_has_an_allowed_extension() {
    assert!(!allowed_shipped_extension("notes.txt"), "a .txt file is rejected");
    assert!(!allowed_shipped_extension("page.html"), "an .html file is rejected");
    assert!(!allowed_shipped_extension("README"), "an extensionless file is rejected");
    assert!(allowed_shipped_extension("SKILL.MD"), "the extension check is case-insensitive");
    for skill in shipped_skills() {
        for (file, _) in skill.files {
            assert!(
                allowed_shipped_extension(file),
                "{}/{} has an extension outside the fail-closed allowlist \
                 (md, sh, py, js, xsd, xml)",
                skill.name,
                file,
            );
        }
    }
}

/// **Every shipped agent definition passes the shipped-surface rules and
/// installs as one safe markdown file.** The content carries no personal or
/// banned user-scope reference and no upstream attribution; the file name
/// is one safe component with an allowed extension. Controls trip each
/// helper before the clean answer is believed.
#[test]
fn every_shipped_agent_passes_the_surface_rules_and_installs_safely() {
    assert!(
        personal_or_banned_violations("built for Ved at /Users/x")
            .iter()
            .any(|violation| violation.contains("'Ved'")),
        "the personal guard catches a personal name",
    );
    assert!(
        banned_user_scope_references("Load superpowers:brainstorming.")
            .iter()
            .any(|(name, _)| *name == "brainstorming"),
        "the user-scope guard catches a namespaced user-scope skill",
    );
    for bad in ["../escape.md", ".hidden.md", "nested/file.md", "", "..", "."] {
        assert!(!safe_single_component(bad), "'{bad}' is not a safe single component");
    }
    assert!(safe_single_component("forge-design-reviewer.md"));
    assert_eq!(shipped_agents().len(), 30, "the thirty shipped agents are all checked");
    for agent in shipped_agents() {
        let personal = personal_or_banned_violations(agent.contents);
        assert!(
            personal.is_empty(),
            "{} breaks the personal or banned-surface rules: {personal:?}",
            agent.name,
        );
        let references = banned_user_scope_references(agent.contents);
        assert!(references.is_empty(), "{} names a user-scope skill: {references:?}", agent.name);
        for token in ["Emil", "Kowalski", "aiforui", "emilkowal", "easing.dev", "easings.co"] {
            assert!(
                !agent.contents.contains(token),
                "{} carries upstream attribution '{token}'",
                agent.name,
            );
        }
        assert!(
            has_extension(agent.file, "md"),
            "{} installs as '{}', outside the .md allowlist",
            agent.name,
            agent.file,
        );
        assert!(
            safe_single_component(agent.file),
            "{} installs as '{}', not a safe single component",
            agent.name,
            agent.file,
        );
    }
}

/// The three skills whose bodies predate the asset contract, and the
/// tests that own each: `forge-handoff` is pinned by the judgment-prompt
/// tests, `forge-wizard` whole by `the_wizard_asset_is_whole`, and
/// `forge-review-loop` clause by clause by the review-loop tests. The
/// contract below covers the ninety-eight registered assets.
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
            description.chars().count() <= 1024,
            "{}'s description is {} chars, past the 1024-char cap",
            skill.name,
            description.chars().count(),
        );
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
        for (file, contents) in skill.files {
            if is_markdown_asset(file) {
                assert!(
                    !contents.contains("http://") && !contents.contains("https://"),
                    "{}/{} carries a URL",
                    skill.name,
                    file,
                );
            }
        }
        let references = banned_user_scope_references(body);
        assert!(references.is_empty(), "{} names a user-scope skill: {references:?}", skill.name);
    }
    assert_eq!(checked, 98, "the ninety-eight registered assets are all checked");
}

/// The ninety-eight registered skill assets that ship in the source tree.
/// A neighbour may name any of them.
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
/// one hundred and one shipped assets, every `forge-*` token resolves to a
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
/// from those five over every skill body reaches all one hundred and one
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
        "when the monthly portfolio-review cron fires, open a review thread that runs the \
         review skill its prompt names",
        "the cut's thread runs the forge-design-reviewer agent",
    ] {
        assert!(
            skill.contains(clause),
            "the orchestrator skill keeps a substantive evaluation inline: {clause}",
        );
    }
    let design_reviewer = shipped_agents()
        .iter()
        .find(|agent| agent.name == "forge-design-reviewer")
        .expect("the design reviewer agent ships");
    assert!(
        design_reviewer.contents.contains(
            "when a UI cut reaches the orchestrator's anchor (forge-anchor) - the cut's thread runs it"
        ),
        "the design reviewer agent names the cut's thread, not the orchestrator, as its runner",
    );
}

/// **A shipped skill body stays a procedure a session can hold.** The
/// bound applies to every prose and shell asset forge installs, so a
/// skill that grows past it is split rather than shipped. Upstream code
/// and schema data (`.py`, `.js`, `.xsd`, `.xml`) are exempt: their
/// lengths are not instruction prose.
#[test]
fn every_shipped_skill_body_is_under_500_lines() {
    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            if !is_prose_asset(file) {
                continue;
            }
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

/// **No shipped asset carries upstream attribution.** Imported text ships
/// as forge's own; the licence record lives in the crate's NOTICE.md
/// outside every skill body and outside the installed set.
#[test]
fn shipped_assets_carry_no_upstream_attribution() {
    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            for token in ["Emil", "Kowalski", "aiforui", "emilkowal", "easing.dev", "easings.co"] {
                assert!(
                    !contents.contains(token),
                    "{}/{} carries upstream attribution '{token}'",
                    skill.name,
                    file,
                );
            }
        }
    }
}

/// **The skipped portfolio names do not reappear.** `ask-emil`,
/// `ask-sonner` and `animation-vocabulary` were skipped from the import, so
/// no shipped asset, agent, or skill directory carries one of them.
#[test]
fn skipped_portfolio_names_do_not_reappear() {
    let skipped = ["ask-emil", "ask-sonner", "animation-vocabulary"];
    for name in skipped {
        assert!(
            !shipped_skills().iter().any(|skill| skill.name == name),
            "'{name}' is a skipped name, not a shipped skill",
        );
        let asset_names = skill_asset_names().expect("the skill asset directory");
        assert!(
            !asset_names.iter().any(|dir| dir == name),
            "a skipped skill directory '{name}' is back",
        );
        for skill in shipped_skills() {
            for (file, contents) in skill.files {
                assert!(
                    !contents.contains(name),
                    "{}/{} names the skipped skill '{name}'",
                    skill.name,
                    file,
                );
            }
        }
        for agent in shipped_agents() {
            assert!(
                !agent.contents.contains(name),
                "{} names the skipped skill '{name}'",
                agent.name,
            );
        }
    }
}

/// The NOTICE sits beside the crate's assets, records both upstream
/// licences and commits, and is not a shipped asset.
#[test]
fn the_notice_file_records_both_upstream_licences() {
    let notice = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("NOTICE.md"))
        .expect("crates/forge-skills/NOTICE.md exists");
    for clause in [
        "MIT License",
        "Copyright (c) 2026 Emil Kowalski",
        "Apache License",
        "82d613b20ae1ef6e8c1951232d8f8edabf784f95",
        "c82f95bc9d46711013adb11f692bcd915f559ce0",
        "https://github.com/emilkowalski/skills",
        "https://github.com/anthropics/skills",
        "Changes made for forge",
        "TERMS AND CONDITIONS FOR USE",
        "THE SOFTWARE IS PROVIDED \"AS IS\"",
        "Permission is hereby granted, free of charge",
    ] {
        assert!(notice.contains(clause), "NOTICE.md misses '{clause}'");
    }
    assert!(
        notice.matches("Retrieved: 2026-12-18").count() >= 2,
        "NOTICE.md records the retrieval date for both upstreams: {}",
        notice.matches("Retrieved: 2026-12-18").count(),
    );
    assert!(
        !shipped_skills().iter().any(|skill| skill.name == "NOTICE"),
        "NOTICE.md is not a shipped asset",
    );
}

/// The retired skill names are disjoint from the shipped set, so the
/// boot sweep can never remove a skill the current binary installs.
#[test]
fn retired_skills_are_disjoint_from_shipped_skills() {
    for retired in forge_skills::retired_skills() {
        assert!(
            !shipped_skills().iter().any(|skill| skill.name == *retired),
            "'{retired}' is both shipped and retired",
        );
    }
    let mut retired = forge_skills::retired_skills().to_vec();
    retired.sort_unstable();
    let expected = [
        "forge-design-review",
        "forge-friction-detector",
        "forge-makefile-review",
        "forge-math-review",
        "forge-metacognitive-self-mod",
        "forge-methodology-curator",
        "forge-modular-skills",
        "forge-performance-review",
        "forge-progressive-loading",
        "forge-rust-review",
        "forge-safety-critical-patterns",
        "forge-shell-review",
        "forge-skill-authoring",
        "forge-skill-graph-audit",
        "forge-skill-portfolio-review",
        "forge-skills-eval",
        "forge-subagent-testing",
        "forge-test-review",
        "forge-testing-quality-standards",
    ];
    assert_eq!(retired, expected.to_vec(), "the exact nineteen retired skill names");
}

/// Every retired skill name is a single safe directory component.
#[test]
fn retired_skill_names_are_safe_single_components() {
    for retired in forge_skills::retired_skills() {
        assert!(!retired.is_empty(), "a retired skill name is empty");
        assert!(!retired.contains('/'), "'{retired}' is not a single path component");
        assert!(*retired != "." && *retired != "..", "'{retired}' escapes its directory");
        assert!(!retired.starts_with('.'), "'{retired}' is a hidden name");
    }
}

/// Every shipped skill name and every shipped agent name is one safe
/// directory or file component.
#[test]
fn shipped_skill_and_agent_names_are_safe_single_components() {
    for skill in shipped_skills() {
        assert!(
            safe_single_component(skill.name),
            "'{}' is not a safe single component",
            skill.name,
        );
    }
    for agent in shipped_agents() {
        assert!(
            safe_single_component(agent.name),
            "'{}' is not a safe single component",
            agent.name,
        );
    }
}

/// Every shipped file path is a safe relative path, and so is every
/// retired entry the installer may sweep.
#[test]
fn every_shipped_skill_file_path_is_safe() {
    for skill in shipped_skills() {
        let files = skill.files.iter().map(|(file, _)| ("file", *file));
        let retired = skill.retired.iter().map(|path| ("retired path", *path));
        for (kind, path) in files.chain(retired) {
            assert!(!path.is_empty(), "{} carries an empty {kind} name", skill.name);
            assert!(!path.starts_with('/'), "{}/{} is absolute", skill.name, path);
            for component in path.split('/') {
                assert!(!component.is_empty(), "{}/{} has an empty component", skill.name, path);
                assert!(component != "." && component != "..", "{}/{} escapes", skill.name, path);
                assert!(
                    !component.starts_with('.'),
                    "{}/{} has a hidden component",
                    skill.name,
                    path,
                );
            }
        }
    }
}

/// Every file on disk under a registered skill's directory is in its
/// `files` slice, and every listed path exists (shared office files live
/// under `src/assets/office` and are listed in all three Office skills).
#[test]
fn every_shipped_skill_lists_every_file_in_its_directory() {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("readable skill dir") {
            let entry = entry.expect("readable entry");
            let path = entry.path();
            if entry.file_type().expect("file type").is_dir() {
                walk(&path, base, out);
            } else if let Ok(rel) = path.strip_prefix(base) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let office = root.join("assets/office");
    let mut office_files = Vec::new();
    walk(&office, &office, &mut office_files);
    for file in shipped_skills() {
        if PRE_EXISTING_SKILLS.contains(&file.name) {
            continue;
        }
        let dir = root.join("skills").join(file.name);
        let mut on_disk = Vec::new();
        walk(&dir, &dir, &mut on_disk);
        let listed: Vec<&str> = file.files.iter().map(|(name, _)| *name).collect();
        for rel in &on_disk {
            assert!(listed.contains(&rel.as_str()), "{} lists not its file {rel}", file.name);
        }
        for name in &listed {
            let on_disk_path = if let Some(rel) = name.strip_prefix("scripts/office/") {
                office.join(rel)
            } else {
                dir.join(name)
            };
            assert!(on_disk_path.is_file(), "{} lists missing file {name}", file.name);
        }
        if ["forge-docx", "forge-pptx", "forge-xlsx"].contains(&file.name) {
            for rel in &office_files {
                let expected = format!("scripts/office/{rel}");
                assert!(
                    listed.contains(&expected.as_str()),
                    "{} misses shared office file {rel}",
                    file.name,
                );
            }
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

/// **The plugin-shaped and slash-command guards read prose, not code.**
/// A foreign reference in prose is caught; the same tokens inside inline
/// code or a fenced block are technical content and are not.
#[test]
fn a_plugin_or_command_token_in_prose_is_caught_and_a_code_token_is_not() {
    for text in ["ask plugin:skill now", "run /unknown now"] {
        assert!(
            !shipped_surface_violations(text).is_empty(),
            "a prose reference is caught: {text:?}",
        );
    }
    for text in ["set `w:r` inside `button:active`", "```\n../out.docx /slide-1\n```"] {
        assert!(
            shipped_surface_violations(text).is_empty(),
            "a code token is not a prose reference: {text:?} -> {:?}",
            shipped_surface_violations(text),
        );
    }
}

/// **An unclosed inline-code span ends at the newline.** The remainder
/// after the opening backtick is still prose, so a command-shaped token
/// there is caught; a closed span stays ignored.
#[test]
fn an_unclosed_backtick_span_still_reads_as_prose() {
    let caught = shipped_surface_violations("run `foo /unknown");
    assert!(
        caught.iter().any(|violation| violation.contains("'/unknown'")),
        "the remainder after an unclosed backtick is still prose: {caught:?}",
    );
    assert!(
        shipped_surface_violations("run `foo /unknown`").is_empty(),
        "a closed span is still ignored: {:?}",
        shipped_surface_violations("run `foo /unknown`"),
    );
}

/// **The folded reviewer agents keep the checks from their retired
/// leaves.** Each edited reviewer agent carries the distinctive checks
/// and the `Use when` / `Not for` contract clauses its folded leaf held.
#[test]
fn folded_leaf_checks_live_in_the_agent_contracts() {
    let cases: [(&str, &[&str]); 10] = [
        (
            "forge-test-reviewer",
            &[
                "coverage tool",
                "uncovered lines",
                "preserve the test as it is and edit the product to satisfy it",
                "layer a new test beside it",
                "revise the expectation",
                "your caller",
                "A coverage percentage is not the bar",
                "fixed sleep",
                "mock of an internal",
                "order dependency",
                "Not for running the tests (the build), not for mutation campaigns \
                 (forge-mutation-testing).",
            ],
        ),
        (
            "forge-rust-soundness-reviewer",
            &[
                "transmute_copy",
                "unsafe impl Send",
                "git dependency without a pinned rev",
                "repr(packed)",
                "static mut",
            ],
        ),
        ("forge-rust-concurrency-reviewer", &["`async fn` with no `await`", "`#[cfg(test)]`"]),
        (
            "forge-rust-api-reviewer",
            &["lossy `as` cast", "SQL assembled from strings", "exact float equality"],
        ),
        (
            "forge-shell-reviewer",
            &[
                "PIPESTATUS",
                "Script structure",
                "Use when a diff changes a shell, bash or Nix script",
                "Not for Makefile review (forge-makefile-reviewer)",
            ],
        ),
        (
            "forge-makefile-reviewer",
            &[
                "make -p",
                "DELETE_ON_ERROR",
                "Use when a diff changes a Makefile or build script",
                "Not for shell script review (forge-shell-reviewer)",
            ],
        ),
        (
            "forge-math-reviewer",
            &[
                "catastrophic cancellation",
                "property test",
                "Use when reviewing any numeric, arithmetic or algorithmic change",
                "Not for performance (forge-performance-reviewer)",
            ],
        ),
        (
            "forge-performance-reviewer",
            &[
                "string concatenation",
                "recursion with repeated work",
                "Use when a diff grows a hot path or the user asks why it is slow",
                "Not for live profiling",
                "a list materialized just to feed a reducer that could consume items as they arrive",
            ],
        ),
        (
            "forge-safety-critical-reviewer",
            &[
                "per-rule verdict",
                "at least two runtime assertions",
                "Use when the user says safety critical or high reliability",
                "Not for general security (forge-harden)",
            ],
        ),
        (
            "forge-design-reviewer",
            &[
                "screenshot per state",
                "Back closing every overlay",
                "when a UI cut reaches the orchestrator's anchor (forge-anchor) - the cut's thread runs it",
            ],
        ),
    ];
    for (agent, clauses) in cases {
        let text = agent_contents(agent).expect("the folded reviewer agent ships");
        for clause in clauses {
            assert!(text.contains(clause), "{agent} drops the folded check '{clause}'");
        }
    }
}

/// **The shipped test bar is load-bearing text.** A few clauses carry the bar
/// across the skills that plan, write and review tests; a reword that drops
/// them silently is caught here.
#[test]
fn the_test_skills_carry_the_test_bar() {
    let tdd = body("forge-test-driven-development").expect("the TDD skill ships SKILL.md");
    for clause in [
        "A test earns its place only when you can name the production change that would break it",
        "One test per behaviour or decision, never one per config item",
        "A literal source-text pin is not a behaviour test",
    ] {
        assert!(tdd.contains(clause), "forge-test-driven-development drops '{clause}'");
    }
    let cleanup = body("forge-test-cleanup").expect("the cleanup skill ships SKILL.md");
    for clause in [
        "KEEP - names a behaviour a plausible production change would break",
        "a deletion that leaves behaviour uncovered is not TRIM",
    ] {
        assert!(cleanup.contains(clause), "forge-test-cleanup drops '{clause}'");
    }
    let reviewer = agent_contents("forge-test-reviewer").expect("the test reviewer ships");
    for clause in
        ["names the test or tests to delete or merge", "one test may prove several criteria"]
    {
        assert!(reviewer.contains(clause), "forge-test-reviewer drops '{clause}'");
    }
    assert!(
        reviewer.lines().any(|line| line.starts_with("12. ") && line.contains("Over-testing")),
        "forge-test-reviewer drops the over-testing check 12",
    );
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    assert!(
        review_loop.contains(
            "KEEP only when the test pins a behaviour a plausible production change would break"
        ),
        "forge-review-loop drops the KEEP rule",
    );
}

/// **The D2 adaptation pins.** The registered portfolio carries no
/// `disable-model-invocation` key (the pre-existing forge-handoff and
/// forge-wizard keep their explicit `disable-model-invocation: false`,
/// which leaves them model-invocable), the two skills that needed a
/// version note carry it, and forge-pick-ui-library carries its
/// library-bias caveat.
#[test]
fn imported_skills_carry_the_d2_adaptation() {
    for skill in shipped_skills() {
        if PRE_EXISTING_SKILLS.contains(&skill.name) {
            continue;
        }
        for &(file, contents) in skill.files {
            assert!(
                !contents.contains("disable-model-invocation"),
                "{}/{} keeps the imported disable-model-invocation key",
                skill.name,
                file,
            );
        }
    }
    for skill in shipped_skills() {
        for &(file, contents) in skill.files {
            assert!(
                !contents.contains("disable-model-invocation: true"),
                "{}/{} disables model invocation",
                skill.name,
                file,
            );
        }
    }
    for (name, phrase) in [
        ("forge-write-swift", "Last verified: 2026-12-18"),
        ("forge-animate-expo", "Last verified: 2026-12-18"),
        ("forge-pick-ui-library", "React/Next-leaning"),
    ] {
        let text = skill_file(name, "SKILL.md").expect("the adapted skill ships SKILL.md");
        assert!(text.contains(phrase), "{name}/SKILL.md drops '{phrase}'");
    }
}

/// **The E2 document skills route to each other and to
/// forge-document-conversion, and carry no per-skill licence frontmatter.**
#[test]
fn document_skills_route_to_each_other_and_carry_no_licence_frontmatter() {
    let cases: [(&str, [&str; 4]); 5] = [
        ("forge-docx", ["forge-pdf", "forge-pptx", "forge-xlsx", "forge-document-conversion"]),
        ("forge-pdf", ["forge-docx", "forge-pptx", "forge-xlsx", "forge-document-conversion"]),
        ("forge-pptx", ["forge-docx", "forge-pdf", "forge-xlsx", "forge-document-conversion"]),
        ("forge-xlsx", ["forge-docx", "forge-pdf", "forge-pptx", "forge-document-conversion"]),
        ("forge-document-conversion", ["forge-docx", "forge-pdf", "forge-pptx", "forge-xlsx"]),
    ];
    for (name, neighbours) in cases {
        let text = skill_file(name, "SKILL.md").expect("the document skill ships SKILL.md");
        let frontmatter = text
            .strip_prefix("---\n")
            .and_then(|rest| rest.find("\n---").map(|end| &rest[..end]))
            .expect("a closed frontmatter block");
        let description = frontmatter
            .lines()
            .find_map(|line| line.strip_prefix("description: "))
            .expect("a frontmatter description");
        let not_for =
            text.lines().find(|line| line.starts_with("Not for ")).expect("a body 'Not for ' line");
        for neighbour in neighbours {
            assert!(
                description.contains(neighbour),
                "{name}'s description does not name '{neighbour}'",
            );
            assert!(
                not_for.contains(neighbour),
                "{name}'s body Not-for line does not name '{neighbour}'"
            );
        }
        assert!(
            !frontmatter.lines().any(|line| line.trim_start().starts_with("license:")),
            "{name} carries a frontmatter licence line",
        );
    }
}

/// **The shared `scripts/office/` files carry identical bytes across
/// forge-docx, forge-pptx and forge-xlsx.**
#[test]
fn shared_office_files_are_identical_across_office_skills() {
    let office_skills = ["forge-docx", "forge-pptx", "forge-xlsx"];
    let mut shared: Vec<&str> = Vec::new();
    for name in office_skills {
        let skill = skill_named(name).expect("the office skill ships");
        for &(file, _) in skill.files {
            if file.starts_with("scripts/office/") && !shared.contains(&file) {
                shared.push(file);
            }
        }
    }
    assert!(!shared.is_empty(), "the office skills carry shared scripts/office/ files");
    for path in shared {
        let docx =
            skill_file("forge-docx", path).expect("forge-docx carries every shared office file");
        let pptx =
            skill_file("forge-pptx", path).expect("forge-pptx carries every shared office file");
        let xlsx =
            skill_file("forge-xlsx", path).expect("forge-xlsx carries every shared office file");
        assert_eq!(docx, pptx, "forge-pptx differs from forge-docx at {path}");
        assert_eq!(docx, xlsx, "forge-xlsx differs from forge-docx at {path}");
    }
}

/// **The document validators parse OOXML without external entities and the
/// office skills require an lxml that does not resolve them by default.**
/// base.py carries exactly two raw-parse calls - the trusted `_load_schema`
/// XSD load and the `parse_xml` helper - and one `fromstring` in
/// `parse_xml_bytes`, so a new unhardened document parse fails the count.
#[test]
fn document_validators_disable_external_entities_and_require_lxml_5() {
    for name in ["forge-docx", "forge-pptx", "forge-xlsx"] {
        let base = skill_file(name, "scripts/office/validators/base.py")
            .expect("the shared base validator ships");
        assert!(
            base.contains("resolve_entities=False"),
            "{name} base validator parses XML with external entities enabled"
        );
        assert!(
            base.contains("no_network=True"),
            "{name} base validator parses XML with network access enabled"
        );
        assert_eq!(
            base.matches("lxml.etree.parse(").count(),
            2,
            "{name} base validator must carry exactly the two reviewed lxml.etree.parse( calls"
        );
        assert_eq!(
            base.matches("lxml.etree.fromstring(").count(),
            1,
            "{name} base validator must carry exactly the one reviewed lxml.etree.fromstring( call"
        );
    }
    for (name, file) in [
        ("forge-docx", "scripts/office/validators/docx.py"),
        ("forge-pptx", "scripts/office/validators/pptx.py"),
    ] {
        let text = skill_file(name, file).expect("the shared validator ships");
        assert!(
            !text.contains("lxml.etree.parse("),
            "{name}/{file} parses XML with the default parser"
        );
        assert!(
            !text.contains("lxml.etree.fromstring("),
            "{name}/{file} parses XML bytes with the default parser"
        );
    }
    for name in ["forge-docx", "forge-pptx", "forge-xlsx"] {
        let text = skill_file(name, "SKILL.md").expect("the office skill ships");
        assert!(
            text.contains("`lxml` 5.0 or newer"),
            "{name}/SKILL.md does not require lxml 5.0 or newer"
        );
    }
}

/// **The office scripts keep the hardening their review rounds pinned.**
/// accept_changes checks the error prefix and swaps staged output atomically;
/// recalc reports a LibreOffice prepare failure instead of a zeroed success;
/// the shared shim bounds its timeout and keeps each fd's state in one atomic
/// word with a generation stamp (lock-free, so it stays async-signal-safe and
/// fork-safe) with an EINTR-safe read; clean.py matches the presentation
/// namespace rather than the raw slide-id tag and refuses a presentation
/// whose slide list it cannot read.
#[test]
fn office_scripts_keep_their_reviewed_hardening() {
    let accept_changes = skill_file("forge-docx", "scripts/accept_changes.py")
        .expect("forge-docx ships accept_changes.py");
    for needle in [
        "message.startswith(\"Error:\")",
        ".accept_changes_",
        "os.replace(staged, output_path)",
        "shutil.rmtree(staging",
    ] {
        assert!(
            accept_changes.contains(needle),
            "forge-docx/scripts/accept_changes.py drops '{needle}'"
        );
    }
    assert!(
        !accept_changes.contains("\"Error\" in message"),
        "forge-docx/scripts/accept_changes.py matches Error by substring instead of prefix"
    );

    let recalc = skill_file("forge-xlsx", "scripts/recalc.py").expect("forge-xlsx ships recalc.py");
    assert!(
        recalc.contains("return {\"error\": f\"Could not prepare LibreOffice: {e}\"}"),
        "forge-xlsx/scripts/recalc.py drops the prepare-failure error payload"
    );
    assert!(
        !recalc.contains(
            "\"status\": \"success\", \"total_errors\": 0, \"error_summary\": {}, \"total_formulas\": 0"
        ),
        "forge-xlsx/scripts/recalc.py keeps the zeroed success payload"
    );

    let soffice = skill_file("forge-docx", "scripts/office/soffice.py")
        .expect("forge-docx ships the shared soffice shim");
    for needle in [
        "timeout=60",
        "gcc is required to build the LibreOffice AF_UNIX shim",
        "static uint32_t life[1024]",
        "__atomic_add_fetch(&slot_gen, 1, __ATOMIC_RELAXED)",
        "__atomic_compare_exchange_n",
        "SLOT_WAKE",
        "SLOT_GEN_SHIFT",
        "SLOT_LISTENER",
        "((gen & SLOT_GEN_MASK) << SLOT_GEN_SHIFT)",
        "cur & ~SLOT_WAKE",
        "while (real_read(r, &buf, 1) < 0 && errno == EINTR)",
    ] {
        assert!(soffice.contains(needle), "forge-docx/scripts/office/soffice.py drops '{needle}'");
    }
    for needle in ["static int listener_fd", "state_lock", "lock_state", "wp[0] > 2046"] {
        assert!(
            !soffice.contains(needle),
            "forge-docx/scripts/office/soffice.py restores '{needle}'"
        );
    }

    let clean = skill_file("forge-pptx", "scripts/clean.py").expect("forge-pptx ships clean.py");
    assert!(clean.contains("PRESENTATION_NS"), "forge-pptx/scripts/clean.py drops PRESENTATION_NS");
    assert!(!clean.contains("<p:sldId"), "forge-pptx/scripts/clean.py matches the raw p:sldId tag");
    assert!(clean.contains("RefusedToClean"), "forge-pptx/scripts/clean.py drops RefusedToClean");
    assert!(
        clean.contains("presentation.xml is missing, unreadable, or has no sldIdLst"),
        "forge-pptx/scripts/clean.py drops the unreadable slide-list refusal"
    );
}

/// **`add_slide.py` resolves the presentation's prefixes instead of
/// matching literal `p:` tags.** A deck binding presentationml as the
/// default namespace is valid, so the script parses presentation.xml
/// through `defusedxml.ElementTree` and builds its text anchors from the
/// prefixes the document declares, refusing malformed or namespace-less
/// files before any write. The literal `p:` match patterns must not come
/// back, and none of this adds an lxml dependency.
#[test]
fn add_slide_parses_presentation_by_namespace() {
    let add_slide =
        skill_file("forge-pptx", "scripts/add_slide.py").expect("forge-pptx ships add_slide.py");
    for needle in [
        "PRESENTATION_NS",
        "RELATIONSHIP_NS",
        "events=(\"start-ns\",)",
        "import defusedxml.ElementTree as ET",
        "def _qualify(prefix: str, local: str) -> str:",
        "def _presentation_prefixes(xml: str) -> tuple[str, str]:",
        "def _closing_tag(xml: str, tag: str) -> re.Match | None:",
        "def _self_closing_tag(xml: str, tag: str) -> re.Match | None:",
        "</{re.escape(tag)}\\s*>",
        "</{re.escape(sld_id_tag)}\\s*>",
        "<{re.escape(tag)}\\b[^>]*/>",
        "def _mask_xml_comments(xml: str) -> str:",
        "re.sub(r\"<!--.*?-->\", lambda match: \" \" * len(match.group(0)), xml, flags=re.DOTALL)",
        "\" \" * len(match.group(0))",
        "has_slot = bool(",
        "return scope.get(prefix) == uri",
        "if len(opening) > 1:",
        "if len(relationship_used) > 1:",
        "elif len(relationship_candidates) > 1:",
        "if not _prefix_in_scope(xml, relationship_prefix, RELATIONSHIP_NS, target_local):",
        "pair[1] == \"precheck\"",
        "len(updated_lists) != 1",
        "updated_ids[:probe_index] + updated_ids[probe_index + 1 :] != original_ids",
        "{{{PRESENTATION_NS}}}sldIdLst",
        "{pres_path} not found - is this an unpacked PPTX?",
        "{layout_path} not found",
        "{source_slide} not found",
        "presentation.xml has no readable sldIdLst, so the ",
        "{len(on_disk)} slide(s) on disk cannot be matched against it. Refusing ",
        "to add a slide - this is a parse failure, not an empty deck.",
        "presentation.xml is unreadable ({e}); refusing to add a slide - ",
        "this is a parse failure, not an empty deck",
        "presentation.xml does not bind the presentationml and relationships namespaces",
        "presentation.xml has ambiguous presentationml namespace prefixes",
        "presentation.xml has ambiguous relationship namespace prefixes",
        "presentation.xml does not keep the relationships namespace prefix in scope for the slide list",
        "presentation.xml cannot register a new slide in its slide list",
        "presentation.xml has no <p:sldIdLst> (or <p:sldMasterIdLst> to anchor a new one)",
        " is not listed in <p:sldIdLst>",
        "unclosed <p:sldId> for {after_rid} in presentation.xml",
        "Created ppt/slides/{dest} from {source_desc}",
        "Note: {dest} shares its {', '.join(shared_parts)} part(s) with {source} ",
        "(they are referenced, not copied) - editing those parts changes both slides",
        "Inserted <p:sldId id=\"{slide_id}\" r:id=\"{rid}\"/> into <p:sldIdLst> ",
        "at position {pos} of {total}",
        "is still registered in {' and '.join(stale)} but absent from ppt/slides/ - ",
        "run clean.py first",
        "no slide id available in [256, 2147483647] - the deck is full",
        "presentation.xml already references {rid}; refusing to add a duplicate",
        "presentation.xml does not list the new slide after insertion - refusing to write it",
        "{slide_name} has no relationship in presentation.xml.rels",
        "Wrote {out} - the new slide is ppt/slides/{dest} inside it (unpack to edit its content)",
        "{target} is neither a directory nor a .pptx/.potx file",
        "--output is only valid for .pptx/.potx input; a directory is modified in place",
        "sld_id_lst_tag = _qualify(pres_prefix, \"sldIdLst\")",
        "sld_master_id_lst_tag = _qualify(pres_prefix, \"sldMasterIdLst\")",
        "sld_id_tag = _qualify(pres_prefix, \"sldId\")",
        "rel_id_attr = _qualify(rel_prefix, \"id\")",
        "tag = _qualify(prefix, local)",
        "attr = _qualify(prefix, \"id\")",
        "findall(f\"{{{PRESENTATION_NS}}}sldId\")",
        "value = sld_id.get(\"id\", \"\")",
        r#"if re.fullmatch(r"\d+", value):"#,
        "used.add(int(value))",
        "pres_prefix, rel_prefix = _presentation_prefixes(xml)",
        "_pres_prefix, rel_prefix = _presentation_prefixes(pres_xml)",
        r#"re.findall(rf'\b{re.escape(rel_id_attr)}="rId(\d+)"', pres_xml)"#,
        r#"rf'<{re.escape(sld_id_tag)}\b[^>]*{re.escape(rel_id_attr)}="{re.escape(rid)}"[^>]*>'"#,
        "if not has_slot:",
        "or _self_closing_tag(xml, sld_id_lst_tag)",
        "or _closing_tag(xml, sld_master_id_lst_tag)",
        r#"probe = f'<{sld_id_tag} id="0" {rel_id_attr}="precheck"/>'"#,
        "or probe_index is None",
        r#"return root.find(f"{{{PRESENTATION_NS}}}sldIdLst")"#,
        r#"opening = xml[self_closing.start() : self_closing.end() - 2].rstrip() + ">""#,
        r#"target_local = "sldIdLst" if _sld_id_lst(parsed_root) is not None else "presentation""#,
        r#"RELATIONSHIP_ID_ATTR = f"{{{RELATIONSHIP_NS}}}id""#,
        r"if (rid := sld_id.get(RELATIONSHIP_ID_ATTR))",
        r#"if open_tag.group(0).endswith("/>"):"#,
        "return end + close.end() if close else None",
        r#"close = re.search(rf"</{re.escape(sld_id_tag)}\s*>", searchable[end:])"#,
        "open_tag = _sld_id_open_tag(xml, sld_id_tag, rel_id_attr, rid)",
        "if not open_tag:\n        return None",
        "end = open_tag.end()",
        "if open_tag.group(0).endswith(\"/>\"):\n        return end\n    return _sld_id_close_end(xml, sld_id_tag, end)",
    ] {
        assert!(add_slide.contains(needle), "forge-pptx/scripts/add_slide.py drops '{needle}'");
    }
    assert_eq!(
        add_slide.matches("_sld_id_entry_end(xml, sld_id_tag, rel_id_attr, after_rid)").count(),
        2,
        "the precheck and insertion share one sldId entry-end predicate"
    );
    assert_eq!(
        add_slide.matches("_sld_id_open_tag(xml, sld_id_tag, rel_id_attr, after_rid)").count(),
        1,
        "the insertion helper checks the sldId open tag once"
    );
    assert_eq!(
        add_slide.matches("_mask_xml_comments(xml)").count(),
        6,
        "every text scan masks comments through the one helper"
    );
    for (needle, count) in [
        ("sld_id_lst_tag = _qualify(pres_prefix, \"sldIdLst\")", 2),
        ("sld_master_id_lst_tag = _qualify(pres_prefix, \"sldMasterIdLst\")", 2),
        ("sld_id_tag = _qualify(pres_prefix, \"sldId\")", 2),
        ("rel_id_attr = _qualify(rel_prefix, \"id\")", 3),
        ("pres_prefix, rel_prefix = _presentation_prefixes(xml)", 2),
        ("findall(f\"{{{PRESENTATION_NS}}}sldId\")", 5),
        ("tag = _qualify(prefix, local)", 1),
        ("attr = _qualify(prefix, \"id\")", 1),
        ("return presentation_prefix, relationship_prefix", 1),
        ("_closing_tag(xml, sld_id_lst_tag)", 4),
        ("_self_closing_tag(xml, sld_id_lst_tag)", 2),
        ("_closing_tag(xml, sld_master_id_lst_tag)", 2),
        ("RELATIONSHIP_ID_ATTR", 5),
    ] {
        assert_eq!(
            add_slide.matches(needle).count(),
            count,
            "add_slide.py must resolve '{needle}' at every call site"
        );
    }
    assert!(
        add_slide.contains("if prefix else local") || add_slide.contains("if not prefix else"),
        "_qualify keeps its empty-prefix branch"
    );
    let updated_parse = add_slide
        .find("updated = _parse_presentation(xml)")
        .expect("add_slide re-parses presentation.xml before writing it");
    let pres_write = add_slide
        .find("pres_path.write_text(xml, encoding=\"utf-8\")")
        .expect("add_slide writes presentation.xml");
    assert!(
        updated_parse < pres_write,
        "add_slide validates the edited presentation.xml before writing it"
    );
    let edit_call = add_slide
        .find("xml = _insert_sld_id_entry(")
        .expect("add_slide builds the edited presentation.xml through its insertion helper");
    assert!(
        edit_call < updated_parse && updated_parse < pres_write,
        "add_slide edits presentation.xml, validates the edited XML, then writes it"
    );
    assert!(
        !add_slide.contains(".setdefault("),
        "add_slide.py resolves prefixes by usage, not first declaration"
    );
    assert_eq!(
        add_slide.matches("\n    root = _parse_presentation(xml)").count(),
        1,
        "the precheck parses presentation.xml into root once"
    );
    assert_eq!(
        add_slide.matches("parsed_root = _parse_presentation(xml)").count(),
        1,
        "the resolver parses presentation.xml into parsed_root once"
    );
    let parse_root = add_slide
        .find("\n    root = _parse_presentation(xml)")
        .expect("add_slide parses presentation.xml before its structural checks");
    let slide_list_check = add_slide
        .find("if on_disk and _listed_slide_rids(root) is None:")
        .expect("add_slide checks the on-disk slides against the parsed slide list");
    assert!(
        parse_root < slide_list_check,
        "add_slide parses presentation.xml before checking the on-disk slide list"
    );
    assert!(
        add_slide.contains("if sld_id_lst is None:\n        return None"),
        "_listed_slide_rids returns None when sldIdLst is missing"
    );
    let prefix_resolution = add_slide
        .find("pres_prefix, rel_prefix = _presentation_prefixes(xml)")
        .expect("add_slide resolves presentation prefixes after parsing presentation.xml");
    assert!(
        parse_root < prefix_resolution,
        "add_slide parses presentation.xml before resolving its namespace prefixes"
    );
    let after_rid_call = "after_rid = _precheck_registration(unpacked_dir, after, dest)";
    let after_rid_calls: Vec<usize> =
        add_slide.match_indices(after_rid_call).map(|(index, _)| index).collect();
    assert_eq!(
        after_rid_calls.len(),
        2,
        "the layout and duplicate entry points each call the precheck once"
    );
    let layout_write = add_slide
        .find("(slides_dir / dest).write_text(MINIMAL_SLIDE_XML, encoding=\"utf-8\")")
        .expect("the layout entry point writes the minimal slide");
    let duplicate_copy = add_slide
        .find("shutil.copy2(source_slide, slides_dir / dest)")
        .expect("the duplicate entry point copies the source slide");
    assert!(
        after_rid_calls[0] < layout_write,
        "the layout entry point prechecks before writing slide1"
    );
    assert!(
        after_rid_calls[1] < duplicate_copy,
        "the duplicate entry point prechecks before copying the source slide"
    );
    for raw in [
        "</p:sldIdLst>",
        "</p:sldMasterIdLst>",
        "</p:sldId>",
        r"<p:sldId\b",
        r"<p:sldId[",
        r"<p:sldId\s",
        r"<p:sldIdLst\s*/>",
    ] {
        assert!(
            !add_slide.contains(raw),
            "forge-pptx/scripts/add_slide.py matches the raw p: tag '{raw}'"
        );
    }
    assert!(
        !add_slide.contains("\"<p:sldIdLst>\" in"),
        "forge-pptx/scripts/add_slide.py matches the literal open tag in a condition"
    );
    assert!(
        !add_slide.contains("\"<p:sldMasterIdLst>\" in"),
        "forge-pptx/scripts/add_slide.py matches the literal master open tag in a condition"
    );
    for literal in [
        "\"<p:sldIdLst\" in",
        "'<p:sldIdLst' in",
        "\"<p:sldMasterIdLst\" in",
        "'<p:sldMasterIdLst' in",
    ] {
        assert!(
            !add_slide.contains(literal),
            "forge-pptx/scripts/add_slide.py matches the literal open tag in a condition: '{literal}'"
        );
    }
    assert_eq!(
        add_slide.matches("<p:sldIdLst>").count(),
        7,
        "the <p:sldIdLst> count is docstring and message wording only, not tag matching"
    );
    assert_eq!(
        add_slide.matches("<p:sldMasterIdLst>").count(),
        2,
        "the <p:sldMasterIdLst> count is docstring and message wording only, not tag matching"
    );
    assert!(!add_slide.contains("lxml"), "forge-pptx/scripts/add_slide.py adds an lxml dependency");
}

/// **`thumbnail.py` reads presentation.xml by namespace instead of
/// matching literal `p:` and `r:` lookups.** A deck binding
/// presentationml as the default namespace, or under another prefix, is
/// valid; the script parses through `defusedxml.ElementTree` with
/// Clark-notation names and builds no prefix resolver.
#[test]
fn thumbnail_parses_presentation_by_namespace() {
    let thumbnail =
        skill_file("forge-pptx", "scripts/thumbnail.py").expect("forge-pptx ships thumbnail.py");
    for needle in [
        r#"PRESENTATION_NS = "http://schemas.openxmlformats.org/presentationml/2006/main""#,
        r#"RELATIONSHIP_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships""#,
        "PRESENTATION_NS",
        "RELATIONSHIP_NS",
        "RELATIONSHIP_ID_ATTR",
        r#"RELATIONSHIP_ID_ATTR = f"{{{RELATIONSHIP_NS}}}id""#,
        "from defusedxml import ElementTree",
        "from defusedxml.common import DefusedXmlException",
        "def _parse_presentation(xml: str):",
        "return ElementTree.fromstring(xml)",
        "def _sld_id_lst(root):",
        r#"return root.find(f"{{{PRESENTATION_NS}}}sldIdLst")"#,
        "def _listed_slide_rids(root) -> list[str] | None:",
        "if sld_id_lst is None:\n        return None",
        r#"sld_id_lst.findall(f"{{{PRESENTATION_NS}}}sldId")"#,
        "if (rid := sld_id.get(RELATIONSHIP_ID_ATTR))",
        "listed = _listed_slide_rids(_parse_presentation(pres_content))",
        "def _slide_parts_on_disk(present: set[str]) -> list[str]:",
        r#"posixpath.dirname(name) == "ppt/slides""#,
        r#"posixpath.basename(name).startswith("slide")"#,
        r#"and name.endswith(".xml")"#,
        "if posixpath.dirname(name) == \"ppt/slides\"\n        and posixpath.basename(name).startswith(\"slide\")\n        and name.endswith(\".xml\")",
        "on_disk = _slide_parts_on_disk(present)",
        "for rid in listed or []:",
    ] {
        assert!(thumbnail.contains(needle), "forge-pptx/scripts/thumbnail.py drops '{needle}'");
    }
    for raw in ["p:sldId", "r:id", "pres_dom", "_presentation_prefixes", "_qualify", "lxml"] {
        assert!(
            !thumbnail.contains(raw),
            "forge-pptx/scripts/thumbnail.py matches the raw literal '{raw}'"
        );
    }
}

/// **`thumbnail.py` refuses a slide list it cannot read or match.** A
/// deck with slides on disk must not thumbnail as empty: a malformed
/// presentation.xml, a list-less or empty sldIdLst, or a listed slide
/// set matching no on-disk slide raises RefusedToThumbnail with the same
/// class of message as clean.py and add_slide.py.
#[test]
fn thumbnail_refuses_slide_lists_it_cannot_match() {
    let thumbnail =
        skill_file("forge-pptx", "scripts/thumbnail.py").expect("forge-pptx ships thumbnail.py");
    for needle in [
        "class RefusedToThumbnail(Exception):",
        "except (ElementTree.ParseError, DefusedXmlException, ValueError) as e:",
        r#"f"presentation.xml is unreadable ({e}); refusing to build thumbnails - ""#,
        r#""this is a parse failure, not an empty deck""#,
        "if on_disk and not listed:",
        r#""presentation.xml has no readable sldIdLst, so the ""#,
        r#"f"{len(on_disk)} slide(s) on disk cannot be matched against it. Refusing ""#,
        r#""to build thumbnails - this is a parse failure, not an empty deck.""#,
        "if on_disk and listed and not slides:",
        r#"f"sldIdLst lists {len(listed)} slide(s) and none of the ""#,
        r#"f"{len(on_disk)} slide(s) on disk match any of them. Refusing to ""#,
        r#""build thumbnails - this is a parse failure, not an empty deck.""#,
    ] {
        assert!(thumbnail.contains(needle), "forge-pptx/scripts/thumbnail.py drops '{needle}'");
    }
    assert_eq!(
        thumbnail.matches("raise RefusedToThumbnail(").count(),
        3,
        "malformed, list-less, and zero-match slides each refuse through RefusedToThumbnail"
    );
    let parse_root = thumbnail
        .find("listed = _listed_slide_rids(_parse_presentation(pres_content))")
        .expect("thumbnail parses presentation.xml through its namespace helpers");
    let guard = thumbnail
        .find("if on_disk and not listed:")
        .expect("thumbnail refuses a missing readable slide list when slides exist");
    let rels_read = thumbnail
        .find("rels_content = zf.read(\"ppt/_rels/presentation.xml.rels\")")
        .expect("thumbnail reads the presentation relationship part");
    let slide_loop = thumbnail
        .find("for rid in listed or []:")
        .expect("thumbnail resolves listed slides from the relationship map");
    let zero_match = thumbnail
        .find("if on_disk and listed and not slides:")
        .expect("thumbnail refuses a listed slide set matching no on-disk slide");
    assert!(parse_root < guard, "thumbnail parses the slide list before refusing it");
    assert!(
        parse_root < rels_read,
        "thumbnail parses presentation.xml before reading the relationship part"
    );
    assert!(
        guard < rels_read,
        "thumbnail runs the list-less guard before reading the relationship part"
    );
    assert!(
        guard < slide_loop,
        "thumbnail refuses a missing readable slide list before resolving slides"
    );
    assert!(
        slide_loop < zero_match,
        "thumbnail resolves listed slides before refusing an empty match"
    );
}

#[test]
fn thumbnail_script_compiles_under_python3() {
    let thumbnail =
        skill_file("forge-pptx", "scripts/thumbnail.py").expect("forge-pptx ships thumbnail.py");
    if let Err(reason) = python3_compiles("thumbnail.py", thumbnail) {
        panic!("{reason}");
    }
}

/// Compile a shipped Python script with the host `python3` (syntax only).
fn python3_compiles(script_name: &str, source: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("python3")
        .args(["-c", "import sys; compile(sys.stdin.read(), sys.argv[1], 'exec')", script_name])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("python3 is available to syntax-check shipped scripts: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(source.as_bytes())
            .map_err(|e| format!("{script_name} feeds python3: {e}"))?;
    }
    let output = child.wait_with_output().map_err(|e| format!("python3 exits: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "forge-pptx/scripts/{script_name} does not compile: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

#[test]
fn add_slide_script_compiles_under_python3() {
    let add_slide =
        skill_file("forge-pptx", "scripts/add_slide.py").expect("forge-pptx ships add_slide.py");
    if let Err(reason) = python3_compiles("add_slide.py", add_slide) {
        panic!("{reason}");
    }
}

/// **The D3 cross-links name the motion, UI-quality and research neighbours
/// beside the skills that own the work.**
#[test]
fn design_skills_cross_link_the_motion_and_ui_quality_family() {
    let dataviz = body("forge-dataviz").expect("forge-dataviz ships SKILL.md");
    let dataviz_description =
        description("forge-dataviz").expect("forge-dataviz has a description");
    let motion_clause = ", not for general motion craft (forge-animate)";
    assert!(
        dataviz_description.contains(motion_clause),
        "forge-dataviz's description drops '{motion_clause}': {dataviz_description}",
    );
    assert!(
        dataviz.contains(motion_clause),
        "forge-dataviz's body drops '{motion_clause}': {dataviz}",
    );
    assert!(
        dataviz.contains("For chart motion, use forge-animate."),
        "forge-dataviz names forge-animate for chart motion: {dataviz}",
    );

    let design_system = body("forge-design-system").expect("forge-design-system ships SKILL.md");
    for clause in ["Motion tokens: easing", "forge-animate and forge-design-eng"] {
        assert!(design_system.contains(clause), "forge-design-system drops '{clause}'");
    }

    let ui_build = body("forge-ui-build").expect("forge-ui-build ships SKILL.md");
    for clause in
        ["Press feedback uses", "prefers-reduced-motion", "forge-animate and forge-design-eng"]
    {
        assert!(ui_build.contains(clause), "forge-ui-build drops '{clause}'");
    }

    let touch = body("forge-touch-and-mobile").expect("forge-touch-and-mobile ships SKILL.md");
    assert!(
        touch.contains("use forge-mobile-native"),
        "forge-touch-and-mobile points at forge-mobile-native: {touch}",
    );

    let drawing_first = body("forge-drawing-first").expect("forge-drawing-first ships SKILL.md");
    for clause in ["forge-prototype", "forge-ui-research"] {
        assert!(drawing_first.contains(clause), "forge-drawing-first drops '{clause}'");
    }

    let ux_review = body("forge-ux-review").expect("forge-ux-review ships SKILL.md");
    assert!(
        ux_review.contains(
            "Point motion findings at forge-review-animations, forge-interrupt-ui and \
             forge-animation-performance."
        ),
        "forge-ux-review drops the motion findings cross-link: {ux_review}",
    );

    let design_direction =
        body("forge-design-direction").expect("forge-design-direction ships SKILL.md");
    let family = design_direction
        .split("## Motion and UI-quality family")
        .nth(1)
        .expect("forge-design-direction carries the Motion and UI-quality family section");
    for name in [
        "forge-design-eng",
        "forge-animate",
        "forge-choreograph",
        "forge-gestures",
        "forge-interrupt-ui",
        "forge-animation-performance",
        "forge-review-animations",
        "forge-improve-animations",
        "forge-remove-animations",
        "forge-find-animation-opportunities",
        "forge-break-ui",
        "forge-fix-layout-shift",
        "forge-mobile-native",
        "forge-ui-research",
        "forge-prototype",
        "forge-learn-taste",
        "forge-pick-ui-library",
        "forge-apple-design",
        "forge-animate-expo",
        "forge-write-swift",
    ] {
        assert!(
            family.contains(name),
            "forge-design-direction's Motion and UI-quality family drops '{name}'",
        );
    }
}

/// **The F1 UI-branch pins.** The thread and build skills route UI work
/// through the design reviewer and motion leaves; the review skill's UI
/// row names every UI and motion leaf.
#[test]
fn ui_branch_pins_ride_thread_build_and_review() {
    let thread = body("forge-thread").expect("the thread skill ships SKILL.md");
    for clause in [
        "prove the rendered states with the forge-design-reviewer agent",
        "enter motion, gesture and platform-polish work through forge-design-eng and forge-animate",
    ] {
        assert!(thread.contains(clause), "forge-thread drops '{clause}'");
    }
    let thread_step2 =
        step_section(thread, "Step 2").expect("forge-thread carries a Step 2 section");
    for name in [
        "forge-design-direction",
        "forge-drawing-first",
        "forge-design-system",
        "forge-ui-build",
        "forge-touch-and-mobile",
        "forge-accessibility",
        "forge-ux-review",
        "forge-dataviz",
        "forge-design-reviewer",
        "forge-design-eng",
        "forge-animate",
    ] {
        assert!(thread_step2.contains(name), "forge-thread Step 2 drops '{name}': {thread_step2}");
    }
    let build = body("forge-build").expect("the build skill ships SKILL.md");
    for clause in [
        "prove the rendered states with the forge-design-reviewer agent",
        "enter motion work through forge-design-eng and forge-animate",
        "forge-docx, forge-pdf, forge-pptx or forge-xlsx",
    ] {
        assert!(build.contains(clause), "forge-build drops '{clause}'");
    }
    let build_step3 = step_section(build, "Step 3").expect("forge-build carries a Step 3 section");
    for name in [
        "forge-ui-build",
        "forge-design-system",
        "forge-touch-and-mobile",
        "forge-accessibility",
        "forge-design-direction",
        "forge-drawing-first",
        "forge-ux-review",
        "forge-design-reviewer",
        "forge-dataviz",
        "forge-design-eng",
        "forge-animate",
    ] {
        assert!(build_step3.contains(name), "forge-build Step 3 drops '{name}': {build_step3}");
    }
    let document_sentence = build_step3
        .split(". ")
        .find(|sentence| sentence.starts_with("For a document deliverable"))
        .expect("forge-build Step 3 carries the document sentence");
    for name in ["forge-docx", "forge-pdf", "forge-pptx", "forge-xlsx", "forge-document-conversion"]
    {
        assert!(
            document_sentence.contains(name),
            "forge-build's document sentence drops '{name}': {document_sentence}",
        );
    }
    let review = body("forge-review").expect("the review skill ships SKILL.md");
    let ui_row = review
        .lines()
        .find(|line| line.starts_with("- TypeScript or Svelte:"))
        .expect("the review skill's TypeScript/Svelte UI row");
    for name in [
        "forge-ux-review",
        "forge-accessibility",
        "forge-touch-and-mobile",
        "forge-design-reviewer",
        "forge-review-animations",
        "forge-interrupt-ui",
        "forge-animation-performance",
    ] {
        assert!(ui_row.contains(name), "the review skill's UI row drops '{name}': {ui_row}");
    }
}

/// **forge-pptx requires lxml only for its shared validator script.** The
/// prerequisite line names `scripts/office/validate.py`, and the measured
/// imports back it: no forge-pptx script outside `scripts/office/` imports
/// lxml, while validate.py loads the shared validators that do.
#[test]
fn pptx_skill_names_lxml_only_for_the_shipped_validator() {
    const CLAUSE: &str = "and `lxml` 5.0 or newer (for the shipped `scripts/office/validate.py`);";
    let skill = skill_named("forge-pptx").expect("forge-pptx ships as a registered skill");
    let imports_lxml = |text: &str| {
        text.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with("import lxml") || line.starts_with("from lxml")
        })
    };
    assert!(imports_lxml("    import lxml.etree\n"), "an indented lazy import counts");
    let slide_helper = skill_file("forge-pptx", "scripts/office/helpers/pptx_slide.py")
        .expect("forge-pptx ships the shared pptx slide helper");
    assert!(
        slide_helper.contains("lxml's messages") && !imports_lxml(slide_helper),
        "the docstring mention in pptx_slide.py is not an import",
    );

    let mut prerequisites = skill
        .files
        .iter()
        .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
        .expect("forge-pptx ships SKILL.md")
        .lines()
        .filter(|line| line.starts_with("Prerequisites on the user's machine:"));
    let prerequisite = prerequisites.next().expect("forge-pptx SKILL.md states its prerequisites");
    assert!(prerequisites.next().is_none(), "forge-pptx SKILL.md states one prerequisites line");
    assert!(
        prerequisite.contains(CLAUSE),
        "the lxml prerequisite names the shipped validator: {prerequisite}",
    );
    for script in ["slide_text.py", "thumbnail.py", "clean.py", "add_slide.py"] {
        assert!(
            !prerequisite.contains(script),
            "the prerequisite line does not attribute lxml to {script}: {prerequisite}",
        );
    }

    let mut importers: Vec<&str> = skill
        .files
        .iter()
        .filter(|(file, contents)| has_extension(file, "py") && imports_lxml(contents))
        .map(|(file, _)| *file)
        .collect();
    importers.sort_unstable();
    assert_eq!(
        importers,
        vec![
            "scripts/office/validators/base.py",
            "scripts/office/validators/docx.py",
            "scripts/office/validators/pptx.py",
        ],
        "lxml is imported only by the shared validators",
    );
    for (file, contents) in skill.files {
        if has_extension(file, "py") && !file.starts_with("scripts/office/") {
            assert!(!contents.contains("lxml"), "{file} imports no lxml");
        }
    }
    let validate = skill_file("forge-pptx", "scripts/office/validate.py")
        .expect("forge-pptx ships the shared validator script");
    assert!(validate.contains("from validators import"), "validate.py loads the shared validators");
    let validators = skill_file("forge-pptx", "scripts/office/validators/__init__.py")
        .expect("forge-pptx ships the shared validators package");
    for module in ["from .base import", "from .docx import", "from .pptx import"] {
        assert!(validators.contains(module), "validators/__init__.py loads {module}");
    }
}

/// **forge-docx requires lxml only for its shared validator script.** The
/// prerequisite line names `scripts/office/validate.py`, and the measured
/// imports back it: no forge-docx script outside `scripts/office/` imports
/// lxml, while validate.py loads the shared validators that do.
#[test]
fn docx_skill_names_lxml_only_for_the_shipped_validator() {
    const CLAUSE: &str = "and `lxml` 5.0 or newer (for the shipped `scripts/office/validate.py`);";
    let skill = skill_named("forge-docx").expect("forge-docx ships as a registered skill");
    let imports_lxml = |text: &str| {
        text.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with("import lxml") || line.starts_with("from lxml")
        })
    };
    assert!(imports_lxml("    import lxml.etree\n"), "an indented lazy import counts");
    let slide_helper = skill_file("forge-docx", "scripts/office/helpers/pptx_slide.py")
        .expect("forge-docx ships the shared pptx slide helper");
    assert!(
        slide_helper.contains("lxml's messages") && !imports_lxml(slide_helper),
        "the docstring mention in pptx_slide.py is not an import",
    );

    let mut prerequisites = skill
        .files
        .iter()
        .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
        .expect("forge-docx ships SKILL.md")
        .lines()
        .filter(|line| line.starts_with("Prerequisites on the user's machine:"));
    let prerequisite = prerequisites.next().expect("forge-docx SKILL.md states its prerequisites");
    assert!(prerequisites.next().is_none(), "forge-docx SKILL.md states one prerequisites line");
    assert!(
        prerequisite.contains(CLAUSE),
        "the lxml prerequisite names the shipped validator: {prerequisite}",
    );
    for needle in ["helper scripts", "accept_changes.py", "comment.py", "merge_runs.py"] {
        assert!(
            !prerequisite.contains(needle),
            "the prerequisite line does not attribute lxml to {needle}: {prerequisite}",
        );
    }

    let mut importers: Vec<&str> = skill
        .files
        .iter()
        .filter(|(file, contents)| has_extension(file, "py") && imports_lxml(contents))
        .map(|(file, _)| *file)
        .collect();
    importers.sort_unstable();
    assert_eq!(
        importers,
        vec![
            "scripts/office/validators/base.py",
            "scripts/office/validators/docx.py",
            "scripts/office/validators/pptx.py",
        ],
        "lxml is imported only by the shared validators",
    );
    for (file, contents) in skill.files {
        if has_extension(file, "py") && !file.starts_with("scripts/office/") {
            assert!(!contents.contains("lxml"), "{file} imports no lxml");
        }
    }
    let validate = skill_file("forge-docx", "scripts/office/validate.py")
        .expect("forge-docx ships the shared validator script");
    assert!(validate.contains("from validators import"), "validate.py loads the shared validators");
    let validators = skill_file("forge-docx", "scripts/office/validators/__init__.py")
        .expect("forge-docx ships the shared validators package");
    for module in ["from .base import", "from .docx import", "from .pptx import"] {
        assert!(validators.contains(module), "validators/__init__.py loads {module}");
    }
}
