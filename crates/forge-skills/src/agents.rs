//! The agent definitions forge ships, one catalogue entry per asset.
//!
//! **The embedded asset is the source of truth**, the same discipline the
//! shipped skills follow (hard rule 28): the installer compares the installed
//! copy byte for byte and rewrites only what differs. The installer itself
//! lives in `forge-workspace`.

/// One agent definition forge ships: its type name, the file it installs
/// as, and the embedded markdown.
pub struct ShippedAgent {
    pub name: &'static str,
    pub file: &'static str,
    pub contents: &'static str,
}

const AGENTS: &[ShippedAgent] = &[
    ShippedAgent {
        name: "forge-requirements-writer",
        file: "forge-requirements-writer.md",
        contents: include_str!("agents/forge-requirements-writer.md"),
    },
    ShippedAgent {
        name: "forge-system-designer",
        file: "forge-system-designer.md",
        contents: include_str!("agents/forge-system-designer.md"),
    },
    ShippedAgent {
        name: "forge-source-researcher",
        file: "forge-source-researcher.md",
        contents: include_str!("agents/forge-source-researcher.md"),
    },
    ShippedAgent {
        name: "forge-claims-auditor",
        file: "forge-claims-auditor.md",
        contents: include_str!("agents/forge-claims-auditor.md"),
    },
    ShippedAgent {
        name: "forge-comprehension-reviewer",
        file: "forge-comprehension-reviewer.md",
        contents: include_str!("agents/forge-comprehension-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-readiness-reviewer",
        file: "forge-readiness-reviewer.md",
        contents: include_str!("agents/forge-readiness-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-rust-soundness-reviewer",
        file: "forge-rust-soundness-reviewer.md",
        contents: include_str!("agents/forge-rust-soundness-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-rust-concurrency-reviewer",
        file: "forge-rust-concurrency-reviewer.md",
        contents: include_str!("agents/forge-rust-concurrency-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-rust-api-reviewer",
        file: "forge-rust-api-reviewer.md",
        contents: include_str!("agents/forge-rust-api-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-review-judge",
        file: "forge-review-judge.md",
        contents: include_str!("agents/forge-review-judge.md"),
    },
    ShippedAgent {
        name: "forge-code-reviewer",
        file: "forge-code-reviewer.md",
        contents: include_str!("agents/forge-code-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-test-reviewer",
        file: "forge-test-reviewer.md",
        contents: include_str!("agents/forge-test-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-security-reviewer",
        file: "forge-security-reviewer.md",
        contents: include_str!("agents/forge-security-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-data-reviewer",
        file: "forge-data-reviewer.md",
        contents: include_str!("agents/forge-data-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-sre-reviewer",
        file: "forge-sre-reviewer.md",
        contents: include_str!("agents/forge-sre-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-design-reviewer",
        file: "forge-design-reviewer.md",
        contents: include_str!("agents/forge-design-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-go-errors-reviewer",
        file: "forge-go-errors-reviewer.md",
        contents: include_str!("agents/forge-go-errors-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-go-concurrency-reviewer",
        file: "forge-go-concurrency-reviewer.md",
        contents: include_str!("agents/forge-go-concurrency-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-go-api-reviewer",
        file: "forge-go-api-reviewer.md",
        contents: include_str!("agents/forge-go-api-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-ts-logic-reviewer",
        file: "forge-ts-logic-reviewer.md",
        contents: include_str!("agents/forge-ts-logic-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-ts-ui-reviewer",
        file: "forge-ts-ui-reviewer.md",
        contents: include_str!("agents/forge-ts-ui-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-shell-reviewer",
        file: "forge-shell-reviewer.md",
        contents: include_str!("agents/forge-shell-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-makefile-reviewer",
        file: "forge-makefile-reviewer.md",
        contents: include_str!("agents/forge-makefile-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-math-reviewer",
        file: "forge-math-reviewer.md",
        contents: include_str!("agents/forge-math-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-performance-reviewer",
        file: "forge-performance-reviewer.md",
        contents: include_str!("agents/forge-performance-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-safety-critical-reviewer",
        file: "forge-safety-critical-reviewer.md",
        contents: include_str!("agents/forge-safety-critical-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-ci-reviewer",
        file: "forge-ci-reviewer.md",
        contents: include_str!("agents/forge-ci-reviewer.md"),
    },
    ShippedAgent {
        name: "forge-release-auditor",
        file: "forge-release-auditor.md",
        contents: include_str!("agents/forge-release-auditor.md"),
    },
    ShippedAgent {
        name: "forge-incident-diagnoser",
        file: "forge-incident-diagnoser.md",
        contents: include_str!("agents/forge-incident-diagnoser.md"),
    },
    ShippedAgent {
        name: "forge-frontend-builder",
        file: "forge-frontend-builder.md",
        contents: include_str!("agents/forge-frontend-builder.md"),
    },
    ShippedAgent {
        name: "forge-rust-implementer",
        file: "forge-rust-implementer.md",
        contents: include_str!("agents/forge-rust-implementer.md"),
    },
    ShippedAgent {
        name: "forge-ts-implementer",
        file: "forge-ts-implementer.md",
        contents: include_str!("agents/forge-ts-implementer.md"),
    },
    ShippedAgent {
        name: "forge-python-implementer",
        file: "forge-python-implementer.md",
        contents: include_str!("agents/forge-python-implementer.md"),
    },
    ShippedAgent {
        name: "forge-implementer",
        file: "forge-implementer.md",
        contents: include_str!("agents/forge-implementer.md"),
    },
];

/// The agents forge installs at boot.
pub fn shipped_agents() -> &'static [ShippedAgent] {
    AGENTS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The catalogue this release ships. A change here is a decision about
    /// the portfolio, not a typo fix.
    const EXPECTED: [&str; 34] = [
        "forge-claims-auditor",
        "forge-ci-reviewer",
        "forge-comprehension-reviewer",
        "forge-code-reviewer",
        "forge-data-reviewer",
        "forge-design-reviewer",
        "forge-frontend-builder",
        "forge-go-api-reviewer",
        "forge-go-concurrency-reviewer",
        "forge-go-errors-reviewer",
        "forge-implementer",
        "forge-incident-diagnoser",
        "forge-makefile-reviewer",
        "forge-math-reviewer",
        "forge-performance-reviewer",
        "forge-python-implementer",
        "forge-readiness-reviewer",
        "forge-release-auditor",
        "forge-requirements-writer",
        "forge-review-judge",
        "forge-rust-api-reviewer",
        "forge-rust-concurrency-reviewer",
        "forge-rust-implementer",
        "forge-rust-soundness-reviewer",
        "forge-safety-critical-reviewer",
        "forge-security-reviewer",
        "forge-shell-reviewer",
        "forge-source-researcher",
        "forge-sre-reviewer",
        "forge-system-designer",
        "forge-test-reviewer",
        "forge-ts-implementer",
        "forge-ts-logic-reviewer",
        "forge-ts-ui-reviewer",
    ];

    /// Every test starts from the real catalogue: an empty or truncated
    /// table must fail the checks below rather than pass them vacuously.
    fn agents() -> &'static [ShippedAgent] {
        let agents = shipped_agents();
        assert_eq!(agents.len(), EXPECTED.len(), "the shipped catalogue is not the 34-agent set");
        agents
    }

    fn agent(name: &str) -> &'static ShippedAgent {
        agents().iter().find(|agent| agent.name == name).unwrap_or_else(|| panic!("no {name}"))
    }

    fn frontmatter(agent: &'static ShippedAgent) -> &'static str {
        let rest = agent
            .contents
            .strip_prefix("---\n")
            .unwrap_or_else(|| panic!("{} has no frontmatter", agent.name));
        let end = rest
            .find("\n---\n")
            .unwrap_or_else(|| panic!("{} has no frontmatter terminator", agent.name));
        &rest[..end]
    }

    fn field(agent: &'static ShippedAgent, key: &str) -> Option<&'static str> {
        let prefix = format!("{key}: ");
        frontmatter(agent).lines().find_map(|line| line.strip_prefix(&prefix))
    }

    fn tools(agent: &'static ShippedAgent) -> Vec<&'static str> {
        field(agent, "tools")
            .unwrap_or_else(|| panic!("{} declares no tools", agent.name))
            .split(',')
            .map(str::trim)
            .filter(|tool| !tool.is_empty())
            .collect()
    }

    #[test]
    fn the_catalogue_ships_the_thirty_four_agent_types() {
        let mut names: Vec<&str> = agents().iter().map(|agent| agent.name).collect();
        names.sort_unstable();
        let mut expected = EXPECTED.to_vec();
        expected.sort_unstable();
        assert_eq!(names, expected);
        assert_eq!(
            agent("forge-review-judge").name,
            "forge-review-judge",
            "the shared judge ships"
        );
    }

    #[test]
    fn every_asset_parses_its_frontmatter() {
        for agent in agents() {
            assert_eq!(field(agent, "name"), Some(agent.name), "{} names itself", agent.name);
            assert_eq!(
                field(agent, "description").filter(|description| !description.trim().is_empty()),
                field(agent, "description"),
                "{} carries a description",
                agent.name,
            );
            assert!(
                field(agent, "description")
                    .is_some_and(|description| !description.trim().is_empty())
            );
            assert_eq!(
                field(agent, "model"),
                Some("inherit"),
                "{} inherits the session model",
                agent.name
            );
            assert_eq!(field(agent, "effort"), Some("inherit"), "{} inherits effort", agent.name);
            assert_eq!(
                agent.file,
                format!("{}.md", agent.name),
                "{} installs as its own name",
                agent.name
            );
            assert!(
                agent
                    .name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{} is a valid CLI name",
                agent.name,
            );
            assert!(!agent.name.contains(':'), "the CLI refuses ':' in a type name");
            assert!(agent.name.len() <= 256);
            assert!(
                agent.contents.contains("\n## Output\n"),
                "{} states its output contract",
                agent.name
            );
            assert!(agent.contents.contains("\n## Bounds\n"), "{} names its bound", agent.name);
        }
    }

    #[test]
    fn every_agent_description_carries_its_trigger_cues() {
        for agent in agents() {
            let description = field(agent, "description")
                .unwrap_or_else(|| panic!("{} has no description to carry the cues", agent.name));
            assert!(
                description.contains("Use when"),
                "{} description has no `Use when` cue",
                agent.name
            );
            assert!(
                description.contains("Not for"),
                "{} description has no `Not for` cue",
                agent.name
            );
        }
        let builder = agent("forge-frontend-builder");
        let description = field(builder, "description")
            .unwrap_or_else(|| panic!("forge-frontend-builder has no description"));
        assert!(
            description
                .contains("Not for non-visual TypeScript or Svelte logic (forge-ts-implementer)"),
            "forge-frontend-builder routes non-visual TypeScript or Svelte to forge-ts-implementer"
        );
        assert!(
            description.contains("captures a screenshot or URL for every state"),
            "forge-frontend-builder's description states its rendered-state evidence"
        );
        assert!(
            builder
                .contents
                .contains("The caller's forge-design-reviewer proves the rendered states."),
            "forge-frontend-builder defers the rendered-state proof to forge-design-reviewer"
        );
    }

    /// **The four family implementers carry the house tool set and
    /// sections.** Their tool list is bounded - no browser or web tools -
    /// so adding one is a deliberate change to this test.
    #[test]
    fn the_implementer_family_carries_the_house_tools_and_sections() {
        const IMPLEMENTERS: [&str; 4] = [
            "forge-rust-implementer",
            "forge-ts-implementer",
            "forge-python-implementer",
            "forge-implementer",
        ];
        for name in IMPLEMENTERS {
            assert_eq!(
                tools(agent(name)),
                vec!["Read", "Write", "Edit", "Grep", "Glob", "Bash", "LSP"],
                "{name} carries the house implementer tool set",
            );
            for heading in [
                "\n## Input\n",
                "\n## What to do\n",
                "\n## Output\n",
                "\n## Files changed\n",
                "\n## Checks\n",
                "\n## Remaining\n",
                "\n## Bounds\n",
            ] {
                assert!(agent(name).contents.contains(heading), "{name} is missing {heading:?}");
            }
            if name == "forge-implementer" {
                assert!(
                    agent(name).contents.contains("\n## Out of scope\n"),
                    "{name} names the out-of-scope hand-off"
                );
            }
        }
    }

    const WRITE_ENABLED: [&str; 5] = [
        "forge-frontend-builder",
        "forge-implementer",
        "forge-rust-implementer",
        "forge-ts-implementer",
        "forge-python-implementer",
    ];

    #[test]
    fn reviewer_agents_are_read_only() {
        for agent in agents().iter().filter(|agent| !WRITE_ENABLED.contains(&agent.name)) {
            let declared = tools(agent);
            assert!(!declared.contains(&"Write"), "{} is read-only", agent.name);
            assert!(!declared.contains(&"Edit"), "{} is read-only", agent.name);
        }
        for name in WRITE_ENABLED {
            let declared = tools(agent(name));
            assert!(declared.contains(&"Write"), "{name} declares Write");
            assert!(declared.contains(&"Edit"), "{name} declares Edit");
        }
        let design = tools(agent("forge-design-reviewer"));
        assert!(!design.contains(&"Write") && !design.contains(&"Edit"));
        assert!(
            design.contains(&"mcp__forge__browser_navigate"),
            "the design reviewer opens the page"
        );
    }

    /// The review loop counts a report only when it names the repo it
    /// read, the head SHA and the commands it ran, and records a blind
    /// return as not run. The shipped lenses carry that ask themselves,
    /// so a compliant reviewer cannot return a clean report the loop has
    /// to discard on a formality it was never given. The ten agents the
    /// loop does not dispatch as per-change lenses are excluded: the
    /// builder, the authors, the two standalone dispatches and the four
    /// implementers.
    #[test]
    fn every_reviewer_asset_asks_for_its_provenance() {
        const NOT_PER_CHANGE_REVIEWERS: [&str; 10] = [
            "forge-frontend-builder",
            "forge-implementer",
            "forge-incident-diagnoser",
            "forge-python-implementer",
            "forge-release-auditor",
            "forge-requirements-writer",
            "forge-rust-implementer",
            "forge-source-researcher",
            "forge-system-designer",
            "forge-ts-implementer",
        ];
        let mut checked = 0usize;
        for agent in agents() {
            if NOT_PER_CHANGE_REVIEWERS.contains(&agent.name) {
                continue;
            }
            checked += 1;
            assert!(
                agent.contents.contains(
                    "Every report names the repo it read, the head SHA it read and the commands \
                     it ran; a no-findings return without them is UNRUN and does not count as a \
                     review."
                ),
                "{} does not ask for its provenance",
                agent.name,
            );
        }
        assert_eq!(checked, 24, "twenty-four per-change review lenses carry the provenance ask");
    }

    #[test]
    fn every_declared_tool_resolves() {
        const KNOWN: &[&str] = &[
            "Read",
            "Write",
            "Edit",
            "Grep",
            "Glob",
            "Bash",
            "LSP",
            "WebFetch",
            "WebSearch",
            "mcp__forge__browser_click",
            "mcp__forge__browser_emulate_media",
            "mcp__forge__browser_evaluate",
            "mcp__forge__browser_fill_form",
            "mcp__forge__browser_find",
            "mcp__forge__browser_navigate",
            "mcp__forge__browser_press_key",
            "mcp__forge__browser_resize",
            "mcp__forge__browser_select_option",
            "mcp__forge__browser_snapshot",
            "mcp__forge__browser_take_screenshot",
            "mcp__forge__browser_wait_for",
        ];
        for agent in agents() {
            for tool in tools(agent) {
                assert!(
                    KNOWN.contains(&tool),
                    "{} declares '{tool}', which is not a tool this workspace resolves",
                    agent.name,
                );
            }
            assert!(!tools(agent).is_empty(), "{} declares at least one tool", agent.name);
        }
    }

    #[test]
    fn the_combined_descriptions_stay_under_the_startup_budget() {
        // The CLI warns above 15,000 tokens of combined non-built-in
        // descriptions. A conservative four bytes per token keeps the test
        // strict without a tokenizer.
        let bytes: usize = agents()
            .iter()
            .map(|agent| agent.name.len() + 2 + field(agent, "description").map_or(0, str::len))
            .sum();
        assert!(
            bytes / 4 < 15_000,
            "the catalogue's descriptions fit the startup budget: {bytes} bytes"
        );
    }
}
