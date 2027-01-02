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

/// The prose of one skill body's `## <step>` section, trimmed. A named
/// section matches its heading exactly; a numbered step (`Step 2`) matches
/// a heading line beginning `## Step 2` followed by end-of-line or ` - `,
/// so rewording a step's prose title does not break the lookup.
fn step_section<'a>(body: &'a str, step: &str) -> Option<&'a str> {
    let marker = format!("## {step}");
    let mut search_from = 0;
    while let Some(found) = body[search_from..].find(&marker) {
        let at = search_from + found;
        search_from = at + marker.len();
        let at_line_start = at == 0 || body[..at].ends_with('\n');
        let after = &body[at + marker.len()..];
        let heading_end = after.is_empty() || after.starts_with('\n') || after.starts_with(" - ");
        if !at_line_start || !heading_end {
            continue;
        }
        let next_line = after.find('\n').map_or(body.len(), |end| at + marker.len() + end + 1);
        let rest = &body[next_line..];
        let end = rest.find("\n## ").unwrap_or(rest.len());
        return Some(rest[..end].trim());
    }
    None
}

/// The prose under one `## <heading>` section of an asset, trimmed. An agent
/// definition's `## What to do` list is where its behaviour rules live, so a
/// clause pinned there cannot drift to another section.
fn section<'a>(body: &'a str, heading: &str) -> Option<&'a str> {
    let marker = format!("## {heading}");
    let at = body.find(&marker)?;
    if at != 0 && !body[..at].ends_with('\n') {
        return None;
    }
    let after = body[at + marker.len()..].strip_prefix('\n')?;
    let end = after.find("\n## ").unwrap_or(after.len());
    Some(after[..end].trim())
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
/// frontmatter names the directory it is served under, and it keeps every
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
            "when it is a stored credential and your tool list carries the vault tools",
            "the \
              vault is conditional on the tool list",
        ),
        ("a `cli`-engine session carries no forge host tools", "the real no-vault-tools case"),
        (
            "ask an orchestrator that carries the vault tools to read or change the vault \
             instead of guessing (a `cli`-engine orchestrator has none either)",
            "the fallback when the session has no vault tools",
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
        "re-raise a user wait (an ask or a look) with `tasks__raise`",
        "Re-surface every unparked, unsnoozed user ask at each sweep while its waiting period \
         runs",
        "a re-surface is `tasks__raise` on the row, never a report line alone",
        "Give a user ask carrying no `due` one with `tasks__update`",
        "The seat holding the row puts the question to the user directly with `AskUserQuestion`",
        "records the answer on the row itself with `tasks__answer`",
        "you record nothing for an ask on a row a thread holds",
        "A parked user ask stays exempt only until its `due` passes, never past it; past it, \
         the ask's default runs like any other wait. A parked look stays exempt past its due \
         and never runs a default; an unparked look's due default still runs \
         (`escalate`/`reask` send the orchestrator a message and spend or re-arm the \
         deadline; `expire` cancels the row) but the look never becomes a due-initiated \
         direct ask and keeps its own approve/send-back path; a snoozed look is not named \
         in the drive's nudge and no thread is nudged for it while its snooze holds",
        "A row whose holding thread is gone - failed or despawned; a sleeping thread is nudged \
         at its next start and is not gone - or an ask on an unowned row - a row with no \
         owner, never a row that was never minted, which `tasks__wait` refuses until taken - \
         is taken by you with `tasks__update` `owner: \"orchestrator\"` before you ask and \
         record it",
        "a send-back: the row's existing detail with the user's words composed onto it, \
         re-sent whole (`tasks__get` first) as the row moves back to in_progress with \
         `tasks__update`, then the owner told to resume with `agents__send_message`",
        "Advance every unparked dependency or resource wait - move its blocker or blockers or its \
         resource, or say why it stays",
        "waits advanced",
        "waits re-raised",
        "waits asked directly",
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
    assert!(
        !body.contains("a parked wait is left alone"),
        "the retired parked-wait exemption must not come back: {body}",
    );
    assert!(
        !body.contains("until it is answered, withdrawn, parked or snoozed"),
        "the retired re-surface-until-cleared rule must not come back: {body}",
    );
    let step2 = step_section(body, "Step 2").expect("the board sweep has a Step 2 section");
    assert!(
        step2.contains(
            "A look is the orchestrator's to attest: the seat holding a look shows the proof \
             in the chat as screenshots or measured evidence - never a `documents__hand_off` \
             reviewable card or a `browser_hand_off` - and puts it to the user directly \
             with `AskUserQuestion` (approve or send back). A thread holding a look does so \
             itself in its own chat, then messages the outcome to its orchestrator, which \
             records the user's approve with `tasks__approve` (a send-back updates the row \
             as before); the orchestrator holding a look shows the proof and asks the user \
             directly itself. The orchestrator never re-asks a question a thread is putting \
             or has put to the user."
        ),
        "the board sweep's Step 2 carries the direct look routing: {step2}",
    );
}

/// **The board sweep's Thread caller rule.** A thread may advance its own
/// row's waits through the sweep: it messages the orchestrator for an
/// orchestrator wait, and a thread holding a look shows the proof in the chat
/// as screenshots or measured evidence (never a hand-off) and asks
/// the user directly, then messages its orchestrator; for a needed-now ask
/// its orchestrator minted on its row and told it to ask, or a user ask past
/// its waiting period whose default initiates the direct ask, it asks the
/// user directly and records the answer; it acts only on rows it owns, never
/// attests a user look, never closes an epic, and stops at the Thread caller
/// rule while the orchestrator runs the full sweep.
#[test]
fn the_board_sweep_skill_holds_a_thread_to_its_own_rows() {
    let body = body("forge-board-sweep").expect("the board sweep ships SKILL.md");
    for clause in [
        "Threads also use it to advance their own row's waits: a thread holding a look \
         shows the proof in the chat as screenshots or measured evidence (never a document or \
         browser hand-off) and asks the user directly with \
         `AskUserQuestion` (approve or send back), then messages the outcome to its \
         orchestrator; for an orchestrator wait it messages the orchestrator.",
        "it advances its own row's waits - for an orchestrator wait it messages its \
         orchestrator; for a look it shows the proof in the chat as screenshots or measured \
         evidence - never a `documents__hand_off` reviewable card or a `browser_hand_off` - \
         and puts the look to the user directly with \
         `AskUserQuestion` (approve or send back), then messages the outcome to its \
         orchestrator;",
        "For a needed-now ask its orchestrator minted on its row and told it to ask, or a user \
         ask past its waiting period whose default initiates the direct ask (or when the drive \
         names an acknowledgement as forgotten), a thread asks the user directly and records \
         the answer with `tasks__answer`",
        "## Thread caller",
        "acts only on rows it owns",
        "never attests a user look",
        "never closes an epic",
        "The orchestrator runs the full sweep",
        "Steps 2, 4 and 5 below are the orchestrator's sweep; a thread stops at this rule.",
        "for a needed-now ask its orchestrator minted on its row and told it to ask, or a user \
         ask past its waiting period whose default initiates the direct ask (or when the \
         drive names an acknowledgement as forgotten), it puts the question to the user \
         directly with `AskUserQuestion`, records the answer on the row itself with \
         `tasks__answer`, and messages its orchestrator the outcome with \
         `agents__send_message`",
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
/// bodies and the one hundred and two assets the portfolio registers - and a
/// shipped skill may name its neighbours; a skill token is not an agent
/// type, so the surface guard allows the set.
const GUIDANCE_COMPOUNDS: [&str; 110] = [
    "forge-driven",
    "forge-reserved",
    "forge-sdk",
    "forge-specific",
    "forge-theme",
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
    "forge-document",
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
    "forge-deep-dive",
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
    "forge-loop",
    "forge-init",
    "forge-docx",
    "forge-pdf",
    "forge-pptx",
    "forge-xlsx",
    "forge-test-cleanup",
];

/// The commands forge ships, so a slash reference to one is not foreign.
const SHIPPED_COMMANDS: [&str; 105] = [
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
    "forge-document",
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
    "forge-deep-dive",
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
    "forge-loop",
    "forge-init",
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
    let mut allowed: Vec<&str> = shipped_agents().iter().map(|agent| agent.name).collect();
    allowed.extend(GUIDANCE_COMPOUNDS.iter().copied());
    for token in unresolved_forge_tokens(text, &allowed) {
        violations.push(format!("names '{token}', which is not a shipped agent"));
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

/// **The shipped-command list is pinned to the shipped skills.** A name
/// that ships as a command but is not a shipped skill, or a shipped skill
/// that the command list omits, is a roster drift the surface guard cannot
/// see.
#[test]
fn the_shipped_commands_match_the_shipped_skills() {
    for skill in shipped_skills() {
        assert!(
            SHIPPED_COMMANDS.contains(&skill.name),
            "SHIPPED_COMMANDS drops shipped skill '{}'",
            skill.name,
        );
    }
    for command in SHIPPED_COMMANDS {
        assert!(
            shipped_skills().iter().any(|skill| skill.name == command),
            "SHIPPED_COMMANDS carries '{command}', which is not a shipped skill",
        );
    }
    assert_eq!(
        SHIPPED_COMMANDS.len(),
        shipped_skills().len(),
        "SHIPPED_COMMANDS and shipped_skills() carry the same number of names",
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
    ["md", "sh", "py", "js", "xsd", "xml", "html"].iter().any(|ext| has_extension(file, ext))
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
/// skill forge ships must pass it, so a path (`/tmp`), a shipped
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
/// `.txt` and `.bin` names.
#[test]
fn every_shipped_skill_file_has_an_allowed_extension() {
    assert!(!allowed_shipped_extension("notes.txt"), "a .txt file is rejected");
    assert!(!allowed_shipped_extension("page.bin"), "a .bin file is rejected");
    assert!(!allowed_shipped_extension("README"), "an extensionless file is rejected");
    assert!(allowed_shipped_extension("SKILL.MD"), "the extension check is case-insensitive");
    for skill in shipped_skills() {
        for (file, _) in skill.files {
            assert!(
                allowed_shipped_extension(file),
                "{}/{} has an extension outside the fail-closed allowlist \
                 (md, sh, py, js, xsd, xml, html)",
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
    assert_eq!(shipped_agents().len(), 34, "the thirty-four shipped agents are all checked");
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

/// **Every `forge-*` or `forge_*` token in a shipped agent definition
/// resolves.** An agent definition routes by naming sibling agents and
/// skills in its description and body, so a typo anywhere in the file
/// would send a reader to a type that does not exist.
#[test]
fn every_shipped_agent_resolves_its_forge_tokens() {
    let mut allowed: Vec<&str> = shipped_agents().iter().map(|agent| agent.name).collect();
    allowed.extend(GUIDANCE_COMPOUNDS.iter().copied());
    for agent in shipped_agents() {
        assert!(
            agent.contents.lines().any(|line| line.starts_with("description:")),
            "{} has no description line",
            agent.name,
        );
        let violations = unresolved_forge_tokens(agent.contents, &allowed);
        assert!(violations.is_empty(), "{} names unknown forge tokens: {violations:?}", agent.name);
    }
    let control = unresolved_forge_tokens(
        "description: not for x (forge-ts-implmenter) or forge_code_reviewer",
        &allowed,
    );
    assert_eq!(control, vec!["forge-ts-implmenter", "forge_code_reviewer"]);
}

/// The three skills whose bodies predate the asset contract, and the
/// tests that own each: `forge-handoff` is pinned by the judgment-prompt
/// tests, `forge-wizard` whole by `the_wizard_asset_is_whole`, and
/// `forge-review-loop` clause by clause by the review-loop tests. The
/// contract below covers the one hundred and two registered assets.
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
    assert_eq!(checked, 102, "the one hundred and two registered assets are all checked");
}

/// The one hundred and two registered skill assets that ship in the source tree.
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

/// The `forge-` or `forge_` tokens in `text` that resolve to nothing in
/// `allowed`.
fn unresolved_forge_tokens<S: AsRef<str>>(text: &str, allowed: &[S]) -> Vec<String> {
    surface_tokens(text)
        .into_iter()
        // A trailing colon introduces a clause; the name before it is
        // still the name.
        .map(|token| token.trim_end_matches(':'))
        .filter(|token| {
            (token.starts_with("forge-") || token.starts_with("forge_"))
                && token.len() > "forge-".len()
        })
        .filter(|token| !allowed.iter().any(|candidate| candidate.as_ref() == *token))
        .map(str::to_owned)
        .collect()
}

/// **A neighbour a shipped skill names must exist.** Across all
/// one hundred and five shipped assets, every `forge-*` or `forge_` token
/// resolves to a shipped skill, a skill asset in the tree, or a shipped
/// agent; a typo'd neighbour is otherwise invisible until a session
/// reaches for it. The control proves the rule can fire.
#[test]
fn every_skill_neighbour_resolves() {
    let mut allowed: Vec<String> =
        shipped_skills().iter().map(|skill| skill.name.to_owned()).collect();
    allowed.extend(skill_asset_names().expect("the skill asset directory"));
    allowed.extend(shipped_agents().iter().map(|agent| agent.name.to_owned()));
    allowed.extend(GUIDANCE_COMPOUNDS.iter().map(|compound| (*compound).to_owned()));
    let mut dangling = Vec::new();
    for skill in shipped_skills() {
        for (file, contents) in skill.files {
            for token in unresolved_forge_tokens(contents, &allowed) {
                dangling.push(format!("{}/{} names '{token}'", skill.name, file));
            }
        }
    }
    assert!(
        dangling.is_empty(),
        "a shipped skill names a neighbour that does not resolve: {dangling:?}",
    );

    let control = format!("{HANDOFF_SKILL}\nSee forge-not-a-skill and forge_code_reviewer.\n");
    assert_eq!(
        unresolved_forge_tokens(&control, &allowed),
        vec!["forge-not-a-skill".to_owned(), "forge_code_reviewer".to_owned()],
        "an unresolved neighbour is caught on either prefix",
    );
}

/// **The workflow composition is checked statically, with no live
/// dispatch and no CLI.** Every `forge-*` token the five composition
/// assets name resolves to a shipped skill or agent; a directed graph
/// from those five over every skill body reaches all one hundred and five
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
    let mut allowed: Vec<String> = skills.clone();
    allowed.extend(agents.iter().map(|agent| (*agent).to_owned()));
    allowed.extend(GUIDANCE_COMPOUNDS.iter().map(|compound| (*compound).to_owned()));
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
        let dangling = unresolved_forge_tokens(body, &allowed);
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
        unresolved_forge_tokens(&fake, &allowed),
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
            "where it carries none, the cut stays local: the reviewed head and its evidence \
             go to the user - on the cut's board row, or in a preview the user looks at \
             directly where the cut has one - and the push waits on that answer; a look's \
             holder shows the proof in the chat as screenshots or measured evidence - never \
             a `documents__hand_off` reviewable card or a `browser_hand_off` - and puts the \
             look to the user directly - a thread holding a look asks the user directly with \
             `AskUserQuestion` (approve or send back), then messages the outcome to its \
             orchestrator, which records the approve with `tasks__approve`; an orchestrator \
             holding a look asks the user directly and records the approve itself",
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
             PR and CI wait for the user's review or word - the reviewed head and its \
             evidence go to the user, the cut's board row or a preview the user looks at \
             directly where the cut has one, and a look's holder shows the proof in the chat \
             as screenshots or measured evidence - never a `documents__hand_off` reviewable \
             card or a `browser_hand_off` - and puts the look to the user directly - a \
             thread holding a look asks the user directly with `AskUserQuestion` (approve or \
             send back), then messages the outcome to its orchestrator, which records the \
             approve with `tasks__approve`; an orchestrator holding a look asks the user \
             directly and records the approve itself; for a feature cut that answer is the \
             one its `verify: user` look takes - the look is a gate, and one user answer \
             clears it and the push together",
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
            "The thread lives until the purpose it was spawned for is finished - for a cut, \
             every PR it produced, the project PR in its own repository and any PR in \
             another repository it opened or submitted (an upstream or third-party PR), \
             merged or closed - or the cut closes",
            "the purpose endpoint: the purpose finished or the cut's close",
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

/// **The thread's direct channel carries the four direct cases and a
/// held user ask the orchestrator sent it to ask.** A thread holding a
/// user ask asks the user directly when it is needed now (minted by the
/// orchestrator, which told the thread to ask), past its waiting period
/// with a default that initiates the direct ask, or named forgotten by the
/// drive. Pinned because the four-case wording read as an exhaustive list
/// and dropped the held-ask channel.
#[test]
fn the_review_loop_skill_keeps_the_direct_channel_cases() {
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    for (clause, why) in [
        (
            "The user is reached through the thread's direct channel for the four direct \
             cases - non-convergence, a look (a preview the user looks at directly, or \
             the board's `verify: user` look), a fact only the user has, and the brainstorm \
             the thread owns - and for a user ask on a row the thread holds that is needed \
             now (the orchestrator minted it and told the thread to ask), is past its waiting \
             period with a default that initiates the direct ask, or whose acknowledgement \
             the drive names as forgotten",
            "the four direct cases and the held user ask's three triggers",
        ),
        (
            "for a look, show the proof in the chat as screenshots or measured evidence - \
             never a `documents__hand_off` reviewable card or a `browser_hand_off` - and ask \
             the user directly with `AskUserQuestion` (approve or send back), then message \
             the outcome to your orchestrator;",
            "a thread holding a look shows the proof in the chat and asks the user directly",
        ),
        (
            "an ask-changing disposition from the review goes to the orchestrator, which puts \
             it to the user",
            "an ask-changing disposition routes through the orchestrator",
        ),
    ] {
        assert!(review_loop.contains(clause), "the review-loop skill drops '{clause}' ({why})");
    }
    assert!(
        !review_loop.contains("exactly four cases"),
        "the exhaustive four-case wording must not come back: {review_loop}",
    );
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

/// **The review loop carries the implementer routing and the Explore
/// exception.** The roster and fix ownership name the family and the UI
/// builder, and the roster allows Explore for read-only research.
#[test]
fn the_review_loop_skill_carries_the_implementer_routing() {
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    let roster = step_section(review_loop, "Roster").expect("the review loop has a Roster section");
    for (token, why) in [
        ("`forge-*` agents", "the roster dispatches only forge agents"),
        ("`Explore`", "the roster's Explore exception"),
        ("read-only codebase research", "Explore's limit to read-only research"),
        ("general-purpose", "the general-purpose ban beyond review"),
        ("where a forge agent fits", "the general-purpose ban's trigger"),
        ("implementer family", "the edit-dispatch family"),
        ("forge-rust-implementer", "the Rust implementer type"),
        ("forge-ts-implementer", "the TypeScript implementer type"),
        ("forge-python-implementer", "the Python implementer type"),
        ("forge-implementer", "the fallback implementer type"),
        ("forge-frontend-builder", "the UI builder type"),
        ("visible UI change", "the UI builder trigger"),
    ] {
        assert!(roster.contains(token), "the review-loop roster drops '{token}' ({why})");
    }
    let ownership = step_section(review_loop, "Fix ownership")
        .expect("the review loop has a Fix ownership section");
    for (token, why) in [
        ("implementer-family subagents", "the review-round fix dispatch family"),
        ("forge-frontend-builder", "the review-round UI builder type"),
        ("visible UI change", "the review-round UI builder trigger"),
    ] {
        assert!(ownership.contains(token), "the review-loop fix ownership drops '{token}' ({why})");
    }
}

/// **The other edited skills carry their routing text.** The rule-bearing
/// tokens must not silently drop: each is the rule the cut added to that
/// asset, so reverting or deleting it fails here while a reword keeping the
/// rule tokens passes.
#[test]
fn the_other_edited_skills_carry_their_dispatch_text() {
    let review = body("forge-review").expect("the forge-review skill ships SKILL.md");
    for (token, why) in [
        ("Selection by diff", "the axis selection uses the review loop's diff table"),
        ("Selection by risk", "the axis selection uses the review loop's risk table"),
        ("skill axes", "the pointer names the skill axes where they apply"),
        (
            "name a skill rather than an agent",
            "the pointer defines a skill axis as one that names a skill rather than an agent",
        ),
        ("tables do not list", "the pointer notes the selection tables do not list those axes"),
        ("forge-code-reviewer", "the docs, config and other-language axis"),
        ("forge-readiness-reviewer", "the plan, spec and brief axis"),
        ("forge-comprehension-reviewer", "the plan, spec and brief fresh-reader axis"),
        ("forge-claims-auditor", "the factual-claims axis"),
        ("forge-data-reviewer", "the data axis"),
        ("forge-ci-reviewer", "the CI axis"),
        ("forge-sre-reviewer", "the operational readiness axis"),
    ] {
        assert!(review.contains(token), "the forge-review skill drops '{token}' ({why})");
    }
    let axis_mapping: [(&str, &[&str]); 20] = [
        (
            "- Rust crate:",
            &[
                "forge-rust-soundness-reviewer",
                "forge-rust-concurrency-reviewer",
                "forge-rust-api-reviewer",
            ],
        ),
        ("- Go package:", &["forge-api-review"]),
        (
            "- TypeScript or Svelte:",
            &[
                "forge-ux-review",
                "forge-accessibility",
                "forge-touch-and-mobile",
                "forge-design-reviewer",
                "forge-review-animations",
                "forge-interrupt-ui",
                "forge-animation-performance",
            ],
        ),
        ("- Shell or Nix:", &["forge-shell-reviewer"]),
        ("- Makefile or justfile:", &["forge-makefile-reviewer"]),
        (
            "- Docs, config or another language:",
            &[
                "forge-code-reviewer",
                "forge-readiness-reviewer",
                "forge-comprehension-reviewer",
                "forge-claims-auditor",
            ],
        ),
        ("- Data layer or migration:", &["forge-data-reviewer"]),
        ("- CI workflow:", &["forge-ci-reviewer"]),
        ("- Operational readiness:", &["forge-sre-reviewer"]),
        ("- Tests:", &["forge-test-reviewer", "forge-mutation-testing"]),
        ("- Error or control-flow change:", &["forge-error-patterns"]),
        ("- Manifest or lockfile:", &["forge-supply-chain-advisory"]),
        ("- Security surface:", &["forge-security-reviewer", "forge-harden"]),
        (
            "- Architecture or boundary move:",
            &["forge-system-designer", "forge-architecture-review"],
        ),
        ("- Performance-sensitive diff:", &["forge-performance-reviewer"]),
        ("- Numeric or algorithmic change:", &["forge-math-reviewer"]),
        ("- Financial, medical or high-reliability code:", &["forge-safety-critical-reviewer"]),
        ("- High risk tier from `forge-risk-classification`:", &["forge-supply-chain-advisory"]),
        ("- Foreign project with no matching family:", &["forge-unified-review"]),
        ("- Any family's adjudication:", &["forge-review-judge", "forge-evaluation-framework"]),
    ];
    for (prefix, agents) in axis_mapping {
        let line = review
            .lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("the forge-review skill lists the '{prefix}' axis"));
        for &agent in agents {
            assert!(
                line.contains(agent),
                "the forge-review skill's '{prefix}' axis drops '{agent}': {line}",
            );
        }
    }
    assert!(
        !review.contains("one axis list"),
        "forge-review's axis pointer overstates the loop's selection tables",
    );
    let operational = review
        .lines()
        .find(|line| line.starts_with("- Operational readiness:"))
        .expect("forge-review lists its operational readiness axis");
    assert!(
        operational.contains("forge-sre-reviewer"),
        "the operational readiness axis is forge-sre-reviewer",
    );
    assert!(
        !operational.contains("forge-release-auditor")
            && !operational.contains("forge-incident-diagnoser"),
        "the operational readiness bullet keeps the standalone agents out of the per-change axes",
    );
    let mut standalone_paragraphs = 0;
    for paragraph in review.split("\n\n") {
        if paragraph.contains("forge-release-auditor")
            || paragraph.contains("forge-incident-diagnoser")
        {
            standalone_paragraphs += 1;
            for (token, why) in [
                ("forge-release-auditor", "the release auditor"),
                ("forge-incident-diagnoser", "the incident diagnoser"),
                ("standalone dispatches", "both are standalone dispatches"),
                ("outside a per-change review", "outside the per-change axes"),
                ("release cut", "what the release auditor audits"),
                ("incident's evidence", "what the incident diagnoser reads"),
            ] {
                assert!(
                    paragraph.contains(token),
                    "forge-review's standalone clause drops '{token}' ({why}): {paragraph}",
                );
            }
        }
    }
    assert_eq!(
        standalone_paragraphs, 1,
        "forge-review names the standalone agents in one paragraph outside the axes",
    );

    let cases: [(&str, &[(&str, &str)]); 5] = [
        (
            "forge-receiving-code-review",
            &[
                ("implementer-family subagents", "the fix owner dispatches the implementer family"),
                ("forge-frontend-builder", "the UI builder type"),
                ("visible UI change", "the UI builder trigger"),
                ("forge-rust-implementer", "the Rust implementer type"),
                ("forge-ts-implementer", "the TypeScript implementer type"),
                ("forge-python-implementer", "the Python implementer type"),
                ("forge-implementer", "the fallback implementer type"),
                ("file-disjoint batch", "one per file-disjoint batch"),
                ("inline exception", "the named inline exception boundary"),
            ],
        ),
        (
            "forge-dispatching-parallel-agents",
            &[
                ("Name the type on each dispatch", "the dispatch type rule"),
                ("implementer family", "the edit-dispatch family"),
                ("forge-rust-implementer", "the Rust implementer type"),
                ("forge-ts-implementer", "the TypeScript implementer type"),
                ("forge-python-implementer", "the Python implementer type"),
                ("forge-implementer", "the fallback implementer type"),
                ("forge-frontend-builder", "the UI builder type"),
                ("visible UI change", "the UI builder trigger"),
                ("Explore or forge-source-researcher", "the read-only research types"),
                ("read-only research", "the research scope"),
                ("the forge reviewers for review", "the review dispatch types"),
                ("general-purpose", "the general-purpose ban"),
                ("forge agent or Explore fits", "the general-purpose ban's trigger"),
            ],
        ),
        (
            "forge-subagent-driven-development",
            &[
                ("implementer-family subagent per slice", "the slice subagent names its family"),
                ("forge-rust-implementer", "the Rust implementer type"),
                ("forge-ts-implementer", "the TypeScript implementer type"),
                ("forge-python-implementer", "the Python implementer type"),
                ("forge-implementer", "the fallback implementer type"),
                ("forge-frontend-builder", "the UI builder type"),
                ("UI component", "the UI builder trigger"),
                ("brief file", "the brief file the slice receives"),
                ("Name the type on every dispatch", "the dispatch type rule"),
                ("general-purpose", "the general-purpose ban"),
                ("where a forge agent fits", "the general-purpose ban's trigger"),
            ],
        ),
        (
            "forge-pptx",
            &[
                ("general-purpose subagent", "image QA allows a general-purpose subagent"),
                ("image inspection", "image inspection is the allowed task"),
                ("not a code edit, fix, review or research", "the exception's boundary"),
                ("background it like every dispatch", "the image-QA dispatch stays backgrounded"),
            ],
        ),
        (
            "forge-unified-review",
            &[
                ("Name the type on every dispatch", "the dispatch type rule"),
                (
                    "always-on forge rules",
                    "the pointer attributes the type rule to the always-on forge rules",
                ),
                ("implementer family", "the edit-dispatch family"),
                ("forge-rust-implementer", "the Rust implementer type"),
                ("forge-ts-implementer", "the TypeScript implementer type"),
                ("forge-python-implementer", "the Python implementer type"),
                ("forge-implementer", "the fallback implementer type"),
                ("forge-frontend-builder", "the UI builder type"),
                ("visible UI change", "the UI builder trigger"),
                ("Explore or forge-source-researcher", "the read-only research types"),
                ("read-only research", "the research scope"),
                ("the forge reviewers for review", "the review dispatch types"),
                ("general-purpose", "the general-purpose ban"),
                ("forge agent or Explore fits", "the general-purpose ban's trigger"),
            ],
        ),
    ];
    for (skill, tokens) in cases {
        let text = body(skill).unwrap_or_else(|| panic!("the {skill} skill ships SKILL.md"));
        for (token, why) in tokens {
            assert!(text.contains(token), "the {skill} skill drops '{token}' ({why})");
        }
    }

    let animations =
        body("forge-improve-animations").expect("forge-improve-animations ships SKILL.md");
    let advisor = animations
        .split("\n\n")
        .find(|paragraph| {
            !paragraph.starts_with("---")
                && !paragraph.starts_with("description:")
                && paragraph.contains("advisor")
                && paragraph.contains("implementer family")
        })
        .expect("forge-improve-animations carries the advisor hand-off");
    for (token, why) in [
        ("implementer family", "the advisor hands execution to the implementer family"),
        ("forge-rust-implementer", "the Rust implementer type"),
        ("forge-ts-implementer", "the TypeScript implementer type"),
        ("forge-python-implementer", "the Python implementer type"),
        ("forge-implementer", "the fallback implementer type"),
        ("forge-frontend-builder", "the UI builder type"),
        ("UI change", "the UI builder trigger"),
        ("backgrounded", "the hand-off is backgrounded"),
    ] {
        assert!(
            advisor.contains(token),
            "forge-improve-animations' advisor clause drops '{token}' ({why})",
        );
    }
    let execute_row = animations
        .lines()
        .find(|line| line.starts_with("| `execute <plan>` |"))
        .expect("forge-improve-animations carries the execute invocation row");
    for (token, why) in [
        ("implementer-family subagents", "the execute row dispatches the implementer family"),
        ("forge-frontend-builder", "the UI builder type"),
        ("visible UI change", "the UI builder trigger"),
        ("forge-rust-implementer", "the Rust implementer type"),
        ("forge-ts-implementer", "the TypeScript implementer type"),
        ("forge-python-implementer", "the Python implementer type"),
        ("forge-implementer", "the fallback implementer type"),
        ("backgrounded", "the execute dispatch is backgrounded"),
        ("one type per slice", "one type per slice"),
        ("isolated worktree", "the isolated worktree"),
    ] {
        assert!(
            execute_row.contains(token),
            "forge-improve-animations' execute row drops '{token}' ({why})",
        );
    }
    let audit = animations
        .lines()
        .find(|line| line.contains("Explore for a codebase scan"))
        .expect("forge-improve-animations carries the audit fan-out rule");
    for (token, why) in [
        ("Background every dispatch", "the audit fan-out background rule"),
        ("name its type", "the audit fan-out type rule"),
        ("Explore for a codebase scan", "the Explore exception"),
        ("general-purpose", "the general-purpose ban"),
        ("forge agent or Explore fits", "the general-purpose ban's trigger"),
    ] {
        assert!(
            audit.contains(token),
            "forge-improve-animations' audit clause drops '{token}' ({why})",
        );
    }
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
/// bound applies to every prose and shell asset forge ships, so a skill
/// that grows past it is split rather than shipped. Upstream code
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
/// outside every skill body and outside the shipped set.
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

/// The retired skill names are disjoint from the shipped set, so no name
/// appears on both lists the boot sweep walks.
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

/// Every shipped file path is a safe relative path.
#[test]
fn every_shipped_skill_file_path_is_safe() {
    for skill in shipped_skills() {
        for (file, _) in skill.files {
            let path = *file;
            assert!(!path.is_empty(), "{} carries an empty file name", skill.name);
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

/// **Every document kind carries the opening TLDR table.** The brief and
/// decision journal skeletons keep theirs beside the kinds that carry a
/// diagram, so the Step 4 opening rule holds across the whole set.
#[test]
fn the_document_skills_carry_the_format_and_skeleton_clauses() {
    let document = body("forge-document").expect("forge-document ships SKILL.md");
    let where_it_goes = step_section(document, "Step 1").expect("forge-document has Step 1");
    for (token, why) in [
        ("The project's documents directory", "forge-document names the documents directory"),
        ("the system prompt names", "the system prompt is the directory's source"),
        ("absolute path", "the file is written at an absolute path"),
        ("`<kind>/YYYY-MM-DD-<slug>.html`", "the file path template"),
        ("resolves cwd first", "the hand-off tries cwd first"),
        ("then the project documents directory", "the hand-off falls back to the documents dir"),
        ("A design doc goes to `brainstorms/`", "design docs go to brainstorms/"),
        ("`mockups/` holds HTML visual specimens", "mockups/ holds the visual specimens"),
        ("not design prose", "mockups/ carries no design prose"),
        ("Three named exceptions", "the named file-naming exceptions"),
        ("`decisions/YYYY-MM-DD-<slug>-decisions.html`", "the decisions file path"),
        ("forge-decision-journal", "the decisions journal owner"),
        ("`reports/YYYY-MM-DD-<slug>-prompt.md`", "the UI research prompt path"),
        ("forge-ui-research", "the UI research prompt owner"),
        ("plain-text prompt", "the UI research prompt is a plain-text prompt"),
        ("`reports/agent-portfolio-ledger.md`", "the portfolio ledger path"),
        ("plain-text note", "the ledger is a plain-text note"),
    ] {
        assert!(where_it_goes.contains(token), "forge-document drops '{token}' ({why})");
    }
    assert!(
        !document.contains("Never spell the storage location yourself"),
        "forge-document no longer contradicts the absolute write path",
    );
    assert!(
        !document.contains("session context"),
        "forge-document drops the undefined session-context term",
    );

    let first_screen = step_section(document, "Step 4").expect("forge-document has Step 4");
    for (token, why) in [
        ("Every document except", "the opening TLDR rule's scope"),
        ("plain-text note", "a plain-text note is exempt from the TLDR block"),
        ("ledger file", "a ledger file is exempt from the TLDR block"),
        ("reviewer report", "a reviewer report is exempt from the TLDR block"),
        ("opens with its TLDR block", "the document opens with its TLDR block"),
        ("Reviewer reports", "reviewer reports follow their own templates"),
        ("forge-readiness-reviewer", "the readiness reviewer template"),
        ("forge-comprehension-reviewer", "the comprehension reviewer template"),
        ("templates", "the reviewer reports' own templates"),
        ("exempt like ledgers", "reviewer reports are exempt like ledgers"),
        ("settled set", "the document is the settled set, refreshed each round"),
        ("each round", "the refresh cadence is each round"),
    ] {
        assert!(first_screen.contains(token), "forge-document drops '{token}' ({why})");
    }

    let anchors = step_section(document, "Step 5").expect("forge-document has Step 5");
    for (token, why) in [
        ("`data-anchor=\"<stable-slug>\"`", "the anchor attribute placeholder"),
        ("on every section, paragraph, list item, figure, table", "the anchored element set"),
        ("SVG `<g>`", "SVG group anchors"),
        ("`<text>`", "SVG text anchors"),
        ("a reader may comment on", "the anchor scope"),
        ("re-attaches a comment by key first", "key-first comment reattachment"),
        ("then by the element's text", "the text fallback"),
    ] {
        assert!(anchors.contains(token), "forge-document drops '{token}' ({why})");
    }

    let skeletons = step_section(document, "Step 6").expect("forge-document has Step 6");
    for (token, why) in [
        ("Brief: TLDR table", "the brief skeleton opens with its TLDR table"),
        ("Decision journal: TLDR table", "the decision journal opens with its TLDR table"),
        ("Spec: TLDR table", "the spec skeleton opens with its TLDR table"),
        ("Plan: TLDR table", "the plan skeleton opens with its TLDR table"),
        ("Global constraints (verbatim)", "the plan skeleton's global constraints"),
        ("Settled decisions", "the plan skeleton's settled decisions"),
        ("Report: TLDR", "the report skeleton's TLDR"),
        ("Split child specs", "child specs split under the main spec"),
        ("main spec as the index", "the spec index rule"),
        ("Mockup: an HTML visual specimen", "the mockup skeleton entry"),
        ("goes to `mockups/`", "the mockup skeleton's location"),
        ("board row detail is canonical", "the board row detail is the canonical ledger"),
        ("file ledger", "the file ledger exception"),
        ("evidence volume", "when a file ledger is needed"),
        ("no fixed headings", "the ledger has no fixed headings"),
    ] {
        assert!(skeletons.contains(token), "forge-document drops '{token}' ({why})");
    }
    let ledger = skeletons
        .lines()
        .find(|line| line.starts_with("- Ledger:"))
        .expect("forge-document carries the ledger skeleton");
    assert!(
        ledger.contains("under `reports/`"),
        "forge-document's ledger skeleton drops its location: {ledger}",
    );
    let round_handoff = skeletons
        .lines()
        .find(|line| line.starts_with("- Round hand-off report:"))
        .expect("forge-document carries the round hand-off report skeleton");
    for (token, why) in [
        ("long-running multi-round thread", "the round hand-off report's audience"),
        ("trim or port loop", "the round hand-off report's loop kinds"),
        ("end of each round", "the round hand-off report's cadence"),
        ("`reports/`", "the round hand-off report's location"),
        ("for the user's review", "the round hand-off report's reader"),
        ("It is distinct from the forge-handoff note", "distinct from the handoff note"),
        ("project memory directory", "the handoff note's location"),
        ("in its own shape", "the handoff note keeps its own shape"),
    ] {
        assert!(
            round_handoff.contains(token),
            "forge-document's round hand-off skeleton drops '{token}' ({why})",
        );
    }
    let plan_audit_line = skeletons
        .lines()
        .find(|line| line.starts_with("- Plan audit:"))
        .expect("forge-document carries the plan audit skeleton entry");
    for (token, why) in [
        ("forge-readiness-reviewer", "the readiness reviewer on the plan audit"),
        ("forge-comprehension-reviewer", "the comprehension reviewer on the plan audit"),
        ("templates", "the audit reports follow their own templates"),
        ("exempt", "the audit reports' exemption"),
        ("TLDR block", "the exemption's subject is the TLDR block"),
        ("TLDR block exists", "the readiness TLDR check"),
        ("task index table", "the plan task-index check"),
    ] {
        assert!(
            plan_audit_line.contains(token),
            "forge-document's plan audit entry drops '{token}' ({why})",
        );
    }

    for (token, why) in [
        ("Visual triggers", "the automatic visual-trigger switch"),
        ("never wait to be asked", "visual triggers run without asking"),
    ] {
        assert!(document.contains(token), "forge-document drops '{token}' ({why})");
    }
    let visual = step_section(document, "Step 7").expect("forge-document has Step 7");
    for (token, why) in [
        ("a diagram for any flow", "the diagram trigger"),
        ("state machine, schema or architecture", "the diagram's subject set"),
        ("ledger file under `reports/`", "the ledger file's location"),
        ("no fixed headings", "the ledger has no fixed headings"),
        ("needs no diagram", "the ledger needs no diagram"),
    ] {
        assert!(visual.contains(token), "forge-document's visual triggers drop '{token}' ({why})");
    }
    for prefix in ["- Spec:", "- Plan:"] {
        let line = visual
            .lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("forge-document carries the {prefix} visual-trigger line"));
        assert!(
            line.contains("TLDR table always"),
            "forge-document's {prefix} visual-trigger line drops its always-on TLDR table: {line}",
        );
    }

    let handoff = body("forge-handoff").expect("forge-handoff ships SKILL.md");
    let flat_handoff = handoff.split_whitespace().collect::<Vec<_>>().join(" ");
    for (token, why) in [
        ("round hand-off report", "the handoff skill names the round hand-off report"),
        ("a different document", "the round hand-off report is a different document"),
        ("`reports/`", "the round hand-off report's location"),
        ("project memory directory", "the handoff note's location"),
        ("in its own shape", "the handoff note keeps its own shape"),
    ] {
        assert!(flat_handoff.contains(token), "forge-handoff drops '{token}' ({why})");
    }

    let conversion =
        body("forge-document-conversion").expect("forge-document-conversion ships SKILL.md");
    for (token, why) in [
        ("clean the markdown first", "conversion cleans the markdown first"),
        ("one title, ATX headings, repaired tables, stripped page furniture", "the cleanup set"),
        ("review marker on every garbled section", "the garbled-section review marker"),
        (
            "A project document follows forge-document",
            "a project document defers to forge-document",
        ),
        ("self-contained HTML", "the project document format"),
        ("cleaned markdown as its input", "the cleaned markdown is the input"),
        ("Markdown", "the Markdown-only exception"),
        ("plain text", "the Markdown-only exception's trigger"),
    ] {
        assert!(conversion.contains(token), "forge-document-conversion drops '{token}' ({why})");
    }

    let decision_journal =
        body("forge-decision-journal").expect("forge-decision-journal ships SKILL.md");
    assert!(
        decision_journal.contains("decisions/YYYY-MM-DD-<slug>-decisions.html"),
        "forge-decision-journal keeps the decisions file path",
    );
    let ui_research = body("forge-ui-research").expect("forge-ui-research ships SKILL.md");
    assert!(
        ui_research.contains("reports/YYYY-MM-DD-<slug>-prompt.md"),
        "forge-ui-research keeps the prompt file path",
    );
    let brainstorming = body("forge-brainstorming").expect("forge-brainstorming ships SKILL.md");
    for (token, why) in [
        ("design doc under `brainstorms/`", "forge-brainstorming places its design doc"),
        ("static HTML", "the design doc format"),
        ("via forge-document", "the design doc follows forge-document"),
        ("diagrams first", "diagrams come first"),
    ] {
        assert!(brainstorming.contains(token), "forge-brainstorming drops '{token}' ({why})");
    }
    let writing_plans = body("forge-writing-plans").expect("forge-writing-plans ships SKILL.md");
    assert!(
        writing_plans.contains("forge-document's plan skeleton"),
        "forge-writing-plans defers to the full plan skeleton",
    );
    assert!(
        !writing_plans.contains("Global constraints, Task index table, Tasks"),
        "forge-writing-plans carries no partial skeleton list",
    );
    let cut_brief = body("forge-cut-brief").expect("forge-cut-brief ships SKILL.md");
    let cut_brief_step = step_section(cut_brief, "Step 2").expect("forge-cut-brief has Step 2");
    for (token, why) in [
        ("TLDR", "the brief skeleton's TLDR"),
        ("ASK (the user's words, dated)", "the brief skeleton's ASK"),
        ("What the user gets", "the brief skeleton's outcome"),
        ("Acceptance criteria (outcome level)", "the brief skeleton's acceptance criteria"),
        ("Scope boundary", "the brief skeleton's scope boundary"),
        ("Non-goals", "the brief skeleton's non-goals"),
        ("Constraints", "the brief skeleton's constraints"),
        ("Thread owns", "the brief skeleton's thread ownership"),
    ] {
        assert!(
            cut_brief_step.contains(token),
            "forge-cut-brief's brief field set drops '{token}' ({why})",
        );
    }
    let spec = body("forge-spec").expect("forge-spec ships SKILL.md");
    let spec_step2 = step_section(spec, "Step 2").expect("forge-spec has Step 2");
    for (token, why) in [
        ("Follow forge-document", "the spec write defers to forge-document"),
        ("format, location and the spec skeleton", "the spec skeleton"),
    ] {
        assert!(spec_step2.contains(token), "forge-spec drops '{token}' ({why})");
    }
    let spec_step4 = step_section(spec, "Step 4").expect("forge-spec has Step 4");
    for (token, why) in [
        ("following forge-document", "the plan write defers to forge-document"),
        ("plan skeleton", "the plan skeleton"),
        ("link both on the row", "the spec and plan link on the row"),
    ] {
        assert!(spec_step4.contains(token), "forge-spec drops '{token}' ({why})");
    }
    let plan_audit = body("forge-plan-audit").expect("forge-plan-audit ships SKILL.md");
    for (token, why) in [
        ("forge-readiness-reviewer", "the readiness reviewer is dispatched"),
        ("TLDR block", "the readiness TLDR check"),
        ("task index table", "the plan task-index readiness check"),
    ] {
        assert!(plan_audit.contains(token), "forge-plan-audit drops '{token}' ({why})");
    }
}

/// **Every skill that routes a document through `documents__hand_off` names
/// the required `reason` argument beside it.** The hand-off is composed
/// from the instruction, so a skill that drops the reason ships a document
/// instruction missing what the person should do with it.
#[test]
fn the_hand_off_skills_name_the_required_reason() {
    for (skill, sentence) in [
        (
            "forge-deep-dive",
            "Hand it off with `documents__hand_off` (`reviewable: true`) and `reason`: what \
             the person should do with it",
        ),
        (
            "forge-thread",
            "hand it off yourself with the path relative to that directory (e.g. \
             `specs/2026-12-20-slug.html`; the hand-off resolves cwd first, then the project \
             documents directory) and `reason`: what the person should do with it",
        ),
        (
            "forge-brainstorming",
            "hand it off with documents__hand_off using `reason`: what the person should do \
             with it",
        ),
        (
            "forge-brainstorming",
            "goes under `mockups/` via forge-document and documents__hand_off with \
             `reviewable: true` and `reason`: what the person should do with it",
        ),
        (
            "forge-ui-research",
            "and hand it off with `documents__hand_off` and `reason`: what the person should \
             do with it",
        ),
        (
            "forge-writing-plans",
            "hand it off by relative path with `reason`: what the person should do with it",
        ),
        ("forge-document", "`reason` (required), what the person should do with it"),
    ] {
        let text = body(skill).unwrap_or_else(|| panic!("{skill} ships SKILL.md"));
        assert!(text.contains(sentence), "{skill} drops its hand-off's required reason: {text}");
    }
}

/// **The document template ships beside its skill and the skill names it.**
/// A session told to start from `references/document-template.html` finds
/// the file at that relative path; the template itself is one static
/// self-contained page.
#[test]
fn the_forge_document_skill_names_its_template_asset() {
    let skill = body("forge-document").expect("forge-document ships SKILL.md");
    assert!(
        skill.contains("`references/document-template.html`"),
        "forge-document names its template at the path it ships",
    );
    let template = skill_file("forge-document", "references/document-template.html")
        .expect("forge-document ships its template");
    assert!(
        template.starts_with("<!DOCTYPE html>"),
        "the template is one self-contained HTML page",
    );
    assert!(template.contains("data-anchor="), "the template carries anchor attributes");
    assert!(
        !template.contains("<script")
            && !template.contains("http://")
            && !template.contains("https://"),
        "the template is static and carries no remote URL",
    );
}

/// **Readiness checks the document's opening and a plan's task map.** Any
/// document missing its TLDR block is not ready, and a plan missing its
/// task index table is not ready either, even when every step names a file,
/// an action and an acceptance; a spec follows the forge-document skeleton
/// and carries no task index.
#[test]
fn the_readiness_reviewer_checks_the_tldr_and_task_index() {
    let reviewer =
        agent_contents("forge-readiness-reviewer").expect("the readiness reviewer ships");
    for clause in [
        "A missing TLDR block.",
        "A missing task index table.",
        "a missing task index table is a finding on a plan",
        "for a plan, the task index table is too",
        "a plan missing either is not Ready to execute",
    ] {
        assert!(reviewer.contains(clause), "forge-readiness-reviewer drops '{clause}'");
    }
}

/// **The requirements writer matches the spec skeleton.** One reviewable
/// sitting for the main spec; detail that outgrows it becomes child specs
/// with the main spec as the index, and a >3 files or 2 crates cut carries
/// the blast radius table slot.
#[test]
fn the_requirements_writer_matches_the_spec_skeleton() {
    let writer =
        agent_contents("forge-requirements-writer").expect("the requirements writer ships");
    for clause in [
        "One reviewable sitting for the main spec",
        "split child specs under the main spec as the index and say so in the Target scope section",
        "Blast radius table (when more than 3 files or 2 crates change):",
    ] {
        assert!(writer.contains(clause), "forge-requirements-writer drops '{clause}'");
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
        "a reviewable document you write lives under the project documents directory the system prompt names",
        "write it at its absolute path under that directory as `<kind>/YYYY-MM-DD-<slug>.html`",
        "hand it off yourself with the path relative to that directory (e.g. `specs/2026-12-20-slug.html`; the hand-off resolves cwd first, then the project documents directory)",
        "a document under a configured `document_roots` entry is equally accepted",
        "other material may come from your own tree",
    ] {
        assert!(thread.contains(clause), "the thread skill drops '{clause}'");
    }
    assert!(
        !thread.contains("the lite track (a small fix"),
        "the lite track must not come back: {thread}",
    );
}

/// The lifecycle skills carry the purpose rule where they live: a thread
/// stays live until every PR its cut produced merges or closes, and the
/// land skill does not despawn on the project PR merge while another PR
/// from the cut is still open.
#[test]
fn the_lifecycle_skills_carry_the_purpose_rule() {
    let land = body("forge-land").expect("forge-land ships SKILL.md");
    assert!(
        land.contains(
            "the purpose is unfinished: keep the thread live until that PR merges or closes"
        ),
        "forge-land drops the purpose rule: {land}",
    );
    assert!(
        land.contains("despawn the thread only once the purpose it was spawned for is finished"),
        "forge-land despawns on merge: {land}",
    );
    assert!(
        land.contains("despawns the thread once the purpose it was spawned for is finished"),
        "forge-land's description carries the purpose endpoint: {land}",
    );
    assert!(
        land.contains(
            "If the cut opened another PR beyond the one just merged - an upstream or \
             third-party PR in another repository it opened or submitted - the purpose is \
             unfinished"
        ),
        "forge-land names the another-repository PR that keeps the purpose unfinished: {land}",
    );
    assert!(
        land.contains(
            "the thread may hold a row it owns (created with `tasks__create` if the cut row is \
             closed) on a `tasks__wait` `kind: resource` wait naming that PR in `detail`, or \
             live without a row"
        ),
        "forge-land drops the hold shape: {land}",
    );
    let lifecycle = body("forge-thread-lifecycle").expect("forge-thread-lifecycle ships SKILL.md");
    assert!(
        lifecycle.contains("only once the purpose it was spawned for is finished"),
        "forge-thread-lifecycle drops the purpose rule: {lifecycle}",
    );
    assert!(
        lifecycle.contains(
            "holds a row it owns on a `tasks__wait` `kind: resource` wait naming the open PR in \
             `detail`"
        ),
        "forge-thread-lifecycle drops the hold shape: {lifecycle}",
    );
    let thread = body("forge-thread").expect("forge-thread ships SKILL.md");
    assert!(
        thread.contains("Name every PR the cut produced that already exists"),
        "forge-thread hand-over does not name the cut's existing PRs: {thread}",
    );
    assert!(
        thread.contains("and which are still open"),
        "forge-thread hand-over does not name open PRs: {thread}",
    );
    assert!(
        thread.contains(
            "the orchestrator names the project PR it opens after hand-over, on the row and to the thread"
        ),
        "forge-thread hand-over leaves the project PR's naming to the orchestrator: {thread}",
    );
}

/// A despawn that kept `worktree-<label>` needs the spawn-without-kick
/// order: the skill must not tell the orchestrator to open with a kick
/// when the kept-branch reset has to run first.
#[test]
fn the_lifecycle_skill_carries_the_kept_branch_spawn_exception() {
    let lifecycle = body("forge-thread-lifecycle").expect("forge-thread-lifecycle ships SKILL.md");
    for clause in [
        "After a despawn that kept `worktree-<label>` (a `branch_cleanup_warning`), open \
         without `kick`, run the kept-branch reset and check in `agents__spawn` before the \
         new session commits, then send the kick naming the old tip",
        "the kick (after the kept-branch check when one applies)",
    ] {
        assert!(
            lifecycle.contains(clause),
            "forge-thread-lifecycle drops the kept-branch spawn exception ({clause}): {lifecycle}",
        );
    }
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

/// **The deep-dive route is wired into three of the five composition skills.**
/// The reachability pin alone passes with any one site, so each of the three
/// sites is pinned in its own step here.
#[test]
fn the_deep_dive_route_is_wired_into_router_orchestrator_and_thread() {
    let router = body("forge-router").expect("forge-router ships SKILL.md");
    let step1 = step_section(router, "Step 1").expect("forge-router has a Step 1");
    assert!(
        step1.contains("deep dive (a project-wide survey with a recommendations report)"),
        "forge-router's Step 1 drops the deep-dive class"
    );
    let step2 = step_section(router, "Step 2").expect("forge-router has a Step 2");
    for clause in [
        "a deep dive -> forge-orchestrate opens a research thread that runs forge-deep-dive",
        "runs it as the first leaf, instead of forge-brainstorming",
    ] {
        assert!(
            step2.contains(clause),
            "forge-router's Step 2 drops the deep-dive route: {clause}"
        );
    }
    let orchestrate = body("forge-orchestrate").expect("forge-orchestrate ships SKILL.md");
    let step3 = step_section(orchestrate, "Step 3").expect("forge-orchestrate has a Step 3");
    assert!(
        step3.contains(
            "for a deep dive (a project-wide survey with a recommendations report) open a \
             research thread that runs forge-deep-dive on a `verify: user` row whose kick \
             names it"
        ),
        "forge-orchestrate's Step 3 drops the deep-dive research thread: {step3}",
    );
    let thread = body("forge-thread").expect("forge-thread ships SKILL.md");
    let thread_step1 = step_section(thread, "Step 1").expect("forge-thread has a Step 1");
    assert!(
        thread_step1.contains(
            "A project-wide survey with a recommendations report is a research cut that runs \
             forge-deep-dive (Phase 0 to 4) instead of forge-brainstorming"
        ),
        "forge-thread's Step 1 spec/research track drops forge-deep-dive: {thread_step1}",
    );
}

/// **The deep-dive asset keeps the method it ships with.** The surface and
/// reachability pins prove only its shape; this pins the five phases and
/// their adapted tools and gates, the report-only and new-cut rules, the six
/// red flags and the exact description the approved report's three-case
/// trigger test scored 6 of 6 on.
#[test]
fn the_deep_dive_skill_keeps_its_method() {
    let text = body("forge-deep-dive").expect("forge-deep-dive ships SKILL.md");
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for clause in [
        "## Phase 0 - Inventory the forge portfolio (always first)",
        "## Phase 1 - Survey (read-only source, runnable verification)",
        "## Phase 2 - Interview (gate - no final recommendations before it)",
        "## Phase 3 - Dispatch",
        "## Phase 4 - Report, then selection",
        "AskUserQuestion",
        "forge-brainstorming rounds",
        "liveness question",
        "Explore readers",
        "`file:line` anchors",
        "run_in_background: true",
        "forge-decision-journal",
        "reports/YYYY-MM-DD-<slug>.html",
        "Before handing it off, dispatch forge-claims-auditor on the report's factual claims and forge-comprehension-reviewer on its prose",
        "**That selection is the terminal state: the orchestrator opens each accepted recommendation as its own new cut (forge-cut-brief), never this skill. Report-only throughout - no fixes, no source edits, no workarounds.**",
        "- Writing final recommendations before the interview has happened",
        "- Recommending off the README without verifying it against the code",
        "- Running solo because no agent \"came to mind\" - the recorded map, not recall, decides",
        "- Fixing anything - this skill reports, never repairs",
        "- Firing on a single-change review - use forge-architecture-review or forge-review",
        "- Writing the report as a root markdown file instead of a forge-document report under `reports/`",
    ] {
        let clause = clause.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains(&clause), "forge-deep-dive drops '{clause}'");
    }
    let description = description("forge-deep-dive").expect("forge-deep-dive has a description");
    assert_eq!(
        description.trim_matches('"'),
        "Run a project-wide deep dive and return one recommendations report: survey how the project works end to end, interview the user on goals and what better means, dispatch fresh review agents for the areas the survey and answers flag, and deliver a report-only document with a selection handoff. Use when the user says deep dive this project, survey the codebase, understand how it works end to end, review the architecture of the whole project, or asks what to improve after a broad look. Not for reviewing one change (forge-review), not for an idea or feature direction (forge-brainstorming), not for one system design (forge-system-designer), not for an audit sweep that files findings (forge-tiered-audit), not for a multi-domain review of one foreign codebase (forge-unified-review).",
        "the tested description is the exact string the trigger test scored"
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
    let bar = step_section(tdd, "When a test earns its place")
        .expect("the TDD skill has its test-bar section");
    for (token, why) in [
        ("test earns its place", "a test earns its place only when a production change breaks it"),
        ("name the production change that would break it", "the production-change question"),
        ("One test per behaviour or decision", "one test per behaviour or decision"),
        ("never one per config item", "never one test per config item"),
        ("literal source-text pin", "a literal source-text pin"),
        ("not a behaviour test", "a literal source-text pin is not a behaviour test"),
        (
            "fold them into one table or one shared runner",
            "sibling tests fold into one table or shared runner",
        ),
        (
            "A merge carries every assertion and its failure message into the survivor",
            "a merge preserves every assertion and its failure message",
        ),
        (
            "Time-dependent assertions use a fixed or synthetic clock",
            "time-dependent assertions use a fixed or synthetic clock",
        ),
    ] {
        assert!(bar.contains(token), "forge-test-driven-development drops '{token}' ({why})");
    }
    let cleanup = body("forge-test-cleanup").expect("the cleanup skill ships SKILL.md");
    for (token, why) in [
        ("KEEP - names a behaviour", "KEEP names a behaviour"),
        ("plausible production change would break", "the behaviour a plausible change breaks"),
        ("deletion that leaves behaviour uncovered", "a deletion covering behaviour"),
        ("not TRIM", "a deletion that leaves behaviour uncovered is not TRIM"),
        ("merge campaign", "a cleanup is a merge campaign"),
        ("structural guard scans", "the structural guard scans stay where runtime cannot reach"),
        (
            "cross-language wire mirrors that read the other side's source",
            "the structural guard scan examples name the cross-language wire mirrors",
        ),
        (
            "is behaviour in a project that tests it and stays",
            "Step 1 keeps exact user-facing copy as behaviour in a project that tests it and stays",
        ),
        (
            "exact user-facing copy - error sentences, ask-card summaries - is behaviour and its \
             tests stay",
            "Step 3 keeps exact user-facing copy as behaviour and its tests stay",
        ),
        ("duplication census", "the duplication census runs over the inventory"),
        (
            "every assertion and its failure message into the survivor",
            "a merge preserves every assertion and its failure message",
        ),
        (
            "follow-up change to that shipped text",
            "the cleanup closes a gap with a follow-up shipped-text change",
        ),
    ] {
        assert!(cleanup.contains(token), "forge-test-cleanup drops '{token}' ({why})");
    }
    let cleanup_report =
        step_section(cleanup, "Step 6").expect("the cleanup skill has its report step");
    for (token, why) in [
        ("project documents directory `reports/`", "the report location"),
        ("via forge-document", "the report follows forge-document"),
    ] {
        assert!(cleanup_report.contains(token), "forge-test-cleanup drops '{token}' ({why})");
    }
    assert!(
        !cleanup.contains("else ask the user where the project keeps reports"),
        "forge-test-cleanup drops the ask-the-user reports fallback",
    );
    let reviewer = agent_contents("forge-test-reviewer").expect("the test reviewer ships");
    for (token, why) in [
        (
            "names the test or tests to delete or merge",
            "each finding names the tests to delete or merge",
        ),
        ("one test may prove several criteria", "one test may prove several criteria"),
        (
            "An exact-source-text pin of a project literal, a restated constant, or a derived \
             Default or PartialEq assertion is a change-detector candidate; exact user-facing \
             copy (error sentences, ask-card summaries) is behaviour and its tests stay",
            "check 12 keeps the exact user-facing copy boundary",
        ),
        (
            "the surviving test carries every assertion and its failure message from the removed tests",
            "a merge preserves every assertion and its failure message",
        ),
    ] {
        assert!(reviewer.contains(token), "forge-test-reviewer drops '{token}' ({why})");
    }
    assert!(
        reviewer.lines().any(|line| line.starts_with("12. ") && line.contains("Over-testing")),
        "forge-test-reviewer drops the over-testing check 12",
    );
    let review_loop = body("forge-review-loop").expect("the review loop ships SKILL.md");
    for (token, why) in [
        ("KEEP only when the test pins a behaviour", "KEEP requires a pinned behaviour"),
        ("plausible production change would break", "the behaviour a plausible change breaks"),
    ] {
        assert!(review_loop.contains(token), "forge-review-loop drops '{token}' ({why})");
    }
}

/// **A gap in shipped text closes with a follow-up change.** The cleanup,
/// the thread skill and the orchestrator charter carry the same default, so
/// a gap surfaced during a run becomes a shipped-text edit and not a chat
/// note.
#[test]
fn the_shipped_text_follow_up_rides_the_thread_and_charter() {
    let cleanup = body("forge-test-cleanup").expect("the cleanup skill ships SKILL.md");
    assert!(
        cleanup.contains("follow-up change to that shipped text"),
        "forge-test-cleanup drops the shipped-text follow-up default: {cleanup}",
    );
    assert!(
        cleanup.contains("never a chat note"),
        "forge-test-cleanup drops the never-a-chat-note default: {cleanup}",
    );
    let thread = body("forge-thread").expect("forge-thread ships SKILL.md");
    assert!(
        thread.contains("follow-up change to that shipped text"),
        "forge-thread drops the shipped-text follow-up default: {thread}",
    );
    assert!(
        thread.contains("never a chat note"),
        "forge-thread drops the never-a-chat-note default: {thread}",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("follow-up change to that shipped text"),
        "the orchestrator charter drops the shipped-text follow-up default",
    );
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains("never a chat note"),
        "the orchestrator charter drops the never-a-chat-note default",
    );
}

/// **A test-cleanup thread is budgeted for a read-only fan-out audit.** The
/// orchestrator charter names the fan-out, the structural-duplication tiers
/// and the too-small plan it refuses, so a cleanup is not opened to cull
/// trivial tests alone.
#[test]
fn the_charter_budgets_a_test_cleanup_fan_out_audit() {
    assert!(
        DEFAULT_ORCHESTRATOR_CHARTER.contains(
            "When you open a test-cleanup thread, budget a read-only fan-out audit (one fresh \
             `forge-test-reviewer` per file-disjoint slice), expect the first plan to be \
             measured against structural-duplication tiers, and do not accept a plan that only \
             culls trivial tests.",
        ),
        "the orchestrator charter drops the test-cleanup fan-out audit budget",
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
        "dispatch forge-frontend-builder for the component change",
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
        "forge-frontend-builder",
    ] {
        assert!(thread_step2.contains(name), "forge-thread Step 2 drops '{name}': {thread_step2}");
    }
    let build = body("forge-build").expect("the build skill ships SKILL.md");
    for clause in [
        "prove the rendered states with the forge-design-reviewer agent",
        "enter motion work through forge-design-eng and forge-animate",
        "forge-docx, forge-pdf, forge-pptx or forge-xlsx",
        "dispatch forge-frontend-builder for the component change",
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
        "forge-frontend-builder",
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

/// **forge-pptx and forge-docx require lxml only for the shared validator
/// script.** Each prerequisite line names `scripts/office/validate.py`, and
/// the measured imports back it: no script outside `scripts/office/` imports
/// lxml, while validate.py loads the shared validators that do.
#[test]
fn pptx_skill_names_lxml_only_for_the_shipped_validator() {
    const CLAUSE: &str = "and `lxml` 5.0 or newer (for the shipped `scripts/office/validate.py`);";
    let cases: [(&str, &[&str]); 2] = [
        ("forge-pptx", &["slide_text.py", "thumbnail.py", "clean.py", "add_slide.py"]),
        ("forge-docx", &["helper scripts", "accept_changes.py", "comment.py", "merge_runs.py"]),
    ];
    for (skill_name, excluded) in cases {
        let skill = skill_named(skill_name)
            .unwrap_or_else(|| panic!("{skill_name} ships as a registered skill"));
        let imports_lxml = |text: &str| {
            text.lines().any(|line| {
                let line = line.trim_start();
                line.starts_with("import lxml") || line.starts_with("from lxml")
            })
        };
        assert!(imports_lxml("    import lxml.etree\n"), "an indented lazy import counts");
        let slide_helper = skill_file(skill_name, "scripts/office/helpers/pptx_slide.py")
            .unwrap_or_else(|| panic!("{skill_name} ships the shared pptx slide helper"));
        assert!(
            slide_helper.contains("lxml's messages") && !imports_lxml(slide_helper),
            "{skill_name}: the docstring mention in pptx_slide.py is not an import",
        );

        let mut prerequisites = skill
            .files
            .iter()
            .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
            .unwrap_or_else(|| panic!("{skill_name} ships SKILL.md"))
            .lines()
            .filter(|line| line.starts_with("Prerequisites on the user's machine:"));
        let prerequisite = prerequisites
            .next()
            .unwrap_or_else(|| panic!("{skill_name} SKILL.md states its prerequisites"));
        assert!(
            prerequisites.next().is_none(),
            "{skill_name} SKILL.md states one prerequisites line",
        );
        assert!(
            prerequisite.contains(CLAUSE),
            "{skill_name}: the lxml prerequisite names the shipped validator: {prerequisite}",
        );
        for needle in excluded {
            assert!(
                !prerequisite.contains(needle),
                "{skill_name}: the prerequisite line does not attribute lxml to {needle}: \
                 {prerequisite}",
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
            "{skill_name}: lxml is imported only by the shared validators",
        );
        for (file, contents) in skill.files {
            if has_extension(file, "py") && !file.starts_with("scripts/office/") {
                assert!(!contents.contains("lxml"), "{skill_name}: {file} imports no lxml");
            }
        }
        let validate = skill_file(skill_name, "scripts/office/validate.py")
            .unwrap_or_else(|| panic!("{skill_name} ships the shared validator script"));
        assert!(
            validate.contains("from validators import"),
            "{skill_name}: validate.py loads the shared validators",
        );
        let validators = skill_file(skill_name, "scripts/office/validators/__init__.py")
            .unwrap_or_else(|| panic!("{skill_name} ships the shared validators package"));
        for module in ["from .base import", "from .docx import", "from .pptx import"] {
            assert!(
                validators.contains(module),
                "{skill_name}: validators/__init__.py loads {module}",
            );
        }
    }
}

/// **The design-reference round and the project DESIGN.md ride the design
/// skills.** forge-design-direction asks the design questions in rounds
/// through AskUserQuestion, looks design references up online and offers
/// them as options with swatch examples, lets the user mix and match, credits
/// the source and writes the project DESIGN.md; the four sibling design
/// skills point at that DESIGN.md. The lookup stays generic: no repository,
/// commit, raw path, copyright line or embedded brand catalog is pinned.
/// The forge-ui-build interaction guard clauses live in forge_ui_build_carries_the_interaction_guards.
#[test]
fn design_skills_carry_the_reference_round_and_design_md() {
    let direction = body("forge-design-direction").expect("forge-design-direction ships SKILL.md");
    let summary =
        description("forge-design-direction").expect("forge-design-direction has a description");
    for clause in ["design question round", "Not for "] {
        assert!(summary.contains(clause), "forge-design-direction's description drops '{clause}'");
    }
    let flat = direction.split_whitespace().collect::<Vec<_>>().join(" ");
    for clause in [
        "question tree in rounds",
        "Stop when no gap is left",
        "the user's words win",
        "look online for available design references",
        "the question itself always goes through AskUserQuestion",
        "credit the source",
        "4.5:1 for text, 3:1 for boundaries and focus",
        "write the project's DESIGN.md, or update the one that exists",
        "never replace it",
    ] {
        assert!(flat.contains(clause), "forge-design-direction drops '{clause}'");
    }
    let lower = direction.to_lowercase();
    for absent in [
        "://",
        "voltagent",
        "raw.githubusercontent.com",
        "githubusercontent",
        "copyright",
        "\u{a9}",
    ] {
        assert!(
            !lower.contains(absent),
            "forge-design-direction pins a source ('{absent}') instead of staying generic",
        );
    }
    assert!(
        !lower.contains("catalog"),
        "forge-design-direction mentions a catalog instead of staying generic",
    );
    for line in direction.lines() {
        let trimmed = line.trim_start();
        let numbered = [". ", ") "].iter().any(|sep| {
            trimmed.split_once(*sep).is_some_and(|(head, _)| {
                !head.is_empty() && head.chars().all(|c| c.is_ascii_digit())
            })
        });
        let table_row = trimmed.contains('|');
        assert!(
            !(trimmed.starts_with("- ")
                || trimmed.starts_with("* ")
                || trimmed.starts_with("+ ")
                || trimmed.starts_with('\u{2022}')
                || numbered
                || table_row),
            "forge-design-direction carries list or table markup ('{trimmed}') instead of prose",
        );
    }
    assert!(
        direction.contains("## Motion and UI-quality family"),
        "forge-design-direction drops the Motion and UI-quality family section",
    );

    for skill in ["forge-design-system", "forge-drawing-first", "forge-ui-build"] {
        let text = body(skill).expect("the design skill ships SKILL.md");
        assert!(
            text.lines()
                .any(|line| line.contains("DESIGN.md") && line.contains("forge-design-direction")),
            "{skill} carries no DESIGN.md pointer to forge-design-direction",
        );
    }
    let design_system = body("forge-design-system").expect("forge-design-system ships SKILL.md");
    let design_system_flat = design_system.split_whitespace().collect::<Vec<_>>().join(" ");
    for clause in [
        "The theme is the single palette and type source where no DESIGN.md token tree exists",
        "build the three layers on the tree when it has one, else on the theme",
    ] {
        assert!(design_system_flat.contains(clause), "forge-design-system drops '{clause}'");
    }
    let ui_build_precedence = body("forge-ui-build").expect("forge-ui-build ships SKILL.md");
    let ui_precedence_flat = ui_build_precedence.split_whitespace().collect::<Vec<_>>().join(" ");
    for clause in [
        "its YAML token tree, when it has one, governs over the theme",
        "DESIGN.md token tree when the project has one",
    ] {
        assert!(ui_precedence_flat.contains(clause), "forge-ui-build drops '{clause}'");
    }
    let taste = body("forge-learn-taste").expect("forge-learn-taste ships SKILL.md");
    assert!(
        taste.lines().any(|line| line.contains("token tree")
            && line.contains("DESIGN.md")
            && line.contains("forge-design-direction")),
        "forge-learn-taste carries no DESIGN.md token-tree pointer",
    );
}

/// **forge-ui-build carries the interaction guard clauses.** The overlay
/// history and touch-door rules, the sticky-bar and inline-panel rules, the
/// section-nav rule, the helper-line and state-indicator rules, the
/// action-button state rule and the 1600 and 430 widths stay pinned so none
/// silently drops.
#[test]
fn forge_ui_build_carries_the_interaction_guards() {
    let ui_build = body("forge-ui-build").expect("forge-ui-build ships SKILL.md");
    let ui_flat = ui_build.split_whitespace().collect::<Vec<_>>().join(" ");
    for clause in [
        "Every overlay is pushed onto history",
        "visible door for touch",
        "sits in its own row outside the scrolling content, never over it",
        "An opened inline panel scrolls its confirm and cancel controls into view",
        "makes every section active at least once across the scroll range",
        "A helper line under a control is true for every option or state the control shows",
        "meets 3:1 against the surface it sits on",
        "draws its working, done or error state in place",
        "Drive the interactive behaviours you built at 1600 and 430 before calling it done",
    ] {
        assert!(ui_flat.contains(clause), "forge-ui-build drops '{clause}'");
    }
}

/// The 2027-01-02 memory sweep promoted the conflicted-branch rule into
/// the anchor: a PR branch that conflicts with its base gets no workflow
/// run at all, so "no checks reported" at the SHA is a conflict to unblock,
/// not slow CI.
#[test]
fn the_anchor_skill_tells_a_conflicted_branch_from_slow_ci() {
    let anchor = body("forge-anchor").expect("the anchor skill ships SKILL.md");
    let step2 = step_section(anchor, "Step 2").expect("the anchor skill has a Step 2 section");
    for (fragment, why) in [
        ("gets no workflow run at all", "a conflicted branch gets no run"),
        ("`gh pr checks` answers \"no checks reported\"", "the misleading no-checks answer"),
        ("`gh pr view <n> --json mergeable,mergeStateStatus`", "the conflict-state read"),
        ("CONFLICTING / DIRTY", "the conflict values"),
        (
            "or, after `git fetch origin`, `git merge-tree --write-tree <head> origin/main`",
            "the remote-tracking ref is fetched before the conflict probe",
        ),
        (
            "runs `git fetch origin` and merges `origin/main` into the branch",
            "the merge path fetches origin before merging it",
        ),
        ("`git merge-tree --write-tree <head> origin/main`", "the local conflict probe"),
        ("a GPG-signed commit", "the merge commit is signed"),
        (
            "anchor finding for the cut's fix owner",
            "the conflict is an anchor finding for the fix owner",
        ),
        (
            "the fix owner reports the new head rather than pushing it",
            "the fix owner reports the new head rather than pushing",
        ),
        (
            "its push follows the project's push policy",
            "the new head's push follows the push policy",
        ),
        ("needs CI", "the new head needs CI"),
        (
            "the user's look again and a fresh bounded read",
            "the new head gets the user's look again and a fresh bounded read",
        ),
    ] {
        assert!(
            step2.contains(fragment),
            "the anchor's Step 2 CI read drops the rule fragment ({why}): {fragment}",
        );
    }
    let step4 = step_section(anchor, "Step 4").expect("the anchor skill has a Step 4 section");
    for (fragment, why) in [
        ("apply Step 2's check", "Step 4 points at the conflict check"),
        (
            "writes: the pushed SHA, the CI verdict and any conflict anchor finding",
            "Step 4 records the conflict anchor finding on the row",
        ),
        (
            "runs `git fetch origin` and merges `origin/main` into the branch",
            "the merge path fetches origin before merging it",
        ),
        ("a GPG-signed commit", "the merge commit is signed"),
        ("anchor finding for the fix owner", "the conflict is an anchor finding for the fix owner"),
        ("and reports the new head", "the fix owner reports the new head"),
        (
            "its push follows the project's push policy",
            "the new head's push follows the push policy",
        ),
        ("needs CI", "the new head needs CI"),
        ("new head", "the merge produces a new head"),
        (
            "the user's look again and a fresh bounded read",
            "the new head gets the user's look again and a fresh bounded read",
        ),
    ] {
        assert!(
            step4.contains(fragment),
            "the anchor's Step 4 CI read drops the rule fragment ({why}): {fragment}",
        );
    }
}

/// The 2027-01-02 memory sweep promoted the subagent image-read guard:
/// an image Read re-sends its base64 in the transcript every turn, so a
/// subagent that Reads many images blows the 8 MB request cap (413). The
/// dispatch skill puts the guard in the brief, and the two image-working
/// implementer definitions carry it for the subagent itself.
#[test]
fn the_subagent_skills_carry_the_image_read_guard() {
    let sdd = body("forge-subagent-driven-development")
        .expect("forge-subagent-driven-development ships SKILL.md");
    let step2 = step_section(sdd, "Step 2").expect("the dispatch skill has a Step 2 section");
    for (fragment, why) in [
        (
            "Put the image guard in any brief whose slice may generate or preview images",
            "the guard belongs in the dispatch brief",
        ),
        ("never Read image files into context", "never Read image files"),
        ("image Read puts base64 in the transcript", "why many Reads bloat the transcript"),
        ("which is re-sent every turn", "the transcript is re-sent every turn"),
        (
            "check programmatically (`ffprobe`, `ffmpeg`)",
            "the programmatic image checks are media tools",
        ),
        ("`ffprobe`, `ffmpeg`", "programmatic media checks"),
        (
            "one contact sheet (a single thumbnail-grid image)",
            "the contact sheet is a thumbnail-grid image",
        ),
        ("at most 240 px wide and under 60 KB", "the contact-sheet bound"),
        ("at most one image in the whole session", "one image Read per session"),
        ("past 8 MB every call fails with a 413", "why many Reads fail"),
        ("a fresh continuation subagent", "recovery is a fresh subagent"),
        ("never a resume", "a resume is never the recovery"),
        (
            "a new dispatch to finish the slice, told what is done and what is missing",
            "a continuation subagent is a fresh dispatch with the state",
        ),
        (
            "which re-sends the overflowed context",
            "a resume re-sends the context that already failed",
        ),
    ] {
        assert!(
            step2.contains(fragment),
            "the dispatch skill's brief guidance drops the rule fragment ({why}): {fragment}",
        );
    }
    let implementer =
        agent_contents("forge-implementer").expect("forge-implementer ships as an agent");
    let implementer_rules =
        section(implementer, "What to do").expect("forge-implementer has a What to do section");
    for (fragment, why) in [
        ("Never Read image files into your context", "never Read image files"),
        ("image Read puts base64 in the transcript", "why many Reads bloat the transcript"),
        ("which is re-sent every turn", "the transcript is re-sent every turn"),
        (
            "Check images programmatically (`ffprobe`, `ffmpeg`)",
            "the programmatic image checks are media tools",
        ),
        ("Check images programmatically", "programmatic checks"),
        ("`ffprobe`, `ffmpeg`", "media checks"),
        (
            "one contact sheet (a single thumbnail-grid image)",
            "the contact sheet is a thumbnail-grid image",
        ),
        ("at most 240 px wide and under 60 KB", "the contact-sheet bound"),
        ("at most one image in the whole session", "one image Read per session"),
        ("past 8 MB every call fails with a 413", "why many Reads fail"),
    ] {
        assert!(
            implementer_rules.contains(fragment),
            "forge-implementer drops the rule fragment ({why}): {fragment}",
        );
    }
    let builder =
        agent_contents("forge-frontend-builder").expect("forge-frontend-builder ships as an agent");
    let builder_rules =
        section(builder, "What to do").expect("forge-frontend-builder has a What to do section");
    for (fragment, why) in [
        ("Never Read image files into your context", "never Read image files"),
        ("image Read puts base64 in the transcript", "why many Reads bloat the transcript"),
        ("which is re-sent every turn", "the transcript is re-sent every turn"),
        (
            "the URL or a snapshot where a screenshot is not required",
            "a URL or snapshot stands in where a screenshot is not required",
        ),
        (
            "browser screenshots also return image bytes",
            "browser captures carry image bytes into the transcript",
        ),
        ("`scale: \"css\"`", "screenshots stay at CSS scale"),
        ("no `fullPage` unless needed", "full-page captures are bounded"),
        (
            "one contact sheet (a single thumbnail-grid image)",
            "the contact sheet is a thumbnail-grid image",
        ),
        ("at most 240 px wide and under 60 KB", "the contact-sheet bound"),
        ("at most one image in the whole session", "one image Read per session"),
        ("past 8 MB every call fails with a 413", "why many Reads fail"),
    ] {
        assert!(
            builder_rules.contains(fragment),
            "forge-frontend-builder drops the rule fragment ({why}): {fragment}",
        );
    }
}
